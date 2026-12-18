//! Timeline edits target authored owners, independent of their playback paths.
use super::{
    clip_scoped::{Base, definition, publication, target},
    shared::run_blocking,
};
use crate::state::{
    AppState, AppStateInner,
    clip_document::{
        Candidate, ClipSession, Issue, PlacementMuteError, StagedPlacementMute,
        stage_placement_mute,
    },
};
use oc_dsl::authored::{ClipId, PlacementId, Project, RenameError, TrackId};
use serde::Deserialize;

#[derive(Clone, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum LabelEdit {
    TrackName { id: TrackId, name: String },
    TrackColor { id: TrackId, color: String },
    TrackMute { id: TrackId, muted: bool },
    PlacementName { id: PlacementId, name: String },
    PlacementMute { id: PlacementId, muted: bool },
    ClipName { id: ClipId, name: String },
    ClipColor { id: ClipId, color: String },
}

fn rename(error: RenameError) -> Issue {
    match error {
        RenameError::Duplicate => Issue::refusal("clip.duplicate", "Choose an unused name."),
        RenameError::Missing => target(),
        _ => Issue::refusal("clip.name", error.to_string()),
    }
}

fn replace<T: PartialEq>(field: &mut T, value: T) -> bool {
    if *field == value {
        return false;
    }
    *field = value;
    true
}

impl LabelEdit {
    // A name is part of a playback diagnostic's owner and message. A rename
    // cannot change the unsupported feature. Mute can change which clips play.
    fn publish(
        &self,
        base: Base,
        inner: &mut AppStateInner,
        next: Option<Candidate>,
    ) -> Result<super::clip_reply::EditReply, Issue> {
        if matches!(
            self,
            Self::TrackName { .. } | Self::PlacementName { .. } | Self::ClipName { .. }
        ) {
            base.publish_if(inner, next, "Timeline edit", |old, new| {
                old == new || (old.code == new.code && old.form.is_some() && old.form == new.form)
            })
        } else {
            base.publish(inner, next, "Timeline edit")
        }
    }

    fn validate(&self) -> Result<(), Issue> {
        use LabelEdit::*;
        match self {
            TrackName { name, .. } | PlacementName { name, .. } | ClipName { name, .. }
                if name.len() > oc_dsl::authored::MAX_LINE_BYTES
                    || name.trim().is_empty()
                    || name.chars().any(char::is_control) =>
            {
                return Err(rename(RenameError::InvalidName));
            }
            TrackColor { color, .. } | ClipColor { color, .. }
                if color.len() != 7
                    || !color.starts_with('#')
                    || !color[1..].bytes().all(|c| c.is_ascii_hexdigit()) =>
            {
                return Err(Issue::refusal("clip.color", "Choose a colour."));
            }
            _ => {}
        }
        Ok(())
    }

    fn stage(
        &self,
        mut p: Project,
        source: &str,
        session: Option<&ClipSession>,
    ) -> Result<Option<Candidate>, Issue> {
        use LabelEdit::*;
        if let PlacementMute { id, muted } = self {
            let staged =
                stage_placement_mute(&mut p, session, source, *id, *muted).map_err(|error| {
                    match error {
                        PlacementMuteError::Missing => target(),
                        PlacementMuteError::Revision => rename(RenameError::Revision),
                        PlacementMuteError::Edit(issue) => issue,
                    }
                })?;
            return Ok(match staged {
                StagedPlacementMute::Changed(next) => Some(*next),
                StagedPlacementMute::Unchanged(_) => None,
            });
        }
        let track = |id| p.tracks.iter().position(|t| t.id == id).ok_or_else(target);
        let revision = p.revision;
        let session =
            session.filter(|s| s.readback(source).is_some() && s.last_id_for(&p).is_some());
        let (changed, track_index) = match self {
            TrackName { id, name } => {
                let i = track(*id)?;
                (
                    replace(&mut p.tracks[i].make_mut().name, name.clone()),
                    Some(i),
                )
            }
            TrackColor { id, color } => {
                let i = track(*id)?;
                (
                    replace(&mut p.tracks[i].make_mut().color, Some(color.clone())),
                    Some(i),
                )
            }
            TrackMute { id, muted } => {
                let i = track(*id)?;
                (replace(&mut p.tracks[i].make_mut().muted, *muted), Some(i))
            }
            PlacementMute { .. } => unreachable!(),
            ClipColor { id, color } => {
                let clip = definition(&mut p, *id)?;
                (replace(&mut clip.color, Some(color.clone())), None)
            }
            PlacementName { id, name } => {
                p.rename_placement(*id, name).map_err(rename)?;
                (p.revision != revision, None)
            }
            ClipName { id, name } => {
                p.rename_clip(*id, name).map_err(rename)?;
                (p.revision != revision, None)
            }
        };
        if !changed {
            return Ok(None);
        }
        p.revision = revision
            .checked_add(1)
            .ok_or_else(|| rename(RenameError::Revision))?;
        let candidate = if let Some(index) = track_index {
            let reader = session.and_then(|s| s.readback(source));
            let text =
                crate::agent_tools::clips::track_metadata(source, reader, &p.tracks[index], index)?;
            if let Some(session) = session
                && let Some(next) = Candidate::from_subtree(
                    &p,
                    session,
                    &text,
                    oc_dsl::authored::EditOwner::Track(index),
                    None,
                )
            {
                return Ok(Some(next));
            }
            Candidate::from_splice_reusing(p, session.map(|s| &**s), text.render(source))?
        } else {
            Candidate::from_edit_reusing(p, session.map(|s| &**s), |canonical| {
                crate::agent_tools::clips::labels(source, canonical)
            })?
        };
        Ok(Some(candidate))
    }
}

#[tauri::command]
pub(crate) async fn clip_label(
    base: Base,
    edit: LabelEdit,
    state: tauri::State<'_, AppState>,
) -> Result<super::clip_reply::EditReply, Issue> {
    edit.validate()?;
    let (project, source, session) = {
        let inner = state.lock_inner();
        base.check(&inner)?;
        let doc = inner.authored.as_ref().ok_or_else(target)?;
        (
            doc.project.clone(),
            crate::state::clip_document::EditSource::capture(&inner),
            doc.session.clone(),
        )
    };
    let (edit, next) = run_blocking(move || {
        let next = edit.stage(project, &source, session.as_ref());
        Ok((edit, next))
    })
    .await
    .map_err(publication)?;
    let next = next?;
    edit.publish(base, &mut state.lock_inner(), next)
}

#[cfg(test)]
mod tests;
