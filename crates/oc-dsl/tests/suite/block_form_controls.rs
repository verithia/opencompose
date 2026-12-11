//! Control sources and links: header property lists, header/indented
//! equivalence and the removed `target:` / space-only link-row spelling.

use oc_dsl::ast::{ControlCurve, ControlLfoShape, ControlLinkSource, LinkFormula, Project};
use oc_dsl::error::ParseError;
use oc_dsl::{parse, serialize};

const CANONICAL: &str = r#"@project "Controls"
  tempo: 120
  time_signature: 4/4

@control_source kick_env | from: track(drums), attack: 5ms, release: 120ms

@control_link duck_bass | from: cc(74)
  -> track: Lead, param: filter.cutoff, formula: midi_unit, mapping(linear, scale=2), smoothing: 8ms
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
fn control_sources_and_links_round_trip_in_canonical_form() {
    let (project, text) = semantic_round_trip(CANONICAL);
    let source = &project.properties.control_sources[0];
    assert_eq!(source.name, "kick_env");
    assert_eq!(source.source_track, "drums");
    assert!((source.attack - 0.005).abs() < 1e-12);
    assert!((source.release - 0.120).abs() < 1e-12);

    let link = &project.properties.control_links[0];
    assert_eq!(link.name, "duck_bass");
    assert_eq!(
        link.source,
        ControlLinkSource::MidiCc {
            channel: 1,
            controller: 74
        }
    );
    assert_eq!(link.targets.len(), 1);
    let target = &link.targets[0];
    assert_eq!(target.track, "Lead");
    assert_eq!(target.param, "filter.cutoff");
    assert_eq!(target.formula, LinkFormula::MidiUnit);
    assert_eq!(target.value_mapping.expect("mapping").scale, 2.0);
    assert_eq!(target.smoothing_ms, 8);

    assert!(
        text.lines().any(|line| line.starts_with(
            "@control_source kick_env | from: track(drums), attack: 5ms, release: 120ms"
        )),
        "{text}"
    );
    assert!(
        text.lines()
            .any(|line| line == "@control_link duck_bass | from: cc(74)"),
        "{text}"
    );
    assert!(
        text.lines().any(|line| line.trim()
            == "-> track: Lead, param: filter.cutoff, formula: midi_unit, mapping(linear, scale=2), smoothing: 8ms"),
        "{text}"
    );
}

#[test]
fn control_source_and_link_properties_accept_indented_forms() {
    let source_header =
        "@project\n@control_source kick_env | from: track(drums), attack: 5ms, release: 120ms\n";
    let source_indented = "@project\n@control_source kick_env\n  from: track(drums)\n  attack: 5ms\n  release: 120ms\n";
    let (from_header, header_text) = semantic_round_trip(source_header);
    let (from_indented, indented_text) = semantic_round_trip(source_indented);
    assert_eq!(from_indented, from_header);
    assert_eq!(indented_text, header_text);
    assert!(
        header_text.lines().any(|line| line.starts_with(
            "@control_source kick_env | from: track(drums), attack: 5ms, release: 120ms"
        )),
        "{header_text}"
    );

    let link_header = "@project\n@control_link duck_bass | from: cc(74)\n  -> track: Lead, param: filter.cutoff, formula: linear\n";
    let link_indented = "@project\n@control_link duck_bass\n  from: cc(74)\n  -> track: Lead, param: filter.cutoff, formula: linear\n";
    let (from_link_header, link_header_text) = semantic_round_trip(link_header);
    let (from_link_indented, link_indented_text) = semantic_round_trip(link_indented);
    assert_eq!(from_link_indented, from_link_header);
    assert_eq!(link_indented_text, link_header_text);
    assert!(
        link_header_text
            .lines()
            .any(|line| line == "@control_link duck_bass | from: cc(74)"),
        "{link_header_text}"
    );
}

#[test]
fn control_source_full_property_list_round_trips() {
    let source = "@project\n@control_source env | from: track(drums), attack: 5ms, release: 120ms, lfo: sine@2Hz, lfo_depth: 0.5, formula: x*0.5, scale: 2, offset: 0.1, curve: sqrt\n";
    let (project, text) = semantic_round_trip(source);
    let source = &project.properties.control_sources[0];
    let lfo = source.lfo.expect("lfo present");
    assert_eq!(lfo.shape, ControlLfoShape::Sine);
    assert_eq!(lfo.rate_hz, 2.0);
    assert_eq!(source.lfo_depth, 0.5);
    assert_eq!(source.formula.as_deref(), Some("x*0.5"));
    assert_eq!(source.scale, 2.0);
    assert_eq!(source.offset, 0.1);
    assert_eq!(source.curve, ControlCurve::Sqrt);
    assert!(
        text.lines().any(|line| line
            .starts_with("@control_source env | from: track(drums), attack: 5ms, release: 120ms, lfo: sine@2Hz, lfo_depth: 0.5, formula: x*0.5, scale: 2, offset: 0.1, curve: sqrt")),
        "{text}"
    );
}

#[test]
fn legacy_target_row_and_space_only_link_properties_are_refused() {
    for (row, expected_col) in [
        (
            "-> target: track: Lead, param: filter.cutoff, formula: linear",
            14,
        ),
        ("-> track: Lead param: filter.cutoff formula: linear", 18),
    ] {
        let source = format!("@project\n@control_link legacy\n  from: cc(74)\n  {row}\n");
        let (line, col, message) = syntax_error(&source);
        assert_eq!((line, col), (4, expected_col), "{row}: {message}");
    }
}

#[test]
fn control_link_rows_require_track_param_and_formula_once() {
    for (row, expected_col) in [
        ("-> formula: linear", 3),
        ("-> track: Lead, formula: linear", 3),
        ("-> track: Lead, param: cutoff", 3),
        (
            "-> track: Lead, param: cutoff, formula: linear, track: Lead2",
            51,
        ),
        (
            "-> track: Lead, param: cutoff, formula: linear, formula: inverted",
            51,
        ),
    ] {
        let source = format!("@project\n@control_link l\n  from: cc(74)\n  {row}\n");
        let (line, col, message) = syntax_error(&source);
        assert_eq!(
            (line, col),
            (4, expected_col),
            "{row} -> {line}:{col} {message}"
        );
        assert!(
            message.contains("needs `track:`, `param:` and `formula:`")
                || message.contains("duplicate property"),
            "{message}"
        );
    }
}

#[test]
fn duplicate_control_properties_are_refused() {
    for (source, expected_line, expected_col, key) in [
        (
            "@project\n@control_link l\n  from: cc(74)\n  from: cc(1)\n",
            4,
            3,
            "from",
        ),
        (
            "@project\n@control_source s | from: track(t), from: track(u), attack: 5ms, release: 10ms\n",
            2,
            37,
            "from",
        ),
    ] {
        let (line, col, message) = syntax_error(source);
        assert_eq!(
            (line, col),
            (expected_line, expected_col),
            "{source} -> {line}:{col}"
        );
        assert!(
            message.contains(&format!("duplicate property `{key}`")),
            "{message}"
        );
    }
}
