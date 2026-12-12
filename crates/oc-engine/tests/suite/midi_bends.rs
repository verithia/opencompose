//! End-to-end pitch checks use the actual patch and the range declared on the wire.
use super::*;
use oc_engine::interpret::{InterpretSettings, MidiMessage as Interpreted, try_interpret};

fn assert_pitch(wheel: i16, range: f64, expected: f64) {
    let decoded = f64::from(wheel) * range / 8192.0;
    assert!(
        (decoded - expected).abs() <= range / 8192.0,
        "{wheel} at ±{range}st gives {decoded}st, expected {expected}st"
    );
}

fn assert_receivers(project: &Project, channel: u8, range: f64, expected: &[f64]) {
    let text = oc_dsl::serialize(project);
    let mut reopened = parsed_project(&text);
    assert_eq!(oc_dsl::serialize(&reopened), text);
    oc_dsl::instruments::apply_defaults(&mut reopened);
    let resolved = oc_dsl::preset::resolve(&reopened).unwrap();
    let track = resolved
        .tracks
        .iter()
        .find(|t| t.channel.unwrap_or(1) == channel + 1)
        .unwrap();
    let preset = resolved
        .presets
        .iter()
        .find(|p| Some(&p.name) == track.preset.as_ref())
        .unwrap();
    let params = oc_engine::preset::builtin_track_params(&resolved, Some(preset), track);
    let patch = oc_synth::synth::load_project_patch(&params, None).unwrap();
    let receiver = patch.mpe.map_or(2.0, |cfg| cfg.bend_range_semitones());
    assert_eq!(
        patch.mpe.is_some_and(|cfg| cfg.enabled()),
        project.properties.mpe.is_some_and(|cfg| cfg.enabled())
    );
    assert_eq!(
        receiver,
        project
            .properties
            .mpe
            .map_or(range, |cfg| cfg.bend_range_semitones())
    );
    let events = try_interpret(&reopened, &InterpretSettings::default()).unwrap();
    let attacks: Vec<_> = events
        .iter()
        .filter_map(|event| match event.event {
            Interpreted::NoteOn {
                channel: ch, note, ..
            } if ch == channel => Some(note),
            _ => None,
        })
        .collect();
    assert!(!attacks.is_empty());
    for key in attacks {
        assert!(events.iter().any(|event| matches!(event.event,Interpreted::NoteOff{channel:ch,note} if ch==channel && note==key)));
    }
    let wheels: Vec<_> = events
        .into_iter()
        .filter_map(|e| match e.event {
            Interpreted::PitchBend { channel: ch, value } if ch == channel => Some(value),
            _ => None,
        })
        .collect();
    assert_eq!(wheels.len(), expected.len());
    for (wheel, pitch) in wheels.into_iter().zip(expected) {
        assert_pitch(wheel, receiver, *pitch);
    }

    let exported = export_smf(&reopened, &ExportOptions::default()).unwrap();
    let smf = Smf::parse(&exported.bytes).unwrap();
    let mut selection = (127, 127);
    let mut coarse = 2;
    let mut fine = 0;
    let mut pitches = expected.iter();
    for event in smf.tracks.iter().flatten() {
        let TrackEventKind::Midi {
            channel: ch,
            message,
        } = event.kind
        else {
            continue;
        };
        if ch.as_int() != channel {
            continue;
        }
        match message {
            MidiMessage::Controller { controller, value } => match controller.as_int() {
                101 => selection.0 = value.as_int(),
                100 => selection.1 = value.as_int(),
                6 if selection == (0, 0) => coarse = value.as_int(),
                38 if selection == (0, 0) => fine = value.as_int(),
                _ => {}
            },
            MidiMessage::PitchBend { bend } => {
                let sensitivity = f64::from(u16::from(coarse) * 100 + u16::from(fine)) / 100.0;
                assert!(sensitivity >= range && sensitivity - range < 0.01);
                assert_pitch(bend.as_int(), sensitivity, *pitches.next().unwrap());
            }
            _ => {}
        }
    }
    assert_eq!(pitches.next(), None);
}

fn wheel_file(range: Option<u8>) -> Vec<u8> {
    let mut events = Vec::new();
    if let Some(range) = range {
        events.extend([(0, cc(0, 101, 0)), (0, cc(0, 100, 0)), (0, cc(0, 6, range))]);
    }
    events.extend([
        (0, note_on(0, 62, 90)),
        (0, bend(0, 4096)),
        (240, bend(0, -4096)),
        (480, note_off(0, 62)),
        (480, end_of_track()),
    ]);
    smf_bytes(Format::SingleTrack, 480, vec![events])
}

#[test]
fn imported_wheels_reopen_with_one_interval_for_patch_and_export() {
    for range in [2, 12] {
        let imported = import(&wheel_file(Some(range)));
        let half = f64::from(range) / 2.0;
        let points = &lane(&imported.project.tracks[0], "pitch_bend").points;
        assert_eq!(points[0].value, ParamValue::Cents(half * 100.0));
        assert_eq!(points[1].value, ParamValue::Cents(-half * 100.0));
        assert_receivers(&imported.project, 0, f64::from(range), &[half, -half]);
    }
}

#[test]
fn authored_intervals_use_each_receiver_range_with_and_without_mpe() {
    for mpe in ["", "  mpe: {lower: 2-16, bend_range: 48}\n"] {
        for range in [2.0, 12.0, 2.5, 2.501] {
            let project = parsed_project(&format!(
                "@project\n{mpe}@preset p | source: builtin, plugin: \"builtin.open_synth\", bend_range: {range}\n@track t | instrument: synth/lead, preset: p, ch: 2\n  @phrase p [1:1 - 2:1]\n    C4 q\n  automation: pitch_bend {{1:1=50ct, 1:2=0.5st, 1:3=-1.25st, 1:4=0ct}}\n"
            ));
            assert_receivers(&project, 1, range, &[0.5, 0.5, -1.25, 0.0]);
        }
    }
}

#[test]
fn append_preserves_wide_pitches_with_default_or_explicit_sensitivity() {
    let options = ImportOptions {
        mappings: vec![TrackMapping {
            source_track: 0,
            channel: None,
            target: TrackTarget::ExistingTrack(0),
            name: None,
        }],
        ..ImportOptions::default()
    };
    for mpe in ["", "  mpe: {lower: 2-16, bend_range: 48}\n"] {
        let base = parsed_project(&format!(
            "@project\n{mpe}@preset p | source: builtin, plugin: \"builtin.open_synth\", bend_range: 12\n@track t | instrument: synth/lead, preset: p, ch: 2\n  @phrase intro [1:1 - 1:2]\n    C4 q\n  automation: pitch_bend {{1:1=-8st}}\n"
        ));
        for range in [None, Some(2), Some(3)] {
            let result = import_smf(&wheel_file(range), None, &options, Some(&base)).unwrap();
            assert_eq!(result.project.properties.mpe, base.properties.mpe);
            assert_eq!(result.project.presets, base.presets);
            assert_eq!(
                result.project.tracks[0].phrases[0],
                base.tracks[0].phrases[0]
            );
            let half = f64::from(range.unwrap_or(2)) / 2.0;
            assert_receivers(&result.project, 1, 12.0, &[-8.0, half, -half]);
        }
    }
}

#[test]
fn sensitivity_history_is_channel_local_and_tracks_a_held_wheel() {
    let file = smf_bytes(
        Format::SingleTrack,
        480,
        vec![vec![
            (0, cc(0, 101, 0)),
            (0, cc(0, 100, 0)),
            (0, cc(0, 6, 12)),
            (0, cc(1, 101, 0)),
            (0, cc(1, 100, 0)),
            (0, cc(1, 6, 2)),
            (0, cc(1, 38, 50)),
            (0, note_on(0, 62, 90)),
            (0, note_on(1, 65, 90)),
            (0, bend(0, 4096)),
            (0, bend(1, -4096)),
            (120, cc(1, 38, 25)),
            (240, cc(0, 6, 2)),
            (240, bend(0, 4096)),
            (300, cc(1, 101, 127)),
            (300, cc(1, 100, 127)),
            (300, cc(1, 38, 70)),
            (360, bend(1, 4096)),
            (360, bend(1, -4096)),
            (480, note_off(0, 62)),
            (480, note_off(1, 65)),
            (480, end_of_track()),
        ]],
    );
    let options = ImportOptions {
        split_channels: true,
        ..Default::default()
    };
    let project = import_smf(&file, None, &options, None).unwrap().project;
    let clock = ProjectClock::new(&project.properties).unwrap();
    assert_eq!(
        lane_ticks(&clock, lane(&project.tracks[0], "pitch_bend")),
        [(0, 600.0), (240, 100.0)]
    );
    assert_eq!(
        lane_ticks(&clock, lane(&project.tracks[1], "pitch_bend")),
        [(0, -125.0), (120, -112.5), (360, 112.5), (360, -112.5)]
    );
    assert_receivers(&project, 0, 12.0, &[6.0, 1.0]);
    assert_receivers(&project, 1, 2.5, &[-1.25, -1.125, 1.125, -1.125]);
    let bytes = export_smf(&project, &ExportOptions::default())
        .unwrap()
        .bytes;
    let again = import(&bytes).project;
    assert_receivers(&again, 0, 12.0, &[6.0, 1.0]);
    assert_receivers(&again, 1, 2.5, &[-1.25, -1.125, 1.125, -1.125]);
}

#[test]
fn fixed_sensitivity_receiver_refuses_an_unrepresentable_pitch() {
    let mut project = parsed_project(
        "@project\n@preset p | source: soundfont, program: 0, bend_range: 12\n@track t | preset: p, instrument: piano/acoustic_grand\n  automation: pitch_bend {1:1=1st}\n",
    );
    let played = try_interpret(&project, &InterpretSettings::default()).unwrap();
    assert!(
        played
            .iter()
            .any(|e| matches!(e.event, Interpreted::PitchBend { value: 4096, .. }))
    );
    let lane = project.tracks[0].automation_lane_mut(0).unwrap();
    lane.points[0].value = ParamValue::Cents(600.0);
    assert!(try_interpret(&project, &InterpretSettings::default()).is_err());
    project.tracks[0].automation_lane_mut(0).unwrap().points[0].value = ParamValue::Number(1.0);
    assert!(matches!(
        export_smf(&project, &ExportOptions::default()),
        Err(MidiError::InvalidExport { .. })
    ));
}

#[test]
fn note_bend_uses_the_prepared_preset_range_without_an_automation_lane() {
    let project = parsed_project(
        "@project\n@preset p | source: builtin, plugin: \"builtin.open_synth\", bend_range: 12\n@track t | instrument: synth/lead, preset: p\n  @phrase intro [1:1 - 1:2]\n    C4 q bend=50ct\n",
    );
    let params = oc_engine::preset::builtin_track_params(
        &project,
        Some(&project.presets[0]),
        &project.tracks[0],
    );
    let patch = oc_synth::synth::load_project_patch(&params, None).unwrap();
    let receiver = patch.mpe.unwrap();
    assert!(!receiver.enabled());
    assert_eq!(receiver.bend_range_semitones(), 12.0);
    let events = try_interpret(&project, &InterpretSettings::default()).unwrap();
    let value = events
        .iter()
        .find_map(|e| match e.event {
            Interpreted::PitchBend { value, .. } if value != 0 => Some(value),
            _ => None,
        })
        .unwrap();
    assert_pitch(value, receiver.bend_range_semitones(), 0.5);
}

#[test]
fn default_range_import_can_widen_a_narrow_receiver() {
    let base = parsed_project(
        "@project\n@preset p | source: builtin, plugin: \"builtin.open_synth\", bend_range: 1\n@track t | instrument: synth/lead, preset: p\n  @phrase intro [1:1 - 1:2]\n    C4 q\n",
    );
    let options = ImportOptions {
        mappings: vec![TrackMapping {
            source_track: 0,
            channel: None,
            target: TrackTarget::ExistingTrack(0),
            name: None,
        }],
        ..ImportOptions::default()
    };
    let file = smf_bytes(
        Format::SingleTrack,
        480,
        vec![vec![
            (0, cc(0, 101, 0)),
            (0, cc(0, 100, 0)),
            (0, cc(0, 6, 2)),
            (0, note_on(0, 62, 90)),
            (0, bend(0, 6144)),
            (480, note_off(0, 62)),
            (480, end_of_track()),
        ]],
    );
    let project = import_smf(&file, None, &options, Some(&base))
        .unwrap()
        .project;
    assert_eq!(project.presets[0], base.presets[0]);
    assert_receivers(&project, 0, 2.0, &[1.5]);
}

#[test]
fn unsplit_independent_wheels_report_channel_loss_even_at_equal_ranges() {
    let file = smf_bytes(
        Format::SingleTrack,
        480,
        vec![vec![
            (0, note_on(0, 62, 90)),
            (0, note_on(1, 65, 90)),
            (0, bend(0, 0)),
            (0, bend(1, 4096)),
            (480, note_off(0, 62)),
            (480, note_off(1, 65)),
            (480, end_of_track()),
        ]],
    );
    let result = import(&file);
    assert!(!result.summary.warnings.is_empty());
    assert!(
        result.summary.tracks[0]
            .ignored
            .iter()
            .any(|item| item.kind == "combined_channel_bends" && item.count == 2)
    );
}

#[test]
fn append_without_a_wheel_or_rpn_leaves_a_narrow_preset_untouched() {
    let base = parsed_project(
        "@project\n@preset p | source: builtin, plugin: \"builtin.open_synth\", bend_range: 1\n@track t | instrument: synth/lead, preset: p\n  @phrase intro [1:1 - 1:2]\n    C4 q\n",
    );
    let options = ImportOptions {
        mappings: vec![TrackMapping {
            source_track: 0,
            channel: None,
            target: TrackTarget::ExistingTrack(0),
            name: None,
        }],
        ..ImportOptions::default()
    };
    let file = smf_bytes(
        Format::SingleTrack,
        480,
        vec![vec![
            (0, note_on(0, 62, 90)),
            (480, note_off(0, 62)),
            (480, end_of_track()),
        ]],
    );
    let project = import_smf(&file, None, &options, Some(&base))
        .unwrap()
        .project;
    assert_eq!(project.presets, base.presets);
    assert_eq!(project.tracks[0].preset, base.tracks[0].preset);
}

#[test]
fn append_refuses_to_hide_bend_points_in_an_incompatible_lane() {
    let options = ImportOptions {
        mappings: vec![TrackMapping {
            source_track: 0,
            channel: None,
            target: TrackTarget::ExistingTrack(0),
            name: None,
        }],
        ..ImportOptions::default()
    };
    for attr in [
        "[1:1 - 1:2]",
        "muted",
        "mode=lfo",
        "mode=recorded",
        "mapping(linear)",
    ] {
        let base = oc_dsl::parse(&format!("@project\n@track t | instrument: synth/lead\n  @phrase intro [1:1 - 1:2]\n    C4 q\n  automation: pitch_bend {attr} {{1:1=1st}}\n")).unwrap();
        let before = base.clone();
        let error = import_smf(&wheel_file(None), None, &options, Some(&base)).unwrap_err();
        assert!(matches!(
            error,
            MidiError::InvalidMapping {
                source_track: 0,
                ..
            }
        ));
        assert_eq!(base, before);
    }
}

fn append_first() -> ImportOptions {
    ImportOptions {
        mappings: vec![TrackMapping {
            source_track: 0,
            channel: None,
            target: TrackTarget::ExistingTrack(0),
            name: None,
        }],
        ..Default::default()
    }
}

#[test]
fn implicit_receiver_survives_append_and_reopen() {
    let base = parsed_project(
        "@project\n@track t | instrument: synth/lead\n  @phrase intro [1:1 - 1:2]\n    C4 q\n  automation: pitch_bend {1:1=150ct}\n",
    );
    for (range, receiver) in [(1, 2.0), (2, 2.0), (3, 2.0), (12, 12.0)] {
        let project = import_smf(&wheel_file(Some(range)), None, &append_first(), Some(&base))
            .unwrap()
            .project;
        oc_dsl::validate(&project).unwrap();
        let half = f64::from(range) / 2.0;
        assert_eq!(project.presets.is_empty(), receiver == 2.0);
        assert_receivers(&project, 0, receiver, &[1.5, half, -half]);
    }
    let setup = import_smf(&rpn_bend_fixture(1), None, &append_first(), Some(&base))
        .unwrap()
        .project;
    assert_eq!(setup.presets, base.presets);
    assert_receivers(&setup, 0, 2.0, &[1.5]);
    assert_receivers(&import(&wheel_file(Some(1))).project, 0, 1.0, &[0.5, -0.5]);
}

#[test]
fn append_keeps_off_grid_phrase_and_wheel_aligned() {
    let base = parsed_project(
        "@project\n@track t | instrument: synth/lead\n  @phrase intro [1:1 - 1:2+1/7q]\n    C4 q\n",
    );
    let project = import_smf(&wheel_file(None), None, &append_first(), Some(&base))
        .unwrap()
        .project;
    let reopened = parsed_project(&oc_dsl::serialize(&project));
    let track = &reopened.tracks[0];
    let start = &track.phrases[1].time_range.as_ref().unwrap().start;
    let points = &lane(track, "pitch_bend").points;
    assert_eq!(start, &points[0].position);
    let clock = ProjectClock::new(&reopened.properties).unwrap();
    for (point, expected) in points.iter().zip([8.0 / 7.0, 23.0 / 14.0]) {
        assert!((clock.quarter_notes_at(&point.position).unwrap() - expected).abs() < 1e-12);
    }
}

fn wire_events(project: &Project, options: &ExportOptions) -> Vec<(u32, u8, MidiMessage)> {
    let file = export_smf(project, options).unwrap();
    let mut events = Vec::new();
    for track in Smf::parse(&file.bytes).unwrap().tracks {
        let mut tick = 0;
        for event in track {
            tick += event.delta.as_int();
            if let TrackEventKind::Midi { channel, message } = event.kind {
                events.push((tick, channel.as_int(), message));
            }
        }
    }
    events
}

#[test]
fn rpn_fine_rounds_only_subcent_ranges_outward() {
    let file = smf_bytes(
        Format::SingleTrack,
        480,
        vec![vec![
            (0, cc(0, 101, 0)),
            (0, cc(0, 100, 0)),
            (0, cc(0, 6, 1)),
            (0, cc(0, 38, 14)),
            (0, note_on(0, 62, 90)),
            (120, bend(0, 4096)),
            (480, note_off(0, 62)),
            (480, end_of_track()),
        ]],
    );
    let mut project = import(&file).project;
    assert_eq!(project.presets[0].bend_range, Some(1.14));
    for (range, fine) in [(1.14, 14), (1.0 + 14.0 / 100.0, 14), (2.501, 51)] {
        project.presets[0].bend_range = Some(range);
        let events = wire_events(&project, &ExportOptions::default());
        assert!(events.iter().any(|(_,_,msg)| matches!(msg, MidiMessage::Controller{controller,value} if controller.as_int()==38 && value.as_int()==fine)));
    }
}

#[test]
fn export_uses_playback_scope_for_bend_modulation_and_pressure() {
    for (attr, expected) in [
        ("", vec![(0, 683), (960, 1365), (1440, 0)]),
        ("[1:2 - 1:4]", vec![(480, 1365), (960, 1365)]),
        ("muted", vec![]),
        ("[1:2 - 1:3]", vec![]),
    ] {
        let project = parsed_project(&format!(
            r#"@project
  tempo: 120
@preset p | source: builtin, plugin: "builtin.open_synth", bend_range: 12
@track t | preset: p, instrument: synth/lead
  @phrase intro [1:1 - 2:1]
    C4 w
  automation: pitch_bend {attr} {{1:1=1st, 1:3=2st, 1:4=0st}}
  automation: mod {attr} {{1:1=10%, 1:3=20%, 1:4=0%}}
  automation: pressure {attr} {{1:1=10%, 1:3=20%, 1:4=0%}}
"#
        ));
        let settings = InterpretSettings {
            sample_rate: 48000,
            ..Default::default()
        };
        let playback: Vec<_> = try_interpret(&project, &settings)
            .unwrap()
            .into_iter()
            .filter_map(|event| match event.event {
                Interpreted::PitchBend { value, .. } => {
                    Some(((event.time_samples / 50) as u32, value))
                }
                _ => None,
            })
            .collect();
        let mut wheels = Vec::new();
        let mut rpn = Vec::new();
        let mut modulation = Vec::new();
        let mut pressure = Vec::new();
        for (tick, _, message) in wire_events(&project, &ExportOptions::default()) {
            match message {
                MidiMessage::PitchBend { bend } => wheels.push((tick, bend.as_int())),
                MidiMessage::Controller { controller, value } => match controller.as_int() {
                    1 => modulation.push((tick, value.as_int())),
                    101 | 100 | 6 | 38 => rpn.push((tick, controller.as_int(), value.as_int())),
                    _ => {}
                },
                MidiMessage::ChannelAftertouch { vel } => pressure.push((tick, vel.as_int())),
                _ => {}
            }
        }
        assert_eq!(playback, expected);
        assert_eq!(wheels, expected);
        assert_eq!(rpn.len(), if expected.is_empty() { 0 } else { 6 });
        let other: Vec<_> = expected
            .iter()
            .map(|&(tick, bend)| {
                (
                    tick,
                    match bend {
                        683 => 13,
                        1365 => 25,
                        _ => 0,
                    },
                )
            })
            .collect();
        assert_eq!(modulation, other);
        assert_eq!(pressure, other);
    }
}

fn two_tracks(second_position: &str, second_amount: &str) -> Project {
    parsed_project(&format!(
        r#"@project
@preset p | source: builtin, plugin: "builtin.open_synth", bend_range: 12
@track a | preset: p, instrument: synth/lead, ch: 1
  @phrase first [1:1 - 1:2]
    C4 q
  automation: pitch_bend {{1:1=50ct}}
@track b | instrument: synth/lead, ch: 1
  @phrase second [1:2 - 1:3]
    D4 q
  automation: pitch_bend {{{second_position}={second_amount}}}
"#
    ))
}

#[test]
fn export_uses_one_sensitivity_per_output_channel() {
    let project = two_tracks("1:2", "50ct");
    for format in [0, 1] {
        for separate in [false, true] {
            let options = ExportOptions {
                format,
                channels: if separate {
                    vec![ChannelAssignment {
                        track: 1,
                        channel: 2,
                    }]
                } else {
                    vec![]
                },
                ..Default::default()
            };
            let file = export_smf(&project, &options).unwrap();
            assert_eq!(
                file.report
                    .losses
                    .iter()
                    .any(|item| item.kind == LossKind::Automation),
                !separate
            );
            let mut wheels = Vec::new();
            let mut setups = Vec::new();
            let mut attacks = Vec::new();
            for (tick, channel, message) in wire_events(&project, &options) {
                match message {
                    MidiMessage::PitchBend { bend } => wheels.push((tick, channel, bend.as_int())),
                    MidiMessage::Controller { controller, value } if controller.as_int() == 6 => {
                        setups.push((tick, channel, value.as_int()))
                    }
                    MidiMessage::NoteOn { .. } => attacks.push((tick, channel)),
                    _ => {}
                }
            }
            assert_eq!(setups, [(0, 0, 12)]);
            assert_eq!(attacks, [(0, 0), (480, u8::from(separate))]);
            assert_eq!(
                wheels,
                [
                    (0, 0, 341),
                    (480, u8::from(separate), if separate { 2048 } else { 341 })
                ]
            );
        }
    }
}

#[test]
fn export_rejects_simultaneous_conflicting_wheels_on_a_shared_channel() {
    let options = ExportOptions::default();
    assert!(matches!(
        export_smf(&two_tracks("1:1", "-50ct"), &options),
        Err(MidiError::InvalidExport { .. })
    ));
    assert!(export_smf(&two_tracks("1:1", "0.5st"), &options).is_ok());
}

fn shared_stream_file(format: Format, wheel_tick: u64) -> Vec<u8> {
    smf_bytes(
        format,
        480,
        vec![
            vec![
                (0, cc(0, 101, 0)),
                (0, cc(0, 100, 0)),
                (0, cc(0, 6, 12)),
                (240, cc(0, 6, 3)),
                (240, cc(0, 38, 50)),
                (480, end_of_track()),
            ],
            vec![
                (0, note_on(0, 60, 90)),
                (wheel_tick, bend(0, 4096)),
                (480, note_off(0, 60)),
                (480, end_of_track()),
            ],
        ],
    )
}

#[test]
fn parallel_tracks_share_sensitivity_and_held_wheel_in_tick_order() {
    let file = shared_stream_file(Format::Parallel, 120);
    let project = import(&file).project;
    let clock = ProjectClock::new(&project.properties).unwrap();
    assert_eq!(project.tracks.len(), 1);
    assert_eq!(
        lane_ticks(&clock, lane(&project.tracks[0], "pitch_bend")),
        [(120, 600.0), (240, 175.0)]
    );
    assert_receivers(&project, 0, 12.0, &[6.0, 1.75]);
}

#[test]
fn sequential_tracks_keep_independent_wheel_state() {
    let file = shared_stream_file(Format::Sequential, 0);
    let project = import(&file).project;
    assert_eq!(project.tracks.len(), 1);
    assert_receivers(&project, 0, 2.0, &[1.0]);
}

#[test]
fn simultaneous_parallel_pitch_commands_have_no_track_order() {
    for time in [0, 240] {
        let file = shared_stream_file(Format::Parallel, time);
        assert!(matches!(
            import_smf(&file, None, &Default::default(), None),
            Err(MidiError::InvalidEvent { .. })
        ));
    }
}

#[test]
fn parallel_channel_wheel_reaches_each_track_playing_that_channel() {
    let file = smf_bytes(
        Format::Parallel,
        480,
        vec![
            vec![
                (0, note_on(0, 60, 80)),
                (480, note_off(0, 60)),
                (480, end_of_track()),
            ],
            vec![
                (0, note_on(0, 64, 80)),
                (120, bend(0, 4096)),
                (480, note_off(0, 64)),
                (480, end_of_track()),
            ],
        ],
    );
    let project = import(&file).project;
    assert_eq!(project.tracks.len(), 2);
    let clock = ProjectClock::new(&project.properties).unwrap();
    for track in &project.tracks {
        assert_eq!(
            lane_ticks(&clock, lane(track, "pitch_bend")),
            [(120, 100.0)]
        );
    }
}

#[test]
fn unsplit_single_wheel_warns_when_another_channel_plays_straight() {
    let file = smf_bytes(
        Format::SingleTrack,
        480,
        vec![vec![
            (0, note_on(0, 60, 80)),
            (0, note_on(1, 64, 80)),
            (120, bend(1, 4096)),
            (480, note_off(0, 60)),
            (480, note_off(1, 64)),
            (480, end_of_track()),
        ]],
    );
    let result = import(&file);
    assert!(!result.summary.warnings.is_empty());
    assert!(
        result.summary.tracks[0]
            .ignored
            .iter()
            .any(|loss| loss.kind == "combined_channel_bends" && loss.count == 2)
    );
    let options = ImportOptions {
        split_channels: true,
        ..Default::default()
    };
    let result = import_smf(&file, None, &options, None).unwrap();
    assert!(result.summary.warnings.is_empty());
    assert_eq!(result.project.tracks.len(), 2);
    assert_receivers(&result.project, 0, 2.0, &[]);
    assert_receivers(&result.project, 1, 2.0, &[1.0]);
}

#[test]
fn excluded_channel_override_cannot_take_ownership_of_selected_bends() {
    let options = ExportOptions {
        scope: ExportScope::Track(1),
        channels: vec![ChannelAssignment {
            track: 0,
            channel: 1,
        }],
        ..Default::default()
    };
    for time in ["1:1", "1:2"] {
        let project = two_tracks(time, "-50ct");
        let file = export_smf(&project, &options).unwrap();
        assert!(
            !file
                .report
                .losses
                .iter()
                .any(|loss| loss.kind == LossKind::Automation)
        );
        let events = wire_events(&project, &options);
        let wheels: Vec<_> = events
            .iter()
            .filter_map(|(_, ch, message)| match message {
                MidiMessage::PitchBend { bend } => Some((*ch, bend.as_int())),
                _ => None,
            })
            .collect();
        assert_eq!(wheels, [(0, -2048)]);
        assert!(!events.iter().any(|(_,_,message)|matches!(message,MidiMessage::Controller{controller,..} if controller.as_int()==6)));
    }
}

fn explicit_mpe_member(bend: &str) -> Project {
    let project = parsed_project(&format!(
        r#"@project
  tempo: 120
  mpe: {{lower: 2-16, bend_range: 48}}
@preset p | source: builtin, plugin: "builtin.open_synth", bend_range: 12
  params: {{osc.a.waveform: 0, osc.a.level: 1, osc.b.level: 0, osc.c.level: 0, amp.attack: 0.005s, amp.sustain: 1, filter.cutoff: 6000Hz, output.loudness_trim_db: 0}}
@track t | preset: p, instrument: synth/lead, ch: 2
  engine_params: {{mpe.bend_range: 24}}
  @phrase melody [1:1 - 1:4]
    A4 h
    D4 q ch=4
  automation: pitch_bend {{1:1={bend}}}
"#
    ));
    parsed_project(&oc_dsl::serialize(&project))
}

#[test]
fn mpe_member_wheel_matches_the_effective_patch_and_note_destination() {
    let project = explicit_mpe_member("6st");
    let params = oc_engine::preset::builtin_track_params(
        &project,
        Some(&project.presets[0]),
        &project.tracks[0],
    );
    let patch = oc_synth::synth::load_project_patch(&params, None).unwrap();
    let range = patch.mpe.unwrap().bend_range_semitones();
    assert_eq!(range, 24.0);
    let mut attacks = Vec::new();
    let mut releases = Vec::new();
    let mut wheels = Vec::new();
    for event in try_interpret(&project, &InterpretSettings::default()).unwrap() {
        match event.event {
            Interpreted::NoteOn { channel, note, .. } => attacks.push((channel, note)),
            Interpreted::NoteOff { channel, note } => releases.push((channel, note)),
            Interpreted::PitchBend { channel, value } => wheels.push((channel, value)),
            Interpreted::ProgramChange { channel, .. }
            | Interpreted::ControlChange { channel, .. } => assert_eq!(channel, 1),
            _ => {}
        }
    }
    assert_eq!(attacks, [(1, 69), (3, 62)]);
    assert_eq!(releases, attacks);
    assert_eq!(wheels.len(), 1);
    assert_eq!(wheels[0].0, attacks[0].0);
    assert_pitch(wheels[0].1, range, 6.0);
}

#[cfg(feature = "plugin-host")]
#[test]
fn rendered_mpe_member_interval_matches_the_authored_bend() {
    fn frequency(bend: &str) -> f64 {
        let project = explicit_mpe_member(bend);
        let audio = oc_engine::render_cache::RenderCache::new()
            .render_full(
                &project,
                Path::new("unused.sf2"),
                48_000,
                &mut Default::default(),
            )
            .unwrap();
        // Measure positive zero crossings after attack and before the second note.
        let crossings: Vec<_> = audio
            .chunks_exact(2)
            .skip(14_400)
            .take(24_000)
            .map(|frame| f64::from(frame[0]))
            .collect::<Vec<_>>()
            .windows(2)
            .enumerate()
            .filter_map(|(index, pair)| {
                let [a, b] = [pair[0], pair[1]];
                (a <= 0.0 && b > 0.0).then(|| index as f64 - a / (b - a))
            })
            .collect();
        assert!(crossings.len() > 100);
        48_000.0 * (crossings.len() - 1) as f64 / (crossings.last().unwrap() - crossings[0])
    }
    let cents = 1200.0 * (frequency("6st") / frequency("0ct")).log2();
    assert!((cents - 600.0).abs() < 1.0, "{cents} cents");
}

#[test]
fn append_refuses_an_unserializable_residual_without_changing_the_project() {
    let file = smf_bytes(
        Format::SingleTrack,
        480,
        vec![vec![
            (0, note_on(0, 60, 90)),
            (1, bend(0, 4096)),
            (480, note_off(0, 60)),
            (480, end_of_track()),
        ]],
    );
    for denominator in [2173, 2083] {
        let base = parsed_project(&format!(
            "@project\n@track t | instrument: synth/lead\n  @phrase intro [1:1 - 1:2+1/{denominator}q]\n    C4 q\n"
        ));
        let original = base.clone();
        let result = import_smf(&file, None, &append_first(), Some(&base));
        assert_eq!(base, original);
        if denominator == 2173 {
            assert!(matches!(result, Err(MidiError::InvalidEvent { .. })));
        } else {
            let project = result.unwrap().project;
            let reopened = parsed_project(&oc_dsl::serialize(&project));
            let anchor = &lane(&reopened.tracks[0], "pitch_bend").points[0].position;
            let exact = anchor.exact().unwrap().musical;
            assert_eq!((exact.numerator(), exact.denominator()), (2563, 999840));
        }
    }
}

#[test]
fn parallel_nrpn_selection_does_not_conflict_with_a_wheel() {
    let controls = vec![
        (0, cc(0, 99, 2)),
        (0, cc(0, 98, 9)),
        (0, cc(0, 6, 12)),
        (480, end_of_track()),
    ];
    let notes = vec![
        (0, note_on(0, 60, 90)),
        (0, bend(0, 4096)),
        (480, note_off(0, 60)),
        (480, end_of_track()),
    ];
    for tracks in [vec![controls.clone(), notes.clone()], vec![notes, controls]] {
        let result = import(&smf_bytes(Format::Parallel, 480, tracks));
        assert_receivers(&result.project, 0, 2.0, &[1.0]);
        for kind in ["cc_99", "cc_98", "cc_6"] {
            assert!(
                result
                    .summary
                    .tracks
                    .iter()
                    .flat_map(|t| &t.ignored)
                    .any(|item| item.kind == kind && item.count == 1)
            );
        }
    }
}

#[test]
fn charge_only_additional_shared_channel_wheel_copies() {
    use oc_engine::midi::{ImportLimit, ImportLimits, import_smf_with_limits};
    let notes = vec![
        (0, note_on(0, 60, 90)),
        (120, bend(0, 4096)),
        (480, note_off(0, 60)),
        (480, end_of_track()),
    ];
    let single = smf_bytes(Format::SingleTrack, 480, vec![notes.clone()]);
    let parallel = smf_bytes(
        Format::Parallel,
        480,
        vec![
            notes,
            vec![
                (0, note_on(0, 64, 90)),
                (480, note_off(0, 64)),
                (480, end_of_track()),
            ],
        ],
    );
    let limited = |data: &[u8], max_output_events| {
        import_smf_with_limits(
            data,
            None,
            &Default::default(),
            None,
            &ImportLimits {
                max_output_events,
                ..Default::default()
            },
        )
    };
    assert!(limited(&single, 2).is_ok());
    assert!(limited(&parallel, 4).is_ok());
    assert!(matches!(
        limited(&parallel, 3),
        Err(MidiError::LimitExceeded {
            kind: ImportLimit::OutputEvents,
            ..
        })
    ));
}

#[test]
fn export_detects_cross_track_wheel_sharing_on_note_and_phrase_overrides() {
    for (phrase, note, shared) in [
        ("", " ch=1", true),
        (" | ch: 1", "", true),
        (" | ch: 1", " ch=3", false),
    ] {
        let project = parsed_project(&format!(
            r#"@project
@preset p | source: builtin, plugin: "builtin.open_synth", bend_range: 12
@track a | preset: p, instrument: synth/lead, ch: 1
  @phrase first [1:1 - 1:2]
    C4 q
  automation: pitch_bend {{1:1=50ct}}
@track b | instrument: synth/lead, ch: 2
  @phrase second [1:1 - 1:2]{phrase}
    D4 q{note}
"#
        ));
        let options = ExportOptions::default();
        let file = export_smf(&project, &options).unwrap();
        assert_eq!(
            file.report
                .losses
                .iter()
                .any(|item| item.kind == LossKind::Automation),
            shared
        );
        let mut attacks = Vec::new();
        let mut releases = Vec::new();
        for (_, channel, message) in wire_events(&project, &options) {
            match message {
                MidiMessage::NoteOn { key, .. } => attacks.push((key.as_int(), channel)),
                MidiMessage::NoteOff { key, .. } => releases.push((key.as_int(), channel)),
                MidiMessage::Controller { .. } | MidiMessage::ProgramChange { .. } => {
                    assert!(channel < 2)
                }
                MidiMessage::PitchBend { .. } => assert_eq!(channel, 0),
                _ => {}
            }
        }
        assert_eq!(attacks, [(60, 0), (62, if shared { 0 } else { 2 })]);
        assert_eq!(releases, attacks);
    }
}

#[test]
fn default_channel_mpe_append_keeps_track_wheels_and_member_notes_distinct() {
    let base = parsed_project(
        "@project\n  mpe: {lower: 2-16, bend_range: 48}\n@preset p | source: builtin, plugin: \"builtin.open_synth\", bend_range: 12\n@track t | instrument: synth/lead, preset: p\n  @phrase intro [1:1 - 1:2]\n    C4 q\n  automation: pitch_bend {1:1=-8st}\n",
    );
    let project = import_smf(&wheel_file(Some(3)), None, &append_first(), Some(&base))
        .unwrap()
        .project;
    let reopened = parsed_project(&oc_dsl::serialize(&project));
    let mut notes = Vec::new();
    let mut releases = Vec::new();
    let mut wheels = Vec::new();
    for event in try_interpret(&reopened, &Default::default()).unwrap() {
        match event.event {
            Interpreted::NoteOn { channel, note, .. } => notes.push((channel, note)),
            Interpreted::NoteOff { channel, note } => releases.push((channel, note)),
            Interpreted::PitchBend { channel, value } => wheels.push((channel, value)),
            _ => {}
        }
    }
    assert_eq!(notes, [(1, 60), (1, 62)]);
    assert_eq!(notes, releases);
    // Track wheels still target the track channel. These values alone do
    // not establish an audible interval on an automatically chosen member.
    assert_eq!(wheels.len(), 3);
    for ((channel, value), expected) in wheels.into_iter().zip([-8.0, 1.5, -1.5]) {
        assert_eq!(channel, 0);
        assert_pitch(value, 48.0, expected);
    }
}
