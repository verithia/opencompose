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

/// An explicit seek can name the same frame as a settled or completed pass.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ParkedCursor {
    Seek(u64),
    EditEnd(u64),
    PlayedOut(u64),
}

impl ParkedCursor {
    pub(super) fn frame(self) -> u64 {
        match self {
            Self::Seek(frame) | Self::EditEnd(frame) | Self::PlayedOut(frame) => frame,
        }
    }
}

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

fn written_end_frame(seconds: f64, sample_rate: u32) -> u64 {
    (seconds * f64::from(sample_rate)).round() as u64
}

impl AudioState {
    /// A changed extent releases the old endpoint but keeps the cursor.
    /// A further trim can then settle it again against the new end.
    pub(super) fn remember_arrangement(&mut self, project: &Project) -> Option<f64> {
        let seconds = crate::project_extent::arrangement_seconds(project).ok();
        let previous = std::mem::replace(&mut self.arrangement_seconds, seconds);
        if seconds != previous {
            if let Some(ParkedCursor::EditEnd(frame)) = self.parked_cursor {
                self.parked_cursor = Some(ParkedCursor::Seek(frame));
            }
            // A pending restart can still restore the old end on pause or
            // failure. Keep it as an interior seek only while it still fits.
            if let Some(start) = &mut self.pending_start
                && let Some(retry) = start.retry
            {
                let frame = retry.frame();
                let beyond_end = seconds
                    .is_some_and(|length| frame > written_end_frame(length, self.sample_rate));
                start.retry = Some(ParkedCursor::Seek(if beyond_end {
                    start.frame
                } else {
                    frame
                }));
            }
        }
        previous
    }

    /// Pause at the new end when `project` ends before the cursor and is
    /// shorter than the document before it.
    ///
    /// A length that did not shrink leaves the transport alone, even with the
    /// cursor in the ring-out past the written end: nothing the cursor named
    /// went away. A take in progress keeps running; its own stop decides.
    /// Return the written duration for the same score, using zero if it
    /// cannot supply an extent for publication.
    pub(super) fn settle_cursor_on(&mut self, project: &Project) -> f64 {
        let previous = self.remember_arrangement(project);
        let (Some(seconds), Some(previous)) = (self.arrangement_seconds, previous) else {
            return self.arrangement_seconds.unwrap_or_default();
        };
        if seconds >= previous || self.recorder.recording() || self.midi_recorder.recording() {
            return seconds;
        }
        let end = written_end_frame(seconds, self.sample_rate);
        if self.timeline_cursor_frame() <= end {
            return seconds;
        }
        let Ok(clock) = oc_dsl::timing::ProjectClock::new(&project.properties) else {
            return seconds;
        };
        if self.playback_state == PlaybackState::Playing {
            self.pause();
        }
        if self.seek_frame(end, &clock).is_ok() {
            self.parked_cursor = Some(ParkedCursor::EditEnd(end));
            self.settles = self.settles.wrapping_add(1);
            // The load in flight describes the document the edit replaced.
            self.build_floor = crate::build_progress::retire();
        }
        seconds
    }

    /// The cursor an edit settled, while the transport still rests there.
    pub(crate) fn settled_transport(&self, project: &Project) -> Option<SettledTransport> {
        let ParkedCursor::EditEnd(frame) = self.parked_cursor? else {
            return None;
        };
        let clock = oc_dsl::timing::ProjectClock::new(&project.properties).ok()?;
        let beats = clock
            .position_at_sample(frame, self.sample_rate)
            .ok()?
            .quarter;
        Some(SettledTransport {
            generation: self.settles,
            position_seconds: frame as f64 / f64::from(self.sample_rate),
            position_beats: beats,
            build: self.current_build(),
        })
    }
}
