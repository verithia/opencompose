use oc_dsl::{
    ast::AutomationLane,
    authored::{
        ClipContent, Project,
        ops::{Edit, Editor},
        parse, serialize,
        validation::Severity,
    },
    automation::LaneCurve,
    timing::ProjectClock,
};

const GAIN: &str = "@project\n  tempo: 120
@bus aux
  effects:
    - amp | gain: factor=1
@clip fade | automation: bus(aux).fx(amp).factor, mapping(exponential, curvature=2, scale=1.5)
  @0 0 curve=exponential curvature=3
  @3q 0.75
@track row
  clip: fade [0q - 3q]
";
const FREQ: &str = r#"@project
  tempo: 120
@master
  effects:
    - tone | dynamic_eq: band1_enabled=true, band1_freq=800Hz
@clip sweep | automation: master.fx(tone).band1_freq
  mapping(exponential, curvature=3, scale=19980, offset=20, input_quantization_steps=8)
  @0 0.125 curve=exponential curvature=-2
  @1q 0.75
  @3q 0.25

@track row
  clip: sweep [0q - 3q]
"#;

fn roundtrip(text: &str) -> Project {
    let p = parse(text).unwrap();
    for issue in p.validate() {
        assert_ne!(issue.severity(), Severity::Error, "{issue:?}");
    }
    let saved = serialize(&p);
    let restored = parse(&saved).unwrap();
    assert_eq!(serialize(&restored), saved);
    assert_eq!(restored.lower().unwrap(), p.lower().unwrap());
    let session = serde_json::to_string(&p).unwrap();
    assert_eq!(serde_json::from_str::<Project>(&session).unwrap(), p);
    restored
}

fn curve(lane: &AutomationLane, clock: &ProjectClock, rate: u32) -> LaneCurve {
    LaneCurve::new(lane, clock, rate, |v| Ok(v.as_f64().unwrap())).unwrap()
}

fn shape(k: f64, x: f64) -> f64 {
    (k * x).exp_m1() / k.exp_m1()
}

#[test]
fn interpolation_precedes_the_transfer_and_keeps_the_original_anchors() {
    let score = roundtrip(GAIN).lower().unwrap();
    let lane = &score.buses[0].automation[0];
    assert_eq!(lane.param, "fx1.factor");
    assert_eq!(lane.points.len(), 2);
    assert_eq!(lane.points[0].curvature, Some(3.0));
    assert_eq!(lane.points[1].value.as_f64(), Some(0.75));
    assert_eq!(lane.value_mapping.unwrap().curvature, Some(2.0));
    let clock = ProjectClock::new(&score.properties).unwrap();
    for rate in [44_100, 48_000] {
        let c = curve(lane, &clock, rate);
        let end = f64::from(rate) * 1.5;
        let expected = 1.5 * shape(2.0, 0.75 * shape(3.0, 0.25));
        assert!((c.envelope_value(end / 4.0).unwrap() - expected).abs() < 1e-14);
        assert_eq!(c.envelope_value(end), None);
    }
}

#[test]
fn bezier_mapping_interpolates_before_the_transfer_without_extra_points() {
    use oc_dsl::ast::{AutomationBezier, Curve};

    let handles = [0.25, 0.0, 0.75, 0.0];
    let source = GAIN.replace(
        "curve=exponential curvature=3",
        "curve=bezier(0.25, 0, 0.75, 0)",
    );
    let score = roundtrip(&source).lower().unwrap();
    let lane = &score.buses[0].automation[0];
    assert_eq!(lane.points.len(), 2);
    assert_eq!(
        lane.points[0].curve,
        Curve::Bezier(AutomationBezier::try_from(handles).unwrap())
    );
    let clock = ProjectClock::new(&score.properties).unwrap();
    let c = curve(lane, &clock, 48_000);
    let expected = 1.5 * shape(2.0, 0.75 / 8.0);
    assert!((c.envelope_value(36000.0).unwrap() - expected).abs() < 1e-7);
    assert_eq!(c.envelope_value(72000.0), None);
    let mut quantized = lane.clone();
    quantized
        .value_mapping
        .as_mut()
        .unwrap()
        .input_quantization_steps = Some(32);
    let c = curve(&quantized, &clock, 48_000);
    assert!((c.envelope_value(36_000.0).unwrap() - expected).abs() < 1e-14);
    assert_eq!(oc_dsl::parse(&oc_dsl::serialize(&score)).unwrap(), score);
    let wire = serde_json::to_value(lane.points[0].curve).unwrap();
    assert_eq!(wire, serde_json::json!({"bezier": handles}));
    assert_eq!(
        serde_json::from_value::<Curve>(wire).unwrap(),
        lane.points[0].curve
    );
}

#[test]
fn bezier_refuses_unsafe_shapes_and_discrete_receivers() {
    use oc_dsl::ast::Curve;

    for controls in [
        [1.1, 0.0, 0.75, 0.0],
        [0.25, -0.1, 0.75, 0.0],
        [f64::NAN, 0.0, 0.0, 0.0],
    ] {
        assert!(oc_dsl::ast::AutomationBezier::try_from(controls).is_err());
    }
    assert!(
        serde_json::from_value::<Curve>(serde_json::json!({"bezier": [0.25, 0.0, 0.75, 2.0]}))
            .is_err()
    );
    let source = GAIN.replace(
        "curve=exponential curvature=3",
        "curve=bezier(0.25, 0, 0.75, 0)",
    );
    let mut wire = serde_json::to_value(parse(&source).unwrap()).unwrap();
    let point = wire
        .pointer_mut("/clips/0/content/Automation/points/0")
        .unwrap();
    point["bezier"] = serde_json::Value::Null;
    point["curve"] = serde_json::json!({"bezier": [0.25, 0.0, 0.75, 0.0]});
    assert!(serde_json::from_value::<Project>(wire).is_err());
    let malformed = source.replace("0.25, 0, 0.75, 0", "0.25, 2, 0.75, 0");
    assert!(parse(&malformed).unwrap().lower().is_err());
    let discrete = source.replace(
        ".factor, mapping(exponential, curvature=2, scale=1.5)",
        ".slot/enabled",
    );
    assert!(parse(&discrete).unwrap().lower().is_err());
}

#[test]
fn quantize_after_mixed_segments_before_conversion_to_hz() {
    let score = roundtrip(FREQ).lower().unwrap();
    let lane = &score.master.as_ref().unwrap().automation[0];
    assert_eq!(lane.param, "fx1.band1_freq");
    assert_eq!(lane.points.len(), 3);
    assert_eq!(
        lane.value_mapping.unwrap().input_quantization_steps,
        Some(8)
    );
    let clock = ProjectClock::new(&score.properties).unwrap();
    for rate in [44_100, 48_000] {
        let c = curve(lane, &clock, rate);
        let t = f64::from(rate);
        for (sample, bin) in [
            (t + 1.0, 3.0),
            (t, 4.0),
            (t - 1.0, 4.0),
            (t / 4.0, 4.0),
            (t / 2.0, 6.0),
            (t + 1.0, 3.0),
        ] {
            let hz = 20.0 + 19980.0 * shape(3.0, bin / 8.0);
            assert!((c.envelope_value(sample).unwrap() - hz).abs() < 1e-10);
        }
    }
}

#[test]
fn stairs_and_cropped_ramps_keep_the_original_phase() {
    let source = FREQ
        .replace("0.125 curve=exponential curvature=-2", "1 curve=stairs")
        .replace("@1q 0.75", "@1q 0.375")
        .replace("@3q 0.25", "@3q 0.875");
    for (range, start) in [("[0q - 3q]", 0.0), ("[1q - 5/2q], offset: 1q", 24000.0)] {
        let score = roundtrip(&source.replace("[0q - 3q]", range))
            .lower()
            .unwrap();
        let lane = &score.master.as_ref().unwrap().automation[0];
        let c = curve(lane, &ProjectClock::new(&score.properties).unwrap(), 48_000);
        assert_eq!(c.envelope_value(23999.0), (start == 0.0).then_some(20000.0));
        for (sample, bin) in [(24000.0, 3.0), (48000.0, 5.0)] {
            let hz = 20.0 + 19980.0 * shape(3.0, bin / 8.0);
            assert!((c.envelope_value(sample).unwrap() - hz).abs() < 1e-10);
        }
    }
}

#[test]
fn unique_copy_and_history_keep_the_transfer_but_base_resets_use_native_units() {
    let text = format!("{GAIN}  clip: fade [4q - 7q]\n");
    let mut e = Editor::new(roundtrip(&text), 8).unwrap();
    let mut g = e.begin();
    g.push(Edit::MakeClipUnique {
        id: e.project().tracks[0].placements[0].id,
        name: "copy".into(),
    })
    .unwrap();
    e.commit(g).unwrap();
    let saved = serialize(e.project());
    assert_eq!(saved.matches("mapping(").count(), 2);
    e.undo().unwrap();
    assert_eq!(serialize(e.project()).matches("mapping(").count(), 1);
    e.redo().unwrap();
    assert_eq!(serialize(e.project()), saved);
    let score = roundtrip(&saved).lower().unwrap();
    let lanes = &score.buses[0].automation;
    assert_eq!(lanes.len(), 3);
    assert!(lanes[0].value_mapping.is_some());
    assert_eq!(lanes[0].value_mapping, lanes[2].value_mapping);
    assert_eq!(lanes[1].value_mapping, None);
    assert_eq!(lanes[1].points[0].value.as_f64(), Some(1.0));

    let score = roundtrip(&text.replace(", mapping(", ", hold, mapping("))
        .lower()
        .unwrap();
    let lanes = &score.buses[0].automation;
    assert_eq!(lanes.len(), 2);
    let c = curve(
        &lanes[0],
        &ProjectClock::new(&score.properties).unwrap(),
        48_000,
    );
    assert!((c.envelope_value(95999.0).unwrap() - 1.5 * shape(2.0, 0.75)).abs() < 1e-14);
    assert_eq!(c.envelope_value(96000.0), None);
}

#[test]
fn repeated_wet_lane_keeps_exact_fractional_time_and_negative_scale() {
    let text = GAIN
        .replace(".factor,", ".slot/wet,")
        .replace(
            "exponential, curvature=2, scale=1.5",
            "linear, scale=-0.01, offset=1",
        )
        .replace("@0 0 curve=exponential curvature=3", "@0 100")
        .replace("@3q 0.75", "@95999/96000q 25")
        .replace("[0q - 3q]", "[0q - 1q], x2");
    let score = roundtrip(&text).lower().unwrap();
    let clock = ProjectClock::new(&score.properties).unwrap();
    let lanes = &score.buses[0].automation;
    assert_eq!(lanes.len(), 2);
    for (i, lane) in lanes.iter().enumerate() {
        assert_eq!(lane.param, "fx1.slot/wet");
        assert_eq!(
            lane.points[1].position.exact().unwrap().musical,
            oc_dsl::units::Rational::new((i as i128 + 1) * 96000 - 1, 96000).unwrap()
        );
        let c = curve(lane, &clock, 48_000);
        let start = i as f64 * 24000.0;
        assert_eq!(c.envelope_value(start), Some(0.0));
        // The clock floors the last anchor to sample 23999 of this pass.
        assert_eq!(c.envelope_value(start + 11999.5), Some(0.375));
        assert_eq!(c.envelope_value(start + 23999.0), Some(0.75));
        assert_eq!(c.envelope_value(start + 24000.0), None);
    }
}

#[test]
fn invalid_mappings_and_receivers_fail_validation_and_direct_lowering() {
    for text in [
        GAIN.replace("bus(aux).fx(amp).factor", "bus(aux).vol"),
        GAIN.replace(".factor,", ".slot/enabled,"),
        GAIN.replace("@3q 0.75", "@3q 75%"),
        GAIN.replace("scale=1.5", "offset=-1"),
        GAIN.replace("exponential, curvature=2", "linear, curvature=2"),
        GAIN.replace(", mapping(", ", mode: recorded, mapping("),
        FREQ.replace("steps=8", "steps=0"),
        FREQ.replace("steps=8", "steps=1000001"),
        FREQ.replace("offset=20", "offset=-20000"),
        FREQ.replace(".band1_freq", ".band1_type")
            .replace("scale=19980, offset=20", "scale=1, offset=0"),
    ] {
        let p = parse(&text).unwrap();
        assert!(
            p.validate().iter().any(|i| i.severity() == Severity::Error),
            "{text}"
        );
        assert!(p.lower().is_err(), "{text}");
        // Structural errors prevent session creation. Receiver validation
        // runs at publication so a document with a broken binding can open.
        if let Ok(mut editor) = Editor::new(p, 8) {
            let before = editor.project().clone();
            let mut gesture = editor.begin();
            gesture
                .push(Edit::Repeat {
                    id: before.tracks[0].placements[0].id,
                    total: oc_dsl::authored::ops::Repeat::Count(2),
                })
                .unwrap();
            assert!(editor.commit(gesture).is_err(), "{text}");
            assert_eq!(editor.project(), &before);
        }
    }
}

#[test]
fn the_mapping_is_optional_and_cannot_be_misspelled_or_repeated() {
    for bad in [
        "scale=2, scale=1.5)",
        "size=2)",
        "scale=1)junk",
        "scale=1), mapping(linear)",
    ] {
        assert!(parse(&GAIN.replace("scale=1.5)", bad)).is_err(), "{bad}");
    }
    let ordinary = GAIN.replace(", mapping(exponential, curvature=2, scale=1.5)", "");
    let p = roundtrip(&ordinary);
    let ClipContent::Automation(a) = &p.clips[0].content else {
        panic!()
    };
    assert_eq!(a.value_mapping, None);
    assert!(!serde_json::to_string(&p).unwrap().contains("value_mapping"));
    assert!(!serialize(&p).contains("mapping("));
}
