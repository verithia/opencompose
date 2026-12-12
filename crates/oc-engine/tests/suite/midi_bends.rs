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
    let wheels: Vec<_> = try_interpret(&reopened, &InterpretSettings::default())
        .unwrap()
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
            "@project\n{mpe}@preset p | source: builtin, plugin: \"builtin.open_synth\", bend_range: 12\n@track t | instrument: synth/lead, preset: p\n  @phrase intro [1:1 - 1:2]\n    C4 q\n  automation: pitch_bend {{1:1=-8st}}\n"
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
            assert_receivers(&result.project, 0, 12.0, &[-8.0, half, -half]);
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
