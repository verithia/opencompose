//! Desktop preset actions with scoped readback through the agent clients.
use super::*;
use crate::{commands, state::clip_document::Issue};
use oc_dsl::{ast::ParamValue, authored};

const SOURCE: &str = r#"@ocp "0.1.0"
@preset lead | source: builtin, plugin: "builtin.open_synth"
  params: {filter.cutoff: 2kHz, filter.model: 0}
@kit drums
  pad kick | note: C2
@clip line
  - voice | preset: lead
    @0 C4 q
@track lead
  clip: line [0 - 1]
"#;

fn snapshot(rig: &Rig) -> (commands::DocumentBase, String, usize) {
    let inner = rig.state().lock_inner();
    (
        commands::DocumentBase::capture(&inner),
        inner.dsl_source.to_string(),
        inner.undo.applied_level(),
    )
}

fn desktop_randomize(
    rig: &Rig,
    base: commands::DocumentBase,
    name: &str,
    seed: u64,
) -> std::result::Result<(), Issue> {
    let request = serde_json::from_value(json!({
        "base":base, "preset_name":name, "action":{"kind":"randomize", "seed":seed}
    }))
    .unwrap();
    tauri::async_runtime::block_on(commands::clip_edit_preset(
        request,
        rig.app.state::<AppState>(),
    ))
    .map(|_| ())
}

fn patch_readback(rig: &Rig, surface: Surface, id: &str) -> Vec<(String, ParamValue)> {
    let (preset_id, params, lowered) = {
        let inner = rig.state().lock_inner();
        let doc = inner.authored.as_ref().unwrap();
        let preset = &doc.project.presets[0];
        let placement = doc.project.tracks[0].placements[0].id;
        let key = authored::lowering::performance_key("line", "voice", placement);
        let lowered = inner
            .project
            .presets
            .iter()
            .find(|p| p.name == key)
            .unwrap();
        assert!(doc.playback_gap.is_none(), "{:?}", doc.playback_gap);
        (preset.id, preset.params.clone(), lowered.params.clone())
    };
    let reply = surface.invoke(
        rig,
        id,
        ToolId::ProjectExtract,
        json!({"path":format!("preset:{}", preset_id.0)}),
    );
    assert_eq!(reply["revision"], rig.revision(), "{surface:?} {reply}");
    assert!(reply["playback_gap"].is_null(), "{surface:?} {reply}");
    let extracted = authored::parse(reply["dsl_text"].as_str().unwrap()).unwrap();
    let [preset] = extracted.presets.as_slice() else {
        panic!("{surface:?} {reply}");
    };
    assert_eq!(preset.name, "lead");
    assert_eq!(preset.params, params);
    for (key, value) in &preset.params {
        let key = key.canonical_text();
        let expected = commands::authored_to_param_value(value).unwrap();
        assert!(expected.as_f64().is_some(), "{surface:?} {key}");
        assert_eq!(
            lowered
                .iter()
                .find(|(name, _)| *name == key)
                .and_then(|(_, value)| value.as_f64()),
            expected.as_f64(),
            "{surface:?} {key}"
        );
    }
    lowered
}

#[test]
fn desktop_seeded_randomize_publishes_a_deterministic_patch_to_agent_readers() {
    let dir = tempfile::tempdir().unwrap();
    let (_rig_history, rig) = Surface::Attached.rig(dir.path(), SOURCE);
    let before = snapshot(&rig);
    let initial = patch_readback(&rig, Surface::Attached, "before-randomize");
    let revision = rig.revision();
    assert_eq!(
        desktop_randomize(&rig, before.0, "drums", 42)
            .unwrap_err()
            .code,
        "clip.preset_kind"
    );
    assert_eq!(snapshot(&rig), before);

    desktop_randomize(&rig, before.0, "lead", 42).unwrap();
    assert_eq!(rig.revision(), revision + 1);
    let after = snapshot(&rig);
    assert_eq!(after.2, before.2 + 1);
    let attached = patch_readback(&rig, Surface::Attached, "randomized");
    assert_ne!(attached, initial);
    assert_eq!(patch_readback(&rig, Surface::Panel, "randomized"), attached);
    let cutoff = |params: &[(String, ParamValue)]| {
        params
            .iter()
            .find(|(key, _)| key == "filter.cutoff")
            .unwrap()
            .1
            .as_f64()
            .unwrap()
    };
    assert_eq!(cutoff(&initial), 2_000.0);
    let span = 2.0_f64.powf(1.5);
    assert!((2_000.0 / span..=2_000.0 * span).contains(&cutoff(&attached)));

    let repeat_dir = tempfile::tempdir().unwrap();
    let (_repeat_history, repeat) = Surface::Desktop.rig(repeat_dir.path(), SOURCE);
    desktop_randomize(&repeat, snapshot(&repeat).0, "lead", 42).unwrap();
    assert_eq!(repeat.source(), after.1);

    let reopened_dir = tempfile::tempdir().unwrap();
    let (_reopened_history, reopened) = Surface::Standalone.rig(reopened_dir.path(), &after.1);
    assert_eq!(
        patch_readback(&reopened, Surface::Standalone, "randomized"),
        attached
    );
}

#[test]
fn desktop_macro_learn_publishes_the_route_and_its_removal_to_agent_readers() {
    let dir = tempfile::tempdir().unwrap();
    let (_rig_history, rig) = Surface::Attached.rig(dir.path(), SOURCE);
    let original = snapshot(&rig);
    let revision = rig.revision();
    let initial = patch_readback(&rig, Surface::Attached, "before-learn");
    let learn = |control: &str| {
        tauri::async_runtime::block_on(commands::clip_macro_learn(
            snapshot(&rig).0,
            "lead".into(),
            1,
            control.into(),
            rig.app.state::<AppState>(),
        ))
        .unwrap()
        .result
    };
    let bound = learn("filter.cutoff");
    assert_eq!(json!(bound.status), "bound");
    assert_eq!(bound.slot, Some(1));
    let attached = patch_readback(&rig, Surface::Attached, "learned");
    assert_eq!(patch_readback(&rig, Surface::Panel, "learned"), attached);
    let source = oc_synth::synth::macro_mod_source(0).unwrap();
    let source = f64::from(oc_synth::synth::mod_source_value(source));
    let destination = oc_engine::dsp::schema::synth::learn_destination("filter.cutoff").unwrap();
    assert_eq!(bound.source, Some(source as usize));
    assert_eq!(bound.destination, Some(destination));
    for (key, value) in [
        ("mod.1.source", source),
        ("mod.1.destination", destination as f64),
        ("mod.1.amount", 0.5),
    ] {
        assert!(
            attached
                .iter()
                .any(|(k, v)| k == key && v.as_f64() == Some(value))
        );
    }
    assert_eq!(rig.revision(), revision + 1);
    let learned = snapshot(&rig);
    assert_eq!(learned.2, original.2 + 1);
    assert_eq!(json!(learn("nonexistent.param").status), "unsupported");
    assert_eq!(snapshot(&rig), learned);

    {
        let reopened_dir = tempfile::tempdir().unwrap();
        let (_reopened_history, reopened) =
            Surface::Standalone.rig(reopened_dir.path(), &learned.1);
        assert_eq!(
            patch_readback(&reopened, Surface::Standalone, "learned"),
            attached
        );
    }

    let unbound = learn("filter.cutoff");
    assert_eq!(json!(unbound.status), "unbound");
    assert_eq!(unbound.slot, bound.slot);
    assert_eq!(unbound.destination, bound.destination);
    assert_eq!(unbound.source, bound.source);
    assert_eq!(rig.revision(), revision + 2);
    assert_eq!(snapshot(&rig).2, original.2 + 2);
    for surface in [Surface::Attached, Surface::Panel] {
        assert_eq!(patch_readback(&rig, surface, "unlearned"), initial);
    }
}

#[test]
fn agent_patch_actions_share_desktop_parameters_and_restore_original_source() {
    let desktop = tempfile::tempdir().unwrap();
    let (_history, reference) = Surface::Desktop.rig(desktop.path(), SOURCE);
    desktop_randomize(&reference, snapshot(&reference).0, "lead", 42).unwrap();
    let expected = patch_readback(&reference, Surface::Panel, "reference");
    drop(reference);
    drop(_history);
    for surface in [Surface::Standalone, Surface::Attached, Surface::Panel] {
        let dir = tempfile::tempdir().unwrap();
        let (_history, rig) = surface.rig(dir.path(), SOURCE);
        let learn = json!({"op":"batch","selector":"project","changes":[
            {"op":"macro_learn","selector":"preset(lead)","macro_index":1,"control":"filter.cutoff"}
        ]});
        let bound = surface.edit(&rig, "bind", learn.clone());
        assert_eq!(
            bound["macro_results"][0]["status"], "bound",
            "{surface:?} {bound}"
        );
        assert_eq!(bound["macro_results"][0]["slot"], 1);
        assert!(rig.source().contains("mod.1.amount"));
        let removed = surface.edit(&rig, "unbind", learn);
        assert_eq!(removed["macro_results"][0]["status"], "unbound");
        assert!(!rig.source().contains("mod.1."));
        let previous = rig.source();
        let result = surface.edit(
            &rig,
            "random",
            json!({"op":"batch","selector":"project","changes":[
                {"op":"randomize_preset","selector":"preset(lead)","seed":42}
            ]}),
        );
        assert_eq!(result["variation_seeds"], json!([42]));
        assert_eq!(patch_readback(&rig, surface, "edited"), expected);
        let after = rig.source();
        assert_eq!(snapshot(&rig).2, 3);
        surface.invoke(
            &rig,
            "undo-seed",
            ToolId::Undo,
            json!({"expected_revision":rig.revision()}),
        );
        assert_eq!(rig.source(), previous);
        surface.invoke(
            &rig,
            "redo-seed",
            ToolId::Redo,
            json!({"expected_revision":rig.revision()}),
        );
        assert_eq!(rig.source(), after);
    }
}

#[test]
fn preset_batch_refuses_two_writers_even_when_the_parameters_are_absent() {
    let dir = tempfile::tempdir().unwrap();
    let source = SOURCE.replace("  params: {filter.cutoff: 2kHz, filter.model: 0}\n", "");
    let (_history, rig) = Surface::Standalone.rig(dir.path(), &source);
    let base = Surface::Standalone.invoke(&rig,"base",ToolId::ClipQuery,
        json!({"op":"preset_check","selector":"clip(line).instrument(voice)","preset":"preset(lead)"}));
    let args = json!({
        "op":"batch","selector":"project","document_start":base["document_start"],
        "expected_revision":base["revision"],"expected_content_epoch":base["content_epoch"],
        "changes":[
            {"op":"randomize_preset","selector":"preset(lead)","seed":42},
            {"op":"macro_learn","selector":"preset(lead)","macro_index":2,"control":"filter.cutoff"}
        ]
    });
    let refused = rig.call("overlap", "edit", args);
    assert_eq!(refused["tool_code"], "clip.overlapping_owners", "{refused}");
    assert_eq!(rig.source(), source);
    assert_eq!(snapshot(&rig).2, 0);
}
