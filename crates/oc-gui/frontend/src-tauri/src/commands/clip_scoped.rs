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
    ClipContent, ClipDefinition, ClipId, InstrumentClip, PlacedContent, PlacementId, Project,
    SessionProof, Shared,
    ops::{Edit, EditError, Editor},
    parse_document, serialize_clip,
};
use serde::Deserialize;
use std::{collections::BTreeSet, path::Path};

mod splice;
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
        })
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

/// The current handle, so a later comparison can see whether an edit wrote it.
fn handle(project: &Project, id: ClipId) -> Result<Shared<ClipDefinition>, Issue> {
    project
        .clips
        .iter()
        .chain(
            project
                .tracks
                .iter()
                .flat_map(|row| &row.placements)
                .filter_map(|p| match &p.content {
                    PlacedContent::Inline(c) => Some(c),
                    _ => None,
                }),
        )
        .find(|c| c.id == id)
        .cloned()
        .ok_or_else(target)
}

pub(super) fn body(project: &mut Project, id: ClipId) -> Result<&mut InstrumentClip, Issue> {
    match &mut definition(project, id)?.content {
        ClipContent::Instrument(body) => Ok(body),
        _ => Err(target()),
    }
}

pub(super) struct Prepared {
    pub project: Project,
    pub selected: ClipId,
    pub ids: Ids,
    pub source: Source,
}

#[derive(Clone, Copy)]
pub(super) enum Source {
    Placement(usize),
    Definition(usize),
}

pub(super) fn prepare(
    mut project: Project,
    session: Option<&SessionProof>,
    selection: Target,
) -> Result<Prepared, Issue> {
    let (id, clip, isolate) = match selection {
        Target::Placement { id, clip, isolate } => (id, clip, isolate),
        Target::Definition(id) => {
            let index = project
                .clips
                .iter()
                .position(|c| c.id == id)
                .ok_or_else(target)?;
            let ids = Ids::for_project(&project, id, session)?;
            return Ok(Prepared {
                project,
                selected: id,
                ids,
                source: Source::Definition(index),
            });
        }
    };
    let index = project
        .tracks
        .iter()
        .flat_map(|row| &row.placements)
        .position(|p| p.id == id)
        .ok_or_else(target)?;
    let mut placements = project.tracks.iter().flat_map(|row| &row.placements);
    let placement = placements.find(|p| p.id == id).ok_or_else(target)?;
    let original = match &placement.content {
        PlacedContent::Inline(c) => c.id,
        PlacedContent::Shared(r) => r.id.ok_or_else(target)?,
    };
    if clip.is_some_and(|clip| clip != original) {
        return Err(target());
    }
    let mut selected = original;
    if isolate
        && let PlacedContent::Shared(r) = &placement.content
        && project.tracks.iter().flat_map(|t| &t.placements).any(|p| {
            p.id != id && matches!(&p.content, PlacedContent::Shared(other) if other.id == r.id)
        })
    {
        let names: BTreeSet<_> = project.definitions().map(|c| c.name.as_str()).collect();
        let stem = format!("{}_{}", r.name, id.0);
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
        let editor = Editor::with_proof(project, 1, session).map_err(operation)?;
        let mut gesture = editor.begin();
        gesture
            .push(Edit::MakeClipUnique { id, name })
            .map_err(operation)?;
        project = editor.preview(&gesture).map_err(operation)?;
        selected = project.clips.last().ok_or_else(target)?.id;
    }
    // An isolated copy has new declarations, so the proof no longer covers it.
    let ids = Ids::for_project(&project, original, session)?;
    Ok(Prepared {
        project,
        selected,
        ids,
        source: Source::Placement(index),
    })
}

pub(super) fn stage(
    project: Project,
    session: Option<&ClipSession>,
    source: &str,
    target: Target,
    apply: impl FnOnce(&mut Project, ClipId, &mut Ids) -> Result<(), Issue>,
) -> Result<Option<Candidate>, Issue> {
    let proof = session.map(|session| &**session);
    let Prepared {
        mut project,
        selected,
        mut ids,
        source: selection,
    } = prepare(project, proof, target)?;
    let before = handle(&project, selected)?;
    let preset_count = project.presets.len();
    apply(&mut project, selected, &mut ids)?;
    let same_presets = project.presets.len() == preset_count;
    let after = handle(&project, selected)?;
    if after.content == before.content && same_presets {
        return Ok(None);
    }
    let changes = splice::Changes::between(&before.content, &after.content)?;
    // Isolating a shared use can create declarations and retarget references.
    // Only an edit that leaves the selected top-level clip in place can
    // splice against the cached source and reparse just that declaration.
    if selected == ids.original
        && changes.is_local()
        && before.name == after.name
        && before.color == after.color
        && before.authored_length == after.authored_length
        && let Some(session) = session
        && let Some(index) = project.clips.iter().position(|clip| clip.id == selected)
        && let Some(candidate) = stage_local_clip(&project, session, source, index, &changes)
    {
        return candidate.map(Some);
    }
    Candidate::from_edit_reusing(project, proof, |canonical| {
        changes.merge(source, canonical, selection)
    })
    .map(Some)
}

fn stage_local_clip(
    project: &Project,
    session: &ClipSession,
    source: &str,
    index: usize,
    changes: &splice::Changes,
) -> Option<Result<Candidate, Issue>> {
    let readback = session.readback(source)?;
    let text = serialize_clip(project, index).ok()?;
    let canonical = parse_document(&text).ok()?;
    let patch = changes.merge_local(readback, &canonical, index).ok()?;
    Candidate::from_subtree(
        project,
        session,
        &patch,
        oc_dsl::authored::EditOwner::Clip(index),
        None,
    )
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
    let next = run_blocking(move || Ok(stage(project, session.as_ref(), &source, root.as_deref())))
        .await
        .map_err(publication)??;
    let mut inner = state.lock_inner();
    base.check(&inner)?;
    let _permit = check_dependencies(&inner)?;
    base.publish(&mut inner, next, label)
}
