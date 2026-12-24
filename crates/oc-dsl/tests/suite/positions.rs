//! Positions, units and durations: the four authored forms, exact values,
//! context rules, bounded refusals and round-trip stability.

use oc_dsl::ast::{AutomationLane, AutomationPoint, Curve, ProjectProperties, TempoPoint};
use oc_dsl::error::ParseError;
use oc_dsl::position::{self, Position, PositionContext};
use oc_dsl::units::{ExactDecimal, Rational};
use oc_dsl::{ParseWarningKind, parse_with_warnings};

fn note_project(body: &str) -> String {
    format!(
        "@project\n  tempo: 120\n@track t | instrument: piano/acoustic_grand\n  @phrase p [1:1 - 9:1]\n{body}"
    )
}

fn tempo_project(tempo: u32, position: &str) -> String {
    format!(
        "@project\n  tempo: {tempo}\n@track t | instrument: piano/acoustic_grand\n  @phrase p [1:1 - 9:1]\n    @{position} D4 q\n"
    )
}

fn syntax_error(source: &str) -> (usize, usize, String) {
    match oc_dsl::parse(source).expect_err("source must be refused") {
        ParseError::Syntax { line, col, message } => (line, col, message),
        other => panic!("expected a located syntax error, got {other}"),
    }
}

#[test]
fn the_four_position_forms_evaluate_and_round_trip_exactly() {
    let source = note_project(
        "    @5 D4 q\n    @5q E4 q\n    @5q+3*8th F4 8th\n    @16/3q G4 q\n    @w/3 A4 q\n",
    );
    let project = oc_dsl::parse(&source).expect("all four forms parse in clip content");
    let events = &project.tracks[0].phrases[0].events;
    assert_eq!(events.len(), 5);
    let exact = |index: usize| {
        events[index]
            .position
            .as_ref()
            .expect("explicit position retained")
            .exact()
            .expect("exact position")
            .musical
    };
    assert_eq!(exact(0), Rational::from_i128(5));
    assert_eq!(exact(1), Rational::from_i128(5));
    assert_eq!(exact(2), Rational::new(13, 2).unwrap(), "6.5 quarters");
    assert_eq!(exact(3), Rational::new(16, 3).unwrap());
    assert_eq!(exact(4), Rational::new(4, 3).unwrap());
    assert!((events[2].start_beat - 6.5).abs() < 1e-12);
    assert!((events[3].start_beat - 16.0 / 3.0).abs() < 1e-12);
    assert!((events[4].start_beat - 4.0 / 3.0).abs() < 1e-12);

    let text = oc_dsl::serialize(&project);
    for authored in ["@5 ", "@5q ", "@5q+3*8th ", "@16/3q ", "@w/3 "] {
        assert!(text.contains(authored), "missing {authored:?} in:\n{text}");
    }
    let reopened = oc_dsl::parse(&text).expect("serialized positions parse");
    assert_eq!(reopened, project);
    assert_eq!(
        oc_dsl::serialize(&reopened),
        text,
        "formatting is byte-stable"
    );
}

#[test]
fn bar_beat_uses_the_project_meter_in_4_4_and_6_8() {
    let marker = |meter: &str, position: &str| {
        let source = format!(
            "@project\n  tempo: 120\n  time_signature: {meter}\n@marker point @{position}\n"
        );
        let project = oc_dsl::parse(&source).expect("marker position parses");
        project.markers[0]
            .position
            .resolve_musical_exact(Some(&project.properties))
            .expect("anchor resolves")
    };
    assert_eq!(marker("4/4", "1:2"), Rational::from_i128(1));
    assert_eq!(marker("6/8", "1:2"), Rational::new(1, 2).unwrap());
    assert_eq!(marker("4/4", "17:3+8th"), Rational::new(133, 2).unwrap());
    assert_eq!(marker("6/8", "17:3+8th"), Rational::new(99, 2).unwrap());
    assert_eq!(marker("4/4", "17:1-16th"), Rational::new(255, 4).unwrap());
    assert_eq!(marker("6/8", "17:1-16th"), Rational::new(191, 4).unwrap());

    let third = syntax_error("@project\n@marker bad @1:2:3\n").2;
    assert!(third.contains("1:2+3*16th"), "{third}");
    let zero_third = syntax_error("@project\n@marker bad @1:2:0\n").2;
    assert!(zero_third.contains("write `1:2`"), "{zero_third}");
    assert!(!zero_third.contains("0*16th"), "{zero_third}");
    let decimal = syntax_error("@project\n@marker bad @1:2.5\n").2;
    assert!(decimal.contains("1:2+8th"), "{decimal}");
}

#[test]
fn bar_beat_is_refused_inside_clip_content_with_a_metered_hint() {
    let source = "@project\n  tempo: 120\n  time_signature: 6/8\n@track t | instrument: piano/acoustic_grand\n  @phrase p [1:1 - 2:1]\n    @2:1 C4 q\n";
    let (line, col, message) = syntax_error(source);
    assert_eq!(line, 6, "line is located: {message}");
    assert!(col >= 6, "column points at the position: {col}");
    assert!(message.contains("bar:beat is project time"), "{message}");
    assert!(message.contains("@3"), "6/8 bar 2 is quarter 3: {message}");

    let four = tempo_project(120, "2:1");
    let (_, _, message) = syntax_error(&four);
    assert!(message.contains("@4"), "4/4 bar 2 is quarter 4: {message}");

    let half_beat = "@project\n  tempo: 120\n  time_signature: 6/8\n@track t | instrument: piano/acoustic_grand\n  @phrase p [1:1 - 2:1]\n    @1:2 C4 q\n";
    let (_, _, message) = syntax_error(half_beat);
    assert!(
        message.contains("@0.5"),
        "6/8 beat 2 is quarter 0.5: {message}"
    );
    assert!(
        !message.contains("write `@1:2`"),
        "hint must not echo: {message}"
    );

    for bad in ["1:5", "1:0", "0:1"] {
        let source = tempo_project(120, bad);
        let (line, col, message) = syntax_error(&source);
        assert_eq!(line, 5);
        assert!(col > 4, "{bad}: {col}");
        assert!(message.contains("4/4"), "{bad}: {message}");
        assert!(
            !message.contains("inside a clip write"),
            "{bad} is invalid and must not get a clip hint: {message}"
        );
    }
    let (_, _, message) = syntax_error(&tempo_project(120, "1:2+250ms"));
    assert!(message.contains("@1q+250ms"), "{message}");
    let (_, _, message) = syntax_error(&tempo_project(120, "1:1+250ms"));
    assert!(message.contains("@250ms"), "{message}");
}

#[test]
fn anchors_enforce_bar_and_beat_bounds_in_project_contexts() {
    let cases = [
        ("@project\n@section s [1:5 - 2:1]\n", "4/4", "beat 5"),
        (
            "@project\n  time_signature: 6/8\n@marker m @1:7\n",
            "6/8",
            "beat 7",
        ),
        (
            "@project\n  time_signature: 3/4\n@marker m @0:1\n",
            "3/4",
            "bar 0",
        ),
        (
            "@project\n  time_signature: 3/4\n@marker m @1:0\n",
            "3/4",
            "beat 0",
        ),
        (
            "@project\n  tempo: 120\n    @1:7 120\n  time_signature: 6/8\n",
            "6/8",
            "beat 7",
        ),
        (
            "@project\n  tempo: 120\n@bus b\n  effects:\n    - gain: factor=1\n  automation: fx1.factor {1:5=0}\n",
            "4/4",
            "beat 5",
        ),
    ];
    for (source, meter, detail) in cases {
        let (line, col, message) = syntax_error(source);
        assert!(line >= 2 && col >= 1, "{source}: {line}:{col}");
        assert!(
            message.contains(meter),
            "{source}: missing meter {meter} in {message}"
        );
        assert!(
            message.contains(detail),
            "{source}: missing {detail} in {message}"
        );
        assert!(
            !message.contains("subdivision"),
            "{source}: old wording: {message}"
        );
    }
}

#[test]
fn rejected_forms_carry_their_located_hints() {
    let cases = [
        ("5+8th", "5q+8th"),
        ("5q+1/8", "5q+8th"),
        ("1/4", "16th"),
        ("1/4", "1/4q"),
        ("(5+1/3)q", "16/3q"),
        ("1:2:3", "1:2+3*16th"),
        ("1:2.5", "1:2+8th"),
        ("q3:2", "duration slot"),
        ("q~8th", "duration slot"),
        ("1/0", "division by zero"),
        ("1/1000001q", "1000000"),
        ("10000001q", "1000000"),
        ("1q+1q+1q+1q+1q+1q+1q+1q+1q", "at most 8 terms"),
        ("1q-2q", "negative"),
        ("3db", "dB"),
        ("96bpm", "96"),
    ];
    for (form, hint) in cases {
        let source = note_project(&format!("    @{form} D4 q\n"));
        let (line, col, message) = syntax_error(&source);
        assert_eq!(line, 5, "{form}: wrong line in {message}");
        assert!(col > 4, "{form}: column is located at {col}");
        assert!(
            message.contains(hint),
            "{form}: message {message:?} does not carry hint {hint:?}"
        );
    }
    let overflow = syntax_error(&note_project(
        "    @999999999999999999999999999999999999999q D4 q\n",
    ));
    assert!(overflow.0 == 5 && overflow.1 > 4, "{overflow:?}");
}

#[test]
fn legacy_unreadable_rational_form_canonicalizes_to_a_unit_term() {
    let project = oc_dsl::parse(&note_project("    @3/8th D4 q\n")).expect("legacy form parses");
    let event = &project.tracks[0].phrases[0].events[0];
    assert_eq!(
        event.position.as_ref().unwrap().exact().unwrap().musical,
        Rational::new(3, 16).unwrap()
    );
    let text = oc_dsl::serialize(&project);
    assert!(text.contains("@3/16q "), "formatter writes 3/16q:\n{text}");
    let reopened = oc_dsl::parse(&text).expect("rewritten form parses");
    assert_eq!(reopened, project);
    assert_eq!(oc_dsl::serialize(&reopened), text);
}

#[test]
fn general_th_ordinals_accept_and_rewrite_idempotently() {
    let position_source =
        note_project("    @32th D4 q\n    @2th E4 q\n    @21th F4 q\n    @1q+32th G4 q\n");
    let project = oc_dsl::parse(&position_source).expect("general th ordinals parse");
    let events = &project.tracks[0].phrases[0].events;
    let exact = |index: usize| {
        events[index]
            .position
            .as_ref()
            .unwrap()
            .exact()
            .unwrap()
            .musical
    };
    assert_eq!(exact(0), Rational::new(1, 8).unwrap());
    assert_eq!(exact(1), Rational::from_i128(2));
    assert_eq!(exact(2), Rational::new(4, 21).unwrap());
    assert_eq!(exact(3), Rational::new(9, 8).unwrap());
    let text = oc_dsl::serialize(&project);
    for canonical in ["@32nd ", "@2nd ", "@21st ", "@1q+32nd "] {
        assert!(
            text.contains(canonical),
            "missing {canonical:?} in:\n{text}"
        );
    }
    assert!(!text.contains("32th") && !text.contains("21th"), "{text}");
    assert!(!text.contains("@2th"), "{text}");
    let reopened = oc_dsl::parse(&text).expect("rewritten ordinals parse");
    assert_eq!(reopened, project);
    assert_eq!(
        oc_dsl::serialize(&reopened),
        text,
        "second format is byte-stable"
    );

    let duration_source = note_project("    D4 32th\n    D4 2th\n    D4 21th\n");
    let project = oc_dsl::parse(&duration_source).expect("ordinal durations parse");
    let durations: Vec<Rational> = project.tracks[0].phrases[0]
        .events
        .iter()
        .map(|event| event.duration.exact_quarters())
        .collect();
    assert_eq!(durations[0], Rational::new(1, 8).unwrap());
    assert_eq!(durations[1], Rational::from_i128(2));
    assert_eq!(durations[2], Rational::new(4, 21).unwrap());
    let text = oc_dsl::serialize(&project);
    for canonical in ["D4 32nd", "D4 2nd", "D4 21st"] {
        assert!(
            text.contains(canonical),
            "missing {canonical:?} in:\n{text}"
        );
    }
    assert!(!text.contains("32th") && !text.contains("21th"), "{text}");
    let reopened = oc_dsl::parse(&text).expect("rewritten ordinal durations parse");
    assert_eq!(reopened, project);
    assert_eq!(
        oc_dsl::serialize(&reopened),
        text,
        "second format is byte-stable"
    );
}

#[test]
fn decimal_musical_coefficients_follow_syn_32() {
    let clean = note_project(
        "    @1.5q D4 q\n    @0.25q E4 q\n    @5.25 F4 q\n    D4 1.5q\n    @0.00001s G4 q\n    @0.125q A4 q\n",
    );
    let (project, warnings) = parse_with_warnings(&clean).expect("valid decimal forms parse");
    assert!(warnings.is_empty(), "clean forms warn: {warnings:?}");
    let events = &project.tracks[0].phrases[0].events;
    let exact = |index: usize| {
        events[index]
            .position
            .as_ref()
            .unwrap()
            .exact()
            .unwrap()
            .musical
    };
    assert_eq!(exact(0), Rational::new(3, 2).unwrap());
    assert_eq!(exact(1), Rational::new(1, 4).unwrap());
    assert_eq!(exact(2), Rational::new(21, 4).unwrap());
    assert_eq!(
        events[3].duration.exact_quarters(),
        Rational::new(3, 2).unwrap()
    );
    assert_eq!(
        events[4]
            .position
            .as_ref()
            .unwrap()
            .time_terms()
            .unwrap()
            .to_plain_string(),
        "0.00001"
    );
    assert_eq!(exact(5), Rational::new(1, 8).unwrap());
    let text = oc_dsl::serialize(&project);
    for authored in ["@1.5q ", "@0.25q ", "@5.25 ", "D4 1.5q", "@0.00001s "] {
        assert!(text.contains(authored), "missing {authored:?} in:\n{text}");
    }
    let reopened = oc_dsl::parse(&text).expect("decimal round trip parses");
    assert_eq!(reopened, project);
    assert_eq!(oc_dsl::serialize(&reopened), text);

    for (bad, value, kind) in [
        (
            "@0.005q",
            Rational::new(1, 200).unwrap(),
            ParseWarningKind::DecimalCoefficient,
        ),
        (
            "@0.00001q",
            Rational::new(1, 100000).unwrap(),
            ParseWarningKind::DecimalCoefficient,
        ),
        (
            "@1.2345q",
            Rational::new(2469, 2000).unwrap(),
            ParseWarningKind::DecimalCoefficient,
        ),
        (
            "@100.12345q",
            Rational::new(2_002_469, 20_000).unwrap(),
            ParseWarningKind::DecimalCoefficient,
        ),
        (
            "@1.23456",
            Rational::new(3858, 3125).unwrap(),
            ParseWarningKind::BareDecimal,
        ),
        (
            "@1/129q",
            Rational::new(1, 129).unwrap(),
            ParseWarningKind::UnitDenominator,
        ),
    ] {
        let source = note_project(&format!("    {bad} D4 q\n"));
        let (project, warnings) = parse_with_warnings(&source).expect("authoring form parses");
        assert_eq!(warnings.len(), 1, "{bad}: {warnings:?}");
        let warning = &warnings[0];
        assert_eq!(warning.kind, kind, "{bad}");
        assert!(
            warning.hint.contains("a/bq") && warning.hint.contains("time term"),
            "{bad}: {:?}",
            warning.hint
        );
        assert_eq!(
            warning.span.text(&source),
            Some(bad.trim_start_matches('@'))
        );
        assert_eq!(
            project.tracks[0].phrases[0].events[0]
                .position
                .as_ref()
                .unwrap()
                .exact()
                .unwrap()
                .musical,
            value,
            "{bad} parses exactly"
        );
        // Plain parse keeps its signature and does not fail on authoring limits.
        oc_dsl::parse(&source).expect("plain parse accepts authoring form");
    }
    let hard = syntax_error(&note_project("    @1/1000001q D4 q\n"));
    assert_eq!(hard.0, 5);
    assert!(hard.1 > 4);
    assert!(
        hard.2.contains("denominators are limited to 1000000"),
        "{}",
        hard.2
    );
    let large = syntax_error(&note_project("    @1000000.1q D4 q\n"));
    assert!(
        large.2.contains("coefficients are limited to 1000000"),
        "{}",
        large.2
    );

    let bare_unbounded = oc_dsl::parse(&note_project("    @0.005 D4 q\n"))
        .expect("lone bare decimal parses despite the authoring warning");
    assert_eq!(
        bare_unbounded.tracks[0].phrases[0].events[0]
            .position
            .as_ref()
            .unwrap()
            .exact()
            .unwrap()
            .musical,
        Rational::new(1, 200).unwrap()
    );
    let millis = oc_dsl::parse(&note_project("    @0.00001ms D4 q\n"))
        .expect("milliseconds keep exact decimals");
    assert_eq!(
        millis.tracks[0].phrases[0].events[0]
            .position
            .as_ref()
            .unwrap()
            .time_terms()
            .unwrap()
            .to_plain_string(),
        "0.00000001"
    );
    let (duration, warnings) = parse_with_warnings(&note_project("    D4 0.005q\n"))
        .expect("decimal duration parses with warning");
    assert_eq!(warnings.len(), 1);
    assert_eq!(warnings[0].kind, ParseWarningKind::DecimalCoefficient);
    assert!(warnings[0].hint.contains("a/bq"));
    assert_eq!(
        duration.tracks[0].phrases[0].events[0]
            .duration
            .exact_quarters(),
        Rational::new(1, 200).unwrap()
    );
}

#[test]
fn generated_positions_and_automation_clips_round_trip_cleanly() {
    let source = note_project("    D4 q\n    E4 q\n    F4 q\n");
    let mut project = oc_dsl::parse(&source).unwrap();
    let note_487 = Position::from_quarters(Rational::new(487, 997).unwrap());
    let note_41 = Position::from_quarters(Rational::new(41, 160).unwrap());
    {
        let events = &mut project.tracks[0].phrases[0].events;
        events[0].start_beat = Rational::new(487, 997).unwrap().to_f64();
        events[0].explicit_position = true;
        events[0].position = Some(Box::new(note_487));
        events[1].start_beat = Rational::new(41, 160).unwrap().to_f64();
        events[1].explicit_position = true;
        events[1].position = Some(Box::new(note_41));
        events[2].start_beat = 0.123456789;
        events[2].explicit_position = true;
        events[2].position = None;
    }
    project.properties.tempo_map.push(TempoPoint {
        position: Position::anchored_quarters(1, 3, Rational::new(41, 160).unwrap()),
        offset_quarters: 0.0,
        bpm: 90.0,
    });
    let mut lane = AutomationLane {
        param: "gain.factor".into(),
        ppq: 0,
        ..Default::default()
    };
    lane.time_range = Some(oc_dsl::ast::TimeRange {
        start: Position::from_seconds(ExactDecimal::parse_decimal("1.25").unwrap()),
        end: Position::anchored_time_offset(1, 2, ExactDecimal::parse_decimal("0.01").unwrap()),
    });
    lane.points.push(AutomationPoint {
        position: Position::from_seconds(ExactDecimal::parse_decimal("0.5").unwrap()),
        value: oc_dsl::ast::ParamValue::Number(0.5),
        curve: Curve::Linear,
        tension: None,
        curvature: None,
    });
    project.tracks[0].set_automation_lanes(vec![lane]);
    let text = oc_dsl::serialize(&project);
    for expected in [
        "@487/997q",
        "@41/160q",
        "1:3+41/160q",
        "1.25s",
        "1:2+10ms",
        "500ms",
    ] {
        assert!(text.contains(expected), "missing {expected:?} in:\n{text}");
    }
    assert!(!text.contains("4884653961885657"), "{text}");
    assert!(!text.contains("0.123456789"), "{text}");
    let (reopened, warnings) = parse_with_warnings(&text).expect("generated text reopens");
    assert!(warnings.is_empty(), "generated text warned: {warnings:?}");
    assert_eq!(
        oc_dsl::serialize(&reopened),
        text,
        "second format is byte-stable"
    );
    let events = &reopened.tracks[0].phrases[0].events;
    assert_eq!(events[0].start_beat, 487.0 / 997.0);
    assert_eq!(events[1].start_beat, 41.0 / 160.0);
    assert!((events[2].start_beat - 0.123456789).abs() <= 1e-6);
    let tempo = &reopened.properties.tempo_map[0];
    assert_eq!(
        tempo
            .position
            .resolve_musical_exact(Some(&reopened.properties))
            .unwrap(),
        Rational::new(2 * 160 + 41, 160).unwrap()
    );
    assert_eq!(tempo.bpm, 90.0);
    let lane = reopened.tracks[0].automation().next().unwrap();
    let range = lane.time_range.as_ref().unwrap();
    assert_eq!(range.start.time_terms().unwrap().to_plain_string(), "1.25");
    assert_eq!(range.end.time_terms().unwrap().to_plain_string(), "0.01");
    assert_eq!(range.end.bar, 1);
    assert_eq!(range.end.beat, 2);
    assert_eq!(
        lane.points[0]
            .position
            .time_terms()
            .unwrap()
            .to_plain_string(),
        "0.5"
    );
}

#[test]
fn parse_warnings_are_located_and_only_authoring_limits_warn() {
    let source = note_project("    @0.005q D4 q\n    @1.23456 E4 q\n    @1/129q F4 q\n");
    let (project, warnings) = parse_with_warnings(&source).unwrap();
    assert_eq!(project.tracks[0].phrases[0].events.len(), 3);
    assert_eq!(warnings.len(), 3);
    for warning in &warnings {
        assert!(!warning.span.text(&source).unwrap().is_empty());
        assert!(!warning.hint.is_empty());
    }
    assert_eq!(warnings[0].kind, ParseWarningKind::DecimalCoefficient);
    assert_eq!(warnings[1].kind, ParseWarningKind::BareDecimal);
    assert_eq!(warnings[2].kind, ParseWarningKind::UnitDenominator);
    assert_eq!(warnings[2].span.text(&source), Some("1/129q"));
    let (_, range_warnings) = position::parse_position_range_with_warnings("1/129q", None).unwrap();
    assert_eq!(range_warnings.len(), 1);
}

#[test]
fn decimal_unit_warning_suggestions_preserve_unit_and_round_trip() {
    // End-to-end T1.1/T1.4/T1.5 coverage across authored parser, formatter,
    // diagnostics, and agent edit validation with non-ASCII owners and comments.
    let source = "@project \"测试\"\n  tempo: 120\n// keep top comment\n@preset p | source: builtin, plugin: \"builtin.open_synth\"\n@track \"主唱\"\n  @clip \"乐段\" [0 - 4] | step: 0.014w\n    - \"音色\" | preset: p\n      @1q+0.014h C4 0.014h. // keep note comment\n";
    let parsed = oc_dsl::authored::parse_document(source).expect("parses");
    let snapshot_before = parsed.project.clone();
    let report = oc_dsl::authored::validation::diagnostics(&parsed);
    assert!(report.findings.is_empty(), "{:?}", report.findings);
    assert_eq!(report.hints.len(), 3, "{:?}", report.hints);
    assert_eq!(report.hints[0].span.text(source), Some("0.014w"));
    assert!(report.hints[0].hint.contains("7/125q"));
    assert!(!report.hints[0].hint.contains("still warns"));
    assert_eq!(report.hints[1].span.text(source), Some("0.014h"));
    assert!(report.hints[1].hint.contains("7/250q"));
    assert!(report.hints[1].hint.contains("still warns"));
    assert_eq!(report.hints[2].span.text(source), Some("0.014h."));
    assert!(report.hints[2].hint.contains("21/500q"));
    assert!(report.hints[2].hint.contains("still warns"));
    // Reading diagnostics leaves the parsed project untouched.
    assert_eq!(parsed.project, snapshot_before);

    // Formatting preserves comments, authored position spelling, and exact
    // resolved rational values for step and duration.
    let formatted =
        oc_dsl::authored::format_preserving_comments(source, Default::default()).expect("formats");
    assert!(formatted.contains("// keep top comment"), "{formatted}");
    assert!(formatted.contains("// keep note comment"), "{formatted}");
    assert!(formatted.contains("step: 7/125q"), "{formatted}");
    assert!(formatted.contains("@1q+0.014h"), "{formatted}");
    assert!(formatted.contains("21/500q"), "{formatted}");

    // Applying exact replacements to the flagged spans preserves semantic
    // positions/durations and drops the warning for 7/125q.
    let mut exact_rewritten = source.to_string();
    let replacements = ["7/125q", "7/250q", "21/500q"];
    for (hint, repl) in report.hints.iter().zip(replacements).rev() {
        exact_rewritten.replace_range(hint.span.start()..hint.span.end(), repl);
    }
    let reparsed = oc_dsl::authored::parse_document(&exact_rewritten).expect("reparses");
    assert_eq!(
        reparsed.project.tracks[0].placements[0].id,
        parsed.project.tracks[0].placements[0].id
    );
    let lowered_orig = parsed.project.lower().expect("lowers");
    let lowered_exact = reparsed.project.lower().expect("lowers");
    assert_eq!(
        lowered_exact.tracks[0].phrases[0].events[0].start_beat,
        lowered_orig.tracks[0].phrases[0].events[0].start_beat
    );
    assert_eq!(
        lowered_exact.tracks[0].phrases[0].events[0]
            .duration
            .exact_quarters(),
        lowered_orig.tracks[0].phrases[0].events[0]
            .duration
            .exact_quarters()
    );
    // 7/125q no longer warns; only the two >128 exact denominators warn.
    assert_eq!(reparsed.warnings.len(), 2, "{:?}", reparsed.warnings);
    assert!(
        reparsed
            .warnings
            .iter()
            .all(|w| w.kind == ParseWarningKind::UnitDenominator)
    );

    // Agent validator reports the exact line, character column (after non-ASCII
    // owner), and unit-preserving hints without mutating the base project.
    let base = oc_dsl::parse("@project \"测试\"\n  tempo: 120\n").unwrap();
    let base_before = base.clone();
    let edit_source = "@project \"测试\"\n  tempo: 120\n@track \"主唱\" | instrument: piano/acoustic_grand\n  @phrase \"乐段\" [0.014h - 5:1]\n    @1q+0.014h C4 0.014w\n";
    let result = oc_dsl::ai::validate_edit(
        &oc_dsl::ai::AiEdit {
            new_dsl: edit_source.to_string(),
            target_path: "project".to_string(),
            explanation: None,
        },
        &base,
    );
    assert!(result.valid, "{:?}", result.errors);
    assert_eq!(base, base_before);
    assert_eq!(result.warnings.len(), 3, "{:?}", result.warnings);
    assert!(
        result.warnings[0].contains("column 17:") && result.warnings[0].contains("7/250q"),
        "{:?}",
        result.warnings
    );
    assert!(
        result.warnings[1].contains("column 9:") && result.warnings[1].contains("7/250q"),
        "{:?}",
        result.warnings
    );
    assert!(
        result.warnings[2].contains("column 19:") && result.warnings[2].contains("7/125q"),
        "{:?}",
        result.warnings
    );
}

#[test]
fn serializer_bounds_tiny_floats_and_keeps_authoring_warning_spellings() {
    let mut project = oc_dsl::parse(&note_project("    D4 q\n")).unwrap();
    let event = &mut project.tracks[0].phrases[0].events[0];
    event.position = None;
    event.explicit_position = true;
    event.start_beat = 1e-20;
    let text = oc_dsl::serialize(&project);
    assert!(text.contains("    @0 D4 q"), "{text}");
    let (reopened, warnings) = parse_with_warnings(&text).unwrap();
    assert!(warnings.is_empty(), "{warnings:?}");
    assert_eq!(reopened.tracks[0].phrases[0].events[0].start_beat, 0.0);

    let warned = oc_dsl::parse(&note_project("    @5.25000 D4 q\n")).unwrap();
    let warned_text = oc_dsl::serialize(&warned);
    assert!(warned_text.contains("@5.25000 "), "{warned_text}");
    let (_, warnings) = parse_with_warnings(&warned_text).unwrap();
    assert_eq!(warnings.len(), 1);
    assert_eq!(warnings[0].kind, ParseWarningKind::BareDecimal);

    let zero = oc_dsl::parse(&note_project("    @0.0 D4 q\n")).unwrap();
    assert!(oc_dsl::serialize(&zero).contains("@0 "));
}

#[test]
fn spaces_in_a_point_position_use_the_no_spaces_diagnostic() {
    for form in ["5q + 8th", "5q+ 8th", "5q +8th"] {
        let (line, col, message) = syntax_error(&note_project(&format!("    @{form} D4 q\n")));
        assert_eq!(line, 5, "{form}: {message}");
        assert!(col > 4, "{form}: {col}");
        assert!(message.contains("contains no spaces"), "{form}: {message}");
        assert!(message.contains("write `@5q+8th`"), "{form}: {message}");
    }
    let ok = oc_dsl::parse(&note_project("    @5q D4 8th\n")).expect("no false space error");
    assert_eq!(ok.tracks[0].phrases[0].events.len(), 1);
}

#[test]
fn old_third_component_text_is_gone_from_position_messages_and_timing() {
    let legacy = Position::new(1, 1, 5);
    let message = legacy
        .resolve_musical_exact(None)
        .expect_err("legacy out-of-range residual is refused");
    assert!(!message.contains("subdivision 0..3"), "{message}");
    assert!(!message.contains("1:1:5"), "{message}");

    let clock = oc_dsl::timing::ProjectClock::new(&ProjectProperties::default()).unwrap();
    let message = clock
        .quarter_notes_at(&Position::new(1, 1, 5))
        .expect_err("legacy out-of-range residual is refused by the clock");
    assert!(!message.contains("subdivision 0..3"), "{message}");
    assert!(!message.contains("1:1:5"), "{message}");
}

#[test]
fn anchor_bounds_follow_the_meter_map_at_that_bar() {
    let base = "@project\n  tempo: 120\n  time_signature: 4/4\n    @3:1 7/8\n";

    let accepted = oc_dsl::parse(&format!("{base}@marker seven_eight @3:7\n"))
        .expect("bar 3 follows the mapped 7/8 meter");
    assert_eq!(
        accepted.markers[0]
            .position
            .resolve_musical_exact(Some(&accepted.properties))
            .unwrap(),
        Rational::from_i128(11)
    );
    let accepted_earlier = oc_dsl::parse(&format!("{base}@marker earlier @2:4\n"))
        .expect("bar 2 still follows the base 4/4 meter");
    assert_eq!(
        accepted_earlier.markers[0]
            .position
            .resolve_musical_exact(Some(&accepted_earlier.properties))
            .unwrap(),
        Rational::from_i128(7)
    );

    let (line, _, message) = syntax_error(&format!("{base}@marker bad @3:8\n"));
    assert_eq!(line, 5, "{message}");
    assert!(
        message.contains("beat 8") && message.contains("7/8") && message.contains("at bar 3"),
        "{message}"
    );
    let (line, _, message) = syntax_error(&format!("{base}@marker earlier_bad @2:5\n"));
    assert_eq!(line, 5, "{message}");
    assert!(
        message.contains("beat 5") && message.contains("4/4") && message.contains("at bar 2"),
        "{message}"
    );
    let (line, _, message) = syntax_error(&format!("{base}@marker after_bad @3:0\n"));
    assert_eq!(line, 5, "{message}");
    assert!(
        message.contains("beat 0") && message.contains("7/8"),
        "{message}"
    );
}

#[test]
fn clip_time_terms_keep_seconds_across_placement_tempos() {
    let fast = oc_dsl::parse(&tempo_project(120, "4q+20ms")).expect("120bpm clip parses");
    let slow = oc_dsl::parse(&tempo_project(60, "4q+20ms")).expect("60bpm clip parses");
    let fast_event = &fast.tracks[0].phrases[0].events[0];
    let slow_event = &slow.tracks[0].phrases[0].events[0];
    assert!((fast_event.start_beat - 4.04).abs() < 1e-12);
    assert!((slow_event.start_beat - 4.02).abs() < 1e-12);
    let fast_position = fast_event.position.as_ref().unwrap();
    let slow_position = slow_event.position.as_ref().unwrap();
    assert_eq!(
        fast_position.time_terms().unwrap().to_plain_string(),
        "0.02"
    );
    assert_eq!(
        slow_position.time_terms().unwrap().to_plain_string(),
        "0.02"
    );
    assert_eq!(
        fast_position
            .resolve_clip_seconds(None, Rational::from_i128(120))
            .unwrap(),
        Rational::new(202, 100).unwrap()
    );
    assert_eq!(
        slow_position
            .resolve_clip_seconds(None, Rational::from_i128(60))
            .unwrap(),
        Rational::new(402, 100).unwrap()
    );

    let placement = "@project\n  tempo: 120\n@section intro [1:1 - 1:1+250ms]\n";
    let project = oc_dsl::parse(placement).expect("placement range with time parses");
    let section = &project.sections[0];
    let clock = oc_dsl::timing::ProjectClock::new(&project.properties).unwrap();
    assert!((clock.quarter_notes_at(&section.time_range.end).unwrap() - 0.5).abs() < 1e-12);
    assert_eq!(section.time_range.end.authored_text(), Some("1:1+250ms"));
    let text = oc_dsl::serialize(&project);
    assert!(text.contains("[1:1 - 1:1+250ms]"), "{text}");
    let reopened = oc_dsl::parse(&text).unwrap();
    assert_eq!(reopened, project);
    assert_eq!(oc_dsl::serialize(&reopened), text);
}

#[test]
fn ranges_resolve_and_refuse_spaces_inside_expressions() {
    let source = "@project\n  tempo: 120\n@section whole [17:1-8th - 18:1]\n";
    let project = oc_dsl::parse(source).expect("range with inner minus parses");
    let range = &project.sections[0].time_range;
    assert_eq!(
        range
            .start
            .resolve_musical_exact(Some(&project.properties))
            .unwrap(),
        Rational::new(127, 2).unwrap()
    );
    assert_eq!(
        range
            .end
            .resolve_musical_exact(Some(&project.properties))
            .unwrap(),
        Rational::from_i128(68)
    );
    let text = oc_dsl::serialize(&project);
    assert!(text.contains("[17:1-8th - 18:1]"), "{text}");
    assert_eq!(
        oc_dsl::parse(&text).unwrap().sections[0]
            .time_range
            .start
            .resolve_musical_exact(Some(&project.properties))
            .unwrap(),
        Rational::new(127, 2).unwrap()
    );
    for bad in [
        "[17:1 - 8th - 18:1]",
        "[17:1 -8th - 18:1]",
        "[17:1+ 8th - 18:1]",
    ] {
        let source = format!("@project\n@section bad {bad}\n");
        let (_, _, message) = syntax_error(&source);
        assert!(message.contains("contains no spaces"), "{bad}: {message}");
    }
}

#[test]
fn source_time_context_takes_seconds_only() {
    let seconds = position::parse_source_time("2.5s").expect("seconds source time");
    assert_eq!(seconds.time_terms().unwrap().to_plain_string(), "2.5");
    let millis = position::parse_source_time("250ms").expect("milliseconds source time");
    assert_eq!(millis.time_terms().unwrap().to_plain_string(), "0.25");
    let refused = [
        ("1q", "seconds or milliseconds only"),
        ("1:1", "seconds or milliseconds only"),
        ("2.5", "write `2.5s`"),
        ("-1s", "negative"),
        ("32th", "seconds or milliseconds only"),
        ("5+8th", "write `5q+8th`"),
    ];
    for (form, hint) in refused {
        let error = position::parse_source_time(form).expect_err(form);
        let message = error.to_string();
        assert!(
            message.contains(hint),
            "{form}: {message:?} does not carry hint {hint:?}"
        );
    }
}

#[test]
fn duration_slot_accepts_the_shared_vocabulary_and_refuses_bare_integers() {
    let source = note_project(
        "    D4 12th\n    D4 q3:2\n    D4 q~8th\n    D4 w/3\n    D4 3*8th\n    D4 1/4\n    D4 2w\n    D4 3/8th\n    D4 1.5q\n    D4 0.25q\n",
    );
    let project = oc_dsl::parse(&source).expect("duration vocabulary parses");
    let events = &project.tracks[0].phrases[0].events;
    let quarters: Vec<Rational> = events
        .iter()
        .map(|event| event.duration.exact_quarters())
        .collect();
    assert_eq!(quarters[0], Rational::new(1, 3).unwrap());
    assert_eq!(quarters[1], Rational::new(2, 3).unwrap());
    assert_eq!(quarters[2], Rational::new(3, 2).unwrap());
    assert_eq!(quarters[3], Rational::new(4, 3).unwrap());
    assert_eq!(quarters[4], Rational::new(3, 2).unwrap());
    assert_eq!(quarters[5], Rational::from_i128(1));
    assert_eq!(quarters[6], Rational::from_i128(8));
    assert_eq!(quarters[7], Rational::new(3, 16).unwrap());
    assert_eq!(quarters[8], Rational::new(3, 2).unwrap());
    assert_eq!(quarters[9], Rational::new(1, 4).unwrap());
    let text = oc_dsl::serialize(&project);
    assert!(
        text.contains("12th") && text.contains("w/3") && text.contains("3/16q"),
        "{text}"
    );
    let reopened = oc_dsl::parse(&text).expect("serialized durations parse");
    assert_eq!(reopened, project);
    assert_eq!(oc_dsl::serialize(&reopened), text);

    let (line, col, message) = syntax_error(&note_project("    D4 1\n"));
    assert_eq!(line, 5);
    assert!(col > 6);
    assert!(message.contains("write `w` or `4q`"), "{message}");
    let thirty = oc_dsl::parse(&note_project("    D4 32th\n")).expect("32th is accepted as 32nd");
    assert_eq!(
        thirty.tracks[0].phrases[0].events[0]
            .duration
            .exact_quarters(),
        Rational::new(1, 8).unwrap()
    );
    assert!(oc_dsl::serialize(&thirty).contains("D4 32nd"));
    let reversed = syntax_error(&note_project("    D4 q/0\n")).2;
    assert!(reversed.contains("division by zero"), "{reversed}");
    let (bound_project, bound_warnings) = parse_with_warnings(&note_project("    D4 1/129\n"))
        .expect("authoring denominator warns instead of refusing");
    assert_eq!(
        bound_project.tracks[0].phrases[0].events[0]
            .duration
            .exact_quarters(),
        Rational::new(4, 129).unwrap()
    );
    assert_eq!(bound_warnings.len(), 1);
    assert_eq!(bound_warnings[0].kind, ParseWarningKind::UnitDenominator);
}

#[test]
fn near_miss_units_outside_positions_are_located_errors() {
    let (line, _, message) = syntax_error("@project\n  tempo: 96bpm\n");
    assert_eq!(line, 2);
    assert!(message.contains("write `96`"), "{message}");

    let (line, _, message) =
        syntax_error("@project\n@track t | instrument: synth/pad\n  mix: | vol: -3db\n");
    assert_eq!(line, 3);
    assert!(message.contains("dB"), "{message}");

    let (line, _, message) = syntax_error(
        "@project\n@track t | instrument: synth/pad\n  effects:\n    - dynamic_eq: high_cut_freq=12khz, high_cut_enabled=true\n",
    );
    assert_eq!(line, 4);
    assert!(message.contains("12kHz"), "{message}");
}

#[test]
fn serializer_canonical_forms_for_generated_values() {
    let properties = ProjectProperties::default();
    assert_eq!(
        Position::from_quarters(Rational::new(21, 4).unwrap()).canonical_clip_text(),
        "5.25"
    );
    assert_eq!(
        Position::from_quarters(Rational::new(16, 3).unwrap()).canonical_clip_text(),
        "16/3q"
    );
    assert_eq!(
        Position::from_quarters(Rational::new(267, 4).unwrap())
            .canonical_project_text(Some(&properties)),
        "17:3+3*16th"
    );
    assert_eq!(
        Position::from_quarters(Rational::new(97, 3).unwrap())
            .canonical_project_text(Some(&properties)),
        "9:1+12th"
    );
    assert_eq!(
        Position::from_seconds(ExactDecimal::parse_decimal("2.5").unwrap())
            .canonical_text(PositionContext::SourceTime, None),
        "2.5s"
    );
    assert_eq!(
        Position::from_seconds(ExactDecimal::new(250, 3).unwrap())
            .canonical_text(PositionContext::SourceTime, None),
        "250ms"
    );
}

#[test]
fn resolved_bar_beat_conversion_stays_available() {
    let properties = ProjectProperties::default();
    let legacy = Position::new(9, 1, 2);
    assert_eq!(
        legacy.to_resolved_bar_beat(Some(&properties)).unwrap(),
        Position::new(9, 1, 2)
    );
    let on_grid = Position::from_quarters(Rational::from_i128(4));
    assert_eq!(
        on_grid.to_resolved_bar_beat(Some(&properties)).unwrap(),
        Position::new(2, 1, 0)
    );
    let off_grid = Position::from_quarters(Rational::new(1, 3).unwrap());
    assert!(off_grid.to_resolved_bar_beat(Some(&properties)).is_err());
}

#[test]
fn malformed_effect_values_ending_in_a_sign_do_not_panic() {
    for value in ["-", "+", "1+", "1-"] {
        let source = format!(
            "@project\n@track t | instrument: synth/keys\n  effects:\n    - gain: factor={value}\n"
        );
        let _ = oc_dsl::parse(&source);
    }
}

#[test]
fn unit_division_preserves_duration_coefficients_dots_and_positions() {
    let source =
        note_project("    @q./3 A4 q\n    D4 2q/2\n    E4 w./3\n    F4 32th/2\n    G4 1/129q/2\n");
    let (project, warnings) = parse_with_warnings(&source).unwrap();
    let events = &project.tracks[0].phrases[0].events;
    assert_eq!(
        events[0]
            .position
            .as_ref()
            .unwrap()
            .exact()
            .unwrap()
            .musical,
        Rational::new(1, 2).unwrap()
    );
    assert_eq!(
        events[1].duration.exact_quarters(),
        Rational::new(1, 1).unwrap()
    );
    assert_eq!(
        events[2].duration.exact_quarters(),
        Rational::new(2, 1).unwrap()
    );
    assert_eq!(
        events[3].duration.exact_quarters(),
        Rational::new(1, 16).unwrap()
    );
    assert_eq!(
        events[4].duration.exact_quarters(),
        Rational::new(1, 258).unwrap()
    );
    assert_eq!(warnings.len(), 1, "{warnings:?}");
    assert_eq!(warnings[0].kind, ParseWarningKind::UnitDenominator);
    let text = oc_dsl::serialize(&project);
    assert!(text.contains("@q./3 A4"), "{text}");
    assert!(text.contains("2q/2"), "{text}");
    assert!(text.contains("w./3"), "{text}");
    assert!(text.contains("32nd/2"), "{text}");
    assert!(text.contains("1/129q/2"), "{text}");
    let (reopened, reopened_warnings) = parse_with_warnings(&text).unwrap();
    assert_eq!(reopened, project);
    assert_eq!(reopened_warnings.len(), 1);
}

#[test]
fn header_property_order_does_not_reject_widened_meter_positions() {
    let source = "@project\n  tempo: 120\n    @3:4 90\n  time_signature: 3/4\n    @2:1 4/4\n@track t | instrument: piano/acoustic_grand\n  @phrase p [1:1 - 4:1]\n    C4 q\n";
    let project = oc_dsl::parse(source).expect("tempo map resolves against the full meter map");
    assert_eq!(project.properties.tempo_map[0].position.bar, 3);
    let text = oc_dsl::serialize(&project);
    let reopened = oc_dsl::parse(&text).unwrap();
    assert_eq!(reopened, project);
    assert_eq!(oc_dsl::serialize(&reopened), text);
}

#[test]
fn meter_changes_must_stay_on_bar_boundaries() {
    for bad in ["1:1+8th", "4q"] {
        let source = format!(
            "@project\n  time_signature: 4/4\n    @{bad} 3/4\n@track t | instrument: piano/acoustic_grand\n"
        );
        let project = oc_dsl::parse(&source).unwrap();
        assert!(
            oc_dsl::timing::ProjectClock::new(&project.properties).is_err(),
            "{bad}"
        );
        let errors = oc_dsl::validator::validate(&project).unwrap_err();
        assert!(
            errors
                .iter()
                .any(|error| format!("{error:?}").contains("bar boundary")),
            "{bad}: {errors:?}"
        );
    }
}

#[test]
fn serializer_uses_new_start_beat_when_an_exact_position_is_stale() {
    let mut project = oc_dsl::parse(&note_project("    @1.5 D4 q\n")).unwrap();
    project.tracks[0].phrases[0].events[0].start_beat = 3.0;
    let text = oc_dsl::serialize(&project);
    assert!(text.contains("    @3 D4 q"), "{text}");
    let reopened = oc_dsl::parse(&text).unwrap();
    assert_eq!(reopened.tracks[0].phrases[0].events[0].start_beat, 3.0);
}

#[test]
fn mixed_time_positions_use_the_clock_and_placement_tempo() {
    let project = oc_dsl::parse(
        "@project\n  tempo: 120\n    @2:1 60\n  time_signature: 4/4\n@track t | instrument: piano/acoustic_grand\n  @phrase p [2:1 - 3:1]\n    @1q-750ms C4 q\n",
    )
    .unwrap();
    let event = &project.tracks[0].phrases[0].events[0];
    assert!(
        (event.start_beat - 0.25).abs() < 1e-9,
        "{}",
        event.start_beat
    );
    let negative_musical = oc_dsl::position::parse_position(
        "-1q+5s",
        oc_dsl::position::PositionContext::Project,
        None,
    )
    .unwrap();
    let clock =
        oc_dsl::timing::ProjectClock::new(&oc_dsl::ast::ProjectProperties::default()).unwrap();
    assert_eq!(clock.quarter_notes_at(&negative_musical).unwrap(), 9.0);
    assert!(clock.quarter_notes_at_ppq(&negative_musical, 0).is_err());
}

#[test]
fn automation_clip_ranges_need_both_ends() {
    let single = "@project\n@track t | instrument: synth/keys\n  effects:\n    - gain: factor=1\n  automation: gain.factor [3:1] {3:1=1}\n";
    let error = oc_dsl::parse(single).unwrap_err();
    assert!(
        error.to_string().contains("both a start and an end"),
        "{error}"
    );
    let pair = "@project\n@track t | instrument: synth/keys\n  effects:\n    - gain: factor=1\n  automation: gain.factor [3:1 - 4:1] {3:1=1}\n";
    oc_dsl::parse(pair).expect("two-ended automation clip parses");
}
