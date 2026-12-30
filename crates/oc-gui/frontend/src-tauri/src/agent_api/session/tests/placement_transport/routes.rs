//! Compare authored routing changes reached through mixer commands and local DSL edits.
use super::*;
use crate::{commands, state::clip_document::Issue};
use oc_dsl::authored::{ClipContent, Level, Project};

const ROUTES: &str = r#"@ocp "0.1.0"
@preset p | source: builtin, plugin: "builtin.open_synth"
  effects:
    - shape | gain: factor=0.75
    - receive | compression: ratio=4:1
@bus room
  effects:
    - duck | compression: ratio=4:1
@bus back | routes: [clip(song).x.out(main).fx(receive).sidechain1]
@clip song
  - x | preset: p, routes: [room: {level: -3dB, tap: pre, name: dry}] // sends
    @0 C4 q // note
@track Row
  clip: song [0 - 1]
  clip: song [1 - 2]
"#;

fn project(rig: &Rig) -> Project {
    rig.state()
        .lock_inner()
        .authored
        .as_ref()
        .unwrap()
        .project
        .clone()
}

fn base(rig: &Rig) -> Value {
    json!(commands::DocumentBase::capture(&rig.state().lock_inner()))
}

fn instrument(project: &Project, numbered: bool) -> Value {
    let clip = &project.clips[0];
    let ClipContent::Instrument(score) = &clip.content else {
        panic!("expected an instrument clip");
    };
    json!({
        "kind":"instrument","clip_id":clip.id,"instrument_id":score.instruments[0].id,
        "output_id":numbered.then(|| score.outputs[0].id),
    })
}

fn bus(project: &Project, name: &str) -> Value {
    let bus = project.buses.iter().find(|bus| bus.name == name).unwrap();
    json!({"kind":"bus","bus_id":bus.id})
}

fn output(rig: &Rig, base: Value, action: Value) -> std::result::Result<(), Issue> {
    let mut request = instrument(&project(rig), false);
    request.as_object_mut().unwrap().remove("kind");
    request["base"] = base;
    request["scope"] = json!("definition");
    request["action"] = action;
    tauri::async_runtime::block_on(commands::clip_edit_output(
        serde_json::from_value(request).unwrap(),
        rig.app.state::<AppState>(),
        rig.app.clone(),
    ))
    .map(drop)
}

fn mixer(rig: &Rig, node: Value, change: Value) -> std::result::Result<(), Issue> {
    let request =
        serde_json::from_value(json!({"base":base(rig),"node":node,"change":change})).unwrap();
    tauri::async_runtime::block_on(commands::clip_edit_mixer_node(
        request,
        rig.app.state::<AppState>(),
    ))
    .map(drop)
}

fn manage(rig: &Rig, action: Value) -> std::result::Result<(), Issue> {
    let request = serde_json::from_value(json!({"base":base(rig),"action":action})).unwrap();
    tauri::async_runtime::block_on(commands::clip_manage_bus(
        request,
        rig.app.state::<AppState>(),
    ))
    .map(drop)
}

fn replace(selector: &str, dsl: &str) -> Value {
    json!({"op":"replace","selector":selector,"dsl":dsl})
}

fn insert(dsl: &str) -> Value {
    json!({"op":"insert","dsl":dsl})
}

fn batch(changes: Vec<Value>) -> Value {
    json!({"op":"batch","selector":"project","changes":changes})
}

fn edit(
    surface: Surface,
    rig: &Rig,
    id: &str,
    changes: Vec<Value>,
    desktop: impl FnOnce() -> std::result::Result<(), Issue>,
) -> String {
    let revision = rig.revision();
    if matches!(surface, Surface::Desktop) {
        desktop().unwrap();
    } else {
        surface.edit(rig, id, batch(changes));
    }
    assert_eq!(rig.revision(), revision + 1, "{surface:?} {id}");
    oc_dsl::authored::serialize(&project(rig))
}

fn refused_tool(
    surface: Surface,
    rig: &Rig,
    id: &str,
    stamp: &Value,
    changes: Vec<Value>,
) -> Value {
    let mut args = batch(changes);
    args["document_start"] = stamp["document_start"].clone();
    args["expected_revision"] = stamp["revision"].clone();
    args["expected_content_epoch"] = stamp["content_epoch"].clone();
    let failure = if matches!(surface, Surface::Panel) {
        crate::agent_tools::clips::dispatch(rig.state(), ToolId::ClipEdit, &args, "agent").unwrap()
    } else {
        rig.call(id, "edit", args)
    };
    assert_eq!(failure["ok"], false, "{surface:?} {id} {failure}");
    failure
        .get("tool_code")
        .or_else(|| failure.get("code"))
        .filter(|code| code.is_string())
        .unwrap_or_else(|| panic!("{surface:?} {id} {failure}"))
        .clone()
}

fn readback(surface: Surface, rig: &Rig) {
    let source = rig.source();
    if !matches!(surface, Surface::Desktop) {
        let read = surface.invoke(rig, "routing-readback", ToolId::ProjectDsl, json!({}));
        assert_eq!(read["dsl"], source, "{surface:?} {read}");
        assert_eq!(read["revision"], rig.revision(), "{surface:?} {read}");
    }
    let reopened = oc_dsl::authored::parse(&source).unwrap();
    assert_eq!(
        oc_dsl::authored::serialize(&reopened),
        oc_dsl::authored::serialize(&project(rig)),
        "{surface:?} reopened source"
    );
}

fn song(routes: &str, volume: &str) -> Value {
    replace(
        "clip(song)",
        &format!("@clip song\n  - x | preset: p{volume}, routes: [{routes}] // sends\n    @0 C4 q"),
    )
}

fn routes_trace(surface: Surface) -> Vec<String> {
    let dir = tempfile::tempdir().unwrap();
    let (_rig_history, rig) = surface.rig(dir.path(), ROUTES);
    let first = base(&rig);
    let dry = "room: {level: -3dB, tap: pre, name: dry}";
    let to_master = "master: {level: -3dB, tap: pre, name: dry}";
    let initial = project(&rig);
    let room = initial.buses.iter().find(|bus| bus.name == "room").unwrap();
    let receiver = json!({"kind":"bus","bus_id":room.id,"effect_id":room.effects[0].id});
    let detector = |input, label| json!({"kind":"detector","receiver":receiver,"input":input,"port_label":label});
    let back = bus(&initial, "back");
    let original = rig.source();
    let initial_undo = rig.state().lock_inner().undo.total_levels();
    if matches!(surface, Surface::Desktop) {
        let ports = serde_json::from_value(json!({"base":first,"receiver":receiver})).unwrap();
        assert_eq!(
            tauri::async_runtime::block_on(commands::clip_detector_ports(ports, rig.app.clone()))
                .unwrap(),
            ["Key"]
        );
        for (action, code) in [
            (
                json!({"kind":"add","to":detector(2,"Key")}),
                "clip.detector_input",
            ),
            (
                json!({"kind":"add","to":detector(1,"Wrong port")}),
                "clip.detector_stale",
            ),
            (
                json!({"kind":"retarget","index":8,"to":{"kind":"new_bus","name":"NeverCreated"}}),
                "clip.target",
            ),
            (json!({"kind":"add","to":back}), "authored.routing_cycle"),
        ] {
            assert_eq!(output(&rig, first.clone(), action).unwrap_err().code, code);
        }
    } else {
        assert_eq!(
            refused_tool(
                surface,
                &rig,
                "cycle",
                &first,
                vec![
                    song(&format!("{dry}, back"), ""),
                    insert("@bus NeverCreated"),
                ]
            ),
            "authored.routing_cycle"
        );
    }
    assert_eq!(rig.source(), original);
    assert_eq!(rig.state().lock_inner().undo.total_levels(), initial_undo);
    assert!(
        !project(&rig)
            .buses
            .iter()
            .any(|bus| bus.name == "NeverCreated")
    );
    let mut trace = Vec::new();
    for (id, action, changes) in [
        (
            "add-master",
            json!({"kind":"add","to":{"kind":"master"}}),
            vec![song(&format!("{dry}, master"), "")],
        ),
        (
            "retarget-new-bus",
            json!({"kind":"retarget","index":1,"to":{"kind":"new_bus","name":"Hall"}}),
            vec![song(&format!("{dry}, Hall"), ""), insert("@bus Hall")],
        ),
        (
            "add-detector",
            json!({"kind":"add","to":detector(1,"Key")}),
            vec![song(
                &format!("{dry}, Hall, bus(room).fx(duck).sidechain1"),
                "",
            )],
        ),
        (
            "remove-bus-send",
            json!({"kind":"remove","index":1}),
            vec![song(&format!("{dry}, bus(room).fx(duck).sidechain1"), "")],
        ),
        (
            "retarget-master",
            json!({"kind":"retarget","index":0,"to":{"kind":"master"}}),
            vec![song(
                &format!("{to_master}, bus(room).fx(duck).sidechain1"),
                "",
            )],
        ),
        (
            "add-existing-bus",
            json!({"kind":"add","to":bus(&initial, "room")}),
            vec![song(
                &format!("{to_master}, bus(room).fx(duck).sidechain1, room"),
                "",
            )],
        ),
        (
            "edge-level",
            json!({"kind":"level","index":1,"db":-7.5}),
            vec![song(
                &format!("{to_master}, bus(room).fx(duck).sidechain1: -7.5dB, room"),
                "",
            )],
        ),
        (
            "output-gain",
            json!({"kind":"gain","db":-4.5}),
            vec![song(
                &format!("{to_master}, bus(room).fx(duck).sidechain1: -7.5dB, room"),
                ", vol: -4.5dB",
            )],
        ),
    ] {
        let stamped_routes = base(&rig);
        trace.push(edit(surface, &rig, id, changes, || {
            output(&rig, stamped_routes.clone(), action)
        }));
        if id == "remove-bus-send" {
            let unchanged = rig.source();
            let levels = rig.state().lock_inner().undo.total_levels();
            if matches!(surface, Surface::Desktop) {
                let stale = json!({"kind":"level","index":1,"db":-8});
                assert_eq!(
                    output(&rig, stamped_routes.clone(), stale)
                        .unwrap_err()
                        .code,
                    "clip.stale"
                );
                for action in [
                    json!({"kind":"level","index":8,"db":-8}),
                    json!({"kind":"retarget","index":8,"to":{"kind":"master"}}),
                    json!({"kind":"remove","index":8}),
                ] {
                    assert_eq!(
                        output(&rig, base(&rig), action).unwrap_err().code,
                        "clip.target"
                    );
                }
            } else {
                assert_eq!(
                    refused_tool(
                        surface,
                        &rig,
                        "stale-routes",
                        &stamped_routes,
                        vec![song(
                            &format!("{dry}, Hall: -8dB, bus(room).fx(duck).sidechain1"),
                            "",
                        )]
                    ),
                    if matches!(surface, Surface::Panel) {
                        "clip.stale"
                    } else {
                        "stale"
                    }
                );
            }
            assert_eq!(rig.source(), unchanged);
            assert_eq!(rig.state().lock_inner().undo.total_levels(), levels);
        }
    }
    let published = project(&rig);
    let ClipContent::Instrument(score) = &published.clips[0].content else {
        panic!("expected a score")
    };
    let mix = score.instruments[0].main_mix.as_ref().unwrap();
    let sends = mix.routes.effective();
    assert_eq!(mix.gain, Some(Level::Db(-4.5)));
    assert_eq!(sends[0].name.as_deref(), Some("dry"));
    assert_eq!(sends[0].level, Some(Level::Db(-3.0)));
    assert_eq!(
        sends[1].destination.canonical_text(),
        "bus(room).fx(duck).sidechain1"
    );
    assert_eq!(sends[1].level, Some(Level::Db(-7.5)));
    assert_eq!(published.tracks[0].placements, initial.tracks[0].placements);
    assert_eq!(rig.source().matches("C4 q // note").count(), 1);
    assert_eq!(rig.source().matches("// note").count(), 1);
    readback(surface, &rig);
    trace
}

#[test]
fn clip_output_routes_agree_after_each_change_and_reject_stale_order() {
    let expected = routes_trace(Surface::Standalone);
    for surface in Surface::ALL.into_iter().skip(1) {
        assert_eq!(routes_trace(surface), expected, "{surface:?}");
    }
}

fn effects_trace(surface: Surface) -> Vec<String> {
    let dir = tempfile::tempdir().unwrap();
    let (_rig_history, rig) = surface.rig(dir.path(), ROUTES);
    let authored = project(&rig);
    let preset = &authored.presets[0];
    let shape = preset.effects[0].chain[0].id;
    let receive = preset.effects[0].chain[1].id;
    let set = |effect, setting| json!({"kind":"effect","preset_id":preset.id,"effect_id":effect,"setting":setting});
    let append = |device| json!({"kind":"append_effect","preset_id":preset.id,"device":device});
    if matches!(surface, Surface::Desktop) {
        let unchanged = rig.source();
        let levels = rig.state().lock_inner().undo.total_levels();
        for (action, code) in [
            (
                set(receive, json!({"kind":"factor","value":0.5})),
                "clip.target",
            ),
            (
                set(shape, json!({"kind":"factor","value":400})),
                "clip.fx_range",
            ),
        ] {
            assert_eq!(output(&rig, base(&rig), action).unwrap_err().code, code);
        }
        assert_eq!(rig.source(), unchanged);
        assert_eq!(rig.state().lock_inner().undo.total_levels(), levels);
    }
    let mut trace = Vec::new();
    for (id, action, lines) in [
        (
            "factor",
            set(shape, json!({"kind":"factor","value":0.5})),
            "    - shape | gain: factor=0.5\n    - receive | compression: ratio=4:1",
        ),
        (
            "bypass",
            set(shape, json!({"kind":"bypass","value":true})),
            "    - shape | gain: factor=0.5, bypass=true\n    - receive | compression: ratio=4:1",
        ),
        (
            "append-gain",
            append("gain"),
            "    - shape | gain: factor=0.5, bypass=true\n    - receive | compression: ratio=4:1\n    - gain:",
        ),
        (
            "append-compression",
            append("compression"),
            "    - shape | gain: factor=0.5, bypass=true\n    - receive | compression: ratio=4:1\n    - gain:\n    - compression: bypass=true",
        ),
    ] {
        let dsl = format!(
            "@preset p | source: builtin, plugin: \"builtin.open_synth\"\n  effects:\n{lines}"
        );
        trace.push(edit(
            surface,
            &rig,
            id,
            vec![replace("preset(p)", &dsl)],
            || output(&rig, base(&rig), action),
        ));
    }
    let next = project(&rig);
    let chain = &next.presets[0].effects[0].chain;
    assert_eq!(chain.len(), 4);
    assert_eq!(chain[0].id, shape);
    assert_eq!(chain[1], preset.effects[0].chain[1]);
    assert_eq!(chain[2].device, oc_dsl::ast::EffectType::Gain);
    assert!(chain[2].attributes.is_empty());
    assert_eq!(chain[3].device, oc_dsl::ast::EffectType::Compression);
    assert_eq!(chain[3].attributes.len(), 1);
    assert_eq!(
        chain[3].attributes[0].1,
        oc_dsl::authored::Value::Bool(true)
    );
    assert_eq!(next.clips, authored.clips);
    assert_eq!(next.buses, authored.buses);
    readback(surface, &rig);
    trace
}

#[test]
fn output_insert_settings_and_limited_append_agree_across_surfaces() {
    let expected = effects_trace(Surface::Standalone);
    for surface in Surface::ALL.into_iter().skip(1) {
        assert_eq!(effects_trace(surface), expected, "{surface:?}");
    }
}

const MIXER: &str = r#"@ocp "0.1.0"
@preset p | source: clap, plugin: "fixture.instrument"
  effects:
    out(2):
      - duck | compression: ratio=4:1
@bus room
@bus key | routes: [clip(song).x.out(out2).fx(duck).sidechain1: {level: -9dB, tap: pre}, master] // key
@clip song
  - x | preset: p, vol: -1dB, routes: [master] // main
    @0 C4 q
  - x.out2 | routes: [room: {level: -2dB, name: signal}] // secondary
@clip hit | sample: "beat.wav"
  gain: -1dB
@track Row
  clip: song [0 - 1]
  clip: hit [1 - 2]
"#;

fn mixer_trace(surface: Surface) -> Vec<String> {
    let dir = tempfile::tempdir().unwrap();
    let wav = oc_engine::wav::mono_wav_bytes(&vec![0.125; 24000], 48000).unwrap();
    fs::write(dir.path().join("beat.wav"), wav).unwrap();
    let (_rig_history, rig) = surface.rig(dir.path(), MIXER);
    let initial = project(&rig);
    let room = bus(&initial, "room");
    let key = bus(&initial, "key");
    let out2 = instrument(&initial, true);
    let sample = json!({"kind":"sample","clip_id":initial.clips[1].id});
    let master = json!({"kind":"master"});
    let gain = |db| json!({"kind":"gain","db":db});
    let input = |source, db| json!({"kind":"input","source":source,"index":0,"db":db});
    let song = |secondary| {
        let fragment = MIXER
            .split_once("@clip song")
            .unwrap()
            .1
            .split_once("@clip hit")
            .unwrap()
            .0;
        replace(
            "clip(song)",
            &format!(
                "@clip song{}",
                fragment.replace(
                    "  - x.out2 | routes: [room: {level: -2dB, name: signal}] // secondary",
                    secondary,
                )
            ),
        )
    };
    let mut trace = Vec::new();
    for (id, node, change, declaration) in [
        (
            "master-gain",
            master.clone(),
            gain(-2),
            insert("@master | volume: -2dB"),
        ),
        (
            "bus-gain",
            room.clone(),
            gain(-3),
            replace("bus(room)", "@bus room | vol: -3dB"),
        ),
        (
            "instrument-output-gain",
            out2.clone(),
            gain(-4),
            song("  - x.out2 | vol: -4dB, routes: [room: {level: -2dB, name: signal}]"),
        ),
        (
            "sample-output-gain",
            sample.clone(),
            gain(-5),
            replace(
                "clip(hit)",
                "@clip hit | sample: \"beat.wav\"\n  gain: -1dB\n  vol: -5dB",
            ),
        ),
        (
            "bus-source-sidechain",
            out2.clone(),
            input(key, -6),
            replace(
                "bus(key)",
                "@bus key | routes: [clip(song).x.out(out2).fx(duck).sidechain1: {level: -6dB, tap: pre}, master]",
            ),
        ),
        (
            "sample-source-master",
            master.clone(),
            input(sample, -7),
            replace(
                "clip(hit)",
                "@clip hit | sample: \"beat.wav\"\n  gain: -1dB\n  vol: -5dB\n  routes: [master: -7dB]",
            ),
        ),
        (
            "instrument-source-bus",
            room.clone(),
            input(out2.clone(), -8),
            song("  - x.out2 | vol: -4dB, routes: [room: {level: -8dB, name: signal}]"),
        ),
    ] {
        trace.push(edit(surface, &rig, id, vec![declaration], || {
            mixer(&rig, node, change)
        }));
    }
    let before = rig.source();
    let levels = rig.state().lock_inner().undo.total_levels();
    if matches!(surface, Surface::Desktop) {
        assert_eq!(
            mixer(&rig, master, input(out2, -10)).unwrap_err().code,
            "clip.target",
        );
        assert_eq!(
            manage(&rig, json!({"kind":"delete","bus_id":room["bus_id"]}))
                .unwrap_err()
                .code,
            "clip.bus_in_use",
        );
    } else {
        assert_eq!(
            refused_tool(
                surface,
                &rig,
                "delete-in-use",
                &base(&rig),
                vec![json!({"op":"remove","selector":"bus(room)"})]
            ),
            "authored.unknown_route"
        );
    }
    assert_eq!(rig.source(), before);
    assert_eq!(rig.state().lock_inner().undo.total_levels(), levels);

    trace.push(edit(
        surface,
        &rig,
        "create-bus",
        vec![insert("@bus Spare")],
        || manage(&rig, json!({"kind":"create","name":"Spare"})),
    ));
    let spare = bus(&project(&rig), "Spare");
    trace.push(edit(
        surface,
        &rig,
        "mute-bus",
        vec![replace("bus(Spare)", "@bus Spare | mute")],
        || {
            manage(
                &rig,
                json!({"kind":"set_mute","bus_id":spare["bus_id"],"muted":true}),
            )
        },
    ));
    assert!(
        project(&rig)
            .buses
            .iter()
            .any(|bus| bus.name == "Spare" && bus.muted)
    );
    trace.push(edit(
        surface,
        &rig,
        "delete-unused",
        vec![json!({"op":"remove","selector":"bus(Spare)"})],
        || manage(&rig, json!({"kind":"delete","bus_id":spare["bus_id"]})),
    ));
    assert_eq!(trace[6], trace[9]);
    if matches!(surface, Surface::Desktop) {
        assert_eq!(rig.source(), before);
    }
    for comment in ["// key", "// main", "// secondary"] {
        assert_eq!(
            rig.source().matches(comment).count(),
            1,
            "{surface:?} {comment}"
        );
    }
    let next = project(&rig);
    let ClipContent::Instrument(score) = &next.clips[0].content else {
        panic!("expected a score")
    };
    let main = score.instruments[0].main_mix.as_ref().unwrap();
    assert_eq!(main.gain, Some(Level::Db(-1.0)));
    assert_eq!(main.routes.effective()[0].level, None);
    let secondary = &score.outputs[0].mix;
    assert_eq!(secondary.gain, Some(Level::Db(-4.0)));
    assert_eq!(secondary.routes.effective()[0].level, Some(Level::Db(-8.0)));
    assert_eq!(
        secondary.routes.effective()[0].name.as_deref(),
        Some("signal")
    );
    let sends = next.buses[1].mix.routes.effective();
    let original = initial.buses[1].mix.routes.effective();
    assert_eq!(sends[0].destination, original[0].destination);
    assert_eq!(sends[0].tap, original[0].tap);
    assert_eq!(sends[0].level, Some(Level::Db(-6.0)));
    assert_eq!(sends[1], original[1]);
    let ClipContent::Sample(sample) = &next.clips[1].content else {
        panic!("expected a sample")
    };
    assert_eq!(sample.gain, Some(Level::Db(-1.0)));
    assert_eq!(sample.mix.gain, Some(Level::Db(-5.0)));
    assert_eq!(
        sample.mix.routes.effective()[0].level,
        Some(Level::Db(-7.0))
    );
    readback(surface, &rig);
    trace
}

#[test]
fn mixer_nodes_and_bus_lifecycle_agree_with_dsl_edits() {
    let expected = mixer_trace(Surface::Standalone);
    for surface in Surface::ALL.into_iter().skip(1) {
        assert_eq!(mixer_trace(surface), expected, "{surface:?}");
    }
}
