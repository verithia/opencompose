//! Saving off the document lock: a plain save leaves playback alone, a Save As
//! re-points the resource root, and an edit that races the write stays unsaved.

use std::path::Path;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use super::support::{TempDir, state_with_project};

use crate::commands::project::{
    SaveSource, needs_repoint, publish_save, save_captured, save_document, save_file_inner,
    save_with_retirement, snapshot_for_save, warm_preload_if_current, write_save,
};

const SONG: &str = "@ocp \"0.1.0\"\n@project \"Save\"\n  tempo: 120\n";

fn saved_state(label: &str) -> (TempDir, crate::state::AppState) {
    let dir = TempDir::new(label);
    std::fs::create_dir_all(dir.path()).unwrap();
    let state = state_with_project(SONG, dir.path());
    (dir, state)
}

#[test]
fn restoring_a_score_preserves_the_original_save_base() {
    let (_dir, state) = saved_state("recover-external-change");
    let saved = save_document(None, &state, None).unwrap();
    let path = std::path::PathBuf::from(saved.path);
    let restored = oc_dsl::parse(&SONG.replace("120", "135")).unwrap();
    crate::commands::project::replace_project(
        &mut state.lock_inner(),
        restored,
        Some(path.clone()),
    )
    .unwrap();
    std::fs::write(&path, b"external edit").unwrap();
    assert!(save_document(None, &state, None).is_err());
    assert_eq!(std::fs::read(&path).unwrap(), b"external edit");
}

#[test]
fn history_relocation_blocks_replacement_and_both_phases_of_save() {
    let (dir, state) = saved_state("pending-history");
    let saved = save_document(None, &state, None).unwrap();
    let to = std::path::PathBuf::from(saved.path);
    let from = dir.path().join("old.ocp");
    let captured = snapshot_for_save(None, &state).unwrap();
    state
        .lock_inner()
        .begin_history_move(crate::project_data::PendingRelocation {
            from: from.clone(),
            to: to.clone(),
            source_key: None,
            how: crate::project_data::Relocation::Move,
        });
    let previous = oc_dsl::parse(SONG).unwrap();
    assert!(
        crate::commands::project::replace_project(&mut state.lock_inner(), previous, Some(from))
            .is_err()
    );
    assert!(snapshot_for_save(None, &state).is_err());
    assert!(save_captured(captured, &state).is_err());
    let before = std::fs::read(&to).unwrap();
    {
        let mut inner = state.lock_inner();
        inner.project.name = Some("Unsaved".into());
        inner.dsl_source = oc_dsl::serialize(&inner.project).into();
        inner.dirty = true;
        assert!(crate::project_persist::flush(&mut inner).is_err());
    }
    assert!(crate::project_persist::flush_state(&state).is_err());
    assert_eq!(std::fs::read(&to).unwrap(), before);
    assert!(state.lock_inner().dirty);
    assert_eq!(state.lock_inner().file_path.as_ref(), Some(&to));
}

#[test]
fn a_save_refuses_a_project_file_changed_outside_the_app() {
    let (_dir, state) = saved_state("save-external-change");
    let first = save_document(None, &state, None).unwrap();
    let path = Path::new(&first.path);
    assert!(
        state.lock_inner().project_file.is_some(),
        "a published save records the on-disk base"
    );
    std::fs::write(path, "@project \"External writer\"\n  tempo: 90\n").unwrap();

    {
        let mut inner = state.lock_inner();
        inner.project.name = Some("Local edit".into());
        inner.dsl_source = oc_dsl::serialize(&inner.project).into();
    }
    let error = save_document(None, &state, None)
        .err()
        .expect("the stale save must fail");
    assert!(
        error.message().contains("project file"),
        "{}",
        error.message()
    );
    assert_eq!(
        std::fs::read_to_string(path).unwrap(),
        "@project \"External writer\"\n  tempo: 90\n"
    );
}

#[test]
fn score_save_as_also_works_after_the_parent_directory_moves() {
    let dir = TempDir::new("save-as-score-after-move");
    let source = dir.path().join("before");
    std::fs::create_dir_all(&source).unwrap();
    let state = state_with_project(SONG, &source);
    let initial = save_document(None, &state, None).unwrap();
    let expected = std::fs::read(&initial.path).unwrap();
    std::fs::rename(&source, dir.path().join("after")).unwrap();
    let destination = dir.path().join("Score.ocp");
    let saved = save_document(Some(destination.display().to_string()), &state, None).unwrap();
    assert!(saved.published);
    assert_eq!(std::fs::read(&destination).unwrap(), expected);
    assert_eq!(state.lock_inner().file_path.as_ref(), Some(&destination));
}

#[test]
fn score_save_as_recovers_after_its_original_folder_moves() {
    let dir = TempDir::new("score-save-after-folder-move");
    let root = dir.path().join("original");
    std::fs::create_dir_all(&root).unwrap();
    let original = root.join("Song.ocp");
    std::fs::write(&original, SONG).unwrap();
    let state = crate::state::AppState::new();
    {
        let mut inner = state.lock_inner();
        inner.audio.set_automatic_preload(false);
        crate::commands::open_project(&mut inner, SONG, Some(original.clone())).unwrap();
        inner.project.properties.tempo = 130.0;
        inner.dsl_source = oc_dsl::serialize(&inner.project).into();
        inner.bump_revision();
        inner.dirty = true;
    }
    let moved = dir.path().join("moved");
    std::fs::rename(&root, &moved).unwrap();
    std::fs::create_dir(&root).unwrap();
    assert!(save_document(None, &state, None).is_err());
    assert!(!original.exists());

    let recovered = dir.path().join("Recovered.ocp");
    let result = save_document(Some(recovered.display().to_string()), &state, None).unwrap();
    assert!(result.published);
    let reopened = oc_dsl::parse(&std::fs::read_to_string(&recovered).unwrap()).unwrap();
    assert_eq!(reopened.properties.tempo, 130.0);
    assert_eq!(
        std::fs::read_to_string(moved.join("Song.ocp")).unwrap(),
        SONG
    );
    assert!(!state.lock_inner().dirty);
}

#[test]
fn agent_and_quit_flush_do_not_publish_in_a_recreated_project_folder() {
    use crate::state::clip_document::Candidate;

    let dir = TempDir::new("flush-after-folder-move");
    let root = dir.path().join("original");
    std::fs::create_dir_all(&root).unwrap();
    let original = root.join("Song.ocp");
    let state = crate::state::AppState::new();
    {
        let mut inner = state.lock_inner();
        inner.audio.set_automatic_preload(false);
        crate::commands::install_clip_project(
            &mut inner,
            original.clone(),
            Candidate::parse(SONG.into()).unwrap(),
            true,
        )
        .unwrap();
        inner.dirty = true;
    }
    let moved = dir.path().join("moved");
    std::fs::rename(&root, &moved).unwrap();
    std::fs::create_dir(&root).unwrap();

    assert!(crate::project_persist::flush_state(&state).is_err());
    crate::project_persist::flush_exit(&state);
    assert!(!original.exists());
    assert!(!crate::project_persist::backup_path(&original).exists());
    assert_eq!(
        std::fs::read_to_string(moved.join("Song.ocp")).unwrap(),
        SONG
    );
    assert!(state.lock_inner().dirty);
}

#[test]
fn save_as_recovers_a_self_contained_project_after_its_folder_moves() {
    use crate::state::clip_document::Candidate;
    use crate::state::{UndoEdit, UndoScope};

    let dir = TempDir::new("save-as-after-folder-move");
    let root = dir.path().join("original");
    let nested = root.join("nested");
    std::fs::create_dir_all(&nested).unwrap();
    let original = nested.join("Song.ocp");
    let state = crate::state::AppState::new();
    let edited = SONG.replace("120", "130");
    {
        let mut inner = state.lock_inner();
        inner.audio.set_automatic_preload(false);
        crate::commands::install_clip_project(
            &mut inner,
            original.clone(),
            Candidate::parse(SONG.into()).unwrap(),
            true,
        )
        .unwrap();
        let before = &inner.authored.as_ref().unwrap().project;
        let next = Candidate::parse_edit(edited.clone(), before).unwrap();
        let revision = inner.revision;
        inner
            .commit_clip(
                next,
                UndoEdit::new("Tempo", UndoScope::Project),
                revision,
                None,
            )
            .unwrap();
    }
    let moved = dir.path().join("moved");
    std::fs::rename(&root, &moved).unwrap();
    assert!(save_document(None, &state, None).is_err());
    assert!(state.lock_inner().dirty);

    let target = dir.path().join("Recovered.ocp");
    let saved = save_document(Some(target.display().to_string()), &state, None).unwrap();
    assert!(saved.published);
    assert_eq!(std::fs::read_to_string(&target).unwrap(), edited);
    assert_eq!(
        std::fs::read_to_string(moved.join("nested/Song.ocp")).unwrap(),
        SONG
    );
    assert!(!original.exists());
    let inner = state.lock_inner();
    assert_eq!(inner.file_path.as_deref(), Some(target.as_path()));
    assert!(!inner.dirty);
}

#[test]
fn save_as_does_not_bind_relative_media_to_a_different_file_after_its_folder_moves() {
    use crate::state::clip_document::Candidate;

    let dir = TempDir::new("save-as-missing-relative-media");
    let root = dir.path().join("original");
    let nested = root.join("nested");
    std::fs::create_dir_all(&nested).unwrap();
    let original = nested.join("Song.ocp");
    let source = "@project\n@clip hit | sample: \"hit.wav\"\n@track drums\n  clip: hit [0 - 1]\n";
    let state = crate::state::AppState::new();
    {
        let mut inner = state.lock_inner();
        inner.audio.set_automatic_preload(false);
        crate::commands::install_clip_project(
            &mut inner,
            original.clone(),
            Candidate::parse(source.into()).unwrap(),
            true,
        )
        .unwrap();
        inner.dirty = true;
    }
    std::fs::write(nested.join("hit.wav"), b"original media").unwrap();
    std::fs::rename(&root, dir.path().join("moved")).unwrap();
    let target = dir.path().join("Recovered.ocp");
    let other_media = dir.path().join("hit.wav");
    std::fs::write(&other_media, b"different media").unwrap();

    assert!(save_document(Some(target.display().to_string()), &state, None).is_err());
    assert!(!target.exists());
    assert_eq!(std::fs::read(other_media).unwrap(), b"different media");
    std::fs::create_dir_all(&nested).unwrap();
    std::fs::write(nested.join("hit.wav"), b"replacement media").unwrap();
    let clean_target = dir.path().join("clean");
    std::fs::create_dir(&clean_target).unwrap();
    let clean_project = clean_target.join("Recovered.ocp");
    assert!(save_document(Some(clean_project.display().to_string()), &state, None).is_err());
    assert!(save_document(None, &state, None).is_err());
    assert!(!clean_project.exists());
    assert!(!clean_target.join("hit.wav").exists());
    assert!(!original.exists());
    assert_eq!(
        std::fs::read(nested.join("hit.wav")).unwrap(),
        b"replacement media"
    );
    let inner = state.lock_inner();
    assert_eq!(inner.file_path.as_deref(), Some(original.as_path()));
    assert!(inner.dirty);
}

#[cfg(unix)]
#[test]
fn save_as_copies_the_original_note_when_its_folder_is_redirected() {
    use crate::ai::project_instructions;
    use crate::state::clip_document::Candidate;

    let dir = TempDir::new("save-as-redirected-notes");
    let root = dir.path().join("original");
    let other = dir.path().join("other");
    std::fs::create_dir_all(&root).unwrap();
    std::fs::create_dir(&other).unwrap();
    let _notes = project_instructions::test_root(&dir.path().join("notes"));
    let original = root.join("Song.ocp");
    let other_project = other.join("Song.ocp");
    std::fs::write(&other_project, SONG).unwrap();
    let state = crate::state::AppState::new();
    {
        let mut inner = state.lock_inner();
        inner.audio.set_automatic_preload(false);
        crate::commands::install_clip_project(
            &mut inner,
            original.clone(),
            Candidate::parse(SONG.into()).unwrap(),
            true,
        )
        .unwrap();
    }
    let notes = project_instructions::Store::config();
    notes.save(&original, "Original note").unwrap();
    notes.save(&other_project, "Unrelated note").unwrap();
    std::fs::rename(&root, dir.path().join("moved")).unwrap();
    std::os::unix::fs::symlink(&other, &root).unwrap();

    let target = dir.path().join("Recovered.ocp");
    let saved = save_document(Some(target.display().to_string()), &state, None).unwrap();
    assert!(saved.published);
    assert_eq!(notes.load(&target).unwrap().text, "Original note");
    assert_eq!(notes.load(&other_project).unwrap().text, "Unrelated note");
    assert_eq!(std::fs::read_to_string(&other_project).unwrap(), SONG);
}

#[test]
fn an_agent_flush_supplies_the_next_desktop_save_with_the_current_file_base() {
    let (_dir, state) = saved_state("save-after-agent");
    let initial = save_document(None, &state, None).unwrap();
    let first = state.lock_inner().project_file.clone().unwrap();

    let revision = {
        let mut inner = state.lock_inner();
        inner.project.properties.tempo = 130.0;
        inner.dsl_source = oc_dsl::serialize(&inner.project).into();
        inner.dirty = true;
        inner.bump_revision();
        inner.revision
    };
    crate::project_persist::flush_receipt(&state, &serde_json::json!({"revision": revision}))
        .unwrap()
        .unwrap();
    assert_ne!(state.lock_inner().project_file.as_ref(), Some(&first));

    {
        let mut inner = state.lock_inner();
        inner.project.properties.tempo = 140.0;
        inner.dsl_source = oc_dsl::serialize(&inner.project).into();
        inner.dirty = true;
        inner.bump_revision();
    }
    assert!(save_document(None, &state, None).unwrap().published);
    assert!(
        std::fs::read_to_string(initial.path)
            .unwrap()
            .contains("140")
    );
}

/// A save that changes nothing on disk leaves the audio graph running.
#[test]
fn a_plain_save_leaves_playback_alone() {
    let (dir, state) = saved_state("save-in-place");
    let path = dir.path().join("song.ocp");
    // The first save establishes where the document and its resources live.
    let first = save_document(None, &state, None).unwrap();
    assert_eq!(Path::new(&first.path), path);
    assert_eq!(
        state.lock_inner().audio.resource_root.as_deref(),
        Some(dir.path())
    );

    // The same document, written to the same directory a second time.
    {
        let mut inner = state.lock_inner();
        inner.audio.render_dirty = false;
    }
    let saved = save_document(None, &state, None).unwrap();
    assert!(!saved.repointed, "the resource directory did not move");
    let inner = state.lock_inner();
    assert!(
        inner.audio.render_thread.is_none(),
        "a plain save must not warm the graph"
    );
    assert!(
        !inner.audio.render_dirty,
        "a plain save must not invalidate the render cache"
    );
    assert_eq!(inner.audio.resource_root.as_deref(), Some(dir.path()));
    assert_eq!(inner.file_path.as_deref(), Some(path.as_path()));
    assert!(!inner.dirty, "the document that was written is clean");
    assert_eq!(std::fs::read_to_string(&path).unwrap(), inner.dsl_source);
}

const LIBRARY_VOICE: &str = "11111111111111111111111111111111.json";

fn library_voice() -> (tempfile::TempDir, std::path::PathBuf, Vec<u8>) {
    use oc_synth::synth::{SynthPatch, document::PatchDocument};

    let library = tempfile::tempdir().unwrap();
    let assets = library.path().join("assets");
    std::fs::create_dir(&assets).unwrap();
    let patch = assets.join(LIBRARY_VOICE);
    let sample = oc_engine::wav::mono_wav_bytes(&[0.25; 8_000], 8_000).unwrap();
    std::fs::write(assets.join("voice.wav"), &sample).unwrap();
    let document = PatchDocument {
        version: PatchDocument::PORTABLE_VERSION,
        name: "Voice".into(),
        author: "OpenCompose".into(),
        category: "Test".into(),
        use_policy: "Fixture".into(),
        patch: SynthPatch {
            sampler: Some(oc_synth::sampler::SamplerPatch {
                regions: vec![
                    serde_json::from_value(serde_json::json!({"sample":"voice.wav"})).unwrap(),
                ],
                ..Default::default()
            }),
            ..Default::default()
        },
    };
    std::fs::write(&patch, document.to_json().unwrap()).unwrap();
    (library, patch, sample)
}

fn render_voice(project: &oc_dsl::ast::Project, root: &Path) -> Vec<f32> {
    let mut cache = oc_engine::render_cache::RenderCache::new();
    cache.set_resource_root(Some(root.to_path_buf()));
    cache
        .render_full(
            project,
            Path::new("unused.sf2"),
            8_000,
            &mut Default::default(),
        )
        .unwrap()
}

#[test]
fn clip_save_as_to_a_sibling_collects_only_managed_voices_and_refuses_a_stale_copy() {
    use crate::state::{AppState, clip_document::Candidate};
    use std::{fs, sync::Arc};

    let (library, patch, _) = library_voice();
    let dir = tempfile::tempdir().unwrap();
    let original = dir.path().join("Source.ocp");
    let target = dir.path().join("Copy.ocp");
    let managed = serde_json::to_string(&patch).unwrap();
    let other = serde_json::to_string(&dir.path().join(LIBRARY_VOICE)).unwrap();
    let source = format!(
        "{SONG}@preset a | source: builtin, plugin: \"builtin.open_synth\"\n  params: {{open_synth_state_file: {managed}}}\n@preset b | source: builtin, plugin: \"builtin.open_synth\"\n  params: {{open_synth_state_file: {other}}}\n@clip unused | length: 1q\n"
    );
    fs::write(&original, &source).unwrap();
    let state = Arc::new(AppState::new());
    {
        let mut inner = state.lock_inner();
        inner.audio.set_automatic_preload(false);
        let parsed = Candidate::parse(source.clone()).unwrap();
        crate::commands::install_clip_project(&mut inner, original.clone(), parsed, false).unwrap();
    }
    let save = |path: &Path| {
        let request = snapshot_for_save(Some(path.display().to_string()), &state).unwrap();
        save_with_retirement(request, &state, library.path(), || {})
    };
    let copy = dir.path().join("media/patches/library").join(LIBRARY_VOICE);
    save(&original).unwrap();
    assert_eq!(fs::read_to_string(&original).unwrap(), source);
    assert!(!copy.exists());
    let concurrent = Arc::clone(&state);
    crate::project_resources::AFTER_STAGE.set(Some(Box::new(move || {
        concurrent.lock_inner().bump_revision();
    })));
    assert!(save(&target).is_err());
    assert!(!copy.exists());
    assert!(!target.exists());
    assert_eq!(state.lock_inner().dsl_source, source);
    assert!(save(&target).unwrap().repointed);
    assert_eq!(fs::read(copy).unwrap(), fs::read(&patch).unwrap());
    assert_eq!(
        fs::read_to_string(target).unwrap(),
        source.replace(
            &managed,
            &format!("\"media/patches/library/{LIBRARY_VOICE}\"")
        )
    );
}

#[test]
fn clip_save_as_collects_library_voices_and_publishes_the_same_source() {
    use crate::commands::install_clip_project;
    use crate::state::{AppState, clip_document::Candidate};
    use std::fs;
    let (library, patch, sample) = library_voice();
    let dir = tempfile::tempdir().unwrap();
    let original = dir.path().join("Source.ocp");
    let quoted = serde_json::to_string(&patch).unwrap();
    let source = format!(
        "// Keep {quoted}\r\n@project \"Portable\"\r\n@preset voice | source: builtin, plugin: \"builtin.open_synth\"\r\n  params: {{open_synth_state_file: {quoted}}} // Voice\r\n@preset spare | source: builtin, plugin: \"builtin.open_synth\", params: {{open_synth_state_file: {quoted}}}\r\n@clip line\r\n  - lead | preset: voice\r\n    @0 C4 q\r\n@track keys\r\n  clip: line [0 - 1]\r\n"
    );
    fs::write(&original, &source).unwrap();
    let open = |path: &Path| {
        let state = AppState::new();
        let mut inner = state.lock_inner();
        inner.audio.set_automatic_preload(false);
        let parsed = Candidate::parse(fs::read_to_string(path).unwrap()).unwrap();
        install_clip_project(&mut inner, path.to_path_buf(), parsed, false).unwrap();
        drop(inner);
        state
    };
    let state = open(&original);
    let reference = render_voice(&state.lock_inner().project, dir.path());
    let moved = dir.path().join("portable");
    fs::create_dir(&moved).unwrap();
    let target = moved.join("Copy.ocp");
    let save = || {
        let request = snapshot_for_save(Some(target.display().to_string()), &state).unwrap();
        save_with_retirement(request, &state, library.path(), || {})
    };
    let assets = moved.join("media/patches/library");
    fs::create_dir_all(&assets).unwrap();
    fs::write(assets.join("voice.wav"), b"collision").unwrap();
    assert!(save().is_err());
    assert!(!target.exists());
    assert!(!assets.join(LIBRARY_VOICE).exists());
    assert_eq!(fs::read(assets.join("voice.wav")).unwrap(), b"collision");
    assert_eq!(state.lock_inner().dsl_source, source);
    fs::remove_file(assets.join("voice.wav")).unwrap();
    let saved = save().unwrap();
    assert!(saved.published && saved.repointed);
    assert_eq!(saved.revision, state.lock_inner().revision);
    let receipt = &serde_json::to_value(&saved).unwrap()["snapshot"];
    assert_eq!(receipt["revision"], saved.revision);
    assert_eq!(receipt["save_epoch"], saved.save_epoch);
    assert!(receipt["edit_patch"].is_object());
    assert_eq!(fs::read_to_string(&original).unwrap(), source);
    let stamped = oc_dsl::version::source_for_save(&source, None)
        .unwrap()
        .into_owned();
    let expected = stamped.replace(
        &format!("open_synth_state_file: {quoted}"),
        &format!("open_synth_state_file: \"media/patches/library/{LIBRARY_VOICE}\""),
    );
    assert_eq!(fs::read_to_string(&target).unwrap(), expected);
    assert_eq!(fs::read(assets.join("voice.wav")).unwrap(), sample);
    assert_eq!(
        fs::read(assets.join(LIBRARY_VOICE)).unwrap(),
        fs::read(&patch).unwrap()
    );
    {
        let mut inner = state.lock_inner();
        assert_eq!(inner.dsl_source, expected);
        inner.undo_step().unwrap();
        assert_eq!(inner.dsl_source, stamped);
        inner.redo_step().unwrap();
        assert_eq!(inner.dsl_source, expected);
        assert!(!inner.dirty);
    }
    drop(library);
    save_document(None, &state, None).unwrap();
    assert_eq!(fs::read_to_string(&target).unwrap(), expected);
    assert_eq!(render_voice(&state.lock_inner().project, &moved), reference);
    drop(state);
    let reopened = open(&target);
    let mut inner = reopened.lock_inner();
    assert_eq!(inner.dsl_source, expected);
    assert_eq!(render_voice(&inner.project, &moved), reference);
    inner.undo_step().unwrap();
    inner.redo_step().unwrap();
    assert_eq!(inner.dsl_source, expected);
}

#[test]
fn save_as_adopts_library_patch_paths_and_keeps_them_on_the_next_save() {
    let (library, patch, sample) = library_voice();
    let patch_name = LIBRARY_VOICE;
    let (dir, state) = saved_state("save-as-library");
    let source = format!(
        "@project \"Portable\"\n  tempo: 120 // Keep this comment\n@preset voice\n  source: builtin\n  plugin: \"builtin.open_synth\"\n  params: {{open_synth_state_file: \"{}\"}}\n@track lead | preset: voice, instrument: synth/lead_square\n  @phrase note [1:1 - 2:1]\n    C4 q\n",
        patch.display()
    );
    let reference = {
        let mut inner = state.lock_inner();
        inner.project = oc_dsl::parse(&source).unwrap();
        inner.dsl_source = source.into();
        render_voice(&inner.project, dir.path())
    };

    let moved = dir.path().join("portable");
    std::fs::create_dir(&moved).unwrap();
    let target = moved.join("song.ocp");
    let request = snapshot_for_save(Some(target.display().to_string()), &state).unwrap();
    let base = crate::commands::shared::DocumentBase::capture(&state.lock_inner());
    let written = save_with_retirement(request, &state, library.path(), || {}).unwrap();
    assert!(written.published && written.repointed);
    let wire = serde_json::to_value(&written).unwrap();
    let receipt = &wire["snapshot"];
    assert_eq!(
        receipt["edit_patch"]["base"],
        serde_json::to_value(base).unwrap()
    );
    assert_eq!(receipt["save_epoch"], written.save_epoch);
    assert_eq!(receipt["revision"], written.revision);
    assert!(!receipt["dsl_source"].as_str().unwrap().contains("@project"));
    assert!(receipt["edit_patch"]["score"]["presets"]["edits"].is_array());
    drop(library);
    let save_again = save_document(None, &state, None).unwrap();
    assert_eq!(save_again.path, target.display().to_string());
    let saved = std::fs::read_to_string(&target).unwrap();
    assert!(saved.contains("tempo: 120 // Keep this comment"));
    assert!(saved.contains(&format!("media/patches/library/{patch_name}")));
    assert_eq!(
        std::fs::read(moved.join("media/patches/library/voice.wav")).unwrap(),
        sample
    );
    let reopened = oc_dsl::parse(&saved).unwrap();
    assert_eq!(reference, render_voice(&reopened, &moved));
    assert_eq!(state.lock_inner().dsl_source, saved);
}

#[test]
fn save_as_checks_the_callers_revision_before_writing() {
    let (dir, state) = saved_state("save-as-stale");
    let target = dir.path().join("stale.ocp");
    let source = SaveSource {
        save_epoch: 0,
        revision: state.lock_inner().revision,
        path: Some(dir.path().join("song.ocp")),
    };
    state.lock_inner().bump_revision();
    let Err(error) = save_document(Some(target.display().to_string()), &state, Some(source)) else {
        panic!("a stale request cannot write the current document");
    };
    assert_eq!(serde_json::to_value(error).unwrap()["kind"], "save_changed");
    assert!(!target.exists());
}

#[test]
fn move_refuses_a_swapped_document_even_when_the_revision_is_reused() {
    let (dir, state) = saved_state("move-wrong-document");
    let saved = save_document(None, &state, None).unwrap();
    let previous = crate::commands::shared::DocumentBase::capture(&state.lock_inner());
    state.lock_inner().content_epoch += 1;
    let to = dir.path().join("new.ocp");
    assert!(matches!(
        crate::commands::project::move_project_at(&state, to.clone(), previous),
        Err(crate::commands::ProjectError::SaveChanged { .. })
    ));
    assert!(Path::new(&saved.path).is_file());
    assert!(!to.exists());
}

#[test]
fn a_cross_folder_move_rechecks_the_document_and_workspace_after_staging() {
    for select_workspace in [false, true] {
        let (dir, state) = saved_state("move-stale-after-stage");
        let saved = save_document(None, &state, None).unwrap();
        let from = Path::new(&saved.path);
        let original = std::fs::read(from).unwrap();
        let original_backup = crate::project_persist::backup_path(from);
        std::fs::write(&original_backup, b"source backup").unwrap();
        let next = dir.path().join("next");
        std::fs::create_dir(&next).unwrap();
        let to = next.join("moved.ocp");
        let state = std::sync::Arc::new(state);
        let during_stage = state.clone();
        crate::project_resources::AFTER_STAGE.set(Some(Box::new(move || {
            if select_workspace {
                crate::commands::detached_for(&during_stage);
            } else {
                during_stage.lock_inner().content_epoch += 1;
            }
        })));

        assert!(matches!(
            crate::commands::move_project_inner(&state, to.clone()),
            Err(crate::commands::ProjectError::SaveChanged { .. })
        ));
        assert!(!to.exists());
        assert_eq!(state.lock_inner().file_path.as_deref(), Some(from));
        assert_eq!(std::fs::read(from).unwrap(), original);
        assert_eq!(std::fs::read(original_backup).unwrap(), b"source backup");
    }
}

#[test]
fn moves_never_adopt_an_external_edit_as_the_next_save_base() {
    for across_folders in [false, true] {
        for replace in [false, true] {
            let (dir, state) = saved_state("move-external-edit");
            let saved = save_document(None, &state, None).unwrap();
            let from = Path::new(&saved.path);
            let to = if across_folders {
                let next = dir.path().join("next");
                std::fs::create_dir(&next).unwrap();
                next.join("new.ocp")
            } else {
                dir.path().join("new.ocp")
            };
            if replace {
                let replacement = dir.path().join("external.ocp");
                std::fs::copy(from, &replacement).unwrap();
                std::fs::rename(&replacement, from).unwrap();
            } else {
                std::fs::write(from, b"updated externally").unwrap();
            }
            let expected = std::fs::read(from).unwrap();
            assert!(matches!(
                crate::commands::move_project_inner(&state, to.clone()),
                Err(crate::commands::ProjectError::SaveChanged { .. })
            ));
            assert_eq!(state.lock_inner().file_path.as_deref(), Some(from));
            assert_eq!(std::fs::read(from).unwrap(), expected);
            assert!(!to.exists());
        }
    }
}

#[test]
fn withdrawal_requires_a_known_file_identity() {
    use crate::project_ownership::{FileFingerprint, withdraw_owned_file};
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("unidentified.ocp");
    std::fs::write(&file, b"same bytes").unwrap();
    let expected = FileFingerprint::of_bytes(None, b"same bytes");
    assert!(withdraw_owned_file(&file, &expected).is_err());
    assert_eq!(std::fs::read(file).unwrap(), b"same bytes");
}

#[test]
fn moving_across_folders_keeps_an_unrelated_destination_backup() {
    let (dir, state) = saved_state("move-foreign-backup");
    let saved = save_document(None, &state, None).unwrap();
    let old = crate::project_persist::backup_path(Path::new(&saved.path));
    std::fs::write(&old, b"source backup").unwrap();
    let dest = dir.path().join("next");
    std::fs::create_dir(&dest).unwrap();
    let target = dest.join("new.ocp");
    let claimed = crate::project_persist::backup_path(&target);
    std::fs::write(&claimed, b"unrelated").unwrap();
    crate::commands::move_project_inner(&state, target.clone()).unwrap();
    assert_eq!(std::fs::read(&claimed).unwrap(), b"unrelated");
    assert_eq!(std::fs::read(&old).unwrap(), b"source backup");
    assert!(target.exists());
}

#[test]
fn save_as_locks_a_hard_link_by_its_destination_name() {
    use crate::private_fs::{LockMode, LockWait, lock};
    let (dir, state) = saved_state("save-as-alias");
    let saved = save_document(None, &state, None).unwrap();
    let alias = dir.path().join("alias.ocp");
    std::fs::hard_link(&saved.path, &alias).unwrap();
    let key = crate::project_data::project_lock_path(&alias);
    crate::private_fs::ensure_dir(key.parent().unwrap()).unwrap();
    let other = lock(&key, LockMode::Exclusive, LockWait::NoWait).unwrap();
    let save = || save_document(Some(alias.display().to_string()), &state, None);
    assert!(save().is_err());
    assert_eq!(
        state.lock_inner().file_path.as_deref(),
        Some(Path::new(&saved.path))
    );
    drop(other);
    assert!(save().unwrap().published);
    assert_eq!(
        lock(&key, LockMode::Exclusive, LockWait::NoWait)
            .unwrap_err()
            .kind(),
        std::io::ErrorKind::WouldBlock
    );
    drop(state);
    lock(&key, LockMode::Exclusive, LockWait::NoWait).unwrap();
}

#[test]
fn save_as_publishes_a_new_name_without_repointing_playback() {
    let (dir, state) = saved_state("save-as-name");
    save_document(None, &state, None).unwrap();
    let target = dir.path().join("Étude.ocp");
    let revision = state.lock_inner().revision;
    let source = SaveSource {
        save_epoch: state.lock_inner().save_epoch,
        revision,
        path: Some(dir.path().join("song.ocp")),
    };
    let saved = save_document(Some(target.display().to_string()), &state, Some(source)).unwrap();
    assert!(!saved.repointed);
    assert_eq!(state.lock_inner().file_path.as_ref(), Some(&target));
    assert_eq!(
        std::fs::read_to_string(&target).unwrap(),
        state.lock_inner().dsl_source
    );
    assert_eq!(
        serde_json::to_value(&saved).unwrap(),
        serde_json::json!({
            "path": target, "published": true, "save_epoch": 2, "revision": revision, "snapshot": null
        })
    );
}

#[test]
fn save_as_rejects_a_worker_admitted_after_a_newer_rename_at_the_same_revision() {
    for untitled in [false, true] {
        let (dir, state) = saved_state("save-as-admission");
        let source = {
            let mut inner = state.lock_inner();
            if untitled {
                inner.file_path = None;
            }
            SaveSource {
                save_epoch: inner.save_epoch,
                revision: inner.revision,
                path: inner.file_path.clone(),
            }
        };
        let older = dir.path().join("older.ocp");
        let newer = dir.path().join("newer.ocp");
        let saved = save_document(
            Some(newer.display().to_string()),
            &state,
            Some(source.clone()),
        )
        .unwrap();
        assert!(saved.published);
        assert_eq!(saved.revision, source.revision);
        let delayed = save_document(Some(older.display().to_string()), &state, Some(source));
        assert!(matches!(
            delayed,
            Err(crate::commands::ProjectError::SaveChanged { .. })
        ));
        assert!(!older.exists());
        let inner = state.lock_inner();
        assert_eq!(inner.file_path.as_ref(), Some(&newer));
        assert!(!inner.dirty);
    }
}

#[test]
fn a_newer_publication_invalidates_queued_saves_even_at_the_same_path() {
    for round_trip in [false, true] {
        let (dir, state) = saved_state("save-publication-order");
        let source = SaveSource {
            revision: state.lock_inner().revision,
            path: Some(dir.path().join("song.ocp")),
            save_epoch: 0,
        };
        if round_trip {
            save_document(
                Some(dir.path().join("middle.ocp").display().to_string()),
                &state,
                None,
            )
            .unwrap();
        }
        let latest = save_document(
            round_trip.then(|| dir.path().join("song.ocp").display().to_string()),
            &state,
            None,
        )
        .unwrap();
        assert_eq!(latest.revision, source.revision);
        assert_eq!(latest.save_epoch, if round_trip { 2 } else { 1 });
        let delayed = dir.path().join("delayed.ocp");
        assert!(matches!(
            save_document(
                Some(delayed.display().to_string()),
                &state,
                Some(source.clone())
            ),
            Err(crate::commands::ProjectError::SaveChanged { .. })
        ));
        assert!(!delayed.exists());
        let inner = state.lock_inner();
        assert_eq!(inner.file_path, source.path);
        assert_eq!(inner.save_epoch, latest.save_epoch);
        assert!(!inner.dirty);
    }
}

#[test]
fn a_newer_publication_keeps_a_captured_save_as_a_separate_copy() {
    let (dir, state) = saved_state("save-publication-captured");
    let target = dir.path().join("copied.ocp");
    let captured = snapshot_for_save(Some(target.display().to_string()), &state).unwrap();
    let latest = save_document(None, &state, None).unwrap();
    assert_eq!(latest.revision, captured.revision);
    let copy = save_captured(captured, &state).unwrap();
    assert!(!copy.published);
    assert!(target.is_file());
    let inner = state.lock_inner();
    assert_eq!(inner.file_path.as_ref(), Some(&dir.path().join("song.ocp")));
    assert_eq!(inner.save_epoch, latest.save_epoch);
    assert!(!inner.dirty);
}

#[test]
fn a_failed_save_does_not_supersede_a_valid_request() {
    let (dir, state) = saved_state("save-failed-request");
    let source = SaveSource {
        revision: state.lock_inner().revision,
        path: Some(dir.path().join("song.ocp")),
        save_epoch: 0,
    };
    let invalid = dir.path().join("missing").join("other.ocp");
    assert!(
        save_document(
            Some(invalid.display().to_string()),
            &state,
            Some(source.clone())
        )
        .is_err()
    );
    let saved = save_document(None, &state, Some(source)).unwrap();
    assert!(saved.published);
    assert_eq!(saved.save_epoch, 1);
}

#[test]
fn stale_in_place_score_cannot_replace_a_newer_save() {
    let (dir, state) = saved_state("save-staged-score");
    let path = dir.path().join("song.ocp");
    let old = snapshot_for_save(None, &state).unwrap();
    let expected = {
        let mut inner = state.lock_inner();
        inner.project.properties.tempo = 141.0;
        inner.dsl_source = oc_dsl::serialize(&inner.project).into();
        inner.bump_revision();
        inner.dirty = true;
        inner.dsl_source.clone()
    };
    let latest = save_document(None, &state, None).unwrap();
    let delayed = save_captured(old, &state);
    assert_eq!(std::fs::read_to_string(&path).unwrap(), expected);
    assert!(matches!(
        delayed,
        Err(crate::commands::ProjectError::SaveChanged { .. })
    ));
    assert!(!std::fs::read_dir(dir.path()).unwrap().any(|entry| {
        entry
            .unwrap()
            .file_name()
            .to_string_lossy()
            .starts_with(".ocp-save-")
    }));
    {
        let inner = state.lock_inner();
        assert_eq!(inner.file_path.as_ref(), Some(&path));
        assert_eq!(inner.save_epoch, latest.save_epoch);
        assert_eq!(inner.revision, latest.revision);
        assert!(!inner.dirty);
    }
    let next = save_document(None, &state, None).unwrap();
    assert!(next.published);
    assert_eq!(std::fs::read_to_string(path).unwrap(), expected);
}

#[test]
fn overlapping_copy_only_writes_keep_the_newest_revision_per_destination() {
    check_overlapping_copies("copy.ocp", "copy.ocp");
}

#[test]
fn missing_case_variants_follow_the_destination_filesystem() {
    check_overlapping_copies("copy.ocp", "Copy.ocp");
    check_overlapping_copies("Copy.ocp", "copy.ocp");
}

fn check_overlapping_copies(older_name: &str, newer_name: &str) {
    for newest_first in [true, false] {
        let (dir, state) = saved_state("overlapping-copies");
        let target = dir.path().join(older_name);
        let newer_target = dir.path().join(newer_name);
        let separate = dir.path().join("other.ocp");
        let capture =
            |path: &Path| snapshot_for_save(Some(path.display().to_string()), &state).unwrap();
        let edit = |tempo| {
            let mut inner = state.lock_inner();
            inner.project.properties.tempo = tempo;
            inner.dsl_source = oc_dsl::serialize(&inner.project).into();
            inner.bump_revision();
            inner.dirty = true;
        };
        let old = capture(&target);
        let independent = capture(&separate);
        let original = independent.dsl_source.clone();
        edit(141.0);
        let newer = capture(&newer_target);
        let expected = newer.dsl_source.clone();
        edit(155.0);
        assert!(!target.exists() && !newer_target.exists());
        let (first, last) = if newest_first {
            (newer, old)
        } else {
            (old, newer)
        };
        assert!(!save_captured(first, &state).unwrap().published);
        // The first write is the only file created since capture. The volume
        // decides whether both spellings now resolve to that file.
        let same_file = last.save_path.exists();
        let result = save_captured(last, &state);
        assert_eq!(std::fs::read_to_string(&newer_target).unwrap(), expected);
        if !same_file {
            assert_eq!(std::fs::read_to_string(&target).unwrap(), original);
        }
        if newest_first && same_file {
            assert!(matches!(
                result,
                Err(crate::commands::ProjectError::SaveChanged { .. })
            ));
        } else {
            assert!(!result.unwrap().published);
        }
        assert!(!save_captured(independent, &state).unwrap().published);
        assert_eq!(std::fs::read_to_string(separate).unwrap(), original);
        let inner = state.lock_inner();
        assert_eq!(inner.save_epoch, 0);
        assert_eq!(inner.file_path.as_ref(), Some(&dir.path().join("song.ocp")));
        assert_eq!(inner.project.properties.tempo, 155.0);
        assert!(inner.dirty);
    }
}

#[test]
fn a_failed_replacement_does_not_disqualify_an_earlier_copy() {
    let (dir, state) = saved_state("failed-copy");
    let target = dir.path().join("copy.ocp");
    let old = snapshot_for_save(Some(target.display().to_string()), &state).unwrap();
    let expected = old.dsl_source.clone();
    state.lock_inner().bump_revision();
    let newer = snapshot_for_save(Some(target.display().to_string()), &state).unwrap();
    state.lock_inner().bump_revision();
    std::fs::create_dir(&target).unwrap();
    assert!(save_captured(newer, &state).is_err());
    std::fs::remove_dir(&target).unwrap();
    assert!(!save_captured(old, &state).unwrap().published);
    assert_eq!(std::fs::read_to_string(target).unwrap(), expected);
    assert_eq!(state.lock_inner().save_epoch, 0);
}

fn check_stale_alias(source_alias: bool, spelling: &str) {
    let (dir, state) = saved_state("aliased-save");
    std::fs::create_dir(dir.path().join("tmp")).unwrap();
    let target = dir.path().join(if source_alias {
        "song.ocp"
    } else {
        "other.ocp"
    });
    let disk = "@project \"Disk\"\n  tempo: 134\n";
    std::fs::write(&target, disk).unwrap();
    let alias = dir.path().join(spelling);
    if spelling == "Other.ocp" && !alias.exists() {
        // A case-sensitive filesystem treats a different case as a new file.
        return;
    }
    assert_eq!(std::fs::read_to_string(&alias).unwrap(), disk);
    let old = snapshot_for_save(Some(alias.display().to_string()), &state).unwrap();
    let active = if source_alias {
        dir.path().join("third.ocp")
    } else {
        target.clone()
    };
    std::fs::write(&active, disk).unwrap();
    crate::commands::open_project(&mut state.lock_inner(), disk, Some(active.clone())).unwrap();
    let result = save_captured(old, &state);
    assert_eq!(std::fs::read_to_string(&target).unwrap(), disk);
    assert!(matches!(
        result,
        Err(crate::commands::ProjectError::SaveChanged { .. })
    ));
    assert_eq!(state.lock_inner().file_path.as_ref(), Some(&active));
}

#[test]
fn stale_alias_of_the_newly_opened_target_preserves_its_bytes() {
    check_stale_alias(false, "tmp/../other.ocp");
}

#[test]
fn stale_alias_of_the_original_file_is_not_a_separate_copy() {
    check_stale_alias(true, "tmp/../song.ocp");
}

#[test]
fn stale_alias_with_different_case_preserves_the_open_file() {
    check_stale_alias(false, "Other.ocp");
}

#[test]
fn stale_copy_after_same_directory_move_cannot_replace_the_moved_file() {
    let (dir, state) = saved_state("save-after-move");
    let disk = "@project \"Before edit\"\n  tempo: 110\n";
    std::fs::write(dir.path().join("song.ocp"), disk).unwrap();
    state.lock_inner().dirty = true;
    let target = dir.path().join("moved.ocp");
    let old = snapshot_for_save(Some(target.display().to_string()), &state).unwrap();
    let (moved, _) = crate::commands::move_project_inner(&state, target.clone()).unwrap();
    let reply = serde_json::to_value(moved).unwrap();
    assert_eq!(reply["revision"], old.revision);
    assert_eq!(reply["save_epoch"], 1);
    assert_eq!(reply["edit_patch"]["base"]["save_epoch"], 0);
    assert_eq!(reply["dsl_source"], "");
    assert_eq!(reply["project"]["tracks"], serde_json::json!([]));
    let next = dir.path().join("next.ocp");
    std::fs::write(&next, SONG).unwrap();
    crate::commands::open_project(&mut state.lock_inner(), SONG, Some(next.clone())).unwrap();
    let result = save_captured(old, &state);
    assert_eq!(std::fs::read_to_string(target).unwrap(), disk);
    assert!(matches!(
        result,
        Err(crate::commands::ProjectError::SaveChanged { .. })
    ));
    assert_eq!(state.lock_inner().file_path.as_ref(), Some(&next));
}

#[test]
fn stale_copy_cannot_replace_a_newer_save_after_opening_another_project() {
    let (dir, state) = saved_state("save-then-open");
    let target = dir.path().join("newer.ocp");
    let old = snapshot_for_save(Some(target.display().to_string()), &state).unwrap();
    let expected = {
        let mut inner = state.lock_inner();
        inner.project.properties.tempo = 141.0;
        inner.dsl_source = oc_dsl::serialize(&inner.project).into();
        inner.bump_revision();
        inner.dirty = true;
        inner.dsl_source.clone()
    };
    let latest = save_document(Some(target.display().to_string()), &state, None).unwrap();
    assert!(latest.published);
    let next = dir.path().join("other.ocp");
    std::fs::write(&next, SONG).unwrap();
    crate::commands::open_project(&mut state.lock_inner(), SONG, Some(next.clone())).unwrap();
    let delayed = save_captured(old, &state);
    assert_eq!(std::fs::read_to_string(target).unwrap(), expected);
    assert!(matches!(
        delayed,
        Err(crate::commands::ProjectError::SaveChanged { .. })
    ));
    let inner = state.lock_inner();
    assert_eq!(inner.file_path.as_ref(), Some(&next));
    assert_eq!(inner.save_epoch, latest.save_epoch);
    assert!(!inner.dirty);
}

#[test]
fn save_as_losing_the_path_race_only_writes_a_copy() {
    let (dir, state) = saved_state("save-as-race");
    let first = dir.path().join("first.ocp");
    let second = dir.path().join("second.ocp");
    let request = snapshot_for_save(Some(first.display().to_string()), &state).unwrap();
    let revision = request.revision;
    save_document(Some(second.display().to_string()), &state, None).unwrap();
    let copy = save_captured(request, &state).unwrap();
    assert!(first.is_file());
    assert_eq!(state.lock_inner().file_path.as_ref(), Some(&second));
    assert_eq!(
        serde_json::to_value(&copy).unwrap(),
        serde_json::json!({
            "path": first, "published": false, "save_epoch": 0, "revision": revision, "snapshot": null
        })
    );
}

/// Save As into another directory moves the resources playback reads.
#[test]
fn save_as_points_playback_at_the_copied_resources() {
    let (dir, state) = saved_state("save-as-root");
    save_document(None, &state, None).unwrap();
    let moved = dir.path().join("copy");
    std::fs::create_dir_all(&moved).unwrap();
    let target = moved.join("song.ocp");

    let saved = save_document(Some(target.display().to_string()), &state, None).unwrap();

    assert!(
        saved.repointed,
        "a Save As into another directory re-points playback"
    );
    assert_eq!(Path::new(&saved.path), target);
    assert!(target.is_file(), "the project was written");
    let inner = state.lock_inner();
    assert_eq!(inner.audio.resource_root.as_deref(), Some(moved.as_path()));
    assert_eq!(inner.file_path.as_deref(), Some(target.as_path()));
    assert!(!inner.dirty);
}

#[test]
fn play_before_save_as_warm_up_loads_the_copied_media_once() {
    check_save_as_before_warm_up(None);
}

#[test]
fn mixer_and_effect_edits_during_save_as_warm_up_load_the_copied_media_once() {
    check_save_as_before_warm_up(Some(|inner| {
        inner.project.tracks[0].mix.volume_db = -3.0;
        inner.audio.apply_mixer_change(&inner.project);
    }));
    check_save_as_before_warm_up(Some(|inner| {
        inner.project.tracks[0].effects.push(oc_dsl::ast::Effect {
            label: None,
            effect_type: oc_dsl::ast::EffectType::Gain,
            params: vec![("factor".into(), oc_dsl::ast::ParamValue::Number(0.5))],
            bypass: false,
            sidechain_source: None,
        });
        inner.audio.apply_chain_change(&inner.project);
    }));
}

type GraphEdit = fn(&mut crate::state::AppStateInner);

fn check_save_as_before_warm_up(edit: Option<GraphEdit>) {
    let dir = TempDir::new("save-as-play");
    let original = dir.path().join("original");
    let copy = dir.path().join("copy");
    std::fs::create_dir_all(original.join("media/samples")).unwrap();
    std::fs::create_dir_all(&copy).unwrap();
    let media = Path::new("media/samples/hit.wav");
    let mut writer = hound::WavWriter::create(
        original.join(media),
        hound::WavSpec {
            channels: 1,
            sample_rate: 8000,
            bits_per_sample: 16,
            sample_format: hound::SampleFormat::Int,
        },
    )
    .unwrap();
    for frame in 0..16000 {
        let sample = (12000.0 * (std::f64::consts::TAU * 0.055 * f64::from(frame)).sin()) as i16;
        writer.write_sample(sample).unwrap();
    }
    writer.finalize().unwrap();
    let state = state_with_project(
        r#"@project "Save As"
  tempo: 120
@audio_clip hit [1:1 - 2:1] | track: tape
  file: "media/samples/hit.wav"
@track tape | instrument: audio/clip
"#,
        &original,
    );
    {
        let mut inner = state.lock_inner();
        inner.audio.enable_simulated_output();
        inner.audio.sample_rate = 8000;
    }
    let saved = save_document(None, &state, None).unwrap();
    assert!(warm_preload_if_current(&state, saved.revision));
    let playback = {
        let inner = state.lock_inner();
        let worker = inner.audio.render_thread.as_ref().unwrap();
        assert!(worker.wait_ready(Duration::from_secs(3)));
        worker.playback.clone()
    };
    assert_eq!(playback.project_loads.load(Ordering::Acquire), 1);

    let target = copy.join("song.ocp");
    let saved = save_document(Some(target.display().to_string()), &state, None).unwrap();
    assert!(saved.repointed);
    assert!(copy.join(media).is_file());
    std::fs::rename(&original, dir.path().join("removed-source")).unwrap();

    if let Some(edit) = edit {
        edit(&mut state.lock_inner());
    }
    let pressed = crate::commands::transport::play_inner(&state).unwrap();
    assert_eq!(
        pressed.did_render,
        edit.is_none(),
        "either the intervening edit or Play must queue the copied graph"
    );
    assert!(!warm_preload_if_current(&state, saved.revision));
    let deadline = Instant::now() + Duration::from_secs(3);
    loop {
        {
            let inner = state.lock_inner();
            let worker = inner.audio.render_thread.as_ref().unwrap();
            assert_eq!(worker.load_error(), None);
            if inner.audio.simulated_output_heard_blocks() > 0 {
                break;
            }
        }
        assert!(Instant::now() < deadline, "the copied clip never played");
        std::thread::sleep(Duration::from_millis(1));
    }
    assert_eq!(playback.project_loads.load(Ordering::Acquire), 2);
}

#[test]
fn needs_repoint_follows_the_directory_only() {
    let here = Path::new("/tmp/project");
    let elsewhere = Path::new("/tmp/project-copy");
    assert!(!needs_repoint(Some(here), Some(here)));
    assert!(!needs_repoint(None, None));
    assert!(needs_repoint(Some(here), Some(elsewhere)));
    assert!(needs_repoint(None, Some(here)));
    assert!(needs_repoint(Some(here), None));
}

/// The dangerous half: a write that races an edit must never mark it clean.
///
/// The edit is landed between the capture and the publication, exactly where a
/// slow Save As leaves the window open. No sleeping and no second thread: the
/// split helpers are called in the order the command calls them.
#[test]
fn an_edit_during_the_write_keeps_the_newer_document_dirty() {
    let (dir, state) = saved_state("save-race");
    let target = dir.path().join("raced.ocp");
    // An untitled document, so a publication would have to adopt the path too.
    {
        let mut inner = state.lock_inner();
        inner.file_path = None;
        inner.dirty = true;
    }

    // The save captures revision R and starts writing.
    let request = snapshot_for_save(Some(target.display().to_string()), &state).unwrap();

    // The user edits while the file is being written: revision R + 1.
    {
        let mut inner = state.lock_inner();
        inner.project.properties.tempo = 141.0;
        inner.dsl_source = oc_dsl::serialize(&inner.project).into();
        inner.dirty = true;
        inner.bump_revision();
    }

    // The write finishes with the content it captured; publishing it is refused
    // because the document it describes is no longer the live one.
    let revision = request.revision;
    let copy = save_captured(request, &state).unwrap();
    assert_eq!(
        serde_json::to_value(&copy).unwrap(),
        serde_json::json!({
            "path": target, "published": false, "save_epoch": 0, "revision": revision, "snapshot": null
        })
    );

    let inner = state.lock_inner();
    assert!(inner.dirty, "the newer document is still unsaved");
    assert_eq!(inner.project.properties.tempo, 141.0, "the edit survives");
    assert_eq!(
        inner.file_path, None,
        "the newer document keeps its own identity"
    );
    assert_eq!(inner.revision, revision + 1);

    // The file on disk is the captured revision — the one the save reports —
    // and the edit is only in memory.
    let written = std::fs::read_to_string(&target).unwrap();
    assert!(!written.contains("141"), "{written}");
    assert!(target.is_file());
}

/// The write must not need the document lock.
///
/// The copy half of a Save As reads and writes up to 256 MiB; a close or quit
/// that holds the lock must not be able to keep that write waiting, and the
/// write must not be able to keep the lock from them. The request owns
/// everything it needs, so a live guard on the main thread changes nothing.
#[test]
fn the_write_runs_without_the_document_lock() {
    let (dir, state) = saved_state("save-no-lock");
    let target = dir.path().join("lock-free.ocp");
    let mut request = snapshot_for_save(Some(target.display().to_string()), &state).unwrap();

    let guard = state.lock_inner();
    let (tx, rx) = std::sync::mpsc::channel();
    let writer = std::thread::spawn(move || {
        let result = write_save(&mut request);
        let _ = tx.send(result);
    });
    let result = rx
        .recv_timeout(std::time::Duration::from_secs(5))
        .expect("the write must not wait for the document lock");
    drop(guard);
    result.unwrap();
    writer.join().unwrap();
    assert!(target.is_file(), "the project was written");
}

/// A batch that opens while the save is writing pins the revision, so only the
/// transaction guard stops the publication from marking the batch clean.
#[test]
fn an_agent_batch_opened_during_the_write_keeps_the_document_dirty() {
    let (dir, state) = saved_state("save-batch-race");
    let target = dir.path().join("raced-batch.ocp");
    let mut request = snapshot_for_save(Some(target.display().to_string()), &state).unwrap();

    {
        let mut inner = state.lock_inner();
        inner
            .begin_transaction("turn".into(), "panel:t".into())
            .unwrap();
        inner.project.properties.tempo = 142.0;
        inner.dsl_source = oc_dsl::serialize(&inner.project).into();
        inner.dirty = true;
        // The batch owns the bump: the revision stays at the captured one.
        inner.bump_revision();
        assert_eq!(inner.revision, request.revision);
    }

    write_save(&mut request).unwrap();
    assert!(
        publish_save(&state, &mut request).is_none(),
        "a save that raced a batch must not publish"
    );

    let inner = state.lock_inner();
    assert!(inner.dirty, "the batch's document is still unsaved");
    assert_eq!(inner.project.properties.tempo, 142.0, "the edit survives");
    assert!(target.is_file());
}

/// An open agent batch owns the document's uncommitted edits.
#[test]
fn a_save_during_an_agent_batch_is_refused() {
    let (dir, state) = saved_state("save-batch");
    let path = dir.path().join("song.ocp");
    state
        .lock_inner()
        .begin_transaction("turn".into(), "panel:t".into())
        .unwrap();

    let refused = save_file_inner(Some(path.display().to_string()), &state).unwrap_err();
    assert!(refused.contains("transaction"), "{refused}");
    assert!(!path.exists(), "a refused save writes nothing");

    state.lock_inner().rollback_transaction().unwrap();
    assert!(
        save_file_inner(None, &state).is_ok(),
        "the batch no longer blocks"
    );
}

#[test]
fn bus_route_edit_saves_and_reopens_with_derived_routes() {
    const BUS_SONG: &str = "@project \"Routes\"\n  tempo: 120\n@bus hall\n  routes: [master]\n@bus glue\n  routes: [master]\n";
    let dir = TempDir::new("save-bus-routes");
    std::fs::create_dir_all(dir.path()).unwrap();
    let state = state_with_project(BUS_SONG, dir.path());
    {
        let mut inner = state.lock_inner();
        let old_project = inner.project.clone();
        crate::commands::mixer::set_bus_routes_in_project(
            &mut inner.project,
            "glue",
            vec!["master".to_string(), "hall".to_string()],
        )
        .unwrap();
        crate::commands::shared::resync_with_undo(
            &mut inner,
            old_project,
            crate::state::UndoEdit::new("bus routing", crate::state::UndoScope::MixerRouting),
        )
        .unwrap();
    }
    let saved = save_document(None, &state, None).unwrap();
    let text = std::fs::read_to_string(&saved.path).unwrap();
    assert!(text.contains("routes: [master, hall]"), "{text}");
    let reopened = oc_dsl::parse(&text).unwrap();
    let glue = reopened
        .buses
        .iter()
        .find(|bus| bus.name == "glue")
        .unwrap();
    assert_eq!(glue.route_entries.len(), 2);
    assert_eq!(
        glue.route_entries[0].destination,
        oc_dsl::address::RouteDestination::Master
    );
    assert_eq!(
        glue.route_entries[1].destination,
        oc_dsl::address::RouteDestination::Bus("hall".into())
    );
    assert_eq!(glue.routes(), vec!["master", "hall"]);
    assert_eq!(reopened, state.lock_inner().project);
}
