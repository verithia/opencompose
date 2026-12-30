//! Evidence attached to explicit synchronized WAVs. It carries no source path
//! and can follow a byte-for-byte retained copy of the artifact.

use oc_audio::bounded_file::BoundedRegularFile;
use oc_engine::render_cache::{
    MAX_TAP_MEDIA_FACTS, RangeClockTiming, RangeTrackTiming, TapDependencies,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::HashSet;
use std::io::{Read, Seek};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

mod musical;
pub(crate) use musical::{MusicalGrid, musical_clock_id};

pub(crate) const ARTIFACT_SCHEMA: &str = "oc.project_clock_artifact.v1";
pub(crate) const MANIFEST_SCHEMA: &str = "oc.render_range_manifest.v1";
pub(crate) const MAX_ROWS: usize = 128;
pub(crate) use oc_engine::render_cache::MAX_EXPLICIT_TAPS;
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
    /// Captures can have identical lengths even when their beat maps differ.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub musical_clock_sha256: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub musical_grid: Option<MusicalGrid>,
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

impl RenderClock {
    /// Only the host resolves bar positions. Keep one grid in the manifest
    /// and send its digest in receipts, even when many taps share a clock.
    pub(crate) fn receipt(&self) -> Self {
        Self {
            musical_grid: None,
            ..self.clone()
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum RenderTap {
    MasterOutput,
    VisibleRowTrackOutputs,
    BusOutput,
    DetectorInput,
    InsertStage,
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

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub(crate) enum RenderStageOwner {
    Bus,
    Performance {
        clip_id: u64,
        instrument_id: Option<u64>,
        output_id: Option<u64>,
        port: u32,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "point", rename_all = "snake_case")]
pub(crate) enum RenderStagePoint {
    Source,
    AfterInsert { slot: u32, effect_id: u64 },
    PostFx,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct RenderStage {
    pub selector: String,
    pub owner: RenderStageOwner,
    #[serde(flatten)]
    pub position: RenderStagePoint,
    pub tap_trim_frames: Option<u32>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct RenderSource {
    pub tap: RenderTap,
    pub validity: RenderValidity,
    pub track_index: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bus: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detector: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stage: Option<RenderStage>,
    pub owner_id: Option<u64>,
    pub outputs: Vec<RenderOutput>,
    pub attribution_limits: Vec<AttributionLimit>,
    pub mix_sum_member: bool,
}

impl RenderSource {
    pub(super) fn same_tap(&self, other: &Self) -> bool {
        if self.tap != other.tap || self.owner_id != other.owner_id {
            return false;
        }
        match self.tap {
            RenderTap::MasterOutput => true,
            RenderTap::VisibleRowTrackOutputs => {
                let ports = |source: &RenderSource| {
                    source
                        .outputs
                        .iter()
                        .map(|output| {
                            (
                                output.clip_id,
                                output.instrument_id,
                                output.output_id,
                                output.port,
                                output.captured,
                            )
                        })
                        .collect::<std::collections::BTreeSet<_>>()
                };
                self.owner_id.is_some() && ports(self) == ports(other)
            }
            RenderTap::BusOutput => {
                self.bus_identity().is_some() && self.bus_identity() == other.bus_identity()
            }
            RenderTap::DetectorInput => {
                self.detector_identity().is_some()
                    && self.detector_identity() == other.detector_identity()
            }
            RenderTap::InsertStage => {
                self.stage_identity().is_some() && self.stage_identity() == other.stage_identity()
            }
        }
    }

    pub(crate) fn bus_identity(&self) -> Option<(u64, &str)> {
        if self.tap != RenderTap::BusOutput || self.track_index.is_some() || self.detector.is_some()
        {
            return None;
        }
        Some((
            self.owner_id?,
            self.bus.as_deref().filter(|name| !name.trim().is_empty())?,
        ))
    }

    pub(crate) fn detector_identity(&self) -> Option<(u64, &str)> {
        if self.tap != RenderTap::DetectorInput || self.track_index.is_some() || self.bus.is_some()
        {
            return None;
        }
        let address = self.detector.as_deref()?;
        let route = oc_dsl::address::parse_route_destination(address).ok()?;
        if !matches!(route, oc_dsl::address::RouteDestination::Sidechain { .. })
            || route.canonical_text() != address
        {
            return None;
        }
        Some((self.owner_id?, address))
    }

    fn stage_identity(&self) -> Option<(u64, RenderStageOwner, RenderStagePoint)> {
        let stage = self.stage.as_ref()?;
        if self.tap != RenderTap::InsertStage
            || self.track_index.is_some()
            || self.bus.is_some()
            || self.detector.is_some()
            || !self.outputs.is_empty()
            || stage.selector.trim().is_empty()
            || stage.selector.len() > 4096
            || matches!(stage.owner, RenderStageOwner::Performance { port, output_id, .. }
                if port == 0 || (port == 1) != output_id.is_none())
            || matches!(
                stage.position,
                RenderStagePoint::AfterInsert { slot: 0, .. }
            )
        {
            return None;
        }
        Some((self.owner_id?, stage.owner, stage.position))
    }

    pub(crate) fn is_explicit_tap(&self) -> bool {
        matches!(
            self.tap,
            RenderTap::BusOutput | RenderTap::DetectorInput | RenderTap::InsertStage
        )
    }

    fn valid_identity(&self) -> bool {
        if self.stage.is_some() != (self.tap == RenderTap::InsertStage) {
            return false;
        }
        match self.tap {
            RenderTap::MasterOutput => {
                self.track_index.is_none() && self.bus.is_none() && self.detector.is_none()
            }
            RenderTap::VisibleRowTrackOutputs => {
                self.track_index.is_some_and(|index| index < MAX_ROWS)
                    && self.bus.is_none()
                    && self.detector.is_none()
            }
            RenderTap::BusOutput => self.bus_identity().is_some(),
            RenderTap::DetectorInput => self.detector_identity().is_some(),
            RenderTap::InsertStage => self.stage_identity().is_some(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub(crate) struct ArtifactClock {
    pub schema: String,
    pub context: RenderClock,
    pub source: RenderSource,
    pub output_sha256: String,
    pub encoded_bytes: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dependencies: Option<TapDependencies>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) struct ManifestArtifact {
    pub file: Option<String>,
    pub source: RenderSource,
    pub output_sha256: Option<String>,
    pub encoded_bytes: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dependencies: Option<TapDependencies>,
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
            dependencies: artifact.dependencies.clone(),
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
    if !valid_manifest(&manifest) {
        return Err("Invalid range render manifest".into());
    }
    Ok(manifest)
}

fn valid_manifest(manifest: &RenderManifest) -> bool {
    if manifest.schema != MANIFEST_SCHEMA
        || manifest.artifacts.len() > MAX_ROWS + MAX_EXPLICIT_TAPS + 1
    {
        return false;
    }
    let mut master = false;
    let mut row_indices = HashSet::new();
    let mut bus_names = HashSet::new();
    let mut bus_owners = HashSet::new();
    let mut detector_addresses = HashSet::new();
    let mut stage_ids = HashSet::new();
    let mut files = HashSet::new();
    for entry in &manifest.artifacts {
        if !entry.source.valid_identity() {
            return false;
        }
        match entry.source.tap {
            RenderTap::MasterOutput => {
                if master || entry.file.is_none() {
                    return false;
                }
                master = true;
            }
            RenderTap::VisibleRowTrackOutputs => {
                if !row_indices.insert(entry.source.track_index) {
                    return false;
                }
            }
            RenderTap::BusOutput => {
                let Some((owner, name)) = entry.source.bus_identity() else {
                    return false;
                };
                if !bus_names.insert(name) || !bus_owners.insert(owner) {
                    return false;
                }
            }
            RenderTap::DetectorInput => {
                let Some((_, address)) = entry.source.detector_identity() else {
                    return false;
                };
                // One effect can receive multiple different detector inputs.
                if !detector_addresses.insert(address) {
                    return false;
                }
            }
            RenderTap::InsertStage => {
                if entry
                    .source
                    .stage_identity()
                    .is_none_or(|id| !stage_ids.insert(id))
                {
                    return false;
                }
            }
        }
        if bus_names.len() + detector_addresses.len() + stage_ids.len() > MAX_EXPLICIT_TAPS {
            return false;
        }
        if entry.source.is_explicit_tap() {
            let has_file = entry.file.is_some();
            let consistent_file = match entry.source.validity {
                RenderValidity::Present | RenderValidity::Silent => has_file,
                RenderValidity::Absent => !has_file,
                RenderValidity::Muted | RenderValidity::Partial => true,
            };
            if !consistent_file {
                return false;
            }
        }
        match (&entry.file, &entry.output_sha256, entry.encoded_bytes) {
            (None, None, None) => {}
            (Some(file), Some(_), Some(_))
                if Path::new(file).file_name().and_then(|name| name.to_str())
                    == Some(file.as_str())
                    && files.insert(file) =>
            {
                if manifest
                    .clock_for(entry)
                    .is_none_or(|clock| validate(&clock).is_err())
                {
                    return false;
                }
            }
            _ => return false,
        }
    }
    master
}

pub(crate) fn read(wav: &Path) -> Result<ArtifactClock, String> {
    read_bound(wav, None)
}

/// Capture archive filenames bind metadata as well as PCM. Check that binding
/// at the comparison read even after the session has resolved the reference.
pub(crate) fn read_retained(wav: &Path) -> Result<ArtifactClock, String> {
    let expected = wav
        .file_stem()
        .and_then(|stem| stem.to_str())
        .filter(|stem| crate::project_data::is_sha256(stem))
        .ok_or("Cannot identify the retained capture")?;
    read_bound(wav, Some(expected))
}

fn read_bound(wav: &Path, expected: Option<&str>) -> Result<ArtifactClock, String> {
    let bytes = BoundedRegularFile::try_open_no_follow(&sidecar_path(wav), MAX_METADATA_BYTES)
        .map_err(|_| "The audio file has no readable project clock metadata")?
        .read()?;
    if expected.is_some_and(|expected| format!("{:x}", Sha256::digest(&bytes)) != expected) {
        return Err("Retained project clock metadata changed after publication".into());
    }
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
        || !clock.source.valid_identity()
        || clock.dependencies.as_ref().is_some_and(|proof| {
            proof.engine_build.len() != 16
                || !proof
                    .engine_build
                    .bytes()
                    .all(|byte| byte.is_ascii_hexdigit())
                || proof.deterministic != proof.issues.is_empty()
                || proof.media.len() > MAX_TAP_MEDIA_FACTS
                || proof.media.iter().any(|fact| {
                    !crate::project_data::is_sha256(&fact.reference_id)
                        || !crate::project_data::is_sha256(&fact.location_id)
                        || !crate::project_data::is_sha256(&fact.sha256)
                        || fact.encoded_bytes == 0
                })
        })
        || context
            .musical_clock_sha256
            .as_deref()
            .is_some_and(|id| !crate::project_data::is_sha256(id))
        || context
            .musical_grid
            .as_ref()
            .is_some_and(|grid| !grid.agrees_with(context.musical_clock_sha256.as_deref()))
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
