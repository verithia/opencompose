//! A project that hosts a CLAP preset hears an edit made while it plays.

use std::time::{Duration, Instant};

use crate::commands::project::update_dsl_inner;
use crate::commands::transport::{play_inner, transport_state_inner};

use super::support::{TempDir, state_with_project};

/// A CLAP preset in the document makes it a CLAP project; the playing track
/// uses a built-in tone, so the test needs no native plug-in.
fn document(bars: u32) -> String {
    let notes: String = (0..bars).map(|_| "    C4 w mf\n").collect();
    format!(
        r#"@project "Live CLAP"
  tempo: 120
@preset hosted
  source: clap
  plugin: "test.clap.absent"
@preset tone
  source: builtin
  plugin: "builtin.test_tone"
@track lead | preset: tone, instrument: synth/lead
  @phrase melody [1:1 - {end}:1]
{notes}"#,
        end = bars + 1
    )
}

fn worker_seconds(state: &crate::state::AppState) -> f64 {
    transport_state_inner(state).unwrap().duration_seconds
}

/// Twenty bars shortened to eight while the cursor is in bar two: playback
/// takes the new end without a Stop.
#[test]
fn a_shortened_clap_project_takes_its_new_end_while_playing() {
    let dir = TempDir::new("live-clap-edit");
    let state = state_with_project(&document(20), dir.path());
    play_inner(&state).unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    while state.lock_inner().audio.simulated_output_heard_blocks() == 0 {
        assert!(
            Instant::now() < deadline,
            "the long arrangement never played"
        );
        std::thread::sleep(Duration::from_millis(1));
    }
    let long = worker_seconds(&state);
    assert!(long > 39.0, "{long}");

    {
        let mut inner = state.lock_inner();
        update_dsl_inner(document(8), &mut inner).unwrap();
    }
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let seconds = worker_seconds(&state);
        if seconds < 20.0 {
            assert!(seconds >= 16.0, "{seconds}");
            break;
        }
        assert!(
            Instant::now() < deadline,
            "playback kept the old {seconds} s end"
        );
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(
        state.lock_inner().audio.playback_state,
        crate::audio::PlaybackState::Playing
    );
}
