//! Timeline edits target authored owners, independent of their playback paths.
use super::{
    clip_scoped::{Base, definition, publication, target},
    shared::run_blocking,
};
use crate::state::{
    AppState, AppStateInner,
    clip_document::{
        Candidate, ClipSession, Issue,
        placement::{PlacementEdit, PlacementMuteError, stage_placement_mute},
        splice::{labels, track_metadata},
    },
};
use oc_dsl::authored::{ClipId, PlacementId, Project, RenameError, TrackId, parse_document};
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
        project: Project,
        source: &str,
        session: Option<&ClipSession>,
    ) -> Result<Option<Candidate>, Issue> {
        use LabelEdit::*;
        let track = |project: &Project, id| {
            project
                .tracks
                .iter()
                .position(|row| row.id == id)
                .ok_or_else(target)
        };
        match self {
            PlacementMute { id, muted } => {
                let staged = stage_placement_mute(project, session, source, *id, *muted, |_, _| {
                    Ok(PlacementEdit::Unchanged(Vec::new()))
                })
                .map_err(|error| match error {
                    PlacementMuteError::Missing => target(),
                    PlacementMuteError::Revision => rename(RenameError::Revision),
                    PlacementMuteError::Edit(issue) => issue,
                })?;
                Ok(match staged {
                    PlacementEdit::Prepared(next) => Some(*next),
                    PlacementEdit::Unchanged(_) => None,
                })
            }
            TrackName { id, name } => stage_label(project, source, session, |project| {
                let row = track(project, *id)?;
                let changed = replace(&mut project.tracks[row].make_mut().name, name.clone());
                Ok((changed, Some(row)))
            }),
            TrackColor { id, color } => stage_label(project, source, session, |project| {
                let row = track(project, *id)?;
                let changed = replace(
                    &mut project.tracks[row].make_mut().color,
                    Some(color.clone()),
                );
                Ok((changed, Some(row)))
            }),
            TrackMute { id, muted } => stage_label(project, source, session, |project| {
                let row = track(project, *id)?;
                let changed = replace(&mut project.tracks[row].make_mut().muted, *muted);
                Ok((changed, Some(row)))
            }),
            ClipColor { id, color } => stage_label(project, source, session, |project| {
                let clip = definition(project, *id)?;
                Ok((replace(&mut clip.color, Some(color.clone())), None))
            }),
            PlacementName { id, name } => stage_label(project, source, session, |project| {
                let revision = project.revision;
                project.rename_placement(*id, name).map_err(rename)?;
                Ok((project.revision != revision, None))
            }),
            ClipName { id, name } => stage_label(project, source, session, |project| {
                let revision = project.revision;
                project.rename_clip(*id, name).map_err(rename)?;
                Ok((project.revision != revision, None))
            }),
        }
    }
}

fn stage_label(
    mut project: Project,
    source: &str,
    session: Option<&ClipSession>,
    edit: impl FnOnce(&mut Project) -> Result<(bool, Option<usize>), Issue>,
) -> Result<Option<Candidate>, Issue> {
    let revision = project.revision;
    let (session, reader) = session
        .and_then(|session| {
            let reader = session.readback(source)?;
            session.last_id_for(&project)?;
            Some((session, reader))
        })
        .unzip();
    let (changed, track_index) = edit(&mut project)?;
    if !changed {
        return Ok(None);
    }
    project.revision = revision
        .checked_add(1)
        .ok_or_else(|| rename(RenameError::Revision))?;
    let candidate = if let Some(index) = track_index {
        let text = track_metadata(source, reader, &project.tracks[index], index)?;
        if let Some(session) = session
            && let Some(next) = Candidate::from_subtree(
                &project,
                session,
                &text,
                oc_dsl::authored::EditOwner::Track(index),
                None,
            )
        {
            return next.map(Some);
        }
        Candidate::from_splice_reusing(project, session.map(|s| &**s), text.render(source))?
    } else {
        Candidate::from_edit_reusing(project, session.map(|s| &**s), |canonical| {
            if let Some(reader) = reader {
                // The reader retains its own parser IDs, independent of the edited session IDs.
                reader
                    .clone()
                    .with_document(|original| labels(original, canonical))
                    .1
            } else {
                labels(&parse_document(source)?, canonical)
            }
        })?
    };
    Ok(Some(candidate))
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
