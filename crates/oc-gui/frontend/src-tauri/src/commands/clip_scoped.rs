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
        let previous = inner.authored.as_ref().ok_or_else(target)?;
        if let Some(next) = next {
            if let Some(gap) = &next.document.playback_gap
                && !previous
                    .playback_gap
                    .as_ref()
                    .is_some_and(|old| same_gap(old, gap))
            {
                return Err(Issue::refusal("clip.playback", gap.message.clone()));
            }
            inner
                .commit_clip(
                    next,
                    UndoEdit::new(label, UndoScope::Project),
                    self.revision,
                    None,
                )
                .map_err(publication)?;
        }
        Ok(snapshot(inner))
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
    index: usize,
}

pub(super) fn prepare(
    mut project: Project,
    id: PlacementId,
    scope: Scope,
) -> Result<Prepared, Issue> {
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
    let mut selected = original;
    if matches!(scope, Scope::Occurrence)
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
        index,
    })
}

pub(super) fn stage(
    project: Project,
    source: &str,
    id: PlacementId,
    scope: Scope,
    apply: impl FnOnce(&mut Project, ClipId, &mut Ids) -> Result<(), Issue>,
) -> Result<Option<Candidate>, Issue> {
    let Prepared {
        mut project,
        selected,
        mut ids,
        index,
    } = prepare(project, id, scope)?;
    let before = body(&mut project, selected)?.clone();
    let preset_count = project.presets.len();
    apply(&mut project, selected, &mut ids)?;
    let same_presets = project.presets.len() == preset_count;
    let after = body(&mut project, selected)?;
    if *after == before && same_presets {
        return Ok(None);
    }
    let changes = splice::Changes::between(&before, after);
    Candidate::from_edit(project, |canonical| {
        changes.merge(source, &canonical, index)
    })
    .map(Some)
}

pub(super) async fn edit(
    state: &AppState,
    base: Base,
    id: PlacementId,
    scope: Scope,
    label: &'static str,
    apply: impl FnOnce(&mut Project, ClipId, &mut Ids, Option<&Path>) -> Result<(), Issue>
    + Send
    + 'static,
) -> Result<ProjectSnapshot, Issue> {
    edit_if(state, base, id, scope, label, apply, |_| Ok(())).await
}

pub(super) async fn edit_if<Permit>(
    state: &AppState,
    base: Base,
    id: PlacementId,
    scope: Scope,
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
        Ok(stage(project, &source, id, scope, |doc, clip, ids| {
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
