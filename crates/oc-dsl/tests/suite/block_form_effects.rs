//! Effects: labels, hosted `plugin("id")` spelling, comma attributes,
//! bypass/sidechain extraction and the removed `plugin:"id"` form.

use oc_dsl::ast::{EffectType, Project};
use oc_dsl::error::ParseError;
use oc_dsl::{parse, serialize};

const CANONICAL: &str = r#"@project "Effects"
  tempo: 120
  time_signature: 4/4

@track lead | instrument: synth/lead
  effects:
    - eq: low_shelf=-3dB
    - duck | compression: ratio=2:1, threshold=-10dB
    - plugin("clap.com.example.tape"): drive=0.3
    - tape2 | plugin("clap.com.example.tape"): drive=0.1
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
fn labelled_and_hosted_effects_round_trip_canonically() {
    let project = canonical_round_trip(CANONICAL);
    let effects = &project.tracks[0].effects;
    assert_eq!(effects.len(), 4);
    assert_eq!(effects[0].label, None);
    assert_eq!(effects[1].label.as_deref(), Some("duck"));
    assert_eq!(effects[2].label, None);
    assert_eq!(effects[3].label.as_deref(), Some("tape2"));
    assert!(matches!(
        &effects[2].effect_type,
        EffectType::Plugin(id) if id == "clap.com.example.tape"
    ));
    assert!(matches!(
        &effects[3].effect_type,
        EffectType::Plugin(id) if id == "clap.com.example.tape"
    ));
}

#[test]
fn effect_labels_bypass_and_sidechain_round_trip() {
    let source = "@project \"FX\"\n@track lead | instrument: synth/lead\n  effects:\n    - safety | limiter: ceiling=-1dBTP, bypass=true, sidechain=kick\n";
    let (project, text) = semantic_round_trip(source);
    let effect = &project.tracks[0].effects[0];
    assert_eq!(effect.label.as_deref(), Some("safety"));
    assert!(effect.bypass);
    assert_eq!(effect.sidechain_source.as_deref(), Some("kick"));
    assert_eq!(effect.params.len(), 1);
    assert!(
        text.lines()
            .any(|line| line
                == "    - safety | limiter: ceiling=-1dBTP, bypass=true, sidechain=kick"),
        "{text}"
    );
}

#[test]
fn bare_hosted_effect_ids_are_written_quoted() {
    let source = "@project \"FX\"\n@track lead | instrument: synth/lead\n  effects:\n    - plugin(clap.com.example.tape): drive=0.3\n";
    let (project, text) = semantic_round_trip(source);
    assert!(matches!(
        &project.tracks[0].effects[0].effect_type,
        EffectType::Plugin(id) if id == "clap.com.example.tape"
    ));
    assert!(
        text.contains("- plugin(\"clap.com.example.tape\"): drive=0.3"),
        "{text}"
    );

    let spaced = "@project \"FX\"\n@track lead | instrument: synth/lead\n  effects:\n    - plugin(\"clap with space\"): drive=0.3\n";
    let (spaced_project, spaced_text) = semantic_round_trip(spaced);
    assert!(matches!(
        &spaced_project.tracks[0].effects[0].effect_type,
        EffectType::Plugin(id) if id == "clap with space"
    ));
    assert!(
        spaced_text.contains("- plugin(\"clap with space\"): drive=0.3"),
        "{spaced_text}"
    );
}

#[test]
fn removed_plugin_colon_spelling_is_refused_with_a_hint() {
    let source = "@project\n@track t | instrument: synth/lead\n  effects:\n    - plugin:\"clap.example\": drive=0.3\n";
    let (line, col, message) = syntax_error(source);
    assert_eq!(line, 4);
    assert!(col > 4, "{line}:{col} {message}");
    assert!(message.contains("plugin"), "{message}");
    assert!(message.contains('('), "{message}");
}

#[test]
fn effect_without_attributes_keeps_its_name_only() {
    let source = "@project\n@preset p | source: builtin\n  effects:\n    - eq\n";
    let (project, text) = semantic_round_trip(source);
    let effect = &project.presets[0].effects[0];
    assert_eq!(effect.label, None);
    assert!(effect.params.is_empty());
    assert!(text.lines().any(|line| line == "    - eq"), "{text}");
}
