//! A local edit keeps session IDs from the typed tree and source locations
//! from the reader. The caller proves the operation owns one declaration or a track pair.
//! Any uncertainty sends the operation back through complete verification.
use super::{
    Candidate, Checked, ClipDocument, Issue, SessionProof, SourceLimits, SourcePatch, authored,
    delta,
};
use std::{
    ops::Deref,
    sync::{Arc, OnceLock, Weak},
};

use crate::state::SourceEdit;
use authored::{
    ops::Deferred,
    validation::{PlacementValidation, ScopedCanonicalEdit},
};
pub(super) type Readback = (Vec<Issue>, Option<PlacementValidation>);

pub(super) enum StagedEdit<'a> {
    Source {
        checked: Checked,
        document: Option<&'a ClipDocument>,
    },
    Replay {
        checked: Checked,
        document: &'a ClipDocument,
        source: &'a super::history::ReplayText,
    },
    Gesture(Deferred<'a>),
}

impl StagedEdit<'_> {
    fn checked(&self) -> &Checked {
        match self {
            Self::Source { checked, .. } | Self::Replay { checked, .. } => checked,
            Self::Gesture(gesture) => gesture.checked(),
        }
    }

    fn into_validated(self) -> Checked {
        match self {
            Self::Source { checked, .. } | Self::Replay { checked, .. } => checked.validated(),
            Self::Gesture(gesture) => gesture.into_validated(),
        }
    }
}

#[derive(Clone, Debug)]
pub(crate) struct ClipSession {
    proof: SessionProof,
    snapshot: Option<Arc<Snapshot>>,
    edit: Option<ScopedEdit>,
}

#[derive(Clone, Debug)]
struct ScopedEdit {
    // Never retain the previous project's syntax or a chain of undo snapshots.
    previous: Weak<Snapshot>,
    scope: EditScope,
    ranges: Option<Arc<[SourceEdit]>>,
    unchanged: bool,
    retains_playback: bool,
}

#[derive(Clone, Copy, Debug)]
enum EditScope {
    Owner(Owner),
    Isolation(authored::IsolationReadback),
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
    pub(crate) fn automation_writes(
        &self,
        owner: authored::lowering::AutomationReadOwner,
    ) -> Option<&[authored::lowering::AutomationRead]> {
        self.proof.automation_writes(owner)
    }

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

    /// A warmed document already indexes both shared and inline owners.
    pub(crate) fn definition_slot(
        session: Option<&Self>,
        project: &authored::Project,
        id: authored::ClipId,
    ) -> Option<authored::DefinitionSlot> {
        match session.and_then(Self::integrity) {
            Some(index) => index.definition_by_id(project, id),
            None => project
                .definition_slots()
                .find_map(|(slot, _)| (slot.id() == id).then_some(slot)),
        }
    }

    /// Distinct rows that reference a shared clip, including muted uses.
    pub(crate) fn clip_user_rows(&self, slot: usize) -> Option<usize> {
        self.integrity()?.clip_user_rows(slot)
    }

    /// Resolve the definition of a placement on an admitted project.
    pub(crate) fn placed_clip_slot(
        session: Option<&Self>,
        project: &authored::Project,
        row: usize,
        slot: usize,
    ) -> Option<authored::DefinitionSlot> {
        match session.and_then(Self::integrity) {
            Some(proof) => {
                project.placed_clip_slot(row, slot, Some(&|name| proof.clip_slot_for_name(name)))
            }
            None => project.placed_clip_slot(row, slot, None),
        }
    }

    pub(crate) fn installed_warnings(&self) -> Option<Vec<Issue>> {
        let snapshot = self.snapshot.as_ref()?;
        let diagnostics = snapshot.validation.as_ref()?.diagnostics(&snapshot.reader);
        Candidate::report_warnings(diagnostics, snapshot.reader.text()).ok()
    }

    pub(super) fn installed_warnings_for(&self, source: &str) -> Option<Vec<Issue>> {
        let snapshot = self.snapshot.as_ref()?;
        if std::ptr::eq(snapshot.reader.text(), source) {
            self.installed_warnings()
        } else {
            None
        }
    }

    pub(crate) fn validated_source(&self, text: &authored::Shared<String>) -> bool {
        self.snapshot.as_ref().is_some_and(|snapshot| {
            snapshot.validation.is_some()
                && authored::Shared::ptr_eq(&snapshot.reader.shared_text(), text)
        })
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
        self.edit = None;
    }

    pub(super) fn edit_from(&self, previous: &Self) -> Option<(Owner, &[SourceEdit])> {
        let edit = self.scoped_edit_from(previous)?;
        let EditScope::Owner(owner) = edit.scope else {
            return None;
        };
        Some((owner, edit.ranges.as_deref()?))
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

    fn scoped_edit_from(&self, previous: &Self) -> Option<&ScopedEdit> {
        let edit = self.edit.as_ref()?;
        previous
            .snapshot
            .as_ref()
            .filter(|snapshot| edit.previous.as_ptr() == Arc::as_ptr(snapshot))
            .map(|_| edit)
    }

    pub(super) fn same_content_from(&self, previous: &Self) -> Option<bool> {
        Some(self.scoped_edit_from(previous)?.unchanged)
    }

    fn retains_playback_from(&self, previous: &Self) -> bool {
        self.scoped_edit_from(previous)
            .is_some_and(|edit| edit.retains_playback)
    }
}

use authored::EditOwner as Owner;

impl super::ClipDocument {
    /// Count uses for a slot admitted by this document's exact reader.
    pub(crate) fn indexed_clip_uses(&self, slot: authored::DefinitionSlot) -> Option<usize> {
        let authored::DefinitionSlot::TopLevel { id, .. } = slot else {
            slot.get(&self.project)?;
            return Some(1);
        };
        Some(super::inspection::clip_uses_in_rows(
            self.indexed_clip_use_rows(slot)?,
            id,
        ))
    }

    pub(crate) fn indexed_clip_use_rows(
        &self,
        slot: authored::DefinitionSlot,
    ) -> Option<impl Iterator<Item = &authored::TrackRow>> {
        let snapshot = self.session.as_ref()?.snapshot.as_ref()?;
        slot.get(&self.project)?;
        let authored::DefinitionSlot::TopLevel { index, .. } = slot else {
            return None;
        };
        let rows = snapshot.integrity.as_ref()?.referencing_rows(index)?;
        let tracks = &self.project.tracks;
        if rows.last().is_some_and(|&row| row >= tracks.len()) {
            return None;
        }
        Some(rows.into_iter().map(|row| tracks[row].as_ref()))
    }

    pub(super) fn retains_playback_from(&self, previous: &Self) -> bool {
        self.session
            .as_ref()
            .zip(previous.session.as_ref())
            .is_some_and(|(current, previous)| current.retains_playback_from(previous))
    }

    pub(crate) fn local_edit_from(&self, previous: &Self) -> Option<(Owner, &[SourceEdit])> {
        self.session.as_ref()?.edit_from(previous.session.as_ref()?)
    }

    pub(super) fn isolation_edit_from(
        &self,
        previous: &Self,
    ) -> Option<(authored::IsolationReadback, &[SourceEdit])> {
        let edit = self
            .session
            .as_ref()?
            .scoped_edit_from(previous.session.as_ref()?)?;
        let EditScope::Isolation(scope) = edit.scope else {
            return None;
        };
        Some((scope, edit.ranges.as_deref()?))
    }

    pub(crate) fn local_changes_from(&self, previous: &Self) -> Option<oc_dsl::change::ChangeSet> {
        // Undo to a batch base restores the original reader. The displaced
        // reader may be its direct local successor.
        let (owner, _) = self
            .local_edit_from(previous)
            .or_else(|| previous.local_edit_from(self))?;
        previous
            .integrity()?
            .describe(&previous.project, &self.project, owner)
    }

    pub(crate) fn changes_from(&self, previous: &Self) -> Option<oc_dsl::change::ChangeSet> {
        let changes = self
            .local_changes_from(previous)
            .unwrap_or_else(|| super::changes(&previous.project, &self.project));
        (!changes.is_empty()).then_some(changes)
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
    /// Verify source for an admitted isolation edit. The DSL operation retains
    /// the old declarations except one row and appends its new definitions.
    pub(crate) fn from_isolated_splice(
        project: authored::Project,
        previous: &ClipSession,
        text: String,
        edit: authored::IsolationReadback,
        isolated: &authored::ops::IsolatedPlacement,
    ) -> Result<Self, Issue> {
        let source_issue = || {
            Issue::refusal(
                "authored.roundtrip",
                "Cannot verify the isolated placement against the changed source.",
            )
        };
        let old = previous.snapshot.as_ref().ok_or_else(source_issue)?;
        let reader = old
            .reader
            .refresh_isolation(text, edit)
            .ok_or_else(source_issue)?;
        let row_before = old
            .reader
            .owner_range(Owner::Track(edit.row))
            .ok_or_else(source_issue)?;
        let old_len = old.reader.text().len();
        let tail_after = edit.append_at;
        let row_after_end = tail_after
            .checked_sub(old_len - row_before.end)
            .ok_or_else(source_issue)?;
        let ranges = [
            (row_before.clone(), row_before.start..row_after_end),
            (old_len..old_len, tail_after..reader.text().len()),
        ];
        let parsed = reader.project();
        let first = old.reader.project().clips.len();
        let end = first
            .checked_add(edit.added_clips)
            .ok_or_else(source_issue)?;
        if project.clips.len() != end {
            return Err(source_issue());
        }
        let row = authored::serialize_track(&project, edit.row)?;
        if row != authored::serialize_track(parsed, edit.row)? {
            return Err(source_issue());
        }
        let original = authored::serialize_track(old.reader.project(), edit.row)?.len();
        let mut bytes = old
            .canonical_bytes
            .checked_sub(original)
            .and_then(|len| len.checked_add(row.len()))
            .ok_or_else(source_issue)?;
        for index in first..end {
            let clip = authored::serialize_clip(&project, index)?;
            if clip != authored::serialize_clip(parsed, index)? {
                return Err(source_issue());
            }
            bytes = bytes.checked_add(clip.len() + 1).ok_or_else(source_issue)?;
        }
        if bytes > SourceLimits::default().max_source_bytes() {
            return Err(Issue::refusal("authored.limit", "Source limit exceeded."));
        }
        let validated = old.validation.as_ref().and_then(|proof| {
            let (report, proof) = proof.after_isolation(&old.reader, &reader, edit, isolated)?;
            Some((Self::report_warnings(report, reader.text()), proof))
        });
        let (reader, validation) = if let Some((warnings, proof)) = validated {
            (reader, warnings.map(|warnings| (warnings, Some(proof))))
        } else {
            reader.with_document(Self::validated_reader)
        };
        let (warnings, validation) = validation?;
        let checked = Checked::from_isolation(project, previous, isolated)
            .or_else(|project| Checked::new(*project))
            .map_err(|_| {
                Issue::refusal(
                    "authored.identity",
                    "Cannot verify identities in the isolated placement.",
                )
            })?;
        let mut next = Self::prepare_checked(
            Ok(checked.validated().reusing(Some(previous))),
            reader.shared_text(),
            warnings,
        );
        let mut snapshot = Snapshot::new(reader, bytes, validation);
        snapshot.integrity = old.integrity.as_ref().and_then(|proof| {
            proof.revise_isolation(&next.document.project, &old.reader, &snapshot.reader, edit)
        });
        next.retain_snapshot(Some(snapshot));
        if let Some(session) = &mut next.document.session {
            session.edit = Some(ScopedEdit {
                previous: Arc::downgrade(old),
                scope: EditScope::Isolation(edit),
                ranges: Some(Arc::from(ranges)),
                unchanged: false,
                retains_playback: false,
            });
        }
        Ok(next)
    }

    pub(crate) fn from_pair_deferred(
        staged: Deferred<'_>,
        previous: &ClipSession,
        changes: Vec<(std::ops::Range<usize>, String)>,
    ) -> Option<Result<Self, Issue>> {
        let [remove, insert] = changes.as_slice() else {
            return None;
        };
        let (from, to) = staged.transfer_slots()?;
        Self::from_transfer(
            StagedEdit::Gesture(staged),
            previous,
            from,
            to,
            [(remove.0.clone(), &remove.1), (insert.0.clone(), &insert.1)],
        )
    }

    fn from_transfer(
        staged: StagedEdit<'_>,
        previous: &ClipSession,
        from: (usize, usize),
        to: (usize, usize),
        mut changes: [(std::ops::Range<usize>, &str); 2],
    ) -> Option<Result<Self, Issue>> {
        let old = &previous.snapshot.as_ref()?.reader;
        // History uses byte order. The reader always applies removal first.
        let from_first = old.owner_range(Owner::Track(from.0))?.start
            < old.owner_range(Owner::Track(to.0))?.start;
        if (changes[0].0.start < changes[1].0.start) != from_first {
            changes.swap(0, 1);
        }
        let reader = old.refresh_track_move(from, to, changes)?;
        let (a, b) = (from.0.min(to.0), from.0.max(to.0));
        let mut ranges = [reader.track_change(a)?, reader.track_change(b)?];
        ranges.sort_by_key(|(old, new)| (old.start, new.start));
        Self::finish_local(
            staged,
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
        if let Some(delta::ScopedHint {
            owner: Owner::Tracks(a, b),
            ranges,
            ..
        }) = &hint
        {
            if let Some(session) = &current.session
                && let [first, second] = ranges.as_slice()
                && let Some(left) = source.get(first.1.clone())
                && let Some(right) = source.get(second.1.clone())
                && let Ok(mut checked) =
                    Checked::from_subtree(project.clone(), session, Owner::Tracks(*a, *b))
            {
                delta::check_watermark(checked.last_id())?;
                if let Some((from, to)) = checked.track_move_slots(session, *a, *b)
                    && let Some(next) = Self::from_transfer(
                        StagedEdit::Replay {
                            checked,
                            document: current,
                            source: &source,
                        },
                        session,
                        from,
                        to,
                        [(first.0.clone(), left), (second.0.clone(), right)],
                    )
                {
                    return next.map_err(|issue| issue.message);
                }
            }
            return super::history::prepare_step(
                current,
                text,
                project,
                source.into_complete(text),
            );
        }
        if let Some(delta::ScopedHint {
            owner,
            ranges,
            placement_slot,
        }) = hint
            && let Some(session) = &current.session
            && let (Some(first), Some(last)) = (ranges.first(), ranges.last())
            && let Some(fragment) = source.get(first.1.start..last.1.end)
        {
            let slot = placement_slot.or_else(|| match owner {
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
            });
            let patch = SourcePatch {
                old: first.0.start..last.0.end,
                replacement: fragment.to_owned(),
                ranges,
            };
            let checked = Self::checked_replay(project.clone(), session, owner)?;
            if let Some(next) = Self::from_patch(
                StagedEdit::Replay {
                    checked,
                    document: current,
                    source: &source,
                },
                session,
                &patch,
                owner,
                slot,
            ) {
                return next.map_err(|issue| issue.message);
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
                snapshot.integrity = snapshot
                    .integrity
                    .or_else(|| delta::Proof::new(&self.document.project, &snapshot.reader));
                Arc::new(snapshot)
            });
        }
        self.refresh_placement_fields();
    }

    /// Local edits and formatting-only rebinds retain identity but replace the byte map.
    pub(super) fn refresh_placement_fields(&mut self) {
        if let Some(gap) = &mut self.document.playback_gap
            && !gap.placements.is_empty()
        {
            let Some(snapshot) = self
                .document
                .session
                .as_ref()
                .and_then(|s| s.snapshot.as_ref())
            else {
                gap.placement_fields.clear();
                return;
            };
            let reader = &snapshot.reader;
            let rows: std::collections::BTreeMap<_, _> = self
                .document
                .project
                .tracks
                .iter()
                .enumerate()
                .map(|(index, row)| (row.id, index))
                .collect();
            gap.placement_fields = gap
                .placements
                .iter()
                .flat_map(|item| {
                    let line = rows.get(&item.row_id).and_then(|&index| {
                        let row = &self.document.project.tracks[index];
                        let slot = row
                            .placements
                            .iter()
                            .position(|p| p.id == item.placement_id)?;
                        let source = reader.project().tracks.get(index)?.placements.get(slot)?;
                        reader.line_span(source.id.0)
                    });
                    item.fields.iter().filter_map(move |&field| {
                        let span = field.span(reader.text(), line?)?;
                        Some(super::PlacementFieldLocation {
                            placement_id: item.placement_id,
                            field,
                            start: span.start(),
                            end: span.end(),
                        })
                    })
                })
                .collect();
        }
    }

    /// Typed editor and tool actions describe the changed declaration and
    /// exact byte spans. The candidate owns verification and publication.
    pub(crate) fn from_subtree(
        project: &authored::Project,
        previous: &ClipSession,
        patch: &SourcePatch,
        owner: Owner,
        slot: Option<usize>,
    ) -> Option<Result<Self, Issue>> {
        let checked = match Checked::from_subtree(project.clone(), previous, owner) {
            Ok(checked) => checked,
            // New local IDs can require a full watermark walk. A change in
            // bus topology or a row transfer needs the structural path.
            Err(project) if matches!(owner, Owner::Clip(_) | Owner::Track(_)) => {
                Checked::new(*project).ok()?
            }
            Err(_) => return None,
        };
        Self::from_patch(
            StagedEdit::Source {
                checked,
                document: None,
            },
            previous,
            patch,
            owner,
            slot,
        )
    }

    #[cfg(test)]
    pub(crate) fn from_local_track(
        project: &authored::Project,
        previous: &ClipSession,
        source: String,
        index: usize,
    ) -> Option<Self> {
        let reader = previous.snapshot.as_ref()?.reader.refresh(&source)?;
        Self::finish_local(
            StagedEdit::Source {
                checked: Checked::new(project.clone()).ok()?,
                document: None,
            },
            previous,
            reader,
            Owner::Track(index),
            None,
            None,
        )?
        .ok()
    }

    pub(crate) fn from_local_deferred(
        staged: Deferred<'_>,
        previous: &ClipSession,
        patch: &SourcePatch,
        index: usize,
        slot: Option<usize>,
    ) -> Option<Result<Self, Issue>> {
        Self::from_patch(
            StagedEdit::Gesture(staged),
            previous,
            patch,
            Owner::Track(index),
            slot,
        )
    }

    fn from_patch(
        staged: StagedEdit<'_>,
        previous: &ClipSession,
        patch: &SourcePatch,
        owner: Owner,
        slot: Option<usize>,
    ) -> Option<Result<Self, Issue>> {
        let reader = patch.refresh(&previous.snapshot.as_ref()?.reader)?;
        Self::finish_local(staged, previous, reader, owner, slot, Some(&patch.ranges))
    }

    pub(super) fn replay_local(
        current: &super::ClipDocument,
        text: &str,
        project: &authored::Project,
        source: &str,
    ) -> Option<Result<Self, Issue>> {
        let session = current.session.as_ref()?;
        let reader = session.readback(text)?.refresh(source)?;
        let owner = reader.refreshed_owner()?;
        let ranges = [reader.refreshed_range()?];
        let checked = Self::checked_replay(project.clone(), session, owner).ok()?;
        Self::finish_local(
            StagedEdit::Source {
                checked,
                document: Some(current),
            },
            session,
            reader,
            owner,
            None,
            Some(&ranges),
        )
    }

    fn checked_replay(
        project: authored::Project,
        session: &ClipSession,
        owner: Owner,
    ) -> Result<Checked, String> {
        let checked = Checked::from_subtree(project, session, owner)
            .or_else(|project| Checked::new(*project))
            .map_err(|_| "Invalid history project")?;
        delta::check_watermark(checked.last_id())?;
        Ok(checked)
    }

    /// Return `None` when scope cannot be proven. Once the canonical text
    /// matches the typed candidate, propagate its validation result directly.
    pub(super) fn finish_local(
        staged: StagedEdit<'_>,
        previous: &ClipSession,
        reader: authored::OwnedEditSession,
        owner: Owner,
        slot: Option<usize>,
        ranges: Option<&[SourceEdit]>,
    ) -> Option<Result<Self, Issue>> {
        let old = previous.snapshot.as_ref()?;
        let canonical =
            ScopedCanonicalEdit::verify(&old.reader, &reader, staged.checked(), previous, owner)?;
        let bytes = canonical.canonical_len(old.canonical_bytes)?;
        if bytes > SourceLimits::default().max_source_bytes() {
            return None;
        }
        let document = match &staged {
            StagedEdit::Source { document, .. } => *document,
            StagedEdit::Replay { document, .. } => Some(*document),
            StagedEdit::Gesture(_) => None,
        };
        let base = document.filter(|document| {
            document
                .session
                .as_ref()
                .is_some_and(|session| std::ptr::eq(session, previous))
        });
        let retained = base.filter(|document| canonical.retains_owner(&document.project));
        let validated = old.validation.as_ref().and_then(|proof| {
            let (report, proof) = if canonical.equivalent() {
                proof.after_equivalent_source(&canonical)
            } else {
                match owner {
                    Owner::Tracks(a, b) => proof.after_track_move(&old.reader, &reader, a, b),
                    Owner::Track(row) => {
                        proof.after_placement_edit(&old.reader, &reader, row, slot)
                    }
                    Owner::Bus(index) => proof.after_bus_edit(&old.reader, &reader, index),
                    Owner::Clip(index) => proof.after_clip_edit(&old.reader, &reader, index),
                }
            }?;
            Some((Self::report_warnings(report, reader.text()), proof))
        });
        // Scoped clip diagnostics check the edited events and extent. The
        // admitted placement index counts muted and audible references alike.
        let retains_playback = validated.is_some()
            && !canonical.equivalent()
            && matches!(owner, Owner::Clip(index) if previous.clip_user_rows(index) == Some(0))
            && canonical.retains_unplaced_instrument_playback();
        let (reader, result) = if let Some((warnings, proof)) = validated {
            (reader, warnings.map(|warnings| (warnings, Some(proof))))
        } else {
            reader.with_document(Self::validated_reader)
        };
        let (warnings, validation) = match result {
            Ok(readback) => readback,
            Err(issue) => {
                // The source report orders findings by byte position and uses
                // parser IDs. Use the editor's own precedence for gestures.
                if let StagedEdit::Gesture(gesture) = staged
                    && let Err(error) = gesture.validate()
                {
                    return Some(Err(error.into()));
                }
                return Some(Err(issue));
            }
        };
        let replayed_integrity = match &staged {
            StagedEdit::Replay {
                source: super::history::ReplayText::Local(replay),
                ..
            } => old.integrity.as_ref().and_then(|proof| {
                proof.attach_replay(
                    replay,
                    staged.checked().project(),
                    &old.reader,
                    &reader,
                    owner,
                )
            }),
            _ => None,
        };
        let source = reader.shared_text();
        let mut next = if retained.is_some() || retains_playback {
            let document = if let Some(document) = retained {
                let mut document = document.clone();
                document.dormant_hosted_automation =
                    Self::reported_dormant(&document.project, &warnings);
                document
            } else {
                let (project, proof) = staged.into_validated().into_session_reusing(previous);
                let mut document = ClipDocument::new(project, None, &warnings);
                document.session = Some(proof.into());
                document
            };
            Self {
                document,
                score: None,
                source,
                warnings,
                structural_ranges: None,
            }
        } else {
            Self::prepare_checked(
                Ok(staged.into_validated().reusing(Some(previous))),
                source,
                warnings,
            )
        };
        let integrity = replayed_integrity.or_else(|| {
            old.integrity
                .as_ref()
                .and_then(|proof| proof.revise(&next.document.project, &old.reader, &reader, owner))
                .or_else(|| delta::Proof::new(&next.document.project, &reader))
        });
        let session = next.document.session.as_mut().expect("checked project");
        session.snapshot = Some(Arc::new(Snapshot {
            reader,
            canonical_bytes: bytes,
            validation,
            integrity,
            source_sha256: OnceLock::new(),
        }));
        session.edit = Some(ScopedEdit {
            previous: Arc::downgrade(old),
            scope: EditScope::Owner(owner),
            ranges: ranges.map(Arc::from),
            unchanged: retained.is_some(),
            retains_playback: retained.is_some() || retains_playback,
        });
        next.refresh_placement_fields();
        Some(Ok(next))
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

    pub(crate) fn line_span(&self, parser_id: u64) -> Option<oc_dsl::source_map::ByteSpan> {
        let EditText::Indexed(snapshot) = &self.0 else {
            return None;
        };
        snapshot.reader.line_span(parser_id)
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
