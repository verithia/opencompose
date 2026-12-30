use super::*;

fn fx_request(state: &AppState, slot: usize, setting: Value) -> OutputEdit {
    let (preset_id, effect_id) = {
        let inner = state.lock_inner();
        let preset = &inner.authored.as_ref().unwrap().project.presets[0];
        (preset.id, preset.effects[0].chain[slot].id)
    };
    request(
        state,
        json!({"kind":"effect","preset_id":preset_id,"effect_id":effect_id,"setting":setting}),
    )
}

#[test]
fn preset_bypass_keeps_the_insert_receiver_and_undoes_the_exact_row() {
    let source = SONG
        .replace("ratio=4:1\n@bus room", "ratio=4:1 // detector\n@bus room")
        .replace('\n', "\r\n");
    let (_dir, state) = opened(&source);
    let before = state
        .lock_inner()
        .authored
        .as_ref()
        .unwrap()
        .project
        .clone();
    let toggle = |value| fx_request(&state, 0, json!({"kind":"bypass","value":value}));
    let stale = toggle(true);
    let project = submit(&state, toggle(true)).unwrap();
    let old = &before.presets[0].effects[0].chain[0];
    let slot = &project.presets[0].effects[0].chain[0];
    assert_eq!(slot.id, old.id);
    assert_eq!(slot.label, old.label);
    assert_eq!(slot.attributes[0], old.attributes[0]);
    assert_eq!(slot.attributes[1].1, oc_dsl::authored::Value::Bool(true));
    assert_eq!(project.buses, before.buses);
    assert_eq!(project.clips, before.clips);
    assert_eq!(submit(&state, stale).unwrap_err().code, "clip.stale");
    let mut inner = state.lock_inner();
    assert!(inner.dsl_source.contains("bypass=true // detector\r\n"));
    assert_eq!(inner.undo.applied_level(), 1);
    inner.undo_step().unwrap();
    assert_eq!(inner.dsl_source, source);
}

fn append_request(state: &AppState, device: &str) -> OutputEdit {
    let preset_id = state
        .lock_inner()
        .authored
        .as_ref()
        .unwrap()
        .project
        .presets[0]
        .id;
    request(
        state,
        json!({"kind":"append_effect","preset_id":preset_id,"device":device}),
    )
}

#[test]
fn append_first_effect_is_a_single_reversible_edit_without_rewriting_the_recipe() {
    let input = r#"@preset p | source: builtin, plugin: "builtin.open_synth" // owner
// song
@clip song
  - x | preset: p
    @0 C4 q
@track row
  clip: song [0 - 1]
  clip: song [1 - 2]"#
        .replace('\n', "\r\n");
    let (_dir, state) = opened(&input);
    let stale = append_request(&state, "gain");
    let original = state
        .lock_inner()
        .authored
        .as_ref()
        .unwrap()
        .project
        .clone();
    let project = submit(&state, append_request(&state, "gain")).unwrap();
    assert_eq!(project.clips, original.clips);
    assert_eq!(project.presets.len(), 1);
    let group = &project.presets[0].effects[0];
    assert_eq!(group.selector, oc_dsl::authored::OutputSelector::Main);
    assert_eq!(group.chain.len(), 1);
    let fx = &group.chain[0];
    assert_eq!(fx.device, oc_dsl::ast::EffectType::Gain);
    assert!(fx.label.is_none() && fx.attributes.is_empty());
    assert!(fx.id.0 > original.checked_last_id().unwrap());
    assert_eq!(submit(&state, stale).unwrap_err().code, "clip.stale");
    let mut inner = state.lock_inner();
    let expected = input.replace("// song", "  effects:\r\n    - gain:\r\n// song");
    assert_eq!(inner.dsl_source, expected);
    assert_eq!(inner.undo.applied_level(), 1);
    inner.undo_step().unwrap();
    assert_eq!(inner.dsl_source, input);
    inner.redo_step().unwrap();
    assert_eq!(inner.dsl_source, expected);
    assert_eq!(
        inner.authored.as_ref().unwrap().project.presets,
        project.presets
    );
    drop(inner);
    let updated = submit(
        &state,
        fx_request(&state, 0, json!({"kind":"factor","value":0.75})),
    )
    .unwrap();
    assert_eq!(updated.presets[0].effects[0].chain[0].id, fx.id);
}

#[test]
fn append_on_an_auxiliary_port_preserves_main_and_all_other_port_settings() {
    let source = r#"@preset p | source: clap, plugin: "instrument"
    effects: // ports
        - trim | gain: factor=0.8 // main
@clip song
  - x | preset: p
    @0 C4 q
  - x.out2 | vol: -3dB
  - x.out3 | routes: []
@track row
  clip: song [0 - 1]
"#;
    let (_dir, state) = opened(source);
    let original = state
        .lock_inner()
        .authored
        .as_ref()
        .unwrap()
        .project
        .clone();
    let mut edit = append_request(&state, "compression");
    edit.output_id = Some(score(&original, 0).outputs[0].id);
    let result = submit(&state, edit).unwrap();
    assert_eq!(result.clips, original.clips);
    let groups = &result.presets[0].effects;
    assert_eq!(groups.len(), 2);
    assert_eq!(groups[0], original.presets[0].effects[0]);
    assert_eq!(
        groups[1].selector,
        oc_dsl::authored::OutputSelector::Output(2)
    );
    let fx = &groups[1].chain[0];
    assert_eq!(fx.device, oc_dsl::ast::EffectType::Compression);
    assert_eq!(fx.attributes[0].1, oc_dsl::authored::Value::Bool(true));
    assert_eq!(
        state.lock_inner().dsl_source,
        source.replace(
            "@clip song",
            "        out(2):\n          - compression: bypass=true\n@clip song"
        )
    );
}

#[test]
fn append_keeps_positional_and_named_automation_and_copies_only_the_preset_by_default() {
    let source = GAIN.to_owned()
        + r#"@clip first | automation: preset(p).out(main).fx(amp).factor
  @0 0.5
  @1q 0.75
@clip second | automation: preset(p).out(main).fx2.factor
  @0 0.2
  @1q 0.4
"#;
    let (_dir, state) = opened(&source);
    let mut local = append_request(&state, "gain");
    local.scope = Scope::Occurrence;
    let reply = tauri::async_runtime::block_on(apply(&state, local)).unwrap();
    assert!(
        serde_json::to_value(reply)
            .unwrap()
            .get("warnings")
            .is_none()
    );
    {
        let mut inner = state.lock_inner();
        let project = &inner.authored.as_ref().unwrap().project;
        assert_eq!(project.presets.len(), 2);
        assert_eq!(project.clips.len(), 4);
        assert_eq!(inner.undo.applied_level(), 1);
        inner.undo_step().unwrap();
        assert_eq!(inner.dsl_source, source);
    }
    let original = state
        .lock_inner()
        .authored
        .as_ref()
        .unwrap()
        .project
        .clone();
    let result = submit(&state, append_request(&state, "gain")).unwrap();
    assert_eq!(result.clips, original.clips);
    let chain = &result.presets[0].effects[0].chain;
    assert_eq!(chain.len(), 3);
    assert_eq!(&chain[..2], original.presets[0].effects[0].chain.as_slice());
    assert_eq!(
        state.lock_inner().dsl_source,
        source.replace("@clip song", "    - gain:\n@clip song")
    );
}

#[test]
fn append_occurrence_forks_the_shared_chain_without_stealing_a_detector() {
    let (_dir, state) = opened(SONG);
    let original = state
        .lock_inner()
        .authored
        .as_ref()
        .unwrap()
        .project
        .clone();
    let mut edit = append_request(&state, "gain");
    edit.scope = Scope::Occurrence;
    let result = submit(&state, edit).unwrap();
    assert_eq!(result.clips.len(), 2);
    assert_eq!(result.presets.len(), 2);
    assert_eq!(result.presets[0], original.presets[0]);
    assert_eq!(
        score(&result, 1).instruments[0].preset,
        result.presets[1].name
    );
    let chain = &result.presets[1].effects[0].chain;
    assert_eq!(chain.len(), 2);
    assert_ne!(chain[0].id, original.presets[0].effects[0].chain[0].id);
    assert_ne!(chain[0].id, chain[1].id);
    assert_eq!(chain[0].label.as_deref(), Some("receive"));
    let AuthoredRoutes::Explicit(keys) = &result.buses[1].mix.routes else {
        panic!()
    };
    assert_eq!(keys.len(), 2);
    for (key, clip) in keys.iter().zip(&result.clips) {
        assert!(matches!(&key.destination, RouteDestination::Sidechain {
            owner: SidechainOwner::Clip { clip: name, .. }, effect: oc_dsl::address::EffectSelector::Label(label), ..
        } if name == &clip.name && label == "receive"));
    }
    let mut inner = state.lock_inner();
    assert_eq!(inner.undo.applied_level(), 1);
    inner.undo_step().unwrap();
    assert_eq!(inner.dsl_source, SONG);
}

#[test]
fn append_verifies_the_preset_and_port_and_never_accepts_a_slot_or_hosted_device() {
    let (_dir, state) = opened(GAIN);
    let mut wrong = append_request(&state, "gain");
    wrong.output_id = Some(OutputConfigurationId(9999));
    assert_eq!(submit(&state, wrong).unwrap_err().code, "clip.target");
    let mut wrong = append_request(&state, "gain");
    wrong.action =
        serde_json::from_value(json!({"kind":"append_effect","preset_id":9999,"device":"gain"}))
            .unwrap();
    assert_eq!(submit(&state, wrong).unwrap_err().code, "clip.target");
    for action in [
        json!({"kind":"append_effect","preset_id":1,"device":"plugin"}),
        json!({"kind":"append_effect","preset_id":1,"device":"gain","index":0}),
    ] {
        assert!(serde_json::from_value::<Action>(action).is_err());
    }
    assert_eq!(state.lock_inner().dsl_source, GAIN);
    assert_eq!(state.lock_inner().undo.applied_level(), 0);

    let source = r#"@preset p | source: clap, plugin: "instrument"
  effects:
    out("Hi Hat"):
      - gain: factor=0.5
@clip song
  - x | preset: p
    @0 C4 q
@track row
  clip: song [0 - 1]
"#;
    let (_dir, state) = opened(source);
    assert_eq!(
        submit(&state, append_request(&state, "gain"))
            .unwrap_err()
            .code,
        "clip.target"
    );
    assert_eq!(state.lock_inner().dsl_source, source);
    assert_eq!(state.lock_inner().undo.applied_level(), 0);
}

const GAIN: &str = r#"@preset p | source: builtin, plugin: "builtin.open_synth"
  effects:
    - amp | gain: factor=0.5 // keep
    - gain: factor=0.2
@clip song
  - x | preset: p // original
    @0 C4 q
@track row
  clip: song [0 - 1]
  clip: song [1 - 2]
"#;

#[test]
fn occurrence_factor_keeps_the_original_recipe_and_forks_only_on_change() {
    let (_dir, state) = opened(GAIN);
    let update = |value| {
        let mut edit = fx_request(&state, 0, json!({"kind":"factor","value":value}));
        edit.scope = Scope::Occurrence;
        edit
    };
    let original = submit(&state, update(0.5)).unwrap();
    assert_eq!(original.clips.len(), 1);
    assert_eq!(original.presets.len(), 1);
    assert_eq!(
        submit(&state, update(17.)).unwrap_err().code,
        "clip.fx_range"
    );
    assert_eq!(state.lock_inner().undo.applied_level(), 0);
    let project = submit(&state, update(0.625)).unwrap();
    assert_eq!(project.presets.len(), 2);
    assert_eq!(project.clips.len(), 2);
    assert_eq!(project.presets[0], original.presets[0]);
    let copy = &project.presets[1];
    assert_eq!(score(&project, 1).instruments[0].preset, copy.name);
    assert_ne!(copy.id, project.presets[0].id);
    let chain = &copy.effects[0].chain;
    assert_ne!(chain[0].id, project.presets[0].effects[0].chain[0].id);
    assert_eq!(chain[0].label.as_deref(), Some("amp"));
    assert_eq!(
        chain[0].attributes[0].1,
        oc_dsl::authored::Value::Number(0.625)
    );
    assert_eq!(
        chain[1].attributes,
        project.presets[0].effects[0].chain[1].attributes
    );
    let mut inner = state.lock_inner();
    assert_eq!(inner.undo.applied_level(), 1);
    assert_eq!(inner.dsl_source.matches("// keep").count(), 1);
    let reopened = Candidate::parse(inner.dsl_source.to_string()).unwrap();
    assert_eq!(
        reopened.document.project.presets[1].effects[0].chain[0].attributes,
        chain[0].attributes
    );
    inner.undo_step().unwrap();
    assert_eq!(inner.dsl_source, GAIN);
    inner.redo_step().unwrap();
    assert_eq!(
        inner.authored.as_ref().unwrap().project.presets,
        project.presets
    );
}

#[test]
fn a_sole_placement_sharing_a_preset_retargets_only_the_selected_part() {
    let source = GAIN
        .replace("  clip: song [1 - 2]\n", "")
        .replace("@track row", "  - y | preset: p\n    @0 D4 q\n@track row");
    let (_dir, state) = opened(&source);
    let mut edit = fx_request(&state, 1, json!({"kind":"bypass","value":true}));
    edit.scope = Scope::Occurrence;
    let project = submit(&state, edit).unwrap();
    assert_eq!(project.clips.len(), 1);
    assert_eq!(project.presets.len(), 2);
    assert_eq!(score(&project, 0).instruments[1].preset, "p");
    assert_eq!(
        score(&project, 0).instruments[0].preset,
        project.presets[1].name
    );
    let inner = state.lock_inner();
    assert!(inner.dsl_source.contains("// original\n    @0 C4 q"));
    assert!(inner.dsl_source.contains("  - y | preset: p\n    @0 D4 q"));
}

#[test]
fn a_different_output_and_an_unsupported_dependency_never_publish_a_copy() {
    let source = GAIN.to_owned()
        + "@clip curve | automation: clip(song).x.out(main).fx(amp).factor\n  @0 0.5\n  @1q 0.75\n";
    let (_dir, state) = opened(&source);
    let make = || fx_request(&state, 0, json!({"kind":"bypass","value":true}));
    let mut wrong = make();
    wrong.output_id = Some(OutputConfigurationId(99999));
    assert_eq!(submit(&state, wrong).unwrap_err().code, "clip.target");
    let mut local = make();
    local.scope = Scope::Occurrence;
    assert!(submit(&state, local).is_err());
    let inner = state.lock_inner();
    assert_eq!(inner.dsl_source, source);
    assert_eq!(inner.undo.applied_level(), 0);
}

#[test]
fn occurrence_no_op_checks_the_effect_before_trying_to_isolate_the_clip() {
    let source = GAIN.to_owned()
        + "@clip curve | automation: clip(song).x.out(main).fx(amp).factor\n  @0 0.5\n  @1q 0.75\n";
    let (_dir, state) = opened(&source);
    let update = |value| {
        let mut edit = fx_request(&state, 0, json!({"kind":"factor","value":value}));
        edit.scope = Scope::Occurrence;
        edit
    };
    submit(&state, update(0.5)).unwrap();
    assert_eq!(
        submit(&state, update(17.)).unwrap_err().code,
        "clip.fx_range"
    );
    assert_eq!(
        submit(&state, update(0.75)).unwrap_err().code,
        "clip.operation"
    );
    let inner = state.lock_inner();
    assert_eq!(inner.dsl_source, source);
    assert_eq!(inner.undo.applied_level(), 0);
}

#[test]
fn effect_identity_is_bound_to_the_selected_auxiliary_port() {
    let source = r#"@preset p | source: clap, plugin: "instrument"
  effects:
    out(2):
      - trim | gain: factor=0.5
    out(3):
      - trim | gain: factor=0.8
@clip song
  - x | preset: p
    @0 C4 q
  - x.out2 | vol: -3dB
  - x.out3 | routes: []
@track row
  clip: song [0 - 1]
"#;
    let (_dir, state) = opened(source);
    let before = state
        .lock_inner()
        .authored
        .as_ref()
        .unwrap()
        .project
        .clone();
    let ports = &score(&before, 0).outputs;
    let edit = |index: usize| {
        let mut edit = fx_request(&state, 0, json!({"kind":"factor","value":1.25}));
        edit.output_id = Some(ports[index].id);
        edit
    };
    assert_eq!(submit(&state, edit(1)).unwrap_err().code, "clip.target");
    assert_eq!(state.lock_inner().dsl_source, source);
    let project = submit(&state, edit(0)).unwrap();
    assert_eq!(score(&project, 0).outputs, *ports);
    assert_eq!(project.presets[0].effects[1], before.presets[0].effects[1]);
    assert_eq!(
        state.lock_inner().dsl_source,
        source.replace("factor=0.5", "factor=1.25")
    );
}

#[test]
fn unplaced_preset_effects_share_the_definition_edit_and_keep_other_source() {
    let source = GAIN.split("@track").next().unwrap().to_owned()
        + "@clip other\n  - y | preset: p\n    @0 D4 q // untouched\n";
    let (_dir, state) = opened(&source);
    let edit: OutputEdit = {
        let inner = state.lock_inner();
        let project = &inner.authored.as_ref().unwrap().project;
        let preset_id = project.presets[0].id;
        serde_json::from_value(json!({
            "base": Base::capture(&inner),
            "scope": "definition",
            "clip_id": project.clips[0].id,
            "instrument_id": score(project, 0).instruments[0].id,
            "action": {"kind":"append_effect","preset_id":preset_id,"device":"gain"}
        }))
        .unwrap()
    };
    let project = submit(&state, edit).unwrap();
    assert_eq!(project.tracks.len(), 0);
    assert_eq!(project.presets.len(), 1);
    assert_eq!(project.presets[0].effects[0].chain.len(), 3);
    assert_eq!(score(&project, 0).instruments[0].preset, "p");
    assert_eq!(score(&project, 1).instruments[0].preset, "p");
    assert_eq!(
        state.lock_inner().dsl_source,
        source.replace("@clip song", "    - gain:\n@clip song")
    );
}

#[test]
fn a_sole_placement_preset_copy_keeps_control_links_on_the_original_recipe() {
    let source = GAIN
        .replace("  clip: song [1 - 2]\n", "")
        .replace("@track row", "  - y | preset: p\n    @0 D4 q\n@track row")
        + "@control_link ctl | from: cc(1, 1)\n  -> target: preset(p).out(main).fx(amp).factor, formula: linear // original link\n";
    let (_dir, state) = opened(&source);
    let before = crate::commands::snapshot(&state.lock_inner())
        .authored
        .unwrap();
    assert!(before.playback_gap.is_some());
    let mut edit = append_request(&state, "gain");
    edit.scope = Scope::Occurrence;
    tauri::async_runtime::block_on(apply(&state, edit)).unwrap();
    let after = crate::commands::snapshot(&state.lock_inner())
        .authored
        .unwrap();
    assert_eq!(after.playback_gap, before.playback_gap);
    let project = after.project;
    assert_eq!(project.clips.len(), 1);
    assert_eq!(project.presets.len(), 2);
    let targets = &project.controls.links[0].targets;
    assert_eq!(targets.len(), 1);
    assert_eq!(targets[0].target.preset_name(), Some("p"));
    let mut inner = state.lock_inner();
    assert_eq!(inner.dsl_source.matches("// original link").count(), 1);
    inner.undo_step().unwrap();
    assert_eq!(inner.dsl_source, source);
}

#[test]
fn builtin_fx_settings_require_current_facts_to_join_named_and_numbered_outputs() {
    use crate::state::clip_document::RouteFactsStamp;
    use oc_dsl::authored::routing::NativeOutputPort;
    use std::sync::Arc;

    let source = r#"@preset p | source: clap, plugin: "instrument"
  effects:
    out(main):
      - gain: factor=0.25
    out(2):
      - trim | gain: factor=0.5 // preserve
@clip song
  - i | preset: p, routes: [master]
    @0 C4 q
  - i.Snare
@track row
  clip: song [0 - 1]
"#;
    let (_dir, state) = opened(source);
    let (preset_id, main, aux, output_id) = {
        let inner = state.lock_inner();
        let project = &inner.authored.as_ref().unwrap().project;
        let preset = &project.presets[0];
        (
            preset.id,
            preset.effects[0].chain[0].id,
            preset.effects[1].chain[0].id,
            score(project, 0).outputs[0].id,
        )
    };
    let edit = |effect_id, setting: Value| {
        let mut edit = request(
            &state,
            json!({
                "kind": "effect", "preset_id": preset_id, "effect_id": effect_id, "setting": setting
            }),
        );
        edit.output_id = Some(output_id);
        edit
    };
    let factor = |id, value| edit(id, json!({"kind":"factor","value":value}));
    let apply = |edit| tauri::async_runtime::block_on(super::apply(&state, edit));
    assert_eq!(apply(factor(aux, 0.75)).unwrap_err().code, "clip.target");

    let mut capabilities = Capabilities::default();
    capabilities.native_outputs.insert(
        preset_id,
        vec![
            NativeOutputPort::declared(1, None),
            NativeOutputPort::declared(2, Some("Snare".into())),
        ],
    );
    let capabilities = Arc::new(capabilities);
    let prepare = || {
        let mut inner = state.lock_inner();
        let rate = inner.audio.sample_rate;
        RouteFactsStamp::capture(&inner).publish(&mut inner, rate, &capabilities);
    };
    prepare();
    assert_eq!(apply(factor(main, 0.75)).unwrap_err().code, "clip.target");
    let stale_request = factor(aux, 0.6);
    apply(factor(aux, 0.75)).unwrap();

    let expected = source.replace("factor=0.5 // preserve", "factor=0.75 // preserve");
    assert_eq!(state.lock_inner().dsl_source, expected.as_str());
    assert_eq!(apply(stale_request).unwrap_err().code, "clip.stale");
    assert_eq!(apply(factor(aux, 0.6)).unwrap_err().code, "clip.target");
    assert_eq!(state.lock_inner().undo.applied_level(), 1);

    prepare();
    apply(edit(aux, json!({"kind":"bypass","value":true}))).unwrap();
    let mut inner = state.lock_inner();
    assert!(inner.dsl_source.contains("bypass=true"));
    assert!(inner.dsl_source.contains("// preserve"));
    assert_eq!(inner.undo.applied_level(), 2);
    inner.undo_step().unwrap();
    assert_eq!(inner.dsl_source, expected.as_str());
    inner.undo_step().unwrap();
    assert_eq!(inner.dsl_source, source);
}
