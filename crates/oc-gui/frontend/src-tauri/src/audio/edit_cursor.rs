//! Where the transport stands after the arrangement under it gets shorter.
//!
//! Every document the engine is handed passes through [`AudioState::settle_cursor_on`]
//! before it is queued for the playback worker. When the written arrangement
//! ends before the cursor, the place the cursor named no longer exists: the
//! transport pauses there and moves to the new end in the same step as the
//! edit, so the edit's reply already describes the transport the user will
//! hear. Waiting for the worker instead leaves the panel pairing the new
//! length with the old cursor and the old load for as long as the worker
//! takes to reach the new document.
//!
//! The end is the written arrangement, the length every edit reply already
//! announces, not the worker's rendition with its ring-out tail: the cursor
//! never lands past what the document says.

use serde::{Deserialize, Serialize};

use super::{AudioState, PlaybackState};
use oc_dsl::ast::Project;

/// The paused cursor an edit left behind, as the edit's reply carries it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SettledTransport {
    /// Counts settles, so a later snapshot that still carries this one is
    /// recognisably the same event and is not applied twice.
    pub generation: u64,
    pub position_seconds: f64,
    pub position_beats: f64,
    /// The build report at reply time. The edit ended the previous document's
    /// load, so this is `None` or the new document's load.
    #[serde(default, skip_deserializing)]
    pub build: Option<crate::build_progress::BuildSnapshot>,
}

impl AudioState {
    /// Pause at the new end when `project` ends before the cursor and is
    /// shorter than the document before it.
    ///
    /// A length that did not shrink leaves the transport alone, even with the
    /// cursor in the ring-out past the written end: nothing the cursor named
    /// went away. A take in progress keeps running; its own stop decides.
    pub(super) fn settle_cursor_on(&mut self, project: &Project) {
        let seconds = crate::project_extent::arrangement_seconds(project).ok();
        let previous = std::mem::replace(&mut self.arrangement_seconds, seconds);
        let (Some(seconds), Some(previous)) = (seconds, previous) else {
            return;
        };
        if seconds >= previous || self.recorder.recording() || self.midi_recorder.recording() {
            return;
        }
        let end = (seconds * f64::from(self.sample_rate)).round() as u64;
        if self.timeline_cursor_frame() <= end {
            return;
        }
        let Ok(clock) = oc_dsl::timing::ProjectClock::new(&project.properties) else {
            return;
        };
        if self.playback_state == PlaybackState::Playing {
            self.pause();
        }
        if self.seek_frame(end, &clock).is_ok() {
            self.settled_frame = self.pending_seek_frame;
            self.settles = self.settles.wrapping_add(1);
            // The load in flight describes the document the edit replaced.
            self.build_floor = crate::build_progress::retire();
        }
    }

    /// The cursor an edit settled, while the transport still rests there.
    ///
    /// Any later Play, seek or Stop moves the parked position or starts the
    /// transport, which ends the claim without a separate reset.
    pub(crate) fn settled_transport(&self, project: &Project) -> Option<SettledTransport> {
        let frame = self.settled_frame?;
        if self.playback_state == PlaybackState::Playing || self.pending_seek_frame != Some(frame) {
            return None;
        }
        let clock = oc_dsl::timing::ProjectClock::new(&project.properties).ok()?;
        let beats = clock
            .position_at_sample(frame, self.sample_rate)
            .ok()?
            .quarter;
        Some(SettledTransport {
            generation: self.settles,
            position_seconds: frame as f64 / f64::from(self.sample_rate),
            position_beats: beats,
            build: crate::build_progress::snapshot(),
        })
    }
}
