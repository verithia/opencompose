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
