//! Minimal SFZ sampler used by `builtin.sampler` and by imported sample layers.
//!
//! This is deliberately a *subset* of SFZ, not a full sfizz replacement. It
//! decodes WAV, FLAC and AIFF at load/render time, keeps decoded PCM in memory, and
//! performs pitch resampling per output sample. No decoding or heap allocation
//! happens inside [`Sampler::next_stereo`].
//!
//! # Supported SFZ subset
//!
//! Headers: `<control>`, `<global>`, `<group>` (inherited defaults) and `<region>`.
//!
//! Opcodes:
//! - `sample`, `lokey`, `hikey`, `key`, `lovel`, `hivel`
//! - `pitch_keycenter`, `tune`, `volume`, `pan`, `amp_veltrack`
//! - `loop_start`, `loop_end`, `loop_mode`, `offset`, `end`
//! - `seq_position`, `seq_length`, `group`, `off_by`
//! - `default_path` in `<control>`
//! - `ampeg_attack`, `ampeg_decay`, `ampeg_sustain`, `ampeg_release`, `ampeg_release_shape`
//!
//! Unsupported opcodes and headers are collected in
//! [`SamplerPatch::diagnostics`] and logged when the patch is instantiated.
//! They are not silently interpreted as something else.
//!
//! # Known gaps
//!
//! The sampler does not implement filters, `pitch_keytrack`, round-robin banks
//! beyond a single global sequence, keyswitches, release samples, SFZ
//! `effect`/`master` sections, or embedded audio. Imported
//! granular/spectral oscillators are intentionally not mapped.

use oc_audio::bounded_file::{FileStamp, open_regular_no_follow};
use oc_dsl::ast::ParamValue;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::io::{Read, Seek};
use std::num::NonZeroU8;
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::Arc;

mod aiff;
mod coverage;
mod envelope;
mod packed_pcm;
mod voice_mix;
use coverage::{RegionTrigger, SequenceCycle};
pub use coverage::{SamplerCoverage, TriggerCoverage, TriggerRevision};
pub use envelope::AmpEnvelope;
use envelope::ReleaseRamp;
use voice_mix::VoiceMix;
pub mod wav_slices;

/// Built-in sampler plugin id.
pub const PLUGIN_ID: &str = "builtin.sampler";

/// Hard polyphony cap. Voices are preallocated at construction so note-on does
/// not allocate inside the audio callback.
pub const MAX_VOICES: usize = 64;
/// One sample oscillator can stack up to 16 unison voices per zone.
pub const MAX_UNISON_VOICES: u32 = 16;
const MAX_SFZ_BYTES: usize = 4 * 1024 * 1024;
/// Guard against accidentally loading a multi-gigabyte asset into RAM.
const MAX_DECODED_SAMPLES: usize = 64 * 1024 * 1024;
/// Header lengths are untrusted; never reserve more than this up front.
const MAX_DECODE_PREALLOC: usize = 64 * 1024;
const DEFAULT_RELEASE_SECONDS: f64 = 0.05;
/// Keep authored gain and playback ratios within usable DSP ranges.
const MAX_SAMPLE_GAIN: f64 = 256.0;
const MAX_SAMPLE_TUNE_CENTS: f64 = 19_200.0;
const MAX_ENVELOPE_SECONDS: f64 = 86_400.0;

// ============================================================================
// Patch model (serializable; decoded PCM is built from it)
// ============================================================================

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
/// How a sample region responds to note-off.
pub enum LoopMode {
    #[default]
    NoLoop,
    OneShot,
    LoopContinuous,
    LoopSustain,
    /// Forward, then backward, then forward again between the loop points.
    LoopPingPong,
}

/// OpenSynth oscillator that owns a sample layer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[repr(usize)]
pub enum OscillatorSlot {
    A,
    B,
    C,
}

/// One SFZ region after sample-path resolution.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SampleRegion {
    pub sample: PathBuf,
    /// Tagged layers replace this oscillator's tonal signal in OpenSynth.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub oscillator_slot: Option<OscillatorSlot>,
    #[serde(default)]
    pub lokey: u8,
    #[serde(default = "hikey_default")]
    pub hikey: u8,
    #[serde(default)]
    pub lovel: u8,
    #[serde(default = "hivel_default")]
    pub hivel: u8,
    #[serde(default = "root_default")]
    pub pitch_keycenter: f64,
    /// First frame in the loop.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub loop_start: Option<u64>,
    /// Exclusive loop end. SFZ's inclusive endpoint is converted when parsed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub loop_end: Option<u64>,
    /// Loop crossfade duration in seconds (SFZ `loop_crossfade`), equal-power blended
    /// across the pre-loop region into the loop end.
    #[serde(default, skip_serializing_if = "is_zero_f64")]
    pub loop_crossfade: f64,
    #[serde(default)]
    pub loop_mode: LoopMode,
    /// First frame to play (SFZ `offset`); `None` starts at frame 0.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub offset: Option<u64>,
    /// Exclusive playback end. `None` means the end of the decoded sample.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub end: Option<u64>,
    #[serde(default)]
    pub tune_cents: f64,
    /// Linear gain after SFZ `volume` and any imported oscillator level.
    #[serde(default = "gain_default")]
    pub gain: f64,
    /// 0..=100, SFZ's percentage of velocity-to-amplitude tracking.
    #[serde(default = "veltrack_default")]
    pub amp_veltrack: f64,
    /// dB per semitone of keyboard amplitude tracking (SFZ `amp_keytrack`), centered at `amp_keycenter`.
    #[serde(default, skip_serializing_if = "is_zero_f64")]
    pub amp_keytrack: f64,
    /// MIDI note where keyboard amplitude tracking is 0 dB (SFZ `amp_keycenter`, default 60).
    #[serde(default = "root_default", skip_serializing_if = "is_default_root")]
    pub amp_keycenter: f64,
    #[serde(default)]
    pub pan: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub seq_position: Option<u32>,
    /// Round-robin cycle length (SFZ `seq_length`); the default cycle is the
    /// largest `seq_position` in the note's zone set.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub seq_length: Option<u32>,
    /// Choke group triggered when this region starts.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group: Option<u32>,
    /// Trigger group that stops voices already playing this region.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub off_by: Option<u32>,
    /// Unison voices for one zone; the sample oscillator's `kParamUnison`.
    #[serde(default = "unison_default")]
    pub unison: u32,
    /// Symmetric detune spread in cents across the unison voices.
    #[serde(default)]
    pub unison_detune_cents: f64,
    /// Stereo spread of the unison voices, 0 = mono (the oscillator's
    /// `kParamUnisonStereo`).
    #[serde(default)]
    pub unison_width: f64,
    /// When false, playback ignores the MIDI note distance from `pitch_keycenter`
    /// while preserving explicit `tune_cents` and live pitch modulation.
    #[serde(default = "default_pitch_track", skip_serializing_if = "is_true")]
    pub pitch_track: bool,
    #[serde(default)]
    pub ampeg: AmpEnvelope,
}

impl SampleRegion {
    /// Construct a full-keyboard, full-velocity sample region with default
    /// envelope, unity gain and standard pitch tracking.
    pub fn full_keyboard(sample: PathBuf, pitch_keycenter: f64) -> Self {
        Self {
            sample,
            oscillator_slot: None,
            lokey: 0,
            hikey: 127,
            lovel: 0,
            hivel: 127,
            pitch_keycenter,
            loop_start: None,
            loop_end: None,
            loop_crossfade: 0.0,
            loop_mode: LoopMode::NoLoop,
            offset: None,
            end: None,
            tune_cents: 0.0,
            gain: 1.0,
            amp_veltrack: 100.0,
            amp_keytrack: 0.0,
            amp_keycenter: 60.0,
            pan: 0.0,
            seq_position: None,
            seq_length: None,
            group: None,
            off_by: None,
            unison: 1,
            unison_detune_cents: 0.0,
            unison_width: 0.0,
            pitch_track: true,
            ampeg: AmpEnvelope::default(),
        }
    }
}

fn default_pitch_track() -> bool {
    true
}

fn is_zero_f64(value: &f64) -> bool {
    *value == 0.0
}

fn is_default_root(value: &f64) -> bool {
    *value == 60.0
}

fn is_true(value: &bool) -> bool {
    *value
}

fn unison_default() -> u32 {
    1
}

fn hikey_default() -> u8 {
    127
}
fn hivel_default() -> u8 {
    127
}
fn root_default() -> f64 {
    60.0
}
fn gain_default() -> f64 {
    1.0
}
fn veltrack_default() -> f64 {
    100.0
}

/// How a region's SFZ `amp_veltrack` maps velocity to amplitude.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum VelocityCurve {
    /// Standard SFZ: linear tracking, `1 - (1 - v) * amp_veltrack / 100`.
    #[default]
    Linear,
    /// The imported law: the percentage is an exponent,
    /// `v ^ (2 * amp_veltrack / 100)`.
    #[serde(alias = "Serum")] // allow-re-name: stored-patch compatibility alias
    Preset,
}

/// Serializable description of a sample layer. The embedded SFZ source is
/// retained so a saved patch stays reproducible even without the original
/// preset container.
/// One SFZ region whose `sample=` path did not resolve under any search root.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MissingSampleDiagnostic {
    /// 1-based line number in the SFZ file where `sample=` (or `<region>`) appeared.
    pub line: usize,
    /// Raw `sample=` value authored in the SFZ file.
    pub sample: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    trigger: Option<RegionTrigger>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SamplerPatch {
    #[serde(default)]
    pub regions: Vec<SampleRegion>,
    #[serde(default = "gain_default")]
    pub gain: f64,
    /// Sum both channels to mono before panning when explicitly requested.
    #[serde(default)]
    pub mono: bool,
    /// Velocity response law for `amp_veltrack`; imports use [`VelocityCurve::Preset`].
    #[serde(default)]
    pub velocity_curve: VelocityCurve,
    #[serde(default)]
    pub pan: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sfz: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub diagnostics: Vec<String>,
    /// Regions omitted because their `sample=` asset could not be resolved.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub missing_samples: Vec<MissingSampleDiagnostic>,
}

impl Default for SamplerPatch {
    fn default() -> Self {
        Self {
            regions: Vec::new(),
            gain: 1.0,
            mono: false,
            velocity_curve: VelocityCurve::Linear,
            pan: 0.0,
            sfz: None,
            diagnostics: Vec::new(),
            missing_samples: Vec::new(),
        }
    }
}

impl SamplerPatch {
    /// Which oscillators belong to this patch, independent of the current
    /// note, region selection, or whether a sample frame is audible.
    pub fn oscillator_slots(&self) -> [bool; 3] {
        let mut slots = [false; 3];
        for slot in self
            .regions
            .iter()
            .filter_map(|region| region.oscillator_slot)
        {
            slots[slot as usize] = true;
        }
        slots
    }

    /// Longest release across regions.
    pub fn max_release_seconds(&self) -> f64 {
        self.regions
            .iter()
            .map(|region| region.ampeg.release)
            .fold(0.0, f64::max)
    }

    fn validate_audio_controls(&self) -> Result<(), String> {
        if !valid_sample_gain(self.gain) || !self.pan.is_finite() {
            return Err("sampler patch gain or pan is outside its finite control range".into());
        }
        for region in self.regions.iter() {
            if !oc_device_schema::sampler::valid_release_shape(region.ampeg.release_shape) {
                return Err("sampler release shape is outside its finite control range".into());
            }
            let envelope = region.ampeg;
            let bounded = [
                ("root note", region.pitch_keycenter, 0.0, 127.0),
                ("amp keycenter", region.amp_keycenter, 0.0, 127.0),
                ("amp keytrack", region.amp_keytrack, -96.0, 12.0),
                (
                    "loop crossfade",
                    region.loop_crossfade,
                    0.0,
                    MAX_ENVELOPE_SECONDS,
                ),
                (
                    "tuning",
                    region.tune_cents,
                    -MAX_SAMPLE_TUNE_CENTS,
                    MAX_SAMPLE_TUNE_CENTS,
                ),
                ("gain", region.gain, 0.0, MAX_SAMPLE_GAIN),
                (
                    "unison detune",
                    region.unison_detune_cents,
                    0.0,
                    MAX_SAMPLE_TUNE_CENTS,
                ),
                ("attack", envelope.attack, 0.0, MAX_ENVELOPE_SECONDS),
                ("decay", envelope.decay, 0.0, MAX_ENVELOPE_SECONDS),
                ("sustain", envelope.sustain, 0.0, 1.0),
                ("release", envelope.release, 0.0, MAX_ENVELOPE_SECONDS),
            ];
            if let Some((name, ..)) = bounded
                .into_iter()
                .find(|(_, value, min, max)| !(*min..=*max).contains(value))
            {
                return Err(format!(
                    "sampler region {name} is outside its finite control range"
                ));
            }
            if [region.pan, region.amp_veltrack, region.unison_width]
                .into_iter()
                .any(|value| !value.is_finite())
            {
                return Err("sampler region pan, velocity tracking or width must be finite".into());
            }
        }
        Ok(())
    }
}

// ============================================================================
// Decoding
// ============================================================================

#[derive(Debug)]
/// Decoded interleaved sample frames.
pub struct DecodedSample {
    dual_mono: bool,
    identical_stereo: bool,
    channels: usize,
    rate: u32,
    /// Interleaved f32 frames.
    frames: Vec<f32>,
}

impl DecodedSample {
    fn resident_bytes(&self) -> usize {
        self.frames.capacity() * size_of::<f32>() + size_of::<Self>()
    }

    /// Sample rate in Hz.
    pub fn rate(&self) -> u32 {
        self.rate
    }

    // Prove identical stereo once per distinct decode, even when a drum
    // layer loads the file before a sampler zone in the same graph.
    fn check_stereo(&mut self, stopped: &dyn Fn() -> bool) -> bool {
        if self.channels == 2 {
            for block in self.frames.chunks(8192) {
                if stopped() {
                    return false;
                }
                if !block
                    .chunks_exact(2)
                    .all(|pair| pair[0].is_finite() && pair[0] == pair[1])
                {
                    return true;
                }
            }
            self.identical_stereo = true;
        }
        true
    }

    /// Reverse frame order in place. Used by kit pads with `reverse: true`.
    pub fn reverse_in_place(&mut self) {
        let channels = self.channels.max(1);
        let frames = self.frame_count();
        for frame in 0..frames / 2 {
            let opposite = frames - 1 - frame;
            for channel in 0..channels {
                self.frames
                    .swap(frame * channels + channel, opposite * channels + channel);
            }
        }
    }

    /// Number of frames.
    pub fn frame_count(&self) -> usize {
        self.frames.len().checked_div(self.channels).unwrap_or(0)
    }

    /// A decoded mono asset is duplicated exactly by the stereo reader.
    pub fn channel_symmetry(&self) -> oc_audio::ChannelSymmetry {
        if self.dual_mono || self.identical_stereo {
            oc_audio::ChannelSymmetry::DualMono
        } else {
            oc_audio::ChannelSymmetry::Unknown
        }
    }

    pub(crate) fn channels(&self) -> usize {
        self.channels.max(1)
    }

    pub(crate) fn at(&self, frame: usize, channel: usize) -> f32 {
        self.frames
            .get(frame * self.channels + channel)
            .copied()
            .unwrap_or(0.0)
    }
}

/// Shared decoder policy; existing callers retain their stereo projection.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum DecodeChannelPolicy {
    LegacyStereo,
    MonoOrStereo,
}

fn validate_decode_channels(channels: usize, policy: DecodeChannelPolicy) -> Result<(), String> {
    if policy == DecodeChannelPolicy::MonoOrStereo && !(1..=2).contains(&channels) {
        return Err("sample requires mono or stereo input".into());
    }
    Ok(())
}

/// Measure the playable tail under the same resource limits as the sampler.
/// Use a bounded geometry check for WAV. Compressed data and unrecognized
/// files still take the ordinary validating decoder.
pub fn sample_duration_seconds(path: &Path) -> Option<f64> {
    probe_sample_duration(path, None).map(|duration| duration.seconds)
}

/// Measure the normal sample horizon and identify the exact file read by the probe.
pub fn sample_duration_for_capture(
    path: &Path,
    control: DurationCapture<'_>,
) -> Option<SampleDuration> {
    probe_sample_duration(path, Some(control))
}

#[derive(Clone, Copy)]
pub struct DurationCapture<'a> {
    pub record_file: bool,
    pub stopped: &'a dyn Fn() -> bool,
}

fn uses_wav_geometry(path: &Path) -> bool {
    path.extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("wav"))
}

fn probe_sample_duration(
    path: &Path,
    control: Option<DurationCapture<'_>>,
) -> Option<SampleDuration> {
    let stopped = control.map(|control| control.stopped).unwrap_or(&|| false);
    if stopped() {
        return None;
    }
    let (input, held) = if let Some(control) = control {
        let canonical = path.canonicalize().ok()?;
        let file = open_regular_no_follow(&canonical).ok()?;
        if control.record_file {
            let stamp = FileStamp::read(&file).ok();
            (file.try_clone().ok()?, Some((canonical, file, stamp)))
        } else {
            (file, None)
        }
    } else {
        (File::open(path).ok()?, None)
    };
    let seconds = if uses_wav_geometry(path) {
        packed_pcm::duration_reader(oc_audio::wav::open_file_reader(input).ok()?)?
    } else {
        let sample = decode_file(
            input,
            path,
            DecodeChannelPolicy::LegacyStereo,
            &mut DecodeBudget::new(MAX_DECODED_SAMPLES * size_of::<f32>(), stopped),
        )
        .ok()?;
        sample.frame_count() as f64 / f64::from(sample.rate())
    };
    Some(SampleDuration {
        seconds,
        file: held.and_then(|(canonical, file, stamp)| {
            let stamp =
                stamp.filter(|stamp| FileStamp::read(&file).ok().as_ref() == Some(stamp))?;
            Some(LoadedSampleVersion {
                requested: path.to_owned(),
                canonical,
                stamp,
            })
        }),
    })
}

pub struct SampleDuration {
    pub seconds: f64,
    pub file: Option<LoadedSampleVersion>,
}

/// Decode a sample file, choosing the decoder by extension.
pub fn decode_sample(path: &Path) -> Result<DecodedSample, String> {
    decode_sample_with_policy(path, DecodeChannelPolicy::LegacyStereo)
}

pub(crate) fn decode_sample_with_policy(
    path: &Path,
    policy: DecodeChannelPolicy,
) -> Result<DecodedSample, String> {
    decode_limited(path, policy, &mut DecodeBudget::new(usize::MAX, &|| false))
}

/// Decode an impulse directly into the bounded mono/stereo convolution format.
pub struct DecodedImpulse {
    pub impulse: oc_synth_fx::ConvolutionImpulse,
    pub truncated: bool,
}

/// Decode only the impulse frames the bounded convolver can retain.
pub fn decode_convolution_impulse(path: &Path) -> Result<DecodedImpulse, String> {
    use oc_synth_fx::ConvolutionImpulse;
    let mut budget = DecodeBudget::new(usize::MAX, &|| false);
    budget.samples = 2 * ConvolutionImpulse::MAX_FRAMES;
    budget.frame_limit = Some(ConvolutionImpulse::MAX_FRAMES);
    budget.allow_prefix = true;
    let sample = decode_limited(path, DecodeChannelPolicy::MonoOrStereo, &mut budget)?;
    let channels = sample.channels();
    let mut left = Vec::with_capacity(sample.frame_count());
    let mut right = if channels == 2 {
        Vec::with_capacity(sample.frame_count())
    } else {
        Vec::new()
    };
    for frame in sample.frames.chunks_exact(channels) {
        left.push(frame[0]);
        if channels == 2 {
            right.push(frame[1]);
        }
    }
    Ok(DecodedImpulse {
        impulse: ConvolutionImpulse::new(sample.rate(), left, right).map_err(str::to_owned)?,
        truncated: budget.truncated,
    })
}

pub(crate) enum FrameLimitedDecodeError {
    FrameLimit,
    Decode(String),
}

/// Let a source engine apply its expansion limit before decoding PCM.
pub(crate) fn decode_sample_with_frame_limit(
    path: &Path,
    frames: usize,
    samples: usize,
) -> Result<DecodedSample, FrameLimitedDecodeError> {
    let mut budget = DecodeBudget::new(usize::MAX, &|| false);
    budget.samples = samples;
    budget.frame_limit = Some(frames);
    decode_limited(path, DecodeChannelPolicy::LegacyStereo, &mut budget).map_err(|error| {
        if budget.interrupted {
            FrameLimitedDecodeError::FrameLimit
        } else {
            FrameLimitedDecodeError::Decode(error)
        }
    })
}

// Check capacity before growing any one decoded asset, not after a whole
// multi-region patch has been read. Distinguish an interrupted load from a
// malformed file, which rejects the sampler patch.
struct DecodeBudget<'a> {
    samples: usize,
    frame_limit: Option<usize>,
    allow_prefix: bool,
    truncated: bool,
    stopped: &'a dyn Fn() -> bool,
    interrupted: bool,
}

impl<'a> DecodeBudget<'a> {
    fn new(bytes: usize, stopped: &'a dyn Fn() -> bool) -> Self {
        Self {
            samples: bytes / size_of::<f32>(),
            frame_limit: None,
            allow_prefix: false,
            truncated: false,
            stopped,
            interrupted: false,
        }
    }

    fn apply_frame_limit(&mut self, channels: usize) {
        if let Some(frames) = self.frame_limit {
            self.samples = self.samples.min(frames.saturating_mul(channels));
        }
    }

    fn prefix_length(&mut self, declared: usize) -> usize {
        if self.allow_prefix && declared > self.samples {
            self.truncated = true;
            self.samples
        } else {
            declared
        }
    }

    fn check(&mut self, needed: usize) -> Result<(), String> {
        if needed > self.samples || (self.stopped)() {
            self.interrupted = true;
            return Err("sampler decode interrupted".into());
        }
        Ok(())
    }
}

fn decode_limited(
    path: &Path,
    policy: DecodeChannelPolicy,
    budget: &mut DecodeBudget<'_>,
) -> Result<DecodedSample, String> {
    let file = File::open(path)
        .map_err(|error| format!("could not open sample '{}': {error}", path.display()))?;
    decode_file(file, path, policy, budget)
}

fn decode_qualified(
    file: File,
    canonical: Option<PathBuf>,
    path: &Path,
    budget: &mut DecodeBudget<'_>,
) -> Result<(DecodedSample, Option<(PathBuf, FileStamp)>), String> {
    let stamp = FileStamp::read(&file).ok();
    let input = file.try_clone().map_err(|error| error.to_string())?;
    let sample = decode_file(input, path, DecodeChannelPolicy::LegacyStereo, budget)?;
    let version =
        canonical.zip(stamp.filter(|stamp| FileStamp::read(&file).as_ref().ok() == Some(stamp)));
    Ok((sample, version))
}

fn decode_file(
    mut file: File,
    path: &Path,
    policy: DecodeChannelPolicy,
    budget: &mut DecodeBudget<'_>,
) -> Result<DecodedSample, String> {
    if !file.metadata().is_ok_and(|metadata| metadata.is_file()) {
        return Err(format!(
            "sample '{}' must be a regular file",
            path.display()
        ));
    }
    let extension = path
        .extension()
        .and_then(std::ffi::OsStr::to_str)
        .map(str::to_ascii_lowercase);
    match extension.as_deref() {
        Some("wav" | "wave") => decode_wav(file, path, policy, budget),
        Some("flac") => decode_flac(file, path, policy, budget),
        Some("aif" | "aiff" | "aifc") => aiff::decode(file, path, policy, budget),
        _ => {
            // An extensionless asset can still identify its container.
            let mut magic = [0; 4];
            let known_magic = file.read_exact(&mut magic).is_ok();
            let aiff = known_magic && &magic == b"FORM" && {
                let mut form = [0; 8];
                file.read_exact(&mut form).is_ok() && matches!(&form[4..], b"AIFF" | b"AIFC")
            };
            file.rewind().map_err(|error| error.to_string())?;
            if known_magic && &magic == b"fLaC" {
                decode_flac(file, path, policy, budget)
            } else if aiff {
                aiff::decode(file, path, policy, budget)
            } else {
                decode_wav(file, path, policy, budget)
            }
        }
    }
}

fn sample_bound_error(path: &Path) -> String {
    format!(
        "sample '{}' exceeds the {MAX_DECODED_SAMPLES} sample memory bound",
        path.display()
    )
}

fn allocation_error(path: &Path) -> String {
    format!(
        "sample '{}' could not allocate its decoded buffer",
        path.display()
    )
}

/// Reserve the decoded-buffer hint. The header count is untrusted, so the
/// reservation is clamped and a failure is reported instead of aborting.
fn reserve_decoded(frames: &mut Vec<f32>, declared: usize, path: &Path) -> Result<(), String> {
    let hint = declared.min(MAX_DECODE_PREALLOC);
    frames
        .try_reserve_exact(hint)
        .map_err(|_| allocation_error(path))
}

#[inline]
fn push_decoded(
    frames: &mut Vec<f32>,
    sample: f32,
    path: &Path,
    budget: &mut DecodeBudget<'_>,
) -> Result<(), String> {
    if frames.len() >= MAX_DECODED_SAMPLES {
        return Err(sample_bound_error(path));
    }
    if frames.len().is_multiple_of(8192) || frames.len() == frames.capacity() {
        budget.check(frames.len() + 1)?;
    }
    if frames.len() == frames.capacity() {
        let additional = frames
            .capacity()
            .clamp(MAX_DECODE_PREALLOC, MAX_DECODED_SAMPLES)
            .min(budget.samples - frames.len());
        frames
            .try_reserve_exact(additional)
            .map_err(|_| allocation_error(path))?;
    }
    frames.push(sample);
    Ok(())
}

fn decode_wav(
    file: File,
    path: &Path,
    policy: DecodeChannelPolicy,
    budget: &mut DecodeBudget<'_>,
) -> Result<DecodedSample, String> {
    let mut reader = oc_audio::wav::open_file_reader(file)
        .map_err(|error| format!("could not open WAV '{}': {error}", path.display()))?;
    let spec = reader.spec();
    if spec.channels == 0 {
        return Err(format!("WAV '{}' has no channels", path.display()));
    }
    let channels = spec.channels as usize;
    validate_decode_channels(channels, policy)?;
    budget.apply_frame_limit(channels);
    let mut frames = Vec::new();
    let length = reader.len() as usize;
    let declared = budget.prefix_length(length);
    budget.check(declared)?;
    reserve_decoded(&mut frames, declared, path)?;
    match spec.sample_format {
        hound::SampleFormat::Float => {
            for sample in reader.samples::<f32>().take(declared) {
                push_decoded(
                    &mut frames,
                    sample.map_err(|error| error.to_string())?,
                    path,
                    budget,
                )?;
            }
        }
        hound::SampleFormat::Int
            if spec.bits_per_sample == 24 && declared >= 4096 && declared == length =>
        {
            packed_pcm::read_24(reader, &mut frames, path, budget)?;
        }
        hound::SampleFormat::Int => {
            if spec.bits_per_sample == 0 || spec.bits_per_sample > 32 {
                return Err(format!(
                    "WAV '{}' has unsupported bit depth {}",
                    path.display(),
                    spec.bits_per_sample
                ));
            }
            let scale = 1.0 / (1i64 << (spec.bits_per_sample - 1)) as f32;
            for sample in reader.samples::<i32>().take(declared) {
                push_decoded(
                    &mut frames,
                    sample.map_err(|error| error.to_string())? as f32 * scale,
                    path,
                    budget,
                )?;
            }
        }
    }
    finish_decoded(frames, channels, spec.sample_rate, path, budget)
}

fn decode_flac(
    file: File,
    path: &Path,
    policy: DecodeChannelPolicy,
    budget: &mut DecodeBudget<'_>,
) -> Result<DecodedSample, String> {
    let mut reader = claxon::FlacReader::new(file)
        .map_err(|error| format!("could not open FLAC '{}': {error}", path.display()))?;
    let info = reader.streaminfo();
    if info.channels == 0 || info.bits_per_sample == 0 || info.bits_per_sample > 32 {
        return Err(format!(
            "FLAC '{}' has unsupported channel/bit depth",
            path.display()
        ));
    }
    let channels = info.channels as usize;
    validate_decode_channels(channels, policy)?;
    budget.apply_frame_limit(channels);
    let scale = 1.0 / (1i64 << (info.bits_per_sample - 1)) as f32;
    let mut frames = Vec::new();
    let length = (info.samples.unwrap_or(0) as usize).saturating_mul(channels);
    let declared = budget.prefix_length(length);
    budget.check(declared)?;
    reserve_decoded(&mut frames, declared, path)?;
    let mut samples = reader.samples();
    let limit = if budget.allow_prefix {
        budget.samples
    } else {
        usize::MAX
    };
    for sample in samples.by_ref().take(limit) {
        push_decoded(
            &mut frames,
            sample.map_err(|error| error.to_string())? as f32 * scale,
            path,
            budget,
        )?;
    }
    if budget.allow_prefix && frames.len() == limit && !budget.truncated {
        budget.truncated = samples
            .next()
            .transpose()
            .map_err(|error| error.to_string())?
            .is_some();
    }
    finish_decoded(frames, channels, info.sample_rate, path, budget)
}

fn finish_decoded(
    mut frames: Vec<f32>,
    channels: usize,
    rate: u32,
    path: &Path,
    budget: &mut DecodeBudget<'_>,
) -> Result<DecodedSample, String> {
    if rate == 0 {
        return Err(format!("sample '{}' has no sample rate", path.display()));
    }
    if frames.len() > MAX_DECODED_SAMPLES {
        return Err(sample_bound_error(path));
    }
    if channels > 2 {
        // Downmix the first two channels; the sampler's public model is stereo.
        let count = frames.len() / channels;
        for index in 0..count {
            if index.is_multiple_of(8192) {
                budget.check(0)?;
            }
            frames.copy_within(index * channels..index * channels + 2, index * 2);
        }
        frames.truncate(count * 2);
    }
    let mut dual_mono = channels == 1;
    if dual_mono {
        for block in frames.chunks(8192) {
            budget.check(0)?;
            if !block.iter().all(|sample| sample.is_finite()) {
                dual_mono = false;
                break;
            }
        }
    }
    Ok(DecodedSample {
        dual_mono,
        identical_stereo: false,
        channels: channels.min(2),
        rate,
        frames,
    })
}

// ============================================================================
// SFZ parsing
// ============================================================================

/// Symmetric unison position in -1..=1; one voice stays centred.
fn unison_position(index: u32, count: u32) -> f64 {
    if count <= 1 {
        0.0
    } else {
        index as f64 / (count - 1) as f64 * 2.0 - 1.0
    }
}

/// Every non-centre unison voice goes to one side; width is the pan amount.
fn unison_pan(position: f64, width: f64) -> f64 {
    let side = if position < 0.0 {
        -1.0
    } else if position > 0.0 {
        1.0
    } else {
        0.0
    };
    side * width
}

/// Identical reads add as amplitudes with symmetric pan. Detuned reads
/// approach a power sum. A side voice contributes (1-w)^2 and (1+w)^2
/// across stereo, averaging 1+w^2. An odd stack keeps one centre voice.
/// Interpolate between these limits at note-on without analysing the PCM.
fn sample_unison_voice_gain(count: u32, detune_cents: f64, width: f64) -> f64 {
    if count <= 1 {
        return 1.0;
    }
    let n = f64::from(count);
    let coherent = n.recip();
    let side_voices = f64::from(count - count % 2);
    let power = (n + side_voices * width * width).sqrt().recip();
    let spread = (detune_cents.abs() / crate::synth::UNISON_POWER_SPREAD_CENTS).min(1.);
    coherent + (power - coherent) * spread
}

#[derive(Debug, Clone, Default)]
struct RawRegion {
    region_line: usize,
    sample_line: Option<usize>,
    sample_span: Option<Range<usize>>,
    sample: Option<String>,
    key: Option<u8>,
    lokey: Option<u8>,
    hikey: Option<u8>,
    lovel: Option<u8>,
    hivel: Option<u8>,
    pitch_keycenter: Option<f64>,
    loop_start: Option<u64>,
    loop_end: Option<u64>,
    loop_crossfade: Option<f64>,
    loop_mode: Option<LoopMode>,
    offset: Option<u64>,
    end: Option<u64>,
    tune: Option<f64>,
    gain: Option<f64>,
    amp_veltrack: Option<f64>,
    amp_keytrack: Option<f64>,
    amp_keycenter: Option<f64>,
    pan: Option<f64>,
    seq_position: Option<u32>,
    seq_length: Option<u32>,
    group: Option<u32>,
    off_by: Option<u32>,
    ampeg_attack: Option<f64>,
    ampeg_decay: Option<f64>,
    ampeg_sustain: Option<f64>,
    ampeg_release: Option<f64>,
    ampeg_release_shape: Option<f64>,
    default_path: Option<String>,
    default_path_span: Option<Range<usize>>,
}

impl RawRegion {
    /// Copy every field `parent` sets, so later sections override earlier ones:
    /// `<global>`, then `<group>`, then the `<region>` line.
    fn overlay(&mut self, parent: &RawRegion) {
        macro_rules! fill {
            ($($field:ident),+ $(,)?) => {$(
                if parent.$field.is_some() {
                    self.$field = parent.$field.clone();
                }
            )+};
        }
        fill!(
            sample,
            sample_line,
            sample_span,
            key,
            lokey,
            hikey,
            lovel,
            hivel,
            pitch_keycenter,
            loop_start,
            loop_end,
            loop_crossfade,
            loop_mode,
            offset,
            end,
            tune,
            gain,
            amp_veltrack,
            amp_keytrack,
            amp_keycenter,
            pan,
            seq_position,
            seq_length,
            group,
            off_by,
            ampeg_attack,
            ampeg_decay,
            ampeg_sustain,
            ampeg_release,
            ampeg_release_shape,
            default_path,
        );
    }
}

/// Which SFZ header the following opcode lines belong to.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Section {
    None,
    Control,
    Global,
    Group,
    Region,
}

/// Parse an embedded or sidecar SFZ document into a resolved patch.
///
/// `roots` are tried in order for relative sample paths. The first existing
/// file wins. Missing paths and unsupported opcodes become diagnostics.
/// An invalid numeric control returns its diagnostic in an empty patch.
pub fn patch_from_sfz_text(text: &str, roots: &[PathBuf]) -> SamplerPatch {
    try_patch_from_sfz_text(text, roots).unwrap_or_else(|error| SamplerPatch {
        diagnostics: vec![error],
        ..SamplerPatch::default()
    })
}

fn try_patch_from_sfz_text(text: &str, roots: &[PathBuf]) -> Result<SamplerPatch, String> {
    parse_sfz_text(text, |sample, _, control| {
        resolve_default_path(sample, control.default_path.as_deref(), roots)
    })
}

/// Move the sample references used by the built-in sampler without opening
/// files. The caller resolves each sample and returns its new relative name.
pub fn rewrite_sfz_sample_paths(
    text: &str,
    mut relocate: impl FnMut(&str, Option<&str>) -> Option<String>,
) -> Result<String, String> {
    if text.lines().any(|line| line.trim_start().starts_with('#')) {
        return Err("SFZ preprocessor directives are unsupported".into());
    }
    let mut replacements = Vec::new();
    let mut cleared_default = None;
    let patch = parse_sfz_text(text, |sample, span, control| {
        let destination = relocate(sample, control.default_path.as_deref())?;
        if destination.contains(['"', '\r', '\n']) {
            return None;
        }
        if let Some(default_span) = &control.default_path_span
            && cleared_default != Some(default_span.start)
        {
            replacements.push((default_span.clone(), r#""""#.to_owned()));
            cleared_default = Some(default_span.start);
        }
        replacements.push((span.clone(), format!(r#""{destination}""#)));
        Some(PathBuf::from(destination))
    })?;
    if patch.regions.is_empty() || !patch.missing_samples.is_empty() {
        return Err("SFZ samples could not be relocated".into());
    }
    replacements.sort_unstable_by_key(|(span, _)| span.start);
    if replacements
        .windows(2)
        .any(|pair| pair[0].0 == pair[1].0 && pair[0].1 != pair[1].1)
    {
        return Err("An inherited SFZ sample resolves to different assets across regions".into());
    }
    replacements.dedup_by(|(left, _), (right, _)| left == right);
    let mut result = String::new();
    let mut rest = 0;
    for (span, value) in replacements {
        if result.len() + span.start - rest + value.len() > MAX_SFZ_BYTES {
            return Err("SFZ text exceeds 4 MiB".into());
        }
        result.push_str(&text[rest..span.start]);
        result.push_str(&value);
        rest = span.end;
    }
    if result.len() + text.len() - rest > MAX_SFZ_BYTES {
        return Err("SFZ text exceeds 4 MiB".into());
    }
    result.push_str(&text[rest..]);
    Ok(result)
}

fn parse_sfz_text(
    text: &str,
    mut resolve: impl FnMut(&str, &Range<usize>, &RawRegion) -> Option<PathBuf>,
) -> Result<SamplerPatch, String> {
    if text.len() > MAX_SFZ_BYTES {
        return Err("SFZ text exceeds 4 MiB".into());
    }
    let mut patch = SamplerPatch {
        sfz: Some(text.to_string()),
        ..SamplerPatch::default()
    };
    let mut global = RawRegion::default();
    let mut group = RawRegion::default();
    let mut control = RawRegion::default();
    let mut current: Option<RawRegion> = None;
    let mut section = Section::None;
    let mut diagnostics = Vec::new();

    for (index, raw_line) in text.lines().enumerate() {
        let line_number = index + 1;
        let line = strip_comment(raw_line);
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let offset = line.as_ptr().addr() - text.as_ptr().addr();
        if !line.starts_with('<') {
            // SFZ opcodes normally continue on their own lines after a header.
            let target = match section {
                Section::Control => Some(&mut control),
                Section::Global => Some(&mut global),
                Section::Group => Some(&mut group),
                Section::Region => current.as_mut(),
                Section::None => None,
            };
            match target {
                Some(target) => apply_opcodes(line, target, &mut diagnostics, line_number, offset)?,
                None => diagnostics.push(format!(
                    "line {line_number}: opcodes outside a header ignored"
                )),
            }
            continue;
        }
        let Some(end) = line.find('>') else {
            diagnostics.push(format!("line {line_number}: unterminated header ignored"));
            continue;
        };
        let header = line[1..end].trim().to_ascii_lowercase();
        let rest = &line[end + 1..];
        let offset = offset + end + 1;
        if let Some(region) = current.take() {
            finish_region(region, &control, &mut resolve, &mut patch, &mut diagnostics);
        }
        section = match header.as_str() {
            "control" => {
                // `<control>` only carries document defaults (sample paths).
                control = RawRegion::default();
                apply_opcodes(rest, &mut control, &mut diagnostics, line_number, offset)?;
                Section::Control
            }
            "global" => {
                global = RawRegion::default();
                group = RawRegion::default();
                apply_opcodes(rest, &mut global, &mut diagnostics, line_number, offset)?;
                Section::Global
            }
            "group" => {
                group = RawRegion::default();
                apply_opcodes(rest, &mut group, &mut diagnostics, line_number, offset)?;
                Section::Group
            }
            "region" => {
                let mut region = RawRegion::default();
                region.overlay(&global);
                region.overlay(&group);
                region.region_line = line_number;
                apply_opcodes(rest, &mut region, &mut diagnostics, line_number, offset)?;
                current = Some(region);
                Section::Region
            }
            other => {
                diagnostics.push(format!(
                    "line {line_number}: unsupported header <{other}> ignored"
                ));
                Section::None
            }
        };
    }
    if let Some(region) = current {
        finish_region(region, &control, &mut resolve, &mut patch, &mut diagnostics);
    }
    patch.diagnostics.extend(diagnostics);
    Ok(patch)
}

/// Load a sidecar SFZ file. Relative sample paths resolve against the SFZ
/// directory first, then `extra_roots`.
pub fn patch_from_sfz_file(path: &Path, extra_roots: &[PathBuf]) -> Result<SamplerPatch, String> {
    parse_sfz_file(path, &read_sfz(path)?, extra_roots)
}

fn parse_sfz_file(
    path: &Path,
    text: &str,
    extra_roots: &[PathBuf],
) -> Result<SamplerPatch, String> {
    let mut roots = Vec::with_capacity(extra_roots.len() + 1);
    if let Some(parent) = path.parent() {
        roots.push(parent.to_path_buf());
    }
    roots.extend(extra_roots.iter().cloned());
    try_patch_from_sfz_text(text, &roots)
        .map_err(|error| format!("SFZ '{}': {error}", path.display()))
}

fn read_sfz(path: &Path) -> Result<String, String> {
    use std::io::Read;
    let mut bytes = Vec::new();
    std::fs::File::open(path)
        .and_then(|file| file.take(MAX_SFZ_BYTES as u64 + 1).read_to_end(&mut bytes))
        .map_err(|error| format!("could not read SFZ '{}': {error}", path.display()))?;
    if bytes.len() > MAX_SFZ_BYTES {
        return Err(format!("SFZ '{}' exceeds 4 MiB", path.display()));
    }
    String::from_utf8(bytes)
        .map_err(|error| format!("SFZ '{}' is not UTF-8: {error}", path.display()))
}

fn finish_region(
    raw: RawRegion,
    control: &RawRegion,
    resolve: &mut impl FnMut(&str, &Range<usize>, &RawRegion) -> Option<PathBuf>,
    patch: &mut SamplerPatch,
    diagnostics: &mut Vec<String>,
) {
    let line_number = raw.sample_line.unwrap_or(raw.region_line).max(1);
    let Some(raw_sample) = raw
        .sample
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    else {
        diagnostics.push(format!("line {line_number}: <region> has no sample="));
        return;
    };
    let sample = raw
        .sample_span
        .as_ref()
        .and_then(|span| resolve(raw_sample, span, control));
    let key = raw.key;
    let lokey = raw.lokey.or(key).unwrap_or(0);
    let hikey = raw.hikey.or(key).unwrap_or(127);
    let lovel = raw.lovel.unwrap_or(0);
    let hivel = raw.hivel.unwrap_or(127);
    let resolved = sample.is_some();
    let region = SampleRegion {
        sample: sample.unwrap_or_default(),
        oscillator_slot: None,
        lokey,
        hikey,
        lovel,
        hivel,
        pitch_keycenter: raw
            .pitch_keycenter
            .or_else(|| key.map(f64::from))
            // libSFZ omits pitch_keycenter for single-key regions; using the
            // region key as the root avoids transposing those samples.
            .unwrap_or(60.0),
        loop_start: raw.loop_start,
        loop_end: raw.loop_end,
        loop_crossfade: raw.loop_crossfade.unwrap_or(0.0).max(0.0),
        loop_mode: raw.loop_mode.unwrap_or_default(),
        offset: raw.offset,
        end: raw.end,
        tune_cents: raw.tune.unwrap_or(0.0),
        gain: raw.gain.unwrap_or(1.0),
        amp_veltrack: raw.amp_veltrack.unwrap_or(100.0).clamp(0.0, 100.0),
        amp_keytrack: raw.amp_keytrack.unwrap_or(0.0).clamp(-96.0, 12.0),
        amp_keycenter: raw.amp_keycenter.unwrap_or(60.0).clamp(0.0, 127.0),
        pan: raw.pan.unwrap_or(0.0).clamp(-100.0, 100.0) / 100.0,
        seq_position: raw.seq_position,
        seq_length: raw.seq_length,
        group: raw.group,
        off_by: raw.off_by,
        unison: unison_default(),
        unison_detune_cents: 0.0,
        unison_width: 0.0,
        pitch_track: true,
        ampeg: AmpEnvelope {
            attack: raw.ampeg_attack.unwrap_or(0.0).max(0.0),
            decay: raw.ampeg_decay.unwrap_or(0.0).max(0.0),
            sustain: raw.ampeg_sustain.unwrap_or(1.0),
            release: raw
                .ampeg_release
                .unwrap_or(DEFAULT_RELEASE_SECONDS)
                .max(0.0),
            release_shape: raw
                .ampeg_release_shape
                .unwrap_or(oc_device_schema::sampler::RELEASE_SHAPE.default),
        },
    };
    let trigger = RegionTrigger::from(&region);
    if !trigger.has_valid_ranges() {
        diagnostics.push(format!(
            "line {line_number}: inverted key/velocity zone ignored"
        ));
        return;
    }
    if resolved {
        patch.regions.push(region);
    } else {
        diagnostics.push(format!(
            "line {line_number}: sample '{raw_sample}' was not found under any search root"
        ));
        patch.missing_samples.push(MissingSampleDiagnostic {
            line: line_number,
            sample: raw_sample.to_owned(),
            trigger: Some(trigger),
        });
    }
}

fn strip_comment(line: &str) -> &str {
    let mut quote = None;
    for (index, character) in line.char_indices() {
        match character {
            '"' | '\'' if quote == Some(character) => quote = None,
            '"' | '\'' if quote.is_none() => quote = Some(character),
            // A comment starts a token. libSFZ writes doubled separators inside
            // unquoted sample paths (`Kit//Kick.wav`), which are not comments.
            '/' if quote.is_none()
                && line[index..].starts_with("//")
                && (index == 0 || line[..index].trim_end().len() != index) =>
            {
                return &line[..index];
            }
            _ => {}
        }
    }
    line
}

fn apply_opcodes(
    text: &str,
    target: &mut RawRegion,
    diagnostics: &mut Vec<String>,
    line_number: usize,
    offset: usize,
) -> Result<(), String> {
    let bytes = text.as_bytes();
    let mut index = 0usize;
    while index < bytes.len() {
        while index < bytes.len() && bytes[index].is_ascii_whitespace() {
            index += 1;
        }
        if index >= bytes.len() || text[index..].starts_with("//") {
            break;
        }
        let key_start = index;
        while index < bytes.len()
            && (bytes[index].is_ascii_alphanumeric() || matches!(bytes[index], b'_' | b'.' | b'-'))
        {
            index += 1;
        }
        if key_start == index {
            index += text[index..]
                .chars()
                .next()
                .expect("remaining text")
                .len_utf8();
            continue;
        }
        let key = text[key_start..index].to_ascii_lowercase();
        while index < bytes.len() && bytes[index].is_ascii_whitespace() {
            index += 1;
        }
        if index >= bytes.len() || bytes[index] != b'=' {
            diagnostics.push(format!("line {line_number}: '{key}' is missing '='"));
            continue;
        }
        index += 1;
        while index < bytes.len() && bytes[index].is_ascii_whitespace() {
            index += 1;
        }
        let value_start = index;
        let value = if index < bytes.len() && matches!(bytes[index], b'"' | b'\'') {
            let quote = bytes[index];
            index += 1;
            let start = index;
            while index < bytes.len() && bytes[index] != quote {
                index += 1;
            }
            let value = text[start..index].to_string();
            if index < bytes.len() {
                index += 1;
            }
            value
        } else if matches!(key.as_str(), "sample" | "default_path") {
            // libSFZ writes unquoted paths containing spaces; consume until
            // the next `key=` token.
            let start = index;
            while index < bytes.len() {
                if bytes[index].is_ascii_whitespace() {
                    let mut next = index;
                    while next < bytes.len() && bytes[next].is_ascii_whitespace() {
                        next += 1;
                    }
                    let mut end = next;
                    while end < bytes.len()
                        && (bytes[end].is_ascii_alphanumeric()
                            || matches!(bytes[end], b'_' | b'.' | b'-'))
                    {
                        end += 1;
                    }
                    if end > next && end < bytes.len() && bytes[end] == b'=' {
                        index = next;
                        break;
                    }
                }
                index += 1;
            }
            text[start..index].trim().to_string()
        } else {
            let start = index;
            while index < bytes.len() && !bytes[index].is_ascii_whitespace() {
                index += 1;
            }
            text[start..index].to_string()
        };
        let value_end = value_start + text[value_start..index].trim_end().len();
        let span = offset + value_start..offset + value_end;
        match key.as_str() {
            "sample" => target.sample_span = Some(span),
            "default_path" => target.default_path_span = Some(span),
            _ => {}
        }
        match set_opcode(&key, &value, target, line_number) {
            Ok(Some(message)) => diagnostics.push(format!("line {line_number}: {message}")),
            Ok(None) => {}
            Err(message) => return Err(format!("line {line_number}: {key} {message}")),
        }
    }
    Ok(())
}

fn set_opcode(
    key: &str,
    value: &str,
    region: &mut RawRegion,
    line_number: usize,
) -> Result<Option<String>, String> {
    let numeric = || finite_number(value);
    let duration = || {
        let seconds = numeric()?.max(0.0);
        if seconds > MAX_ENVELOPE_SECONDS {
            return Err(format!("exceeds {MAX_ENVELOPE_SECONDS} seconds"));
        }
        Ok(seconds)
    };
    match key {
        "sample" => {
            region.sample = Some(value.to_string());
            region.sample_line = Some(line_number);
        }
        "key" => region.key = Some(note_value(value)?),
        "lokey" => region.lokey = Some(note_value(value)?),
        "hikey" => region.hikey = Some(note_value(value)?),
        "lovel" => region.lovel = Some(velocity_value(value)?),
        "hivel" => region.hivel = Some(velocity_value(value)?),
        "pitch_keycenter" => {
            let root = note_number(value)?;
            if !(0.0..=127.0).contains(&root) {
                return Err("must be within MIDI note range".into());
            }
            region.pitch_keycenter = Some(root);
        }
        "loop_start" => region.loop_start = Some(frame_value(value)?),
        "loop_end" => region.loop_end = Some(exclusive_sfz_end(value)?),
        "loop_crossfade" => region.loop_crossfade = Some(duration()?),
        "offset" => region.offset = Some(frame_value(value)?),
        "end" => region.end = Some(exclusive_sfz_end(value)?),
        "loop_mode" => {
            region.loop_mode = Some(match value.trim().to_ascii_lowercase().as_str() {
                "no_loop" => LoopMode::NoLoop,
                "one_shot" => LoopMode::OneShot,
                "loop_continuous" => LoopMode::LoopContinuous,
                "loop_sustain" => LoopMode::LoopSustain,
                "loop_pingpong" | "pingpong" => LoopMode::LoopPingPong,
                other => return Ok(Some(format!("unsupported loop_mode '{other}'"))),
            })
        }
        "tune" => {
            let cents = numeric()?;
            if cents.abs() > MAX_SAMPLE_TUNE_CENTS {
                return Err(format!(
                    "exceeds the {MAX_SAMPLE_TUNE_CENTS}-cent tuning limit"
                ));
            }
            region.tune = Some(cents);
        }
        "volume" => {
            let gain = 10f64.powf(numeric()? / 20.0);
            if !valid_sample_gain(gain) {
                return Err(format!(
                    "exceeds the maximum linear gain of {MAX_SAMPLE_GAIN}"
                ));
            }
            region.gain = Some(gain);
        }
        "amp_veltrack" => region.amp_veltrack = Some(numeric()?),
        "amp_keytrack" => {
            let db_per_semi = numeric()?;
            if !(-96.0..=12.0).contains(&db_per_semi) {
                return Err("is outside the amp_keytrack range (-96..=12 dB/st)".into());
            }
            region.amp_keytrack = Some(db_per_semi);
        }
        "amp_keycenter" => {
            let center = note_number(value)?;
            if !(0.0..=127.0).contains(&center) {
                return Err("must be within MIDI note range".into());
            }
            region.amp_keycenter = Some(center);
        }
        "pan" => region.pan = Some(numeric()?),
        "seq_position" => region.seq_position = Some(integer_value(value)?),
        "seq_length" => region.seq_length = Some(integer_value(value)?),
        "group" => region.group = Some(integer_value(value)?),
        "off_by" => region.off_by = Some(integer_value(value)?),
        "ampeg_attack" => region.ampeg_attack = Some(duration()?),
        "ampeg_decay" => region.ampeg_decay = Some(duration()?),
        "ampeg_sustain" => region.ampeg_sustain = Some(numeric()?.clamp(0.0, 100.0) / 100.0),
        "ampeg_release" => region.ampeg_release = Some(duration()?),
        "ampeg_release_shape" => {
            let shape = numeric()?;
            if !oc_device_schema::sampler::valid_release_shape(shape) {
                return Err("is outside its finite control range".into());
            }
            region.ampeg_release_shape = Some(shape);
        }
        "default_path" => region.default_path = Some(value.trim().to_string()),
        _ => return Ok(Some(format!("unsupported opcode '{key}' ignored"))),
    }
    Ok(None)
}

fn finite_number(value: &str) -> Result<f64, String> {
    value
        .trim()
        .parse::<f64>()
        .ok()
        .filter(|value| value.is_finite())
        .ok_or_else(|| format!("requires a finite number, received '{value}'"))
}

fn valid_sample_gain(gain: f64) -> bool {
    (0.0..=MAX_SAMPLE_GAIN).contains(&gain)
}

fn note_value(value: &str) -> Result<u8, String> {
    note_number(value).map(|note| note.round().clamp(0.0, 127.0) as u8)
}

fn velocity_value(value: &str) -> Result<u8, String> {
    finite_number(value).map(|value| value.round().clamp(0.0, 127.0) as u8)
}

fn frame_value(value: &str) -> Result<u64, String> {
    finite_number(value).map(|value| value.max(0.0).round() as u64)
}

// SFZ includes the end frame. Native regions use half-open frame ranges.
fn exclusive_sfz_end(value: &str) -> Result<u64, String> {
    let frame = finite_number(value)?;
    if frame < 0.0 {
        return Err("requires a nonnegative frame".into());
    }
    (frame.round() as u64)
        .checked_add(1)
        .ok_or_else(|| "is too large".into())
}

fn integer_value(value: &str) -> Result<u32, String> {
    u32::try_from(frame_value(value)?).map_err(|_| "is outside the group or sequence range".into())
}

/// Parse either a MIDI number or a scientific note name (`C4`, `A#3`, `Bb2`).
fn note_number(value: &str) -> Result<f64, String> {
    let value = value.trim();
    if let Ok(number) = value.parse::<f64>() {
        return if number.is_finite() {
            Ok(number)
        } else {
            Err("requires a finite MIDI note".into())
        };
    }
    let semitone = match value.as_bytes().first().map(u8::to_ascii_uppercase) {
        Some(b'C') => 0,
        Some(b'D') => 2,
        Some(b'E') => 4,
        Some(b'F') => 5,
        Some(b'G') => 7,
        Some(b'A') => 9,
        Some(b'B') => 11,
        _ => return Err(format!("has invalid note '{value}'")),
    };
    let (accidental, octave) = match value.as_bytes().get(1) {
        Some(b'#') => (1, &value[2..]),
        Some(b'b') => (-1, &value[2..]),
        _ => (0, &value[1..]),
    };
    let octave = octave
        .parse::<i32>()
        .map_err(|_| format!("has invalid note octave '{value}'"))?;
    Ok((f64::from(octave) + 1.0) * 12.0 + f64::from(semitone + accidental))
}

/// Resolve a region sample, trying the `<control> default_path` prefix first.
///
/// Imported SFZ files keep bare file names and put the directory in
/// `<control>`; libSFZ-written files usually inline the directory instead.
fn resolve_default_path(
    raw: &str,
    default_path: Option<&str>,
    roots: &[PathBuf],
) -> Option<PathBuf> {
    let Some(default_path) = default_path.map(str::trim).filter(|path| !path.is_empty()) else {
        return resolve_sample_path(raw, roots);
    };
    if Path::new(raw.trim().trim_matches(['"', '\''])).is_absolute() {
        return resolve_sample_path(raw, roots);
    }
    let joined = format!("{}/{raw}", default_path.trim_end_matches(['/', '\\']));
    resolve_sample_path(&joined, roots).or_else(|| resolve_sample_path(raw, roots))
}

/// Resolve a project-relative sample path against the roots.
pub fn resolve_sample_path(raw: &str, roots: &[PathBuf]) -> Option<PathBuf> {
    let cleaned = raw.trim().trim_matches(['"', '\'']);
    if cleaned.is_empty() {
        return None;
    }
    let normalized = cleaned.replace('\\', "/");
    // Collapse the doubled separators libSFZ emits (`samples/uuid//file`).
    let mut collapsed = String::with_capacity(normalized.len());
    let mut previous_slash = false;
    for character in normalized.chars() {
        if character == '/' {
            if previous_slash {
                continue;
            }
            previous_slash = true;
        } else {
            previous_slash = false;
        }
        collapsed.push(character);
    }
    let path = Path::new(&collapsed);
    if path.is_absolute() && path.exists() {
        return Some(path.to_path_buf());
    }
    // A Windows drive path cannot be absolute on this host. Try it relative to
    // the search roots after removing the drive prefix.
    let relative = collapsed
        .split_once(':')
        .map(|(_, rest)| rest.trim_start_matches('/'))
        .unwrap_or(collapsed.as_str());
    for root in roots {
        let candidate = root.join(relative);
        if candidate.exists() {
            return Some(candidate);
        }
    }
    if path.exists() {
        return Some(path.to_path_buf());
    }
    None
}

// ============================================================================
// Parameter entry points
// ============================================================================

/// Build a patch from `builtin.sampler` project parameters.
///
/// Recognised keys: `sampler.sfz_file`, `sampler.sfz_text`,
/// `sampler.sample_file`, `sampler.root_note`, `sampler.loop_start`,
/// `sampler.loop_end`, `sampler.loop_mode`, `sampler.gain`, `sampler.pan`,
/// and `sampler.root` (an extra sample search directory).
pub fn patch_from_params(
    params: &[(String, ParamValue)],
    root: Option<&Path>,
) -> Result<SamplerPatch, String> {
    patch_from_params_in(params, root, &mut HashMap::new())
}

/// Resolve a set of instruments against a single SFZ source snapshot.
/// Each file is read once, even when lanes have different gain or roots.
/// Recreate the snapshot to verify exact source bytes on a later request.
pub fn patch_from_params_in(
    params: &[(String, ParamValue)],
    root: Option<&Path>,
    sources: &mut HashMap<PathBuf, String>,
) -> Result<SamplerPatch, String> {
    let string = |key: &str| -> Option<&str> {
        params.iter().rev().find_map(|(name, value)| {
            if name == key
                && let ParamValue::String(text) = value
            {
                return Some(text.as_str());
            }
            None
        })
    };
    let number = |key: &str| -> Option<f64> {
        params
            .iter()
            .rev()
            .find(|(name, _)| name == key)
            .and_then(|(_, value)| value.as_f64())
    };
    let resolve = |path: &str| -> PathBuf {
        let path = PathBuf::from(path);
        if path.is_absolute() {
            path
        } else {
            root.map(|root| root.join(&path)).unwrap_or(path)
        }
    };

    let mut extra_roots = Vec::new();
    if let Some(extra) = string("sampler.root") {
        extra_roots.push(resolve(extra));
    }

    let mut patch = if let Some(text) = string(oc_device_schema::sampler::SFZ_TEXT) {
        let mut roots = Vec::new();
        if let Some(root) = root {
            roots.push(root.to_path_buf());
        }
        roots.extend(extra_roots.iter().cloned());
        try_patch_from_sfz_text(text, &roots)?
    } else if let Some(file) = string(oc_device_schema::sampler::SFZ_FILE) {
        let path = resolve(file);
        let text = match sources.entry(path.clone()) {
            std::collections::hash_map::Entry::Occupied(entry) => entry.into_mut(),
            std::collections::hash_map::Entry::Vacant(entry) => entry.insert(read_sfz(&path)?),
        };
        parse_sfz_file(&path, text, &extra_roots)?
    } else if let Some(file) = string(oc_device_schema::sampler::SAMPLE_FILE) {
        let sample = resolve(file);
        if !sample.exists() {
            return Err(format!(
                "builtin.sampler sample '{}' does not exist",
                sample.display()
            ));
        }
        let root_note = number("sampler.root_note").unwrap_or(60.0);
        let loop_start = number("sampler.loop_start").map(|value| value.max(0.0) as u64);
        let loop_end = number("sampler.loop_end").map(|value| value.max(0.0) as u64);
        let loop_mode = match string("sampler.loop_mode").unwrap_or("no_loop") {
            "one_shot" => LoopMode::OneShot,
            "loop_continuous" => LoopMode::LoopContinuous,
            "loop_sustain" => LoopMode::LoopSustain,
            "loop_pingpong" | "pingpong" => LoopMode::LoopPingPong,
            _ => LoopMode::NoLoop,
        };
        SamplerPatch {
            regions: vec![SampleRegion {
                loop_start,
                loop_end,
                loop_mode,
                ..SampleRegion::full_keyboard(sample, root_note)
            }],
            sfz: None,
            ..SamplerPatch::default()
        }
    } else {
        return Err(
            "builtin.sampler requires sampler.sfz_file, sampler.sfz_text, or sampler.sample_file"
                .into(),
        );
    };
    patch.gain = number("sampler.gain").unwrap_or(1.0);
    patch.pan = number("sampler.pan").unwrap_or(0.0);
    patch.validate_audio_controls()?;
    patch.pan = patch.pan.clamp(-1.0, 1.0);
    Ok(patch)
}

/// Longest release tail declared by a `builtin.sampler` preset, capped by the
/// renderer's global plugin-tail bound.
pub fn params_tail_seconds(params: &[(String, ParamValue)], root: Option<&Path>) -> Option<f64> {
    let patch = patch_from_params(params, root).ok()?;
    Some(patch.max_release_seconds().min(30.0))
}

// ============================================================================
// Runtime
// ============================================================================

struct RuntimeRegion {
    sample: Arc<DecodedSample>,
    trigger: RegionTrigger,
    oscillator_slot: Option<OscillatorSlot>,
    root: f64,
    tune_cents: f64,
    gain: f64,
    pan: f64,
    amp_veltrack: f64,
    amp_keytrack: f64,
    amp_keycenter: f64,
    loop_start: u64,
    loop_end: u64,
    loop_crossfade_frames: u64,
    start: u64,
    end: u64,
    loop_mode: LoopMode,
    group: Option<u32>,
    off_by: Option<u32>,
    unison: u32,
    unison_detune_cents: f64,
    unison_width: f64,
    pitch_track: bool,
    envelope: AmpEnvelope,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum EnvStage {
    Attack,
    Decay,
    Sustain,
    Release,
}

/// Stereo output of the sample voices owned by one OpenSynth voice, summed so
/// a note covering several SFZ regions reaches its voice filter only once.
#[derive(Debug, Clone, Copy, Default)]
pub struct OwnedSample {
    /// Owning synth voice id; `0` for the standalone sampler instrument.
    pub owner: u64,
    /// Stereo sum of untagged sample layers.
    pub left: f64,
    pub right: f64,
    /// Tagged stereo sums in oscillator A, B, C order.
    pub slots: [[f64; 2]; 3],
}

impl OwnedSample {
    fn add(&mut self, slot: Option<OscillatorSlot>, left: f64, right: f64) {
        if let Some(slot) = slot {
            let [sum_left, sum_right] = &mut self.slots[slot as usize];
            *sum_left += left;
            *sum_right += right;
        } else {
            self.left += left;
            self.right += right;
        }
    }
}

struct SampleVoice {
    channel: u8,
    note: u8,
    region: usize,
    /// Synth voice that started this sample voice, or `0` when unowned.
    owner: u64,
    /// Note-to-root and tuning ratio. Set at note-on.
    note_ratio: f64,
    /// Pitch-bend ratio and asset/output rate scale; refreshed when either
    /// changes so `next_stereo` never calls `powf`.
    bend_ratio: f64,
    rate_scale: f64,
    position: f64,
    /// Ping-pong direction: `true` scans the loop backwards.
    reverse: bool,
    /// Extra pan from this voice's position in the unison stack.
    unison_pan: f64,
    velocity_gain: f64,
    envelope: AmpEnvelope,
    env_level: f64,
    env_stage: EnvStage,
    release_ramp: ReleaseRamp,
    key_down: bool,
    age: u64,
    finished: bool,
}

impl SampleVoice {
    #[inline]
    fn advance_envelope(&mut self, sample_rate: f64) -> bool {
        match self.env_stage {
            EnvStage::Attack => {
                if self.envelope.attack <= 0.0 {
                    self.env_level = 1.0;
                    self.env_stage = EnvStage::Decay;
                } else {
                    self.env_level += 1.0 / (self.envelope.attack * sample_rate);
                    if self.env_level >= 1.0 {
                        self.env_level = 1.0;
                        self.env_stage = EnvStage::Decay;
                    }
                }
            }
            EnvStage::Decay => {
                if self.envelope.decay <= 0.0 || self.envelope.sustain >= 1.0 {
                    self.env_level = self.envelope.sustain;
                    self.env_stage = EnvStage::Sustain;
                } else {
                    self.env_level -=
                        (1.0 - self.envelope.sustain) / (self.envelope.decay * sample_rate);
                    if self.env_level <= self.envelope.sustain {
                        self.env_level = self.envelope.sustain;
                        self.env_stage = EnvStage::Sustain;
                    }
                }
            }
            EnvStage::Sustain => {}
            EnvStage::Release => {
                self.env_level = self.release_ramp.next(self.env_level);
                if self.env_level <= 0.0 {
                    self.env_level = 0.0;
                    self.finished = true;
                }
            }
        }
        !self.finished
    }

    fn release(&mut self, sample_rate: f64) {
        if self.finished || self.env_stage == EnvStage::Release {
            return;
        }
        self.key_down = false;
        self.env_stage = EnvStage::Release;
        self.release_ramp = ReleaseRamp::new(self.env_level, self.envelope, sample_rate);
        if self.env_level <= 0.0 {
            self.finished = true;
        }
    }
}

/// Immutable region table and default controls for independent sample players.
#[derive(Clone)]
pub(crate) struct PreparedSampler {
    regions: Arc<Vec<RuntimeRegion>>,
    missing_triggers: Arc<Vec<RegionTrigger>>,
    gain: f64,
    mono: bool,
    velocity_curve: VelocityCurve,
    pan: f64,
}

/// Decoded, preallocated sampler. All heap growth happens during setup,
/// never in [`Sampler::next_stereo`].
pub struct Sampler {
    regions: Arc<Vec<RuntimeRegion>>,
    missing_triggers: Arc<Vec<RegionTrigger>>,
    voices: Vec<SampleVoice>,
    gain: f64,
    mono: bool,
    velocity_curve: VelocityCurve,
    pan: f64,
    sample_rate: u32,
    pitch_bend: [f64; 16],
    sustain: [bool; 16],
    round_robin: u64,
    age: u64,
}

/// Encoded file version behind a decoded sample used by an offline voice.
#[derive(Clone, Debug)]
pub struct LoadedSampleVersion {
    pub requested: PathBuf,
    pub canonical: PathBuf,
    pub stamp: FileStamp,
}

/// Sample files used by one prepared instrument. A tolerated error or an
/// unqualified cached entry leaves the evidence incomplete.
#[derive(Debug, Default)]
pub struct LoadedSampleEvidence {
    pub files: Vec<LoadedSampleVersion>,
    pub incomplete: bool,
    pub budget_exceeded: bool,
    seen: HashSet<(PathBuf, FileStamp)>,
}

/// Decoded samples for one immutable render or streaming graph build. Discard the pool if
/// any referenced media changes. Voices and controllers remain per sampler.
#[derive(Default)]
pub struct SamplePool {
    resident_bytes: usize,
    decoded: HashMap<PathBuf, Arc<DecodedSample>>,
    reversed: HashMap<PathBuf, Arc<DecodedSample>>,
    kit_stamps: HashMap<(PathBuf, bool), (PathBuf, FileStamp)>,
    sampler_stamps: HashMap<PathBuf, (PathBuf, FileStamp)>,
    loaded: Option<LoadedSampleEvidence>,
    ready_only: bool,
    allow_missing_sfz_samples: bool,
}

impl SamplePool {
    /// Collect identities only for this preparation, including cache hits.
    pub fn begin_evidence(&mut self) {
        self.loaded = Some(LoadedSampleEvidence::default());
    }

    pub fn finish_evidence(&mut self) -> Option<LoadedSampleEvidence> {
        self.loaded.take()
    }

    fn record_loaded(&mut self, path: &Path, reverse: bool) {
        let Some(evidence) = self.loaded.as_mut() else {
            return;
        };
        let version = self
            .kit_stamps
            .get(&(path.to_owned(), reverse))
            .or_else(|| (!reverse).then(|| self.sampler_stamps.get(path)).flatten());
        let Some((canonical, stamp)) = version else {
            evidence.incomplete = true;
            return;
        };
        let key = (path.to_owned(), *stamp);
        if evidence.seen.contains(&key) {
            return;
        }
        if evidence.files.len() == 128 {
            evidence.budget_exceeded = true;
            return;
        }
        evidence.seen.insert(key);
        evidence.files.push(LoadedSampleVersion {
            requested: path.to_owned(),
            canonical: canonical.clone(),
            stamp: *stamp,
        });
    }

    /// Kit layers share immutable audio only. A reversed pad must never
    /// mutate PCM referenced by another pad or a sampler region.
    pub fn kit_layer(&mut self, path: &Path, reverse: bool) -> Result<Arc<DecodedSample>, String> {
        self.kit_layer_cancellable(path, reverse, &|| false)
    }

    fn kit_layer_cancellable(
        &mut self,
        path: &Path,
        reverse: bool,
        stopped: &dyn Fn() -> bool,
    ) -> Result<Arc<DecodedSample>, String> {
        let result = self.load_kit_layer(path, reverse, stopped);
        if result.is_err()
            && let Some(evidence) = self.loaded.as_mut()
        {
            evidence.incomplete = true;
        }
        if result.is_ok() {
            self.record_loaded(path, reverse);
        }
        result
    }

    fn load_kit_layer(
        &mut self,
        path: &Path,
        reverse: bool,
        stopped: &dyn Fn() -> bool,
    ) -> Result<Arc<DecodedSample>, String> {
        let map = if reverse {
            &mut self.reversed
        } else {
            &mut self.decoded
        };
        if let Some(sample) = map.get(path) {
            return Ok(Arc::clone(sample));
        }
        if self.ready_only {
            return Err(format!("Kit sample '{}' is not prepared", path.display()));
        }
        let canonical = path.canonicalize().map_err(|error| error.to_string())?;
        let file = open_regular_no_follow(&canonical).map_err(|error| error.to_string())?;
        let (mut sample, version) = decode_qualified(
            file,
            Some(canonical),
            path,
            &mut DecodeBudget::new(MAX_DECODED_SAMPLES * size_of::<f32>(), stopped),
        )?;
        if reverse {
            sample.reverse_in_place();
        }
        sample.check_stereo(&|| false);
        let sample = Arc::new(sample);
        if let Some(version) = version {
            self.kit_stamps.insert((path.to_owned(), reverse), version);
        }
        self.resident_bytes += sample.resident_bytes();
        map.insert(path.to_owned(), Arc::clone(&sample));
        Ok(sample)
    }

    /// Decoded storage retained across all patches sharing the pool.
    pub fn resident_bytes(&self) -> usize {
        self.resident_bytes
    }

    /// Permit unresolved SFZ regions for an explicitly requested partial export.
    pub fn allow_missing_sfz_samples(&mut self) {
        self.allow_missing_sfz_samples = true;
    }

    /// Drop retained decodes while keeping the request's admission policy.
    pub fn clear_decodes(&mut self) {
        *self = Self {
            ready_only: self.ready_only,
            allow_missing_sfz_samples: self.allow_missing_sfz_samples,
            ..Self::default()
        };
    }

    /// A private pool that cannot read samples from disk on a miss.
    pub fn ready_kit_pool() -> Self {
        Self {
            ready_only: true,
            ..Self::default()
        }
    }

    /// Try to borrow all verified kit samples for a bounded foreground handoff.
    /// PCM is shared, while each render owns its lookup maps and voice state.
    pub fn snapshot_kit_samples(&self, max_bytes: usize, max_entries: usize) -> Option<Self> {
        if self.kit_stamps.is_empty() || self.kit_stamps.len() > max_entries {
            return None;
        }
        let mut ready = Self::ready_kit_pool();
        for (path, reverse) in self.kit_stamps.keys() {
            ready.share_kit_layer(self, path, *reverse, max_bytes)?;
        }
        Some(ready)
    }

    /// Share a particular orientation and return the identity captured by its decoder.
    pub fn share_kit_layer(
        &mut self,
        source: &Self,
        path: &Path,
        reverse: bool,
        max_bytes: usize,
    ) -> Option<FileStamp> {
        let key = (path.to_owned(), reverse);
        if let Some((_, stamp)) = self.kit_stamps.get(&key) {
            return Some(*stamp);
        }
        let (canonical, stamp) = source.kit_stamps.get(&key)?.clone();
        let (source, target) = if reverse {
            (&source.reversed, &mut self.reversed)
        } else {
            (&source.decoded, &mut self.decoded)
        };
        let sample = source.get(path)?;
        let bytes = self.resident_bytes.checked_add(sample.resident_bytes())?;
        if bytes > max_bytes {
            return None;
        }
        target.insert(path.to_owned(), Arc::clone(sample));
        self.kit_stamps.insert(key, (canonical, stamp));
        self.resident_bytes = bytes;
        Some(stamp)
    }

    /// A read-only render must propagate a missing asset instead of substituting a silent layer.
    pub fn is_ready_only(&self) -> bool {
        self.ready_only
    }

    /// Use shared decoded frames for compressed kit tails. WAV geometry is
    /// sufficient in a foreground pass and does not require an early decode.
    pub fn kit_sample_duration(&mut self, path: &Path, reverse: bool) -> Option<f64> {
        self.kit_sample_duration_impl(path, reverse, None)
            .map(|duration| duration.seconds)
    }

    /// Bind a shared duration to the same file version as the decoded layer.
    pub fn kit_sample_duration_for_capture(
        &mut self,
        path: &Path,
        reverse: bool,
        control: DurationCapture<'_>,
    ) -> Option<SampleDuration> {
        self.kit_sample_duration_impl(path, reverse, Some(control))
    }

    fn kit_sample_duration_impl(
        &mut self,
        path: &Path,
        reverse: bool,
        control: Option<DurationCapture<'_>>,
    ) -> Option<SampleDuration> {
        if !self.ready_only && uses_wav_geometry(path) {
            return probe_sample_duration(path, control);
        }
        let stopped = control.map(|control| control.stopped).unwrap_or(&|| false);
        if stopped() {
            return None;
        }
        let sample = self.kit_layer_cancellable(path, reverse, stopped).ok()?;
        let seconds = sample.frame_count() as f64 / f64::from(sample.rate());
        let file = control.filter(|control| control.record_file).and_then(|_| {
            self.kit_stamps
                .get(&(path.to_owned(), reverse))
                .or_else(|| (!reverse).then(|| self.sampler_stamps.get(path)).flatten())
                .map(|(canonical, stamp)| LoadedSampleVersion {
                    requested: path.to_owned(),
                    canonical: canonical.clone(),
                    stamp: *stamp,
                })
        });
        Some(SampleDuration { seconds, file })
    }
}

fn sampler_state_bytes(regions: usize, missing: usize, voices: usize) -> usize {
    let shared_header = size_of::<Vec<RuntimeRegion>>() + 2 * size_of::<usize>();
    regions
        .saturating_mul(size_of::<RuntimeRegion>())
        .saturating_add(missing.saturating_mul(size_of::<RegionTrigger>()))
        .saturating_add(2 * shared_header)
        .saturating_add(voices.saturating_mul(size_of::<SampleVoice>()))
}

impl PreparedSampler {
    pub(crate) fn from_patch_in(
        patch: &SamplerPatch,
        pool: &mut SamplePool,
    ) -> Result<Self, String> {
        Self::try_from_patch_in(patch, pool, usize::MAX, &|| false)?
            .ok_or_else(|| "sampler exceeded available memory".into())
    }

    fn try_from_patch_in(
        patch: &SamplerPatch,
        pool: &mut SamplePool,
        available_bytes: usize,
        stopped: &dyn Fn() -> bool,
    ) -> Result<Option<Self>, String> {
        let state =
            sampler_state_bytes(patch.regions.len(), patch.missing_samples.len(), MAX_VOICES);
        let Some(mut remaining) = available_bytes.checked_sub(state) else {
            return Ok(None);
        };
        if stopped() {
            return Ok(None);
        }
        if !pool.allow_missing_sfz_samples
            && let Some(sample) = patch.missing_samples.first()
        {
            return Err(format!(
                "line {}: sampler sample '{}' was not found",
                sample.line, sample.sample
            ));
        }
        patch.validate_audio_controls()?;
        for diagnostic in &patch.diagnostics {
            log::warn!("builtin.sampler: {diagnostic}");
        }
        let mut regions = Vec::with_capacity(patch.regions.len());
        for spec in &patch.regions {
            if stopped() {
                return Ok(None);
            }
            let trigger = RegionTrigger::from(spec);
            if !trigger.has_valid_ranges() {
                log::warn!(
                    "builtin.sampler: region '{}' has an inverted zone; skipped",
                    spec.sample.display()
                );
                continue;
            }
            let sample = match pool.decoded.get(&spec.sample) {
                Some(sample) => Arc::clone(sample),
                None => {
                    let Some(bytes) = remaining.checked_sub(size_of::<DecodedSample>()) else {
                        return Ok(None);
                    };
                    let mut budget = DecodeBudget::new(bytes, stopped);
                    let decoded = if pool.loaded.is_some() {
                        let path = &spec.sample;
                        File::open(path)
                            .map_err(|error| {
                                format!("could not open sample '{}': {error}", path.display())
                            })
                            .and_then(|file| {
                                let canonical = path.canonicalize().ok();
                                decode_qualified(file, canonical, path, &mut budget)
                            })
                    } else {
                        decode_limited(&spec.sample, DecodeChannelPolicy::LegacyStereo, &mut budget)
                            .map(|sample| (sample, None))
                    };
                    match decoded {
                        Ok((mut sample, version)) => {
                            let Some(left) =
                                bytes.checked_sub(sample.frames.capacity() * size_of::<f32>())
                            else {
                                return Ok(None);
                            };
                            remaining = left;
                            if !sample.check_stereo(stopped) {
                                return Ok(None);
                            }
                            let sample = Arc::new(sample);
                            pool.resident_bytes += sample.resident_bytes();
                            pool.decoded
                                .insert(spec.sample.clone(), Arc::clone(&sample));
                            if let Some(version) = version {
                                pool.sampler_stamps.insert(spec.sample.clone(), version);
                            }
                            sample
                        }
                        Err(_) if budget.interrupted => return Ok(None),
                        Err(error) => {
                            if let Some(evidence) = pool.loaded.as_mut() {
                                evidence.incomplete = true;
                            }
                            return Err(format!(
                                "could not decode sampler sample '{}': {error}",
                                spec.sample.display()
                            ));
                        }
                    }
                }
            };
            pool.record_loaded(&spec.sample, false);
            let frames = sample.frame_count() as u64;
            if frames == 0 {
                return Err(format!(
                    "sampler sample '{}' is empty",
                    spec.sample.display()
                ));
            }
            let end = spec.end.unwrap_or(frames).min(frames);
            let mut loop_start = spec.loop_start.unwrap_or(0).min(end.saturating_sub(1));
            let mut loop_end = spec.loop_end.unwrap_or(end).min(end);
            if loop_end <= loop_start {
                loop_start = 0;
                loop_end = 0;
            }
            let loop_len = loop_end.saturating_sub(loop_start);
            let loop_crossfade_frames = if spec.loop_crossfade > 0.0 && loop_len > 1 {
                let requested = (spec.loop_crossfade * f64::from(sample.rate)).floor() as u64;
                // Bound crossfade to the available pre-loop frames and half the
                // loop length so pre-loop reads stay inside the sample buffer.
                requested.min(loop_start).min(loop_len / 2)
            } else {
                0
            };
            let start = spec.offset.unwrap_or(0).min(end.saturating_sub(1));
            regions.push(RuntimeRegion {
                sample,
                trigger,
                oscillator_slot: spec.oscillator_slot,
                root: spec.pitch_keycenter,
                tune_cents: spec.tune_cents,
                gain: spec.gain,
                pan: spec.pan.clamp(-1.0, 1.0),
                amp_veltrack: spec.amp_veltrack.clamp(0.0, 100.0),
                amp_keytrack: spec.amp_keytrack.clamp(-96.0, 12.0),
                amp_keycenter: spec.amp_keycenter.clamp(0.0, 127.0),
                loop_start,
                loop_end,
                loop_crossfade_frames,
                start,
                end,
                loop_mode: spec.loop_mode,
                group: spec.group,
                off_by: spec.off_by,
                unison: spec.unison.max(1),
                unison_detune_cents: spec.unison_detune_cents,
                unison_width: spec.unison_width.clamp(0.0, 1.0),
                pitch_track: spec.pitch_track,
                envelope: spec.ampeg,
            });
        }
        if regions.is_empty() {
            return Err("sampler patch has no playable regions".into());
        }
        Ok(Some(Self {
            regions: Arc::new(regions),
            missing_triggers: Arc::new(
                patch
                    .missing_samples
                    .iter()
                    .filter_map(|sample| sample.trigger)
                    .collect(),
            ),
            gain: patch.gain,
            mono: patch.mono,
            velocity_curve: patch.velocity_curve,
            pan: patch.pan.clamp(-1.0, 1.0),
        }))
    }

    pub(crate) fn into_sampler(self) -> Sampler {
        Sampler {
            regions: self.regions,
            missing_triggers: self.missing_triggers,
            voices: Vec::with_capacity(MAX_VOICES),
            gain: self.gain,
            mono: self.mono,
            velocity_curve: self.velocity_curve,
            pan: self.pan,
            sample_rate: 0,
            pitch_bend: [0.0; 16],
            sustain: [false; 16],
            round_robin: 0,
            age: 0,
        }
    }
}

impl Sampler {
    /// Build a sampler from a resolved patch, decoding each region.
    pub fn from_patch(patch: &SamplerPatch) -> Result<Self, String> {
        Self::from_patch_in(patch, &mut SamplePool::default())
    }

    /// Build another independent instrument within the same offline render.
    pub fn from_patch_in(patch: &SamplerPatch, pool: &mut SamplePool) -> Result<Self, String> {
        PreparedSampler::from_patch_in(patch, pool).map(PreparedSampler::into_sampler)
    }

    /// Bound new voice/region state and additional decoded storage. Returning
    /// None abandons the entire offline attempt, never just one audible zone.
    pub fn try_from_patch_in(
        patch: &SamplerPatch,
        pool: &mut SamplePool,
        available_bytes: usize,
        stopped: &dyn Fn() -> bool,
    ) -> Result<Option<Self>, String> {
        PreparedSampler::try_from_patch_in(patch, pool, available_bytes, stopped)
            .map(|prepared| prepared.map(PreparedSampler::into_sampler))
    }

    /// Build a sampler from preset parameters and an optional root.
    pub fn from_params(
        params: &[(String, ParamValue)],
        root: Option<&Path>,
    ) -> Result<Self, String> {
        Self::from_patch(&patch_from_params(params, root)?)
    }

    /// Whether any voice is still sounding.
    pub fn is_active(&self) -> bool {
        self.voices.iter().any(|voice| !voice.finished)
    }

    /// Start a note on a channel.
    pub fn note_on(&mut self, channel: u8, note: u8, velocity: u8) {
        self.note_on_owned(channel, note, velocity, 0);
    }

    /// Start voices attributed to `owner` so the synth can filter them with the
    /// owning voice's filter and amp envelope.
    pub fn note_on_owned(&mut self, channel: u8, note: u8, velocity: u8, owner: u64) {
        let Some(velocity) = NonZeroU8::new(velocity) else {
            self.note_off(channel, note);
            return;
        };
        self.round_robin = self.round_robin.wrapping_add(1);
        // Pass 1 determines the round-robin cycle across every key/velocity-
        // matching region without truncating dense banks to `MAX_VOICES`.
        let Some(cycle) = SequenceCycle::for_note(
            self.regions
                .iter()
                .map(|region| region.trigger)
                .chain(self.missing_triggers.iter().copied()),
            note,
            velocity,
        ) else {
            return;
        };
        let selected_sequence = cycle.selected(self.round_robin);
        let channel = channel.min(15);
        let velocity_gain = f64::from(velocity.get()) / 127.0;
        // Pass 2 applies the sequence predicate before starting voices so late
        // round-robin or unconditional layers are never dropped before stealing.
        let onset_age = self.age;
        for index in 0..self.regions.len() {
            let trigger = self.regions[index].trigger;
            if trigger.matches(note, velocity) && trigger.matches_position(selected_sequence) {
                self.start_voice(channel, note, velocity_gain, index, owner, onset_age);
            }
        }
        // Usually new owner ids already append in order. Stealing can
        // replace an older member in place, so restore contiguous groups.
        if !self.voices.is_sorted_by_key(|voice| voice.owner) {
            self.voices
                .sort_unstable_by_key(|voice| (voice.owner, voice.age));
        }
    }

    fn start_voice(
        &mut self,
        channel: u8,
        note: u8,
        velocity_gain: f64,
        index: usize,
        owner: u64,
        onset_age: u64,
    ) {
        let region = &self.regions[index];
        let velocity = match self.velocity_curve {
            VelocityCurve::Linear => 1.0 - (1.0 - velocity_gain) * (region.amp_veltrack / 100.0),
            VelocityCurve::Preset => velocity_gain.powf(2.0 * region.amp_veltrack / 100.0),
        };
        let semitones = if region.pitch_track {
            f64::from(note) - region.root + region.tune_cents / 100.0
        } else {
            region.tune_cents / 100.0
        };
        let base_ratio = 2f64.powf(semitones / 12.0);
        let envelope = region.envelope;
        let asset_rate = region.sample.rate;
        let start = region.start as f64;
        let voices = region.unison.clamp(1, MAX_UNISON_VOICES);
        let detune = region.unison_detune_cents;
        let width = region.unison_width;
        if let Some(group) = region.group.filter(|group| *group != 0) {
            let newest_age = self.age;
            let started_at_onset = newest_age.wrapping_sub(onset_age);
            // All layers of one note belong to the same onset. Only voices
            // already sounding before it can be choked by this trigger group.
            self.voices.retain(|voice| {
                newest_age.wrapping_sub(voice.age) < started_at_onset
                    || self.regions[voice.region].off_by != Some(group)
            });
        }
        let key_gain = if region.amp_keytrack != 0.0 {
            10f64
                .powf(region.amp_keytrack * (f64::from(note) - region.amp_keycenter) / 20.0)
                .clamp(0.0, MAX_SAMPLE_GAIN)
        } else {
            1.0
        };
        let unison_gain = sample_unison_voice_gain(voices, detune, width);
        for voice_index in 0..voices {
            let position = unison_position(voice_index, voices);
            let note_ratio = base_ratio * 2f64.powf(position * detune / 1200.0);
            self.age = self.age.wrapping_add(1);
            let mut voice = SampleVoice {
                channel,
                note,
                region: index,
                owner,
                note_ratio,
                bend_ratio: 1.0,
                rate_scale: 1.0,
                position: start,
                reverse: false,
                unison_pan: unison_pan(position, width),
                velocity_gain: velocity * unison_gain * key_gain,
                envelope,
                env_level: 0.0,
                env_stage: EnvStage::Attack,
                release_ramp: ReleaseRamp::default(),
                key_down: true,
                age: self.age,
                finished: false,
            };
            voice.update_playback(
                asset_rate,
                self.sample_rate,
                self.pitch_bend[channel as usize],
            );
            if region.looping(&voice) {
                region.fold_loop_position(&mut voice);
            }
            if self.voices.len() < MAX_VOICES {
                self.voices.push(voice);
                continue;
            }
            // Steal the oldest voice without growing the preallocated vector.
            if let Some(oldest) = self
                .voices
                .iter()
                .enumerate()
                .min_by_key(|(_, voice)| voice.age)
                .map(|(index, _)| index)
            {
                self.voices[oldest] = voice;
            }
        }
    }

    /// Release a note on a channel.
    pub fn note_off(&mut self, channel: u8, note: u8) {
        self.release_keys(channel, Some(note), None);
    }

    pub(crate) fn note_off_owned(&mut self, channel: u8, note: u8, owner: u64) {
        self.release_keys(channel, Some(note), Some(owner));
    }

    fn release_keys(&mut self, channel: u8, note: Option<u8>, owner: Option<u64>) {
        let channel = channel.min(15);
        let sustain = self.sustain[channel as usize];
        let sample_rate = f64::from(self.sample_rate.max(1));
        for voice in &mut self.voices {
            if voice.channel != channel
                || note.is_some_and(|note| voice.note != note)
                || owner.is_some_and(|id| voice.owner != id)
                || !voice.key_down
            {
                continue;
            }
            let one_shot = self.regions[voice.region].loop_mode == LoopMode::OneShot;
            if one_shot {
                // SFZ one-shot regions ignore note-off and play to the end.
                continue;
            }
            if sustain {
                voice.key_down = false;
            } else {
                voice.release(sample_rate);
            }
        }
    }

    /// Set a channel pitch bend in the MIDI -8192..8191 range.
    pub fn set_pitch_bend(&mut self, channel: u8, value: i16) {
        let channel = channel.min(15);
        let channel_index = channel as usize;
        self.pitch_bend[channel_index] = value as f64 / 8192.0 * 2.0;
        let regions = &self.regions;
        let sample_rate = self.sample_rate;
        let bend = self.pitch_bend[channel_index];
        for voice in self
            .voices
            .iter_mut()
            .filter(|voice| voice.channel == channel && !voice.finished)
        {
            voice.update_playback(regions[voice.region].sample.rate, sample_rate, bend);
        }
    }

    /// Set a channel's sustain pedal.
    pub fn set_sustain(&mut self, channel: u8, enabled: bool) {
        let channel = channel.min(15);
        let was_enabled = self.sustain[channel as usize];
        self.sustain[channel as usize] = enabled;
        if was_enabled && !enabled {
            let sample_rate = f64::from(self.sample_rate.max(1));
            for voice in &mut self.voices {
                if voice.channel == channel && !voice.key_down {
                    voice.release(sample_rate);
                }
            }
        }
    }

    /// Return to the state a freshly constructed sampler has. The decoded
    /// samples stay loaded; only playback state and controllers reset.
    pub fn reset(&mut self) {
        self.voices.clear();
        self.sample_rate = 0;
        self.pitch_bend = [0.0; 16];
        self.sustain = [false; 16];
        self.round_robin = 0;
        self.age = 0;
    }

    /// Release every held key on a channel, respecting the sustain pedal.
    pub fn all_notes_off(&mut self, channel: u8) {
        self.release_keys(channel, None, None);
    }

    /// Stop every voice on a channel immediately.
    pub fn all_sound_off(&mut self, channel: u8) {
        let channel = channel.min(15);
        self.voices.retain(|voice| voice.channel != channel);
    }

    /// Dispatch one MIDI message.
    pub fn send_midi(&mut self, event: &crate::MidiMessage) {
        use crate::MidiMessage;
        match event {
            MidiMessage::NoteOn {
                channel,
                note,
                velocity,
            } => self.note_on(*channel, *note, *velocity),
            MidiMessage::NoteOff { channel, note } => self.note_off(*channel, *note),
            MidiMessage::PitchBend { channel, value } => self.set_pitch_bend(*channel, *value),
            MidiMessage::ControlChange {
                channel,
                controller,
                value,
            } => match controller {
                64 => self.set_sustain(*channel, *value >= 64),
                120 => self.all_sound_off(*channel),
                121 => {
                    self.set_sustain(*channel, false);
                    self.set_pitch_bend(*channel, 0);
                }
                123 => self.all_notes_off(*channel),
                _ => {}
            },
            _ => {}
        }
    }

    fn ensure_sample_rate(&mut self, sample_rate: u32) {
        if sample_rate == 0 || sample_rate == self.sample_rate {
            return;
        }
        self.sample_rate = sample_rate;
        for voice in &mut self.voices {
            if voice.finished {
                continue;
            }
            let rate = self.regions[voice.region].sample.rate;
            voice.update_playback(rate, sample_rate, self.pitch_bend[voice.channel as usize]);
        }
    }

    /// Render the next stereo frame at the sample rate.
    pub fn next_stereo(&mut self, sample_rate: u32) -> [f32; 2] {
        self.ensure_sample_rate(sample_rate);
        let rate = f64::from(sample_rate.max(1));
        let gain = self.gain;
        let pan = self.pan;
        let mut left = 0.0;
        let mut right = 0.0;
        for voice in &mut self.voices {
            let Some((voice_left, voice_right)) =
                render_sample_voice(voice, &self.regions, rate, gain, pan, self.mono, 1.0)
            else {
                continue;
            };
            left += voice_left;
            right += voice_right;
        }
        self.voices.retain(|voice| !voice.finished);
        [left as f32, right as f32]
    }

    /// Render one frame grouped by synth voice and oscillator slot. The
    /// caller reserves `output` so this never allocates.
    pub fn next_owned_stereo(&mut self, sample_rate: u32, output: &mut Vec<OwnedSample>) -> usize {
        self.ensure_sample_rate(sample_rate);
        let rate = f64::from(sample_rate.max(1));
        let gain = self.gain;
        let pan = self.pan;
        output.clear();
        for voice in &mut self.voices {
            let Some((left, right)) =
                render_sample_voice(voice, &self.regions, rate, gain, pan, self.mono, 1.0)
            else {
                continue;
            };
            let owner = voice.owner;
            let oscillator = self.regions[voice.region].oscillator_slot;
            match output.iter().position(|sample| sample.owner == owner) {
                Some(index) => output[index].add(oscillator, left, right),
                None if output.len() < output.capacity() => {
                    let mut sample = OwnedSample {
                        owner,
                        ..OwnedSample::default()
                    };
                    sample.add(oscillator, left, right);
                    output.push(sample);
                }
                None => {}
            }
        }
        self.voices.retain(|voice| !voice.finished);
        output.len()
    }

    /// Read and advance one synth voice's layers with their frame-local pitch
    /// ratios. Tagged layers use their own ratio; untagged ones use the common
    /// ratio. A sampler voice keeps its zone, phase, loop and envelope state.
    pub(crate) fn next_owner_stereo(
        &mut self,
        sample_rate: u32,
        owner: u64,
        common_pitch: f64,
        slot_pitch: [f64; 3],
    ) -> OwnedSample {
        self.ensure_sample_rate(sample_rate);
        let mut mix = OwnedSample {
            owner,
            ..OwnedSample::default()
        };
        let start = self.voices.partition_point(|voice| voice.owner < owner);
        for voice in self.voices[start..]
            .iter_mut()
            .take_while(|voice| voice.owner == owner)
        {
            let slot = self.regions[voice.region].oscillator_slot;
            let pitch = slot.map_or(common_pitch, |slot| slot_pitch[slot as usize]);
            let Some((left, right)) = render_sample_voice(
                voice,
                &self.regions,
                f64::from(sample_rate.max(1)),
                self.gain,
                self.pan,
                self.mono,
                pitch,
            ) else {
                continue;
            };
            mix.add(slot, left, right);
        }
        mix
    }

    /// Drop owned voices whose synth voice is gone. Unowned voices are kept.
    pub fn retain_owners(&mut self, live: &[u64]) {
        if !live.is_sorted() {
            self.voices.retain(|voice| {
                !voice.finished && (voice.owner == 0 || live.contains(&voice.owner))
            });
            return;
        }
        let mut live = live.iter().copied().peekable();
        // Both lists are in owner order. Advance past each absent owner once,
        // including when several sampler voices share one synth voice.
        self.voices.retain(|voice| {
            while live.peek().is_some_and(|owner| *owner < voice.owner) {
                live.next();
            }
            !voice.finished && (voice.owner == 0 || live.peek() == Some(&voice.owner))
        });
    }

    /// Render an interleaved stereo block. Only the output buffer is allocated.
    pub fn render_interleaved(&mut self, frames: usize, sample_rate: u32) -> Vec<f32> {
        let mut output = vec![0.0; frames * 2];
        self.render_into(&mut output, sample_rate)
            .expect("complete stereo output frames");
        output
    }

    /// Render into caller-owned interleaved stereo storage without heap
    /// operations. Empty output is valid. An incomplete frame is rejected
    /// before touching the output or advancing any voice or envelope.
    pub fn render_into(
        &mut self,
        output: &mut [f32],
        sample_rate: u32,
    ) -> Result<(), oc_audio::StereoBufferError> {
        if !output.len().is_multiple_of(2) {
            return Err(oc_audio::StereoBufferError::IncompleteFrame);
        }
        for frame in output.chunks_exact_mut(2) {
            frame.copy_from_slice(&self.next_stereo(sample_rate));
        }
        Ok(())
    }
}

impl SampleVoice {
    fn update_playback(&mut self, asset_rate: u32, output_rate: u32, bend_semitones: f64) {
        self.bend_ratio = 2f64.powf(bend_semitones / 12.0);
        self.rate_scale = f64::from(asset_rate) / f64::from(output_rate.max(1));
    }

    fn increment(&self) -> f64 {
        self.note_ratio * self.bend_ratio * self.rate_scale
    }
}

impl RuntimeRegion {
    fn looping(&self, voice: &SampleVoice) -> bool {
        self.loop_end > self.loop_start
            && match self.loop_mode {
                LoopMode::NoLoop | LoopMode::OneShot => false,
                LoopMode::LoopContinuous | LoopMode::LoopPingPong => true,
                // A pedal-held note has released its physical key, but its
                // envelope gate stays open until it enters release.
                LoopMode::LoopSustain => voice.env_stage != EnvStage::Release,
            }
    }

    #[inline]
    fn fold_loop_position(&self, voice: &mut SampleVoice) {
        let start = self.loop_start as f64;
        let end = self.loop_end as f64;
        if self.loop_mode == LoopMode::LoopPingPong {
            // The exclusive end is outside the loop. Reflect at the last
            // included sample, keeping even multi-span steps inside the loop.
            let last = end - 1.0;
            if (voice.reverse && voice.position < start)
                || (!voice.reverse && voice.position > last)
            {
                let span = last - start;
                if span == 0.0 {
                    voice.position = start;
                    voice.reverse = false;
                    return;
                }
                let period = 2.0 * span;
                let offset = voice.position - start;
                let phase = if voice.reverse { -offset } else { offset };
                let folded = phase.rem_euclid(period);
                voice.reverse = folded > span;
                voice.position = start
                    + if voice.reverse {
                        period - folded
                    } else {
                        folded
                    };
            }
        } else if voice.position >= end {
            voice.position = start + (voice.position - end) % (end - start);
        }
    }
}

/// Advance and read one sample voice. `None` once the voice is finished.
#[inline]
fn render_sample_voice(
    voice: &mut SampleVoice,
    regions: &[RuntimeRegion],
    sample_rate: f64,
    gain: f64,
    pan: f64,
    mono: bool,
    pitch_multiplier: f64,
) -> Option<(f64, f64)> {
    if voice.finished || !voice.advance_envelope(sample_rate) {
        return None;
    }
    let region = &regions[voice.region];
    let looping = region.looping(voice);
    // Loop wrapping owns the endpoint while a loop is active. The decoded
    // sample end terminates only a non-looping or released sustain voice.
    if !looping && voice.position >= region.end as f64 {
        voice.finished = true;
        return None;
    }
    let (last_frame, loop_head) = if looping {
        (
            region.loop_end as usize - 1,
            (region.loop_mode != LoopMode::LoopPingPong).then_some(region.loop_start as usize),
        )
    } else {
        // A fractional read at a slice boundary must stay in the same slice.
        (region.end.saturating_sub(1) as usize, None)
    };
    let mut sample = read_stereo_through(&region.sample, voice.position, last_frame, loop_head);
    if looping && region.loop_mode != LoopMode::LoopPingPong && region.loop_crossfade_frames > 0 {
        let remaining = region.loop_end as f64 - voice.position;
        let xf = region.loop_crossfade_frames as f64;
        if remaining > 0.0 && remaining < xf {
            // Equal-power quarter-sine crossfade into the pre-loop region
            // maintains constant perceived loudness across pad/ambient wraps
            // and meets `loop_start` continuously at wrap time.
            let u = 1.0 - remaining / xf;
            let angle = std::f64::consts::FRAC_PI_2 * u;
            let pre_pos = (region.loop_start as f64 - remaining).max(0.0);
            let pre =
                read_stereo_through(&region.sample, pre_pos, region.loop_start as usize, None);
            let (sin_a, cos_a) = angle.sin_cos();
            sample = (
                cos_a * sample.0 + sin_a * pre.0,
                cos_a * sample.1 + sin_a * pre.1,
            );
        }
    }
    let step = voice.increment() * pitch_multiplier;
    voice.position += if voice.reverse { -step } else { step };
    if looping {
        region.fold_loop_position(voice);
    }
    Some(VoiceMix::new(region, voice, gain, pan, mono).scale(sample, voice.env_level))
}

/// Linearly interpolate a decoded sample at `position`.
pub fn read_stereo(sample: &DecodedSample, position: f64) -> (f64, f64) {
    read_stereo_through(
        sample,
        position,
        sample.frame_count().saturating_sub(1),
        None,
    )
}

fn read_stereo_through(
    sample: &DecodedSample,
    position: f64,
    last: usize,
    loop_head: Option<usize>,
) -> (f64, f64) {
    let position = position.max(0.0);
    let frame = position.floor() as usize;
    let fraction = position - frame as f64;
    let frame = frame.min(last);
    let next = if frame < last {
        frame + 1
    } else {
        loop_head.unwrap_or(last)
    };
    let left = voice_mix::interpolate(sample.at(frame, 0), sample.at(next, 0), fraction);
    if sample.channels <= 1 {
        (left, left)
    } else {
        let right = voice_mix::interpolate(sample.at(frame, 1), sample.at(next, 1), fraction);
        (left, right)
    }
}

// ============================================================================
// Offline rendering helpers
// ============================================================================

/// Render a `builtin.sampler` track from already-interpreted MIDI events.
pub fn try_render_track(
    params: &[(String, ParamValue)],
    events: &[&crate::MidiEvent],
    total_samples: usize,
    sample_rate: u32,
    root: Option<&Path>,
) -> Result<Vec<f32>, String> {
    Sampler::from_params(params, root)?.render_events_track(events, total_samples, sample_rate)
}

impl Sampler {
    /// Render a prepared voice set. The caller can release the media pool
    /// lock before any audio processing.
    pub fn render_events_track(
        &mut self,
        events: &[&crate::MidiEvent],
        total_samples: usize,
        sample_rate: u32,
    ) -> Result<Vec<f32>, String> {
        if sample_rate == 0 || total_samples.checked_mul(2).is_none() {
            return Err("invalid sampler render size".into());
        }
        let mut output = vec![0.0; total_samples * 2];
        self.render_event_window(events, 0, &mut output, sample_rate);
        Ok(output)
    }

    /// Render consecutive stereo windows. Events use absolute frame offsets
    /// and must be supplied once, in order, in the window containing them.
    pub fn render_event_window(
        &mut self,
        events: &[&crate::MidiEvent],
        start: u64,
        output: &mut [f32],
        sample_rate: u32,
    ) {
        // Lazy activation after leading silence must match next_stereo's
        // initialization before the first note. Keep frame-zero ordering.
        if start > 0 {
            self.ensure_sample_rate(sample_rate);
        }
        let mut events = events.iter().peekable();
        let frames = output.len() / 2;
        let mut cursor = 0;
        while cursor < frames {
            let now = start.saturating_add(cursor as u64);
            while let Some(event) = events.next_if(|event| event.time_samples <= now) {
                self.send_midi(&event.event);
            }
            self.ensure_sample_rate(sample_rate);
            let next = events.peek().map_or(frames, |event| {
                (event.time_samples - start).min(frames as u64) as usize
            });
            self.render_span(&mut output[cursor * 2..next * 2], sample_rate);
            cursor = next;
        }
    }

    /// Voices only interact at MIDI boundaries. Render a short run per voice
    /// between those boundaries, keeping next_stereo's voice order and f64
    /// addition order at each frame. Retire finished voices before the next
    /// event so stealing and group chokes see the same live set.
    fn render_span(&mut self, mut output: &mut [f32], sample_rate: u32) {
        const FRAMES: usize = 256;
        let rate = f64::from(sample_rate.max(1));
        while !output.is_empty() {
            if self.voices.is_empty() {
                output.fill(0.0);
                return;
            }
            let (block, tail) = output.split_at_mut(output.len().min(FRAMES * 2));
            let mut mix = [[0.0_f64; 2]; FRAMES];
            let mix = &mut mix[..block.len() / 2];
            for voice in &mut self.voices {
                if voice.finished {
                    continue;
                }
                let region = &self.regions[voice.region];
                if !region.looping(voice)
                    && !voice.reverse
                    && matches!(region.sample.channels, 1 | 2)
                {
                    let levels = VoiceMix::new(region, voice, self.gain, self.pan, self.mono);
                    levels.mix_forward(voice, region, rate, mix);
                    continue;
                }
                for frame in &mut *mix {
                    let Some((left, right)) = render_sample_voice(
                        voice,
                        &self.regions,
                        rate,
                        self.gain,
                        self.pan,
                        self.mono,
                        1.0,
                    ) else {
                        break;
                    };
                    frame[0] += left;
                    frame[1] += right;
                }
            }
            self.voices.retain(|voice| !voice.finished);
            for (out, frame) in block.chunks_exact_mut(2).zip(mix) {
                out[0] = frame[0] as f32;
                out[1] = frame[1] as f32;
            }
            output = tail;
        }
    }

    /// Instrument storage in addition to the decoded sample pool.
    pub fn state_bytes(&self) -> usize {
        sampler_state_bytes(
            self.regions.capacity(),
            self.missing_triggers.capacity(),
            self.voices.capacity(),
        )
    }

    /// Certify identical channels for the lifetime of this decoded patch
    /// under send_midi. Centre balance alone cannot certify spread unison.
    pub fn channel_symmetry(&self) -> oc_audio::ChannelSymmetry {
        use oc_audio::ChannelSymmetry::{DualMono, Unknown};
        if self.regions.iter().all(|region| {
            region.pan + self.pan == 0.0
                && (region.unison == 1 || region.unison_width == 0.0)
                && (self.mono || region.sample.channel_symmetry() == DualMono)
        }) {
            DualMono
        } else {
            Unknown
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(label: &str) -> Self {
            let path = std::env::temp_dir().join(format!(
                "opencompose-sampler-{}-{label}",
                std::process::id()
            ));
            let _ = std::fs::remove_dir_all(&path);
            std::fs::create_dir_all(&path).unwrap();
            Self(path)
        }

        fn join(&self, name: &str) -> PathBuf {
            self.0.join(name)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    /// Write a 16-bit mono WAV with one sine cycle per second `frequency`.
    fn write_tone(path: &Path, frequency: f64, frames: usize, amplitude: f32) {
        let spec = hound::WavSpec {
            channels: 1,
            sample_rate: 44_100,
            bits_per_sample: 16,
            sample_format: hound::SampleFormat::Int,
        };
        let mut writer = hound::WavWriter::create(path, spec).unwrap();
        let amplitude = f64::from(amplitude);
        for frame in 0..frames {
            let value = (std::f64::consts::TAU * frequency * frame as f64 / 44_100.0).sin();
            writer
                .write_sample((value * amplitude * f64::from(i16::MAX)) as i16)
                .unwrap();
        }
        writer.finalize().unwrap();
    }

    #[test]
    fn sampler_reads_padded_wav_without_changing_samples() {
        let directory = TempDir::new("padded-wav");
        let path = directory.join("tone.wav");
        write_tone(&path, 440.0, 32, 0.25);
        let expected = decode_sample(&path).unwrap();

        let mut bytes = std::fs::read(&path).unwrap();
        bytes.splice(12..12, *b"JUNK\x01\0\0\0A\0");
        let size = (bytes.len() as u32 - 8).to_le_bytes();
        bytes[4..8].copy_from_slice(&size);
        std::fs::write(&path, &bytes).unwrap();

        let actual = decode_sample(&path).unwrap();
        assert_eq!(actual.channels, expected.channels);
        assert_eq!(actual.rate, expected.rate);
        assert_eq!(actual.frames, expected.frames);
    }

    fn aiff_fixture(float: bool) -> Vec<u8> {
        fn chunk(output: &mut Vec<u8>, id: &[u8; 4], bytes: &[u8]) {
            output.extend(id);
            output.extend((bytes.len() as u32).to_be_bytes());
            output.extend(bytes);
            if !bytes.len().is_multiple_of(2) {
                output.push(0);
            }
        }

        let mut output = b"FORM\0\0\0\0".to_vec();
        output.extend(if float { b"AIFC" } else { b"AIFF" });
        if float {
            chunk(&mut output, b"FVER", &[0xa2, 0x80, 0x51, 0x40]);
        }
        let mut common = vec![0, 2, 0, 0, 0, 3, 0, if float { 32 } else { 24 }];
        common.extend([0x40, 0x0e, 0xac, 0x44, 0, 0, 0, 0, 0, 0]); // 44.1 kHz.
        if float {
            common.extend(b"fl32\0\0");
        }
        chunk(&mut output, b"COMM", &common);
        chunk(&mut output, b"ANNO", b"synthetic");
        let mut sound = vec![0; 8];
        for value in [-1.0_f32, 0.5, -0.125, 0.0, 0.75, -0.5] {
            if float {
                sound.extend(value.to_be_bytes());
            } else {
                sound.extend(&((value * 8_388_608.0) as i32).to_be_bytes()[1..]);
            }
        }
        chunk(&mut output, b"SSND", &sound);
        let length = (output.len() as u32 - 8).to_be_bytes();
        output[4..8].copy_from_slice(&length);
        output
    }

    #[test]
    fn aiff_pcm_and_aifc_float_share_sample_pool_and_frame_limits() {
        let directory = TempDir::new("bounded-aiff");
        let wanted = [-1.0_f32, 0.5, -0.125, 0.0, 0.75, -0.5];
        for (filename, float) in [("stereo.AIF", false), ("extensionless", true)] {
            let path = directory.join(filename);
            std::fs::write(&path, aiff_fixture(float)).unwrap();
            let mut pool = SamplePool::default();
            let sample = pool.kit_layer(&path, false).unwrap();
            assert_eq!(sample.rate(), 44_100);
            assert_eq!(sample.channels(), 2);
            assert_eq!(sample.frames, wanted);
            assert!(Arc::ptr_eq(&sample, &pool.kit_layer(&path, false).unwrap()));
            assert_eq!(sample_duration_seconds(&path), Some(3.0 / 44_100.0));
            assert!(matches!(
                decode_sample_with_frame_limit(&path, 2, 8),
                Err(FrameLimitedDecodeError::FrameLimit)
            ));
            let mut budget = DecodeBudget::new(usize::MAX, &|| false);
            budget.frame_limit = Some(2);
            budget.allow_prefix = true;
            let short =
                decode_limited(&path, DecodeChannelPolicy::MonoOrStereo, &mut budget).unwrap();
            assert!(budget.truncated);
            assert_eq!(short.frames, wanted[..4]);
        }
    }

    #[test]
    fn aiff_rejects_truncated_or_inconsistent_chunks_before_decoding() {
        let directory = TempDir::new("invalid-aiff");
        let path = directory.join("sample.aiff");
        let mut bytes = aiff_fixture(false);
        std::fs::write(&path, &bytes[..bytes.len() - 1]).unwrap();
        assert!(decode_sample(&path).is_err());
        bytes[22..26].copy_from_slice(&u32::MAX.to_be_bytes()); // Declared frame count.
        std::fs::write(&path, bytes).unwrap();
        assert!(decode_sample(&path).is_err());

        let mut float = aiff_fixture(true);
        let comm = float.windows(4).position(|bytes| bytes == b"COMM").unwrap();
        float[comm + 8 + 22] = 255; // Malformed AIFC compression name.
        std::fs::write(&path, float).unwrap();
        assert!(decode_sample(&path).is_err());
    }

    #[test]
    fn packed_pcm_preserves_hound_samples_for_both_24_bit_containers() {
        let directory = TempDir::new("packed-pcm");
        let path = directory.join("tone.wav");
        for bytes_per_sample in [3, 4] {
            let spec = hound::WavSpec {
                channels: 2,
                sample_rate: 48000,
                bits_per_sample: 24,
                sample_format: hound::SampleFormat::Int,
            };
            let file = std::io::BufWriter::new(std::fs::File::create(&path).unwrap());
            let mut writer = hound::WavWriter::new_with_spec_ex(
                file,
                hound::WavSpecEx {
                    spec,
                    bytes_per_sample,
                },
            )
            .unwrap();
            let values = [-8388608_i32, -65537, -2, -1, 0, 1, 2, 65535, 8388607];
            for value in values.into_iter().cycle().take(16_390) {
                writer.write_sample(value).unwrap();
            }
            writer.finalize().unwrap();
            let mut bytes = std::fs::read(&path).unwrap();
            bytes.splice(12..12, *b"JUNK\x01\0\0\0A\0");
            let size = (bytes.len() as u32 - 8).to_le_bytes();
            bytes[4..8].copy_from_slice(&size);
            std::fs::write(&path, &bytes).unwrap();

            let expected: Vec<_> = oc_audio::wav::open_reader(&path)
                .unwrap()
                .into_samples::<i32>()
                .map(|sample| sample.unwrap() as f32 / 8388608.0)
                .collect();
            assert_eq!(expected.len(), 16_390);
            assert_eq!(sample_duration_seconds(&path), Some(8195.0 / 48000.0));
            let decoded = decode_sample(&path).unwrap();
            assert_eq!(decoded.frames, expected);
            let polls = std::cell::Cell::new(0);
            let stop = || {
                polls.set(polls.get() + 1);
                polls.get() >= 4
            };
            let mut budget = DecodeBudget::new(usize::MAX, &stop);
            assert!(decode_limited(&path, DecodeChannelPolicy::LegacyStereo, &mut budget).is_err());
            assert!(budget.interrupted);
            std::fs::write(&path, &bytes[..bytes.len() - 8]).unwrap();
            assert_eq!(sample_duration_seconds(&path), None);
            assert!(decode_sample(&path).is_err());
        }
    }

    fn zero_crossing_hz(samples: &[f32], sample_rate: u32) -> f64 {
        let mut crossings = 0usize;
        for pair in samples.windows(2) {
            if pair[0] <= 0.0 && pair[1] > 0.0 {
                crossings += 1;
            }
        }
        crossings as f64 * sample_rate as f64 / samples.len() as f64
    }

    /// Write a 16-bit stereo WAV with a constant level on both channels.
    fn write_stereo_dc(path: &Path, frames: usize, amplitude: f32) {
        let spec = hound::WavSpec {
            channels: 2,
            sample_rate: 44_100,
            bits_per_sample: 16,
            sample_format: hound::SampleFormat::Int,
        };
        let mut writer = hound::WavWriter::create(path, spec).unwrap();
        let value = (f64::from(amplitude) * f64::from(i16::MAX)) as i16;
        for _ in 0..frames {
            writer.write_sample(value).unwrap();
            writer.write_sample(value).unwrap();
        }
        writer.finalize().unwrap();
    }

    #[test]
    fn imported_mono_layers_sum_stereo_channels_at_unity() {
        let dir = TempDir::new("mono-layer");
        let path = dir.0.join("stereo.wav");
        write_stereo_dc(&path, 4_096, 0.25);
        let render = |mono: bool| {
            let mut patch = patch_with_regions(vec![region(path.clone(), 60, 60)]);
            patch.mono = mono;
            let mut sampler = Sampler::from_patch(&patch).unwrap();
            sampler.note_on(0, 60, 100);
            sampler.next_stereo(48_000)
        };
        let stereo = render(false);
        let mono = render(true);
        assert!((stereo[0] - stereo[1]).abs() < 1e-9);
        assert!((mono[0] - 2.0 * stereo[0]).abs() < 1e-4);
    }

    pub(super) fn patch_with_regions(regions: Vec<SampleRegion>) -> SamplerPatch {
        SamplerPatch {
            regions,
            ..SamplerPatch::default()
        }
    }

    pub(super) fn region(sample: PathBuf, lokey: u8, hikey: u8) -> SampleRegion {
        SampleRegion {
            sample,
            oscillator_slot: None,
            lokey,
            hikey,
            lovel: 0,
            hivel: 127,
            pitch_keycenter: 60.0,
            loop_start: None,
            loop_end: None,
            loop_crossfade: 0.0,
            loop_mode: LoopMode::NoLoop,
            offset: None,
            end: None,
            tune_cents: 0.0,
            gain: 1.0,
            amp_veltrack: 0.0,
            amp_keytrack: 0.0,
            amp_keycenter: 60.0,
            pan: 0.0,
            seq_position: None,
            seq_length: None,
            group: None,
            off_by: None,
            unison: 1,
            unison_detune_cents: 0.0,
            unison_width: 0.0,
            pitch_track: true,
            ampeg: AmpEnvelope {
                attack: 0.0,
                decay: 0.0,
                sustain: 1.0,
                release: 0.0,
                release_shape: oc_device_schema::sampler::RELEASE_SHAPE.default,
            },
        }
    }

    #[test]
    fn oscillator_slots_round_trip_and_untagged_regions_keep_legacy_json() {
        let legacy = serde_json::json!({"sample": "tone.wav"});
        let region: SampleRegion = serde_json::from_value(legacy).unwrap();
        assert_eq!(region.oscillator_slot, None);
        assert!(
            serde_json::to_value(&region)
                .unwrap()
                .get("oscillator_slot")
                .is_none()
        );
        let mut tagged = region.clone();
        tagged.oscillator_slot = Some(OscillatorSlot::B);
        let patch = patch_with_regions(vec![region, tagged]);
        let restored: SamplerPatch =
            serde_json::from_slice(&serde_json::to_vec(&patch).unwrap()).unwrap();
        assert_eq!(restored.regions[0].oscillator_slot, None);
        assert_eq!(restored.regions[1].oscillator_slot, Some(OscillatorSlot::B));
        assert_eq!(restored.oscillator_slots(), [false, true, false]);
    }

    #[test]
    fn matrix_owned_sampler_orders_stolen_voices_and_keeps_unowned_layers() {
        let dir = TempDir::new("owned-pitch-stealing");
        let path = dir.join("level.wav");
        write_stereo_dc(&path, 32, 0.125);
        let patch = patch_with_regions(vec![region(path, 60, 60)]);
        let mut sampler = Sampler::from_patch(&patch).unwrap();
        for index in 1..MAX_VOICES {
            sampler.note_on_owned(0, 60, 127, index as u64);
        }
        sampler.note_on(0, 60, 127);
        sampler.note_on_owned(0, 60, 127, 100);
        assert!(sampler.voices.is_sorted_by_key(|voice| voice.owner));
        assert!(!sampler.voices.iter().any(|voice| voice.owner == 1));
        sampler.retain_owners(&[100, 3]);
        assert_eq!(
            sampler
                .voices
                .iter()
                .map(|voice| voice.owner)
                .collect::<Vec<_>>(),
            [0, 3, 100]
        );
        assert!(sampler.next_owner_stereo(44_100, 100, 2.0, [2.0; 3]).left > 0.0);
        assert_eq!(sampler.voices[0].position, 0.0);
        assert_eq!(sampler.voices[1].position, 0.0);
        assert_eq!(sampler.voices[2].position, 2.0);
        sampler.retain_owners(&[3]);
        assert_eq!(sampler.voices.len(), 2);
    }

    #[test]
    fn owned_sampler_groups_tagged_slots_without_changing_standalone_output() {
        let dir = TempDir::new("owned-oscillator-slots");
        let file = dir.join("level.wav");
        write_stereo_dc(&file, 16, 0.125);
        let layer = |key, oscillator_slot, pan, gain| SampleRegion {
            oscillator_slot,
            pan,
            gain,
            ..region(file.clone(), key, key)
        };
        let patch = patch_with_regions(vec![
            layer(60, Some(OscillatorSlot::A), -1.0, 1.0),
            layer(60, Some(OscillatorSlot::A), -1.0, 0.5),
            layer(60, Some(OscillatorSlot::B), 1.0, 2.0),
            layer(60, None, 0.0, 0.25),
            layer(62, Some(OscillatorSlot::C), 0.0, 1.0),
        ]);
        let mut owned = Sampler::from_patch(&patch).unwrap();
        let mut standalone = Sampler::from_patch(&patch).unwrap();
        let mut output = Vec::with_capacity(MAX_VOICES);
        assert_eq!(patch.oscillator_slots(), [true; 3]);
        assert_eq!(owned.next_owned_stereo(44_100, &mut output), 0);
        owned.note_on_owned(0, 60, 100, 17);
        owned.note_on_owned(0, 62, 100, 19);
        standalone.note_on(0, 60, 100);
        standalone.note_on(0, 62, 100);
        let capacity = output.capacity();
        assert_eq!(owned.next_owned_stereo(44_100, &mut output), 2);
        assert_eq!(output.capacity(), capacity);
        let [a, b] = output.as_slice() else {
            panic!("expected two owners")
        };
        assert_eq!((a.owner, b.owner), (17, 19));
        let approx =
            |left: f64, right: f64| assert!((left - right).abs() < 0.0001, "{left} vs {right}");
        approx(a.left, a.right);
        assert!(a.left > 0.0);
        approx(a.slots[0][0], 6.0 * a.left);
        approx(a.slots[1][1], 8.0 * a.right);
        assert_eq!(a.slots[0][1], 0.0);
        assert_eq!(a.slots[1][0], 0.0);
        assert_eq!(a.slots[2], [0.0; 2]);
        assert_eq!([b.left, b.right], [0.0; 2]);
        assert_eq!(b.slots[0], [0.0; 2]);
        assert_eq!(b.slots[1], [0.0; 2]);
        assert!(b.slots[2][0] > 0.0);
        let reference = standalone.next_stereo(44_100);
        approx(
            f64::from(reference[0]),
            a.left + a.slots[0][0] + b.slots[2][0],
        );
        approx(
            f64::from(reference[1]),
            a.right + a.slots[1][1] + b.slots[2][1],
        );
    }

    #[test]
    fn shared_sample_pool_keeps_voice_state_and_pan_proofs_independent() {
        use oc_audio::ChannelSymmetry::{DualMono, Unknown};
        let dir = TempDir::new("shared-pool");
        let path = dir.join("tone.wav");
        write_tone(&path, 400.0, 1000, 0.2);
        let mut patch = patch_with_regions(vec![region(path, 60, 60)]);
        let mut pool = SamplePool::default();
        let mut first = Sampler::from_patch_in(&patch, &mut pool).unwrap();
        let storage = pool.resident_bytes();
        patch.regions[0].unison = 3;
        patch.regions[0].unison_width = 1.0;
        let second = Sampler::from_patch_in(&patch, &mut pool).unwrap();
        assert!(storage >= 1000 * size_of::<f32>());
        assert_eq!(pool.resident_bytes(), storage);
        assert_eq!(first.channel_symmetry(), DualMono);
        assert_eq!(second.channel_symmetry(), Unknown);
        first.note_on(0, 60, 100);
        assert!(first.is_active());
        assert!(!second.is_active());
    }

    #[test]
    fn sample_evidence_distinguishes_cached_and_newly_loaded_orientations() {
        let dir = TempDir::new("sample-evidence");
        let path = dir.join("tone.wav");
        write_tone(&path, 400.0, 1000, 0.2);
        let mut pool = SamplePool::default();
        pool.kit_layer(&path, false).unwrap();
        let alternate = dir.join("replacement.wav");
        write_tone(&alternate, 500.0, 1000, 0.2);
        std::fs::rename(alternate, &path).unwrap();
        pool.begin_evidence();
        pool.kit_layer(&path, false).unwrap();
        pool.kit_layer(&path, true).unwrap();
        pool.kit_layer(&path, true).unwrap();
        let evidence = pool.finish_evidence().unwrap();
        assert!(!evidence.incomplete);
        assert_eq!(evidence.files.len(), 2);
        assert_ne!(evidence.files[0].stamp, evidence.files[1].stamp);
        assert_eq!(
            FileStamp::read_path_metadata(&path).unwrap(),
            evidence.files[1].stamp
        );

        let mut pool = SamplePool::default();
        let patch = patch_with_regions(vec![region(path.clone(), 60, 60)]);
        pool.begin_evidence();
        Sampler::from_patch_in(&patch, &mut pool).unwrap();
        let sampler = pool.finish_evidence().unwrap();
        assert!(!sampler.incomplete);
        assert_eq!(sampler.files.len(), 1);
        assert!(pool.snapshot_kit_samples(1 << 20, 1).is_none());
    }

    #[test]
    fn kit_loaded_first_preserves_the_sampler_stereo_proof() {
        let dir = TempDir::new("kit-before-sampler");
        let path = dir.join("tone.wav");
        write_stereo_dc(&path, 8192, 0.2);
        let mut pool = SamplePool::default();
        let layer = pool.kit_layer(&path, false).unwrap();
        let patch = patch_with_regions(vec![region(path, 60, 60)]);
        let sampler = Sampler::from_patch_in(&patch, &mut pool).unwrap();
        assert!(Arc::ptr_eq(&layer, &sampler.regions[0].sample));
        assert_eq!(
            sampler.channel_symmetry(),
            oc_audio::ChannelSymmetry::DualMono
        );
    }

    #[test]
    fn shared_sample_pool_enforces_the_remaining_budget_before_each_decode() {
        let dir = TempDir::new("bounded-pool");
        let first = dir.join("one.wav");
        let second = dir.join("two.wav");
        write_tone(&first, 400.0, 1000, 0.2);
        write_tone(&second, 480.0, 2000, 0.2);
        let patch = patch_with_regions(vec![
            region(first.clone(), 60, 60),
            region(second.clone(), 61, 61),
        ]);
        let mut pool = SamplePool::default();
        let state = sampler_state_bytes(2, 0, MAX_VOICES);
        let limit = state + 2 * size_of::<DecodedSample>() + 1500 * size_of::<f32>();
        assert!(
            Sampler::try_from_patch_in(&patch, &mut pool, limit, &|| false)
                .unwrap()
                .is_none()
        );
        assert!(pool.decoded.contains_key(&first));
        assert!(!pool.decoded.contains_key(&second));
        assert!(pool.resident_bytes() + state <= limit);
        // Unknown header sizes must respect the same limit on growth.
        let mut budget = DecodeBudget::new(12, &|| false);
        let mut frames = vec![];
        for _ in 0..3 {
            push_decoded(&mut frames, 0.0, &second, &mut budget).unwrap();
        }
        assert!(push_decoded(&mut frames, 0.0, &second, &mut budget).is_err());
        assert!(budget.interrupted);
        assert_eq!(frames.capacity(), 3);
    }

    #[test]
    fn shared_sample_pool_cancels_inside_a_file_and_proves_stereo_once() {
        let dir = TempDir::new("cancel-pool");
        let path = dir.join("tone.wav");
        write_stereo_dc(&path, 65536, 0.2);
        let patch = patch_with_regions(vec![region(path, 60, 60); 128]);
        let mut pool = SamplePool::default();
        let checks = std::cell::Cell::new(0);
        let stopped = || {
            checks.set(checks.get() + 1);
            checks.get() >= 8
        };
        assert!(
            Sampler::try_from_patch_in(&patch, &mut pool, usize::MAX, &stopped)
                .unwrap()
                .is_none()
        );
        assert!(pool.decoded.is_empty());
        let sampler = Sampler::from_patch_in(&patch, &mut pool).unwrap();
        assert_eq!(pool.decoded.len(), 1);
        assert!(pool.decoded.values().next().unwrap().identical_stereo);
        assert_eq!(
            sampler.channel_symmetry(),
            oc_audio::ChannelSymmetry::DualMono
        );
    }

    #[test]
    fn shared_sample_pool_reads_one_sfz_snapshot_for_independent_instruments() {
        let dir = TempDir::new("sfz-snapshot");
        let file = dir.join("tone.sfz");
        write_tone(&dir.join("tone.wav"), 400.0, 1000, 0.2);
        std::fs::write(&file, "<region> sample=tone.wav").unwrap();
        let mut params = vec![(
            "sampler.sfz_file".to_string(),
            ParamValue::String("tone.sfz".into()),
        )];
        let mut sources = HashMap::new();
        let first = patch_from_params_in(&params, Some(&dir.0), &mut sources).unwrap();
        std::fs::remove_file(file).unwrap();
        params.push(("sampler.pan".into(), ParamValue::Number(0.5)));
        let second = patch_from_params_in(&params, Some(&dir.0), &mut sources).unwrap();
        assert_eq!(first.sfz, second.sfz);
        assert_eq!(second.pan, 0.5);
        assert_eq!(sources.len(), 1);
        assert!(patch_from_params(&params, Some(&dir.0)).is_err());
    }

    #[test]
    fn offline_sampler_windows_skip_silence_without_skipping_controller_state() {
        use crate::{MidiEvent, MidiMessage::*};
        let dir = TempDir::new("silent-span");
        let path = dir.join("tone.wav");
        write_tone(&path, 330.0, 1000, 0.2);
        let patch = patch_with_regions(vec![region(path, 60, 60)]);
        let mut reference = Sampler::from_patch(&patch).unwrap();
        let mut windowed = Sampler::from_patch(&patch).unwrap();
        let events = [
            (
                0,
                NoteOn {
                    channel: 0,
                    note: 60,
                    velocity: 127,
                },
            ),
            (
                500,
                NoteOff {
                    channel: 0,
                    note: 60,
                },
            ),
            (
                2500,
                PitchBend {
                    channel: 0,
                    value: 500,
                },
            ),
            (
                3000,
                ControlChange {
                    channel: 0,
                    controller: 64,
                    value: 127,
                },
            ),
            (
                8000,
                NoteOn {
                    channel: 0,
                    note: 60,
                    velocity: 90,
                },
            ),
            (
                8100,
                NoteOff {
                    channel: 0,
                    note: 60,
                },
            ),
            (
                8300,
                ControlChange {
                    channel: 0,
                    controller: 64,
                    value: 0,
                },
            ),
        ]
        .map(|(time_samples, event)| MidiEvent {
            time_samples,
            event,
            track_index: 0,
        });
        let mut expected = Vec::new();
        for t in 0..9000 {
            for event in events.iter().filter(|e| e.time_samples == t) {
                reference.send_midi(&event.event);
            }
            expected.extend(reference.next_stereo(48000));
        }
        let mut actual = vec![f32::NAN; expected.len()];
        for (start, end) in [
            (0, 800),
            (800, 3000),
            (3000, 8000),
            (8000, 8101),
            (8101, 9000),
        ] {
            let block = events
                .iter()
                .filter(|e| (start..end).contains(&e.time_samples))
                .collect::<Vec<_>>();
            windowed.render_event_window(
                &block,
                start,
                &mut actual[start as usize * 2..end as usize * 2],
                48000,
            );
        }
        assert!(
            actual
                .iter()
                .zip(&expected)
                .all(|(a, b)| a.to_bits() == b.to_bits())
        );
        assert_eq!(windowed.is_active(), reference.is_active());
    }

    #[test]
    fn centered_stereo_sustain_matches_each_f64_sum_and_final_position() {
        let dir = TempDir::new("stereo-sustain");
        let path = dir.join("stereo.wav");
        let mut writer = hound::WavWriter::create(
            &path,
            hound::WavSpec {
                channels: 2,
                sample_rate: 48_000,
                bits_per_sample: 16,
                sample_format: hound::SampleFormat::Int,
            },
        )
        .unwrap();
        for i in 0..720_i16 {
            writer
                .write_sample(if i < 627 { i * 19 - 6500 } else { -29000 })
                .unwrap();
            writer
                .write_sample(if i < 627 { 9000 - i * 27 } else { 27000 })
                .unwrap();
        }
        writer.finalize().unwrap();

        let mut spec = region(path, 0, 127);
        spec.offset = Some(7);
        spec.end = Some(627);
        spec.ampeg.sustain = 0.681;
        spec.amp_veltrack = 53.1;
        let patch = patch_with_regions(vec![spec]);
        let make = || {
            let mut sampler = Sampler::from_patch(&patch).unwrap();
            sampler.note_on(0, 60, 91);
            sampler.next_stereo(44_100);
            sampler.next_stereo(44_100);
            assert_eq!(sampler.voices[0].env_stage, EnvStage::Sustain);
            sampler
        };
        for (mono, pan, spread) in [
            (false, 0.0, 0.0),
            (false, 0.25, 0.0),
            (false, 0.0, -0.31),
            (true, 0.0, 0.0),
        ] {
            let mut actual = make();
            let mut scalar = make();
            actual.voices[0].unison_pan = spread;
            scalar.voices[0].unison_pan = spread;
            let region = &actual.regions[0];
            let voice = &mut actual.voices[0];
            let gain = 0.77451;
            let levels = VoiceMix::new(region, voice, gain, pan, mono);
            for count in [1, 255, 17, 256, 96] {
                let mut sum = [[0.021_f64, -0.319]; 256];
                let operations = crate::test_alloc::operations(|| {
                    levels.mix_forward(voice, region, 44_100.0, &mut sum[..count]);
                });
                assert_eq!(operations, 0);
                for frame in &sum[..count] {
                    let mut expected = [0.021_f64, -0.319];
                    if let Some((left, right)) = render_sample_voice(
                        &mut scalar.voices[0],
                        &scalar.regions,
                        44_100.0,
                        gain,
                        pan,
                        mono,
                        1.0,
                    ) {
                        expected[0] += left;
                        expected[1] += right;
                    }
                    assert_eq!(frame.map(f64::to_bits), expected.map(f64::to_bits));
                }
                assert_eq!(
                    voice.position.to_bits(),
                    scalar.voices[0].position.to_bits()
                );
                assert_eq!(voice.finished, scalar.voices[0].finished);
            }
            assert!(voice.finished);
        }
    }

    #[test]
    fn offline_sampler_windows_match_fractional_slices_and_release_without_heap_work() {
        let dir = TempDir::new("forward-window");
        for (channels, mono, mode) in [
            (1, false, LoopMode::NoLoop),
            (2, false, LoopMode::NoLoop),
            (2, true, LoopMode::OneShot),
            (2, false, LoopMode::LoopSustain),
        ] {
            let path = dir.join("ramp.wav");
            let mut writer = hound::WavWriter::create(
                &path,
                hound::WavSpec {
                    channels,
                    sample_rate: 44_100,
                    bits_per_sample: 16,
                    sample_format: hound::SampleFormat::Int,
                },
            )
            .unwrap();
            for i in 0..640_i16 {
                // The next slice starts with a discontinuity in both channels.
                writer
                    .write_sample(if i < 613 { i * 21 - 7000 } else { -30000 })
                    .unwrap();
                if channels == 2 {
                    writer
                        .write_sample(if i < 613 { 5000 - i * 13 } else { 30000 })
                        .unwrap();
                }
            }
            writer.finalize().unwrap();

            let mut spec = region(path, 0, 127);
            spec.offset = Some(9);
            spec.end = Some(613);
            spec.loop_mode = mode;
            spec.loop_start = Some(57);
            spec.loop_end = Some(233);
            spec.pan = -0.37;
            spec.unison = 3;
            spec.unison_width = 0.65;
            spec.unison_detune_cents = 17.0;
            spec.amp_veltrack = 58.0;
            spec.ampeg = AmpEnvelope {
                attack: 0.0007,
                decay: 0.001,
                sustain: 0.68,
                release: 0.01,
                release_shape: -1.2,
            };
            let mut patch = patch_with_regions(vec![spec]);
            patch.mono = mono;
            patch.pan = 0.07;
            patch.gain = 0.77;
            let mut reference = Sampler::from_patch(&patch).unwrap();
            let mut windowed = Sampler::from_patch(&patch).unwrap();
            let mut actual = [f32::NAN; 2048];
            for _ in 0..2 {
                reference.reset();
                reference.note_on(0, 60, 101);
                let operations = crate::test_alloc::operations(|| {
                    windowed.reset();
                    windowed.note_on(0, 60, 101);
                });
                assert_eq!(operations, 0);
                for (start, end, rate) in [(0, 129, 48000), (129, 413, 48000), (413, 1024, 44100)] {
                    let control = |sampler: &mut Sampler| match start {
                        129 => sampler.set_pitch_bend(0, -419),
                        413 => sampler.note_off(0, 60),
                        _ => {}
                    };
                    control(&mut reference);
                    let block = &mut actual[start * 2..end * 2];
                    block.fill(f32::NAN);
                    let operations = crate::test_alloc::operations(|| {
                        control(&mut windowed);
                        windowed.render_event_window(&[], start as u64, block, rate);
                    });
                    assert_eq!(operations, 0);
                    for (i, frame) in block.chunks_exact(2).enumerate() {
                        let expected = reference.next_stereo(rate);
                        assert_eq!(
                            [frame[0].to_bits(), frame[1].to_bits()],
                            expected.map(f32::to_bits),
                            "frame {}, {mode:?}, {channels} channels, mono {mono}",
                            start + i
                        );
                    }
                    assert_eq!(windowed.is_active(), reference.is_active());
                }
                assert!(actual[..258].iter().any(|s| s.abs() > 0.01));
                assert!(!windowed.is_active());
            }
        }
    }

    #[test]
    fn offline_sampler_windows_keep_voice_order_across_polyphony_loops_and_release() {
        use crate::{MidiEvent, MidiMessage::*};
        let dir = TempDir::new("voice-spans");
        let path = dir.join("tone.wav");
        write_tone(&path, 330.0, 989, 0.2);
        let mut looping = region(path.clone(), 0, 127);
        looping.loop_mode = LoopMode::LoopPingPong;
        looping.loop_start = Some(49);
        looping.loop_end = Some(811);
        looping.ampeg.attack = 0.01;
        looping.ampeg.release = 0.03;
        looping.unison = 3;
        looping.unison_width = 0.4;
        looping.unison_detune_cents = 9.0;
        let patch = patch_with_regions(vec![looping, region(path, 0, 127)]);
        let mut reference = Sampler::from_patch(&patch).unwrap();
        let mut windowed = Sampler::from_patch(&patch).unwrap();
        let mut events: Vec<_> = (0..20_u8)
            .map(|n| MidiEvent {
                time_samples: u64::from(n) * 15,
                event: NoteOn {
                    channel: 0,
                    note: 48 + n,
                    velocity: 100 + n,
                },
                track_index: 0,
            })
            .collect();
        for (time_samples, event) in [
            (
                511,
                PitchBend {
                    channel: 0,
                    value: -352,
                },
            ),
            (
                810,
                ControlChange {
                    channel: 0,
                    controller: 123,
                    value: 0,
                },
            ),
            (
                1024,
                NoteOn {
                    channel: 0,
                    note: 62,
                    velocity: 97,
                },
            ),
            (
                2147,
                NoteOff {
                    channel: 0,
                    note: 62,
                },
            ),
        ] {
            events.push(MidiEvent {
                time_samples,
                event,
                track_index: 0,
            });
        }
        let mut expected = Vec::new();
        for t in 0..4096 {
            for event in events.iter().filter(|e| e.time_samples == t) {
                reference.send_midi(&event.event);
            }
            expected.extend(reference.next_stereo(48000));
        }
        let mut actual = vec![f32::NAN; expected.len()];
        for (start, end) in [(0, 777), (777, 1024), (1024, 3001), (3001, 4096)] {
            let block: Vec<_> = events
                .iter()
                .filter(|e| (start..end).contains(&e.time_samples))
                .collect();
            windowed.render_event_window(
                &block,
                start,
                &mut actual[start as usize * 2..end as usize * 2],
                48000,
            );
        }
        assert_eq!(
            actual
                .iter()
                .zip(&expected)
                .position(|(a, b)| a.to_bits() != b.to_bits()),
            None
        );
        assert_eq!(windowed.is_active(), reference.is_active());
    }

    fn render_note(sampler: &mut Sampler, note: u8, velocity: u8, frames: usize) -> Vec<f32> {
        sampler.note_on(0, note, velocity);
        let mut output = Vec::with_capacity(frames);
        for _ in 0..frames {
            let [left, _] = sampler.next_stereo(44_100);
            output.push(left);
        }
        output
    }

    #[test]
    fn selects_key_zones_and_pitch_follows_the_root() {
        let dir = TempDir::new("zones");
        let low = dir.join("low.wav");
        let high = dir.join("high.wav");
        write_tone(&low, 220.0, 44_100, 0.8);
        write_tone(&high, 440.0, 44_100, 0.8);
        let mut low_region = region(low, 0, 59);
        low_region.pitch_keycenter = 48.0;
        let high_region = region(high, 60, 127);
        let patch = patch_with_regions(vec![low_region, high_region]);
        let mut sampler = Sampler::from_patch(&patch).unwrap();
        let low_output = render_note(&mut sampler, 48, 100, 22_050);
        let high_output = render_note(&mut sampler, 60, 100, 22_050);
        assert!((zero_crossing_hz(&low_output, 44_100) - 220.0).abs() < 3.0);
        assert!((zero_crossing_hz(&high_output, 44_100) - 440.0).abs() < 3.0);

        // One octave above the root doubles the playback frequency.
        let mut sampler = Sampler::from_patch(&patch).unwrap();
        let octave = render_note(&mut sampler, 72, 100, 22_050);
        assert!((zero_crossing_hz(&octave, 44_100) - 880.0).abs() < 4.0);
    }

    #[test]
    fn velocity_zones_select_the_matching_region() {
        let dir = TempDir::new("velocity");
        let soft = dir.join("soft.wav");
        let loud = dir.join("loud.wav");
        write_tone(&soft, 220.0, 44_100, 0.2);
        write_tone(&loud, 660.0, 44_100, 0.9);
        let mut soft_region = region(soft, 0, 127);
        soft_region.hivel = 63;
        let mut loud_region = region(loud, 0, 127);
        loud_region.lovel = 64;
        let patch = patch_with_regions(vec![soft_region, loud_region]);
        let mut sampler = Sampler::from_patch(&patch).unwrap();
        let soft_output = render_note(&mut sampler, 60, 32, 22_050);
        let loud_output = render_note(&mut sampler, 60, 100, 22_050);
        assert!((zero_crossing_hz(&soft_output, 44_100) - 220.0).abs() < 3.0);
        assert!((zero_crossing_hz(&loud_output, 44_100) - 660.0).abs() < 5.0);
        // The velocity zone gain is applied, not just the sample choice.
        let soft_peak = soft_output
            .iter()
            .fold(0.0f32, |peak, value| peak.max(value.abs()));
        let loud_peak = loud_output
            .iter()
            .fold(0.0f32, |peak, value| peak.max(value.abs()));
        assert!(loud_peak > soft_peak * 2.0);
    }

    #[test]
    fn continuous_loop_wraps_inside_the_loop_points() {
        let dir = TempDir::new("loop");
        let path = dir.join("loop.wav");
        write_tone(&path, 441.0, 4_410, 0.8);
        let mut region = region(path, 0, 127);
        region.loop_start = Some(1_000);
        region.loop_end = Some(3_000);
        region.loop_mode = LoopMode::LoopContinuous;
        let mut sampler = Sampler::from_patch(&patch_with_regions(vec![region.clone()])).unwrap();
        sampler.note_on(0, 60, 100);
        let mut after_loop_end = Vec::new();
        for frame in 0..12_000 {
            let [left, _] = sampler.next_stereo(44_100);
            if frame >= 4_000 {
                after_loop_end.push(left);
            }
        }
        assert!(sampler.is_active());
        assert!(after_loop_end.iter().any(|sample| sample.abs() > 0.1));
        // A one-shot region stops at the end of the decoded sample.
        let mut one_shot = region;
        one_shot.sample = dir.join("loop.wav");
        one_shot.loop_mode = LoopMode::OneShot;
        one_shot.loop_start = None;
        one_shot.loop_end = None;
        let mut sampler = Sampler::from_patch(&patch_with_regions(vec![one_shot])).unwrap();
        sampler.note_on(0, 60, 100);
        for _ in 0..10_000 {
            sampler.next_stereo(44_100);
        }
        assert!(!sampler.is_active());
    }

    #[test]
    fn loops_at_the_sample_end_keep_playing_at_unity_and_octave_rates() {
        let dir = TempDir::new("loop-at-end");
        let path = dir.join("loop.wav");
        write_tone(&path, 441.0, 4_410, 0.8);
        for mode in [
            LoopMode::LoopContinuous,
            LoopMode::LoopSustain,
            LoopMode::LoopPingPong,
        ] {
            for loop_end in [None, Some(4_410)] {
                for note in [60, 72] {
                    let mut region = region(path.clone(), 0, 127);
                    region.loop_mode = mode;
                    region.loop_end = loop_end;
                    let mut sampler =
                        Sampler::from_patch(&patch_with_regions(vec![region])).unwrap();
                    sampler.note_on(0, note, 100);
                    let mut late_peak = 0.0_f32;
                    for frame in 0..12_000 {
                        let [left, _] = sampler.next_stereo(44_100);
                        if frame >= 8_000 {
                            late_peak = late_peak.max(left.abs());
                        }
                    }
                    assert!(sampler.is_active(), "{mode:?}, {loop_end:?}, {note}");
                    assert!(late_peak > 0.1, "looped audio must remain audible");
                    if mode == LoopMode::LoopSustain {
                        sampler.note_off(0, note);
                        for _ in 0..5_000 {
                            sampler.next_stereo(44_100);
                        }
                        assert!(!sampler.is_active(), "sustain loop must release");
                    }
                }
            }
        }
    }

    #[test]
    fn releasing_an_owned_sample_respects_its_sibling_and_the_pedal() {
        let dir = TempDir::new("owned-release");
        let path = dir.join("tone.wav");
        write_tone(&path, 220.0, 8_820, 0.8);
        let mut region = region(path, 0, 127);
        region.ampeg.release = 0.005;
        let mut sampler = Sampler::from_patch(&patch_with_regions(vec![region])).unwrap();
        sampler.note_on_owned(0, 60, 100, 3);
        sampler.note_on_owned(0, 60, 100, 4);
        sampler.set_sustain(0, true);
        sampler.note_off_owned(0, 60, 4);
        for _ in 0..1000 {
            sampler.next_stereo(44_100);
        }
        assert_eq!(sampler.voices.len(), 2);
        sampler.set_sustain(0, false);
        for _ in 0..1000 {
            sampler.next_stereo(44_100);
        }
        assert_eq!(sampler.voices.len(), 1);
        assert_eq!(sampler.voices[0].owner, 3);
        sampler.note_off_owned(0, 60, 3);
        for _ in 0..1000 {
            sampler.next_stereo(44_100);
        }
        assert!(!sampler.is_active());
    }

    #[test]
    fn note_off_releases_and_looping_stops_with_loop_sustain() {
        let dir = TempDir::new("release");
        let path = dir.join("sustain.wav");
        write_tone(&path, 220.0, 8_820, 0.8);
        let mut region = region(path, 0, 127);
        region.loop_start = Some(100);
        region.loop_end = Some(8_000);
        region.loop_mode = LoopMode::LoopSustain;
        region.ampeg.release = 0.01;
        let mut sampler = Sampler::from_patch(&patch_with_regions(vec![region])).unwrap();
        sampler.note_on(0, 60, 100);
        for _ in 0..1_000 {
            sampler.next_stereo(44_100);
        }
        assert!(sampler.is_active());
        sampler.note_off(0, 60);
        for _ in 0..1_000 {
            sampler.next_stereo(44_100);
        }
        assert!(!sampler.is_active());
    }

    #[test]
    fn flac_fixture_decodes_and_plays() {
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/sampler/tone.flac");
        assert!(path.exists(), "missing FLAC fixture: {}", path.display());
        let decoded = decode_sample(&path).unwrap();
        assert!(decoded.frame_count() > 1_000);
        assert!(decoded.rate > 0);
        let mut region = region(path, 0, 127);
        region.pitch_keycenter = 60.0;
        let mut sampler = Sampler::from_patch(&patch_with_regions(vec![region])).unwrap();
        let output = render_note(&mut sampler, 60, 100, 4_000);
        let peak = output
            .iter()
            .fold(0.0f32, |peak, value| peak.max(value.abs()));
        assert!(peak > 0.05, "FLAC fixture rendered silence");
    }

    #[test]
    fn relocating_sfz_uses_runtime_region_tokens_and_clears_search_paths() {
        let text = concat!(
            "// preserved comment\r\n",
            "<control> default_path='first folder'\r\n",
            "<region> key=60 sample=old.wav sample='piano C.wav' pan=-10\r\n",
            "<region> sample=piano D.wav key=62\r\n",
            "<control> default_path=second/\r\n",
            "<region> SAMPLE=bell.wav KEY=65\r\n",
        );
        let mut seen = Vec::new();
        let rewritten = rewrite_sfz_sample_paths(text, |sample, default_path| {
            seen.push((sample.to_owned(), default_path.unwrap().to_owned()));
            Some(format!("asset-{}.wav", seen.len()))
        })
        .unwrap();
        assert_eq!(
            seen,
            [
                ("piano C.wav".into(), "first folder".into()),
                ("piano D.wav".into(), "first folder".into()),
                ("bell.wav".into(), "second/".into()),
            ]
        );
        assert_eq!(
            rewritten,
            concat!(
                "// preserved comment\r\n",
                "<control> default_path=\"\"\r\n",
                "<region> key=60 sample=old.wav sample=\"asset-1.wav\" pan=-10\r\n",
                "<region> sample=\"asset-2.wav\" key=62\r\n",
                "<control> default_path=\"\"\r\n",
                "<region> SAMPLE=\"asset-3.wav\" KEY=65\r\n",
            ),
        );
    }

    #[test]
    fn sfz_control_default_path_and_doubled_separators_resolve() {
        let dir = TempDir::new("default-path");
        let samples = dir.0.join("Upright Piano Samples");
        std::fs::create_dir_all(&samples).unwrap();
        write_tone(&samples.join("C4.wav"), 220.0, 2_000, 0.5);
        // Imported SFZ files keep the directory in <control> and write
        // libSFZ-style doubled separators inside the sample path.
        let sfz = "// Hoffman 112 Upright\n\
<control>\n\
default_path=Upright Piano Samples/\n\
<group> amp_veltrack=25\n\
<region> lokey=0 hikey=127 pitch_keycenter=60 sample=C4.wav\n";
        let patch = patch_from_sfz_text(sfz, std::slice::from_ref(&dir.0));
        assert_eq!(patch.regions.len(), 1);
        assert!(patch.regions[0].sample.is_file());
        assert!((patch.regions[0].amp_veltrack - 25.0).abs() < 1e-9);
        // Both comment styles are ignored, not parsed as opcodes.
        assert!(patch.diagnostics.is_empty(), "{:?}", patch.diagnostics);

        let doubled = "// libSFZ\n\
<control> default_path=Upright Piano Samples\n\
<region> lokey=0 hikey=127 pitch_keycenter=60 sample=Upright Piano Samples//C4.wav\n";
        let patch = patch_from_sfz_text(doubled, std::slice::from_ref(&dir.0));
        assert_eq!(patch.regions.len(), 1);
        assert!(patch.regions[0].sample.is_file());

        // A trailing comment still strips; a path separator does not.
        let commented = "<region> lokey=0 hikey=127 pitch_keycenter=60 sample=Upright Piano Samples//C4.wav // tail\n".to_string();
        let patch = patch_from_sfz_text(&commented, std::slice::from_ref(&dir.0));
        assert_eq!(patch.regions.len(), 1);
        assert!(patch.regions[0].sample.is_file());
    }

    #[test]
    fn sfz_global_section_applies_to_every_region() {
        let dir = TempDir::new("global");
        let path = dir.join("tone.wav");
        write_tone(&path, 220.0, 1_000, 0.5);
        let sfz = format!(
            "<global>\namp_veltrack=50\nampeg_release=2\n\
<group> ampeg_release=1\n\
<region> lokey=0 hikey=59 pitch_keycenter=48 sample={}\n\
<region> key=72 amp_veltrack=10 sample={}\n",
            path.display(),
            path.display()
        );
        let patch = patch_from_sfz_text(&sfz, &[]);
        assert_eq!(patch.regions.len(), 2);
        assert!((patch.regions[0].amp_veltrack - 50.0).abs() < 1e-9);
        assert!((patch.regions[0].ampeg.release - 1.0).abs() < 1e-9);
        // A region-level opcode still wins over global and group defaults.
        assert!((patch.regions[1].amp_veltrack - 10.0).abs() < 1e-9);
    }

    #[test]
    fn imported_velocity_curve_squares_the_sfz_tracking() {
        let dir = TempDir::new("velocity-law");
        let path = dir.join("dc.wav");
        write_stereo_dc(&path, 4_096, 0.5);
        let mut region = region(path, 0, 127);
        region.amp_veltrack = 100.0;
        let peak_at = |curve: VelocityCurve, velocity: u8| {
            let mut patch = patch_with_regions(vec![region.clone()]);
            patch.velocity_curve = curve;
            let mut sampler = Sampler::from_patch(&patch).unwrap();
            sampler.note_on(0, 60, velocity);
            sampler.next_stereo(48_000)[0]
        };
        let linear = peak_at(VelocityCurve::Linear, 32) / peak_at(VelocityCurve::Linear, 127);
        let imported = peak_at(VelocityCurve::Preset, 32) / peak_at(VelocityCurve::Preset, 127);
        let velocity = 32.0 / 127.0;
        assert!((linear - velocity).abs() < 1e-6);
        assert!((imported - velocity * velocity).abs() < 1e-6);
    }

    #[test]
    fn zone_gain_follows_the_sample_level_without_rms_normalisation() {
        let dir = TempDir::new("no-normalisation");
        let quiet = dir.join("quiet.wav");
        let loud = dir.join("loud.wav");
        write_tone(&quiet, 220.0, 4_410, 0.1);
        write_tone(&loud, 220.0, 4_410, 0.4);
        let patch = patch_with_regions(vec![region(quiet, 0, 59), region(loud, 60, 127)]);
        let mut sampler = Sampler::from_patch(&patch).unwrap();
        let quiet_peak = render_note(&mut sampler, 48, 127, 2_000)
            .iter()
            .fold(0.0f32, |peak, value| peak.max(value.abs()));
        let mut sampler = Sampler::from_patch(&patch).unwrap();
        let loud_peak = render_note(&mut sampler, 60, 127, 2_000)
            .iter()
            .fold(0.0f32, |peak, value| peak.max(value.abs()));
        // Zones keep the sample's own level: the quieter zone is 12 dB down,
        // not matched to the louder one by a per-region normalisation.
        assert!((loud_peak / quiet_peak - 4.0).abs() < 0.1);
    }

    #[test]
    fn velocity_layers_hold_a_constant_level_without_tracking() {
        let dir = TempDir::new("velocity-layers");
        let path = dir.join("layer.wav");
        write_tone(&path, 220.0, 4_410, 0.5);
        let mut soft = region(path.clone(), 0, 127);
        soft.hivel = 63;
        soft.amp_veltrack = 0.0;
        let mut loud = region(path, 0, 127);
        loud.lovel = 64;
        loud.amp_veltrack = 0.0;
        let patch = patch_with_regions(vec![soft, loud]);
        let peak_at = |velocity: u8| {
            let mut sampler = Sampler::from_patch(&patch).unwrap();
            render_note(&mut sampler, 60, velocity, 2_000)
                .iter()
                .fold(0.0f32, |peak, value| peak.max(value.abs()))
        };
        // amp_veltrack=0 is the factory layering convention: layers hard-switch
        // and the level stays constant inside each zone.
        for velocity in (1..=127).step_by(16) {
            assert!((peak_at(velocity) - peak_at(127)).abs() < 1e-4);
        }
    }

    #[test]
    fn sfz_parser_reports_unsupported_opcodes_and_parses_zones() {
        let dir = TempDir::new("sfz");
        let path = dir.join("sample.wav");
        write_tone(&path, 220.0, 1_000, 0.5);
        let sfz = format!(
            "<group> hivel=63 amp_veltrack=50 loop_mode=one_shot cutoff=1000\n\
             <region> lokey=0 hikey=59 pitch_keycenter=48 sample={}\n\
             <region> key=72 sample={} seq_position=2\n",
            path.display(),
            path.display()
        );
        let patch = patch_from_sfz_text(&sfz, &[]);
        assert_eq!(patch.regions.len(), 2);
        assert_eq!(patch.regions[0].pitch_keycenter, 48.0);
        assert_eq!(patch.regions[1].hikey, 72);
        assert_eq!(patch.regions[1].end, None);
        // The unsupported group opcode is reported, not silently dropped.
        assert!(patch.diagnostics.iter().any(|line| line.contains("cutoff")));
    }

    #[test]
    fn sample_rate_mismatch_resamples_without_allocating_in_next_stereo() {
        let dir = TempDir::new("rate");
        let path = dir.join("rate.wav");
        write_tone(&path, 441.0, 44_100, 0.8);
        let mut sampler =
            Sampler::from_patch(&patch_with_regions(vec![region(path, 0, 127)])).unwrap();
        sampler.note_on(0, 60, 100);
        // A 44.1 kHz asset played at 48 kHz would be 480 Hz at unity.
        let mut output = Vec::new();
        for _ in 0..24_000 {
            output.push(sampler.next_stereo(48_000)[0]);
        }
        let frequency = zero_crossing_hz(&output, 48_000);
        assert!((frequency - 441.0).abs() < 5.0, "frequency was {frequency}");
    }

    #[test]
    fn params_build_a_single_sample_region() {
        let dir = TempDir::new("params");
        let path = dir.join("single.wav");
        write_tone(&path, 330.0, 2_000, 0.5);
        let params = vec![
            (
                "sampler.sample_file".to_string(),
                ParamValue::String("single.wav".into()),
            ),
            ("sampler.root_note".to_string(), ParamValue::Number(60.0)),
        ];
        let mut sampler = Sampler::from_params(&params, Some(dir.0.as_path())).unwrap();
        let output = render_note(&mut sampler, 60, 100, 4_000);
        assert!(output.iter().any(|sample| sample.abs() > 0.05));
    }

    #[test]
    fn off_by_chokes_prior_receivers_of_a_group_and_keeps_onset_layers() {
        let dir = TempDir::new("choke");
        write_loop_fixture(&dir.join("choke.wav"), &[0.125]);
        let sfz = "<global> loop_mode=loop_continuous amp_veltrack=0\n\
            <region> key=60 off_by=7 sample=choke.wav\n\
            <region> key=62 off_by=7 sample=choke.wav\n\
            <region> key=62 group=7 lovel=96 sample=choke.wav";
        let patch = patch_from_sfz_text(sfz, std::slice::from_ref(&dir.0));
        let mut native: SamplerPatch =
            serde_json::from_slice(&serde_json::to_vec(&patch).unwrap()).unwrap();
        native.sfz = None;
        for patch in [&patch, &native] {
            let mut sampler = Sampler::from_patch(patch).unwrap();
            let operations = crate::test_alloc::operations(|| {
                // The sequence comparison also holds when the voice-age counter wraps.
                sampler.age = u64::MAX - 1;
                sampler.note_on(1, 60, 100);
                assert_eq!(sampler.next_stereo(8000), [0.125; 2]);
                sampler.note_on(0, 62, 80);
                assert_eq!(sampler.next_stereo(8000), [0.25; 2]);
                sampler.note_on(0, 62, 100);
                assert_eq!(sampler.next_stereo(8000), [0.25; 2]);
                assert!(sampler.voices.iter().all(|voice| voice.note == 62));

                // A receiver is never itself a choke trigger.
                sampler.reset();
                sampler.note_on(0, 62, 100);
                sampler.note_on(1, 60, 100);
                assert_eq!(sampler.next_stereo(8000), [0.375; 2]);
            });
            assert_eq!(operations, 0);
        }
    }

    fn write_loop_fixture(path: &Path, values: &[f32]) {
        let spec = hound::WavSpec {
            channels: 1,
            sample_rate: 8000,
            bits_per_sample: 32,
            sample_format: hound::SampleFormat::Float,
        };
        let mut writer = hound::WavWriter::create(path, spec).unwrap();
        for &value in values {
            writer.write_sample(value).unwrap();
        }
        writer.finalize().unwrap();
    }

    #[test]
    fn sfz_sustain_percent_is_converted_once_and_preserves_native_fractions() {
        let dir = TempDir::new("sfz-sustain-percent");
        write_loop_fixture(&dir.join("hold.wav"), &[0.5]);
        let path = dir.join("hold.sfz");
        for (percent, expected) in [(0.0, 0.0), (0.5, 0.005), (50.0, 0.5), (100.0, 1.0)] {
            std::fs::write(&path, format!("<region> key=60 sample=hold.wav loop_mode=loop_continuous ampeg_sustain={percent}")).unwrap();
            let sfz = patch_from_sfz_file(&path, &[]).unwrap();
            assert_eq!(sfz.regions[0].ampeg.sustain, expected);
            let native: SamplerPatch =
                serde_json::from_slice(&serde_json::to_vec(&sfz).unwrap()).unwrap();
            let mut explicit = region(dir.join("hold.wav"), 60, 60);
            explicit.loop_mode = LoopMode::LoopContinuous;
            explicit.ampeg.sustain = expected;
            for patch in [sfz, native, patch_with_regions(vec![explicit])] {
                let mut sampler = Sampler::from_patch(&patch).unwrap();
                sampler.note_on(0, 60, 127);
                assert_eq!(sampler.next_stereo(8000), [0.5; 2]);
                assert_eq!(sampler.next_stereo(8000), [expected as f32 * 0.5; 2]);
            }
        }
    }

    #[test]
    fn fractional_loop_seams_stay_inside_sfz_and_native_loop_ranges() {
        let dir = TempDir::new("loop-fraction");
        let source = dir.join("loop.wav");
        write_loop_fixture(&source, &[0.75, 0.75, 0.125, 0.375, 0.625, 0.875]);
        let patch = patch_from_sfz_text(
            "<region> key=60 sample=loop.wav loop_mode=loop_continuous offset=2 loop_start=2 loop_end=4 end=4",
            std::slice::from_ref(&dir.0),
        );
        assert_eq!(patch.regions[0].loop_end, Some(5));
        assert_eq!(patch.regions[0].end, Some(5));
        let native: SamplerPatch =
            serde_json::from_slice(&serde_json::to_vec(&patch).unwrap()).unwrap();
        for patch in [patch, native] {
            for (rate, expected) in [
                (8000, [0.125, 0.375, 0.625, 0.125, 0.375, 0.625, 0.125]),
                (16000, [0.125, 0.25, 0.375, 0.5, 0.625, 0.375, 0.125]),
            ] {
                let mut scalar = Sampler::from_patch(&patch).unwrap();
                scalar.note_on(0, 60, 127);
                assert_eq!(expected.map(|_| scalar.next_stereo(rate)[0]), expected);
                let mut split = Sampler::from_patch(&patch).unwrap();
                split.note_on(0, 60, 127);
                let mut output = [0.0; 14];
                split.render_event_window(&[], 0, &mut output[..10], rate);
                split.render_event_window(&[], 5, &mut output[10..], rate);
                for (actual, expected) in output.chunks_exact(2).zip(expected) {
                    assert_eq!(actual, [expected; 2]);
                }
            }
        }
        let mut explicit = region(source, 60, 60);
        explicit.offset = Some(2);
        explicit.loop_start = Some(2);
        explicit.loop_end = Some(4);
        explicit.loop_mode = LoopMode::LoopContinuous;
        let mut sampler = Sampler::from_patch(&patch_with_regions(vec![explicit])).unwrap();
        sampler.note_on(0, 60, 127);
        assert_eq!(
            [(); 4].map(|_| sampler.next_stereo(8000)[0]),
            [0.125, 0.375, 0.125, 0.375]
        );
    }

    #[test]
    fn sfz_end_includes_the_final_frame_and_native_end_stays_exclusive() {
        let dir = TempDir::new("sfz-end");
        let source = dir.join("slice.wav");
        write_loop_fixture(&source, &[0.125, 0.375, 0.625, 0.875]);
        for (end, expected) in [(0, [0.125, 0.0, 0.0, 0.0]), (2, [0.125, 0.375, 0.625, 0.0])] {
            let patch = patch_from_sfz_text(
                &format!("<region> key=60 sample=slice.wav end={end}"),
                std::slice::from_ref(&dir.0),
            );
            assert_eq!(patch.regions[0].end, Some(end + 1));
            let mut sampler = Sampler::from_patch(&patch).unwrap();
            sampler.note_on(0, 60, 127);
            assert_eq!(expected.map(|_| sampler.next_stereo(8000)[0]), expected);
        }

        let mut native = region(source, 60, 60);
        native.end = Some(2);
        let mut sampler = Sampler::from_patch(&patch_with_regions(vec![native])).unwrap();
        sampler.note_on(0, 60, 127);
        assert_eq!(
            [(); 4].map(|_| sampler.next_stereo(8000)[0]),
            [0.125, 0.375, 0.0, 0.0]
        );
    }

    #[test]
    fn large_ping_pong_steps_fold_each_turn_and_keep_single_frame_loops() {
        let dir = TempDir::new("large-ping-pong");
        write_loop_fixture(
            &dir.join("loop.wav"),
            &[0.75, 0.75, 0.125, 0.375, 0.625, 0.875],
        );
        for (end, expected) in [(4, [0.125, 0.375, 0.625, 0.375]), (2, [0.125; 4])] {
            let patch = patch_from_sfz_text(
                &format!(
                    "<region> key=60 sample=loop.wav loop_mode=loop_pingpong offset=2 loop_start=2 loop_end={end}"
                ),
                std::slice::from_ref(&dir.0),
            );
            let mut sampler = Sampler::from_patch(&patch).unwrap();
            sampler.note_on(0, 60, 127);
            for value in expected.into_iter().cycle().take(200) {
                assert_eq!(sampler.next_stereo(1600), [value; 2]);
                let voice = &sampler.voices[0];
                assert!((2.0..=f64::from(end)).contains(&voice.position));
            }
        }
    }

    #[test]
    fn pedal_holds_sustain_loops_until_release_or_reset_controllers() {
        use crate::MidiMessage::{ControlChange, NoteOff, NoteOn};

        let dir = TempDir::new("pedal-loop");
        write_loop_fixture(&dir.join("hold.wav"), &[0.5; 4]);
        write_loop_fixture(&dir.join("other.wav"), &[0.125; 4]);
        let patch = patch_from_sfz_text(
            "<global> loop_mode=loop_sustain\n<region> key=60 sample=hold.wav\n<region> key=61 sample=other.wav",
            std::slice::from_ref(&dir.0),
        );
        let cc = |channel, controller, value| ControlChange {
            channel,
            controller,
            value,
        };
        for (key_release, pedal_release) in [
            (
                NoteOff {
                    channel: 0,
                    note: 60,
                },
                cc(0, 64, 0),
            ),
            (cc(0, 123, 0), cc(0, 121, 0)),
        ] {
            let mut sampler = Sampler::from_patch(&patch).unwrap();
            let operations = crate::test_alloc::operations(|| {
                sampler.send_midi(&cc(0, 64, 127));
                sampler.send_midi(&cc(1, 64, 127));
                sampler.send_midi(&NoteOn {
                    channel: 0,
                    note: 60,
                    velocity: 127,
                });
                sampler.send_midi(&NoteOn {
                    channel: 1,
                    note: 61,
                    velocity: 127,
                });
                for _ in 0..5 {
                    assert_eq!(sampler.next_stereo(8000), [0.625; 2]);
                }
                sampler.send_midi(&key_release);
                sampler.send_midi(&NoteOff {
                    channel: 1,
                    note: 61,
                });
                for _ in 0..100 {
                    assert_eq!(sampler.next_stereo(8000), [0.625; 2]);
                }
                sampler.send_midi(&pedal_release);
                for _ in 0..8 {
                    sampler.next_stereo(8000);
                }
                assert_eq!(sampler.next_stereo(8000), [0.125; 2]);
                sampler.send_midi(&cc(1, 120, 0));
                assert_eq!(sampler.next_stereo(8000), [0.0; 2]);
            });
            assert_eq!(operations, 0);
        }
    }

    #[test]
    fn sfz_rejects_invalid_audio_controls_with_an_opcode_and_line() {
        let dir = TempDir::new("sfz-validation");
        write_loop_fixture(&dir.join("good.wav"), &[0.25]);
        let file = dir.join("invalid.sfz");
        for (opcode, value) in [
            ("volume", "NaN"),
            ("volume", "inf"),
            ("volume", "60"),
            ("pan", "-inf"),
            ("pitch_keycenter", "NaN"),
            ("tune", "1e300"),
            ("ampeg_sustain", "NaN"),
            ("ampeg_decay", "inf"),
            ("ampeg_release", "1e20"),
            ("loop_end", "18446744073709551615"),
            ("end", "18446744073709551615"),
            ("end", "-1"),
        ] {
            let text = format!(
                "<region> key=60 sample=good.wav\n<region> key=61 sample=good.wav\n{opcode}={value}\n"
            );
            std::fs::write(&file, &text).unwrap();
            let sidecar = patch_from_sfz_file(&file, &[]).unwrap_err();
            assert!(sidecar.contains(&format!("line 3: {opcode}")), "{sidecar}");
            let params = [("sampler.sfz_text".into(), ParamValue::String(text.clone()))];
            let inline = patch_from_params(&params, Some(&dir.0)).unwrap_err();
            assert!(inline.starts_with(&format!("line 3: {opcode}")), "{inline}");
            let embedded = patch_from_sfz_text(&text, std::slice::from_ref(&dir.0));
            assert!(embedded.regions.is_empty());
            assert_eq!(embedded.diagnostics, [inline]);
        }

        let playable = "<region> key=60 sample=good.wav volume=6";
        let good = patch_from_sfz_text(playable, std::slice::from_ref(&dir.0));
        let mut sampler = Sampler::from_patch(&good).unwrap();
        sampler.note_on(0, 60, 127);
        assert_eq!(
            sampler.next_stereo(8000),
            [(10f64.powf(0.3) * 0.25) as f32; 2]
        );

        let mut native = good;
        native.regions.push(native.regions[0].clone());
        native.regions[1].gain = MAX_SAMPLE_GAIN * 2.0;
        let mut pool = SamplePool::default();
        assert!(
            Sampler::from_patch_in(&native, &mut pool)
                .err()
                .unwrap()
                .contains("region gain")
        );
        assert_eq!(pool.resident_bytes(), 0);
    }

    /// Step WAV: 0.2 for the first half, 0.8 for the second.
    fn write_step(path: &Path, frames: usize) {
        let spec = hound::WavSpec {
            channels: 1,
            sample_rate: 44_100,
            bits_per_sample: 16,
            sample_format: hound::SampleFormat::Int,
        };
        let mut writer = hound::WavWriter::create(path, spec).unwrap();
        for frame in 0..frames {
            let value = if frame < frames / 2 { 0.2 } else { 0.8 };
            writer
                .write_sample((value * f64::from(i16::MAX)) as i16)
                .unwrap();
        }
        writer.finalize().unwrap();
    }

    #[test]
    fn offset_starts_playback_at_the_declared_frame() {
        let dir = TempDir::new("offset");
        let path = dir.join("step.wav");
        write_step(&path, 2_000);
        let text = format!(
            "<region> sample={} pitch_keycenter=60 offset=1500 end=2000\n",
            path.display()
        );
        let patch = patch_from_sfz_text(&text, std::slice::from_ref(&dir.0));
        assert_eq!(patch.regions[0].offset, Some(1_500));
        let mut sampler = Sampler::from_patch(&patch).unwrap();
        sampler.note_on(0, 60, 127);
        let [left, _] = sampler.next_stereo(44_100);
        // Frame 1500 is in the loud half, so the first output is ~0.8.
        assert!((left - 0.8).abs() < 0.05, "first sample {left}");
    }

    #[test]
    fn seq_length_extends_the_round_robin_cycle() {
        let dir = TempDir::new("seq-length");
        let low = dir.join("low.wav");
        let high = dir.join("high.wav");
        write_tone(&low, 220.0, 4_410, 0.5);
        write_tone(&high, 880.0, 4_410, 0.5);
        let text = format!(
            "<region> sample={} key=60 seq_position=1 seq_length=2\n\
             <region> sample={} key=60 seq_position=2\n",
            low.display(),
            high.display()
        );
        let patch = patch_from_sfz_text(&text, std::slice::from_ref(&dir.0));
        assert_eq!(patch.regions[0].seq_length, Some(2));
        let mut sampler = Sampler::from_patch(&patch).unwrap();
        let mut notes = Vec::new();
        for _ in 0..3 {
            notes.push(zero_crossing_hz(
                &render_note(&mut sampler, 60, 100, 4_410),
                44_100,
            ));
        }
        // Three notes must alternate through a two-note cycle, so note 1 and 3
        // share a pitch and note 2 differs.
        assert!((notes[0] - notes[2]).abs() < 5.0, "{notes:?}");
        assert!((notes[0] - notes[1]).abs() > 200.0, "{notes:?}");
    }

    #[test]
    fn inherited_sfz_paths_follow_scope_and_keep_explicit_partial_round_robin_phase() {
        let directory = TempDir::new("inherited-sfz");
        write_loop_fixture(&directory.join("global.wav"), &[0.125]);
        write_loop_fixture(&directory.join("group.wav"), &[0.25]);
        write_loop_fixture(&directory.join("local.wav"), &[0.5]);
        let source = "<global> sample=global.wav amp_veltrack=0
            <region> key=60 seq_position=1
            <region> key=60 seq_position=2 sample=absent.wav
            <group> sample=group.wav
            <region> key=61
            <region> key=62 sample=local.wav
            <global> sample=global.wav amp_veltrack=0
            <region> key=63
";
        let patch = patch_from_sfz_text(source, std::slice::from_ref(&directory.0));
        assert_eq!(patch.missing_samples.len(), 1);
        assert_eq!(patch.regions.len(), 4);
        assert!(Sampler::from_patch(&patch).is_err());
        let mut pool = SamplePool::default();
        pool.allow_missing_sfz_samples();
        let mut sampler = Sampler::from_patch_in(&patch, &mut pool).unwrap();
        let output = |sampler: &mut Sampler, key| {
            sampler.note_on(0, key, 127);
            sampler.next_stereo(8_000)
        };
        assert_eq!(output(&mut sampler, 60), [0.0; 2]);
        assert_eq!(output(&mut sampler, 60), [0.125; 2]);
        assert_eq!(output(&mut sampler, 61), [0.25; 2]);
        assert_eq!(output(&mut sampler, 62), [0.5; 2]);
        assert_eq!(output(&mut sampler, 63), [0.125; 2]);

        let mut visits = Vec::new();
        let rewritten = rewrite_sfz_sample_paths(source, |sample, _| {
            visits.push(sample.to_owned());
            Some(format!("media/{sample}"))
        })
        .unwrap();
        assert!(visits.contains(&"global.wav".into()));
        assert!(rewritten.contains(r#"<group> sample="media/group.wav""#));
    }

    #[test]
    fn sampler_coverage_preserves_counter_phase_and_allocation_free_note_dispatch() {
        let directory = TempDir::new("seq-phase");
        write_loop_fixture(&directory.join("impulse.wav"), &[0.125]);
        let patch = patch_from_sfz_text(
            "<global> amp_veltrack=0 seq_length=2 seq_position=1\n\
             <region> key=60 sample=impulse.wav\n\
             <region> key=61 sample=impulse.wav\n",
            std::slice::from_ref(&directory.0),
        );
        let mut sampler = Sampler::from_patch(&patch).unwrap();
        let coverage = SamplerCoverage::from_patch(&patch);
        assert_eq!(
            coverage.note(60, 96),
            Some(TriggerCoverage::PartialSequence {
                cycle_length: 2,
                covered_positions: 1,
            })
        );

        let operations = crate::test_alloc::operations(|| {
            sampler.note_on(0, 60, 0);
            sampler.note_on(0, 60, 96);
            assert_eq!(sampler.next_stereo(8000), [0.0; 2]);
            sampler.note_on(1, 61, 96);
            assert_eq!(sampler.next_stereo(8000), [0.125; 2]);

            sampler.note_on(0, 127, 96);
            sampler.note_on(0, 60, 96);
            assert_eq!(sampler.next_stereo(8000), [0.125; 2]);

            sampler.reset();
            sampler.note_on(0, 60, 96);
            assert_eq!(sampler.next_stereo(8000), [0.0; 2]);
            sampler.round_robin = u64::MAX;
            sampler.note_on(0, 60, 96);
            assert_eq!(sampler.next_stereo(8000), [0.125; 2]);
        });
        assert_eq!(operations, 0);
    }

    #[test]
    fn round_robin_layers_past_voice_cap_play_in_every_declaration_order() {
        let dir = TempDir::new("rr-past-64");
        let low = dir.join("low.wav");
        let high = dir.join("high.wav");
        let pad = dir.join("pad.wav");
        write_tone(&low, 440.0, 11_025, 0.25);
        write_tone(&high, 1_300.0, 11_025, 0.25);
        write_tone(&pad, 660.0, 11_025, 0.15);

        let build_sfz = |low_count: usize, high_first: bool, trailing_unconditional: bool| {
            let mut text = String::new();
            let high_line = format!(
                "<region> sample={} key=60 lovel=1 hivel=127 seq_length=3 seq_position=3\n",
                high.display()
            );
            if high_first {
                text.push_str(&high_line);
            }
            for index in 0..low_count {
                let seq_position = (index % 2) + 1;
                text.push_str(&format!(
                    "<region> sample={} key=60 lovel=1 hivel=127 seq_length=3 seq_position={seq_position}\n",
                    low.display()
                ));
            }
            if !high_first {
                text.push_str(&high_line);
            }
            if trailing_unconditional {
                text.push_str(&format!(
                    "<region> sample={} key=60 lovel=1 hivel=127\n",
                    pad.display()
                ));
            }
            text
        };

        let measure_six_notes = |sfz: &str| {
            let patch = patch_from_sfz_text(sfz, std::slice::from_ref(&dir.0));
            let mut sampler = Sampler::from_patch(&patch).unwrap();
            let mut stats = Vec::with_capacity(6);
            for _ in 0..6 {
                let rendered = render_note(&mut sampler, 60, 110, 11_025);
                // Drain release so each note is isolated like the offline fixture.
                sampler.note_off(0, 60);
                for _ in 0..4_410 {
                    let _ = sampler.next_stereo(44_100);
                }
                let window = &rendered[1_675..8_160];
                let rms = (window
                    .iter()
                    .map(|&s| {
                        let v = f64::from(s);
                        v * v
                    })
                    .sum::<f64>()
                    / window.len() as f64)
                    .sqrt();
                let hz = zero_crossing_hz(window, 44_100);
                stats.push((rms, hz));
            }
            stats
        };

        let limit64 = measure_six_notes(&build_sfz(63, false, false));
        let tail65 = measure_six_notes(&build_sfz(64, false, false));
        let front65 = measure_six_notes(&build_sfz(64, true, false));

        for (index, ((r_tail, hz_tail), (r_front, hz_front))) in
            tail65.iter().zip(front65.iter()).enumerate()
        {
            assert!(
                *r_tail > 0.01 && *r_front > 0.01,
                "note {} should be audible: tail={r_tail}, front={r_front}",
                index + 1
            );
            let db_diff = 20.0 * (r_tail / r_front).abs().log10();
            assert!(
                db_diff.abs() < 0.1,
                "note {} level mismatch ({db_diff:.4} dB): tail={r_tail}, front={r_front}",
                index + 1
            );
            assert!(
                (hz_tail - hz_front).abs() < 10.0,
                "note {} pitch mismatch: tail={hz_tail}, front={hz_front}",
                index + 1
            );
        }
        // Notes 2 and 5 hit seq_position=3 (1,300 Hz) in limit64, tail65, and front65.
        for idx in [1usize, 4] {
            assert!(
                (limit64[idx].1 - 1_300.0).abs() < 30.0
                    && (tail65[idx].1 - 1_300.0).abs() < 30.0
                    && (front65[idx].1 - 1_300.0).abs() < 30.0,
                "note {} must play the 1,300 Hz position-3 layer: limit64={:?}, tail65={:?}, front65={:?}",
                idx + 1,
                limit64[idx],
                tail65[idx],
                front65[idx]
            );
            let db_vs_control = 20.0 * (tail65[idx].0 / limit64[idx].0).abs().log10();
            assert!(
                db_vs_control.abs() < 0.1,
                "note {} tail65 vs limit64 level delta {db_vs_control:.4} dB",
                idx + 1
            );
        }

        // An unconditional (non-sequenced) layer declared after region 64 must
        // also fire on every round-robin step alongside the selected sequence.
        let with_unconditional = build_sfz(64, false, true);
        let patch = patch_from_sfz_text(&with_unconditional, std::slice::from_ref(&dir.0));
        let mut sampler = Sampler::from_patch(&patch).unwrap();
        let unconditional_region = patch.regions.len() - 1;
        for step in 0..3 {
            sampler.note_on(0, 60, 110);
            assert!(
                sampler
                    .voices
                    .iter()
                    .any(|voice| voice.region == unconditional_region && !voice.finished),
                "unconditional layer past index 64 must start on step {step}"
            );
            sampler.note_off(0, 60);
            for _ in 0..4_410 {
                let _ = sampler.next_stereo(44_100);
            }
        }
    }

    #[test]
    fn dense_bank_preserves_zones_and_voice_stealing_past_voice_cap() {
        let dir = TempDir::new("dense-zones");
        let a = dir.join("a.wav");
        let b = dir.join("b.wav");
        write_tone(&a, 330.0, 4_410, 0.3);
        write_tone(&b, 990.0, 4_410, 0.3);

        // 1. Disjoint velocity ranges and overlapping key zones in interleaved
        //    order: >64 regions total, but only 1 voice matches high velocity.
        let mut interleaved = String::new();
        for idx in 0..70 {
            let seq = (idx % 2) + 1;
            interleaved.push_str(&format!(
                "<region> sample={} lokey=48 hikey=72 lovel=1 hivel=60 seq_length=2 seq_position={seq}\n",
                a.display()
            ));
        }
        interleaved.push_str(&format!(
            "<region> sample={} lokey=58 hikey=64 lovel=61 hivel=127\n",
            b.display()
        ));
        let patch = patch_from_sfz_text(&interleaved, std::slice::from_ref(&dir.0));
        let mut sampler = Sampler::from_patch(&patch).unwrap();
        let high_vel = render_note(&mut sampler, 60, 100, 4_410);
        assert_eq!(sampler.voices.len(), 1);
        assert!(
            (zero_crossing_hz(&high_vel, 44_100) - 990.0).abs() < 30.0,
            "high-velocity region past index 64 must match cleanly"
        );

        // 2. Deliberate voice stealing above MAX_VOICES keeps the pool capped
        //    at MAX_VOICES without growing past its preallocated capacity.
        let mut steal_sfz = String::new();
        for _ in 0..(MAX_VOICES + 8) {
            steal_sfz.push_str(&format!(
                "<region> sample={} key=60 lovel=1 hivel=127\n",
                a.display()
            ));
        }
        let steal_patch = patch_from_sfz_text(&steal_sfz, std::slice::from_ref(&dir.0));
        let mut steal_sampler = Sampler::from_patch(&steal_patch).unwrap();
        let initial_cap = steal_sampler.voices.capacity();
        steal_sampler.note_on(0, 60, 100);
        assert_eq!(steal_sampler.voices.len(), MAX_VOICES);
        assert_eq!(
            steal_sampler.voices.capacity(),
            initial_cap,
            "trigger path must never reallocate the voice pool"
        );
        // Repeated note-on/note-off stays bounded with zero reallocation.
        steal_sampler.note_off(0, 60);
        steal_sampler.note_on(0, 60, 100);
        assert_eq!(steal_sampler.voices.len(), MAX_VOICES);
        assert_eq!(steal_sampler.voices.capacity(), initial_cap);
    }

    #[test]
    fn coherent_unison_preserves_both_channels_sample_for_sample() {
        let dir = TempDir::new("coherent-unison");
        let path = dir.join("tone.wav");
        write_tone(&path, 330.0, 2048, 0.1);
        let render = |count, width| {
            let mut layer = region(path.clone(), 60, 60);
            layer.unison = count;
            layer.unison_width = width;
            layer.unison_detune_cents = 0.0;
            let mut sampler = Sampler::from_patch(&patch_with_regions(vec![layer])).unwrap();
            sampler.note_on(0, 60, 100);
            (0..2048)
                .map(|_| sampler.next_stereo(44_100))
                .collect::<Vec<_>>()
        };
        let reference = render(1, 0.);
        assert!(reference.iter().any(|pair| pair[0].abs() > 0.01));
        for count in [2, 3, 8, 16] {
            for width in [0., 0.5, 1.] {
                let actual = render(count, width);
                for (one, stack) in reference.iter().flatten().zip(actual.iter().flatten()) {
                    assert!(
                        (one - stack).abs() < 1e-7,
                        "{count} voices at {width}: {stack} vs {one}"
                    );
                }
            }
        }
    }

    /// A wide detune separates voices over a four-second window. The pan law
    /// changes the power of the side voices but leaves the centre voice alone.
    #[test]
    fn unison_law_keeps_detuned_stereo_power_flat() {
        let dir = TempDir::new("unison");
        let path = dir.join("tone.wav");
        write_tone(&path, 220.0, 176_400, 0.5);
        let rms = |unison: u32, width| {
            let mut region = region(path.clone(), 60, 60);
            region.unison = unison;
            region.unison_detune_cents = 100.0;
            region.unison_width = width;
            let mut sampler = Sampler::from_patch(&patch_with_regions(vec![region])).unwrap();
            sampler.note_on(0, 60, 100);
            assert_eq!(sampler.voices.len() as u32, unison);
            let mut sum = 0.0;
            for _ in 0..176_400 {
                let [left, right] = sampler.next_stereo(44_100);
                sum += left * left + right * right;
            }
            (sum / 352_800.).sqrt()
        };
        let single = rms(1, 0.);
        for (count, width) in [(2, 0.), (4, 0.), (8, 0.), (3, 0.5), (4, 1.), (8, 1.)] {
            let level = 20.0 * (rms(count, width) / single).log10();
            assert!(
                level.abs() <= 0.5,
                "{count} voices at {width}: {level:+.2} dB from one voice"
            );
        }
    }

    /// Rewrite the RIFF data chunk length so the header claims far more samples
    /// than the file holds. Only the four header bytes change; no large buffer
    /// is ever written.
    fn wav_with_lying_data_len(path: &Path, declared_bytes: u32) {
        write_stereo_dc(path, 8, 0.25);
        let mut bytes = std::fs::read(path).unwrap();
        let data = bytes
            .windows(4)
            .position(|window| window == b"data")
            .expect("WAV data chunk");
        bytes[data + 4..data + 8].copy_from_slice(&declared_bytes.to_le_bytes());
        std::fs::write(path, &bytes).unwrap();
    }

    /// Minimal FLAC: one STREAMINFO block that declares `samples` frames per
    /// channel, followed by a truncated frame so decoding must fail.
    fn flac_with_declared_samples(path: &Path, samples: u64) {
        let mut bytes = Vec::new();
        bytes.extend_from_slice(b"fLaC");
        bytes.push(0x80); // last metadata block, STREAMINFO
        bytes.extend_from_slice(&34u32.to_be_bytes()[1..]);
        bytes.extend_from_slice(&4_096u16.to_be_bytes()); // min block size
        bytes.extend_from_slice(&4_096u16.to_be_bytes()); // max block size
        bytes.extend_from_slice(&[0, 0, 0, 0, 0, 0]); // frame sizes unknown
        // 20-bit rate, 3-bit channels-1, 5-bit bit depth-1, 36-bit frames.
        let packed = (44_100u64 << 44) | (1u64 << 41) | (15u64 << 36) | samples;
        bytes.extend_from_slice(&packed.to_be_bytes());
        bytes.extend_from_slice(&[0u8; 16]); // MD5
        bytes.extend_from_slice(&[0xff, 0xf8]); // truncated frame header
        std::fs::write(path, &bytes).unwrap();
    }

    #[test]
    fn mono_stereo_policy_refuses_three_channel_headers_before_payload_decode() {
        let dir = TempDir::new("channel-policy");
        let wav = dir.join("three.wav");
        let mut writer = hound::WavWriter::create(
            &wav,
            hound::WavSpec {
                channels: 3,
                sample_rate: 44_100,
                bits_per_sample: 16,
                sample_format: hound::SampleFormat::Int,
            },
        )
        .unwrap();
        for value in [100_i16, 200, 300] {
            writer.write_sample(value).unwrap();
        }
        writer.finalize().unwrap();
        let error = decode_sample_with_policy(&wav, DecodeChannelPolicy::MonoOrStereo).unwrap_err();
        assert!(error.contains("mono or stereo"));
        let legacy = decode_sample(&wav).unwrap();
        assert_eq!(legacy.channels(), 2);
        assert_eq!(legacy.at(0, 0), 100.0 / 32768.0);
        assert_eq!(legacy.at(0, 1), 200.0 / 32768.0);
        // The huge frame count and truncated frame must never be decoded under
        // the mono/stereo policy: the channel header is already a refusal.
        let flac = dir.join("three.flac");
        flac_with_declared_samples(&flac, 0x0f_ffff_ffff);
        let mut bytes = std::fs::read(&flac).unwrap();
        let packed = (44_100_u64 << 44) | (2_u64 << 41) | (15_u64 << 36) | 0x0f_ffff_ffff;
        bytes[18..26].copy_from_slice(&packed.to_be_bytes());
        std::fs::write(&flac, bytes).unwrap();
        let error =
            decode_sample_with_policy(&flac, DecodeChannelPolicy::MonoOrStereo).unwrap_err();
        assert!(error.contains("mono or stereo"), "{error}");
        assert!(!decode_sample(&flac).unwrap_err().contains("mono or stereo"));
    }

    /// A header count is a hint, not a reservation. The file stays tiny, so a
    /// regression that trusts the header tries to reserve gigabytes.
    #[test]
    fn lying_wav_header_count_is_rejected() {
        let dir = TempDir::new("wav-lying-count");
        let path = dir.join("huge.wav");
        wav_with_lying_data_len(&path, 0xffff_fff0);
        assert!(std::fs::metadata(&path).unwrap().len() < 1_024);
        assert_eq!(sample_duration_seconds(&path), None);
        let error = decode_sample(&path).unwrap_err();
        // The header parses; the failure must come from decoding the data.
        assert!(!error.contains("could not open"), "{error}");
        // The reservation itself stays bounded even for a saturated count.
        let mut frames = Vec::new();
        reserve_decoded(&mut frames, usize::MAX, &path).unwrap();
        assert!(frames.capacity() <= MAX_DECODE_PREALLOC);
    }

    /// The FLAC streaminfo field is 36 bits wide, so a malformed file can claim
    /// hundreds of gigabytes of samples before the first frame.
    #[test]
    fn lying_flac_header_count_is_rejected() {
        let dir = TempDir::new("flac-lying-count");
        let path = dir.join("huge.flac");
        flac_with_declared_samples(&path, 0x0f_ffff_ffff);
        assert!(std::fs::metadata(&path).unwrap().len() < 1_024);
        let error = decode_sample(&path).unwrap_err();
        // The header parses; the failure must come from decoding the data.
        assert!(!error.contains("could not open"), "{error}");
    }

    fn write_ramp(path: &Path, frames: usize) {
        let spec = hound::WavSpec {
            channels: 1,
            sample_rate: 44_100,
            bits_per_sample: 16,
            sample_format: hound::SampleFormat::Int,
        };
        let mut writer = hound::WavWriter::create(path, spec).unwrap();
        for frame in 0..frames {
            let value = (frame as f32 / frames as f32 * 0.9 * 32_767.0) as i16;
            writer.write_sample(value).unwrap();
        }
        writer.finalize().unwrap();
    }

    #[test]
    fn ping_pong_reads_the_loop_forward_then_backward() {
        let dir = TempDir::new("pingpong");
        let path = dir.join("ramp.wav");
        write_ramp(&path, 200);
        let mut region = region(path, 0, 127);
        region.loop_start = Some(0);
        region.loop_end = Some(100);
        region.loop_mode = LoopMode::LoopPingPong;
        region.ampeg.attack = 0.0;
        region.ampeg.decay = 0.0;
        region.ampeg.sustain = 1.0;
        let mut sampler = Sampler::from_patch(&patch_with_regions(vec![region])).unwrap();
        let output = render_note(&mut sampler, 60, 127, 320);
        let peak = output.iter().take(120).cloned().fold(f32::MIN, f32::max);
        let peak_at = output
            .iter()
            .take(120)
            .position(|value| *value == peak)
            .expect("a peak");
        assert!(
            (95..=105).contains(&peak_at),
            "the scan peaked at frame {peak_at} instead of the loop end"
        );
        assert!(
            output[150] < output[100] * 0.95,
            "the scan did not reverse: {} then {}",
            output[100],
            output[150]
        );
        assert!(
            output[250] > output[200] + 0.1 * peak,
            "the scan did not turn forward again: {} then {}",
            output[200],
            output[250]
        );
    }

    #[test]
    fn the_project_parameter_accepts_the_ping_pong_spelling() {
        let dir = TempDir::new("pingpong-param");
        let path = dir.join("ramp.wav");
        write_ramp(&path, 200);
        let params: Vec<(String, ParamValue)> = vec![
            (
                "sampler.sample_file".to_string(),
                ParamValue::String(path.display().to_string()),
            ),
            ("sampler.root_note".to_string(), ParamValue::Number(60.0)),
            ("sampler.loop_start".to_string(), ParamValue::Number(0.0)),
            ("sampler.loop_end".to_string(), ParamValue::Number(100.0)),
            (
                "sampler.loop_mode".to_string(),
                ParamValue::String("pingpong".to_string()),
            ),
        ];
        let patch = patch_from_params(&params, Some(dir.0.as_path())).expect("the patch builds");
        assert_eq!(patch.regions[0].loop_mode, LoopMode::LoopPingPong);
    }

    #[test]
    fn sfz_amp_keytrack_and_loop_crossfade_shape_playback() {
        let dir = TempDir::new("sfz-keytrack-xfade");
        let path = dir.join("ramp.wav");
        write_ramp(&path, 512);
        let sfz = format!(
            "<region> sample={} pitch_keycenter=60 amp_keycenter=60 amp_keytrack=-0.5 loop_mode=loop_continuous loop_start=64 loop_end=256 loop_crossfade=0.001 ampeg_attack=0 ampeg_decay=0 ampeg_sustain=100",
            path.display()
        );
        let patch = patch_from_sfz_text(&sfz, std::slice::from_ref(&dir.0));
        assert!(patch.diagnostics.is_empty(), "{:?}", patch.diagnostics);
        assert!((patch.regions[0].amp_keytrack + 0.5).abs() < 1e-6);
        assert_eq!(patch.regions[0].amp_keycenter, 60.0);
        assert!((patch.regions[0].loop_crossfade - 0.001).abs() < 1e-6);

        let mut sampler = Sampler::from_patch(&patch).unwrap();
        let center_out = render_note(&mut sampler, 60, 127, 400);
        let mut sampler_hi = Sampler::from_patch(&patch).unwrap();
        let hi_out = render_note(&mut sampler_hi, 72, 127, 400);
        let rms = |buf: &[f32]| {
            (buf.iter()
                .map(|&s| f64::from(s) * f64::from(s))
                .sum::<f64>()
                / buf.len() as f64)
                .sqrt()
        };
        let ratio = rms(&hi_out) / rms(&center_out).max(1e-9);
        // -0.5 dB/st * 12 st = -6 dB (~0.501x linear gain).
        assert!(
            (ratio - 0.501).abs() < 0.08,
            "amp_keytrack=-0.5 dB/st over +12 st should attenuate ~6 dB, got ratio {ratio}"
        );
        // Equal-power crossfade smooths the loop wrap boundary compared to a hard discontinuity.
        let max_jump = center_out[100..350]
            .windows(2)
            .map(|w| (w[1] - w[0]).abs())
            .fold(0.0_f32, f32::max);
        assert!(
            max_jump < 0.15,
            "loop_crossfade should prevent a hard discontinuity at the wrap boundary, max_jump={max_jump}"
        );
    }
}
