//! Refresh media for a clip gain edit while the prepared mixer is at its origin.

use super::{ClipLanes, Path, Project, RenderState};

impl RenderState {
    /// Install a gain-only edit, or return the queued project for a full load.
    pub(super) fn refresh_clip_gains(
        &mut self,
        mut next: Project,
        soundfont: &Path,
        root: Option<&Path>,
    ) -> Result<Option<Project>, String> {
        let Some(previous) = self.project.as_ref() else {
            return Ok(Some(next));
        };
        if self.graph.is_none()
            || !self.dsp_pristine
            || self.preview_timing.is_some()
            || self.root.as_deref() != root
            || self.soundfont_path != soundfont
            || self.playing
            || self.paused
            || self.dsp_cursor != 0
            || self.render_cursor != 0
            || self.warm_fill
            || self.ring_prefilled
            || self.seek_target.is_some()
            || self.play_end_frame.is_some()
            || self.armed_count_in.is_some()
            || self.count_in.is_some()
            || !self.pending_sources.is_empty()
            || self.processing_fault
            || self.render_error.is_some()
            || self.processing_failed()
            || !is_only_clip_gain_edit(previous, &mut next)
            || self.worker_options != crate::gui_settings::load().worker_options()
        {
            return Ok(Some(next));
        }

        // Keep the ordinary media load so revised files and lazy clip errors
        // are still discovered. Clip gain does not change the mixer's state,
        // compiled events, latency, extent, or buffer layout.
        let clips = ClipLanes::load_progressively(&next, self.sample_rate, root, 0)?;
        self.clip_media = clips.identities();
        self.clip_lanes = clips;
        self.project = Some(next);
        self.source_epoch = self.source_epoch.wrapping_add(1);
        Ok(None)
    }
}

fn is_only_clip_gain_edit(previous: &Project, next: &mut Project) -> bool {
    let previous_clips = previous.tracks.iter().flat_map(|track| track.audio_clips());
    let next_clips = next
        .tracks
        .iter_mut()
        .flat_map(|track| track.audio_clips_mut());
    let mut edits = Vec::new();
    for (index, (before, after)) in previous_clips.zip(next_clips).enumerate() {
        if after.gain_db != before.gain_db {
            edits.push((index, std::mem::replace(&mut after.gain_db, before.gain_db)));
        }
    }
    // This compares ownership, stable clip order and every non-gain field.
    // Restore the queued document even when another edit makes it ineligible.
    let same =
        !edits.is_empty() && edits.iter().all(|(_, gain)| gain.is_finite()) && next == previous;
    let mut gains = next
        .tracks
        .iter_mut()
        .flat_map(|track| track.audio_clips_mut());
    let mut consumed = 0;
    for (index, gain) in edits {
        gains
            .nth(index - consumed)
            .expect("same clip traversal")
            .gain_db = gain;
        consumed = index + 1;
    }
    same
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use std::time::{Duration, Instant};

    const SCORE: &str = r#"@project
  tempo: 120
@track tape | instrument: audio/clip
  mix: | output: room
@audio_clip rise [1:1 - 1:2] | track: tape
  file: "take.wav"
@audio_clip later [1:3 - 1:4] | track: tape
  file: "take.wav"
@bus room
  routes: [master]
  effects:
    - gain: factor=0.5
"#;

    #[test]
    fn gain_only_comparison_preserves_every_edit_on_fallback() {
        let original = oc_dsl::parse(SCORE).unwrap();
        let mut gain_edit = original.clone();
        gain_edit.audio_clip_mut(0).unwrap().gain_db = -3.0;
        gain_edit.audio_clip_mut(1).unwrap().gain_db = -6.0;
        let expected = gain_edit.clone();
        assert!(is_only_clip_gain_edit(&original, &mut gain_edit));
        assert_eq!(gain_edit, expected);

        gain_edit.audio_clip_mut(1).unwrap().reverse = true;
        let expected = gain_edit.clone();
        assert!(!is_only_clip_gain_edit(&original, &mut gain_edit));
        assert_eq!(gain_edit, expected);
        assert!(!is_only_clip_gain_edit(&original, &mut original.clone()));
    }

    #[test]
    fn clip_gain_refresh_keeps_the_prepared_graph_and_matches_a_fresh_load() {
        let scratch = tempfile::tempdir().unwrap();
        let mut wav = hound::WavWriter::create(
            scratch.path().join("take.wav"),
            hound::WavSpec {
                channels: 2,
                sample_rate: 8_000,
                bits_per_sample: 16,
                sample_format: hound::SampleFormat::Int,
            },
        )
        .unwrap();
        for _ in 0..4_000 {
            wav.write_sample(8192_i16).unwrap();
            wav.write_sample(-4096_i16).unwrap();
        }
        wav.finalize().unwrap();
        let mut original = oc_dsl::parse(SCORE).unwrap();
        let mut state = RenderState::new(8_000);
        state.root = Some(scratch.path().to_path_buf());
        state.load_project(&original, PathBuf::new()).unwrap();
        let tracks = state.graph.as_ref().unwrap().track_chains.as_ptr();
        let latency = state.drain_frames;
        original.audio_clip_mut(0).unwrap().gain_db = -6.0;
        let score_tracks = original.tracks.as_ptr();
        assert!(
            state
                .refresh_clip_gains(original, Path::new(""), Some(scratch.path()))
                .unwrap()
                .is_none()
        );
        let installed = state.project.as_ref().unwrap();
        assert_eq!(installed.tracks.as_ptr(), score_tracks);
        assert_eq!(state.graph.as_ref().unwrap().track_chains.as_ptr(), tracks);
        assert_eq!(state.drain_frames, latency);

        let mut fresh = RenderState::new(8_000);
        fresh.root = Some(scratch.path().to_path_buf());
        fresh.load_project(installed, PathBuf::new()).unwrap();
        let mut original = installed.clone();
        let deadline = Instant::now() + Duration::from_secs(3);
        while !state.clip_lanes.ready_for(0, 256).unwrap() {
            assert!(Instant::now() < deadline, "edited media did not prepare");
            std::thread::sleep(Duration::from_millis(1));
        }
        let samples = state.render_chunk(256);
        assert_eq!(samples, fresh.render_chunk(256));
        assert!(samples[0] > 0.01 && samples[1] < 0.0);

        original.audio_clip_mut(0).unwrap().gain_db = 0.0;
        let score_tracks = original.tracks.as_ptr();
        let fallback = state
            .refresh_clip_gains(original, Path::new(""), Some(scratch.path()))
            .unwrap()
            .expect("rendering requires a full reload");
        assert_eq!(fallback.tracks.as_ptr(), score_tracks);
    }
}
