//! CLI surface for the application MIDI pipeline.

use std::path::{Path, PathBuf};

use midly::num::{u7, u24, u28};
use midly::{Format, Header, MetaMessage, MidiMessage, Smf, Timing, TrackEvent, TrackEventKind};

fn temp_dir(name: &str) -> PathBuf {
    oc_test_support::temp_dir("opencompose-midi", name)
}

fn fixture() -> Vec<u8> {
    let events = vec![
        (0, TrackEventKind::Meta(MetaMessage::TrackName(b"CLI"))),
        (
            0,
            TrackEventKind::Meta(MetaMessage::Tempo(u24::new(500_000))),
        ),
        (
            0,
            TrackEventKind::Meta(MetaMessage::TimeSignature(4, 2, 24, 8)),
        ),
        (
            0,
            TrackEventKind::Midi {
                channel: 0.into(),
                message: MidiMessage::ProgramChange {
                    program: u7::new(0),
                },
            },
        ),
        (
            0,
            TrackEventKind::Midi {
                channel: 0.into(),
                message: MidiMessage::NoteOn {
                    key: u7::new(60),
                    vel: u7::new(100),
                },
            },
        ),
        (
            480,
            TrackEventKind::Midi {
                channel: 0.into(),
                message: MidiMessage::NoteOff {
                    key: u7::new(60),
                    vel: u7::new(0),
                },
            },
        ),
        (480, TrackEventKind::Meta(MetaMessage::EndOfTrack)),
    ];
    let mut previous = 0_u64;
    let events = events
        .into_iter()
        .map(|(tick, kind)| {
            let delta = u28::try_from((tick - previous) as u32).unwrap();
            previous = tick;
            TrackEvent { delta, kind }
        })
        .collect();
    let smf = Smf {
        header: Header::new(Format::SingleTrack, Timing::Metrical(480.into())),
        tracks: vec![events],
    };
    let mut bytes = Vec::new();
    smf.write_std(&mut bytes).unwrap();
    bytes
}

fn run(args: &[&str]) -> std::process::Output {
    crate::ocp().args(args).output().unwrap()
}

fn path(path: &Path) -> &str {
    path.to_str().unwrap()
}

#[test]
fn cli_midi_import_export_and_legacy_converter_still_work() {
    let dir = temp_dir("pipeline");
    let midi = dir.join("input.mid");
    let ocp = dir.join("project.ocp");
    let exported = dir.join("exported.mid");
    let legacy = dir.join("legacy.ocp");
    std::fs::write(&midi, fixture()).unwrap();

    let imported = run(&[
        "midi",
        "import",
        path(&midi),
        "--out",
        path(&ocp),
        "--json-summary",
    ]);
    assert!(
        imported.status.success(),
        "import failed: {}",
        String::from_utf8_lossy(&imported.stderr)
    );
    let summary: serde_json::Value = serde_json::from_slice(&imported.stdout).unwrap();
    assert_eq!(summary["target_ppq"], 480);
    assert_eq!(summary["tracks"][0]["note_count"], 1);
    assert!(std::fs::read_to_string(&ocp).unwrap().contains("@track"));

    let exported_result = run(&[
        "midi",
        "export",
        path(&ocp),
        "--out",
        path(&exported),
        "--json-report",
    ]);
    assert!(
        exported_result.status.success(),
        "export failed: {}",
        String::from_utf8_lossy(&exported_result.stderr)
    );
    let report: serde_json::Value = serde_json::from_slice(&exported_result.stdout).unwrap();
    assert_eq!(report["written"][0]["notes"], 1);
    assert_eq!(report["format"], 1);
    let bytes = std::fs::read(&exported).unwrap();
    let smf = Smf::parse(&bytes).unwrap();
    assert_eq!(smf.header.format, Format::Parallel);
    assert_eq!(smf.tracks.len(), 2);

    let legacy_result = run(&["midi2ocp", path(&midi), "--output", path(&legacy)]);
    assert!(
        legacy_result.status.success(),
        "midi2ocp failed: {}",
        String::from_utf8_lossy(&legacy_result.stderr)
    );
    assert!(!std::fs::read_to_string(&legacy).unwrap().is_empty());

    let _ = std::fs::remove_dir_all(&dir);
}

fn fixture_with(message: MidiMessage) -> Vec<u8> {
    let bytes = fixture();
    let mut smf = Smf::parse(&bytes).unwrap();
    smf.tracks[0].insert(
        4,
        TrackEvent {
            delta: 0.into(),
            kind: TrackEventKind::Midi {
                channel: 0.into(),
                message,
            },
        },
    );
    let mut encoded = vec![];
    smf.write_std(&mut encoded).unwrap();
    encoded
}

#[test]
fn typed_import_and_export_keep_controller_program_channel_and_velocity() {
    let temp = tempfile::tempdir().unwrap();
    let source = temp.path().join("controller.mid");
    let project = temp.path().join("controller.ocp");
    let export = temp.path().join("reopened.mid");
    let cc = MidiMessage::Controller {
        controller: 71.into(),
        value: 92.into(),
    };
    std::fs::write(&source, fixture_with(cc)).unwrap();
    let imported = run(&["midi", "import", path(&source), "--out", path(&project)]);
    assert!(
        imported.status.success(),
        "{}",
        String::from_utf8_lossy(&imported.stderr)
    );
    let text = std::fs::read_to_string(&project).unwrap();
    let authored = oc_dsl::authored::parse(&text).unwrap();
    assert_eq!(text, oc_dsl::authored::serialize(&authored));
    let checked = run(&["check", path(&project), "--json"]);
    assert!(
        checked.status.success(),
        "{}",
        String::from_utf8_lossy(&checked.stderr)
    );
    let report: serde_json::Value = serde_json::from_slice(&checked.stdout).unwrap();
    assert_eq!(report["valid"], true);
    let exported = run(&["midi", "export", path(&project), "--out", path(&export)]);
    assert!(
        exported.status.success(),
        "{}",
        String::from_utf8_lossy(&exported.stderr)
    );
    let bytes = std::fs::read(&export).unwrap();
    let smf = Smf::parse(&bytes).unwrap();
    let events: Vec<_> = smf
        .tracks
        .iter()
        .flatten()
        .filter_map(|event| match event.kind {
            TrackEventKind::Midi { message, channel } if channel.as_int() == 0 => Some(message),
            _ => None,
        })
        .collect();
    assert!(events.contains(&cc));
    assert!(events.contains(&MidiMessage::ProgramChange { program: 0.into() }));
    assert!(events.contains(&MidiMessage::NoteOn {
        key: 60.into(),
        vel: 100.into()
    }));
}

#[test]
fn unrepresentable_midi_changes_never_replace_an_existing_destination() {
    let temp = tempfile::tempdir().unwrap();
    let source = temp.path().join("performance.mid");
    let project = temp.path().join("performance.ocp");
    std::fs::write(
        &source,
        fixture_with(MidiMessage::Aftertouch {
            key: 60.into(),
            vel: 65.into(),
        }),
    )
    .unwrap();
    std::fs::write(&project, b"existing source").unwrap();
    for args in [
        &["midi", "import", path(&source), "--out", path(&project)][..],
        &["midi2ocp", path(&source), "-o", path(&project)],
    ] {
        let failed = run(args);
        assert!(!failed.status.success());
        assert!(String::from_utf8_lossy(&failed.stderr).contains("poly_aftertouch"));
        assert_eq!(std::fs::read(&project).unwrap(), b"existing source");
    }
    let text = "@preset piano | source: soundfont\n@clip line\n  - first | preset: piano\n    @0 C4 q\n    @1 poly C4 65\n\n@track keys\n  clip: line [1:1 - 2:1]\n";
    oc_dsl::authored::parse(text).unwrap();
    std::fs::write(&project, text).unwrap();
    let before = std::fs::read(&source).unwrap();
    let failed = run(&["midi", "export", path(&project), "--out", path(&source)]);
    assert!(!failed.status.success());
    assert_eq!(std::fs::read(&source).unwrap(), before);
}

type Message = (u32, u8, MidiMessage);

fn timed_source(events: &[Message]) -> Vec<u8> {
    let mut track = vec![];
    let mut previous = 0;
    for kind in [
        TrackEventKind::Meta(MetaMessage::TimeSignature(6, 3, 24, 8)),
        TrackEventKind::Meta(MetaMessage::Tempo(500_000.into())),
    ] {
        track.push(TrackEvent {
            delta: 0.into(),
            kind,
        });
    }
    for &(tick, channel, message) in events {
        track.push(TrackEvent {
            delta: (tick - previous).into(),
            kind: TrackEventKind::Midi {
                channel: (channel - 1).into(),
                message,
            },
        });
        previous = tick;
    }
    track.push(TrackEvent {
        delta: 0.into(),
        kind: TrackEventKind::Meta(MetaMessage::EndOfTrack),
    });
    let smf = Smf {
        header: Header::new(Format::SingleTrack, Timing::Metrical(480.into())),
        tracks: vec![track],
    };
    let mut bytes = vec![];
    smf.write_std(&mut bytes).unwrap();
    bytes
}

fn roundtrip_messages(events: &[Message], split: bool) -> oc_dsl::authored::Project {
    let temp = tempfile::tempdir().unwrap();
    let source = temp.path().join("channels.mid");
    let project = temp.path().join("channels.ocp");
    let export = temp.path().join("reopened.mid");
    std::fs::write(&source, timed_source(events)).unwrap();
    let mut args = vec![
        "midi",
        "import",
        path(&source),
        "--out",
        path(&project),
        "--json-summary",
    ];
    if split {
        args.push("--split-channels");
    }
    let result = run(&args);
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    let summary: serde_json::Value = serde_json::from_slice(&result.stdout).unwrap();
    assert_eq!(summary["sustain_expanded_notes"], 0);
    let authored = oc_dsl::authored::parse(&std::fs::read_to_string(&project).unwrap()).unwrap();
    for unit in summary["tracks"].as_array().unwrap() {
        let row = unit["target_track"].as_u64().unwrap() as usize;
        assert_eq!(authored.tracks[row].name, unit["name"]);
        assert!(authored.presets.iter().any(|p| p.name == unit["preset"]));
    }
    let result = run(&["midi", "export", path(&project), "--out", path(&export)]);
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    let bytes = std::fs::read(&export).unwrap();
    if !split {
        let selected = temp.path().join("selected.mid");
        let result = run(&[
            "midi",
            "export",
            path(&project),
            "--out",
            path(&selected),
            "--tracks",
            "0",
        ]);
        assert!(
            result.status.success(),
            "{}",
            String::from_utf8_lossy(&result.stderr)
        );
        assert_eq!(std::fs::read(&selected).unwrap(), bytes);
    }
    let smf = Smf::parse(&bytes).unwrap();
    assert_eq!(smf.header.timing, Timing::Metrical(480.into()));
    let mut decoded = vec![];
    for track in &smf.tracks {
        let mut tick = 0;
        for event in track {
            tick += event.delta.as_int();
            if let TrackEventKind::Midi { channel, message } = event.kind {
                // MIDI bend sensitivity setup is generated by the SMF writer.
                if matches!(message,MidiMessage::Controller{controller,..} if matches!(controller.as_int(),101|100|6|38))
                {
                    continue;
                }
                decoded.push((tick, channel.as_int() + 1, message));
            }
        }
    }
    decoded.sort_by_key(|&(tick, ch, _)| (tick, ch));
    assert_eq!(decoded, events);
    authored
}

fn key_down(key: u8, velocity: u8) -> MidiMessage {
    MidiMessage::NoteOn {
        key: key.into(),
        vel: velocity.into(),
    }
}
fn key_up(key: u8) -> MidiMessage {
    MidiMessage::NoteOff {
        key: key.into(),
        vel: 0.into(),
    }
}
fn cc(controller: u8, value: u8) -> MidiMessage {
    MidiMessage::Controller {
        controller: controller.into(),
        value: value.into(),
    }
}
#[test]
fn single_track_retains_channels_program_zero_and_unconfigured_parts_with_either_row_layout() {
    let events = [
        (0, 3, key_down(60, 96)),
        (0, 4, MidiMessage::ProgramChange { program: 0.into() }),
        (30, 4, key_down(61, 96)),
        (60, 10, key_down(38, 95)),
        (90, 4, cc(1, 64)),
        (120, 10, key_up(38)),
        (330, 3, key_up(60)),
        (360, 4, key_up(61)),
    ];
    for split in [false, true] {
        let document = roundtrip_messages(&events, split);
        assert_eq!(document.tracks.len(), if split { 3 } else { 1 });
        assert_eq!(document.definitions().count(), document.tracks.len());
        let plan = document.schedule().unwrap();
        assert_eq!(plan.instances.len(), 3);
        for instance in plan.instances.values() {
            assert!(instance.instrument.main_mix.is_none());
            let channel = instance.instrument.midi_channel.unwrap().get();
            assert!(instance.events.iter().all(|e| e.channel == channel));
        }
    }
}

#[test]
fn pedal_hold_does_not_move_the_key_release_or_other_messages() {
    roundtrip_messages(
        &[
            (0, 6, MidiMessage::ProgramChange { program: 53.into() }),
            (0, 6, key_down(57, 87)),
            (60, 6, cc(1, 64)),
            (180, 6, cc(64, 127)),
            (210, 6, MidiMessage::ChannelAftertouch { vel: 103.into() }),
            (
                240,
                6,
                MidiMessage::PitchBend {
                    bend: midly::PitchBend(10240.into()),
                },
            ),
            (300, 6, key_up(57)),
            (390, 6, cc(64, 0)),
        ],
        false,
    );
}

#[test]
fn selection_exports_only_the_requested_placement_of_a_shared_clip() {
    let temp = tempfile::tempdir().unwrap();
    let input = temp.path().join("shared.ocp");
    let out = temp.path().join("shared.mid");
    let text = "@preset piano | source: soundfont, program: 0\n@clip line\n  - keys | preset: piano\n    @0 C4 q\n@track first\n  clip: line [1:1 - 2:1]\n@track second\n  clip: line [2:1 - 3:1]\n";
    std::fs::write(&input, text).unwrap();
    let selected = run(&[
        "midi",
        "export",
        path(&input),
        "--out",
        path(&out),
        "--tracks",
        "1",
    ]);
    assert!(
        selected.status.success(),
        "{}",
        String::from_utf8_lossy(&selected.stderr)
    );
    let bytes = std::fs::read(&out).unwrap();
    let score = Smf::parse(&bytes).unwrap();
    let notes: Vec<_> = score
        .tracks
        .iter()
        .flat_map(|track| {
            let mut tick = 0;
            track.iter().filter_map(move |event| {
                tick += event.delta.as_int();
                if let TrackEventKind::Midi {
                    message: MidiMessage::NoteOn { key, vel },
                    ..
                } = event.kind
                    && vel.as_int() > 0
                {
                    return Some((tick, key.as_int()));
                }
                None
            })
        })
        .collect();
    let Timing::Metrical(ppq) = score.header.timing else {
        panic!("MIDI export must retain a musical tick clock");
    };
    assert_eq!(notes, vec![(4 * u32::from(ppq.as_int()), 60)]);
}

#[test]
fn a_single_source_with_two_unconfigured_channels_never_gains_program_changes() {
    let events = [
        (0, 3, key_down(60, 96)),
        (30, 4, key_down(61, 96)),
        (330, 3, key_up(60)),
        (360, 4, key_up(61)),
    ];
    for split in [false, true] {
        let project = roundtrip_messages(&events, split);
        assert_eq!(project.tracks.len(), if split { 2 } else { 1 });
    }
}

#[test]
fn conductor_program_follows_its_receiving_channel_even_when_empty_tracks_are_removed() {
    let temp = tempfile::tempdir().unwrap();
    let source = temp.path().join("parallel.mid");
    let project = temp.path().join("parallel.ocp");
    let export = temp.path().join("out.mid");
    let program = MidiMessage::ProgramChange { program: 53.into() };
    let events = [
        (0, 3, program),
        (0, 3, key_down(60, 96)),
        (120, 3, key_up(60)),
    ];
    let bytes = timed_source(&events);
    let mut smf = Smf::parse(&bytes).unwrap();
    smf.header.format = Format::Parallel;
    let mut conductor: Vec<_> = smf.tracks[0].drain(..3).collect();
    conductor.push(TrackEvent {
        delta: 0.into(),
        kind: TrackEventKind::Meta(MetaMessage::EndOfTrack),
    });
    smf.tracks.insert(0, conductor);
    let save = |smf: &Smf<'_>| {
        smf.write_std(std::fs::File::create(&source).unwrap())
            .unwrap()
    };
    save(&smf);
    for args in [
        &["midi", "import", path(&source), "--out", path(&project)][..],
        &[
            "midi",
            "import",
            path(&source),
            "--out",
            path(&project),
            "--keep-empty",
        ],
        &["midi2ocp", path(&source), "-o", path(&project)],
    ] {
        let result = run(args);
        assert!(
            result.status.success(),
            "{}",
            String::from_utf8_lossy(&result.stderr)
        );
        let result = run(&["midi", "export", path(&project), "--out", path(&export)]);
        assert!(
            result.status.success(),
            "{}",
            String::from_utf8_lossy(&result.stderr)
        );
        let reopened = std::fs::read(&export).unwrap();
        let reopened = Smf::parse(&reopened).unwrap();
        let mut messages = vec![];
        for track in reopened.tracks {
            let mut tick = 0;
            for event in track {
                tick += event.delta.as_int();
                if let TrackEventKind::Midi { channel, message } = event.kind
                    && !matches!(message, MidiMessage::Controller { .. })
                {
                    messages.push((tick, channel.as_int() + 1, message));
                }
            }
        }
        assert_eq!(messages, events);
    }
    let previous = std::fs::read(&project).unwrap();
    smf.tracks.push(smf.tracks[1].clone());
    save(&smf);
    let result = run(&["midi", "import", path(&source), "--out", path(&project)]);
    assert!(!result.status.success());
    assert!(String::from_utf8_lossy(&result.stderr).contains("exactly one receiving track"));
    assert_eq!(std::fs::read(&project).unwrap(), previous);
}

#[test]
fn midi_import_refuses_program_retiming_and_collapsed_controls_before_publication() {
    let temp = tempfile::tempdir().unwrap();
    let source = temp.path().join("events.mid");
    let project = temp.path().join("events.ocp");
    std::fs::write(&project, b"saved").unwrap();
    let refuse = |events: &[Message], reason: &str| {
        std::fs::write(&source, timed_source(events)).unwrap();
        for args in [
            &["midi", "import", path(&source), "--out", path(&project)][..],
            &["midi2ocp", path(&source), "-o", path(&project)],
        ] {
            let result = run(args);
            assert!(!result.status.success());
            let error = String::from_utf8_lossy(&result.stderr);
            assert!(error.contains(reason), "{error}");
            assert_eq!(std::fs::read(&project).unwrap(), b"saved");
        }
    };
    let program = MidiMessage::ProgramChange { program: 53.into() };
    refuse(
        &[
            (0, 3, key_down(60, 96)),
            (120, 3, key_up(60)),
            (180, 3, program),
            (240, 3, key_down(64, 96)),
            (360, 3, key_up(64)),
        ],
        "tick 180",
    );
    refuse(
        &[
            (0, 3, key_down(60, 96)),
            (0, 3, program),
            (120, 3, key_up(60)),
        ],
        "program change",
    );
    refuse(
        &[
            (0, 3, key_down(60, 96)),
            (60, 3, cc(64, 127)),
            (120, 3, key_up(60)),
            (240, 3, cc(64, 0)),
            (240, 3, cc(64, 127)),
            (480, 3, cc(64, 0)),
        ],
        "multiple CC64",
    );
    let pressure = |v: u8| MidiMessage::ChannelAftertouch { vel: v.into() };
    let wheel = |v| MidiMessage::PitchBend {
        bend: midly::PitchBend::from_int(v),
    };
    for (a, b, reason) in [
        (cc(1, 90), cc(1, 10), "multiple CC1"),
        (pressure(90), pressure(10), "multiple channel pressure"),
        (wheel(100), wheel(50), "multiple pitch wheel"),
    ] {
        refuse(
            &[
                (0, 3, key_down(60, 96)),
                (60, 3, a),
                (60, 3, b),
                (120, 3, key_up(60)),
            ],
            reason,
        );
    }
}

fn at_resolution(events: &[Message], ppq: u16) -> Vec<Message> {
    let temp = tempfile::tempdir().unwrap();
    let source = temp.path().join("input.mid");
    let project = temp.path().join("result.ocp");
    let output = temp.path().join("output.mid");
    let mut bytes = timed_source(events);
    bytes[12..14].copy_from_slice(&ppq.to_be_bytes());
    std::fs::write(&source, bytes).unwrap();
    let imported = run(&[
        "midi",
        "import",
        path(&source),
        "--out",
        path(&project),
        "--json-summary",
    ]);
    assert!(
        imported.status.success(),
        "{}",
        String::from_utf8_lossy(&imported.stderr)
    );
    let exported = run(&[
        "midi",
        "export",
        path(&project),
        "--out",
        path(&output),
        "--ppq",
        &ppq.to_string(),
    ]);
    assert!(
        exported.status.success(),
        "{}",
        String::from_utf8_lossy(&exported.stderr)
    );
    let bytes = std::fs::read(output).unwrap();
    let smf = Smf::parse(&bytes).unwrap();
    assert_eq!(smf.header.timing, Timing::Metrical(ppq.into()));
    let mut decoded = vec![];
    for track in smf.tracks {
        let mut tick = 0;
        for event in track {
            tick += event.delta.as_int();
            if let TrackEventKind::Midi { channel, message } = event.kind {
                if matches!(message,MidiMessage::Controller{controller,..} if matches!(controller.as_int(),101|100|6|38))
                {
                    continue;
                }
                decoded.push((tick, channel.as_int() + 1, message));
            }
        }
    }
    let report: serde_json::Value = serde_json::from_slice(&imported.stdout).unwrap();
    assert_eq!(report["target_ppq"], ppq);
    decoded
}

#[test]
fn exact_midi_ticks_survive_high_and_nondivisible_source_ppq() {
    for ppq in [960, 953] {
        let events = [
            (1, 6, key_down(57, 87)),
            (2, 6, cc(1, 70)),
            (3, 6, key_up(57)),
        ];
        assert_eq!(at_resolution(&events, ppq), events);
    }
}

#[test]
fn pedal_key_release_order_is_preserved_or_refused_before_writing() {
    let temp = tempfile::tempdir().unwrap();
    let source = temp.path().join("input.mid");
    let project = temp.path().join("result.ocp");
    std::fs::write(&project, b"original").unwrap();
    for release in [key_up(57), key_down(57, 0)] {
        let mut events = [
            (0, 6, key_down(57, 87)),
            (120, 6, cc(64, 127)),
            (120, 6, release),
            (390, 6, cc(64, 0)),
        ];
        std::fs::write(&source, timed_source(&events)).unwrap();
        for args in [
            &["midi", "import", path(&source), "--out", path(&project)][..],
            &["midi2ocp", path(&source), "-o", path(&project)],
        ] {
            let result = run(args);
            assert!(!result.status.success());
            assert!(String::from_utf8_lossy(&result.stderr).contains("CC64"));
            assert_eq!(std::fs::read(&project).unwrap(), b"original");
        }
        events.swap(1, 2);
        let decoded = at_resolution(&events, 480);
        events[1].2 = key_up(57);
        assert_eq!(decoded, events);
    }
}

#[test]
fn independent_sequences_are_never_merged_for_authoring() {
    let temp = tempfile::tempdir().unwrap();
    let source = temp.path().join("sequence.mid");
    let project = temp.path().join("saved.ocp");
    std::fs::write(&project, b"original").unwrap();
    let first = timed_source(&[(0, 3, MidiMessage::ProgramChange { program: 53.into() })]);
    let second = timed_source(&[(0, 3, key_down(60, 90)), (120, 3, key_up(60))]);
    let mut smf = Smf::parse(&first).unwrap();
    smf.header.format = Format::Sequential;
    smf.tracks.extend(Smf::parse(&second).unwrap().tracks);
    smf.write_std(std::fs::File::create(&source).unwrap())
        .unwrap();
    for args in [
        &["midi", "import", path(&source), "--out", path(&project)][..],
        &["midi2ocp", path(&source), "-o", path(&project)],
    ] {
        let failed = run(args);
        assert!(!failed.status.success());
        assert!(String::from_utf8_lossy(&failed.stderr).contains("type 2"));
        assert_eq!(std::fs::read(&project).unwrap(), b"original");
    }
}

#[test]
fn midi_export_refuses_per_note_controls_before_replacing_the_file() {
    let temp = tempfile::tempdir().unwrap();
    let source = temp.path().join("input.ocp");
    let output = temp.path().join("saved.mid");
    std::fs::write(&output, b"original").unwrap();
    for control in [
        "bend=50ct",
        "expression={pressure: 50%}",
        "articulation=legato",
    ] {
        let text = format!(
            "@preset p | source: soundfont, program: 0\n@clip c\n  - i | preset: p\n    @0 A4 q {control}\n@track lead\n  clip: c [0 - 4]\n"
        );
        oc_dsl::authored::parse(&text).unwrap();
        std::fs::write(&source, text).unwrap();
        let failed = run(&["midi", "export", path(&source), "--out", path(&output)]);
        assert!(!failed.status.success(), "{control}");
        let error = String::from_utf8_lossy(&failed.stderr);
        assert!(
            error.contains(control.split_once('=').unwrap().0),
            "{error}"
        );
        assert_eq!(std::fs::read(&output).unwrap(), b"original");
    }
}

#[test]
fn full_midi_port_preserves_each_unconfigured_source_channel() {
    let mut events = vec![];
    for ch in 1..=16 {
        let key = if ch == 10 { 38 } else { 60 };
        events.push((0, ch, key_down(key, 96)));
    }
    for ch in 1..=16 {
        let key = if ch == 10 { 38 } else { 60 };
        events.push((120, ch, key_up(key)));
    }
    for split in [false, true] {
        roundtrip_messages(&events, split);
    }
}

#[test]
fn per_note_export_checks_only_selected_sounding_placements() {
    let temp = tempfile::tempdir().unwrap();
    let source = temp.path().join("selection.ocp");
    let output = temp.path().join("selected.mid");
    let text = r#"@preset piano | source: soundfont, program: 0
@clip plain
  - i | preset: piano
    @0 C4 q

@clip bent
  - i | preset: piano
    @0 A4 q bend=50ct

@track straight
  clip: plain [0 - 4]
@track altered
  clip: bent [0 - 4]
"#;
    std::fs::write(&source, text).unwrap();
    let export = |extra: &[&str]| {
        let mut args = vec!["midi", "export", path(&source), "--out", path(&output)];
        args.extend_from_slice(extra);
        run(&args)
    };
    let selected = export(&["--tracks", "0"]);
    assert!(
        selected.status.success(),
        "{}",
        String::from_utf8_lossy(&selected.stderr)
    );
    let bytes = std::fs::read(&output).unwrap();
    let keys = Smf::parse(&bytes)
        .unwrap()
        .tracks
        .iter()
        .flatten()
        .filter_map(|e| match e.kind {
            TrackEventKind::Midi {
                message: MidiMessage::NoteOn { key, .. },
                ..
            } => Some(key.as_int()),
            _ => None,
        })
        .collect::<Vec<_>>();
    assert_eq!(keys, [60]);
    for extra in [&["--tracks", "1"][..], &["--tracks", "0-1"], &[]] {
        let failed = export(extra);
        assert!(!failed.status.success());
        assert!(String::from_utf8_lossy(&failed.stderr).contains("bend"));
        assert_eq!(std::fs::read(&output).unwrap(), bytes);
    }
    std::fs::write(
        &source,
        text.replace("@track altered", "@track altered | mute"),
    )
    .unwrap();
    assert!(export(&[]).status.success());
}

#[test]
fn midi_export_does_not_consult_named_audio_output_eligibility() {
    let temp = tempfile::tempdir().unwrap();
    let source = temp.path().join("named-output.ocp");
    let out = temp.path().join("score.mid");
    std::fs::write(
        &source,
        r#"@preset p | source: vst3, plugin: "uninstalled"
@clip c
  - i | preset: p
    @0 C4 q
  - i.Snare
@track t
  clip: c [0 - 1]"#,
    )
    .unwrap();
    let result = run(&["midi", "export", path(&source), "--out", path(&out)]);
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    let bytes = std::fs::read(out).unwrap();
    let parsed = Smf::parse(&bytes).unwrap();
    assert_eq!(
        parsed
            .tracks
            .iter()
            .flatten()
            .filter(|event| matches!(
                event.kind,
                TrackEventKind::Midi { message: MidiMessage::NoteOn { key, vel }, .. }
                if key.as_int() == 60 && vel.as_int() > 0
            ))
            .count(),
        1
    );
}

#[test]
fn disjoint_sustain_uses_share_one_ordered_midi_stream() {
    let temp = tempfile::tempdir().unwrap();
    let input = temp.path().join("repeated-pedal.ocp");
    let output = temp.path().join("repeated-pedal.mid");
    std::fs::write(
        &input,
        r#"@preset p | source: builtin, plugin: "builtin.open_synth"
@clip line
  - keys | preset: p, channel: 3
    @0 cc64 127
    @0 A4 q
@track later
  clip: line [2 - 4]
@track earlier
  clip: line [0 - 2]"#,
    )
    .unwrap();
    for format in ["0", "1"] {
        let result = run(&[
            "midi",
            "export",
            path(&input),
            "--out",
            path(&output),
            "--format",
            format,
            "--ppq",
            "480",
        ]);
        assert!(
            result.status.success(),
            "{}",
            String::from_utf8_lossy(&result.stderr)
        );
        let bytes = std::fs::read(&output).unwrap();
        let midi = Smf::parse(&bytes).unwrap();
        assert_eq!(midi.tracks.len(), if format == "1" { 2 } else { 1 });
        let mut tick = 0;
        let events: Vec<_> = midi
            .tracks
            .last()
            .unwrap()
            .iter()
            .filter_map(|event| {
                tick += event.delta.as_int();
                if let TrackEventKind::Midi { channel, message } = event.kind {
                    assert_eq!(channel.as_int(), 2);
                    Some((tick, message))
                } else {
                    None
                }
            })
            .collect();
        assert_eq!(
            events,
            [
                (0, cc(64, 127)),
                (0, key_down(69, 80)),
                (480, key_up(69)),
                (960, cc(64, 0)),
                (960, cc(64, 127)),
                (960, key_down(69, 80)),
                (1440, key_up(69)),
                (1920, cc(64, 0)),
            ]
        );
    }
}

#[test]
fn overlapping_public_midi_keys_refuse_before_replacing_the_file() {
    let temp = tempfile::tempdir().unwrap();
    let input = temp.path().join("overlap.ocp");
    let output = temp.path().join("existing.mid");
    let source = r#"@preset p | source: builtin, plugin: "builtin.open_synth"
@clip line
  - keys | preset: p, channel: 3
    @0 A4 h
@track first
  clip: line [0 - 2]
@track second
  clip: line [1 - 3]"#;
    std::fs::write(&input, source).unwrap();
    std::fs::write(&output, b"existing").unwrap();
    let result = run(&["midi", "export", path(&input), "--out", path(&output)]);
    assert!(!result.status.success());
    assert!(String::from_utf8_lossy(&result.stderr).contains("overlapping notes on the same key"));
    assert_eq!(std::fs::read(&output).unwrap(), b"existing");
}
