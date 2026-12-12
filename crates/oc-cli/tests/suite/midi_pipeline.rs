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
    let text = "@preset piano | source: soundfont\n@track keys\n  @clip line [1:1 - 2:1]\n    - first | preset: piano\n      @0 C4 q\n      @1 poly C4 65\n";
    oc_dsl::authored::parse(text).unwrap();
    std::fs::write(&project, text).unwrap();
    let before = std::fs::read(&source).unwrap();
    let failed = run(&["midi", "export", path(&project), "--out", path(&source)]);
    assert!(!failed.status.success());
    assert_eq!(std::fs::read(&source).unwrap(), before);
}
