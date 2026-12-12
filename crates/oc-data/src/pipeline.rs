//! Batch pipeline: convert a directory of MIDI files to (DSL, WAV) training pairs

use std::path::{Path, PathBuf};

use oc_dsl::authored;
use oc_engine::render;

use crate::midi2dsl;
mod pair;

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

    let mut results = Vec::new();
    let total = midi_files.len();

    // Preserve relative input directories in each output tree. Refuse
    // colliding extensions or case variants before rendering either one.
    let mut counts = std::collections::HashMap::new();
    let destination = |path: &Path| {
        path.strip_prefix(midi_dir)
            .expect("enumerated input")
            .with_extension("ocp")
    };
    let key = |file: &Path| file.to_string_lossy().to_lowercase();
    for file in &midi_files {
        *counts.entry(key(&destination(file))).or_insert(0usize) += 1;
    }
    for (i, midi_path) in midi_files.iter().enumerate() {
        let stem = midi_path
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("unknown");

        let relative = destination(midi_path);
        let ocp_path = ocp_dir.join(&relative);
        let wav_path = wav_dir.join(relative.with_extension("wav"));
        let prepare = || {
            if counts[&key(&relative)] != 1 {
                return Err("Duplicate MIDI destination".to_string());
            }
            std::fs::create_dir_all(output_dir).map_err(|e| e.to_string())?;
            for target in [&ocp_path, &wav_path] {
                let mut dir = output_dir.to_owned();
                let child = target.strip_prefix(output_dir).expect("constructed output");
                for component in child.parent().expect("output folder").iter() {
                    dir.push(component);
                    match std::fs::create_dir(&dir) {
                        Ok(()) => {}
                        Err(e)
                            if e.kind() == std::io::ErrorKind::AlreadyExists
                                && dir.symlink_metadata().is_ok_and(|m| m.is_dir()) => {}
                        Err(e) => return Err(format!("Output folder {}: {e}", dir.display())),
                    }
                }
            }
            Ok(())
        };
        if let Err(error) = prepare() {
            results.push(ProcessResult {
                midi_path: midi_path.display().to_string(),
                ocp_path: ocp_path.display().to_string(),
                wav_path: wav_path.display().to_string(),
                success: false,
                error: Some(error),
                tracks: 0,
                import_summary: None,
            });
            continue;
        }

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

    if let Err(error) = pair::publish(
        midi_path,
        soundfont_path,
        ocp_path,
        wav_path,
        |project_path, audio_path| {
            std::fs::write(project_path, ocp_text.as_bytes())
                .map_err(|e| format!("Write .ocp: {e}"))?;
            render::render_to_wav(
                &project,
                soundfont_path,
                audio_path,
                oc_engine::encode::EncodeSpec::for_project(&project, sample_rate),
            )
            .map_err(|e| format!("Render: {e}"))?;
            Ok(())
        },
    ) {
        result.error = Some(error);
        return result;
    }
    result.success = true;
    result
}

/// Recursively find all MIDI files in a directory
fn find_midi_files(dir: &Path) -> Vec<PathBuf> {
    let mut files = Vec::new();
    if let Ok(entries) = std::fs::read_dir(dir) {
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_symlink() {
                continue;
            }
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
