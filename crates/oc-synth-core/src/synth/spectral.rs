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
use super::{SynthPatch, Waveform};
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

/// A spectral source that prevents an instrument from being prepared.
#[derive(Debug, PartialEq, Eq)]
pub struct SpectralPreparationError {
    /// Oscillator index, in A/B/C order.
    pub slot: usize,
    /// Cause of the failed preparation.
    pub cause: SpectralSourceError,
}

impl std::fmt::Display for SpectralPreparationError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "OpenSynth oscillator {}: {}",
            ['A', 'B', 'C'][self.slot.min(2)],
            self.cause
        )
    }
}

impl std::error::Error for SpectralPreparationError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(&self.cause)
    }
}

#[derive(Clone, Default)]
pub(super) struct PreparedSpectral {
    pub(super) sources: [Option<Arc<SpectralSource>>; 3],
    pub(super) inverse: Option<Arc<dyn Fft<f64>>>,
}

impl PreparedSpectral {
    pub(super) fn prepare(
        patch: &SynthPatch,
        on_error: impl Fn(SpectralPreparationError) -> Result<(), SpectralPreparationError>,
    ) -> Result<Self, SpectralPreparationError> {
        Self::prepare_with_budget(patch, MAX_PATCH_FRAMES, on_error)
    }

    fn prepare_with_budget(
        patch: &SynthPatch,
        mut remaining: usize,
        on_error: impl Fn(SpectralPreparationError) -> Result<(), SpectralPreparationError>,
    ) -> Result<Self, SpectralPreparationError> {
        let mut prepared = Self::default();
        for (slot, waveform) in patch.waveforms().into_iter().enumerate() {
            if waveform != Waveform::Spectral {
                continue;
            }
            let asset = patch.spectral[slot]
                .as_ref()
                .map(|settings| &settings.sample);
            let Some(asset) = asset.filter(|path| !path.as_os_str().is_empty()) else {
                on_error(SpectralPreparationError {
                    slot,
                    cause: SpectralSourceError::MissingSource,
                })?;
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
            match SpectralSource::load_with_budget(asset, &mut remaining) {
                Ok(source) => prepared.sources[slot] = Some(Arc::new(source)),
                Err(cause) => on_error(SpectralPreparationError { slot, cause })?,
            }
        }
        if let Some(slot) = prepared.sources.iter().position(Option::is_some) {
            let inverse = FftPlanner::<f64>::new().plan_fft_inverse(FFT_SIZE);
            if inverse.get_inplace_scratch_len() > SpectralVoice::scratch_capacity() {
                on_error(SpectralPreparationError {
                    slot,
                    cause: SpectralSourceError::InverseScratch,
                })?;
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
    /// Second spectral warp and its 0..=1 amount.
    pub warp2: SpectralWarp,
    pub morph2: f64,
    /// Frequency-axis bend in semitones.
    pub bend: f64,
    /// 0 = free-running phase, 1 = lock to the analysed phase.
    pub phase_lock: f64,
    /// Re-seed the phase accumulator on detected transients.
    pub transients: bool,
    /// Resynthesis band limits; 0 disables the edge.
    pub low_hz: f64,
    pub high_hz: f64,
    pub band_smooth: bool,
    pub seed: u64,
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
        if limit == 0 {
            return Err(SpectralSourceError::BudgetExceeded);
        }
        // The final window may leave a trailing partial hop. Pass the inverse
        // of the frame-count formula to the decoder, before it grows PCM.
        let max_pcm_frames = FFT_SIZE + HOP * limit - 1;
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
        let source = Self::analyze(
            sample.frame_count(),
            f64::from(sample.rate()),
            |frame| {
                let sum: f64 = (0..channels)
                    .map(|ch| f64::from(sample.at(frame, ch)))
                    .sum();
                sum / channels as f64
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
        let frames = pcm_frames.saturating_sub(FFT_SIZE) / HOP + 1;
        if frames > max_frames {
            return Err(SpectralSourceError::BudgetExceeded);
        }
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
        bend_offset: f64,
        sample_rate: f64,
        ifft: &dyn Fft<f64>,
    ) {
        let position = self.playhead.seconds();
        for bin in 0..BINS {
            self.magnitudes[bin] = source.frame_at(position, bin).magnitude;
        }
        let (morph, bend) = (
            (patch.morph + morph_offset).clamp(0.0, 1.0),
            (patch.bend + bend_offset).clamp(-48.0, 48.0),
        );
        apply_warp(
            patch.warp,
            &mut self.magnitudes,
            &mut self.warp_scratch,
            morph,
        );
        let morph2 = patch.morph2.clamp(0.0, 1.0);
        apply_warp(
            patch.warp2,
            &mut self.magnitudes,
            &mut self.warp_scratch,
            morph2,
        );
        // Measured advances are radians per source hop. Bin remapping and
        // phase progression use the same source-to-output frequency ratio.
        let ratio = pitch_ratio * 2f64.powf(bend / 12.0) * source.sample_rate / sample_rate;
        let warp_ratio = frequency_scale(patch.warp, morph) * frequency_scale(patch.warp2, morph2);
        let twist = if patch.warp == SpectralWarp::PhaseTwist {
            morph * 4.0
        } else if patch.warp2 == SpectralWarp::PhaseTwist {
            morph2 * 4.0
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
        self.spectrum.fill(Complex::new(0.0, 0.0));
        for bin in 0..BINS {
            let frequency = bin as f64 * sample_rate / FFT_SIZE as f64;
            let band = band_gain(frequency, patch);
            if band <= 0.0 {
                continue;
            }
            let (source_bin, magnitude) = if ratio < 1.0 {
                let compressed = compressed[bin];
                (compressed.source_bin as f64, compressed.magnitude)
            } else {
                let source_bin = bin as f64 / ratio;
                if !(0.0..(BINS - 1) as f64).contains(&source_bin) {
                    continue;
                }
                let index = source_bin.floor() as usize;
                let fraction = source_bin - index as f64;
                (
                    source_bin,
                    lerp(self.magnitudes[index], self.magnitudes[index + 1], fraction),
                )
            };
            if magnitude == 0.0 {
                continue;
            }
            let magnitude = magnitude * band;
            let (centre_phase, advance) = source.phase_at(position, source_bin / warp_ratio);
            let origin = bin_centre_offset(bin);
            // The accumulator carries the partial phase between hops; snapping
            // it back to the absolute analysis phase every block cancels the
            // advance when the playhead is frozen. Lock only on the first block
            // (or on a transient), then track the instantaneous frequency.
            if self.first_block {
                self.phase[bin] = patch.phase_lock.clamp(0.0, 1.0) * wrap_pi(centre_phase) - origin;
            } else {
                self.phase[bin] += advance * ratio * warp_ratio;
            }
            if transient {
                self.phase[bin] = centre_phase - origin;
            }
            let twist_phase = twist * (bin as f64 / BINS as f64).powi(2) * TAU;
            let phase = self.phase[bin] + twist_phase;
            self.spectrum[bin] = Complex::new(magnitude * phase.cos(), magnitude * phase.sin());
            if bin > 0 && bin < FFT_SIZE / 2 {
                self.spectrum[FFT_SIZE - bin] = self.spectrum[bin].conj();
            }
        }
        self.first_block = false;
        ifft.process_with_scratch(&mut self.spectrum, &mut self.scratch);
        let write = self.write;
        // The inverse FFT is unnormalised and the two sqrt-Hann windows give a
        // Hann sum of 2 at 75% overlap, so scale by 1/(2 * FFT_SIZE).
        let normalization = 0.5 / FFT_SIZE as f64;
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
) {
    if morph <= 0.0 || warp == SpectralWarp::Off || warp == SpectralWarp::PhaseTwist {
        return;
    }
    scratch.copy_from_slice(magnitudes);
    match warp {
        SpectralWarp::Off | SpectralWarp::PhaseTwist => {}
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
            root_note: 60.0,
            position: 0.0,
            loop_start: 0.0,
            loop_end: 0.0,
            ping_pong: false,
            scan_rate: 0.0,
            pitch_track: true,
            warp: SpectralWarp::Off,
            morph: 0.0,
            warp2: SpectralWarp::Off,
            morph2: 0.0,
            bend: 0.0,
            phase_lock: 1.0,
            transients: false,
            low_hz: 0.0,
            high_hz: 0.0,
            band_smooth: false,
            seed: 1,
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
            out.push(voice.render(source, patch, pitch_ratio, 0.0, 0.0, rate, &*ifft));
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
            reused.render(&source, &patch, 1.0, 0.0, 0.0, 48_000.0, &*ifft);
        }
        reused.reset();
        let mut fresh = SpectralVoice::new();
        let mut reused_out = Vec::with_capacity(8_192);
        let mut fresh_out = Vec::with_capacity(8_192);
        for _ in 0..8_192 {
            reused_out.push(reused.render(&source, &patch, 1.0, 0.0, 0.0, 48_000.0, &*ifft));
            fresh_out.push(fresh.render(&source, &patch, 1.0, 0.0, 0.0, 48_000.0, &*ifft));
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
        let error = PreparedSpectral::prepare_with_budget(&synth_patch, 2, Err)
            .err()
            .unwrap();
        assert_eq!(
            error,
            SpectralPreparationError {
                slot: 2,
                cause: SpectralSourceError::BudgetExceeded
            }
        );
        synth_patch.spectral[2] = None;
        let error = super::super::OpenSynth::try_new_with_tempo(synth_patch, 120.0)
            .err()
            .unwrap();
        assert_eq!(
            error,
            SpectralPreparationError {
                slot: 2,
                cause: SpectralSourceError::MissingSource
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
}
