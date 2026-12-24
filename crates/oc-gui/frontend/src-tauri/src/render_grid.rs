//! The beat grid a range render was made at, written beside the WAV.
//!
//! `analyze_notes` receives a path, not a project, so a `render_range` output
//! carries its project's opening tempo and meter in a `<name>.wav.grid.json`
//! sidecar. A missing or unreadable sidecar is not an error: the tool falls
//! back to explicit arguments and finally to the engine default, with a
//! warning in each case.

use std::io::Write;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

// The writer emits four scalars. Leave room for whitespace and future fields.
pub(super) const MAX_GRID_BYTES: usize = 4096;
const SUFFIX: &str = ".grid.json";

/// What one render assumed. `tempo_changes`/`meter_changes` are counts, not
/// maps: the analysis grid is constant, so a map can only be reported as
/// unrepresentable.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub(crate) struct RenderGrid {
    pub tempo_bpm: f64,
    pub time_signature: String,
    #[serde(default)]
    pub tempo_changes: usize,
    #[serde(default)]
    pub meter_changes: usize,
}

impl RenderGrid {
    pub(crate) fn from_properties(properties: &oc_dsl::ast::ProjectProperties) -> Self {
        Self {
            tempo_bpm: properties.tempo,
            time_signature: format!(
                "{}/{}",
                properties.time_signature.numerator, properties.time_signature.denominator
            ),
            tempo_changes: properties.tempo_map.len(),
            meter_changes: properties.time_sig_map.len(),
        }
    }
}

/// `part.wav` → `part.wav.grid.json`.
pub(crate) fn sidecar_path(wav: &Path) -> PathBuf {
    let mut name = wav.as_os_str().to_os_string();
    name.push(SUFFIX);
    PathBuf::from(name)
}

/// Best effort: a render must not fail because its metadata could not be
/// written, and analysis then warns instead of guessing silently.
pub(crate) fn write(wav: &Path, grid: &RenderGrid) {
    let Ok(json) = serde_json::to_vec_pretty(grid) else {
        return;
    };
    let path = sidecar_path(wav);
    if path
        .symlink_metadata()
        .is_ok_and(|metadata| !metadata.is_file())
    {
        return;
    }
    let parent = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let Ok(mut staged) = tempfile::NamedTempFile::new_in(parent) else {
        return;
    };
    if staged.write_all(&json).is_ok() {
        let _ = staged.persist(path);
    }
}

pub(crate) fn read(wav: &Path) -> Option<RenderGrid> {
    let bytes = oc_audio::bounded_file::BoundedRegularFile::try_open_no_follow(
        &sidecar_path(wav),
        MAX_GRID_BYTES,
    )
    .ok()?
    .read()
    .ok()?;
    serde_json::from_slice(&bytes).ok()
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[test]
    fn grid_sidecars_never_follow_a_symlink() {
        let folder = tempfile::tempdir().unwrap();
        let original = folder.path().join("other.wav");
        let redirected = folder.path().join("stem.wav");
        let grid = RenderGrid {
            tempo_bpm: 100.0,
            time_signature: "4/4".into(),
            tempo_changes: 0,
            meter_changes: 0,
        };
        write(&original, &grid);
        std::os::unix::fs::symlink(sidecar_path(&original), sidecar_path(&redirected)).unwrap();
        assert_eq!(read(&redirected), None);

        write(
            &redirected,
            &RenderGrid {
                tempo_bpm: 120.0,
                ..grid.clone()
            },
        );
        assert_eq!(read(&original), Some(grid));
        assert_eq!(read(&redirected), None);
    }
}
