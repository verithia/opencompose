use super::*;
use std::sync::mpsc::{RecvTimeoutError, channel};
use std::time::Duration;

const TIMEOUT: Duration = Duration::from_secs(5);

fn load(project: Project) -> RenderCommand {
    RenderCommand::ProjectChanged {
        project: Box::new(project),
        soundfont_path: PathBuf::new(),
        root: None,
        warm: false,
    }
}

fn play(start_frame: u64) -> RenderCommand {
    RenderCommand::Play {
        start_frame,
        resume: false,
        end_frame: None,
    }
}

fn barrier(handle: &RenderThreadHandle) -> (Receiver<()>, Sender<()>) {
    let (entered, reached) = channel();
    let (resume, release) = channel();
    handle.send(RenderCommand::TestBarrier { entered, release });
    (reached, resume)
}

/// Park the worker with live audio queued. Only rebuilding the second lane
/// fails, and the missing identifier rejects it before any plugin lookup.
fn arm_failed_rewind(handle: &RenderThreadHandle) -> Sender<()> {
    arm_failed_rewind_on(handle, two_lane_project(true))
}

fn play_with_unrewindable_lane(handle: &RenderThreadHandle, project: Project) {
    let playback = &handle.playback;
    handle.send(load(project));
    handle.wait_project_loaded(TIMEOUT).unwrap();
    let mut lanes = build_lanes(
        &two_lane_project(false),
        &[1],
        Path::new(""),
        8000,
        &playback.instrument_instantiations,
        None,
        Default::default(),
    )
    .unwrap();
    lanes[0].source.mark_non_rewindable();
    let preset = lanes[0].spec.preset.as_mut().unwrap();
    preset.source = Some("vst3".into());
    preset.plugin = None;
    handle.send(RenderCommand::SourcesBuilt { epoch: 1, lanes });
    handle.send(play(0));
    consume_first_audible(handle);
}

fn arm_failed_rewind_on(handle: &RenderThreadHandle, project: Project) -> Sender<()> {
    play_with_unrewindable_lane(handle, project);
    let playback = &handle.playback;
    let (reached, resume) = barrier(handle);
    reached.recv_timeout(TIMEOUT).unwrap();
    // Keep the seam beyond the lookahead so only the toggle causes a rewind.
    playback.set_loop_region(Some(LoopRegion {
        start: 0,
        end: playback.total_frames.load(Ordering::Acquire),
    }));
    playback.set_loop_enabled(true);
    resume
}

fn check_recovered_audio(handle: &RenderThreadHandle) {
    handle.playback.set_loop_region(None);
    exact_seek_preroll(handle);
    let target = 16_000;
    handle.send(RenderCommand::Seek { frame: target });
    handle.send(play(target));
    assert_eq!(consume_first_audible(handle), expected_seek_block(target));
}

fn check_position_recovery(command: RenderCommand) {
    let handle = RenderThreadHandle::spawn(8000);
    let playback = &handle.playback;
    let resume = arm_failed_rewind(&handle);
    let builds = playback.instrument_instantiations.load(Ordering::Acquire);
    let generation = playback.seek_generation.load(Ordering::Acquire);
    let pending_play = matches!(command, RenderCommand::Play { .. }).then_some(2);
    handle.send(command);
    let (reached, finish) = barrier(&handle);
    resume.send(()).unwrap();
    reached.recv_timeout(TIMEOUT).unwrap();

    assert_eq!(
        playback.instrument_instantiations.load(Ordering::Acquire),
        builds + 1
    );
    assert!(handle.load_error().is_some());
    assert!(!playback.active.load(Ordering::Acquire));
    assert!(!playback.ready.load(Ordering::Acquire));
    assert_eq!(
        playback.seek_generation.load(Ordering::Acquire),
        generation + 1
    );
    assert_eq!(playback.play_applied.load(Ordering::Acquire), 1);
    assert_eq!(playback.position_requested.load(Ordering::Acquire), 2);
    assert_eq!(playback.position_applied.load(Ordering::Acquire), 2);
    assert_eq!(
        handle.poll_transport_error(pending_play),
        handle.load_error()
    );
    let mut output = [1.0; 256];
    crate::audio::streaming_audio_callback(&mut output, playback);
    assert_eq!(output, [0.0; 256]);

    handle.send(load(seek_callback_fixture()));
    finish.send(()).unwrap();
    handle.wait_project_loaded(TIMEOUT).unwrap();
    check_recovered_audio(&handle);
}

#[test]
fn failed_loop_rewind_acknowledges_seek_and_allows_replay() {
    check_position_recovery(RenderCommand::Seek { frame: 0 });
}

#[test]
fn failed_loop_rewind_acknowledges_play_without_starting_a_run() {
    check_position_recovery(play(0));
}

#[test]
fn failed_loop_rewind_delivers_the_queued_project_change() {
    let handle = RenderThreadHandle::spawn(8000);
    let resume = arm_failed_rewind(&handle);
    handle.send(load(seek_callback_fixture()));
    resume.send(()).unwrap();
    handle.wait_project_loaded(TIMEOUT).unwrap();
    assert_eq!(handle.playback.project_loads.load(Ordering::Acquire), 2);
    assert!(handle.load_error().is_none());
    check_recovered_audio(&handle);
}

#[test]
fn failed_loop_rewind_cannot_report_a_failure_for_a_pending_replacement() {
    let handle = RenderThreadHandle::spawn(8000);
    let resume = arm_failed_rewind(&handle);
    handle.send(RenderCommand::Seek { frame: 0 });
    let (reached, finish) = barrier(&handle);
    handle.send(load(seek_callback_fixture()));
    resume.send(()).unwrap();
    reached.recv_timeout(TIMEOUT).unwrap();

    // The caller can observe the worker between the fault and the new load.
    assert!(!handle.playback.project_loaded.load(Ordering::Acquire));
    assert!(handle.load_error().is_none());
    assert_eq!(handle.playback.position_applied.load(Ordering::Acquire), 2);
    finish.send(()).unwrap();
    handle.wait_project_loaded(TIMEOUT).unwrap();
    check_recovered_audio(&handle);
}

#[test]
fn failed_loop_rewind_honors_shutdown_before_the_next_command() {
    let handle = RenderThreadHandle::spawn(8000);
    let resume = arm_failed_rewind(&handle);
    handle.send(RenderCommand::Shutdown);
    let (reached, _finish) = barrier(&handle);
    resume.send(()).unwrap();
    assert_eq!(
        reached.recv_timeout(TIMEOUT),
        Err(RecvTimeoutError::Disconnected)
    );
    assert!(handle.load_error().is_some());
}

#[test]
fn failed_loop_rewind_reports_the_last_queued_projects_own_error() {
    let handle = RenderThreadHandle::spawn(8000);
    let resume = arm_failed_rewind(&handle);
    handle.send(load(seek_callback_fixture()));
    let (reached, finish) = barrier(&handle);
    let mut invalid = tone_project();
    invalid.properties.tempo = 0.0;
    let expected = ProjectClock::new(&invalid.properties).unwrap_err();
    handle.send(load(invalid));
    resume.send(()).unwrap();
    reached.recv_timeout(TIMEOUT).unwrap();
    assert_eq!(handle.playback.project_loads.load(Ordering::Acquire), 2);
    assert!(!handle.playback.project_loaded.load(Ordering::Acquire));
    assert!(handle.load_error().is_none());
    finish.send(()).unwrap();
    assert_eq!(handle.wait_project_loaded(TIMEOUT), Err(expected.clone()));
    assert_eq!(handle.poll_transport_error(None), Some(expected));
    assert_eq!(handle.playback.project_loads.load(Ordering::Acquire), 3);
}

fn live_audio_at_rewind() -> (crate::audio::AudioState, Sender<()>) {
    use crate::audio::{AudioState, PlaybackState};

    let mut audio = AudioState::new();
    audio.sample_rate = 8000;
    audio.streaming_active = true;
    audio.playback_state = PlaybackState::Playing;
    let handle = RenderThreadHandle::spawn(8000);
    let resume = arm_failed_rewind(&handle);
    audio.render_thread = Some(handle);
    audio.render_dirty = false;
    (audio, resume)
}

fn interrupted_edit() -> crate::audio::AudioState {
    let (mut audio, resume) = live_audio_at_rewind();
    audio.preload_project(&seek_callback_fixture());
    resume.send(()).unwrap();
    let handle = audio.render_thread.as_ref().unwrap();
    handle.wait_project_loaded(TIMEOUT).unwrap();
    assert!(handle.load_error().is_none());
    assert!(!handle.playback.active.load(Ordering::Acquire));
    audio
}

#[test]
fn live_edit_reports_interrupted_playback_after_a_successful_reload() {
    let mut audio = interrupted_edit();
    let clock = ProjectClock::new(&seek_callback_fixture().properties).unwrap();
    let stopped = audio.transport_snapshot(&clock).unwrap();
    assert!(!stopped.playing);
    assert!(stopped.status.is_some());
    assert!(!stopped.starting);
    assert_eq!(
        audio.transport_snapshot(&clock).unwrap().status,
        stopped.status
    );
}

#[test]
fn live_edit_interruption_respects_manual_transport_intent() {
    let mut audio = interrupted_edit();
    let project = seek_callback_fixture();
    let clock = ProjectClock::new(&project.properties).unwrap();
    let handle = audio.render_thread.as_ref().unwrap();
    let (reached, resume) = barrier(handle);
    reached.recv_timeout(TIMEOUT).unwrap();
    let frame = handle.playback.timeline_frames();
    exact_seek_preroll(handle);
    audio.play(&project, &mut Default::default()).unwrap();
    let queued = audio.transport_snapshot(&clock).unwrap();
    assert!(queued.playing && queued.starting && queued.status.is_none());
    resume.send(()).unwrap();
    assert_eq!(
        consume_first_audible(audio.render_thread.as_ref().unwrap()),
        expected_seek_block(frame)
    );
    let playing = audio.transport_snapshot(&clock).unwrap();
    assert!(playing.playing && !playing.starting && playing.status.is_none());

    let mut audio = interrupted_edit();
    audio.pause();
    let paused = audio.transport_snapshot(&clock).unwrap();
    assert!(!paused.playing && paused.status.is_none());
    assert_eq!(audio.playback_state, crate::audio::PlaybackState::Paused);

    let mut audio = interrupted_edit();
    audio.stop();
    let stopped = audio.transport_snapshot(&clock).unwrap();
    assert!(!stopped.playing && stopped.status.is_none());
    assert_eq!(audio.playback_state, crate::audio::PlaybackState::Stopped);
}

fn control_project() -> Project {
    oc_dsl::parse(
        r#"@project
  tempo: 120
@preset controls
  source: builtin
  plugin: "builtin.open_synth"
  params: {macro.8: 1}
@preset tone
  source: builtin
  plugin: "builtin.test_tone"
@track lead | preset: tone, instrument: synth/lead
  effects:
    - gain: factor=1
    - gain: factor=1
  @phrase p [1:1 - 2:1]
    C4 w
@master
  gain_automation: linear [1:1 - 2:1] {1:1=1, 1:3=1}
@control_link amount
  from: macro(8, controls)
  -> track: lead, param: fx1.factor, formula: linear
@control_link performance
  from: cc(74, 2)
  -> track: lead, param: fx2.factor, formula: midi_unit
"#,
    )
    .unwrap()
}

#[test]
fn failed_loop_rewind_retires_the_queued_macro_preview_before_loading() {
    let macros = Arc::new(PresetMacroInput::default());
    let handle = RenderThreadHandle::spawn_with_controls(8000, None, Some(Arc::clone(&macros)));
    let mut project = control_project();
    project
        .tracks
        .push(two_lane_project(true).tracks.pop().unwrap());
    let resume = arm_failed_rewind_on(&handle, project);
    let token = macros.begin("controls", 8).unwrap().unwrap();
    assert!(macros.update("controls", 8, &token, 0.25));
    handle.send(RenderCommand::EndPresetMacroPreview {
        preset: "controls".into(),
        index: 8,
        token: token.clone(),
    });
    let (reached, finish) = barrier(&handle);
    resume.send(()).unwrap();
    reached.recv_timeout(TIMEOUT).unwrap();
    assert!(!macros.update("controls", 8, &token, 0.5));
    assert_eq!(handle.playback.sounding_voices.load(Ordering::Acquire), 0);
    finish.send(()).unwrap();
}

#[test]
fn failed_loop_rewind_keeps_macro_midi_and_touch_controls_on_the_new_graph() {
    let midi = Arc::new(MidiControlInput::default());
    let macros = Arc::new(PresetMacroInput::default());
    let handle = RenderThreadHandle::spawn_with_controls(
        8000,
        Some(Arc::clone(&midi)),
        Some(Arc::clone(&macros)),
    );
    let resume = arm_failed_rewind(&handle);
    handle.send(load(control_project()));
    resume.send(()).unwrap();
    handle.wait_project_loaded(TIMEOUT).unwrap();
    handle.playback.set_loop_region(None);

    let token = macros.begin("controls", 8).unwrap().unwrap();
    assert!(macros.update("controls", 8, &token, 0.25));
    midi.publish(1, 74, 64);
    handle
        .touch()
        .begin(&oc_engine::touch::gain_key("master"), 0.5);
    handle.send(play(0));
    let actual = consume_first_audible(&handle);

    let mut reference = RenderState::new(8000);
    reference
        .load_project(&control_project(), PathBuf::new())
        .unwrap();
    let dry = reference.render_chunk(128);
    let gain = 0.25 * (64.0 / 127.0) * 0.5;
    assert!(dry.iter().any(|sample| sample.abs() > 0.05));
    for (value, sample) in actual.iter().zip(dry) {
        assert!((value - sample * gain).abs() < 1e-6);
    }
}

fn check_fallback_play(edit: fn(&mut crate::audio::AudioState, &Project)) {
    let (mut audio, resume) = live_audio_at_rewind();
    let project = seek_callback_fixture();
    let clock = ProjectClock::new(&project.properties).unwrap();
    let handle = audio.render_thread.as_ref().unwrap();
    let frame = handle.playback.timeline_frames();
    handle.playback.set_loop_region(None);
    edit(&mut audio, &project);
    audio.play(&project, &mut Default::default()).unwrap();
    resume.send(()).unwrap();
    let handle = audio.render_thread.as_ref().unwrap();
    assert_eq!(consume_first_audible(handle), expected_seek_block(frame));
    assert_eq!(handle.playback.project_loads.load(Ordering::Acquire), 1);
    let playing = audio.transport_snapshot(&clock).unwrap();
    assert!(playing.playing && !playing.starting && playing.status.is_none());
    assert!(audio.render_thread.as_ref().unwrap().load_error().is_none());
}

#[test]
fn mixer_fallback_starts_a_fresh_run_after_a_failed_loop_rewind() {
    check_fallback_play(crate::audio::AudioState::apply_mixer_change);
}

#[test]
fn chain_fallback_starts_a_fresh_run_after_a_failed_loop_rewind() {
    check_fallback_play(crate::audio::AudioState::apply_chain_change);
}

#[test]
fn polling_before_fallback_dispatch_keeps_the_queued_play() {
    let (mut audio, resume) = live_audio_at_rewind();
    let project = seek_callback_fixture();
    let clock = ProjectClock::new(&project.properties).unwrap();
    let handle = audio.render_thread.as_ref().unwrap();
    let frame = handle.playback.timeline_frames();
    let (reached, dispatch) = barrier(handle);
    audio.apply_mixer_change(&project);
    audio.play(&project, &mut Default::default()).unwrap();
    resume.send(()).unwrap();
    reached.recv_timeout(TIMEOUT).unwrap();
    assert!(audio.render_thread.as_ref().unwrap().load_error().is_some());
    let queued = audio.transport_snapshot(&clock).unwrap();
    assert!(queued.playing && queued.starting && queued.status.is_none());
    dispatch.send(()).unwrap();
    assert_eq!(
        consume_first_audible(audio.render_thread.as_ref().unwrap()),
        expected_seek_block(frame)
    );
    let playing = audio.transport_snapshot(&clock).unwrap();
    assert!(playing.playing && !playing.starting && playing.status.is_none());
}

#[test]
fn fallback_without_play_preserves_the_interrupted_run_diagnostic() {
    let (mut audio, resume) = live_audio_at_rewind();
    let (reached, dispatch) = barrier(audio.render_thread.as_ref().unwrap());
    audio.apply_chain_change(&seek_callback_fixture());
    let handle = audio.render_thread.as_ref().unwrap();
    let (loaded, finish) = barrier(handle);
    resume.send(()).unwrap();
    reached.recv_timeout(TIMEOUT).unwrap();
    let fault = handle.load_error().unwrap();
    dispatch.send(()).unwrap();
    loaded.recv_timeout(TIMEOUT).unwrap();
    assert!(handle.playback.project_loaded.load(Ordering::Acquire));
    assert!(handle.load_error().is_none());
    assert_eq!(handle.poll_transport_error(None), Some(fault));
    finish.send(()).unwrap();
}

#[test]
fn failed_fallback_reports_its_own_error_even_with_play_pending() {
    let handle = RenderThreadHandle::spawn(8000);
    let resume = arm_failed_rewind(&handle);
    let mut invalid = tone_project();
    invalid.properties.tempo = 0.0;
    let expected = ProjectClock::new(&invalid.properties).unwrap_err();
    handle.send(RenderCommand::ChainChanged {
        project: Box::new(invalid),
        soundfont_path: PathBuf::new(),
    });
    let (reached, dispatch) = barrier(&handle);
    handle.send(play(0));
    let pending = handle.playback.position_requested.load(Ordering::Acquire);
    resume.send(()).unwrap();
    reached.recv_timeout(TIMEOUT).unwrap();
    assert_eq!(handle.load_error(), Some(expected.clone()));
    assert_eq!(handle.poll_transport_error(Some(pending)), Some(expected));
    dispatch.send(()).unwrap();
}

#[test]
fn repeated_edits_keep_the_interrupted_run_until_transport_polls() {
    fn mixer(project: Project) -> RenderCommand {
        RenderCommand::MixerChanged {
            project: Box::new(project),
            soundfont_path: PathBuf::new(),
            requested_ns: crate::first_block::now_ns(),
        }
    }

    fn chain(project: Project) -> RenderCommand {
        RenderCommand::ChainChanged {
            project: Box::new(project),
            soundfont_path: PathBuf::new(),
        }
    }

    let edits: [fn(Project) -> RenderCommand; 3] = [load, mixer, chain];
    for edit in edits {
        let (mut audio, resume) = live_audio_at_rewind();
        let handle = audio.render_thread.as_ref().unwrap();
        let mut invalid = tone_project();
        invalid.properties.tempo = 0.0;
        let error = ProjectClock::new(&invalid.properties).unwrap_err();
        handle.send(edit(invalid));
        let (failed, retry) = barrier(handle);
        resume.send(()).unwrap();
        failed.recv_timeout(TIMEOUT).unwrap();
        assert_eq!(handle.load_error(), Some(error));
        assert!(!handle.playback.project_loaded.load(Ordering::Acquire));

        // The edit recovers the graph before the next transport poll.
        let project = seek_callback_fixture();
        let clock = ProjectClock::new(&project.properties).unwrap();
        handle.send(edit(project.clone()));
        let (loaded, finish) = barrier(handle);
        retry.send(()).unwrap();
        loaded.recv_timeout(TIMEOUT).unwrap();
        assert!(handle.playback.project_loaded.load(Ordering::Acquire));
        assert!(handle.load_error().is_none());
        assert!(!handle.playback.active.load(Ordering::Acquire));
        let frame = handle.playback.timeline_frames();
        exact_seek_preroll(handle);
        let stopped = audio.transport_snapshot(&clock).unwrap();
        assert!(!stopped.playing && !stopped.starting && stopped.status.is_some());

        audio.play(&project, &mut Default::default()).unwrap();
        finish.send(()).unwrap();
        assert_eq!(
            consume_first_audible(audio.render_thread.as_ref().unwrap()),
            expected_seek_block(frame)
        );
        let playing = audio.transport_snapshot(&clock).unwrap();
        assert!(playing.playing && !playing.starting && playing.status.is_none());
    }
}

#[test]
fn unstreamable_clip_edit_stops_running_and_queued_play_until_repaired() {
    use crate::audio::{AudioState, PlaybackState, streaming_audio_callback};

    fn hold_worker(handle: &RenderThreadHandle) -> Sender<()> {
        let (held, resume) = barrier(handle);
        held.recv_timeout(TIMEOUT).unwrap();
        resume
    }

    let source = "@preset p | source: builtin, plugin: \"builtin.open_synth\"\n@clip c\n  - lead | preset: p\n    @0 C4 w\n@track t\n  clip: c [0 - 16]";
    let project = oc_dsl::authored::parse(source).unwrap().lower().unwrap();
    let unsupported =
        oc_dsl::authored::parse(&source.replace("builtin.open_synth", "builtin.unavailable"))
            .unwrap()
            .lower()
            .unwrap();
    let clock = ProjectClock::new(&project.properties).unwrap();
    for queued in [false, true] {
        let mut audio = AudioState::new();
        audio.sample_rate = 8000;
        // Drive the real callback directly, with no device or other consumer.
        audio.streaming_active = true;
        audio.set_automatic_preload(true);
        let handle = RenderThreadHandle::spawn(8000);
        exact_seek_preroll(&handle);
        audio.render_thread = Some(handle);
        let pending = queued.then(|| hold_worker(audio.render_thread.as_ref().unwrap()));
        audio.play(&project, &mut Default::default()).unwrap();
        let handle = audio.render_thread.as_ref().unwrap();
        let resume = if let Some(release) = pending {
            release
        } else {
            consume_first_audible(handle);
            consume_first_audible(handle);
            let release = hold_worker(handle);
            assert!(!audio.transport_snapshot(&clock).unwrap().starting);
            assert!(audio.timeline_cursor_frame() > 0);
            release
        };
        let frame = audio.timeline_cursor_frame();
        audio.refresh_clip_graph(&unsupported);
        assert!(audio.render_dirty);
        assert_eq!(audio.playback_state, PlaybackState::Paused);
        let handle = audio.render_thread.as_ref().unwrap();
        assert!(handle.playback.output_suspended.load(Ordering::Acquire));
        let mut output = [1.0; 256];
        streaming_audio_callback(&mut output, &handle.playback);
        assert_eq!(output, [0.0; 256]);
        let (paused, release) = barrier(handle);
        resume.send(()).unwrap();
        paused.recv_timeout(TIMEOUT).unwrap();
        assert!(!handle.playback.active.load(Ordering::Acquire));
        release.send(()).unwrap();
        let stopped = audio.transport_snapshot(&clock).unwrap();
        assert!(!stopped.playing && !stopped.starting);
        assert_eq!(audio.timeline_cursor_frame(), frame);
        assert!(audio.play(&unsupported, &mut Default::default()).is_err());
        let repaired = seek_callback_fixture();
        audio.refresh_clip_graph(&repaired);
        audio.play(&repaired, &mut Default::default()).unwrap();
        assert_eq!(
            consume_first_audible(audio.render_thread.as_ref().unwrap()),
            expected_seek_block(frame)
        );
    }
}

#[test]
fn a_repaired_project_does_not_hide_a_rejected_play() {
    for failed_seek in [false, true] {
        let handle = RenderThreadHandle::spawn(8000);
        if failed_seek {
            play_with_unrewindable_lane(&handle, two_lane_project(true));
            handle.send(RenderCommand::Pause);
        }
        let (held, resume) = barrier(&handle);
        held.recv_timeout(TIMEOUT).unwrap();
        if !failed_seek {
            let mut invalid = tone_project();
            invalid.properties.tempo = 0.0;
            handle.send(load(invalid));
        }
        handle.send(play(0));
        let request = handle.playback.position_requested.load(Ordering::Acquire);
        let (rejected, retry) = barrier(&handle);
        handle.send(load(seek_callback_fixture()));
        resume.send(()).unwrap();
        rejected.recv_timeout(TIMEOUT).unwrap();
        assert_eq!(
            handle.playback.position_applied.load(Ordering::Acquire),
            request
        );
        assert_ne!(
            handle.playback.play_applied.load(Ordering::Acquire),
            request
        );
        assert_eq!(handle.poll_transport_error(Some(request)), None);
        retry.send(()).unwrap();
        handle.wait_project_loaded(TIMEOUT).unwrap();
        assert_eq!(handle.load_error(), None);
        assert!(handle.poll_transport_error(Some(request)).is_some());
        assert_eq!(handle.poll_transport_error(Some(request)), None);
        check_recovered_audio(&handle);
    }
}

#[test]
fn a_repaired_project_does_not_hide_a_failed_live_reload() {
    let handle = RenderThreadHandle::spawn(8000);
    handle.send(load(tone_project()));
    handle.wait_project_loaded(TIMEOUT).unwrap();
    handle.send(play(0));
    consume_first_audible(&handle);
    let mut invalid = tone_project();
    invalid.properties.tempo = 0.0;
    let expected = ProjectClock::new(&invalid.properties).unwrap_err();
    handle.send(load(invalid));
    assert_eq!(handle.wait_project_loaded(TIMEOUT), Err(expected.clone()));
    handle.send(load(tone_project()));
    handle.wait_project_loaded(TIMEOUT).unwrap();
    assert_eq!(handle.load_error(), None);
    assert_eq!(handle.poll_transport_error(None), Some(expected));
    assert_eq!(handle.poll_transport_error(None), None);
}

#[test]
fn a_repaired_project_does_not_hide_a_failed_background_source() {
    let handle = RenderThreadHandle::spawn(8000);
    handle.send(load(tone_project()));
    handle.wait_project_loaded(TIMEOUT).unwrap();
    handle.send(play(0));
    consume_first_audible(&handle);
    let (held, resume) = barrier(&handle);
    held.recv_timeout(TIMEOUT).unwrap();
    handle.send(RenderCommand::SourceBuildFailed {
        epoch: 1,
        error: "background source failed".into(),
    });
    handle.send(load(tone_project()));
    resume.send(()).unwrap();
    handle.wait_project_loaded(TIMEOUT).unwrap();
    assert!(handle.load_error().is_none());
    assert!(!handle.playback.active.load(Ordering::Acquire));
    assert_eq!(
        handle.poll_transport_error(None).as_deref(),
        Some("background source failed")
    );
    assert_eq!(handle.poll_transport_error(None), None);
}

#[test]
fn only_the_newest_queued_load_can_claim_build_progress() {
    let handle = RenderThreadHandle::spawn(8000);
    let (start, release) = barrier(&handle);
    start.recv_timeout(TIMEOUT).unwrap();
    handle.send(load(tone_project()));
    let (between, advance) = barrier(&handle);
    handle.send(load(tone_project()));
    release.send(()).unwrap();
    between.recv_timeout(TIMEOUT).unwrap();
    {
        let report = handle.playback.worker_report.lock().unwrap();
        assert_eq!(report.queued, 1);
        assert_eq!(report.build_generation, None);
    }
    advance.send(()).unwrap();
    handle.wait_project_loaded(TIMEOUT).unwrap();
    assert!(
        handle
            .playback
            .worker_report
            .lock()
            .unwrap()
            .build_generation
            .is_some()
    );
    let (held, resume) = barrier(&handle);
    held.recv_timeout(TIMEOUT).unwrap();
    handle.send(load(tone_project()));
    assert_eq!(
        handle
            .playback
            .worker_report
            .lock()
            .unwrap()
            .build_generation,
        None
    );
    resume.send(()).unwrap();
}
