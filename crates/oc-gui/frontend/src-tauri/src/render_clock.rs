//! Evidence attached to explicit synchronized WAVs. It carries no source path
//! and can follow a byte-for-byte retained copy of the artifact.

use oc_audio::bounded_file::BoundedRegularFile;
use oc_engine::render_cache::{RangeClockTiming, RangeTrackTiming};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::io::{Read, Seek};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

pub(crate) const ARTIFACT_SCHEMA: &str = "oc.project_clock_artifact.v1";
pub(crate) const MANIFEST_SCHEMA: &str = "oc.render_range_manifest.v1";
pub(crate) const MAX_ROWS: usize = 128;
pub(crate) const MAX_OUTPUTS: usize = 1024;
const MAX_METADATA_BYTES: usize = 1024 * 1024;
const WAV_HEADER_ALLOWANCE: usize = 4096;
const MAX_WAV_BYTES: usize =
    oc_engine::encode::MAX_SAMPLE_RATE as usize * 600 * 8 + WAV_HEADER_ALLOWANCE;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct FrameSpan {
    pub start_frame: u64,
    pub end_frame_exclusive: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum DependencyScope {
    Document,
    Capture,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub(crate) struct RenderClock {
    pub capture_id: String,
    pub project_id: String,
    pub revision: u64,
    pub content_epoch: u64,
    pub dsl_sha: String,
    pub provisional: bool,
    pub dependency_scope: DependencyScope,
    pub sample_rate: u32,
    pub channels: u16,
    pub requested: FrameSpan,
    pub realized: FrameSpan,
    pub project_origin_frame: u64,
    pub file_start_frame: u64,
    pub timing: RangeClockTiming,
    pub warmup_frames: u64,
    pub zero_padded_frames: u64,
    pub plugin_pre_roll_seconds: f64,
    pub partial_render: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum RenderTap {
    MasterOutput,
    VisibleRowTrackOutputs,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum RenderValidity {
    Present,
    Silent,
    Absent,
    Muted,
    Partial,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum AttributionLimit {
    BusOrSend,
    DetectorFeed,
    AdditionalOutput,
    MultipleOutputs,
    Disconnected,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct RenderOutput {
    pub clip_id: u64,
    pub placement_ids: Vec<u64>,
    pub instrument_id: Option<u64>,
    pub preset_id: Option<u64>,
    pub output_id: Option<u64>,
    pub port: Option<u32>,
    pub captured: bool,
    pub timing: Option<RangeTrackTiming>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct RenderSource {
    pub tap: RenderTap,
    pub validity: RenderValidity,
    pub track_index: Option<usize>,
    pub owner_id: Option<u64>,
    pub outputs: Vec<RenderOutput>,
    pub attribution_limits: Vec<AttributionLimit>,
    pub mix_sum_member: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub(crate) struct ArtifactClock {
    pub schema: String,
    pub context: RenderClock,
    pub source: RenderSource,
    pub output_sha256: String,
    pub encoded_bytes: u64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) struct ManifestArtifact {
    pub file: Option<String>,
    pub source: RenderSource,
    pub output_sha256: Option<String>,
    pub encoded_bytes: Option<u64>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) struct RenderManifest {
    pub schema: String,
    pub context: RenderClock,
    pub artifacts: Vec<ManifestArtifact>,
}

impl RenderManifest {
    pub(crate) fn clock_for(&self, artifact: &ManifestArtifact) -> Option<ArtifactClock> {
        Some(ArtifactClock {
            schema: ARTIFACT_SCHEMA.to_owned(),
            context: self.context.clone(),
            source: artifact.source.clone(),
            output_sha256: artifact.output_sha256.clone()?,
            encoded_bytes: artifact.encoded_bytes?,
        })
    }
}

fn adjacent_path(wav: &Path, suffix: &str) -> PathBuf {
    let mut name = wav.as_os_str().to_os_string();
    name.push(suffix);
    PathBuf::from(name)
}

pub(crate) fn sidecar_path(wav: &Path) -> PathBuf {
    adjacent_path(wav, ".clock.json")
}

pub(crate) fn manifest_path(wav: &Path) -> PathBuf {
    adjacent_path(wav, ".range.json")
}

pub(crate) fn document_id(inner: &crate::state::AppStateInner) -> String {
    let key = format!("{}:{}", inner.session_id, inner.document_start);
    format!("{:x}", Sha256::digest(key))
}

pub(crate) fn write(path: &Path, value: &impl Serialize) -> Result<String, String> {
    let bytes = serde_json::to_vec(value).map_err(|error| error.to_string())?;
    if bytes.len() > MAX_METADATA_BYTES {
        return Err("The render clock manifest exceeds its metadata budget".into());
    }
    std::fs::write(path, &bytes).map_err(|error| error.to_string())?;
    Ok(format!("{:x}", Sha256::digest(bytes)))
}

pub(crate) fn read_manifest(path: &Path, expected_sha256: &str) -> Result<RenderManifest, String> {
    let bytes = BoundedRegularFile::try_open_no_follow(path, MAX_METADATA_BYTES)
        .map_err(|_| "The range render manifest is unavailable")?
        .read()?;
    if format!("{:x}", Sha256::digest(&bytes)) != expected_sha256 {
        return Err("The range render manifest changed after publication".into());
    }
    let manifest: RenderManifest =
        serde_json::from_slice(&bytes).map_err(|_| "Invalid range render manifest")?;
    if manifest.schema != MANIFEST_SCHEMA || manifest.artifacts.len() > MAX_ROWS + 1 {
        return Err("Invalid range render manifest".into());
    }
    Ok(manifest)
}

pub(crate) fn read(wav: &Path) -> Result<ArtifactClock, String> {
    let bytes = BoundedRegularFile::try_open_no_follow(&sidecar_path(wav), MAX_METADATA_BYTES)
        .map_err(|_| "The audio file has no readable project clock metadata")?
        .read()?;
    let clock: ArtifactClock =
        serde_json::from_slice(&bytes).map_err(|_| "Invalid project clock metadata")?;
    validate(&clock)?;
    Ok(clock)
}

fn validate(clock: &ArtifactClock) -> Result<(), String> {
    let context = &clock.context;
    let frames = context
        .realized
        .end_frame_exclusive
        .checked_sub(context.realized.start_frame)
        .filter(|frames| *frames > 0 && *frames <= 600 * u64::from(context.sample_rate));
    let encoded_size_matches = frames
        .and_then(|frames| frames.checked_mul(u64::from(context.channels) * 4))
        .and_then(|pcm_bytes| {
            pcm_bytes
                .checked_add(WAV_HEADER_ALLOWANCE as u64)
                .map(|max_encoded| (pcm_bytes..=max_encoded).contains(&clock.encoded_bytes))
        })
        .unwrap_or(false);
    if clock.schema != ARTIFACT_SCHEMA
        || context.channels != 2
        || context.file_start_frame != 0
        || context.project_origin_frame != 0
        || context.realized != context.requested
        || oc_engine::encode::validate_sample_rate(context.sample_rate).is_err()
        || !encoded_size_matches
        || !crate::project_data::is_sha256(&clock.output_sha256)
    {
        return Err("Invalid project clock metadata".into());
    }
    Ok(())
}

pub(crate) fn fingerprint(
    path: &Path,
    cancel: Option<&AtomicBool>,
) -> Result<(String, u64), String> {
    let opened = open_wav(path)?;
    fingerprint_open(&opened, cancel)
}

pub(crate) fn open_verified(
    path: &Path,
    clock: &ArtifactClock,
    cancel: Option<&AtomicBool>,
) -> Result<BoundedRegularFile, String> {
    validate(clock)?;
    let opened = open_wav(path)?;
    if opened.metadata().len() != clock.encoded_bytes {
        return Err("The WAV has changed since its project clock capture".into());
    }
    let (hash, _) = fingerprint_open(&opened, cancel)?;
    if hash != clock.output_sha256 {
        return Err("The WAV has changed since its project clock capture".into());
    }
    Ok(opened)
}

fn open_wav(path: &Path) -> Result<BoundedRegularFile, String> {
    BoundedRegularFile::try_open_no_follow(path, MAX_WAV_BYTES)
        .map_err(|_| "Cannot open the bounded project clock WAV".to_owned())
}

fn fingerprint_open(
    opened: &BoundedRegularFile,
    cancel: Option<&AtomicBool>,
) -> Result<(String, u64), String> {
    let length = opened.metadata().len();
    let mut file = opened.handle();
    let mut remaining = length;
    let mut buffer = [0; 64 * 1024];
    let mut hasher = Sha256::new();
    while remaining != 0 {
        if cancel.is_some_and(|flag| flag.load(Ordering::Relaxed)) {
            return Err(oc_engine::render_cancel::CANCELLED_MESSAGE.to_owned());
        }
        let chunk = remaining.min(buffer.len() as u64) as usize;
        file.read_exact(&mut buffer[..chunk])
            .map_err(|error| error.to_string())?;
        hasher.update(&buffer[..chunk]);
        remaining -= chunk as u64;
    }
    check_unchanged(opened)?;
    file.rewind().map_err(|error| error.to_string())?;
    Ok((format!("{:x}", hasher.finalize()), length))
}

pub(crate) fn check_unchanged(opened: &BoundedRegularFile) -> Result<(), String> {
    let before = opened.metadata();
    let after = opened
        .handle()
        .metadata()
        .map_err(|error| error.to_string())?;
    let changed = before.len() != after.len()
        || before.modified().map_err(|error| error.to_string())?
            != after.modified().map_err(|error| error.to_string())?;
    #[cfg(unix)]
    let changed = {
        use std::os::unix::fs::MetadataExt;
        changed || before.ctime() != after.ctime() || before.ctime_nsec() != after.ctime_nsec()
    };
    if changed {
        return Err("The project clock WAV changed while reading".into());
    }
    Ok(())
}
