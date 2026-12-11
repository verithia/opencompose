//! Presets and kits: header scalar properties, `create_from`/`state`,
//! parameter maps, effects sub-blocks and kit header properties.

use oc_dsl::ast::{ParamValue, Project};
use oc_dsl::{parse, serialize};

const CANONICAL: &str = r#"@project "Presets"
  tempo: 120
  time_signature: 4/4

@preset soft_pluck | source: vst3, plugin: "vst3.Example Synth"
  create_from: native("Factory/Plucks/Soft Pluck")
  state: "resources/presets/soft_pluck.ocstate"
  params: {filter.cutoff: 1400Hz}
  effects:
    - eq: low_shelf=-3dB

@preset file_pluck | source: vst3, plugin: "vst3.Example Synth"
  create_from: file("presets/Soft Pluck.vstpreset")

@kit studio_kit | max_voices: 32
  pad kick | note: 36, gain: -2dB
  layer kick | low: 1, high: 127, sample: "samples/kick.wav"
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

#[test]
fn presets_and_kits_round_trip_in_canonical_form() {
    let (project, text) = semantic_round_trip(CANONICAL);
    assert_eq!(project.presets.len(), 3);
    let soft = &project.presets[0];
    assert_eq!(soft.name, "soft_pluck");
    assert!(soft.create_from.is_some());
    assert_eq!(
        soft.state.as_deref(),
        Some("resources/presets/soft_pluck.ocstate")
    );
    assert_eq!(soft.params.len(), 1);
    assert_eq!(soft.effects.len(), 1);
    let file = &project.presets[1];
    assert_eq!(file.name, "file_pluck");
    assert!(file.create_from.is_some());
    assert!(file.state.is_none());
    let kit = &project.presets[2];
    assert_eq!(kit.plugin.as_deref(), Some(oc_dsl::DRUMKIT_PLUGIN_ID));
    assert!(
        kit.params
            .iter()
            .any(|(key, value)| key == "kit.max_voices" && *value == ParamValue::Number(32.0)),
        "kit max_voices param missing: {:?}",
        kit.params
    );

    for expected in [
        r#"@preset soft_pluck | source: vst3, plugin: "vst3.Example Synth""#,
        r#"  create_from: native("Factory/Plucks/Soft Pluck")"#,
        r#"  state: "resources/presets/soft_pluck.ocstate""#,
        "  params: {filter.cutoff: 1400Hz}",
        "  effects:",
        "    - eq: low_shelf=-3dB",
        r#"@preset file_pluck | source: vst3, plugin: "vst3.Example Synth""#,
        r#"  create_from: file("presets/Soft Pluck.vstpreset")"#,
        "@kit studio_kit | max_voices: 32",
    ] {
        assert!(
            text.lines().any(|line| line == expected),
            "missing canonical line {expected:?} in:\n{text}"
        );
    }
    assert!(
        text.lines()
            .any(|line| line.starts_with("  pad kick | ") && line.contains("gain: -2dB")),
        "{text}"
    );
    assert!(
        text.lines().any(|line| line
            .starts_with(r#"  layer kick | low: 1, high: 127, sample: "samples/kick.wav""#)),
        "{text}"
    );
}

#[test]
fn authored_create_from_selector_survives_state_changes() {
    let source = "@project\n@preset soft_pluck | source: vst3, plugin: \"vst3.Example Synth\"\n  create_from: native(\"Factory/Plucks/Soft Pluck\")\n";
    let mut project = parse(source).expect("preset parses");
    assert!(project.presets[0].create_from.is_some());
    assert!(project.presets[0].state.is_none());
    let before = serialize(&project);
    assert!(
        before.contains(r#"create_from: native("Factory/Plucks/Soft Pluck")"#),
        "{before}"
    );

    project.presets[0].state = Some("resources/presets/soft_pluck.ocstate".into());
    let with_state = serialize(&project);
    assert!(
        with_state.contains(r#"create_from: native("Factory/Plucks/Soft Pluck")"#),
        "create_from was rewritten when state was added:\n{with_state}"
    );
    assert!(
        with_state.contains(r#"state: "resources/presets/soft_pluck.ocstate""#),
        "{with_state}"
    );
    let reopened = parse(&with_state).expect("state project re-parses");
    assert_eq!(reopened, project);
    assert_eq!(serialize(&reopened), with_state);

    project.presets[0].state = Some("resources/presets/replaced.ocstate".into());
    let replaced = serialize(&project);
    assert!(
        replaced.contains(r#"create_from: native("Factory/Plucks/Soft Pluck")"#),
        "create_from was rewritten when state changed:\n{replaced}"
    );
    assert!(replaced.contains(r#"state: "resources/presets/replaced.ocstate""#));
    assert!(!replaced.contains("soft_pluck.ocstate"));
    assert_eq!(parse(&replaced).expect("replaced project parses"), project);

    let file_source = "@project\n@preset file_pluck | source: vst3, plugin: \"vst3.Example Synth\"\n  create_from: file(\"presets/Soft Pluck.vstpreset\")\n";
    let mut file_project = parse(file_source).expect("file preset parses");
    file_project.presets[0].state = Some("resources/presets/file_pluck.ocstate".into());
    let file_text = serialize(&file_project);
    assert!(
        file_text.contains(r#"create_from: file("presets/Soft Pluck.vstpreset")"#),
        "{file_text}"
    );
    assert!(
        file_text.contains(r#"state: "resources/presets/file_pluck.ocstate""#),
        "{file_text}"
    );
    assert_eq!(
        parse(&file_text).expect("file project re-parses"),
        file_project
    );
}

#[test]
fn preset_scalar_properties_accept_header_and_indented_forms_in_canonical_order() {
    let header_form = r#"@project
@preset pluck | source: soundfont, plugin: "sf.test", program: 2, patch: "Pad", file: "a.sf2", root_note: C4, extends: base
"#;
    let indented_form = r#"@project
@preset pluck
  extends: base
  root_note: C4
  file: "a.sf2"
  patch: "Pad"
  program: 2
  plugin: "sf.test"
  source: soundfont
"#;
    let (from_header, header_text) = semantic_round_trip(header_form);
    let (from_indented, indented_text) = semantic_round_trip(indented_form);
    assert_eq!(from_indented, from_header);
    assert_eq!(indented_text, header_text);
    assert!(
        header_text.lines().any(|line| line
            == r#"@preset pluck | source: soundfont, plugin: "sf.test", program: 2, patch: "Pad", file: "a.sf2", root_note: C4, extends: base"#),
        "{header_text}"
    );

    let create_then_state = r#"@project
@preset p | source: vst3, plugin: "vst3.test"
  create_from: native("Factory/Soft")
  state: "res.ocstate"
"#;
    let state_then_create = r#"@project
@preset p | source: vst3, plugin: "vst3.test"
  state: "res.ocstate"
  create_from: native("Factory/Soft")
"#;
    let (a, a_text) = semantic_round_trip(create_then_state);
    let (b, b_text) = semantic_round_trip(state_then_create);
    assert_eq!(b, a);
    assert_eq!(b_text, a_text);
    let create_at = a_text.find("create_from:").expect("create_from written");
    let state_at = a_text.find("state:").expect("state written");
    assert!(
        create_at < state_at,
        "create_from must precede state:\n{a_text}"
    );
}

#[test]
fn kit_header_and_indented_max_voices_are_equivalent() {
    let header_form = "@project\n@kit kit | max_voices: 32\n  pad kick | note: 36, gain: -2dB\n";
    let indented_form = "@project\n@kit kit\n  max_voices: 32\n  pad kick | note: 36, gain: -2dB\n";
    let (from_header, header_text) = semantic_round_trip(header_form);
    let (from_indented, indented_text) = semantic_round_trip(indented_form);
    assert_eq!(from_indented, from_header);
    assert_eq!(indented_text, header_text);
    assert!(
        header_text
            .lines()
            .any(|line| line == "@kit kit | max_voices: 32"),
        "{header_text}"
    );
}

fn preset_syntax_error(source: &str) -> (usize, usize, String) {
    match parse(source).expect_err("source must be refused") {
        oc_dsl::error::ParseError::Syntax { line, col, message } => (line, col, message),
        other => panic!("expected a located syntax error, got {other}"),
    }
}

#[test]
fn preset_space_separated_properties_and_duplicates_are_refused() {
    for (source, expected_line, expected_col) in [
        (
            "@project\n@preset p | source: builtin plugin: \"builtin.open_synth\"\n",
            2,
            29,
        ),
        (
            "@project\n@preset p | source: builtin, source: soundfont\n",
            2,
            30,
        ),
        (
            "@project\n@preset p | source: builtin\n  state: \"a\"\n  state: \"b\"\n",
            4,
            3,
        ),
    ] {
        let (line, col, message) = preset_syntax_error(source);
        assert_eq!(
            (line, col),
            (expected_line, expected_col),
            "{source} -> {line}:{col} {message}"
        );
    }
}

#[test]
fn unquoted_preset_plugin_reports_its_own_syntax_not_the_effect_hint() {
    let (line, col, message) = preset_syntax_error("@project\n@preset p\n  plugin: vst3.Foo\n");
    assert_eq!((line, col), (3, 11));
    assert!(
        !message.contains("hosted effects are written"),
        "preset plugin must not get the hosted-effect hint: {message}"
    );
}
