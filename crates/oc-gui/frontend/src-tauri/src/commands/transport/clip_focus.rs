//! A definition plays once at local zero. Timeline selections retain their
//! original clock, routing, mute masks and detector dependencies.

use crate::audio::AuditionWorker;
use crate::commands::{
    clip_create,
    shared::{DocumentBase, ProjectMedia},
};
use crate::render_thread::RenderThreadHandle;
use crate::state::AppStateInner;
use oc_dsl::authored::{ClipContent, ClipId, Project};
use oc_engine::{eager::EagerRefusal, render_cancel::CancelToken};
use std::sync::{Mutex, Weak};

pub(super) fn focus(inner: &mut AppStateInner, base: DocumentBase, id: Option<ClipId>) {
    if !base.same_document(DocumentBase::capture(inner)) && !base.matches(inner) {
        return;
    }
    if let Some(id) = id {
        let valid = inner
            .authored
            .as_ref()
            .and_then(|doc| clip_create::audition_definition(&doc.project, id))
            .is_some_and(|clip| !matches!(clip.content, ClipContent::Automation(_)));
        if !valid {
            return;
        }
    }
    inner.eager.focus_clip(id);
}

pub(super) struct PreviewWindow {
    pub score: oc_dsl::ast::Project,
    pub start: u64,
    pub end: u64,
}

pub(super) fn project_window(
    input: &Project,
    selection: super::AuthoredPreview,
    root: Option<&std::path::Path>,
    saved: bool,
    cancel: &CancelToken,
    sample_rate: u32,
) -> Result<PreviewWindow, String> {
    use super::AuthoredPreview;
    let isolated;
    let (input, track, placement) = match selection {
        AuthoredPreview::Clip(id) => {
            let (project, placement) =
                clip_create::definition_project(input, id).map_err(|issue| issue.message)?;
            isolated = project;
            (&isolated, None, Some(placement))
        }
        AuthoredPreview::Track(id) => (input, Some(id), None),
        AuthoredPreview::Placement(id) => (input, None, Some(id)),
    };
    let preview = oc_engine::clip_preview::prepare(
        input,
        track.as_slice(),
        placement.as_slice(),
        root,
        Some(cancel),
    )
    .map_err(|error| match error {
        oc_engine::clip_preview::Error::ResourceRoot if saved => {
            ProjectMedia::MISSING_FOLDER.to_owned()
        }
        other => other.to_string(),
    })?
    .ok_or("Expected a preview selection")?;
    let score = preview.score.ok_or("The selection has no audible route")?;
    let (start, end) = preview
        .window_seconds
        .ok_or("The selection has no playback range")?;
    let frames = |seconds: f64| (seconds * f64::from(sample_rate)).round();
    let (start, end) = (frames(start), frames(end));
    if !start.is_finite()
        || !end.is_finite()
        || start < 0.0
        || end >= u64::MAX as f64
        || start >= end
    {
        return Err("The selection has an invalid playback range".into());
    }
    Ok(PreviewWindow {
        score,
        start: start as u64,
        end: end as u64,
    })
}

pub(crate) fn schedule_clip_preview(
    state: Weak<Mutex<AppStateInner>>,
    id: ClipId,
    revision: u64,
    cancel: &CancelToken,
) -> Result<(), EagerRefusal> {
    use EagerRefusal::{Busy, Render, Score, Snapshot};
    let state = state.upgrade().ok_or(Snapshot)?;
    let current = |inner: &AppStateInner| {
        !cancel.is_cancelled()
            && inner.eager.clip_is_current(id, revision)
            && inner.can_capture_audition()
            && !inner.audio.audition_blocks_recording()
            && inner.audio.playback_state != crate::audio::PlaybackState::Playing
    };
    let (project, output, media, worker) = {
        let inner = state.try_lock().map_err(|_| Busy)?;
        if !current(&inner) {
            return Err(Snapshot);
        }
        (
            inner.authored.as_ref().ok_or(Snapshot)?.project.clone(),
            inner.audio.authored_preview_output(),
            ProjectMedia::capture(&inner),
            inner.eager.worker.clone(),
        )
    };
    let rate = output.0.sample_rate;
    if output
        .0
        .buffer_frames
        .is_some_and(|n| n as usize > crate::render_thread::CHUNK_FRAMES)
    {
        return Err(Score);
    }
    // Only an explicit press may request access to a missing folder.
    let root = media.clip_resource_root();
    let preview = project_window(
        &project,
        super::AuthoredPreview::Clip(id),
        root.as_ref().map(|r| r.path),
        media.path.is_some(),
        cancel,
        rate,
    )
    .map_err(|_| Score)?;
    if preview.start != 0 {
        return Err(Score);
    }
    let prepared = worker.prepare_clip_stream(preview.score, rate, root, cancel)?;
    let thread =
        RenderThreadHandle::prime_clip(prepared.project, prepared.lanes, rate, preview.end, cancel)
            .ok_or(Render)?;
    if !media.matches_clip(&prepared.media) {
        return Err(EagerRefusal::Media);
    }
    let mut inner = state.try_lock().map_err(|_| Busy)?;
    if !current(&inner) || inner.audio.authored_preview_output() != output {
        return Err(Snapshot);
    }
    inner.eager.store_clip(
        output,
        AuditionWorker {
            thread,
            start_frame: 0,
            end_frame: Some(preview.end),
            primed: true,
        },
        prepared.media,
    );
    Ok(())
}
