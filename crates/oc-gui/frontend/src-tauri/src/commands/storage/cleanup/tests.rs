use super::*;
use crate::commands::install_clip_project;
use crate::state::{UndoEdit, UndoScope, clip_document::Candidate};
const SOURCE: &str = "@ocp \"0.1.0\"\n@project \"Song\"\n  tempo: 120\n";
const PRINT: &str = "@clip spare | sample: \"media/handoff-81-2/print.wav\"\n";
fn fixture() -> (tempfile::TempDir, AppState, PathBuf) {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().canonicalize().unwrap();
    let state = AppState::new();
    let mut inner = state.lock_inner();
    inner.audio.set_automatic_preload(false);
    install_clip_project(
        &mut inner,
        root.join("Song.ocp"),
        Candidate::parse(SOURCE.to_string()).unwrap(),
        true,
    )
    .unwrap();
    drop(inner);
    (tmp, state, root)
}
fn edit(state: &AppState, source: String) {
    let mut i = state.lock_inner();
    let rev = i.revision;
    i.commit_clip(
        Candidate::parse(source).unwrap(),
        UndoEdit::new("Edit", UndoScope::Project),
        rev,
        None,
    )
    .unwrap();
}
fn print(state: &AppState, root: &Path) -> PathBuf {
    let p = root.join("media/handoff-81-2/print.wav");
    fs::create_dir_all(p.parent().unwrap()).unwrap();
    let bytes = [1u8; 128];
    fs::write(&p, bytes).unwrap();
    let stamp = FileStamp::read(&fs::File::open(&p).unwrap()).unwrap();
    edit(state, format!("{SOURCE}{PRINT}"));
    let mut inner = state.lock_inner();
    inner.attach_clip_print(AudioPrint {
        original: Some(stamp.identity),
        writer: 81,
        serial: 2,
        bytes: 128,
        sha256: Sha256::digest(bytes).into(),
        sample_rate: 48000,
        frames: 8,
        bounce: true,
        placements: vec![],
    });
    inner.try_sync_history().unwrap();
    p
}
fn scan(state: &AppState, root: &Path) -> Review {
    Review::scan(
        state,
        CleanupKind::Prints,
        &root.join("recovery"),
        &root.join("sessions"),
    )
    .unwrap()
}
fn abandon(state: &AppState) {
    state.lock_inner().undo_step().unwrap();
    edit(state, SOURCE.replace("120", "121"));
}
#[test]
fn cleanup_requires_a_discarded_branch_and_a_fresh_review() {
    let (_tmp, state, root) = fixture();
    let file = print(&state, &root);
    assert_eq!(scan(&state, &root).preview().unwrap().files, 0);
    state.lock_inner().undo_step().unwrap();
    assert_eq!(scan(&state, &root).preview().unwrap().files, 0);
    edit(&state, SOURCE.replace("120", "122"));
    let proposal = scan(&state, &root).preview().unwrap();
    assert_eq!((proposal.files, proposal.bytes), (1, 128));
    assert!(scan(&state, &root).remove(&state, "wrong").is_err());
    edit(&state, SOURCE.replace("120", "123"));
    assert!(
        scan(&state, &root)
            .remove(&state, &proposal.review)
            .is_err()
    );
    assert!(file.exists());
    let unrelated = file.with_file_name("recording.wav");
    fs::write(&unrelated, b"original").unwrap();
    let fresh = scan(&state, &root).preview().unwrap();
    scan(&state, &root).remove(&state, &fresh.review).unwrap();
    assert!(!file.exists());
    assert_eq!(fs::read(unrelated).unwrap(), b"original");
    assert_eq!(scan(&state, &root).preview().unwrap().files, 0);
}
#[test]
fn retention_in_unplaced_clips_history_versions_backup_and_recovery_vetoes_cleanup() {
    let (_tmp, state, root) = fixture();
    let file = print(&state, &root);
    abandon(&state);
    let doc = format!("{SOURCE}{PRINT}");
    let project = root.join("Song.ocp");
    let stale = scan(&state, &root).preview().unwrap();
    let sibling = root.join("Second.OCP");
    fs::write(&sibling, &doc).unwrap();
    assert!(scan(&state, &root).remove(&state, &stale.review).is_err());
    fs::remove_file(sibling).unwrap();
    let backup = crate::project_persist::backup_path(&project);
    fs::write(&backup, &doc).unwrap();
    assert_eq!(scan(&state, &root).preview().unwrap().files, 0);
    fs::remove_file(backup).unwrap();
    let session = root.join("sessions/ws/session/versions");
    fs::create_dir_all(&session).unwrap();
    let version = session.join(format!("{:x}.ocp", Sha256::digest(&doc)));
    fs::write(&version, &doc).unwrap();
    assert_eq!(scan(&state, &root).preview().unwrap().files, 0);
    fs::remove_file(version).unwrap();
    let recovery = root.join("recovery");
    crate::autosave::write_copy(&recovery, Some(&project), None, "test", &doc, 1234567890123)
        .unwrap();
    assert_eq!(scan(&state, &root).preview().unwrap().files, 0);
    fs::rename(recovery, root.join("outside")).unwrap();
    assert_eq!(scan(&state, &root).preview().unwrap().files, 1);
    edit(&state, doc);
    assert_eq!(scan(&state, &root).preview().unwrap().files, 0);
    edit(&state, SOURCE.into());
    assert_eq!(scan(&state, &root).preview().unwrap().files, 0);
    assert!(file.exists());
}
#[test]
fn even_an_identical_replacement_has_no_deletion_authority() {
    let (_tmp, state, root) = fixture();
    let file = print(&state, &root);
    abandon(&state);
    let proposal = scan(&state, &root);
    let token = proposal.preview().unwrap().review;
    let held = file.with_extension("held");
    fs::rename(&file, &held).unwrap();
    fs::copy(&held, &file).unwrap();
    assert!(proposal.remove(&state, &token).is_err());
    assert_eq!(scan(&state, &root).preview().unwrap().files, 0);
    assert!(held.exists() && file.exists());
    #[cfg(unix)]
    {
        fs::remove_file(&file).unwrap();
        std::os::unix::fs::symlink(&held, &file).unwrap();
        assert_eq!(scan(&state, &root).preview().unwrap().files, 0);
        assert!(held.exists());
    }
}

#[test]
fn an_absolute_reference_only_in_the_undo_stack_protects_the_print() {
    let (_tmp, state, root) = fixture();
    let file = print(&state, &root);
    abandon(&state);
    let name = serde_json::to_string(&file).unwrap();
    edit(&state, format!("{SOURCE}@clip unplaced | sample: {name}\n"));
    edit(&state, SOURCE.into());
    assert_eq!(scan(&state, &root).preview().unwrap().files, 0);
}

fn downloads(root: &Path) -> PathBuf {
    use oc_sample::store::{INDEX_SCHEMA, SIDECAR_SCHEMA, SampleReceipt};
    let folder = root.join("media/samples");
    fs::create_dir_all(&folder).unwrap();
    let audio = folder.join("one.wav");
    let bytes = b"test sample bytes";
    fs::write(&audio, bytes).unwrap();
    let receipt = SampleReceipt {
        id: "test:one".into(),
        provider: "test".into(),
        name: "Kick".into(),
        kind: oc_sample::model::classify("Kick", &[]),
        duration_seconds: None,
        channels: None,
        sample_rate: None,
        license: oc_sample::license::License::cc0(),
        attribution: "Test".into(),
        source_url: "https://example.invalid/kick".into(),
        quality: oc_sample::model::Quality::Original,
        file: "one.wav".into(),
        path: audio.to_string_lossy().into_owned(),
        bytes: bytes.len() as u64,
        sha256: format!("{:x}", Sha256::digest(bytes)),
        fetched_at: 7,
        licence_accepted: false,
        reused: false,
    };
    let mut sidecar = serde_json::json!(&receipt);
    sidecar["schema"] = SIDECAR_SCHEMA.into();
    fs::write(folder.join("one.json"), sidecar.to_string()).unwrap();
    fs::write(
        folder.join("index.json"),
        serde_json::json!({"schema":INDEX_SCHEMA,"samples":[receipt]}).to_string(),
    )
    .unwrap();
    audio
}

#[test]
fn confirmed_download_cleanup_only_withdraws_verified_pairs() {
    let (_tmp, state, root) = fixture();
    let audio = downloads(&root);
    let folder = audio.parent().unwrap();
    let scan = || {
        Review::scan(
            &state,
            CleanupKind::Samples,
            &root.join("recovery"),
            &root.join("sessions"),
        )
    };
    let proposal = scan().unwrap().preview().unwrap();
    assert_eq!(proposal.files, 3);
    let take = folder.join("raw.wav");
    fs::write(&take, "mine").unwrap();
    let nested = folder.join("sub");
    fs::create_dir(&nested).unwrap();
    fs::write(nested.join("untouched.wav"), "mine").unwrap();
    scan().unwrap().remove(&state, &proposal.review).unwrap();
    assert!(!audio.exists());
    assert!(!folder.join("one.json").exists());
    assert!(!folder.join("index.json").exists());
    assert_eq!(fs::read(take).unwrap(), b"mine");
    assert_eq!(fs::read(nested.join("untouched.wav")).unwrap(), b"mine");
}

#[test]
fn missing_credit_changed_audio_or_a_history_reference_prevents_download_cleanup() {
    let (_tmp, state, root) = fixture();
    let audio = downloads(&root);
    let scan = || {
        Review::scan(
            &state,
            CleanupKind::Samples,
            &root.join("recovery"),
            &root.join("sessions"),
        )
    };
    fs::write(&audio, b"other sample data").unwrap();
    assert!(scan().is_err());
    downloads(&root);
    fs::remove_file(audio.with_extension("json")).unwrap();
    assert!(scan().is_err());
    downloads(&root);
    let token = scan().unwrap().preview().unwrap().review;
    edit(
        &state,
        format!("{SOURCE}@clip saved | sample: \"media/samples/one.wav\"\n"),
    );
    edit(&state, SOURCE.into());
    let blocked = scan().unwrap();
    assert_eq!(blocked.preview().unwrap().files, 0);
    assert!(blocked.remove(&state, &token).is_err());
    assert!(audio.exists());
}
