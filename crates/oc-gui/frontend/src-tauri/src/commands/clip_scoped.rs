//! One revision-bound publication for an optional isolation and its content edit.
use super::{
    clip_reply::EditReply,
    shared::{project_root, run_blocking},
};
use crate::state::{
    AppState, AppStateInner, UndoEdit, UndoScope,
    clip_document::{Candidate, ClipSession, Issue, PlaybackGap},
};
use oc_dsl::authored::{
    ClipContent, ClipDefinition, ClipId, DefinitionSlot, EditOwner, MaterializedClip,
    PlacedContent, PlacementId, Project, SessionProof, Shared, TrackRow,
    ops::{Edit, EditError, Editor},
    parse_document, serialize_clip, serialize_placement,
};
use serde::Deserialize;
use std::{collections::BTreeSet, ops::Range, path::Path};

pub(super) mod pass;
mod splice;
#[cfg(test)]
mod tests;
pub(super) use splice::{EffectSlot, effect_source, preset_reference_source};

#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Scope {
    Linked,
    Occurrence,
    Definition,
}

#[derive(Clone, Copy)]
pub(super) enum Target {
    Placement {
        id: PlacementId,
        clip: Option<ClipId>,
        isolate: bool,
    },
    Definition(ClipId),
}

impl Target {
    pub(super) fn request(
        placement: Option<PlacementId>,
        clip: Option<ClipId>,
        scope: Scope,
    ) -> Result<Self, Issue> {
        match (placement, clip, scope) {
            (None, Some(id), Scope::Definition) => Ok(Self::Definition(id)),
            (Some(id), clip, Scope::Linked | Scope::Occurrence) => Ok(Self::Placement {
                id,
                clip,
                isolate: matches!(scope, Scope::Occurrence),
            }),
            _ => Err(target()),
        }
    }

    pub(super) fn resolve(
        self,
        project: &Project,
        session: Option<&ClipSession>,
    ) -> Result<ResolvedTarget, Issue> {
        let (source, definition, isolate) = match self {
            Self::Definition(id) => {
                let definition = ClipSession::definition_slot(session, project, id)
                    .filter(|slot| matches!(slot, DefinitionSlot::TopLevel { .. }))
                    .ok_or_else(target)?;
                (definition.into(), definition, false)
            }
            Self::Placement { id, clip, isolate } => {
                let (row, slot) =
                    ClipSession::placement_slot(session, project, id).ok_or_else(target)?;
                let definition = ClipSession::placed_clip_slot(session, project, row, slot)
                    .ok_or_else(target)?;
                if clip.is_some_and(|clip| clip != definition.id()) {
                    return Err(target());
                }
                (Source::Placement { row, slot }, definition, isolate)
            }
        };
        Ok(ResolvedTarget {
            source,
            definition,
            isolate,
        })
    }
}

pub(super) struct ResolvedTarget {
    source: Source,
    pub(super) definition: DefinitionSlot,
    isolate: bool,
}

struct Isolation {
    index: usize,
    id: PlacementId,
}

impl ResolvedTarget {
    fn isolation(&self, project: &Project, session: Option<&ClipSession>) -> Option<Isolation> {
        let Source::Placement { row, slot } = self.source else {
            return None;
        };
        let DefinitionSlot::TopLevel { index, .. } = self.definition else {
            return None;
        };
        if !self.isolate {
            return None;
        }
        let id = project.tracks[row].placements[slot].id;
        shares_definition(project, session, self.definition, row, id)
            .then_some(Isolation { index, id })
    }

    pub(super) fn requires_isolation(
        &self,
        project: &Project,
        session: Option<&ClipSession>,
    ) -> bool {
        self.isolation(project, session).is_some()
    }
}

pub(super) use super::shared::DocumentBase as Base;

pub(super) fn publication(message: String) -> Issue {
    Issue::refusal("clip.publication", message)
}

pub(super) fn target() -> Issue {
    Issue::refusal(
        "clip.target",
        "Choose a compatible clip, instrument and event.",
    )
}

pub(super) fn operation(error: EditError) -> Issue {
    match error {
        EditError::Validation(f) => Issue::from(*f),
        EditError::Source(d) => Issue::from(*d),
        other => Issue::refusal("clip.operation", other.to_string()),
    }
}

impl Base {
    pub(super) fn check(self, inner: &AppStateInner) -> Result<(), Issue> {
        if !self.matches(inner) {
            return Err(Issue::refusal(
                "clip.stale",
                "The project changed. Select the clip again.",
            ));
        }
        inner.refuse_in_transaction().map_err(publication)?;
        inner.refuse_in_preview().map_err(publication)
    }

    pub(super) fn publish(
        self,
        inner: &mut AppStateInner,
        next: Option<Candidate>,
        label: &str,
    ) -> Result<EditReply, Issue> {
        self.publish_if(inner, next, label, PartialEq::eq)
    }

    pub(super) fn publish_if(
        self,
        inner: &mut AppStateInner,
        next: Option<Candidate>,
        label: &str,
        same_gap: impl FnOnce(&PlaybackGap, &PlaybackGap) -> bool,
    ) -> Result<EditReply, Issue> {
        self.check(inner)?;
        let base = Self::capture(inner);
        let previous = if let Some(next) = next {
            inner.commit_playable_clip(
                next,
                UndoEdit::new(label, UndoScope::Project),
                self.revision,
                None,
                same_gap,
            )?
        } else {
            None
        };
        Ok(EditReply::published(base, previous.as_ref(), inner))
    }
}

pub(super) struct Ids {
    pub original: ClipId,
    last: u64,
    definitions: Option<(DefinitionSlot, DefinitionSlot)>,
}

impl Ids {
    pub(super) fn for_project(
        project: &Project,
        original: ClipId,
        session: Option<&SessionProof>,
    ) -> Result<Self, Issue> {
        Ok(Self {
            original,
            last: project
                .checked_last_id_with(session)
                .map_err(|_| target())?,
            definitions: None,
        })
    }

    pub(super) fn original_definition<'a>(
        &self,
        project: &'a Project,
    ) -> Result<&'a ClipDefinition, Issue> {
        let (original, _) = self.definitions.ok_or_else(target)?;
        original
            .get(project)
            .map(|clip| clip.as_ref())
            .ok_or_else(target)
    }

    pub(super) fn selected_definition_slot(&self) -> Result<DefinitionSlot, Issue> {
        self.definitions
            .map(|(_, selected)| selected)
            .ok_or_else(target)
    }

    pub(super) fn selected_definition<'a>(
        &self,
        project: &'a Project,
    ) -> Result<&'a ClipDefinition, Issue> {
        self.selected_definition_slot()?
            .get(project)
            .map(|clip| clip.as_ref())
            .ok_or_else(target)
    }

    /// Writing copies only this definition, and its row for an inline clip.
    pub(super) fn selected_definition_mut<'a>(
        &self,
        project: &'a mut Project,
        id: ClipId,
    ) -> Result<&'a mut ClipDefinition, Issue> {
        let selected = self.selected_definition_slot()?;
        if selected.id() != id {
            return Err(target());
        }
        selected.get_mut(project).ok_or_else(target)
    }

    pub fn next(&mut self) -> Result<u64, Issue> {
        self.last = self
            .last
            .checked_add(1)
            .filter(|id| *id < (1 << 53))
            .ok_or_else(|| Issue::refusal("clip.limit", "No clip identities remain."))?;
        Ok(self.last)
    }
}

/// Writing copies only this definition, and its row for an inline clip.
pub(super) fn definition(project: &mut Project, id: ClipId) -> Result<&mut ClipDefinition, Issue> {
    project.definition_mut(id).ok_or_else(target)
}

pub(super) struct Prepared {
    pub project: Project,
    pub selected: ClipId,
    pub ids: Ids,
    pub source: Source,
}

#[derive(Clone, Copy)]
pub(super) enum Source {
    Placement { row: usize, slot: usize },
    Definition(usize),
}

impl Source {
    fn clip(self, project: &Project) -> Option<&Shared<ClipDefinition>> {
        match self {
            Self::Definition(index) => project.clips.get(index),
            Self::Placement { row, slot } => {
                project.placed_clip_slot(row, slot, None)?.get(project)
            }
        }
    }
}

impl From<DefinitionSlot> for Source {
    fn from(slot: DefinitionSlot) -> Self {
        match slot {
            DefinitionSlot::TopLevel { index, .. } => Self::Definition(index),
            DefinitionSlot::Inline { row, slot, .. } => Self::Placement { row, slot },
        }
    }
}

pub(super) fn prepare(
    project: Project,
    session: Option<&ClipSession>,
    selection: Target,
) -> Result<Prepared, Issue> {
    prepare_with(project, session, selection, |_, _| Ok(())).map(|(prepared, ())| prepared)
}

fn shares_definition(
    project: &Project,
    session: Option<&ClipSession>,
    definition: DefinitionSlot,
    row: usize,
    id: PlacementId,
) -> bool {
    let DefinitionSlot::TopLevel {
        index,
        id: original,
    } = definition
    else {
        return false;
    };
    let shares = |track: &TrackRow| {
        track.placements.iter().any(|p| {
            p.id != id
                && matches!(&p.content, PlacedContent::Shared(other) if other.id == Some(original))
        })
    };
    match session.and_then(|session| session.clip_user_rows(index)) {
        Some(rows) => rows > 1 || shares(&project.tracks[row]),
        None => project.tracks.iter().any(|track| shares(track)),
    }
}

pub(super) fn prepare_with<T>(
    mut project: Project,
    session: Option<&ClipSession>,
    selection: Target,
    preflight: impl FnOnce(&Project, &ClipDefinition) -> Result<T, Issue>,
) -> Result<(Prepared, T), Issue> {
    let mut last = session.and_then(|session| session.last_id_for(&project));
    let indexed = session.filter(|_| last.is_some());
    let resolved = selection.resolve(&project, indexed)?;
    let definition = resolved.definition;
    let admitted = preflight(&project, definition.get(&project).ok_or_else(target)?)?;
    let original = definition.id();
    let mut selected = definition;
    if let Some(Isolation { index, id }) = resolved.isolation(&project, indexed) {
        let names: BTreeSet<_> = project.definitions().map(|c| c.name.as_str()).collect();
        let stem = format!("{}_{}", project.clips[index].name, id.0);
        let name = (0..=names.len())
            .map(|n| {
                if n == 0 {
                    stem.clone()
                } else {
                    format!("{stem}_{n}")
                }
            })
            .find(|name| !names.contains(name.as_str()))
            .ok_or_else(target)?;
        let editor = Editor::with_proof(project, 1, indexed.map(|s| &**s)).map_err(operation)?;
        let mut gesture = editor.begin();
        gesture
            .push(Edit::MakeClipUnique { id, name })
            .map_err(operation)?;
        project = editor.preview(&gesture).map_err(operation)?;
        let index = project.clips.len().checked_sub(1).ok_or_else(target)?;
        selected = DefinitionSlot::TopLevel {
            index,
            id: project.clips[index].id,
        };
        last = None;
    }
    // An isolated copy has new declarations, so the proof no longer covers it.
    let last = match last {
        Some(last) => last,
        None => project.checked_last_id().map_err(|_| target())?,
    };
    Ok((
        Prepared {
            project,
            selected: selected.id(),
            ids: Ids {
                original,
                last,
                definitions: Some((definition, selected)),
            },
            source: resolved.source,
        },
        admitted,
    ))
}

#[derive(Default)]
pub(crate) struct BatchPatches {
    pub edits: Vec<(Range<usize>, String)>,
    pub added: Option<MaterializedClip>,
    pub warnings: Vec<Issue>,
}

/// Prepare one content transform against the original batch source.
pub(in crate::commands) fn batch_patches(
    project: Project,
    session: &ClipSession,
    source: &str,
    clip: ClipId,
    request: Option<pass::Request>,
    apply: impl FnOnce(&mut Project, ClipId, &mut Ids) -> Result<(), Issue>,
) -> Result<BatchPatches, Issue> {
    if let Some(request) = request {
        return pass::batch_patches(project, session, source, clip, request, None, apply);
    }
    let prepared = prepare(project, Some(session), Target::Definition(clip))?;
    batch_content_patches(prepared, session, source, apply)
}

fn batch_content_patches(
    mut prepared: Prepared,
    session: &ClipSession,
    source: &str,
    apply: impl FnOnce(&mut Project, ClipId, &mut Ids) -> Result<(), Issue>,
) -> Result<BatchPatches, Issue> {
    let definition = prepared.ids.selected_definition_slot()?;
    let DefinitionSlot::TopLevel { index, .. } = definition else {
        return Err(target());
    };
    let before = definition
        .get(&prepared.project)
        .ok_or_else(target)?
        .clone();
    apply(&mut prepared.project, prepared.selected, &mut prepared.ids)?;
    let after = definition.get(&prepared.project).ok_or_else(target)?;
    if !before.same_header(after) {
        return Err(target());
    }
    if same_content(&before.content, &after.content) {
        return Ok(BatchPatches::default());
    }
    let changes = splice::Changes::between(&before.content, &after.content)?;
    let reader = session.readback(source).ok_or_else(target)?;
    let canonical = serialize_clip(&prepared.project, index)?;
    let edits = changes.local_patches(
        reader,
        &parse_document(&canonical)?,
        definition.into(),
        Source::Definition(0),
    )?;
    Ok(BatchPatches {
        edits,
        ..BatchPatches::default()
    })
}

pub(super) fn stage(
    project: Project,
    session: Option<&ClipSession>,
    source: &str,
    selection: Target,
    apply: impl FnOnce(&mut Project, ClipId, &mut Ids) -> Result<(), Issue>,
) -> Result<Option<Candidate>, Issue> {
    stage_prepared(
        prepare(project, session, selection)?,
        session,
        source,
        apply,
    )
}

pub(super) fn stage_prepared(
    prepared: Prepared,
    session: Option<&ClipSession>,
    source: &str,
    apply: impl FnOnce(&mut Project, ClipId, &mut Ids) -> Result<(), Issue>,
) -> Result<Option<Candidate>, Issue> {
    let proof = session.map(|session| &**session);
    let Prepared {
        mut project,
        selected,
        mut ids,
        source: selection,
    } = prepared;
    let (_, definition) = ids.definitions.ok_or_else(target)?;
    let before = definition.get(&project).ok_or_else(target)?.clone();
    let preset_count = project.presets.len();
    let bus_count = project.buses.len();
    apply(&mut project, selected, &mut ids)?;
    let same_presets = project.presets.len() == preset_count;
    let after = definition.get(&project).ok_or_else(target)?;
    // Keep equivalent note onsets as structured no-ops. Sample controls
    // expose authored numeric values, including the sign of zero.
    if same_presets && same_content(&before.content, &after.content) {
        return Ok(None);
    }
    let changes = splice::Changes::between(&before.content, &after.content)?;
    // Isolating a shared use can create declarations and retarget references.
    // Keep the selected declaration in place for a scoped source refresh.
    if selected == ids.original
        && same_presets
        && project.buses.len() == bus_count
        && !changes.is_empty()
        && before.same_header(after)
        && let Some(session) = session
        && let Some(candidate) = stage_local_clip(&project, session, source, definition, &changes)
    {
        return candidate.map(Some);
    }
    Candidate::from_edit_reusing(project, proof, |canonical| {
        changes.merge(source, canonical, selection)
    })
    .map(Some)
}

fn same_content(before: &ClipContent, after: &ClipContent) -> bool {
    match (before, after) {
        (ClipContent::Sample(a), ClipContent::Sample(b)) => a.same_spelling(b),
        (a, b) => a == b,
    }
}

fn stage_local_clip(
    project: &Project,
    session: &ClipSession,
    source: &str,
    definition: DefinitionSlot,
    changes: &splice::Changes,
) -> Option<Result<Candidate, Issue>> {
    let readback = session.readback(source)?;
    let (owner, slot) = match definition {
        DefinitionSlot::TopLevel { index, .. } => (EditOwner::Clip(index), None),
        DefinitionSlot::Inline { row, slot, .. } => (EditOwner::Track(row), Some(slot)),
    };
    if let Some(patch) = changes.replace_points(readback, project, definition) {
        return Candidate::from_subtree(project, session, &patch, owner, slot);
    }
    let (text, scratch) = match definition {
        DefinitionSlot::TopLevel { index, .. } => {
            (serialize_clip(project, index).ok()?, Source::Definition(0))
        }
        DefinitionSlot::Inline { row, slot, .. } => (
            format!(
                "@track row\n{}",
                serialize_placement(project, project.tracks.get(row)?.placements.get(slot)?)
                    .ok()?
            ),
            Source::Placement { row: 0, slot: 0 },
        ),
    };
    let canonical = parse_document(&text).ok()?;
    let patch = changes
        .merge_local(readback, &canonical, definition.into(), scratch)
        .ok()?;
    Candidate::from_subtree(project, session, &patch, owner, slot)
}

pub(super) async fn edit(
    state: &AppState,
    base: Base,
    target: Target,
    label: &'static str,
    apply: impl FnOnce(&mut Project, ClipId, &mut Ids, Option<&Path>) -> Result<(), Issue>
    + Send
    + 'static,
) -> Result<EditReply, Issue> {
    edit_if(state, base, target, label, apply, |_| Ok(())).await
}

pub(super) async fn edit_if<Permit>(
    state: &AppState,
    base: Base,
    selection: Target,
    label: &'static str,
    apply: impl FnOnce(&mut Project, ClipId, &mut Ids, Option<&Path>) -> Result<(), Issue>
    + Send
    + 'static,
    check_dependencies: impl FnOnce(&AppStateInner) -> Result<Permit, Issue>,
) -> Result<EditReply, Issue> {
    edit_staged(
        state,
        base,
        label,
        move |project, session, source, root| {
            stage(project, session, source, selection, |doc, clip, ids| {
                apply(doc, clip, ids, root)
            })
        },
        check_dependencies,
    )
    .await
}

pub(super) async fn edit_staged<Permit>(
    state: &AppState,
    base: Base,
    label: &'static str,
    stage: impl FnOnce(
        Project,
        Option<&ClipSession>,
        &str,
        Option<&Path>,
    ) -> Result<Option<Candidate>, Issue>
    + Send
    + 'static,
    check_dependencies: impl FnOnce(&AppStateInner) -> Result<Permit, Issue>,
) -> Result<EditReply, Issue> {
    let (reply, ()) = edit_staged_with_result(
        state,
        base,
        label,
        move |project, session, source, root| Ok((stage(project, session, source, root)?, ())),
        check_dependencies,
    )
    .await?;
    Ok(reply)
}

pub(super) async fn edit_staged_with_result<Permit, T: Send + 'static>(
    state: &AppState,
    base: Base,
    label: &'static str,
    stage: impl FnOnce(
        Project,
        Option<&ClipSession>,
        &str,
        Option<&Path>,
    ) -> Result<(Option<Candidate>, T), Issue>
    + Send
    + 'static,
    check_dependencies: impl FnOnce(&AppStateInner) -> Result<Permit, Issue>,
) -> Result<(EditReply, T), Issue> {
    let (project, session, source, root) = {
        let inner = state.lock_inner();
        base.check(&inner)?;
        let document = inner.authored.as_ref().ok_or_else(target)?;
        (
            document.project.clone(),
            document.session.clone(),
            crate::state::clip_document::EditSource::capture(&inner),
            project_root(&inner),
        )
    };
    let (next, result) =
        run_blocking(move || Ok(stage(project, session.as_ref(), &source, root.as_deref())))
            .await
            .map_err(publication)??;
    let mut inner = state.lock_inner();
    base.check(&inner)?;
    let _permit = check_dependencies(&inner)?;
    Ok((base.publish(&mut inner, next, label)?, result))
}
