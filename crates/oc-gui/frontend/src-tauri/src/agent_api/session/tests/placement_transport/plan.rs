//! Compare edits after a desktop replacement plan has resolved its receiver.
use super::*;
use oc_dsl::authored::{ClipContent, Project};

const SOURCE: &str = r#"@ocp "0.1.0"
@kit original
  pad kick | note: C2
  pad snare | note: D2
@kit replacement
  pad bd | note: C2
  pad snare | note: E2
@preset old | source: builtin, plugin: "builtin.open_synth" // Keep the source recipe
@kit compatible
  pad kick | note: C2
  pad snare | note: D2
@preset bound | source: builtin, plugin: "builtin.open_synth"
  params: {filter.cutoff: 2kHz}
@control_link sweep | from: cc(74, 1)
  -> target: preset(bound).filter.cutoff, formula: linear
@clip groove
  - drums | preset: original, ch: 10
    @0 kick q v=95
    @1 snare q v=80
@clip motif
  - lead | preset: old, ch: 3
    @0 [C4 E4] q v=70
@track drums
  clip: groove [0 - 2]
  clip: groove [4 - 6]
@track tune
  clip: motif [0 - 1]
"#;

const MAPPED: &str = r#"- drums | preset: replacement, ch: 10
    @0 bd q v=95
    @1 snare q v=80"#;

const SYNTH: &str = r#"@preset OpenSynth | source: builtin, plugin: "builtin.open_synth""#;

fn instrument(project: &Project, index: usize) -> &oc_dsl::authored::InstrumentDefinition {
    let ClipContent::Instrument(score) = &project.clips[index].content else {
        panic!("expected instrument content");
    };
    let [part] = score.instruments.as_slice() else {
        panic!("expected one instrument");
    };
    part
}

fn replacement_args(rig: &Rig, index: usize) -> Value {
    let inner = rig.state().lock_inner();
    let project = &inner.authored.as_ref().unwrap().project;
    let preset = &project.presets[if index == 0 { 0 } else { 2 }];
    json!({
        "base":crate::commands::DocumentBase::capture(&inner),"scope":"definition",
        "clip_id":project.clips[index].id,"instrument_id":instrument(project,index).id,
        "from_preset_id":preset.id
    })
}

fn replace_on_desktop(
    rig: &Rig,
    args: Value,
) -> std::result::Result<(), crate::state::clip_document::Issue> {
    let request = serde_json::from_value(args).unwrap();
    tauri::async_runtime::block_on(crate::commands::clip_replace_preset(
        request,
        rig.app.state::<AppState>(),
    ))
    .map(|_| ())
}

fn inspect_and_refuse_on_desktop(rig: &Rig) {
    let args = replacement_args(rig, 0);
    let revision = rig.revision();
    let undo = rig.state().lock_inner().undo.applied_level();
    let source = rig.source();
    let mut inspect = args.clone();
    inspect.as_object_mut().unwrap().remove("from_preset_id");
    let reply = tauri::async_runtime::block_on(crate::commands::clip_inspect_preset_replacement(
        serde_json::from_value(inspect).unwrap(),
        rig.app.state::<AppState>(),
    ))
    .unwrap();
    let by_name = |name| {
        reply
            .presets
            .iter()
            .find(|preset| preset.name == name)
            .unwrap()
    };
    assert_eq!(reply.current_preset_id, by_name("original").id);
    for (name, status) in [
        ("original", "current"),
        ("compatible", "compatible"),
        ("replacement", "needs_mapping"),
        ("old", "incompatible"),
        ("bound", "bound"),
    ] {
        let impact = &by_name(name).impact;
        assert_eq!(json!(impact.status), status, "{name}");
        assert_eq!(impact.affected_notes, 2, "{name}");
        assert_eq!(impact.used_pads.as_slice(), ["kick", "snare"], "{name}");
    }
    assert!(by_name("bound").impact.has_control_links);
    assert!(by_name("old").impact.family_change);
    let mapping = &by_name("replacement").impact;
    assert_eq!(mapping.target_pads, ["bd", "snare"]);
    assert_eq!(
        json!(mapping.mismatched_pads),
        json!([
            {"pad":"kick","note":36,"reason":{"kind":"missing"},"note_count":1},
            {"pad":"snare","note":38,"reason":{"kind":"note_changed","to_note":40},"note_count":1}
        ])
    );
    for (name, map, code) in [
        ("original", json!({}), "clip.target"),
        ("old", json!({}), "clip.preset_incompatible"),
        ("bound", json!({}), "clip.preset_bound"),
        (
            "replacement",
            json!({"kick":"bd"}),
            "clip.preset_incompatible",
        ),
        (
            "replacement",
            json!({"kick":"bd","snare":"missing"}),
            "clip.preset_incompatible",
        ),
    ] {
        let mut attempt = args.clone();
        attempt["preset_id"] = json!(by_name(name).id);
        attempt["pad_map"] = map;
        assert_eq!(
            replace_on_desktop(rig, attempt).unwrap_err().code,
            code,
            "{name}"
        );
        assert_eq!(rig.revision(), revision);
        assert_eq!(rig.state().lock_inner().undo.applied_level(), undo);
        assert_eq!(rig.source(), source);
    }
}

#[test]
fn preset_replacement_reuses_the_selected_kit_and_stages_a_new_synth_across_surfaces() {
    let compatible_kit = SOURCE.replace("preset: original,", "preset: compatible,");
    let updated_kit = SOURCE
        .replace("preset: original,", "preset: replacement,")
        .replace("@0 kick q", "@0 bd q");
    let updated_synth = format!(
        "{}\n{SYNTH}\n",
        updated_kit.replace("preset: old,", "preset: OpenSynth,")
    );
    for surface in Surface::ALL {
        let dir = tempfile::tempdir().unwrap();
        let (_rig_history, rig) = surface.rig(dir.path(), SOURCE);
        let original = rig
            .state()
            .lock_inner()
            .authored
            .as_ref()
            .unwrap()
            .project
            .clone();
        if matches!(surface, Surface::Desktop) {
            inspect_and_refuse_on_desktop(&rig);
        }
        for (index, id, changes, expected) in [
            (
                0,
                "compatible-kit",
                json!([{"op":"replace","selector":"clip(groove).instrument(drums)","dsl":MAPPED.replace("preset: replacement,", "preset: compatible,").replace("@0 bd q", "@0 kick q")}]),
                compatible_kit.as_str(),
            ),
            (
                0,
                "map-kit",
                json!([{"op":"replace","selector":"clip(groove).instrument(drums)","dsl":MAPPED}]),
                updated_kit.as_str(),
            ),
            (
                1,
                "create-synth",
                json!([
                    {"op":"replace","selector":"clip(motif).instrument(lead)","dsl":"- lead | preset: OpenSynth, ch: 3\n    @0 [C4 E4] q v=70"},
                    {"op":"insert","dsl":SYNTH}
                ]),
                updated_synth.as_str(),
            ),
        ] {
            let revision = rig.revision();
            let undo = rig.state().lock_inner().undo.applied_level();
            if matches!(surface, Surface::Desktop) {
                let mut args = replacement_args(&rig, index);
                match id {
                    "compatible-kit" => args["preset_id"] = json!(original.presets[3].id),
                    "map-kit" => {
                        args["from_preset_id"] = json!(original.presets[3].id);
                        args["preset_id"] = json!(original.presets[1].id);
                        args["pad_map"] = json!({"kick":"bd","snare":"snare"});
                    }
                    "create-synth" => args["source"] = json!({"kind":"synth"}),
                    _ => unreachable!(),
                }
                replace_on_desktop(&rig, args).unwrap();
            } else {
                surface.edit(
                    &rig,
                    id,
                    json!({"op":"batch","selector":"project","changes":changes}),
                );
            }
            assert_eq!(rig.revision(), revision + 1, "{surface:?} {id}");
            assert!(
                rig.source()
                    .starts_with(SOURCE.split_once("@clip").unwrap().0)
            );
            let inner = rig.state().lock_inner();
            assert_eq!(inner.undo.applied_level(), undo + 1);
            let project = &inner.authored.as_ref().unwrap().project;
            assert_eq!(project.tracks, original.tracks);
            assert_eq!(
                &project.presets[..original.presets.len()],
                original.presets.as_slice()
            );
            assert_eq!(project.clips.len(), original.clips.len());
            assert_eq!(project.clips[index].id, original.clips[index].id);
            assert_eq!(
                instrument(project, index).id,
                instrument(&original, index).id
            );
            let expected = oc_dsl::authored::parse(expected).unwrap();
            assert_eq!(
                oc_dsl::authored::serialize(project),
                oc_dsl::authored::serialize(&expected),
                "{surface:?} {id}"
            );
        }
    }
}

#[test]
fn agent_replacement_check_reports_the_desktop_policy_without_editing() {
    for surface in [Surface::Standalone, Surface::Attached, Surface::Panel] {
        let dir = tempfile::tempdir().unwrap();
        let (_history, rig) = surface.rig(dir.path(), SOURCE);
        let revision = rig.revision();
        for (name, status) in [
            ("original", "current"),
            ("compatible", "compatible"),
            ("replacement", "needs_mapping"),
            ("old", "incompatible"),
            ("bound", "bound"),
        ] {
            let result = surface.invoke(
                &rig,
                name,
                ToolId::ClipQuery,
                json!({
                    "op":"preset_check","selector":"clip(groove).instrument(drums)",
                    "preset":format!("preset({name})")
                }),
            );
            assert_eq!(result["status"], status, "{surface:?} {result}");
            assert_eq!(result["affected_notes"], 2);
            assert_eq!(result["current_preset_name"], "original");
            assert_eq!(result["revision"], revision);
            if status == "needs_mapping" {
                assert_eq!(result["target_pads"], json!(["bd", "snare"]));
                assert_eq!(
                    result["mismatched_pads"],
                    json!([
                        {"pad":"kick","note":36,"reason":{"kind":"missing"},"note_count":1},
                        {"pad":"snare","note":38,"reason":{"kind":"note_changed","to_note":40},"note_count":1}
                    ])
                );
            }
        }
        assert_eq!(rig.source(), SOURCE);
        assert_eq!(rig.state().lock_inner().undo.applied_level(), 0);
    }
}
