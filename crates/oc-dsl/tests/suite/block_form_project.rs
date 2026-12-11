//! Project header and position-line maps: canonical form, header/indented
//! equivalence, removed map properties, explicit defaults, source edits and
//! source-map spans.

use oc_dsl::ast::{Project, SwingSubdivision};
use oc_dsl::error::ParseError;
use oc_dsl::parser::rewrite_picture_clock;
use oc_dsl::source_map::{
    ParsedDocument, ProjectField, SourceLimits, SourceOwner, SourcePart, SourceSubject,
    Utf16Position,
};
use oc_dsl::timecode::{PictureClock, PictureRate};
use oc_dsl::{parse, parse_document, serialize};

const CANONICAL: &str = r#"@project "Night Ferry" | swing: 54%, swing_subdivision: 16th
  tempo: 96
    @17:1 100
    @25:1 92
  time_signature: 4/4
    @29:1 7/8
  key: D minor
    @17:1 F major
  export: {container: wav, wav: {depth: i24, dither: true}, sample_rate: 48000}
"#;

fn canonical_round_trip(source: &str) -> Project {
    let project = parse(source).expect("canonical fixture parses");
    let first = serialize(&project);
    let reopened = parse(&first)
        .unwrap_or_else(|error| panic!("serialized fixture re-parses: {error}\n{first}"));
    assert_eq!(
        reopened, project,
        "semantic AST differs after round trip:\n{first}"
    );
    let second = serialize(&reopened);
    assert_eq!(second, first, "formatting is byte-stable");
    assert_eq!(first.as_str(), source, "canonical fixture text changed");
    project
}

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

fn subject(owner: SourceOwner, part: SourcePart) -> SourceSubject {
    SourceSubject { owner, part }
}

fn span_text(document: &ParsedDocument, owner: SourceOwner, part: SourcePart) -> &str {
    document
        .span(subject(owner, part))
        .expect("span is recorded")
        .text(document.source())
        .expect("span lies on source boundaries")
}

#[test]
fn project_header_and_map_point_lines_round_trip_canonically() {
    let project = canonical_round_trip(CANONICAL);
    let properties = &project.properties;
    assert_eq!(properties.tempo, 96.0);
    assert_eq!(properties.swing, Some(54.0));
    assert_eq!(properties.swing_subdivision, SwingSubdivision::Sixteenth);
    assert_eq!(properties.time_signature.numerator, 4);
    assert_eq!(properties.time_signature.denominator, 4);
    assert!(properties.key.is_some());
    assert_eq!(properties.tempo_map.len(), 2);
    assert_eq!(properties.tempo_map[0].bpm, 100.0);
    assert_eq!(properties.tempo_map[0].offset_quarters, 0.0);
    assert_eq!(properties.tempo_map[0].position.bar, 17);
    assert_eq!(properties.tempo_map[0].position.beat, 1);
    assert_eq!(properties.tempo_map[1].bpm, 92.0);
    assert_eq!(properties.tempo_map[1].position.bar, 25);
    assert_eq!(properties.time_sig_map.len(), 1);
    assert_eq!(properties.time_sig_map[0].numerator, 7);
    assert_eq!(properties.time_sig_map[0].denominator, 8);
    assert_eq!(properties.time_sig_map[0].position.bar, 29);
    assert_eq!(properties.key_map.len(), 1);
    assert_eq!(properties.key_map[0].position.bar, 17);
    assert_eq!(
        properties
            .export
            .as_ref()
            .and_then(|export| export.sample_rate),
        Some(48000)
    );
}

#[test]
fn header_properties_and_indented_properties_are_equivalent() {
    let header_form = r#"@project "Equiv" | swing: 25%, solo_mode: upstream, live_resample: 2, automation_normalization: 2
  tempo: 110
  time_signature: 3/4
  key: C major
"#;
    let indented_form = r#"@project "Equiv"
  tempo: 110
  time_signature: 3/4
  key: C major
  swing: 25%
  solo_mode: upstream
  live_resample: 2
  automation_normalization: 2
"#;
    let (from_header, header_text) = semantic_round_trip(header_form);
    let (from_indented, indented_text) = semantic_round_trip(indented_form);
    assert_eq!(from_indented, from_header);
    assert_eq!(indented_text, header_text);
    assert!(
        header_text.lines().any(|line| line
            == r#"@project "Equiv" | swing: 25%, solo_mode: upstream, live_resample: 2, automation_normalization: 2"#),
        "{header_text}"
    );
    assert!(
        header_text.lines().any(|line| line == "  tempo: 110"),
        "{header_text}"
    );
    assert!(
        header_text
            .lines()
            .any(|line| line == "  time_signature: 3/4"),
        "{header_text}"
    );
    assert!(
        header_text.lines().any(|line| line == "  key: C major"),
        "{header_text}"
    );
}

#[test]
fn removed_map_properties_are_refused() {
    for source in [
        "@project\n  tempo_map:\n    17:1 = 100\n",
        "@project\n  time_sig_map:\n    17:1 = 7/8\n",
        "@project\n  key_map:\n    17:1 = F major\n",
    ] {
        let (line, col, message) = syntax_error(source);
        assert_eq!((line, col), (2, 3), "{source}: {message}");
    }
}

#[test]
fn map_points_require_a_start_value_and_valid_project_anchors() {
    let (line, col, _) = syntax_error("@project\n    @5:1 100\n");
    assert_eq!((line, col), (2, 5));

    let (line, col, message) = syntax_error("@project\n  tempo: 96\n    @1:5 100\n");
    assert_eq!((line, col), (3, 8));
    assert!(message.contains("4/4"), "{message}");
    assert!(message.contains("beat 5"), "{message}");
}

#[test]
fn tempo_values_are_bare_numbers_and_reject_bpm_with_a_hint() {
    let (line, col, message) = syntax_error("@project\n  tempo: 96 bpm\n");
    assert_eq!((line, col), (2, 10));
    assert!(message.contains("bare"), "{message}");
    assert!(message.contains("96"), "{message}");

    let (line, col, message) = syntax_error("@project\n  tempo: 96\n    @17:1 100 bpm\n");
    assert_eq!((line, col), (3, 5));
    assert!(message.contains("bare"), "{message}");
    assert!(message.contains("100"), "{message}");
}

#[test]
fn omitted_swing_differs_from_explicit_zero_swing() {
    let (omitted, omitted_text) = semantic_round_trip("@project \"S\"\n");
    let (explicit, explicit_text) = semantic_round_trip("@project \"S\" | swing: 0%\n");
    assert_eq!(omitted.properties.swing, None);
    assert_eq!(explicit.properties.swing, Some(0.0));
    assert_ne!(omitted, explicit);
    assert!(!omitted_text.contains("swing"), "{omitted_text}");
    assert!(explicit_text.contains("| swing: 0%"), "{explicit_text}");
}

#[test]
fn picture_clock_rewrite_preserves_comments_and_new_header_text() {
    let source = r#"// header comment
@project "Night 😀" | swing: 54%, swing_subdivision: 16th // keep header comment
  tempo: 96
    @17:1 100
  time_signature: 4/4
// tempo comment
@track lead | instrument: synth/lead // track comment
"#;
    let original = parse(source).expect("source with comments parses");
    let clock = PictureClock {
        rate: PictureRate::Ntsc30,
        origin: "01:00:00;00".into(),
    };
    let inserted = rewrite_picture_clock(source, Some(&clock)).expect("clock insertion succeeds");
    for comment in [
        "// header comment",
        "// keep header comment",
        "// tempo comment",
        "// track comment",
    ] {
        assert!(
            inserted.contains(comment),
            "comment lost: {comment}\n{inserted}"
        );
    }
    assert!(
        inserted.contains(r#"@project "Night 😀" | swing: 54%, swing_subdivision: 16th"#),
        "{inserted}"
    );
    assert!(
        inserted.contains("@track lead | instrument: synth/lead // track comment"),
        "{inserted}"
    );
    let parsed = parse(&inserted).expect("rewritten source parses");
    assert_eq!(parsed.properties.picture_clock.as_ref(), Some(&clock));
    assert_eq!(parsed.properties.tempo, 96.0);
    assert_eq!(parsed.properties.swing, Some(54.0));
    assert_eq!(parsed.properties.tempo_map.len(), 1);

    let updated = PictureClock {
        rate: PictureRate::Fps25,
        origin: "02:00:00:00".into(),
    };
    let replaced =
        rewrite_picture_clock(&inserted, Some(&updated)).expect("clock replacement succeeds");
    for comment in [
        "// header comment",
        "// keep header comment",
        "// tempo comment",
        "// track comment",
    ] {
        assert!(
            replaced.contains(comment),
            "comment lost on replace: {comment}\n{replaced}"
        );
    }
    assert_eq!(
        parse(&replaced)
            .expect("replaced source parses")
            .properties
            .picture_clock
            .as_ref(),
        Some(&updated)
    );

    let cleared = rewrite_picture_clock(&replaced, None).expect("clock removal succeeds");
    for comment in [
        "// header comment",
        "// keep header comment",
        "// tempo comment",
        "// track comment",
    ] {
        assert!(
            cleared.contains(comment),
            "comment lost on clear: {comment}\n{cleared}"
        );
    }
    assert_eq!(parse(&cleared).expect("cleared source parses"), original);
}

#[test]
fn project_header_and_point_line_source_spans_stay_accurate() {
    let source = "@project \"Ferry 😀\" | swing: 54%\n  tempo: 96\n    @17:1 100\n    @25:1 92\n  time_signature: 4/4\n    @29:1 7/8\n  key: D minor\n    @17:1 F major\n";
    let document = parse_document(source, SourceLimits::default()).expect("document parses");
    assert_eq!(
        document.project(),
        &parse(source).expect("plain parse agrees")
    );

    assert_eq!(
        span_text(
            &document,
            SourceOwner::Project,
            SourcePart::ProjectField(ProjectField::Tempo)
        ),
        "tempo: 96"
    );
    assert_eq!(
        span_text(
            &document,
            SourceOwner::Project,
            SourcePart::ProjectField(ProjectField::TimeSignature)
        ),
        "time_signature: 4/4"
    );
    assert_eq!(
        span_text(
            &document,
            SourceOwner::Project,
            SourcePart::ProjectField(ProjectField::Key)
        ),
        "key: D minor"
    );
    assert_eq!(
        span_text(
            &document,
            SourceOwner::Project,
            SourcePart::ProjectField(ProjectField::Swing)
        ),
        "swing: 54%"
    );

    let tempo_map = document
        .span(subject(
            SourceOwner::Project,
            SourcePart::ProjectField(ProjectField::TempoMap),
        ))
        .expect("tempo map span exists");
    let tempo_map_text = tempo_map.text(source).expect("valid tempo map span");
    assert!(tempo_map_text.contains("@17:1 100"), "{tempo_map_text}");
    assert!(tempo_map_text.contains("@25:1 92"), "{tempo_map_text}");
    let time_sig_map = span_text(
        &document,
        SourceOwner::Project,
        SourcePart::ProjectField(ProjectField::TimeSignatureMap),
    );
    assert!(time_sig_map.contains("@29:1 7/8"), "{time_sig_map}");
    let key_map = span_text(
        &document,
        SourceOwner::Project,
        SourcePart::ProjectField(ProjectField::KeyMap),
    );
    assert!(key_map.contains("@17:1 F major"), "{key_map}");

    let name = document
        .span(subject(SourceOwner::Project, SourcePart::Name))
        .expect("project name span exists");
    assert_eq!(name.text(source), Some("\"Ferry 😀\""));
    let name_start = source.find("\"Ferry 😀\"").expect("name literal in source");
    let name_range = document.utf16_range(name).expect("name range");
    assert_eq!(
        name_range.start,
        Utf16Position {
            line: 0,
            character: source[..name_start].encode_utf16().count() as u32
        }
    );
    assert_eq!(
        name_range.end.character,
        name_range.start.character + "\"Ferry 😀\"".encode_utf16().count() as u32
    );
}

#[test]
fn map_lines_do_not_swallow_top_level_blocks_named_like_keys() {
    let preset = "@project\n  tempo: 120\n@preset Cmaj7_pad | source: builtin\n  plugin: \"builtin.open_synth\"\n";
    let project = parse(preset).expect("preset named like a key signature parses");
    assert_eq!(project.presets[0].name, "Cmaj7_pad");

    let bus = "@project\n  key: C major\n@bus Dminor_x\n  routes: [master]\n";
    let project = parse(bus).expect("bus named like a key signature parses");
    assert_eq!(project.buses[0].name, "Dminor_x");
}

#[test]
fn change_lines_must_directly_follow_their_start_value_or_siblings() {
    for source in [
        "@project\n  tempo: 120\n  swing: 50%\n    @17:1 100\n",
        "@project\n  time_signature: 4/4\n  export: {container: wav}\n    @29:1 7/8\n",
        "@project\n  key: D minor\n  swing: 50%\n    @17:1 F major\n",
    ] {
        let (line, col, message) = syntax_error(source);
        assert_eq!((line, col), (4, 5), "{source} -> {line}:{col} {message}");
        assert!(message.contains("directly follow"), "{message}");
    }
}

#[test]
fn duplicate_project_properties_are_refused_in_header_and_body() {
    for (source, expected_line, expected_col, message_part) in [
        (
            "@project | tempo: 120\n  tempo: 130\n",
            2,
            3,
            "duplicate property `tempo`",
        ),
        (
            "@project\n  swing: 40%\n  swing: 50%\n",
            3,
            3,
            "duplicate property `swing`",
        ),
        (
            "@project | swing: 40% tempo: 120\n",
            1,
            23,
            "project properties start on their own line",
        ),
    ] {
        let (line, col, message) = syntax_error(source);
        assert_eq!(
            (line, col),
            (expected_line, expected_col),
            "{source} -> {line}:{col} {message}"
        );
        assert!(message.contains(message_part), "{source}: {message}");
    }
}

#[test]
fn key_map_without_a_base_key_round_trips() {
    let source = "@project\n  tempo: 120\n  key:\n    @17:1 F major\n";
    let project = parse(source).expect("bare key point block parses");
    assert!(project.properties.key.is_none());
    assert_eq!(project.properties.key_map.len(), 1);
    let text = serialize(&project);
    assert!(
        text.lines().any(|line| line == "  key:")
            && text.lines().any(|line| line.trim() == "@17:1 F major"),
        "{text}"
    );
    let reopened = parse(&text).expect("serialized bare key map parses");
    assert_eq!(reopened, project);
    assert_eq!(serialize(&reopened), text);
}

#[test]
fn invalid_key_signature_has_its_own_located_error() {
    let (line, col, message) = syntax_error("@project\n  key: H major\n");
    assert_eq!((line, col), (2, 8), "{message}");
    assert!(message.contains("invalid key signature"), "{message}");
    assert!(message.contains("H major"), "{message}");
    assert!(!message.contains("bare"), "{message}");
}

#[test]
fn tempo_point_offset_quarters_is_not_dropped() {
    let source = "@project\n  tempo: 120\n    @1:1 100\n";
    let mut project = parse(source).expect("project parses");
    project.properties.tempo_map[0].offset_quarters = 0.125;
    let original_quarter = project.properties.tempo_map[0]
        .position
        .resolve_musical_exact(Some(&project.properties))
        .unwrap()
        .to_f64()
        + project.properties.tempo_map[0].offset_quarters;
    let text = serialize(&project);
    assert!(text.contains("@1:1+32nd 100"), "{text}");
    let reopened = parse(&text).expect("serialized tempo residual parses");
    let point = &reopened.properties.tempo_map[0];
    let reopened_quarter = point
        .position
        .resolve_musical_exact(Some(&reopened.properties))
        .unwrap()
        .to_f64()
        + point.offset_quarters;
    assert!((reopened_quarter - original_quarter).abs() < 1e-12);
    assert_eq!(serialize(&reopened), text);

    project.properties.tempo_map[0].offset_quarters = 3.0 / 128.0;
    let text = serialize(&project);
    assert!(text.contains("@1:1+3/128q 100"), "{text}");
}

#[test]
fn bare_key_without_key_change_lines_is_refused() {
    for source in [
        "@project\n  key:\n",
        "@project\n  key:\n  tempo: 120\n",
        "@project\n  key:\n@track tape | instrument: audio/clip\n",
    ] {
        let (line, col, _) = syntax_error(source);
        assert_eq!(line, 2, "{source}");
        assert_eq!(col, 3, "{source}");
    }
}

#[test]
fn project_point_lines_refuse_a_space_after_the_at_sign() {
    let (line, col, _) = syntax_error("@project\n  tempo: 120\n    @ 17:1 100\n");
    assert_eq!((line, col), (3, 5));
}
