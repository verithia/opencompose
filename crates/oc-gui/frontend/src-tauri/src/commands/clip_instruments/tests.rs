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

fn submit(
    state: &AppState,
    request: AddInstrument,
) -> Result<crate::commands::shared::ProjectSnapshot, Issue> {
    tauri::async_runtime::block_on(apply(state, request))?;
    Ok(crate::commands::snapshot(&state.lock_inner()))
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
fn linked_and_inline_reuse_keep_the_existing_preset_and_all_of_its_effects() {
    let unrelated = format!(
        "@clip unrelated\n  - untouched | preset: OpenSynth\n{}",
        "    D4 q // unrelated\n".repeat(256)
    );
    for (inline, song) in [
        (false, SONG.to_owned()),
        (
            true,
            SONG.replace(
                "@clip phrase\n  - OpenSynth | preset: OpenSynth\n    C4 q\n@track keys\n  clip: phrase [0 - 1]\n  clip: phrase [1 - 2]\n",
                "@track keys\n  @clip phrase [0 - 1]\n    - OpenSynth | preset: OpenSynth\n      C4 q // keep this note\n",
            ),
        ),
    ] {
        let source = format!("{song}{unrelated}").replace('\n', "\r\n");
        let (_dir, state) = opened(&source);
        let original = state
            .lock_inner()
            .authored
            .as_ref()
            .unwrap()
            .project
            .clone();
        let previous = original.placed_clip_slot(0, 0, None).unwrap();
        let previous = previous.get(&original).unwrap();
        let ClipContent::Instrument(previous_score) = &previous.content else {
            panic!("expected instrument clip");
        };
        let request = request(
            &state,
            if inline { "occurrence" } else { "linked" },
            json!({"kind":"reuse","preset_id":original.presets[0].id}),
        );
        let work = oc_dsl::probe::scope();
        let snap = submit(&state, request).unwrap();
        assert_eq!(work.counts().renders, 0);
        assert_eq!(work.counts().identity_walks, 0);
        assert!(work.parsed_bytes() < unrelated.len(), "{:?}", work.counts());
        drop(work);

        let project = snap.authored.unwrap().project;
        assert_eq!(project.presets, original.presets);
        assert_eq!(project.clips.len(), if inline { 1 } else { 2 });
        let definition = project.placed_clip_slot(0, 0, None).unwrap();
        let ClipContent::Instrument(clip) = &definition.get(&project).unwrap().content else {
            panic!()
        };
        assert_eq!(clip.instruments.len(), 2);
        assert_eq!(clip.instruments[0], previous_score.instruments[0]);
        assert_eq!(definition.id(), previous.id);
        assert!(
            project.tracks[0]
                .placements
                .iter()
                .map(|placement| placement.id)
                .eq(original.tracks[0].placements.iter().map(|placement| placement.id))
        );
        assert!(clip.instruments[1].id.0 > original.checked_last_id().unwrap());
        assert_eq!(clip.instruments[1].name, "OpenSynth 2");
        assert_eq!(clip.instruments[1].preset, original.presets[0].name);

        let mut inner = state.lock_inner();
        let edited = inner.dsl_source.to_string();
        assert!(edited.ends_with(&unrelated.replace('\n', "\r\n")));
        assert!(edited.starts_with("// Keep this comment\r\n"));
        if inline {
            assert!(edited.contains("C4 q // keep this note\r\n"));
        }
        // Verify the source roundtrip, then lower without a reuse cache
        // using the live IDs that determine generated performance names.
        let reference = Candidate::from_splice(project.clone(), edited.clone()).unwrap();
        assert!(reference.document.playback_gap.is_none());
        assert_eq!(&inner.project, reference.prepared_score());
        let reopened = Candidate::parse(edited.clone()).unwrap();
        assert!(reopened.document.playback_gap.is_none());
        inner.undo_step().unwrap();
        assert_eq!(inner.dsl_source, source);
        inner.redo_step().unwrap();
        assert_eq!(inner.dsl_source.as_str(), edited.as_str());
        assert_eq!(&inner.project, reference.prepared_score());
    }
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

const CHANGE: &str = r#"@preset old | source: builtin, plugin: "builtin.open_synth"
  effects:
    - amp | gain: factor=0.25
@preset new | source: builtin, plugin: "builtin.open_synth"
  effects:
    - gain: factor=0.75
@bus room
@clip phrase
  - first | preset: old
    A4 q
  - second | preset: old, ch: 4, routes: [room: 50%] // keep routing
    [C4 E4] q v=80 // keep performance
@track row
  clip: phrase [0 - 1]
  clip: phrase [1 - 2]
"#;

fn performance(project: &Project, clip: usize) -> &oc_dsl::authored::InstrumentClip {
    let ClipContent::Instrument(score) = &project.clips[clip].content else {
        panic!()
    };
    score
}

fn change_request(state: &AppState, scope: &str) -> Value {
    let inner = state.lock_inner();
    let p = &inner.authored.as_ref().unwrap().project;
    json!({
        "base": {"document_start": inner.document_start, "revision":inner.revision,
            "content_epoch":inner.content_epoch, "save_epoch":inner.save_epoch},
        "scope":scope,
        "placement_id":p.tracks[0].placements[0].id, "clip_id":p.clips[0].id,
        "instrument_id":performance(p, 0).instruments.last().unwrap().id,
        "from_preset_id":p.presets[0].id, "preset_id":p.presets[1].id
    })
}

fn change(state: &AppState, request: Value) -> Result<Project, Issue> {
    tauri::async_runtime::block_on(replace::apply(
        state,
        serde_json::from_value(request).unwrap(),
    ))
    .map(|_| {
        state
            .lock_inner()
            .authored
            .as_ref()
            .unwrap()
            .project
            .clone()
    })
}

#[test]
fn unplaced_definition_accepts_an_instrument_and_a_preset_change() {
    let source = CHANGE.split("@track").next().unwrap();
    let (_dir, state) = opened(source);
    let add = {
        let inner = state.lock_inner();
        let doc = &inner.authored.as_ref().unwrap().project;
        serde_json::from_value(json!({
            "base":Base::capture(&inner), "scope":"definition", "clip_id":doc.clips[0].id,
            "source":{"kind":"reuse", "preset_id":doc.presets[0].id}
        }))
        .unwrap()
    };
    let added = submit(&state, add).unwrap().authored.unwrap().project;
    let part = &performance(&added, 0).instruments[2];
    let swap = {
        let inner = state.lock_inner();
        json!({
            "base":Base::capture(&inner), "scope":"definition", "clip_id":added.clips[0].id,
            "instrument_id":part.id, "from_preset_id":added.presets[0].id, "preset_id":added.presets[1].id
        })
    };
    let updated = change(&state, swap).unwrap();
    assert!(updated.tracks.is_empty());
    assert_eq!(updated.clips.len(), 1);
    assert_eq!(updated.clips[0].id, added.clips[0].id);
    let updated = &performance(&updated, 0).instruments[2];
    assert_eq!(updated.id, part.id);
    assert_eq!(updated.preset, "new");
    let mut inner = state.lock_inner();
    assert!(inner.dsl_source.contains("// keep performance"));
    assert_eq!(inner.undo.applied_level(), 2);
    inner.undo_step().unwrap();
    inner.undo_step().unwrap();
    assert_eq!(inner.dsl_source, source);
}

#[test]
fn replace_preset_changes_only_the_reference_and_reopens_with_one_undo() {
    let unrelated = format!(
        "@clip unrelated\n  - untouched | preset: old\n{}",
        "    D4 q // retain unrelated source\n".repeat(256)
    );
    let source = format!("{CHANGE}{unrelated}").replace('\n', "\r\n");
    let (_dir, state) = opened(&source);
    let mut expected = state
        .lock_inner()
        .authored
        .as_ref()
        .unwrap()
        .project
        .clone();
    let request = change_request(&state, "linked");
    let work = oc_dsl::probe::scope();
    let updated = change(&state, request.clone()).unwrap();
    assert_eq!(work.counts().identity_walks, 0);
    assert_eq!(work.counts().renders, 0);
    assert!(work.parsed_bytes() < unrelated.len(), "{:?}", work.counts());
    drop(work);
    let ClipContent::Instrument(score) = &mut expected.clips[0].make_mut().content else {
        panic!()
    };
    score.instruments[1].preset = "new".into();
    expected.revision = updated.revision;
    assert_eq!(updated, expected);
    assert_eq!(change(&state, request).unwrap_err().code, "clip.stale");
    let mut inner = state.lock_inner();
    let edited = source.replace("second | preset: old", "second | preset: new");
    assert_eq!(inner.dsl_source, edited.as_str());
    assert_eq!(inner.undo.applied_level(), 1);
    inner.undo_step().unwrap();
    assert_eq!(inner.dsl_source, source);
    inner.redo_step().unwrap();
    assert_eq!(inner.dsl_source, edited.as_str());
    expected.revision += 2;
    assert_eq!(inner.authored.as_ref().unwrap().project, expected);
}

#[test]
fn replace_preset_forks_one_clip_and_preserves_both_recipes_and_performance() {
    let (_dir, state) = opened(CHANGE);
    let original = state
        .lock_inner()
        .authored
        .as_ref()
        .unwrap()
        .project
        .clone();
    let updated = change(&state, change_request(&state, "occurrence")).unwrap();
    assert_eq!(updated.presets, original.presets);
    assert_eq!(updated.clips.len(), 2);
    assert_eq!(updated.clips[0], original.clips[0]);
    let placements = &updated.tracks[0].placements;
    assert_eq!(placements[1], original.tracks[0].placements[1]);
    assert!(
        matches!(&placements[0].content, oc_dsl::authored::PlacedContent::Shared(r) if r.id == Some(updated.clips[1].id))
    );
    let parts = &performance(&updated, 1).instruments;
    assert_eq!(parts.len(), 2);
    assert_eq!(parts[0].preset, "old");
    let mut expected = performance(&original, 0).instruments[1].clone();
    assert_ne!(parts[1].id, expected.id);
    assert_ne!(parts[1].events[0].id, expected.events[0].id);
    expected.id = parts[1].id;
    expected.events[0].id = parts[1].events[0].id;
    expected.preset = "new".into();
    assert_eq!(parts[1], expected);
    let mut inner = state.lock_inner();
    assert_eq!(inner.undo.applied_level(), 1);
    inner.undo_step().unwrap();
    assert_eq!(inner.dsl_source, CHANGE);
}

#[test]
fn replace_preset_rejects_wrong_owners_and_bound_effects_without_a_fork() {
    let (_dir, state) = opened(CHANGE);
    for field in [
        "placement_id",
        "clip_id",
        "instrument_id",
        "from_preset_id",
        "preset_id",
    ] {
        let mut edit = change_request(&state, "occurrence");
        edit[field] = json!(99999);
        assert_eq!(change(&state, edit).unwrap_err().code, "clip.target");
    }
    let mut same = change_request(&state, "occurrence");
    same["preset_id"] = same["from_preset_id"].clone();
    assert!(change(&state, same).is_err());
    assert_eq!(state.lock_inner().undo.applied_level(), 0);
    assert_eq!(state.lock_inner().dsl_source, CHANGE);
    for extra in [
        "@clip curve | automation: preset(old).out(main).fx(amp).factor\n  @0 0.5\n  @1q 0.75\n",
        "@control_link adjust | from: cc(1, 1)\n  -> target: clip(phrase).second.out(main).fx(amp).factor, formula: linear\n",
        "@clip filter | automation: clip(phrase).second.filter.cutoff\n  @0 200Hz\n  @1q 300Hz\n",
        "@bus back | routes: [clip(phrase).second.out(main).fx(amp).sidechain1]\n",
    ] {
        let source = CHANGE.replace(
            "gain: factor=0.25",
            if extra.starts_with("@bus") {
                "compression: ratio=4:1"
            } else {
                "gain: factor=0.25"
            },
        ) + extra;
        let (_dir, state) = opened(&source);
        let issue = change(&state, change_request(&state, "occurrence")).unwrap_err();
        assert_eq!(issue.code, "clip.preset_bound");
        assert_eq!(state.lock_inner().undo.applied_level(), 0);
        assert_eq!(state.lock_inner().dsl_source, source);
    }
}

#[test]
fn replace_preset_requires_the_same_named_kit_notes() {
    let source = r#"@kit old
  pad tap | note: C2
@kit new
  pad tap | note: C2
@clip song
  - hand | preset: old
    tap q
@track row
  clip: song [0 - 1]
"#;
    for (note, ok) in [("C2", true), ("D2", false)] {
        let source = source.replace(
            "@kit new\n  pad tap | note: C2",
            &format!("@kit new\n  pad tap | note: {note}"),
        );
        let (_dir, state) = opened(&source);
        let result = change(&state, change_request(&state, "linked"));
        if ok {
            let next = result.unwrap();
            assert_eq!(performance(&next, 0).instruments[0].preset, "new");
        } else {
            assert_eq!(result.unwrap_err().code, "clip.preset_incompatible");
            assert_eq!(state.lock_inner().dsl_source, source);
            assert_eq!(state.lock_inner().undo.applied_level(), 0);
        }
    }
}

#[test]
fn replace_preset_rejects_stale_epochs_and_keeps_multiline_properties() {
    let source = CHANGE.replace(
        "second | preset: old, ch: 4, routes: [room: 50%]",
        "second | ch: 4\n    preset: old // keep preset comment\n    routes: [room: 50%]",
    );
    let (_dir, state) = opened(&source);
    for field in ["document_start", "content_epoch", "save_epoch"] {
        let mut edit = change_request(&state, "occurrence");
        edit["base"][field] = json!(edit["base"][field].as_u64().unwrap() + 1);
        assert_eq!(change(&state, edit).unwrap_err().code, "clip.stale");
    }
    assert_eq!(state.lock_inner().undo.applied_level(), 0);
    assert_eq!(state.lock_inner().dsl_source, source);
    change(&state, change_request(&state, "linked")).unwrap();
    assert_eq!(
        state.lock_inner().dsl_source,
        source.replace("preset: old //", "preset: new //")
    );
}

#[test]
fn replace_preset_rejects_a_different_family_or_auxiliary_effects() {
    let recipe = "@preset new | source: builtin, plugin: \"builtin.open_synth\"\n  effects:\n    - gain: factor=0.75";
    for replacement in [
        "@kit new\n  pad tap | note: C2",
        "@preset new | source: clap, plugin: \"keys\"\n  effects:\n    out(2):\n      - gain: factor=0.75",
    ] {
        let source = CHANGE.replace(recipe, replacement);
        let (_dir, state) = opened(&source);
        let issue = change(&state, change_request(&state, "occurrence")).unwrap_err();
        assert_eq!(issue.code, "clip.preset_incompatible");
        assert_eq!(state.lock_inner().undo.applied_level(), 0);
        assert_eq!(state.lock_inner().dsl_source, source);
    }
}

#[test]
fn replace_preset_keeps_an_unchanged_playback_gap() {
    let source = CHANGE.replace("phrase [1 - 2]", "phrase [1 - 2], fade_in: 0.1s");
    let (_dir, state) = opened(&source);
    let before = state
        .lock_inner()
        .authored
        .as_ref()
        .unwrap()
        .playback_gap
        .clone();
    assert!(before.is_some());
    change(&state, change_request(&state, "linked")).unwrap();
    let inner = state.lock_inner();
    let doc = inner.authored.as_ref().unwrap();
    assert_eq!(doc.playback_gap, before);
    assert_eq!(inner.undo.applied_level(), 1);
    assert_eq!(performance(&doc.project, 0).instruments[1].preset, "new");
}
