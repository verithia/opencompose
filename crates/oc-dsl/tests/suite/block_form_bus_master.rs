//! Buses and master: canonical header properties, flags last, `volume:` and
//! `level:` aliases, explicit empty routes and the removed `mix:` shorthand.

use oc_dsl::ast::{Bus, Project};
use oc_dsl::error::ParseError;
use oc_dsl::{parse, serialize};

const CANONICAL: &str = r#"@project "Mix"
  tempo: 120
  time_signature: 4/4

@bus glue | vol: -1dB, routes: [master], mute
  effects:
    - duck | compression: ratio=2:1

@master | vol: -0.5dB, loudness: -14LUFS
  effects:
    - limiter: ceiling=-1dBTP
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
fn bus_and_master_headers_round_trip_canonically() {
    let project = canonical_round_trip(CANONICAL);
    let bus = &project.buses[0];
    assert_eq!(bus.name, "glue");
    assert_eq!(bus.volume_db, -1.0);
    assert_eq!(bus.routes(), vec!["master"]);
    assert!(bus.mute);
    assert!(bus.routes_explicit);
    assert_eq!(bus.effects.len(), 1);
    assert_eq!(bus.effects[0].label.as_deref(), Some("duck"));

    let master = project.master.as_ref().expect("master block exists");
    assert_eq!(master.volume_db, -0.5);
    assert_eq!(master.loudness_target, Some(-14.0));
    assert_eq!(master.effects.len(), 1);
}

#[test]
fn bus_routes_omitted_empty_and_explicit_default_stay_distinct() {
    let source = "@project \"Routes\"\n  tempo: 120\n  time_signature: 4/4\n\n@bus a\n\n@bus b | routes: []\n\n@bus c | routes: [master]\n";
    let (project, text) = semantic_round_trip(source);
    let a = &project.buses[0];
    let b = &project.buses[1];
    let c = &project.buses[2];
    assert!(a.routes().is_empty());
    assert!(!a.routes_explicit);
    assert!(b.routes().is_empty());
    assert!(b.routes_explicit);
    assert_eq!(c.routes(), vec!["master"]);
    assert_ne!(a, b);
    assert_ne!(b, c);
    assert_ne!(a, c);
    assert!(text.lines().any(|line| line == "@bus a"), "{text}");
    assert!(
        text.lines().any(|line| line == "@bus b | routes: []"),
        "{text}"
    );
    assert!(
        text.lines().any(|line| line == "@bus c | routes: [master]"),
        "{text}"
    );

    let mut toggled = project.clone();
    toggled.buses[0].routes_explicit = true;
    let toggled_text = serialize(&toggled);
    assert!(
        toggled_text
            .lines()
            .any(|line| line == "@bus a | routes: []"),
        "{toggled_text}"
    );
    assert_eq!(
        parse(&toggled_text).expect("toggled routes re-parse"),
        toggled
    );

    let b_json = serde_json::to_value(&project.buses[1]).expect("bus serializes");
    let b_back: Bus = serde_json::from_value(b_json).expect("bus deserializes");
    assert_eq!(b_back, project.buses[1]);
    assert!(b_back.routes_explicit);
    let a_json = serde_json::to_value(&project.buses[0]).expect("bus serializes");
    let a_back: Bus = serde_json::from_value(a_json).expect("bus deserializes");
    assert_eq!(a_back, project.buses[0]);
    assert!(!a_back.routes_explicit);
}

#[test]
fn bus_and_master_header_forms_accept_indented_properties_and_aliases() {
    let bus_header = "@project\n@bus glue | vol: -1dB, routes: [master]\n";
    let bus_indented = "@project\n@bus glue\n  vol: -1dB\n  routes: [master]\n";
    let (from_header, header_text) = semantic_round_trip(bus_header);
    let (from_indented, indented_text) = semantic_round_trip(bus_indented);
    assert_eq!(from_indented, from_header);
    assert_eq!(indented_text, header_text);
    assert!(
        header_text
            .lines()
            .any(|line| line == "@bus glue | vol: -1dB, routes: [master]"),
        "{header_text}"
    );

    let bus_scrambled = "@project\n@bus glue | mute, routes: [master], vol: -1dB\n";
    let bus_canonical = "@project\n@bus glue | vol: -1dB, routes: [master], mute\n";
    let (from_scrambled, scrambled_text) = semantic_round_trip(bus_scrambled);
    let (from_canonical, canonical_text) = semantic_round_trip(bus_canonical);
    assert_eq!(from_scrambled, from_canonical);
    assert_eq!(scrambled_text, canonical_text);
    assert!(
        canonical_text
            .lines()
            .any(|line| line == "@bus glue | vol: -1dB, routes: [master], mute"),
        "{canonical_text}"
    );

    let master_header = "@project\n@master | vol: -0.5dB, loudness: -14LUFS\n";
    let master_alias = "@project\n@master\n  volume: -0.5dB\n  loudness: -14LUFS\n";
    let (from_master_header, master_header_text) = semantic_round_trip(master_header);
    let (from_master_alias, master_alias_text) = semantic_round_trip(master_alias);
    assert_eq!(from_master_alias, from_master_header);
    assert_eq!(master_alias_text, master_header_text);
    assert!(
        master_header_text
            .lines()
            .any(|line| line == "@master | vol: -0.5dB, loudness: -14LUFS"),
        "{master_header_text}"
    );
    assert!(
        !master_header_text.contains("volume:"),
        "{master_header_text}"
    );
}

#[test]
fn removed_bus_mix_shorthand_is_refused() {
    let (line, col, message) = syntax_error("@project\n@bus glue\n  mix: vol=-1dB\n");
    assert_eq!((line, col), (3, 3), "{message}");
}

#[test]
fn bus_solo_is_never_serialized() {
    let mut project = parse("@project\n@bus glue | vol: -1dB\n").expect("bus parses");
    project.buses[0].solo = true;
    let text = serialize(&project);
    assert!(!text.contains("solo"), "{text}");
    let reopened = parse(&text).expect("solo-less bus re-parses");
    assert!(!reopened.buses[0].solo);
}

#[test]
fn bus_and_master_same_line_lists_and_duplicate_keys_are_refused() {
    for (source, expected_line, expected_col) in [
        ("@project\n@bus glue | vol: -1dB routes: [master]\n", 2, 23),
        ("@project\n@master | vol: -1dB loudness: -14LUFS\n", 2, 21),
        (
            "@project\n@bus glue | routes: [master]\n  routes: []\n",
            3,
            3,
        ),
        ("@project\n@bus glue | vol: -1dB, vol: -2dB\n", 2, 24),
        ("@project\n@master\n  vol: -1dB\n  volume: -2dB\n", 4, 3),
        (
            "@project\n@master\n  loudness: -14LUFS\n  loudness: -9LUFS\n",
            4,
            3,
        ),
    ] {
        let (line, col, message) = syntax_error(source);
        assert_eq!(
            (line, col),
            (expected_line, expected_col),
            "{source} -> {line}:{col} {message}"
        );
    }
}

#[test]
fn loudness_unicode_value_is_a_located_error_not_a_panic() {
    let (line, col, message) = syntax_error("@project\n@master | loudness: -1é€\n");
    assert_eq!((line, col), (2, 21), "{message}");
    assert!(message.contains("LUFS"), "{message}");
}

#[test]
fn loudness_units_are_case_sensitive_lufs_only() {
    for value in ["-14lufs", "-14Lufs", "-14dB"] {
        let source = format!("@project\n@master\n  loudness: {value}\n");
        let (line, col, message) = syntax_error(&source);
        assert_eq!((line, col), (3, 13), "{value}");
        assert!(message.contains("LUFS"), "{value}: {message}");
    }
}
