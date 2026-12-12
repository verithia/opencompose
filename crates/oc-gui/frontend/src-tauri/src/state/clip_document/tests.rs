use super::*;
use crate::{
    commands,
    state::{AppState, UndoScope},
};
use std::fs;

const SONG: &str = "// étude\n@project \"Duet\"\n@preset keys | source: builtin, plugin: \"builtin.open_synth\"\n@clip line\n  - voice | preset: keys\n    C4 q\n@track row\n  clip: line [0 - 1], name: first\n  clip: line [1 - 2], name: second\n";

fn opened() -> (tempfile::TempDir, AppState) {
    let dir = tempfile::tempdir().unwrap();
    let state = AppState::new();
    {
        let mut inner = state.lock_inner();
        inner.audio.set_automatic_preload(false);
        commands::install_clip_project(
            &mut inner,
            dir.path().join("Clip.ocp"),
            Candidate::parse(SONG.into()).unwrap(),
            true,
        )
        .unwrap();
    }
    (dir, state)
}

fn edit() -> UndoEdit {
    UndoEdit::new("Edit", UndoScope::Project)
}

#[test]
fn clip_workspace_keeps_source_and_journal_across_save_reopen_and_rewind() {
    let (dir, state) = opened();
    let path = dir.path().join("Clip.ocp");
    let source = SONG.replace("C4 q", "D4 q");
    {
        let mut inner = state.lock_inner();
        let rev = inner.revision;
        inner
            .commit_clip(Candidate::parse(source.clone()).unwrap(), edit(), rev, None)
            .unwrap();
        assert!(inner.require_playback().is_ok());
        assert_eq!(inner.undo.applied_level(), 1);
        inner.undo_step().unwrap();
        assert_eq!(inner.dsl_source, SONG);
        inner.redo_step().unwrap();
        assert_eq!(inner.dsl_source, source);
    }
    let mut save = commands::snapshot_for_save(None, &state).unwrap();
    commands::write_save_with_library(&mut save, dir.path()).unwrap();
    commands::publish_save(&state, &mut save).unwrap();
    drop(state);
    let state = AppState::new();
    let mut inner = state.lock_inner();
    inner.audio.set_automatic_preload(false);
    let next = Candidate::parse(fs::read_to_string(&path).unwrap()).unwrap();
    commands::install_clip_project(&mut inner, path, next, false).unwrap();
    assert_eq!(inner.dsl_source, source);
    assert_eq!(inner.undo.applied_level(), 1);
    inner.restore_level(0).unwrap();
    assert_eq!(inner.dsl_source, SONG);
    inner.redo_step().unwrap();
    assert_eq!(inner.dsl_source, source);
}

#[test]
fn clip_workspace_refuses_stale_or_unrecordable_edits_and_score_writers() {
    let (_dir, state) = opened();
    let mut inner = state.lock_inner();
    let revision = inner.revision;
    let candidate = || Candidate::parse(SONG.replace("C4", "D4")).unwrap();
    assert!(
        inner
            .commit_clip(candidate(), edit(), revision + 1, None)
            .is_err()
    );
    assert!(Candidate::parse("@track t | instrument: piano/acoustic_grand".into()).is_err());
    inner.set_history_encoding_failure_for_test(true);
    assert!(
        inner
            .commit_clip(candidate(), edit(), revision, None)
            .is_err()
    );
    let score = inner.project.clone();
    inner.project.tracks.clear();
    assert!(commands::resync_with_undo(&mut inner, score.clone(), edit()).is_err());
    assert_eq!(inner.project, score);
    assert_eq!(inner.revision, revision);
    assert_eq!(inner.dsl_source, SONG);
    assert_eq!(inner.undo.applied_level(), 0);
    assert!(!inner.dirty);
    assert!(!clip_command("move_clip"));
    assert!(!clip_command("apply_plugin_state"));
    assert!(!clip_command("start_recording"));
}

#[test]
fn clip_workspace_retains_unplayable_edits_and_rejects_stale_preparation() {
    let (_dir, state) = opened();
    let revision = state.lock_inner().revision;
    let source = SONG.replace("name: second", "name: second, fade_in: 0.1s");
    let next = Candidate::parse(source.clone()).unwrap();
    assert_eq!(
        next.document.playback_gap.as_ref().unwrap().code,
        "not_yet_playable"
    );
    state
        .lock_inner()
        .commit_clip(next, edit(), revision, None)
        .unwrap();
    assert!(!commands::warm_preload_if_current(&state, revision));
    assert!(!commands::warm_preload_if_current(&state, revision + 1));
    assert!(commands::capture_offline_snapshot(&state, None, &Default::default()).is_err());
    let mut inner = state.lock_inner();
    assert_eq!(inner.dsl_source, source);
    inner.undo_step().unwrap();
    assert!(inner.require_playback().is_ok());
}

#[test]
fn clip_workspace_batch_stages_one_entry_checks_owner_and_preserves_redo_on_rollback() {
    let (_dir, state) = opened();
    let mut inner = state.lock_inner();
    let rev = inner
        .begin_transaction("turn".into(), "agent".into())
        .unwrap();
    let candidate = |note: &str| Candidate::parse(SONG.replace("C4", note)).unwrap();
    assert!(
        inner
            .commit_clip(candidate("D4"), edit(), rev, None)
            .is_err()
    );
    for note in ["D4", "F4"] {
        inner
            .commit_clip(candidate(note), edit(), rev, Some("agent"))
            .unwrap();
    }
    assert_eq!(inner.undo.applied_level(), 0);
    inner.commit_transaction().unwrap();
    assert_eq!(inner.undo.applied_level(), 1);
    assert_eq!(inner.revision, rev + 1);
    inner.undo_step().unwrap();
    let rev = inner
        .begin_transaction("turn".into(), "agent".into())
        .unwrap();
    inner
        .commit_clip(candidate("G4"), edit(), rev, Some("agent"))
        .unwrap();
    inner.rollback_transaction().unwrap();
    assert_eq!(inner.dsl_source, SONG);
    inner.redo_step().unwrap();
    assert_eq!(inner.dsl_source, SONG.replace("C4", "F4"));
}

#[test]
fn clip_workspace_save_as_walks_unplaced_definitions_and_rolls_back_assets() {
    let (dir, state) = opened();
    let source = "@clip unused | sample: \"take.wav\", reverse: true\n";
    let next = Candidate::parse(source.into()).unwrap();
    {
        let mut inner = state.lock_inner();
        let revision = inner.revision;
        inner.commit_clip(next, edit(), revision, None).unwrap();
    }
    fs::write(dir.path().join("take.wav"), b"original").unwrap();
    let target = dir.path().join("other");
    fs::create_dir_all(&target).unwrap();
    let file = target.join("song.ocp");
    let mut save = commands::snapshot_for_save(Some(file.display().to_string()), &state).unwrap();
    fs::create_dir(&file).unwrap();
    assert!(commands::write_save_with_library(&mut save, dir.path()).is_err());
    assert!(!target.join("take.wav").exists());
    assert_eq!(
        fs::read_to_string(dir.path().join("Clip.ocp")).unwrap(),
        SONG
    );
    fs::remove_dir(&file).unwrap();
    commands::write_save_with_library(&mut save, dir.path()).unwrap();
    assert_eq!(fs::read_to_string(file).unwrap(), source);
    assert_eq!(fs::read(target.join("take.wav")).unwrap(), b"original");
}

#[test]
fn clip_workspace_a_failed_tool_cannot_publish_an_unsaved_user_edit() {
    let (dir, state) = opened();
    {
        let mut inner = state.lock_inner();
        let rev = inner.revision;
        inner
            .commit_clip(
                Candidate::parse(SONG.replace("C4", "A4")).unwrap(),
                edit(),
                rev,
                None,
            )
            .unwrap();
    }
    crate::project_persist::after_tool(
        &state,
        "project_edit",
        &mut serde_json::json!({"ok":false}),
    );
    assert_eq!(
        fs::read_to_string(dir.path().join("Clip.ocp")).unwrap(),
        SONG
    );
}
