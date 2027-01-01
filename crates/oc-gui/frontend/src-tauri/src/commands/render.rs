//! Offline renders, stem exports, and agent range renders.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Instant;

use serde::{Deserialize, Serialize};
use tauri::{Emitter, State};

use oc_dsl::ast::{self, *};
use oc_dsl::authored::lowering::ScorePurpose;
use oc_dsl::timing::ProjectClock;
pub use oc_engine::audio_clip::AUDITION_MAX_SECONDS;
use oc_engine::eager::{EagerForeground, EagerInput};
use oc_engine::encode::{EncodeReport, EncodeSpec};
use oc_engine::render::StemGroups;
use oc_engine::render_cache::{RangeRenderRequest, RenderCache};
use oc_host::clap_instance::ClapInstance;

use crate::state::{AppState, AudioExport, ExportAdmission, clip_document::RouteFactsSource};

mod range_clock;
mod range_files;
mod range_rows;
pub(crate) mod trial;
use range_rows::{RangeRows, RangeSource};

use super::audition_scratch::ScratchRender;
use super::plugin_host::{collect_plugin_render_warnings, ensure_clap_instances_ready};
use oc_engine::authored_routes::{self, SamplerCoverageReport, SamplerPreflightOptions};
use range_files::RangeFiles;

// ============================================================================
// Audio / Transport
// ============================================================================

/// Everything an offline render reads, captured under the project lock.
pub(crate) struct OfflineRenderSnapshot {
    pub(crate) project: Project,
    stem_groups: Option<StemGroups>,
    sampler_coverage: SamplerCoverageReport,
    pub(crate) sample_rate: u32,
    pub(crate) worker_options: oc_engine::render_parallel::RenderWorkerOptions,
    pub(crate) soundfont_path: PathBuf,
    media: super::shared::ProjectMedia,
    pub(crate) plugin_instances: HashMap<String, ClapInstance>,
    pub(crate) pre_roll: f64,
    tail_seconds: Option<f64>,
    pub(crate) content_epoch: u64,
    pub(crate) generation: u64,
    /// The dialog's stop flag, polled by the engine per source chunk.
    pub(crate) cancel: Option<oc_engine::render_cancel::CancelToken>,
    /// Where the engine reports completed source tracks.
    pub(crate) progress: Option<oc_engine::render_cancel::ProgressCallback>,
    pub(super) export: Arc<AudioExport>,
    // MUST remain last: Rust drops fields in declaration order. Native owners
    // and progress closures retire before shutdown observes this job as finished.
    pub(super) native_job: Arc<crate::native_jobs::NativeJobGuard>,
}

/// Per-call export choices layered over the project's `export:` block.
///
/// `None` keeps whatever the project declares, so a caller can override one
/// option without restating the rest. The dialog sends every field explicitly.
#[derive(Debug, Clone, Copy, Default, Deserialize)]
#[serde(rename_all = "snake_case", default)]
pub struct ExportOverrides {
    pub container: Option<ExportContainer>,
    pub depth: Option<SampleFormat>,
    pub dither: Option<bool>,
    /// FLAC compression level, 0 fastest to 8 smallest.
    pub flac_level: Option<u8>,
    /// MP3 CBR bitrate in kbps.
    pub mp3_bitrate: Option<u32>,
    /// MP3 VBR quality index, 0 best to 9 smallest.
    pub mp3_vbr: Option<u8>,
    pub sample_rate: Option<u32>,
    /// One-off tail cap for this export. Omit to retain the complete tail.
    pub tail_seconds: Option<f64>,
    /// Render resampling step, 0 fastest to 7 best.
    pub resample: Option<u8>,
    /// `Some(false)` renders without the master loudness target.
    pub normalise: Option<bool>,
}

impl ExportOverrides {
    /// Fold the choices that live inside the project into a snapshot copy.
    fn apply_to(&self, project: &mut Project) -> Result<(), String> {
        if let Some(step) = self.resample {
            if step > 7 {
                return Err(format!(
                    "resampling step {step} is outside 0-7; use 0 for the fastest render or 7 for the best"
                ));
            }
            project.properties.export.get_or_insert_default().resample = Some(step);
        }
        if self.normalise == Some(false)
            && let Some(master) = &mut project.master
        {
            master.loudness_target = None;
        }
        Ok(())
    }
}

/// Project export settings with the call's overrides on top: the dialog's
/// choices reach the encoder through this one seam.
pub(crate) fn resolve_export_options(
    project: &Project,
    fallback_sample_rate: u32,
    overrides: &ExportOverrides,
) -> Result<EncodeSpec, String> {
    let sample_rate = overrides.sample_rate.unwrap_or(fallback_sample_rate);
    let mut spec = EncodeSpec::for_project(project, sample_rate);
    if let Some(container) = overrides.container {
        spec.container = container;
    }
    if let Some(depth) = overrides.depth {
        match spec.container {
            ExportContainer::Wav => spec.wav.depth = depth,
            ExportContainer::Flac => spec.flac.depth = depth,
            ExportContainer::Mp3 => {
                return Err(format!(
                    "MP3 has no sample depth: the encoder takes 16-bit PCM, so {depth} does not apply"
                ));
            }
        }
    }
    if let Some(level) = overrides.flac_level {
        if spec.container != ExportContainer::Flac {
            return Err(format!(
                "FLAC compression level {level} only applies to a FLAC export; this one writes {}",
                spec.container
            ));
        }
        if level > oc_dsl::ast::MAX_FLAC_LEVEL {
            return Err(format!(
                "FLAC compression level {level} is outside {}-{}; level 0 is fastest and 8 smallest",
                oc_dsl::ast::MIN_FLAC_LEVEL,
                oc_dsl::ast::MAX_FLAC_LEVEL
            ));
        }
        spec.flac.level = level;
    }
    if let Some(dither) = overrides.dither {
        spec.wav.dither = dither;
    }
    spec.apply_mp3_rate_override(overrides.mp3_bitrate, overrides.mp3_vbr)
        .map_err(|error| match error {
            oc_engine::encode::Mp3RateOverrideError::ConflictingOptions => error.to_string(),
            oc_engine::encode::Mp3RateOverrideError::WrongContainer(_) => format!(
                "the MP3 bitrate and quality only apply to an MP3 export; this one writes {}",
                spec.container
            ),
        })?;
    spec.validate()?;
    Ok(spec)
}

/// What this build can encode. The dialog disables the rest instead of offering
/// a format that would fail at export.
#[derive(Debug, Clone, Serialize)]
pub struct ExportCapabilities {
    pub mp3: bool,
    /// MP3 sample rates this build writes, straight from the encoder table.
    pub mp3_sample_rates: Vec<u32>,
}

/// Report the containers and MP3 rate table this build writes.
#[tauri::command]
pub fn export_capabilities() -> ExportCapabilities {
    ExportCapabilities {
        mp3: cfg!(feature = "mp3"),
        mp3_sample_rates: oc_engine::encode::mp3::MP3_SAMPLE_RATES.to_vec(),
    }
}

/// Refuse a target whose extension names a different container.
fn ensure_output_extension(path: &Path, container: ExportContainer) -> Result<(), String> {
    let expected = container.extension();
    match path.extension().and_then(|value| value.to_str()) {
        Some(found) if found.eq_ignore_ascii_case(expected) => Ok(()),
        Some(found) => Err(format!(
            "output '{}' has the .{found} extension but this export writes .{expected}",
            path.display()
        )),
        None => Err(format!(
            "output '{}' has no extension; this export writes .{expected}",
            path.display()
        )),
    }
}

/// Which files one export publishes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExportScope {
    /// One file holding the master mix.
    Mix,
    /// The mix plus one file per track and bus, under a directory.
    Stems,
}

/// One export request from the dialog.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "snake_case")]
pub struct RenderAudioRequest {
    pub scope: ExportScope,
    #[serde(default)]
    pub export_id: Option<String>,
    /// Target file for the mix scope.
    #[serde(default)]
    pub output_path: Option<String>,
    /// Publish directory for the stems scope.
    #[serde(default)]
    pub directory: Option<String>,
    /// Base name of the stem files; missing uses the song name.
    #[serde(default)]
    pub stem_name: Option<String>,
    #[serde(default)]
    pub pre_roll: Option<f64>,
    #[serde(default)]
    pub options: ExportOverrides,
}

/// Checkpoints a render passes, in order. The dialog names them instead of
/// pretending to know a frame count.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ExportPhase {
    Rendering,
    Encoding,
    Publishing,
    Done,
    Cancelled,
}

impl ExportPhase {
    fn stage(self) -> &'static str {
        match self {
            Self::Rendering => "rendering",
            Self::Encoding => "encoding",
            Self::Publishing => "publishing",
            Self::Done => "done",
            Self::Cancelled => "cancelled",
        }
    }
}

/// Event name the dialog listens to while an export runs.
pub const EXPORT_PROGRESS_EVENT: &str = "export-progress";

#[derive(Debug, Clone, Serialize)]
/// Progress event emitted during export.
pub struct ExportProgressEvent {
    pub export_id: String,
    pub generation: u64,
    pub phase: ExportPhase,
    /// The same stage as `phase`, named for progress consumers that read a stage.
    pub stage: String,
    /// Completed fraction of the current stage, `0.0..=1.0`.
    pub fraction: f32,
    pub elapsed_ms: u64,
}

/// What the dialog's finished page reports.
#[derive(Debug, Clone, Serialize)]
pub struct RenderAudioResult {
    pub scope: ExportScope,
    /// The mix file: the published file, or the mix of a stem set.
    pub path: String,
    pub files: Vec<String>,
    pub stems: usize,
    pub bytes: u64,
    pub frames: usize,
    pub sample_rate: u32,
    pub container: ExportContainer,
    pub depth: SampleFormat,
    pub dither: bool,
    pub peak_dbfs: f64,
    pub true_peak_dbfs: f64,
    /// True when the mix exceeded full scale, whether or not the file clamped.
    pub above_full_scale: bool,
    /// True when the written file clamped the overload.
    pub clipped: bool,
    #[serde(skip_serializing_if = "SamplerCoverageReport::is_empty")]
    pub sampler_coverage: SamplerCoverageReport,
}

/// Fork the CLAP instances an offline pass needs, keyed by preset name.
///
/// A pass that renders one track or a window still runs the project's hosted
/// effects, so it owns its own instances and never touches the editor's.
pub(crate) struct OfflinePluginSnapshot {
    project: Option<Project>,
    prepared_master: Option<(u64, Arc<Project>)>,
    rows: Option<RangeRows>,
    missing_sfz_samples: Vec<oc_engine::authored_routes::MissingSfzSample>,
    sampler_coverage: SamplerCoverageReport,
    stem_groups: Option<StemGroups>,
    sample_rate: u32,
    device_rate: u32,
    pub(crate) instances: HashMap<String, ClapInstance>,
    revision: u64,
    content_epoch: u64,
    media: super::shared::ProjectMedia,
    // Last field. Callers returning worker snapshots MUST move this receipt
    // alongside instances; a partial move into a local is not a transfer.
    pub(crate) native_job: crate::native_jobs::NativeJobGuard,
}
impl OfflinePluginSnapshot {
    pub(crate) fn validate(&self, inner: &crate::state::AppStateInner) -> Result<(), String> {
        if inner.revision != self.revision
            || inner.content_epoch != self.content_epoch
            || inner.file_path != self.media.path
            || inner.audio.sample_rate != self.device_rate
            || self.prepared_master.as_ref().is_some_and(|(revision, _)| {
                *revision != inner.eager.revision() || !inner.can_prepare_audition()
            })
        {
            return Err(
                "The project changed during native plugin preparation; retry the render".into(),
            );
        }
        Ok(())
    }
}
pub(crate) fn fork_offline_plugin_instances(
    state: &AppState,
) -> Result<OfflinePluginSnapshot, String> {
    fork_offline_plugin_instances_with_cancel(
        state,
        Arc::new(std::sync::atomic::AtomicBool::new(false)),
        None,
        OfflinePurpose::ScoreBounce,
    )
}

enum OfflinePurpose<'a> {
    Export(ExportScope),
    ScoreBounce,
    Window {
        request: &'a RangeRequest,
        filter: Option<&'a RangeFilter>,
        reuse_master: bool,
        synchronized: bool,
    },
}

pub(crate) fn eager_audition_score(
    project: &oc_dsl::authored::Project,
    sample_rate: u32,
) -> Option<Project> {
    // A speculative request never resolves a native port by launching its host.
    if !project.native_output_probes().ok()?.is_empty() {
        return None;
    }
    let (score, _, _) = RangeRows::lower(
        RangeSource {
            project,
            session: None,
            stage_document: None,
            sampler_coverage: false,
        },
        &RangeRequest::default(),
        None,
        sample_rate,
        None,
        false,
        || Ok(Arc::new(Default::default())),
    )
    .ok()?;
    Some(score)
}

fn fork_offline_plugin_instances_with_cancel(
    state: &AppState,
    cancel: Arc<std::sync::atomic::AtomicBool>,
    sample_rate: Option<u32>,
    purpose: OfflinePurpose<'_>,
) -> Result<OfflinePluginSnapshot, String> {
    let native_job = state.native_jobs.register(cancel)?;
    let warnings = ensure_clap_instances_ready(state);
    if !warnings.is_empty() {
        return Err(warnings.join("; "));
    }
    let (mut snapshot, plans, authored, session, stage_document, edit_source) = {
        let inner = state.lock_inner();
        if let OfflinePurpose::Window {
            filter: Some(filter),
            ..
        } = purpose
            && filter.resolved_on.is_some_and(|base| !base.matches(&inner))
        {
            return Err(
                "The project changed during selector resolution. Resolve the window again.".into(),
            );
        }
        let authored = RouteFactsSource::capture(&inner);
        // Preserve declared native timing for synchronized evidence. Normal
        // previews keep the device clock and its matching eager cache.
        let sample_rate = match purpose {
            OfflinePurpose::Window {
                synchronized,
                request,
                filter,
                ..
            } if synchronized
                || request.tap_count() != 0
                || filter.is_some_and(|f| f.tap.is_some()) =>
            {
                sample_rate.or_else(|| inner.project.properties.export.and_then(|e| e.sample_rate))
            }
            _ => sample_rate,
        };
        let prepared_master = if authored.is_some()
            && sample_rate.is_none()
            && matches!(
                purpose,
                OfflinePurpose::Window {
                    reuse_master: true,
                    ..
                }
            )
            && inner.can_prepare_audition()
        {
            let revision = inner.eager.revision();
            state
                .eager
                .prepared_score(revision, inner.audio.sample_rate)
                .map(|score| (revision, score))
        } else {
            None
        };
        let mut plans = Vec::new();
        if authored.is_none() {
            let warnings = collect_plugin_render_warnings(&inner.project);
            if !warnings.is_empty() {
                return Err(warnings.join("; "));
            }
        }
        for preset in inner.project.presets.iter().filter(|_| authored.is_none()) {
            if preset.source.as_deref() != Some("clap")
                || preset
                    .plugin
                    .as_deref()
                    .is_none_or(|id| id.starts_with("builtin."))
            {
                continue;
            }
            let instance = inner
                .plugin_instances
                .get(&preset.name)
                .ok_or_else(|| format!("CLAP preset '{}' has no loaded instance", preset.name))?;
            plans.push((preset.name.clone(), instance.offline_fork_plan()));
        }
        (
            OfflinePluginSnapshot {
                project: None,
                prepared_master,
                rows: None,
                missing_sfz_samples: Vec::new(),
                sampler_coverage: SamplerCoverageReport::default(),
                stem_groups: None,
                sample_rate: sample_rate.unwrap_or(inner.audio.sample_rate),
                device_rate: inner.audio.sample_rate,
                instances: HashMap::new(),
                revision: inner.revision,
                content_epoch: inner.content_epoch,
                media: super::shared::ProjectMedia::capture(&inner),
                native_job,
            },
            plans,
            authored,
            inner.authored.as_ref().and_then(|d| d.session.clone()),
            match purpose {
                OfflinePurpose::Window { request, .. } if !request.capture_stages.is_empty() => {
                    inner.authored.clone()
                }
                _ => None,
            },
            crate::state::clip_document::EditSource::capture_indexed(&inner),
        )
    };
    oc_engine::encode::validate_sample_rate(snapshot.sample_rate)?;
    if let Some(source) = authored {
        let root = snapshot.media.root();
        let project = source.project();
        let check_coverage = authored_routes::has_sfz_samplers(project);
        let mut selection = None;
        let mut contributions = None;
        let full_facts = || source.prepare(state, snapshot.sample_rate, root);
        snapshot.project = match purpose {
            OfflinePurpose::Window {
                request,
                filter,
                synchronized,
                ..
            } => {
                let facts = snapshot
                    .prepared_master
                    .as_ref()
                    .map(|_| full_facts())
                    .transpose()?;
                if facts
                    .as_ref()
                    .is_some_and(|facts| facts.native_outputs.is_empty())
                {
                    snapshot.rows = Some(RangeRows::master(project.tracks.len()));
                    None
                } else {
                    snapshot.prepared_master = None;
                    let (score, mut rows, plan) = RangeRows::lower(
                        RangeSource {
                            project,
                            session: session.as_ref(),
                            stage_document: stage_document.as_ref(),
                            sampler_coverage: check_coverage
                                && request.start_s.is_none()
                                && request.end_s.is_none()
                                && request.start_bar.is_none()
                                && request.end_bar.is_none(),
                        },
                        request,
                        filter,
                        snapshot.sample_rate,
                        root,
                        synchronized,
                        || facts.map_or_else(full_facts, Ok),
                    )?;
                    selection = plan;
                    contributions = rows.coverage_contributions.take();
                    snapshot.rows = Some(rows);
                    Some(score)
                }
            }
            OfflinePurpose::Export(ExportScope::Mix) if check_coverage => {
                let export = project
                    .lower_playback_with_contributions(full_facts()?.as_ref())
                    .map_err(|error| error.to_string())?;
                contributions = Some(export.contributions);
                Some(export.score)
            }
            OfflinePurpose::Export(ExportScope::Mix) | OfflinePurpose::ScoreBounce => Some(
                project
                    .lower_with_capabilities(ScorePurpose::Playback, full_facts()?.as_ref())
                    .map_err(|error| error.to_string())?,
            ),
            OfflinePurpose::Export(ExportScope::Stems) if check_coverage => {
                let (export, groups) =
                    StemGroups::lower_with_contributions(project, full_facts()?.as_ref())
                        .map_err(|error| error.to_string())?;
                contributions = Some(export.contributions);
                snapshot.stem_groups = Some(groups);
                Some(export.score)
            }
            OfflinePurpose::Export(ExportScope::Stems) => {
                let (score, groups) = StemGroups::lower(project, full_facts()?.as_ref())
                    .map_err(|error| error.to_string())?;
                snapshot.stem_groups = Some(groups);
                Some(score)
            }
        };
        // Resolve SFZ files on the worker with the exact main and detector
        // scope. validate() below rejects a superseded snapshot.
        if let Some(score) = snapshot.project.as_ref().or_else(|| {
            snapshot
                .prepared_master
                .as_ref()
                .map(|(_, score)| score.as_ref())
        }) {
            snapshot.media.for_score(score)?;
        }
        if let (Some(score), Some(contributions)) = (&snapshot.project, &contributions) {
            let source_span = |id| edit_source.as_ref().and_then(|source| source.line_span(id));
            let result = authored_routes::sampler_preflight(
                project,
                score,
                contributions,
                SamplerPreflightOptions {
                    cache: Some(&state.sampler_coverage),
                    root,
                    sample_rate: snapshot.sample_rate,
                    source_span: Some(&source_span),
                    page: None,
                },
            )?;
            snapshot.missing_sfz_samples = result.missing_sfz_samples;
            snapshot.sampler_coverage = result.coverage;
        } else if check_coverage && !matches!(purpose, OfflinePurpose::ScoreBounce) {
            snapshot.missing_sfz_samples =
                authored_routes::missing_sfz_samples_in(project, root, selection.as_ref())?;
        }
    }
    if let Some(score) = snapshot.project.as_ref().or_else(|| {
        snapshot
            .prepared_master
            .as_ref()
            .map(|(_, score)| score.as_ref())
    }) {
        // Authored documents have no score-side editor instances to fork.
        // Only the selected score knows the names of the rendered owners.
        snapshot.instances = oc_engine::render_cache::load_project_clap_instances(
            score,
            snapshot.sample_rate,
            Some(&snapshot.native_job.cancel_token()),
        )?;
    }
    for (name, plan) in plans {
        snapshot.instances.insert(name, plan.execute_on_main()?);
    }
    snapshot.validate(&state.lock_inner())?;
    Ok(snapshot)
}

/// Snapshot inputs and claim this render's generation; never renders.
#[cfg(test)]
pub(crate) fn capture_offline_snapshot(
    state: &AppState,
    pre_roll: Option<f64>,
    overrides: &ExportOverrides,
) -> Result<OfflineRenderSnapshot, String> {
    let export = state.claim_audio_export(None)?;
    capture_export_snapshot(state, pre_roll, overrides, ExportScope::Mix, export)
        .map_err(String::from)
}

pub(super) fn capture_export_snapshot(
    state: &AppState,
    pre_roll: Option<f64>,
    overrides: &ExportOverrides,
    scope: ExportScope,
    export: Arc<AudioExport>,
) -> Result<OfflineRenderSnapshot, ExportError> {
    let token = export.token();
    check_export_cancel(Some(&token), "preparation")?;
    // Keep the native owners alive until any document guard has dropped.
    let plugins = fork_offline_plugin_instances_with_cancel(
        state,
        export.flag(),
        overrides.sample_rate,
        OfflinePurpose::Export(scope),
    );
    check_export_cancel(Some(&token), "preparation")?;
    let plugins = plugins?;
    let mut inner = state.lock_inner();
    plugins.validate(&inner)?;
    if !plugins.missing_sfz_samples.is_empty() {
        return Err(ExportError::Failed(format!(
            "SFZ sampler resource preflight failed:\n{}",
            plugins
                .missing_sfz_samples
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>()
                .join("\n")
        )));
    }
    let mut project = plugins.project.unwrap_or_else(|| inner.project.clone());
    overrides.apply_to(&mut project)?;
    let sample_rate = plugins.sample_rate;
    oc_engine::encode::validate_sample_rate(sample_rate)?;
    let soundfont_path = inner.audio.soundfont_path.clone().unwrap_or_default();
    let content_epoch = inner.content_epoch;
    export
        .admit()
        .map_err(|error| export_admission_error(error, "preparation"))?;
    let generation = inner.begin_offline_render();
    Ok(OfflineRenderSnapshot {
        worker_options: crate::gui_settings::load().worker_options(),
        project,
        stem_groups: plugins.stem_groups,
        sampler_coverage: plugins.sampler_coverage,
        sample_rate,
        soundfont_path,
        media: plugins.media,
        plugin_instances: plugins.instances,
        pre_roll: pre_roll.unwrap_or(0.0),
        tail_seconds: overrides.tail_seconds,
        content_epoch,
        generation,
        cancel: Some(token),
        progress: None,
        export,
        native_job: Arc::new(plugins.native_job),
    })
}

/// Output file staged beside the target; only a publish renames it into place.
pub(super) struct PendingOutput {
    pub(super) path: PathBuf,
    published: bool,
}

impl PendingOutput {
    fn new(output: &Path, generation: u64) -> Result<Self, String> {
        let name = output
            .file_name()
            .ok_or_else(|| format!("output path '{}' has no file name", output.display()))?;
        let mut temp_name = std::ffi::OsString::from(".");
        temp_name.push(name);
        temp_name.push(format!(".oc-render-{generation}.tmp"));
        Ok(Self {
            path: output.with_file_name(temp_name),
            published: false,
        })
    }

    /// Prove the destination is writable and reserve the staging name before
    /// any render work starts.
    ///
    /// The empty file created here is the one the encoder later truncates; a
    /// cancelled or failed render drops it with `PendingOutput`.
    pub(super) fn stage(output: &Path, generation: u64) -> Result<Self, String> {
        let pending = Self::new(output, generation)?;
        let parent = pending
            .path
            .parent()
            .filter(|path| !path.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));
        let metadata = std::fs::metadata(parent)
            .map_err(|error| format!("cannot write '{}': {error}", output.display()))?;
        if !metadata.is_dir() {
            return Err(format!(
                "cannot write '{}': '{}' is not a directory",
                output.display(),
                parent.display()
            ));
        }
        let open = || {
            std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&pending.path)
        };
        match open() {
            Ok(_) => Ok(pending),
            // A stale staging file from a crashed export is not a destination
            // problem; replace it and keep the preflight honest.
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
                std::fs::remove_file(&pending.path)
                    .map_err(|error| format!("cannot write '{}': {error}", output.display()))?;
                open().map_err(|error| format!("cannot write '{}': {error}", output.display()))?;
                Ok(pending)
            }
            Err(error) => Err(format!("cannot write '{}': {error}", output.display())),
        }
    }

    pub(super) fn publish(&mut self, output: &Path) -> Result<(), String> {
        move_into_place(&self.path, output)?;
        self.published = true;
        Ok(())
    }
}

/// Rename a staged file over `target`, replacing an existing file.
///
/// The rename is the publish: a target that already exists is replaced in one
/// step, so a failed publish never removes the previous file.
pub(crate) fn move_into_place(staged: &Path, target: &Path) -> Result<(), String> {
    crate::file_rename::rename(staged, target, crate::file_rename::Destination::Replace)
        .map_err(|error| format!("failed to publish '{}': {error}", target.display()))
}

impl Drop for PendingOutput {
    fn drop(&mut self) {
        if !self.published {
            let _ = std::fs::remove_file(&self.path);
        }
    }
}

/// Fail unless no edit or newer render won since the snapshot was taken.
pub(super) fn check_publish_guard(
    inner: &crate::state::AppStateInner,
    content_epoch: u64,
    generation: u64,
) -> Result<(), String> {
    if inner.content_epoch != content_epoch {
        return Err(format!(
            "project changed during render (content key {content_epoch} -> {}); result not published",
            inner.content_epoch
        ));
    }
    if inner.render_generation != generation {
        return Err("render superseded by a newer render; result not published".into());
    }
    Ok(())
}

/// Render the captured project without holding application state.
pub(crate) fn render_offline_snapshot(
    snapshot: OfflineRenderSnapshot,
) -> Result<(Vec<f32>, RenderCache), ExportError> {
    render_offline_snapshot_using_cache(snapshot, RenderCache::new())
}

/// The caller's fresh cache may carry explicitly prepared plugin metadata;
/// request assembly, rendering and cancellation remain the production pipeline.
pub(crate) fn render_offline_snapshot_using_cache(
    snapshot: OfflineRenderSnapshot,
    cache: RenderCache,
) -> Result<(Vec<f32>, RenderCache), ExportError> {
    let mut plugin_instances = snapshot.plugin_instances;
    let minimum_duration = crate::project_extent::section_seconds(&snapshot.project)?;
    oc_engine::render::render_full_for_export_with_options_and_cache(
        &snapshot.project,
        &snapshot.soundfont_path,
        &mut plugin_instances,
        oc_engine::render::RenderOptions {
            resource_root: snapshot.media.for_score(&snapshot.project)?,
            minimum_duration_seconds: minimum_duration,
            pre_roll_seconds: snapshot.pre_roll,
            tail_seconds: snapshot.tail_seconds,
            cancel: snapshot.cancel,
            progress: snapshot.progress,
            ..oc_engine::render::RenderOptions::new(snapshot.sample_rate, snapshot.worker_options)
        },
        cache,
    )
    .map_err(ExportError::from)
}

/// A rendered mix staged beside its target, waiting for the publish guard.
pub(crate) struct StagedRender {
    output: PathBuf,
    pending: PendingOutput,
    content_epoch: u64,
    generation: u64,
    spec: EncodeSpec,
    cache: RenderCache,
    cancel: Option<oc_engine::render_cancel::CancelToken>,
    report: EncodeReport,
    frames: usize,
    export: Arc<AudioExport>,
    _native_job: Arc<crate::native_jobs::NativeJobGuard>,
}

impl StagedRender {
    /// Publish only if no edit or newer render won; otherwise the staged WAV drops.
    pub(crate) fn publish(mut self, state: &AppState) -> Result<(), ExportError> {
        let inner = state.lock_inner();
        check_export_cancel(self.cancel.as_ref(), "publishing")?;
        check_publish_guard(&inner, self.content_epoch, self.generation)?;
        self.export
            .begin_publish()
            .map_err(|error| export_admission_error(error, "publishing"))?;
        self.pending.publish(&self.output)?;
        if self.cache.retains_range_audio() {
            state.store_range_cache_locked(
                crate::commands::DocumentBase::capture(&inner),
                self.spec.sample_rate,
                None,
                self.cache,
            );
        }
        Ok(())
    }
}

/// Report a phase and its completed fraction to the window, when one listens.
pub(super) fn progress_reporter(
    app: Option<tauri::AppHandle>,
    export_id: String,
    generation: u64,
) -> Arc<dyn Fn(ExportPhase, f32) + std::marker::Send + std::marker::Sync> {
    let started = Instant::now();
    Arc::new(move |phase, fraction| {
        if let Some(app) = &app {
            let _ = app.emit(
                EXPORT_PROGRESS_EVENT,
                ExportProgressEvent {
                    export_id: export_id.clone(),
                    generation,
                    phase,
                    stage: phase.stage().to_string(),
                    fraction: fraction.clamp(0.0, 1.0),
                    elapsed_ms: started.elapsed().as_millis() as u64,
                },
            );
        }
    })
}

/// Map the engine's progress reports onto export events.
pub(super) fn engine_progress(
    progress: Arc<dyn Fn(ExportPhase, f32) + std::marker::Send + std::marker::Sync>,
) -> oc_engine::render_cancel::ProgressCallback {
    Box::new(move |report| {
        // Stage-local fractions occupy separate halves of the render phase,
        // so starting the mix cannot reset the dialog or report completion.
        let fraction = match report.stage {
            oc_engine::render_cancel::RenderStage::Rendering => report.fraction * 0.5,
            oc_engine::render_cancel::RenderStage::Mixing => 0.5 + report.fraction * 0.5,
        };
        progress(ExportPhase::Rendering, fraction);
    })
}

/// Export failures crossing the desktop command boundary.
#[derive(Debug, serde::Serialize)]
#[serde(tag = "code", content = "message", rename_all = "snake_case")]
pub enum ExportError {
    Cancelled(String),
    Failed(String),
}

impl std::fmt::Display for ExportError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Cancelled(message) | Self::Failed(message) => f.write_str(message),
        }
    }
}

impl From<String> for ExportError {
    fn from(message: String) -> Self {
        Self::Failed(message)
    }
}

impl From<ExportError> for String {
    fn from(error: ExportError) -> Self {
        error.to_string()
    }
}

impl From<oc_engine::render_cancel::RenderError> for ExportError {
    fn from(error: oc_engine::render_cancel::RenderError) -> Self {
        use oc_engine::render_cancel::RenderError;
        match error {
            RenderError::Cancelled => Self::cancelled("rendering"),
            RenderError::Message(message) => Self::Failed(message),
        }
    }
}

impl ExportError {
    pub(super) fn cancelled(checkpoint: &str) -> Self {
        Self::Cancelled(format!(
            "Export cancelled at the {checkpoint} checkpoint; nothing was published"
        ))
    }
}

pub(super) fn export_admission_error(error: ExportAdmission, phase: &str) -> ExportError {
    match error {
        ExportAdmission::Cancelled => ExportError::cancelled(phase),
        ExportAdmission::Superseded => {
            ExportError::Failed("audio export superseded by a newer request".into())
        }
    }
}

// The engine encoder's adapter uses a canonical marker. Filesystem and other
// diagnostics remain failures, even when their text contains "cancelled".
fn export_encoding_error(
    error: String,
    failure: impl FnOnce(String) -> ExportError,
) -> ExportError {
    if error == oc_engine::render_cancel::CANCELLED_MESSAGE {
        ExportError::cancelled("encoding")
    } else {
        failure(error)
    }
}

pub(super) fn check_export_cancel(
    cancel: Option<&oc_engine::render_cancel::CancelToken>,
    phase: &str,
) -> Result<(), ExportError> {
    if cancel.is_some_and(oc_engine::render_cancel::CancelToken::is_cancelled) {
        return Err(ExportError::cancelled(phase));
    }
    Ok(())
}

/// Refuse to publish once the dialog asked to stop, naming the checkpoint.
pub(crate) fn cancel_checkpoint(
    cancel: oc_engine::render_cancel::CancelToken,
) -> impl Fn(&str) -> Result<(), ExportError> {
    move |phase| check_export_cancel(Some(&cancel), phase)
}

/// Render a snapshot and stage its file without touching `AppState`; runs off-lock.
pub(crate) fn stage_offline_render<F>(
    snapshot: OfflineRenderSnapshot,
    output_path: &str,
    overrides: &ExportOverrides,
    progress: &dyn Fn(ExportPhase, f32),
    checkpoint: &dyn Fn(&str) -> Result<(), ExportError>,
    render: F,
) -> Result<StagedRender, ExportError>
where
    F: FnOnce(OfflineRenderSnapshot) -> Result<(Vec<f32>, RenderCache), ExportError>,
{
    let content_epoch = snapshot.content_epoch;
    let generation = snapshot.generation;
    // The stage owns these until success, refusal or cleanup on shutdown.
    let native_job = Arc::clone(&snapshot.native_job);
    let export = Arc::clone(&snapshot.export);
    let cancel = snapshot.cancel.clone();
    let output = PathBuf::from(output_path);
    let spec = resolve_export_options(&snapshot.project, snapshot.sample_rate, overrides)?;
    ensure_output_extension(&output, spec.container)?;
    // Prove the destination before the render can spend minutes on a path the
    // filesystem will refuse; the staged file is removed if anything fails.
    let pending = PendingOutput::stage(&output, generation)?;
    // The checkpoint before synthesis is the cheap one: a cancel that arrives
    // while the request is queued never renders at all.
    checkpoint("start")?;
    progress(ExportPhase::Rendering, 0.0);
    let (audio, cache) = render(snapshot)?;
    let frames = audio.len() / usize::from(spec.channels.max(1));
    progress(ExportPhase::Encoding, 0.0);
    checkpoint("encoding")?;
    let report = oc_engine::encode::encode_to_file_with_cancel(
        &pending.path,
        &spec,
        &audio,
        cancel.as_ref(),
    )
    .map_err(|error| {
        export_encoding_error(error, |error| {
            ExportError::Failed(format!("failed to write '{}': {error}", output.display()))
        })
    })?;
    // A stop that arrived while the encoder wrote drops the staged file.
    check_export_cancel(cancel.as_ref(), "encoding")?;
    Ok(StagedRender {
        output,
        pending,
        content_epoch,
        generation,
        spec,
        cache,
        cancel,
        report,
        frames,
        export,
        _native_job: native_job,
    })
}

/// Render from a lock-free snapshot and publish under a content + generation guard.
#[cfg(test)]
pub(crate) fn render_offline_with<F>(
    state: &AppState,
    output_path: String,
    pre_roll: Option<f64>,
    format: Option<SampleFormat>,
    dither: Option<bool>,
    render: F,
) -> Result<String, String>
where
    F: FnOnce(OfflineRenderSnapshot) -> Result<(Vec<f32>, RenderCache), ExportError>,
{
    let overrides = ExportOverrides {
        depth: format,
        dither,
        ..ExportOverrides::default()
    };
    let snapshot = capture_offline_snapshot(state, pre_roll, &overrides)?;
    stage_offline_render(
        snapshot,
        &output_path,
        &overrides,
        &|_, _| {},
        &|_| Ok(()),
        render,
    )?
    .publish(state)?;
    Ok(output_path)
}

/// The finished page's summary of one published mix file.
fn mix_result(
    path: &Path,
    frames: usize,
    spec: EncodeSpec,
    report: EncodeReport,
    sampler_coverage: SamplerCoverageReport,
) -> RenderAudioResult {
    let path = path.display().to_string();
    RenderAudioResult {
        scope: ExportScope::Mix,
        files: vec![path.clone()],
        bytes: file_bytes(&path),
        path,
        stems: 0,
        frames,
        sample_rate: spec.sample_rate,
        container: spec.container,
        depth: spec.depth(),
        dither: spec.dither(),
        peak_dbfs: report.pre_clamp_peak_dbfs,
        true_peak_dbfs: report.pre_clamp_true_peak_dbfs,
        above_full_scale: report.above_full_scale,
        clipped: report.clipped,
        sampler_coverage,
    }
}

/// Size of a published file; a missing file reports zero rather than failing
/// the export that just succeeded.
fn file_bytes(path: &str) -> u64 {
    std::fs::metadata(path).map(|meta| meta.len()).unwrap_or(0)
}

/// Run `work` on Tauri's blocking pool from a lock-free snapshot.
async fn snapshot_and_run<F, T>(
    state: &AppState,
    pre_roll: Option<f64>,
    overrides: &ExportOverrides,
    scope: ExportScope,
    work: F,
) -> Result<T, String>
where
    F: FnOnce(OfflineRenderSnapshot) -> Result<T, String> + std::marker::Send + 'static,
    T: std::marker::Send + 'static,
{
    // A render is a long, crash-prone step: keep the state it started from.
    if let Err(error) = crate::autosave::save_now(state) {
        log::warn!("autosave before render: {error}");
    }
    let export = state.claim_audio_export(None)?;
    let snapshot = capture_export_snapshot(state, pre_roll, overrides, scope, export)?;
    tauri::async_runtime::spawn_blocking(move || work(snapshot))
        .await
        .map_err(|error| format!("Render task failed: {error}"))?
}

/// Render on Tauri's blocking pool; the awaiting thread and app lock stay free.
#[derive(Debug, Serialize)]
pub(crate) struct OfflineRenderResult {
    pub path: String,
    #[serde(skip_serializing_if = "SamplerCoverageReport::is_empty")]
    pub sampler_coverage: SamplerCoverageReport,
}

pub(crate) async fn render_offline_off_thread<F>(
    state: &AppState,
    output_path: String,
    pre_roll: Option<f64>,
    format: Option<SampleFormat>,
    dither: Option<bool>,
    render: F,
) -> Result<OfflineRenderResult, String>
where
    F: FnOnce(OfflineRenderSnapshot) -> Result<(Vec<f32>, RenderCache), ExportError>
        + std::marker::Send
        + 'static,
{
    let target = output_path.clone();
    let overrides = ExportOverrides {
        depth: format,
        dither,
        ..ExportOverrides::default()
    };
    let (staged, sampler_coverage) = snapshot_and_run(
        state,
        pre_roll,
        &overrides,
        ExportScope::Mix,
        move |mut snapshot| {
            let sampler_coverage = std::mem::take(&mut snapshot.sampler_coverage);
            let staged = stage_offline_render(
                snapshot,
                &target,
                &overrides,
                &|_, _| {},
                &|_| Ok(()),
                render,
            )
            .map_err(String::from)?;
            Ok((staged, sampler_coverage))
        },
    )
    .await?;
    staged.publish(state)?;
    Ok(OfflineRenderResult {
        path: output_path,
        sampler_coverage,
    })
}

/// Export the full mix. The invoke resolves once the WAV is published; a second
/// export started meanwhile supersedes this one.
#[tauri::command]
pub async fn render_offline(
    output_path: String,
    pre_roll: Option<f64>,
    sample_format: Option<SampleFormat>,
    dither: Option<bool>,
    state: State<'_, AppState>,
) -> Result<String, String> {
    let _timer = oc_diag::perf_counter("cmd.render_offline.ms").map(oc_diag::Timer::start);
    oc_diag::diag_info!(
        "cmd: render_offline output={output_path} pre_roll={pre_roll:?} format={sample_format:?} dither={dither:?}"
    );
    render_offline_off_thread(
        state.inner(),
        output_path,
        pre_roll,
        sample_format,
        dither,
        render_offline_snapshot,
    )
    .await
    .map(|result| result.path)
}

/// What the stems command reports once its set is published.
pub(crate) struct StemsSummary {
    stems: usize,
    frames: usize,
    loudness: Option<oc_engine::render::LoudnessReport>,
    /// What the mix did before any stem file was quantised.
    report: EncodeReport,
    /// Options every file in the set was written with.
    spec: EncodeSpec,
    /// Base names staged for publish, the mix file first.
    files: Vec<String>,
    sampler_coverage: SamplerCoverageReport,
}

/// A complete stem set and the document authority needed to publish it.
struct StagedStems {
    output: oc_engine::render::StagedStemExport,
    content_epoch: u64,
    generation: u64,
    cancel: Option<oc_engine::render_cancel::CancelToken>,
    export: Arc<AudioExport>,
    _native_job: Arc<crate::native_jobs::NativeJobGuard>,
}

impl StagedStems {
    fn publish(self, state: &AppState) -> Result<(), ExportError> {
        let inner = state.lock_inner();
        check_export_cancel(self.cancel.as_ref(), "publishing")?;
        check_publish_guard(&inner, self.content_epoch, self.generation)?;
        self.export
            .begin_publish()
            .map_err(|error| export_admission_error(error, "publishing"))?;
        self.output
            .publish("stems.json", None)
            .map(|_| ())
            .map_err(|error| ExportError::Failed(format!("failed to publish stems: {error}")))
    }
}

/// Render the mix and every stem into `staging`; nothing is published here.
pub(crate) fn render_stems_snapshot(
    snapshot: OfflineRenderSnapshot,
    staging: &Path,
) -> Result<StemsSummary, String> {
    render_stems_snapshot_with(
        snapshot,
        staging,
        None,
        &ExportOverrides::default(),
        &|_, _| {},
    )
    .map_err(String::from)
}

/// The same render with the dialog's stem name and export choices.
fn render_stems_snapshot_with(
    snapshot: OfflineRenderSnapshot,
    staging: &Path,
    stem_name: Option<&str>,
    overrides: &ExportOverrides,
    progress: &dyn Fn(ExportPhase, f32),
) -> Result<StemsSummary, ExportError> {
    let song = stem_name
        .map(str::to_string)
        .or_else(|| snapshot.project.name.clone())
        .filter(|name| !name.trim().is_empty())
        .unwrap_or_else(|| "untitled".into());
    let spec = resolve_export_options(&snapshot.project, snapshot.sample_rate, overrides)?;
    let mut plugin_instances = snapshot.plugin_instances;
    let cancel = snapshot.cancel.clone();
    let export = oc_engine::render::render_with_stem_groups(
        &snapshot.project,
        &snapshot.soundfont_path,
        &mut plugin_instances,
        oc_engine::render::RenderOptions {
            resource_root: snapshot.media.for_score(&snapshot.project)?,
            minimum_duration_seconds: crate::project_extent::section_seconds(&snapshot.project)?,
            pre_roll_seconds: snapshot.pre_roll,
            tail_seconds: snapshot.tail_seconds,
            cancel: snapshot.cancel,
            progress: snapshot.progress,
            ..oc_engine::render::RenderOptions::new(snapshot.sample_rate, snapshot.worker_options)
        },
        Default::default(),
        snapshot.stem_groups.as_ref(),
    )
    .map_err(ExportError::from)?;
    progress(ExportPhase::Encoding, 0.0);
    check_export_cancel(cancel.as_ref(), "encoding")?;
    let report = oc_engine::encode::measure(&export.mix, spec.depth());
    oc_engine::render::write_stems_export_with_cancel(
        &snapshot.project,
        staging,
        &song,
        &export,
        spec,
        cancel.as_ref(),
    )
    .map_err(|error| export_encoding_error(error, ExportError::Failed))?;
    let mut files = staged_file_names(staging)?;
    // The mix comes first so the finished page can name it without a search.
    let mix_prefix = format!("{song}-mix.");
    files.sort_by_key(|name| !name.starts_with(&mix_prefix));
    Ok(StemsSummary {
        stems: export.stems.len(),
        frames: export.mix.len() / 2,
        loudness: export.loudness,
        report,
        spec,
        files,
        sampler_coverage: snapshot.sampler_coverage,
    })
}

/// Base names staged for publish, in the order the directory lists them.
fn staged_file_names(staging: &Path) -> Result<Vec<String>, String> {
    let entries = std::fs::read_dir(staging)
        .map_err(|error| format!("failed to read '{}': {error}", staging.display()))?;
    let mut names = Vec::new();
    for entry in entries {
        let entry =
            entry.map_err(|error| format!("failed to read '{}': {error}", staging.display()))?;
        if let Some(name) = entry.file_name().to_str() {
            names.push(name.to_string());
        }
    }
    names.sort();
    Ok(names)
}

/// Render a snapshot into a staged set inside `directory`; runs off-lock.
fn stage_stems_export<F>(
    snapshot: OfflineRenderSnapshot,
    directory: &Path,
    render: F,
) -> Result<(StagedStems, StemsSummary), String>
where
    F: FnOnce(OfflineRenderSnapshot, &Path) -> Result<StemsSummary, String>,
{
    stage_stems_export_with(
        snapshot,
        directory,
        &|_, _| {},
        &|_| Ok(()),
        |snapshot, path| render(snapshot, path).map_err(ExportError::from),
    )
    .map_err(String::from)
}

/// The same staging with the dialog's progress and cancel checkpoints.
fn stage_stems_export_with<F>(
    snapshot: OfflineRenderSnapshot,
    directory: &Path,
    progress: &dyn Fn(ExportPhase, f32),
    checkpoint: &dyn Fn(&str) -> Result<(), ExportError>,
    render: F,
) -> Result<(StagedStems, StemsSummary), ExportError>
where
    F: FnOnce(OfflineRenderSnapshot, &Path) -> Result<StemsSummary, ExportError>,
{
    checkpoint("start")?;
    checkpoint("preparation")?;
    let staged = StagedStems {
        output: oc_engine::render::StagedStemExport::new(directory)?,
        content_epoch: snapshot.content_epoch,
        generation: snapshot.generation,
        cancel: snapshot.cancel.clone(),
        export: Arc::clone(&snapshot.export),
        _native_job: Arc::clone(&snapshot.native_job),
    };
    progress(ExportPhase::Rendering, 0.0);
    let summary = render(snapshot, staged.output.path())?;
    checkpoint("encoding")?;
    Ok((staged, summary))
}

/// Export every track and bus stem off the command thread. The invoke resolves
/// once the whole set is published; a newer export supersedes this one.
#[tauri::command]
pub async fn render_stems(
    directory: String,
    pre_roll: Option<f64>,
    state: State<'_, AppState>,
) -> Result<serde_json::Value, String> {
    let _timer = oc_diag::perf_counter("cmd.render_stems.ms").map(oc_diag::Timer::start);
    oc_diag::diag_info!("cmd: render_stems dir={directory} pre_roll={pre_roll:?}");
    render_stems_off_thread(state.inner(), directory, pre_roll, render_stems_snapshot).await
}

pub(crate) async fn render_stems_off_thread<F>(
    state: &AppState,
    directory: String,
    pre_roll: Option<f64>,
    render: F,
) -> Result<serde_json::Value, String>
where
    F: FnOnce(OfflineRenderSnapshot, &Path) -> Result<StemsSummary, String>
        + std::marker::Send
        + 'static,
{
    let target = directory.clone();
    let (staged, summary) = snapshot_and_run(
        state,
        pre_roll,
        &ExportOverrides::default(),
        ExportScope::Stems,
        move |snapshot| stage_stems_export(snapshot, Path::new(&target), render),
    )
    .await?;
    staged.publish(state)?;
    let mut result = serde_json::json!({
        "directory": directory,
        "manifest": Path::new(&directory).join("stems.json"),
        "stems": summary.stems,
        "frames": summary.frames,
        "loudness": summary.loudness,
    });
    if !summary.sampler_coverage.is_empty() {
        result["sampler_coverage"] = serde_json::json!(summary.sampler_coverage);
    }
    Ok(result)
}

/// Export the mix, or the mix plus stems, with the dialog's choices.
///
/// Progress arrives as `export-progress` events at the checkpoints a render
/// passes; Cancel stops at the next one and nothing is published.
#[tauri::command]
pub async fn render_audio(
    app: tauri::AppHandle,
    request: RenderAudioRequest,
    state: State<'_, AppState>,
) -> Result<RenderAudioResult, ExportError> {
    let _timer = oc_diag::perf_counter("cmd.render_audio.ms").map(oc_diag::Timer::start);
    oc_diag::diag_info!(
        "cmd: render_audio scope={:?} output={:?} dir={:?} options={:?}",
        request.scope,
        request.output_path,
        request.directory,
        request.options
    );
    match request.scope {
        ExportScope::Mix => render_mix_off_thread(state.inner(), request, Some(app)).await,
        ExportScope::Stems => render_stem_set_off_thread(state.inner(), request, Some(app)).await,
    }
}

/// Render the master mix on the blocking pool, then publish it under the guards.
pub(crate) async fn render_mix_off_thread(
    state: &AppState,
    request: RenderAudioRequest,
    app: Option<tauri::AppHandle>,
) -> Result<RenderAudioResult, ExportError> {
    let export = state.claim_audio_export(request.export_id.as_deref())?;
    check_export_cancel(Some(&export.token()), "preparation")?;
    let output_path = request.output_path.clone().ok_or_else(|| {
        "the mix scope needs an output path; choose where the file goes".to_string()
    })?;
    let overrides = request.options;
    let mut snapshot = capture_export_snapshot(
        state,
        request.pre_roll,
        &overrides,
        ExportScope::Mix,
        export,
    )?;
    let export_id = snapshot.export.id();
    let generation = snapshot.generation;
    let sampler_coverage = std::mem::take(&mut snapshot.sampler_coverage);
    let cancel = snapshot
        .cancel
        .clone()
        .ok_or_else(|| "the export did not claim a cancel token".to_string())?;
    let staged = {
        let app = app.clone();
        let export_id = export_id.clone();
        let target = output_path.clone();
        tauri::async_runtime::spawn_blocking(move || {
            let progress = progress_reporter(app, export_id, generation);
            snapshot.progress = Some(engine_progress(Arc::clone(&progress)));
            let checkpoint = cancel_checkpoint(cancel);
            let result = stage_offline_render(
                snapshot,
                &target,
                &overrides,
                &*progress,
                &checkpoint,
                render_offline_snapshot,
            );
            if matches!(&result, Err(ExportError::Cancelled(_))) {
                progress(ExportPhase::Cancelled, 0.0);
            }
            result
        })
        .await
        .map_err(|error| format!("Render task failed: {error}"))??
    };
    let progress = progress_reporter(app, export_id, generation);
    let report = staged.report;
    let frames = staged.frames;
    let spec = staged.spec;
    progress(ExportPhase::Publishing, 0.0);
    let result = staged.publish(state);
    if matches!(&result, Err(ExportError::Cancelled(_))) {
        progress(ExportPhase::Cancelled, 0.0);
    }
    result?;
    progress(ExportPhase::Done, 1.0);
    Ok(mix_result(
        &PathBuf::from(&output_path),
        frames,
        spec,
        report,
        sampler_coverage,
    ))
}

/// Render the mix and its stem set, then publish the whole set under the guards.
pub(crate) async fn render_stem_set_off_thread(
    state: &AppState,
    request: RenderAudioRequest,
    app: Option<tauri::AppHandle>,
) -> Result<RenderAudioResult, ExportError> {
    let export = state.claim_audio_export(request.export_id.as_deref())?;
    check_export_cancel(Some(&export.token()), "preparation")?;
    let directory = request
        .directory
        .clone()
        .ok_or_else(|| "the stems scope needs a folder; choose where the set goes".to_string())?;
    let overrides = request.options;
    let stem_name = request.stem_name.clone();
    let mut snapshot = capture_export_snapshot(
        state,
        request.pre_roll,
        &overrides,
        ExportScope::Stems,
        export,
    )?;
    let export_id = snapshot.export.id();
    let generation = snapshot.generation;
    let cancel = snapshot
        .cancel
        .clone()
        .ok_or_else(|| "the export did not claim a cancel token".to_string())?;
    let (staged, summary) = {
        let app = app.clone();
        let export_id = export_id.clone();
        let target = directory.clone();
        tauri::async_runtime::spawn_blocking(move || {
            let progress = progress_reporter(app, export_id, generation);
            snapshot.progress = Some(engine_progress(Arc::clone(&progress)));
            let checkpoint = cancel_checkpoint(cancel);
            let name = stem_name;
            let result = stage_stems_export_with(
                snapshot,
                Path::new(&target),
                &*progress,
                &checkpoint,
                |snapshot, staging| {
                    render_stems_snapshot_with(
                        snapshot,
                        staging,
                        name.as_deref(),
                        &overrides,
                        &*progress,
                    )
                },
            );
            if matches!(&result, Err(ExportError::Cancelled(_))) {
                progress(ExportPhase::Cancelled, 0.0);
            }
            result
        })
        .await
        .map_err(|error| format!("Render task failed: {error}"))??
    };
    let progress = progress_reporter(app, export_id, generation);
    progress(ExportPhase::Publishing, 0.0);
    let result = staged.publish(state);
    if matches!(&result, Err(ExportError::Cancelled(_))) {
        progress(ExportPhase::Cancelled, 0.0);
    }
    result?;
    progress(ExportPhase::Done, 1.0);

    let directory_path = Path::new(&directory);
    let mut files: Vec<String> = summary
        .files
        .iter()
        .filter(|name| name.as_str() != "stems.json")
        .map(|name| directory_path.join(name).display().to_string())
        .collect();
    let mix = files
        .iter()
        .position(|path| path.contains("-mix."))
        .map(|index| files.remove(index));
    let path = mix.clone().unwrap_or_else(|| directory.clone());
    if let Some(mix) = mix {
        files.insert(0, mix);
    }
    let bytes = files.iter().map(|file| file_bytes(file)).sum();
    Ok(RenderAudioResult {
        scope: ExportScope::Stems,
        path,
        files,
        stems: summary.stems,
        bytes,
        frames: summary.frames,
        sample_rate: summary.spec.sample_rate,
        container: summary.spec.container,
        depth: summary.spec.depth(),
        dither: summary.spec.dither(),
        peak_dbfs: summary.report.pre_clamp_peak_dbfs,
        true_peak_dbfs: summary.report.pre_clamp_true_peak_dbfs,
        above_full_scale: summary.report.above_full_scale,
        clipped: summary.report.clipped,
        sampler_coverage: summary.sampler_coverage,
    })
}

/// True when `path` already holds a file the export would replace.
#[tauri::command]
pub fn export_target_exists(path: String) -> bool {
    Path::new(&path).exists()
}

/// Show a published file in the platform's file manager.
#[tauri::command]
pub fn reveal_export(path: String) -> Result<(), String> {
    crate::diagnostics::reveal_in_file_manager(&path)
}

/// Reserve an identity so Cancel can reach setup before the render invoke.
#[tauri::command]
pub fn begin_audio_export(state: State<'_, AppState>) -> Result<String, String> {
    state.reserve_audio_export()
}

/// Ask the named export to stop before publication.
#[tauri::command]
pub fn cancel_export(export_id: Option<String>, state: State<'_, AppState>) -> bool {
    state.request_export_cancel(export_id.as_deref())
}

/// Agent range render: a window in seconds or bars, plus an optional track
/// subset and per-track stems. The project lock is released before rendering
/// and CLAP instances are forked so the editor and UI playback keep their state.
#[derive(Debug, Serialize)]
pub struct RangeEncodingReport {
    pub peak_dbfs: Option<f64>,
    pub true_peak_dbfs: Option<f64>,
    pub above_full_scale: bool,
    pub clipped: bool,
}

impl From<oc_engine::encode::EncodeReport> for RangeEncodingReport {
    fn from(report: oc_engine::encode::EncodeReport) -> Self {
        let audible = report.pre_clamp_peak_dbfs.is_finite();
        Self {
            peak_dbfs: audible.then_some(report.pre_clamp_peak_dbfs),
            true_peak_dbfs: (audible && report.pre_clamp_true_peak_dbfs.is_finite())
                .then_some(report.pre_clamp_true_peak_dbfs),
            above_full_scale: report.above_full_scale,
            clipped: report.clipped,
        }
    }
}

#[derive(Debug, Serialize)]
pub struct RangeStemFile {
    pub track_index: usize,
    pub name: String,
    pub path: String,
    pub frames: usize,
    pub sample_rate: u32,
    pub channels: u16,
    pub pre_encode: RangeEncodingReport,
}

#[derive(Debug, Serialize)]
pub struct RangeSignalFile {
    pub(crate) tap: crate::render_clock::RenderTap,
    pub target: String,
    pub path: String,
    pub pre_encode: RangeEncodingReport,
}

#[derive(Debug, Clone, Default)]
pub struct RangeRequest {
    /// Authored names, resolved to the matching fader stages during lowering.
    pub capture_buses: Vec<String>,
    pub capture_detectors: Vec<String>,
    pub capture_stages: Vec<String>,
    pub start_s: Option<f64>,
    pub end_s: Option<f64>,
    pub start_bar: Option<u32>,
    pub end_bar: Option<u32>,
    pub tracks: Option<Vec<usize>>,
    pub stems: bool,
    pub pre_roll: Option<f64>,
    pub float_wav: bool,
}

impl RangeRequest {
    fn tap_count(&self) -> usize {
        self.capture_buses.len() + self.capture_detectors.len() + self.capture_stages.len()
    }
}

/// Optional target-isolation and dry-signal overrides for [`audition_range`].
/// Kept separate from [`RangeRequest`] so existing callers stay unchanged.
#[derive(Debug, Clone, Default)]
pub struct RangeFilter {
    pub(crate) resolved_on: Option<super::DocumentBase>,
    pub(crate) tap: Option<oc_dsl::authored::lowering::contributions::OutputTap>,
    pub(crate) signal_selector: Option<String>,
    pub exclude_tracks: Option<Vec<usize>>,
    pub clip_id: Option<u64>,
    pub placement_id: Option<u64>,
    pub instrument_id: Option<u64>,
    pub output_id: Option<u64>,
    pub dry: bool,
}

impl RangeFilter {
    pub(crate) fn is_targeted(&self) -> bool {
        self.clip_id.is_some()
            || self.placement_id.is_some()
            || self.instrument_id.is_some()
            || self.output_id.is_some()
    }
}

#[derive(Debug, Serialize)]
pub struct RangeRenderResult {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub clip_evidence: Option<ClipEvidence>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub manifest_path: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub manifest_sha256: Option<String>,
    pub path: String,
    pub start_s: f64,
    pub end_s: f64,
    pub start_bar: Option<u32>,
    pub end_bar: Option<u32>,
    pub sample_rate: u32,
    pub frames: usize,
    pub duration_s: f64,
    pub tracks: Vec<usize>,
    pub stems: Vec<RangeStemFile>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub signal_stems: Vec<RangeSignalFile>,
    pub pre_encode: RangeEncodingReport,
    /// True when a qualified complete or bounded cached timeline answers the
    /// request without re-synthesising a source.
    pub cache_hit: bool,
    /// Absolute mixer start for a finite-history audition, absent on exact slices.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub audition_start_s: Option<f64>,
    /// How a `tracks` window was assembled; null for a full-mix window.
    pub window: Option<&'static str>,
    /// The bus whose return this file contains, when one was requested.
    pub bus: Option<String>,
    /// True when one or more SFZ sampler layers referenced missing sample files.
    #[serde(default, skip_serializing_if = "is_false")]
    pub partial_render: bool,
    /// Structured missing SFZ sample diagnostics when `partial_render` is true.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub missing_sfz_samples: Vec<oc_engine::authored_routes::MissingSfzSample>,
    #[serde(skip_serializing_if = "SamplerCoverageReport::is_empty")]
    pub sampler_coverage: SamplerCoverageReport,
}

/// Binds an excerpt to the working document that actually rendered it.
/// The original output and the conversation's compressed copy may differ.
#[derive(Debug, Serialize)]
pub struct ClipEvidence {
    /// The authored address, never a generated score node or file path.
    #[serde(skip_serializing_if = "Option::is_none")]
    signal_selector: Option<String>,
    project_id: String,
    revision: u64,
    content_epoch: u64,
    provisional: bool,
    dsl_sha: String,
    output_sha256: Option<String>,
}

/// Resolve a seconds pair or a notated bar pair (`end_bar` exclusive) through
/// the project clock; section repeats are not unrolled, so use seconds for those.
fn range_seconds(
    project: &ast::Project,
    authored: Option<&crate::state::clip_document::ClipDocument>,
    request: &RangeRequest,
    filter: Option<&RangeFilter>,
) -> Result<(f64, f64), String> {
    match (
        request.start_s,
        request.end_s,
        request.start_bar,
        request.end_bar,
    ) {
        (Some(start), Some(end), None, None) => Ok((start, end)),
        (None, None, Some(start_bar), Some(end_bar)) => {
            if start_bar == 0 || end_bar == 0 {
                return Err("bars are one-indexed".into());
            }
            if end_bar <= start_bar {
                return Err("end_bar must be after start_bar".into());
            }
            let clock = ProjectClock::new(&project.properties)?;
            let start = clock
                .seconds_at_quarter(clock.quarter_notes_at(&BarBeat::new(start_bar, 1, 0))?)?;
            let end =
                clock.seconds_at_quarter(clock.quarter_notes_at(&BarBeat::new(end_bar, 1, 0))?)?;
            Ok((start, end))
        }
        (None, None, None, None) => {
            let (Some(document), Some(id)) = (authored, filter.and_then(|f| f.placement_id)) else {
                return Err("provide start/end seconds or start_bar/end_bar, not both".into());
            };
            let (row, slot) = crate::state::clip_document::ClipSession::placement_slot(
                document.session.as_ref(),
                &document.project,
                oc_dsl::authored::PlacementId(id),
            )
            .ok_or_else(|| format!("placement:{id} not found"))?;
            let invalid = || format!("placement:{id} has no valid time window");
            let clock = document.project.prepared_clock().ok_or_else(invalid)?;
            let (start, end) = clock
                .placement_window(&document.project.tracks[row].placements[slot])
                .ok_or_else(invalid)?;
            Ok((
                clock.seconds_at(start).ok_or_else(invalid)?,
                clock.seconds_at(end).ok_or_else(invalid)?,
            ))
        }
        _ => Err("provide start/end seconds or start_bar/end_bar, not both".into()),
    }
}

#[cfg(test)]
pub fn render_range(
    output_path: String,
    request: RangeRequest,
    state: &AppState,
) -> Result<RangeRenderResult, String> {
    Ok(stage_window(Some(output_path), request, None, state, None)?
        .publish(false)?
        .rendered)
}

/// The agent-facing range render: the narrow-window guard runs before the
/// window renders. `ocp render`, the panel's previews and a plain
/// `render_range` never reach this, so nothing a human drives is counted.
#[cfg(test)]
pub fn render_range_for_agent(
    output_path: String,
    request: RangeRequest,
    bus: Option<String>,
    state: &AppState,
) -> Result<RangeRenderResult, String> {
    render_range_for_agent_filtered(output_path, request, None, bus, state, false)
}

#[cfg(test)]
pub fn render_range_for_agent_filtered(
    output_path: String,
    request: RangeRequest,
    filter: Option<&RangeFilter>,
    bus: Option<String>,
    state: &AppState,
    require_canonical_output: bool,
) -> Result<RangeRenderResult, String> {
    render_range_for_agent_controlled(
        output_path,
        request,
        filter,
        bus,
        state,
        RangeRenderControl {
            require_canonical_output,
            ..Default::default()
        },
    )
}

type PublicationCheck<'a> = &'a dyn Fn(&crate::state::AppStateInner) -> Result<(), String>;

#[derive(Default)]
pub(crate) struct RangeRenderControl<'a> {
    pub require_canonical_output: bool,
    pub cancellation: Option<Arc<std::sync::atomic::AtomicBool>>,
    pub before_publish: Option<PublicationCheck<'a>>,
}

pub(crate) fn render_range_for_agent_controlled(
    output_path: String,
    request: RangeRequest,
    filter: Option<&RangeFilter>,
    bus: Option<String>,
    state: &AppState,
    control: RangeRenderControl<'_>,
) -> Result<RangeRenderResult, String> {
    let (revision, window_s, bar_s) = {
        let inner = state.lock_inner();
        let (start, end) =
            range_seconds(&inner.project, inner.authored.as_ref(), &request, filter)?;
        (inner.revision, end - start, bar_seconds(&inner.project))
    };
    state.window_guard().admit(revision, window_s, bar_s)?;
    Ok(stage_window_filtered(
        Some(output_path),
        request,
        filter,
        bus.as_deref(),
        state,
        control.cancellation,
        control.require_canonical_output,
    )?
    .publish_checked(false, control.before_publish)?
    .rendered)
}

/// One bar of the project at its opening tempo, for the narrow-window guard.
fn bar_seconds(project: &ast::Project) -> Option<f64> {
    let clock = ProjectClock::new(&project.properties).ok()?;
    let start = clock
        .seconds_at_quarter(clock.quarter_notes_at(&BarBeat::new(1, 1, 0)).ok()?)
        .ok()?;
    let end = clock
        .seconds_at_quarter(clock.quarter_notes_at(&BarBeat::new(2, 1, 0)).ok()?)
        .ok()?;
    (end > start).then_some(end - start)
}

enum RangeOutput {
    Files(RangeFiles),
    Scratch(ScratchRender),
}

struct StagedWindow<'a> {
    state: &'a AppState,
    rendered: RangeRenderResult,
    samples: Vec<f32>,
    output: RangeOutput,
    grid: crate::render_grid::RenderGrid,
    revision: u64,
    epoch: u64,
    file_path: Option<PathBuf>,
    device_rate: u32,
    eager_revision: Option<u64>,
    eager_hit: bool,
    cache: RenderCache,
    cacheable: bool,
    row_key: Option<Vec<usize>>,
    _render_guard: Option<std::sync::MutexGuard<'a, ()>>,
    foreground: EagerForeground,
    native_job: crate::native_jobs::NativeJobGuard,
}

#[derive(Debug)]
struct PublishedWindow {
    rendered: RangeRenderResult,
    source_render: Option<String>,
    source_render_sha256: Option<String>,
    source_render_unavailable: bool,
}

impl StagedWindow<'_> {
    fn publish(self, archive_handoff: bool) -> Result<PublishedWindow, String> {
        self.publish_checked(archive_handoff, None)
    }

    fn publish_checked(
        mut self,
        archive_handoff: bool,
        before_publish: Option<PublicationCheck<'_>>,
    ) -> Result<PublishedWindow, String> {
        // Prepare the immutable archive copy before the same commit decision
        // as the explicit output. An implicit audition already owns its copy.
        let source = if archive_handoff && matches!(self.output, RangeOutput::Files(_)) {
            stage_audition_source(&self.samples, self.rendered.sample_rate, &self.grid).map(
                |scratch| {
                    let digest = self
                        .rendered
                        .clip_evidence
                        .as_ref()
                        .and_then(|_| crate::project_data::content_sha256(scratch.path()));
                    Some((scratch, digest))
                },
            )
        } else {
            Ok(None)
        };

        let cache_ready = self.cache.retains_range_audio();
        let mut inner = self.state.lock_inner();
        if self.native_job.cancel_token().is_cancelled() {
            return Err(oc_engine::render_cancel::CANCELLED_MESSAGE.into());
        }
        if inner.revision != self.revision
            || inner.content_epoch != self.epoch
            || inner.file_path != self.file_path
            || inner.audio.sample_rate != self.device_rate
            || (self.eager_hit
                && (self.eager_revision != Some(inner.eager.revision())
                    || !inner.can_prepare_audition()))
        {
            return Err("The project changed during rendering. Render the new revision.".into());
        }
        if let Some(check) = before_publish {
            check(&inner)?;
        }
        let retained = match self.output {
            RangeOutput::Scratch(scratch) => {
                let path = scratch.publish(archive_handoff)?;
                self.rendered.path = path.display().to_string();
                Ok(archive_handoff.then(|| {
                    let digest = self
                        .rendered
                        .clip_evidence
                        .as_ref()
                        .and_then(|evidence| evidence.output_sha256.clone());
                    (path, digest)
                }))
            }
            RangeOutput::Files(ref mut files) => {
                files.publish()?;
                source.and_then(|source| {
                    source
                        .map(|(scratch, digest)| scratch.publish(true).map(|path| (path, digest)))
                        .transpose()
                })
            }
        };
        inner.eager.worker.remember_ready_media(&mut self.cache);
        if cache_ready && self.cacheable {
            self.state.store_range_cache_locked(
                crate::commands::DocumentBase::capture(&inner),
                self.rendered.sample_rate,
                self.row_key,
                self.cache,
            );
        }
        drop(self.foreground);
        if self.eager_revision == Some(inner.eager.revision()) && inner.can_prepare_audition() {
            inner
                .eager
                .heard(self.rendered.start_s, self.rendered.end_s, self.eager_hit);
        }
        drop(inner);
        let (source_render, source_render_sha256, source_render_unavailable) = match retained {
            Ok(Some((path, digest))) => (Some(path.display().to_string()), digest, false),
            Ok(None) => (None, None, false),
            Err(error) => {
                log::warn!("audition source handoff unavailable: {error}");
                (None, None, true)
            }
        };
        Ok(PublishedWindow {
            rendered: self.rendered,
            source_render,
            source_render_sha256,
            source_render_unavailable,
        })
    }
}

fn prepares_master(
    output_path: Option<&str>,
    request: &RangeRequest,
    filter: Option<&RangeFilter>,
    bus: Option<&str>,
) -> bool {
    output_path.is_none()
        && bus.is_none()
        && request.tracks.is_none()
        && !request.stems
        && request.pre_roll.unwrap_or_default() == 0.0
        && filter.is_none_or(|filter| {
            !filter.dry && !filter.is_targeted() && filter.exclude_tracks.is_none()
        })
}

pub(crate) fn range_sample(seconds: f64, sample_rate: u32) -> u64 {
    (seconds * f64::from(sample_rate)).round() as u64
}

/// Render, encode and fingerprint the mix and stems without holding the
/// document lock. An audition also prepares its inline clip before publishing.
#[cfg(test)]
fn stage_window<'a>(
    output_path: Option<String>,
    request: RangeRequest,
    bus: Option<&str>,
    state: &'a AppState,
    cancellation: Option<Arc<std::sync::atomic::AtomicBool>>,
) -> Result<StagedWindow<'a>, String> {
    stage_window_filtered(output_path, request, None, bus, state, cancellation, false)
}

fn stage_window_filtered<'a>(
    output_path: Option<String>,
    mut request: RangeRequest,
    filter: Option<&RangeFilter>,
    bus: Option<&str>,
    state: &'a AppState,
    cancellation: Option<Arc<std::sync::atomic::AtomicBool>>,
    require_canonical_output: bool,
) -> Result<StagedWindow<'a>, String> {
    if bus.is_some()
        && (request.tracks.is_some()
            || filter.is_some_and(|f| f.exclude_tracks.is_some() || f.is_targeted()))
    {
        return Err("A bus tap renders the whole graph. Omit target and track selectors.".into());
    }
    if let (Some(start), Some(end)) = (request.start_s, request.end_s)
        && (!start.is_finite() || !end.is_finite() || start < 0.0)
    {
        return Err("range start/end must be finite and start >= 0".into());
    }
    if request.float_wav
        && let Some(path) = output_path.as_deref()
        && !Path::new(path)
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("wav"))
    {
        return Err("float_wav requires a .wav output path".into());
    }
    if let Some(output) = output_path.as_deref().map(Path::new)
        && let Some(parent) = output
            .parent()
            .filter(|parent| !parent.as_os_str().is_empty())
        && !parent.is_dir()
    {
        return Err(format!(
            "output directory '{}' does not exist",
            parent.display()
        ));
    }

    let output_files = output_path
        .as_deref()
        .map(|path| RangeFiles::new(Path::new(path), require_canonical_output))
        .transpose()?;

    let foreground = state.eager.foreground();
    let prepare_master = prepares_master(output_path.as_deref(), &request, filter, bus);
    let synchronize = output_path.is_some()
        && bus.is_none()
        && request.tracks.is_none()
        && request.stems
        && request.float_wav
        && filter.is_none_or(|filter| {
            !filter.is_targeted() && !filter.dry && filter.exclude_tracks.is_none()
        });
    if request.tap_count() > 0 {
        if !synchronize {
            return Err("Synchronized taps require full-mix float WAV stems with no isolation or dry filter".into());
        }
        if request.tap_count() > crate::render_clock::MAX_EXPLICIT_TAPS
            || request.capture_buses.iter().enumerate().any(|(i, name)| {
                name.trim().is_empty() || request.capture_buses[..i].contains(name)
            })
        {
            return Err("Choose up to 16 distinct nonempty synchronized taps".into());
        }
    }
    // Both single-return audition and simultaneous export resolve the authored
    // bus to its post-fader stage in the same captured document.
    if let Some(name) = bus {
        request.capture_buses.push(name.to_owned());
    }
    let plugins = fork_offline_plugin_instances_with_cancel(
        state,
        cancellation.unwrap_or_default(),
        None,
        OfflinePurpose::Window {
            request: &request,
            filter,
            reuse_master: prepare_master,
            synchronized: synchronize,
        },
    )?;
    let cancel = plugins.native_job.cancel_token();
    let (
        project,
        sample_rate,
        soundfont_path,
        resource_root,
        mut instances,
        range_base,
        eager_revision,
        publication,
        start,
        end,
        missing_sfz_samples,
        sampler_coverage,
    ) = {
        let inner = state.lock_inner();
        plugins.validate(&inner)?;
        let missing_sfz_samples = plugins.missing_sfz_samples;
        let sampler_coverage = plugins.sampler_coverage;
        let project = plugins
            .prepared_master
            .as_ref()
            .map(|(_, score)| Arc::clone(score))
            .or_else(|| plugins.project.map(Arc::new))
            .unwrap_or_else(|| Arc::new(inner.project.clone()));
        if plugins.rows.is_none()
            && let Some(tracks) = &request.tracks
        {
            if tracks.is_empty() {
                return Err("track subset must not be empty".into());
            }
            if let Some(index) = tracks.iter().find(|index| **index >= project.tracks.len()) {
                return Err(format!("track {index} out of range"));
            }
        }
        let (start, end) = range_seconds(&project, inner.authored.as_ref(), &request, filter)?;
        let instances = plugins.instances;
        let resource_root = plugins.media;
        (
            project,
            plugins.sample_rate,
            inner.audio.soundfont_path.clone().unwrap_or_default(),
            resource_root,
            instances,
            crate::commands::DocumentBase::capture(&inner),
            (prepare_master && inner.can_prepare_audition()).then(|| inner.eager.revision()),
            inner.authored.as_ref().map(|_| {
                (
                    crate::state::clip_document::EditSource::capture(&inner),
                    crate::render_clock::document_id(&inner),
                    inner.revision,
                    inner.content_epoch,
                    inner.transaction.is_some(),
                )
            }),
            start,
            end,
            missing_sfz_samples,
            sampler_coverage,
        )
    };

    let epoch = range_base.content_epoch;
    // Hash the captured publication outside the state lock. The indexed
    // reader caches its file digest across auditions of this revision.
    let mut evidence =
        if let Some((text, project_id, revision, content_epoch, provisional)) = publication {
            Some(ClipEvidence {
                signal_selector: filter.and_then(|f| f.signal_selector.clone()),
                project_id,
                revision,
                content_epoch,
                provisional,
                dsl_sha: text
                    .source_sha256()
                    .ok_or("Cannot fingerprint audition source")?,
                output_sha256: None,
            })
        } else {
            None
        };

    if !start.is_finite() || !end.is_finite() || start < 0.0 {
        return Err("range start/end must be finite and start >= 0".into());
    }
    if end <= start {
        return Err("range end must be after range start".into());
    }
    if end - start > 600.0 {
        return Err("range length must not exceed 600 seconds".into());
    }
    let start_sample = range_sample(start, sample_rate);
    let end_sample = range_sample(end, sample_rate);
    if end_sample <= start_sample {
        return Err("range is shorter than one sample at this sample rate".into());
    }
    // The authored projection has already selected placements and their
    // detector feeds. Only a score document uses physical track indices.
    let tracks = if plugins.rows.is_none() {
        if let Some(excluded) = filter.and_then(|f| f.exclude_tracks.as_ref()) {
            if request.tracks.is_some() {
                return Err("provide tracks or exclude_tracks, not both".into());
            }
            if let Some(index) = excluded
                .iter()
                .find(|index| **index >= project.tracks.len())
            {
                return Err(format!("track {index} out of range"));
            }
            let kept: Vec<usize> = (0..project.tracks.len())
                .filter(|i| !excluded.contains(i))
                .collect();
            if kept.is_empty() {
                return Err("exclude_tracks removed every track".into());
            }
            Some(kept)
        } else {
            request.tracks.clone()
        }
    } else {
        None
    };
    let mut project = project;
    if filter.is_some_and(|f| f.dry) && plugins.rows.is_none() {
        let project = Arc::make_mut(&mut project);
        for track in &mut project.tracks {
            track.effects.clear();
        }
        for bus in &mut project.buses {
            bus.effects.clear();
        }
        if let Some(master) = &mut project.master {
            master.effects.clear();
        }
    }

    let mut export_spec = EncodeSpec::for_project(&project, sample_rate);
    if request.float_wav {
        export_spec.container = ast::ExportContainer::Wav;
        export_spec.wav.depth = ast::SampleFormat::F32;
        export_spec.wav.dither = false;
    }
    let scratch_bytes = if output_path.is_none() {
        export_spec.container = ast::ExportContainer::Wav;
        let bytes = (end_sample - start_sample)
            .saturating_mul(u64::from(export_spec.channels) * 4)
            .saturating_add(4096);
        ScratchRender::check_size(bytes)?;
        Some(bytes)
    } else {
        None
    };
    // A bus tap renders the master path too, then writes one bus return. The
    // graph is never muted: a sidechain key on another track must keep
    // ducking the return that is being observed.
    let signal_taps = plugins
        .rows
        .as_ref()
        .map(|rows| rows.signal_taps.as_slice())
        .unwrap_or_default();
    use oc_dsl::authored::lowering::contributions::TapNode;
    let row_tap = plugins.rows.as_ref().and_then(|rows| rows.row_tap.as_ref());
    let tapped_bus = match row_tap {
        Some(TapNode::Bus(slot)) => Some(
            project
                .buses
                .get(*slot)
                .ok_or("Missing selected insert stage")?
                .name
                .as_str(),
        ),
        _ => bus.map(|name| signal_taps.first().map_or(name, |tap| tap.node.as_str())),
    };
    if let Some(bus) = tapped_bus
        && !project.buses.iter().any(|candidate| candidate.name == bus)
    {
        return Err(format!("no bus named '{bus}' in this project"));
    }
    let row_key = plugins
        .rows
        .as_ref()
        .and_then(RangeRows::cache_key)
        .map(<[_]>::to_vec);
    let capture_clock = synchronize && evidence.is_some();
    if bus.is_none()
        && request.tap_count() > 0
        && (!capture_clock || signal_taps.len() != request.tap_count())
    {
        return Err("Synchronized signal capture requires an authored clip project".into());
    }
    let cacheable =
        !capture_clock && !filter.is_some_and(|f| f.dry || f.is_targeted() || f.tap.is_some());
    let range = RangeRenderRequest {
        start_sample,
        end_sample,
        tracks,
        stems: request.stems,
    };
    let root = resource_root.for_score(&project)?.map(Path::to_owned);
    let prepared = eager_revision.and_then(|revision| {
        state.eager.try_read(
            &EagerInput {
                revision,
                project: Arc::clone(&project),
                soundfont: soundfont_path.clone(),
                resource_root: root.clone(),
                sample_rate,
                pre_roll_seconds: 0.0,
            },
            &range,
        )
    });
    let eager_hit = prepared.is_some();
    let mut signals = Vec::new();
    let mut stage_trims = Vec::new();
    let (mut rendered, mut cache, render_guard, timing) = if let Some(rendered) = prepared {
        (rendered, RenderCache::new(), None, None)
    } else {
        let render_guard = state.lock_range_render();
        let mut cache = if cacheable {
            state.take_range_cache(range_base, sample_rate, row_key.as_deref())
        } else {
            RenderCache::new()
        };
        cache.set_worker_options(crate::gui_settings::load().worker_options());
        cache.set_resource_root(root);
        if let Some(revision) = eager_revision
            && cacheable
        {
            state.eager.capture_ready_media(revision, &mut cache);
        }
        cache.set_cancel_token(cancel.clone());
        // Plain stem bundles retain the offline file origin. A listening
        // window or a clocked capture addresses authored project frames.
        use oc_engine::render_cache::RangeOrigin;
        cache.set_range_origin(if request.stems && !capture_clock && tapped_bus.is_none() {
            RangeOrigin::OfflineFile
        } else {
            RangeOrigin::Project
        });
        // An export can leave an explicit arrangement floor on this cache.
        cache.set_minimum_duration(0.0)?;
        cache.set_pre_roll_seconds(request.pre_roll.unwrap_or(0.0))?;
        let (rendered, timing) = if let Some(TapNode::Physical(index)) = row_tap {
            let audio = cache.render_track_tap_range(
                &project,
                &soundfont_path,
                sample_rate,
                &mut instances,
                *index,
                start_sample,
                end_sample,
            )?;
            (
                oc_engine::render_cache::RangeRenderOutput {
                    frames: audio.len() / 2,
                    audio,
                    sample_rate,
                    stems: Vec::new(),
                    tracks: vec![*index],
                    cache_hit: false,
                    audition_start: None,
                    window: None,
                },
                None,
            )
        } else if capture_clock || tapped_bus.is_some() {
            // Read a single return on the same compensated clock as a retained
            // capture. Only the latter publishes a manifest and extra files.
            let names = match tapped_bus {
                Some(name) => vec![name.to_owned()],
                None => signal_taps
                    .iter()
                    .filter(|tap| tap.stage.is_none())
                    .map(|tap| tap.node.clone())
                    .collect(),
            };
            let stage_requests: Vec<_> = signal_taps
                .iter()
                .filter_map(|tap| tap.stage.as_ref().map(|stage| stage.graph.clone()))
                .collect();
            let (capture, dependencies, stages) = if capture_clock {
                let (capture, dependencies, stages) = cache.render_synchronized_range_with_stages(
                    &project,
                    &soundfont_path,
                    sample_rate,
                    &mut instances,
                    range,
                    &names,
                    &stage_requests,
                )?;
                (capture, Some(dependencies), stages)
            } else {
                (
                    cache.render_synchronized_range_with_buses(
                        &project,
                        &soundfont_path,
                        sample_rate,
                        &mut instances,
                        range,
                        &names,
                    )?,
                    None,
                    Vec::new(),
                )
            };
            let (mut rendered, timing, tracks, mut captured) = capture;
            if captured.len() != names.len()
                || captured
                    .iter()
                    .zip(&names)
                    .any(|((node, data), name)| node != name || data.len() != rendered.audio.len())
            {
                return Err("The synchronized bus taps do not match the requested window".into());
            }
            if tapped_bus.is_some() {
                let (_, audio) = captured.pop().ok_or("Missing synchronized bus return")?;
                rendered.audio = audio;
                (rendered, None)
            } else {
                if stages.len() != stage_requests.len()
                    || stages
                        .iter()
                        .zip(&stage_requests)
                        .any(|(stage, requested)| {
                            &stage.tap != requested || stage.samples.len() != rendered.audio.len()
                        })
                {
                    return Err("The synchronized stages do not match the requested window".into());
                }
                signals.extend(captured.into_iter().map(|(_, samples)| samples));
                for stage in stages {
                    stage_trims.push(stage.trim_frames);
                    signals.push(stage.samples);
                }

                (
                    rendered,
                    Some((
                        timing,
                        tracks,
                        dependencies.ok_or("Missing synchronized dependency facts")?,
                    )),
                )
            }
        } else {
            let render = if scratch_bytes.is_some() {
                RenderCache::render_audition_range
            } else {
                RenderCache::render_range
            };
            let rendered = render(
                &mut cache,
                &project,
                &soundfont_path,
                sample_rate,
                &mut instances,
                range,
            )?;
            (rendered, None)
        };
        (rendered, cache, Some(render_guard), timing)
    };
    if cancel.is_cancelled() {
        return Err(oc_engine::render_cancel::CANCELLED_MESSAGE.into());
    }
    let mut clock = match (
        capture_clock,
        timing,
        evidence.as_ref(),
        plugins.rows.as_ref(),
    ) {
        (true, Some((timing, tracks, dependencies)), Some(evidence), Some(rows)) => {
            use crate::render_clock::{FrameSpan, RenderClock};
            let span = FrameSpan {
                start_frame: start_sample,
                end_frame_exclusive: end_sample,
            };
            let captured_end = timing.program_end_frame.saturating_add(timing.tail_frames);
            let sources = rows
                .clock_sources(&tracks)
                .ok_or("Missing synchronized row provenance")?;
            let row_dependencies = rows
                .clock_dependencies(&dependencies.tracks)
                .ok_or("Missing synchronized row dependencies")?;
            Some(range_clock::ClockWriter::new(
                RenderClock {
                    capture_id: crate::autosave::new_session_id(),
                    project_id: evidence.project_id.clone(),
                    revision: evidence.revision,
                    content_epoch: evidence.content_epoch,
                    dsl_sha: evidence.dsl_sha.clone(),
                    musical_clock_sha256: Some(crate::render_clock::musical_clock_id(
                        &project.properties,
                    )?),
                    musical_grid: crate::render_clock::MusicalGrid::from_properties(
                        &project.properties,
                    ),
                    provisional: evidence.provisional,
                    dependency_scope: range_clock::dependency_scope(&project),
                    sample_rate,
                    channels: export_spec.channels,
                    requested: span,
                    realized: span,
                    project_origin_frame: 0,
                    file_start_frame: 0,
                    timing,
                    warmup_frames: start_sample
                        .min(captured_end)
                        .saturating_sub(timing.graph_start_frame),
                    zero_padded_frames: end_sample.saturating_sub(captured_end.max(start_sample)),
                    plugin_pre_roll_seconds: request.pre_roll.unwrap_or_default(),
                    partial_render: !missing_sfz_samples.is_empty(),
                },
                sources,
                dependencies.master,
                row_dependencies,
                dependencies
                    .buses
                    .into_iter()
                    .chain(dependencies.stages)
                    .collect(),
            ))
        }
        (false, None, _, _) => None,
        _ => return Err("Missing synchronized render provenance".into()),
    };
    let mut signal_taps = Vec::new();
    if let Some(mut rows) = plugins.rows {
        signal_taps = std::mem::take(&mut rows.signal_taps);
        for (stage, trim) in signal_taps
            .iter_mut()
            .filter_map(|tap| tap.stage.as_mut())
            .zip(stage_trims)
        {
            stage.provenance.tap_trim_frames = trim;
        }

        rows.publish(&mut rendered)?;
    }
    cache.clear_render_controls();
    let grid = crate::render_grid::RenderGrid::from_properties(&project.properties);
    let (mut destination, staged) = match (output_path.as_deref(), output_files, scratch_bytes) {
        (Some(path), Some(mut files), None) => {
            files.check()?;
            let staged = files.stage(Path::new(path));
            (RangeOutput::Files(files), staged)
        }
        (None, None, Some(bytes)) => {
            let scratch = ScratchRender::reserve(bytes)?;
            let staged = scratch.path().to_owned();
            (RangeOutput::Scratch(scratch), staged)
        }
        _ => return Err("Missing range output path".into()),
    };
    let output = output_path.as_deref().map(Path::new).unwrap_or(&staged);
    let audio = &rendered.audio;
    let pre_encode = RangeEncodingReport::from(oc_engine::encode::encode_to_file(
        &staged,
        &export_spec,
        audio,
    )?);
    crate::render_grid::write(&staged, &grid);
    let synchronized_hash =
        if let (Some(clock), RangeOutput::Files(files)) = (&mut clock, &mut destination) {
            Some(clock.record(
                range_clock::Signal::Master,
                output,
                &staged,
                pre_encode.peak_dbfs.is_none(),
                files,
                &cancel,
            )?)
        } else {
            None
        };
    if let Some(captured) = &mut evidence {
        captured.output_sha256 =
            synchronized_hash.or_else(|| crate::project_data::content_sha256(&staged));
    }

    let mut write_stem = |path: &Path,
                          buffer: &[f32],
                          signal: range_clock::Signal<'_>|
     -> Result<RangeEncodingReport, String> {
        let mut stem_spec = export_spec.with_dither_seed(oc_engine::encode::seed_for_name(
            export_spec.wav.dither_seed,
            path.file_name()
                .and_then(|name| name.to_str())
                .unwrap_or("stem"),
        ));
        stem_spec.container = ast::ExportContainer::Wav;
        if cancel.is_cancelled() {
            return Err(oc_engine::render_cancel::CANCELLED_MESSAGE.into());
        }
        let RangeOutput::Files(files) = &mut destination else {
            return Err("Stems require an explicit output path".into());
        };
        files.check()?;
        let staged_stem = files.stage(path);
        let pre_encode = RangeEncodingReport::from(oc_engine::encode::encode_to_file(
            &staged_stem,
            &stem_spec,
            buffer,
        )?);
        crate::render_grid::write(&staged_stem, &grid);
        if let Some(clock) = &mut clock {
            clock.record(
                signal,
                path,
                &staged_stem,
                pre_encode.peak_dbfs.is_none(),
                files,
                &cancel,
            )?;
        }
        Ok(pre_encode)
    };
    let mut stem_files = Vec::new();
    for (index, name, buffer) in &rendered.stems {
        if !rendered.tracks.contains(index) {
            continue;
        }
        let path = stem_path(output, *index, name);
        let pre_encode = write_stem(&path, buffer, range_clock::Signal::Track(*index))?;
        stem_files.push(RangeStemFile {
            track_index: *index,
            name: name.clone(),
            path: path.display().to_string(),
            frames: buffer.len() / usize::from(export_spec.channels),
            sample_rate: export_spec.sample_rate,
            channels: export_spec.channels,
            pre_encode,
        });
    }
    let mut signal_stems = Vec::new();
    for (index, (tap, buffer)) in signal_taps.iter().zip(&signals).enumerate() {
        // Keep user names out of filenames and distinguish these from track stems.
        let path = output.with_extension(format!("tap-{index:02}.wav"));
        let pre_encode = write_stem(&path, buffer, range_clock::Signal::Explicit(tap))?;
        signal_stems.push(RangeSignalFile {
            tap: tap.kind,
            target: tap.target.clone(),
            path: path.display().to_string(),
            pre_encode,
        });
    }
    let (manifest_path, manifest_sha256) =
        if let (Some(clock), RangeOutput::Files(files)) = (clock, &mut destination) {
            let (path, sha) = clock.finish(output, files)?;
            (Some(path.display().to_string()), Some(sha))
        } else {
            (None, None)
        };
    Ok(StagedWindow {
        state,
        rendered: RangeRenderResult {
            clip_evidence: evidence,
            manifest_path,
            manifest_sha256,
            path: output.display().to_string(),
            start_s: start_sample as f64 / f64::from(sample_rate),
            end_s: end_sample as f64 / f64::from(sample_rate),
            start_bar: request.start_bar,
            end_bar: request.end_bar,
            sample_rate,
            frames: rendered.frames,
            duration_s: rendered.frames as f64 / f64::from(sample_rate),
            tracks: rendered.tracks.clone(),
            stems: stem_files,
            signal_stems,
            pre_encode,
            cache_hit: rendered.cache_hit,
            audition_start_s: rendered
                .audition_start
                .map(|frame| frame as f64 / f64::from(sample_rate)),
            window: rendered.window.map(|path| match path {
                oc_engine::render_cache::RangeWindowPath::Snapshot => "snapshot",
                oc_engine::render_cache::RangeWindowPath::Recomputed => "recomputed",
                oc_engine::render_cache::RangeWindowPath::Cold => "cold",
                oc_engine::render_cache::RangeWindowPath::Silent => "silent",
            }),
            bus: bus.map(str::to_owned),
            partial_render: !missing_sfz_samples.is_empty(),
            missing_sfz_samples,
            sampler_coverage,
        },
        samples: rendered.audio,
        output: destination,
        grid,
        revision: plugins.revision,
        epoch,
        file_path: resource_root.path,
        device_rate: plugins.device_rate,
        eager_revision,
        eager_hit,
        cache,
        cacheable,
        row_key,
        _render_guard: render_guard,
        foreground,
        native_job: plugins.native_job,
    })
}

// ============================================================================
// Audition: a listen-only clip for the agent
// ============================================================================

/// Lightweight local file preview. Agent tools take their delivery rate
/// from the active audio input profile or the external client's request.
pub const AUDITION_SAMPLE_RATE: u32 = 16_000;
/// Base64 inflates by 4/3; 2 MiB keeps one clip inside the inline budget.
pub const AUDITION_MAX_BASE64_BYTES: usize = 2 * 1024 * 1024;

#[derive(Debug, Serialize)]
pub struct AuditionAudio {
    pub mime: &'static str,
    pub sample_rate: u32,
    pub channels: u32,
    pub base64: String,
}

/// File geometry with its origin on the project (or reference) timeline.
#[derive(Debug, Serialize)]
pub struct AuditionSpan {
    pub sample_rate: u32,
    pub channels: u16,
    pub frames: Option<u64>,
    pub start_s: f64,
    pub end_s: Option<f64>,
    pub duration_s: Option<f64>,
}

impl AuditionSpan {
    pub(crate) fn new(sample_rate: u32, channels: u16, frames: Option<u64>, start_s: f64) -> Self {
        let duration_s = frames.map(|frames| frames as f64 / f64::from(sample_rate));
        Self {
            sample_rate,
            channels,
            frames,
            start_s,
            end_s: duration_s.map(|duration| start_s + duration),
            duration_s,
        }
    }
}

/// Geometry describes sampling limits, without assuming recorded bandwidth.
#[derive(Debug, Serialize)]
pub struct ListeningDerivation {
    channel: AuditionChannel,
    input_sample_rate_hz: u32,
    input_nyquist_hz: f64,
    output_sample_rate_hz: u32,
    bandwidth_ceiling_hz: f64,
    resampled: bool,
    encoding: &'static str,
}

impl ListeningDerivation {
    fn new(channel: AuditionChannel, input: u32, output: u32) -> Self {
        Self {
            channel,
            input_sample_rate_hz: input,
            input_nyquist_hz: f64::from(input) * 0.5,
            output_sample_rate_hz: output,
            bandwidth_ceiling_hz: f64::from(input.min(output)) * 0.5,
            resampled: input != output,
            encoding: "pcm16_wav",
        }
    }
}

#[derive(Debug, Serialize)]
pub struct AuditionRangeResult {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub clip_evidence: Option<ClipEvidence>,
    pub path: String,
    /// Immutable full-rate source reserved for the conversation archive.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source_render: Option<String>,
    /// Digest of the immutable archive handoff, independent of the export format.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source_render_sha256: Option<String>,
    #[serde(skip_serializing_if = "is_false")]
    pub source_render_unavailable: bool,
    pub start_s: f64,
    pub end_s: f64,
    /// Length of the returned clip, which is shorter than the window when the
    /// request was truncated.
    pub duration_s: f64,
    /// End timestamp of the inline listening clip (`start_s + duration_s`).
    pub delivered_end_s: f64,
    /// Exact start timestamp for the next contiguous inline audition page when
    /// `truncated` is true. The full untruncated WAV is still retained in
    /// `source_render`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub next_start_s: Option<f64>,
    /// Requested window length in seconds before inline truncation.
    pub requested_duration_s: f64,
    /// Frame count of the original untruncated render at the engine rate.
    pub full_render_frames: usize,
    /// Original untruncated render and bounded listening clip, respectively.
    pub full_render_format: AuditionSpan,
    pub inline_audio_format: AuditionSpan,
    /// Format of the current source_render. Archiving can change the encoding.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source_render_format: Option<AuditionSpan>,
    pub cache_hit: bool,
    /// Absolute mixer start for a finite-history audition, absent on exact slices.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub audition_start_s: Option<f64>,
    pub tracks: Vec<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bus: Option<String>,
    /// Full-rate saved window before encoding, even when inline audio is truncated.
    pub pre_encode: RangeEncodingReport,
    pub listening_derivation: ListeningDerivation,
    pub audio: AuditionAudio,
    #[serde(skip_serializing_if = "is_false")]
    pub truncated: bool,
    #[serde(default, skip_serializing_if = "is_false")]
    pub partial_render: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub missing_sfz_samples: Vec<oc_engine::authored_routes::MissingSfzSample>,
    #[serde(skip_serializing_if = "SamplerCoverageReport::is_empty")]
    pub sampler_coverage: SamplerCoverageReport,
}

fn is_false(value: &bool) -> bool {
    !*value
}

/// Return a listening excerpt of a project window. A supplied path uses the
/// exact range renderer. Temporary previews can warm up effects over a shorter
/// interval and store the full-rate result in bounded scratch storage.
#[cfg(test)]
pub fn audition_range(
    output_path: Option<String>,
    request: RangeRequest,
    channel: AuditionChannel,
    target_rate: u32,
    state: &AppState,
) -> Result<AuditionRangeResult, String> {
    audition_range_with_handoff(
        output_path,
        request,
        None,
        None,
        channel,
        target_rate,
        state,
        false,
        None,
    )
}

#[allow(clippy::too_many_arguments)]
fn audition_range_with_handoff(
    output_path: Option<String>,
    mut request: RangeRequest,
    filter: Option<&RangeFilter>,
    bus: Option<&str>,
    channel: AuditionChannel,
    target_rate: u32,
    state: &AppState,
    archive_handoff: bool,
    cancellation: Option<Arc<std::sync::atomic::AtomicBool>>,
) -> Result<AuditionRangeResult, String> {
    request.stems = false;
    let staged = stage_window_filtered(
        output_path,
        request,
        filter,
        bus,
        state,
        cancellation,
        false,
    )?;
    // A provider that takes one channel cannot hear a stereo clip, so the
    // request is narrowed to what the surface accepts and the result says so.
    let (clip, channels, truncated) = audition_clip(
        &staged.samples,
        staged.rendered.sample_rate,
        channel,
        target_rate,
    )?;
    let bytes = oc_engine::wav::pcm_wav_bytes(&clip, target_rate, channels)?;
    let PublishedWindow {
        rendered,
        source_render,
        source_render_sha256,
        source_render_unavailable,
    } = staged.publish(archive_handoff)?;
    let duration_s = clip.len() as f64 / (f64::from(target_rate) * f64::from(channels));
    let delivered_end_s = (rendered.start_s + duration_s).min(rendered.end_s);
    let requested_duration_s = (rendered.end_s - rendered.start_s).max(0.0);
    let next_start_s = truncated.then_some(delivered_end_s);
    Ok(AuditionRangeResult {
        clip_evidence: rendered.clip_evidence,
        path: rendered.path,
        source_render_format: source_render.as_ref().map(|_| {
            AuditionSpan::new(
                rendered.sample_rate,
                2,
                Some(rendered.frames as u64),
                rendered.start_s,
            )
        }),
        source_render,
        source_render_sha256,
        source_render_unavailable,
        start_s: rendered.start_s,
        end_s: rendered.end_s,
        duration_s,
        delivered_end_s,
        next_start_s,
        requested_duration_s,
        full_render_frames: rendered.frames,
        full_render_format: AuditionSpan::new(
            rendered.sample_rate,
            2,
            Some(rendered.frames as u64),
            rendered.start_s,
        ),
        inline_audio_format: AuditionSpan::new(
            target_rate,
            channels,
            Some((clip.len() / usize::from(channels)) as u64),
            rendered.start_s,
        ),
        cache_hit: rendered.cache_hit,
        audition_start_s: rendered.audition_start_s,
        tracks: rendered.tracks,
        bus: rendered.bus,
        pre_encode: rendered.pre_encode,
        listening_derivation: ListeningDerivation::new(channel, rendered.sample_rate, target_rate),
        audio: AuditionAudio {
            mime: "audio/wav",
            sample_rate: target_rate,
            channels: u32::from(channels),
            base64: {
                use base64::Engine as _;
                base64::engine::general_purpose::STANDARD.encode(bytes)
            },
        },
        truncated,
        partial_render: rendered.partial_render,
        missing_sfz_samples: rendered.missing_sfz_samples,
        sampler_coverage: rendered.sampler_coverage,
    })
}

fn stage_audition_source(
    samples: &[f32],
    sample_rate: u32,
    grid: &crate::render_grid::RenderGrid,
) -> Result<ScratchRender, String> {
    let bytes = u64::try_from(samples.len())
        .ok()
        .and_then(|count| count.checked_mul(4))
        .and_then(|bytes| bytes.checked_add(4096))
        .ok_or("Audition source exceeds its storage bound")?;
    let scratch = ScratchRender::reserve(bytes)?;
    oc_engine::wav::write_stereo_f32_wav(scratch.path(), samples, sample_rate)?;
    crate::render_grid::write(scratch.path(), grid);
    Ok(scratch)
}

#[derive(Debug, Serialize)]
pub struct AuditionClipSourceResult {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub clip_index: Option<usize>,
    pub start_s: f64,
    pub end_s: f64,
    pub duration_s: f64,
    /// Total source duration when known without reading beyond the passage.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source_duration_s: Option<f64>,
    pub listening_derivation: ListeningDerivation,
    pub audio: AuditionAudio,
    #[serde(skip_serializing_if = "is_false")]
    pub truncated: bool,
}

/// Read source seconds before any clip or mixer processing, without creating
/// a full-rate render or marking the current arrangement as listened to.
pub(crate) fn audition_clip_source(
    path: &std::path::Path,
    clip_index: usize,
    start: f64,
    duration: f64,
    channel: AuditionChannel,
    target_rate: u32,
) -> Result<AuditionClipSourceResult, String> {
    audition_source_window(
        path,
        Some(clip_index),
        start,
        duration,
        channel,
        target_rate,
    )
}

pub(crate) fn audition_source_window(
    path: &Path,
    clip_index: Option<usize>,
    start: f64,
    duration: f64,
    channel: AuditionChannel,
    target_rate: u32,
) -> Result<AuditionClipSourceResult, String> {
    let passage = oc_engine::audio_clip::read_source_passage(path, start, duration)?;
    let sample_rate = passage.audio.sample_rate;
    let first = passage.first_frame;
    let rate = f64::from(sample_rate);
    let count = passage.audio.frames();
    let (clip, channels, truncated) =
        audition_clip(&passage.audio.samples, sample_rate, channel, target_rate)?;
    if clip.is_empty() {
        return Err("Source audition window is too short at the requested sample rate".into());
    }
    let duration_s = clip.len() as f64 / (f64::from(target_rate) * f64::from(channels));
    let bytes = oc_engine::wav::pcm_wav_bytes(&clip, target_rate, channels)?;
    let start_s = first as f64 / rate;
    Ok(AuditionClipSourceResult {
        clip_index,
        start_s,
        end_s: (start_s + duration_s).min((first + count) as f64 / rate),
        duration_s,
        source_duration_s: passage.source_frames.map(|frames| frames as f64 / rate),
        listening_derivation: ListeningDerivation::new(channel, sample_rate, target_rate),
        audio: AuditionAudio {
            mime: "audio/wav",
            sample_rate: target_rate,
            channels: u32::from(channels),
            base64: {
                use base64::Engine as _;
                base64::engine::general_purpose::STANDARD.encode(bytes)
            },
        },
        truncated: truncated || count < passage.requested_frames,
    })
}

/// The Playback tab reads the same source window as the agent and returns
/// stereo audio for an explicit play action in the webview.
#[tauri::command]
pub async fn preview_audio_clip_source(
    clip_index: usize,
    source_start_seconds: f64,
    duration_seconds: f64,
    state: tauri::State<'_, AppState>,
) -> Result<AuditionClipSourceResult, String> {
    if duration_seconds > 8.0 {
        return Err("Clip source preview is limited to eight seconds".into());
    }
    let path = crate::commands::audio_clip_source_path(state.inner(), clip_index)?;
    super::shared::run_blocking(move || {
        audition_clip_source(
            &path,
            clip_index,
            source_start_seconds,
            duration_seconds,
            AuditionChannel::Stereo,
            48_000,
        )
    })
    .await
}

#[derive(Debug, Serialize)]
pub struct SavedAuditionPreview {
    pub mime: &'static str,
    pub base64: String,
}

#[tauri::command]
pub async fn preview_saved_audition(path: String) -> Result<SavedAuditionPreview, String> {
    super::shared::run_blocking(move || {
        let store = crate::ai::sessions::Store::config();
        read_saved_audition(store.root(), std::path::Path::new(&path))
    })
    .await
}

/// Grant the webview a playback URL for this one archived render.
#[tauri::command]
pub async fn open_saved_audition_render(path: String) -> Result<String, String> {
    super::shared::run_blocking(move || {
        let store = crate::ai::sessions::Store::config();
        let path = saved_audition_render_path(store.root(), Path::new(&path))?;
        crate::agent_api::audition_render_url(&path)
    })
    .await
}

pub(crate) fn saved_audition_render_path(root: &Path, path: &Path) -> Result<PathBuf, String> {
    let (path, _) = archived_audition_file(root, path, "audition-renders")?;
    let length = path
        .metadata()
        .map_err(|error| format!("Cannot measure the saved render: {error}"))?
        .len();
    if length == 0 || length > crate::ai::sessions::AUDITION_ARCHIVE_BUDGET {
        return Err("The saved render is empty or exceeds the archive limit".into());
    }
    Ok(path)
}

fn archived_audition_file(
    root: &Path,
    path: &Path,
    subdir: &str,
) -> Result<(PathBuf, &'static str), String> {
    let archive = root
        .canonicalize()
        .map_err(|error| format!("Cannot open the audition archive: {error}"))?
        .join(subdir);
    let path = path
        .canonicalize()
        .map_err(|error| format!("Cannot open the saved audition: {error}"))?;
    let hashed_name = path
        .file_stem()
        .and_then(|stem| stem.to_str())
        .is_some_and(|stem| stem.len() == 64 && stem.bytes().all(|byte| byte.is_ascii_hexdigit()));
    if path.parent() != Some(archive.as_path()) || !hashed_name || !path.is_file() {
        return Err("The requested file is outside the saved audition archive".into());
    }
    let mime = match path.extension().and_then(|extension| extension.to_str()) {
        Some("wav") => "audio/wav",
        Some("mp3") => "audio/mpeg",
        _ => return Err("Unsupported saved audition format".into()),
    };
    Ok((path, mime))
}

pub(crate) fn read_saved_audition(
    root: &std::path::Path,
    path: &std::path::Path,
) -> Result<SavedAuditionPreview, String> {
    use base64::Engine as _;
    use std::io::Read as _;
    let expected = path
        .file_stem()
        .and_then(|s| s.to_str())
        .ok_or("Missing audition identity")?;
    let (path, mime) = archived_audition_file(root, path, "audition-media")?;
    let limit = (AUDITION_MAX_BASE64_BYTES / 4 * 3) as u64;
    let mut bytes = Vec::new();
    oc_audio::bounded_file::open_regular_no_follow(&path)
        .and_then(|file| file.take(limit + 1).read_to_end(&mut bytes))
        .map_err(|error| format!("Cannot read the saved audition: {error}"))?;
    if bytes.is_empty() || bytes.len() as u64 > limit {
        return Err("The saved audition is empty or exceeds the preview limit".into());
    }
    if crate::project_data::content_sha256_bytes(&bytes).as_deref() != Some(expected) {
        return Err("The saved listening copy no longer matches its receipt".into());
    }
    Ok(SavedAuditionPreview {
        mime,
        base64: base64::engine::general_purpose::STANDARD.encode(bytes),
    })
}

/// The agent-facing audition: always renders, and clears the loop counter —
/// listening is the remedy the refusal names.
#[cfg(test)]
pub fn audition_range_for_agent(
    output_path: Option<String>,
    request: RangeRequest,
    channel: AuditionChannel,
    target_rate: u32,
    state: &AppState,
    archive_handoff: bool,
) -> Result<AuditionRangeResult, String> {
    audition_cancellable_filtered(
        output_path,
        request,
        None,
        None,
        channel,
        target_rate,
        state,
        archive_handoff,
        None,
    )
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn audition_cancellable_filtered(
    output_path: Option<String>,
    request: RangeRequest,
    filter: Option<&RangeFilter>,
    bus: Option<&str>,
    channel: AuditionChannel,
    target_rate: u32,
    state: &AppState,
    archive_handoff: bool,
    cancellation: Option<Arc<std::sync::atomic::AtomicBool>>,
) -> Result<AuditionRangeResult, String> {
    let result = audition_range_with_handoff(
        output_path,
        request,
        filter,
        bus,
        channel,
        target_rate,
        state,
        archive_handoff,
        cancellation,
    )?;
    let revision = state.lock_inner().revision;
    state.window_guard().listened(revision);
    Ok(result)
}

/// File-relative boundaries and the exact clip sent to the transcript player.
#[derive(Debug, Serialize)]
pub struct AudioFilePreview {
    #[serde(flatten)]
    pub audio: AuditionAudio,
    pub start_s: f64,
    pub end_s: f64,
    pub clip_duration_s: f64,
    pub truncated: bool,
}

/// Open a bounded audition without a second render pass.
#[tauri::command]
pub async fn audio_file_preview(
    path: String,
    start_seconds: Option<f64>,
    duration_seconds: Option<f64>,
) -> Result<AudioFilePreview, String> {
    super::shared::run_blocking(move || {
        audio_file_preview_blocking(&path, start_seconds, duration_seconds)
    })
    .await
}

pub(crate) fn audio_file_preview_blocking(
    path: &str,
    start: Option<f64>,
    duration: Option<f64>,
) -> Result<AudioFilePreview, String> {
    let path = Path::new(path);
    let _scratch = super::audition_scratch::pin_reader(path)?;
    let result = audition_source_window(
        path,
        None,
        start.unwrap_or(0.0),
        duration.unwrap_or(AUDITION_MAX_SECONDS),
        AuditionChannel::Mono,
        AUDITION_SAMPLE_RATE,
    )?;
    let truncated = if duration.is_some() {
        result.truncated
    } else {
        // For an open-ended request, this means there is more source past
        // the preview cap. A short file already fits in one preview.
        result
            .source_duration_s
            .is_none_or(|total| total > result.end_s + 1.0 / f64::from(AUDITION_SAMPLE_RATE))
    };
    Ok(AudioFilePreview {
        audio: result.audio,
        start_s: result.start_s,
        end_s: result.end_s,
        clip_duration_s: result.duration_s,
        truncated,
    })
}

/// Which side of the render an audition clip carries.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum AuditionChannel {
    /// Equal-weight downmix of both sides.
    #[default]
    Mono,
    /// The left side alone, as a mono clip.
    Left,
    /// The right side alone, as a mono clip.
    Right,
    /// Both sides, interleaved.
    Stereo,
}

impl AuditionChannel {
    pub fn parse(value: &str) -> Result<Self, String> {
        match value.trim().to_ascii_lowercase().as_str() {
            "" | "mono" => Ok(Self::Mono),
            "left" | "l" => Ok(Self::Left),
            "right" | "r" => Ok(Self::Right),
            "stereo" | "both" => Ok(Self::Stereo),
            other => Err(format!(
                "unknown audition channel '{other}'; accepted: mono, left, right, stereo"
            )),
        }
    }

    pub fn channels(self) -> u16 {
        match self {
            Self::Stereo => 2,
            _ => 1,
        }
    }
}

/// Build the clip the model listens to: the requested sides, band-limited to
/// `target_rate`, capped by the inline size budget. Returns the interleaved
/// samples, the channel count and whether the clip is shorter than the window.
fn audition_clip(
    interleaved: &[f32],
    sample_rate: u32,
    channel: AuditionChannel,
    target_rate: u32,
) -> Result<(Vec<f32>, u16, bool), String> {
    if sample_rate == 0 || target_rate == 0 {
        return Err("audition needs a positive sample rate".into());
    }
    let frames = interleaved.len() / 2;
    let source_limit =
        ((AUDITION_MAX_SECONDS * f64::from(sample_rate)).round() as usize).min(frames);
    let channels = channel.channels();
    // The resampler works on interleaved stereo, so a one-channel selection is
    // duplicated into both sides and folded back afterwards.
    let window = &interleaved[..source_limit * 2];
    let picked;
    let selected = match channel {
        AuditionChannel::Stereo => window,
        _ => {
            let mut mono = Vec::with_capacity(window.len());
            for frame in window.chunks_exact(2) {
                let sample = match channel {
                    AuditionChannel::Mono => 0.5 * (frame[0] + frame[1]),
                    AuditionChannel::Left => frame[0],
                    AuditionChannel::Right => frame[1],
                    AuditionChannel::Stereo => unreachable!(),
                };
                mono.extend([sample; 2]);
            }
            picked = mono;
            &picked
        }
    };
    let resampled = oc_engine::resample::resample(
        selected,
        sample_rate,
        target_rate,
        oc_engine::resample::ResampleQuality::DEFAULT_LIVE,
    )?;
    let mut clip: Vec<f32> = if channels == 1 {
        resampled.into_iter().step_by(2).collect()
    } else {
        resampled
    };
    let cap = audition_frame_cap(AUDITION_MAX_BASE64_BYTES, target_rate, channels);
    clip.truncate(cap * usize::from(channels));
    let expected =
        (frames as f64 * f64::from(target_rate) / f64::from(sample_rate)).round() as usize;
    let truncated = clip.len() / usize::from(channels) < expected;
    Ok((clip, channels, truncated))
}

/// One 44-byte PCM header plus interleaved 16-bit frames, encoded as base64.
pub(crate) fn audition_frame_cap(available: usize, rate: u32, channels: u16) -> usize {
    let raw = available.min(AUDITION_MAX_BASE64_BYTES) / 4 * 3;
    let frames = raw.saturating_sub(44) / (2 * usize::from(channels.max(1)));
    frames.min((AUDITION_MAX_SECONDS * f64::from(rate)) as usize)
}

pub(crate) fn audition_encoded_bytes(seconds: f64, rate: u32, channels: u16) -> usize {
    let frames = ((seconds * f64::from(rate)).round() as usize).min(audition_frame_cap(
        AUDITION_MAX_BASE64_BYTES,
        rate,
        channels,
    ));
    (44 + frames * 2 * usize::from(channels)).div_ceil(3) * 4
}

/// Eight seconds fits each encoded delivery at every supported audio rate.
pub(crate) const PAIR_MAX_SECONDS: f64 = 8.0;

#[derive(Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum ListeningMatch {
    Matched,
    Unmatched,
    Unmeasured,
}

#[derive(Serialize)]
pub(crate) struct ListeningPair {
    #[serde(skip)]
    pub(crate) frames: usize,
    duration_s: f64,
    pub(crate) status: ListeningMatch,
    pub(crate) reference_lufs: Option<f64>,
    pub(crate) candidate_lufs: Option<f64>,
    delta_lu: Option<f64>,
    pub(crate) reference_gain_db: f64,
    pub(crate) candidate_gain_db: f64,
    pub(crate) reference_audio: AuditionAudio,
    pub(crate) candidate_audio: AuditionAudio,
}

#[cfg(test)]
pub(crate) fn listening_pair(
    reference: &oc_engine::analysis::AudioBuffer,
    candidate: &oc_engine::analysis::AudioBuffer,
    channel: AuditionChannel,
    rate: u32,
) -> Result<ListeningPair, String> {
    listening_pair_cancellable(reference, candidate, channel, rate, Default::default())
}

pub(crate) fn listening_pair_cancellable(
    reference: &oc_engine::analysis::AudioBuffer,
    candidate: &oc_engine::analysis::AudioBuffer,
    channel: AuditionChannel,
    rate: u32,
    cancel: oc_engine::analysis::ComparisonCancellation<'_>,
) -> Result<ListeningPair, String> {
    use base64::Engine as _;
    use oc_engine::analysis::{AudioBuffer, integrated_lufs};

    let prepare = |buffer: &AudioBuffer| {
        cancel.check()?;
        let left = &buffer.channels[0];
        let right = buffer.channels.get(1).unwrap_or(left);
        let stereo: Vec<f32> = left
            .iter()
            .zip(right)
            .flat_map(|(&left, &right)| [left as f32, right as f32])
            .collect();
        audition_clip(&stereo, buffer.sample_rate, channel, rate).map(|(samples, _, _)| samples)
    };
    let mut takes = [prepare(reference)?, prepare(candidate)?];
    let channels = channel.channels();
    let width = usize::from(channels);
    let frames = takes[0].len().min(takes[1].len()) / width;
    if frames == 0 {
        return Err("The comparison excerpts contain no playable frames".into());
    }
    for take in &mut takes {
        take.truncate(frames * width);
    }
    let measure = |samples: &[f32]| {
        let mut channels = vec![Vec::with_capacity(frames); width];
        for (index, &sample) in samples.iter().enumerate() {
            channels[index % width].push(f64::from(sample));
        }
        integrated_lufs(&AudioBuffer {
            sample_rate: rate,
            channels,
        })
    };
    let mut gains = [0.0, 0.0];
    let attenuate = |samples: &mut [f32], gain_db: f64| {
        let gain = 10.0_f64.powf(gain_db / 20.0) as f32;
        samples.iter_mut().for_each(|sample| *sample *= gain);
    };
    // Gating can change after attenuation, so remeasure before another pass.
    for _ in 0..3 {
        cancel.check()?;
        let (Some(a), Some(b)) = (measure(&takes[0]), measure(&takes[1])) else {
            break;
        };
        let delta = b - a;
        if delta.abs() < 0.05 {
            break;
        }
        let louder = usize::from(delta > 0.0);
        let trim = -delta.abs();
        attenuate(&mut takes[louder], trim);
        gains[louder] += trim;
    }
    // Preserve the relative gain when peaks need more headroom.
    let peak = takes
        .iter()
        .flatten()
        .fold(0.0_f64, |peak, &x| peak.max(f64::from(x.abs())));
    let ceiling = 10.0_f64.powf(-1.0 / 20.0);
    if peak > ceiling {
        let trim = 20.0 * (ceiling / peak).log10();
        for (take, gain) in takes.iter_mut().zip(&mut gains) {
            attenuate(take, trim);
            *gain += trim;
        }
    }

    let encode = |samples: &[f32]| -> Result<(AuditionAudio, Option<f64>), String> {
        cancel.check()?;
        let wav = oc_engine::wav::pcm_wav_bytes(samples, rate, channels)?;
        let mut reader =
            hound::WavReader::new(std::io::Cursor::new(&wav)).map_err(|error| error.to_string())?;
        let pcm: Result<Vec<f32>, _> = reader
            .samples::<i16>()
            .map(|sample| sample.map(|sample| f32::from(sample) / 32768.0))
            .collect();
        let lufs = measure(&pcm.map_err(|error| error.to_string())?);
        Ok((
            AuditionAudio {
                mime: "audio/wav",
                sample_rate: rate,
                channels: u32::from(channels),
                base64: base64::engine::general_purpose::STANDARD.encode(wav),
            },
            lufs,
        ))
    };
    let (reference_audio, reference_lufs) = encode(&takes[0])?;
    let (candidate_audio, candidate_lufs) = encode(&takes[1])?;
    let delta_lu = reference_lufs.zip(candidate_lufs).map(|(a, b)| b - a);
    let status = match delta_lu {
        Some(delta) if delta.abs() < 0.1 => ListeningMatch::Matched,
        Some(_) => ListeningMatch::Unmatched,
        None => ListeningMatch::Unmeasured,
    };
    Ok(ListeningPair {
        frames,
        status,
        duration_s: frames as f64 / f64::from(rate),
        reference_lufs,
        candidate_lufs,
        delta_lu,
        reference_gain_db: gains[0],
        candidate_gain_db: gains[1],
        reference_audio,
        candidate_audio,
    })
}

pub(crate) fn stem_path(output: &std::path::Path, index: usize, name: &str) -> PathBuf {
    let stem = output
        .file_stem()
        .map(|stem| stem.to_string_lossy().to_string())
        .unwrap_or_else(|| "render".into());
    let safe: String = name
        .chars()
        .map(|character| {
            if character.is_ascii_alphanumeric() || character == '-' || character == '_' {
                character
            } else {
                '_'
            }
        })
        .collect();
    output.with_file_name(format!("{stem}.track-{index:02}-{safe}.wav"))
}

#[cfg(test)]
mod native_job_lifetime_tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, Ordering};

    #[test]
    fn native_jobs_actual_snapshot_drops_progress_owners_before_completion_receipt() {
        struct ProgressOwner {
            registry: Arc<crate::native_jobs::NativeJobs>,
            observed: Arc<AtomicBool>,
        }
        impl Drop for ProgressOwner {
            fn drop(&mut self) {
                assert_eq!(
                    self.registry.active(),
                    1,
                    "receipt must still own the native job"
                );
                self.observed.store(true, Ordering::Release);
            }
        }
        let state = AppState::new();
        let mut snapshot =
            capture_offline_snapshot(&state, None, &ExportOverrides::default()).unwrap();
        let registry = Arc::clone(&state.native_jobs);
        assert_eq!(registry.active(), 1);
        let observed = Arc::new(AtomicBool::new(false));
        let owner = ProgressOwner {
            registry: Arc::clone(&registry),
            observed: Arc::clone(&observed),
        };
        snapshot.progress = Some(Box::new(move |_| {
            let _ = &owner;
        }));
        drop(snapshot);
        assert!(observed.load(Ordering::Acquire));
        assert_eq!(registry.active(), 0);
    }

    #[test]
    fn keyed_audio_export_cancel_before_snapshot_never_starts_native_work() {
        let state = AppState::new();
        let export_id = state.reserve_audio_export().unwrap();
        assert!(state.request_export_cancel(Some(&export_id)));
        let request = RenderAudioRequest {
            export_id: Some(export_id.clone()),
            scope: ExportScope::Mix,
            output_path: Some("unreachable.wav".into()),
            directory: None,
            stem_name: None,
            pre_roll: None,
            options: ExportOverrides::default(),
        };
        assert!(matches!(
            tauri::async_runtime::block_on(render_mix_off_thread(&state, request, None)),
            Err(ExportError::Cancelled(_))
        ));
        assert_eq!(state.native_jobs.active(), 0);
        assert_eq!(state.lock_inner().render_generation, 0);
        assert!(!state.request_export_cancel(Some(&export_id)));
    }

    #[test]
    fn native_jobs_track_staged_audio_until_shutdown_cleanup() {
        let state = AppState::new();
        let overrides = ExportOverrides::default();
        let directory = tempfile::tempdir().unwrap();
        let target = directory.path().join("mix.wav");
        std::fs::write(&target, b"existing export").unwrap();
        let snapshot = capture_offline_snapshot(&state, None, &overrides).unwrap();
        let staged = stage_offline_render(
            snapshot,
            target.to_str().unwrap(),
            &overrides,
            &|_, _| {},
            &|_| Ok(()),
            |_| Ok((vec![0.0; 64], RenderCache::new())),
        )
        .unwrap();
        assert_eq!(state.native_jobs.active(), 1);
        state.close_audio_exports();
        state.native_jobs.close_and_cancel();
        assert!(matches!(
            staged.publish(&state),
            Err(ExportError::Cancelled(_))
        ));
        assert_eq!(std::fs::read(&target).unwrap(), b"existing export");
        assert_eq!(std::fs::read_dir(directory.path()).unwrap().count(), 1);
        assert_eq!(state.native_jobs.active(), 0);
    }

    #[test]
    fn native_jobs_closed_registry_refuses_snapshot_before_native_preparation() {
        let state = AppState::new();
        state.native_jobs.close_and_cancel();
        assert!(capture_offline_snapshot(&state, None, &ExportOverrides::default()).is_err());
        assert!(fork_offline_plugin_instances(&state).is_err());
        assert_eq!(state.native_jobs.active(), 0);
    }
}
