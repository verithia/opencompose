//! Vocal tune and harmony: point lines in source time, scalar header
//! properties, the `vol:` alias, and removed `notes:` / `at=` spellings.

use oc_dsl::ast::{Project, VocalSnapPolicy, VocalTarget, VocalVibratoMode};
use oc_dsl::error::ParseError;
use oc_dsl::{parse, serialize};

const CANONICAL: &str = r#"@project "Vocal"
  tempo: 120
  time_signature: 4/4

@audio_clip vox [1:1 - 5:1] | track: tape, file: "media/vox.wav"

@vocal_tune lead | clip: vox, scale: D minor, snap: scale, amount: 70%, retune: 40ms
  @0.480s A3 amount=100%
  @2.013s +2st

@vocal_harmony upper | clip: vox, interval: 2, vol: -7dB, pan: -0.35

@track tape | instrument: audio/clip
"#;

fn semantic_round_trip(source: &str) -> (Project, String) {
    let project = parse(source).expect("fixture parses");
    let first = serialize(&project);
    let reopened = parse(&first)
        .unwrap_or_else(|error| panic!("serialized fixture re-parses: {error}\n{first}"));
    assert_eq!(
        reopened, project,
        "semantic AST differs after round trip:\n{first}"
    );
    let second = serialize(&reopened);
    assert_eq!(second, first, "formatting is byte-stable");
    (project, first)
}

fn syntax_error(source: &str) -> (usize, usize, String) {
    match parse(source).expect_err("source must be refused") {
        ParseError::Syntax { line, col, message } => (line, col, message),
        other => panic!("expected a located syntax error, got {other}"),
    }
}

#[test]
fn vocal_tune_and_harmony_round_trip_in_canonical_form() {
    let (project, text) = semantic_round_trip(CANONICAL);
    let tune = &project.properties.vocal_tunes[0];
    assert_eq!(tune.name, "lead");
    assert_eq!(tune.clip.as_deref(), Some("vox"));
    assert!(tune.scale.is_some());
    assert_eq!(tune.snap, VocalSnapPolicy::Scale);
    assert_eq!(tune.amount, 70.0);
    assert!((tune.retune_seconds - 0.04).abs() < 1e-12);
    assert_eq!(tune.notes.len(), 2);
    assert!((tune.notes[0].at - 0.480).abs() < 1e-12);
    assert_eq!(tune.notes[0].target, Some(VocalTarget::Pitch(57)));
    assert_eq!(tune.notes[0].amount, Some(100.0));
    assert!((tune.notes[1].at - 2.013).abs() < 1e-12);
    assert_eq!(tune.notes[1].target, Some(VocalTarget::Semitones(2.0)));

    let harmony = &project.properties.vocal_harmonies[0];
    assert_eq!(harmony.name, "upper");
    assert_eq!(harmony.clip.as_deref(), Some("vox"));
    assert_eq!(harmony.interval, 2);
    assert_eq!(harmony.level_db, -7.0);
    assert_eq!(harmony.pan, -0.35);

    assert!(
        text.lines().any(|line| line
            == "@vocal_tune lead | clip: vox, scale: D minor, snap: scale, amount: 70%, retune: 40ms"),
        "{text}"
    );
    assert!(
        text.lines()
            .any(|line| line.trim() == "@0.480s A3 amount=100%"),
        "{text}"
    );
    assert!(
        text.lines().any(|line| line.trim() == "@2.013s +2st"),
        "{text}"
    );
    assert!(
        text.lines()
            .any(|line| line
                == "@vocal_harmony upper | clip: vox, interval: 2, vol: -7dB, pan: -0.35"),
        "{text}"
    );
}

#[test]
fn tune_properties_accept_indented_lines_and_point_lines_stop_cleanly() {
    let source = "@project\n@vocal_tune lead | clip: vox\n  @0.480s A3 amount=100%\n  scale: D minor\n  snap: scale\n  @2.013s +2st\n  amount: 70%\n";
    let (project, text) = semantic_round_trip(source);
    let tune = &project.properties.vocal_tunes[0];
    assert_eq!(tune.name, "lead");
    assert_eq!(tune.snap, VocalSnapPolicy::Scale);
    assert_eq!(tune.amount, 70.0);
    assert_eq!(tune.notes.len(), 2);
    assert_eq!(tune.notes[0].target, Some(VocalTarget::Pitch(57)));
    assert_eq!(tune.notes[0].amount, Some(100.0));
    assert_eq!(tune.notes[1].target, Some(VocalTarget::Semitones(2.0)));
    assert!(
        text.lines()
            .any(|line| line
                == "@vocal_tune lead | clip: vox, scale: D minor, snap: scale, amount: 70%"),
        "{text}"
    );
    assert!(!text.contains("notes:"), "{text}");
    assert!(!text.contains("at="), "{text}");
    assert!(!text.contains("tgt="), "{text}");
}

#[test]
fn tune_note_attributes_parse_and_round_trip() {
    let source = "@project\n@vocal_tune lead | clip: vox\n  @0.480s A3 amount=100% retune=10ms formant=+10ct start=10ms length=1.5 vibrato=flatten bypass=true\n";
    let (project, text) = semantic_round_trip(source);
    let note = &project.properties.vocal_tunes[0].notes[0];
    assert_eq!(note.target, Some(VocalTarget::Pitch(57)));
    assert_eq!(note.amount, Some(100.0));
    assert!((note.retune_seconds.expect("retune") - 0.01).abs() < 1e-12);
    assert!((note.formant_cents.expect("formant") - 10.0).abs() < 1e-12);
    assert!((note.start_seconds.expect("start") - 0.01).abs() < 1e-12);
    assert_eq!(note.length, Some(1.5));
    assert_eq!(note.vibrato, Some(VocalVibratoMode::Flatten));
    assert!(note.bypass);
    assert!(!text.contains("notes:"), "{text}");
    assert!(!text.contains("at="), "{text}");
}

#[test]
fn tune_point_positions_are_source_time_only() {
    let (line, col, message) =
        syntax_error("@project\n@vocal_tune lead | clip: vox\n  @1q A3 amount=100%\n");
    assert_eq!(line, 3);
    assert!(col > 1);
    assert!(message.contains("seconds"), "{message}");
}

#[test]
fn removed_tune_notes_and_attribute_spellings_are_refused() {
    let (line, col, message) =
        syntax_error("@project\n@vocal_tune lead | clip: vox\n  notes:\n    - at=0.48s tgt=A3\n");
    assert!((3..=4).contains(&line), "{line}:{col} {message}");
    assert!(col > 1, "{line}:{col} {message}");

    let (line, col, message) =
        syntax_error("@project\n@vocal_tune lead | clip: vox\n  @0.480s at=0.48s tgt=A3\n");
    assert_eq!(line, 3);
    assert!(col > 1, "{line}:{col} {message}");
}

#[test]
fn harmony_level_alias_and_indented_properties_round_trip_to_vol() {
    let alias_header =
        "@project\n@vocal_harmony upper | clip: vox, interval: 2, level: -7dB, pan: -0.35\n";
    let canonical_header =
        "@project\n@vocal_harmony upper | clip: vox, interval: 2, vol: -7dB, pan: -0.35\n";
    let indented =
        "@project\n@vocal_harmony upper | clip: vox\n  interval: 2\n  level: -7dB\n  pan: -0.35\n";
    let (from_alias, alias_text) = semantic_round_trip(alias_header);
    let (from_canonical, canonical_text) = semantic_round_trip(canonical_header);
    let (from_indented, indented_text) = semantic_round_trip(indented);
    assert_eq!(from_canonical, from_alias);
    assert_eq!(from_indented, from_alias);
    assert_eq!(canonical_text, alias_text);
    assert_eq!(indented_text, alias_text);
    assert!(!alias_text.contains("level:"), "{alias_text}");
    assert!(
        alias_text
            .lines()
            .any(|line| line
                == "@vocal_harmony upper | clip: vox, interval: 2, vol: -7dB, pan: -0.35"),
        "{alias_text}"
    );
}

#[test]
fn tune_point_lines_refuse_a_space_after_the_at_sign() {
    let (line, col, _) = syntax_error("@project\n@vocal_tune lead | clip: vox\n  @ 0.480s A3\n");
    assert_eq!(line, 3);
    assert!(col > 1);
}
