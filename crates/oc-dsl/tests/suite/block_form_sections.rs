//! Sections and markers: header properties, the `@marker name @position`
//! spelling, removed `at`, and position refusals.

use oc_dsl::ast::Project;
use oc_dsl::error::ParseError;
use oc_dsl::{parse, serialize};

const CANONICAL: &str = r#"@project "Sections"
  tempo: 120
  time_signature: 4/4

@section intro [1:1 - 9:1] | label: "Piano and pad", flags: pizzicato

@marker drop @17:1

@marker verse_2 @29:1+8th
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

#[test]
fn sections_and_markers_round_trip_canonically() {
    let project = canonical_round_trip(CANONICAL);
    assert_eq!(project.sections.len(), 1);
    let section = &project.sections[0];
    assert_eq!(section.name, "intro");
    assert_eq!(section.label.as_deref(), Some("Piano and pad"));
    assert_eq!(
        section.flags.as_ref().map(|flag| flag.as_token()),
        Some("pizzicato")
    );
    assert_eq!(section.time_range.start.bar, 1);
    assert_eq!(section.time_range.end.bar, 9);

    assert_eq!(project.markers.len(), 2);
    assert_eq!(project.markers[0].name, "drop");
    assert_eq!(project.markers[0].position.bar, 17);
    assert_eq!(project.markers[0].position.beat, 1);
    assert_eq!(project.markers[1].name, "verse_2");
    assert_eq!(project.markers[1].position.bar, 29);
}

#[test]
fn section_header_properties_and_indented_properties_are_equivalent() {
    let header_form = r#"@project "S"
@section intro [1:1 - 9:1] | label: "Piano and pad", flags: pizzicato
"#;
    let indented_form = r#"@project "S"
@section intro [1:1 - 9:1]
  flags: pizzicato
  label: "Piano and pad"
"#;
    let (from_header, header_text) = semantic_round_trip(header_form);
    let (from_indented, indented_text) = semantic_round_trip(indented_form);
    assert_eq!(from_indented, from_header);
    assert_eq!(indented_text, header_text);
    assert!(
        header_text.lines().any(|line| line
            == r#"@section intro [1:1 - 9:1] | label: "Piano and pad", flags: pizzicato"#),
        "{header_text}"
    );
}

#[test]
fn section_repeat_stays_supported_as_a_header_property() {
    let source = "@project \"R\"\n@section break [9:1 - 17:1] | repeat: 2, label: \"Loop\"\n";
    let (project, text) = semantic_round_trip(source);
    assert_eq!(project.sections[0].repeat, Some(2));
    assert_eq!(project.sections[0].label.as_deref(), Some("Loop"));
    assert!(text.contains("repeat: 2"), "{text}");
    assert!(text.contains("label: \"Loop\""), "{text}");
}

#[test]
fn marker_names_keep_quotes_when_needed_and_new_position_form_parses() {
    let source = "@project \"M\"\n@marker \"Drop\" @17:1\n@marker \"Verse 2\" @9:1+8th\n";
    let (project, text) = semantic_round_trip(source);
    assert_eq!(project.markers[0].name, "Drop");
    assert_eq!(project.markers[0].position.bar, 17);
    assert_eq!(project.markers[1].name, "Verse 2");
    assert!(text.contains("@17:1"), "{text}");
    assert!(text.contains("9:1+8th"), "{text}");
}

#[test]
fn removed_marker_at_spelling_is_refused() {
    let (line, col, message) = syntax_error("@project\n  tempo: 120\n@marker drop at 17:1\n");
    assert_eq!((line, col), (3, 14), "{message}");
}

#[test]
fn invalid_marker_positions_are_located_errors() {
    let (line, col, message) = syntax_error("@project\n  tempo: 120\n@marker bad @0:1\n");
    assert_eq!((line, col), (3, 14));
    assert!(message.contains("bar 0"), "{message}");
    assert!(message.contains("4/4"), "{message}");

    let (line, col, message) = syntax_error("@project\n  tempo: 120\n@marker bad @1:5\n");
    assert_eq!((line, col), (3, 16));
    assert!(message.contains("beat 5"), "{message}");
    assert!(message.contains("4/4"), "{message}");
}

#[test]
fn marker_positions_touch_the_at_sign() {
    let (line, col, _) = syntax_error("@project\n@marker drop @ 17:1\n");
    assert_eq!((line, col), (2, 14));
}

#[test]
fn duplicate_section_properties_are_refused() {
    for (source, expected_line, expected_col, message_part) in [
        (
            "@project\n@section s [1:1 - 9:1] | label: \"A\", label: \"B\"\n",
            2,
            38,
            "duplicate property `label`",
        ),
        (
            "@project\n@section s [1:1 - 9:1]\n  flags: pizzicato\n  flags: arco\n",
            4,
            3,
            "one `flags:` line",
        ),
    ] {
        let (line, col, message) = syntax_error(source);
        assert_eq!(
            (line, col),
            (expected_line, expected_col),
            "{source} -> {line}:{col}"
        );
        assert!(message.contains(message_part), "{message}");
    }
}
