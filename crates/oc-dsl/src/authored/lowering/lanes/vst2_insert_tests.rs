use super::*;
use crate::automation::{
    LaneCurve, named_insert_automation_key, named_insert_automation_parameter,
};
use crate::timing::ProjectClock;

const SOURCE: &str = r##"@project
  tempo: 120
@bus room
  effects:
    - duck | plugin("vst2.vst2:fixture"):
@master
  effects:
    - wet | plugin("vst2.vst2:fixture"):
@clip bus_lane | automation: bus(room).fx(duck)."Mix"#7, hold, length: 6q
  @0 0%
  @2 50%
  @6 100%
@clip master_lane | automation: master.fx(wet)."Wet"#3, hold, length: 6q
  @0 60%
@track controls
  clip: bus_lane [0 - 6]
  clip: master_lane [0 - 6]
"##;

#[test]
fn vst2_typed_insert_ids_are_checked_and_lowered_on_bus_and_master() {
    let project = crate::authored::parse(SOURCE).unwrap();
    let bus = validation::Device::Effect(project.buses[0].effects[0].id);
    let master = validation::Device::Effect(project.master.as_ref().unwrap().effects[0].id);
    let mut facts = validation::Capabilities::default();
    facts.hosted_parameters.insert(bus, [7].into());
    facts.hosted_parameters.insert(master, [3].into());
    assert!(project.validate_with(&facts).is_empty());
    let score = project
        .lower_with_capabilities(crate::authored::lowering::ScorePurpose::Playback, &facts)
        .unwrap();
    for (lane, index, value) in [
        (&score.buses[0].automation[0], "#7", 0.0),
        (&score.master.as_ref().unwrap().automation[0], "#3", 0.6),
    ] {
        let key = named_insert_automation_key("vst2.vst2:fixture", index);
        assert_eq!(lane.param, format!("fx1.{key}"));
        assert_eq!(
            named_insert_automation_parameter(&key, "vst2.vst2:fixture").as_deref(),
            Some(index)
        );
        assert!(named_insert_automation_parameter(&key, "vst2.vst2:other").is_none());
        assert!(lane.hold);
        assert_eq!(lane.points[0].value, ParamValue::Number(value));
    }
    facts.hosted_parameters.insert(master, [8].into());
    let findings = project.validate_with(&facts);
    assert!(matches!(
        findings.as_slice(),
        [finding] if matches!(finding.kind, validation::FindingKind::MissingParameter { device, id: 3, .. } if device == master)
    ));
}

#[test]
fn vst2_typed_insert_ids_require_an_explicit_format_and_a_held_numeric_envelope() {
    for selector in [
        "fixture",
        "vst2:fixture",
        "vst2.",
        "lv2.fixture",
        "vst3:friendly",
    ] {
        let project =
            crate::authored::parse(&SOURCE.replace("vst2.vst2:fixture", selector)).unwrap();
        assert!(
            project.validate().iter().any(|finding| {
                finding.code() == "authored.unsupported_hosted_insert_parameter"
                    && finding.hint().contains("explicit VST2 insert")
            }),
            "{selector}"
        );
        assert!(project.lower().is_err(), "{selector}");
    }
    for (source, code) in [
        (
            SOURCE.replace("#7", "#2147483648"),
            "authored.unsupported_hosted_insert_parameter",
        ),
        (
            SOURCE.replacen(", hold", "", 1),
            "authored.hosted_insert_envelope",
        ),
        (
            SOURCE.replacen("@0 0%", "@0 -4dB", 1),
            "authored.invalid_value",
        ),
    ] {
        let project = crate::authored::parse(&source).unwrap();
        assert!(
            project
                .validate()
                .iter()
                .any(|finding| finding.code() == code),
            "{source}"
        );
        assert!(project.lower().is_err(), "{source}");
    }
}

#[test]
fn vst2_typed_insert_projection_preserves_named_and_native_insert_routes() {
    for parameter in [
        "Mix".to_owned(),
        named_insert_automation_key("vst2.vst2:fixture", "Mix"),
    ] {
        let named = SOURCE
            .replace("\"Mix\"#7", &parameter)
            .replacen(", hold", "", 1);
        let named = crate::authored::parse(&named).unwrap();
        assert!(named.validate().is_empty());
        let score = named.lower().unwrap();
        let lane = &score.buses[0].automation[0];
        assert_eq!(lane.param, format!("fx1.{parameter}"));
        assert!(!lane.hold);
    }

    for selector in ["clap:fixture", "vst3:cid:00112233445566778899aabbccddeeff"] {
        let project =
            crate::authored::parse(&SOURCE.replace("vst2.vst2:fixture", selector)).unwrap();
        assert!(project.validate().is_empty(), "{selector}");
        let score = project.lower().unwrap();
        let key = HostedReceiver::parse(selector).unwrap().score_key(7, "");
        assert!(is_native_automation_key(&key));
        assert_eq!(score.buses[0].automation[0].param, format!("fx1.{key}"));
    }
}

#[test]
fn vst2_typed_insert_offsets_keep_the_visible_curve_and_hold_at_the_placement_end() {
    let source = SOURCE.replace("bus_lane [0 - 6]", "bus_lane [0 - 2], offset: 1q");
    let project = crate::authored::parse(&source).unwrap();
    let findings = project.validate();
    assert!(
        findings
            .iter()
            .all(|f| f.severity() != validation::Severity::Error),
        "{findings:?}"
    );
    let score = project.lower().unwrap();
    let lane = &score.buses[0].automation[0];
    assert_eq!(
        lane.time_range,
        Some(range(Rational::zero(), Rational::from_i128(6)))
    );
    let clock = ProjectClock::new(&score.properties).unwrap();
    let curve = LaneCurve::new(lane, &clock, 48000, |value| Ok(value.as_f64().unwrap())).unwrap();
    for (frame, expected) in [
        (0.0, 0.25),
        (12000.0, 0.375),
        (24000.0, 0.5),
        (36000.0, 0.5625),
        (48000.0, 0.625),
        (143999.0, 0.625),
    ] {
        assert_eq!(curve.envelope_value(frame), Some(expected), "frame {frame}");
    }

    // An endpoint on an authored anchor leaves its neighboring shape intact.
    let curved = SOURCE
        .replace("bus_lane [0 - 6]", "bus_lane [0 - 2]")
        .replace("@0 0%", "@0 0% curve=smooth");
    let project = crate::authored::parse(&curved).unwrap();
    let score = project.lower().unwrap();
    let lane = &score.buses[0].automation[0];
    assert_eq!(lane.points[0].curve, Curve::Smooth);
    assert_eq!(lane.points[1].value, ParamValue::Number(0.5));
    assert_eq!(lane.points.len(), 2);

    let stairs = source
        .replace("@0 0%", "@0 0% curve=stairs")
        .replace("@2 50%", "@2 50% curve=stairs");
    let score = crate::authored::parse(&stairs).unwrap().lower().unwrap();
    let lane = &score.buses[0].automation[0];
    let curve = LaneCurve::new(lane, &clock, 48000, |value| Ok(value.as_f64().unwrap())).unwrap();
    assert_eq!(curve.envelope_value(23999.0), Some(0.0));
    assert_eq!(curve.envelope_value(24000.0), Some(0.5));
    assert_eq!(curve.envelope_value(143999.0), Some(0.5));
    for point in ["@0 0%", "@2 50%"] {
        let unsupported = source.replace(point, &format!("{point} curve=smooth"));
        let project = crate::authored::parse(&unsupported).unwrap();
        assert!(matches!(
            project.lower(),
            Err(LowerError::NotYetPlayable {
                form: PlaybackGap::AutomationWindow,
                ..
            })
        ));
    }
}

#[test]
fn ordinary_and_lfo_offsets_keep_their_existing_admission() {
    let ordinary = |start: u8| {
        format!(
            "@bus room\n  effects:\n    - gain: factor=1\n@clip lane | automation: bus(room).fx1.factor\n  @0 0\n  @2 1\n@track controls\n  clip: lane [{start} - 4], offset: 1q"
        )
    };
    assert!(
        crate::authored::parse(&ordinary(1))
            .unwrap()
            .lower()
            .is_ok()
    );
    assert!(matches!(
        crate::authored::parse(&ordinary(0)).unwrap().lower(),
        Err(LowerError::NotYetPlayable {
            form: PlaybackGap::AutomationWindow,
            ..
        })
    ));
    let lfo = ordinary(1).replace(".factor", ".factor, mode: lfo, rate: 2Hz");
    assert!(matches!(
        crate::authored::parse(&lfo).unwrap().lower(),
        Err(LowerError::NotYetPlayable {
            form: PlaybackGap::LfoOffset,
            ..
        })
    ));
}

#[test]
fn indexed_envelopes_read_back_the_actual_bus_and_master_insert_slots() {
    let project = crate::authored::parse(SOURCE).unwrap();
    let prepared = crate::authored::lowering::Checked::new(project)
        .unwrap()
        .prepare();
    let score = prepared.score.unwrap();
    let bus = prepared.project.buses[0].id;
    let [writer] = prepared
        .proof
        .automation_writes(AutomationReadOwner::Bus(bus))
        .unwrap()
    else {
        panic!("one bus writer expected")
    };
    let AutomationScoreSlot::Bus {
        owner,
        index,
        gain: false,
    } = writer.slot
    else {
        panic!("expected a bus insert")
    };
    let [master] = prepared
        .proof
        .automation_writes(AutomationReadOwner::Master)
        .unwrap()
    else {
        panic!("one master writer expected")
    };
    let AutomationScoreSlot::Master {
        index: master_index,
        gain: false,
    } = master.slot
    else {
        panic!("expected a master insert")
    };
    for (lane, parameter) in [
        (&score.buses[owner].automation[index], "#7"),
        (
            &score.master.as_ref().unwrap().automation[master_index],
            "#3",
        ),
    ] {
        let key = named_insert_automation_key("vst2.vst2:fixture", parameter);
        assert_eq!(lane.param, format!("fx1.{key}"));
        assert!(lane.hold);
    }
}
