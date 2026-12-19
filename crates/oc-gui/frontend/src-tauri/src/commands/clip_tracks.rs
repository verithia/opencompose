//! Row insertion preserves the identities and source text of existing tracks.
use super::{
    clip_scoped::{Base, Ids, publication, target},
    shared::{ProjectMedia, run_blocking},
};
use crate::{
    audio::clip_track_solo::ClipTrackSolo,
    state::{
        AppState,
        clip_document::{Candidate, Issue},
    },
};
use oc_dsl::authored::{ClipId, Project, TrackId, TrackRow};
use serde::Deserialize;
use std::collections::HashSet;

#[derive(Clone, Copy, Deserialize)]
#[serde(tag = "kind", content = "track", rename_all = "snake_case")]
pub(crate) enum TrackPosition {
    End,
    Before(TrackId),
    After(TrackId),
}

pub(super) fn stage(
    mut project: Project,
    source: &str,
    position: TrackPosition,
    label: &str,
) -> Result<(Candidate, TrackId), Issue> {
    let label = label.trim();
    if label.is_empty() || label.len() > 128 || label.chars().any(char::is_control) {
        return Err(Issue::refusal("clip.name", "Enter a track name."));
    }
    let index = match position {
        TrackPosition::End => project.tracks.len(),
        TrackPosition::Before(id) | TrackPosition::After(id) => {
            let index = project
                .tracks
                .iter()
                .position(|row| row.id == id)
                .ok_or_else(target)?;
            index + usize::from(matches!(position, TrackPosition::After(_)))
        }
    };
    let names: HashSet<&str> = project.tracks.iter().map(|row| row.name.as_str()).collect();
    let name = super::sample_market::unique_name(label, |name| names.contains(name));
    let track_id = TrackId(Ids::for_project(&project, ClipId(0), None)?.next()?);
    project.tracks.insert(
        index,
        oc_dsl::authored::Shared::new(TrackRow {
            id: track_id,
            name,
            color: None,
            muted: false,
            placements: Vec::new(),
        }),
    );
    project.revision = project
        .revision
        .checked_add(1)
        .ok_or_else(|| Issue::refusal("clip.limit", "The clip revision limit was reached."))?;
    let next = Candidate::from_edit(project, |canonical| {
        crate::state::clip_document::splice::insert_track(source, canonical, index)
    })?;
    Ok((next, track_id))
}

#[tauri::command]
pub(crate) async fn clip_track_solo(
    base: Base,
    track: TrackId,
    enabled: bool,
    state: tauri::State<'_, AppState>,
) -> Result<Vec<TrackId>, Issue> {
    let solo_tracks = |inner: &crate::state::AppStateInner| {
        inner
            .audio
            .clip_track_solo
            .as_ref()
            .map_or_else(Vec::new, |solo| solo.tracks.clone())
    };
    let (project, full, before, sample_rate, media) = {
        let inner = state.lock_inner();
        base.check(&inner)?;
        inner
            .audio
            .refuse_during_take("changing track solo")
            .map_err(publication)?;
        let project = &inner.authored.as_ref().ok_or_else(target)?.project;
        if !project.tracks.iter().any(|row| row.id == track) {
            return Err(target());
        }
        let before = solo_tracks(&inner);
        if before.contains(&track) == enabled {
            return Ok(before);
        }
        (
            project.clone(),
            inner.project.clone(),
            before,
            inner.audio.sample_rate,
            ProjectMedia::capture(&inner),
        )
    };
    let mut tracks = before.clone();
    if enabled {
        tracks.push(track);
    } else {
        tracks.retain(|id| *id != track);
    }
    let next = if tracks.is_empty() {
        None
    } else {
        let tracks = tracks.clone();
        run_blocking(move || {
            let capabilities =
                oc_engine::authored_routes::capabilities(&project, sample_rate, media.root())?;
            ClipTrackSolo::prepare(&project, &full, tracks, capabilities)
        })
        .await
        .map_err(|message| Issue::refusal("clip.solo", message))?
    };
    let mut inner = state.lock_inner();
    base.check(&inner)?;
    inner
        .audio
        .refuse_during_take("changing track solo")
        .map_err(publication)?;
    if inner.audio.sample_rate != sample_rate || solo_tracks(&inner) != before {
        return Err(Issue::refusal(
            "clip.stale",
            "The playback selection changed. Try again.",
        ));
    }
    inner.audio.clip_track_solo = next;
    inner.audio.mark_dirty();
    if inner.audio.playback_state == crate::audio::PlaybackState::Playing {
        let project = inner.project.clone();
        inner.audio.preload_project(&project);
    }
    Ok(tracks)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn inserts_before_a_track_without_moving_its_comment_or_changing_its_id() {
        let source = "@project\r\n  tempo: 120\r\n\r\n// The opening track\r\n@track Track\r\n@track Ending\r\n";
        let initial = Candidate::parse(source.to_owned()).unwrap();
        let [first, last] = initial.document.project.tracks.as_slice() else {
            panic!("Expected two tracks");
        };
        let (candidate, inserted) = stage(
            initial.document.project.clone(),
            source,
            TrackPosition::Before(first.id),
            " Track ",
        )
        .unwrap();
        assert_eq!(
            candidate
                .document
                .project
                .tracks
                .iter()
                .map(|row| row.id)
                .collect::<Vec<_>>(),
            [inserted, first.id, last.id]
        );
        assert!(
            candidate
                .source
                .contains("@track \"Track 2\"\r\n// The opening track\r\n@track Track")
        );
        let (candidate, appended) = stage(
            candidate.document.project,
            &candidate.source,
            TrackPosition::After(last.id),
            "New track",
        )
        .unwrap();
        assert_eq!(
            candidate.document.project.tracks.last().unwrap().id,
            appended
        );
        assert!(candidate.source.ends_with("@track \"New track\"\r\n"));
    }

    #[test]
    fn creates_the_first_empty_track_and_refuses_a_missing_neighbour() {
        let source = "@project\n  tempo: 120";
        let initial = Candidate::parse(source.to_owned()).unwrap();
        assert!(
            stage(
                initial.document.project.clone(),
                source,
                TrackPosition::After(TrackId(111)),
                "Track"
            )
            .is_err()
        );
        let (candidate, id) = stage(
            initial.document.project,
            source,
            TrackPosition::End,
            "Track",
        )
        .unwrap();
        let row = &candidate.document.project.tracks[0];
        assert_eq!(row.id, id);
        assert!(row.placements.is_empty());
        assert_eq!(
            candidate.source,
            "@project\n  tempo: 120\n@track \"Track\"\n"
        );
    }
}
