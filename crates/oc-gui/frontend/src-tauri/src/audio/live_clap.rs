//! A CLAP project edited while it plays.
//!
//! The instruments' state lives in the editor-side plug-in instances and is
//! captured on the main thread when Play starts (`prepare_clap_playback`). An
//! edit while playing cannot capture it again under the document lock, so the
//! worker reloads the edited document from the cursor with the state the
//! playing instruments were started with: what is heard stays the same and
//! only the edit is new. The next Play captures afresh and reloads when the
//! editor-side state moved on since then.

use std::collections::BTreeMap;

use oc_dsl::ast::{ParamValue, Project};

const STATE_KEY: &str = "clap_state_hex";

fn is_clap(preset: &oc_dsl::ast::PresetDef) -> bool {
    preset.source.as_deref() == Some("clap")
}

/// Whether the document hosts a CLAP instrument preset.
pub(super) fn hosts_clap(project: &Project) -> bool {
    project.presets.iter().any(is_clap)
}

/// The captured instrument state each CLAP preset of `project` carries.
pub(super) fn clap_states(project: &Project) -> BTreeMap<String, String> {
    project
        .presets
        .iter()
        .filter(|preset| is_clap(preset))
        .filter_map(|preset| {
            preset.params.iter().find_map(|(key, value)| match value {
                ParamValue::String(hex) if key == STATE_KEY => {
                    Some((preset.name.clone(), hex.clone()))
                }
                _ => None,
            })
        })
        .collect()
}

/// Give each CLAP preset of `project` the state its playing instrument holds.
pub(super) fn carry_clap_states(project: &mut Project, states: &BTreeMap<String, String>) {
    for preset in project.presets.iter_mut().filter(|preset| is_clap(preset)) {
        let Some(hex) = states.get(&preset.name) else {
            continue;
        };
        preset.params.retain(|(key, _)| key != STATE_KEY);
        preset
            .params
            .insert(0, (STATE_KEY.into(), ParamValue::String(hex.clone())));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const DOC: &str = r#"@project "Live"
  tempo: 120
@preset lead
  source: clap
  plugin: "test.clap.lead"
@preset pad
  source: clap
  plugin: "test.clap.pad"
@preset tone
  source: builtin
  plugin: "builtin.test_tone"
"#;

    #[test]
    fn a_carried_state_replaces_the_written_one_and_reads_back() {
        let mut project = oc_dsl::parse(DOC).unwrap();
        project.presets[0]
            .params
            .push((STATE_KEY.into(), ParamValue::String("00".into())));
        let states = BTreeMap::from([
            ("lead".to_owned(), "abcd".to_owned()),
            ("tone".to_owned(), "ffff".to_owned()),
        ]);
        carry_clap_states(&mut project, &states);
        assert_eq!(
            clap_states(&project),
            BTreeMap::from([("lead".to_owned(), "abcd".to_owned())])
        );
        let lead = &project.presets[0].params;
        assert_eq!(lead.iter().filter(|(key, _)| key == STATE_KEY).count(), 1);
        // A built-in preset never takes a CLAP state.
        assert!(
            project.presets[2]
                .params
                .iter()
                .all(|(key, _)| key != STATE_KEY)
        );
        assert!(hosts_clap(&project));
    }

    fn playing_document(state_hex: Option<&str>, bars: u32) -> Project {
        let notes: String = (0..bars).map(|_| "    C4 w mf\n").collect();
        let mut project = oc_dsl::parse(&format!(
            "@project \"Live\"\n  tempo: 120\n@preset hosted\n  source: clap\n  plugin: \"test.clap.absent\"\n\
             @preset tone\n  source: builtin\n  plugin: \"builtin.test_tone\"\n\
             @track lead | preset: tone, instrument: synth/lead\n  @phrase melody [1:1 - {}:1]\n{notes}",
            bars + 1
        ))
        .unwrap();
        if let Some(hex) = state_hex {
            // What Play's capture adds to the document it hands over.
            project.presets[0]
                .params
                .insert(0, (STATE_KEY.into(), ParamValue::String(hex.into())));
        }
        project
    }

    fn wait_until(mut condition: impl FnMut() -> bool) {
        let start = std::time::Instant::now();
        while !condition() {
            assert!(
                start.elapsed() < std::time::Duration::from_secs(5),
                "timed out"
            );
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
    }

    /// A live edit reloads with the state Play captured; the next Play
    /// reloads only when the editor-side state has moved on since.
    #[test]
    fn a_live_edit_carries_the_playing_state_and_play_checks_it_once() {
        let mut audio = crate::audio::AudioState::new();
        audio.simulate_output = true;
        audio.sample_rate = 8000;
        let mut plugins = std::collections::HashMap::new();
        audio
            .play(&playing_document(Some("beef"), 8), &mut plugins)
            .unwrap();
        wait_until(|| audio.simulated_output_heard_blocks() > 0);

        // The edit's document has no capture of its own.
        audio.mark_dirty();
        audio.preload_project(&playing_document(None, 4));
        let sent = audio
            .last_queued
            .take()
            .expect("the live edit reached the worker");
        assert_eq!(
            clap_states(&sent),
            BTreeMap::from([("hosted".to_owned(), "beef".to_owned())])
        );

        // Play again with the same capture: nothing to reload.
        audio.pause();
        audio
            .play(&playing_document(Some("beef"), 4), &mut plugins)
            .unwrap();
        assert!(audio.last_queued.take().is_none());

        // A later edit, then a capture that moved on: the next Play reloads.
        audio.mark_dirty();
        audio.preload_project(&playing_document(None, 3));
        audio.last_queued.take().expect("the second live edit");
        audio.pause();
        audio
            .play(&playing_document(Some("cafe"), 3), &mut plugins)
            .unwrap();
        let reloaded = audio.last_queued.take().expect("a changed capture reloads");
        assert_eq!(
            clap_states(&reloaded),
            BTreeMap::from([("hosted".to_owned(), "cafe".to_owned())])
        );
    }

    #[test]
    fn a_paused_clap_project_waits_for_play_to_load_an_edit() {
        let mut audio = crate::audio::AudioState::new();
        audio.simulate_output = true;
        audio.sample_rate = 8000;
        let mut plugins = std::collections::HashMap::new();
        audio
            .play(&playing_document(Some("beef"), 8), &mut plugins)
            .unwrap();
        wait_until(|| audio.simulated_output_heard_blocks() > 0);
        audio.pause();
        audio.last_queued = None;
        audio.mark_dirty();
        audio.preload_project(&playing_document(None, 4));
        assert!(audio.last_queued.is_none());
        assert!(audio.render_dirty);
    }
}
