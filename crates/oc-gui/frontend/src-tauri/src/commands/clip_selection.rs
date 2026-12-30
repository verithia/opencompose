//! Document-local placement clipboard and atomic selection edits.
use super::{
    clip_reply::EditReply,
    clip_scoped::{self, Base},
    shared::run_blocking,
};
use crate::state::{
    AppState,
    clip_document::{Candidate, ClipSession, EditSource, Issue},
};
use oc_dsl::authored::{
    PlacementId, TrackId,
    ops::{Boundary, Dependency, EditError, Scope, SelectionAction},
};
use oc_dsl::position::{Position, PositionContext};
use serde::{Deserialize, Serialize};
use std::sync::Arc;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SelectionRequest {
    base: Base,
    ids: Vec<PlacementId>,
    action: Action,
    #[serde(default)]
    single: bool,
}

#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
enum Action {
    Copy,
    Cut,
    Delete,
    Duplicate,
    Group,
    Ungroup,
    Paste {
        start: String,
        track: Option<TrackId>,
    },
    Move {
        anchor: PlacementId,
        start: Option<String>,
        track: TrackId,
    },
    Trim {
        anchor: PlacementId,
        position: String,
        edge: Edge,
    },
    Split {
        position: String,
    },
}
#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum Edge {
    Start,
    End,
}

#[derive(Serialize)]
pub struct SelectionReply {
    edit: Option<EditReply>,
    selected: Vec<PlacementId>,
}

#[tauri::command]
pub async fn clip_edit_selection(
    request: SelectionRequest,
    state: tauri::State<'_, AppState>,
) -> Result<SelectionReply, Issue> {
    execute(&state, request).await
}

async fn execute(state: &AppState, request: SelectionRequest) -> Result<SelectionReply, Issue> {
    use Action::*;
    let SelectionRequest {
        base,
        ids,
        action,
        single,
    } = request;
    let label = match action {
        Copy => "Copy placements",
        Cut => "Cut placements",
        Delete => "Delete placements",
        Duplicate => "Duplicate placements",
        Group => "Group placements",
        Ungroup => "Ungroup placements",
        Paste { .. } => "Paste placements",
        Move { .. } => "Move placements",
        Trim { .. } => "Resize placements",
        Split { .. } => "Split placements",
    };
    let (project, session, source, board) = {
        let inner = state.lock_inner();
        base.check(&inner)?;
        let doc = inner.authored.as_ref().ok_or_else(clip_scoped::target)?;
        let board = inner
            .placement_clipboard
            .as_ref()
            .filter(|(id, _)| *id == inner.document_start)
            .map(|(_, b)| b.clone());
        (
            doc.project.clone(),
            doc.session.clone().ok_or_else(clip_scoped::target)?,
            EditSource::capture(&inner),
            board,
        )
    };
    let (candidate, clipboard, selected) = run_blocking(move || {
        Ok((|| {
            let at = |text: &str| {
                Position::parse(text, PositionContext::Project, Some(&project.properties()))
                    .map_err(|e| Issue::refusal("clip.position", e.to_string()))
            };
            let op = match action {
                Copy => SelectionAction::Copy,
                Cut => SelectionAction::Cut,
                Delete => SelectionAction::Delete,
                Duplicate => SelectionAction::Duplicate,
                Group => SelectionAction::Group,
                Ungroup => SelectionAction::Ungroup,
                Paste { start, track } => SelectionAction::Paste {
                    board: board.as_deref().ok_or_else(clip_scoped::target)?,
                    at: at(&start)?,
                    to: track,
                },
                Move {
                    anchor,
                    start,
                    track,
                } => SelectionAction::Move {
                    anchor,
                    start: start.as_deref().map(at).transpose()?,
                    to: track,
                },
                Trim {
                    anchor,
                    position,
                    edge,
                } => SelectionAction::Trim {
                    anchor,
                    boundary: match edge {
                        Edge::Start => Boundary::Start(at(&position)?),
                        Edge::End => Boundary::End(at(&position)?),
                    },
                },
                Split { position } => SelectionAction::Split(at(&position)?),
            };
            let scope = if single { Scope::Single } else { Scope::Linked };
            let plan = project
                .plan_selection(&session, &ids, scope, op, |id| {
                    ClipSession::placement_slot(Some(&session), &project, id)
                })
                .map_err(|error| match error {
                    EditError::Dependency(ref dependency)
                        if matches!(**dependency, Dependency::Group(_)) =>
                    {
                        Issue::refusal(
                            "clip.partial_group",
                            "Ungroup the placements before removing a single member.",
                        )
                    }
                    other => clip_scoped::operation(other),
                })?;
            let next = plan
                .edit
                .map(|edit| Candidate::from_arrangement(&project, &session, &source, edit))
                .transpose()?;
            Ok::<_, Issue>((next, plan.clipboard, plan.selected))
        })())
    })
    .await
    .map_err(clip_scoped::publication)??;
    let mut inner = state.lock_inner();
    base.check(&inner)?;
    let edit = if candidate.is_some() {
        Some(base.publish(&mut inner, candidate, label)?)
    } else {
        None
    };
    // A failed cut must leave both the prior clipboard and the project intact.
    if let Some(clipboard) = clipboard {
        inner.placement_clipboard = Some((inner.document_start, Arc::new(clipboard)));
    }
    Ok(SelectionReply { edit, selected })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::commands::install_clip_project;
    const SOURCE: &str = "@project Test\n@clip hit | sample: \"hit.wav\"\n@track top\n  clip: hit [0q - 2q] // keep\n@track bottom\n  clip: hit [1q - 3q], name: tail\n";
    #[tokio::test]
    async fn groups_clipboard_and_undo_share_one_document() {
        let dir = tempfile::tempdir().unwrap();
        let state = AppState::new();
        let picks = {
            let mut inner = state.lock_inner();
            inner.audio.set_automatic_preload(false);
            let candidate = Candidate::parse(SOURCE.into()).unwrap();
            let ids: Vec<_> = candidate
                .document
                .project
                .tracks
                .iter()
                .map(|t| t.placements[0].id)
                .collect();
            install_clip_project(&mut inner, dir.path().join("test.ocp"), candidate, true).unwrap();
            ids
        };
        let req = |ids: &[PlacementId], action| SelectionRequest {
            base: Base::capture(&state.lock_inner()),
            ids: ids.to_vec(),
            single: false,
            action,
        };
        let stale = req(&picks, Action::Delete);
        execute(&state, req(&picks, Action::Group)).await.unwrap();
        assert!(execute(&state, stale).await.is_err());
        assert!(state.lock_inner().dsl_source.contains("// keep"));
        let top = state.lock_inner().authored.as_ref().unwrap().project.tracks[0].id;
        let bottom = state.lock_inner().authored.as_ref().unwrap().project.tracks[1].id;
        let shift = |track| {
            req(
                &picks[..1],
                Action::Move {
                    anchor: picks[0],
                    track,
                    start: Some("4q".into()),
                },
            )
        };
        assert!(execute(&state, shift(bottom)).await.is_err());
        execute(&state, shift(top)).await.unwrap();
        let moved = state.lock_inner().dsl_source.to_string();
        assert!(moved.contains("[5 - 7], name: tail"), "{moved}");
        execute(&state, req(&picks[..1], Action::Copy))
            .await
            .unwrap();
        let paste = || {
            req(
                &[],
                Action::Paste {
                    start: "9q".into(),
                    track: None,
                },
            )
        };
        let pasted = execute(&state, paste()).await.unwrap().selected;
        assert_eq!(pasted.len(), 2);
        assert_eq!(
            state
                .lock_inner()
                .authored
                .as_ref()
                .unwrap()
                .project
                .placement_groups
                .len(),
            2
        );
        execute(&state, req(&pasted, Action::Cut)).await.unwrap();
        execute(&state, paste()).await.unwrap();
        {
            let mut inner = state.lock_inner();
            assert_eq!(inner.undo.applied_level(), 5);
            for _ in 0..3 {
                inner.undo_step().unwrap();
            }
            assert_eq!(inner.dsl_source.as_str(), moved);
        }
        execute(&state, req(&picks[..1], Action::Ungroup))
            .await
            .unwrap();
        execute(&state, req(&picks[..1], Action::Delete))
            .await
            .unwrap();
        let mut inner = state.lock_inner();
        assert_eq!(inner.authored.as_ref().unwrap().project.clips.len(), 1);
        for _ in 0..4 {
            inner.undo_step().unwrap();
        }
        assert_eq!(inner.dsl_source.as_str(), SOURCE);
    }
}
