//! An edit that ends the arrangement before the cursor settles the transport.
//!
//! Each case drives the edit command the DSL panel calls, against a playing or
//! paused transport with simulated output, and reads back the same reply and
//! transport state the panel receives.

use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use crate::audio::PlaybackState;
use crate::commands::project::update_dsl_inner;
use crate::commands::transport::{pause_inner, play_inner, seek_inner, transport_state_inner};
use crate::state::AppState;

use super::support::{TempDir, state_with_project};

/// Eight bars at 120 bpm: sixteen written seconds.
const LONG: &str = r#"@project "Long"
  tempo: 120
@preset tone
  source: builtin
  plugin: "builtin.test_tone"
@track lead | preset: tone, instrument: synth/lead
  @phrase melody [1:1 - 9:1]
    C4 w mf
    D4 w mf
    E4 w mf
    F4 w mf
    G4 w mf
    A4 w mf
    B4 w mf
    C5 w mf
"#;

/// Two bars: four written seconds.
const SHORT: &str = r#"@project "Short"
  tempo: 120
@preset tone
  source: builtin
  plugin: "builtin.test_tone"
@track lead | preset: tone, instrument: synth/lead
  @phrase melody [1:1 - 3:1]
    C4 w mf
    D4 w mf
"#;

const EMPTY: &str = "@project \"Empty\"\n  tempo: 120\n";

/// Play `LONG` until output flows, then move the cursor to `beat`.
fn playing_at(name: &str, beat: f64) -> (AppState, TempDir) {
    let dir = TempDir::new(name);
    let state = state_with_project(LONG, dir.path());
    play_inner(&state).unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    while state.lock_inner().audio.simulated_output_heard_blocks() == 0 {
        assert!(
            Instant::now() < deadline,
            "the long arrangement never played"
        );
        std::thread::sleep(Duration::from_millis(1));
    }
    seek_inner(beat, &state).unwrap();
    (state, dir)
}

fn seconds_of(state: &AppState) -> f64 {
    transport_state_inner(state).unwrap().position_seconds
}

#[test]
fn a_shorter_arrangement_pauses_a_playing_cursor_at_its_written_end() {
    let (state, _dir) = playing_at("settle-playing", 20.0);
    assert!(seconds_of(&state) > 9.0);

    let reply = {
        let mut inner = state.lock_inner();
        update_dsl_inner(SHORT.into(), &mut inner).unwrap().0
    };
    assert_eq!(reply.duration_seconds, 4.0);
    let settled = reply
        .settled_transport
        .expect("the reply carries the moved cursor");
    assert!((settled.position_seconds - 4.0).abs() < 1e-3, "{settled:?}");
    assert!((settled.position_beats - 8.0).abs() < 1e-3, "{settled:?}");
    // The new document's load may already have begun by reply time, and
    // other tests in this process load documents too; what never appears is
    // a load the edit retired.
    if let Some(build) = &settled.build {
        assert!(
            build.generation > reply.build_generation,
            "the replaced document's load is not reported: {build:?} at floor {}",
            reply.build_generation
        );
    }

    assert_eq!(
        state.lock_inner().audio.playback_state,
        PlaybackState::Paused
    );
    let polled = transport_state_inner(&state).unwrap();
    assert!(!polled.playing);
    assert!((polled.position_seconds - 4.0).abs() < 1e-3, "{polled:?}");
}

#[test]
fn an_empty_arrangement_parks_the_cursor_at_zero() {
    let (state, _dir) = playing_at("settle-empty", 20.0);
    let reply = {
        let mut inner = state.lock_inner();
        update_dsl_inner(EMPTY.into(), &mut inner).unwrap().0
    };
    assert_eq!(reply.duration_seconds, 0.0);
    let settled = reply
        .settled_transport
        .expect("the reply carries the moved cursor");
    assert_eq!(settled.position_seconds, 0.0);
    assert_eq!(
        state.lock_inner().audio.playback_state,
        PlaybackState::Paused
    );

    // Once the worker holds the empty document its rendition keeps a ring-out
    // after the written end; the parked cursor stays at the written end.
    let playback = state
        .lock_inner()
        .audio
        .render_thread
        .as_ref()
        .unwrap()
        .playback
        .clone();
    let deadline = Instant::now() + Duration::from_secs(5);
    while !playback.project_loaded.load(Ordering::Acquire) {
        assert!(Instant::now() < deadline, "the empty document never loaded");
        std::thread::sleep(Duration::from_millis(1));
    }
    let polled = transport_state_inner(&state).unwrap();
    assert!(!polled.playing);
    assert_eq!(polled.position_seconds, 0.0);
}

#[test]
fn a_paused_cursor_past_the_new_end_moves_to_it() {
    let (state, _dir) = playing_at("settle-paused", 20.0);
    pause_inner(&state).unwrap();
    let reply = {
        let mut inner = state.lock_inner();
        update_dsl_inner(SHORT.into(), &mut inner).unwrap().0
    };
    let settled = reply
        .settled_transport
        .expect("the reply carries the moved cursor");
    assert!((settled.position_seconds - 4.0).abs() < 1e-3, "{settled:?}");
    assert!((seconds_of(&state) - 4.0).abs() < 1e-3);
}

#[test]
fn a_cursor_inside_the_new_arrangement_keeps_playing() {
    let (state, _dir) = playing_at("settle-inside", 4.0);
    assert!(seconds_of(&state) < 4.0);
    let reply = {
        let mut inner = state.lock_inner();
        update_dsl_inner(SHORT.into(), &mut inner).unwrap().0
    };
    assert_eq!(reply.settled_transport, None);
    assert_eq!(
        state.lock_inner().audio.playback_state,
        PlaybackState::Playing
    );
}

#[test]
fn an_edit_that_does_not_shorten_leaves_a_cursor_in_the_ring_out_alone() {
    let (state, _dir) = playing_at("settle-ring-out", 33.0);
    // Past the sixteen written seconds, inside the rendition's tail.
    assert!(seconds_of(&state) > 16.0);
    let lengthened = LONG.replace("C5 w mf", "C5 w f");
    let reply = {
        let mut inner = state.lock_inner();
        update_dsl_inner(lengthened, &mut inner).unwrap().0
    };
    assert_eq!(reply.settled_transport, None);
    assert_ne!(
        state.lock_inner().audio.playback_state,
        PlaybackState::Paused
    );
}

#[test]
fn the_settled_cursor_stops_being_reported_once_the_transport_moves() {
    let (state, _dir) = playing_at("settle-ends", 20.0);
    {
        let mut inner = state.lock_inner();
        update_dsl_inner(SHORT.into(), &mut inner).unwrap();
    }
    let again = crate::commands::shared::snapshot(&state.lock_inner());
    assert!(
        again.settled_transport.is_some(),
        "it holds while the cursor rests there"
    );

    seek_inner(2.0, &state).unwrap();
    let moved = crate::commands::shared::snapshot(&state.lock_inner());
    assert_eq!(moved.settled_transport, None);
}

#[test]
fn a_failed_edit_leaves_a_playing_transport_alone() {
    let (state, _dir) = playing_at("settle-failed", 20.0);
    let mut inner = state.lock_inner();
    update_dsl_inner("@project \"Broken\n  tempo: \n@@".into(), &mut inner).unwrap_err();
    assert_eq!(inner.audio.playback_state, PlaybackState::Playing);
    assert_eq!(
        crate::commands::shared::snapshot(&inner).settled_transport,
        None
    );
}

fn shortened(name: &str) -> (AppState, TempDir) {
    let (state, dir) = playing_at(name, 20.0);
    update_dsl_inner(SHORT.into(), &mut state.lock_inner()).unwrap();
    let parked = transport_state_inner(&state).unwrap();
    assert!(!parked.playing);
    assert_eq!(parked.position_seconds, 4.0);
    (state, dir)
}

#[test]
fn play_at_the_edit_endpoint_restarts_with_new_audio() {
    let (state, _dir) = shortened("restart-shortened");
    let heard = state.lock_inner().audio.simulated_output_heard_blocks();
    let start = play_inner(&state).unwrap();
    assert!(start.playing && start.position_seconds < 1.0, "{start:?}");
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let playing = transport_state_inner(&state).unwrap();
        assert!(
            playing.playing && playing.position_seconds < 2.0,
            "{playing:?}"
        );
        if !playing.starting
            && playing.position_seconds > 0.0
            && state.lock_inner().audio.simulated_output_heard_blocks() > heard
        {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "missing audio from the opening bar"
        );
        std::thread::sleep(Duration::from_millis(1));
    }
}

#[test]
fn a_seek_to_the_same_endpoint_replaces_the_edit_position() {
    let (state, _dir) = shortened("seek-endpoint");
    seek_inner(8.0, &state).unwrap();
    assert_eq!(
        crate::commands::shared::snapshot(&state.lock_inner()).settled_transport,
        None
    );
    let start = play_inner(&state).unwrap();
    assert!(start.playing && start.position_seconds >= 4.0, "{start:?}");
}

#[test]
fn extending_the_arrangement_keeps_the_parked_position_inside_it() {
    let (state, _dir) = shortened("extend-shortened");
    let reply = update_dsl_inner(LONG.into(), &mut state.lock_inner())
        .unwrap()
        .0;
    assert_eq!(reply.settled_transport, None);
    let start = play_inner(&state).unwrap();
    assert!((4.0..5.0).contains(&start.position_seconds), "{start:?}");
}

#[test]
fn a_different_seek_after_a_trim_plays_the_requested_bar() {
    let (state, _dir) = shortened("seek-after-trim");
    seek_inner(4.0, &state).unwrap();
    let start = play_inner(&state).unwrap();
    assert!((2.0..3.0).contains(&start.position_seconds), "{start:?}");
}

#[test]
fn pausing_in_the_tail_resumes_in_the_tail() {
    let (state, _dir) = playing_at("resume-tail", 33.0);
    let paused = pause_inner(&state).unwrap();
    assert!(paused.position_seconds > 16.0);
    let resumed = play_inner(&state).unwrap();
    assert!(
        resumed.playing && resumed.position_seconds > 16.0,
        "{resumed:?}"
    );
}

#[test]
fn an_armed_loop_keeps_its_seam_when_playing_after_a_trim() {
    let (state, _dir) = shortened("loop-after-trim");
    {
        let mut inner = state.lock_inner();
        let clock = oc_dsl::timing::ProjectClock::new(&inner.project.properties).unwrap();
        inner
            .audio
            .set_loop_region(Some(4.0), Some(8.0), true, &clock)
            .unwrap();
    }
    let start = play_inner(&state).unwrap();
    assert!(start.playing && start.position_seconds >= 2.0, "{start:?}");
}

#[test]
fn stop_clears_even_an_edit_position_at_zero() {
    let (state, _dir) = shortened("stop-after-trim");
    update_dsl_inner(EMPTY.into(), &mut state.lock_inner()).unwrap();
    let stopped = crate::commands::transport::stop_inner(&state).unwrap();
    assert_eq!(stopped.position_seconds, 0.0);
    assert_eq!(
        crate::commands::shared::snapshot(&state.lock_inner()).settled_transport,
        None
    );
}

fn wait_until(mut condition: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(5);
    while !condition() {
        assert!(Instant::now() < deadline, "transport did not settle");
        std::thread::sleep(Duration::from_millis(1));
    }
}

fn barrier(state: &AppState) -> (std::sync::mpsc::Receiver<()>, std::sync::mpsc::Sender<()>) {
    let (entered, wait) = std::sync::mpsc::channel();
    let (release, blocked) = std::sync::mpsc::channel();
    state
        .lock_inner()
        .audio
        .render_thread
        .as_ref()
        .unwrap()
        .send(crate::render_thread::RenderCommand::TestBarrier {
            entered,
            release: blocked,
        });
    (wait, release)
}

#[test]
fn warm_restart_owns_the_cursor_even_after_an_older_seek() {
    let dir = TempDir::new("warm-trim");
    let state = state_with_project(LONG, dir.path());
    let playback = {
        let mut inner = state.lock_inner();
        let project = inner.project.clone();
        inner.audio.preload_project(&project);
        inner.audio.render_thread.as_ref().unwrap().playback.clone()
    };
    let warm = || {
        playback.project_loaded.load(Ordering::Acquire)
            && playback.warm_state.load(Ordering::Acquire) == crate::render_thread::WARM_READY
    };
    wait_until(warm);
    let (entered, release) = barrier(&state);
    entered.recv_timeout(Duration::from_secs(5)).unwrap();
    seek_inner(20.0, &state).unwrap();
    update_dsl_inner(SHORT.into(), &mut state.lock_inner()).unwrap();
    assert_eq!(seconds_of(&state), 4.0);
    release.send(()).unwrap();
    wait_until(warm);
    let heard = state.lock_inner().audio.simulated_output_heard_blocks();
    let start = play_inner(&state).unwrap();
    assert!(start.playing && start.position_seconds < 1.0);
    wait_until(|| state.lock_inner().audio.simulated_output_heard_blocks() > heard + 1);
    let playing = transport_state_inner(&state).unwrap();
    assert!(playing.playing && !playing.starting, "{playing:?}");
    assert!(
        (0.0..2.0).contains(&playing.position_seconds),
        "{playing:?}"
    );
}

fn trim_between_seeks(name: &str, first: f64, latest: f64) {
    let dir = TempDir::new(name);
    let state = state_with_project(LONG, dir.path());
    play_inner(&state).unwrap();
    wait_until(|| !transport_state_inner(&state).unwrap().starting);
    let (entered, release) = barrier(&state);
    entered.recv_timeout(Duration::from_secs(5)).unwrap();
    seek_inner(first, &state).unwrap();
    let (between, finish) = barrier(&state);
    seek_inner(latest, &state).unwrap();
    release.send(()).unwrap();
    between.recv_timeout(Duration::from_secs(5)).unwrap();
    let position = seconds_of(&state);
    let reply = update_dsl_inner(SHORT.into(), &mut state.lock_inner())
        .unwrap()
        .0;
    let playing = transport_state_inner(&state).unwrap().playing;
    finish.send(()).unwrap();
    assert_eq!(reply.settled_transport.is_some(), latest > 8.0);
    assert_eq!(playing, latest <= 8.0);
    assert_eq!(position, latest / 2.0);
}

#[test]
fn a_newer_seek_inside_the_trim_keeps_playing() {
    trim_between_seeks("latest-inside", 20.0, 4.0);
}

#[test]
fn a_newer_seek_past_the_trim_settles() {
    trim_between_seeks("latest-outside", 4.0, 20.0);
}

#[test]
fn a_newer_seek_exactly_to_the_trim_keeps_playing() {
    trim_between_seeks("latest-exact", 20.0, 8.0);
}

#[test]
fn a_failed_track_preview_cannot_bound_the_next_arrangement_play() {
    let dir = TempDir::new("failed-preview-trim");
    let state = state_with_project(
        r#"@project "Unsaved"
  tempo: 120
@audio_clip lead [1:1 - 9:1] | track: lead
  file: "lead.wav"
@track lead | instrument: audio/clip
"#,
        dir.path(),
    );
    state.lock_inner().file_path = None;
    crate::commands::transport::preview_track_inner(0, false, &state).unwrap_err();
    seek_inner(20.0, &state).unwrap();
    update_dsl_inner(SHORT.into(), &mut state.lock_inner()).unwrap();
    assert_eq!(seconds_of(&state), 4.0);
    let start = play_inner(&state).unwrap();
    assert!(start.playing && start.position_seconds < 1.0, "{start:?}");
}

#[test]
fn a_closed_worker_queue_rejects_restart_without_losing_the_edit_position() {
    let (state, _dir) = shortened("closed-queue");
    state
        .lock_inner()
        .audio
        .render_thread
        .as_ref()
        .unwrap()
        .send(crate::render_thread::RenderCommand::Shutdown);
    let (entered, _release) = barrier(&state);
    assert_eq!(
        entered.recv_timeout(Duration::from_secs(5)),
        Err(std::sync::mpsc::RecvTimeoutError::Disconnected)
    );
    play_inner(&state).unwrap_err();
    let failed = transport_state_inner(&state).unwrap();
    assert!(!failed.playing && !failed.starting);
    assert_eq!(failed.position_seconds, 4.0);
    assert!(
        crate::commands::shared::snapshot(&state.lock_inner())
            .settled_transport
            .is_some()
    );
    let retry = play_inner(&state).unwrap();
    assert!(retry.playing && retry.position_seconds < 1.0);
}

fn blocked_restart(name: &str) -> (AppState, TempDir, std::sync::mpsc::Sender<()>) {
    let (state, dir) = shortened(name);
    state
        .lock_inner()
        .audio
        .render_thread
        .as_ref()
        .unwrap()
        .wait_project_loaded(Duration::from_secs(5))
        .unwrap();
    let (entered, release) = barrier(&state);
    entered.recv_timeout(Duration::from_secs(5)).unwrap();
    let start = play_inner(&state).unwrap();
    assert!(start.playing && start.starting);
    assert_eq!(start.position_seconds, 0.0);
    (state, dir, release)
}

#[test]
fn pending_restart_paused_after_extension_restores_an_interior_seek() {
    let (state, _dir, release) = blocked_restart("extend-pending");
    update_dsl_inner(LONG.into(), &mut state.lock_inner()).unwrap();
    assert_eq!(seconds_of(&state), 0.0);
    let paused = pause_inner(&state).unwrap();
    assert_eq!(paused.position_seconds, 4.0);
    assert_eq!(
        crate::commands::shared::snapshot(&state.lock_inner()).settled_transport,
        None
    );
    assert_eq!(play_inner(&state).unwrap().position_seconds, 4.0);
    release.send(()).unwrap();
}

#[test]
fn pending_restart_rejected_after_extension_restores_an_interior_seek() {
    let (state, _dir, release) = blocked_restart("reject-extended");
    // Missing an identifier, this source fails on the worker before loading any plug-in.
    let broken = LONG.replace(
        "source: builtin\n  plugin: \"builtin.test_tone\"",
        "source: vst3",
    );
    update_dsl_inner(broken, &mut state.lock_inner()).unwrap();
    assert_eq!(seconds_of(&state), 0.0);
    release.send(()).unwrap();
    wait_until(|| {
        state
            .lock_inner()
            .audio
            .render_thread
            .as_ref()
            .unwrap()
            .load_error()
            .is_some()
    });
    let failed = transport_state_inner(&state).unwrap();
    assert!(failed.status.is_some() && !failed.playing);
    assert_eq!(failed.position_seconds, 4.0);
    assert_eq!(
        crate::commands::shared::snapshot(&state.lock_inner()).settled_transport,
        None
    );
}

#[test]
fn pending_restart_paused_after_a_further_trim_cannot_restore_the_old_end() {
    let (state, _dir, release) = blocked_restart("trim-pending");
    let shorter = SHORT.replace("3:1", "2:1").replace("    D4 w mf\n", "");
    let edit = update_dsl_inner(shorter, &mut state.lock_inner())
        .unwrap()
        .0;
    assert_eq!(edit.duration_seconds, 2.0);
    assert_eq!(edit.settled_transport, None);
    assert_eq!(seconds_of(&state), 0.0);
    let paused = pause_inner(&state).unwrap();
    release.send(()).unwrap();
    assert_eq!(paused.position_seconds, 0.0);
    assert_eq!(
        crate::commands::shared::snapshot(&state.lock_inner()).settled_transport,
        None
    );
    assert!(play_inner(&state).unwrap().position_seconds < 1.0);
}

#[test]
fn pending_restart_with_a_new_seek_restores_that_seek_after_extension() {
    let (state, _dir, release) = blocked_restart("seek-pending");
    seek_inner(2.0, &state).unwrap();
    update_dsl_inner(LONG.into(), &mut state.lock_inner()).unwrap();
    assert_eq!(seconds_of(&state), 1.0);
    let paused = pause_inner(&state).unwrap();
    release.send(()).unwrap();
    assert_eq!(paused.position_seconds, 1.0);
    assert_eq!(
        crate::commands::shared::snapshot(&state.lock_inner()).settled_transport,
        None
    );
}

/// The first Play has reached the worker. The second is still queued.
fn second_restart_waiting(name: &str) -> (AppState, TempDir, std::sync::mpsc::Sender<()>) {
    let (state, dir, first) = blocked_restart(name);
    let (between, second) = barrier(&state);
    assert_eq!(pause_inner(&state).unwrap().position_seconds, 4.0);
    assert!(play_inner(&state).unwrap().starting);
    first.send(()).unwrap();
    between.recv_timeout(Duration::from_secs(5)).unwrap();
    (state, dir, second)
}

#[test]
fn pending_restart_ignores_an_earlier_play_when_paused_without_a_poll() {
    let (state, _dir, release) = second_restart_waiting("queued-restart");
    let paused = pause_inner(&state).unwrap();
    release.send(()).unwrap();
    assert_eq!(paused.position_seconds, 4.0);
    assert!(
        crate::commands::shared::snapshot(&state.lock_inner())
            .settled_transport
            .is_some()
    );
}

#[test]
fn pending_restart_ignores_an_earlier_play_when_polled_before_pause() {
    let (state, _dir, release) = second_restart_waiting("polled-restart");
    let queued = transport_state_inner(&state).unwrap();
    assert!(queued.starting && queued.playing);
    assert_eq!(queued.position_seconds, 0.0);
    let paused = pause_inner(&state).unwrap();
    release.send(()).unwrap();
    assert_eq!(paused.position_seconds, 4.0);
    assert!(
        crate::commands::shared::snapshot(&state.lock_inner())
            .settled_transport
            .is_some()
    );
}

#[test]
fn pending_restart_defers_to_a_newer_seek_after_the_earlier_play_lands() {
    let (state, _dir, release) = second_restart_waiting("queued-restart-seek");
    seek_inner(2.0, &state).unwrap();
    let paused = pause_inner(&state).unwrap();
    release.send(()).unwrap();
    assert_eq!(paused.position_seconds, 1.0);
    assert_eq!(
        crate::commands::shared::snapshot(&state.lock_inner()).settled_transport,
        None
    );
}

#[test]
fn pending_restart_that_delivers_audio_can_pause_at_its_actual_cursor_without_a_poll() {
    let (state, _dir, release) = second_restart_waiting("queued-restart-audio");
    let heard = state.lock_inner().audio.simulated_output_heard_blocks();
    release.send(()).unwrap();
    wait_until(|| state.lock_inner().audio.simulated_output_heard_blocks() > heard + 2);
    let paused = pause_inner(&state).unwrap();
    assert!(
        paused.position_seconds > 0.0 && paused.position_seconds < 2.0,
        "{paused:?}"
    );
    assert_eq!(
        crate::commands::shared::snapshot(&state.lock_inner()).settled_transport,
        None
    );
}

#[test]
fn pending_restart_does_not_attribute_an_earlier_roll_to_a_take() {
    let (state, _dir) = shortened("queued-take");
    let (entered, first) = barrier(&state);
    entered.recv_timeout(Duration::from_secs(5)).unwrap();
    seek_inner(2.0, &state).unwrap();
    play_inner(&state).unwrap();
    let (between, second) = barrier(&state);
    pause_inner(&state).unwrap();
    seek_inner(4.0, &state).unwrap();
    play_inner(&state).unwrap();
    first.send(()).unwrap();
    between.recv_timeout(Duration::from_secs(5)).unwrap();
    let progress = state.lock_inner().audio.take_progress_frame();
    second.send(()).unwrap();
    assert_eq!(progress, 0);
}

#[test]
fn pending_restart_rejected_after_an_earlier_play_keeps_the_edit_position() {
    let (state, _dir, first) = blocked_restart("queued-rejection");
    pause_inner(&state).unwrap();
    let broken = SHORT.replace(
        "source: builtin\n  plugin: \"builtin.test_tone\"",
        "source: vst3",
    );
    update_dsl_inner(broken, &mut state.lock_inner()).unwrap();
    assert!(play_inner(&state).unwrap().starting);
    let (drained, release) = barrier(&state);
    first.send(()).unwrap();
    drained.recv_timeout(Duration::from_secs(5)).unwrap();
    {
        let inner = state.lock_inner();
        let worker = inner.audio.render_thread.as_ref().unwrap();
        assert!(worker.load_error().is_some());
        let playback = &worker.playback;
        assert_eq!(
            playback.position_requested.load(Ordering::Acquire),
            playback.position_applied.load(Ordering::Acquire)
        );
        assert_ne!(playback.play_applied.load(Ordering::Acquire), 0);
    }
    let paused = pause_inner(&state).unwrap();
    release.send(()).unwrap();
    assert_eq!(paused.position_seconds, 4.0);
    assert!(
        crate::commands::shared::snapshot(&state.lock_inner())
            .settled_transport
            .is_some()
    );
}

#[test]
fn pending_restart_ignores_the_ready_buffer_of_the_previous_document() {
    let dir = TempDir::new("restart-stale-ready");
    let state = state_with_project(LONG, dir.path());
    let playback = {
        let mut inner = state.lock_inner();
        let project = inner.project.clone();
        inner.audio.preload_project(&project);
        inner.audio.render_thread.as_ref().unwrap().playback.clone()
    };
    wait_until(|| {
        playback.warm_state.load(Ordering::Acquire) == crate::render_thread::WARM_READY
            && playback.ready.load(Ordering::Acquire)
    });
    // Hold the worker while the edit and Play queue behind the old warm ring.
    let (entered, release) = barrier(&state);
    entered.recv_timeout(Duration::from_secs(5)).unwrap();
    seek_inner(20.0, &state).unwrap();
    update_dsl_inner(SHORT.into(), &mut state.lock_inner()).unwrap();
    assert_eq!(seconds_of(&state), 4.0);
    let start = play_inner(&state).unwrap();
    assert!(playback.ready.load(Ordering::Acquire));
    assert_ne!(
        playback.position_requested.load(Ordering::Acquire),
        playback.position_applied.load(Ordering::Acquire)
    );
    let polled = transport_state_inner(&state).unwrap();
    let paused = pause_inner(&state).unwrap();
    release.send(()).unwrap();
    assert!(start.starting && polled.starting && polled.playing);
    assert_eq!(polled.position_seconds, 0.0);
    assert_eq!(paused.position_seconds, 4.0);
    assert!(
        crate::commands::shared::snapshot(&state.lock_inner())
            .settled_transport
            .is_some()
    );
}

#[test]
fn preview_switches_live_tracks_without_parking_the_replacement() {
    use crate::commands::DocumentBase;
    use crate::commands::transport::{AuthoredPreview, preview_authored_inner};
    use crate::state::clip_document::Candidate;

    let dir = tempfile::tempdir().unwrap();
    let state = AppState::new();
    let source = r#"@project
@preset tone | source: builtin, plugin: "builtin.test_tone"
  params: {frequency: 200, amplitude: 0.25}
@clip one
  - lead | preset: tone
    @0 E4 w

@clip two
  - lead | preset: tone
    @0 C4 w

@track first
  clip: one [0 - 8]
@track second
  clip: two [4 - 12]
"#;
    let (base, ids) = {
        let mut inner = state.lock_inner();
        inner.audio.set_automatic_preload(false);
        crate::commands::install_clip_project(
            &mut inner,
            dir.path().join("Switch.ocp"),
            Candidate::parse(source.into()).unwrap(),
            true,
        )
        .unwrap();
        let tracks = &inner.authored.as_ref().unwrap().project.tracks;
        (DocumentBase::capture(&inner), [tracks[0].id, tracks[1].id])
    };
    for i in [0, 1, 0, 1] {
        preview_authored_inner(AuthoredPreview::Track(ids[i]), base, true, &state).unwrap();
        assert_eq!(state.lock_inner().audio.heard_audition_blocks(), 0);
        state.lock_inner().audio.resume_private_audition().unwrap();
        let deadline = Instant::now() + Duration::from_secs(3);
        while state.lock_inner().audio.heard_audition_peak() < 0.01 {
            assert!(Instant::now() < deadline, "silent after switching to {i}");
            std::thread::sleep(Duration::from_millis(1));
        }
        assert_eq!(
            state.audition.snapshot().preset.as_deref(),
            Some(["first", "second"][i])
        );
    }
}

#[test]
fn preview_authored_stream_starts_paused_and_refuses_a_stale_base() {
    let source = r#"@project
  tempo: 120
@preset tone | source: builtin, plugin: "builtin.test_tone"
  params: {frequency: 200, amplitude: 0.25}
@clip earlier
  - lead | preset: tone
    @0 E4 q

@clip later
  - lead | preset: tone
    @0 C4 q

@track row
  clip: earlier [0 - 1]
  clip: later [1 - 2]
"#;
    for controls in [
        "",
        "@control_link volume | from: cc(74)\n  -> target: clip(earlier).lead.mix.vol, formula: linear\n",
    ] {
        check_preview_stream(&format!("{source}{controls}"), !controls.is_empty());
    }
}

#[test]
fn finished_authored_track_hands_output_back_to_the_parked_arrangement() {
    use crate::commands::DocumentBase;
    use crate::commands::transport::{AuthoredPreview, preview_authored_inner};
    use crate::state::clip_document::Candidate;

    let source = r#"@project
  tempo: 120
@preset tone | source: builtin, plugin: "builtin.test_tone"
  params: {frequency: 200, amplitude: 0.25}
@clip opening
  - lead | preset: tone
    @0 C4 q

@clip later
  - lead | preset: tone
    @0 E4 h

@track preview
  clip: opening [0 - 1]
@track arrangement
  clip: later [2 - 4]
"#;
    let dir = tempfile::tempdir().unwrap();
    let state = AppState::new();
    let (base, track) = {
        let mut inner = state.lock_inner();
        inner.audio.set_automatic_preload(false);
        crate::commands::install_clip_project(
            &mut inner,
            dir.path().join("Preview.ocp"),
            Candidate::parse(source.into()).unwrap(),
            true,
        )
        .unwrap();
        let row = &inner.authored.as_ref().unwrap().project.tracks[0];
        (DocumentBase::capture(&inner), row.id)
    };
    seek_inner(2.0, &state).unwrap();
    preview_authored_inner(AuthoredPreview::Track(track), base, false, &state).unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let snapshot = transport_state_inner(&state).unwrap();
        if snapshot.audition.unwrap().finished {
            assert!(!snapshot.audition_active);
            assert!(!snapshot.playing);
            assert_eq!(snapshot.position_beats, 2.0);
            break;
        }
        assert!(Instant::now() < deadline, "track preview never finished");
        std::thread::sleep(Duration::from_millis(1));
    }

    let heard = state.lock_inner().audio.simulated_output_heard_blocks();
    let start = play_inner(&state).unwrap();
    assert!(start.playing || start.starting, "{start:?}");
    assert_eq!(start.position_beats, 2.0);
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let snapshot = transport_state_inner(&state).unwrap();
        assert!(!snapshot.audition_active);
        assert!(snapshot.audition.unwrap().preset.is_none());
        if snapshot.position_beats > 2.0
            && state.lock_inner().audio.simulated_output_heard_blocks() > heard
        {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "arrangement never reached output"
        );
        std::thread::sleep(Duration::from_millis(1));
    }
}

fn check_preview_stream(source: &str, controls_earlier: bool) {
    use crate::commands::DocumentBase;
    use crate::commands::transport::{AuthoredPreview, preview_authored_inner};
    use crate::state::clip_document::Candidate;

    let dir = tempfile::tempdir().unwrap();
    let state = AppState::new();
    let (base, track, later) = {
        let mut inner = state.lock_inner();
        inner.audio.set_automatic_preload(false);
        crate::commands::install_clip_project(
            &mut inner,
            dir.path().join("Preview.ocp"),
            Candidate::parse(source.into()).unwrap(),
            true,
        )
        .unwrap();
        let row = &inner.authored.as_ref().unwrap().project.tracks[0];
        (DocumentBase::capture(&inner), row.id, row.placements[1].id)
    };
    if controls_earlier {
        // The whole track contains the controlled clip. The second placement
        // can still stream, even after the track request was refused.
        let error = preview_authored_inner(AuthoredPreview::Track(track), base, true, &state)
            .expect_err("a control link affects the first placement");
        assert!(error.contains("affected by control links"), "{error}");
    }
    // The first load can finish after the user has chosen the next clip
    // without an intervening document edit.
    let (old, token) = state
        .lock_inner()
        .begin_authored_audition("earlier", true)
        .unwrap();
    preview_authored_inner(AuthoredPreview::Placement(later), base, true, &state).unwrap();
    assert!(token.is_cancelled());
    crate::commands::transport::fail_authored_preview(&state, old, "Late failure".into());
    assert_eq!(state.audition.snapshot().preset.as_deref(), Some("later"));
    let starting = transport_state_inner(&state).unwrap();
    assert!(!starting.playing);
    assert_eq!(starting.position_seconds, 0.0);
    assert!(starting.audition.unwrap().paused);
    assert_eq!(state.lock_inner().audio.heard_audition_blocks(), 0);

    state.lock_inner().audio.resume_private_audition().unwrap();
    let deadline = Instant::now() + Duration::from_secs(3);
    while state.lock_inner().audio.heard_audition_peak() < 0.01 {
        assert!(
            Instant::now() < deadline,
            "the selected placement never reached the simulated output"
        );
        std::thread::sleep(Duration::from_millis(1));
    }
    assert_eq!(transport_state_inner(&state).unwrap().position_seconds, 0.0);

    state.lock_inner().bump_revision();
    assert!(!transport_state_inner(&state).unwrap().audition_active);
    assert!(preview_authored_inner(AuthoredPreview::Track(track), base, true, &state).is_err());
    assert!(state.audition.snapshot().preset.is_none());
}

#[test]
fn editing_retires_a_pending_authored_preview_without_affecting_its_replacement() {
    use crate::commands::transport::fail_authored_preview;

    let state = AppState::new();
    let (generation, cancel) = state
        .lock_inner()
        .begin_authored_audition("Old", true)
        .unwrap();
    assert_eq!(state.audition.snapshot().status, crate::audition::LOADING);
    assert!(state.lock_inner().audio.audition_blocks_recording());

    state.lock_inner().bump_revision();
    assert!(cancel.is_cancelled());
    assert!(!state.audition.is_current(generation));
    assert!(state.audition.snapshot().preset.is_none());
    let inner = state.lock_inner();
    assert!(!inner.audio.audition_blocks_recording());
    assert!(
        !inner
            .audio
            .audition_pause_intent
            .load(std::sync::atomic::Ordering::Acquire)
    );
    drop(inner);

    let (replacement, replacement_token) = state
        .lock_inner()
        .begin_authored_audition("New", true)
        .unwrap();
    fail_authored_preview(&state, generation, "Late failure".into());
    assert!(state.audition.is_current(replacement));
    assert!(!replacement_token.is_cancelled());
    assert_eq!(state.audition.snapshot().preset.as_deref(), Some("New"));
    assert!(state.lock_inner().audio.audition_blocks_recording());
}

#[test]
fn a_refused_paused_authored_preview_releases_recording_admission() {
    use crate::commands::DocumentBase;
    use crate::commands::transport::{AuthoredPreview, preview_authored_inner};
    use crate::state::clip_document::Candidate;

    let source = r#"@project
@preset hosted | source: clap, plugin: "never-open-this-plugin"
@clip block
  - lead | preset: hosted
    @0 C4 q

@track row
  clip: block [0 - 1]
"#;
    let dir = tempfile::tempdir().unwrap();
    let state = AppState::new();
    let (base, track) = {
        let mut inner = state.lock_inner();
        inner.audio.set_automatic_preload(false);
        crate::commands::install_clip_project(
            &mut inner,
            dir.path().join("Preview.ocp"),
            Candidate::parse(source.into()).unwrap(),
            true,
        )
        .unwrap();
        (
            DocumentBase::capture(&inner),
            inner.authored.as_ref().unwrap().project.tracks[0].id,
        )
    };
    let error = preview_authored_inner(AuthoredPreview::Track(track), base, true, &state)
        .expect_err("a hosted instrument cannot audition on the private built-in worker");
    assert!(
        error.contains("outside the built-in preview path"),
        "{error}"
    );
    let status = state.audition.snapshot();
    assert_eq!(status.error.as_deref(), Some(error.as_str()));
    assert_ne!(status.status, crate::audition::LOADING);
    let inner = state.lock_inner();
    assert!(!inner.audio.audition_blocks_recording());
    assert!(
        !inner
            .audio
            .audition_pause_intent
            .load(std::sync::atomic::Ordering::Acquire)
    );
}

#[test]
fn replacing_a_project_retires_its_pending_authored_preview_before_resetting_audio() {
    use crate::state::clip_document::Candidate;

    let dir = tempfile::tempdir().unwrap();
    let state = AppState::new();
    let mut inner = state.lock_inner();
    inner.audio.set_automatic_preload(false);
    let (generation, cancel) = inner.begin_authored_audition("Old", true).unwrap();
    crate::commands::install_clip_project(
        &mut inner,
        dir.path().join("Replacement.ocp"),
        Candidate::parse("@project".into()).unwrap(),
        true,
    )
    .unwrap();

    assert!(cancel.is_cancelled());
    assert!(!state.audition.is_current(generation));
    assert!(state.audition.snapshot().preset.is_none());
    assert!(!inner.audio.audition_blocks_recording());
    assert!(
        !inner
            .audio
            .audition_pause_intent
            .load(std::sync::atomic::Ordering::Acquire)
    );
}

#[test]
fn changing_output_retires_only_the_preview_for_the_previous_spec() {
    use crate::commands::transport::fail_authored_preview;
    use oc_audio::audio_io::{AudioSelection, FakeBackend, OutputDevice};

    let backend = std::sync::Arc::new(FakeBackend::new(
        vec![OutputDevice {
            key: "preview-test".into(),
            name: "Preview test device".into(),
            is_default: true,
            channels: 2,
            sample_rates: vec![8_000, 16_000],
            default_rate: 8_000,
            buffer_frames: None,
        }],
        Some("preview-test".into()),
    ));
    let state = AppState::with_audio_backend(backend);
    let selection = |rate| AudioSelection {
        sample_rate: Some(rate),
        ..AudioSelection::default()
    };

    let (old, new) = {
        let mut inner = state.lock_inner();
        inner.change_audio_output(|audio| audio.set_audio_io(selection(8_000)));
        let revision = inner.revision;
        let (old, token) = inner.begin_authored_audition("Old output", true).unwrap();
        let captured = inner.audio.authored_preview_output();
        inner.change_audio_output(|audio| audio.set_audio_io(selection(8_000)));
        assert!(state.audition.is_current(old));
        assert!(!token.is_cancelled());

        inner.change_audio_output(|audio| audio.set_audio_io(selection(16_000)));
        assert_eq!(inner.revision, revision);
        assert_ne!(inner.audio.authored_preview_output(), captured);
        assert!(token.is_cancelled());
        assert!(!state.audition.is_current(old));
        assert!(!inner.audio.audition_blocks_recording());
        assert!(
            !inner
                .audio
                .audition_pause_intent
                .load(std::sync::atomic::Ordering::Acquire)
        );
        assert!(state.audition.snapshot().preset.is_none());
        let (new, _) = inner.begin_authored_audition("New output", false).unwrap();
        (old, new)
    };

    fail_authored_preview(&state, old, "Old output finished late".into());
    assert!(state.audition.is_current(new));
    assert_eq!(
        state.audition.snapshot().preset.as_deref(),
        Some("New output")
    );
}

#[test]
fn unplaced_definition_previews_without_editing_the_document() {
    use crate::commands::DocumentBase;
    use crate::commands::transport::{AuthoredPreview, preview_authored_inner};
    use crate::state::clip_document::Candidate;

    let source = r#"@project
  tempo: 120
@preset tone | source: builtin, plugin: "builtin.test_tone"
  params: {frequency: 200, amplitude: 0.25}
@clip isolated
  - lead | preset: tone
    @0 C4 q mf
"#;
    let dir = tempfile::tempdir().unwrap();
    let state = AppState::new();
    let (base, id) = {
        let mut inner = state.lock_inner();
        inner.audio.set_automatic_preload(false);
        crate::commands::install_clip_project(
            &mut inner,
            dir.path().join("Preview.ocp"),
            Candidate::parse(source.into()).unwrap(),
            true,
        )
        .unwrap();
        (
            DocumentBase::capture(&inner),
            inner.authored.as_ref().unwrap().project.clips[0].id,
        )
    };
    preview_authored_inner(AuthoredPreview::Clip(id), base, true, &state).unwrap();
    let inner = state.lock_inner();
    assert!(base.matches(&inner));
    assert!(inner.authored.as_ref().unwrap().project.tracks.is_empty());
}
