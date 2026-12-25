//! MIDI export setup and native score setup have explicit owning policies.
use super::super::*;
fn project(source: &str, plugin: &str) -> Project {
    oc_dsl::parse(&format!("@project\n@preset voice\n  source: {source}\n  plugin: \"{plugin}\"\n@track lead | preset: voice, instrument: synth/lead\n  automation: sustain {{ 1:1=true, 1:2=false }}\n  @phrase held [1:1 - 2:1]\n    C4 q mf\n")).unwrap()
}
#[test]
fn native_vst3_score_suppresses_only_implicit_setup_while_export_keeps_it() {
    for (source, plugin) in [("vst3", "controlled.component"), ("sample", "sfizz")] {
        let project = project(source, plugin);
        let settings = InterpretSettings::default();
        let exported = try_interpret_at(&project, &settings, None).unwrap();
        for message in [
            MidiMessage::ProgramChange {
                channel: 0,
                program: 0,
            },
            MidiMessage::ControlChange {
                channel: 0,
                controller: 7,
                value: db_to_midi_volume(0.0),
            },
            MidiMessage::ControlChange {
                channel: 0,
                controller: 10,
                value: pan_to_midi(0.0),
            },
        ] {
            assert!(
                exported
                    .iter()
                    .any(|e| e.time_samples == 0 && e.event == message)
            );
        }
        assert!(
            exported
                .iter()
                .any(|e| matches!(e.event, MidiMessage::ControlChange { controller: 7, .. }))
        );
        assert!(
            exported
                .iter()
                .any(|e| matches!(e.event, MidiMessage::ControlChange { controller: 10, .. }))
        );
        let native = try_interpret_render_at(&project, &settings, None).unwrap();
        assert!(!native.iter().any(|e| matches!(
            e.event,
            MidiMessage::ProgramChange { .. }
                | MidiMessage::ControlChange {
                    controller: 7 | 10,
                    ..
                }
        )));
        assert!(
            native.iter().any(|e| matches!(
                e.event,
                MidiMessage::ControlChange {
                    controller: 64,
                    value: 127,
                    ..
                }
            )),
            "authored sustain survives native setup policy"
        );
        assert!(
            native
                .iter()
                .any(|e| matches!(e.event, MidiMessage::NoteOn { .. }))
        );
    }
}
#[test]
fn explicit_program_survives_native_policy_and_other_backend_setup_is_unchanged() {
    let mut project = project("vst3", "controlled.component");
    project.presets[0].program = Some(12);
    let events = try_interpret_render_at(&project, &InterpretSettings::default(), None).unwrap();
    assert!(
        events
            .iter()
            .any(|e| matches!(e.event, MidiMessage::ProgramChange { program: 12, .. }))
    );
    project.presets[0].source = Some("clap".into());
    assert_eq!(
        try_interpret_render_at(&project, &InterpretSettings::default(), None).unwrap(),
        try_interpret_at(&project, &InterpretSettings::default(), None).unwrap()
    );
}

#[cfg(feature = "plugin-host")]
#[test]
fn dry_source_borrows_mixed_note_and_performance_tracks() {
    let mut project = oc_dsl::parse(
        "@project\n@track score | instrument: keys/piano\n  mix: | vol: -9dB, pan: -0.5\n  @phrase p [1:1 - 2:1]\n    C4 q\n@track recorded | instrument: keys/piano\n  performance: { @0 ch0 note_on 62 90; @1 ch0 note_off 62 37; }\n",
    )
    .unwrap();
    project.tracks[0].mix.mute = true;
    let settings = InterpretSettings::default();
    assert!(try_interpret_render_at(&project, &settings, None).is_err());
    let dry = try_interpret_source_at(&project, &settings, None).unwrap();

    project.tracks[0].mix.volume_db = 0.0;
    project.tracks[0].mix.pan = 0.0;
    project.tracks[0].mix.mute = false;
    project.tracks[1].performance = None;
    assert_eq!(
        dry,
        try_interpret_render_at(&project, &settings, None).unwrap()
    );
    assert!(
        dry.iter()
            .any(|event| matches!(event.event, MidiMessage::NoteOn { note: 60, .. }))
    );
}
