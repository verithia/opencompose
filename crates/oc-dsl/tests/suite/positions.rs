//! Positions, units and durations: the four authored forms, exact values,
//! context rules, bounded refusals and round-trip stability.

use oc_dsl::ast::ProjectProperties;
use oc_dsl::error::ParseError;
use oc_dsl::position::{self, Position, PositionContext};
use oc_dsl::units::{ExactDecimal, Rational};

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
            "@project\n  tempo: 120\n  time_signature: {meter}\n@marker point at {position}\n"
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

    let third = syntax_error("@project\n@marker bad at 1:2:3\n").2;
    assert!(third.contains("1:2+3*16th"), "{third}");
    let zero_third = syntax_error("@project\n@marker bad at 1:2:0\n").2;
    assert!(zero_third.contains("write `1:2`"), "{zero_third}");
    assert!(!zero_third.contains("0*16th"), "{zero_third}");
    let decimal = syntax_error("@project\n@marker bad at 1:2.5\n").2;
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
}

#[test]
fn anchors_enforce_bar_and_beat_bounds_in_project_contexts() {
    let cases = [
        ("@project\n@section s [1:5 - 2:1]\n", "4/4", "beat 5"),
        (
            "@project\n  time_signature: 6/8\n@marker m at 1:7\n",
            "6/8",
            "beat 7",
        ),
        (
            "@project\n  time_signature: 3/4\n@marker m at 0:1\n",
            "3/4",
            "bar 0",
        ),
        (
            "@project\n  time_signature: 3/4\n@marker m at 1:0\n",
            "3/4",
            "beat 0",
        ),
        (
            "@project\n  time_signature: 6/8\n  tempo_map:\n    1:7 = 120\n",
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
        ("1/129q", "128"),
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
    let source = note_project(
        "    @1.5q D4 q\n    @0.25q E4 q\n    @5.25 F4 q\n    D4 1.5q\n    @0.00001s G4 q\n    @0.125q A4 q\n",
    );
    let project = oc_dsl::parse(&source).expect("valid decimal forms parse");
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

    for bad in ["0.005q", "0.00001q", "1.2345q", "0.06250q"] {
        let (line, col, message) = syntax_error(&note_project(&format!("    @{bad} D4 q\n")));
        assert_eq!(line, 5);
        assert!(col > 4, "{bad}: {col}");
        assert!(
            message.contains("a/bq") && message.contains("time term"),
            "{bad}: {message}"
        );
    }
    let bare = syntax_error(&note_project("    @1.23456 D4 q\n"));
    assert_eq!(bare.0, 5);
    assert!(bare.2.contains("at most 4 decimal places"), "{}", bare.2);
    let bare_unbounded = oc_dsl::parse(&note_project("    @0.005 D4 q\n"))
        .expect("lone bare decimal has no denominator bound");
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
    let duration_bad = syntax_error(&note_project("    D4 0.005q\n"));
    assert_eq!(duration_bad.0, 5);
    assert!(duration_bad.2.contains("a/bq"), "{}", duration_bad.2);
    let duration_long = syntax_error(&note_project("    D4 1.23456q\n"));
    assert!(duration_long.2.contains("a/bq"), "{}", duration_long.2);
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
    let base = "@project\n  tempo: 120\n  time_signature: 4/4\n  time_sig_map:\n    3:1 = 7/8\n";

    let accepted = oc_dsl::parse(&format!("{base}@marker seven_eight at 3:7\n"))
        .expect("bar 3 follows the mapped 7/8 meter");
    assert_eq!(
        accepted.markers[0]
            .position
            .resolve_musical_exact(Some(&accepted.properties))
            .unwrap(),
        Rational::from_i128(11)
    );
    let accepted_earlier = oc_dsl::parse(&format!("{base}@marker earlier at 2:4\n"))
        .expect("bar 2 still follows the base 4/4 meter");
    assert_eq!(
        accepted_earlier.markers[0]
            .position
            .resolve_musical_exact(Some(&accepted_earlier.properties))
            .unwrap(),
        Rational::from_i128(7)
    );

    let (line, _, message) = syntax_error(&format!("{base}@marker bad at 3:8\n"));
    assert_eq!(line, 6, "{message}");
    assert!(
        message.contains("beat 8") && message.contains("7/8") && message.contains("at bar 3"),
        "{message}"
    );
    let (line, _, message) = syntax_error(&format!("{base}@marker earlier_bad at 2:5\n"));
    assert_eq!(line, 6, "{message}");
    assert!(
        message.contains("beat 5") && message.contains("4/4") && message.contains("at bar 2"),
        "{message}"
    );
    let (line, _, message) = syntax_error(&format!("{base}@marker after_bad at 3:0\n"));
    assert_eq!(line, 6, "{message}");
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
    let bound = syntax_error(&note_project("    D4 1/129\n")).2;
    assert!(bound.contains("128"), "{bound}");
}

#[test]
fn near_miss_units_outside_positions_are_located_errors() {
    let (line, _, message) = syntax_error("@project\n  tempo: 96bpm\n");
    assert_eq!(line, 2);
    assert!(message.contains("write `96`"), "{message}");

    let (line, _, message) =
        syntax_error("@project\n@track t | instrument: synth/pad\n  mix: vol=-3db\n");
    assert_eq!(line, 3);
    assert!(message.contains("dB"), "{message}");

    let (line, _, message) = syntax_error(
        "@project\n@track t | instrument: synth/pad\n  effects:\n    - eq: high_cut=12khz\n",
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
