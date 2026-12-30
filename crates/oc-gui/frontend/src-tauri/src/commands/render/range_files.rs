//! Explicit range outputs share one private staging directory on the target
//! volume. Scratch auditions already have their own reservation and publisher.

use std::fs;
use std::path::{Path, PathBuf};

use super::move_into_place;
use crate::project_ownership::{open_directory_handle, still_names_directory};
use crate::render_grid::sidecar_path;

pub(super) struct RangeFiles {
    directory: tempfile::TempDir,
    parent: PathBuf,
    canonical_parent: PathBuf,
    parent_handle: fs::File,
    directory_handle: fs::File,
    files: Vec<Output>,
}

struct Output {
    staged: PathBuf,
    target: PathBuf,
    backup: Option<PathBuf>,
    published: bool,
    grid: bool,
}

impl RangeFiles {
    pub(super) fn new(output: &Path, require_canonical_parent: bool) -> Result<Self, String> {
        let parent = output
            .parent()
            .filter(|path| !path.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));
        let canonical_parent = parent
            .canonicalize()
            .map_err(|error| format!("cannot verify the range output directory: {error}"))?;
        // A session already resolved the output against its workspace. A
        // newly redirected parent cannot inherit that admission.
        if require_canonical_parent && canonical_parent != parent {
            return Err("the range output directory changed before staging".into());
        }
        let parent_handle = open_directory_handle(&canonical_parent)
            .ok_or("cannot verify the range output directory")?;
        let directory = tempfile::Builder::new()
            .prefix(".oc-range-")
            .tempdir_in(&canonical_parent)
            .map_err(|error| format!("cannot stage '{}': {error}", output.display()))?;
        let Some(directory_handle) = open_directory_handle(directory.path()) else {
            let _ = directory.keep();
            return Err("cannot verify the staged range directory".into());
        };
        let files = Self {
            directory,
            parent: parent.to_owned(),
            canonical_parent,
            parent_handle,
            directory_handle,
            files: Vec::new(),
        };
        files.check()?;
        Ok(files)
    }

    pub(super) fn check(&self) -> Result<(), String> {
        if self.parent.canonicalize().ok().as_ref() == Some(&self.canonical_parent)
            && still_names_directory(&self.canonical_parent, &self.parent_handle)
            && still_names_directory(self.directory.path(), &self.directory_handle)
        {
            Ok(())
        } else {
            Err("the range output directory changed during rendering".into())
        }
    }

    pub(super) fn stage(&mut self, target: &Path) -> PathBuf {
        self.stage_file(target, true)
    }

    pub(super) fn stage_metadata(&mut self, target: &Path) -> PathBuf {
        self.stage_file(target, false)
    }

    fn stage_file(&mut self, target: &Path, grid: bool) -> PathBuf {
        let staged = self
            .directory
            .path()
            .join(format!("audio-{}", self.files.len()));
        self.files.push(Output {
            staged: staged.clone(),
            target: target.to_owned(),
            backup: None,
            published: false,
            grid,
        });
        staged
    }

    /// Only file metadata and renames run under the document lock. Install the
    /// master last so a failed stem cannot replace an existing mix.
    pub(super) fn publish(&mut self) -> Result<(), String> {
        self.check()?;
        for (index, file) in self.files.iter_mut().enumerate().rev() {
            if let Err(error) = file.install(index) {
                return Err(self.rollback(error));
            }
        }
        // Grids are best effort, as for an ordinary render. No grid moves
        // until every audio file has succeeded.
        for file in self.files.iter().filter(|file| file.grid) {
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

impl Drop for RangeFiles {
    fn drop(&mut self) {
        if !still_names_directory(&self.canonical_parent, &self.parent_handle)
            || !still_names_directory(self.directory.path(), &self.directory_handle)
        {
            self.directory.disable_cleanup(true);
        }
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
        let mut files = RangeFiles::new(&mix, false).unwrap();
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

    #[test]
    fn range_publication_preserves_a_replacement_output_directory() {
        let dir = tempfile::tempdir().unwrap();
        let output = dir.path().join("output");
        fs::create_dir(&output).unwrap();
        let mix = output.join("mix.wav");
        let mut files = RangeFiles::new(&mix, false).unwrap();
        fs::write(files.stage(&mix), b"first render").unwrap();
        let staged_name = files.directory.path().file_name().unwrap().to_owned();

        let original = dir.path().join("original");
        fs::rename(&output, &original).unwrap();
        fs::create_dir(&output).unwrap();
        fs::create_dir(output.join(&staged_name)).unwrap();
        fs::write(output.join(&staged_name).join("unrelated"), b"keep").unwrap();
        fs::write(&mix, b"second render").unwrap();

        assert!(files.publish().is_err());
        drop(files);
        assert_eq!(fs::read(&mix).unwrap(), b"second render");
        assert_eq!(
            fs::read(output.join(staged_name).join("unrelated")).unwrap(),
            b"keep"
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_session_refuses_an_output_directory_redirected_before_staging() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let selected = root.join("output");
        let redirected = root.join("redirected");
        fs::create_dir(&redirected).unwrap();
        std::os::unix::fs::symlink(&redirected, &selected).unwrap();
        let target = selected.join("mix.wav");
        assert!(RangeFiles::new(&target, true).is_err());
        assert_eq!(fs::read_dir(&redirected).unwrap().count(), 0);

        let mut desktop = RangeFiles::new(&target, false).unwrap();
        fs::write(desktop.stage(&target), b"desktop").unwrap();
        desktop.publish().unwrap();
        assert_eq!(fs::read(redirected.join("mix.wav")).unwrap(), b"desktop");
    }

    #[cfg(unix)]
    #[test]
    fn range_publication_refuses_a_symlink_without_following_it() {
        let dir = tempfile::tempdir().unwrap();
        let unrelated = dir.path().join("unrelated");
        let mix = dir.path().join("mix.wav");
        fs::write(&unrelated, b"keep").unwrap();
        std::os::unix::fs::symlink(&unrelated, &mix).unwrap();
        let mut files = RangeFiles::new(&mix, false).unwrap();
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
    fn edited_master_rechecks_source_deadlines_and_document_identity() {
        let dir = tempfile::tempdir().unwrap();
        let output = dir.path().join("prefix.wav").display().to_string();
        let source = r#"@ocp "0.1.0"
@project "Prefix"
  tempo: 120
@preset keys | source: builtin, plugin: "builtin.open_synth"
@clip line | length: 16q
  - voice | preset: keys
    @0 C4 q v=80
    @8 D4 q v=80
@clip detector | length: 16q
  - pulse | preset: keys, routes: [bus(key)]
    @0 C3 q v=70
@track Keys
  clip: line [0q - 16q]
@track Trigger
  clip: detector [0q - 16q]
@bus key | routes: [master.fx1.sidechain1]
@master
  effects:
    - compression: ratio=2:1
"#;
        let state = clip_state_from(source);
        let render = |state: &AppState| {
            let staged = stage_window(Some(output.clone()), excerpt(), None, state, None).unwrap();
            let samples = staged.samples.clone();
            (staged.publish(false).unwrap().rendered.cache_hit, samples)
        };
        let edit = |text: &str| {
            let clip = Candidate::parse(text.into())
                .unwrap()
                .into_prepared()
                .unwrap();
            let mut inner = state.lock_inner();
            inner.project = clip.score;
            inner.authored = Some(clip.document);
            inner.dsl_source = clip.source;
            inner.bump_revision();
        };
        let (hit, original) = render(&state);
        assert!(!hit && original.iter().any(|sample| *sample != 0.0));
        let late = source.replace("D4 q v=80", "D4 q v=30");
        edit(&late);
        let (hit, reused) = render(&state);
        assert!(hit);
        assert!(reused == original && render(&clip_state_from(&late)).1 == reused);
        let early = late.replace("C4 q v=80", "C4 q v=20");
        edit(&early);
        let (hit, changed) = render(&state);
        assert!(!hit);
        assert!(changed != original);
        assert!(render(&clip_state_from(&early)).1 == changed);
        let detector = early.replace("C3 q v=70", "C3 q v=30");
        edit(&detector);
        assert!(!render(&state).0);
        let mixer = detector.replace("ratio=2:1", "ratio=3:1");
        edit(&mixer);
        assert!(!render(&state).0);
        state.lock_inner().document_start += 1;
        assert!(!render(&state).0);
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
{}@clip head_a
  - a | preset: low
    @0 C4 q
@clip head_b
  - b | preset: high
    @0 C4 q
@track first
  clip: head_a [0q - 1q]
  clip: later [2q - 34q]
@track second
  clip: head_b [0q - 1q]
  clip: later [2q - 34q]
"#,
            (0..4096)
                .map(|index| format!("    @{index}/128q C4 1/128q\n"))
                .collect::<String>(),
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
    fn synchronized_range_manifest_qualifies_full_graph_wavs_and_row_attribution() {
        use crate::render_clock::{self, AttributionLimit, RenderTap, RenderValidity};

        let source = r#"@project
  tempo: 120
@preset tone | source: builtin, plugin: "builtin.test_tone"
  params: {frequency: 220, amplitude: 0.22}
@preset key | source: builtin, plugin: "builtin.test_tone"
  params: {frequency: 110, amplitude: 0.5}
@bus sum
  effects:
    - duck | compression: threshold=-40dB, ratio=10:1, attack=0.1ms, release=50ms, knee=0dB, makeup=0dB, mix=100%
    - delay: time_l=150ms, time_r=180ms, feedback=35%, mix=30%
@clip sustained
  - lead | preset: tone, routes: [sum]
    @0 A4 q
  - bass | preset: tone, routes: [sum]
    @0 D3 q

@clip trigger
  - kick | preset: key, routes: [bus(sum).fx(duck).sidechain1: 100%]
    @0 D3 q

@clip muted_note
  - voice | preset: tone
    @0 C4 q

@clip outside_note
  - voice | preset: tone
    @0 E4 q

@track child
  clip: sustained [0 - 1q]
@track detector
  clip: trigger [0 - 1q]
@track absent
@track muted | mute
  clip: muted_note [0 - 1q]
@track outside
  clip: outside_note [2q - 3q]
"#;
        let dir = tempfile::tempdir().unwrap();
        let render = |name: &str, source: &str| {
            let state = clip_state_from(source);
            state.lock_inner().audio.sample_rate = 48_000;
            let request = RangeRequest {
                start_s: Some(0.05),
                end_s: Some(0.75),
                stems: true,
                float_wav: true,
                ..Default::default()
            };
            let path = dir.path().join(name);
            let captured = stage_window(
                Some(path.display().to_string()),
                request,
                None,
                &state,
                None,
            )
            .unwrap()
            .publish(false)
            .unwrap()
            .rendered;
            let manifest = render_clock::read_manifest(
                Path::new(captured.manifest_path.as_ref().unwrap()),
                captured.manifest_sha256.as_ref().unwrap(),
            )
            .unwrap();
            (path, manifest, captured.manifest_sha256.unwrap())
        };
        let (path, manifest, digest) = render("capture.wav", source);
        assert_eq!(manifest.context.requested.start_frame, 2400);
        assert_eq!(manifest.context.requested.end_frame_exclusive, 36000);
        assert_eq!(manifest.context.realized, manifest.context.requested);
        assert_eq!(manifest.context.sample_rate, 48_000);
        assert_eq!(manifest.context.warmup_frames, 2400);
        assert!(manifest.context.timing.tail_frames > 0);
        let [mix, child, detector, absent, muted, silent] = manifest.artifacts.as_slice() else {
            panic!("expected a mix and all five authored row identities");
        };
        assert_eq!(mix.source.tap, RenderTap::MasterOutput);
        assert_eq!(child.source.track_index, Some(0));
        assert_ne!(child.source.owner_id, detector.source.owner_id);
        assert_eq!(child.source.outputs.len(), 2);
        assert_ne!(
            child.source.outputs[0].instrument_id,
            child.source.outputs[1].instrument_id
        );
        assert!(
            child
                .source
                .attribution_limits
                .contains(&AttributionLimit::BusOrSend)
        );
        assert!(
            child
                .source
                .attribution_limits
                .contains(&AttributionLimit::MultipleOutputs)
        );
        assert!(
            detector
                .source
                .attribution_limits
                .contains(&AttributionLimit::DetectorFeed)
        );
        assert_eq!(absent.source.validity, RenderValidity::Absent);
        assert_eq!(muted.source.validity, RenderValidity::Muted);
        assert_eq!(silent.source.validity, RenderValidity::Silent);
        assert!(absent.file.is_none() && muted.file.is_none());
        for artifact in &manifest.artifacts {
            assert!(!artifact.source.mix_sum_member);
            let Some(file) = artifact.file.as_ref() else {
                continue;
            };
            let wav = dir.path().join(file);
            let clock = render_clock::read(&wav).unwrap();
            assert_eq!(clock, manifest.clock_for(artifact).unwrap());
            render_clock::open_verified(&wav, &clock, None).unwrap();
            let reader = hound::WavReader::open(wav).unwrap();
            assert_eq!(reader.spec().sample_format, hound::SampleFormat::Float);
            assert_eq!(reader.spec().sample_rate, 48_000);
            assert_eq!(reader.spec().channels, 2);
            assert_eq!(reader.duration(), 33_600);
        }
        // Retention must carry the same evidence through the session boundary.
        let root = tempfile::tempdir().unwrap();
        let store = crate::ai::sessions::Store::new(root.path().join("sessions"));
        let session = || store.create(None, None, Some("Capture"), None).unwrap().id;
        let id = session();
        let workspace = dir.path().canonicalize().unwrap();
        let retain = |hash: &str| {
            store.retain_render_set(
                &id,
                &workspace,
                &workspace.join("capture.wav"),
                hash,
                &std::sync::atomic::AtomicBool::new(false),
            )
        };
        assert!(retain(&"0".repeat(64)).is_err());
        let result = retain(&digest).unwrap();
        assert_eq!(result["retention_limited"], false);
        for track in [2, 3] {
            let row = &result["retention_manifest"][track + 1usize];
            assert_eq!(row["track_index"], track);
            assert_eq!(row["status"], "tap_unavailable");
        }
        let retained = result["retained_sources"].as_array().unwrap();
        assert_eq!(retained.len(), 3);
        let other_session = session();
        for (row, entry) in retained.iter().zip([child, detector, silent]) {
            let key = row["source_render"].as_str().unwrap();
            let saved = store.terminal_render(&id, key).unwrap();
            assert!(store.terminal_render(&other_session, key).is_err());
            let clock = render_clock::read(&saved).unwrap();
            assert_eq!(clock, manifest.clock_for(entry).unwrap());
            render_clock::open_verified(&saved, &clock, None).unwrap();
        }
        let without_key = source.replace(
            "    @0 D3 q\n\n@clip muted_note",
            "    @0 rest q\n\n@clip muted_note",
        );
        let (other, _, _) = render("key-suppressed.wav", &without_key);
        let read = |path| {
            hound::WavReader::open(path)
                .unwrap()
                .into_samples::<f32>()
                .collect::<Result<Vec<_>, _>>()
                .unwrap()
        };
        let energy = |samples: &[f32]| samples.iter().map(|value| value * value).sum::<f32>();
        let mix = read(&path);
        let no_detector = read(&other);
        assert!(energy(&mix[10_000..30_000]) < 0.5 * energy(&no_detector[10_000..30_000]));
        // The note ends at .5 s and the captured range starts at .05 s.
        assert!(energy(&mix[48_000..57_600]) > 1e-6);

        let clock = render_clock::read(&path).unwrap();
        let mut bytes = fs::read(&path).unwrap();
        *bytes.last_mut().unwrap() ^= 1;
        fs::write(&path, bytes).unwrap();
        assert!(render_clock::open_verified(&path, &clock, None).is_err());
    }

    #[test]
    fn exact_revision_comparison_uses_loaded_sample_bytes_and_tap_dependencies() {
        use crate::agent_tools::audio_analysis::dispatch_retained;
        use crate::render_clock;
        use crate::state::{UndoEdit, UndoScope};
        use crate::tool_registry::ToolId;
        use serde_json::{Value, json};
        use std::sync::atomic::AtomicBool;

        let dir = tempfile::tempdir().unwrap();
        let workspace = dir.path().canonicalize().unwrap();
        let state = AppState::new();
        let write_sample = |name: &str, frequency: f32| {
            let samples: Vec<_> = (0..4_000)
                .flat_map(|frame| {
                    let value =
                        (frame as f32 * frequency * std::f32::consts::TAU / 8_000.0).sin() * 0.2;
                    [value, value]
                })
                .collect();
            oc_engine::wav::write_stereo_f32_wav(workspace.join(name), &samples, 8_000).unwrap();
        };
        let write_host_state = |gain: f64| {
            let bytes = oc_host::encode_plugin_state(
                oc_host::PluginFormat::Vst3,
                "test.fake.effect",
                &gain.to_le_bytes(),
            );
            fs::write(workspace.join("insert.bin"), bytes).unwrap();
        };
        write_sample("lead.wav", 440.0);
        write_sample("key.wav", 110.0);
        write_sample("other.wav", 330.0);
        write_sample("alternate.wav", 555.0);
        write_host_state(0.125);
        let source = r#"@project "Clock evidence"
  tempo: 120
@bus room
  effects:
    - duck | compression: threshold=-40dB, ratio=10:1, attack=0.1ms, release=50ms, knee=0dB, makeup=0dB, mix=100%
@bus other_bus
  effects:
    - plugin("vst3.test.fake.effect"): vst3_state_file="insert.bin"
@clip lead | sample: "lead.wav", routes: [room]
@clip key | sample: "key.wav", routes: [bus(room).fx(duck).sidechain1]
@clip other | sample: "other.wav", routes: [other_bus]
@track Lead
  clip: lead [0q - 1q]
@track Key
  clip: key [0q - 1q]
@track Other
  clip: other [0q - 1q]
"#;
        {
            let mut inner = state.lock_inner();
            inner.audio.set_automatic_preload(false);
            inner.audio.sample_rate = 8_000;
            let project_file = workspace.join("Clock.ocp");
            fs::write(&project_file, source).unwrap();
            crate::commands::install_clip_project(
                &mut inner,
                project_file,
                Candidate::parse(source.into()).unwrap(),
                false,
            )
            .unwrap();
        }
        let publish = |source: &str| {
            let mut inner = state.lock_inner();
            let next =
                Candidate::parse_edit(source.to_owned(), &inner.authored.as_ref().unwrap().project)
                    .unwrap();
            let revision = inner.revision;
            inner
                .commit_clip(
                    next,
                    UndoEdit::new("Clock edit", UndoScope::Project),
                    revision,
                    None,
                )
                .unwrap()
                .unwrap();
        };
        let store = crate::ai::sessions::Store::new(workspace.join("sessions"));
        let session = store
            .create(None, None, Some("Clock proof"), None)
            .unwrap()
            .id;
        let cancel = AtomicBool::new(false);
        let render = |name: &str| {
            let path = workspace.join(name);
            let request = RangeRequest {
                start_s: Some(0.075),
                end_s: Some(0.475),
                stems: true,
                float_wav: true,
                capture_buses: vec!["room".into(), "other_bus".into()],
                capture_detectors: vec!["bus(room).fx1.sidechain1".into()],
                ..Default::default()
            };
            let rendered = stage_window(
                Some(path.display().to_string()),
                request,
                None,
                &state,
                None,
            )
            .unwrap()
            .publish(false)
            .unwrap()
            .rendered;
            let retained = store
                .retain_render_set(
                    &session,
                    &workspace,
                    &path,
                    rendered.manifest_sha256.as_deref().unwrap(),
                    &cancel,
                )
                .unwrap();
            let id = render_clock::read(&path).unwrap().context.capture_id;
            (id, retained)
        };
        let item = |retained: &Value, select: &str| -> std::path::PathBuf {
            let source = if select == "master" {
                retained
            } else {
                retained["retained_sources"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .find(|source| {
                        source["bus"] == select
                            || source["detector"] == select
                            || (select == "lead" && source["track_index"] == 0)
                    })
                    .unwrap()
            };
            store
                .terminal_render(&session, source["native_reference"].as_str().unwrap())
                .unwrap()
        };
        let compare = |before: &(String, Value), after: &(String, Value), tap| {
            dispatch_retained(
                ToolId::AudioCompare,
                &json!({
                    "reference": item(&before.1, tap), "candidate": item(&after.1, tap),
                    "alignment": "project_clock", "revision_pair": [&before.0, &after.0],
                }),
                &cancel,
            )
        };
        let first = render("first.wav");
        let lead_edit = source.replace(
            r#"sample: "lead.wav","#,
            r#"sample: "lead.wav", vol: -6dB,"#,
        );
        write_sample("other.wav", 277.0);
        write_host_state(0.25);
        publish(&lead_edit);
        let second = render("second.wav");
        let report = compare(&first, &second, "room").unwrap();
        assert_eq!(report["alignment"]["applied_shift_samples"], 0);
        assert_eq!(
            report["project_clock"]["reference"]["dependencies"]["media"]
                .as_array()
                .unwrap()
                .len(),
            2,
        );
        assert_eq!(
            report["project_clock"]["dependency_changes"]["added_media"],
            json!([])
        );
        assert!(
            report["project_clock"]["reference"]["output_sha256"]
                != report["project_clock"]["candidate"]["output_sha256"]
        );
        let supported = compare(&first, &second, "lead").unwrap();
        assert_eq!(
            supported["project_clock"]["reference"]["dependencies"]["media"]
                .as_array()
                .unwrap()
                .len(),
            1,
        );
        for tap in ["master", "other_bus"] {
            let refused = compare(&first, &second, tap).unwrap_err();
            assert_eq!(
                refused.kind(),
                Some("project_clock_dependencies_unverified")
            );
            assert!(refused.to_string().contains("hosted_insert"));
            assert!(!refused.to_string().contains("insert.bin"));
        }

        // The same number of bytes behind an unchanged locator is an
        // uncontrolled change, including when the locator supplies a key.
        write_sample("key.wav", 220.0);
        let clip_note = format!("{lead_edit}\n// New committed revision\n");
        publish(&clip_note);
        let changed_key = render("changed-key.wav");
        for tap in ["room", "bus(room).fx1.sidechain1"] {
            let refused = compare(&second, &changed_key, tap).unwrap_err();
            assert_eq!(refused.kind(), Some("project_clock_media_changed"));
            assert!(!refused.to_string().contains("key.wav"));
        }
        assert!(compare(&second, &changed_key, "lead").is_ok());

        // A new authored resource reference belongs to the requested edit.
        let swapped = clip_note.replace("key.wav", "alternate.wav");
        publish(&swapped);
        let alternate = render("alternate-key.wav");
        let report = compare(&changed_key, &alternate, "room").unwrap();
        let changes = &report["project_clock"]["dependency_changes"];
        assert_eq!(changes["added_media"].as_array().unwrap().len(), 1);
        assert_eq!(changes["removed_media"].as_array().unwrap().len(), 1);
        let retained_wav = item(&alternate.1, "room");
        let mut clock = render_clock::read(&retained_wav).unwrap();
        clock.dependencies.as_mut().unwrap().media.clear();
        render_clock::write(&render_clock::sidecar_path(&retained_wav), &clock).unwrap();
        let error = dispatch_retained(
            ToolId::AudioCompare,
            &json!({
                "reference": item(&changed_key.1, "room"), "candidate": retained_wav,
                "alignment": "project_clock", "revision_pair": [&changed_key.0, &alternate.0],
            }),
            &cancel,
        )
        .unwrap_err();
        assert_eq!(error.kind(), Some("project_clock_metadata"));
    }

    #[test]
    fn synchronized_detector_captures_the_actual_sum_and_rejects_duplicate_aliases() {
        use crate::render_clock::{self, RenderTap};
        let state = clip_state_from(
            r#"@project
  tempo: 120
@preset tone | source: builtin, plugin: "builtin.test_tone"
  params: {frequency: 220, amplitude: 0.22}
@bus key | routes: [bus(room).fx1.sidechain1: 50%]
@bus aux | routes: [bus(room).fx(duck).sidechain1: 25%]
@bus room
  effects:
    - duck | compression: threshold=-40dB, ratio=10:1, attack=0.1ms, release=50ms, knee=0dB, makeup=0dB, mix=100%
@clip line
  - lead | preset: tone, routes: [room]
    @0 A4 q
  - kick | preset: tone, routes: [key]
    @0 C4 q
  - clap | preset: tone, routes: [aux]
    @0.25 D4 q
@track notes
  clip: line [0 - 1q]
"#,
        );
        state.lock_inner().audio.sample_rate = 48_000;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("mix.wav").display().to_string();
        let address = "bus(room).fx1.sidechain1";
        let request = RangeRequest {
            stems: true,
            float_wav: true,
            capture_buses: vec!["key".into(), "aux".into()],
            capture_detectors: vec![address.into()],
            ..excerpt()
        };
        let mut duplicate = request.clone();
        duplicate
            .capture_detectors
            .push("bus(room).fx(duck).sidechain1".into());
        let error = stage_window(Some(path.clone()), duplicate, None, &state, None)
            .err()
            .unwrap();
        assert!(error.contains("requested twice"), "{error}");
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 0);
        let mix = stage_window(Some(path), request, None, &state, None)
            .unwrap()
            .publish(false)
            .unwrap()
            .rendered;
        let [key, aux, detector] = mix.signal_stems.as_slice() else {
            panic!("missing synchronized tap")
        };
        let clock = render_clock::read(Path::new(&detector.path)).unwrap();
        assert_eq!(
            clock.context,
            render_clock::read(Path::new(&key.path)).unwrap().context
        );
        assert_eq!(clock.source.tap, RenderTap::DetectorInput);
        assert_eq!(clock.source.detector.as_deref(), Some(address));
        assert!(clock.source.owner_id.is_some());
        let read = |path: &str| {
            hound::WavReader::open(path)
                .unwrap()
                .into_samples::<f32>()
                .map(Result::unwrap)
                .collect::<Vec<_>>()
        };
        let a = read(&key.path);
        let b = read(&aux.path);
        let sum = read(&detector.path);
        assert_eq!(sum.len(), 24_000);
        assert_eq!(a.len(), sum.len());
        assert_eq!(b.len(), sum.len());
        assert!(a[..10_000].iter().any(|v| v.abs() > 0.01));
        assert!(b[14_000..].iter().any(|v| v.abs() > 0.01));
        for ((x, y), z) in a.iter().zip(&b).zip(&sum) {
            assert!((x * 0.5 + y * 0.25 - z).abs() < 1e-5, "{x} {y} {z}");
        }
    }

    #[test]
    fn synchronized_stages_compare_retained_musical_intervals_after_clock_edits() {
        use crate::agent_tools::audio_analysis::dispatch_retained;
        use crate::render_clock::{self, RenderTap};
        use crate::state::{UndoEdit, UndoScope};
        use crate::tool_registry::ToolId;
        use serde_json::{Value, json};
        use std::sync::atomic::AtomicBool;

        let source = r#"@project "Stage clocks"
  tempo: 120
  time_signature: 4/4
@preset tone | source: builtin, plugin: "builtin.test_tone"
  params: {frequency: 220, amplitude: 0.22}
@bus key | routes: [bus(room).fx(duck).sidechain1: 50%]
@bus room | vol: -3dB
  effects:
    - limit | limiter: lookahead=10ms
    - duck | compression: threshold=-40dB, ratio=10:1, attack=0.1ms, release=50ms, knee=0dB, makeup=0dB, mix=100%
@clip line
  - voice | preset: tone, routes: [room]
    @0 A4 w
@clip pulse
  - voice | preset: tone, routes: [key]
    @0 C4 w
@track first
  clip: line [0 - 4q], name: lead
@track second
  clip: line [0 - 4q], name: double
@track sidechain
  clip: pulse [0 - 4q]
"#;
        let state = clip_state_from(source);
        state.lock_inner().audio.sample_rate = 8_000;
        let dir = tempfile::tempdir().unwrap();
        let workspace = dir.path().canonicalize().unwrap();
        let store = crate::ai::sessions::Store::new(workspace.join("sessions"));
        let session = store.create(None, None, Some("Stages"), None).unwrap().id;
        let cancel = AtomicBool::new(false);
        let source_tap = "placement(lead).instrument(voice).out(main).tap(source)";
        let prefix = "bus(room).tap(fx1)";
        let detector = "bus(room).fx(duck).sidechain1";
        let request = RangeRequest {
            start_s: Some(0.125),
            end_s: Some(2.25),
            stems: true,
            float_wav: true,
            capture_buses: vec!["room".into(), "key".into()],
            capture_detectors: vec![detector.into()],
            capture_stages: vec![
                source_tap.into(),
                "bus(room).tap(source)".into(),
                prefix.into(),
            ],
            ..Default::default()
        };
        let render = |name: &str, request: RangeRequest| {
            let path = workspace.join(name);
            stage_window(
                Some(path.display().to_string()),
                request,
                None,
                &state,
                None,
            )
            .unwrap()
            .publish(false)
            .unwrap()
            .rendered
        };
        let read = |path: &str| {
            hound::WavReader::open(path)
                .unwrap()
                .into_samples::<f32>()
                .map(Result::unwrap)
                .collect::<Vec<_>>()
        };
        let first = render("first.wav", request.clone());
        let baseline = render(
            "baseline.wav",
            RangeRequest {
                capture_stages: Vec::new(),
                ..request.clone()
            },
        );
        assert_eq!(read(&first.path), read(&baseline.path));
        let [room, key, key_sum, voice, room_input, after_limiter] = first.signal_stems.as_slice()
        else {
            panic!("missing requested taps");
        };
        for (actual, expected) in [room, key, key_sum].into_iter().zip(&baseline.signal_stems) {
            assert_eq!(read(&actual.path), read(&expected.path));
        }
        assert_eq!(after_limiter.tap, RenderTap::InsertStage);
        assert_eq!(after_limiter.target, prefix);
        let voice_pcm = read(&voice.path);
        let raw_room = read(&room_input.path);
        let processed_room = read(&room.path);
        let key_pcm = read(&key.path);
        let detector_pcm = read(&key_sum.path);
        assert!(voice_pcm.iter().any(|sample| sample.abs() > 0.05));
        assert!(
            processed_room
                .iter()
                .zip(&raw_room)
                .any(|(a, b)| (a - b).abs() > 0.1)
        );
        for (one, sum) in voice_pcm.iter().zip(&raw_room) {
            let expected = one * 2.0 * std::f32::consts::FRAC_1_SQRT_2;
            assert!((expected - sum).abs() < 1e-6, "{expected} != {sum}");
        }
        for (key, sum) in key_pcm.iter().zip(detector_pcm) {
            assert!((key * 0.5 - sum).abs() < 1e-6);
        }
        let stage_clock = render_clock::read(Path::new(&after_limiter.path)).unwrap();
        assert!(stage_clock.source.stage.unwrap().tap_trim_frames.unwrap() >= 80);

        let keep = |result: &super::super::RangeRenderResult| {
            let path = Path::new(&result.path);
            let retained = store
                .retain_render_set(
                    &session,
                    &workspace,
                    path,
                    result.manifest_sha256.as_deref().unwrap(),
                    &cancel,
                )
                .unwrap();
            let id = render_clock::read(path).unwrap().context.capture_id;
            (id, retained)
        };
        let item = |retained: &Value| {
            let stage = retained["retained_sources"]
                .as_array()
                .unwrap()
                .iter()
                .find(|source| source["stage"]["selector"] == prefix)
                .unwrap();
            store
                .terminal_render(&session, stage["native_reference"].as_str().unwrap())
                .unwrap()
        };
        let compare = |before: &(String, Value), after: &(String, Value), musical: Option<&str>| {
            let mut args = json!({
                "reference": item(&before.1), "candidate": item(&after.1),
                "alignment": "project_clock", "revision_pair": [&before.0, &after.0],
            });
            if let Some(musical) = musical {
                args["musical_range"] = json!(musical);
            }
            dispatch_retained(ToolId::AudioCompare, &args, &cancel)
        };
        let publish = |source: &str| {
            let mut inner = state.lock_inner();
            let next =
                Candidate::parse_edit(source.to_owned(), &inner.authored.as_ref().unwrap().project)
                    .unwrap();
            let revision = inner.revision;
            inner
                .commit_clip(
                    next,
                    UndoEdit::new("Stage edit", UndoScope::Project),
                    revision,
                    None,
                )
                .unwrap()
                .unwrap();
        };
        let first = keep(&first);
        let latency = source.replace("lookahead=10ms", "lookahead=18ms");
        publish(&latency);
        let second = keep(&render("latency.wav", request.clone()));
        assert_eq!(
            compare(&first, &second, None).unwrap_err().kind(),
            Some("project_clock_context_mismatch")
        );
        let changed_meter = latency
            .replace("tempo: 120", "tempo: 150")
            .replace("4/4", "3/4");
        publish(&changed_meter);
        let third = keep(&render("musical.wav", request));
        assert_eq!(
            compare(&first, &third, None).unwrap_err().kind(),
            Some("project_clock_grid_mismatch")
        );
        let report = compare(&first, &third, Some("project.range(1:2,2:1)")).unwrap();
        assert_eq!(report["comparison_mode"], "musical_range");
        assert_eq!(report["applied_shift_samples"], 0);
        assert!(report.get("alignment").is_none());
        assert!(report.get("score").is_none());
        let left = &report["musical_range"]["reference"];
        let right = &report["musical_range"]["candidate"];
        assert_eq!(
            left["project_span"],
            json!({"start_frame":4000,"end_frame_exclusive":16000})
        );
        assert_eq!(
            right["project_span"],
            json!({"start_frame":3200,"end_frame_exclusive":9600})
        );
        assert_eq!(
            left["file_span"],
            json!({"start_frame":3000,"end_frame_exclusive":15000})
        );
        assert_eq!(
            right["file_span"],
            json!({"start_frame":2200,"end_frame_exclusive":8600})
        );
        for receipt in [&first.1["clock"], &left["context"], &right["context"]] {
            assert!(receipt["musical_clock_sha256"].is_string());
            assert!(receipt.get("musical_grid").is_none());
        }
        assert_eq!(left["duration_s"], 1.5);
        assert_eq!(right["duration_s"], 0.8);
        assert_ne!(
            left["source"]["stage"]["tap_trim_frames"],
            right["source"]["stage"]["tap_trim_frames"]
        );
        assert!(left["level"]["integrated_lufs"].is_number());
        assert!(right["level"]["integrated_lufs"].is_number());
        for (selector, kind) in [
            ("project.range(1:1,2:1)", "project_clock_musical_coverage"),
            ("project.range(0s,1s)", "project_clock_musical_range"),
        ] {
            assert_eq!(
                compare(&first, &third, Some(selector)).unwrap_err().kind(),
                Some(kind)
            );
        }
    }

    #[test]
    fn synchronized_bus_and_single_return_resolve_the_same_authored_fader() {
        use crate::render_clock::{self, RenderTap};
        let state = clip_state_from(
            r#"@project
  tempo: 120
  export: {container: wav, sample_rate: 48000}
@preset tone | source: builtin, plugin: "builtin.test_tone"
  params: {frequency: 220, amplitude: 0.22}
@bus room | vol: -6dB, routes: [clean: {tap: pre_fx}, fx: {tap: pre}, master]
  effects:
    - limiter: lookahead=10ms
    - gain: factor=0.5
@bus clean
@bus fx
@clip line
  - lead | preset: tone, routes: [room]
    @0 A4 q
@track notes
  clip: line [0 - 1q]
"#,
        );
        state.lock_inner().audio.sample_rate = 44_100;
        let dir = tempfile::tempdir().unwrap();
        let path = |name: &str| dir.path().join(name).display().to_string();
        let request = RangeRequest {
            stems: true,
            float_wav: true,
            capture_buses: vec!["fx".into(), "room".into(), "clean".into()],
            ..excerpt()
        };
        for rejected in [
            RangeRequest {
                stems: false,
                ..request.clone()
            },
            RangeRequest {
                tracks: Some(vec![0]),
                ..request.clone()
            },
            RangeRequest {
                capture_buses: vec!["missing".into()],
                ..request.clone()
            },
            RangeRequest {
                capture_buses: vec!["room".into(), "room".into()],
                ..request.clone()
            },
        ] {
            assert!(stage_window(Some(path("invalid.wav")), rejected, None, &state, None).is_err());
            assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 0);
        }
        let mix = stage_window(Some(path("mix.wav")), request, None, &state, None)
            .unwrap()
            .publish(false)
            .unwrap()
            .rendered;
        let manifest = render_clock::read_manifest(
            Path::new(mix.manifest_path.as_ref().unwrap()),
            mix.manifest_sha256.as_ref().unwrap(),
        )
        .unwrap();
        assert_eq!(mix.signal_stems.len(), 3);
        let samples = |path: &str| {
            hound::WavReader::open(path)
                .unwrap()
                .into_samples::<f32>()
                .map(Result::unwrap)
                .collect::<Vec<_>>()
        };
        let mut stems = Vec::new();
        for (stem, expected) in mix.signal_stems.iter().zip(["fx", "room", "clean"]) {
            assert_eq!(stem.target, expected);
            let clock = render_clock::read(Path::new(&stem.path)).unwrap();
            assert_eq!(clock.context, manifest.context);
            assert_eq!(clock.source.tap, RenderTap::BusOutput);
            assert_eq!(clock.source.bus.as_deref(), Some(expected));
            assert!(clock.source.owner_id.is_some());
            stems.push(samples(&stem.path));
        }
        let [fx, room, clean] = stems.as_slice() else {
            unreachable!()
        };
        assert!(clean.iter().any(|v| v.abs() > 0.01));
        for ((&dry, &wet), &out) in clean.iter().zip(fx).zip(room) {
            assert!((wet - dry * 0.5).abs() < 1e-5);
            assert!((out - wet * 10f32.powf(-6.0 / 20.0)).abs() < 1e-5);
        }
        let single = stage_window(
            Some(path("return.wav")),
            RangeRequest {
                float_wav: true,
                ..excerpt()
            },
            Some("room"),
            &state,
            None,
        )
        .unwrap()
        .publish(false)
        .unwrap()
        .rendered;
        assert_eq!(single.bus.as_deref(), Some("room"));
        assert_eq!(single.sample_rate, 48_000);
        assert!(single.signal_stems.is_empty() && single.stems.is_empty());
        assert!(single.manifest_path.is_none());
        let actual = samples(&single.path);
        assert_eq!(actual.len(), room.len());
        let first = actual.iter().zip(room).position(|(a, b)| a != b);
        assert_eq!(
            first, None,
            "single bus output differs from its simultaneous tap"
        );
    }

    #[test]
    fn authored_clap_preparation_owns_only_the_selected_performance() {
        oc_host::application_main::ApplicationMainExecutor::ensure_test_executor()
            .expect("test application executor");
        let state = clip_state_from(
            r#"@project
  tempo: 120
@preset p | source: clap, plugin: "test.fixture.clap.silent"
@clip c
  - voice | preset: p
    @0 C4 q
@track A
  clip: c [0 - 1]
@track B
  clip: c [0 - 1]"#,
        );
        let request = RangeRequest {
            tracks: Some(vec![0]),
            ..excerpt()
        };
        let prepared = super::super::fork_offline_plugin_instances_with_cancel(
            &state,
            Default::default(),
            None,
            super::super::OfflinePurpose::Window {
                request: &request,
                filter: None,
                reuse_master: false,
                synchronized: false,
            },
        )
        .unwrap();
        let track = &prepared.project.as_ref().unwrap().tracks[0];
        assert_eq!(prepared.instances.len(), 1);
        assert!(
            prepared
                .instances
                .contains_key(track.preset.as_ref().unwrap())
        );
        drop(prepared);
        let all = super::super::fork_offline_plugin_instances(&state).unwrap();
        assert_eq!(all.instances.len(), 2);
        assert!(state.lock_inner().plugin_instances.is_empty());
    }

    #[test]
    fn insert_taps_exclude_downstream_gain_and_keep_the_detector() {
        use super::super::{RangeFilter, stage_window_filtered};
        use oc_dsl::authored::lowering::contributions::{OutputTap, TapPoint};

        let source = r#"@project
  tempo: 120
  export: {container: wav, sample_rate: 48000}
@preset p | source: builtin, plugin: "builtin.test_tone"
  params: {frequency: 220, amplitude: 0.1}
  effects:
    - gain: factor=0.5
    - compression: threshold=-40dB, ratio=10:1, attack=0.1ms, release=50ms, knee=0dB, makeup=0dB, mix=100%
@preset drum | source: builtin, plugin: "builtin.test_tone"
  params: {frequency: 110, amplitude: 0.5}
@bus room | vol: -6dB
  effects:
    - gain: factor=0.25
@clip line
  - part | preset: p, routes: [room], pan: 0.25, vol: -6dB
    @0 C4 q mf
@clip key
  - beat | preset: drum, routes: [clip(line).part.out(main).fx2.sidechain1]
    @0 D4 q mf
@track notes
  clip: line [0 - 1]
@track kick
  clip: key [0 - 1]"#;
        let capture = |state: &AppState, point, bus: Option<&str>| {
            let filter = RangeFilter {
                tap: Some(OutputTap { point, port: None }),
                ..Default::default()
            };
            let request = RangeRequest {
                tracks: bus.is_none().then(|| vec![0]),
                float_wav: true,
                ..excerpt()
            };
            let mut staged =
                stage_window_filtered(None, request, Some(&filter), bus, state, None, false)
                    .unwrap();
            assert_eq!(staged.rendered.sample_rate, 48_000);
            assert_eq!(staged.rendered.frames, 12_000);
            assert!(!staged.rendered.cache_hit);
            std::mem::take(&mut staged.samples)
        };
        let state = clip_state_from(source);
        state.lock_inner().audio.sample_rate = 44_100;
        let dry = capture(&state, TapPoint::Source, None);
        let gain = capture(&state, TapPoint::AfterInsert(1.try_into().unwrap()), None);
        assert!(dry.iter().any(|s| s.abs() > 0.01));
        assert!(dry.iter().zip(&gain).all(|(a, b)| *a * 0.5 == *b));
        let wet = capture(&state, TapPoint::PostFx, None);
        let energy = |pcm: &[f32]| pcm[2400..].iter().map(|s| s * s).sum::<f32>();
        assert!(energy(&wet) > 0.0 && energy(&wet) < energy(&gain) * 0.1);
        let no_key = clip_state_from(&source.replace("amplitude: 0.5", "amplitude: 0.00001"));
        let unaffected = capture(&no_key, TapPoint::PostFx, None);
        assert!(unaffected == gain);
        let input = capture(&state, TapPoint::Source, Some("room"));
        let output = capture(&state, TapPoint::PostFx, Some("room"));
        assert!(energy(&input) > 0.0);
        assert!(input.iter().zip(&output).all(|(a, b)| *a * 0.25 == *b));
    }

    #[test]
    fn cancelled_range_drops_staged_audio_and_manifest_before_publication() {
        use std::sync::{
            Arc,
            atomic::{AtomicBool, Ordering},
        };

        for cancel_before_checkpoint in [true, false] {
            let dir = tempfile::tempdir().unwrap();
            let state = clip_state();
            let mix = dir.path().join("mix.wav");
            fs::write(&mix, b"existing mix").unwrap();
            let token = Arc::new(AtomicBool::new(false));
            let staged = stage_window(
                Some(mix.display().to_string()),
                RangeRequest {
                    stems: true,
                    float_wav: true,
                    ..excerpt()
                },
                None,
                &state,
                Some(token.clone()),
            )
            .unwrap();
            let RangeOutput::Files(files) = &staged.output else {
                panic!("missing explicit output");
            };
            let staging = files.directory.path().to_owned();
            let manifest = crate::render_clock::manifest_path(&mix);
            assert!(staged.rendered.manifest_sha256.is_some());
            if cancel_before_checkpoint {
                token.store(true, Ordering::Release);
            }
            let check = |_: &crate::state::AppStateInner| {
                assert!(!cancel_before_checkpoint);
                token.store(true, Ordering::Release);
                Err(oc_engine::render_cancel::CANCELLED_MESSAGE.into())
            };
            assert_eq!(
                staged.publish_checked(false, Some(&check)).unwrap_err(),
                oc_engine::render_cancel::CANCELLED_MESSAGE
            );
            assert_eq!(fs::read(&mix).unwrap(), b"existing mix");
            assert!(!manifest.exists());
            assert!(!staging.exists());
            assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);
        }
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
                float_wav: true,
                ..excerpt()
            };
            let staged =
                stage_window(Some(mix.display().to_string()), request, None, &state, None).unwrap();
            let RangeOutput::Files(files) = &staged.output else {
                panic!("missing explicit output")
            };
            assert!(files.files.len() > 1);
            let evidence = staged.rendered.clip_evidence.as_ref().unwrap();
            assert_eq!(
                Some(evidence.dsl_sha.clone()),
                crate::project_data::content_sha256_bytes(state.lock_inner().dsl_source.as_bytes())
            );
            assert!(evidence.output_sha256.is_some());
            assert_eq!(
                evidence.output_sha256,
                crate::project_data::content_sha256(&files.files[0].staged)
            );
            let mut targets = Vec::new();
            assert!(staged.rendered.manifest_path.is_some());
            assert!(staged.rendered.manifest_sha256.is_some());
            for file in &files.files {
                assert!(file.staged.is_file());
                targets.push(file.target.clone());
                if file.grid {
                    assert!(sidecar_path(&file.staged).is_file());
                    targets.push(sidecar_path(&file.target));
                }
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
