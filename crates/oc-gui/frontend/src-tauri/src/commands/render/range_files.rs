//! Explicit range outputs share one private staging directory on the target
//! volume. Scratch auditions already have their own reservation and publisher.

use std::fs;
use std::path::{Path, PathBuf};

use super::move_into_place;
use crate::render_grid::sidecar_path;

pub(super) struct RangeFiles {
    directory: tempfile::TempDir,
    files: Vec<Output>,
}

struct Output {
    staged: PathBuf,
    target: PathBuf,
    backup: Option<PathBuf>,
    published: bool,
}

impl RangeFiles {
    pub(super) fn new(output: &Path) -> Result<Self, String> {
        let parent = output
            .parent()
            .filter(|path| !path.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));
        let directory = tempfile::Builder::new()
            .prefix(".oc-range-")
            .tempdir_in(parent)
            .map_err(|error| format!("cannot stage '{}': {error}", output.display()))?;
        Ok(Self {
            directory,
            files: Vec::new(),
        })
    }

    pub(super) fn stage(&mut self, target: &Path) -> PathBuf {
        let staged = self
            .directory
            .path()
            .join(format!("audio-{}", self.files.len()));
        self.files.push(Output {
            staged: staged.clone(),
            target: target.to_owned(),
            backup: None,
            published: false,
        });
        staged
    }

    /// Only file metadata and renames run under the document lock. Install the
    /// master last so a failed stem cannot replace an existing mix.
    pub(super) fn publish(&mut self) -> Result<(), String> {
        for (index, file) in self.files.iter_mut().enumerate().rev() {
            if let Err(error) = file.install(index) {
                return Err(self.rollback(error));
            }
        }
        // Grids are best effort, as for an ordinary render. No grid moves
        // until every audio file has succeeded.
        for file in &self.files {
            let _ = move_into_place(&sidecar_path(&file.staged), &sidecar_path(&file.target));
        }
        Ok(())
    }

    fn rollback(&mut self, mut error: String) -> String {
        for file in &self.files {
            let restore = if let Some(backup) = &file.backup {
                move_into_place(backup, &file.target)
            } else if file.published {
                move_into_place(&file.target, &file.staged)
            } else {
                continue;
            };
            if let Err(reason) = restore {
                // Never let cleanup delete an original that failed to move back.
                self.directory.disable_cleanup(true);
                error.push_str(&format!(
                    "; rollback failed: {reason}; staging retained at '{}'",
                    self.directory.path().display()
                ));
            }
        }
        error
    }
}

impl Output {
    fn install(&mut self, index: usize) -> Result<(), String> {
        match fs::symlink_metadata(&self.target) {
            Ok(metadata) if !metadata.is_file() => {
                return Err(format!(
                    "refusing to replace non-file '{}'",
                    self.target.display()
                ));
            }
            // The master is the final rename. It can atomically replace the
            // old mix because no later fallible operation needs to restore it.
            Ok(_) if index == 0 => {}
            Ok(_) => {
                let backup = self.staged.with_extension("backup");
                move_into_place(&self.target, &backup)?;
                self.backup = Some(backup);
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(error.to_string()),
        }
        move_into_place(&self.staged, &self.target)?;
        self.published = true;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::super::{RangeOutput, RangeRequest, stage_window};
    use super::*;
    use crate::state::{AppState, UndoEdit, UndoScope, clip_document::Candidate};

    #[test]
    fn range_publication_restores_stems_and_mix_on_late_failure() {
        let dir = tempfile::tempdir().unwrap();
        let mix = dir.path().join("mix.wav");
        let stem = dir.path().join("stem.wav");
        let extra = dir.path().join("extra.wav");
        fs::write(&mix, b"original mix").unwrap();
        fs::write(&stem, b"original stem").unwrap();
        fs::write(sidecar_path(&stem), b"original grid").unwrap();
        let mut files = RangeFiles::new(&mix).unwrap();
        // Lose the staged master after encoding, forcing the last rename to fail.
        let staged = files.stage(&mix);
        fs::write(&staged, b"new mix").unwrap();
        let staged_stem = files.stage(&stem);
        fs::write(&staged_stem, b"new stem").unwrap();
        fs::write(sidecar_path(&staged_stem), b"new grid").unwrap();
        fs::write(files.stage(&extra), b"extra").unwrap();
        fs::remove_file(staged).unwrap();
        assert!(files.publish().is_err());
        drop(files);
        assert_eq!(fs::read(&mix).unwrap(), b"original mix");
        assert_eq!(fs::read(&stem).unwrap(), b"original stem");
        assert_eq!(fs::read(sidecar_path(&stem)).unwrap(), b"original grid");
        assert!(!extra.exists());
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 3);
    }

    #[cfg(unix)]
    #[test]
    fn range_publication_refuses_a_symlink_without_following_it() {
        let dir = tempfile::tempdir().unwrap();
        let unrelated = dir.path().join("unrelated");
        let mix = dir.path().join("mix.wav");
        fs::write(&unrelated, b"keep").unwrap();
        std::os::unix::fs::symlink(&unrelated, &mix).unwrap();
        let mut files = RangeFiles::new(&mix).unwrap();
        fs::write(files.stage(&mix), b"new mix").unwrap();
        assert!(files.publish().is_err());
        drop(files);
        assert_eq!(fs::read_link(&mix).unwrap(), unrelated);
        assert_eq!(fs::read(unrelated).unwrap(), b"keep");
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 2);
    }

    const SOURCE: &str = include_str!("../../../../src/ai/clip-example.ocp");

    fn clip_state() -> AppState {
        clip_state_from(SOURCE)
    }

    fn clip_state_from(source: &str) -> AppState {
        let state = AppState::new();
        let clip = Candidate::parse(source.into())
            .unwrap()
            .into_prepared()
            .unwrap();
        let mut inner = state.lock_inner();
        inner.audio.set_automatic_preload(false);
        inner.project = clip.score;
        inner.authored = Some(clip.document);
        inner.dsl_source = clip.source;
        drop(inner);
        state
    }

    fn excerpt() -> RangeRequest {
        RangeRequest {
            start_s: Some(0.0),
            end_s: Some(0.25),
            ..Default::default()
        }
    }

    #[test]
    fn omitted_range_pre_roll_resets_the_checked_out_cache() {
        let dir = tempfile::tempdir().unwrap();
        let state = clip_state();
        let output = dir.path().join("mix.wav").display().to_string();
        for (pre_roll, expected_hit) in [
            (Some(0.001), false),
            (Some(0.001), true),
            (None, false),
            (Some(0.0), true),
        ] {
            let request = RangeRequest {
                pre_roll,
                ..excerpt()
            };
            let staged = stage_window(Some(output.clone()), request, None, &state, None).unwrap();
            assert_eq!(staged.cache.pre_roll_seconds(), pre_roll.unwrap_or(0.0));
            assert_eq!(
                staged.publish(false).unwrap().rendered.cache_hit,
                expected_hit
            );
        }
    }

    #[test]
    fn unsuccessful_competing_range_keeps_the_cached_selection() {
        use std::sync::{
            Arc,
            atomic::{AtomicBool, Ordering},
        };

        let dir = tempfile::tempdir().unwrap();
        let state = clip_state_from(&format!(
            "{SOURCE}\n@track Other\n  clip: line [1:2 - 2:1]\n"
        ));
        let request = |row| RangeRequest {
            tracks: Some(vec![row]),
            ..excerpt()
        };
        let prior = dir.path().join("first.wav").display().to_string();
        let first = || stage_window(Some(prior.clone()), request(0), None, &state, None).unwrap();
        assert!(!first().publish(false).unwrap().rendered.cache_hit);

        let blocked = dir.path().join("refused.wav");
        fs::create_dir(&blocked).unwrap();
        let cancelled = dir.path().join("cancelled.wav");
        let replacement = dir.path().join("second.wav");
        for (path, cancel_at_publish) in [(&blocked, false), (&cancelled, true)] {
            let cancel = Arc::new(AtomicBool::new(false));
            let staged = stage_window(
                Some(path.display().to_string()),
                request(1),
                None,
                &state,
                Some(Arc::clone(&cancel)),
            )
            .unwrap();
            assert_eq!(staged.rendered.tracks, [1]);
            assert!(!staged.rendered.cache_hit);
            cancel.store(cancel_at_publish, Ordering::Release);
            let error = staged.publish(false).unwrap_err();
            if cancel_at_publish {
                assert_eq!(error, oc_engine::render_cancel::CANCELLED_MESSAGE);
            } else {
                assert!(error.contains("refusing to replace non-file"), "{error}");
            }
            assert!(!path.is_file());
            assert!(first().publish(false).unwrap().rendered.cache_hit);
        }

        let second = stage_window(
            Some(replacement.display().to_string()),
            request(1),
            None,
            &state,
            None,
        )
        .unwrap();
        second.publish(false).unwrap();
        assert!(!first().publish(false).unwrap().rendered.cache_hit);
    }

    #[test]
    fn authored_range_reuses_a_stereo_prefix_after_full_prefix_admission_fails() {
        // Notes beyond the excerpt exercise the project snapshot admission
        // limits without requiring a large PCM render.
        let source = format!(
            r#"@project "Long score, short selection"
  tempo: 120
@preset low | source: builtin, plugin: "builtin.test_tone"
  params: {{frequency: 220, amplitude: 0.25}}
@preset high | source: builtin, plugin: "builtin.test_tone"
  params: {{frequency: 440, amplitude: 0.25}}
@clip later
  - line | preset: low
{}@track first
  @clip head_a [0q - 1q]
    - a | preset: low
      C4 q
  clip: later [2q - 34q]
@track second
  @clip head_b [0q - 1q]
    - b | preset: high
      C4 q
  clip: later [2q - 34q]
"#,
            "    C4 1/128q\n".repeat(4096),
        );
        let dir = tempfile::tempdir().unwrap();
        let state = clip_state_from(&source);
        let request = |row| RangeRequest {
            tracks: Some(vec![row]),
            float_wav: true,
            ..excerpt()
        };
        let output = dir.path().join("selection.wav").display().to_string();
        let render = |row, expected_hit| {
            let staged =
                stage_window(Some(output.clone()), request(row), None, &state, None).unwrap();
            assert!(staged.cache.has_bounded_range());
            assert!(staged.cache.fits_selection_cache());
            assert!(staged.samples.iter().any(|sample| sample.abs() > 0.01));
            let bits: Vec<_> = staged
                .samples
                .iter()
                .map(|sample| sample.to_bits())
                .collect();
            let published = staged.publish(false).unwrap();
            assert_eq!(published.rendered.tracks, [row]);
            assert_eq!(published.rendered.cache_hit, expected_hit);
            bits
        };
        let first = render(0, false);
        assert_eq!(render(0, true), first);
        let second = render(1, false);
        assert_ne!(second, first);
        assert_eq!(render(1, true), second);
        assert_eq!(render(0, false), first);
    }

    #[test]
    fn range_publication_rechecks_revision_and_epoch_after_encoding() {
        for rollback in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            let state = clip_state();
            let mix = dir.path().join("mix.wav");
            fs::write(&mix, b"old mix").unwrap();
            let request = RangeRequest {
                stems: true,
                ..excerpt()
            };
            let staged =
                stage_window(Some(mix.display().to_string()), request, None, &state, None).unwrap();
            let RangeOutput::Files(files) = &staged.output else {
                panic!("missing explicit output")
            };
            assert!(files.files.len() > 1);
            let evidence = staged.rendered.clip_evidence.as_ref().unwrap();
            assert!(evidence.output_sha256.is_some());
            assert_eq!(
                evidence.output_sha256,
                crate::project_data::content_sha256(&files.files[0].staged)
            );
            let mut targets = Vec::new();
            for file in &files.files {
                assert!(file.staged.is_file());
                assert!(sidecar_path(&file.staged).is_file());
                targets.extend([file.target.clone(), sidecar_path(&file.target)]);
            }
            assert_eq!(fs::read(&mix).unwrap(), b"old mix");
            for target in &targets {
                fs::write(target, b"newer output").unwrap();
            }
            // An open edit changes only the epoch. A rollback restores that
            // epoch but advances the revision. Neither can accept this render.
            let revision = state
                .begin_transaction("edit".into(), "test".into())
                .unwrap();
            state
                .lock_inner()
                .commit_clip(
                    Candidate::parse(SOURCE.replace("C4 q", "D4 q")).unwrap(),
                    UndoEdit::new("Edit", UndoScope::Project),
                    revision,
                    Some("test"),
                )
                .unwrap();
            if rollback {
                state.rollback_transaction().unwrap();
            }
            {
                let inner = state.lock_inner();
                assert_eq!(inner.revision != evidence.revision, rollback);
                assert_eq!(inner.content_epoch == evidence.content_epoch, rollback);
            }
            let error = staged.publish(false).unwrap_err();
            assert!(
                error.contains("project changed during rendering"),
                "{error}"
            );
            for target in &targets {
                assert_eq!(fs::read(target).unwrap(), b"newer output");
            }
            assert_eq!(fs::read_dir(dir.path()).unwrap().count(), targets.len());
            assert!(state.range_cache.lock().unwrap().is_none());
            assert_eq!(state.native_jobs.active(), 0);
        }
    }

    #[test]
    fn range_publication_cancellation_drops_scratch_audio_grid_and_handoff() {
        let state = clip_state();
        let staged = stage_window(None, excerpt(), None, &state, None).unwrap();
        let path = PathBuf::from(&staged.rendered.path);
        let published = path.with_extension("");
        assert!(path.is_file() && sidecar_path(&path).is_file());
        state.native_jobs.close_and_cancel();
        assert_eq!(
            staged.publish(true).unwrap_err(),
            oc_engine::render_cancel::CANCELLED_MESSAGE
        );
        assert!(!path.exists() && !sidecar_path(&path).exists());
        assert!(!published.exists() && !sidecar_path(&published).exists());
        assert!(!published.with_extension("wav.handoff").exists());
        assert_eq!(state.native_jobs.active(), 0);
    }
}
