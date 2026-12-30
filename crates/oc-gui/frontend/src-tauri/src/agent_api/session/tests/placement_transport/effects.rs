use super::*;
use oc_dsl::{
    ast::{EffectType, TimeRange},
    authored::{ClipContent, EffectChain},
    position::Position,
};

const SOURCE: &str = r#"@project "Insert chains"
  tempo: 120
@preset keys | source: builtin, plugin: "builtin.open_synth"
  effects:
    - trim | gain: factor=0.8 // Retain the trim
@bus room
  effects:
    - first | compression: ratio=2:1 // Retain the detector
    - second | compression: ratio=4:1
@bus key | routes: [bus(room).fx1.sidechain1]
@clip melody
  - keys | preset: keys
    @0 C4 q // Retain the note
@clip lane | automation: bus(room).fx1.ratio, length: 4q
  @0 40%
@track music
  clip: melody [1:1 - 2:1]
  clip: lane [1:1 - 2:1]
"#;

const PRESET: &str = r#"@preset keys | source: builtin, plugin: "builtin.open_synth"
  effects:
    - trim | gain: factor=0.8 // Retain the trim"#;

fn edit_change(surface: Surface, rig: &Rig, id: &str, change: Value) {
    surface.edit(
        rig,
        id,
        json!({"op":"batch","selector":"project","changes":[change]}),
    );
}

fn desktop_effect(rig: &Rig, target: &str, action: Value) {
    let base = crate::commands::DocumentBase::capture(&rig.state().lock_inner());
    let request =
        serde_json::from_value(json!({"base":base,"target":target,"action":action})).unwrap();
    tauri::async_runtime::block_on(crate::commands::clip_edit_effect(
        request,
        rig.app.state::<AppState>(),
    ))
    .unwrap();
}

#[test]
fn preset_insert_append_bypass_parameters_and_factory_preset_agree_across_surfaces() {
    for surface in Surface::ALL {
        let dir = tempfile::tempdir().unwrap();
        let (_rig_history, rig) = surface.rig(dir.path(), SOURCE);
        let appended = format!("{PRESET}\n    - opto:");
        let bypassed = appended.replace("- opto:", "- opto: bypass=true");
        let adjusted = bypassed.replace("bypass=true", "bypass=true, peak_reduction=3");
        let patched = adjusted.replace("peak_reduction=3", "peak_reduction=5, release=1600");
        for (id, action, declaration) in [
            (
                "append",
                json!({"kind":"append","effect_type":"opto"}),
                appended,
            ),
            (
                "bypass",
                json!({"kind":"set_bypass","index":1,"bypass":true}),
                bypassed,
            ),
            (
                "params",
                json!({"kind":"set_params","index":1,"params":[["peak_reduction","3"]]}),
                adjusted,
            ),
            (
                "factory-preset",
                json!({"kind":"apply_device_preset","index":1,"device":"opto","preset_id":"factory.opto.level-ride"}),
                patched,
            ),
        ] {
            let revision = rig.revision();
            if matches!(surface, Surface::Desktop) {
                desktop_effect(&rig, "preset:keys", action);
            } else {
                edit_change(
                    surface,
                    &rig,
                    id,
                    json!({"op":"replace","selector":"preset(keys)","dsl":declaration}),
                );
            }
            assert_eq!(rig.revision(), revision + 1, "{surface:?} {id}");
            let source = rig.source();
            assert_eq!(
                source.split_once("@bus room").unwrap().1,
                SOURCE.split_once("@bus room").unwrap().1
            );
            assert!(
                source.contains("// Retain the trim"),
                "{surface:?} {source}"
            );
            let inner = rig.state().lock_inner();
            let project = &inner.authored.as_ref().unwrap().project;
            let chain = &project.presets[0].effects[0].chain;
            let expected = oc_dsl::authored::parse(&declaration).unwrap();
            let expected = &expected.presets[0].effects[0].chain;
            assert_eq!(chain.len(), expected.len());
            for (actual, desired) in chain.iter().zip(expected) {
                assert_eq!(
                    (&actual.device, &actual.label),
                    (&desired.device, &desired.label)
                );
                for value in &desired.attributes {
                    assert!(
                        actual.attributes.contains(value),
                        "{surface:?} {id} {actual:?} {value:?}"
                    );
                }
                assert_eq!(actual.attributes.len(), desired.attributes.len());
            }
        }
    }
}

#[test]
fn reordered_bus_inserts_keep_their_detector_and_automation_receivers_across_surfaces() {
    for surface in Surface::ALL {
        let dir = tempfile::tempdir().unwrap();
        let (_rig_history, rig) = surface.rig(dir.path(), SOURCE);
        let ids = {
            let inner = rig.state().lock_inner();
            let effects = &inner.authored.as_ref().unwrap().project.buses[0].effects;
            [effects[0].id, effects[1].id]
        };
        for (id, desktop, agent, expected_ids, receiver) in [
            (
                "move",
                json!({"kind":"move","from":0,"to":1}),
                json!({"op":"move_effect","selector":"bus(room)","from":1,"to":2}),
                vec![ids[1], ids[0]],
                "fx2",
            ),
            (
                "remove",
                json!({"kind":"remove","index":0}),
                json!({"op":"remove_effect","selector":"bus(room)","index":1}),
                vec![ids[0]],
                "fx1",
            ),
        ] {
            let revision = rig.revision();
            if matches!(surface, Surface::Desktop) {
                desktop_effect(&rig, "bus:room", desktop);
            } else {
                edit_change(surface, &rig, id, agent);
            }
            assert_eq!(rig.revision(), revision + 1);
            let source = rig.source();
            assert!(
                source.contains(&format!("bus(room).{receiver}.sidechain1")),
                "{surface:?} {source}"
            );
            assert!(
                source.contains(&format!("bus(room).{receiver}.ratio")),
                "{surface:?} {source}"
            );
            assert!(source.contains("ratio=2:1 // Retain the detector"));
            let inner = rig.state().lock_inner();
            let effects = &inner.authored.as_ref().unwrap().project.buses[0].effects;
            assert_eq!(
                effects.iter().map(|effect| effect.id).collect::<Vec<_>>(),
                expected_ids
            );
        }
    }
}

const HOSTED: &str = r#"@project "Hosted receivers"
  tempo: 120
@preset keys | source: builtin, plugin: "builtin.open_synth"
  effects:
    - filter | plugin("clap:org.opencompose.keys"): // Preset insert
    - gain:
@bus room
  effects:
    - filter | plugin("clap:org.opencompose.room"): // Bus insert
    - gain:
@master
  effects:
    - filter | plugin("clap:org.opencompose.master"): // Master insert
    - gain:
@clip melody
  - keys | preset: keys
    @0 C4 q
@track music
  clip: melody [1:1 - 2:1]
"#;

#[test]
fn hosted_insert_ownership_and_automation_follow_the_instance_after_reordering() {
    use crate::commands::{
        InsertTarget, authored_insert, plugin_host::NativeControl, publish_insert,
    };

    for (chain, desktop_selector, selector, address, class, channel) in [
        (
            EffectChain::Preset {
                preset: 0,
                group: 0,
            },
            "preset:keys",
            "preset(keys)",
            "clip(melody).keys.out(main)",
            "org.opencompose.keys",
            "keys",
        ),
        (
            EffectChain::Bus(0),
            "bus:room",
            "bus(room)",
            "bus(room)",
            "org.opencompose.room",
            "room",
        ),
        (
            EffectChain::Master,
            "master",
            "master",
            "master",
            "org.opencompose.master",
            "Master",
        ),
    ] {
        for surface in Surface::ALL {
            let dir = tempfile::tempdir().unwrap();
            let (_rig_history, rig) = surface.rig(dir.path(), HOSTED);
            let id = {
                let inner = rig.state().lock_inner();
                let project = &inner.authored.as_ref().unwrap().project;
                chain.effects(project).unwrap()[0].id
            };
            let revision = rig.revision();
            if matches!(surface, Surface::Desktop) {
                desktop_effect(
                    &rig,
                    desktop_selector,
                    json!({"kind":"move","from":0,"to":1}),
                );
            } else {
                edit_change(
                    surface,
                    &rig,
                    "move-hosted",
                    json!({"op":"move_effect","selector":selector,"from":1,"to":2}),
                );
            }
            assert_eq!(rig.revision(), revision + 1);
            {
                let inner = rig.state().lock_inner();
                let project = &inner.authored.as_ref().unwrap().project;
                let effects = chain.effects(project).unwrap();
                assert_eq!(effects[0].device, EffectType::Gain);
                assert_eq!(effects[1].id, id);
                assert_eq!(
                    effects[1].device,
                    EffectType::Plugin(format!("clap:{class}"))
                );
            }
            let revision = rig.revision();
            if matches!(surface, Surface::Desktop) {
                let session = 7;
                let request = {
                    let mut inner = rig.state().lock_inner();
                    inner.insert_editor_serial = Some(session);
                    let project = &inner.authored.as_ref().unwrap().project;
                    let base = crate::commands::DocumentBase::capture(&inner);
                    let clip = &project.clips[0];
                    let ClipContent::Instrument(score) = &clip.content else {
                        panic!("expected a score clip");
                    };
                    let target = match chain {
                        EffectChain::Preset { .. } => json!({
                            "kind":"clip","preset_id":project.presets[0].id,"effect_id":id,
                            "target":{"base":base,"clip_id":clip.id,"placement_id":project.tracks[0].placements[0].id,
                                "instrument_id":score.instruments[0].id}
                        }),
                        EffectChain::Bus(_) => {
                            json!({"kind":"bus","base":base,"bus_id":project.buses[0].id,"effect_id":id})
                        }
                        EffectChain::Master => json!({"kind":"master","base":base,"effect_id":id}),
                    };
                    let builtin = chain.effects(project).unwrap()[0].id;
                    let foreign_hosted = match chain {
                        EffectChain::Master => project.buses[0].effects[0].id,
                        _ => project.master.as_ref().unwrap().effects[0].id,
                    };
                    for wrong in [builtin, foreign_hosted] {
                        let mut wrong_target = target.clone();
                        wrong_target["effect_id"] = json!(wrong);
                        let wrong_target = serde_json::from_value(wrong_target).unwrap();
                        assert_eq!(
                            authored_insert(&inner, wrong_target).unwrap_err().code,
                            "clip.hosted_control"
                        );
                    }
                    let request: InsertTarget = serde_json::from_value(target).unwrap();
                    assert_eq!(
                        authored_insert(&inner, request).unwrap().effect_type,
                        EffectType::Plugin(format!("clap:{class}"))
                    );
                    request
                };
                tauri::async_runtime::block_on(publish_insert(
                    rig.state(),
                    request,
                    session,
                    TimeRange {
                        start: Position::new(1, 1, 0),
                        end: Position::new(2, 1, 0),
                    },
                    51,
                    NativeControl {
                        key: oc_dsl::automation::clap_automation_key(class, 51, "Cutoff"),
                        label: "Cutoff".into(),
                        stepped: false,
                        value: 0.25,
                    },
                ))
                .unwrap();
            } else {
                let dsl = format!(
                    "@clip \"{channel} · filter — Cutoff\" | automation: {address}.fx(filter).\"Cutoff\"#51, receiver: \"clap:{class}\", hold, length: 4q\n  @0 0.25\n@track \"{channel} · filter — Cutoff\"\n  clip: \"{channel} · filter — Cutoff\" [1:1 - 2:1]"
                );
                edit_change(
                    surface,
                    &rig,
                    "author-hosted-lane",
                    json!({"op":"insert","dsl":dsl}),
                );
            }
            assert_eq!(rig.revision(), revision + 1, "{surface:?} {selector}");
            let source = rig.source();
            assert!(
                source.contains(&format!("{address}.fx(filter).\"Cutoff\"#51")),
                "{surface:?} {source}"
            );
            assert!(
                source.contains(&format!("receiver: \"clap:{class}\"")),
                "{surface:?} {source}"
            );
            let inner = rig.state().lock_inner();
            let document = inner.authored.as_ref().unwrap();
            let project = &document.project;
            assert!(document.dormant_hosted_automation.is_empty());
            assert_eq!(chain.effects(project).unwrap()[1].id, id);
            let definition = project.clips.last().unwrap();
            let ClipContent::Automation(lane) = &definition.content else {
                panic!("expected a captured automation clip");
            };
            assert!(lane.hold);
            let [point] = lane.points.as_slice() else {
                panic!("expected one captured value");
            };
            assert_eq!(point.value, oc_dsl::authored::Value::Number(0.25));
            let [placement] = project.tracks.last().unwrap().placements.as_slice() else {
                panic!("expected one placement for the captured automation");
            };
            assert_eq!(
                project.placement_window(placement).unwrap(),
                (
                    oc_dsl::units::Rational::zero(),
                    oc_dsl::units::Rational::new(4, 1).unwrap()
                )
            );
            let lowered = project.lower().unwrap();
            let lanes = lowered
                .buses
                .iter()
                .flat_map(|bus| &bus.automation)
                .chain(lowered.master.iter().flat_map(|master| &master.automation))
                .collect::<Vec<_>>();
            assert_eq!(lanes.len(), 1, "{surface:?} {selector}");
            assert!(
                lanes[0].param.starts_with("fx2.native_clap_"),
                "{surface:?} {selector}"
            );
        }
    }
}
