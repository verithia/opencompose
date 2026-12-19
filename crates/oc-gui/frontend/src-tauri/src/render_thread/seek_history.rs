//! Keep exact sustain history on the signal paths that depend on it.

use super::*;
use crate::first_block::{HistoryUnavailable, SeekHistoryProgress};
use oc_engine::graph::SeekHistoryGraph;

pub(super) struct ExactSeek {
    suspended_tracks: Vec<bool>,
    suspended_lanes: Vec<bool>,
    restore_lane: usize,
    progress: SeekHistoryProgress,
}

impl ExactSeek {
    pub(super) fn suspended_lanes(&self) -> &[bool] {
        &self.suspended_lanes
    }

    pub(super) fn suspends_tracks(&self) -> bool {
        self.suspended_tracks.contains(&true)
    }

    fn build(state: &RenderState, target: u64) -> Option<Self> {
        let exact: Vec<_> = state
            .sustain_history
            .iter()
            .enumerate()
            .map(|(lane, history)| {
                state.preview_keeps_lane(lane) && history.requires_replay(target)
            })
            .collect();
        let exact_lanes = exact.iter().filter(|&&lane| lane).count() as u64;
        if exact_lanes == 0 {
            return None;
        }
        let mut suspended_tracks = vec![true; state.num_tracks];
        for (&exact, &track) in exact.iter().zip(&state.source_tracks) {
            if exact {
                suspended_tracks[track] = false;
            }
        }
        let mut suspended_lanes = Vec::new();
        let mut replay_lanes = (0..state.renderers.len())
            .filter(|&lane| state.preview_keeps_lane(lane))
            .count() as u64;
        let history_unavailable = match state.scope_seek(&suspended_tracks) {
            Ok(()) if state.playing => {
                suspended_lanes.extend(state.source_tracks.iter().enumerate().map(
                    |(lane, &track)| state.preview_keeps_lane(lane) && suspended_tracks[track],
                ));
                replay_lanes -= suspended_lanes
                    .iter()
                    .filter(|&&suspended| suspended)
                    .count() as u64;
                None
            }
            Ok(()) => {
                suspended_tracks.clear();
                None
            }
            Err(reason) => {
                suspended_tracks.clear();
                Some(reason)
            }
        };
        Some(Self {
            suspended_tracks,
            suspended_lanes,
            restore_lane: 0,
            progress: SeekHistoryProgress {
                start_frame: state.render_cursor,
                current_frame: state.render_cursor,
                target_frame: target,
                exact_lanes,
                replay_lanes,
                lane_frames: 0,
                history_unavailable,
            },
        })
    }
}

impl RenderState {
    fn scope_seek(&self, suspended: &[bool]) -> Result<(), HistoryUnavailable> {
        if self.deferred.is_some() {
            return Err(HistoryUnavailable::DeferredSources);
        }
        if !self.clip_lanes.is_empty() {
            return Err(HistoryUnavailable::ClipInputs);
        }
        if let Some(graph) = &self.graph {
            graph
                .independent_seek_tracks()
                .map_err(|reason| match reason {
                    SeekHistoryGraph::SharedRouting => HistoryUnavailable::SharedRouting,
                    SeekHistoryGraph::ExternalTrackInputs => {
                        HistoryUnavailable::ExternalTrackInputs
                    }
                    SeekHistoryGraph::RouteDelay => HistoryUnavailable::RouteDelay,
                    SeekHistoryGraph::Analysis => HistoryUnavailable::Analysis,
                })?;
        }
        if self
            .source_tracks
            .iter()
            .zip(&self.renderers)
            .enumerate()
            .any(|(lane, (&track, source))| {
                self.preview_keeps_lane(lane)
                    && suspended[track]
                    && source.chase_batch_messages().is_some()
            })
        {
            return Err(HistoryUnavailable::HostedReducedSource);
        }
        Ok(())
    }

    pub(super) fn configure_exact_seek(&mut self, target: u64) -> Result<(), String> {
        let Some(mut history) = ExactSeek::build(self, target) else {
            self.exact_seek = None;
            return Ok(());
        };
        let missing_history = (self.history_graph_gap && history.suspended_tracks.is_empty())
            || self.history_gaps.iter().enumerate().any(|(lane, &gap)| {
                self.preview_keeps_lane(lane)
                    && gap
                    && history.suspended_lanes.get(lane) != Some(&true)
            });
        let deferred =
            history.progress.history_unavailable == Some(HistoryUnavailable::DeferredSources);
        if self.dsp_cursor != 0 && (missing_history || deferred) {
            self.rewind_for_seek()?;
            history.progress.start_frame = 0;
            history.progress.current_frame = 0;
        } else if target < self.dsp_cursor {
            // Already rendered audio covers this seek. Keep the staged block
            // and its source state together through the destination.
            history.suspended_tracks.clear();
            history.suspended_lanes.clear();
            history.progress.replay_lanes = 0;
        }
        if let Some(graph) = &mut self.graph {
            for (&suspended, chain) in history.suspended_tracks.iter().zip(&mut graph.track_chains)
            {
                if suspended {
                    chain.reset();
                    self.history_graph_gap = true;
                }
            }
        }
        for (gap, &suspended) in self.history_gaps.iter_mut().zip(&history.suspended_lanes) {
            *gap |= suspended;
        }
        self.exact_seek = Some(history);
        Ok(())
    }

    pub(super) fn replan_exact_seek(&mut self) -> Result<(), String> {
        if self.exact_seek.is_some()
            && let Some(target) = self.seek_target
        {
            self.configure_exact_seek(target)?;
            self.update_preroll_deadline();
        }
        Ok(())
    }

    pub(super) fn publish_seek_history(&self, trace: &FirstBlock) {
        if let Some(seq) = self.seek_trace_seq {
            trace.publish_seek_history(
                seq,
                self.exact_seek.as_ref().map(|history| history.progress),
            );
        }
    }

    pub(super) fn clear_seek_history(&mut self, trace: &FirstBlock) {
        if let Some(seq) = self.seek_trace_seq.take() {
            trace.publish_seek_history(seq, None);
        }
    }

    pub(super) fn set_seek_graph_suspension(&mut self, enable: bool) {
        if let Some(graph) = &mut self.graph {
            let tracks = self
                .exact_seek
                .as_ref()
                .filter(|_| enable)
                .map_or(&[][..], |history| history.suspended_tracks.as_slice());
            graph.set_seek_track_suspension(tracks);
        }
    }

    pub(super) fn advance_seek_progress(&mut self, frames: u64) {
        if let Some(history) = &mut self.exact_seek {
            history.progress.current_frame = self.render_cursor;
            history.progress.lane_frames = history
                .progress
                .lane_frames
                .saturating_add(frames.saturating_mul(history.progress.replay_lanes));
        }
    }

    pub(super) fn finish_exact_seek_slice(&mut self, target: u64) -> Result<bool, String> {
        let Some(history) = &mut self.exact_seek else {
            return Ok(true);
        };
        let Some(lane) = (history.restore_lane..history.suspended_lanes.len())
            .find(|&lane| history.suspended_lanes[lane])
        else {
            return Ok(true);
        };
        history.restore_lane = lane + 1;
        self.restore_reduced_seek_lane(lane, target)?;
        Ok(false)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const TARGET: u64 = 12_000;
    const RATE: u32 = 8_000;
    const HEAD: usize = 512;

    fn fixture(coupled: bool) -> Project {
        let master = if coupled {
            "\n@master\n  effects:\n    - gain: factor=0.5\n"
        } else {
            ""
        };
        oc_dsl::parse(&format!(
            r#"@project
  tempo: 120
@preset main | source: builtin, plugin: "builtin.open_synth"
  params: {{amp.release: 0.02s}}
@track exact | preset: main, instrument: synth/lead
  automation: sustain {{1:1=100%}}
  @phrase lead [1:1 - 3:1]
    C4 q mf
@track ordinary | preset: main, instrument: synth/lead
  @phrase busy [1:1 - 1:4]
    G3 16th
    G4 16th
    G5 16th
    G6 16th
    C4 16th
    C5 16th
    C6 16th
    C7 16th
{master}"#
        ))
        .unwrap()
    }

    fn uninterrupted(project: &Project) -> Vec<f32> {
        let mut state = RenderState::new(RATE);
        state.load_project(project, PathBuf::new()).unwrap();
        while state.render_cursor < TARGET {
            let frames = (TARGET - state.render_cursor).min(CHUNK_FRAMES as u64);
            assert_eq!(
                state.render_chunk(frames as usize).len(),
                frames as usize * 2
            );
        }
        state.render_chunk(HEAD)
    }

    fn finish_seek(state: &mut RenderState) {
        for _ in 0..100 {
            if state.seek_target.is_none() {
                return;
            }
            state.preroll_chunk();
            assert!(state.render_error.is_none(), "{:?}", state.render_error);
        }
        panic!("seek did not finish");
    }

    struct CountFrames(Arc<AtomicU64>);

    impl oc_audio::AudioEffect for CountFrames {
        fn process(&mut self, buffer: &mut [f32], _: u32) {
            self.0
                .fetch_add((buffer.len() / 2) as u64, Ordering::Relaxed);
        }

        fn set_param(&mut self, _: &str, _: f64) {}

        fn get_param(&self, _: &str) -> Option<f64> {
            None
        }

        fn reset(&mut self) {}

        fn name(&self) -> &str {
            "Seek test frame counter"
        }
    }

    #[test]
    fn track_preview_exact_seek_leaves_the_dormant_lane_at_origin() {
        let project = fixture(false);
        let mut state = RenderState::new(RATE);
        state.load_project(&project, PathBuf::new()).unwrap();
        let mut preview = project.clone();
        preview.tracks[0].mix.mute = true;
        state
            .load_track_preview(
                std::borrow::Cow::Borrowed(&preview),
                PathBuf::new(),
                None,
                TARGET,
            )
            .unwrap();
        let dormant = state
            .source_tracks
            .iter()
            .position(|&track| track == 0)
            .unwrap();
        assert!(!state.preview_keeps_lane(dormant));
        state.start_playing();
        state.seek_to(TARGET).unwrap();
        assert!(state.exact_seek.is_none());
        state.abandon_preroll().unwrap();
        assert_eq!(state.track_event_cursors[dormant], 0);
    }

    #[test]
    fn independent_lanes_and_effects_do_not_advance_during_exact_seek() {
        let project = fixture(false);
        let expected = uninterrupted(&project);
        assert!(expected.iter().any(|sample| sample.abs() > 0.001));
        for workers in [None, Some(2)] {
            let mut state = RenderState::new(RATE);
            state.block_workers = workers.map(|count| {
                oc_engine::block_workers::BlockWorkers::new(count, "seek-test", || {}).unwrap()
            });
            state.load_project(&project, PathBuf::new()).unwrap();
            let ordinary = state
                .source_tracks
                .iter()
                .position(|&track| track == 1)
                .unwrap();
            let track_frames = Arc::new(AtomicU64::new(0));
            let source_frames = Arc::new(AtomicU64::new(0));
            state.graph.as_mut().unwrap().track_chains[1]
                .effects
                .push(Box::new(CountFrames(Arc::clone(&track_frames))));
            state.source_chains[ordinary]
                .effects
                .push(Box::new(CountFrames(Arc::clone(&source_frames))));
            state.prepare_streaming().unwrap();

            state.start_playing();
            state.preroll_budget = std::time::Duration::ZERO;
            state.seek_to(TARGET).unwrap();
            assert!(!state.preroll_expired());
            assert_eq!(state.preroll_chunk(), CHUNK_FRAMES as u64);
            assert_eq!(state.track_event_cursors[ordinary], 0);
            finish_seek(&mut state);
            assert!(state.track_event_cursors[ordinary] > 0);
            assert_eq!(track_frames.load(Ordering::Relaxed), 0);
            assert_eq!(source_frames.load(Ordering::Relaxed), 0);
            let progress = state.exact_seek.as_ref().unwrap().progress;
            assert_eq!(progress.exact_lanes, 1);
            assert_eq!(progress.replay_lanes, 1);
            assert_eq!(progress.lane_frames, TARGET);
            assert_eq!(progress.history_unavailable, None);
            assert_eq!(state.render_chunk(HEAD), expected);
            assert_eq!(track_frames.load(Ordering::Relaxed), HEAD as u64);
            assert_eq!(source_frames.load(Ordering::Relaxed), HEAD as u64);
        }
    }

    #[test]
    fn exact_seek_recovers_a_lane_reduced_by_an_earlier_seek() {
        // The exact dependency appears only after this key has sounded for
        // two beats. The preceding zero-budget jump releases it.
        let project = oc_dsl::authored::parse(
            r#"@project
  tempo: 120
@preset main | source: builtin, plugin: "builtin.open_synth"
@clip notes
  - keys | preset: main
    @0 C4 w
    @2 cc64 127
@track exact
  clip: notes [0 - 8]"#,
        )
        .unwrap()
        .lower()
        .unwrap();
        let expected = uninterrupted(&project);
        assert!(expected.iter().any(|sample| sample.abs() > 0.001));
        let mut state = RenderState::new(RATE);
        state.load_project(&project, PathBuf::new()).unwrap();
        state.start_playing();
        state.preroll_budget = std::time::Duration::ZERO;
        state.seek_to(7_000).unwrap();
        assert!(state.preroll_expired());
        state.finish_expired_preroll().unwrap();

        state.seek_to(TARGET).unwrap();
        assert_eq!(state.render_cursor, 0);
        finish_seek(&mut state);
        assert_eq!(state.render_chunk(HEAD), expected);
    }

    #[test]
    fn exact_seek_preserves_voices_held_by_an_mpe_master_pedal() {
        let project = oc_dsl::parse(
            r#"@project
  tempo: 120
  mpe: {lower: 2-3, bend_range: 48}
@preset main | source: builtin, plugin: "builtin.open_synth"
@track exact | preset: main, instrument: synth/lead, channel: 1
  @phrase lead [1:1 - 3:1]
    @0 pedal down
    @0 C4 q
    @0.25 E4 q
    @4 pedal up"#,
        )
        .unwrap();
        let expected = uninterrupted(&project);
        assert!(expected.iter().any(|sample| sample.abs() > 0.001));

        let mut state = RenderState::new(RATE);
        state.load_project(&project, PathBuf::new()).unwrap();
        state.start_playing();
        state.preroll_budget = std::time::Duration::ZERO;
        state.seek_to(TARGET).unwrap();
        assert!(!state.preroll_expired());
        finish_seek(&mut state);
        assert_eq!(state.render_chunk(HEAD), expected);

        state.seek_to(17_000).unwrap();
        assert!(state.preroll_expired());
    }

    #[test]
    fn an_ordinary_seek_reconstructs_lanes_suspended_by_an_interrupted_exact_seek() {
        let project = oc_dsl::authored::parse(
            r#"@project
  tempo: 120
@preset main | source: builtin, plugin: "builtin.open_synth"
@clip held
  - keys | preset: main
    @0 C4 w
    @2 cc64 127
@clip ordinary
  - keys | preset: main
    @0 G4 w
@track exact
  clip: held [0 - 8]
@track ordinary
  clip: ordinary [0 - 8]"#,
        )
        .unwrap()
        .lower()
        .unwrap();
        let mut continuous = RenderState::new(RATE);
        continuous.load_project(&project, PathBuf::new()).unwrap();
        continuous.render_chunk(CHUNK_FRAMES);
        let expected = continuous.render_chunk(HEAD);

        let mut state = RenderState::new(RATE);
        state.load_project(&project, PathBuf::new()).unwrap();
        state.start_playing();
        state.seek_to(TARGET).unwrap();
        assert_eq!(state.preroll_chunk(), CHUNK_FRAMES as u64);
        assert_eq!(state.track_event_cursors[1], 0);

        let cursor = state.render_cursor;
        state.seek_to(cursor).unwrap();
        assert!(state.exact_seek.is_none());
        finish_seek(&mut state);
        assert_eq!(state.render_chunk(HEAD), expected);
    }

    #[test]
    fn a_new_seek_cancels_an_exact_fallback_after_one_chunk() {
        let project = fixture(true);
        let mut state = RenderState::new(RATE);
        state.load_project(&project, PathBuf::new()).unwrap();
        state.start_playing();
        state.preroll_budget = std::time::Duration::ZERO;
        state.seek_to(TARGET).unwrap();
        assert_eq!(state.preroll_chunk(), CHUNK_FRAMES as u64);
        let progress = state.exact_seek.as_ref().unwrap().progress;
        assert_eq!(progress.current_frame, CHUNK_FRAMES as u64);
        assert_eq!(progress.replay_lanes, 2);
        assert_eq!(
            progress.history_unavailable,
            Some(HistoryUnavailable::SharedRouting)
        );

        state.seek_to(0).unwrap();
        assert!(state.seek_target.is_none());
        assert!(state.exact_seek.is_none());
        assert_eq!(state.track_event_cursors, vec![0; 2]);
        let mut baseline = RenderState::new(RATE);
        baseline.load_project(&project, PathBuf::new()).unwrap();
        assert_eq!(state.render_chunk(HEAD), baseline.render_chunk(HEAD));
    }

    #[test]
    fn seek_receipt_reports_exact_fallback_and_delivers_the_held_voice() {
        let project = fixture(true);
        let expected = uninterrupted(&project);
        let handle = RenderThreadHandle::spawn(RATE);
        let playback = &handle.playback;
        let timeout = std::time::Duration::from_secs(5);
        handle.send(RenderCommand::ProjectChanged {
            project: Box::new(project),
            soundfont_path: PathBuf::new(),
            root: None,
            warm: false,
        });
        handle.wait_project_loaded(timeout).unwrap();
        handle.send(RenderCommand::Play {
            start_frame: 0,
            resume: false,
            end_frame: None,
        });
        let start = std::time::Instant::now();
        let mut block = vec![0.0; HEAD * 2];
        while playback.timeline_frames() == 0 {
            crate::audio::streaming_audio_callback(&mut block, playback);
            assert!(start.elapsed() < timeout, "{:?}", handle.load_error());
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        let seq = playback
            .first_block
            .begin_at(crate::first_block::now_ns(), StartPath::Seek);
        let generation = playback.seek_generation.load(Ordering::Acquire);
        handle.send(RenderCommand::TestPrerollBudget(std::time::Duration::ZERO));
        handle.send(RenderCommand::Seek { frame: TARGET });
        while playback.seek_generation.load(Ordering::Acquire) == generation {
            assert!(start.elapsed() < timeout, "{:?}", handle.load_error());
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        let progress = loop {
            crate::audio::streaming_audio_callback(&mut block, playback);
            let snapshot = playback.first_block.snapshot();
            if snapshot.delivered {
                assert_eq!(snapshot.seq, seq);
                break snapshot.seek_history.unwrap();
            }
            assert!(start.elapsed() < timeout, "{:?}", handle.load_error());
            std::thread::sleep(std::time::Duration::from_millis(1));
        };
        assert_eq!(progress.target_frame, TARGET);
        assert_eq!(progress.current_frame, TARGET);
        assert_eq!(progress.exact_lanes, 1);
        assert_eq!(progress.replay_lanes, 2);
        assert_eq!(
            progress.history_unavailable,
            Some(HistoryUnavailable::SharedRouting)
        );
        let fade = crate::audio::RESUME_FADE_FRAMES as usize * 2;
        assert_eq!(&block[fade..], &expected[fade..]);
    }
}
