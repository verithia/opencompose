//! A local edit keeps session IDs from the typed tree and source locations
//! from the reader. The caller proves the operation owns one declaration or a track pair.
//! Any uncertainty sends the operation back through complete verification.
use super::{Candidate, Checked, Issue, SessionProof, SourceLimits, SourcePatch, authored, delta};
use std::{
    ops::Deref,
    sync::{Arc, OnceLock, Weak},
};

use crate::state::SourceEdit;
use authored::validation::PlacementValidation;
pub(super) type Readback = (Vec<Issue>, Option<PlacementValidation>);

#[derive(Clone, Debug)]
pub(crate) struct ClipSession {
    proof: SessionProof,
    snapshot: Option<Arc<Snapshot>>,
    // Never retain the previous project's syntax or a chain of undo snapshots.
    changed_from: Weak<Snapshot>,
    edit: Option<(Owner, Arc<[SourceEdit]>)>,
}

#[derive(Debug)]
pub(super) struct Snapshot {
    reader: authored::OwnedEditSession,
    canonical_bytes: usize,
    validation: Option<PlacementValidation>,
    integrity: Option<delta::Proof>,
    source_sha256: OnceLock<Option<String>>,
}

impl Snapshot {
    pub(super) fn new(
        reader: authored::OwnedEditSession,
        canonical_bytes: usize,
        validation: Option<PlacementValidation>,
    ) -> Self {
        Self {
            reader,
            canonical_bytes,
            validation,
            integrity: None,
            source_sha256: OnceLock::new(),
        }
    }
}

impl From<SessionProof> for ClipSession {
    fn from(proof: SessionProof) -> Self {
        Self {
            proof,
            snapshot: None,
            changed_from: Weak::new(),
            edit: None,
        }
    }
}

impl Deref for ClipSession {
    type Target = SessionProof;
    fn deref(&self) -> &Self::Target {
        &self.proof
    }
}

impl ClipSession {
    pub(crate) fn readback(&self, text: &str) -> Option<&authored::OwnedEditSession> {
        let reader = &self.snapshot.as_ref()?.reader;
        (std::ptr::eq(reader.text(), text) || reader.text() == text).then_some(reader)
    }

    /// Resolve a live ID on an admitted base. Only unindexed documents
    /// require the general search across rows.
    pub(crate) fn placement_slot(
        session: Option<&Self>,
        project: &authored::Project,
        id: authored::PlacementId,
    ) -> Option<(usize, usize)> {
        match session.and_then(Self::integrity) {
            Some(index) => index.placement_slot(project, id),
            None => project.placement_slot(id),
        }
    }

    pub(crate) fn installed_warnings(&self) -> Option<Vec<Issue>> {
        let snapshot = self.snapshot.as_ref()?;
        let diagnostics = snapshot.validation.as_ref()?.diagnostics(&snapshot.reader);
        Candidate::report_warnings(diagnostics, snapshot.reader.text()).ok()
    }

    /// A formatting-only edit keeps the live IDs but replaces the byte map.
    pub(super) fn rebind(&mut self, fresh: Option<Self>, installed: &authored::Project) {
        self.snapshot = fresh.and_then(|s| s.snapshot).map(|snapshot| {
            // Formatting can preserve the previous allocation of IDs. Bind
            // the new byte map to those IDs, never the parser's temporary ones.
            Arc::new(Snapshot {
                reader: snapshot.reader.clone(),
                validation: snapshot.validation.clone(),
                canonical_bytes: snapshot.canonical_bytes,
                integrity: delta::Proof::new(installed, &snapshot.reader),
                source_sha256: OnceLock::new(),
            })
        });
        self.changed_from = Weak::new();
        self.edit = None;
    }

    pub(super) fn edit_from(&self, previous: &Self) -> Option<(Owner, &[SourceEdit])> {
        if !self.changed_from(previous) {
            return None;
        }
        self.edit
            .as_ref()
            .map(|(owner, ranges)| (*owner, ranges.as_ref()))
    }

    pub(super) fn integrity(&self) -> Option<&delta::Proof> {
        self.snapshot.as_ref()?.integrity.as_ref()
    }

    pub(crate) fn utf16_cursor(&self, units: usize) -> Option<(usize, usize)> {
        self.integrity()?.utf16_cursor(units)
    }

    pub(crate) fn utf16_at(&self, source: &str, byte: usize) -> Option<usize> {
        self.integrity()?.utf16_at(source, byte)
    }

    pub(super) fn changed_from(&self, previous: &Self) -> bool {
        previous
            .snapshot
            .as_ref()
            .is_some_and(|p| Weak::ptr_eq(&self.changed_from, &Arc::downgrade(p)))
    }
}

use authored::EditOwner as Owner;
trait LocalOwner {
    fn write(self, p: &authored::Project) -> Option<String>;
    fn refreshed(self, old: &authored::Project, new: &authored::Project) -> Option<bool>;
}
impl LocalOwner for Owner {
    fn write(self, p: &authored::Project) -> Option<String> {
        match self {
            Self::Bus(i) => authored::serialize_bus(p, i),
            Self::Clip(i) => authored::serialize_clip(p, i),
            Self::Track(i) => authored::serialize_track(p, i),
            Self::Tracks(a, b) => {
                let mut tracks = authored::serialize_track(p, a).ok()?;
                tracks.push_str(&authored::serialize_track(p, b).ok()?);
                return Some(tracks);
            }
        }
        .ok()
    }

    fn refreshed(self, old: &authored::Project, new: &authored::Project) -> Option<bool> {
        use authored::Shared;
        Some(match self {
            Self::Bus(i) => !Shared::ptr_eq(old.buses.get(i)?, new.buses.get(i)?),
            Self::Clip(i) => !Shared::ptr_eq(old.clips.get(i)?, new.clips.get(i)?),
            Self::Track(i) => !Shared::ptr_eq(old.tracks.get(i)?, new.tracks.get(i)?),
            Self::Tracks(a, b) => {
                Self::Track(a).refreshed(old, new)? && Self::Track(b).refreshed(old, new)?
            }
        })
    }
}

impl super::ClipDocument {
    pub(crate) fn local_edit_from(&self, previous: &Self) -> Option<(Owner, &[SourceEdit])> {
        self.session.as_ref()?.edit_from(previous.session.as_ref()?)
    }

    pub(crate) fn local_changes_from(&self, previous: &Self) -> Option<oc_dsl::change::ChangeSet> {
        let (owner, _) = self.local_edit_from(previous)?;
        previous
            .integrity()?
            .describe(&previous.project, &self.project, owner)
    }

    pub(crate) fn source_key(&self) -> Option<[u8; 32]> {
        self.integrity().map(delta::Proof::source_key)
    }

    pub(super) fn integrity(&self) -> Option<&delta::Proof> {
        self.session.as_ref()?.integrity()
    }

    pub(super) fn same_source(&self, source: &str, previous: Option<&Self>, old: &str) -> bool {
        source.len() == old.len()
            && self
                .integrity()
                .zip(previous.and_then(Self::integrity))
                .map_or_else(|| source == old, |(a, b)| a.same_source(b))
    }

    // A transaction can have several steps within a single declaration.
    // Skip the untouched prefix/suffix only after verifying both sibling trees.
    pub(super) fn local_ranges_since(
        &self,
        previous: &Self,
        old: &str,
        text: &str,
        owner: Owner,
    ) -> Option<Vec<SourceEdit>> {
        ranges_between(previous.integrity()?, self.integrity()?, owner, old, text)
    }
}

/// Each declaration has independent coordinates. Never diff the gap between two rows.
pub(super) fn ranges_between(
    before: &delta::Proof,
    after: &delta::Proof,
    owner: Owner,
    old: &str,
    text: &str,
) -> Option<Vec<SourceEdit>> {
    if !before.same_except(after, owner) {
        return None;
    }
    let mut ranges = Vec::new();
    for (left, right) in before.ranges(owner)?.into_iter().zip(after.ranges(owner)?) {
        let edits = super::source_edits(old.get(left.clone())?, text.get(right.clone())?);
        if matches!(owner, Owner::Tracks(..)) {
            let first = edits.first()?;
            let last = edits.last()?;
            ranges.push((
                left.start + first.0.start..left.start + last.0.end,
                right.start + first.1.start..right.start + last.1.end,
            ));
        } else {
            ranges.extend(edits.into_iter().map(|(a, b)| {
                (
                    left.start + a.start..left.start + a.end,
                    right.start + b.start..right.start + b.end,
                )
            }));
        }
    }
    Some(ranges)
}

impl Candidate {
    pub(crate) fn from_pair_deferred(
        staged: authored::ops::Deferred<'_>,
        previous: &ClipSession,
        original: &authored::Project,
        row: usize,
        to: usize,
        changes: Vec<(std::ops::Range<usize>, String)>,
    ) -> Option<Self> {
        let [remove, insert] = changes.as_slice() else {
            return None;
        };
        Self::from_transfer(
            staged.into_validated(),
            previous,
            original,
            row.min(to),
            row.max(to),
            [(remove.0.clone(), &remove.1), (insert.0.clone(), &insert.1)],
        )
    }

    fn from_transfer(
        checked: Checked,
        previous: &ClipSession,
        original: &authored::Project,
        a: usize,
        b: usize,
        mut changes: [(std::ops::Range<usize>, &str); 2],
    ) -> Option<Self> {
        let old = &previous.snapshot.as_ref()?.reader;
        let (from, to) = authored::track_move_slots(original, checked.project(), a, b)?;
        // History uses byte order. The reader always applies removal first.
        let from_first = old.owner_range(Owner::Track(from.0))?.start
            < old.owner_range(Owner::Track(to.0))?.start;
        if (changes[0].0.start < changes[1].0.start) != from_first {
            changes.swap(0, 1);
        }
        let reader = old.refresh_track_move(from, to, changes)?;
        let mut ranges = [reader.track_change(a)?, reader.track_change(b)?];
        ranges.sort_by_key(|(old, new)| (old.start, new.start));
        Self::finish_local(
            checked,
            previous,
            reader,
            Owner::Tracks(a, b),
            None,
            Some(&ranges),
        )
    }

    pub(super) fn replay_scoped(
        current: &super::ClipDocument,
        text: &str,
        project: authored::Project,
        source: super::history::ReplayText,
        hint: Option<delta::ScopedHint>,
    ) -> Result<Self, String> {
        if let Some((Owner::Tracks(a, b), ranges)) = &hint {
            if let Some(session) = &current.session
                && let [first, second] = ranges.as_slice()
                && let Some(left) = source.get(first.1.clone())
                && let Some(right) = source.get(second.1.clone())
                && let Ok(checked) = Checked::from_track_transfer(project.clone(), session, *a, *b)
            {
                delta::check_watermark(checked.last_id())?;
                if let Some(next) = Self::from_transfer(
                    checked,
                    session,
                    &current.project,
                    *a,
                    *b,
                    [(first.0.clone(), left), (second.0.clone(), right)],
                ) {
                    return Ok(next);
                }
            }
            return super::history::prepare_step(
                current,
                text,
                project,
                source.into_complete(text),
            );
        }
        if let Some((owner, ranges)) = hint
            && let Some(session) = &current.session
            && let (Some(first), Some(last)) = (ranges.first(), ranges.last())
            && let Some(fragment) = source.get(first.1.start..last.1.end)
        {
            let slot = match owner {
                Owner::Track(i) => current
                    .project
                    .tracks
                    .get(i)
                    .zip(project.tracks.get(i))
                    .and_then(|(a, b)| {
                        a.placements
                            .iter()
                            .zip(&b.placements)
                            .position(|(a, b)| !delta::same_placement(a, b))
                    }),
                Owner::Bus(_) | Owner::Clip(_) | Owner::Tracks(..) => None,
            };
            let patch = SourcePatch {
                old: first.0.start..last.0.end,
                replacement: fragment.to_owned(),
                ranges,
            };
            let checked = match owner {
                Owner::Tracks(..) => {
                    return super::history::prepare_step(
                        current,
                        text,
                        project,
                        source.into_complete(text),
                    );
                }
                Owner::Track(i) => Checked::from_track_header(project.clone(), session, i)
                    .or_else(|p| Checked::new(*p)),
                Owner::Bus(i) => Checked::from_bus_edit(project.clone(), session, i)
                    .or_else(|p| Checked::new(*p)),
                Owner::Clip(i) => Checked::from_clip_edit(project.clone(), session, i)
                    .or_else(|p| Checked::new(*p)),
            }
            .map_err(|_| "Invalid history project")?;
            delta::check_watermark(checked.last_id())?;
            if let Some(next) = Self::from_patch(checked, session, &patch, owner, slot) {
                return Ok(next);
            }
        }
        super::history::prepare_step(current, text, project, source.into_complete(text))
    }

    pub(super) fn open_snapshot(text: String) -> Result<authored::OwnedEditSession, Issue> {
        let text = authored::Shared::new(text);
        authored::OwnedEditSession::open_shared(text.clone(), Default::default())
            .map_err(|e| Issue::from(e).located(&text))
    }

    pub(super) fn retain_snapshot(&mut self, snapshot: Option<Snapshot>) {
        if let Some(session) = &mut self.document.session {
            session.snapshot = snapshot.map(|mut snapshot| {
                debug_assert_eq!(self.source.as_str(), snapshot.reader.text());
                self.source = snapshot.reader.shared_text();
                snapshot.integrity = delta::Proof::new(&self.document.project, &snapshot.reader);
                Arc::new(snapshot)
            });
        }
    }

    pub(crate) fn from_bus_mix(
        project: &authored::Project,
        previous: &ClipSession,
        patch: &SourcePatch,
        index: usize,
    ) -> Option<Self> {
        Self::from_patch(
            Checked::from_bus_edit(project.clone(), previous, index).ok()?,
            previous,
            patch,
            Owner::Bus(index),
            None,
        )
    }

    pub(crate) fn from_local_clip(
        project: &authored::Project,
        previous: &ClipSession,
        patch: &SourcePatch,
        index: usize,
    ) -> Option<Self> {
        Self::from_patch(
            Checked::from_clip_edit(project.clone(), previous, index)
                .or_else(|p| Checked::new(*p))
                .ok()?,
            previous,
            patch,
            Owner::Clip(index),
            None,
        )
    }

    #[cfg(test)]
    pub(crate) fn from_local_track(
        project: &authored::Project,
        previous: &ClipSession,
        source: String,
        index: usize,
    ) -> Option<Self> {
        Self::from_local(
            Checked::new(project.clone()).ok()?,
            previous,
            &source,
            Owner::Track(index),
        )
    }

    pub(crate) fn from_track_patch(
        project: &authored::Project,
        previous: &ClipSession,
        patch: &SourcePatch,
        index: usize,
        slot: Option<usize>,
    ) -> Option<Self> {
        Self::from_patch(
            Checked::from_track_header(project.clone(), previous, index)
                .or_else(|p| Checked::new(*p))
                .ok()?,
            previous,
            patch,
            Owner::Track(index),
            slot,
        )
    }

    pub(crate) fn from_local_deferred(
        staged: authored::ops::Deferred<'_>,
        previous: &ClipSession,
        patch: &SourcePatch,
        index: usize,
        slot: usize,
    ) -> Option<Self> {
        Self::from_patch(
            staged.into_validated(),
            previous,
            patch,
            Owner::Track(index),
            Some(slot),
        )
    }

    fn from_patch(
        checked: Checked,
        previous: &ClipSession,
        patch: &SourcePatch,
        owner: Owner,
        slot: Option<usize>,
    ) -> Option<Self> {
        let reader = previous
            .snapshot
            .as_ref()?
            .reader
            .refresh_splice(patch.old.clone(), &patch.replacement)?;
        Self::finish_local(checked, previous, reader, owner, slot, Some(&patch.ranges))
    }

    pub(super) fn replay_local(
        current: &super::ClipDocument,
        text: &str,
        project: &authored::Project,
        source: &str,
    ) -> Option<Self> {
        let session = current.session.as_ref()?;
        session.readback(text)?;
        let old = &current.project;
        let owner = old
            .clips
            .iter()
            .zip(&project.clips)
            .position(|(a, b)| !authored::Shared::ptr_eq(a, b))
            .map(Owner::Clip)
            .or_else(|| {
                old.tracks
                    .iter()
                    .zip(&project.tracks)
                    .position(|(a, b)| !authored::Shared::ptr_eq(a, b))
                    .map(Owner::Track)
            })?;
        let checked = Checked::new(project.clone()).ok()?;
        super::delta::check_watermark(checked.last_id()).ok()?;
        Self::from_local(checked, session, source, owner)
    }

    fn from_local(
        checked: Checked,
        previous: &ClipSession,
        source: &str,
        owner: Owner,
    ) -> Option<Self> {
        let reader = previous.snapshot.as_ref()?.reader.refresh(source)?;
        Self::finish_local(checked, previous, reader, owner, None, None)
    }

    pub(super) fn finish_local(
        checked: Checked,
        previous: &ClipSession,
        reader: authored::OwnedEditSession,
        owner: Owner,
        slot: Option<usize>,
        ranges: Option<&[SourceEdit]>,
    ) -> Option<Self> {
        if !previous.covers_local_edit(checked.project(), owner) {
            return None;
        }
        let old = previous.snapshot.as_ref()?;
        // Verify every affected declaration,
        // then compare the canonical owner, including signed zeros.
        if !owner.refreshed(old.reader.project(), reader.project())? {
            return None;
        }
        let after = owner.write(reader.project())?;
        if after != owner.write(checked.project())? {
            return None;
        }
        let before = owner.write(old.reader.project())?;
        let bytes = old
            .canonical_bytes
            .checked_sub(before.len())?
            .checked_add(after.len())?;
        if bytes > SourceLimits::default().max_source_bytes() {
            return None;
        }
        let validated = old.validation.as_ref().and_then(|proof| {
            let (report, next) = match owner {
                Owner::Tracks(a, b) => proof.after_track_move(&old.reader, &reader, a, b),
                Owner::Track(row) => proof.after_placement_edit(&old.reader, &reader, row, slot),
                Owner::Bus(index) => proof.after_bus_edit(&old.reader, &reader, index),
                Owner::Clip(index) => proof.after_clip_edit(&old.reader, &reader, index),
            }?;
            Some((Self::report_warnings(report, reader.text()), next))
        });
        let (reader, warnings, validation) = if let Some((warnings, proof)) = validated {
            (reader, warnings.ok()?, Some(proof))
        } else {
            let (reader, result) = reader.with_document(Self::validated_reader);
            let (warnings, proof) = result.ok()?;
            (reader, warnings, proof)
        };
        let mut next = Self::prepare_checked(
            Ok(checked.validated().reusing(Some(previous))),
            reader.shared_text(),
            warnings,
        );
        let integrity = old
            .integrity
            .as_ref()
            .and_then(|proof| proof.revise(&next.document.project, &old.reader, &reader, owner))
            .or_else(|| delta::Proof::new(&next.document.project, &reader));
        let session = next.document.session.as_mut()?;
        session.snapshot = Some(Arc::new(Snapshot {
            reader,
            canonical_bytes: bytes,
            validation,
            integrity,
            source_sha256: OnceLock::new(),
        }));
        if before != after {
            session.changed_from = Arc::downgrade(old);
            session.edit = ranges.map(|spans| (owner, Arc::from(spans)));
        }
        Some(next)
    }
}

/// Capture the authoritative installed text alongside the edit stamp. An
/// indexed clip workspace installs its reader and text together. Detached
/// input (e.g. a source editor draft) must still use checked readback.
pub(crate) struct EditSource(EditText);

enum EditText {
    Indexed(Arc<Snapshot>),
    Plain(authored::Shared<String>),
}

impl EditSource {
    pub(crate) fn capture(inner: &crate::state::AppStateInner) -> Self {
        Self::capture_indexed(inner)
            .unwrap_or_else(|| Self(EditText::Plain(inner.dsl_source.clone())))
    }

    pub(crate) fn capture_indexed(inner: &crate::state::AppStateInner) -> Option<Self> {
        Some(Self(EditText::Indexed(Arc::clone(Self::installed(inner)?))))
    }

    fn installed(inner: &crate::state::AppStateInner) -> Option<&Arc<Snapshot>> {
        let snapshot = inner
            .authored
            .as_ref()?
            .session
            .as_ref()?
            .snapshot
            .as_ref()?;
        std::ptr::eq(snapshot.reader.text(), inner.dsl_source.as_str()).then_some(snapshot)
    }

    /// Only external document evidence needs the exact file SHA-256. Share
    /// that computation across readers of this immutable publication. Never
    /// substitute the editor's declaration-tree digest for the file hash.
    pub(crate) fn source_sha256(&self) -> Option<String> {
        let compute = || crate::project_data::content_sha256_bytes(self.as_bytes());
        match &self.0 {
            EditText::Indexed(snapshot) => snapshot.source_sha256.get_or_init(compute).clone(),
            EditText::Plain(_) => compute(),
        }
    }

    /// Additional guard after checking revision, document, batch and epoch.
    pub(crate) fn still_installed(&self, inner: &crate::state::AppStateInner) -> bool {
        match &self.0 {
            EditText::Indexed(snapshot) => {
                Self::installed(inner).is_some_and(|live| Arc::ptr_eq(snapshot, live))
            }
            EditText::Plain(text) => *text == inner.dsl_source,
        }
    }
}

impl Deref for EditSource {
    type Target = str;
    fn deref(&self) -> &str {
        match &self.0 {
            EditText::Indexed(snapshot) => snapshot.reader.text(),
            EditText::Plain(text) => text,
        }
    }
}
