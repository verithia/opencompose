//! One revision-bound publication for an optional isolation and its content edit.
use super::shared::{ProjectSnapshot, project_root, run_blocking, snapshot};
use crate::state::{
    AppState, AppStateInner, UndoEdit, UndoScope,
    clip_document::{Candidate, Issue, PlaybackGap},
};
use oc_dsl::authored::{
    ClipContent, ClipDefinition, ClipId, InstrumentClip, PlacedContent, PlacementId, Project,
    ops::{Edit, EditError, Editor},
};
use serde::Deserialize;
use std::{collections::BTreeSet, path::Path};

mod splice;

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

fn operation(error: EditError) -> Issue {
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
    ) -> Result<ProjectSnapshot, Issue> {
        self.publish_if(inner, next, label, PartialEq::eq)
    }

    pub(super) fn publish_if(
        self,
        inner: &mut AppStateInner,
        next: Option<Candidate>,
        label: &str,
        same_gap: impl FnOnce(&PlaybackGap, &PlaybackGap) -> bool,
    ) -> Result<ProjectSnapshot, Issue> {
        self.check(inner)?;
        let patch = match &next {
            Some(candidate) => super::clip_reply::Patch::capture(inner, candidate),
            None => Some(super::clip_reply::Patch::unchanged(inner)),
        };
        if let Some(next) = next {
            inner.commit_playable_clip(
                next,
                UndoEdit::new(label, UndoScope::Project),
                self.revision,
                None,
                same_gap,
            )?;
        }
        Ok(ProjectSnapshot {
            edit_patch: patch,
            ..snapshot(inner)
        })
    }
}

pub(super) struct Ids {
    pub original: ClipId,
    last: u64,
}

impl Ids {
    pub(super) fn for_project(project: &Project, original: ClipId) -> Result<Self, Issue> {
        Ok(Self {
            original,
            last: project.checked_last_id().map_err(|_| target())?,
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

pub(super) fn definition(project: &mut Project, id: ClipId) -> Result<&mut ClipDefinition, Issue> {
    project
        .clips
        .iter_mut()
        .chain(
            project
                .tracks
                .iter_mut()
                .flat_map(|row| &mut row.placements)
                .filter_map(|p| match &mut p.content {
                    PlacedContent::Inline(c) => Some(c.as_mut()),
                    _ => None,
                }),
        )
        .find(|c| c.id == id)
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
    source: Source,
}

#[derive(Clone, Copy)]
enum Source {
    Placement(usize),
    Definition(usize),
}

pub(super) fn prepare(mut project: Project, selection: Target) -> Result<Prepared, Issue> {
    let (id, clip, isolate) = match selection {
        Target::Placement { id, clip, isolate } => (id, clip, isolate),
        Target::Definition(id) => {
            let index = project
                .clips
                .iter()
                .position(|c| c.id == id)
                .ok_or_else(target)?;
            let ids = Ids::for_project(&project, id)?;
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
        let editor = Editor::new(project, 1).map_err(operation)?;
        let mut gesture = editor.begin();
        gesture
            .push(Edit::MakeClipUnique { id, name })
            .map_err(operation)?;
        project = editor.preview(&gesture).map_err(operation)?;
        selected = project.clips.last().ok_or_else(target)?.id;
    }
    let ids = Ids::for_project(&project, original)?;
    Ok(Prepared {
        project,
        selected,
        ids,
        source: Source::Placement(index),
    })
}

pub(super) fn stage(
    project: Project,
    source: &str,
    target: Target,
    apply: impl FnOnce(&mut Project, ClipId, &mut Ids) -> Result<(), Issue>,
) -> Result<Option<Candidate>, Issue> {
    let Prepared {
        mut project,
        selected,
        mut ids,
        source: selection,
    } = prepare(project, target)?;
    let before = definition(&mut project, selected)?.content.clone();
    let preset_count = project.presets.len();
    apply(&mut project, selected, &mut ids)?;
    let same_presets = project.presets.len() == preset_count;
    let after = &definition(&mut project, selected)?.content;
    if *after == before && same_presets {
        return Ok(None);
    }
    let changes = splice::Changes::between(&before, after)?;
    Candidate::from_edit(project, |canonical| {
        changes.merge(source, canonical, selection)
    })
    .map(Some)
}

pub(super) async fn edit(
    state: &AppState,
    base: Base,
    target: Target,
    label: &'static str,
    apply: impl FnOnce(&mut Project, ClipId, &mut Ids, Option<&Path>) -> Result<(), Issue>
    + Send
    + 'static,
) -> Result<ProjectSnapshot, Issue> {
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
) -> Result<ProjectSnapshot, Issue> {
    let (project, source, root) = {
        let inner = state.lock_inner();
        base.check(&inner)?;
        (
            inner.authored.as_ref().ok_or_else(target)?.project.clone(),
            inner.dsl_source.clone(),
            project_root(&inner),
        )
    };
    let next = run_blocking(move || {
        Ok(stage(project, &source, selection, |doc, clip, ids| {
            apply(doc, clip, ids, root.as_deref())
        }))
    })
    .await
    .map_err(publication)??;
    let mut inner = state.lock_inner();
    base.check(&inner)?;
    let _permit = check_dependencies(&inner)?;
    base.publish(&mut inner, next, label)
}
