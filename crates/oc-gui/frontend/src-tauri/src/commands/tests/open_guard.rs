//! Opening another project must not drop an agent batch's pre-commit edits.
//!
//! The batch's edits live only in memory until it commits, so a replacement
//! refuses while one is open and answers the same sentence for Open and New.
//! The document, its dirty flag, the revision and the batch itself stay as
//! they were, so the agent can commit or roll back against the same document.

use crate::commands::replace_project;
use crate::state::{AppState, TRANSACTION_BLOCKS_REPLACEMENT};

use super::support::{TempDir, make_track, state_with_project};

const SONG: &str = r#"@ocp "0.1.0"

@project "open guard song"
  tempo: 120
  time_signature: 4/4

@pattern riff | instrument: piano/acoustic_grand
  events:
    C4 q mf

@track keys | instrument: piano/acoustic_grand
  effects:
    - gain: factor=0.5
  clip: riff [1:1 - 3:1]
"#;

fn state_in_batch(label: &str) -> (TempDir, AppState) {
    let dir = TempDir::new(label);
    std::fs::create_dir_all(dir.path()).unwrap();
    let state = state_with_project(SONG, dir.path());
    {
        let mut inner = state.lock_inner();
        inner.dirty = true;
        inner
            .begin_transaction("agent batch".into(), "agent".into())
            .unwrap();
    }
    (dir, state)
}

#[test]
fn replacement_is_refused_while_a_batch_is_open() {
    let (_dir, state) = state_in_batch("open-guard-batch");
    let mut inner = state.lock_inner();
    let before_project = oc_dsl::serialize(&inner.project);
    let before_dirty = inner.dirty;
    let before_revision = inner.revision;
    let before_label = inner.transaction.as_ref().unwrap().label.clone();

    let mut replacement = inner.project.clone();
    replacement.name = Some("Another song".into());
    replacement.tracks.push(make_track("pad"));

    let error = replace_project(&mut inner, replacement, None).unwrap_err();

    assert_eq!(error, TRANSACTION_BLOCKS_REPLACEMENT);
    assert_eq!(oc_dsl::serialize(&inner.project), before_project);
    assert_eq!(inner.dirty, before_dirty);
    assert_eq!(inner.revision, before_revision);
    assert_eq!(inner.transaction.as_ref().unwrap().label, before_label);
}

#[test]
fn replacement_is_allowed_once_the_batch_is_closed() {
    let (_dir, state) = state_in_batch("open-guard-commit");
    let mut inner = state.lock_inner();
    inner.commit_transaction().unwrap();

    let mut replacement = inner.project.clone();
    replacement.name = Some("Another song".into());

    let snapshot = replace_project(&mut inner, replacement, None).unwrap();

    assert_eq!(snapshot.project.name.as_deref(), Some("Another song"));
    assert!(inner.transaction.is_none());
}

#[test]
fn open_checks_the_same_edit_base_at_admission_and_installation() {
    use crate::commands::DocumentBase;
    let dir = TempDir::new("open-base");
    std::fs::create_dir_all(dir.path()).unwrap();
    let state = state_with_project(SONG, dir.path());
    let revision = state.lock_inner().revision;
    let base = DocumentBase::admit_open(&state, None, Some(revision)).unwrap();
    let admitted = DocumentBase::admit_open(&state, Some(base), Some(revision)).unwrap();
    assert!(DocumentBase::admit_open(&state, None, Some(revision + 1)).is_err());
    let mut inner = state.lock_inner();
    admitted.check_open(&inner).unwrap();
    inner.content_epoch += 1;
    assert!(admitted.check_open(&inner).is_err());
    inner.content_epoch -= 1;
    inner.document_start += 1;
    assert!(admitted.check_open(&inner).is_err());
    inner.document_start -= 1;
    inner.save_epoch += 1;
    assert!(admitted.check_open(&inner).is_err());
    drop(inner);
    assert!(DocumentBase::admit_open(&state, Some(base), Some(revision)).is_err());
    assert!(DocumentBase::admit_open(&state, None, Some(revision)).is_ok());
    assert!(serde_json::from_str::<DocumentBase>(r#"{"revision":0,"save_epoch":1}"#).is_err());
}

#[test]
fn new_score_and_starter_check_the_workspace_and_full_document_base_before_creation() {
    use crate::commands::project::create_requested_project;
    use crate::commands::{DocumentBase, detached_for};
    let dir = TempDir::new("new-base");
    std::fs::create_dir_all(dir.path()).unwrap();
    let state = state_with_project(SONG, dir.path());
    let old_workspace = DocumentBase::capture(&state.lock_inner());
    detached_for(&state);
    let base = DocumentBase::capture(&state.lock_inner());
    let mut inner = state.lock_inner();
    let original = inner.dsl_source.clone();
    let original_undo = inner.undo.undo_entries().len();
    for (starter, name) in [(false, "score.ocp"), (true, "starter.ocp")] {
        let target = dir.path().join(name);
        assert!(
            create_requested_project(&mut inner, target.clone(), starter, old_workspace).is_err()
        );
        assert!(!target.exists());
        inner.content_epoch += 1;
        assert!(create_requested_project(&mut inner, target.clone(), starter, base).is_err());
        assert!(!target.exists());
        assert_eq!(inner.dsl_source, original);
        assert_eq!(inner.undo.undo_entries().len(), original_undo);
        inner.content_epoch -= 1;
    }
    let target = dir.path().join("fresh.ocp");
    let snapshot = create_requested_project(&mut inner, target.clone(), false, base).unwrap();
    assert_eq!(snapshot.project.name.as_deref(), Some("fresh"));
    assert!(target.is_file());
}
