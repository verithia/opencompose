use super::*;
use oc_sample::{
    license::License,
    model::{Quality, SampleItem, SampleKind},
    provider::{FetchError, FetchResponse, SampleFetch},
};

fn wave() -> Vec<u8> {
    oc_engine::wav::pcm_wav_bytes(&vec![0.1; 6400], 8_000, 2).unwrap()
}

fn authored_state(path: &Path, source: &str) -> AppState {
    let state = AppState::new();
    let candidate = Candidate::parse(source.into()).unwrap();
    crate::commands::project::install_clip_project(
        &mut state.lock_inner(),
        path.to_owned(),
        candidate,
        true,
    )
    .unwrap();
    state
}

fn complete(state: &AppState, value: &Value) -> Result<Value, SampleCommandError> {
    finish(state, value["ticket"].as_str().unwrap(), true)
}

#[test]
fn local_add_refuses_a_project_folder_replaced_before_or_during_source_resolution() {
    for during_resolution in [false, true] {
        let temp = tempfile::tempdir().unwrap();
        let project = temp.path().join("project");
        let moved = temp.path().join("moved");
        let source = temp.path().join("hit.wav");
        std::fs::create_dir(&project).unwrap();
        std::fs::write(&source, wave()).unwrap();
        let state = authored_state(&project.join("song.ocp"), "@track Paper\n");
        let replace = || {
            std::fs::rename(&project, &moved).unwrap();
            std::fs::create_dir(&project).unwrap();
        };
        if !during_resolution {
            replace();
        }
        let error = prepare(&state, Some("Paper"), None, || {
            assert!(
                during_resolution,
                "a stale folder must refuse before source resolution"
            );
            replace();
            Ok(Input::Local(source))
        })
        .unwrap_err();
        assert_eq!(error.code, Some("project_media_unavailable"));
        assert!(!project.join("media").exists());
        assert!(!moved.join("media").exists());
        let inner = state.lock_inner();
        assert!(
            inner.authored.as_ref().unwrap().project.tracks[0]
                .placements
                .is_empty()
        );
        assert!(inner.undo.undo_entries().is_empty());
    }
}

#[test]
fn local_add_refuses_publication_and_keeps_foreign_media_at_the_replaced_path() {
    let temp = tempfile::tempdir().unwrap();
    let project = temp.path().join("project");
    let moved = temp.path().join("moved");
    let source = temp.path().join("hit.wav");
    std::fs::create_dir(&project).unwrap();
    std::fs::write(&source, wave()).unwrap();
    let state = authored_state(&project.join("song.ocp"), "@track Paper\n");
    let staged = prepare(&state, Some("Paper"), None, || Ok(Input::Local(source))).unwrap();
    let relative = Path::new(local::PROJECT_DIR).join("hit.wav");
    std::fs::rename(&project, &moved).unwrap();
    let foreign = project.join(&relative);
    std::fs::create_dir_all(foreign.parent().unwrap()).unwrap();
    // Even the same inode at the new path is a different directory entry.
    std::fs::hard_link(moved.join(relative), &foreign).unwrap();
    let error = complete(&state, &staged).unwrap_err();
    assert_eq!(error.code, Some("project_media_unavailable"));
    assert_eq!(std::fs::read(foreign).unwrap(), wave());
    let inner = state.lock_inner();
    assert!(
        inner.authored.as_ref().unwrap().project.tracks[0]
            .placements
            .is_empty()
    );
    assert!(inner.undo.undo_entries().is_empty());
}

#[test]
fn local_add_commits_an_authored_placement_and_preserves_the_existing_source() {
    let project = tempfile::tempdir().unwrap();
    let library = tempfile::tempdir().unwrap();
    let source = library.path().join("Snare Tight.wav");
    std::fs::write(&source, wave()).unwrap();
    let text = "@project\n  tempo: 120\n\n@track Paper\n\n// Honor this comment.\n";
    let path = project.path().join("song.ocp");
    let state = authored_state(&path, text);
    let base = DocumentBase::capture(&state.lock_inner());
    let prepared = prepare(&state, Some("Paper"), Some(base), || {
        Ok(Input::Local(source.clone()))
    })
    .unwrap();
    assert!(
        project
            .path()
            .join("media/local-samples/Snare-Tight.wav")
            .is_file()
    );
    assert!(state.lock_inner().undo.undo_entries().is_empty());
    // Finishing needs the verified project copy only, never the library.
    let bytes = std::fs::read(&source).unwrap();
    std::fs::remove_file(&source).unwrap();
    let outcome = complete(&state, &prepared).unwrap();
    assert_eq!(outcome["track"], "Paper");
    let patch = &outcome["snapshot"]["edit_patch"];
    assert_eq!(patch["authored"]["tracks"]["changed"], json!([0]));
    assert_eq!(patch["audio"]["changed"], json!([0]));
    assert_eq!(
        complete(&state, &prepared).unwrap_err().code,
        Some("sample_add_stale")
    );
    let file = project.path().join("media/local-samples/Snare-Tight.wav");
    assert_eq!(std::fs::read(&file).unwrap(), bytes);
    {
        let inner = state.lock_inner();
        assert!(inner.dsl_source.contains("// Honor this comment."));
        assert_eq!(
            inner.authored.as_ref().unwrap().project.tracks[0]
                .placements
                .len(),
            1
        );
        assert_eq!(inner.undo.undo_entries().len(), 1);
        assert_eq!(
            inner.project.audio_clip(0).unwrap().file,
            "media/local-samples/Snare-Tight.wav"
        );
    }
    crate::commands::project::save_file_inner(None, &state).unwrap();
    let reopened = Candidate::parse(std::fs::read_to_string(&path).unwrap()).unwrap();
    let saved = &reopened.document.project;
    assert_eq!(saved.tracks[0].placements.len(), 1);
    assert_eq!(saved.clips.len(), 1);
    let authored::PlacedContent::Shared(reference) = &saved.tracks[0].placements[0].content else {
        panic!("expected a reference to the imported sample definition");
    };
    assert_eq!(reference.id, Some(saved.clips[0].id));
    assert!(matches!(
        &saved.clips[0].content,
        authored::ClipContent::Sample(_)
    ));
    state.lock_inner().undo_step().unwrap();
    assert!(
        state.lock_inner().authored.as_ref().unwrap().project.tracks[0]
            .placements
            .is_empty()
    );
    assert!(file.is_file(), "redo keeps its media");
}

#[test]
fn a_targeted_local_sample_keeps_the_exact_drop_position_and_track() {
    let project = tempfile::tempdir().unwrap();
    let library = tempfile::tempdir().unwrap();
    let file = library.path().join("hit.wav");
    std::fs::write(&file, wave()).unwrap();
    let state = authored_state(&project.path().join("song.ocp"), "@track A\n@track B\n");
    let (base, track) = {
        let inner = state.lock_inner();
        (
            DocumentBase::capture(&inner),
            inner.authored.as_ref().unwrap().project.tracks[1].id,
        )
    };
    let target = PlacementTarget {
        track_id: Some(track),
        start: "7/3q".into(),
    };
    let ticket = prepare_targeted(&state, None, Some(base), Some(&target), || {
        Ok(Input::Local(file))
    })
    .unwrap();
    let result = complete(&state, &ticket).unwrap();
    assert_eq!(result["track"], "B");
    let inner = state.lock_inner();
    let rows = &inner.authored.as_ref().unwrap().project.tracks;
    assert!(rows[0].placements.is_empty());
    assert_eq!(rows[1].id, track);
    assert_eq!(
        rows[1].placements[0].pass.start,
        Position::from_quarters(Rational::new(7, 3).unwrap())
    );
    assert_eq!(inner.undo.applied_level(), 1);
}

struct Audio(Vec<u8>);
impl SampleFetch for Audio {
    fn get(&self, _: &str, max: usize) -> Result<FetchResponse, FetchError> {
        assert!(self.0.len() < max);
        Ok(FetchResponse {
            status: 200,
            body: self.0.clone(),
        })
    }
}

fn market_item(provider: &str) -> SampleItem {
    SampleItem {
        id: format!("{provider}:snare"),
        provider: provider.into(),
        name: "Snare".into(),
        kind: SampleKind::DrumOneShot,
        duration_seconds: None,
        channels: None,
        sample_rate: None,
        license: License::unknown("Review required"),
        attribution: "Snare credit".into(),
        source_url: "https://example.org/snare".into(),
        preview_url: None,
        download_url: "https://example.org/snare.wav".into(),
        sha256: None,
        bytes: None,
        quality: Quality::Original,
        tags: vec![],
    }
}

#[test]
fn market_add_checks_licence_then_keeps_one_credit_pair_without_an_index() {
    let project = tempfile::tempdir().unwrap();
    let destination = tempfile::tempdir().unwrap();
    let state = authored_state(&project.path().join("song.ocp"), "@project\n  tempo: 120\n");
    let item = market_item("commons");
    let fetch = Audio(wave());
    let download =
        |accept| crate::commands::sample_market::stage_download(&item, &fetch, accept, None);
    let error = prepare(&state, None, None, || download(false)).unwrap_err();
    assert_eq!(error.code, Some("licence_notice"));
    assert!(!project.path().join("media").exists());
    let added = prepare(&state, None, None, || download(true)).unwrap();
    let result = complete(&state, &added).unwrap();
    let file = PathBuf::from(result["receipt"]["path"].as_str().unwrap());
    let credit = credit::companion_path(&file);
    let document: Value = serde_json::from_slice(&std::fs::read(&credit).unwrap()).unwrap();
    assert_eq!(document["attribution"], "Snare credit");
    assert_eq!(document["licence_accepted"], true);
    assert_eq!(state.lock_inner().undo.undo_entries().len(), 1);
    assert!(!project.path().join("media/samples").exists());

    let saved = destination.path().join("other.ocp");
    crate::commands::project::save_file_inner(Some(saved.display().to_string()), &state).unwrap();
    let reopened = Candidate::parse(std::fs::read_to_string(&saved).unwrap()).unwrap();
    let sample = destination
        .path()
        .join(&reopened.prepared_score().audio_clip(0).unwrap().file);
    assert_eq!(std::fs::read(sample).unwrap(), fetch.0);
    assert_eq!(
        std::fs::read(
            destination
                .path()
                .join(credit.strip_prefix(project.path()).unwrap())
        )
        .unwrap(),
        std::fs::read(credit).unwrap()
    );
}

#[test]
fn save_as_preserves_verified_market_sidecar_and_rejects_mismatched_provenance() {
    use oc_sample::store::{SampleStore, sample_sidecar_path};

    let project = tempfile::tempdir().unwrap();
    let fetch = Audio(wave());
    let store = SampleStore::new(project.path().join(crate::samples::SAMPLES_SUBDIR));
    let receipt = store.pull(&market_item("commons"), &fetch, true).unwrap();
    let file = PathBuf::from(&receipt.path);
    let sidecar = sample_sidecar_path(&file);
    let bytes = std::fs::read(&sidecar).unwrap();
    let relative = format!("{}/{}", crate::samples::SAMPLES_SUBDIR, receipt.file);
    let source = format!(
        "@project\n  tempo: 120\n@clip audio | sample: \"{relative}\"\n\n@track Track\n  clip: audio [1:1 - 2:1]\n"
    );

    for tamper in [true, false] {
        let original = project.path().join(if tamper {
            "tampered.ocp"
        } else {
            "verified.ocp"
        });
        let mut document: Value = serde_json::from_slice(&bytes).unwrap();
        if tamper {
            document["file"] = json!("../different.wav");
        }
        std::fs::write(&sidecar, serde_json::to_vec(&document).unwrap()).unwrap();
        let state = authored_state(&original, &source);
        let destination = tempfile::tempdir().unwrap();
        let saved = destination.path().join("saved.ocp");
        let result =
            crate::commands::project::save_file_inner(Some(saved.display().to_string()), &state);
        let copied_audio = destination.path().join(&relative);
        let copied_sidecar = sample_sidecar_path(&copied_audio);
        if tamper {
            assert!(
                result
                    .unwrap_err()
                    .contains("sample receipt does not match its audio")
            );
            assert!(!copied_audio.exists());
            assert!(!copied_sidecar.exists());
            assert!(!saved.exists());
            continue;
        }
        result.unwrap();
        std::fs::remove_file(&file).unwrap();
        assert_eq!(std::fs::read(&copied_audio).unwrap(), fetch.0);
        let saved_credit = std::fs::read(copied_sidecar).unwrap();
        assert!(oc_sample::store::sidecar_matches_audio(
            &saved_credit,
            &copied_audio,
            &fetch.0
        ));
        assert_eq!(
            SampleStore::new(copied_audio.parent().unwrap())
                .history_page(0, 1, |_| true, || Ok(()))
                .unwrap()
                .receipts
                .len(),
            1
        );
    }
}

#[test]
fn sampler_root_save_as_copies_market_audio_receipt_and_non_audio_neighbors() {
    use oc_sample::store::{
        INDEX_FILE, SampleStore, sample_sidecar_path, sidecar_describes_audio_size,
    };

    let original = tempfile::tempdir().unwrap();
    let destination = tempfile::tempdir().unwrap();
    let samples = crate::samples::SAMPLES_SUBDIR;
    let store = SampleStore::new(original.path().join(samples));
    let fetch = Audio(wave());
    let mut item = market_item("commons");
    item.download_url = "https://example.org/snare.wave".into();
    let receipt = store.pull(&item, &fetch, true).unwrap();
    let audio = Path::new(&receipt.file);
    assert_eq!(audio.extension().unwrap(), "wave");
    let sidecar = sample_sidecar_path(audio);
    let neighbor = audio.with_extension("sfz");
    std::fs::write(store.dir().join(&neighbor), "<group>").unwrap();
    std::fs::write(store.dir().join("notes.json"), "{}").unwrap();
    let credit = std::fs::read(store.dir().join(&sidecar)).unwrap();
    assert!(sidecar_describes_audio_size(&credit, audio, receipt.bytes));
    assert!(!sidecar_describes_audio_size(
        &credit,
        audio,
        receipt.bytes + 1
    ));
    assert!(!sidecar_describes_audio_size(
        &credit,
        &neighbor,
        receipt.bytes
    ));

    let source = format!(
        "@project\n  tempo: 120\n@preset kit\n  source: builtin\n  plugin: \"builtin.sampler\"\n  params: {{sampler.root: \"{samples}\"}}\n@track kit | preset: kit\n"
    );
    let project = oc_dsl::parse(&source).unwrap();
    crate::project_resources::save(
        &project,
        &source,
        Some(&original.path().join("song.ocp")),
        &destination.path().join("song.ocp"),
    )
    .unwrap();
    for path in [
        audio,
        &sidecar,
        &neighbor,
        Path::new(INDEX_FILE),
        Path::new("notes.json"),
    ] {
        assert_eq!(
            std::fs::read(destination.path().join(samples).join(path)).unwrap(),
            std::fs::read(store.dir().join(path)).unwrap(),
            "{path:?}",
        );
    }
}

#[test]
fn save_as_ignores_stale_and_unrelated_sample_credit() {
    let original = tempfile::tempdir().unwrap();
    let state = authored_state(
        &original.path().join("song.ocp"),
        "@project\n  tempo: 120\n",
    );
    let item = market_item("commons");
    let fetch = Audio(wave());
    let staged = prepare(&state, None, None, || {
        crate::commands::sample_market::stage_download(&item, &fetch, true, None)
    })
    .unwrap();
    let result = complete(&state, &staged).unwrap();
    let file = PathBuf::from(result["receipt"]["path"].as_str().unwrap());
    let credit_path = credit::companion_path(&file);
    let valid: Value = serde_json::from_slice(&std::fs::read(&credit_path).unwrap()).unwrap();
    let source = state.lock_inner().dsl_source.clone();
    let project = state
        .lock_inner()
        .authored
        .as_ref()
        .unwrap()
        .project
        .clone();
    let original_audio = std::fs::read(&file).unwrap();
    for foreign_schema in [false, true] {
        let destination = tempfile::tempdir().unwrap();
        let mut sidecar = valid.clone();
        let mut audio = original_audio.clone();
        if foreign_schema {
            sidecar["schema"] = json!("foreign metadata");
        } else {
            *audio.last_mut().unwrap() ^= 1;
        }
        let bytes = serde_json::to_vec(&sidecar).unwrap();
        std::fs::write(&file, &audio).unwrap();
        std::fs::write(&credit_path, &bytes).unwrap();
        crate::project_resources::save_clips(
            &project,
            &source,
            Some(&original.path().join("song.ocp")),
            &destination.path().join("saved.ocp"),
        )
        .unwrap();
        let copied_audio = destination
            .path()
            .join(file.strip_prefix(original.path()).unwrap());
        assert_eq!(std::fs::read(copied_audio).unwrap(), audio);
        assert!(
            !destination
                .path()
                .join(credit_path.strip_prefix(original.path()).unwrap())
                .exists()
        );
        assert_eq!(std::fs::read(&credit_path).unwrap(), bytes);
    }
    // A read failure is not evidence that this audio has no attribution.
    std::fs::remove_file(&credit_path).unwrap();
    std::fs::create_dir(&credit_path).unwrap();
    let destination = tempfile::tempdir().unwrap();
    let target = destination.path().join("refused.ocp");
    assert!(
        crate::project_resources::save_clips(
            &project,
            &source,
            Some(&original.path().join("song.ocp")),
            &target,
        )
        .is_err()
    );
    assert!(!target.exists());
}

#[test]
fn duration_keeps_the_verified_handle_and_refuses_a_replaced_name() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().canonicalize().unwrap().join("sound.wav");
    std::fs::write(&path, wave()).unwrap();
    let evidence =
        crate::project_resources::ResourceEvidence::capture(path.clone(), 1024 * 1024).unwrap();
    let file = evidence.open_verified().unwrap();
    std::fs::rename(&path, root.path().join("first.wav")).unwrap();
    std::fs::write(&path, b"not a wave").unwrap();
    assert!(oc_engine::audio_clip::file_duration(&path, file).unwrap() > 0.0);
    assert!(evidence.open_verified().is_err());
}

#[test]
fn provider_resolution_cannot_retarget_an_add_and_epoch_changes_refuse_prepared_work() {
    let project = tempfile::tempdir().unwrap();
    let other = tempfile::tempdir().unwrap();
    let state = authored_state(&project.path().join("song.ocp"), "@project\n  tempo: 120\n");
    let item = market_item("openverse");
    let fetch = Audio(wave());
    let download = || crate::commands::sample_market::stage_download(&item, &fetch, true, None);
    let error = prepare(&state, None, None, || {
        state.lock_inner().file_path = Some(other.path().join("new.ocp"));
        download()
    })
    .unwrap_err();
    assert_eq!(error.code, Some("sample_add_stale"));
    assert!(!project.path().join("media").exists());
    assert!(!other.path().join("media").exists());
    state.lock_inner().file_path = Some(project.path().join("song.ocp"));
    for change in [
        |inner: &mut AppStateInner| inner.content_epoch += 1,
        |inner: &mut AppStateInner| inner.save_epoch += 1,
        |inner: &mut AppStateInner| inner.workspace_epoch += 1,
    ] {
        let pending = prepare(&state, None, None, download).unwrap();
        change(&mut state.lock_inner());
        let error = complete(&state, &pending).unwrap_err();
        assert_eq!(error.code, Some("sample_add_stale"));
    }
    // A stale watchdog must never withdraw the next ticket's copy.
    let retired = prepare(&state, None, None, download).unwrap();
    let retired_id = retired["ticket"].as_str().unwrap().parse().unwrap();
    let cancelled = prepare(&state, None, None, download).unwrap();
    assert!(state.sample_add.pending.take(retired_id).is_none());
    assert!(
        project
            .path()
            .join(local::PROJECT_DIR)
            .read_dir()
            .unwrap()
            .any(|entry| entry
                .unwrap()
                .path()
                .extension()
                .is_some_and(|ext| ext == "wav"))
    );
    let id = cancelled["ticket"].as_str().unwrap();
    assert_eq!(finish(&state, id, false).unwrap()["status"], "cancelled");
    assert_eq!(
        complete(&state, &cancelled).unwrap_err().code,
        Some("sample_add_stale")
    );
    let local = project.path().join("media/local-samples");
    if local.exists() {
        assert!(std::fs::read_dir(local).unwrap().next().is_none());
    }
    assert!(!other.path().join("media").exists());
    assert!(state.lock_inner().undo.undo_entries().is_empty());
}

#[test]
fn a_placed_sample_reply_names_its_placement_even_when_track_names_repeat() {
    let project = tempfile::tempdir().unwrap();
    let library = tempfile::tempdir().unwrap();
    let file = library.path().join("hit.wav");
    std::fs::write(&file, wave()).unwrap();
    let state = authored_state(&project.path().join("song.ocp"), "@track A\n@track A\n");
    let (base, second) = {
        let inner = state.lock_inner();
        let rows = &inner.authored.as_ref().unwrap().project.tracks;
        assert_eq!(rows[0].name, rows[1].name);
        (DocumentBase::capture(&inner), rows[1].id)
    };
    let target = PlacementTarget {
        track_id: Some(second),
        start: "2q".into(),
    };
    let ticket = prepare_targeted(&state, None, Some(base), Some(&target), || {
        Ok(Input::Local(file))
    })
    .unwrap();
    let result = complete(&state, &ticket).unwrap();
    let inner = state.lock_inner();
    let rows = &inner.authored.as_ref().unwrap().project.tracks;
    assert!(rows[0].placements.is_empty());
    let [placed] = rows[1].placements.as_slice() else {
        panic!("expected one placement on the targeted row");
    };
    assert_eq!(result["placement_id"], placed.id.0);
    assert_eq!(result["track"], rows[0].name);
}

#[test]
fn sample_and_automation_clips_on_new_tracks_reopen_identically_and_undo_whole() {
    let project = tempfile::tempdir().unwrap();
    let library = tempfile::tempdir().unwrap();
    let file = library.path().join("Rain.wav");
    std::fs::write(&file, wave()).unwrap();
    let path = project.path().join("song.ocp");
    let source = "@project\n  tempo: 120\n";
    let state = authored_state(&path, source);

    // An automation clip on a new track, through the same staging the command uses.
    let (doc, text, base) = {
        let inner = state.lock_inner();
        (
            inner.authored.as_ref().unwrap().project.clone(),
            inner.dsl_source.clone(),
            DocumentBase::capture(&inner),
        )
    };
    let request = serde_json::from_value(json!({
        "base": serde_json::to_value(base).unwrap(),
        "track_id": null, "start": "1q",
        "source": {"kind":"automation","target":{"MasterMix":{"control":"Vol"}},"value":{"Level":{"Db":-3}}},
    }))
    .unwrap();
    let (next, automation_track, automation_placement) =
        clip_create::stage(doc, &text, request, None).unwrap();
    {
        let mut inner = state.lock_inner();
        base.publish(&mut inner, Some(next), "Add automation clip")
            .unwrap();
    }

    // A sample on another new track, through the targeted import.
    let base = DocumentBase::capture(&state.lock_inner());
    let target = PlacementTarget {
        track_id: None,
        start: "3q".into(),
    };
    let ticket = prepare_targeted(&state, None, Some(base), Some(&target), || {
        Ok(Input::Local(file))
    })
    .unwrap();
    let sample = complete(&state, &ticket).unwrap();

    let live = {
        let inner = state.lock_inner();
        assert_eq!(inner.undo.applied_level(), 2);
        inner.authored.as_ref().unwrap().project.clone()
    };
    let [automation_row, sample_row] = live.tracks.as_slice() else {
        panic!("expected one new track per creation");
    };
    assert_eq!(automation_row.id, automation_track);
    assert_eq!(Some(automation_row.placements[0].id), automation_placement);
    assert_eq!(sample["placement_id"], sample_row.placements[0].id.0);
    assert_eq!(sample["track"], sample_row.name);
    assert!(matches!(
        live.clips[0].content,
        authored::ClipContent::Automation(_)
    ));

    crate::commands::project::save_file_inner(None, &state).unwrap();
    let reopened = Candidate::parse(std::fs::read_to_string(&path).unwrap())
        .unwrap()
        .document
        .project;
    // Session IDs and source spellings are assigned on parse, so compare the
    // musical content: names, kinds, targets, positions and files.
    fn content(value: impl serde::Serialize) -> Value {
        fn strip(value: &mut Value) {
            match value {
                Value::Object(map) => {
                    map.retain(|key, _| key != "id" && key != "authored");
                    map.values_mut().for_each(strip);
                }
                Value::Array(items) => items.iter_mut().for_each(strip),
                _ => {}
            }
        }
        let mut value = serde_json::to_value(value).unwrap();
        strip(&mut value);
        value
    }
    assert_eq!(content(&reopened.tracks), content(&live.tracks));
    assert_eq!(content(&reopened.clips), content(&live.clips));
    assert_eq!(content(&reopened.master), content(&live.master));
    assert!(live.master.is_some());

    // Each creation, with the track it made, is a single undo step.
    let mut inner = state.lock_inner();
    inner.undo_step().unwrap();
    let rows = &inner.authored.as_ref().unwrap().project.tracks;
    assert_eq!(rows.as_slice(), std::slice::from_ref(automation_row));
    inner.undo_step().unwrap();
    let doc = &inner.authored.as_ref().unwrap().project;
    assert!(doc.tracks.is_empty() && doc.clips.is_empty());
    assert_eq!(inner.dsl_source, format!("@ocp \"0.1.0\"\n{source}"));
}
