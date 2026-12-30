//! Compare authored instrument lanes from a known parameter identity. The
//! desktop seam starts after host discovery, control listing and live touch.
use super::*;
use oc_dsl::{
    ast::TimeRange,
    authored::{ClipContent, Value as AuthoredValue, lowering::performance_key},
    position::Position,
    units::Rational,
};
use std::collections::BTreeSet;

const ARRANGEMENT: &str = r#"@clip theme
  - keys | preset: p
    @0 C4 q // Keep the performance
  - other | preset: p
    @0 G4 q
@track Music
  clip: theme [1:1 - 2:1]
  clip: theme [2:1 - 3:1]
"#;

#[test]
fn hosted_instrument_lanes_agree_for_native_and_listed_parameter_identities() {
    let cases = [
        (
            "clap",
            "org.opencompose.instrument",
            r##""Cutoff"#77, receiver: "clap:org.opencompose.instrument""##.to_owned(),
            oc_dsl::automation::clap_automation_key("org.opencompose.instrument", 77, ""),
            0.25,
        ),
        (
            "lv2",
            "urn:opencompose:listed",
            oc_dsl::automation::named_insert_automation_key("lv2.urn:opencompose:listed", "Cutoff"),
            "Cutoff".to_owned(),
            0.625,
        ),
    ];
    for (kind, class, address, key, value) in cases {
        let mut expected = None;
        for surface in Surface::ALL {
            let dir = tempfile::tempdir().unwrap();
            let source = format!(
                "@ocp \"0.1.0\"\n@preset p | source: {kind}, plugin: \"{class}\"\n{ARRANGEMENT}"
            );
            let (_rig_history, rig) = surface.rig(dir.path(), &source);
            let revision = rig.revision();
            let target = {
                let inner = rig.state().lock_inner();
                let project = &inner.authored.as_ref().unwrap().project;
                let clip = &project.clips[0];
                let ClipContent::Instrument(instrument) = &clip.content else {
                    panic!("expected a hosted instrument");
                };
                let placement = project.tracks[0].placements[1].id;
                json!({
                    "base": crate::commands::DocumentBase::capture(&inner),
                    "placement_id": placement,
                    "clip_id": clip.id,
                    "instrument_id": instrument.instruments[0].id,
                })
            };
            if matches!(surface, Surface::Desktop) {
                crate::commands::publish_fixture_hosted_instrument_lane(
                    rig.state(),
                    serde_json::from_value(target).unwrap(),
                    TimeRange {
                        start: Position::new(2, 1, 0),
                        end: Position::new(3, 1, 0),
                    },
                    (77, "Cutoff"),
                    value,
                )
                .unwrap();
            } else {
                let dsl = format!(
                    "@clip \"keys — Cutoff\" | automation: clip(theme).keys.{address}, hold, length: 4q\n  @0 {value}\n@track \"keys — Cutoff\"\n  clip: \"keys — Cutoff\" [2:1 - 3:1]"
                );
                surface.edit(
                    &rig,
                    "author-hosted-instrument-lane",
                    json!({
                        "op":"batch","selector":"project",
                        "changes":[{"op":"insert","dsl":dsl}],
                    }),
                );
            }
            assert_eq!(rig.revision(), revision + 1, "{surface:?} {kind}");
            assert!(rig.source().starts_with(&source), "{surface:?} {kind}");
            let inner = rig.state().lock_inner();
            let document = inner.authored.as_ref().unwrap();
            assert!(
                document.dormant_hosted_automation.is_empty(),
                "{surface:?} {kind}"
            );
            let project = &document.project;
            let ClipContent::Automation(lane) = &project.clips[1].content else {
                panic!("expected an automation definition");
            };
            assert!(lane.hold);
            assert_eq!(lane.receiver.is_some(), kind == "clap");
            let [point] = lane.points.as_slice() else {
                panic!("expected one captured value");
            };
            assert_eq!(point.value, AuthoredValue::Number(value));
            let [automation] = project.tracks[1].placements.as_slice() else {
                panic!("expected one automation placement");
            };
            assert_eq!(
                project.placement_window(automation).unwrap(),
                (Rational::new(4, 1).unwrap(), Rational::new(8, 1).unwrap()),
            );

            let expected_receivers: BTreeSet<_> = project.tracks[0]
                .placements
                .iter()
                .map(|placement| performance_key("theme", "keys", placement.id))
                .collect();
            let lowered = project.lower().unwrap();
            let mut actual_receivers = BTreeSet::new();
            for track in &lowered.tracks {
                let mut lanes = track.automation();
                if let Some(lane) = lanes.next() {
                    assert_eq!(
                        oc_dsl::automation::decode_plugin_automation_param(&lane.param).as_deref(),
                        Some(key.as_str()),
                    );
                    assert_eq!(lane.points[0].value, oc_dsl::ast::ParamValue::Number(value));
                    assert!(lanes.next().is_none());
                    actual_receivers.insert(track.preset.clone().unwrap());
                }
            }
            assert_eq!(actual_receivers, expected_receivers);
            let canonical = oc_dsl::authored::serialize(project);
            if let Some(baseline) = &expected {
                assert_eq!(&canonical, baseline, "{surface:?} {kind}");
            } else {
                expected = Some(canonical);
            }
        }
    }
}
