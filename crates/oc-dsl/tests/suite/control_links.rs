//! Control-link record: formulas, target fan-out and round trips.

use oc_dsl::ast::{
    ControlLink, ControlLinkCcArgument, ControlLinkSource, ControlLinkTarget, LinkFormula,
    LinkFormulaInput,
};
use oc_dsl::error::{ParseError, ValidationError};
use oc_dsl::{parse, serialize, validator};

fn cc_link(arguments: &str) -> String {
    format!(
        "@project\n@track lfo | instrument: synth/lead\n@control_link drive | from: cc({arguments})\n  -> track: lfo, param: filter.cutoff, formula: inverse\n"
    )
}

#[test]
fn cc_link_preserves_controller_then_channel_and_defaults_only_an_omitted_channel() {
    for (arguments, controller, channel, canonical) in [
        ("0, 1", 0, 1, "0"),
        ("127, 16", 127, 16, "127, 16"),
        ("74, 2", 74, 2, "74, 2"),
        ("74", 74, 1, "74"),
    ] {
        let project = parse(&cc_link(arguments)).unwrap();
        validator::validate(&project).unwrap();
        assert_eq!(
            project.properties.control_links[0].source,
            ControlLinkSource::MidiCc {
                controller,
                channel
            }
        );
        let text = serialize(&project);
        let header = format!("@control_link drive | from: cc({canonical})");
        assert!(text.lines().any(|line| line == header), "{text}");
        let reopened = parse(&text).unwrap();
        assert_eq!(reopened, project);
        assert_eq!(serialize(&reopened), text);
    }
}

#[test]
fn cc_link_deserialized_sources_use_the_same_domains_as_text() {
    let mut project = parse(&cc_link("0")).unwrap();
    let source: ControlLinkSource =
        serde_json::from_str(r#"{"kind":"midi_cc","controller":0}"#).unwrap();
    assert_eq!(source, project.properties.control_links[0].source);
    assert_eq!(
        source,
        ControlLinkSource::MidiCc {
            controller: 0,
            channel: 1,
        }
    );

    for (controller, channel, invalid) in [(128, 16, 128), (0, 0, 0), (127, 17, 17)] {
        project.properties.control_links[0].source = ControlLinkSource::MidiCc {
            controller,
            channel,
        };
        let errors = validator::validate(&project).unwrap_err();
        assert!(
            matches!(
                errors.as_slice(),
                [ValidationError::InvalidValue { value, .. }] if value == &invalid.to_string()
            ),
            "{errors:?}"
        );
    }
}

#[test]
fn cc_link_requires_a_controller() {
    let error = parse(&cc_link("")).unwrap_err();
    assert!(
        matches!(
            error,
            ParseError::Syntax {
                line: 3,
                col: 32,
                ..
            }
        ),
        "{error:?}"
    );
}

#[test]
fn cc_link_refuses_out_of_range_arguments_at_the_original_decimal() {
    use ControlLinkCcArgument::{Channel, Controller};
    let oversized = "9".repeat(512);
    for (argument, values, range) in [
        (
            Controller,
            vec!["256", "128", "255", "000128", &oversized],
            0..=127,
        ),
        (
            Channel,
            vec!["256", "0", "17", "000017", &oversized],
            1..=16,
        ),
    ] {
        assert_eq!(argument.range(), range);
        for raw in values {
            let (arguments, expected_col) = match argument {
                Controller => (format!("{raw}, 2"), 32),
                Channel => (format!("74, {raw}"), 36),
            };
            let Err(ParseError::InvalidControlLinkCc {
                line,
                col,
                argument: actual,
                value,
            }) = parse(&cc_link(&arguments))
            else {
                panic!("expected invalid CC {argument} for {arguments}");
            };
            assert_eq!((line, col), (3, expected_col));
            assert_eq!(actual, argument);
            assert_eq!(value, raw);
        }
    }
}

#[test]
fn named_macro_resolves_an_inherited_synth_and_round_trips() {
    let text = r#"@project
@preset base
  source: builtin
  plugin: "builtin.open_synth"
  params: {macro.8: 0.25}
@preset "Macro bank"
  extends: base
@bus Return
  routes: [master]
  effects:
    - gain: factor=1
@control_link spread | from: macro(8, "Macro bank")
  -> target: bus(Return).fx1.factor, formula: inverse, mapping(linear, scale=2)
"#;
    let project = parse(text).unwrap();
    oc_dsl::validate(&project).unwrap();
    let source = &project.properties.control_links[0].source;
    assert_eq!(
        source,
        &ControlLinkSource::PresetMacro {
            preset: "Macro bank".into(),
            index: 8
        }
    );
    assert_eq!(parse(&serialize(&project)).unwrap(), project);
    let json = serde_json::to_value(source).unwrap();
    assert_eq!(
        serde_json::from_value::<ControlLinkSource>(json).unwrap(),
        *source
    );
    for invalid in [
        text.replace("macro(8", "macro(9"),
        text.replace("macro(8, \"Macro bank\")", "macro(8, absent)"),
        text.replace("builtin.open_synth", "builtin.test_tone"),
        text.replace("formula: inverse", "formula: midi_unit"),
    ] {
        assert!(oc_dsl::validate(&parse(&invalid).unwrap()).is_err());
    }
}

#[test]
fn mixer_link_mapping_round_trips_and_refuses_unsupported_sources() {
    let text = r#"@project
@track control | instrument: audio/clip
  effects:
    - gain: factor=1
  automation: fx1.factor {1:1=0.25, 1:2=0.75}
@bus return
  routes: [master]
  effects:
    - dynamic_eq: low_cut_enabled=true
@control_link tone | from: lane(control, "fx1.factor")
  -> target: bus(return).fx1.low_cut_freq, formula: linear, mapping(exponential, curvature=2, scale=8000, offset=20), smoothing: 8ms
"#;
    let project = oc_dsl::parse(text).unwrap();
    oc_dsl::validate(&project).unwrap();
    let target = &project.properties.control_links[0].targets[0];
    assert_eq!(target.value_mapping.unwrap().curvature, Some(2.0));
    assert_eq!(target.smoothing_ms, 8);
    assert_eq!(
        oc_dsl::parse(&oc_dsl::serialize(&project)).unwrap(),
        project
    );
    assert_eq!(
        serde_json::from_value::<ControlLinkTarget>(serde_json::to_value(target).unwrap()).unwrap(),
        *target,
    );
    for invalid in [
        text.replace(r#"lane(control, "fx1.factor")"#, "macro(1)")
            .replace(
                "target: bus(return).fx1.low_cut_freq",
                "track: control, param: fx1.low_cut_freq",
            ),
        text.replace("curvature=2", "curvature=20000"),
        text.replace("fx1.low_cut_freq", "fx1.\"slot/enabled\"#1"),
    ] {
        let invalid = oc_dsl::parse(&invalid).unwrap();
        assert!(oc_dsl::validate(&invalid).is_err());
    }
}

fn target(track: &str, param: &str, formula: LinkFormula, smoothing_ms: u32) -> ControlLinkTarget {
    ControlLinkTarget {
        track: track.into(),
        param: param.into(),
        address: None,
        formula,
        amount: None,
        value_mapping: None,
        smoothing_ms,
    }
}

#[test]
fn formula_maps_endpoints_and_midpoint() {
    // Normalized curves: probe 0, 0.5 and 1.
    let normalized = [
        (LinkFormula::Linear, 0.0, 0.5, 1.0),
        (LinkFormula::Inverted, 1.0, 0.5, 0.0),
        (LinkFormula::Exponential, 0.0, 0.25, 1.0),
        (
            LinkFormula::Logarithmic,
            0.0,
            std::f64::consts::FRAC_1_SQRT_2,
            1.0,
        ),
    ];
    for (formula, low, middle, high) in normalized {
        assert!((formula.apply(0.0) - low).abs() < 1e-12, "{formula} at 0");
        assert!(
            (formula.apply(0.5) - middle).abs() < 1e-12,
            "{formula} at midpoint"
        );
        assert!((formula.apply(1.0) - high).abs() < 1e-12, "{formula} at 1");
    }
    // MIDI curves read the raw 0..127 value: probe 0, 64 and 127.
    for (formula, low, middle, high) in [
        (LinkFormula::MidiUnit, 0.0, 64.0 / 127.0, 1.0),
        (LinkFormula::MidiCentered, 0.0, 1.0, 0.0),
    ] {
        assert!((formula.apply(0.0) - low).abs() < 1e-12, "{formula} at 0");
        assert!(
            (formula.apply(64.0) - middle).abs() < 1e-12,
            "{formula} at 64"
        );
        assert!(
            (formula.apply(127.0) - high).abs() < 1e-12,
            "{formula} at 127"
        );
    }
    // Out-of-range and non-finite input never leaves the normalized domain.
    for formula in LinkFormula::ALL {
        for probe in [-5.0, 500.0] {
            let value = formula.apply(probe);
            assert!((0.0..=1.0).contains(&value), "{formula} at {probe}");
        }
        assert_eq!(formula.apply(f64::NAN), 0.0);
    }
}

#[test]
fn formulas_declare_their_input_domain() {
    assert_eq!(LinkFormula::Linear.input(), LinkFormulaInput::Normalized);
    assert_eq!(LinkFormula::Inverted.input(), LinkFormulaInput::Normalized);
    assert_eq!(
        LinkFormula::Exponential.input(),
        LinkFormulaInput::Normalized
    );
    assert_eq!(
        LinkFormula::Logarithmic.input(),
        LinkFormulaInput::Normalized
    );
    assert_eq!(LinkFormula::MidiUnit.input(), LinkFormulaInput::Midi7Bit);
    assert_eq!(
        LinkFormula::MidiCentered.input(),
        LinkFormulaInput::Midi7Bit
    );
}

#[test]
fn parses_fan_out_and_round_trips() {
    let source = r#"@project "Links"
  tempo: 120
  time_signature: 4/4

@track Lead | instrument: synth/lead

@control_link drive | from: cc(74)
  -> track: Lead, param: filter.cutoff, formula: midi_unit, smoothing: 8ms
  -> track: Lead, param: "Filter Cutoff", formula: midi_centered
"#;
    let project = parse(source).expect("fan-out parses");
    assert_eq!(project.properties.control_links.len(), 1);
    let link = &project.properties.control_links[0];
    assert_eq!(link.name, "drive");
    assert_eq!(
        link.source,
        ControlLinkSource::MidiCc {
            channel: 1,
            controller: 74
        }
    );
    assert_eq!(
        link.targets,
        vec![
            target("Lead", "filter.cutoff", LinkFormula::MidiUnit, 8),
            target("Lead", "Filter Cutoff", LinkFormula::MidiCentered, 0),
        ]
    );

    let text = serialize(&project);
    let reparsed = parse(&text).expect("serialized fan-out parses");
    assert_eq!(
        reparsed.properties.control_links,
        project.properties.control_links
    );
    assert_eq!(reparsed, project);
}

#[test]
fn legacy_single_target_spelling_is_refused() {
    let legacy = r#"@project "Legacy"
  tempo: 120
  time_signature: 4/4

@track Lead | instrument: synth/lead

@control_link drive
  from: macro(3)
  target: track: Lead param: cutoff formula: exponential smoothing: 12ms
"#;
    assert!(parse(legacy).is_err(), "legacy target spelling is removed");

    let source = r#"@project "Legacy"
  tempo: 120
  time_signature: 4/4

@track Lead | instrument: synth/lead

@control_link drive | from: macro(3)
  -> track: Lead, param: cutoff, formula: exponential, smoothing: 12ms
"#;
    let project = parse(source).expect("arrow spelling parses");
    let link = &project.properties.control_links[0];
    assert_eq!(link.targets.len(), 1);
    assert_eq!(
        link.targets[0],
        target("Lead", "cutoff", LinkFormula::Exponential, 12)
    );
    assert_eq!(link.source, ControlLinkSource::Macro { index: 3 });
}

#[test]
fn control_link_json_preserves_fan_out_and_rejects_ambiguous_rows() {
    let mut link = ControlLink {
        name: "drive".into(),
        source: ControlLinkSource::MidiCc {
            channel: 2,
            controller: 74,
        },
        targets: Vec::new(),
    };
    for row in [
        target("Lead", "cutoff", LinkFormula::Linear, 0),
        target("Pad", "resonance", LinkFormula::Inverted, 12),
    ] {
        link.targets.push(row);
        let mut json = serde_json::to_value(&link).unwrap();
        assert_eq!(
            serde_json::from_value::<ControlLink>(json.clone()).unwrap(),
            link
        );
        json["target"] = json["targets"][0].clone();
        assert!(serde_json::from_value::<ControlLink>(json.clone()).is_err());
        json.as_object_mut().unwrap().remove("targets");
        assert!(serde_json::from_value::<ControlLink>(json).is_err());
    }
}

#[test]
fn validator_rejects_midi_formula_on_a_macro_and_duplicate_rows() {
    let mut project = parse(
        r#"@project "Invalid"
  tempo: 120
  time_signature: 4/4

@track Lead | instrument: synth/lead

@control_link drive | from: macro(1)
  -> track: Lead, param: cutoff, formula: midi_unit
  -> track: Lead, param: cutoff, formula: linear
"#,
    )
    .expect("parses; the validator owns the semantic rules");
    let errors = validator::validate(&project).expect_err("MIDI formula on a macro is refused");
    assert!(
        errors
            .iter()
            .any(|error| error.to_string().contains("raw MIDI"))
    );
    assert!(
        errors
            .iter()
            .any(|error| error.to_string().contains("bound twice"))
    );

    project.properties.control_links[0].targets.truncate(1);
    project.properties.control_links[0].targets[0].formula = LinkFormula::Linear;
    validator::validate(&project).expect("one normalized row is valid");
}

#[test]
fn learning_a_target_keeps_one_row_per_target() {
    let mut link = ControlLink {
        name: "drive".into(),
        source: ControlLinkSource::MidiCc {
            channel: 1,
            controller: 74,
        },
        targets: vec![target("Lead", "cutoff", LinkFormula::Linear, 0)],
    };
    // Learning the same target again keeps its row and its tuning.
    assert!(!link.learn_target(target("Lead", "cutoff", LinkFormula::Exponential, 20)));
    assert_eq!(link.targets.len(), 1);
    assert_eq!(link.targets[0].formula, LinkFormula::Linear);
    assert_eq!(link.targets[0].smoothing_ms, 0);
    // A second target is one new row.
    assert!(link.learn_target(target("Lead", "volume", LinkFormula::MidiUnit, 0)));
    assert_eq!(link.targets.len(), 2);
}
