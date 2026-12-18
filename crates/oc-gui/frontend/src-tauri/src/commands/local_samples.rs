//! Local sample commands for the sample panel's first section.
//!
//! Search, preview and add reach the files in [`crate::samples::local`]; the
//! preview plays through the same audition stream as a market preview, and an
//! add copies the file into the project before it places the clip, so the
//! project never points at a file outside its folder.

use std::path::{Path, PathBuf};
use std::time::Instant;

use serde_json::Value;
use tauri::Manager;

use super::sample_market::{
    SampleCommandError, decode_preview, play_preview, preview_reply, run_sample,
};
use super::{sample_add, shared::DocumentBase};
use crate::samples::local::{
    self, LocalQuery, LocalSampleError, LocalSampleRefusal, LocalSearchArgs,
};
use crate::state::AppState;

/// Market previews and local previews share one result shape; a local one
/// names this source.
const LOCAL_SOURCE: &str = "local";

impl From<LocalSampleError> for SampleCommandError {
    fn from(error: LocalSampleError) -> Self {
        Self {
            code: error.refusal.map(LocalSampleRefusal::code),
            message: error.message,
        }
    }
}

/// `local_sample_search`: audio files in the app's sound folders whose path
/// holds every query word.
#[tauri::command]
pub async fn local_sample_search(
    args: LocalSearchArgs,
    recent_paths: Option<Vec<PathBuf>>,
) -> Result<Value, SampleCommandError> {
    run_sample(move || {
        let query = LocalQuery::from_args(&args)?;
        let result = local::catalogue()
            .search_with_recents(&query, recent_paths.as_deref().unwrap_or_default());
        serde_json::to_value(result).map_err(|error| SampleCommandError::from(error.to_string()))
    })
    .await
}

/// Play one local file through the audition stream.
#[tauri::command]
pub async fn local_sample_preview(
    app: tauri::AppHandle,
    path: String,
    label: Option<String>,
    start_paused: Option<bool>,
) -> Result<Value, SampleCommandError> {
    let started = Instant::now();
    let label = label.unwrap_or_default();
    let generation = {
        let state = app.state::<AppState>();
        let mut inner = state.lock_inner();
        inner
            .audio
            .replace_private_audition(start_paused.unwrap_or(false))?;
        state.audition.begin(&label)
    };
    run_sample(move || {
        let state = app.state::<AppState>();
        let result = local::resolve(&path)
            .map_err(SampleCommandError::from)
            .and_then(|file| preview_file(&state, &file, &path, &label, generation, started));
        if let Err(error) = &result {
            state.audition.fail(generation, error.message.clone());
        }
        result
    })
    .await
}

fn preview_file(
    state: &AppState,
    file: &Path,
    id: &str,
    label: &str,
    generation: u64,
    started: Instant,
) -> Result<Value, SampleCommandError> {
    if !state.audition.is_current(generation) {
        return Ok(preview_reply("cancelled", LOCAL_SOURCE, id, label, 0.0));
    }
    let rate = state.lock_inner().audio.audio_io.spec().sample_rate;
    let samples = decode_preview(file, rate)?;
    let seconds = (samples.len() / 2) as f64 / f64::from(rate);
    let mut inner = state.lock_inner();
    if !play_preview(state, &mut inner, generation, rate, samples)? {
        return Ok(preview_reply("cancelled", LOCAL_SOURCE, id, label, 0.0));
    }
    state.audition.complete(generation, started);
    Ok(preview_reply("ok", LOCAL_SOURCE, id, label, seconds))
}

/// Resolve a sound-folder sample for the placement the desktop captured.
#[tauri::command]
pub async fn local_sample_add(
    app: tauri::AppHandle,
    path: String,
    track: Option<String>,
    base: Option<DocumentBase>,
    placement: Option<sample_add::PlacementTarget>,
) -> Result<Value, SampleCommandError> {
    run_sample(move || {
        let state = app.state::<AppState>();
        sample_add::prepare_targeted(&state, track.as_deref(), base, placement.as_ref(), || {
            Ok(sample_add::Input::Local(local::resolve(&path)?))
        })
    })
    .await
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn wav(path: &Path, seconds: f64) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let rate = 8_000;
        let frames = (seconds * f64::from(rate)) as usize;
        std::fs::write(
            path,
            oc_engine::wav::pcm_wav_bytes(&vec![0.1; frames * 2], rate, 2).unwrap(),
        )
        .unwrap();
    }

    #[test]
    fn a_local_preview_plays_the_file_and_a_replaced_one_does_not() {
        let library = tempfile::tempdir().unwrap();
        let source = library.path().join("kick.wav");
        wav(&source, 0.5);
        let state = AppState::new();
        {
            let mut inner = state.lock_inner();
            inner.audio.enable_simulated_output();
            inner.audio.replace_private_audition(false).unwrap();
        }
        let id = source.display().to_string();
        let older = state.audition.begin("Older");
        let current = state.audition.begin("Kick");
        let stale = preview_file(&state, &source, &id, "Older", older, Instant::now()).unwrap();
        assert_eq!(stale["status"], "cancelled");

        let reply = preview_file(&state, &source, &id, "Kick", current, Instant::now()).unwrap();
        assert_eq!(reply["status"], "ok");
        assert_eq!(reply["provider"], LOCAL_SOURCE);
        assert!((reply["seconds"].as_f64().unwrap() - 0.5).abs() < 1e-3);
        assert!(state.lock_inner().audio.audition_active());
    }

    #[test]
    fn a_local_refusal_reaches_the_panel_as_its_code() {
        let error = SampleCommandError::from(LocalSampleError::refused(
            LocalSampleRefusal::OutsideFolders,
            "outside",
        ));
        assert_eq!(
            serde_json::to_value(&error).unwrap(),
            json!({ "code": "outside_folders", "message": "outside" })
        );
    }
}
