//! Boundary cases for authored clip text and session snapshots.
use oc_dsl::{
    authored::*,
    position::{PositionContext, parse_event_duration, parse_position},
};
use serde_json::json;

fn cycle(text: &str) -> Project {
    let p = parse(text).unwrap_or_else(|e| panic!("{e} {text}"));
    crate::authored_edits::check_blocks(text);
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
            if n > 2 {
                let expected = unit.len() + 2;
                assert_eq!(parse_event_duration(&token).unwrap_err().offset, expected);
                assert_eq!(
                    parse_position(&token, PositionContext::Clip, None)
                        .unwrap_err()
                        .offset,
                    expected
                );
            }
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
    @0 D3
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
        let s = format!("@{keyword} a\n  - lead | preset: p\n    @0 C4\n    output=main");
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
        "@clip b | sample: \"a.wav\", routes: [clip(missing).i.out(main).fx1.sidechain1]\n\n@track t\n  clip: b [2 - 4]",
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
    let text = "@marker \"café\" @1.23456\n@clip a | length: 1/129q\n  - i | preset: p\n    @2q+1/130q+1/131q C4 1/132q\n@track t\n  clip: a [0q - 1/133q], offset: 1/134q";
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
    cycle(
        "@clip melody\n  - i | preset: p\n    @0 C4 1/1000q~1/1001q\n    @1/1000q+1/1001q rest 600000q~600000q",
    );
}
#[test]
fn wide_lengths_survive_text_and_snapshot() {
    let wide = "1/1000q+1/1001q";
    cycle(&format!(
        "@clip melody | length: {wide}\n  - i | preset: p\n    @0 C4\n@track t\n  clip: melody [0 - 1], offset: {wide}, fade_out: {wide}, loop: {wide}"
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
        cycle("@clip c | length: 1/1000q+1/1001q\n  - i | preset: p\n    @0 C4 1/1000q~1/1001q");
    let mut wire = serde_json::to_value(&p).unwrap();
    wire["length_spellings"][0][1] = serde_json::json!("1/1000q~1/1001q\n    C4 q");
    assert!(serde_json::from_value::<Project>(wire).is_err());
    let q = Some(oc_dsl::units::Rational::from_i128(2));
    p.clips[0].make_mut().authored_length = q;
    let ClipContent::Instrument(i) = &mut p.clips[0].make_mut().content else {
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
#[test]
fn stale_or_injected_position_spelling_is_refused() {
    let p = cycle(
        "@project\n  tempo: 60\n    @2q 80\n  time_signature: 4/4\n    @3:1 5/8\n  key: F minor\n    @4q G major\n@marker a @2q\n@section s [0q - 5q]\n@clip s\n  - i | preset: p\n    @1 C4 q\n    @1 cc66 127\n@clip l | automation: master.vol\n  @1 -2dB\n@track t\n  clip: s [0q - 2q]",
    );
    for path in [
        "/clips/0/content/Instrument/instruments/0/events/0/position",
        "/clips/0/content/Instrument/instruments/0/events/1/position",
        "/clips/1/content/Automation/points/0/position",
        "/clock/tempo_map/0/position",
        "/clock/key_map/0/position",
        "/clock/time_sig_map/0/position",
        "/sections/0/pass/start",
        "/markers/0/position",
        "/tracks/0/placements/0/pass/end",
    ] {
        for bad in ["6", "1 C4\n    @2", "0q //", "1:1"] {
            let mut v = serde_json::to_value(&p).unwrap();
            v.pointer_mut(path).unwrap()["authored"] = json!(bad);
            assert!(
                serde_json::from_value::<Project>(v).is_err(),
                "{path} {bad}"
            );
        }
    }
}

#[test]
fn impossible_main_mix_and_malformed_events_are_refused() {
    let p = cycle(
        "@clip c\n  - i | preset: p\n    @0 C4 q v=101\n    @1 cc66 127\n  - i.out2\n  - j | preset: z, vol: 0dB\n    @0 kick q",
    );
    for (path, bad) in [
        (
            "/instruments/0/main_mix",
            json!({"gain":null,"pan":null,"routes":"Omitted"}),
        ),
        ("/instruments/1/name", json!("i")),
        ("/instruments/0/name", json!("")),
        ("/instruments/0/events/0/kind/Notes/pitches", json!([])),
        (
            "/instruments/0/events/0/kind/Notes/performance/velocity",
            json!(0),
        ),
        (
            "/instruments/0/events/0/kind/Notes/performance/duration/num",
            json!(-1),
        ),
        ("/instruments/0/events/1/kind/Controller/value", json!(128)),
        ("/outputs/0/selector", json!({"Port":""})),
        ("/outputs/0/mix/pan", json!(1.1)),
    ] {
        let mut v = serde_json::to_value(&p).unwrap();
        *v.pointer_mut(&format!("/clips/0/content/Instrument{path}"))
            .unwrap() = bad;
        assert!(serde_json::from_value::<Project>(v).is_err(), "{path}");
    }
}

#[test]
fn wide_snapshot_needs_a_bounded_expression_for_each_domain() {
    for text in [
        "@clip c | length: 1/1000q+1/1001q",
        "@clip c\n  - i | preset: p\n    @0 C4 600000q~600000q",
        "@clip c | sample: \"a.wav\"\n  source_range: [0s - 600000s+600000s]",
        "@clip c | length: q\n@track t\n  clip: c [0 - 1], offset: 600000s+600000s",
    ] {
        let mut p = cycle(text);
        p.rename_clip(p.clips[0].id, "new name").unwrap();
        let loaded: Project = serde_json::from_str(&serde_json::to_string(&p).unwrap()).unwrap();
        assert_eq!(loaded, p);
        cycle(&serialize(&loaded));
        let mut wire = serde_json::to_value(&p).unwrap();
        wire.as_object_mut().unwrap().remove("length_spellings");
        assert!(serde_json::from_value::<Project>(wire).is_err(), "{text}");
    }
}

#[test]
fn generated_positions_reopen_in_their_original_domains() {
    let mut p = cycle(
        "@project\n  time_signature: 3/4\n@marker m @2\n@clip c\n  - i | preset: p\n    @1 C4 q",
    );
    let pos = oc_dsl::position::Position::from_quarters(oc_dsl::units::Rational::from_i128(7));
    p.markers[0].position = pos.clone();
    let ClipContent::Instrument(i) = &mut p.clips[0].make_mut().content else {
        unreachable!()
    };
    i.instruments[0].events[0].position = Some(pos);
    let loaded: Project = serde_json::from_str(&serde_json::to_string(&p).unwrap()).unwrap();
    let reopened = cycle(&serialize(&loaded));
    assert!(!reopened.markers[0].position.is_anchored());
    assert_eq!(reopened, p);
    let mut wire = serde_json::to_value(&p).unwrap();
    wire["markers"][0]["position"]["bar"] = json!(0);
    assert!(serde_json::from_value::<Project>(wire).is_err());
}
#[test]
fn lfo_requires_exactly_one_positive_clock_rate() {
    for (prop, valid) in [
        ("rate: 2Hz", true),
        ("period: q", true),
        ("period: 2s", false),
        ("period: 0q", false),
        ("rate: 0Hz", false),
        ("rate: 1", false),
        ("rate: 3Hz, period: q", false),
        ("amount: 0.2", false),
    ] {
        let text = format!("@clip a | automation: master.vol, mode: lfo, {prop}\n  @1 20%");
        assert_eq!(parse(&text).is_ok(), valid, "{prop}");
        if valid {
            cycle(&text);
        }
    }
}

#[test]
fn lfo_clock_retrigger_and_random_are_independent() {
    for clock in ["free", "transport"] {
        for retrigger in ["off", "note", "transport"] {
            for policy in ["fixed", "occurrence"] {
                let p = cycle(&format!(
                    "@clip a | automation: master.vol, mode: lfo, period: 1/1000q+1/1001q, phase: -0.125cycles, clock: {clock}, retrigger: {retrigger}, random: {policy}, seed: 24\n  @1 20%"
                ));
                let ClipContent::Automation(lane) = &p.clips[0].content else {
                    unreachable!()
                };
                let lfo = lane.lfo.unwrap();
                assert_eq!(lfo.phase_degrees.unwrap().to_plain_string(), "-45");
                assert!(matches!(lfo.speed, LfoSpeed::Period(_)));
                let canonical = serialize(&p);
                assert!(canonical.contains(&format!("phase: -45deg, clock: {clock}, retrigger: {retrigger}, random: {policy}, seed: 24")));
            }
        }
    }
    let p =
        cycle("@clip a | automation: master.vol, mode: lfo, rate: 2.5Hz, phase: 1deg\n  @1 20%");
    let ClipContent::Automation(lane) = &p.clips[0].content else {
        unreachable!()
    };
    assert_eq!(lane.lfo.unwrap().speed, LfoSpeed::Hertz(2.5));
    assert!(lane.lfo.unwrap().random.is_none());
    assert!(lane.lfo.unwrap().clock.is_none());
    assert!(lane.lfo.unwrap().retrigger.is_none());
}

#[test]
fn malformed_lfo_settings_and_snapshots_are_refused() {
    for tail in [
        "phase: 2",
        "phase: NaNcycles",
        "phase: 1e3deg",
        "phase: 170141183460469231731687303715884105727cycles",
        "clock: note",
        "retrigger: free",
        "random: fixed",
        "seed: 3",
        "random: fixed, seed: -1",
        "random: auto, seed: 4",
        "random: occurrence, seed: 18446744073709551616",
    ] {
        let text =
            format!("@clip a | automation: master.vol, mode: lfo, rate: 2Hz, {tail}\n  @1 20%");
        assert!(parse(&text).is_err(), "{tail}");
    }
    for tail in [
        "rate: 2Hz",
        "period: q",
        "retrigger: note",
        "phase: 0deg",
        "clock: free",
        "random: fixed, seed: 2",
    ] {
        assert!(
            parse(&format!(
                "@clip a | automation: master.vol, mode: envelope, {tail}\n  @1 20%"
            ))
            .is_err()
        );
    }
    let p = cycle(
        "@clip a | automation: master.vol, mode: lfo, rate: 2.5Hz, phase: 1deg, random: fixed, seed: 42\n  @1 20%",
    );
    for (path, bad) in [
        ("mode", json!("Recorded")),
        ("lfo", json!(null)),
        ("lfo/speed", json!({"Hertz":-1})),
        ("lfo/speed", json!({"Hertz":1,"Period":{"num":1,"den":1}})),
        ("lfo/speed", json!({"Period":{"num":0,"den":1}})),
        ("lfo/speed", json!({"Period":{"num":1,"den":0}})),
        ("lfo/phase_degrees/scale", json!(19)),
        ("lfo/random", json!({"Occurrence":{}})),
        ("lfo/random", json!({"Fixed":{"seed":-1}})),
        ("lfo/random", json!({"Fixed":{"seed":1,"unknown":1}})),
    ] {
        let mut wire = serde_json::to_value(&p).unwrap();
        *wire
            .pointer_mut(&format!("/clips/0/content/Automation/{path}"))
            .unwrap() = bad;
        assert!(serde_json::from_value::<Project>(wire).is_err(), "{path}");
    }
}

#[test]
fn band_frequency_is_a_scalar_on_the_wire() {
    let band = json!({"Band":{"gain":{"Db":1.0},"frequency":{"Hertz":1000.0}}});
    let typed = serde_json::from_value::<Value>(band.clone()).unwrap();
    assert_eq!(serde_json::to_value(typed).unwrap(), band);
    let mut nested = band.clone();
    nested["Band"]["frequency"] = band;
    assert!(serde_json::from_value::<Value>(nested).is_err());
}

#[test]
fn wide_tuplets_retain_the_whole_atom() {
    for (expression, num, den) in [
        ("2q3:2~1/1000q~1/1001q", 4010003, 3003000),
        ("999999q5:4", 3999996, 5),
        ("2qt~1/1000q~1/1001q", 4010003, 3003000),
        ("2*q.3:2", 2, 1),
        ("2.5q.t", 5, 2),
        ("1/3q.7:5", 5, 14),
    ] {
        let length = parse_event_duration(expression).unwrap();
        let expected = oc_dsl::units::Rational::new(num, den).unwrap();
        assert_eq!(length.quarters, expected);
        let spelling = length.authored.unwrap();
        assert_eq!(
            parse_event_duration(&spelling).unwrap().quarters,
            expected,
            "{spelling}"
        );
        let project = cycle(&format!(
            "@clip melody\n  - i | preset: p\n    @0 C4 {expression}"
        ));
        assert_eq!(
            project.clips[0].extent().unwrap(),
            Extent::Musical(expected)
        );
    }
    let ordinary = cycle("@clip melody\n  - i | preset: p\n    @0 C4 2q3:2");
    assert!(serialize(&ordinary).contains("C4 4/3q"));
}

#[test]
fn parameter_keys_cannot_change_shape_in_snapshot() {
    let p = cycle(
        r##"@preset p | source: builtin, params: {filter.gain: 2, "drive \"A\" // \\ b"#2: 0.1}
  effects:
    - gain: gain=2dB
@bus b
  effects:
    - gain: gain=1dB
@master
  effects:
    - gain: gain=1dB"##,
    );
    for path in [
        "/presets/0/params/0/0",
        "/presets/0/effects/0/chain/0/attributes/0/0",
        "/buses/0/effects/0/attributes/0/0",
        "/master/effects/0/attributes/0/0",
    ] {
        for bad in [
            json!({"SchemaPath":["gain\nbad"]}),
            json!({"SchemaPath":["bad.name"]}),
            json!({"SchemaPath":["gain//x"]}),
            json!({"SchemaPath":["gain=2"]}),
            json!({"Hosted":{"label":"x\nbad","id":1}}),
        ] {
            let mut wire = serde_json::to_value(&p).unwrap();
            *wire.pointer_mut(path).unwrap() = bad.clone();
            assert!(
                serde_json::from_value::<Project>(wire).is_err(),
                "{path} {bad}"
            );
        }
    }

    let mut wire = serde_json::to_value(&p).unwrap();
    wire["presets"][0]["params"][1][0] = wire["presets"][0]["params"][0][0].clone();
    assert!(serde_json::from_value::<Project>(wire).is_err());
    let lane = cycle("@clip l | automation: clip(c).i.filter.gain\n  @1 0.25");
    let mut wire = serde_json::to_value(lane).unwrap();
    let target = &mut wire["clips"][0]["content"]["Automation"]["target"];
    let variant = target.as_object_mut().unwrap().values_mut().next().unwrap();
    variant["parameter"]["SchemaPath"][0] = json!("filter//comment");
    assert!(serde_json::from_value::<Project>(wire).is_err());
}

#[test]
fn elapsed_sign_is_scoped_to_the_correct_grammar() {
    for sign in ["", "-", "+"] {
        for reverse in [false, true] {
            let a = "  clip: c [0 - 1], offset: -0.000001ms+0.000002ms";
            let b = &format!("  clip: c [1 - 2], stereo_offset: {sign}0.000001ms");
            let lines = if reverse {
                format!("{b}\n{a}")
            } else {
                format!("{a}\n{b}")
            };
            let p = cycle(&format!("@clip c | length: q\n@track row\n{lines}"));
            let expected = if sign == "-" { -1 } else { 1 };
            let stereo = p.tracks[0].placements[usize::from(!reverse)]
                .stereo_offset
                .unwrap();
            assert_eq!(
                stereo,
                oc_dsl::units::ExactDecimal::new(expected, 9).unwrap()
            );
            let mut wire = serde_json::to_value(&p).unwrap();
            wire["length_spellings"][0][1] = json!("-0.000001ms+0.000002ms");
            let decoded: Project = serde_json::from_value(wire).unwrap();
            assert_eq!(decoded, p);
            let saved = serialize(&decoded);
            assert!(!saved.contains("+-") && !saved.contains("--"), "{saved}");
            assert_eq!(cycle(&saved), p);
        }
    }
}

#[test]
fn elapsed_magnitudes_reopen_in_tune_and_parameter_fields() {
    let p = cycle(
        "@preset p | source: builtin, params: {attack: +ms+0.000001ms}\n@clip c | sample: \"in.wav\"\n  tune:\n    @1s A4 start=-1.000001ms",
    );
    let mut wire = serde_json::to_value(&p).unwrap();
    wire["length_spellings"][0][1] = json!("-0.000001ms+1.000002ms");
    let loaded: Project = serde_json::from_value(wire.clone()).unwrap();
    assert_eq!(loaded, p);
    assert_eq!(cycle(&serialize(&loaded)), p);
    wire["length_spellings"][0][1] = json!("-0.000001ms+1.000003ms");
    assert!(serde_json::from_value::<Project>(wire).is_err());
}

#[test]
fn compact_length_spellings_do_not_amplify_equal_values() {
    let zeros = "0".repeat(200);
    for reverse in [true, false] {
        for (wide, kind) in [
            ("600000q~600000q", "Event"),
            ("600000q+600000q", "Musical"),
            ("600000s+600000s", "Elapsed"),
        ] {
            let padded = format!("{zeros}{wide}");
            let (first, last) = if reverse {
                (wide, padded.as_str())
            } else {
                (padded.as_str(), wide)
            };
            let text = match kind {
                "Event" => {
                    format!(
                        "@clip c\n  - x | preset: p\n    @0 C4 {first}\n    @600000q+600000q D4 {last} ch=1"
                    )
                }
                "Musical" => format!(
                    "@clip c | length: {first}\n@track t\n  clip: c [0 - 1], offset: {last}"
                ),
                _ => format!(
                    "@clip c | length: q\n@track t\n  clip: c [0 - 1], offset: {first}, loop: {last}"
                ),
            };
            let p = cycle(&text);
            let result = serialize(&p);
            assert!(!result.contains(&zeros), "{kind} {result}");
            let mut wire = serde_json::to_value(&p).unwrap();
            wire["length_spellings"][0][1] = json!(padded);
            let loaded: Project = serde_json::from_value(wire).unwrap();
            assert_eq!(serialize(&loaded), result);
            assert_eq!(cycle(&result), p);
        }
    }
}

#[test]
fn compact_lengths_choose_shorter_expressions_by_value() {
    for (wide, short, kind) in [
        ("300000q~300000q~600000q", "600000q~600000q", "Event"),
        ("300000q+300000q+600000q", "600000q+600000q", "Musical"),
        ("300000s+300000s+600000s", "600000s+600000s", "Elapsed"),
    ] {
        for (first, last) in [(wide, short), (short, wide)] {
            let text = match kind {
                "Event" => format!(
                    "@clip c\n  - x | preset: p\n    @0 C4 {first}\n    @600000q+600000q D4 {last}"
                ),
                "Musical" => format!(
                    "@clip c | length: {first}\n@track t\n  clip: c [0 - 1], offset: {last}"
                ),
                _ => format!(
                    "@clip c | length: q\n@track t\n  clip: c [0 - 1], offset: {first}, fade_in: {last}"
                ),
            };
            let p = cycle(&text);
            let saved = serialize(&p);
            assert!(!saved.contains(wide), "{saved}");
            assert!(saved.len() < 150);
        }
    }
    let mut spellings = Vec::new();
    for (a, b) in [("600000q", "700000q"), ("700000q", "600000q")] {
        let p = cycle(&format!(
            "@clip c | length: {a}+{b}\n@track t\n  clip: c [0 - 1], offset: {b}+{a}"
        ));
        spellings.push(serialize(&p));
    }
    assert_eq!(spellings[0], spellings[1]);
}

#[test]
fn compact_fractional_digits_and_ties_fit_a_line_on_reopen() {
    let p = cycle(
        "@clip c\n  - x | preset: p\n    @0 C4 1/1000q~1/1001q\n    @1/1000q+1/1001q D4 1/1000q~1/1001q",
    );
    let mut wire = serde_json::to_value(&p).unwrap();
    let long = format!("1/1000q~1/1001q{}", "~0q".repeat(22000));
    wire["length_spellings"][0][1] = json!(long);
    let loaded: Project = serde_json::from_value(wire).unwrap();
    let saved = serialize(&loaded);
    assert!(saved.len() < 256);
    assert_eq!(cycle(&saved), p);
    let p = cycle(
        "@clip c | length: 00000.000001q+00001/1001q\n@track t\n  clip: c [0 - 1], offset: 000.000001ms",
    );
    let saved = serialize(&p);
    assert!(saved.contains("0.000001q"));
    assert!(saved.contains("0.000001ms"));
}

#[test]
fn shared_elapsed_divisions_fit_parameter_and_offset_grammars() {
    for (parameter, offset) in [
        ("1/2000ms", "ms/2000"),
        ("1/2s+1/2000ms", "s/2+ms/2000"),
        ("1/2000ms+1/2s", "ms/2000+s/2"),
        ("1/2000ms-1/4000ms", "-ms/4000+ms/2000"),
        ("1/2000ms+2ms", "ms/2000+2ms"),
    ] {
        for sign in ["", "+", "-"] {
            let text = format!(
                "@preset p | source: builtin, params: {{attack: {sign}{parameter}, mode: ms/2000}}\n@clip c | length: q\n@track t\n  clip: c [0 - 1], offset: {offset}, stereo_offset: {sign}{parameter}"
            );
            let p = cycle(&text);
            let Value::Seconds(attack) = p.presets[0].params[0].1 else {
                unreachable!()
            };
            assert_eq!(p.presets[0].params[1].1, Value::Symbol("ms/2000".into()));
            let placement = &p.tracks[0].placements[0];
            assert_eq!(placement.stereo_offset, Some(attack));
            let positive = if sign == "-" {
                attack.checked_neg().unwrap()
            } else {
                attack
            };
            assert_eq!(placement.offset, Some(ClipOffset::Seconds(positive)));
            let saved = serialize(&p);
            assert!(saved.contains(&format!("offset: {parameter},")), "{saved}");
            let mut wire = serde_json::to_value(&p).unwrap();
            wire["length_spellings"][0][1] = json!(offset.replace("/2000", "/0002000"));
            let loaded: Project = serde_json::from_value(wire).unwrap();
            assert_eq!(loaded, p);
            assert_eq!(serialize(&loaded), saved);
            assert_eq!(cycle(&serialize(&loaded)), p);
        }
    }
}

#[test]
fn canonical_titles_fit_at_the_exact_line_limit() {
    for prefix in ["@project ", "@track "] {
        for spare in 0..=2 {
            let title = "a".repeat(MAX_LINE_BYTES - prefix.len() - spare);
            let p = parse(&format!("{prefix}{title}")).unwrap();
            let text = serialize_checked(&p).unwrap();
            let line = text.lines().find(|s| s.starts_with(prefix)).unwrap();
            assert!(line.len() <= MAX_LINE_BYTES);
            assert_eq!(line.contains('"'), spare == 2);
            assert_eq!(parse(&text).unwrap(), p);
            assert_eq!(serialize(&parse(&text).unwrap()), text);
        }
    }
}

#[test]
fn long_child_properties_remain_on_independent_lines_when_folding_would_overflow() {
    let part = "a".repeat(MAX_LINE_BYTES / 2);
    for text in [
        format!("@track {part}\n  color: \"{part}\"\n  mute"),
        format!("@preset p\n  source: clap\n  plugin: \"{part}\"\n  file: \"{part}\""),
        format!("@clip c\n  sample: \"{part}\"\n  color: \"{part}\""),
        format!("@clip c\n  - {part}\n    preset: {part}\n    @0 C4 q"),
        format!("@section {part} [0 - 1]\n  label: \"{part}\""),
    ] {
        let project = parse(&text).unwrap();
        let saved = serialize_checked(&project).unwrap();
        assert!(saved.lines().all(|line| line.len() <= MAX_LINE_BYTES));
        let reopened = parse(&saved).unwrap();
        assert_eq!(reopened, project);
        assert_eq!(serialize(&reopened), saved);
    }
}

#[test]
fn indivisible_canonical_value_reports_the_first_excess_scalar() {
    // A compact expression map gains canonical whitespace between entries.
    let body = "a:1,".repeat(12_000);
    let text = format!("@clip c\n  - i | preset: p\n    @0 C4 q expression={{{body}z:2}}");
    let project = parse(&text).unwrap();
    let saved = serialize(&project);
    let at = saved.find("    @0 C4").unwrap() + MAX_LINE_BYTES;
    let err = serialize_checked(&project).unwrap_err();
    assert_eq!(err.kind, DiagnosticKind::Limit);
    assert_eq!((err.span.start(), err.span.end()), (at, at + 1));
    assert_eq!(err, parse(&saved).unwrap_err());
}
