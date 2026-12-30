//! CLI export formats and the top-level command surface.

use std::path::{Path, PathBuf};
use std::process::Output;

use midly::{Format, MidiMessage, Smf, TrackEventKind};

const PROJECT: &str = r#"@project
  tempo: 120
  time_signature: 4/4

@preset lead | source: soundfont, program: 80
@clip riff
  - notes | preset: lead
    @0 C4 q mf
    @1 E4 q mf
    @2 G4 h mf

@track lead
  clip: riff [1:1 - 2:1]
"#;

fn temp_dir(name: &str) -> PathBuf {
    oc_test_support::temp_dir("opencompose-export", name)
}

fn run(args: &[&str]) -> Output {
    crate::ocp().args(args).output().unwrap()
}

fn path(path: &Path) -> &str {
    path.to_str().unwrap()
}

fn stderr(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

#[test]
fn export_midi_uses_the_same_smf_writer_as_midi_export() {
    let dir = temp_dir("midi");
    let ocp = dir.join("song.ocp");
    let export = dir.join("export.mid");
    let direct = dir.join("direct.mid");
    std::fs::write(&ocp, PROJECT).unwrap();

    let exported = run(&[
        "export",
        path(&ocp),
        "--format",
        "midi",
        "-o",
        path(&export),
    ]);
    assert!(
        exported.status.success(),
        "export --format midi failed: {}",
        stderr(&exported)
    );

    let directed = run(&["midi", "export", path(&ocp), "--out", path(&direct)]);
    assert!(
        directed.status.success(),
        "midi export failed: {}",
        stderr(&directed)
    );

    let bytes = std::fs::read(&export).unwrap();
    assert_eq!(
        bytes,
        std::fs::read(&direct).unwrap(),
        "export and midi export must share one SMF writer"
    );

    let smf = Smf::parse(&bytes).unwrap();
    assert_eq!(smf.header.format, Format::Parallel);
    let mut keys = Vec::new();
    let mut note_offs = 0;
    for track in &smf.tracks {
        for event in track {
            match event.kind {
                TrackEventKind::Midi {
                    message: MidiMessage::NoteOn { key, .. },
                    ..
                } => keys.push(u8::from(key)),
                TrackEventKind::Midi {
                    message: MidiMessage::NoteOff { .. },
                    ..
                } => note_offs += 1,
                _ => {}
            }
        }
    }
    keys.sort_unstable();
    assert_eq!(keys, vec![60, 64, 67], "written pitches must round-trip");
    assert_eq!(note_offs, 3);
}

#[test]
fn disconnected_audio_routes_keep_midi_notes_with_and_without_controllers() {
    let dir = temp_dir("midi-disconnected");
    let ocp = dir.join("song.ocp");
    for (name, controller) in [("notes.mid", ""), ("controller.mid", "    @0 cc1 64\n")] {
        let output = dir.join(name);
        std::fs::write(
            &ocp,
            format!(
                r#"@preset p | source: soundfont, program: 80
@clip riff
  - x | preset: p, routes: []
{controller}    @0 C4 q
@track row
  clip: riff [0 - 1]"#
            ),
        )
        .unwrap();
        let result = run(&["midi", "export", path(&ocp), "--out", path(&output)]);
        assert!(result.status.success(), "{}", stderr(&result));
        let bytes = std::fs::read(output).unwrap();
        let smf = Smf::parse(&bytes).unwrap();
        assert!(smf.tracks.iter().flatten().any(|e| matches!(e.kind,
            TrackEventKind::Midi { message: MidiMessage::NoteOn { key, vel }, .. }
            if key.as_int() == 60 && vel.as_int() > 0
        )));
    }
}

#[test]
fn export_midi_requires_an_output_path() {
    let dir = temp_dir("midi-no-output");
    let ocp = dir.join("song.ocp");
    std::fs::write(&ocp, PROJECT).unwrap();

    let output = run(&["export", path(&ocp), "--format", "midi"]);
    assert!(!output.status.success());
    assert!(
        stderr(&output).contains("--output"),
        "missing output must be explained: {}",
        stderr(&output)
    );
}

#[test]
fn export_musicxml_fails_at_argument_parsing() {
    let dir = temp_dir("musicxml");
    let ocp = dir.join("song.ocp");
    std::fs::write(&ocp, PROJECT).unwrap();

    let output = run(&[
        "export",
        path(&ocp),
        "--format",
        "musicxml",
        "-o",
        path(&dir.join("song.xml")),
    ]);
    assert!(!output.status.success());
    let message = stderr(&output);
    assert!(
        message.contains("invalid value 'musicxml'"),
        "clap must reject the removed format: {message}"
    );
    assert!(
        !message.contains("not implemented"),
        "no runtime bail for an advertised format: {message}"
    );
}

#[test]
fn export_help_lists_only_implemented_formats() {
    let output = run(&["export", "--help"]);
    assert!(output.status.success());
    let help = String::from_utf8_lossy(&output.stdout);
    assert!(help.contains("json"), "{help}");
    assert!(help.contains("midi"), "{help}");
    assert!(!help.contains("musicxml"), "{help}");
}

#[test]
fn serve_is_not_advertised_as_a_command() {
    let output = run(&["serve"]);
    assert!(!output.status.success());
    let message = stderr(&output);
    assert!(
        message.contains("unrecognized subcommand") && message.contains("serve"),
        "removed server must fail as an unknown command: {message}"
    );

    let help = run(&["--help"]);
    assert!(help.status.success());
    let help = String::from_utf8_lossy(&help.stdout);
    assert!(!help.contains("Serve"), "{help}");
}

#[test]
fn clip_controls_export_steps_at_entry_on_their_own_channels() {
    let dir = temp_dir("gesture-events");
    let ocp = dir.join("project.ocp");
    let output = dir.join("controls.mid");
    std::fs::write(
        &ocp,
        r#"@preset p | source: builtin, plugin: "builtin.open_synth"
@clip line
  - part | preset: p, ch: 3
    @0 cc1 19
    @0 cc74 78 ch=16
    @1 pressure 31
    @1 A3 h
    @2 cc1 105
@track keys
  clip: line [0 - 2], offset: 1q, x2
"#,
    )
    .unwrap();
    let result = run(&["midi", "export", path(&ocp), "--out", path(&output)]);
    assert!(result.status.success(), "{}", stderr(&result));
    let bytes = std::fs::read(&output).unwrap();
    let smf = Smf::parse(&bytes).unwrap();
    let midly::Timing::Metrical(ppq) = smf.header.timing else {
        panic!("expected musical clock")
    };
    let q = u32::from(ppq.as_int());
    let mut writes = Vec::new();
    for track in smf.tracks {
        let mut tick = 0;
        for e in track {
            tick += e.delta.as_int();
            if let TrackEventKind::Midi { channel, message } = e.kind {
                let ch = channel.as_int() + 1;
                match message {
                    MidiMessage::Controller { controller, value }
                        if matches!(controller.as_int(), 1 | 74) =>
                    {
                        writes.push((tick, ch, controller.as_int(), value.as_int()))
                    }
                    MidiMessage::ChannelAftertouch { vel } => {
                        writes.push((tick, ch, 0, vel.as_int()))
                    }
                    _ => {}
                }
            }
        }
    }
    writes.sort_unstable();
    assert_eq!(
        writes,
        [
            (0, 3, 0, 31),
            (0, 3, 1, 19),
            (0, 16, 74, 78),
            (q, 3, 1, 105),
            (2 * q, 3, 0, 31),
            (2 * q, 3, 1, 19),
            (3 * q, 3, 1, 105)
        ]
    );
}
