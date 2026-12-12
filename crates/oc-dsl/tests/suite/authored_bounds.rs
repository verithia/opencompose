//! Boundary cases for authored clip text and session snapshots.
use oc_dsl::{
    authored::*,
    position::{PositionContext, parse_event_duration, parse_position},
};

fn cycle(text: &str) -> Project {
    let p = parse(text).unwrap_or_else(|e| panic!("{e} {text}"));
    let wire = serde_json::to_string(&p).unwrap();
    let loaded: Project = serde_json::from_str(&wire).unwrap();
    assert_eq!(loaded, p);
    let first = serialize(&loaded);
    let reopened = parse(&first).unwrap_or_else(|e| panic!("{e} {first}"));
    assert_eq!(reopened, p, "{first}");
    assert_eq!(serialize(&reopened), first);
    p
}

#[test]
fn dots_stop_at_two() {
    for unit in ["q", "8th"] {
        for n in [0, 1, 2, 3, 256, 65536] {
            let token = format!("{unit}{}", ".".repeat(n));
            assert_eq!(
                parse_position(&token, PositionContext::Clip, None).is_ok(),
                n <= 2
            );
            assert_eq!(parse_event_duration(&token).is_ok(), n <= 2);
            assert_eq!(parse(&format!("@clip a | length: {token}")).is_ok(), n <= 2);
        }
    }
}

#[test]
fn instrument_segment_quotes_reserved_names_in_every_context() {
    for inst in ["mix", "fx1", "fx214", "out1", "main", "out", "to", "lead"] {
        let p = cycle(&format!(
            r#"@clip a
  - "{inst}" | preset: p
    D3
@clip v | automation: clip(a)."{inst}".vol
  @2 50%
@clip fx | automation: clip(a)."{inst}".out("out1").fx1.mix
  @1 10%
@control_source env | from: clip(a)."{inst}".out("main")
@control_link send | from: env
  -> target: clip(a)."{inst}".mix.vol, formula: linear
@bus a | routes: [clip(a)."{inst}".out(main).fx1.sidechain1]
"#
        ));
        if inst == "lead" {
            assert!(serialize(&p).contains("clip(a).lead.vol"))
        }
    }
}

#[test]
fn output_assignment_is_a_located_migration_error() {
    for keyword in ["clip", "pattern", "phrase"] {
        let s = format!("@{keyword} a\n  - lead | preset: p\n    C4\n    output=main");
        let err = parse(&s).unwrap_err();
        assert_eq!(err.span.text(&s), Some("output"));
        assert!(
            matches!(err.kind,DiagnosticKind::Removed{ref spelling,replacement} if spelling=="output"&&!replacement.is_empty())
        );
    }
}

#[test]
fn dangling_symbols_are_never_captured_by_rename() {
    for dangling in [
        "@clip a | automation: clip(missing).i.mix.vol\n  @1 30%",
        "@control_source e | from: clip(missing).i.out(main)",
        "@control_link c | from: e\n  -> target: clip(missing).i.pitch, formula: linear",
        "@clip s | sample: \"test.wav\"\n  tune: | reference: missing",
        "@bus b | routes: [clip(missing).i.out(main).fx1.sidechain1]",
        "@track t\n  @clip b [2 - 4] | sample: \"a.wav\", routes: [clip(missing).i.out(main).fx1.sidechain1]",
        "@bus b | routes: [fx.fx1.sidechain1: {scope: placement(missing)}]",
    ] {
        let mut p = cycle(&format!(
            "@clip k | length: q\n@track r\n  clip: k [0 - 1], name: live\n{dangling}"
        ));
        let before = p.clone();
        let result = if dangling.contains("scope:") {
            p.rename_placement(p.tracks[0].placements[0].id, "missing")
        } else {
            p.rename_clip(p.clips[0].id, "missing")
        };
        assert_eq!(result, Err(RenameError::Duplicate), "{dangling}");
        assert_eq!(p, before);
        assert_eq!(serialize(&p), serialize(&before));
    }
}

#[test]
fn document_retains_located_precision_warnings() {
    let text = "@marker \"caf\u{e9}\" @1.23456\n@clip a | length: 1/129q, step: 1/130q\n  - i | preset: p\n    @2q+1/131q C4 1/132q\n@track t\n  clip: a [0q - 1/133q], offset: 1/134q";
    let doc = parse_document(text).unwrap();
    let tokens: Vec<_> = doc
        .warnings
        .iter()
        .map(|warning| warning.span.text(text).unwrap())
        .collect();
    assert_eq!(
        tokens,
        [
            "1.23456", "1/129q", "1/130q", "1/131q", "1/132q", "1/133q", "1/134q"
        ]
    );
}
#[test]
fn wide_tie_survives_text_and_snapshot() {
    cycle("@clip melody\n  - i | preset: p\n    C4 1/1000q~1/1001q\n    rest 600000q~600000q");
}
#[test]
fn wide_lengths_survive_text_and_snapshot() {
    let wide = "1/1000q+1/1001q";
    cycle(&format!(
        "@clip melody | length: {wide}, step: {wide}\n  - i | preset: p\n    C4\n@track t\n  clip: melody [0 - 1], offset: {wide}, fade_out: {wide}, loop: {wide}"
    ));
}

#[test]
fn wide_elapsed_times_in_source_and_placement_domains() {
    cycle(
        "@clip mono | sample: \"dry.wav\"\n  source_range: [0.000001ms - 600000s+600000s]\n@track t\n  clip: mono [0q - 1q], offset: 600000s+600000s, stereo_offset: -600000s+600000s, loop: 600000s+600000s",
    );
}

#[test]
fn wide_length_edits_are_authoritative() {
    let mut p =
        cycle("@clip c | length: 1/1000q+1/1001q\n  - i | preset: p\n    C4 1/1000q~1/1001q");
    let mut wire = serde_json::to_value(&p).unwrap();
    wire["length_spellings"][0][1] = serde_json::json!("1/1000q~1/1001q\n    C4 q");
    assert!(serde_json::from_value::<Project>(wire).is_err());
    let q = Some(oc_dsl::units::Rational::from_i128(2));
    p.clips[0].authored_length = q;
    let ClipContent::Instrument(i) = &mut p.clips[0].content else {
        unreachable!()
    };
    let EventKind::Notes { performance, .. } = &mut i.instruments[0].events[0].kind else {
        unreachable!()
    };
    performance.duration = q;
    let text = serialize(&p);
    assert!(text.contains("length: 2q") && text.contains("C4 2q"));
    assert!(!text.contains("1001"));
    assert_eq!(cycle(&text), p);
}
