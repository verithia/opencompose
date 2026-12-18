//! A local edit keeps session IDs from the typed tree and source locations
//! from the reader. The caller proves the operation owns just one declaration.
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
            Self::Clip(i) => authored::serialize_clip(p, i),
            Self::Track(i) => authored::serialize_track(p, i),
        }
        .ok()
    }

    fn refreshed(self, old: &authored::Project, new: &authored::Project) -> Option<bool> {
        use authored::Shared;
        Some(match self {
            Self::Clip(i) => !Shared::ptr_eq(old.clips.get(i)?, new.clips.get(i)?),
            Self::Track(i) => !Shared::ptr_eq(old.tracks.get(i)?, new.tracks.get(i)?),
        })
    }
}

impl super::ClipDocument {
    pub(crate) fn local_edit_from(&self, previous: &Self) -> Option<(Owner, &[SourceEdit])> {
        self.session.as_ref()?.edit_from(previous.session.as_ref()?)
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
        let (a, b) = (previous.integrity()?, self.integrity()?);
        if !a.same_except(b, owner) {
            return None;
        }
        let (left, right) = (a.range(owner)?, b.range(owner)?);
        if left.start != right.start {
            return None;
        }
        let offset = left.start;
        Some(
            super::source_edits(old.get(left)?, text.get(right)?)
                .into_iter()
                .map(|(a, b)| {
                    (
                        offset + a.start..offset + a.end,
                        offset + b.start..offset + b.end,
                    )
                })
                .collect(),
        )
    }
}

impl Candidate {
    pub(super) fn replay_scoped(
        current: &super::ClipDocument,
        text: &str,
        project: authored::Project,
        source: String,
        hint: Option<(Owner, Vec<SourceEdit>)>,
    ) -> Result<Self, String> {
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
                Owner::Clip(_) => None,
            };
            let patch = SourcePatch {
                old: first.0.start..last.0.end,
                replacement: fragment.to_owned(),
                ranges,
            };
            let checked = match owner {
                Owner::Track(i) => Checked::from_track_header(project.clone(), session, i)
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
        super::history::prepare_step(current, text, project, source)
    }

    pub(super) fn open_snapshot(text: &str) -> Result<authored::OwnedEditSession, Issue> {
        authored::OwnedEditSession::open(text, Default::default())
            .map_err(|e| Issue::from(e).located(text))
    }

    pub(super) fn retain_snapshot(&mut self, snapshot: Option<Snapshot>) {
        if let Some(session) = &mut self.document.session {
            session.snapshot = snapshot.map(|mut snapshot| {
                snapshot.integrity = delta::Proof::new(&self.document.project, &snapshot.reader);
                Arc::new(snapshot)
            });
        }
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
            source,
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
        Self::from_local(checked, session, source.to_owned(), owner)
    }

    fn from_local(
        checked: Checked,
        previous: &ClipSession,
        source: String,
        owner: Owner,
    ) -> Option<Self> {
        let reader = previous.snapshot.as_ref()?.reader.refresh(&source)?;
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
        // Refresh replaces exactly one declaration. Prove it was this one,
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
                Owner::Track(row) => proof.after_placement_edit(&old.reader, &reader, row, slot),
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
            reader.text().to_owned(),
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
    Plain(String),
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
        (snapshot.reader.text().len() == inner.dsl_source.len()).then_some(snapshot)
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
