//! A document edit tells the panel which build reports still describe it.

use std::time::{Duration, Instant};

use crate::commands::project::update_dsl_inner;
use crate::commands::transport::play_inner;

use super::support::{TempDir, state_with_project};

const FIRST: &str = r#"@project "First"
  tempo: 120
@preset tone
  source: builtin
  plugin: "builtin.test_tone"
@track lead | preset: tone, instrument: synth/lead
  @phrase melody [1:1 - 5:1]
    C4 w mf
    D4 w mf
    E4 w mf
    F4 w mf
"#;

const EMPTY: &str = "@project \"Empty\"\n  tempo: 120\n";

/// A report about the load the edit replaced can still be on its way to the
/// panel; the edit's own reply names a floor that report cannot reach.
#[test]
fn an_edit_reply_names_a_build_floor_past_the_load_it_replaced() {
    let dir = TempDir::new("build-floor");
    let state = state_with_project(FIRST, dir.path());
    play_inner(&state).unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    while state.lock_inner().audio.simulated_output_heard_blocks() == 0 {
        assert!(
            Instant::now() < deadline,
            "the first arrangement never played"
        );
        std::thread::sleep(Duration::from_millis(1));
    }
    // At least the generation of the load that is playing.
    let replaced = crate::build_progress::generation();

    let reply = {
        let mut inner = state.lock_inner();
        update_dsl_inner(EMPTY.into(), &mut inner).unwrap().0
    };
    assert!(
        reply.build_generation > replaced,
        "floor {} does not pass the replaced load's generation {replaced}",
        reply.build_generation
    );
}
