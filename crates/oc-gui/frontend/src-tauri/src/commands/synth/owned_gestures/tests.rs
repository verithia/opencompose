use super::*;

#[test]
fn scoped_synth_recording_keeps_unrelated_owners_and_source() {
    use oc_dsl::diff::{PatchOp, compressed};

    let state = AppState::new();
    let mut inner = state.lock_inner();
    let mut text = concat!(
        "// Source 🎚\r\n",
        "@ocp \"0.1.0\"\r\n",
        "@project \"Scope\"\r\n",
        "@preset Lead | source: builtin, plugin: \"builtin.open_synth\"\r\n",
        "  params: {output.gain: 0.5}\r\n",
        "@track Lead | preset: Lead, instrument: synth/lead_saw // Target 🎛\r\n",
    )
    .to_owned();
    for index in 0..32 {
        text.push_str(&format!(
            "@track Other{index} | preset: Lead, instrument: synth/lead_saw\r\n  @phrase Notes{index} [1:1 - 2:1]\r\n    C4 q D4 q E4 q F4 q // Keep 🎵\r\n  automation: pluginparam_66696c7465722e6375746f6666 {{1:1=200Hz, 1:2=400Hz}}\r\n"
        ));
    }
    crate::commands::open_project(&mut inner, &text, None).unwrap();
    let original = inner.project.clone();
    assert!(inner.score_automation_source.is_some());
    let before = inner.dsl_source.to_string();
    let first = begin(&mut inner);
    let second =
        begin_owned_synth_param_gesture_inner(&mut inner, "Lead", 0, "filter.cutoff").unwrap();
    crate::project_extent::take_extent_calls();

    point(&mut inner, &first, 0.625).unwrap();
    let reply = crate::commands::shared::score_automation_reply(&inner);
    let reply = serde_json::to_vec(&reply).unwrap();
    assert!(reply.len() < 4096);
    let wire: serde_json::Value = serde_json::from_slice(&reply).unwrap();
    let edits: Vec<(usize, usize, String)> =
        serde_json::from_value(wire["edit_patch"]["text_edits"].clone()).unwrap();
    let original_units: Vec<_> = before.encode_utf16().collect();
    let mut patched_units = Vec::new();
    let mut offset = 0;
    for (keep, remove, insert) in edits {
        patched_units.extend_from_slice(&original_units[offset..offset + keep]);
        patched_units.extend(insert.encode_utf16());
        offset += keep + remove;
    }
    patched_units.extend_from_slice(&original_units[offset..]);
    assert_eq!(
        String::from_utf16(&patched_units).unwrap(),
        inner.dsl_source.as_str()
    );
    update_owned_synth_param_gesture_inner(
        &mut inner,
        "Lead",
        "filter.cutoff",
        OwnedSynthPoint {
            normalized: 0.8,
            physical: Some(2400.0),
            position: ast::BarBeat::new(1, 2, 0),
            token: &second,
        },
    )
    .unwrap();
    // Both lanes insert at the same original text offset. Replacing the first
    // again must preserve the second lane and the untouched UTF-16 suffix.
    point(&mut inner, &first, 0.75).unwrap();
    assert_eq!(crate::project_extent::take_extent_calls(), 0);
    assert_eq!(inner.project.tracks[1..], original.tracks[1..]);
    let after = inner.dsl_source.to_string();
    assert!(after.starts_with("// Source 🎚\r\n@ocp \"0.1.0\"\r\n"));
    let untouched = before.split_once("@track Other0").unwrap().1;
    assert!(after.ends_with(untouched));
    assert!(after.contains("// Target 🎛\r\n"));
    let reparsed = oc_dsl::parse(&after).unwrap();
    assert_eq!(reparsed.tracks[0], inner.project.tracks[0]);
    assert_eq!(reparsed.presets, inner.project.presets);

    assert!(end(&mut inner, &first).unwrap().closed);
    assert!(
        end_owned_synth_param_gesture_inner(&mut inner, "Lead", "filter.cutoff", &second)
            .unwrap()
            .closed
    );
    let recorded = inner.project.clone();
    let entries = inner.undo.undo_entries();
    assert_eq!(entries.len(), 1);
    let patch = compressed::decode_patch(&entries[0].forward).unwrap();
    assert_eq!(
        patch
            .changes
            .iter()
            .filter(|op| matches!(op, PatchOp::SetTrackAutomation(_)))
            .count(),
        2
    );
    assert_eq!(
        patch
            .changes
            .iter()
            .filter(|op| matches!(op, PatchOp::SetPreset(_)))
            .count(),
        1
    );
    inner.undo_step().unwrap();
    assert_eq!(inner.project, original);
    assert_eq!(inner.project.ocp_version.as_deref(), Some("0.1.0"));
    redo_recorded_history(&mut inner);
    assert_eq!(inner.project, recorded);
}

#[test]
fn scoped_synth_recording_inserts_a_lane_before_the_following_preset() {
    let state = AppState::new();
    let mut inner = state.lock_inner();
    crate::commands::open_project(
        &mut inner,
        concat!(
            "@project \"Forward preset reference\"\r\n",
            "@track Lead | preset: Lead, instrument: synth/lead_saw\r\n",
            "@preset Lead | source: builtin, plugin: \"builtin.open_synth\"\r\n",
            "  params: {output.gain: 0.5}\r\n",
        ),
        None,
    )
    .unwrap();
    let token = begin(&mut inner);
    point(&mut inner, &token, 0.625).unwrap();
    point(&mut inner, &token, 0.75).unwrap();
    let text = inner.dsl_source.as_str();
    assert!(text.find("automation:").unwrap() < text.find("@preset").unwrap());
    let reparsed = oc_dsl::parse(text).unwrap();
    assert_eq!(reparsed.tracks[0], inner.project.tracks[0]);
    assert_eq!(reparsed.presets, inner.project.presets);
    assert!(end(&mut inner, &token).unwrap().closed);
}

#[test]
fn an_mpe_edit_that_overlaps_a_child_preset_is_never_published() {
    let state = AppState::new();
    let mut inner = state.lock_inner();
    let source = r#"@project
@preset base
  source: builtin
  plugin: "builtin.open_synth"
  params: {mpe.lower_first: 2, mpe.lower_last: 8}
@preset child
  extends: base
  params: {mpe.upper_first: 9, mpe.upper_last: 15}
@track lead | preset: child, instrument: synth/lead
  @phrase notes [1:1 - 1:2]
    C4 q
"#;
    crate::commands::open_project(&mut inner, source, None).unwrap();
    let project = inner.project.clone();
    let dsl = inner.dsl_source.clone();
    let undo = inner.undo.undo_entries().len();
    let result = apply_single_parameter(
        &mut inner,
        "base".into(),
        "mpe.lower_last".into(),
        Some("9".into()),
    );
    let error = result.expect_err("colliding child preset must refuse the edit");
    assert!(error.contains("Preset 'child': MPE lower and upper zones"));
    assert_eq!(inner.project, project);
    assert_eq!(inner.dsl_source, dsl);
    assert_eq!(inner.undo.undo_entries().len(), undo);
}

#[test]
fn an_mpe_patch_replacement_checks_removed_endpoints_and_restores_the_old_preset() {
    let mut project = oc_dsl::parse(
        r#"@project
@preset base
  source: builtin
  plugin: "builtin.open_synth"
  params: {mpe.lower_last: 8}
@preset child
  extends: base
  params: {mpe.lower_first: 2, mpe.upper_first: 9, mpe.upper_last: 15}
"#,
    )
    .unwrap();
    let previous = project.clone();
    let error = replace_synth_patch(
        &mut project,
        "base",
        vec![("output.gain".into(), Some("0.3".into()))],
    )
    .unwrap_err();
    assert!(error.contains("Preset 'child': MPE lower and upper zones"));
    assert_eq!(project, previous);
}

#[test]
fn saving_a_rack_macro_uses_the_playing_graph_and_one_undo_entry() {
    use std::{collections::HashMap, sync::atomic::Ordering, time::Duration};

    let state = AppState::new();
    let mut inner = state.lock_inner();
    inner.audio.enable_simulated_output();
    inner.audio.set_automatic_preload(true);
    let score = r#"@project
  tempo: 120
@preset rack
  source: builtin
  plugin: "builtin.open_synth"
  params: {macro.8: 0.3}
@preset tone
  source: builtin
  plugin: "builtin.test_tone"
@track lead | preset: tone, instrument: synth/lead
  effects:
    - gain: factor=1
  @phrase p [1:1 - 9:1]
    C4 w
@control_link gain
  from: macro(8, rack)
  -> track: lead, param: fx1.factor, formula: linear
"#;
    crate::commands::open_project(&mut inner, score, None).unwrap();
    let project = inner.project.clone();
    inner.audio.play(&project, &mut HashMap::new()).unwrap();
    let thread = inner.audio.render_thread.as_ref().unwrap();
    let budget = Duration::from_secs(3);
    thread.wait_project_loaded(budget).unwrap();
    let playback = thread.playback.clone();
    let loads = playback.project_loads.load(Ordering::Acquire);
    let opens = playback.instrument_instantiations.load(Ordering::Acquire);
    let undo = inner.undo.undo_entries().len();

    apply_single_parameter(
        &mut inner,
        "rack".into(),
        "macro.8".into(),
        Some("0.75".into()),
    )
    .unwrap();
    inner
        .audio
        .render_thread
        .as_ref()
        .unwrap()
        .wait_project_loaded(budget)
        .unwrap();

    assert_eq!(playback.project_loads.load(Ordering::Acquire), loads);
    assert_eq!(
        playback.instrument_instantiations.load(Ordering::Acquire),
        opens
    );
    assert_eq!(inner.undo.undo_entries().len(), undo + 1);
    assert_eq!(inner.project.presets[0].params[0].1.as_f64(), Some(0.75));
    assert!(inner.dsl_source.contains("macro.8: 0.75"));
    inner.audio.stop();
}

fn source(title: &str, gain: f64) -> String {
    format!(
        "@project \"{title}\"\n@preset Lead\n  source: builtin\n  plugin: \"builtin.open_synth\"\n  params: {{output.gain: {gain}}}\n@track Lead | instrument: synth/lead_saw, preset: Lead\n"
    )
}
fn loaded() -> AppState {
    let state = AppState::new();
    crate::commands::open_project(&mut state.lock_inner(), &source("First", 0.5), None).unwrap();
    state
}
fn begin(inner: &mut AppStateInner) -> UndoGestureToken {
    begin_owned_synth_param_gesture_inner(inner, "Lead", 0, "output.gain").unwrap()
}
fn point(inner: &mut AppStateInner, token: &UndoGestureToken, physical: f64) -> Result<(), String> {
    update_owned_synth_param_gesture_inner(
        inner,
        "Lead",
        "output.gain",
        OwnedSynthPoint {
            normalized: 0.6,
            physical: Some(physical),
            position: ast::BarBeat::new(1, 1, 0),
            token,
        },
    )
}
fn end(
    inner: &mut AppStateInner,
    token: &UndoGestureToken,
) -> Result<OwnedSynthGestureEnd, String> {
    end_owned_synth_param_gesture_inner(inner, "Lead", "output.gain", token)
}
fn batch(value: &str) -> PresetParameterBatch {
    PresetParameterBatch {
        name: "Lead".into(),
        params: vec![("output.gain".into(), Some(value.into()))],
        replace_synth: false,
        effects: None,
        patch_label: None,
        ticket: None,
    }
}
#[derive(Debug, PartialEq)]
struct Observed {
    project: ast::Project,
    dsl: String,
    revision: u64,
    content_epoch: u64,
    render_generation: u64,
    dirty: bool,
    undo: usize,
    redo: usize,
    gestures: usize,
}
fn observe(inner: &AppStateInner) -> Observed {
    Observed {
        project: inner.project.clone(),
        dsl: inner.dsl_source.to_string(),
        revision: inner.revision,
        content_epoch: inner.content_epoch,
        render_generation: inner.render_generation,
        dirty: inner.dirty,
        undo: inner.undo.undo_entries().len(),
        redo: inner.undo.redo_entries().len(),
        gestures: inner.plugin_automation_gestures.len(),
    }
}

#[test]
fn whole_patch_load_with_a_missing_library_state_preserves_score_and_undo() {
    let dir = tempfile::tempdir().unwrap();
    let state = loaded();
    let library = oc_engine::preset::PresetLibrary::at(dir.path());
    let preset = crate::commands::patch::capture_sound_preset(
        &state.lock_inner(),
        "Lead",
        "Library lead",
        None,
        vec![],
    )
    .unwrap();
    library.save_project_patch(&preset, None, false).unwrap();
    let saved = library.scan().presets.pop().unwrap();
    let (_, ast::ParamValue::String(path)) = saved
        .params
        .iter()
        .find(|(key, _)| key == "open_synth_state_file")
        .unwrap()
    else {
        panic!("library patch must store a native voice");
    };
    std::fs::remove_file(path).unwrap();
    let request = PresetParameterBatch {
        params: vec![("open_synth_state_file".into(), Some(path.clone()))],
        replace_synth: true,
        patch_label: Some(saved.name),
        ticket: Some(state.patch_load.begin()),
        ..batch("0.1")
    };
    let owner = state
        .lock_inner()
        .undo
        .begin_owned_gesture(UndoScope::Preset)
        .unwrap();
    let before = observe(&state.lock_inner());
    let error = apply_parameter_batch(&state, request, Some(&owner)).unwrap_err();
    assert!(error.contains("Synth asset not found"), "{error}");
    let inner = state.lock_inner();
    assert_eq!(observe(&inner), before);
    assert!(inner.undo.is_owned_gesture_active(&owner));
}

#[test]
fn owned_synth_mutations_queued_before_same_name_document_replacement_are_refused() {
    let state = loaded();
    let stale = state
        .lock_inner()
        .undo
        .begin_owned_gesture(UndoScope::Preset)
        .unwrap();
    // This request was admitted before a blocking worker could acquire state.
    let queued = batch("0.1");
    {
        let mut inner = state.lock_inner();
        crate::commands::open_project(&mut inner, &source("Replacement", 0.9), None).unwrap();
    }
    let before = observe(&state.lock_inner());
    assert!(apply_parameter_batch(&state, queued, Some(&stale)).is_err());
    {
        let mut inner = state.lock_inner();
        assert!(
            set_preset_param_owned_inner(
                &mut inner,
                "Lead".into(),
                "output.gain".into(),
                Some("0.1".into()),
                &stale
            )
            .is_err()
        );
        assert_eq!(observe(&inner), before);
        assert_eq!(inner.project.name.as_deref(), Some("Replacement"));
        let current = inner.undo.begin_owned_gesture(UndoScope::Preset).unwrap();
        assert!(!inner.undo.end_owned_gesture(&stale));
        assert!(inner.undo.is_owned_gesture_active(&current));
        set_preset_param_owned_inner(
            &mut inner,
            "Lead".into(),
            "output.gain".into(),
            Some("0.7".into()),
            &current,
        )
        .unwrap();
        assert!(inner.undo.end_owned_gesture(&current));
    }
}

#[test]
fn owned_synth_late_point_and_end_cannot_consume_a_new_same_key_session() {
    let state = loaded();
    let mut inner = state.lock_inner();
    let stale = begin(&mut inner);
    point(&mut inner, &stale, 0.6).unwrap();
    crate::commands::open_project(&mut inner, &source("Replacement", 0.9), None).unwrap();
    let current = begin(&mut inner);
    let before = observe(&inner);
    assert!(point(&mut inner, &stale, 0.1).is_err());
    assert!(!end(&mut inner, &stale).unwrap().closed);
    assert_eq!(observe(&inner), before);
    assert!(inner.undo.is_owned_gesture_active(&current));
    assert_eq!(
        inner.plugin_automation_gestures[&synth_gesture_key("Lead", "output.gain")]
            .owner
            .as_ref(),
        Some(&current)
    );
    assert!(
        update_synth_param_gesture_inner(
            &mut inner,
            "Lead",
            "output.gain",
            0.1,
            Some(0.1),
            ast::BarBeat::new(1, 1, 0)
        )
        .is_err()
    );
    assert!(end_synth_param_gesture_inner(&mut inner, "Lead", "output.gain").is_err());
    assert_eq!(observe(&inner), before);
    point(&mut inner, &current, 0.7).unwrap();
    assert!(end(&mut inner, &current).unwrap().closed);
    assert!(!end(&mut inner, &current).unwrap().closed);
    assert_eq!(inner.undo.undo_entries().len(), 1);
}

#[test]
fn owned_synth_undo_redo_expire_updates_even_when_the_session_map_still_matches() {
    let state = loaded();
    let mut inner = state.lock_inner();
    let ordinary = inner.undo.begin_owned_gesture(UndoScope::Preset).unwrap();
    set_preset_param_owned_inner(
        &mut inner,
        "Lead".into(),
        "output.gain".into(),
        Some("0.7".into()),
        &ordinary,
    )
    .unwrap();
    inner.undo.end_owned_gesture(&ordinary);
    let stale = begin(&mut inner);
    inner.undo_step().unwrap();
    let before = observe(&inner);
    assert!(point(&mut inner, &stale, 0.1).is_err());
    assert!(!end(&mut inner, &stale).unwrap().closed);
    assert_eq!(observe(&inner), before);
    let current = begin(&mut inner); // The exact expired session is replaced, not another owner.
    let mut project = inner.project.clone();
    inner.undo.redo(&mut project).unwrap();
    inner.project = project;
    inner.resync_after_history();
    let before = observe(&inner);
    assert!(point(&mut inner, &current, 0.1).is_err());
    assert!(!end(&mut inner, &current).unwrap().closed);
    assert_eq!(observe(&inner), before);
    let newest = begin(&mut inner);
    assert!(!end(&mut inner, &stale).unwrap().closed);
    assert!(inner.undo.is_owned_gesture_active(&newest));
    assert!(end(&mut inner, &newest).unwrap().closed);
}

#[test]
fn owned_synth_failed_first_point_preserves_document_and_other_owner() {
    let state = loaded();
    let mut inner = state.lock_inner();
    let other = inner.undo.begin_owned_gesture(UndoScope::Project).unwrap();
    let before = observe(&inner);
    let token = begin(&mut inner);
    assert_eq!(inner.project, before.project);
    assert!(point(&mut inner, &token, 99.0).is_err());
    let mut expected = before;
    expected.gestures = 1;
    assert_eq!(observe(&inner), expected);
    assert!(end(&mut inner, &token).unwrap().closed);
    assert!(inner.undo.is_owned_gesture_active(&other));
    assert!(inner.undo.is_in_gesture());
    assert!(inner.undo.undo_entries().is_empty());
    assert!(inner.undo.end_owned_gesture(&other));
    assert!(!inner.undo.is_in_gesture());
}

#[test]
fn owned_synth_tokens_do_not_own_other_parameter_sessions_or_legacy_levels() {
    let state = loaded();
    let mut inner = state.lock_inner();
    let first = begin(&mut inner);
    let second =
        begin_owned_synth_param_gesture_inner(&mut inner, "Lead", 0, "filter.cutoff").unwrap();
    assert!(
        update_owned_synth_param_gesture_inner(
            &mut inner,
            "Lead",
            "filter.cutoff",
            OwnedSynthPoint {
                normalized: 0.5,
                physical: Some(400.0),
                position: ast::BarBeat::new(1, 1, 0),
                token: &first,
            }
        )
        .is_err()
    );
    assert!(
        !end_owned_synth_param_gesture_inner(&mut inner, "Lead", "filter.cutoff", &first)
            .unwrap()
            .closed
    );
    inner.undo.begin_gesture(UndoScope::Project);
    assert!(end(&mut inner, &first).unwrap().closed);
    assert!(inner.undo.is_owned_gesture_active(&second));
    assert!(
        end_owned_synth_param_gesture_inner(&mut inner, "Lead", "filter.cutoff", &second)
            .unwrap()
            .closed
    );
    assert!(inner.undo.is_in_gesture());
    inner.undo.end_gesture();
    assert!(!inner.undo.is_in_gesture());
}

#[test]
fn owned_synth_randomize_and_learn_refuse_replaced_document_without_side_effects() {
    let state = loaded();
    let mut inner = state.lock_inner();
    let stale = inner.undo.begin_owned_gesture(UndoScope::Preset).unwrap();
    crate::commands::open_project(&mut inner, &source("Replacement", 0.9), None).unwrap();
    let current = inner.undo.begin_owned_gesture(UndoScope::Preset).unwrap();
    let before = observe(&inner);
    assert!(randomize_preset_owned_inner(&mut inner, "Lead", 42, &stale).is_err());
    assert!(macro_learn_owned_inner(&mut inner, "Lead", 2, "filter.cutoff", &stale).is_err());
    assert_eq!(observe(&inner), before);
    assert!(inner.undo.is_owned_gesture_active(&current));
    assert!(!inner.undo.end_owned_gesture(&stale));
    assert!(inner.undo.end_owned_gesture(&current));
    assert!(randomize_preset_owned_inner(&mut inner, "Lead", 42, &current).is_err());
    assert!(macro_learn_owned_inner(&mut inner, "Lead", 2, "filter.cutoff", &current).is_err());
    assert_eq!(observe(&inner), before);
}

#[test]
fn owned_synth_randomize_preserves_seeded_domain_result_and_current_owner() {
    let state = loaded();
    let mut inner = state.lock_inner();
    let mut expected = inner.project.clone();
    randomize_preset_in_project(&mut expected, "Lead", 42).unwrap();
    let token = inner.undo.begin_owned_gesture(UndoScope::Preset).unwrap();
    randomize_preset_owned_inner(&mut inner, "Lead", 42, &token).unwrap();
    assert_eq!(inner.project, expected);
    assert_eq!(inner.undo.undo_entries().len(), 1);
    assert!(inner.undo.is_owned_gesture_active(&token));
    assert!(inner.undo.end_owned_gesture(&token));
}

#[test]
fn owned_synth_learn_preserves_domain_toggle_and_failed_request_is_atomic() {
    let state = loaded();
    let mut inner = state.lock_inner();
    let token = inner.undo.begin_owned_gesture(UndoScope::Preset).unwrap();
    let before = observe(&inner);
    assert!(macro_learn_owned_inner(&mut inner, "Lead", 9, "filter.cutoff", &token).is_err());
    assert_eq!(observe(&inner), before);
    let unsupported =
        macro_learn_owned_inner(&mut inner, "Lead", 2, "unison.width", &token).unwrap();
    assert_eq!(unsupported.result.status, MacroLearnStatus::Unsupported);
    assert_eq!(observe(&inner), before);
    let mut expected = inner.project.clone();
    let result = macro_learn_inner(&mut expected, "Lead", 2, "filter.cutoff", None).unwrap();
    let actual = macro_learn_owned_inner(&mut inner, "Lead", 2, "filter.cutoff", &token).unwrap();
    assert_eq!(actual.result.status, result.status);
    assert_eq!(actual.result.slot, result.slot);
    assert_eq!(inner.project, expected);
    assert_eq!(actual.result.status, MacroLearnStatus::Bound);
    let unbound = macro_learn_owned_inner(&mut inner, "Lead", 2, "filter.cutoff", &token).unwrap();
    assert_eq!(unbound.result.status, MacroLearnStatus::Unbound);
    assert!(inner.undo.is_owned_gesture_active(&token));
    assert!(inner.undo.end_owned_gesture(&token));
}

fn topology_app() -> tauri::App<tauri::test::MockRuntime> {
    use tauri::test::{mock_builder, mock_context, noop_assets};
    mock_builder()
        .manage(loaded())
        .build(mock_context(noop_assets()))
        .unwrap()
}

fn assert_topology_refuses_stale_owners(
    inner: &mut AppStateInner,
    mutation: &UndoGestureToken,
    automation: &UndoGestureToken,
) {
    let before = observe(inner);
    assert!(!inner.undo.is_owned_gesture_active(mutation));
    assert!(!inner.undo.is_owned_gesture_active(automation));
    assert!(
        set_preset_param_owned_inner(
            inner,
            "Lead".into(),
            "output.gain".into(),
            Some("0.1".into()),
            mutation
        )
        .is_err()
    );
    assert!(randomize_preset_owned_inner(inner, "Lead", 42, mutation).is_err());
    assert!(macro_learn_owned_inner(inner, "Lead", 1, "filter.cutoff", mutation).is_err());
    assert!(point(inner, automation, 0.1).is_err());
    assert!(!end(inner, automation).unwrap().closed);
    assert!(!inner.undo.end_owned_gesture(mutation));
    assert_eq!(observe(inner), before);
}

#[test]
fn owned_synth_topology_actual_preset_remove_and_readd_expire_old_owners() {
    use tauri::Manager;
    let app = topology_app();
    let state = app.state::<AppState>();
    let (mutation, automation) = {
        let mut inner = state.lock_inner();
        (
            inner.undo.begin_owned_gesture(UndoScope::Preset).unwrap(),
            begin(&mut inner),
        )
    };
    remove_preset("Lead".into(), app.state()).unwrap();
    assert!(!state.lock_inner().undo.is_owned_gesture_active(&mutation));
    add_preset(
        "Lead".into(),
        "builtin".into(),
        None,
        Some("builtin.open_synth".into()),
        None,
        None,
        app.state(),
    )
    .unwrap();
    // Restore the same name and assignment through the ordinary DSL command.
    crate::commands::update_dsl(Some(source("First", 0.9)), None, app.state()).unwrap();
    let mut inner = state.lock_inner();
    assert_topology_refuses_stale_owners(&mut inner, &mutation, &automation);
    let current = begin(&mut inner);
    point(&mut inner, &current, 0.7).unwrap();
    assert!(end(&mut inner, &current).unwrap().closed);
}

#[test]
fn owned_synth_topology_actual_track_remove_and_readd_preserve_legacy_depth() {
    use tauri::Manager;
    let app = topology_app();
    let state = app.state::<AppState>();
    let (mutation, automation) = {
        let mut inner = state.lock_inner();
        inner.undo.begin_gesture(UndoScope::Project);
        (
            inner.undo.begin_owned_gesture(UndoScope::Preset).unwrap(),
            begin(&mut inner),
        )
    };
    crate::commands::remove_track(0, app.state()).unwrap();
    {
        let mut inner = state.lock_inner();
        crate::commands::add_track_checked(&mut inner, "Lead", "synth", "lead_saw", Some("Lead"))
            .unwrap();
        assert_topology_refuses_stale_owners(&mut inner, &mutation, &automation);
        assert!(
            inner.undo.is_in_gesture(),
            "structural edits retain legacy nesting"
        );
        inner.undo.end_gesture();
        assert!(!inner.undo.is_in_gesture());
    }
}

#[test]
fn owned_synth_topology_dsl_reorder_and_binding_changes_expire_old_owners() {
    let state = loaded();
    let mut inner = state.lock_inner();
    crate::commands::add_track_checked(&mut inner, "Other", "synth", "lead_saw", Some("Lead"))
        .unwrap();
    add_preset_inner(
        &mut inner,
        "OtherPreset".into(),
        "builtin".into(),
        None,
        Some("builtin.open_synth".into()),
        None,
        None,
    )
    .unwrap();
    for change in 0..5 {
        let mutation = inner.undo.begin_owned_gesture(UndoScope::Preset).unwrap();
        let automation = begin_owned_synth_param_gesture_inner(
            &mut inner,
            "Lead",
            if change == 0 { 0 } else { 1 },
            "output.gain",
        )
        .unwrap();
        let mut candidate = inner.project.clone();
        match change {
            0 => candidate.tracks.swap(0, 1),
            1 => candidate.tracks[0].name = "Renamed".into(),
            2 => candidate.tracks[0].instrument = ast::InstrumentPath::new("synth", "lead_square"),
            3 => candidate.tracks[0].preset = None,
            _ => candidate.presets.swap(0, 1),
        }
        crate::commands::update_dsl_inner(oc_dsl::serialize(&candidate), &mut inner).unwrap();
        assert_topology_refuses_stale_owners(&mut inner, &mutation, &automation);
    }
}

#[test]
fn owned_synth_same_named_patch_replacement_and_inheritance_detachment_retain_owner() {
    let state = loaded();
    let mut inner = state.lock_inner();
    let mut inherited = inner.project.clone();
    let mut parent = inherited.presets[0].clone();
    parent.name = "Parent".into();
    inherited.presets.insert(0, parent);
    inherited.presets[1].extends = Some("Parent".into());
    crate::commands::update_dsl_inner(oc_dsl::serialize(&inherited), &mut inner).unwrap();
    let token = inner.undo.begin_owned_gesture(UndoScope::Preset).unwrap();
    randomize_preset_owned_inner(&mut inner, "Lead", 42, &token).unwrap();
    assert!(inner.project.presets[1].extends.is_none());
    assert!(inner.undo.is_owned_gesture_active(&token));
    macro_learn_owned_inner(&mut inner, "Lead", 1, "filter.cutoff", &token).unwrap();
    let mut replacement = inner.project.clone();
    replacement.presets[1].patch = Some("Replacement".into());
    replacement.presets[1].params = vec![("output.gain".into(), ast::ParamValue::Number(0.7))];
    crate::commands::update_dsl_inner(oc_dsl::serialize(&replacement), &mut inner).unwrap();
    assert!(inner.undo.is_owned_gesture_active(&token));
    assert!(inner.undo.end_owned_gesture(&token));
}

#[test]
fn owned_synth_points_survive_dsl_reorder_delete_and_binding_invalidation() {
    for structural in ["reorder", "delete", "binding"] {
        let state = loaded();
        let mut inner = state.lock_inner();
        let mut initial = inner.project.clone();
        let mut other = initial.tracks[0].clone();
        other.name = "Other".into();
        initial.tracks.push(other);
        crate::commands::update_dsl_inner(oc_dsl::serialize(&initial), &mut inner).unwrap();
        inner.undo.clear();
        let original = inner.project.clone();
        let token = begin(&mut inner);
        point(&mut inner, &token, 0.7).unwrap();
        let recorded = inner.project.clone();
        assert_eq!(inner.undo.undo_entries().len(), 1);
        let mut candidate = recorded.clone();
        match structural {
            "reorder" => candidate.tracks.swap(0, 1),
            "delete" => {
                candidate.tracks.remove(0);
            }
            _ => candidate.tracks[0].preset = None,
        }
        crate::commands::update_dsl_inner(oc_dsl::serialize(&candidate), &mut inner).unwrap();
        let changed = inner.project.clone();
        assert!(!inner.undo.is_owned_gesture_active(&token));
        assert_eq!(inner.undo.undo_entries().len(), 2, "{structural}");
        let before = observe(&inner);
        assert!(!end(&mut inner, &token).unwrap().closed);
        assert_eq!(observe(&inner), before);
        inner.undo_step().unwrap();
        assert_eq!(inner.project, recorded, "undo {structural}");
        inner.undo_step().unwrap();
        assert_eq!(inner.project, original, "undo recording");
        redo_recorded_history(&mut inner);
        assert_eq!(inner.project, recorded);
        redo_recorded_history(&mut inner);
        assert_eq!(inner.project, changed);
    }
}

#[test]
fn owned_synth_concurrent_points_and_ordinary_sibling_do_not_replay_begin_snapshot() {
    let state = loaded();
    let mut inner = state.lock_inner();
    let original = inner.project.clone();
    let first = begin(&mut inner);
    point(&mut inner, &first, 0.6).unwrap();
    let second =
        begin_owned_synth_param_gesture_inner(&mut inner, "Lead", 0, "filter.cutoff").unwrap();
    let ordinary = inner.undo.begin_owned_gesture(UndoScope::Project).unwrap();
    let old = inner.project.clone();
    inner.project.name = Some("ordinary sibling".into());
    resync_with_undo(&mut inner, old, UndoEdit::new("name", UndoScope::Project)).unwrap();
    update_owned_synth_param_gesture_inner(
        &mut inner,
        "Lead",
        "filter.cutoff",
        OwnedSynthPoint {
            normalized: 0.5,
            physical: Some(1200.0),
            position: ast::BarBeat::new(1, 2, 0),
            token: &second,
        },
    )
    .unwrap();
    let final_project = inner.project.clone();
    assert!(end(&mut inner, &first).unwrap().closed);
    assert!(
        end_owned_synth_param_gesture_inner(&mut inner, "Lead", "filter.cutoff", &second)
            .unwrap()
            .closed
    );
    assert!(inner.undo.is_owned_gesture_active(&ordinary));
    assert!(inner.undo.end_owned_gesture(&ordinary));
    assert_eq!(inner.undo.undo_entries().len(), 1);
    inner.undo_step().unwrap();
    assert_eq!(inner.project, original);
    redo_recorded_history(&mut inner);
    assert_eq!(inner.project, final_project);
}

#[test]
fn owned_synth_history_encoding_failure_does_not_publish_physical_or_lane_values() {
    let state = loaded();
    let mut inner = state.lock_inner();
    let token = begin(&mut inner);
    let before = observe(&inner);
    inner.set_history_encoding_failure_for_test(true);
    assert!(point(&mut inner, &token, 0.75).is_err());
    inner.set_history_encoding_failure_for_test(false);
    assert_eq!(observe(&inner), before);
    assert!(inner.undo.is_owned_gesture_active(&token));
    point(&mut inner, &token, 0.625).unwrap();
    let before = observe(&inner);
    let history = inner.undo.undo_entries()[0].clone();
    inner.set_history_encoding_failure_for_test(true);
    assert!(point(&mut inner, &token, 0.75).is_err());
    inner.set_history_encoding_failure_for_test(false);
    assert_eq!(observe(&inner), before);
    assert_eq!(inner.undo.undo_entries()[0].forward, history.forward);
    assert_eq!(inner.undo.undo_entries()[0].inverse, history.inverse);
    assert!(inner.undo.is_owned_gesture_active(&token));
}

fn redo_recorded_history(inner: &mut AppStateInner) {
    inner.undo.redo(&mut inner.project).unwrap();
    inner.resync_after_history();
}

#[test]
fn mixed_legacy_synth_then_owned_recording_survives_structural_and_late_close() {
    let state = loaded();
    let mut inner = state.lock_inner();
    let original = inner.project.clone();
    begin_synth_param_gesture_inner(&mut inner, "Lead", 0, "output.gain").unwrap();
    update_synth_param_gesture_inner(
        &mut inner,
        "Lead",
        "output.gain",
        0.6,
        Some(0.6),
        ast::BarBeat::new(1, 1, 0),
    )
    .unwrap();
    let owned =
        begin_owned_synth_param_gesture_inner(&mut inner, "Lead", 0, "filter.cutoff").unwrap();
    update_owned_synth_param_gesture_inner(
        &mut inner,
        "Lead",
        "filter.cutoff",
        OwnedSynthPoint {
            normalized: 0.5,
            physical: Some(1200.0),
            position: ast::BarBeat::new(1, 2, 0),
            token: &owned,
        },
    )
    .unwrap();
    let old = inner.project.clone();
    inner.project.name = Some("ordinary sibling".into());
    resync_with_undo(&mut inner, old, UndoEdit::new("name", UndoScope::Project)).unwrap();
    let recorded = inner.project.clone();
    assert_eq!(inner.undo.undo_entries().len(), 1);
    let mut candidate = recorded.clone();
    candidate.tracks[0].name = "Renamed".into();
    crate::commands::update_dsl_inner(oc_dsl::serialize(&candidate), &mut inner).unwrap();
    let changed = inner.project.clone();
    assert_eq!(inner.undo.undo_entries().len(), 2);
    inner.undo.begin_gesture(UndoScope::Project);
    let ordinary = inner.undo.begin_owned_gesture(UndoScope::Preset).unwrap();
    let before = observe(&inner);
    end_synth_param_gesture_inner(&mut inner, "Lead", "output.gain").unwrap();
    assert!(
        !end_owned_synth_param_gesture_inner(&mut inner, "Lead", "filter.cutoff", &owned)
            .unwrap()
            .closed
    );
    assert_eq!(observe(&inner), before);
    assert!(inner.undo.end_owned_gesture(&ordinary));
    assert!(inner.undo.is_in_gesture());
    inner.undo.end_gesture();
    assert!(!inner.undo.is_in_gesture());
    inner.undo_step().unwrap();
    assert_eq!(inner.project, recorded);
    inner.undo_step().unwrap();
    assert_eq!(inner.project, original);
    redo_recorded_history(&mut inner);
    assert_eq!(inner.project, recorded);
    redo_recorded_history(&mut inner);
    assert_eq!(inner.project, changed);
}
#[test]
fn tokenless_synth_begin_and_failed_first_point_leave_document_unchanged() {
    let state = loaded();
    let mut inner = state.lock_inner();
    inner.dsl_source = oc_dsl::serialize(&inner.project).into();
    inner.undo.begin_gesture(UndoScope::Project);
    let original = inner.project.clone();
    let dsl = inner.dsl_source.clone();
    let revision = inner.revision;
    begin_synth_param_gesture_inner(&mut inner, "Lead", 0, "output.gain").unwrap();
    assert_eq!(inner.project, original);
    assert_eq!(inner.dsl_source, dsl);
    assert_eq!(inner.revision, revision);
    let before = observe(&inner);
    assert!(
        update_synth_param_gesture_inner(
            &mut inner,
            "Lead",
            "output.gain",
            0.7,
            Some(0.75),
            ast::BarBeat::new(1, 99, 0)
        )
        .is_err()
    );
    inner.set_history_encoding_failure_for_test(true);
    assert!(
        update_synth_param_gesture_inner(
            &mut inner,
            "Lead",
            "output.gain",
            0.7,
            Some(0.75),
            ast::BarBeat::new(1, 1, 0)
        )
        .is_err()
    );
    inner.set_history_encoding_failure_for_test(false);
    assert_eq!(observe(&inner), before);
    end_synth_param_gesture_inner(&mut inner, "Lead", "output.gain").unwrap();
    assert_eq!(inner.project, original);
    assert!(inner.undo.undo_entries().is_empty());
    assert!(inner.undo.is_in_gesture());
    inner.undo.end_gesture();
    assert!(!inner.undo.is_in_gesture());
}

const AUDITION_RATE: u32 = 44_100;

fn audition_backend() -> std::sync::Arc<oc_audio::audio_io::FakeBackend> {
    use oc_audio::audio_io::{FakeBackend, OutputDevice};

    std::sync::Arc::new(FakeBackend::new(
        vec![OutputDevice {
            key: "test:headless".into(),
            name: "Headless".into(),
            is_default: true,
            channels: 2,
            sample_rates: vec![AUDITION_RATE],
            default_rate: AUDITION_RATE,
            buffer_frames: None,
        }],
        Some("test:headless".into()),
    ))
}

#[test]
fn live_fx_preset_edits_keep_callback_allocation_free() {
    use oc_synth::synth::{OpenSynth, SynthFxType};

    let name = "Lead";
    let mut actual = [0.0; 8192];
    let mut expected = [0.0; 8192];

    for (fx_type, enabled, changes_type) in [
        (SynthFxType::Delay, 0, false),
        (SynthFxType::Compressor, 1, true),
    ] {
        let backend = audition_backend();
        let state = AppState::new();
        let mut inner = state.lock_inner();
        inner.audio = crate::audio::AudioState::with_backend(backend.clone());
        inner.audio.set_automatic_preload(false);
        let score = format!(
            "@project\n@preset {name}\n  source: builtin\n  plugin: \"builtin.open_synth\"\n  params: {{fx.count: 1, fx.1.type: {}, fx.1.enabled: {enabled}}}\n",
            fx_type.index(),
        );
        crate::commands::open_project(&mut inner, &score, None).unwrap();
        let patch = crate::live_synth::patch(&inner.project.presets[0].params, None).unwrap();
        let mut reference = OpenSynth::new_with_tempo(patch.clone(), 120.0);
        reference.note_on(0, 60, 100);
        inner
            .audio
            .live_synth_note_on(name, || Ok(patch.into()), 120.0, 60, 100)
            .unwrap();
        assert_eq!(
            crate::test_alloc::operations(|| backend.fill_output(&mut actual)),
            0
        );
        reference.render_interleaved(&mut expected, AUDITION_RATE);
        assert_eq!(actual, expected);
        assert!(actual.iter().any(|sample| sample.abs() > 1e-5));

        if changes_type {
            let token = inner.undo.begin_owned_gesture(UndoScope::Preset).unwrap();
            set_preset_param_owned_inner(
                &mut inner,
                name.into(),
                "fx.1.type".into(),
                Some(SynthFxType::Delay.index().to_string()),
                &token,
            )
            .unwrap();
            assert!(inner.undo.end_owned_gesture(&token));
            assert!(!inner.audio.live_synth_active());
            assert_eq!(
                crate::test_alloc::operations(|| backend.fill_output(&mut actual)),
                0
            );
            assert!(actual.iter().all(|sample| *sample == 0.0));

            let patch = crate::live_synth::patch(&inner.project.presets[0].params, None).unwrap();
            assert_eq!(patch.fx[0].fx_type, SynthFxType::Delay);
            assert!(patch.fx[0].enabled);
            reference = OpenSynth::new_with_tempo(patch.clone(), 120.0);
            reference.note_on(0, 60, 100);
            inner
                .audio
                .live_synth_note_on(name, || Ok(patch.into()), 120.0, 60, 100)
                .unwrap();
        } else {
            apply_single_parameter(
                &mut inner,
                name.into(),
                "fx.1.enabled".into(),
                Some("1".into()),
            )
            .unwrap();
            assert!(inner.audio.live_synth_active());
            reference.set_param("fx.1.enabled", 1.0);
        }
        assert_eq!(
            crate::test_alloc::operations(|| backend.fill_output(&mut actual)),
            0
        );
        reference.render_interleaved(&mut expected, AUDITION_RATE);
        assert_eq!(actual, expected);
        for (key, value) in [
            ("fx.1.mix", 0.25),
            ("fxmod.64.amount", 0.5),
            ("mod.64.amount", 0.5),
        ] {
            apply_single_parameter(&mut inner, name.into(), key.into(), Some(value.to_string()))
                .unwrap();
            assert!(inner.audio.live_synth_active());
            reference.set_param(key, value);
            assert_eq!(
                crate::test_alloc::operations(|| backend.fill_output(&mut actual)),
                0,
                "{key}"
            );
            reference.render_interleaved(&mut expected, AUDITION_RATE);
            assert_eq!(actual, expected, "{key}");
        }
    }
}

#[test]
fn live_source_and_lfo_edits_keep_callback_allocation_free() {
    use oc_synth::synth::granular::{GrainWindow, GranularPatch};
    use oc_synth::synth::{OpenSynth, SynthPatch, Waveform};

    let root = tempfile::tempdir().unwrap();
    let sample = root.path().join("grain.wav");
    oc_engine::wav::write_stereo_f32_wav(&sample, &[0.05; 4096], AUDITION_RATE).unwrap();
    let name = "Lead";
    let backend = audition_backend();
    let mut audio = crate::audio::AudioState::with_backend(backend.clone());
    let mut actual = [0.0; 512];
    let mut expected = [0.0; 512];
    for (initial, key, value) in [
        (0.0, "osc.a.waveform", 5.0),
        (5.0, "osc.a.waveform", 0.0),
        (5.0, "osc.a.waveform", 6.0),
        (0.0, "lfo.waveform", 2.0),
        (0.0, "lfo2.waveform", 2.0),
        (0.0, "lfo.curve.0", 0.5),
    ] {
        let mut patch = SynthPatch::default();
        patch.set_param("osc.a.waveform", initial);
        if patch.oscillator_a_waveform == Waveform::Granular {
            patch.granular[0] = Some(GranularPatch {
                sample: sample.clone(),
                channel_mode: Default::default(),
                pitch_mode: Default::default(),
                read_mode: Default::default(),
                envelope: None,
                root_note: 60.0,
                density: 60.0,
                grain_length: 0.03,
                position: 0.0,
                loop_start: 0.0,
                loop_end: 0.0,
                ping_pong: false,
                loop_grains: false,
                scan_rate: 0.0,
                window: GrainWindow::Hann,
                window_param: 0.5,
                window_skew: 0.0,
                random_offset: 0.0,
                random_length: 0.0,
                random_pitch: 0.0,
                random_direction: 0.0,
                random_pan: 0.0,
                random_gain: 0.0,
                reverse: false,
                pitch_track: true,
                gain: 1.0,
                seed: 1,
            });
        }
        patch.set_param("osc.b.waveform", 1.0);
        patch.set_param("osc.b.level", 0.25);
        let mut reference = OpenSynth::new_with_tempo(patch.clone(), 120.0);
        reference.note_on(0, 60, 100);
        audio
            .live_synth_note_on(name, || Ok(patch.into()), 120.0, 60, 100)
            .unwrap();
        assert_eq!(
            crate::test_alloc::operations(|| backend.fill_output(&mut actual)),
            0
        );
        reference.render_interleaved(&mut expected, AUDITION_RATE);
        assert_eq!(actual, expected);

        for (live_key, live_value) in [
            ("osc.b.waveform", 0.0),
            ("lfo.shape.points", 4.0),
            ("lfo2.shape.points", 4.0),
        ] {
            audio.update_live_synth(name, live_key, live_value);
            assert!(audio.live_synth_active(), "{live_key}");
            reference.set_param(live_key, live_value);
        }
        assert_eq!(
            crate::test_alloc::operations(|| backend.fill_output(&mut actual)),
            0
        );
        reference.render_interleaved(&mut expected, AUDITION_RATE);
        assert_eq!(actual, expected);

        audio.update_live_synth(name, key, value);
        assert!(!audio.live_synth_active(), "{key}");
        assert_eq!(
            crate::test_alloc::operations(|| backend.fill_output(&mut actual)),
            0,
            "{key}"
        );
        assert!(actual.iter().all(|sample| *sample == 0.0), "{key}");
    }
}
