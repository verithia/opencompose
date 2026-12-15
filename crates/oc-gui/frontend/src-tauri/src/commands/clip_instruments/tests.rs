use super::*;
use crate::{commands, state::clip_document::Candidate};
use oc_dsl::authored::ClipContent;
use serde_json::{Value, json};

const SONG: &str = r#"// Keep this comment
@preset OpenSynth | source: builtin, plugin: "builtin.open_synth"
  effects:
    - gain: factor=0.5
@clip phrase
  - OpenSynth | preset: OpenSynth
    C4 q
@track keys
  clip: phrase [0 - 1]
  clip: phrase [1 - 2]
"#;

fn opened(source: &str) -> (tempfile::TempDir, AppState) {
    let dir = tempfile::tempdir().unwrap();
    let state = AppState::new();
    {
        let mut inner = state.lock_inner();
        inner.audio.set_automatic_preload(false);
        inner.audio.soundfont_path = None;
        commands::install_clip_project(
            &mut inner,
            dir.path().join("Song.ocp"),
            Candidate::parse(source.into()).unwrap(),
            true,
        )
        .unwrap();
    }
    (dir, state)
}

fn request(state: &AppState, scope: &str, source: Value) -> AddInstrument {
    let inner = state.lock_inner();
    let placement = &inner.authored.as_ref().unwrap().project.tracks[0].placements[0];
    let clip_id = match &placement.content {
        oc_dsl::authored::PlacedContent::Inline(c) => c.id,
        oc_dsl::authored::PlacedContent::Shared(r) => r.id.unwrap(),
    };
    serde_json::from_value(json!({
        "base": {"document_start": inner.document_start, "revision":inner.revision,
            "content_epoch":inner.content_epoch, "save_epoch":inner.save_epoch},
        "placement_id":placement.id, "clip_id":clip_id, "scope":scope, "source":source,
    }))
    .unwrap()
}

fn submit(state: &AppState, request: AddInstrument) -> Result<ProjectSnapshot, Issue> {
    tauri::async_runtime::block_on(apply(state, request))
}

#[test]
fn creating_an_instrument_isolates_only_its_occurrence_in_one_undo() {
    let (_dir, state) = opened(SONG);
    let before = request(&state, "linked", json!({"kind":"kit"}));
    let snap = submit(
        &state,
        request(&state, "occurrence", json!({"kind":"synth"})),
    )
    .unwrap();
    let mut project = snap.authored.unwrap().project;
    assert_eq!(project.clips.len(), 2);
    assert_eq!(project.presets.len(), 2);
    assert_eq!(project.presets[0].effects.len(), 1);
    assert!(project.presets[1].effects.is_empty());
    assert_eq!(project.presets[1].name, "OpenSynth 2");
    for (i, clip) in project.clips.iter().enumerate() {
        let ClipContent::Instrument(clip) = &clip.content else {
            panic!()
        };
        assert_eq!(clip.instruments.len(), i + 1);
        assert_eq!(clip.instruments[i].preset, project.presets[i].name);
    }
    assert_eq!(submit(&state, before).unwrap_err().code, "clip.stale");
    let mut inner = state.lock_inner();
    assert!(inner.dsl_source.starts_with("// Keep this comment"));
    assert_eq!(inner.undo.applied_level(), 1);
    inner.undo_step().unwrap();
    assert_eq!(inner.dsl_source, SONG);
    inner.redo_step().unwrap();
    project.revision += 2; // Undo and redo each publish a new revision.
    assert_eq!(inner.authored.as_ref().unwrap().project, project);
}

#[test]
fn linked_reuse_keeps_the_existing_preset_and_all_of_its_effects() {
    let (_dir, state) = opened(SONG);
    let original = state
        .lock_inner()
        .authored
        .as_ref()
        .unwrap()
        .project
        .presets
        .clone();
    let snap = submit(
        &state,
        request(
            &state,
            "linked",
            json!({"kind":"reuse","preset_id":original[0].id}),
        ),
    )
    .unwrap();
    let project = snap.authored.unwrap().project;
    assert_eq!(project.presets, original);
    assert_eq!(project.clips.len(), 1);
    let ClipContent::Instrument(clip) = &project.clips[0].content else {
        panic!()
    };
    assert_eq!(clip.instruments.len(), 2);
    assert_eq!(clip.instruments[1].name, "OpenSynth 2");
    assert_eq!(clip.instruments[1].preset, original[0].name);
}

#[test]
fn an_empty_clip_accepts_a_kit_with_real_synthesized_voices() {
    let (_dir, state) = opened("@track beats\n  @clip bars [0 - 1] | length: 1q\n");
    let snap = submit(&state, request(&state, "occurrence", json!({"kind":"kit"}))).unwrap();
    let document = snap.authored.unwrap();
    assert!(document.playback_gap.is_none());
    let PresetSource::Kit { pads, layers, .. } = &document.project.presets[0].source else {
        panic!()
    };
    assert_eq!(pads.len(), 7);
    assert!(layers.is_empty());
    for pad in pads {
        let note = pad.note.checked_to_midi().unwrap();
        assert_eq!(
            oc_synth::drumkit::VoiceKind::from_note(note)
                .unwrap()
                .as_str(),
            pad.name
        );
    }
    let mut inner = state.lock_inner();
    inner.undo_step().unwrap();
    assert!(inner.authored.as_ref().unwrap().project.presets.is_empty());
}

#[test]
fn unavailable_instrument_never_publishes_a_clone_or_a_preset() {
    let (_dir, state) = opened(SONG);
    let mut stale = request(&state, "occurrence", json!({"kind":"kit"}));
    stale.clip_id = ClipId(999999);
    assert_eq!(submit(&state, stale).unwrap_err().code, "clip.target");
    for source in [
        json!({"kind":"reuse","preset_id":999999}),
        json!({"kind":"soundfont","program":0}),
    ] {
        assert_eq!(
            submit(&state, request(&state, "occurrence", source))
                .unwrap_err()
                .code,
            "clip.instrument"
        );
        let inner = state.lock_inner();
        assert_eq!(inner.dsl_source, SONG);
        assert_eq!(inner.undo.applied_level(), 0);
        assert!(!inner.dirty);
    }
    assert!(serde_json::from_value::<Source>(json!({"kind":"synth","file":"bad"})).is_err());
}

#[test]
fn catalog_omits_effects_missing_paths_and_ambiguous_plugin_ids() {
    let dir = tempfile::tempdir().unwrap();
    let entry = PluginInfo {
        id: "one".into(),
        format: PluginFormat::Vst3,
        name: "Keys".into(),
        vendor: "Test".into(),
        path: dir.path().to_str().unwrap().into(),
        category: PluginCategory::Instrument,
        num_params: 0,
        version: None,
        architectures: vec![],
        state_abi: None,
    };
    let mut entries = vec![
        entry.clone(),
        PluginInfo {
            id: "two".into(),
            ..entry.clone()
        },
        PluginInfo {
            id: "three".into(),
            category: PluginCategory::Effect,
            ..entry.clone()
        },
        PluginInfo {
            id: "four".into(),
            path: String::new(),
            ..entry.clone()
        },
    ];
    assert_eq!(plugins(&entries).len(), 2);
    entries.push(PluginInfo {
        id: "ONE".into(),
        ..entry
    });
    let choices = plugins(&entries);
    assert_eq!(choices.len(), 1);
    assert_eq!(choices[0].id, "two");
}

#[test]
fn unavailable_and_incomplete_plugin_inventory_have_distinct_statuses() {
    let (plugins, stamp, status) = plugin_section(None);
    assert!(plugins.is_empty());
    assert_eq!(stamp, None);
    assert_eq!(status, PluginInventoryStatus::Unavailable);

    let snapshot = oc_host::InventorySnapshot {
        generation: 42,
        roots: vec![oc_host::RootInventory {
            path: "/unavailable".into(),
            origin: oc_host::FolderOrigin::User,
            access: oc_host::RootAccess::Incomplete,
            stale: true,
            failures: vec![],
            bundles: vec![],
        }],
        plugins: vec![],
    };
    let (_, stamp, status) = plugin_section(Some(&snapshot));
    assert_eq!(stamp, Some(42));
    assert_eq!(status, PluginInventoryStatus::Incomplete);
    assert!(check_inventory_stamp(Some(42), stamp).is_ok());
    assert_eq!(
        check_inventory_stamp(Some(41), stamp).unwrap_err().code,
        "clip.instrument_source_stale"
    );
}
