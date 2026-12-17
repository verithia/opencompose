//! The per-resource locks a second process has to respect.

use std::fs::File;
use std::path::{Path, PathBuf};

use crate::commands::{ProjectError, create_project_in, open_project};
use crate::state::AppState;

/// A separate open file description holding the lock, which is what a second
/// process presents to `flock`.
fn hold_elsewhere(path: &Path) -> File {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).unwrap();
    }
    crate::private_fs::lock(
        path,
        crate::private_fs::LockMode::Exclusive,
        crate::private_fs::LockWait::NoWait,
    )
    .unwrap()
}

fn project_file(dir: &Path, name: &str, source: &str) -> PathBuf {
    let path = dir.join(name);
    std::fs::write(&path, source).unwrap();
    path
}

#[test]
fn opening_a_project_held_elsewhere_keeps_the_current_document() {
    let dir = tempfile::tempdir().unwrap();
    let source = "@project \"Current\"\n  tempo: 120\n";
    let current = project_file(dir.path(), "current.ocp", source);
    let target = project_file(dir.path(), "target.ocp", "@project \"Target\"\n");
    let state = AppState::new();
    {
        let mut inner = state.lock_inner();
        open_project(&mut inner, source, Some(current.clone())).unwrap();
    }
    let before = state.lock_inner().dsl_source.clone();
    let target_before = std::fs::read(&target).unwrap();
    let _foreign = hold_elsewhere(&crate::project_data::project_lock_path(&target));

    let error = {
        let mut inner = state.lock_inner();
        open_project(&mut inner, "@project \"Other\"\n", Some(target.clone())).unwrap_err()
    };
    assert!(error.contains("Another OpenCompose process"), "{error}");
    let inner = state.lock_inner();
    assert_eq!(inner.file_path.as_deref(), Some(current.as_path()));
    assert_eq!(inner.dsl_source, before);
    assert_eq!(std::fs::read(&target).unwrap(), target_before);
}

#[test]
fn new_over_a_path_held_elsewhere_is_refused_before_it_writes() {
    let dir = tempfile::tempdir().unwrap();
    let target = dir.path().join("fresh.ocp");
    let _foreign = hold_elsewhere(&crate::project_data::project_lock_path(&target));
    let state = AppState::new();
    let error = {
        let mut inner = state.lock_inner();
        create_project_in(&mut inner, Some(target.clone())).unwrap_err()
    };
    assert!(matches!(error, ProjectError::ProjectInUse { .. }));
    assert!(!target.exists());
    assert!(state.lock_inner().file_path.is_none());
}

#[test]
fn a_process_reopens_the_project_it_already_holds() {
    let dir = tempfile::tempdir().unwrap();
    let source = "@project \"Again\"\n  tempo: 100\n";
    let path = project_file(dir.path(), "again.ocp", source);
    let state = AppState::new();
    {
        let mut inner = state.lock_inner();
        open_project(&mut inner, source, Some(path.clone())).unwrap();
        open_project(&mut inner, source, Some(path.clone())).unwrap();
        assert_eq!(inner.file_path.as_deref(), Some(path.as_path()));
    }
}

#[test]
fn a_fresh_state_starts_without_a_project_lock() {
    let state = AppState::new();
    assert!(state.lock_inner().project_lock.is_none());
}

#[test]
fn desktop_score_open_checks_the_lock_before_the_reader_and_keeps_it_after_install() {
    let dir = tempfile::tempdir().unwrap();
    let target = project_file(dir.path(), "score.ocp", "invalid project");
    let _history = crate::edit_history::journal::test_root(dir.path().join("history"));
    let lock_path = crate::project_data::project_lock_path(&target);
    let writer = hold_elsewhere(&lock_path);
    assert!(matches!(
        crate::commands::project::read_score_project(&target),
        Err(ProjectError::ProjectInUse { .. })
    ));
    let saved = "@project \"Finished\"\n  tempo: 100\n";
    std::fs::write(&target, saved).unwrap();
    drop(writer);

    let state = AppState::new();
    let mut inner = state.lock_inner();
    let base = crate::commands::DocumentBase::capture(&inner);
    let (project, text, lease) = crate::commands::project::read_score_project(&target).unwrap();
    assert_eq!(text.source, saved);
    let observed = lease.observed().cloned().unwrap();
    let file_sha = observed.hex_digest();
    let history = crate::edit_history::journal::dir_for(&target);
    let generation = lease.lock_generation();
    crate::commands::install_requested_score_leased(&mut inner, target, project, text, base, lease)
        .unwrap();
    assert_eq!(inner.project_file, Some(observed));
    assert_eq!(
        crate::edit_history::journal::read_marker(&history)
            .unwrap()
            .sha256,
        Some(file_sha)
    );
    assert_eq!(
        inner.project_lock.as_ref().unwrap().generation(),
        generation
    );
    assert!(matches!(
        crate::private_fs::lock(
            &lock_path,
            crate::private_fs::LockMode::Exclusive,
            crate::private_fs::LockWait::NoWait,
        ),
        Err(error) if error.kind() == std::io::ErrorKind::WouldBlock
    ));
}

#[test]
fn desktop_score_open_refuses_replaced_bytes_before_install() {
    let dir = tempfile::tempdir().unwrap();
    let target = project_file(dir.path(), "score.ocp", "@project \"Old\"\n");
    let (project, text, lease) = crate::commands::project::read_score_project(&target).unwrap();
    let replacement = project_file(dir.path(), "edited.ocp", "@project \"New\"\n");
    std::fs::rename(replacement, &target).unwrap();

    let state = AppState::new();
    let mut inner = state.lock_inner();
    let base = crate::commands::DocumentBase::capture(&inner);
    let error = crate::commands::install_requested_score_leased(
        &mut inner, target, project, text, base, lease,
    )
    .unwrap_err();
    assert!(
        error
            .message()
            .contains("changed while it was being opened")
    );
    assert_eq!(crate::commands::DocumentBase::capture(&inner), base);
    assert!(inner.file_path.is_none());
    assert!(inner.project_lock.is_none());
}

#[test]
fn intervening_save_stops_an_open_before_the_document_is_installed() {
    let dir = tempfile::tempdir().unwrap();
    let target = project_file(dir.path(), "score.ocp", "@project \"New\"\n");
    let state = AppState::new();
    let mut inner = state.lock_inner();
    let base = crate::commands::DocumentBase::capture(&inner);
    let (project, text, lease) = crate::commands::project::read_score_project(&target).unwrap();
    inner.save_epoch += 1;
    let saved = crate::commands::DocumentBase::capture(&inner);
    assert!(
        crate::commands::install_requested_score_leased(
            &mut inner, target, project, text, base, lease,
        )
        .is_err()
    );
    assert_eq!(crate::commands::DocumentBase::capture(&inner), saved);
    assert!(inner.file_path.is_none());
    assert!(inner.project_lock.is_none());
}
