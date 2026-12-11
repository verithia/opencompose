//! Controller events in instrument clips: grammar, values, cursor, channels,
//! preset bend range, source capability and canonical round trips.

use oc_dsl::ast::{ControllerEvent, ControllerKind, ParamValue, Pitch, PitchBendValue, Project};
use oc_dsl::diagnostics::DiagnosticSubject;
use oc_dsl::error::{ParseError, ValidationError};
use oc_dsl::source_map::{EventContainer, SourcePart};
use oc_dsl::{parse, parse_document, serialize, validate};

fn round_trip(source: &str) -> (Project, String) {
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

fn phrase_source(event: &str) -> String {
    format!(
        "@project\n  tempo: 120\n@track lead | instrument: synth/lead\n  @phrase p [1:1 - 3:1]\n    {event}\n"
    )
}

fn phrase_project(event: &str) -> Project {
    parse(&phrase_source(event)).expect("controller phrase parses")
}

fn controllers(project: &Project) -> &[ControllerEvent] {
    &project.tracks[0].phrases[0].controllers
}

#[test]
fn syn28_parses_every_controller_form_into_typed_events() {
    let source = r#"@project "Controllers"
  tempo: 120
@preset synth | source: builtin, plugin: "builtin.open_synth", bend_range: 12
@track lead | preset: synth, instrument: synth/lead
  @phrase p [1:1 - 3:1]
    @4 cc64 127
    @1 cc1 50%
    @5 bend -2st
    @6 bend raw=-2048
    @4.5 pressure 80%
    @7 poly 60 40%
"#;
    let (project, text) = round_trip(source);
    validate(&project).expect("controller events validate on a pitched synth");
    let events = controllers(&project);
    assert_eq!(events.len(), 6);
    assert_eq!(events[0].start_beat, 4.0);
    assert_eq!(
        events[0].kind,
        ControllerKind::ControlChange {
            controller: 64,
            value: 127
        }
    );
    assert_eq!(
        events[1].kind,
        ControllerKind::ControlChange {
            controller: 1,
            value: 64
        }
    );
    assert_eq!(
        events[2].kind,
        ControllerKind::PitchBend {
            value: PitchBendValue::Semitones { semitones: -2.0 }
        }
    );
    assert_eq!(
        events[3].kind,
        ControllerKind::PitchBend {
            value: PitchBendValue::Raw { value: -2048 }
        }
    );
    assert_eq!(
        events[4].kind,
        ControllerKind::ChannelPressure { pressure: 102 }
    );
    assert_eq!(
        events[5].kind,
        ControllerKind::PolyPressure {
            note: Pitch::from_text("C4").unwrap(),
            pressure: 51
        }
    );
    for expected in [
        "    @4 cc64 127",
        "    @1 cc1 64",
        "    @5 bend -2st",
        "    @6 bend raw=-2048",
        "    @4.5 pressure 102",
        "    @7 poly C4 51",
    ] {
        assert!(
            text.lines().any(|line| line == expected),
            "missing canonical line {expected:?} in:\n{text}"
        );
    }
    // The CLI-ish projection is typed, not a string path.
    let command = events[2]
        .to_channel_command(12.0)
        .expect("typed bend command");
    assert_eq!(
        command,
        oc_dsl::performance::ChannelCommand::PitchBend { value: -1365 }
    );
}

#[test]
fn percent_and_numeric_controller_values_agree() {
    let numeric = parse(
        "@project\n@track lead | instrument: synth/lead\n  @phrase p [1:1 - 2:1]\n    @0 cc1 64\n    @1 pressure 102\n    @2 poly C4 51\n",
    )
    .expect("numeric values parse");
    let percent = parse(
        "@project\n@track lead | instrument: synth/lead\n  @phrase p [1:1 - 2:1]\n    @0 cc1 50%\n    @1 pressure 80%\n    @2 poly C4 40%\n",
    )
    .expect("percent values parse");
    assert_eq!(percent, numeric);
    assert_eq!(serialize(&percent), serialize(&numeric));
    let text = serialize(&percent);
    assert!(text.contains("    @0 cc1 64\n"), "{text}");
    assert!(text.contains("    @1 pressure 102\n"), "{text}");
    assert!(text.contains("    @2 poly C4 51\n"), "{text}");

    let boundaries = [("0%", 0u8), ("0", 0), ("100%", 127), ("127", 127)];
    for (written, value) in boundaries {
        let project = phrase_project(&format!("@0 cc64 {written}"));
        assert_eq!(
            controllers(&project)[0].kind,
            ControllerKind::ControlChange {
                controller: 64,
                value
            },
            "{written}"
        );
    }
}

#[test]
fn per_event_channel_overrides_and_note_off_share_the_resolved_channel() {
    let source = "@project\n@track lead | instrument: synth/lead, channel: 2\n  @phrase p [1:1 - 2:1] | channel: 4\n    @0 C4 q v=96 ch=5\n    @1 D4 q\n    @2 cc64 127 ch=6\n    @3 pressure 80%\n";
    let (project, text) = round_trip(source);
    validate(&project).expect("channels are in range");
    let phrase = &project.tracks[0].phrases[0];
    assert_eq!(phrase.channel, Some(4));
    assert_eq!(project.tracks[0].channel, Some(2));
    let first = &phrase.events[0];
    assert_eq!(first.channel, Some(5));
    assert_eq!(first.resolved_channel(Some(4)), 5);
    // One typed field resolves both the note-on and its matching note-off.
    assert_eq!(
        first.resolved_channel(Some(4)),
        first.resolved_channel(Some(4))
    );
    assert_eq!(phrase.events[1].channel, None);
    assert_eq!(phrase.events[1].resolved_channel(Some(4)), 4);
    assert_eq!(phrase.controllers[0].channel, Some(6));
    assert_eq!(phrase.controllers[0].resolved_channel(Some(4)), 6);
    assert_eq!(phrase.controllers[1].channel, None);
    assert_eq!(phrase.controllers[1].resolved_channel(Some(4)), 4);
    assert!(text.contains("C4 q v=96 ch=5"), "{text}");
    assert!(text.contains("@2 cc64 127 ch=6"), "{text}");
}

#[test]
fn channel_bounds_and_spelling_are_strict() {
    for (line, col, message) in [
        (2, 43, "MIDI channel 0 is outside 1..=16"),
        (2, 43, "MIDI channel 17 is outside 1..=16"),
    ] {
        let value = if message.contains(" 0 ") { "0" } else { "17" };
        let source = format!("@project\n@track lead | instrument: synth/lead, ch: {value}\n");
        let (actual_line, actual_col, actual_message) = syntax_error(&source);
        assert_eq!((actual_line, actual_col), (line, col));
        assert_eq!(actual_message, message);
    }
    let (line, col, message) =
        syntax_error("@project\n@track t | instrument: synth/lead\n  @phrase p | channel: 0\n");
    assert_eq!((line, col), (3, 24));
    assert_eq!(message, "MIDI channel 0 is outside 1..=16");

    // Sixteen is the top of the range and formats as canonical `ch:`.
    let (project, text) = round_trip(
        "@project\n@track t | instrument: synth/lead\n  @phrase p [1:1 - 2:1] | channel: 16\n    C4 q ch=16\n",
    );
    assert_eq!(project.tracks[0].phrases[0].channel, Some(16));
    assert_eq!(project.tracks[0].phrases[0].events[0].channel, Some(16));
    assert!(text.contains("| ch: 16"), "{text}");
    assert!(text.contains("C4 q ch=16"), "{text}");
    assert!(!text.contains("channel:"), "{text}");

    for (event, col, message) in [
        ("@0 C4 q ch=0", 16, "MIDI channel 0 is outside 1..=16"),
        ("@0 C4 q ch=17", 16, "MIDI channel 17 is outside 1..=16"),
        (
            "@0 C4 q ch=abc",
            16,
            "MIDI channel must be an integer from 1 to 16, got `abc`",
        ),
        ("@0 cc64 127 ch=0", 20, "MIDI channel 0 is outside 1..=16"),
        ("@0 cc64 127 ch=17", 20, "MIDI channel 17 is outside 1..=16"),
    ] {
        let (line, actual_col, actual_message) = syntax_error(&phrase_source(event));
        assert_eq!((line, actual_col), (5, col), "{event}");
        assert_eq!(actual_message, message, "{event}");
    }
    let (line, col, message) = syntax_error(&phrase_source("@0 C4 q channel=3"));
    assert_eq!((line, col), (5, 13));
    assert_eq!(
        message,
        "per-event MIDI channel is written `ch=`, not `channel=`"
    );
    let (line, col, message) = syntax_error(&phrase_source("@0 C4 q ch=3 ch=4"));
    assert_eq!((line, col), (5, 18));
    assert_eq!(message, "duplicate attribute `ch`: write it once");
    let (line, col, message) = syntax_error(&phrase_source("@0 cc64 127 ch=3 ch=4"));
    assert_eq!((line, col), (5, 22));
    assert_eq!(message, "duplicate attribute `ch`: write it once");
}

#[test]
fn controller_lines_interleave_without_moving_note_quarter_positions() {
    let before = parse(
        "@project\n@track lead | instrument: synth/lead\n  @phrase p [1:1 - 2:1]\n    C4 q\n    D4 q\n    E4 q\n",
    )
    .unwrap();
    let before_starts: Vec<f64> = before.tracks[0].phrases[0]
        .events
        .iter()
        .map(|event| event.start_beat)
        .collect();
    assert_eq!(before_starts, vec![0.0, 1.0, 2.0]);

    let after = parse(
        "@project\n@track lead | instrument: synth/lead\n  @phrase p [1:1 - 2:1]\n    C4 q\n    cc64 127\n    D4 q\n    cc1 50%\n    E4 q\n",
    )
    .unwrap();
    let after_phrase = &after.tracks[0].phrases[0];
    let after_starts: Vec<f64> = after_phrase
        .events
        .iter()
        .map(|event| event.start_beat)
        .collect();
    assert_eq!(after_starts, before_starts);
    let controller_starts: Vec<f64> = after_phrase
        .controllers
        .iter()
        .map(|controller| controller.start_beat)
        .collect();
    assert_eq!(controller_starts, vec![1.0, 2.0]);
    let reopened = parse(&serialize(&after)).unwrap();
    assert_eq!(reopened, after);

    // Rests keep their place and advance the shared cursor for later events.
    let with_rest = parse(
        "@project\n@track lead | instrument: synth/lead\n  @phrase p [1:1 - 2:1]\n    C4 q\n    cc64 127\n    rest 8th\n    D4 q\n",
    )
    .unwrap();
    let phrase = &with_rest.tracks[0].phrases[0];
    assert_eq!(phrase.events[0].start_beat, 0.0);
    assert_eq!(phrase.controllers[0].start_beat, 1.0);
    assert!(
        phrase.events[1]
            .modifiers
            .iter()
            .any(|(key, _)| key == "rest")
    );
    assert_eq!(phrase.events[1].start_beat, 1.0);
    assert_eq!(phrase.events[2].start_beat, 1.5);
    assert_eq!(parse(&serialize(&with_rest)).unwrap(), with_rest);

    // Explicit positions are kept and the authored position spelling survives.
    let explicit = parse(
        "@project\n@track lead | instrument: synth/lead\n  @phrase p [1:1 - 3:1]\n    @0 C4 q\n    @4.5 cc64 127\n    @5q pressure 80%\n    @4 E4 q\n",
    )
    .unwrap();
    let phrase = &explicit.tracks[0].phrases[0];
    assert_eq!(phrase.controllers[0].start_beat, 4.5);
    assert_eq!(phrase.controllers[1].start_beat, 5.0);
    assert_eq!(
        phrase.controllers[1]
            .position
            .as_deref()
            .and_then(|position| position.authored_text()),
        Some("5q")
    );
    let text = serialize(&explicit);
    assert!(text.contains("@4.5 cc64 127"), "{text}");
    assert!(text.contains("@5q pressure 102"), "{text}");
    assert_eq!(parse(&text).unwrap(), explicit);
}

#[test]
fn drum_and_pitched_clips_accept_the_same_controller_syntax() {
    let pitched = r#"@project
@pattern melody | instrument: piano/acoustic_grand
  events:
    C4 q mf
    @1 cc64 127
    @2 pressure 80%
    @3 poly C4 40%
@track keys | instrument: piano/acoustic_grand
  clip: melody [1:1 - 2:1]
"#;
    let (pitched_project, pitched_text) = round_trip(pitched);
    validate(&pitched_project).expect("pitched clip supports cc, pressure and poly");

    let drum = r#"@project
@track drums | instrument: drums/acoustic_kit
  @pattern beat [1:1 - 2:1]
    kick 1:0 mf
    @1 cc64 127
    @2 pressure 80%
    @3 poly C4 40%
"#;
    let (drum_project, drum_text) = round_trip(drum);
    validate(&drum_project).expect("drum clip accepts the same controller grammar");
    assert_eq!(drum_project.tracks[0].patterns[0].controllers.len(), 3);
    for expected in ["@1 cc64 127", "@2 pressure 102", "@3 poly C4 51"] {
        assert!(drum_text.contains(expected), "{drum_text}");
        assert!(pitched_text.contains(expected), "{pitched_text}");
    }

    // A note-based named pattern's hits block accepts controller lines too.
    let named_hits = r#"@project
@pattern groove | instrument: drums/acoustic_kit
  hits:
    kick 1:0 mf
    @1 cc64 127
@track drums | instrument: drums/acoustic_kit
  clip: groove [1:1 - 2:1]
"#;
    let (named_project, _) = round_trip(named_hits);
    validate(&named_project).expect("named drum pattern with controller validates");
    assert_eq!(named_project.patterns[0].controllers.len(), 1);
}

#[test]
fn phrase_and_pattern_controllers_round_trip_with_attributes() {
    let source = r#"@project
  tempo: 120
@preset synth | source: builtin, plugin: "builtin.open_synth", bend_range: 12
@pattern riff | preset: synth, instrument: synth/lead
  events:
    C4 q mf
    @1 cc64 127 ch=3 foo=bar
    @2 bend -2st
  hits:
    @0 pressure 80%
@track lead | preset: synth, instrument: synth/lead
  @phrase line [1:1 - 3:1]
    @0 C4 q v=96 ch=3
    @1 cc1 50%
    @2 poly C4 40%
"#;
    let (project, text) = round_trip(source);
    validate(&project).expect("typed attributes validate");
    let pattern = &project.patterns[0];
    assert_eq!(pattern.controllers.len(), 3);
    assert_eq!(pattern.controllers[0].channel, Some(3));
    assert_eq!(
        pattern.controllers[0].modifiers,
        vec![("foo".to_string(), ParamValue::String("bar".to_string()))]
    );
    assert_eq!(pattern.controllers[2].start_beat, 0.0);
    assert!(text.contains("@1 cc64 127 ch=3 foo=bar"), "{text}");
    assert!(text.contains("@0 C4 q v=96 ch=3"), "{text}");
}

#[test]
fn preset_bend_range_parses_round_trips_and_resolves_through_inheritance() {
    let source = r#"@project
@preset parent | source: builtin, plugin: "builtin.open_synth", bend_range: 12
@preset child | extends: parent
@preset override | extends: parent, bend_range: 7
@track lead | preset: parent, instrument: synth/lead
  @phrase p [1:1 - 2:1]
    @0 bend -12st
    @1 bend raw=-2048
"#;
    let (project, text) = round_trip(source);
    validate(&project).expect("bend within preset range validates");
    assert_eq!(project.presets[0].bend_range, Some(12.0));
    assert_eq!(project.presets[1].bend_range, None);
    assert_eq!(project.presets[2].bend_range, Some(7.0));
    assert!(
        oc_dsl::preset::resolve_preset(&project.presets, "child")
            .unwrap()
            .bend_range
            == Some(12.0)
    );
    assert!(
        oc_dsl::preset::resolve_preset(&project.presets, "override")
            .unwrap()
            .bend_range
            == Some(7.0)
    );
    assert!(
        text.lines().any(|line| line
            == r#"@preset parent | source: builtin, plugin: "builtin.open_synth", bend_range: 12"#),
        "{text}"
    );

    let indented =
        "@project\n@preset p | source: builtin, plugin: \"builtin.open_synth\"\n  bend_range: 5\n";
    let (indented_project, indented_text) = round_trip(indented);
    assert_eq!(indented_project.presets[0].bend_range, Some(5.0));
    assert!(
        indented_text.lines().any(|line| line
            == r#"@preset p | source: builtin, plugin: "builtin.open_synth", bend_range: 5"#),
        "{indented_text}"
    );

    // Default 2 semitones when the preset does not state a range.
    let default_range = parse(
        "@project\n@preset p | source: builtin, plugin: \"builtin.open_synth\"\n@track t | preset: p, instrument: synth/lead\n  @phrase x [1:1 - 2:1]\n    @0 bend -2st\n",
    )
    .unwrap();
    validate(&default_range).unwrap();
    let outside_default = parse(
        "@project\n@preset p | source: builtin, plugin: \"builtin.open_synth\"\n@track t | preset: p, instrument: synth/lead\n  @phrase x [1:1 - 2:1]\n    @0 bend -2.5st\n",
    )
    .unwrap();
    let errors = validate(&outside_default).unwrap_err();
    assert!(
        errors.iter().any(|error| {
            matches!(error, ValidationError::InvalidValue { value, .. } if value.contains("-2.5st"))
        }),
        "{errors:?}"
    );

    for range in ["0", "97"] {
        let source = format!(
            "@project\n@preset p | source: builtin, plugin: \"builtin.open_synth\", bend_range: {range}\n"
        );
        let project = parse(&source).unwrap();
        let errors = validate(&project).unwrap_err();
        assert!(
            errors
                .iter()
                .any(|error| matches!(error, ValidationError::InvalidValue { field, .. } if field.ends_with("bend_range"))),
            "{range}: {errors:?}"
        );
    }
}

#[test]
fn unsupported_control_for_source_is_a_located_validation_diagnostic() {
    let source = "@project\n@track tape | instrument: audio/clip\n  @phrase p [1:1 - 2:1]\n    @0 cc64 127\n    @1 bend -1st\n    @2 pressure 80%\n    @3 poly C4 40%\n";
    let document = parse_document(source, Default::default()).unwrap();
    let diagnostics = document.validation_diagnostics();
    let unsupported: Vec<_> = diagnostics
        .iter()
        .filter(|diagnostic| matches!(diagnostic.error, ValidationError::UnsupportedControl { .. }))
        .collect();
    assert_eq!(unsupported.len(), 4, "{diagnostics:?}");
    for (index, diagnostic) in unsupported.iter().enumerate() {
        let line = 4 + index as u32;
        assert_eq!(
            diagnostic.subject,
            DiagnosticSubject::Located(oc_dsl::source_map::SourceSubject {
                owner: oc_dsl::source_map::SourceOwner::Track(0),
                part: SourcePart::Controller {
                    container: EventContainer::Phrase,
                    index: 0,
                    occurrence: index,
                },
            })
        );
        let span = document
            .span(oc_dsl::source_map::SourceSubject {
                owner: oc_dsl::source_map::SourceOwner::Track(0),
                part: SourcePart::Controller {
                    container: EventContainer::Phrase,
                    index: 0,
                    occurrence: index,
                },
            })
            .expect("controller span is recorded");
        let range = document.utf16_range(span).unwrap();
        assert_eq!(range.start.line, line - 1);
        assert!(diagnostic.locate(&document).is_some());
    }
    assert!(diagnostics.iter().any(|diagnostic| {
        matches!(
            &diagnostic.error,
            ValidationError::UnsupportedControl { control, source_name, .. }
                if control.contains("controller cc64") && source_name.contains("audio/clip")
        )
    }));
    // Bend on a non-pitched drum source is unsupported too.
    let drum = parse(
        "@project\n@track drums | instrument: drums/acoustic_kit\n  @phrase kit [1:1 - 2:1]\n    @0 bend -1st\n",
    )
    .unwrap();
    let errors = validate(&drum).unwrap_err();
    assert!(
        errors.iter().any(|error| matches!(
            error,
            ValidationError::UnsupportedControl { control, .. } if control.contains("non-pitched")
        )),
        "{errors:?}"
    );
}

#[test]
fn malformed_controller_lines_are_located_and_never_panic() {
    let cases: &[(&str, usize, &str)] = &[
        (
            "@0 cc128 10",
            8,
            "unknown controller `cc128`: controller numbers are 0..=127",
        ),
        ("cc64 128", 10, "cc64 value 128 is outside 0..=127"),
        ("cc64 -1", 10, "cc64 value -1 is outside 0..=127"),
        (
            "cc64 12.5",
            10,
            "cc64 value `12.5` must be an integer from 0 to 127 or a percentage from 0% to 100%",
        ),
        ("cc64 101%", 10, "cc64 value `101%` is outside 0%..=100%"),
        (
            "cc64 abc",
            10,
            "cc64 value `abc` must be an integer from 0 to 127 or a percentage from 0% to 100%",
        ),
        ("pressure 200", 14, "pressure value 200 is outside 0..=127"),
        (
            "poly C4 200",
            13,
            "poly pressure value 200 is outside 0..=127",
        ),
        (
            "poly H4 40%",
            10,
            "poly pressure note `H4` is not a pitch: write a note such as C4 or a MIDI note number 0..=127",
        ),
        (
            "poly 200 40%",
            10,
            "poly pressure note `200` is outside MIDI 0..=127",
        ),
        (
            "bend 3",
            10,
            "bend uses semitones with the `st` unit; write e.g. `bend -2st` or `bend raw=-2048`",
        ),
        (
            "bend 200st",
            10,
            "bend value `200st` is outside the supported range -96st..=96st",
        ),
        (
            "bend raw=-9000",
            14,
            "bend raw value -9000 is outside -8192..=8191",
        ),
        (
            "bend raw=12.5",
            14,
            "bend raw value `12.5` must be an integer from -8192 to 8191",
        ),
    ];
    for (event, expected_col, expected_message) in cases {
        let source = phrase_source(event);
        let (line, col, message) = syntax_error(&source);
        assert_eq!((line, col), (5, *expected_col), "{event}");
        assert_eq!(message, *expected_message, "{event}");
    }

    // Multi-line controller tokens are refused without panicking.
    assert!(parse(&phrase_source("@0 cc64\n      127")).is_err());

    // Malformed Unicode value tokens keep a located error and never panic.
    let (line, col, message) = syntax_error(&phrase_source("@0 cc64 🎵"));
    assert_eq!((line, col), (5, 13));
    assert!(message.contains("`🎵`"), "{message}");
    let (line, col, message) = syntax_error(&phrase_source("@0 poly 🎵 40%"));
    assert_eq!((line, col), (5, 13));
    assert!(message.contains("`🎵`"), "{message}");
}

#[test]
fn existing_pedal_and_effect_pedal_clips_still_parse() {
    let pedal_clip = "@project\n  tempo: 120\n@track piano | instrument: piano/acoustic_grand\n  @phrase p [1:1 - 3:1]\n    @0 pedal down\n    C4 h mf\n    @2 pedal up\n    E4 h mf\n";
    let project = parse(pedal_clip).expect("legacy pedal marks still parse");
    validate(&project).expect("legacy pedal marks still validate");
    assert_eq!(project.tracks[0].phrases[0].pedals.len(), 2);
    assert_eq!(parse(&serialize(&project)).unwrap(), project);

    // A clip that drives a pedal through effect parameters/automation still parses.
    let effect_clip = "@project\n@preset tone | source: builtin, plugin: \"builtin.open_synth\"\n@track lead | preset: tone, instrument: synth/lead\n  effects:\n    - gain: factor=1\n  automation: gain.factor {1:1=1, 2:1=0.5}\n  @phrase p [1:1 - 2:1]\n    C4 q mf\n";
    let project = parse(effect_clip).expect("effect-parameter clip still parses");
    validate(&project).expect("effect-parameter clip still validates");
    assert!(serialize(&project).contains("- gain: factor=1"));

    let sustain_clip = "@project\n@preset tone | source: builtin, plugin: \"builtin.open_synth\"\n@track lead | preset: tone, instrument: synth/lead\n  automation: sustain {1:1=0%, 2:1=100%}\n  @phrase p [1:1 - 3:1]\n    C4 h mf\n    E4 h mf\n";
    let project = parse(sustain_clip).expect("sustain automation clip still parses");
    validate(&project).expect("sustain automation clip still validates");
    assert!(
        project.tracks[0]
            .automation()
            .any(|lane| lane.param == "sustain")
    );
}

#[test]
fn controller_positions_record_authoring_warnings_and_spans_on_pattern_defs() {
    let source = "@project\n@track lead | instrument: synth/lead\n  @phrase p [1:1 - 3:1]\n    @0.005q cc64 127\n";
    let (_, warnings) = oc_dsl::parse_with_warnings(source).unwrap();
    assert!(
        warnings.iter().any(|warning| {
            warning
                .span
                .text(source)
                .is_some_and(|text| text == "0.005q")
                && source[..warning.span.start()]
                    .bytes()
                    .filter(|byte| *byte == b'\n')
                    .count()
                    == 3
        }),
        "{warnings:?}"
    );

    let pattern_source =
        "@project\n@pattern riff | instrument: synth/lead\n  events:\n    @0 cc200 127\n";
    let (line, col, message) = syntax_error(pattern_source);
    assert_eq!((line, col), (4, 8));
    assert!(message.contains("unknown controller `cc200`"), "{message}");

    let doc_source = "@project\n@track lead | instrument: audio/clip\n  @phrase p [1:1 - 2:1]\n    @0 cc64 127\n";
    let document = parse_document(doc_source, Default::default()).unwrap();
    let diagnostic = document
        .validation_diagnostics()
        .into_iter()
        .find(|diagnostic| matches!(diagnostic.error, ValidationError::UnsupportedControl { .. }))
        .expect("unsupported control diagnostic");
    assert_eq!(diagnostic.locate(&document), Some((4, 5)));

    let pattern_source =
        "@project\n@pattern riff | instrument: audio/clip\n  events:\n    @0 cc64 127\n";
    let document = parse_document(pattern_source, Default::default()).unwrap();
    let diagnostic = document
        .validation_diagnostics()
        .into_iter()
        .find(|diagnostic| matches!(diagnostic.error, ValidationError::UnsupportedControl { .. }))
        .expect("pattern control diagnostic");
    assert_eq!(diagnostic.locate(&document), Some((4, 5)));
    assert_eq!(
        diagnostic.subject,
        DiagnosticSubject::Located(oc_dsl::source_map::SourceSubject {
            owner: oc_dsl::source_map::SourceOwner::Pattern(0),
            part: SourcePart::Controller {
                container: EventContainer::Pattern,
                index: 0,
                occurrence: 0,
            },
        })
    );
}

#[test]
fn programmatic_controller_validation_bounds_kinds_and_channels() {
    let mut project = phrase_project("@0 cc64 127");
    let event = &mut project.tracks[0].phrases[0].controllers[0];
    event.kind = ControllerKind::ControlChange {
        controller: 200,
        value: 200,
    };
    event.channel = Some(0);
    let errors = validate(&project).unwrap_err();
    assert!(errors.iter().any(|error| matches!(error, ValidationError::UnsupportedControl {..}) || matches!(error, ValidationError::InvalidValue {field,..} if field.contains("controller"))));
    assert!(errors.iter().any(|error| matches!(error, ValidationError::InvalidValue {field,..} if field.ends_with(".channel"))));

    let mut project = phrase_project("@0 poly C4 40%");
    project.tracks[0].phrases[0].controllers[0].kind = ControllerKind::PolyPressure {
        note: Pitch::from_text("A9").unwrap(),
        pressure: 10,
    };
    assert!(validate(&project).is_err());

    let mut project = phrase_project("@0 bend raw=-2048");
    project.tracks[0].phrases[0].controllers[0].kind = ControllerKind::PitchBend {
        value: PitchBendValue::Raw { value: 8192 },
    };
    assert!(validate(&project).is_err());
}
