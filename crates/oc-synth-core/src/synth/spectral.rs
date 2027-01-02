//! Spectral source oscillator: load-time STFT analysis with per-block overlap-add.
//!
//! Analysis runs once when the patch loads. The callback only performs one
//! inverse FFT per voice per `HOP` samples into preallocated buffers, so it
//! never allocates, locks or starts a thread.

use rustfft::num_complex::Complex;
use rustfft::{Fft, FftPlanner};
use serde::{Deserialize, Serialize};
use std::f64::consts::{PI, TAU};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use super::granular::Playhead;
use super::{SynthPatch, SynthSourceError, SynthSourcePreparationError, Waveform};
use crate::sampler::{FrameLimitedDecodeError, decode_sample_with_frame_limit};

/// Analysis and synthesis FFT size.
pub const FFT_SIZE: usize = 1024;
/// Analysis and synthesis hop; also the resynthesis block length.
pub const HOP: usize = 256;
/// Positive-frequency bins including DC and Nyquist.
pub const BINS: usize = FFT_SIZE / 2 + 1;
/// Window-centre latency in samples (about 10.7 ms at 48 kHz).
pub const LATENCY_SAMPLES: usize = FFT_SIZE / 2;
/// Maximum analysis hops retained for one source.
const MAX_SOURCE_FRAMES: usize = 4096;
/// Maximum analysis hops retained for one patch across its three slots.
const MAX_PATCH_FRAMES: usize = 8192;
/// Hard decoded PCM frame ceiling (60 s @ 48 kHz) so untrusted long files stay bounded.
const MAX_DECODED_PCM_FRAMES: usize = 60 * 48_000;
/// Bound the interleaved PCM allocation for multichannel inputs as well.
const MAX_DECODED_CHANNEL_EQUIVALENTS: usize = 8;

/// Spectral preparation failures, reported before the render path starts.
#[derive(Debug, PartialEq, Eq)]
pub enum SpectralSourceError {
    /// No source asset is assigned to the slot.
    MissingSource,
    /// The PCM or analysis would exceed the allotted budget.
    BudgetExceeded,
    /// The source file cannot be decoded.
    Decode(String),
    /// The source has a sample or magnitude outside the finite analysis range.
    InvalidPcm,
    /// A working buffer could not be reserved.
    Allocation,
    /// The inverse transform requires more scratch than a voice reserves.
    InverseScratch,
}

impl std::fmt::Display for SpectralSourceError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::MissingSource => f.write_str("spectral oscillator has no source asset"),
            Self::BudgetExceeded => f.write_str("spectral source exceeds its preparation budget"),
            Self::Decode(error) => f.write_str(error),
            Self::InvalidPcm => f.write_str("spectral source contains out-of-range PCM"),
            Self::Allocation => f.write_str("could not allocate spectral analysis"),
            Self::InverseScratch => {
                f.write_str("spectral inverse FFT exceeds voice scratch capacity")
            }
        }
    }
}

impl std::error::Error for SpectralSourceError {}

#[derive(Clone, Default)]
pub(super) struct PreparedSpectral {
    pub(super) sources: [Option<Arc<SpectralSource>>; 3],
    pub(super) inverse: Option<Arc<dyn Fft<f64>>>,
}

impl PreparedSpectral {
    pub(super) fn prepare(
        patch: &SynthPatch,
        on_error: impl Fn(SynthSourcePreparationError) -> Result<(), SynthSourcePreparationError>,
    ) -> Result<Self, SynthSourcePreparationError> {
        Self::prepare_with_budget(patch, MAX_PATCH_FRAMES, on_error)
    }

    fn prepare_with_budget(
        patch: &SynthPatch,
        mut remaining: usize,
        on_error: impl Fn(SynthSourcePreparationError) -> Result<(), SynthSourcePreparationError>,
    ) -> Result<Self, SynthSourcePreparationError> {
        let mut prepared = Self::default();
        let report = |slot, cause| {
            on_error(SynthSourcePreparationError::Oscillator {
                slot,
                cause: SynthSourceError::Spectral(cause),
            })
        };
        let waveforms = patch.waveforms();
        for (slot, waveform) in waveforms.into_iter().enumerate() {
            if waveform != Waveform::Spectral {
                continue;
            }
            let asset = patch.spectral[slot]
                .as_ref()
                .map(|settings| &settings.sample);
            let Some(asset) = asset.filter(|path| !path.as_os_str().is_empty()) else {
                report(slot, SpectralSourceError::MissingSource)?;
                continue;
            };
            let matching = (0..slot).find_map(|earlier| {
                let source = prepared.sources[earlier].as_ref()?;
                let settings = patch.spectral[earlier].as_ref()?;
                (settings.sample == *asset).then(|| Arc::clone(source))
            });
            if let Some(source) = matching {
                prepared.sources[slot] = Some(source);
                continue;
            }
            // Count remaining distinct uncached spectral assets so multi-slot long
            // patches share the patch frame budget fairly instead of letting slot 0
            // exhaust all frames.
            let mut distinct_remaining = 1usize;
            for later in (slot + 1)..3 {
                if waveforms[later] != Waveform::Spectral {
                    continue;
                }
                let Some(later_path) = patch.spectral[later]
                    .as_ref()
                    .map(|s| &s.sample)
                    .filter(|p| !p.as_os_str().is_empty())
                else {
                    continue;
                };
                let already_seen = (0..later).any(|prev| {
                    waveforms[prev] == Waveform::Spectral
                        && patch.spectral[prev]
                            .as_ref()
                            .is_some_and(|s| s.sample == *later_path)
                });
                if !already_seen {
                    distinct_remaining += 1;
                }
            }
            let max_for_slot = remaining
                .saturating_sub(distinct_remaining - 1)
                .min(MAX_SOURCE_FRAMES);
            let slot_cap = (remaining / distinct_remaining).max(2).min(max_for_slot);
            match SpectralSource::load_with_slot_cap(asset, &mut remaining, slot_cap) {
                Ok(source) => prepared.sources[slot] = Some(Arc::new(source)),
                Err(cause) => report(slot, cause)?,
            }
        }
        if let Some(slot) = prepared.sources.iter().position(Option::is_some) {
            let inverse = FftPlanner::<f64>::new().plan_fft_inverse(FFT_SIZE);
            if inverse.get_inplace_scratch_len() > SpectralVoice::scratch_capacity() {
                report(slot, SpectralSourceError::InverseScratch)?;
            } else {
                prepared.inverse = Some(inverse);
            }
        }
        Ok(prepared)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
/// Warp applied to the spectral source.
pub enum SpectralWarp {
    Off,
    /// Periodic comb over the magnitude axis.
    Comb,
    /// Alternating pass/stop bands.
    Gate,
    /// Magnitude blur.
    Smear,
    /// Stretch partials away from the spectrum centre.
    Spread,
    /// Sum two copies shifted in opposite directions.
    Detune,
    /// Scale the frequency axis by `2^morph`.
    PitchShift,
    /// Add an octave above every partial.
    AddHarmonics,
    /// Add an octave below every partial.
    AddSubharmonics,
    /// Log-frequency comb.
    Shepard,
    /// Move spectral peaks up by up to two octaves.
    PeakShift,
    /// Blend towards the mirrored spectrum.
    Mirror,
    /// Quadratic phase offset; magnitudes unchanged.
    PhaseTwist,
    /// Two-pole resonant low-pass magnitude mask over FFT bins.
    FilterLpf,
    /// Two-pole resonant high-pass magnitude mask over FFT bins.
    FilterHpf,
    /// Magnitude-proportional self-phase-distortion per bin.
    SelfPd,
}

impl SpectralWarp {
    /// Convert a catalog selector index into a spectral warp mode.
    pub fn from_value(value: f64) -> Self {
        match value.round() as i32 {
            1 => Self::Comb,
            2 => Self::Gate,
            3 => Self::Smear,
            4 => Self::Spread,
            5 => Self::Detune,
            6 => Self::PitchShift,
            7 => Self::AddHarmonics,
            8 => Self::AddSubharmonics,
            9 => Self::Shepard,
            10 => Self::PeakShift,
            11 => Self::Mirror,
            12 => Self::PhaseTwist,
            13 => Self::FilterLpf,
            14 => Self::FilterHpf,
            15 => Self::SelfPd,
            _ => Self::Off,
        }
    }
}

fn default_filter_mix() -> f64 {
    1.0
}

fn is_default_filter_mix(value: &f64) -> bool {
    *value == 1.0
}

fn is_zero_f64(value: &f64) -> bool {
    *value == 0.0
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
/// Analysis and playback settings for the spectral source.
pub struct SpectralPatch {
    /// Absolute path to the decoded source sample.
    pub sample: PathBuf,
    pub root_note: f64,
    /// Start position in seconds.
    pub position: f64,
    pub loop_start: f64,
    pub loop_end: f64,
    pub ping_pong: bool,
    /// Scan speed in source durations per second.
    pub scan_rate: f64,
    pub pitch_track: bool,
    /// First spectral warp and its 0..=1 amount.
    pub warp: SpectralWarp,
    pub morph: f64,
    /// Optional variation parameter for the first warp (e.g., filter resonance Q).
    #[serde(default, skip_serializing_if = "is_zero_f64")]
    pub warp_var: f64,
    /// Second spectral warp and its 0..=1 amount.
    pub warp2: SpectralWarp,
    pub morph2: f64,
    /// Optional variation parameter for the second warp.
    #[serde(default, skip_serializing_if = "is_zero_f64")]
    pub warp2_var: f64,
    /// Frequency-axis bend in semitones.
    pub bend: f64,
    /// Dry/wet blend of the spectral filter (`flex_curve` EQ and `bend` shift;
    /// `0 = dry`, `1 = full wet`). Does not bypass `low_hz`/`high_hz` band limits.
    #[serde(
        default = "default_filter_mix",
        skip_serializing_if = "is_default_filter_mix"
    )]
    pub filter_mix: f64,
    /// 0 = free-running phase, 1 = lock to the analysed phase.
    pub phase_lock: f64,
    /// Re-seed the phase accumulator on detected transients.
    pub transients: bool,
    /// Resynthesis band limits; 0 disables the edge.
    pub low_hz: f64,
    pub high_hz: f64,
    pub band_smooth: bool,
    /// Optional frequency-axis spectral filter EQ curve (`0..1` over log frequency
    /// 20 Hz..20 kHz, centered at `0.5 = 0 dB` unity; gated by `filter_mix`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub flex_curve: Option<super::ModInputCurve>,
    /// Linear source gain calibration (1.0 default; imported presets apply
    /// sample-oscillator level scaling here without changing native defaults).
    #[serde(
        default = "default_spectral_gain",
        skip_serializing_if = "is_default_spectral_gain"
    )]
    pub gain: f64,
    pub seed: u64,
}

impl Default for SpectralPatch {
    fn default() -> Self {
        Self {
            sample: PathBuf::new(),
            root_note: 60.0,
            position: 0.0,
            loop_start: 0.0,
            loop_end: 0.0,
            ping_pong: false,
            scan_rate: 0.0,
            pitch_track: true,
            warp: SpectralWarp::Off,
            morph: 0.0,
            warp_var: 0.0,
            warp2: SpectralWarp::Off,
            morph2: 0.0,
            warp2_var: 0.0,
            bend: 0.0,
            filter_mix: 1.0,
            phase_lock: 0.0,
            transients: false,
            low_hz: 0.0,
            high_hz: 0.0,
            band_smooth: false,
            flex_curve: None,
            gain: 1.0,
            seed: 1,
        }
    }
}

fn default_spectral_gain() -> f64 {
    1.0
}

fn is_default_spectral_gain(value: &f64) -> bool {
    (*value - 1.0).abs() <= f64::EPSILON
}

/// Load-time STFT of one source sample.
pub struct SpectralSource {
    pub sample_rate: f64,
    pub duration: f64,
    frames: usize,
    magnitudes: Vec<f32>,
    phases: Vec<f32>,
    /// Phase advance per hop in radians.
    advances: Vec<f32>,
    transients: Vec<bool>,
}

impl SpectralSource {
    /// Analyze a sample file into a spectral source.
    pub fn load(path: &Path) -> Result<Self, SpectralSourceError> {
        let mut remaining = MAX_SOURCE_FRAMES;
        Self::load_with_budget(path, &mut remaining)
    }

    fn load_with_budget(path: &Path, remaining: &mut usize) -> Result<Self, SpectralSourceError> {
        let limit = (*remaining).min(MAX_SOURCE_FRAMES);
        Self::load_with_slot_cap(path, remaining, limit)
    }

    fn load_with_slot_cap(
        path: &Path,
        remaining: &mut usize,
        slot_cap: usize,
    ) -> Result<Self, SpectralSourceError> {
        let limit = (*remaining).min(slot_cap).min(MAX_SOURCE_FRAMES);
        if limit == 0 {
            return Err(SpectralSourceError::BudgetExceeded);
        }
        // Only allow strided decimation when the caller granted at least two
        // frames (and bound decoded PCM to 60 s @ 48 kHz against untrusted files).
        let max_pcm_frames = if limit >= 2 {
            MAX_DECODED_PCM_FRAMES
        } else {
            FFT_SIZE + HOP * limit - 1
        };
        let sample = decode_sample_with_frame_limit(
            path,
            max_pcm_frames,
            max_pcm_frames * MAX_DECODED_CHANNEL_EQUIVALENTS,
        )
        .map_err(|error| match error {
            FrameLimitedDecodeError::FrameLimit => SpectralSourceError::BudgetExceeded,
            FrameLimitedDecodeError::Decode(error) => SpectralSourceError::Decode(error),
        })?;
        let channels = sample.channels();
        // Arithmetic channel average preserves unity gain on coherent stereo
        // and mono-in-stereo assets without adding +3 dB broadband inflation.
        let inv_scale = 1.0 / channels.max(1) as f64;
        let source = Self::analyze(
            sample.frame_count(),
            f64::from(sample.rate()),
            |frame| {
                let sum: f64 = (0..channels)
                    .map(|ch| f64::from(sample.at(frame, ch)))
                    .sum();
                sum * inv_scale
            },
            limit,
        )?;
        *remaining -= source.frames;
        Ok(source)
    }

    fn analyze(
        pcm_frames: usize,
        sample_rate: f64,
        pcm_at: impl Fn(usize) -> f64,
        max_frames: usize,
    ) -> Result<Self, SpectralSourceError> {
        if pcm_frames == 0 {
            return Err(SpectralSourceError::Decode("sample has no frames".into()));
        }
        if max_frames == 0 || pcm_frames > MAX_DECODED_PCM_FRAMES {
            return Err(SpectralSourceError::BudgetExceeded);
        }
        let raw_frames = pcm_frames.saturating_sub(FFT_SIZE) / HOP + 1;
        if raw_frames > max_frames && max_frames < 2 {
            return Err(SpectralSourceError::BudgetExceeded);
        }
        // Long sources decimate stored STFT frames by an integer stride while
        // keeping each phase-advance pair one analysis hop apart to avoid phase
        // aliasing and hold memory strictly within the patch frame budget.
        let stride = if raw_frames <= max_frames {
            1
        } else {
            raw_frames.div_ceil(max_frames)
        };
        let frames = if stride == 1 {
            raw_frames
        } else {
            (raw_frames - 1) / stride + 1
        };
        let bins = frames
            .checked_mul(BINS)
            .ok_or(SpectralSourceError::BudgetExceeded)?;
        let mut magnitudes = allocate(bins, 0.0f32)?;
        let mut phases = allocate(bins, 0.0f32)?;
        let mut advances = allocate(bins, 0.0f32)?;
        let mut transients = allocate(frames, false)?;
        let mut planner = FftPlanner::<f64>::new();
        let fft = planner.plan_fft_forward(FFT_SIZE);
        let window = synthesis_windows();
        let mut buffer = [Complex::new(0.0, 0.0); FFT_SIZE];
        let mut scratch = allocate(fft.get_inplace_scratch_len(), Complex::new(0.0, 0.0))?;
        let mut previous = [Complex::new(0.0, 0.0); BINS];
        if stride == 1 {
            // Even a single stored frame can estimate its initial frequency from
            // the next analysis hop, padded with zeros past the end of the source.
            for frame in 0..frames.max(2) {
                let start = frame * HOP;
                for index in 0..FFT_SIZE {
                    let position = start + index;
                    let value = if position < pcm_frames {
                        pcm_at(position)
                    } else {
                        0.0
                    };
                    if !value.is_finite() {
                        return Err(SpectralSourceError::InvalidPcm);
                    }
                    buffer[index] = Complex::new(value * window[index], 0.0);
                }
                fft.process_with_scratch(&mut buffer, &mut scratch);
                let mut flux = 0.0;
                let mut total = 0.0;
                for bin in 0..BINS {
                    let value = buffer[bin];
                    let index = frame * BINS + bin;
                    let magnitude = value.norm();
                    if magnitude > f64::from(f32::MAX) {
                        return Err(SpectralSourceError::InvalidPcm);
                    }
                    if frame < frames {
                        magnitudes[index] = magnitude as f32;
                        phases[index] = value.arg() as f32;
                    }
                    if frame > 0 {
                        let expected = TAU * bin as f64 * HOP as f64 / FFT_SIZE as f64;
                        let delta = value * previous[bin].conj();
                        let advance = if delta == Complex::new(0.0, 0.0) {
                            expected
                        } else {
                            expected + wrap_pi(delta.arg() - expected)
                        } as f32;
                        if frame == 1 {
                            advances[bin] = advance;
                        }
                        if frame < frames {
                            advances[index] = advance;
                        }
                        let previous_magnitude = magnitudes[(frame - 1) * BINS + bin] as f64;
                        flux += (magnitude - previous_magnitude).max(0.0);
                        total += magnitude;
                    }
                    previous[bin] = value;
                }
                if frame < frames {
                    transients[frame] = frame > 0 && flux > total * 0.35;
                }
            }
        } else {
            let mut next_buf = [Complex::new(0.0, 0.0); FFT_SIZE];
            for frame in 0..frames {
                let start = frame * stride * HOP;
                for index in 0..FFT_SIZE {
                    let p0 = start + index;
                    let v0 = if p0 < pcm_frames { pcm_at(p0) } else { 0.0 };
                    let p1 = start + HOP + index;
                    let v1 = if p1 < pcm_frames { pcm_at(p1) } else { 0.0 };
                    if !v0.is_finite() || !v1.is_finite() {
                        return Err(SpectralSourceError::InvalidPcm);
                    }
                    buffer[index] = Complex::new(v0 * window[index], 0.0);
                    next_buf[index] = Complex::new(v1 * window[index], 0.0);
                }
                fft.process_with_scratch(&mut buffer, &mut scratch);
                fft.process_with_scratch(&mut next_buf, &mut scratch);
                let mut flux = 0.0;
                let mut total = 0.0;
                for bin in 0..BINS {
                    let v0 = buffer[bin];
                    let v1 = next_buf[bin];
                    let index = frame * BINS + bin;
                    let magnitude = v0.norm();
                    if magnitude > f64::from(f32::MAX) || v1.norm() > f64::from(f32::MAX) {
                        return Err(SpectralSourceError::InvalidPcm);
                    }
                    magnitudes[index] = magnitude as f32;
                    phases[index] = v0.arg() as f32;
                    let expected = TAU * bin as f64 * HOP as f64 / FFT_SIZE as f64;
                    let delta = v1 * v0.conj();
                    advances[index] = if delta == Complex::new(0.0, 0.0) {
                        expected
                    } else {
                        expected + wrap_pi(delta.arg() - expected)
                    } as f32;
                    if frame > 0 {
                        let prev_mag = magnitudes[(frame - 1) * BINS + bin] as f64;
                        flux += (magnitude - prev_mag).max(0.0);
                        total += magnitude;
                    }
                }
                transients[frame] = frame > 0 && flux > total * 0.35;
            }
        }
        Ok(Self {
            sample_rate,
            duration: pcm_frames as f64 / sample_rate,
            frames,
            magnitudes,
            phases,
            advances,
            transients,
        })
    }
}

#[derive(Clone, Copy, Default)]
struct CompressedBin {
    magnitude: f64,
    strongest: f64,
    source_bin: usize,
}

impl CompressedBin {
    fn add(&mut self, source_bin: usize, contribution: f64) {
        self.magnitude += contribution;
        if contribution > self.strongest {
            self.strongest = contribution;
            self.source_bin = source_bin;
        }
    }
}

fn allocate<T: Clone>(len: usize, value: T) -> Result<Vec<T>, SpectralSourceError> {
    let mut buffer = Vec::new();
    buffer
        .try_reserve_exact(len)
        .map_err(|_| SpectralSourceError::Allocation)?;
    buffer.resize(len, value);
    Ok(buffer)
}

#[derive(Debug, Clone, Copy, Default)]
struct SpectralFrame {
    magnitude: f64,
    phase: f64,
    advance: f64,
}

impl SpectralSource {
    fn frame_at(&self, position_seconds: f64, bin: usize) -> SpectralFrame {
        let frame =
            (position_seconds * self.sample_rate / HOP as f64).clamp(0.0, (self.frames - 1) as f64);
        let first = frame.floor() as usize;
        let second = (first + 1).min(self.frames - 1);
        let mix = frame - first as f64;
        let at = |index: usize| index * BINS + bin;
        SpectralFrame {
            magnitude: lerp(
                self.magnitudes[at(first)] as f64,
                self.magnitudes[at(second)] as f64,
                mix,
            ),
            phase: lerp_angle(
                self.phases[at(first)] as f64,
                self.phases[at(second)] as f64,
                mix,
            ),
            advance: lerp(
                self.advances[at(first)] as f64,
                self.advances[at(second)] as f64,
                mix,
            ),
        }
    }

    fn transient_at(&self, position_seconds: f64) -> bool {
        let frame = (position_seconds * self.sample_rate / HOP as f64)
            .round()
            .clamp(0.0, (self.frames - 1) as f64) as usize;
        self.transients[frame]
    }

    fn phase_at(&self, position: f64, bin: f64) -> (f64, f64) {
        let index = bin.floor() as usize;
        let next = index + 1;
        let a = self.frame_at(position, index);
        let b = self.frame_at(position, next);
        let fraction = bin - index as f64;
        // Shift phase to the analysis window centre before interpolation.
        // Otherwise a partial's adjacent bins alternate by pi simply because
        // the DFT basis starts at sample zero.
        let centre = lerp_angle(
            a.phase + bin_centre_offset(index),
            b.phase + bin_centre_offset(next),
            fraction,
        );
        (centre, lerp(a.advance, b.advance, fraction))
    }
}

/// Per-voice phase accumulator and overlap-add ring.
#[derive(Debug, Clone)]
pub struct SpectralVoice {
    phase: [f64; BINS],
    dry_phase: [f64; BINS],
    ring: [f64; FFT_SIZE],
    block: [f64; HOP],
    block_pos: usize,
    write: usize,
    playhead: Playhead,
    time: f64,
    started: bool,
    first_block: bool,
    spectrum: [Complex<f64>; FFT_SIZE],
    scratch: [Complex<f64>; FFT_SIZE],
    magnitudes: [f64; BINS],
    warp_scratch: [f64; BINS],
}

impl Default for SpectralVoice {
    fn default() -> Self {
        Self::new()
    }
}

impl SpectralVoice {
    /// Create a silent spectral voice.
    pub fn new() -> Self {
        Self {
            phase: [0.0; BINS],
            dry_phase: [0.0; BINS],
            ring: [0.0; FFT_SIZE],
            block: [0.0; HOP],
            block_pos: HOP,
            write: 0,
            playhead: Playhead::new(0.0),
            time: 0.0,
            started: false,
            first_block: true,
            spectrum: [Complex::new(0.0, 0.0); FFT_SIZE],
            scratch: [Complex::new(0.0, 0.0); FFT_SIZE],
            magnitudes: [0.0; BINS],
            warp_scratch: [0.0; BINS],
        }
    }

    /// Restore the state [`SpectralVoice::new`] builds without reallocating.
    pub fn reset(&mut self) {
        self.phase.fill(0.0);
        self.dry_phase.fill(0.0);
        self.ring.fill(0.0);
        self.block.fill(0.0);
        self.block_pos = HOP;
        self.write = 0;
        self.playhead = Playhead::new(0.0);
        self.time = 0.0;
        self.started = false;
        self.first_block = true;
        self.spectrum.fill(Complex::new(0.0, 0.0));
        self.scratch.fill(Complex::new(0.0, 0.0));
        self.magnitudes.fill(0.0);
        self.warp_scratch.fill(0.0);
    }

    /// Largest scratch length the inverse plan may ask for.
    pub fn scratch_capacity() -> usize {
        FFT_SIZE
    }

    #[allow(clippy::too_many_arguments)]
    /// Render one block for a source and patch.
    pub fn render(
        &mut self,
        source: &SpectralSource,
        patch: &SpectralPatch,
        pitch_ratio: f64,
        morph_offset: f64,
        morph2_offset: f64,
        bend_offset: f64,
        sample_rate: f64,
        ifft: &dyn Fft<f64>,
    ) -> f64 {
        if !self.started {
            self.playhead = Playhead::new(patch.position);
            self.started = true;
        }
        if self.block_pos >= HOP {
            self.refill(
                source,
                patch,
                pitch_ratio,
                morph_offset,
                morph2_offset,
                bend_offset,
                sample_rate,
                ifft,
            );
            self.block_pos = 0;
        }
        let value = self.block[self.block_pos];
        self.block_pos += 1;
        let dt = 1.0 / sample_rate;
        self.time += dt;
        self.playhead.advance(
            patch.scan_rate,
            source.duration,
            patch.loop_start,
            patch.loop_end,
            patch.ping_pong,
            dt,
        );
        value
    }

    #[allow(clippy::too_many_arguments)]
    fn refill(
        &mut self,
        source: &SpectralSource,
        patch: &SpectralPatch,
        pitch_ratio: f64,
        morph_offset: f64,
        morph2_offset: f64,
        bend_offset: f64,
        sample_rate: f64,
        ifft: &dyn Fft<f64>,
    ) {
        let position = self.playhead.seconds();
        for bin in 0..BINS {
            self.magnitudes[bin] = source.frame_at(position, bin).magnitude;
        }
        let (morph, morph2, bend) = (
            (patch.morph + morph_offset).clamp(0.0, 1.0),
            (patch.morph2 + morph2_offset).clamp(0.0, 1.0),
            (patch.bend + bend_offset).clamp(-48.0, 48.0),
        );
        apply_warp(
            patch.warp,
            &mut self.magnitudes,
            &mut self.warp_scratch,
            morph,
            patch.warp_var,
            source.sample_rate,
        );
        apply_warp(
            patch.warp2,
            &mut self.magnitudes,
            &mut self.warp_scratch,
            morph2,
            patch.warp2_var,
            source.sample_rate,
        );
        // Measured advances are radians per source hop. Bin remapping and
        // phase progression use the same source-to-output frequency ratio.
        let dry_ratio = pitch_ratio * source.sample_rate / sample_rate;
        let bend_scale = 2f64.powf(bend / 12.0);
        let inv_bend_scale = 1.0 / bend_scale;
        let ratio = dry_ratio * bend_scale;
        let warp_ratio = frequency_scale(patch.warp, morph) * frequency_scale(patch.warp2, morph2);
        let filter_mix = patch.filter_mix.clamp(0.0, 1.0);
        let twist = (if patch.warp == SpectralWarp::PhaseTwist {
            morph * 4.0
        } else {
            0.0
        }) + (if patch.warp2 == SpectralWarp::PhaseTwist {
            morph2 * 4.0
        } else {
            0.0
        });
        let self_pd = (if patch.warp == SpectralWarp::SelfPd {
            morph
        } else {
            0.0
        }) + (if patch.warp2 == SpectralWarp::SelfPd {
            morph2
        } else {
            0.0
        });
        let peak_mag = if self_pd > 0.0 {
            self.magnitudes.iter().copied().fold(0.0_f64, f64::max)
        } else {
            0.0
        };
        let transient = patch.transients && source.transient_at(position);
        let mut compressed = [CompressedBin::default(); BINS];
        if ratio < 1.0 {
            // A narrow partial can fall entirely between output-bin centres
            // when the spectrum contracts. Distribute it between the two
            // neighbouring bins and use the strongest contributor's phase.
            for (source_bin, &magnitude) in self.magnitudes.iter().enumerate().take(BINS - 1) {
                let destination = source_bin as f64 * ratio;
                let index = destination.floor() as usize;
                let fraction = destination - index as f64;
                compressed[index].add(source_bin, (1.0 - fraction) * magnitude);
                compressed[index + 1].add(source_bin, fraction * magnitude);
            }
        }
        let blend_dry_bend = filter_mix < 1.0 && bend != 0.0;
        let mut dry_compressed = [CompressedBin::default(); BINS];
        if blend_dry_bend && dry_ratio < 1.0 {
            for (source_bin, &magnitude) in self.magnitudes.iter().enumerate().take(BINS - 1) {
                let destination = source_bin as f64 * dry_ratio;
                let index = destination.floor() as usize;
                let fraction = destination - index as f64;
                dry_compressed[index].add(source_bin, (1.0 - fraction) * magnitude);
                dry_compressed[index + 1].add(source_bin, fraction * magnitude);
            }
        }
        self.spectrum.fill(Complex::new(0.0, 0.0));
        let log_min = 20.0_f64.ln();
        let log_span = (20_000.0_f64 / 20.0_f64).ln();
        for bin in 0..BINS {
            let frequency = bin as f64 * sample_rate / FFT_SIZE as f64;
            let band = band_gain(frequency, patch);
            if band <= 0.0 {
                continue;
            }
            // Frequency-axis spectral filter EQ curve (`flex_curve`): 0.5 is exact
            // unity, 0.0 cuts to silence, 1.0 boosts +6 dB; blended by `filter_mix`.
            // Shift the lookup by `bend` semitones so the filter contour tracks
            // frequency-axis shifts instead of attenuating shifted passbands.
            let flex_wet_gain = if let Some(curve) = &patch.flex_curve
                && filter_mix > 0.0
            {
                let shifted_freq = frequency * inv_bend_scale;
                let norm_x = if shifted_freq > 20.0 {
                    ((shifted_freq.ln() - log_min) / log_span).clamp(0.0, 1.0)
                } else {
                    0.0
                };
                let y = curve.value(norm_x).clamp(0.0, 1.0);
                if (y - 0.5).abs() <= 1e-6 {
                    1.0
                } else if y < 0.5 {
                    (2.0 * y).powi(2)
                } else {
                    2.0_f64.powf(2.0 * (y - 0.5))
                }
            } else {
                1.0
            };
            let origin = bin_centre_offset(bin);
            let mut bin_complex = Complex::new(0.0, 0.0);
            let wet_gain = if blend_dry_bend {
                band * flex_wet_gain * filter_mix
            } else {
                band * (1.0 + filter_mix * (flex_wet_gain - 1.0))
            };
            if wet_gain > 0.0 {
                let (source_bin, magnitude) = if ratio < 1.0 {
                    let compressed = compressed[bin];
                    (compressed.source_bin as f64, compressed.magnitude)
                } else {
                    let source_bin = bin as f64 / ratio;
                    if (0.0..(BINS - 1) as f64).contains(&source_bin) {
                        let index = source_bin.floor() as usize;
                        let fraction = source_bin - index as f64;
                        (
                            source_bin,
                            lerp(self.magnitudes[index], self.magnitudes[index + 1], fraction),
                        )
                    } else {
                        (0.0, 0.0)
                    }
                };
                if magnitude > 0.0 {
                    let scaled_mag = magnitude * wet_gain;
                    let (centre_phase, advance) =
                        source.phase_at(position, source_bin / warp_ratio);
                    // The accumulator carries the partial phase between hops; snapping
                    // it back to the absolute analysis phase every block cancels the
                    // advance when the playhead is frozen. Lock only on the first block
                    // (or on a transient), then track the instantaneous frequency.
                    if self.first_block {
                        self.phase[bin] =
                            patch.phase_lock.clamp(0.0, 1.0) * wrap_pi(centre_phase) - origin;
                    } else {
                        self.phase[bin] += advance * ratio * warp_ratio;
                    }
                    if transient {
                        self.phase[bin] = centre_phase - origin;
                    }
                    let twist_phase = twist * (bin as f64 / BINS as f64).powi(2) * TAU;
                    let pd_phase = if peak_mag > 0.0 {
                        // Magnitude-proportional phase dispersion preserves the
                        // spectral envelope while dispersing louder partials.
                        2.0 * TAU * self_pd * (magnitude / (peak_mag + 1e-12))
                    } else {
                        0.0
                    };
                    let phase = self.phase[bin] + twist_phase + pd_phase;
                    bin_complex += Complex::new(scaled_mag * phase.cos(), scaled_mag * phase.sin());
                }
            }
            if blend_dry_bend {
                let (dry_source_bin, dry_mag) = if dry_ratio < 1.0 {
                    let compressed = dry_compressed[bin];
                    (compressed.source_bin as f64, compressed.magnitude)
                } else {
                    let source_bin = bin as f64 / dry_ratio;
                    if (0.0..(BINS - 1) as f64).contains(&source_bin) {
                        let index = source_bin.floor() as usize;
                        let fraction = source_bin - index as f64;
                        (
                            source_bin,
                            lerp(self.magnitudes[index], self.magnitudes[index + 1], fraction),
                        )
                    } else {
                        (0.0, 0.0)
                    }
                };
                if dry_mag > 0.0 {
                    let (centre_phase, advance) =
                        source.phase_at(position, dry_source_bin / warp_ratio);
                    if self.first_block {
                        self.dry_phase[bin] =
                            patch.phase_lock.clamp(0.0, 1.0) * wrap_pi(centre_phase) - origin;
                    } else {
                        self.dry_phase[bin] += advance * dry_ratio * warp_ratio;
                    }
                    if transient {
                        self.dry_phase[bin] = centre_phase - origin;
                    }
                    let scaled_dry = dry_mag * band * (1.0 - filter_mix);
                    let phase = self.dry_phase[bin];
                    bin_complex += Complex::new(scaled_dry * phase.cos(), scaled_dry * phase.sin());
                }
            }
            if bin_complex.re != 0.0 || bin_complex.im != 0.0 {
                self.spectrum[bin] = bin_complex;
                if bin > 0 && bin < FFT_SIZE / 2 {
                    self.spectrum[FFT_SIZE - bin] = bin_complex.conj();
                }
            }
        }
        self.first_block = false;
        ifft.process_with_scratch(&mut self.spectrum, &mut self.scratch);
        let write = self.write;
        // The inverse FFT is unnormalised and the two sqrt-Hann windows give a
        // Hann sum of 2 at 75% overlap, so scale by 1/(2 * FFT_SIZE).
        let normalization = 0.5 * patch.gain / FFT_SIZE as f64;
        for index in 0..FFT_SIZE {
            let window = synthesis_window(index);
            let slot = (write + index) % FFT_SIZE;
            self.ring[slot] += self.spectrum[index].re * window * normalization;
        }
        for index in 0..HOP {
            let slot = (write + index) % FFT_SIZE;
            self.block[index] = self.ring[slot];
            self.ring[slot] = 0.0;
        }
        self.write = (write + HOP) % FFT_SIZE;
    }
}

#[inline]
fn bin_centre_offset(bin: usize) -> f64 {
    (bin & 1) as f64 * PI
}

fn frequency_scale(warp: SpectralWarp, morph: f64) -> f64 {
    match warp {
        SpectralWarp::PitchShift => 2f64.powf(morph),
        SpectralWarp::PeakShift => 2f64.powf(2.0 * morph),
        _ => 1.0,
    }
}

fn band_gain(frequency: f64, patch: &SpectralPatch) -> f64 {
    let low = patch.low_hz.max(0.0);
    let high = if patch.high_hz > 0.0 {
        patch.high_hz
    } else {
        f64::INFINITY
    };
    let edge = |value: f64, corner: f64| {
        if patch.band_smooth {
            let octave = (value / corner).log2();
            (octave * 3.0 + 0.5).clamp(0.0, 1.0)
        } else if value >= corner {
            1.0
        } else {
            0.0
        }
    };
    let low_gain = if low > 0.0 { edge(frequency, low) } else { 1.0 };
    let high_gain = if high.is_finite() {
        1.0 - edge(frequency, high)
    } else {
        1.0
    };
    low_gain * high_gain
}

fn apply_warp(
    warp: SpectralWarp,
    magnitudes: &mut [f64; BINS],
    scratch: &mut [f64; BINS],
    morph: f64,
    var: f64,
    sample_rate: f64,
) {
    if warp == SpectralWarp::Off || warp == SpectralWarp::PhaseTwist || warp == SpectralWarp::SelfPd
    {
        return;
    }
    // FilterLpf maps morph = 0 to 20 Hz (closed), not bypass.
    if morph <= 0.0 && warp != SpectralWarp::FilterLpf {
        return;
    }
    scratch.copy_from_slice(magnitudes);
    match warp {
        SpectralWarp::Off | SpectralWarp::PhaseTwist | SpectralWarp::SelfPd => {}
        SpectralWarp::Comb => {
            let period = 1.0 + (1.0 - morph) * 32.0;
            for (bin, magnitude) in magnitudes.iter_mut().enumerate() {
                let gain = 0.5 + 0.5 * (TAU * bin as f64 / period).cos();
                *magnitude *= gain;
            }
        }
        SpectralWarp::Gate => {
            let period = 1.0 + (1.0 - morph) * 16.0;
            for (bin, magnitude) in magnitudes.iter_mut().enumerate() {
                let phase = (bin as f64 / period).fract();
                *magnitude *= if phase < morph { 1.0 } else { 0.02 };
            }
        }
        SpectralWarp::Smear => {
            let radius = (morph * 48.0).round() as usize;
            if radius > 0 {
                let mut prefix = [0.0; BINS + 1];
                for bin in 0..BINS {
                    prefix[bin + 1] = prefix[bin] + scratch[bin];
                }
                for (bin, magnitude) in magnitudes.iter_mut().enumerate() {
                    let start = bin.saturating_sub(radius);
                    let end = (bin + radius + 1).min(BINS);
                    *magnitude = (prefix[end] - prefix[start]) / (end - start) as f64;
                }
            }
        }
        SpectralWarp::Spread => {
            let centre = BINS as f64 * 0.5;
            for (bin, magnitude) in magnitudes.iter_mut().enumerate() {
                let source = centre + (bin as f64 - centre) / (1.0 + 2.0 * morph);
                *magnitude = sample_bins(scratch, source);
            }
        }
        SpectralWarp::Detune => {
            let shift = (morph * 12.0).round() as usize;
            for (bin, magnitude) in magnitudes.iter_mut().enumerate() {
                let low = sample_bins(scratch, bin as f64 - shift as f64);
                let high = sample_bins(scratch, bin as f64 + shift as f64);
                *magnitude = 0.5 * (low + high);
            }
        }
        SpectralWarp::PitchShift | SpectralWarp::PeakShift => {
            let ratio = frequency_scale(warp, morph);
            for (bin, magnitude) in magnitudes.iter_mut().enumerate() {
                *magnitude = sample_bins(scratch, bin as f64 / ratio);
            }
        }
        SpectralWarp::AddHarmonics => {
            for bin in 0..BINS {
                magnitudes[bin] =
                    scratch[bin] + 0.5 * morph * sample_bins(scratch, bin as f64 * 0.5);
            }
        }
        SpectralWarp::AddSubharmonics => {
            for bin in 0..BINS {
                magnitudes[bin] =
                    scratch[bin] + 0.5 * morph * sample_bins(scratch, bin as f64 * 2.0);
            }
        }
        SpectralWarp::Shepard => {
            for (bin, magnitude) in magnitudes.iter_mut().enumerate() {
                let frequency = (bin as f64 + 1.0).max(1.0);
                let gain = 0.5 + 0.5 * (TAU * frequency.log2() * morph * 4.0).cos();
                *magnitude *= gain;
            }
        }
        SpectralWarp::Mirror => {
            for bin in 0..BINS {
                let mirror = BINS - 1 - bin;
                magnitudes[bin] = (1.0 - morph) * scratch[bin] + morph * scratch[mirror];
            }
        }
        SpectralWarp::FilterLpf | SpectralWarp::FilterHpf => {
            // Two-pole resonant magnitude mask over the analysis frequency axis
            // matching the 10-octave sweep (20 Hz .. 20480 Hz) of per-oscillator
            // filter warps, with peak gain bounded at +12 dB (4.0) to keep STFT
            // resynthesis headroom safe.
            let fc = (20.0 * 2f64.powf(10.0 * morph.clamp(0.0, 1.0))).min(0.45 * sample_rate);
            let q = 0.5 / (1.0 - 0.875 * var.clamp(0.0, 1.0)).max(0.125);
            let bin_hz = sample_rate / FFT_SIZE as f64;
            for (bin, magnitude) in magnitudes.iter_mut().enumerate() {
                let freq = bin as f64 * bin_hz;
                let response = if warp == SpectralWarp::FilterLpf {
                    let r = freq / fc;
                    let denom = ((1.0 - r * r).powi(2) + (r / q).powi(2)).sqrt();
                    (1.0 / denom.max(1e-6)).min(4.0)
                } else if freq <= 0.0 {
                    0.0
                } else {
                    let r = fc / freq;
                    let denom = ((1.0 - r * r).powi(2) + (r / q).powi(2)).sqrt();
                    (1.0 / denom.max(1e-6)).min(4.0)
                };
                *magnitude *= response;
            }
        }
    }
}

#[inline]
fn sample_bins(magnitudes: &[f64; BINS], position: f64) -> f64 {
    if position <= 0.0 || position >= (BINS - 1) as f64 {
        return 0.0;
    }
    let index = position.floor() as usize;
    let fraction = position - index as f64;
    lerp(magnitudes[index], magnitudes[index + 1], fraction)
}

fn synthesis_windows() -> &'static [f64; FFT_SIZE] {
    static WINDOW: std::sync::OnceLock<[f64; FFT_SIZE]> = std::sync::OnceLock::new();
    WINDOW.get_or_init(|| {
        std::array::from_fn(|index| {
            let phase = TAU * index as f64 / FFT_SIZE as f64;
            (0.5 - 0.5 * phase.cos()).sqrt()
        })
    })
}

#[inline]
fn synthesis_window(index: usize) -> f64 {
    synthesis_windows()[index]
}

#[inline]
fn lerp(first: f64, second: f64, mix: f64) -> f64 {
    first + (second - first) * mix
}

#[inline]
fn wrap_pi(value: f64) -> f64 {
    let mut value = value % TAU;
    if value > TAU * 0.5 {
        value -= TAU;
    } else if value < -TAU * 0.5 {
        value += TAU;
    }
    value
}

fn lerp_angle(first: f64, second: f64, mix: f64) -> f64 {
    first + wrap_pi(second - first) * mix
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tone_at(index: usize, frequency: f64, sample_rate: f64) -> f64 {
        (TAU * frequency * index as f64 / sample_rate).sin() * 0.5
    }

    fn tone_analysis(frequency: f64, rate: f64) -> SpectralSource {
        SpectralSource::analyze(
            rate as usize / 2,
            rate,
            |index| tone_at(index, frequency, rate),
            MAX_SOURCE_FRAMES,
        )
        .unwrap()
    }

    fn patch() -> SpectralPatch {
        SpectralPatch {
            sample: PathBuf::from("fixture.wav"),
            phase_lock: 1.0,
            ..SpectralPatch::default()
        }
    }

    fn render(
        source: &SpectralSource,
        patch: &SpectralPatch,
        frames: usize,
        rate: f64,
        pitch_ratio: f64,
    ) -> Vec<f64> {
        let ifft = FftPlanner::<f64>::new().plan_fft_inverse(FFT_SIZE);
        let mut voice = SpectralVoice::new();
        let mut out = Vec::with_capacity(frames);
        for _ in 0..frames {
            out.push(voice.render(source, patch, pitch_ratio, 0.0, 0.0, 0.0, rate, &*ifft));
        }
        out
    }

    fn rms(values: &[f64]) -> f64 {
        (values.iter().map(|value| value * value).sum::<f64>() / values.len() as f64).sqrt()
    }

    #[test]
    fn render_is_deterministic() {
        let source = tone_analysis(441.0, 44_100.0);
        let patch = patch();
        let first = render(&source, &patch, 8_192, 48_000.0, 1.0);
        let second = render(&source, &patch, 8_192, 48_000.0, 1.0);
        assert_eq!(first, second);
        assert!(rms(&first) > 1.0e-4);
    }

    /// Note-on resets an existing engine; that must equal building a new one.
    #[test]
    fn reset_restores_a_fresh_voice() {
        let source = tone_analysis(441.0, 44_100.0);
        let patch = patch();
        let ifft = FftPlanner::<f64>::new().plan_fft_inverse(FFT_SIZE);
        let mut reused = SpectralVoice::new();
        for _ in 0..3_000 {
            reused.render(&source, &patch, 1.0, 0.0, 0.0, 0.0, 48_000.0, &*ifft);
        }
        reused.reset();
        let mut fresh = SpectralVoice::new();
        let mut reused_out = Vec::with_capacity(8_192);
        let mut fresh_out = Vec::with_capacity(8_192);
        for _ in 0..8_192 {
            reused_out.push(reused.render(&source, &patch, 1.0, 0.0, 0.0, 0.0, 48_000.0, &*ifft));
            fresh_out.push(fresh.render(&source, &patch, 1.0, 0.0, 0.0, 0.0, 48_000.0, &*ifft));
        }
        assert_eq!(reused_out, fresh_out);
    }

    #[test]
    fn zero_morph_preserves_source_level() {
        let source = tone_analysis(441.0, 44_100.0);
        let patch = patch();
        let output = render(&source, &patch, 24_000, 48_000.0, 1.0);
        let input = 0.5 / 2f64.sqrt();
        let ratio = rms(&output[4_096..20_096]) / input;
        assert!(
            (ratio - 1.0).abs() < 0.25,
            "spectral resynthesis level ratio {ratio}"
        );
    }

    #[test]
    fn frequency_shifting_warps_move_the_dominant_partial_in_either_slot() {
        let source = tone_analysis(441.0, 44_100.0);
        for shifted in [
            SpectralPatch {
                warp: SpectralWarp::PitchShift,
                morph: 1.0,
                ..patch()
            },
            SpectralPatch {
                warp2: SpectralWarp::PeakShift,
                morph2: 0.5,
                ..patch()
            },
        ] {
            let moved = render(&source, &shifted, 24_000, 48_000.0, 1.0);
            let peak = peak_frequency(&moved[4096..], 48_000.0);
            assert!((peak - 882.0).abs() < 5.0, "shifted peak at {peak} Hz");
        }
    }

    #[test]
    fn spectral_transposition_preserves_off_bin_pitch_at_source_and_output_rates() {
        let frequency = 437.23;
        for source_rate in [44_100.0, 48_000.0, 96_000.0] {
            let source = tone_analysis(frequency, source_rate);
            for output_rate in [44_100.0, 48_000.0, 96_000.0] {
                for (scan_rate, semitones, phase_lock) in
                    [(0.0, 0.0, 1.0), (1.3, 7.0, 1.0), (0.0, 12.0, 0.0)]
                {
                    let settings = SpectralPatch {
                        scan_rate,
                        phase_lock,
                        ..patch()
                    };
                    let pitch_ratio = 2f64.powf(semitones / 12.0);
                    let audio = render(&source, &settings, 21_000, output_rate, pitch_ratio);
                    let measured = peak_frequency(&audio[4_096..], output_rate);
                    let cents = 1_200.0 * (measured / (frequency * pitch_ratio)).log2();
                    assert!(
                        cents.abs() < 12.0,
                        "source {source_rate}, output {output_rate}, scan {scan_rate}, transpose {semitones}: {measured} Hz ({cents} cents)"
                    );
                }
            }
        }
    }

    #[test]
    fn spectral_scan_keeps_the_same_timing_in_seconds_at_each_output_rate() {
        let source_rate = 44_100.0;
        let source = SpectralSource::analyze(
            source_rate as usize,
            source_rate,
            |index| {
                let frequency = if index < 22_050 { 437.23 } else { 901.76 };
                tone_at(index, frequency, source_rate)
            },
            MAX_SOURCE_FRAMES,
        )
        .unwrap();
        let settings = SpectralPatch {
            scan_rate: 1.0,
            ..patch()
        };
        for rate in [44_100.0, 48_000.0, 96_000.0] {
            let audio = render(&source, &settings, rate as usize, rate, 1.0);
            for (start, end, expected) in [(0.2, 0.44, 437.23), (0.58, 0.9, 901.76)] {
                let peak =
                    peak_frequency(&audio[(start * rate) as usize..(end * rate) as usize], rate);
                assert!(
                    (peak - expected).abs() < 3.0,
                    "rate {rate} at {start} s delivered {peak} Hz"
                );
            }
        }
    }

    fn peak_frequency(values: &[f64], rate: f64) -> f64 {
        let len = values.len().next_power_of_two();
        let fft = FftPlanner::<f64>::new().plan_fft_forward(len);
        let mut buffer = vec![Complex::default(); len];
        for (index, (bin, value)) in buffer.iter_mut().zip(values).enumerate() {
            let window = 0.5 - 0.5 * (TAU * index as f64 / values.len() as f64).cos();
            *bin = Complex::new(value * window, 0.0);
        }
        fft.process(&mut buffer);
        let peak = (1..len / 2 - 1)
            .max_by(|&a, &b| buffer[a].norm_sqr().total_cmp(&buffer[b].norm_sqr()))
            .unwrap();
        let [left, center, right] = [peak - 1, peak, peak + 1].map(|bin| buffer[bin].norm().ln());
        let offset = 0.5 * (left - right) / (left - 2.0 * center + right);
        (peak as f64 + offset) * rate / len as f64
    }

    struct Fixture(PathBuf);

    impl Fixture {
        fn wav(frames: usize) -> Self {
            let path = oc_test_support::temp_path("opencompose-spectral", "source.wav");
            let mut writer = hound::WavWriter::create(
                &path,
                hound::WavSpec {
                    channels: 1,
                    sample_rate: 44_100,
                    bits_per_sample: 16,
                    sample_format: hound::SampleFormat::Int,
                },
            )
            .unwrap();
            for frame in 0..frames {
                writer
                    .write_sample((tone_at(frame, 437.23, 44_100.0) * f64::from(i16::MAX)) as i16)
                    .unwrap();
            }
            writer.finalize().unwrap();
            Self(path)
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(&self.0);
        }
    }

    #[test]
    fn spectral_preparation_limits_decode_and_shares_repeated_patch_sources() {
        assert!(matches!(
            SpectralSource::analyze(
                usize::MAX,
                48_000.0,
                |_| panic!("analysis exceeds budget"),
                1
            ),
            Err(SpectralSourceError::BudgetExceeded)
        ));
        assert!(matches!(
            SpectralSource::analyze(1024, 48_000.0, |_| f64::NAN, 1),
            Err(SpectralSourceError::InvalidPcm)
        ));
        let first = Fixture::wav(FFT_SIZE + HOP);
        let second = Fixture::wav(FFT_SIZE);
        let mut remaining = 1;
        assert_eq!(
            SpectralSource::load_with_budget(&first.0, &mut remaining).err(),
            Some(SpectralSourceError::BudgetExceeded)
        );
        assert_eq!(remaining, 1);
        assert_eq!(
            SpectralSource::load_with_budget(&second.0, &mut remaining)
                .unwrap()
                .frames,
            1
        );
        assert_eq!(remaining, 0);

        let mut synth_patch = SynthPatch {
            oscillator_a_waveform: Waveform::Spectral,
            oscillator_b_waveform: Waveform::Spectral,
            oscillator_c_waveform: Waveform::Spectral,
            spectral: [
                Some(SpectralPatch {
                    sample: first.0.clone(),
                    ..patch()
                }),
                Some(SpectralPatch {
                    sample: first.0.clone(),
                    ..patch()
                }),
                Some(SpectralPatch {
                    sample: second.0.clone(),
                    ..patch()
                }),
            ],
            ..SynthPatch::default()
        };
        let prepared = PreparedSpectral::prepare_with_budget(&synth_patch, 3, Err).unwrap();
        assert!(Arc::ptr_eq(
            prepared.sources[0].as_ref().unwrap(),
            prepared.sources[1].as_ref().unwrap()
        ));
        let error = PreparedSpectral::prepare_with_budget(&synth_patch, 1, Err)
            .err()
            .unwrap();
        assert_eq!(
            error,
            SynthSourcePreparationError::Oscillator {
                slot: 0,
                cause: SynthSourceError::Spectral(SpectralSourceError::BudgetExceeded)
            }
        );
        synth_patch.spectral[2] = None;
        let error = super::super::OpenSynth::try_new_with_tempo(synth_patch, 120.0)
            .err()
            .unwrap();
        assert_eq!(
            error,
            SynthSourcePreparationError::Oscillator {
                slot: 2,
                cause: SynthSourceError::Spectral(SpectralSourceError::MissingSource)
            }
        );
    }

    #[test]
    fn spectral_instrument_renders_the_requested_intervals_in_a_four_voice_chord() {
        let fixture = Fixture::wav(22_050);
        let settings = SpectralPatch {
            sample: fixture.0.clone(),
            ..patch()
        };
        let prepared = super::super::PreparedSynthPatch::try_new(SynthPatch {
            oscillator_a_waveform: Waveform::Spectral,
            oscillator_a_level: 0.3,
            oscillator_b_level: 0.0,
            oscillator_c_level: 0.0,
            sub_level: 0.0,
            noise_level: 0.0,
            filter_wet: 0.0,
            sustain: 1.0,
            spectral: [Some(settings), None, None],
            ..Default::default()
        })
        .unwrap();
        // Reopening reuses the prepared analysis even after the source file is gone.
        drop(fixture);
        for rate in [44_100, 48_000, 96_000] {
            let mut synth = prepared.clone().into_instrument(120.0);
            let notes = [48, 60, 67, 72];
            let mut audio = vec![0.0f32; rate as usize];
            let operations = crate::test_alloc::operations(|| {
                for note in notes {
                    synth.note_on(0, note, 100);
                }
                synth.render_interleaved(&mut audio, rate);
            });
            assert_eq!(operations, 0);
            let partial_power = |frequency: f64| {
                audio
                    .chunks_exact(2)
                    .skip(4096)
                    .enumerate()
                    .map(|(index, frame)| {
                        let phase = TAU * frequency * index as f64 / f64::from(rate);
                        Complex::from_polar(f64::from(frame[0]), phase)
                    })
                    .sum::<Complex<f64>>()
                    .norm_sqr()
            };
            for note in notes {
                let expected = 437.23 * 2f64.powf((f64::from(note) - 60.0) / 12.0);
                let target = partial_power(expected);
                assert!(
                    target > 1.0 && target > 16.0 * partial_power(expected + 25.0),
                    "rate {rate}, note {note}: power {target} at {expected} Hz"
                );
            }
        }
    }

    #[test]
    fn spectral_long_source_decimates_with_unaliased_instantaneous_frequency() {
        // A 30-second 440 Hz sine exceeds `MAX_SOURCE_FRAMES` (4096 hops @ 48 kHz = 21.8 s).
        // Paired-frame strided STFT must fit within `MAX_SOURCE_FRAMES` while keeping
        // the resynthesized frequency unaliased at 440 Hz.
        let sr = 48_000.0;
        let pcm_frames = 30 * 48_000;
        let source = SpectralSource::analyze(
            pcm_frames,
            sr,
            |i| (TAU * 440.0 * i as f64 / sr).sin(),
            MAX_SOURCE_FRAMES,
        )
        .expect("30 s source should decimate inside MAX_SOURCE_FRAMES");
        assert!(source.frames <= MAX_SOURCE_FRAMES);
        assert!(source.frames >= 2_000);
        let settings = patch();
        let rendered = render(&source, &settings, 8_192, sr, 1.0);
        let slice = &rendered[2_048..6_144];
        let mut best_hz = 0.0;
        let mut best_mag = 0.0;
        for step in 0..=40 {
            let hz = 420.0 + step as f64;
            let (re, im) = slice
                .iter()
                .enumerate()
                .fold((0.0, 0.0), |(re, im), (i, &s)| {
                    let p = TAU * hz * i as f64 / sr;
                    (re + s * p.cos(), im + s * p.sin())
                });
            let mag = re.hypot(im);
            if mag > best_mag {
                best_mag = mag;
                best_hz = hz;
            }
        }
        assert!(
            (best_hz - 440.0).abs() <= 2.0,
            "strided paired-frame STFT peak frequency should stay 440 Hz, got {best_hz} Hz"
        );
    }

    #[test]
    fn spectral_filter_lpf_hpf_self_pd_and_filter_mix_operate_as_designed() {
        let sr = 48_000.0;
        let source = SpectralSource::analyze(
            8_192,
            sr,
            |i| {
                let t = i as f64 / sr;
                0.5 * (TAU * 300.0 * t).sin() + 0.5 * (TAU * 4_000.0 * t).sin()
            },
            MAX_SOURCE_FRAMES,
        )
        .expect("analyze dual-tone source");

        let partial = |buf: &[f64], hz: f64| {
            let slice = &buf[2_048..6_144];
            let (re, im) = slice
                .iter()
                .enumerate()
                .fold((0.0, 0.0), |(re, im), (i, &s)| {
                    let p = TAU * hz * i as f64 / sr;
                    (re + s * p.cos(), im + s * p.sin())
                });
            re.hypot(im) / slice.len() as f64
        };

        // FilterLpf at morph = 0.0 must still cut the 4 kHz tone (exempt from morph <= 0 bypass).
        let mut lpf = patch();
        lpf.warp = SpectralWarp::FilterLpf;
        lpf.morph = 0.0;
        let lpf_out = render(&source, &lpf, 8_192, sr, 1.0);
        assert!(partial(&lpf_out, 4_000.0) < partial(&lpf_out, 300.0) * 0.25);

        // FilterHpf at morph = 0.5 attenuates 300 Hz while passing 4 kHz.
        let mut hpf = patch();
        hpf.warp = SpectralWarp::FilterHpf;
        hpf.morph = 0.5;
        let hpf_out = render(&source, &hpf, 8_192, sr, 1.0);
        assert!(partial(&hpf_out, 300.0) < partial(&hpf_out, 4_000.0) * 0.25);

        // SelfPd stays finite and preserves energy while dispersing phase.
        let mut dry = patch();
        dry.warp = SpectralWarp::Off;
        let dry_out = render(&source, &dry, 8_192, sr, 1.0);
        let mut pd = patch();
        pd.warp = SpectralWarp::SelfPd;
        pd.morph = 0.7;
        let pd_out = render(&source, &pd, 8_192, sr, 1.0);
        assert!(pd_out.iter().all(|s| s.is_finite()));
        assert!(
            pd_out[2048..6144]
                .iter()
                .zip(&dry_out[2048..6144])
                .any(|(a, b)| (a - b).abs() > 0.05)
        );

        // filter_mix = 0.5 with bend = +12 st retains both unshifted 300 Hz and shifted 600 Hz.
        let mut blend = patch();
        blend.bend = 12.0;
        blend.filter_mix = 0.5;
        let blend_out = render(&source, &blend, 8_192, sr, 1.0);
        assert!(partial(&blend_out, 300.0) > 0.05);
        assert!(partial(&blend_out, 600.0) > 0.05);

        // low_hz/high_hz band mask stays active even when filter_mix == 0.0.
        let mut masked = patch();
        masked.high_hz = 1_000.0;
        masked.filter_mix = 0.0;
        let masked_out = render(&source, &masked, 8_192, sr, 1.0);
        assert!(partial(&masked_out, 4_000.0) < partial(&masked_out, 300.0) * 0.1);

        // Flat flex_curve ([0.5, 0.5]) is unity and does not stall playhead evolution;
        // a low-cut flex_curve attenuates 300 Hz when filter_mix = 1.0 and is bypassed at 0.0.
        let flat = super::super::ModInputCurve::from_points(&[[0.0, 0.5], [1.0, 0.5]]).unwrap();
        let mut with_flat = patch();
        with_flat.flex_curve = Some(flat);
        with_flat.filter_mix = 1.0;
        let flat_out = render(&source, &with_flat, 8_192, sr, 1.0);
        assert!(
            flat_out
                .iter()
                .zip(&dry_out)
                .all(|(a, b)| (a - b).abs() < 1e-12),
            "flat flex_curve at 0.5 must be bit-exact unity"
        );

        let low_cut = super::super::ModInputCurve::from_points(&[
            [0.0, 0.0],
            [0.55, 0.0],
            [0.7, 0.5],
            [1.0, 0.5],
        ])
        .unwrap();
        let mut cut_wet = patch();
        cut_wet.flex_curve = Some(low_cut);
        cut_wet.filter_mix = 1.0;
        let cut_wet_out = render(&source, &cut_wet, 8_192, sr, 1.0);
        assert!(
            partial(&cut_wet_out, 300.0) < partial(&cut_wet_out, 4_000.0) * 0.2,
            "low-cut flex_curve at filter_mix=1 must attenuate 300 Hz"
        );

        let mut cut_dry = patch();
        cut_dry.flex_curve = Some(low_cut);
        cut_dry.filter_mix = 0.0;
        let cut_dry_out = render(&source, &cut_dry, 8_192, sr, 1.0);
        assert!(
            cut_dry_out
                .iter()
                .zip(&dry_out)
                .all(|(a, b)| (a - b).abs() < 1e-12),
            "flex_curve at filter_mix=0 must be bypassed"
        );
    }

    #[test]
    fn spectral_morph2_offset_and_flex_curve_bend_shift_preserve_passband_energy() {
        let sr = 48_000.0;
        let source = SpectralSource::analyze(
            8_192,
            sr,
            |i| 0.5 * (TAU * 2_200.0 * i as f64 / sr).sin(),
            MAX_SOURCE_FRAMES,
        )
        .expect("analyze mid-band tone");
        let ifft = FftPlanner::<f64>::new().plan_fft_inverse(FFT_SIZE);

        // 1. morph2_offset opens a closed FilterLpf on warp2 without disturbing FilterHpf on warp1.
        let mut dual_filter = patch();
        dual_filter.warp = SpectralWarp::FilterHpf;
        dual_filter.morph = 0.6; // ~1.28 kHz HPF: passes 2.2 kHz cleanly
        dual_filter.warp2 = SpectralWarp::FilterLpf;
        dual_filter.morph2 = 0.0; // closed at 20 Hz unless opened by morph2_offset
        let render_offset = |m1: f64, m2: f64| {
            let mut voice = SpectralVoice::new();
            let mut out = Vec::with_capacity(8_192);
            for _ in 0..8_192 {
                out.push(voice.render(&source, &dual_filter, 1.0, m1, m2, 0.0, sr, &*ifft));
            }
            rms(&out[2_048..6_144])
        };
        let closed = render_offset(0.0, 0.0);
        let misrouted = render_offset(0.8, 0.0);
        let opened = render_offset(0.0, 0.8); // ~5.1 kHz LPF: passes 2.2 kHz
        assert!(
            opened > closed * 20.0 && opened > 0.1,
            "morph2_offset must open FilterLpf on warp2: closed={closed} opened={opened}"
        );
        assert!(
            opened > misrouted * 100.0,
            "morph2_offset must not push FilterHpf on warp1: misrouted={misrouted} opened={opened}"
        );

        // 2. flex_curve shifts along the log-frequency axis with `bend`:
        // passband sits above ~1.45 kHz at bend=0, so a -9 st bend brings
        // the curve down onto the 1.24..1.34 kHz output band.
        let high_band_curve = super::super::ModInputCurve::from_points(&[
            [0.0, 0.0],
            [0.62, 0.0],
            [0.71, 0.5],
            [0.95, 0.0],
            [1.0, 0.0],
        ])
        .unwrap();
        let mut shifted = patch();
        shifted.low_hz = 1_240.0;
        shifted.high_hz = 1_345.0;
        shifted.filter_mix = 1.0;
        shifted.bend = -9.0; // maps 2.2 kHz source -> ~1.31 kHz output
        shifted.flex_curve = Some(high_band_curve);
        let shifted_out = render(&source, &shifted, 8_192, sr, 1.0);
        let shifted_rms = rms(&shifted_out[2_048..6_144]);
        assert!(
            shifted_rms > 0.05,
            "shifted flex_curve must align with bend-shifted passband, got rms={shifted_rms}"
        );
    }
}
