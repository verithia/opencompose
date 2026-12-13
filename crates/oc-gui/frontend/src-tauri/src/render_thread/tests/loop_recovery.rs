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
    let playback = &handle.playback;
    handle.send(load(two_lane_project(true)));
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
    assert_eq!(handle.wait_project_loaded(TIMEOUT), Err(expected));
    assert_eq!(handle.playback.project_loads.load(Ordering::Acquire), 3);
}
