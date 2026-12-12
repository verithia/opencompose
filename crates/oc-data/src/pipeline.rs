//! Batch pipeline: convert a directory of MIDI files to (DSL, WAV) training pairs

use std::path::{Path, PathBuf};

use oc_dsl::authored;
use oc_engine::render;

use crate::midi2dsl;

/// Result of processing a single MIDI file
#[derive(Debug, serde::Serialize)]
pub struct ProcessResult {
    pub midi_path: String,
    pub ocp_path: String,
    pub wav_path: String,
    pub tracks: usize,
    pub success: bool,
    pub error: Option<String>,
    /// Shared import losses/repairs, including when strict acceptance refuses it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub import_summary: Option<oc_engine::midi::ImportSummary>,
}

/// Process a directory of MIDI files into (DSL, WAV) pairs
pub fn process_directory(
    midi_dir: &Path,
    output_dir: &Path,
    soundfont_path: &Path,
    sample_rate: u32,
) -> Vec<ProcessResult> {
    // Find all .mid / .midi files
    let midi_files = find_midi_files(midi_dir);
    println!(
        "Found {} MIDI files in {}",
        midi_files.len(),
        midi_dir.display()
    );

    // Create output directories
    let ocp_dir = output_dir.join("ocp");
    let wav_dir = output_dir.join("wav");
    let _ = std::fs::create_dir_all(&ocp_dir);
    let _ = std::fs::create_dir_all(&wav_dir);

    let mut results = Vec::new();
    let total = midi_files.len();

    for (i, midi_path) in midi_files.iter().enumerate() {
        let stem = midi_path
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("unknown");

        let ocp_path = ocp_dir.join(format!("{}.ocp", stem));
        let wav_path = wav_dir.join(format!("{}.wav", stem));

        print!("[{}/{}] {} ... ", i + 1, total, stem);

        let result = process_single(midi_path, &ocp_path, &wav_path, soundfont_path, sample_rate);
        match &result.error {
            None => println!("OK ({} tracks)", result.tracks),
            Some(e) => println!("FAILED: {}", e),
        }
        results.push(result);
    }

    let succeeded = results.iter().filter(|r| r.success).count();
    let failed = results.iter().filter(|r| !r.success).count();
    println!(
        "\nDone: {} succeeded, {} failed, {} total",
        succeeded, failed, total
    );

    results
}

/// Process a single MIDI file → (.ocp, .wav) pair
pub fn process_single(
    midi_path: &Path,
    ocp_path: &Path,
    wav_path: &Path,
    soundfont_path: &Path,
    sample_rate: u32,
) -> ProcessResult {
    let mut result = ProcessResult {
        midi_path: midi_path.display().to_string(),
        ocp_path: ocp_path.display().to_string(),
        wav_path: wav_path.display().to_string(),
        tracks: 0,
        success: false,
        error: None,
        import_summary: None,
    };

    // Step 1: MIDI → AST
    let imported = match midi2dsl::midi_for_authoring(midi_path) {
        Ok(imported) => imported,
        Err(e) => {
            result.error = Some(format!("MIDI parse: {}", e));
            return result;
        }
    };

    result.import_summary = Some(imported.summary.clone());
    if let Err(error) = midi2dsl::validate_dataset_summary(&imported.summary) {
        result.error = Some(format!("MIDI acceptance: {error}"));
        return result;
    }
    let (document, summary) = match midi2dsl::authored_import_with_channels(&imported, false) {
        Ok(document) => document,
        Err(error) => {
            result.error = Some(error);
            return result;
        }
    };
    result.import_summary = Some(summary);
    let project = match document.lower() {
        Ok(project) => project,
        Err(error) => {
            result.error = Some(error.to_string());
            return result;
        }
    };
    result.tracks = document.tracks.len();

    if project.tracks.is_empty() {
        result.error = Some("No tracks found".into());
        return result;
    }

    // The text and training audio describe the same reopened document.
    let ocp_text = authored::serialize(&document);

    // Do not publish the project until audio conversion has succeeded.
    // A sibling, create-new file preserves the old document on refusal.
    if let Err(error) = render_pair(
        &project,
        &ocp_text,
        ocp_path,
        wav_path,
        soundfont_path,
        sample_rate,
    ) {
        result.error = Some(error);
        return result;
    }
    result.success = true;
    result
}

fn render_pair(
    project: &oc_dsl::ast::Project,
    text: &str,
    ocp_path: &Path,
    wav_path: &Path,
    soundfont_path: &Path,
    sample_rate: u32,
) -> Result<(), String> {
    use std::{
        fs,
        io::Write,
        sync::atomic::{AtomicU64, Ordering},
    };
    static NEXT: AtomicU64 = AtomicU64::new(0);
    if ocp_path == wav_path
        || ocp_path
            .symlink_metadata()
            .is_ok_and(|m| !m.is_file() || m.permissions().readonly())
    {
        return Err("Expected a distinct writable project file".into());
    }
    let stage = ocp_path.with_file_name(format!(
        ".ocp-{}-{}.tmp",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    let mut output = fs::File::create_new(&stage).map_err(|e| format!("Stage .ocp: {e}"))?;
    let result = (|| {
        output
            .write_all(text.as_bytes())
            .and_then(|()| output.sync_all())
            .map_err(|e| format!("Write .ocp: {e}"))?;
        drop(output);
        render::render_to_wav(
            project,
            soundfont_path,
            wav_path,
            oc_engine::encode::EncodeSpec::for_project(project, sample_rate),
        )
        .map_err(|e| format!("Render: {e}"))?;
        fs::rename(&stage, ocp_path).map_err(|e| format!("Publish .ocp: {e}"))
    })();
    if result.is_err() {
        let _ = fs::remove_file(stage);
    }
    result
}

/// Recursively find all MIDI files in a directory
fn find_midi_files(dir: &Path) -> Vec<PathBuf> {
    let mut files = Vec::new();
    if let Ok(entries) = std::fs::read_dir(dir) {
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                files.extend(find_midi_files(&path));
            } else if let Some(ext) = path.extension() {
                let ext = ext.to_string_lossy().to_lowercase();
                if ext == "mid" || ext == "midi" {
                    files.push(path);
                }
            }
        }
    }
    files.sort();
    files
}
