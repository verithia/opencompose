//! Stage typed placement edits against the installed source.
use super::{
    Candidate, ClipSession, Issue,
    splice::{self, missing_source_owner, mute_patch},
};
use oc_dsl::authored::{
    self, EditOwner, PlacementId,
    ops::{Edit, Editor, Scope},
};

#[cfg(test)]
mod tests;
#[cfg(test)]
mod track_move_tests;

pub(crate) enum PlacementOperation {
    Gesture(Edit),
    Mute { id: PlacementId, muted: bool },
}

/// An unchanged placement has no candidate to lower, install or journal.
pub(crate) enum PlacementEdit {
    Prepared(Box<Candidate>),
    Unchanged(Vec<Issue>),
}

impl PlacementEdit {
    fn prepared(next: Candidate) -> Self {
        Self::Prepared(Box::new(next))
    }

    #[cfg(test)]
    pub(crate) fn into_candidate(self) -> Candidate {
        match self {
            Self::Prepared(next) => *next,
            Self::Unchanged(_) => panic!("expected a changed placement"),
        }
    }
}

impl PlacementOperation {
    /// Stage against the installed document, reusing its identity walk.
    pub(crate) fn stage(
        self,
        project: authored::Project,
        session: Option<&ClipSession>,
        source: &str,
    ) -> Result<PlacementEdit, Issue> {
        self.stage_with::<Deferred>(project, session, source)
    }

    pub(crate) fn stage_with<P: PreviewPath>(
        self,
        project: authored::Project,
        session: Option<&ClipSession>,
        source: &str,
    ) -> Result<PlacementEdit, Issue> {
        let op = match self {
            Self::Gesture(op) => op,
            Self::Mute { id, muted } => {
                return stage_placement_mute(
                    project,
                    session.filter(|_| P::LOCAL),
                    source,
                    id,
                    muted,
                    |project, session| {
                        if let Some(warnings) = session.and_then(ClipSession::installed_warnings) {
                            return Ok(PlacementEdit::Unchanged(warnings));
                        }
                        Candidate::from_splice(project, source.to_owned())
                            .map(PlacementEdit::prepared)
                    },
                )
                .map_err(|error| match error {
                    PlacementMuteError::Missing => missing_source_owner(),
                    PlacementMuteError::Revision => {
                        Issue::refusal("clip.operation", "Placement revision overflow.")
                    }
                    PlacementMuteError::Edit(issue) => issue,
                });
            }
        };
        let id = match &op {
            Edit::Move {
                id,
                scope: Scope::Single,
                ..
            }
            | Edit::TrimBoundary { id, .. }
            | Edit::MakeClipUnique { id, .. }
            | Edit::Split { id, .. }
            | Edit::Duplicate {
                id,
                scope: Scope::Single,
                ..
            } => *id,
            _ => return Err(unsupported_placement_edit()),
        };
        let proof = session.map(|session| &**session);
        let editor = Editor::with_proof(project, 1, proof).map_err(Issue::from)?;
        let mut gesture = editor.begin();
        gesture.push(op).map_err(Issue::from)?;
        let op = gesture
            .single_edit()
            .ok_or_else(unsupported_placement_edit)?;
        if let Edit::Move { to, start, .. } = op
            && let Some((row, slot)) = ClipSession::placement_slot(session, editor.project(), id)
            && let Some(track) = editor
                .project()
                .tracks
                .get(row)
                .filter(|track| track.id == *to)
            && let Some(placement) = track
                .placements
                .get(slot)
                .filter(|placement| placement.id == id)
            && let Some(clock) = editor.project().prepared_clock()
            && let Ok(span) = clock.placement_span(placement)
            && clock
                .project_position(start)
                .is_ok_and(|target| target == span.start)
        {
            let warnings = match session
                .filter(|_| editor.has_bound_proof())
                .and_then(|session| session.installed_warnings_for(source))
            {
                Some(warnings) => warnings,
                None => Candidate::validated_reader(&authored::parse_document(source)?)?.0,
            };
            return Ok(PlacementEdit::Unchanged(warnings));
        }
        if P::LOCAL
            && !matches!(op, Edit::MakeClipUnique { .. })
            && let Some(session) = session
            && let Some(next) = local_placement(op, &editor, &gesture, session, source, id)
        {
            return next.map(PlacementEdit::prepared);
        }
        let index = |doc: &authored::Project| {
            doc.tracks
                .iter()
                .flat_map(|row| &row.placements)
                .position(|placement| placement.id == id)
                .ok_or_else(missing_source_owner)
        };
        P::preview(&editor, &gesture, proof, |next, canonical| {
            if matches!(op, Edit::Split { .. } | Edit::Duplicate { .. }) {
                let (row, slot) = ClipSession::placement_slot(session, editor.project(), id)
                    .ok_or_else(missing_source_owner)?;
                let anchor = insertion_anchor(op, editor.project(), row, slot);
                return Ok(splice::grow_placement(
                    source,
                    None,
                    editor.project(),
                    next,
                    row,
                    anchor,
                )?
                .render(source));
            }
            if matches!(op, Edit::MakeClipUnique { .. }) {
                let (row, slot) = ClipSession::placement_slot(session, editor.project(), id)
                    .ok_or_else(missing_source_owner)?;
                let old = match session
                    .and_then(|s| s.readback(source))
                    .and_then(|r| r.document(source))
                {
                    Some(doc) => doc,
                    None => authored::parse_document(source)?,
                };
                return splice::make_unique(&old, canonical, row, slot);
            }
            // Resolve source ordinals after the typed operation accepts the target.
            let before = index(editor.project())?;
            match op {
                Edit::Move { .. } => {
                    splice::move_placement(source, canonical, before, index(next)?)
                }
                Edit::TrimBoundary { .. } => {
                    splice::trim_placement(source, editor.project(), canonical, before)
                }
                _ => Err(unsupported_placement_edit()),
            }
        })
        .map(PlacementEdit::prepared)
    }
}

fn unsupported_placement_edit() -> Issue {
    Issue::refusal("clip.operation", "Unsupported placement edit.")
}

fn insertion_anchor(op: &Edit, project: &authored::Project, row: usize, slot: usize) -> usize {
    if matches!(op, Edit::Duplicate { .. }) {
        // The source placement was resolved in this row, so it is nonempty.
        project.tracks[row].placements.len() - 1
    } else {
        slot
    }
}

fn local_placement(
    op: &Edit,
    editor: &Editor,
    gesture: &authored::ops::Gesture,
    session: &ClipSession,
    source: &str,
    id: PlacementId,
) -> Option<Result<Candidate, Issue>> {
    let original = editor.project();
    let readback = session.readback(source)?;
    let (row, slot) = ClipSession::placement_slot(Some(session), original, id)?;
    let before = &original.tracks[row].placements[slot];
    let staged = match editor.defer_placement(gesture, session, row, slot) {
        Ok(staged) => staged?,
        Err(error) => return Some(Err(error.into())),
    };
    let next = staged.project();
    if matches!(op, Edit::Split { .. } | Edit::Duplicate { .. }) {
        let anchor = insertion_anchor(op, original, row, slot);
        let patch =
            splice::grow_placement(source, Some(readback), original, next, row, anchor).ok()?;
        return Candidate::from_local_deferred(staged, session, &patch, row, None);
    }
    if let Some((from, (destination, slot))) = staged.transfer_slots() {
        let after = next.tracks.get(destination)?.placements.get(slot)?;
        let changes =
            splice::move_local_placement(readback, from, destination, next, after).ok()?;
        return Candidate::from_pair_deferred(staged, session, changes);
    }
    let after = next.tracks.get(row)?.placements.get(slot)?;
    if after.id != before.id {
        return None;
    }
    let header = readback.placement_header(row, slot)?;
    let text = splice::edit_local_placement(
        source,
        &header,
        before,
        after,
        next,
        matches!(op, Edit::TrimBoundary { .. }),
    )
    .ok()?;
    Candidate::from_local_deferred(staged, session, &text, row, Some(slot))
}

pub(crate) enum PlacementMuteError {
    Missing,
    Revision,
    Edit(Issue),
}

/// Stage a mute and hand an unchanged project back to the caller for its response.
pub(crate) fn stage_placement_mute(
    mut project: authored::Project,
    session: Option<&ClipSession>,
    source: &str,
    id: PlacementId,
    muted: bool,
    unchanged: impl FnOnce(authored::Project, Option<&ClipSession>) -> Result<PlacementEdit, Issue>,
) -> Result<PlacementEdit, PlacementMuteError> {
    let local = session.and_then(|session| {
        let reader = session.readback(source)?;
        session.last_id_for(&project)?;
        Some((session, reader))
    });
    let admitted = local.map(|(session, _)| session);
    let (row, slot) =
        ClipSession::placement_slot(admitted, &project, id).ok_or(PlacementMuteError::Missing)?;
    if project.tracks[row].placements[slot].muted == muted {
        return unchanged(project, admitted).map_err(PlacementMuteError::Edit);
    }

    let revision = project
        .revision
        .checked_add(1)
        .ok_or(PlacementMuteError::Revision)?;
    let patch = mute_patch(source, local.map(|(_, reader)| reader), row, slot, muted)
        .map_err(PlacementMuteError::Edit)?;
    project.tracks[row].make_mut().placements[slot].muted = muted;
    project.revision = revision;
    if let Some(session) = admitted
        && let Some(next) =
            Candidate::from_subtree(&project, session, &patch, EditOwner::Track(row), Some(slot))
    {
        return next
            .map(PlacementEdit::prepared)
            .map_err(PlacementMuteError::Edit);
    }
    Candidate::from_splice_reusing(
        project,
        admitted.map(|session| &**session),
        patch.render(source),
    )
    .map(PlacementEdit::prepared)
    .map_err(PlacementMuteError::Edit)
}

/// How a typed gesture becomes a checked candidate.
pub(crate) trait PreviewPath {
    const LOCAL: bool = false;
    fn preview(
        editor: &Editor,
        gesture: &authored::ops::Gesture,
        previous: Option<&authored::SessionProof>,
        edit: impl FnOnce(&authored::Project, &authored::Document<'_>) -> Result<String, Issue>,
    ) -> Result<Candidate, Issue>;
}

/// Validate the reopened edit once and defer the editor's validation to refusals.
struct Deferred;

impl PreviewPath for Deferred {
    const LOCAL: bool = true;

    fn preview(
        editor: &Editor,
        gesture: &authored::ops::Gesture,
        previous: Option<&authored::SessionProof>,
        edit: impl FnOnce(&authored::Project, &authored::Document<'_>) -> Result<String, Issue>,
    ) -> Result<Candidate, Issue> {
        Candidate::from_preview(editor, gesture, previous, edit)
    }
}

/// The complete editor path that validates before and after reopening.
#[cfg(test)]
pub(crate) struct Reference;

#[cfg(test)]
impl PreviewPath for Reference {
    fn preview(
        editor: &Editor,
        gesture: &authored::ops::Gesture,
        _: Option<&authored::SessionProof>,
        edit: impl FnOnce(&authored::Project, &authored::Document<'_>) -> Result<String, Issue>,
    ) -> Result<Candidate, Issue> {
        Candidate::from_preview_reference(editor, gesture, edit)
    }
}

impl Candidate {
    /// Desktop gestures and agent transfers publish through the same indexed splice.
    pub(crate) fn from_arrangement(
        base: &authored::Project,
        session: &ClipSession,
        source: &str,
        plan: authored::ops::ArrangementPlan,
    ) -> Result<Self, Issue> {
        let reader = session.readback(source).ok_or_else(missing_source_owner)?;
        let edits = splice::arrangement_patches(reader, base, &plan)?;
        if edits.is_empty() {
            return Err(missing_source_owner());
        }
        let (readback, ranges) =
            splice::batch_readback_with_ranges(source, Some(reader), edits, |_, _| {})?;
        let mut candidate = Self::from_splice_readback(plan.project, Some(session), readback)?;
        candidate.retain_structural_ranges(Some(reader), ranges);
        Ok(candidate)
    }
}
