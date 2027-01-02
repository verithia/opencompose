//! Offline audio analysis and A/B comparison.
//!
//! Metric definitions follow `scripts/wav_compare.py` so an agent can
//! reproduce the A/B numbers without a Python dependency: octave band energy,
//! 64-band log-mel distance, BS.1770-4 integrated loudness and the heuristic
//! headline score. Analysis is pure computation on decoded samples.

/// Beat-evidence helpers used by analysis.
pub mod beat_evidence;
mod body_fft;
mod comparison_budget;
mod comparison_inputs;
mod export;
/// Typed support for offline audio measurements.
pub mod measurement_validity;
#[cfg(test)]
mod native_evidence_tests;
mod project_clock_lag;
pub mod stereo_evidence;
use body_fft::BodyFft;
use comparison_budget::{
    ComparisonShape, check_comparison_input, check_listening_pair_budget, comparison_plan,
    dtw_band_seconds, dtw_layout,
};
pub use comparison_inputs::{
    ComparisonInput, ComparisonMode, ComparisonPair, ComparisonWindow, OpenedComparisonSource,
    ProjectClockWav, check_project_clock_comparison_budget, measure_project_clock_window,
    read_comparison_pair, read_comparison_pair_cancellable, read_open_listening_pair_cancellable,
    read_project_clock_pair_cancellable,
};
pub use export::measure_export;
use measurement_validity::*;

use std::path::Path;

use rustfft::FftPlanner;
use rustfft::num_complex::Complex;
use serde::{Deserialize, Serialize};

const NEG_INF_DB: f64 = -120.0;
const MEL_BANDS: usize = 64;
const LOG_MEL_ABSOLUTE_FLOOR: f64 = 1e-30;
const LOG_MEL_ABSOLUTE_FLOOR_DB: f64 = -300.0;
const MEL_FMIN: f64 = 30.0;
const MEL_FMAX: f64 = 16_000.0;
const OCTAVE_CENTERS: [f64; 10] = [
    31.5, 63.0, 125.0, 250.0, 500.0, 1000.0, 2000.0, 4000.0, 8000.0, 16_000.0,
];
const THIRD_OCTAVE_CENTERS: [f64; 30] = [
    25.0, 31.5, 40.0, 50.0, 63.0, 80.0, 100.0, 125.0, 160.0, 200.0, 250.0, 315.0, 400.0, 500.0,
    630.0, 800.0, 1000.0, 1250.0, 1600.0, 2000.0, 2500.0, 3150.0, 4000.0, 5000.0, 6300.0, 8000.0,
    10_000.0, 12_500.0, 16_000.0, 20_000.0,
];
const SHAPE_N_FFT: usize = 2048;
const SHAPE_HOP: usize = 512;
const MFCC_BANDS: usize = 64;
const MFCC_COEFFICIENTS: usize = 13;
const MFCC_DCT_OUT: usize = 20;
const LSD_FLOOR: f64 = 1e-12;
const SPECTRAL_SCALE_DB: f64 = 12.0;
const LEVEL_SCALE_LU: f64 = 6.0;
const BODY_SCALE_DB: f64 = 4.0;
const TILT_SCALE_DB: f64 = 10.0;
const CREST_SCALE_DB: f64 = 6.0;
const FLUX_SCALE_DB: f64 = 6.0;
const HARMONIC_SCALE_DB: f64 = 6.0;
const MFCC_SCALE: f64 = 0.10;
const THIRD_OCTAVE_SCALE_DB: f64 = 6.0;
const LSD_SCALE_DB: f64 = 12.0;
const ONSET_SCALE_DB: f64 = 6.0;
const DENSITY_SCALE_DB: f64 = 6.0;
/// Events/s from fewer than this many detected attacks is not a density estimate.
const DENSITY_MIN_EVENTS: usize = 5;
/// v1.2.0 weights scaled by 0.78; the five v1.3.0 terms add the released 0.22.
const SCORE_WEIGHTS: [f64; 12] = [
    0.2800, 0.1270, 0.1010, 0.0940, 0.0780, 0.0540, 0.0460, 0.0600, 0.0500, 0.0450, 0.0400, 0.0250,
];
const PREVIOUS_SCORE_WEIGHTS: [f64; 7] = [0.3575, 0.1625, 0.13, 0.12, 0.10, 0.07, 0.06];
const LEGACY_SCORE_WEIGHTS: [f64; 3] = [0.55, 0.25, 0.20];
const ALIGN_FFT: usize = 2048;
const ALIGN_HOP: usize = 512;
const ALIGN_BANDS: usize = 40;
const BODY_LOW_HZ: (f64, f64) = (20.0, 120.0);
const BODY_MID_HZ: (f64, f64) = (120.0, 2000.0);
const TILT_LOW_CENTERS: [f64; 4] = [63.0, 125.0, 250.0, 500.0];
const TILT_HIGH_CENTERS: [f64; 3] = [4000.0, 8000.0, 16_000.0];
const HARMONIC_COUNT: usize = 8;
const HARMONIC_F0_RANGE: (f64, f64) = (20.0, 300.0);
const HARMONIC_N_FFT: usize = 8192;
const HARMONIC_HOP: usize = 2048;
const HARMONIC_MIN_FRAMES: usize = 5;
const HARMONIC_FLOOR_DB: f64 = -60.0;
const SILENCE_DBFS: f64 = -60.0;
const SILENCE_WINDOW_S: f64 = 0.02;
const SILENCE_HOP_S: f64 = 0.01;
const MIN_SILENCE_S: f64 = 0.1;
const MIN_SECTION_S: f64 = 0.05;
const TOP_SPECTRAL_PEAKS: usize = 8;
const OCTAVE_N_FFT: usize = 16_384;
const OCTAVE_HOP: usize = 8_192;
const FLUX_N_FFT: usize = 1_024;
const FLUX_HOP: usize = 240;
const DETECTOR_MIN_FLUX: usize = 3;
const TRANSIENT_MIN_FLUX: usize = 4;
const THIRD_OCTAVE_MIN_BANDS: usize = 2;
const BAND_RELATIVE_GATE_DB: f64 = 60.0;
const DTW_N_FFT: usize = 2048;
const DTW_HOP: usize = 1024;
const DTW_MEL_BANDS: usize = 40;
const DTW_MEL_FMIN: f64 = 30.0;
const DTW_MEL_FMAX: f64 = 16_000.0;
const DTW_MFCC_COUNT: usize = 14;
const PITCH_FRAME: usize = 8192;
const PITCH_HOP_S: f64 = 0.05;
const PITCH_CLARITY_GATE: f64 = 0.5;
const PITCH_MIN_COMPARED_FRAMES: usize = 10;
const PITCH_MEDIAN_CLARITY_GATE: f64 = 0.6;
const PITCH_MAX_MEDIAN_CENTS: f64 = 1200.0;

fn db(amplitude: f64) -> f64 {
    (20.0 * amplitude.max(1e-12).log10()).max(NEG_INF_DB)
}

fn power_db(power: f64) -> f64 {
    (10.0 * power.max(1e-12).log10()).max(NEG_INF_DB)
}

// ============================================================================
// Decoded audio
// ============================================================================

/// Deinterleaved f64 samples at a single sample rate.
#[derive(Debug, Clone)]
pub struct AudioBuffer {
    pub sample_rate: u32,
    pub channels: Vec<Vec<f64>>,
}

impl AudioBuffer {
    /// Frame count from the first channel.
    pub fn frames(&self) -> usize {
        self.channels.first().map_or(0, Vec::len)
    }

    /// Number of channels.
    pub fn channel_count(&self) -> usize {
        self.channels.len()
    }

    /// Duration in seconds.
    pub fn duration_s(&self) -> f64 {
        self.frames() as f64 / f64::from(self.sample_rate)
    }

    /// Sum channels into a mono buffer.
    pub fn mono(&self) -> Vec<f64> {
        let frames = self.frames();
        let mut mono = vec![0.0; frames];
        if self.channels.is_empty() {
            return mono;
        }
        for channel in &self.channels {
            for (out, value) in mono.iter_mut().zip(channel) {
                *out += value;
            }
        }
        let scale = 1.0 / self.channels.len() as f64;
        for value in &mut mono {
            *value *= scale;
        }
        mono
    }
}

/// Resolve a complete passage at a source's native rate. Round duration
/// separately so different starts at the same rate still yield equal lengths.
pub fn source_window_frames(
    sample_rate: u32,
    available: usize,
    start: f64,
    duration: f64,
) -> Result<std::ops::Range<usize>, String> {
    if sample_rate == 0
        || !start.is_finite()
        || start < 0.0
        || !duration.is_finite()
        || duration <= 0.0
    {
        return Err("Audio passage needs a finite nonnegative start and positive duration".into());
    }
    let rate = f64::from(sample_rate);
    let first = (start * rate).round() as usize;
    let count = (duration * rate).round() as usize;
    if count == 0 || count > 30 * 192_000 {
        return Err("Audio passage is too short or exceeds the sample budget".into());
    }
    let end = first.saturating_add(count);
    if first >= available || end > available {
        return Err(format!(
            "Audio passage exceeds the source duration of {:.6} s",
            available as f64 / rate
        ));
    }
    Ok(first..end)
}

/// A caller's stop signal for offline comparison input and analysis.
#[derive(Clone, Copy, Default)]
pub struct ComparisonCancellation<'a> {
    cancelled: Option<&'a dyn Fn() -> bool>,
    message: &'static str,
}

impl<'a> ComparisonCancellation<'a> {
    pub fn new(cancelled: &'a dyn Fn() -> bool) -> Self {
        Self::with_message(cancelled, "Audio comparison cancelled")
    }

    fn with_message(cancelled: &'a dyn Fn() -> bool, message: &'static str) -> Self {
        Self {
            cancelled: Some(cancelled),
            message,
        }
    }

    pub fn check(self) -> Result<(), &'static str> {
        if self.cancelled.is_some_and(|cancelled| cancelled()) {
            return Err(self.message);
        }
        Ok(())
    }
}

/// Read a PCM/IEEE-float RIFF/WAVE file into normalized f64 samples.
pub fn read_wav(path: impl AsRef<Path>) -> Result<AudioBuffer, String> {
    read_wav_selection(path.as_ref(), None, 0).map(|(buffer, _)| buffer)
}

/// Seek directly to a passage, preserving the WAV's sample rate and channels.
/// Also returns the actual source start after rounding to a frame.
pub fn read_wav_window(
    path: impl AsRef<Path>,
    start: f64,
    duration: f64,
) -> Result<(AudioBuffer, f64), String> {
    read_wav_window_with_lead(path, start, duration, 0)
}

/// Read the same passage with up to `lead_frames` of preceding context.
pub fn read_wav_window_with_lead(
    path: impl AsRef<Path>,
    start: f64,
    duration: f64,
    lead_frames: usize,
) -> Result<(AudioBuffer, f64), String> {
    read_wav_selection(path.as_ref(), Some((start, duration)), lead_frames)
}

fn read_wav_selection(
    path: &Path,
    window: Option<(f64, f64)>,
    lead_frames: usize,
) -> Result<(AudioBuffer, f64), String> {
    let mut reader =
        crate::wav::open_reader(path).map_err(|error| format!("{}: {error}", path.display()))?;
    let spec = reader.spec();
    if spec.channels == 0 || spec.sample_rate == 0 {
        return Err(format!(
            "{}: invalid channel count or sample rate",
            path.display()
        ));
    }
    let channels = usize::from(spec.channels);
    let window = window
        .map(|(start, duration)| {
            source_window_frames(
                spec.sample_rate,
                reader.duration() as usize,
                start,
                duration,
            )
        })
        .transpose()?
        .map(|range| range.start.saturating_sub(lead_frames)..range.end);
    if window.is_some() && channels > 2 {
        return Err("only mono and stereo files are supported".into());
    }
    let frames = window.unwrap_or(0..reader.duration() as usize);
    decode_wav_frames(
        path,
        &mut reader,
        frames,
        0,
        ComparisonCancellation::default(),
    )
}

fn decode_wav_frames<R: std::io::Read + std::io::Seek>(
    path: &Path,
    reader: &mut hound::WavReader<R>,
    frames: std::ops::Range<usize>,
    capacity: usize,
    cancel: ComparisonCancellation<'_>,
) -> Result<(AudioBuffer, f64), String> {
    cancel.check()?;
    let spec = reader.spec();
    let start_s = frames.start as f64 / f64::from(spec.sample_rate);
    let mut deinterleaved: Vec<_> = (0..spec.channels)
        .map(|_| Vec::with_capacity(capacity))
        .collect();
    visit_wav_samples_cancellable(path, reader, frames, cancel, |channel, sample| {
        deinterleaved[channel].push(sample);
    })?;
    Ok((
        AudioBuffer {
            sample_rate: spec.sample_rate,
            channels: deinterleaved,
        },
        start_s,
    ))
}

struct PreparedComparisonWav<'a, R> {
    path: &'a Path,
    reader: hound::WavReader<R>,
    frames: std::ops::Range<usize>,
    shape: ComparisonShape,
}

impl<R: std::io::Read + std::io::Seek> PreparedComparisonWav<'_, R> {
    fn shape(&self) -> ComparisonShape {
        self.shape
    }

    fn decode(self) -> Result<(AudioBuffer, f64), String> {
        self.decode_cancellable(ComparisonCancellation::default())
    }

    fn decode_cancellable(
        mut self,
        cancel: ComparisonCancellation<'_>,
    ) -> Result<(AudioBuffer, f64), String> {
        decode_wav_frames(
            self.path,
            &mut self.reader,
            self.frames,
            self.shape.frames,
            cancel,
        )
    }
}

fn prepare_comparison_wav(
    path: &Path,
    window: Option<(f64, f64)>,
) -> Result<PreparedComparisonWav<'_, impl std::io::Read + std::io::Seek>, String> {
    let reader =
        crate::wav::open_reader(path).map_err(|error| format!("{}: {error}", path.display()))?;
    prepare_comparison_wav_reader(path, reader, window)
}

fn prepare_comparison_wav_reader<'a, R: std::io::Read + std::io::Seek>(
    path: &'a Path,
    reader: hound::WavReader<R>,
    window: Option<(f64, f64)>,
) -> Result<PreparedComparisonWav<'a, R>, String> {
    let spec = reader.spec();
    let available = reader.duration() as usize;
    let frames = match window {
        Some((start, duration)) => {
            source_window_frames(spec.sample_rate, available, start, duration)?
        }
        None => 0..available,
    };
    prepare_comparison_wav_frames(path, reader, frames)
}

fn prepare_comparison_wav_frames<'a, R: std::io::Read + std::io::Seek>(
    path: &'a Path,
    reader: hound::WavReader<R>,
    frames: std::ops::Range<usize>,
) -> Result<PreparedComparisonWav<'a, R>, String> {
    if frames.end > reader.duration() as usize {
        return Err("The requested frame range is outside the WAV".into());
    }
    let spec = reader.spec();
    let shape = ComparisonShape {
        sample_rate: spec.sample_rate,
        channels: usize::from(spec.channels),
        frames: frames.len(),
    };
    check_comparison_input(shape)?;
    Ok(PreparedComparisonWav {
        path,
        reader,
        frames,
        shape,
    })
}

/// Visit normalized interleaved samples from one validated frame range.
/// Each consumer owns its rounding, channel policy and handling of the file end.
pub(crate) fn visit_wav_samples<R: std::io::Read + std::io::Seek>(
    path: &Path,
    reader: &mut hound::WavReader<R>,
    frames: std::ops::Range<usize>,
    consume: impl FnMut(usize, f64),
) -> Result<(), String> {
    visit_wav_samples_cancellable(
        path,
        reader,
        frames,
        ComparisonCancellation::default(),
        consume,
    )
}

fn visit_wav_samples_cancellable<R: std::io::Read + std::io::Seek>(
    path: &Path,
    reader: &mut hound::WavReader<R>,
    frames: std::ops::Range<usize>,
    cancel: ComparisonCancellation<'_>,
    mut consume: impl FnMut(usize, f64),
) -> Result<(), String> {
    if frames.is_empty() {
        return Ok(());
    }
    let spec = reader.spec();
    let channels = usize::from(spec.channels);
    if frames.end > reader.duration() as usize || channels == 0 {
        return Err("Invalid WAV frame range".into());
    }
    if frames.start != 0 {
        reader
            .seek(frames.start as u32)
            .map_err(|e| e.to_string())?;
    }
    let limit = frames
        .len()
        .checked_mul(channels)
        .ok_or("WAV sample count overflow")?;
    let mut count = 0usize;
    let mut emit = |sample| {
        consume(count % channels, sample);
        count += 1;
    };
    match spec.sample_format {
        hound::SampleFormat::Float => {
            for (index, sample) in reader.samples::<f32>().take(limit).enumerate() {
                if index.is_multiple_of(4_096) {
                    cancel.check()?;
                }
                let value = sample.map_err(|error| error.to_string())?;
                if !value.is_finite() {
                    return Err(format!("{}: non-finite sample", path.display()));
                }
                emit(f64::from(value));
            }
        }
        hound::SampleFormat::Int => {
            let magnitude = spec
                .bits_per_sample
                .checked_sub(1)
                .and_then(|shift| 1_u64.checked_shl(u32::from(shift)))
                .ok_or_else(|| format!("{}: invalid WAV sample width", path.display()))?;
            let scale = 1.0 / magnitude as f64;
            for (index, sample) in reader.samples::<i32>().take(limit).enumerate() {
                if index.is_multiple_of(4_096) {
                    cancel.check()?;
                }
                let value = sample.map_err(|error| error.to_string())?;
                emit(f64::from(value) * scale);
            }
        }
    }
    cancel.check()?;
    if count != limit {
        return Err("Audio source ended before the requested passage was read".into());
    }
    Ok(())
}

// ============================================================================
// Spectral primitives
// ============================================================================

fn complete_frames(samples: usize, window: usize, hop: usize) -> usize {
    samples
        .checked_sub(window)
        .map_or(0, |frames| 1 + frames / hop)
}

fn hann_window(n_fft: usize) -> Vec<f64> {
    if n_fft <= 1 {
        return vec![1.0];
    }
    let scale = 2.0 * std::f64::consts::PI / (n_fft - 1) as f64;
    (0..n_fft)
        .map(|index| 0.5 - 0.5 * (scale * index as f64).cos())
        .collect()
}

/// The offline spectra share the taper and mean-square normalization.
struct WindowSpectrum {
    window: Vec<f64>,
    window_energy: f64,
    fft: std::sync::Arc<dyn rustfft::Fft<f64>>,
    fft_scratch: Vec<Complex<f64>>,
}

impl WindowSpectrum {
    fn new(n_fft: usize) -> Self {
        let window = hann_window(n_fft);
        let window_energy = window.iter().map(|value| value * value).sum::<f64>();
        let fft = FftPlanner::<f64>::new().plan_fft_forward(n_fft);
        let fft_scratch = vec![Complex::default(); fft.get_inplace_scratch_len()];
        Self {
            window,
            window_energy,
            fft,
            fft_scratch,
        }
    }

    fn transform(&mut self, samples: &[f64], output: &mut [Complex<f64>]) {
        for ((value, &sample), &weight) in output.iter_mut().zip(samples).zip(&self.window) {
            *value = Complex::new(sample * weight, 0.0);
        }
        self.fft.process_with_scratch(output, &mut self.fft_scratch);
    }

    fn normalization(&self, channels: usize) -> f64 {
        1.0 / (self.window_energy * self.window.len() as f64 * channels as f64)
    }

    fn one_sided_weight(&self, bin: usize) -> f64 {
        if bin == 0 || bin == self.window.len() / 2 {
            1.0
        } else {
            2.0
        }
    }
}

struct FramePower {
    n_fft: usize,
    hop: usize,
    spectrum: WindowSpectrum,
    scratch: Vec<Complex<f64>>,
    power: Vec<f64>,
}

impl FramePower {
    fn new(n_fft: usize, hop: usize) -> Self {
        Self {
            n_fft,
            hop,
            spectrum: WindowSpectrum::new(n_fft),
            scratch: vec![Complex::default(); n_fft],
            power: vec![0.0; n_fft / 2 + 1],
        }
    }

    fn frames(&self, buffer: &AudioBuffer) -> usize {
        complete_frames(buffer.frames(), self.n_fft, self.hop)
    }

    /// Mean-square-scaled power spectrum of one frame, averaged over channels.
    fn power(&mut self, buffer: &AudioBuffer, frame: usize) -> &[f64] {
        self.power.fill(0.0);
        let offset = frame * self.hop;
        for channel in &buffer.channels {
            self.spectrum
                .transform(&channel[offset..offset + self.n_fft], &mut self.scratch);
            for (bin, slot) in self.power.iter_mut().enumerate() {
                *slot += self.scratch[bin].norm_sqr() * self.spectrum.one_sided_weight(bin);
            }
        }
        let scale = self.spectrum.normalization(buffer.channel_count().max(1));
        for value in &mut self.power {
            *value *= scale;
        }
        &self.power
    }
}

fn hz_to_mel(hz: f64) -> f64 {
    2595.0 * (1.0 + hz / 700.0).log10()
}

fn mel_to_hz(mel: f64) -> f64 {
    700.0 * (10.0_f64.powf(mel / 2595.0) - 1.0)
}

fn mel_filterbank(
    sample_rate: u32,
    n_fft: usize,
    n_mels: usize,
    fmin: f64,
    fmax: f64,
) -> Vec<Vec<f64>> {
    let bins = n_fft / 2 + 1;
    let freqs: Vec<f64> = (0..bins)
        .map(|bin| bin as f64 * f64::from(sample_rate) / n_fft as f64)
        .collect();
    let low = hz_to_mel(fmin);
    let high = hz_to_mel(fmax.min(f64::from(sample_rate) / 2.0));
    let points: Vec<f64> = (0..=n_mels + 1)
        .map(|index| {
            let position = index as f64 / (n_mels + 1) as f64;
            mel_to_hz(low + (high - low) * position)
        })
        .collect();
    let mut filters = vec![vec![0.0; bins]; n_mels];
    for (band, filter) in filters.iter_mut().enumerate() {
        let (left, center, right) = (points[band], points[band + 1], points[band + 2]);
        let width = (right - left).max(1e-9);
        for (bin, value) in filter.iter_mut().enumerate() {
            let rising = (freqs[bin] - left) / (center - left).max(1e-9);
            let falling = (right - freqs[bin]) / (right - center).max(1e-9);
            *value = rising.min(falling).max(0.0) * 2.0 / width;
        }
    }
    filters
}

/// Log-mel spectrogram, one row of `n_mels` values per STFT frame.
fn log_mel_spectrogram(
    buffer: &AudioBuffer,
    n_fft: usize,
    hop: usize,
    n_mels: usize,
    fmin: f64,
    fmax: f64,
    cancel: ComparisonCancellation<'_>,
) -> Result<Vec<Vec<f64>>, &'static str> {
    let mut analyzer = FramePower::new(n_fft, hop);
    let frames = analyzer.frames(buffer);
    let filters = mel_filterbank(buffer.sample_rate, n_fft, n_mels, fmin, fmax);
    // Mel triangles overlap by at most two filters per bin, so accumulate the
    // sparse weights instead of scanning all bins for every band.
    let mut bin_weights: Vec<Vec<(usize, f64)>> = vec![Vec::new(); n_fft / 2 + 1];
    for (band, filter) in filters.iter().enumerate() {
        for (bin, &weight) in filter.iter().enumerate() {
            if weight > 0.0 {
                bin_weights[bin].push((band, weight));
            }
        }
    }
    let mut rows = Vec::with_capacity(frames);
    for frame in 0..frames {
        cancel.check()?;
        let power = analyzer.power(buffer, frame);
        let mut row = vec![0.0; n_mels];
        for (bin, weights) in bin_weights.iter().enumerate() {
            for &(band, weight) in weights {
                row[band] += weight * power[bin];
            }
        }
        for value in &mut row {
            // Keep the relative 80 dB floor authoritative; an absolute -120 dB
            // floor here would bind 33 dB earlier than compare.py's scaling.
            *value = 10.0 * value.max(LOG_MEL_ABSOLUTE_FLOOR).log10();
        }
        rows.push(row);
    }
    Ok(rows)
}

fn band_edges(center: f64, factor: f64) -> [f64; 2] {
    [center / factor, center * factor]
}

#[cfg(test)]
fn octave_energies(buffer: &AudioBuffer) -> Vec<f64> {
    octave_measurements(buffer, OCTAVE_N_FFT).0
}

fn octave_measurements(
    buffer: &AudioBuffer,
    n_fft: usize,
) -> (Vec<f64>, BandAnalysis<BandReading>) {
    let factor = std::f64::consts::SQRT_2;
    let edges = OCTAVE_CENTERS.map(|center| band_edges(center, factor));
    let window = Window::fft(buffer.sample_rate, buffer.frames(), n_fft, n_fft / 2);
    let powers = band_powers(buffer, &edges, window, ComparisonCancellation::default())
        .expect("the default octave analysis does not stop");
    let energies: Vec<_> = powers.into_iter().map(power_db).collect();
    let bands = band_readings(
        &OCTAVE_CENTERS,
        &edges,
        &energies,
        window,
        f64::from(buffer.sample_rate) * 0.5,
    );
    (energies, BandAnalysis::single(window, bands))
}

fn band_readings(
    centers: &[f64],
    edges: &[[f64; 2]],
    energies: &[f64],
    window: Window,
    ceiling_hz: f64,
) -> Vec<BandReading> {
    centers
        .iter()
        .zip(edges)
        .zip(energies)
        .map(|((&center_hz, &edges), &energy)| {
            let coverage = BandCoverage::new(edges, window, ceiling_hz);
            BandReading {
                center_hz,
                coverage,
                reading: coverage.reading(window, energy, NEG_INF_DB),
            }
        })
        .collect()
}

/// Energy change from the stereo channel mean to an uncompensated mono fold.
#[derive(Debug, Serialize)]
pub struct MonoFoldOctave {
    pub center_hz: f64,
    pub stereo_dbfs: f64,
    pub mono_dbfs: f64,
    /// Undefined when the stereo band is already at the measurement floor.
    pub loss_db: Option<f64>,
    /// The actual loss can be larger when the mono level reaches the floor.
    pub mono_at_floor: bool,
}

#[derive(Debug, Serialize)]
/// Octave-band mono-fold loss per band and the gate floor.
pub struct MonoFoldReport {
    pub resolution_hz: f64,
    pub floor_dbfs: f64,
    pub bands: Vec<MonoFoldOctave>,
    pub measurement_validity: SingleMeasurementValidity,
}

/// Mono-fold octave band report for a stereo buffer.
pub fn mono_fold_octaves(buffer: &AudioBuffer) -> Result<MonoFoldReport, String> {
    if buffer.channel_count() != 2 {
        return Err("Mono fold analysis needs two source channels".into());
    }
    let frames = buffer.frames().min(OCTAVE_N_FFT);
    if frames < 2 || buffer.sample_rate == 0 || buffer.duration_s() < 0.5 {
        return Err("Mono fold analysis needs at least half a second of stereo audio".into());
    }
    let n_fft = 1 << frames.ilog2();
    let mono = AudioBuffer {
        sample_rate: buffer.sample_rate,
        channels: vec![buffer.mono()],
    };
    let resolution_hz = f64::from(buffer.sample_rate) / n_fft as f64;
    let (stereo_db, stereo_support) = octave_measurements(buffer, n_fft);
    let (mono_db, mono_support) = octave_measurements(&mono, n_fft);
    let bands = OCTAVE_CENTERS
        .into_iter()
        .zip(stereo_db.into_iter().zip(mono_db))
        .filter(|(center, _)| {
            let [low, high] = band_edges(*center, std::f64::consts::SQRT_2);
            low >= resolution_hz && high <= f64::from(buffer.sample_rate) * 0.5
        })
        .map(|(center_hz, (stereo_dbfs, mono_dbfs))| MonoFoldOctave {
            center_hz,
            stereo_dbfs,
            mono_dbfs,
            loss_db: (stereo_dbfs > NEG_INF_DB).then_some((stereo_dbfs - mono_dbfs).max(0.0)),
            mono_at_floor: mono_dbfs <= NEG_INF_DB,
        })
        .collect();
    let fold_bands = stereo_support
        .bands
        .into_iter()
        .zip(mono_support.bands)
        .map(|(stereo, mono)| {
            let mut row = BandDelta::paired(stereo, mono);
            row.delta = Scalar::delta(&row.candidate, &row.reference);
            if let Some(loss) = row.delta.value() {
                row.delta = Scalar::exact(loss.max(0.0));
            }
            row
        })
        .collect();
    Ok(MonoFoldReport {
        resolution_hz,
        floor_dbfs: NEG_INF_DB,
        bands,
        measurement_validity: SingleMeasurementValidity::new(
            buffer,
            SingleMetrics {
                mono_fold: Some(BandAnalysis::paired(
                    stereo_support.support.window,
                    fold_bands,
                )),
                ..SingleMetrics::default()
            },
        ),
    })
}

/// Mean STFT power per band, normalized to mean square.
fn band_powers(
    buffer: &AudioBuffer,
    edges: &[[f64; 2]],
    window: Window,
    cancel: ComparisonCancellation<'_>,
) -> Result<Vec<f64>, &'static str> {
    let mut totals = vec![0.0; edges.len()];
    let frames = window.analysis_frame_count;
    if frames == 0 {
        return Ok(totals);
    }
    let n_fft = window.window_frames;
    let mut analyzer = FramePower::new(n_fft, window.hop_frames);
    let ranges: Vec<_> = edges
        .iter()
        .map(|&edges| {
            band_bins(
                edges,
                window.resolution_hz.unwrap_or_default(),
                n_fft / 2 + 1,
            )
        })
        .collect();
    for frame in 0..frames {
        cancel.check()?;
        let power = analyzer.power(buffer, frame);
        for (total, range) in totals.iter_mut().zip(&ranges) {
            *total += power[range.clone()].iter().sum::<f64>();
        }
    }
    for total in &mut totals {
        *total /= frames as f64;
    }
    Ok(totals)
}

fn band_table(
    reference: &AudioBuffer,
    candidate: &AudioBuffer,
    centers: &[f64],
    factor: f64,
    ceiling_hz: [f64; 2],
    cancel: ComparisonCancellation<'_>,
) -> Result<(BandTable, BandAnalysis<BandDelta>), &'static str> {
    let window = Window::fft(
        reference.sample_rate,
        reference.frames(),
        OCTAVE_N_FFT,
        OCTAVE_HOP,
    );
    let edges: Vec<_> = centers
        .iter()
        .map(|&center| band_edges(center, factor))
        .collect();
    // The historical comparison scale is mean square times FFT size.
    let energies = |buffer| {
        Ok::<Vec<f64>, &'static str>(
            band_powers(buffer, &edges, window, cancel)?
                .into_iter()
                .map(|power| power_db(power * OCTAVE_N_FFT as f64))
                .collect(),
        )
    };
    let reference_db = energies(reference)?;
    let candidate_db = energies(candidate)?;
    let delta_db = candidate_db
        .iter()
        .zip(&reference_db)
        .map(|(candidate, reference)| candidate - reference)
        .collect();
    let ref_bands = band_readings(centers, &edges, &reference_db, window, ceiling_hz[0]);
    let cand_bands = band_readings(centers, &edges, &candidate_db, window, ceiling_hz[1]);
    let support = BandAnalysis::paired(
        window,
        ref_bands
            .into_iter()
            .zip(cand_bands)
            .map(|(reference, candidate)| BandDelta::paired(reference, candidate))
            .collect(),
    );
    Ok((
        BandTable {
            centers_hz: centers.to_vec(),
            reference_db,
            candidate_db,
            delta_db,
        },
        support,
    ))
}

fn third_octave_table(
    reference: &AudioBuffer,
    candidate: &AudioBuffer,
    ceiling_hz: [f64; 2],
    cancel: ComparisonCancellation<'_>,
) -> Result<(BandTable, BandAnalysis<BandDelta>), &'static str> {
    band_table(
        reference,
        candidate,
        &THIRD_OCTAVE_CENTERS,
        2.0_f64.powf(1.0 / 6.0),
        ceiling_hz,
        cancel,
    )
}

/// RMS third-octave delta over bands within 60 dB of the loudest band. The
/// level-matched value removes the median band delta so gain does not read as
/// spectral shape; the score uses that one.
fn third_octave_rms(
    third: &BandTable,
    support: Option<&[BandDelta]>,
) -> (Option<f64>, Option<f64>, usize) {
    let bands = third
        .delta_db
        .iter()
        .zip(&third.reference_db)
        .zip(&third.candidate_db)
        .enumerate()
        .filter(|(index, _)| support.is_none_or(|bands| bands[*index].delta.measurement.valid));
    let peak = bands
        .clone()
        .map(|(_, ((_, &reference), &candidate))| reference.max(candidate))
        .fold(f64::NEG_INFINITY, f64::max);
    let usable: Vec<f64> = bands
        .filter_map(|(_, ((&delta, &reference), &candidate))| {
            (reference.max(candidate) >= peak - BAND_RELATIVE_GATE_DB).then_some(delta)
        })
        .collect();
    let minimum = if support.is_some() {
        THIRD_OCTAVE_MIN_BANDS
    } else {
        1
    };
    if usable.len() < minimum {
        return (None, None, usable.len());
    }
    let raw = (usable.iter().map(|value| value * value).sum::<f64>() / usable.len() as f64).sqrt();
    let middle = median(&usable);
    let matched = (usable
        .iter()
        .map(|value| (value - middle) * (value - middle))
        .sum::<f64>()
        / usable.len() as f64)
        .sqrt();
    (Some(raw), Some(matched), usable.len())
}

fn mel_log_rows(
    analyzer: &mut FramePower,
    buffer: &AudioBuffer,
    bin_weights: &[Vec<(usize, f64)>],
    bands: usize,
    scale: f64,
    floor: f64,
    cancel: ComparisonCancellation<'_>,
) -> Result<Vec<Vec<f64>>, &'static str> {
    let frames = analyzer.frames(buffer);
    let mut rows = Vec::with_capacity(frames);
    for frame in 0..frames {
        cancel.check()?;
        let power = analyzer.power(buffer, frame);
        let mut row = vec![0.0; bands];
        for (bin, weights) in bin_weights.iter().enumerate() {
            for &(band, weight) in weights {
                row[band] += weight * power[bin];
            }
        }
        for value in &mut row {
            *value = 10.0 * (*value * scale).max(floor).log10();
        }
        rows.push(row);
    }
    Ok(rows)
}

fn mfcc_metrics(
    reference: &AudioBuffer,
    candidate: &AudioBuffer,
    bandwidth_reason: Option<Reason>,
    cancel: ComparisonCancellation<'_>,
) -> Result<(MfccMetrics, MfccValidity), &'static str> {
    let mut ref_analyzer = FramePower::new(SHAPE_N_FFT, SHAPE_HOP);
    let mut cand_analyzer = FramePower::new(SHAPE_N_FFT, SHAPE_HOP);
    let frames = ref_analyzer
        .frames(reference)
        .min(cand_analyzer.frames(candidate));
    let window = Window::fft(
        reference.sample_rate,
        reference.frames(),
        SHAPE_N_FFT,
        SHAPE_HOP,
    );
    if frames < 2 {
        return Ok((
            MfccMetrics {
                coefficients: MFCC_COEFFICIENTS,
                mean_cosine_distance: None,
                mean_vector_cosine_distance: None,
            },
            MfccValidity {
                mean_cosine_distance: Scalar::missing(Reason::InsufficientFrames),
                mean_vector_cosine_distance: Scalar::missing(Reason::InsufficientFrames),
                window,
                usable_rows: 0,
            },
        ));
    }
    let filters = mel_filterbank(
        reference.sample_rate,
        SHAPE_N_FFT,
        MFCC_BANDS,
        MEL_FMIN,
        MEL_FMAX,
    );
    let mut bin_weights: Vec<Vec<(usize, f64)>> = vec![Vec::new(); SHAPE_N_FFT / 2 + 1];
    for (band, filter) in filters.iter().enumerate() {
        for (bin, &weight) in filter.iter().enumerate() {
            if weight > 0.0 {
                bin_weights[bin].push((band, weight));
            }
        }
    }
    let mut ref_rows = Vec::with_capacity(frames);
    let mut cand_rows = Vec::with_capacity(frames);
    for frame in 0..frames {
        cancel.check()?;
        for (analyzer, buffer, rows) in [
            (&mut ref_analyzer, reference, &mut ref_rows),
            (&mut cand_analyzer, candidate, &mut cand_rows),
        ] {
            let power = analyzer.power(buffer, frame);
            let mut row = vec![0.0; MFCC_BANDS];
            for (bin, weights) in bin_weights.iter().enumerate() {
                for &(band, weight) in weights {
                    row[band] += weight * power[bin];
                }
            }
            for value in &mut row {
                *value = 10.0 * (*value * SHAPE_N_FFT as f64).max(LSD_FLOOR).log10();
            }
            rows.push(row);
        }
    }
    let peak = ref_rows
        .iter()
        .chain(&cand_rows)
        .flat_map(|row| row.iter())
        .fold(f64::NEG_INFINITY, |max, &value| max.max(value));
    let floor = peak - 80.0;
    for row in ref_rows.iter_mut().chain(cand_rows.iter_mut()) {
        for value in row {
            *value = value.max(floor);
        }
    }
    let dct: Vec<Vec<f64>> = (0..MFCC_DCT_OUT)
        .map(|index| {
            (0..MFCC_BANDS)
                .map(|sample| {
                    let mut value = (std::f64::consts::PI / MFCC_BANDS as f64
                        * (sample as f64 + 0.5)
                        * index as f64)
                        .cos()
                        * (2.0 / MFCC_BANDS as f64).sqrt();
                    if index == 0 {
                        value /= std::f64::consts::SQRT_2;
                    }
                    value
                })
                .collect()
        })
        .collect();
    let transform = |rows: &[Vec<f64>]| -> Vec<Vec<f64>> {
        rows.iter()
            .map(|row| {
                dct.iter()
                    .map(|weights| {
                        weights
                            .iter()
                            .zip(row)
                            .map(|(weight, value)| weight * value)
                            .sum::<f64>()
                    })
                    .collect()
            })
            .collect()
    };
    let ref_mfcc = transform(&ref_rows);
    let cand_mfcc = transform(&cand_rows);
    let mut ref_mean = [0.0; MFCC_COEFFICIENTS];
    let mut cand_mean = [0.0; MFCC_COEFFICIENTS];
    for row in &ref_mfcc {
        for (slot, value) in ref_mean.iter_mut().zip(&row[1..14]) {
            *slot += value;
        }
    }
    for row in &cand_mfcc {
        for (slot, value) in cand_mean.iter_mut().zip(&row[1..14]) {
            *slot += value;
        }
    }
    for value in ref_mean.iter_mut().chain(cand_mean.iter_mut()) {
        *value /= frames as f64;
    }
    let ref_norm = ref_mean
        .iter()
        .map(|value| value * value)
        .sum::<f64>()
        .sqrt();
    let cand_norm = cand_mean
        .iter()
        .map(|value| value * value)
        .sum::<f64>()
        .sqrt();
    let denominator = ref_norm * cand_norm;
    let vector_cosine = (denominator > 1e-12).then(|| {
        1.0 - ref_mean
            .iter()
            .zip(&cand_mean)
            .map(|(reference, candidate)| reference * candidate)
            .sum::<f64>()
            / denominator
    });
    let mut cosine_sum = 0.0;
    let mut usable = 0usize;
    let mut supported_count = 0;
    let mut supported_sum = 0.0;
    let mut energetic_pairs = 0;
    let threshold = floor.max(10.0 * LSD_FLOOR.log10());
    for (frame, (ref_row, cand_row)) in ref_mfcc.iter().zip(&cand_mfcc).enumerate() {
        let has_energy = ref_rows[frame].iter().any(|&value| value > threshold)
            && cand_rows[frame].iter().any(|&value| value > threshold);
        energetic_pairs += usize::from(has_energy);
        let ref_norm = ref_row[1..14]
            .iter()
            .map(|value| value * value)
            .sum::<f64>()
            .sqrt();
        let cand_norm = cand_row[1..14]
            .iter()
            .map(|value| value * value)
            .sum::<f64>()
            .sqrt();
        if ref_norm > 1e-9 && cand_norm > 1e-9 {
            let cosine = 1.0
                - ref_row[1..14]
                    .iter()
                    .zip(&cand_row[1..14])
                    .map(|(reference, candidate)| reference * candidate)
                    .sum::<f64>()
                    / (ref_norm * cand_norm);
            cosine_sum += cosine;
            usable += 1;
            if has_energy {
                supported_sum += cosine;
                supported_count += 1;
            }
        }
    }
    let energy_reason = (energetic_pairs == 0).then_some(Reason::BelowFloor);
    let reason = bandwidth_reason
        .or(energy_reason)
        .unwrap_or(Reason::Unavailable);
    Ok((
        MfccMetrics {
            coefficients: MFCC_COEFFICIENTS,
            mean_cosine_distance: (usable > 0).then(|| cosine_sum / usable as f64),
            mean_vector_cosine_distance: vector_cosine,
        },
        MfccValidity {
            mean_cosine_distance: Scalar::from_option(
                (bandwidth_reason.is_none() && supported_count > 0)
                    .then(|| supported_sum / supported_count as f64),
                reason,
            ),
            mean_vector_cosine_distance: Scalar::from_option(
                vector_cosine.filter(|_| bandwidth_reason.is_none() && energetic_pairs == frames),
                reason,
            ),
            window,
            usable_rows: supported_count,
        },
    ))
}

fn lsd_metrics(
    reference: &AudioBuffer,
    candidate: &AudioBuffer,
    bandwidth_reason: Option<Reason>,
    cancel: ComparisonCancellation<'_>,
) -> Result<(LsdMetrics, Windowed<LsdMetrics>), &'static str> {
    let mut ref_analyzer = FramePower::new(SHAPE_N_FFT, SHAPE_HOP);
    let mut cand_analyzer = FramePower::new(SHAPE_N_FFT, SHAPE_HOP);
    let frames = ref_analyzer
        .frames(reference)
        .min(cand_analyzer.frames(candidate));
    let window = Window::fft(
        reference.sample_rate,
        reference.frames(),
        SHAPE_N_FFT,
        SHAPE_HOP,
    );
    if frames == 0 {
        let metrics = LsdMetrics {
            broadband_db: 0.0,
            level_matched_db: 0.0,
        };
        return Ok((
            metrics.clone(),
            Windowed::new(window, metrics, window.reason(1)),
        ));
    }
    let bins = SHAPE_N_FFT / 2 + 1;
    let mut broadband = 0.0;
    let mut level_matched = 0.0;
    let mut reference_has_energy = false;
    let mut candidate_has_energy = false;
    for frame in 0..frames {
        cancel.check()?;
        let ref_power = ref_analyzer.power(reference, frame);
        let ref_db: Vec<f64> = ref_power
            .iter()
            .map(|power| {
                let scaled = power * SHAPE_N_FFT as f64;
                reference_has_energy |= scaled > LSD_FLOOR;
                10.0 * scaled.max(LSD_FLOOR).log10()
            })
            .collect();
        let cand_power = cand_analyzer.power(candidate, frame);
        let cand_db: Vec<f64> = cand_power
            .iter()
            .map(|power| {
                let scaled = power * SHAPE_N_FFT as f64;
                candidate_has_energy |= scaled > LSD_FLOOR;
                10.0 * scaled.max(LSD_FLOOR).log10()
            })
            .collect();
        broadband += (ref_db
            .iter()
            .zip(&cand_db)
            .map(|(reference, candidate)| (reference - candidate).powi(2))
            .sum::<f64>()
            / bins as f64)
            .sqrt();
        let ref_mean = ref_db.iter().sum::<f64>() / bins as f64;
        let cand_mean = cand_db.iter().sum::<f64>() / bins as f64;
        level_matched += (ref_db
            .iter()
            .zip(&cand_db)
            .map(|(reference, candidate)| (reference - ref_mean - (candidate - cand_mean)).powi(2))
            .sum::<f64>()
            / bins as f64)
            .sqrt();
    }
    let metrics = LsdMetrics {
        broadband_db: broadband / frames as f64,
        level_matched_db: level_matched / frames as f64,
    };
    let reason = bandwidth_reason
        .or((!reference_has_energy || !candidate_has_energy).then_some(Reason::BelowFloor));
    Ok((metrics.clone(), Windowed::new(window, metrics, reason)))
}

fn onset_flux_floor(
    buffer: &AudioBuffer,
    floor: f64,
    cancel: ComparisonCancellation<'_>,
) -> Result<Vec<f64>, &'static str> {
    let mut analyzer = FramePower::new(FLUX_N_FFT, FLUX_HOP);
    let filters = mel_filterbank(buffer.sample_rate, FLUX_N_FFT, 48, MEL_FMIN, MEL_FMAX);
    let mut bin_weights: Vec<Vec<(usize, f64)>> = vec![Vec::new(); FLUX_N_FFT / 2 + 1];
    for (band, filter) in filters.iter().enumerate() {
        for (bin, &weight) in filter.iter().enumerate() {
            if weight > 0.0 {
                bin_weights[bin].push((band, weight));
            }
        }
    }
    let rows = mel_log_rows(
        &mut analyzer,
        buffer,
        &bin_weights,
        48,
        FLUX_N_FFT as f64,
        floor,
        cancel,
    )?;
    let mut flux = Vec::with_capacity(rows.len().saturating_sub(1));
    for pair in rows.windows(2) {
        let mut sum = 0.0;
        for (current, previous) in pair[1].iter().zip(&pair[0]) {
            if current > previous {
                sum += current - previous;
            }
        }
        flux.push(sum);
    }
    Ok(flux)
}

const SHIFT_MIN_FLUX: usize = 4;
const FLUX_POWER_FLOOR: f64 = 1e-12;
const ALIGN_MIN_ROWS: usize = 8;

struct FluxShift {
    correlation: f64,
    lag: i64,
    measurement: Option<(f64, i64)>,
}

fn best_shift(
    a: &[f64],
    b: &[f64],
    max_frames: usize,
    cancel: ComparisonCancellation<'_>,
) -> Result<FluxShift, &'static str> {
    let n = a.len().min(b.len());
    if n < SHIFT_MIN_FLUX {
        return Ok(FluxShift {
            correlation: 0.0,
            lag: 0,
            measurement: None,
        });
    }
    // A short passage can be smaller than the requested alignment search.
    let max_frames = max_frames.min(n - SHIFT_MIN_FLUX);
    let a_mean = a[..n].iter().sum::<f64>() / n as f64;
    let b_mean = b[..n].iter().sum::<f64>() / n as f64;
    let a_centered: Vec<f64> = a[..n].iter().map(|value| value - a_mean).collect();
    let b_centered: Vec<f64> = b[..n].iter().map(|value| value - b_mean).collect();
    let mut prefix_a = vec![0.0; n + 1];
    let mut prefix_b = vec![0.0; n + 1];
    for index in 0..n {
        prefix_a[index + 1] = prefix_a[index] + a_centered[index] * a_centered[index];
        prefix_b[index + 1] = prefix_b[index] + b_centered[index] * b_centered[index];
    }
    let mut best_corr = 0.0;
    let mut best_lag = -(max_frames as i64);
    let mut measurement = None;
    for lag in -(max_frames as i64)..=(max_frames as i64) {
        cancel.check()?;
        let (i0, i1, j0, j1) = if lag >= 0 {
            (0usize, n - lag as usize, lag as usize, n)
        } else {
            ((-lag) as usize, n, 0usize, (n as i64 + lag) as usize)
        };
        if i1 <= i0 || j1 <= j0 {
            continue;
        }
        let energy_a = prefix_a[i1] - prefix_a[i0];
        let energy_b = prefix_b[j1] - prefix_b[j0];
        if energy_a <= 1e-12 || energy_b <= 1e-12 {
            continue;
        }
        let dot = a_centered[i0..i1]
            .iter()
            .zip(&b_centered[j0..j1])
            .map(|(reference, candidate)| reference * candidate)
            .sum::<f64>();
        let corr = dot / (energy_a * energy_b).sqrt();
        if corr > best_corr {
            best_corr = corr;
            best_lag = lag;
        }
        if measurement.is_none_or(|(best, _)| corr > best) {
            measurement = Some((corr, lag));
        }
    }
    Ok(FluxShift {
        correlation: best_corr,
        lag: best_lag,
        measurement,
    })
}

fn detect_onsets(strength: &[f64], frame_rate: f64) -> Vec<usize> {
    if strength.len() < DETECTOR_MIN_FLUX {
        return Vec::new();
    }
    let n = strength.len();
    let smoothed: Vec<f64> = (0..n)
        .map(|index| {
            let left = if index == 0 { 0.0 } else { strength[index - 1] };
            let right = if index + 1 == n {
                0.0
            } else {
                strength[index + 1]
            };
            (left + strength[index] + right) / 3.0
        })
        .collect();
    let middle = median(&smoothed);
    let deviations: Vec<f64> = smoothed
        .iter()
        .map(|value| (value - middle).abs())
        .collect();
    let mad = median(&deviations);
    let peak = smoothed
        .iter()
        .fold(f64::NEG_INFINITY, |max, &value| max.max(value));
    let threshold = (middle + 4.0 * mad).max(0.05 * peak);
    let mut candidates: Vec<usize> = (1..n - 1)
        .filter(|&index| {
            smoothed[index] >= threshold
                && smoothed[index] >= smoothed[index - 1]
                && smoothed[index] >= smoothed[index + 1]
        })
        .collect();
    candidates.sort_by(|&left, &right| smoothed[right].total_cmp(&smoothed[left]));
    let min_gap = (0.08 * frame_rate).round().max(1.0) as usize;
    let mut accepted: Vec<usize> = Vec::new();
    for index in candidates {
        if accepted
            .iter()
            .all(|&other| index.abs_diff(other) >= min_gap)
        {
            accepted.push(index);
        }
    }
    accepted.sort_unstable();
    accepted
}

fn onset_metrics(
    reference: &AudioBuffer,
    candidate: &AudioBuffer,
    bandwidth_reason: Option<Reason>,
    cancel: ComparisonCancellation<'_>,
) -> Result<(OnsetMetrics, OnsetValidity), &'static str> {
    let flux_ref = onset_flux_floor(reference, FLUX_POWER_FLOOR, cancel)?;
    let flux_cand = onset_flux_floor(candidate, FLUX_POWER_FLOOR, cancel)?;
    let frame_rate: f64 = 200.0;
    let max_frames = (300.0 * frame_rate / 1000.0).round() as usize;
    let shift = best_shift(&flux_ref, &flux_cand, max_frames, cancel)?;
    let onsets_ref = detect_onsets(&flux_ref, frame_rate);
    let onsets_cand = detect_onsets(&flux_cand, frame_rate);
    let duration = reference.duration_s().min(candidate.duration_s()).max(1e-9);
    let reference_density = onsets_ref.len() as f64 / duration;
    let candidate_density = onsets_cand.len() as f64 / duration;
    let density_ratio = if reference_density > 0.0 && candidate_density > 0.0 {
        Some(20.0 * (candidate_density / reference_density).log10())
    } else if reference_density <= 0.0 && candidate_density <= 0.0 {
        Some(0.0)
    } else {
        None
    };
    let mut strengths = Vec::new();
    for &index in &onsets_ref {
        cancel.check()?;
        let time = index as f64 / frame_rate;
        let nearest = onsets_cand
            .iter()
            .map(|&other| ((other as f64 / frame_rate - time).abs(), other))
            .fold(None, |best: Option<(f64, usize)>, current| match best {
                Some(best) if best.0 <= current.0 => Some(best),
                _ => Some(current),
            });
        let Some((distance, candidate_index)) = nearest else {
            continue;
        };
        if distance > 0.06 {
            continue;
        }
        let before = flux_ref[index.saturating_sub(3)..(index + 4).min(flux_ref.len())]
            .iter()
            .fold(0.0_f64, |max, &value| max.max(value));
        let after = flux_cand
            [candidate_index.saturating_sub(3)..(candidate_index + 4).min(flux_cand.len())]
            .iter()
            .fold(0.0_f64, |max, &value| max.max(value));
        if before > 1e-9 && after > 1e-9 {
            strengths.push(20.0 * (after / before).log10());
        }
    }
    let metrics = OnsetMetrics {
        reference_count: onsets_ref.len(),
        candidate_count: onsets_cand.len(),
        best_lag_ms: shift.lag as f64 * 5.0,
        best_correlation: shift.correlation,
        search_ms: 300.0,
        reference_density_per_s: reference_density,
        candidate_density_per_s: candidate_density,
        density_ratio_db: density_ratio,
        paired_count: strengths.len(),
        onset_strength_median_db: (!strengths.is_empty()).then(|| median(&strengths)),
    };
    let flux_count = flux_ref.len().min(flux_cand.len());
    let detector_reason = (flux_count < DETECTOR_MIN_FLUX)
        .then_some(Reason::InsufficientFrames)
        .or(bandwidth_reason);
    let shift_reason = (flux_count < SHIFT_MIN_FLUX)
        .then_some(Reason::InsufficientFrames)
        .or(bandwidth_reason);
    let shift_measurement = shift.measurement.filter(|_| shift_reason.is_none());
    let count = |flux: &[f64], detected| {
        // Flat zero flux carries no attacks, even though an inclusive peak
        // threshold can count positions on that plateau in the legacy scan.
        if flux.iter().any(|&value| value > 0.0) {
            detected
        } else {
            0
        }
    };
    let reference_count = count(&flux_ref, metrics.reference_count);
    let candidate_count = count(&flux_cand, metrics.candidate_count);
    let both_zero = reference_count == 0 && candidate_count == 0;
    let density = density_ratio.filter(|_| reference_count > 0 && candidate_count > 0);
    let density_score_eligible = detector_reason.is_none()
        && (both_zero
            || (reference_count >= DENSITY_MIN_EVENTS && candidate_count >= DENSITY_MIN_EVENTS));
    let reason = detector_reason.unwrap_or(Reason::Unavailable);
    Ok((
        metrics.clone(),
        OnsetValidity {
            density_ratio_db: Scalar::from_option(
                density.filter(|_| detector_reason.is_none()),
                reason,
            ),
            window: Window::fft(
                reference.sample_rate,
                reference.frames(),
                FLUX_N_FFT,
                FLUX_HOP,
            ),
            reference_count: Measurement::from_option(
                detector_reason.is_none().then_some(reference_count),
                reason,
            ),
            candidate_count: Measurement::from_option(
                detector_reason.is_none().then_some(candidate_count),
                reason,
            ),
            best_correlation: Scalar::from_option(
                shift_measurement.map(|(value, _)| value),
                shift_reason.unwrap_or(Reason::BelowFloor),
            ),
            best_lag_ms: Scalar::from_option(
                shift_measurement.map(|(_, lag)| lag as f64 * 5.0),
                shift_reason.unwrap_or(Reason::BelowFloor),
            ),
            onset_strength_median_db: Scalar::from_option(
                metrics
                    .onset_strength_median_db
                    .filter(|_| detector_reason.is_none()),
                reason,
            ),
            density_score_eligibility: Measurement::from_option(
                density_score_eligible.then_some(true),
                reason,
            ),
            zero_event_match: detector_reason.is_none() && both_zero,
            flux_count,
            reported_lattice_hz: frame_rate,
        },
    ))
}

// ============================================================================
// Level and loudness
// ============================================================================

#[derive(Debug, Clone, Serialize)]
/// Peak, RMS, crest and loudness readings for one passage.
pub struct LevelMetrics {
    pub peak_dbfs: f64,
    pub rms_dbfs: f64,
    pub crest_db: f64,
    pub integrated_lufs: Option<f64>,
    /// Loudest 3 s short-term window; `None` for clips shorter than 3 s.
    pub short_term_max_lufs: Option<f64>,
}

/// Measure interleaved stereo f32 samples with the same meter as file analysis.
/// Buffers shorter than 400 ms or silent across every gating block report
/// `integrated_lufs = None`; peaks and RMS stay valid.
pub fn measure_stereo_interleaved(samples: &[f32], sample_rate: u32) -> LevelMetrics {
    measure_stereo_interleaved_cancellable(samples, sample_rate, ComparisonCancellation::default())
        .expect("the default level measurement does not stop")
}

pub(crate) fn measure_stereo_interleaved_cancellable(
    samples: &[f32],
    sample_rate: u32,
    cancel: ComparisonCancellation<'_>,
) -> Result<LevelMetrics, &'static str> {
    cancel.check()?;
    let frames = samples.len() / 2;
    measure_levels(
        sample_rate,
        [frames; 2].into_iter(),
        |channel, frame| f64::from(samples[frame * 2 + channel]),
        cancel,
    )
    .map(|(level, _)| level)
}

use oc_dsp::limiter::{TRUE_PEAK_TAPS, TruePeakDetector};
pub use oc_dsp::loudness::{
    CEILING_LUFS, FLOOR_LUFS, LOUDNESS_OFFSET_LU, SHORT_TERM_SECONDS, ShortTermLoudness,
};

/// Silence outside the measured interval drains the finite interpolation
/// window. After this many steps no original sample can contribute to it.
fn finish_true_peak(mut peak: f64, mut push_silence: impl FnMut() -> f64) -> f64 {
    for _ in 1..TRUE_PEAK_TAPS {
        peak = peak.max(push_silence());
    }
    peak
}

/// 4x polyphase true-peak estimate in dBFS for interleaved stereo samples.
/// It runs the limiter's input detector through the end of its history.
pub fn true_peak_dbfs(samples: &[f32]) -> f64 {
    true_peak_dbfs_with_checkpoint(samples, &|| Ok(()))
        .expect("the default true-peak measurement does not stop")
}

pub(crate) fn true_peak_dbfs_with_checkpoint(
    samples: &[f32],
    checkpoint: &dyn Fn() -> Result<(), String>,
) -> Result<f64, String> {
    let mut detector = TruePeakDetector::new();
    let mut peak = 0.0_f64;
    for block in samples.chunks(8_192) {
        checkpoint()?;
        for frame in block.chunks_exact(2) {
            peak = peak.max(detector.peak(frame[0], frame[1]));
        }
    }
    Ok(db(finish_true_peak(peak, || detector.peak(0.0, 0.0))))
}

/// True-peak estimate for a decoded buffer of any channel count.
pub fn true_peak_buffer(buffer: &AudioBuffer) -> f64 {
    let mut peak = 0.0_f64;
    let mut detector = TruePeakDetector::new();
    for pair in buffer.channels.chunks(2) {
        detector.reset();
        let left = &pair[0];
        let right = pair.get(1).map_or(&[][..], Vec::as_slice);
        for i in 0..left.len().max(right.len()) {
            let (a, b) = detector.peak_stereo_f64(
                left.get(i).copied().unwrap_or(0.0),
                right.get(i).copied().unwrap_or(0.0),
            );
            peak = peak.max(a).max(b);
        }
        peak = finish_true_peak(peak, || detector.peak(0.0, 0.0));
    }
    db(peak)
}

/// Measure levels over the supplied samples without an alignment or spectrum pass.
pub fn level_metrics(buffer: &AudioBuffer) -> LevelMetrics {
    level_metrics_cancellable(buffer, ComparisonCancellation::default())
        .expect("the default analysis signal never stops")
        .0
}

/// Measure the level-window tool with the same support used by the full analysis.
pub fn level_window_measurement_validity(
    buffer: &AudioBuffer,
) -> (LevelMetrics, SingleMeasurementValidity) {
    level_window_measurement_validity_cancellable(buffer, ComparisonCancellation::default())
        .expect("the default level analysis never stops")
}

fn level_window_measurement_validity_cancellable(
    buffer: &AudioBuffer,
    cancel: ComparisonCancellation<'_>,
) -> Result<(LevelMetrics, SingleMeasurementValidity), &'static str> {
    let (level, support) = level_metrics_cancellable(buffer, cancel)?;
    Ok((
        level,
        SingleMeasurementValidity::new(
            buffer,
            SingleMetrics {
                level: Some(support),
                ..SingleMetrics::default()
            },
        ),
    ))
}

fn level_metrics_cancellable(
    buffer: &AudioBuffer,
    cancel: ComparisonCancellation<'_>,
) -> Result<(LevelMetrics, LevelMeasurementValidity), &'static str> {
    measure_levels(
        buffer.sample_rate,
        buffer.channels.iter().map(Vec::len),
        |channel, frame| buffer.channels[channel][frame],
        cancel,
    )
}

fn measure_levels(
    sample_rate: u32,
    channel_lengths: impl Iterator<Item = usize> + Clone,
    sample: impl Fn(usize, usize) -> f64,
    cancel: ComparisonCancellation<'_>,
) -> Result<(LevelMetrics, LevelMeasurementValidity), &'static str> {
    let mut peak = 0.0_f64;
    let mut sum_squares = 0.0_f64;
    let mut count = 0usize;
    // Use channel-major accumulation for both layouts so their RMS
    // measurements round in the same order.
    for (channel, length) in channel_lengths.clone().enumerate() {
        for frame in 0..length {
            if frame.is_multiple_of(4_096) {
                cancel.check()?;
            }
            let value = sample(channel, frame);
            peak = peak.max(value.abs());
            sum_squares += value * value;
        }
        count += length;
    }
    let rms = if count == 0 {
        0.0
    } else {
        (sum_squares / count as f64).sqrt()
    };
    let loudness = measure_loudness(sample_rate, channel_lengths, sample, cancel)?;
    let level = LevelMetrics {
        peak_dbfs: db(peak),
        rms_dbfs: db(rms),
        crest_db: db(peak) - db(rms),
        integrated_lufs: loudness.integrated(),
        short_term_max_lufs: loudness.short_term_max(),
    };
    let db_support = |value| {
        if count == 0 {
            Scalar::missing(Reason::InsufficientFrames)
        } else {
            Scalar::at_floor(value, NEG_INF_DB)
        }
    };
    let peak_dbfs = db_support(level.peak_dbfs);
    let rms_dbfs = db_support(level.rms_dbfs);
    let crest_db = Scalar::delta(&rms_dbfs, &peak_dbfs);
    let validity = LevelMeasurementValidity {
        peak_dbfs,
        rms_dbfs,
        crest_db,
        integrated_lufs: loudness.reading(INTEGRATED_HOPS, level.integrated_lufs),
        short_term_max_lufs: loudness.reading(SHORT_TERM_HOPS, level.short_term_max_lufs),
    };
    Ok((level, validity))
}

#[derive(Default)]
struct Biquad {
    input: [f64; 2],
    output: [f64; 2],
}

impl Biquad {
    fn process(&mut self, x: f64, b: [f64; 3], a: [f64; 3]) -> f64 {
        let [x1, x2] = self.input;
        let [y1, y2] = self.output;
        let y = b[0] * x + b[1] * x1 + b[2] * x2 - a[1] * y1 - a[2] * y2;
        self.input = [x, x1];
        self.output = [y, y1];
        y
    }
}

/// Windowed-sinc resampling; amplitude preserving and adequate for loudness
/// and spectral comparison (not a mastering-grade converter).
///
/// Analysis-only, f64 and uncached: the media/render path uses the quality
/// ladder in `crate::resample`, which is f32 and would move these metrics.
fn resample(
    channel: &[f64],
    source_rate: u32,
    target_rate: u32,
    out_len: usize,
    cancel: ComparisonCancellation<'_>,
) -> Result<Vec<f64>, &'static str> {
    if source_rate == target_rate || channel.is_empty() {
        return Ok(channel.to_vec());
    }
    let ratio = f64::from(target_rate) / f64::from(source_rate);
    (0..out_len)
        .map(|index| {
            if index.is_multiple_of(1_024) {
                cancel.check()?;
            }
            Ok(interpolated(
                index as f64 / ratio,
                source_rate,
                target_rate,
                channel.len(),
                |i| channel[i],
            ))
        })
        .collect()
}

const RESAMPLE_HALF: usize = 32;

fn interpolated(
    position: f64,
    source_rate: u32,
    target_rate: u32,
    end: usize,
    sample: impl Fn(usize) -> f64,
) -> f64 {
    let half = RESAMPLE_HALF as isize;
    let cutoff = f64::from(source_rate.min(target_rate)) * 0.5 / f64::from(source_rate);
    let center = position.floor() as isize;
    let mut sum = 0.0;
    let mut norm = 0.0;
    for tap in -half + 1..=half {
        let source = center + tap;
        if source < 0 || source as usize >= end {
            continue;
        }
        let offset = source as f64 - position;
        // Cutoff is `0.5 * min(1, target / source)`, so `scale = 2 * cutoff`
        // keeps DC unity and prevents integer-phase center-tap overweighting.
        let scale = 2.0 * cutoff;
        let sinc = oc_dsp::kernel::sinc(scale * offset);
        let window = 0.5 + 0.5 * (std::f64::consts::PI * offset / half as f64).cos();
        let coefficient = scale * sinc * window;
        sum += sample(source as usize) * coefficient;
        norm += coefficient;
    }
    if norm.abs() > 1e-12 { sum / norm } else { sum }
}

#[derive(Default)]
struct KWeight {
    shelf: Biquad,
    highpass: Biquad,
}

impl KWeight {
    fn process(&mut self, sample: f64) -> f64 {
        const SHELF_B: [f64; 3] = [1.53512485958697, -2.69169618940638, 1.19839281085285];
        const SHELF_A: [f64; 3] = [1.0, -1.69065929318241, 0.73248077421585];
        const HIGHPASS_B: [f64; 3] = [1.0, -2.0, 1.0];
        const HIGHPASS_A: [f64; 3] = [1.0, -1.99004745483398, 0.99007225036621];
        let y = self.shelf.process(sample, SHELF_B, SHELF_A);
        self.highpass.process(y, HIGHPASS_B, HIGHPASS_A)
    }
}

const METER_RATE: u32 = 48_000;
const HOP_FRAMES: usize = METER_RATE as usize / 10;
const ABSOLUTE_GATE_LUFS: f64 = -70.0;

// Store one cumulative energy reading per 100 ms, regardless of the number
// of channels or packet boundaries. Both meters use the same aligned hops.
const INTEGRATED_HOPS: usize = 4;
const SHORT_TERM_HOPS: usize = 30;

#[derive(Default)]
struct Loudness {
    energy: f64,
    frames: usize,
    ends: Vec<f64>,
}

impl Loudness {
    fn push(&mut self, power: f64) {
        self.energy += power;
        self.frames += 1;
        if self.frames == HOP_FRAMES {
            self.ends.push(self.energy);
            self.frames = 0;
        }
    }

    fn windows(&self, hops: usize) -> impl Iterator<Item = f64> + '_ {
        self.ends
            .iter()
            .enumerate()
            .skip(hops - 1)
            .map(move |(i, &end)| {
                let start = i.checked_sub(hops).map_or(0.0, |j| self.ends[j]);
                (end - start) / (hops * HOP_FRAMES) as f64
            })
    }

    fn integrated(&self) -> Option<f64> {
        let gated_mean = |gate: f64| {
            let mut sum = 0.0;
            let mut count = 0usize;
            for power in self.windows(INTEGRATED_HOPS) {
                if LOUDNESS_OFFSET_LU + 10.0 * power.max(1e-12).log10() > gate {
                    sum += power;
                    count += 1;
                }
            }
            (count > 0).then(|| LOUDNESS_OFFSET_LU + 10.0 * (sum / count as f64).log10())
        };
        let relative = gated_mean(ABSOLUTE_GATE_LUFS)? - 10.0;
        gated_mean(relative.max(ABSOLUTE_GATE_LUFS))
    }

    fn reading(&self, hops: usize, value: Option<f64>) -> LoudnessReading {
        let window = Window::new(
            METER_RATE,
            self.ends.len() * HOP_FRAMES,
            hops * HOP_FRAMES,
            HOP_FRAMES,
        );
        LoudnessReading {
            reading: Scalar::from_option(value, window.reason(1).unwrap_or(Reason::BelowFloor)),
            window,
        }
    }

    fn short_term_max(&self) -> Option<f64> {
        let loudest = self
            .windows(SHORT_TERM_HOPS)
            .fold(f64::NEG_INFINITY, f64::max);
        (loudest > 1e-12).then(|| LOUDNESS_OFFSET_LU + 10.0 * loudest.log10())
    }
}

fn loudness(buffer: &AudioBuffer) -> Loudness {
    measure_loudness(
        buffer.sample_rate,
        buffer.channels.iter().map(Vec::len),
        |channel, frame| buffer.channels[channel][frame],
        ComparisonCancellation::default(),
    )
    .expect("the default analysis signal never stops")
}

fn measure_loudness(
    sample_rate: u32,
    channel_lengths: impl Iterator<Item = usize> + Clone,
    sample: impl Fn(usize, usize) -> f64,
    cancel: ComparisonCancellation<'_>,
) -> Result<Loudness, &'static str> {
    let mut meter = Loudness::default();
    let frames = channel_lengths.clone().min().unwrap_or(0);
    if frames == 0 || sample_rate == 0 {
        return Ok(meter);
    }
    let mut filters: Vec<_> = channel_lengths
        .map(|length| (length, KWeight::default()))
        .collect();
    let ratio = f64::from(METER_RATE) / f64::from(sample_rate);
    for frame in 0..(frames as f64 * ratio).round() as usize {
        if frame.is_multiple_of(1_024) {
            cancel.check()?;
        }
        let mut power = 0.0;
        for (channel, (length, filter)) in filters.iter_mut().enumerate() {
            let x = if sample_rate == METER_RATE {
                sample(channel, frame)
            } else {
                interpolated(
                    frame as f64 / ratio,
                    sample_rate,
                    METER_RATE,
                    *length,
                    |i| sample(channel, i),
                )
            };
            let y = filter.process(x);
            power += y * y;
        }
        meter.push(power);
    }
    Ok(meter)
}

/// Integrated loudness is unavailable for silence and passages below 400 ms.
pub fn integrated_lufs(buffer: &AudioBuffer) -> Option<f64> {
    loudness(buffer).integrated()
}

// ============================================================================
// Single-file analysis
// ============================================================================

#[derive(Debug, Clone, Serialize)]
/// Octave-band centers and mean energies.
pub struct SpectrumMetrics {
    pub centers_hz: Vec<f64>,
    pub energy_db: Vec<f64>,
}

#[derive(Debug, Clone, Serialize)]
/// One spectral peak with absolute and relative level.
pub struct SpectralPeak {
    pub frequency_hz: f64,
    pub level_db: f64,
    pub relative_db: f64,
}

#[derive(Debug, Clone, Serialize)]
/// Peaks found above one resolution, ranked by level.
pub struct SpectralPeaks {
    pub resolution_hz: f64,
    pub peaks: Vec<SpectralPeak>,
}

/// Mean-power local maxima of the octave STFT, ranked by level.
fn spectral_peaks(
    buffer: &AudioBuffer,
    count: usize,
) -> (SpectralPeaks, Windowed<Vec<SpectralPeak>>) {
    let window = Window::fft(
        buffer.sample_rate,
        buffer.frames(),
        OCTAVE_N_FFT,
        OCTAVE_HOP,
    );
    let resolution_hz = window.resolution_hz.unwrap_or_default();
    let reason = if count == 0 {
        Some(Reason::Disabled)
    } else {
        window.reason(1)
    };
    if let Some(reason) = reason {
        return (
            SpectralPeaks {
                resolution_hz,
                peaks: Vec::new(),
            },
            Windowed::new(window, Vec::new(), Some(reason)),
        );
    }
    let mut analyzer = FramePower::new(OCTAVE_N_FFT, OCTAVE_HOP);
    let frames = window.analysis_frame_count;
    let bins = OCTAVE_N_FFT / 2 + 1;
    let mut mean = vec![0.0; bins];
    for frame in 0..frames {
        for (slot, &value) in mean.iter_mut().zip(analyzer.power(buffer, frame)) {
            *slot += value;
        }
    }
    for value in &mut mean {
        *value /= frames as f64;
    }
    let levels: Vec<f64> = mean.iter().map(|&power| power_db(power)).collect();
    let loudest = levels.iter().copied().fold(f64::NEG_INFINITY, f64::max);
    let mut candidates: Vec<usize> = (1..bins - 1)
        .filter(|&bin| levels[bin] > levels[bin - 1] && levels[bin] >= levels[bin + 1])
        .collect();
    candidates.sort_by(|&left, &right| levels[right].total_cmp(&levels[left]));
    candidates.truncate(count);
    let peaks: Vec<_> = candidates
        .into_iter()
        .map(|bin| {
            // Parabolic interpolation on log power keeps the frequency estimate
            // below the raw bin width.
            let (left, center, right) = (levels[bin - 1], levels[bin], levels[bin + 1]);
            let denominator = left - 2.0 * center + right;
            let offset = if denominator.abs() > 1e-12 {
                (0.5 * (left - right) / denominator).clamp(-0.5, 0.5)
            } else {
                0.0
            };
            SpectralPeak {
                frequency_hz: (bin as f64 + offset) * resolution_hz,
                level_db: center,
                relative_db: center - loudest,
            }
        })
        .collect();
    let reason = (loudest <= NEG_INF_DB).then_some(Reason::BelowFloor);
    let support = Windowed::new(window, peaks.clone(), reason);
    (
        SpectralPeaks {
            resolution_hz,
            peaks,
        },
        support,
    )
}

#[derive(Debug, Clone, Serialize)]
/// Correlation and mid/side balance of a stereo file.
pub struct StereoMetrics {
    pub correlation: Option<f64>,
    pub mid_side_ratio_db: Option<f64>,
}

#[derive(Debug, Clone, Serialize)]
/// One silent span with its start, end and duration.
pub struct SilenceRegion {
    pub start_s: f64,
    pub end_s: f64,
    pub duration_s: f64,
}

#[derive(Debug, Clone, Serialize)]
/// One detected section with its level summary.
pub struct Section {
    pub start_s: f64,
    pub end_s: f64,
    pub peak_dbfs: f64,
    pub rms_dbfs: f64,
}

#[derive(Debug, Clone, Serialize)]
/// Single-file analysis report returned by the analyzer.
pub struct AnalysisReport {
    pub path: String,
    pub sample_rate: u32,
    pub channels: usize,
    pub duration_s: f64,
    pub level: LevelMetrics,
    pub true_peak_dbfs: f64,
    pub octave: SpectrumMetrics,
    pub spectral_peaks: SpectralPeaks,
    pub stereo: StereoMetrics,
    pub silence: Vec<SilenceRegion>,
    pub sections: Vec<Section>,
    pub warnings: Vec<String>,
    pub measurement_validity: SingleMeasurementValidity,
}

fn stereo_metrics(buffer: &AudioBuffer) -> (StereoMetrics, StereoValidity) {
    if buffer.channel_count() < 2 {
        return (
            StereoMetrics {
                correlation: None,
                mid_side_ratio_db: None,
            },
            StereoValidity::missing(Reason::MissingChannel),
        );
    }
    let left = &buffer.channels[0];
    let right = &buffer.channels[1];
    let count = left.len().min(right.len());
    if count == 0 {
        return (
            StereoMetrics {
                correlation: None,
                mid_side_ratio_db: None,
            },
            StereoValidity::missing(Reason::InsufficientFrames),
        );
    }
    let mean = |values: &[f64]| values.iter().take(count).sum::<f64>() / count as f64;
    let (left_mean, right_mean) = (mean(left), mean(right));
    let (mut covariance, mut left_var, mut right_var) = (0.0, 0.0, 0.0);
    let (mut mid_power, mut side_power) = (0.0, 0.0);
    for index in 0..count {
        let l = left[index] - left_mean;
        let r = right[index] - right_mean;
        covariance += l * r;
        left_var += l * l;
        right_var += r * r;
        let mid = (left[index] + right[index]) * 0.5;
        let side = (left[index] - right[index]) * 0.5;
        mid_power += mid * mid;
        side_power += side * side;
    }
    let correlation = if left_var < 1e-18 || right_var < 1e-18 {
        None
    } else {
        Some(covariance / (left_var.sqrt() * right_var.sqrt()))
    };
    let raw_ratio = 10.0 * (mid_power.max(1e-12) / side_power.max(1e-12)).log10();
    let ratio = (mid_power > 1e-12 || side_power > 1e-12).then_some(raw_ratio.clamp(-60.0, 60.0));
    let ratio_support = match ratio {
        None => Scalar::missing(Reason::BelowFloor),
        Some(_) if mid_power <= 1e-12 => {
            Scalar::bounded(None, Some(10.0 * (1e-12 / side_power).log10()))
        }
        Some(_) if side_power <= 1e-12 => {
            Scalar::bounded(Some(10.0 * (mid_power / 1e-12).log10()), None)
        }
        Some(_) if raw_ratio > 60.0 => Scalar::bounded(Some(60.0), None),
        Some(_) if raw_ratio < -60.0 => Scalar::bounded(None, Some(-60.0)),
        Some(value) => Scalar::exact(value),
    };
    let correlation_support = Scalar::from_option(correlation, Reason::BelowFloor);
    let measurement = if correlation.is_some() || ratio.is_some() {
        Measurement::exact(StereoMetrics {
            correlation: correlation_support.value(),
            mid_side_ratio_db: ratio_support.value(),
        })
    } else {
        Measurement::missing(Reason::BelowFloor)
    };
    (
        StereoMetrics {
            correlation,
            mid_side_ratio_db: ratio,
        },
        StereoValidity {
            measurement,
            correlation: correlation_support,
            mid_side_ratio_db: ratio_support,
        },
    )
}

fn silence_and_sections(
    buffer: &AudioBuffer,
) -> (Vec<SilenceRegion>, Vec<Section>, Window, [usize; 2]) {
    let frames = buffer.frames();
    let window = (SILENCE_WINDOW_S * f64::from(buffer.sample_rate)).round() as usize;
    let hop = (SILENCE_HOP_S * f64::from(buffer.sample_rate)).round() as usize;
    let geometry = Window::new(buffer.sample_rate, frames, window, hop);
    if geometry.analysis_frame_count == 0 {
        return (Vec::new(), Vec::new(), geometry, [1, 1]);
    }
    let mut mono = vec![0.0; frames];
    for channel in &buffer.channels {
        for (sum, &sample) in mono.iter_mut().zip(channel) {
            *sum += sample;
        }
    }
    let scale = 1.0 / buffer.channel_count().max(1) as f64;
    for value in &mut mono {
        *value *= scale;
    }
    let mut cumulative = vec![0.0; frames + 1];
    for index in 0..frames {
        cumulative[index + 1] = cumulative[index] + mono[index] * mono[index];
    }
    let threshold = 10.0_f64.powf(SILENCE_DBFS / 20.0);
    let mut flags = Vec::new();
    let mut start = 0;
    while start + window <= frames {
        let power = (cumulative[start + window] - cumulative[start]) / window as f64;
        flags.push(power.sqrt() >= threshold);
        start += hop;
    }
    // Merge runs shorter than one frame hop into their neighbours to avoid
    // boundary chatter from a single low-level analysis window.
    let frame_s = hop as f64 / f64::from(buffer.sample_rate);
    let min_silence_frames = ((MIN_SILENCE_S / frame_s).round() as usize).max(1);
    let min_section_frames = ((MIN_SECTION_S / frame_s).round() as usize).max(1);
    let mut runs: Vec<(bool, usize, usize)> = Vec::new();
    let mut run_start = 0;
    for index in 1..=flags.len() {
        if index == flags.len() || flags[index] != flags[run_start] {
            runs.push((flags[run_start], run_start, index));
            run_start = index;
        }
    }
    let mut silence = Vec::new();
    let mut sections = Vec::new();
    for (sounding, first, last) in runs {
        let start_s = first as f64 * frame_s;
        let end_s = (last as f64 * frame_s).min(buffer.duration_s());
        if sounding {
            if last - first < min_section_frames {
                continue;
            }
            let first_sample = (start_s * f64::from(buffer.sample_rate)) as usize;
            let last_sample = ((end_s * f64::from(buffer.sample_rate)) as usize).min(frames);
            let slice = &mono[first_sample..last_sample.max(first_sample)];
            if slice.is_empty() {
                continue;
            }
            let peak = slice
                .iter()
                .fold(0.0_f64, |peak, sample| peak.max(sample.abs()));
            let rms = (slice.iter().map(|sample| sample * sample).sum::<f64>()
                / slice.len() as f64)
                .sqrt();
            sections.push(Section {
                start_s,
                end_s,
                peak_dbfs: db(peak),
                rms_dbfs: db(rms),
            });
        } else if last - first >= min_silence_frames {
            silence.push(SilenceRegion {
                start_s,
                end_s,
                duration_s: end_s - start_s,
            });
        }
    }
    (
        silence,
        sections,
        geometry,
        [min_silence_frames, min_section_frames],
    )
}

/// Full report with the default number of spectral peaks.
pub fn analyze_buffer(path: &str, buffer: &AudioBuffer) -> AnalysisReport {
    analyze_buffer_with_peaks(path, buffer, TOP_SPECTRAL_PEAKS)
}

/// Full report including `top_peaks` spectral maxima (0 disables the scan).
/// Level numbers come from the same functions the limiter/meter path uses.
pub fn analyze_buffer_with_peaks(
    path: &str,
    buffer: &AudioBuffer,
    top_peaks: usize,
) -> AnalysisReport {
    let mut warnings = Vec::new();
    if buffer.channel_count() == 1 {
        warnings.push("mono input: stereo correlation and mid/side ratio are null".to_string());
    }
    let (silence, sections, region_window, [min_silence, min_section]) =
        silence_and_sections(buffer);
    let (level, level_support) = level_window_measurement_validity(buffer);
    let (energy_db, octave_support) = octave_measurements(buffer, OCTAVE_N_FFT);
    let (spectral_peaks, peaks_support) = spectral_peaks(buffer, top_peaks);
    let (stereo, stereo_support) = stereo_metrics(buffer);
    let true_peak_dbfs = true_peak_buffer(buffer);
    let octave_reason = octave_support.support.measurement.reason;
    if octave_reason == Some(Reason::InsufficientFrames) {
        warnings.push("octave analysis needs one complete 16384-frame window".into());
    }
    let mut measurement_validity = level_support;
    measurement_validity.metrics.true_peak_dbfs = Some(if buffer.frames() == 0 {
        Scalar::missing(Reason::InsufficientFrames)
    } else {
        Scalar::at_floor(true_peak_dbfs, NEG_INF_DB)
    });
    measurement_validity.metrics.octave = Some(octave_support);
    measurement_validity.metrics.spectral_peaks = Some(peaks_support);
    measurement_validity.metrics.stereo = Some(stereo_support);
    measurement_validity.metrics.silence = Some(Windowed::new(
        region_window,
        silence.len(),
        region_window.reason(min_silence),
    ));
    measurement_validity.metrics.sections = Some(Windowed::new(
        region_window,
        sections.len(),
        region_window.reason(min_section),
    ));
    AnalysisReport {
        path: path.to_string(),
        sample_rate: buffer.sample_rate,
        channels: buffer.channel_count(),
        duration_s: buffer.duration_s(),
        level,
        true_peak_dbfs,
        octave: SpectrumMetrics {
            centers_hz: OCTAVE_CENTERS.to_vec(),
            energy_db,
        },
        spectral_peaks,
        stereo,
        silence,
        sections,
        warnings,
        measurement_validity,
    }
}

/// Analyze a WAV file with the default peak count.
pub fn analyze_wav(path: impl AsRef<Path>) -> Result<AnalysisReport, String> {
    analyze_wav_with_peaks(path, TOP_SPECTRAL_PEAKS)
}

/// Analyze a WAV file with a chosen spectral peak count.
pub fn analyze_wav_with_peaks(
    path: impl AsRef<Path>,
    top_peaks: usize,
) -> Result<AnalysisReport, String> {
    let path = path.as_ref();
    let buffer = read_wav(path)?;
    Ok(analyze_buffer_with_peaks(
        &path.display().to_string(),
        &buffer,
        top_peaks,
    ))
}

// ============================================================================
// Two-file comparison
// ============================================================================

#[derive(Debug, Clone, Serialize)]
/// Format identity of one compared file.
pub struct FileInfo {
    pub path: String,
    pub sample_rate: u32,
    pub channels: usize,
    pub duration_s: f64,
}

/// Sample-domain difference on the aligned overlap. `correlation` is the
/// Pearson coefficient of the mono mix and is null when either side is flat.
#[derive(Debug, Clone, Serialize)]
pub struct SampleMetrics {
    pub max_abs_difference: f64,
    pub max_abs_difference_at_s: f64,
    pub max_abs_difference_channel: usize,
    pub correlation: Option<f64>,
}

/// Comparison contract. `allow_mismatch` opts into resampling a sample-rate
/// mismatch and trimming the longer file; without it unequal formats are refused.
#[derive(Debug, Clone, Copy, Default)]
pub struct CompareOptions {
    pub stems: bool,
    pub allow_mismatch: bool,
}

/// Whether two buffers are aligned for reference matching or share an imposed clock.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ComparisonAlignment {
    #[default]
    Reference,
    ProjectClock,
}

#[derive(Debug, Clone, Serialize)]
/// Candidate-minus-reference level readings.
pub struct LevelDelta {
    pub peak_dbfs: Option<f64>,
    pub rms_dbfs: Option<f64>,
    pub crest_db: Option<f64>,
    pub integrated_lufs: Option<f64>,
}

#[derive(Debug, Clone, Serialize)]
/// Level metrics for both files and their delta.
pub struct CompareLevel {
    pub reference: LevelMetrics,
    pub candidate: LevelMetrics,
    pub delta: LevelDelta,
}

#[derive(Debug, Clone, Serialize)]
/// Measured lag and the translation applied to candidate time before measurement.
pub struct Alignment {
    pub mode: ComparisonAlignment,
    /// Legacy alignment lag, signed as the candidate delay used for trimming.
    pub lag_ms: f64,
    pub lag_samples: i64,
    /// Positive values shift candidate content later on the comparison grid.
    pub applied_shift_samples: i64,
    pub applied_shift_ms: f64,
    /// Positive values mean candidate content occurs later than the reference.
    pub measured_lag_samples: Option<i64>,
    pub measured_lag_ms: Option<f64>,
    pub spectral_corr: f64,
    pub zero_lag_corr: f64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub waveform_corr: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub zero_lag_waveform_corr: Option<f64>,
    pub search_ms: f64,
    pub confidence: String,
    pub method: String,
}

#[derive(Debug, Clone, Serialize)]
/// Band-limited spectral distance before and after level matching.
pub struct LogMelDistance {
    pub bands: usize,
    pub floor_db: f64,
    pub mean_abs_delta_db: f64,
    pub mean_abs_delta_db_level_matched: f64,
    pub p90_abs_delta_db: f64,
    pub frame_rate_hz: f64,
}

#[derive(Debug, Clone, Serialize)]
/// Correlation of the two amplitude envelopes.
pub struct EnvelopeCorrelation {
    pub correlation: Option<f64>,
    pub frames: usize,
}

#[derive(Debug, Clone, Serialize)]
/// Low or mid band level comparison, gated when silent.
pub struct BodyBand {
    pub range_hz: [f64; 2],
    pub reference_rms_dbfs: f64,
    pub candidate_rms_dbfs: f64,
    pub rms_delta_db: f64,
    pub reference_peak_dbfs: Option<f64>,
    pub candidate_peak_dbfs: Option<f64>,
    pub peak_delta_db: Option<f64>,
    pub gated: bool,
}

#[derive(Debug, Clone, Serialize)]
/// Low and mid body comparison.
pub struct BodyMetrics {
    pub low: BodyBand,
    pub mid: BodyBand,
}

#[derive(Debug, Clone, Serialize)]
/// Spectral tilt and per-octave deltas.
pub struct TiltMetrics {
    pub level_matched: bool,
    pub octave_delta_db: Vec<f64>,
    pub gated_octaves: Vec<bool>,
    pub low_centers_hz: Vec<f64>,
    pub high_centers_hz: Vec<f64>,
    pub low_mean_delta_db: Option<f64>,
    pub high_mean_delta_db: Option<f64>,
    pub tilt_db: Option<f64>,
    pub sub_gate_octaves_hz: Vec<f64>,
    pub sub_gate_low_mean_delta_db: Option<f64>,
    pub sub_gate_high_mean_delta_db: Option<f64>,
    pub sub_gate_tilt_db: Option<f64>,
    pub sub_gate_scored: bool,
}

/// Octave or third-octave mean band energy, both files and `candidate - reference`.
#[derive(Debug, Clone, Serialize)]
pub struct BandTable {
    pub centers_hz: Vec<f64>,
    pub reference_db: Vec<f64>,
    pub candidate_db: Vec<f64>,
    pub delta_db: Vec<f64>,
}

#[derive(Debug, Clone, Serialize)]
/// MFCC frame distance measures.
pub struct MfccMetrics {
    pub coefficients: usize,
    pub mean_cosine_distance: Option<f64>,
    pub mean_vector_cosine_distance: Option<f64>,
}

#[derive(Debug, Clone, Serialize)]
/// Log-spectral distance, broadband and level-matched.
pub struct LsdMetrics {
    pub broadband_db: f64,
    pub level_matched_db: f64,
}

/// Onset placement and density. `flux_ratio_db` stays in `TransientMetrics`.
#[derive(Debug, Clone, Serialize)]
pub struct OnsetMetrics {
    pub reference_count: usize,
    pub candidate_count: usize,
    pub best_lag_ms: f64,
    pub best_correlation: f64,
    pub search_ms: f64,
    pub reference_density_per_s: f64,
    pub candidate_density_per_s: f64,
    pub density_ratio_db: Option<f64>,
    pub paired_count: usize,
    pub onset_strength_median_db: Option<f64>,
}

#[derive(Debug, Clone, Serialize)]
/// Analyzed frame counts for both files.
pub struct HarmonicFrames {
    pub reference: usize,
    pub candidate: usize,
}

#[derive(Debug, Clone, Serialize)]
/// Harmonic profile comparison and THD.
pub struct HarmonicProfile {
    pub status: String,
    pub harmonics: usize,
    pub frames: HarmonicFrames,
    pub fundamental_hz: [Option<f64>; 2],
    pub harmonic_delta_db: Option<Vec<f64>>,
    pub distance_db: Option<f64>,
    pub thd_percent: [Option<f64>; 2],
}

#[derive(Debug, Clone, Serialize)]
/// Transient flux summary for both files.
pub struct TransientMetrics {
    pub frames: usize,
    pub reference_flux_mean: Option<f64>,
    pub candidate_flux_mean: Option<f64>,
    pub flux_ratio_db: Option<f64>,
}

/// Banded Sakoe-Chiba DTW summary over standardized MFCC frames.
#[derive(Debug, Clone, Serialize)]
pub struct DtwMetrics {
    pub mean_abs_warp_ms: Option<f64>,
    pub max_abs_warp_ms: Option<f64>,
    pub median_signed_warp_ms: Option<f64>,
    pub path_cost: Option<f64>,
    pub band_ms: f64,
    pub hop_ms: f64,
    pub frames: usize,
    pub note: String,
}

/// YIN-style f0 comparison for a monophonic stem. Numeric results stay null
/// unless `status` is `ok`; the N/A reason says why.
#[derive(Debug, Clone, Serialize)]
pub struct PitchMetrics {
    pub f0_range_hz: [f64; 2],
    pub status: String,
    pub reason: Option<String>,
    pub confidence: String,
    pub clarity_gate: f64,
    pub reference_frames: usize,
    pub reference_voiced_frames: usize,
    pub candidate_voiced_frames: usize,
    pub reference_median_clarity: Option<f64>,
    pub candidate_median_clarity: Option<f64>,
    pub compared_frames: usize,
    pub reference_median_f0_hz: Option<f64>,
    pub candidate_median_f0_hz: Option<f64>,
    pub median_cents_error: Option<f64>,
    pub median_abs_cents_error: Option<f64>,
    pub p90_abs_cents_error: Option<f64>,
    pub fraction_within_25_cents: Option<f64>,
}

#[derive(Debug, Clone, Serialize)]
/// One weighted score term.
pub struct ScoreComponent {
    pub term: Option<f64>,
    pub weight: f64,
    pub contribution: Option<f64>,
}

#[derive(Debug, Clone, Serialize)]
/// Aggregate similarity score and its terms.
pub struct Score {
    pub value: f64,
    pub label: String,
    pub legacy_value: f64,
    pub previous_value: f64,
    pub spectral: ScoreComponent,
    pub level: ScoreComponent,
    pub envelope: ScoreComponent,
    pub body: ScoreComponent,
    pub tilt: ScoreComponent,
    pub crest_attack: ScoreComponent,
    pub harmonic: ScoreComponent,
    pub mfcc: ScoreComponent,
    pub third_octave: ScoreComponent,
    pub lsd: ScoreComponent,
    pub onset: ScoreComponent,
    pub density: ScoreComponent,
    pub spectral_scale_db: f64,
    pub level_scale_lu: f64,
    pub body_scale_db: f64,
    pub tilt_scale_db: f64,
    pub crest_scale_db: f64,
    pub flux_scale_db: f64,
    pub harmonic_scale_db: f64,
    pub mfcc_scale: f64,
    pub third_octave_scale_db: f64,
    pub lsd_scale_db: f64,
    pub onset_scale_db: f64,
    pub density_scale_db: f64,
    pub note: String,
}

#[derive(Debug, Clone, Serialize)]
/// Two-file comparison report returned by the comparator.
pub struct CompareReport {
    pub reference: FileInfo,
    pub candidate: FileInfo,
    /// Native rate of the candidate before any compatibility conversion.
    pub candidate_source_sample_rate: u32,
    /// Rate shared by both PCM buffers for comparison.
    pub comparison_sample_rate: u32,
    pub aligned_duration_s: f64,
    pub alignment: Alignment,
    pub sample: SampleMetrics,
    pub level: CompareLevel,
    pub log_mel: LogMelDistance,
    pub envelope_correlation: EnvelopeCorrelation,
    pub body: BodyMetrics,
    pub tilt: TiltMetrics,
    pub third_octave: BandTable,
    pub mfcc: MfccMetrics,
    pub lsd: LsdMetrics,
    pub harmonics: HarmonicProfile,
    pub transient: TransientMetrics,
    pub onset: OnsetMetrics,
    pub dtw: DtwMetrics,
    pub pitch: PitchMetrics,
    pub score: Score,
    pub warnings: Vec<String>,
    pub measurement_validity: CompareMeasurementValidity,
}

fn percentile(values: &[f64], fraction: f64) -> f64 {
    if values.is_empty() {
        return 0.0;
    }
    let mut sorted = values.to_vec();
    sorted.sort_by(|a, b| a.total_cmp(b));
    let position = (fraction.clamp(0.0, 1.0)) * (sorted.len() - 1) as f64;
    let lower = position.floor() as usize;
    let upper = position.ceil() as usize;
    let fraction = position - lower as f64;
    sorted[lower] + (sorted[upper] - sorted[lower]) * fraction
}

fn median(values: &[f64]) -> f64 {
    percentile(values, 0.5)
}

fn slice_channel(channel: &[f64], lag: i64) -> &[f64] {
    let len = channel.len() as i64;
    let lag = lag.clamp(-len, len);
    if lag >= 0 {
        let end = (len - lag).max(0) as usize;
        &channel[..end]
    } else {
        let start = (-lag).max(0) as usize;
        &channel[start.min(channel.len())..]
    }
}

fn alignment_max_ms(stems: bool) -> f64 {
    if stems { 300.0 } else { 1500.0 }
}

fn alignment_lag_frames(rate: u32, stems: bool) -> usize {
    let frame_ms = 1000.0 * ALIGN_HOP as f64 / f64::from(rate);
    ((alignment_max_ms(stems) / frame_ms).round() as usize).max(1)
}

fn estimate_alignment(
    reference: &AudioBuffer,
    candidate: &AudioBuffer,
    stems: bool,
    bandwidth_reason: Option<Reason>,
    cancel: ComparisonCancellation<'_>,
) -> Result<(Alignment, AlignmentValidity), &'static str> {
    let hop = ALIGN_HOP;
    let n_fft = ALIGN_FFT;
    let ref_mel = log_mel_spectrogram(
        reference,
        n_fft,
        hop,
        ALIGN_BANDS,
        MEL_FMIN,
        MEL_FMAX,
        cancel,
    )?;
    let cand_mel = log_mel_spectrogram(
        candidate,
        n_fft,
        hop,
        ALIGN_BANDS,
        MEL_FMIN,
        MEL_FMAX,
        cancel,
    )?;
    let frames = ref_mel.len().min(cand_mel.len());
    let max_lag_ms = alignment_max_ms(stems);
    let frame_ms = 1000.0 * hop as f64 / f64::from(reference.sample_rate);
    let max_frames = alignment_lag_frames(reference.sample_rate, stems) as i64;
    let mut best_lag = 0i64;
    let mut best_score = f64::NEG_INFINITY;
    let mut best_corr = 0.0;
    let mut zero_corr = 0.0;
    if frames >= ALIGN_MIN_ROWS {
        for lag in -max_frames..=max_frames {
            cancel.check()?;
            let lag_usize = lag.unsigned_abs() as usize;
            if lag_usize >= frames {
                continue;
            }
            let mut correlation = 0.0;
            let mut bands = 0;
            let (a, b) = if lag >= 0 {
                (&ref_mel[..frames - lag_usize], &cand_mel[lag_usize..frames])
            } else {
                (&ref_mel[lag_usize..frames], &cand_mel[..frames - lag_usize])
            };
            if a.len() < ALIGN_MIN_ROWS {
                continue;
            }
            for band in 0..ALIGN_BANDS {
                let mean_a = a.iter().map(|row| row[band]).sum::<f64>() / a.len() as f64;
                let mean_b = b.iter().map(|row| row[band]).sum::<f64>() / b.len() as f64;
                let mut covariance = 0.0;
                let mut var_a = 0.0;
                let mut var_b = 0.0;
                for (x, y) in a.iter().zip(b) {
                    let dx = x[band] - mean_a;
                    let dy = y[band] - mean_b;
                    covariance += dx * dy;
                    var_a += dx * dx;
                    var_b += dy * dy;
                }
                if var_a < 1e-12 || var_b < 1e-12 {
                    continue;
                }
                correlation += covariance / (var_a.sqrt() * var_b.sqrt());
                bands += 1;
            }
            if bands < 2 {
                continue;
            }
            let correlation = correlation / bands as f64;
            if lag == 0 {
                zero_corr = correlation;
            }
            let prior = 0.05 * (lag as f64 / max_frames as f64).powi(2);
            if correlation - prior > best_score {
                best_score = correlation - prior;
                best_corr = correlation;
                best_lag = lag;
            }
        }
    }
    let spectral_corr = if best_lag == 0 { zero_corr } else { best_corr };
    let advantage = spectral_corr - zero_corr;
    let (lag_frames, spectral_corr, _advantage) = if advantage < 0.01 {
        (0, zero_corr, 0.0)
    } else {
        (best_lag, spectral_corr, advantage)
    };
    let confidence = if spectral_corr >= 0.50 {
        "high"
    } else if spectral_corr >= 0.20 {
        "medium"
    } else {
        "low"
    };
    let measured_lag_samples = best_lag * ALIGN_HOP as i64;
    let lag_frames = if confidence == "low" { 0 } else { lag_frames };
    let lag_ms = lag_frames as f64 * frame_ms;
    let lag_samples = (lag_ms * f64::from(reference.sample_rate) / 1000.0).round() as i64;
    let window = Window::fft(
        reference.sample_rate,
        reference.frames().min(candidate.frames()),
        n_fft,
        hop,
    );
    let correlation_reason = window
        .reason(ALIGN_MIN_ROWS)
        .or(bandwidth_reason)
        .or((!best_score.is_finite()).then_some(Reason::BelowFloor));
    let lag_reason = correlation_reason.or((confidence == "low").then_some(Reason::Unavailable));
    let measured_lag_samples = correlation_reason.is_none().then_some(measured_lag_samples);
    let alignment = Alignment {
        mode: ComparisonAlignment::Reference,
        lag_ms,
        lag_samples,
        applied_shift_samples: -lag_samples,
        applied_shift_ms: if lag_samples == 0 { 0.0 } else { -lag_ms },
        measured_lag_samples,
        measured_lag_ms: measured_lag_samples
            .map(|lag| 1000.0 * lag as f64 / f64::from(reference.sample_rate)),
        spectral_corr,
        zero_lag_corr: zero_corr,
        waveform_corr: None,
        zero_lag_waveform_corr: None,
        search_ms: max_lag_ms,
        confidence: confidence.to_string(),
        method: "log-mel 2-D correlation over the aligned overlap".to_string(),
    };
    let support = AlignmentValidity {
        lag_ms: Scalar::from_option(
            lag_reason.is_none().then_some(lag_ms),
            lag_reason.unwrap_or(Reason::Unavailable),
        ),
        spectral_corr: Scalar::from_option(
            correlation_reason.is_none().then_some(spectral_corr),
            correlation_reason.unwrap_or(Reason::Unavailable),
        ),
        measured_lag_samples: Scalar::from_option(
            measured_lag_samples.map(|lag| lag as f64),
            correlation_reason.unwrap_or(Reason::Unavailable),
        ),
        applied_lag_samples: lag_samples,
        support: Windowed::new(window, alignment.clone(), lag_reason),
    };
    Ok((alignment, support))
}

fn sample_metrics(
    reference: &AudioBuffer,
    candidate: &AudioBuffer,
) -> (SampleMetrics, SampleValidity) {
    let frames = reference.frames().min(candidate.frames());
    let channels = reference.channel_count().min(candidate.channel_count());
    let (mut max_abs, mut max_index, mut max_channel) = (0.0_f64, 0usize, 0usize);
    for channel in 0..channels {
        let (left, right) = (&reference.channels[channel], &candidate.channels[channel]);
        for index in 0..frames {
            let difference = (left[index] - right[index]).abs();
            if difference > max_abs {
                max_abs = difference;
                max_index = index;
                max_channel = channel;
            }
        }
    }
    let correlation = if frames < 2 {
        None
    } else {
        let (a, b) = (reference.mono(), candidate.mono());
        let mean_a = a[..frames].iter().sum::<f64>() / frames as f64;
        let mean_b = b[..frames].iter().sum::<f64>() / frames as f64;
        let (mut covariance, mut var_a, mut var_b) = (0.0, 0.0, 0.0);
        for index in 0..frames {
            let da = a[index] - mean_a;
            let db = b[index] - mean_b;
            covariance += da * db;
            var_a += da * da;
            var_b += db * db;
        }
        if var_a < 1e-18 || var_b < 1e-18 {
            None
        } else {
            Some((covariance / (var_a.sqrt() * var_b.sqrt())).clamp(-1.0, 1.0))
        }
    };
    (
        SampleMetrics {
            max_abs_difference: max_abs,
            max_abs_difference_at_s: max_index as f64 / f64::from(reference.sample_rate),
            max_abs_difference_channel: max_channel,
            correlation,
        },
        SampleValidity {
            max_abs_difference: Scalar::exact(max_abs),
            correlation: Scalar::from_option(
                correlation,
                if frames < 2 {
                    Reason::InsufficientFrames
                } else {
                    Reason::BelowFloor
                },
            ),
        },
    )
}

fn envelope_correlation(
    reference: &AudioBuffer,
    candidate: &AudioBuffer,
) -> (EnvelopeCorrelation, Windowed<f64>) {
    let hop = (f64::from(reference.sample_rate) / 100.0).round().max(1.0) as usize;
    let window = (0.01 * f64::from(reference.sample_rate)).round().max(1.0) as usize;
    let geometry = Window::new(reference.sample_rate, reference.frames(), window, hop);
    fn envelope(buffer: &AudioBuffer, window: usize, hop: usize) -> Vec<f64> {
        let frames = buffer.frames();
        if frames < window {
            return Vec::new();
        }
        let mut power = vec![0.0; frames];
        for channel in &buffer.channels {
            for (sum, &sample) in power.iter_mut().zip(channel) {
                *sum += sample * sample;
            }
        }
        let scale = 1.0 / buffer.channel_count().max(1) as f64;
        for value in &mut power {
            *value *= scale;
        }
        let mut cumulative = vec![0.0; frames + 1];
        for index in 0..frames {
            cumulative[index + 1] = cumulative[index] + power[index];
        }
        let mut output = Vec::new();
        let mut start = 0;
        while start + window <= frames {
            let value = (cumulative[start + window] - cumulative[start]) / window as f64;
            output.push(value.max(0.0).sqrt());
            start += hop;
        }
        output
    }
    let ref_env = envelope(reference, window, hop);
    let cand_env = envelope(candidate, window, hop);
    let size = ref_env.len().min(cand_env.len());
    if size < 4 {
        return (
            EnvelopeCorrelation {
                correlation: None,
                frames: size,
            },
            Windowed::new(geometry, 0.0, Some(Reason::InsufficientFrames)),
        );
    }
    let a = &ref_env[..size];
    let b = &cand_env[..size];
    let mean_a = a.iter().sum::<f64>() / size as f64;
    let mean_b = b.iter().sum::<f64>() / size as f64;
    let (mut covariance, mut var_a, mut var_b) = (0.0, 0.0, 0.0);
    for (x, y) in a.iter().zip(b) {
        let dx = x - mean_a;
        let dy = y - mean_b;
        covariance += dx * dy;
        var_a += dx * dx;
        var_b += dy * dy;
    }
    let supported = var_a >= 1e-18 && var_b >= 1e-18;
    let correlation = if supported {
        Some((covariance / (var_a.sqrt() * var_b.sqrt())).clamp(-1.0, 1.0))
    } else {
        (var_a < 1e-18 && var_b < 1e-18).then_some(1.0)
    };
    (
        EnvelopeCorrelation {
            correlation,
            frames: size,
        },
        Windowed::new(
            geometry,
            correlation.unwrap_or_default(),
            (!supported).then_some(Reason::BelowFloor),
        ),
    )
}

fn log_mel_distance(
    reference: &AudioBuffer,
    candidate: &AudioBuffer,
    bandwidth_reason: Option<Reason>,
    cancel: ComparisonCancellation<'_>,
) -> Result<(LogMelDistance, Windowed<LogMelDistance>), &'static str> {
    let n_fft = SHAPE_N_FFT;
    let hop = SHAPE_HOP;
    let window = Window::fft(reference.sample_rate, reference.frames(), n_fft, hop);
    let ref_mel =
        log_mel_spectrogram(reference, n_fft, hop, MEL_BANDS, MEL_FMIN, MEL_FMAX, cancel)?;
    let cand_mel =
        log_mel_spectrogram(candidate, n_fft, hop, MEL_BANDS, MEL_FMIN, MEL_FMAX, cancel)?;
    let frames = ref_mel.len().min(cand_mel.len());
    let frame_rate_hz = f64::from(reference.sample_rate) / hop as f64;
    if frames == 0 {
        let metrics = LogMelDistance {
            bands: MEL_BANDS,
            floor_db: NEG_INF_DB,
            mean_abs_delta_db: 0.0,
            mean_abs_delta_db_level_matched: 0.0,
            p90_abs_delta_db: 0.0,
            frame_rate_hz,
        };
        return Ok((
            metrics.clone(),
            Windowed::new(window, metrics, window.reason(1)),
        ));
    }
    let max_energy_db = |rows: &[Vec<f64>]| {
        rows[..frames]
            .iter()
            .flat_map(|row| row.iter())
            .fold(f64::NEG_INFINITY, |max, &value| max.max(value))
    };
    let reference_max = max_energy_db(&ref_mel);
    let candidate_max = max_energy_db(&cand_mel);
    let max_energy = reference_max.max(candidate_max);
    let floor_db = max_energy - 80.0;
    let mut differences = Vec::with_capacity(frames * MEL_BANDS);
    for frame in 0..frames {
        for band in 0..MEL_BANDS {
            differences
                .push(ref_mel[frame][band].max(floor_db) - cand_mel[frame][band].max(floor_db));
        }
    }
    let mean_abs =
        differences.iter().map(|value| value.abs()).sum::<f64>() / differences.len() as f64;
    let median = percentile(&differences, 0.5);
    let level_matched = differences
        .iter()
        .map(|value| (value - median).abs())
        .sum::<f64>()
        / differences.len() as f64;
    let abs_values: Vec<f64> = differences.iter().map(|value| value.abs()).collect();
    let metrics = LogMelDistance {
        bands: MEL_BANDS,
        floor_db,
        mean_abs_delta_db: mean_abs,
        mean_abs_delta_db_level_matched: level_matched,
        p90_abs_delta_db: percentile(&abs_values, 0.9),
        frame_rate_hz,
    };
    let reason = bandwidth_reason.or((reference_max <= floor_db.max(LOG_MEL_ABSOLUTE_FLOOR_DB)
        || candidate_max <= floor_db.max(LOG_MEL_ABSOLUTE_FLOOR_DB))
    .then_some(Reason::BelowFloor));
    Ok((metrics.clone(), Windowed::new(window, metrics, reason)))
}

// ============================================================================
// Body level, octave tilt, transients and harmonic profile
// ============================================================================

fn mean_square(buffer: &AudioBuffer) -> f64 {
    let mut sum = 0.0;
    let mut count = 0usize;
    for channel in &buffer.channels {
        for &sample in channel {
            sum += sample * sample;
            count += 1;
        }
    }
    if count == 0 { 0.0 } else { sum / count as f64 }
}

fn body_metrics(
    reference: &AudioBuffer,
    candidate: &AudioBuffer,
    ceiling_hz: [f64; 2],
    cancel: ComparisonCancellation<'_>,
) -> Result<(BodyMetrics, BodyValidity), String> {
    // Bands more than 60 dB below the louder file overall are numerical floor.
    let gate = mean_square(reference).max(mean_square(candidate)) * 1e-6;
    cancel.check()?;
    let frames = reference.frames();
    let rate = reference.sample_rate;
    let ranges = [
        [BODY_LOW_HZ.0, BODY_LOW_HZ.1],
        [BODY_MID_HZ.0, BODY_MID_HZ.1],
    ];
    let window = Window::fft(rate, frames, OCTAVE_N_FFT, OCTAVE_HOP);
    let peak_window = Window::fft(rate, frames, frames, frames);
    let reference_power = band_powers(reference, &ranges, window, cancel)?;
    let candidate_power = band_powers(candidate, &ranges, window, cancel)?;
    let mut fft = BodyFft::new(frames)?;
    let mut rms_bands = Vec::with_capacity(ranges.len());
    let mut peak_bands = Vec::with_capacity(ranges.len());
    let mut legacy_band = |index| {
        let range = ranges[index];
        let reference_power = reference_power[index];
        let candidate_power = candidate_power[index];
        let bins = BodyFft::band_bins(rate, frames, range);
        let reference_peak = fft.band_peak(reference, &bins, cancel)?;
        let candidate_peak = fft.band_peak(candidate, &bins, cancel)?;
        let gated = f64::max(reference_power, candidate_power) < gate;
        let reference_rms_dbfs = power_db(reference_power);
        let candidate_rms_dbfs = power_db(candidate_power);
        let reference_peak_dbfs = db(reference_peak);
        let candidate_peak_dbfs = db(candidate_peak);
        let make_row = |coverage: [BandCoverage; 2], window: Window, values: [f64; 2]| {
            let [reference_coverage, candidate_coverage] = coverage;
            let reference = reference_coverage.reading(window, values[0], NEG_INF_DB);
            let candidate = candidate_coverage.reading(window, values[1], NEG_INF_DB);
            BandDelta::new(
                None,
                reference_coverage,
                candidate_coverage,
                reference,
                candidate,
            )
        };
        let mut rms = make_row(
            ceiling_hz.map(|ceiling| BandCoverage::new(range, window, ceiling)),
            window,
            [reference_rms_dbfs, candidate_rms_dbfs],
        );
        if gated && rms.delta.measurement.valid {
            rms.delta = Scalar::missing(Reason::BelowFloor);
        }
        rms_bands.push(rms);
        peak_bands.push(make_row(
            ceiling_hz.map(|ceiling| {
                BandCoverage::with_bins(
                    range,
                    peak_window.resolution_hz.unwrap_or_default(),
                    ceiling,
                    bins.clone(),
                )
            }),
            peak_window,
            [reference_peak_dbfs, candidate_peak_dbfs],
        ));
        Ok::<_, &'static str>(BodyBand {
            range_hz: range,
            reference_rms_dbfs,
            candidate_rms_dbfs,
            rms_delta_db: if gated {
                0.0
            } else {
                candidate_rms_dbfs - reference_rms_dbfs
            },
            reference_peak_dbfs: Some(reference_peak_dbfs),
            candidate_peak_dbfs: Some(candidate_peak_dbfs),
            peak_delta_db: Some(if gated {
                0.0
            } else {
                candidate_peak_dbfs - reference_peak_dbfs
            }),
            gated,
        })
    };
    let legacy = BodyMetrics {
        low: legacy_band(0)?,
        mid: legacy_band(1)?,
    };
    Ok((
        legacy,
        BodyValidity {
            rms: BandAnalysis::paired(window, rms_bands),
            peak: BandAnalysis::paired(peak_window, peak_bands),
        },
    ))
}

fn octave_center_mean(
    centers: &[f64],
    delta: impl Fn(usize) -> Option<f64>,
) -> (Option<f64>, usize) {
    let mut sum = 0.0;
    let mut count = 0usize;
    for center in centers {
        if let Some(index) = OCTAVE_CENTERS
            .iter()
            .position(|value| (value - center).abs() < 1e-9)
            && let Some(delta) = delta(index)
            && delta.is_finite()
        {
            sum += delta;
            count += 1;
        }
    }
    ((count > 0).then(|| sum / count as f64), count)
}

fn supported_tilt(octave: &BandAnalysis<BandDelta>, legacy: &TiltMetrics) -> TiltValidity {
    let delta = |index: usize| {
        octave.bands[index]
            .delta
            .value()
            .filter(|_| !legacy.gated_octaves[index])
    };
    // Require at least one supported octave in each declared group.
    let (low, low_eligible_bands) = octave_center_mean(&TILT_LOW_CENTERS, delta);
    let (high, high_eligible_bands) = octave_center_mean(&TILT_HIGH_CENTERS, delta);
    let reason = octave
        .support
        .window
        .reason(1)
        .unwrap_or(Reason::Unavailable);
    TiltValidity {
        low_mean_delta_db: Scalar::from_option(low, reason),
        high_mean_delta_db: Scalar::from_option(high, reason),
        tilt_db: Scalar::from_option(low.zip(high).map(|(low, high)| low - high), reason),
        low_eligible_bands,
        high_eligible_bands,
    }
}

fn tilt_metrics(reference: &[f64], candidate: &[f64], deltas: &[f64]) -> TiltMetrics {
    let peak = reference
        .iter()
        .chain(candidate)
        .fold(f64::NEG_INFINITY, |max, &value| max.max(value));
    let gated_flags: Vec<bool> = reference
        .iter()
        .zip(candidate)
        .map(|(&reference, &candidate)| reference.max(candidate) < peak - BAND_RELATIVE_GATE_DB)
        .collect();
    // Octaves more than 60 dB below the loudest one carry no tilt evidence.
    let gated: Vec<f64> = deltas
        .iter()
        .zip(&gated_flags)
        .map(|(&delta, &gated)| if gated { 0.0 } else { delta })
        .collect();
    let low_mean = octave_center_mean(&TILT_LOW_CENTERS, |index| gated.get(index).copied()).0;
    let high_mean = octave_center_mean(&TILT_HIGH_CENTERS, |index| gated.get(index).copied()).0;
    let tilt = match (low_mean, high_mean) {
        (Some(low), Some(high)) => Some(low - high),
        _ => None,
    };
    let sub_gate = |centers: &[f64]| -> Vec<f64> {
        centers
            .iter()
            .filter_map(|center| {
                let index = OCTAVE_CENTERS
                    .iter()
                    .position(|value| (value - center).abs() < 1e-9)?;
                (gated_flags.get(index) == Some(&true)).then(|| deltas[index])
            })
            .collect()
    };
    let sub_low = sub_gate(&TILT_LOW_CENTERS);
    let sub_high = sub_gate(&TILT_HIGH_CENTERS);
    let sub_low_mean =
        (!sub_low.is_empty()).then(|| sub_low.iter().sum::<f64>() / sub_low.len() as f64);
    let sub_high_mean =
        (!sub_high.is_empty()).then(|| sub_high.iter().sum::<f64>() / sub_high.len() as f64);
    let sub_tilt = match (sub_low_mean, sub_high_mean) {
        (Some(low), Some(high)) => Some(low - high),
        _ => None,
    };
    TiltMetrics {
        level_matched: false,
        octave_delta_db: gated,
        gated_octaves: gated_flags.clone(),
        low_centers_hz: TILT_LOW_CENTERS.to_vec(),
        high_centers_hz: TILT_HIGH_CENTERS.to_vec(),
        low_mean_delta_db: low_mean,
        high_mean_delta_db: high_mean,
        tilt_db: tilt,
        sub_gate_octaves_hz: OCTAVE_CENTERS
            .iter()
            .zip(&gated_flags)
            .filter_map(|(&center, &gated)| gated.then_some(center))
            .collect(),
        sub_gate_low_mean_delta_db: sub_low_mean,
        sub_gate_high_mean_delta_db: sub_high_mean,
        sub_gate_tilt_db: sub_tilt,
        sub_gate_scored: false,
    }
}

fn onset_flux(
    buffer: &AudioBuffer,
    cancel: ComparisonCancellation<'_>,
) -> Result<Vec<f64>, &'static str> {
    let rows = log_mel_spectrogram(buffer, FLUX_N_FFT, FLUX_HOP, 48, MEL_FMIN, MEL_FMAX, cancel)?;
    let mut flux = Vec::with_capacity(rows.len().saturating_sub(1));
    for pair in rows.windows(2) {
        let mut sum = 0.0;
        for (current, previous) in pair[1].iter().zip(&pair[0]) {
            let difference = current - previous;
            if difference > 0.0 {
                sum += difference;
            }
        }
        flux.push(sum);
    }
    Ok(flux)
}

fn transient_metrics(
    reference: &AudioBuffer,
    candidate: &AudioBuffer,
    bandwidth_reason: Option<Reason>,
    cancel: ComparisonCancellation<'_>,
) -> Result<(TransientMetrics, Windowed<f64>), &'static str> {
    let reference_flux = onset_flux(reference, cancel)?;
    let candidate_flux = onset_flux(candidate, cancel)?;
    let frames = reference_flux.len().min(candidate_flux.len());
    let window = Window::fft(
        reference.sample_rate,
        reference.frames(),
        FLUX_N_FFT,
        FLUX_HOP,
    );
    if frames < TRANSIENT_MIN_FLUX {
        return Ok((
            TransientMetrics {
                frames,
                reference_flux_mean: None,
                candidate_flux_mean: None,
                flux_ratio_db: None,
            },
            Windowed::new(window, 0.0, Some(Reason::InsufficientFrames)),
        ));
    }
    let reference_mean = reference_flux[..frames].iter().sum::<f64>() / frames as f64;
    let candidate_mean = candidate_flux[..frames].iter().sum::<f64>() / frames as f64;
    let ratio = if reference_mean > 1e-12 && candidate_mean > 1e-12 {
        Some(20.0 * (candidate_mean / reference_mean).log10())
    } else {
        None
    };
    let reason = bandwidth_reason.or(ratio.is_none().then_some(Reason::BelowFloor));
    Ok((
        TransientMetrics {
            frames,
            reference_flux_mean: Some(reference_mean),
            candidate_flux_mean: Some(candidate_mean),
            flux_ratio_db: ratio,
        },
        Windowed::new(window, ratio.unwrap_or_default(), reason),
    ))
}

/// MFCC c0..c13 frames standardized per file; compare.py's DTW input.
fn dtw_features(
    buffer: &AudioBuffer,
    cancel: ComparisonCancellation<'_>,
) -> Result<Vec<Vec<f64>>, &'static str> {
    let mut analyzer = FramePower::new(DTW_N_FFT, DTW_HOP);
    let frames = analyzer.frames(buffer);
    if frames < 2 {
        return Ok(Vec::new());
    }
    let filters = mel_filterbank(
        buffer.sample_rate,
        DTW_N_FFT,
        DTW_MEL_BANDS,
        DTW_MEL_FMIN,
        DTW_MEL_FMAX,
    );
    let mut bin_weights: Vec<Vec<(usize, f64)>> = vec![Vec::new(); DTW_N_FFT / 2 + 1];
    for (band, filter) in filters.iter().enumerate() {
        for (bin, &weight) in filter.iter().enumerate() {
            if weight > 0.0 {
                bin_weights[bin].push((band, weight));
            }
        }
    }
    let dct: Vec<Vec<f64>> = (0..DTW_MFCC_COUNT)
        .map(|index| {
            (0..DTW_MEL_BANDS)
                .map(|sample| {
                    let mut value = (std::f64::consts::PI / DTW_MEL_BANDS as f64
                        * (sample as f64 + 0.5)
                        * index as f64)
                        .cos()
                        * (2.0 / DTW_MEL_BANDS as f64).sqrt();
                    if index == 0 {
                        value /= std::f64::consts::SQRT_2;
                    }
                    value
                })
                .collect()
        })
        .collect();
    let mut features = Vec::with_capacity(frames);
    let mut mel = vec![0.0; DTW_MEL_BANDS];
    for frame in 0..frames {
        cancel.check()?;
        let power = analyzer.power(buffer, frame);
        mel.iter_mut().for_each(|value| *value = 0.0);
        for (bin, weights) in bin_weights.iter().enumerate() {
            for &(band, weight) in weights {
                mel[band] += weight * power[bin];
            }
        }
        // FramePower is 1/n_fft below compare.py's scale; match its 1e-12 floor.
        for value in &mut mel {
            *value = 10.0 * (*value * DTW_N_FFT as f64).max(1e-12).log10();
        }
        let mut row = vec![0.0; DTW_MFCC_COUNT];
        for (coefficient, weights) in dct.iter().enumerate() {
            row[coefficient] = weights
                .iter()
                .zip(&mel)
                .map(|(weight, value)| weight * value)
                .sum();
        }
        features.push(row);
    }
    let count = features.len() as f64;
    let mut mean = [0.0; DTW_MFCC_COUNT];
    for row in &features {
        for (sum, value) in mean.iter_mut().zip(row) {
            *sum += value;
        }
    }
    mean.iter_mut().for_each(|value| *value /= count);
    let mut std = [0.0; DTW_MFCC_COUNT];
    for row in &features {
        for (dimension, value) in row.iter().enumerate() {
            std[dimension] += (value - mean[dimension]) * (value - mean[dimension]);
        }
    }
    for variance in &mut std {
        *variance = (*variance / count).sqrt();
        if *variance < 1e-9 {
            *variance = 1.0;
        }
    }
    for row in &mut features {
        for (dimension, value) in row.iter_mut().enumerate() {
            *value = (*value - mean[dimension]) / std[dimension];
        }
    }
    Ok(features)
}

type DtwPath = (Vec<(usize, usize)>, f64);

/// Sakoe-Chiba banded DTW with squared Euclidean frame cost.
fn banded_dtw(
    a: &[Vec<f64>],
    b: &[Vec<f64>],
    band: usize,
    cancel: ComparisonCancellation<'_>,
) -> Result<Option<DtwPath>, &'static str> {
    let (n, m) = (a.len(), b.len());
    if n < 2 || m < 2 {
        return Ok(None);
    }
    let layout = dtw_layout(n, m, band)?;
    let (band, width) = (layout.band, layout.width);
    const INFINITY: f64 = 1e18;
    let mut previous = vec![INFINITY; width];
    let mut back = vec![0u8; layout.cells];
    for i in 0..n {
        cancel.check()?;
        let mut current = vec![INFINITY; width];
        let base = i as isize - band as isize;
        for k in 0..width {
            let j = base + k as isize;
            if j < 0 || j >= m as isize {
                continue;
            }
            let j = j as usize;
            let cost: f64 = a[i]
                .iter()
                .zip(&b[j])
                .map(|(left, right)| (left - right) * (left - right))
                .sum();
            if i == 0 && j == 0 {
                current[k] = cost;
                continue;
            }
            let mut best = INFINITY;
            let mut pointer = 0u8;
            if i > 0 && previous[k] < best {
                best = previous[k];
            }
            if i > 0 && k + 1 < width && previous[k + 1] < best {
                best = previous[k + 1];
                pointer = 1;
            }
            if k > 0 && current[k - 1] < best {
                best = current[k - 1];
                pointer = 2;
            }
            if best < INFINITY {
                current[k] = best + cost;
                back[i * width + k] = pointer;
            }
        }
        previous = current;
    }
    let end_k = (m as isize - 1) - ((n as isize - 1) - band as isize);
    if end_k < 0 || end_k >= width as isize {
        return Ok(None);
    }
    let end_k = end_k as usize;
    if previous[end_k] >= INFINITY {
        return Ok(None);
    }
    let mut path = Vec::new();
    let mut i = n as isize - 1;
    let mut k = end_k as isize;
    while i >= 0 && k >= 0 {
        let j = i - band as isize + k;
        path.push((i as usize, j as usize));
        if i == 0 && j == 0 {
            break;
        }
        match back[i as usize * width + k as usize] {
            0 => i -= 1,
            1 => {
                i -= 1;
                k += 1;
            }
            _ => k -= 1,
        }
    }
    path.reverse();
    Ok(Some((path, previous[end_k])))
}

fn dtw_metrics(
    reference: &AudioBuffer,
    candidate: &AudioBuffer,
    stems: bool,
    cancel: ComparisonCancellation<'_>,
) -> Result<DtwMetrics, &'static str> {
    let features_reference = dtw_features(reference, cancel)?;
    let features_candidate = dtw_features(candidate, cancel)?;
    let hop_s = DTW_HOP as f64 / f64::from(reference.sample_rate);
    let duration = reference.duration_s().min(candidate.duration_s());
    let band_s = dtw_band_seconds(duration, stems);
    let band_frames = comparison_budget::dtw_band_frames(band_s, reference.sample_rate);
    let note = "Mean warp includes low-energy and silent regions, where the path can drift cheaply. On sparse arrangements it is an upper bound and a path-shape diagnostic, not a precise timing error.";
    let result = banded_dtw(
        &features_reference,
        &features_candidate,
        band_frames,
        cancel,
    )?;
    let Some((path, cost)) = result else {
        return Ok(DtwMetrics {
            mean_abs_warp_ms: None,
            max_abs_warp_ms: None,
            median_signed_warp_ms: None,
            path_cost: None,
            band_ms: band_s * 1000.0,
            hop_ms: hop_s * 1000.0,
            frames: 0,
            note: note.to_string(),
        });
    };
    let warps: Vec<f64> = path
        .iter()
        .map(|&(i, j)| (j as f64 - i as f64) * hop_s * 1000.0)
        .collect();
    let absolute: Vec<f64> = warps.iter().map(|warp| warp.abs()).collect();
    Ok(DtwMetrics {
        mean_abs_warp_ms: Some(absolute.iter().sum::<f64>() / absolute.len() as f64),
        max_abs_warp_ms: Some(absolute.iter().copied().fold(0.0, f64::max)),
        median_signed_warp_ms: Some(median(&warps)),
        path_cost: Some(cost),
        band_ms: band_s * 1000.0,
        hop_ms: hop_s * 1000.0,
        frames: path.len(),
        note: note.to_string(),
    })
}

type PitchTrack = (Vec<f64>, Vec<bool>, Vec<f64>);

fn pitch_hop(rate: u32) -> usize {
    ((PITCH_HOP_S * f64::from(rate)).round() as usize).max(1)
}

/// YIN-style f0 track: FFT autocorrelation, cumulative-mean normalization.
fn f0_track(
    buffer: &AudioBuffer,
    fmin: f64,
    fmax: f64,
    cancel: ComparisonCancellation<'_>,
) -> Result<PitchTrack, &'static str> {
    let mono = buffer.mono();
    let rate = f64::from(buffer.sample_rate);
    let frame = PITCH_FRAME;
    let hop = pitch_hop(buffer.sample_rate);
    if mono.len() < frame {
        return Ok((Vec::new(), Vec::new(), Vec::new()));
    }
    let count = complete_frames(mono.len(), frame, hop);
    let mut estimates = vec![f64::NAN; count];
    let mut voiced = vec![false; count];
    let mut clarity = vec![0.0; count];
    let lag_min = ((rate / fmax * 0.9).floor() as usize).max(2);
    let tau_max = ((rate / fmin * 1.1).ceil() as usize).min(frame - 2);
    if tau_max <= lag_min + 2 {
        return Ok((estimates, voiced, clarity));
    }
    let nfft = (frame + tau_max).next_power_of_two();
    let mut planner = FftPlanner::<f64>::new();
    let forward = planner.plan_fft_forward(nfft);
    let inverse = planner.plan_fft_inverse(nfft);
    let mut spectrum = vec![Complex::new(0.0, 0.0); nfft];
    let mut centered = vec![0.0; frame];
    let mut cumulative = vec![0.0; frame + 1];
    let mut difference = vec![0.0; tau_max + 1];
    let mut normalized = vec![1.0; tau_max + 1];
    for index in 0..count {
        cancel.check()?;
        let segment = &mono[index * hop..index * hop + frame];
        let rms = (segment.iter().map(|value| value * value).sum::<f64>() / frame as f64).sqrt();
        if rms < 1e-4 {
            continue;
        }
        let mean = segment.iter().sum::<f64>() / frame as f64;
        cumulative[0] = 0.0;
        for sample in 0..frame {
            centered[sample] = segment[sample] - mean;
            cumulative[sample + 1] = cumulative[sample] + centered[sample] * centered[sample];
        }
        spectrum
            .iter_mut()
            .for_each(|slot| *slot = Complex::new(0.0, 0.0));
        for (slot, &value) in spectrum.iter_mut().zip(&centered) {
            *slot = Complex::new(value, 0.0);
        }
        forward.process(&mut spectrum);
        for slot in &mut spectrum {
            *slot = Complex::new(slot.norm_sqr(), 0.0);
        }
        inverse.process(&mut spectrum);
        let scale = 1.0 / nfft as f64;
        for tau in 0..=tau_max {
            let head = cumulative[frame - tau];
            let tail = cumulative[frame] - cumulative[tau];
            let autocorrelation = spectrum[tau].re * scale;
            difference[tau] = (head + tail - 2.0 * autocorrelation).max(0.0);
        }
        let mut running = 0.0;
        normalized[0] = 1.0;
        for tau in 1..=tau_max {
            running += difference[tau];
            normalized[tau] = difference[tau] * tau as f64 / running.max(1e-12);
        }
        let mut best = None;
        for tau in (lag_min + 1)..tau_max {
            if normalized[tau] <= normalized[tau - 1]
                && normalized[tau] <= normalized[tau + 1]
                && normalized[tau] < 0.25
            {
                best = Some(tau);
                break;
            }
        }
        let best = match best {
            Some(best) => best,
            None => {
                let mut candidate = lag_min;
                let mut minimum = f64::INFINITY;
                for (tau, &value) in normalized
                    .iter()
                    .enumerate()
                    .take(tau_max + 1)
                    .skip(lag_min)
                {
                    if value < minimum {
                        minimum = value;
                        candidate = tau;
                    }
                }
                if normalized[candidate] > 0.35 {
                    continue;
                }
                candidate
            }
        };
        if best <= lag_min || best >= tau_max {
            continue;
        }
        let (left, center, right) = (normalized[best - 1], normalized[best], normalized[best + 1]);
        let denominator = left - 2.0 * center + right;
        let offset = if denominator > 1e-12 {
            (0.5 * (left - right) / denominator).clamp(-0.5, 0.5)
        } else {
            0.0
        };
        let frequency = rate / (best as f64 + offset);
        if fmin <= frequency && frequency <= fmax {
            estimates[index] = frequency;
            voiced[index] = true;
            clarity[index] = 1.0 - normalized[best];
        }
    }
    Ok((estimates, voiced, clarity))
}

fn pitch_metrics(
    reference: &AudioBuffer,
    candidate: &AudioBuffer,
    stems: bool,
    audible: bool,
    cancel: ComparisonCancellation<'_>,
) -> Result<(PitchMetrics, Windowed<f64>), &'static str> {
    let (fmin, fmax) = if stems {
        (30.0, 1000.0)
    } else {
        (50.0, 1000.0)
    };
    let (f0_reference, voiced_reference, clarity_reference) =
        f0_track(reference, fmin, fmax, cancel)?;
    let (f0_candidate, voiced_candidate, clarity_candidate) =
        f0_track(candidate, fmin, fmax, cancel)?;
    let count = f0_reference.len().min(f0_candidate.len());
    let mut errors = Vec::new();
    for index in 0..count {
        if voiced_reference[index]
            && voiced_candidate[index]
            && clarity_reference[index] >= PITCH_CLARITY_GATE
            && clarity_candidate[index] >= PITCH_CLARITY_GATE
        {
            errors.push(1200.0 * (f0_candidate[index] / f0_reference[index]).log2());
        }
    }
    let within = errors.iter().filter(|error| error.abs() <= 25.0).count();
    let reference_voiced: Vec<f64> = (0..count)
        .filter(|&index| voiced_reference[index])
        .map(|index| f0_reference[index])
        .collect();
    let candidate_voiced: Vec<f64> = (0..count)
        .filter(|&index| voiced_candidate[index])
        .map(|index| f0_candidate[index])
        .collect();
    let reference_clarity: Vec<f64> = (0..count)
        .filter(|&index| voiced_reference[index])
        .map(|index| clarity_reference[index])
        .collect();
    let candidate_clarity: Vec<f64> = (0..count)
        .filter(|&index| voiced_candidate[index])
        .map(|index| clarity_candidate[index])
        .collect();
    let median_reference_clarity = if reference_clarity.is_empty() {
        0.0
    } else {
        median(&reference_clarity)
    };
    let median_candidate_clarity = if candidate_clarity.is_empty() {
        0.0
    } else {
        median(&candidate_clarity)
    };
    let absolute_errors: Vec<f64> = errors.iter().map(|error| error.abs()).collect();
    let median_abs_errors = if absolute_errors.is_empty() {
        0.0
    } else {
        median(&absolute_errors)
    };

    let window = Window::new(
        reference.sample_rate,
        reference.frames(),
        PITCH_FRAME,
        pitch_hop(reference.sample_rate),
    );
    let (status, reason, support_reason) = if !stems {
        (
            "not_applicable",
            Some("full mix is polyphonic; compare a monophonic stem with stems=true"),
            Some(Reason::Disabled),
        )
    } else if !audible {
        (
            "not_applicable",
            Some("at least one render is near-silent"),
            Some(Reason::BelowFloor),
        )
    } else if errors.len() < PITCH_MIN_COMPARED_FRAMES {
        (
            "not_applicable",
            Some("fewer than 10 frames with confident f0"),
            Some(
                window
                    .reason(PITCH_MIN_COMPARED_FRAMES)
                    .unwrap_or(Reason::Unavailable),
            ),
        )
    } else if median_reference_clarity < PITCH_MEDIAN_CLARITY_GATE
        || median_candidate_clarity < PITCH_MEDIAN_CLARITY_GATE
    {
        (
            "not_applicable",
            Some("weak periodicity (polyphonic or sub-heavy source)"),
            Some(Reason::Unavailable),
        )
    } else if median_abs_errors > PITCH_MAX_MEDIAN_CENTS {
        (
            "not_applicable",
            Some("octave/harmonic ambiguity (median |cents| > 1200)"),
            Some(Reason::Unavailable),
        )
    } else {
        ("ok", None, None)
    };
    let visible = support_reason.is_none();
    let median_or_none = |values: &[f64]| -> Option<f64> {
        if visible && !values.is_empty() {
            Some(median(values))
        } else {
            None
        }
    };
    let metrics = PitchMetrics {
        f0_range_hz: [fmin, fmax],
        status: status.to_string(),
        reason: reason.map(str::to_string),
        confidence: if visible { "medium" } else { "low" }.to_string(),
        clarity_gate: PITCH_CLARITY_GATE,
        reference_frames: count,
        reference_voiced_frames: reference_voiced.len(),
        candidate_voiced_frames: candidate_voiced.len(),
        reference_median_clarity: (!reference_clarity.is_empty())
            .then(|| median(&reference_clarity)),
        candidate_median_clarity: (!candidate_clarity.is_empty())
            .then(|| median(&candidate_clarity)),
        compared_frames: errors.len(),
        reference_median_f0_hz: median_or_none(&reference_voiced),
        candidate_median_f0_hz: median_or_none(&candidate_voiced),
        median_cents_error: median_or_none(&errors),
        median_abs_cents_error: median_or_none(&absolute_errors),
        p90_abs_cents_error: if visible && !absolute_errors.is_empty() {
            Some(percentile(&absolute_errors, 0.9))
        } else {
            None
        },
        fraction_within_25_cents: if visible && !errors.is_empty() {
            Some(within as f64 / errors.len() as f64)
        } else {
            None
        },
    };
    let support = Windowed::new(
        window,
        metrics.median_abs_cents_error.unwrap_or_default(),
        support_reason,
    );
    Ok((metrics, support))
}

/// Relative first-8 harmonic levels (dB re H1) of the detected bass f0.
type HarmonicRows = (Vec<[f64; HARMONIC_COUNT]>, Vec<f64>);

fn harmonic_rows(
    buffer: &AudioBuffer,
    cancel: ComparisonCancellation<'_>,
) -> Result<HarmonicRows, &'static str> {
    let mut analyzer = FramePower::new(HARMONIC_N_FFT, HARMONIC_HOP);
    let frames = analyzer.frames(buffer);
    let bins = HARMONIC_N_FFT / 2 + 1;
    let bin_hz = f64::from(buffer.sample_rate) / HARMONIC_N_FFT as f64;
    let first = ((HARMONIC_F0_RANGE.0 / bin_hz).ceil() as usize).min(bins - 1);
    let last = ((HARMONIC_F0_RANGE.1 / bin_hz).floor() as usize).min(bins - 1);
    let mut rows = Vec::new();
    let mut fundamentals = Vec::new();
    if last <= first {
        return Ok((rows, fundamentals));
    }
    for frame in 0..frames {
        cancel.check()?;
        let power = analyzer.power(buffer, frame);
        let frame_peak = power.iter().fold(0.0_f64, |max, &value| max.max(value));
        if frame_peak <= 1e-12 {
            continue;
        }
        let mut peak = first;
        for (bin, &value) in power.iter().enumerate().take(last + 1).skip(first) {
            if value > power[peak] {
                peak = bin;
            }
        }
        if power[peak] < 1e-4 * frame_peak || peak == 0 || peak + 1 >= bins {
            continue;
        }
        let left = power[peak - 1].max(1e-12).ln();
        let center = power[peak].max(1e-12).ln();
        let right = power[peak + 1].max(1e-12).ln();
        let denominator = left - 2.0 * center + right;
        let offset = if denominator.abs() > 1e-12 {
            (0.5 * (left - right) / denominator).clamp(-0.5, 0.5)
        } else {
            0.0
        };
        let fundamental = (peak as f64 + offset) * bin_hz;
        if !(HARMONIC_F0_RANGE.0..=HARMONIC_F0_RANGE.1).contains(&fundamental) {
            continue;
        }
        let mut levels = [0.0_f64; HARMONIC_COUNT];
        let mut valid = true;
        for harmonic in 1..=HARMONIC_COUNT {
            let center_hz = harmonic as f64 * fundamental;
            if center_hz >= f64::from(buffer.sample_rate) / 2.0 {
                valid = false;
                break;
            }
            let half = (0.02 * center_hz).max(2.0);
            let low = (((center_hz - half) / bin_hz).floor() as isize).max(0) as usize;
            let high = ((((center_hz + half) / bin_hz).ceil() as usize) + 1).min(bins);
            levels[harmonic - 1] = power[low..high].iter().sum();
        }
        if !valid || levels[0] <= 1e-12 {
            continue;
        }
        let mut row = [0.0_f64; HARMONIC_COUNT];
        for harmonic in 0..HARMONIC_COUNT {
            row[harmonic] =
                (10.0 * (levels[harmonic].max(1e-12) / levels[0]).log10()).max(HARMONIC_FLOOR_DB);
        }
        rows.push(row);
        fundamentals.push(fundamental);
    }
    Ok((rows, fundamentals))
}

fn harmonic_thd(levels_db: &[f64]) -> f64 {
    // `levels_db` holds H2..HN; the fundamental is not part of THD.
    levels_db
        .iter()
        .map(|value| 10.0_f64.powf(value / 10.0))
        .sum::<f64>()
        .sqrt()
        * 100.0
}

fn harmonic_profile(
    reference: &AudioBuffer,
    candidate: &AudioBuffer,
    cancel: ComparisonCancellation<'_>,
) -> Result<HarmonicProfile, &'static str> {
    let (reference_rows, reference_f0) = harmonic_rows(reference, cancel)?;
    let (candidate_rows, candidate_f0) = harmonic_rows(candidate, cancel)?;
    if reference_rows.len() < HARMONIC_MIN_FRAMES || candidate_rows.len() < HARMONIC_MIN_FRAMES {
        return Ok(HarmonicProfile {
            status: "not_applicable".into(),
            harmonics: HARMONIC_COUNT,
            frames: HarmonicFrames {
                reference: reference_rows.len(),
                candidate: candidate_rows.len(),
            },
            fundamental_hz: [None, None],
            harmonic_delta_db: None,
            distance_db: None,
            thd_percent: [None, None],
        });
    }
    let mut reference_db = [0.0_f64; HARMONIC_COUNT - 1];
    let mut candidate_db = [0.0_f64; HARMONIC_COUNT - 1];
    for harmonic in 1..HARMONIC_COUNT {
        let reference_values: Vec<f64> = reference_rows.iter().map(|row| row[harmonic]).collect();
        let candidate_values: Vec<f64> = candidate_rows.iter().map(|row| row[harmonic]).collect();
        reference_db[harmonic - 1] = percentile(&reference_values, 0.5);
        candidate_db[harmonic - 1] = percentile(&candidate_values, 0.5);
    }
    let delta: Vec<f64> = reference_db
        .iter()
        .zip(&candidate_db)
        .map(|(reference, candidate)| candidate - reference)
        .collect();
    let distance = delta.iter().map(|value| value.abs()).sum::<f64>() / delta.len() as f64;
    Ok(HarmonicProfile {
        status: "ok".into(),
        harmonics: HARMONIC_COUNT,
        frames: HarmonicFrames {
            reference: reference_rows.len(),
            candidate: candidate_rows.len(),
        },
        fundamental_hz: [
            Some(percentile(&reference_f0, 0.5)),
            Some(percentile(&candidate_f0, 0.5)),
        ],
        harmonic_delta_db: Some(delta),
        distance_db: Some(distance),
        thd_percent: [
            Some(harmonic_thd(&reference_db)),
            Some(harmonic_thd(&candidate_db)),
        ],
    })
}

fn component(term: Option<f64>, weight: f64) -> ScoreComponent {
    ScoreComponent {
        term,
        weight,
        contribution: term.map(|value| value * weight),
    }
}

fn eligible_weight(terms: &[Option<f64>], weights: &[f64]) -> f64 {
    terms
        .iter()
        .zip(weights)
        .filter_map(|(term, weight)| term.map(|_| *weight))
        .sum()
}

fn weighted_distance(terms: &[Option<f64>], weights: &[f64]) -> f64 {
    let available = eligible_weight(terms, weights);
    if available <= 0.0 {
        return 0.0;
    }
    terms
        .iter()
        .zip(weights)
        .filter_map(|(term, weight)| term.map(|value| *weight * value))
        .sum::<f64>()
        / available
}

fn absolute_term(value: f64, scale: f64) -> f64 {
    (value.abs() / scale).min(1.0)
}

fn distance_term(value: f64, scale: f64) -> f64 {
    (value / scale).min(1.0)
}

#[allow(clippy::manual_clamp)]
fn clamped_distance_term(value: f64, scale: f64) -> f64 {
    // NaN saturates to the top of the range here.
    (value / scale).min(1.0).max(0.0)
}

fn envelope_score_term(value: f64) -> f64 {
    1.0 - value.clamp(0.0, 1.0)
}

fn body_score_term(low: f64, mid: f64) -> f64 {
    0.5 * (absolute_term(low, BODY_SCALE_DB) + absolute_term(mid, BODY_SCALE_DB))
}

fn score_label(value: f64) -> &'static str {
    if value >= 90.0 {
        "close"
    } else if value >= 75.0 {
        "audible differences"
    } else if value >= 50.0 {
        "clearly different"
    } else {
        "broken / very different"
    }
}

#[allow(clippy::too_many_arguments)]
fn score(
    level: &CompareLevel,
    log_mel: &LogMelDistance,
    envelope: &EnvelopeCorrelation,
    body: &BodyMetrics,
    tilt: &TiltMetrics,
    third: &BandTable,
    mfcc: &MfccMetrics,
    lsd: &LsdMetrics,
    harmonics: &HarmonicProfile,
    transient: &TransientMetrics,
    onset: &OnsetMetrics,
    silent: bool,
    warnings: &mut Vec<String>,
) -> Score {
    let spectral_db = log_mel.mean_abs_delta_db_level_matched;
    let lufs_delta = match (level.delta.integrated_lufs, level.delta.rms_dbfs) {
        (Some(value), _) => value.abs(),
        (None, Some(value)) => value.abs(),
        (None, None) => 0.0,
    };
    let spectral_term = clamped_distance_term(spectral_db, SPECTRAL_SCALE_DB);
    let level_term = clamped_distance_term(lufs_delta, LEVEL_SCALE_LU);
    let envelope_term = envelope.correlation.map_or(0.0, envelope_score_term);
    let body_term = Some(body_score_term(
        body.low.rms_delta_db,
        body.mid.rms_delta_db,
    ));
    let tilt_term = tilt
        .tilt_db
        .map(|value| absolute_term(value, TILT_SCALE_DB));
    let crest_term = level
        .delta
        .crest_db
        .map_or(0.0, |value| absolute_term(value, CREST_SCALE_DB));
    let transient_term = transient
        .flux_ratio_db
        .map_or(0.0, |value| absolute_term(value, FLUX_SCALE_DB));
    let crest_attack_term = Some(crest_term);
    let harmonic_term = harmonics
        .distance_db
        .map(|value| distance_term(value, HARMONIC_SCALE_DB));
    let mfcc_term = mfcc
        .mean_cosine_distance
        .map(|value| distance_term(value, MFCC_SCALE));
    let third_term = third_octave_rms(third, None)
        .1
        .map(|value| distance_term(value, THIRD_OCTAVE_SCALE_DB));
    let lsd_term = Some(lsd_score_term(lsd.level_matched_db));
    let onset_term = onset
        .onset_strength_median_db
        .map(|value| absolute_term(value, ONSET_SCALE_DB));
    let density_term = if onset.reference_count == 0 && onset.candidate_count == 0 {
        Some(0.0)
    } else if onset.reference_count < DENSITY_MIN_EVENTS
        || onset.candidate_count < DENSITY_MIN_EVENTS
    {
        None
    } else {
        Some(
            onset
                .density_ratio_db
                .map(|value| absolute_term(value, DENSITY_SCALE_DB))
                .unwrap_or(1.0),
        )
    };
    let terms = [
        Some(spectral_term),
        Some(level_term),
        Some(envelope_term),
        body_term,
        tilt_term,
        crest_attack_term,
        harmonic_term,
        mfcc_term,
        third_term,
        lsd_term,
        onset_term,
        density_term,
    ];
    let distance = weighted_distance(&terms, &SCORE_WEIGHTS);
    let legacy_distance = LEGACY_SCORE_WEIGHTS[0] * spectral_term
        + LEGACY_SCORE_WEIGHTS[1] * level_term
        + LEGACY_SCORE_WEIGHTS[2] * envelope_term;
    let previous_terms = [
        Some(spectral_term),
        Some(level_term),
        Some(envelope_term),
        body_term,
        tilt_term,
        Some(0.5 * (crest_term + transient_term)),
        harmonic_term,
    ];
    let previous_distance = weighted_distance(&previous_terms, &PREVIOUS_SCORE_WEIGHTS);
    let mut value = 100.0 * (1.0 - distance);
    let mut legacy_value = 100.0 * (1.0 - legacy_distance);
    let mut previous_value = 100.0 * (1.0 - previous_distance);
    if silent {
        value = 0.0;
        legacy_value = 0.0;
        previous_value = 0.0;
        warnings
            .push("headline score pinned to 0 because at least one render is near-silent".into());
    }
    Score {
        value,
        label: score_label(value).into(),
        legacy_value,
        previous_value,
        spectral: component(terms[0], SCORE_WEIGHTS[0]),
        level: component(terms[1], SCORE_WEIGHTS[1]),
        envelope: component(terms[2], SCORE_WEIGHTS[2]),
        body: component(terms[3], SCORE_WEIGHTS[3]),
        tilt: component(terms[4], SCORE_WEIGHTS[4]),
        crest_attack: component(terms[5], SCORE_WEIGHTS[5]),
        harmonic: component(terms[6], SCORE_WEIGHTS[6]),
        mfcc: component(terms[7], SCORE_WEIGHTS[7]),
        third_octave: component(terms[8], SCORE_WEIGHTS[8]),
        lsd: component(terms[9], SCORE_WEIGHTS[9]),
        onset: component(terms[10], SCORE_WEIGHTS[10]),
        density: component(terms[11], SCORE_WEIGHTS[11]),
        spectral_scale_db: SPECTRAL_SCALE_DB,
        level_scale_lu: LEVEL_SCALE_LU,
        body_scale_db: BODY_SCALE_DB,
        tilt_scale_db: TILT_SCALE_DB,
        crest_scale_db: CREST_SCALE_DB,
        flux_scale_db: FLUX_SCALE_DB,
        harmonic_scale_db: HARMONIC_SCALE_DB,
        mfcc_scale: MFCC_SCALE,
        third_octave_scale_db: THIRD_OCTAVE_SCALE_DB,
        lsd_scale_db: LSD_SCALE_DB,
        onset_scale_db: ONSET_SCALE_DB,
        density_scale_db: DENSITY_SCALE_DB,
        note: "Heuristic 0-100 similarity (100 = identical); compare only within the same track and gain staging. legacy_value is the pre-1.1 three-term score; previous_value is the v1.2.0 seven-term score."
            .into(),
    }
}

fn check_comparison_budget(
    reference: ComparisonShape,
    candidate: ComparisonShape,
    options: CompareOptions,
) -> Result<(), String> {
    comparison_plan(
        reference,
        candidate,
        options,
        ComparisonAlignment::Reference,
    )
    .map(|_| ())
}

/// Compare two decoded buffers and report their differences.
pub fn compare_buffers(
    reference_path: &str,
    reference: &AudioBuffer,
    candidate_path: &str,
    candidate: &AudioBuffer,
    options: CompareOptions,
) -> Result<CompareReport, String> {
    compare_buffers_cancellable(
        reference_path,
        reference,
        candidate_path,
        candidate,
        options,
        ComparisonCancellation::default(),
    )
}

/// Perform a budgeted comparison and return only a complete report.
pub fn compare_buffers_cancellable(
    reference_path: &str,
    reference: &AudioBuffer,
    candidate_path: &str,
    candidate: &AudioBuffer,
    options: CompareOptions,
    cancel: ComparisonCancellation<'_>,
) -> Result<CompareReport, String> {
    compare_with_alignment(
        reference_path,
        reference,
        candidate_path,
        candidate,
        options,
        ComparisonAlignment::Reference,
        cancel,
    )
}

/// Compare two equal, native-rate frame spans whose shared origin the caller
/// has verified. Report waveform lag as evidence without applying a shift.
pub fn compare_project_clock_buffers_cancellable(
    reference_path: &str,
    reference: &AudioBuffer,
    candidate_path: &str,
    candidate: &AudioBuffer,
    stems: bool,
    cancel: ComparisonCancellation<'_>,
) -> Result<CompareReport, String> {
    compare_with_alignment(
        reference_path,
        reference,
        candidate_path,
        candidate,
        CompareOptions {
            stems,
            allow_mismatch: false,
        },
        ComparisonAlignment::ProjectClock,
        cancel,
    )
}

fn compare_with_alignment(
    reference_path: &str,
    reference: &AudioBuffer,
    candidate_path: &str,
    candidate: &AudioBuffer,
    options: CompareOptions,
    mode: ComparisonAlignment,
    cancel: ComparisonCancellation<'_>,
) -> Result<CompareReport, String> {
    cancel.check()?;
    for buffer in [reference, candidate] {
        if buffer
            .channels
            .iter()
            .any(|channel| channel.len() != buffer.frames())
        {
            return Err("comparison channels have unequal frame counts".into());
        }
    }
    let plan = comparison_plan(reference.into(), candidate.into(), options, mode)?;
    let stems = options.stems;
    let mut warnings = Vec::new();
    let reference_info = FileInfo {
        path: reference_path.to_string(),
        sample_rate: reference.sample_rate,
        channels: reference.channel_count(),
        duration_s: reference.duration_s(),
    };
    let mut reference_geometry = SourceGeometry::new(reference);
    let mut candidate_geometry = SourceGeometry::new(candidate);
    let candidate_source_sample_rate = candidate.sample_rate;
    let mut candidate_info = FileInfo {
        path: candidate_path.to_string(),
        sample_rate: candidate.sample_rate,
        channels: candidate.channel_count(),
        duration_s: candidate.duration_s(),
    };
    cancel.check()?;
    let candidate_owned;
    let candidate = if candidate.sample_rate != reference.sample_rate {
        let rate = candidate.sample_rate;
        let channels = candidate
            .channels
            .iter()
            .map(|channel| {
                resample(
                    channel,
                    rate,
                    reference.sample_rate,
                    plan.candidate_frames,
                    cancel,
                )
            })
            .collect::<Result<Vec<_>, _>>()?;
        warnings.push(format!(
            "sample-rate mismatch: candidate {rate} Hz resampled to {} Hz for analysis",
            reference.sample_rate
        ));
        candidate_owned = AudioBuffer {
            sample_rate: reference.sample_rate,
            channels,
        };
        &candidate_owned
    } else {
        candidate
    };
    candidate_info.sample_rate = candidate.sample_rate;
    if (candidate_info.duration_s - reference_info.duration_s).abs() > 0.1 {
        warnings.push(format!(
            "duration mismatch: reference {:.3} s, candidate {:.3} s",
            reference_info.duration_s, candidate_info.duration_s
        ));
    }
    if reference.channel_count() == 1 || candidate.channel_count() == 1 {
        warnings.push("mono input: stereo correlation and mid/side ratio are null".into());
    }

    cancel.check()?;
    let (reference_level, reference_level_support) = level_metrics_cancellable(reference, cancel)?;
    cancel.check()?;
    let (candidate_level, candidate_level_support) = level_metrics_cancellable(candidate, cancel)?;
    let delta = LevelDelta {
        peak_dbfs: Some(candidate_level.peak_dbfs - reference_level.peak_dbfs),
        rms_dbfs: Some(candidate_level.rms_dbfs - reference_level.rms_dbfs),
        crest_db: Some(candidate_level.crest_db - reference_level.crest_db),
        integrated_lufs: match (
            reference_level.integrated_lufs,
            candidate_level.integrated_lufs,
        ) {
            (Some(reference), Some(candidate)) => Some(candidate - reference),
            _ => None,
        },
    };

    cancel.check()?;
    let grid_ceiling = f64::from(reference.sample_rate) * 0.5;
    let shared_ceiling = f64::from(candidate_source_sample_rate.min(reference.sample_rate)) * 0.5;
    let mel_ceiling = MEL_FMAX.min(grid_ceiling);
    let mel_reason = if shared_ceiling <= MEL_FMIN {
        Some(Reason::OutOfBand)
    } else if shared_ceiling < mel_ceiling {
        Some(Reason::PartialBand)
    } else {
        None
    };
    let lsd_reason = (shared_ceiling < grid_ceiling).then_some(Reason::PartialBand);
    let (alignment, alignment_support) = match mode {
        ComparisonAlignment::Reference => {
            estimate_alignment(reference, candidate, stems, mel_reason, cancel)?
        }
        ComparisonAlignment::ProjectClock => {
            project_clock_lag::estimate(reference, candidate, stems, cancel)?
        }
    };
    let lag_samples = alignment.lag_samples;
    if mode == ComparisonAlignment::Reference && alignment.confidence == "low" {
        warnings.push(
            "weak alignment evidence; global lag forced to 0 ms and comparison uses the overlap"
                .into(),
        );
    }
    let aligned_reference: Vec<_> = reference
        .channels
        .iter()
        .map(|channel| slice_channel(channel, lag_samples))
        .collect();
    let aligned_candidate: Vec<_> = candidate
        .channels
        .iter()
        .map(|channel| slice_channel(channel, -lag_samples))
        .collect();
    let frames = aligned_reference[0].len().min(aligned_candidate[0].len());
    if frames < 1024 {
        return Err("aligned overlap is shorter than one analysis window".into());
    }
    reference_geometry.set_comparison_span(reference, (-lag_samples).max(0) as usize, frames);
    candidate_geometry.set_comparison_span(candidate, lag_samples.max(0) as usize, frames);
    let ceiling_hz = [
        reference_geometry.nyquist_ceiling_hz,
        candidate_geometry.nyquist_ceiling_hz,
    ];
    let aligned_reference = AudioBuffer {
        sample_rate: reference.sample_rate,
        channels: aligned_reference
            .iter()
            .map(|channel| channel[..frames].to_vec())
            .collect(),
    };
    let aligned_candidate = AudioBuffer {
        sample_rate: candidate.sample_rate,
        channels: aligned_candidate
            .iter()
            .map(|channel| channel[..frames].to_vec())
            .collect(),
    };

    cancel.check()?;
    let (sample, sample_support) = sample_metrics(&aligned_reference, &aligned_candidate);
    cancel.check()?;
    let (log_mel, log_mel_support) =
        log_mel_distance(&aligned_reference, &aligned_candidate, mel_reason, cancel)?;
    cancel.check()?;
    let (envelope, envelope_support) = envelope_correlation(&aligned_reference, &aligned_candidate);
    cancel.check()?;
    let (body, body_support) =
        body_metrics(&aligned_reference, &aligned_candidate, ceiling_hz, cancel)?;
    cancel.check()?;
    let (octave, octave_support) = band_table(
        &aligned_reference,
        &aligned_candidate,
        &OCTAVE_CENTERS,
        std::f64::consts::SQRT_2,
        ceiling_hz,
        cancel,
    )?;
    let tilt = tilt_metrics(&octave.reference_db, &octave.candidate_db, &octave.delta_db);
    let tilt_support = supported_tilt(&octave_support, &tilt);
    cancel.check()?;
    let (third_octave, third_support) =
        third_octave_table(&aligned_reference, &aligned_candidate, ceiling_hz, cancel)?;
    let (third_raw, third_matched, eligible_bands) =
        third_octave_rms(&third_octave, Some(&third_support.bands));
    let third_reason = third_support
        .support
        .window
        .reason(1)
        .unwrap_or(Reason::Unavailable);
    let third_support = ThirdOctaveValidity {
        octave: third_support,
        rms_db: Scalar::from_option(third_raw, third_reason),
        level_matched_rms_db: Scalar::from_option(third_matched, third_reason),
        eligible_bands,
        minimum_eligible_bands: THIRD_OCTAVE_MIN_BANDS,
    };
    cancel.check()?;
    let (mfcc, mfcc_support) =
        mfcc_metrics(&aligned_reference, &aligned_candidate, mel_reason, cancel)?;
    cancel.check()?;
    let (lsd, lsd_support) =
        lsd_metrics(&aligned_reference, &aligned_candidate, lsd_reason, cancel)?;
    cancel.check()?;
    let harmonics = harmonic_profile(&aligned_reference, &aligned_candidate, cancel)?;
    let harmonic_window = Window::fft(reference.sample_rate, frames, HARMONIC_N_FFT, HARMONIC_HOP);
    let harmonic_reason = harmonic_window
        .reason(HARMONIC_MIN_FRAMES)
        .or(
            (shared_ceiling <= HARMONIC_F0_RANGE.1 * HARMONIC_COUNT as f64)
                .then_some(Reason::PartialBand),
        )
        .or(harmonics
            .distance_db
            .is_none()
            .then_some(Reason::Unavailable));
    let harmonic_support = Windowed::new(
        harmonic_window,
        harmonics.distance_db.unwrap_or_default(),
        harmonic_reason,
    );
    cancel.check()?;
    let (transient, transient_support) =
        transient_metrics(&aligned_reference, &aligned_candidate, mel_reason, cancel)?;
    cancel.check()?;
    let (onset, onset_support) =
        onset_metrics(&aligned_reference, &aligned_candidate, mel_reason, cancel)?;
    let audible = reference_level.rms_dbfs >= SILENCE_DBFS
        && candidate_level.rms_dbfs >= SILENCE_DBFS
        && reference_level.peak_dbfs >= SILENCE_DBFS
        && candidate_level.peak_dbfs >= SILENCE_DBFS;
    let near_silent = reference_level.rms_dbfs < SILENCE_DBFS
        || candidate_level.rms_dbfs < SILENCE_DBFS
        || reference_level.peak_dbfs < SILENCE_DBFS
        || candidate_level.peak_dbfs < SILENCE_DBFS;
    cancel.check()?;
    let dtw_window = Window::fft(reference.sample_rate, frames, DTW_N_FFT, DTW_HOP);
    let dtw = if mode == ComparisonAlignment::ProjectClock {
        DtwMetrics {
            mean_abs_warp_ms: None,
            max_abs_warp_ms: None,
            median_signed_warp_ms: None,
            path_cost: None,
            band_ms: 0.0,
            hop_ms: 1000.0 * DTW_HOP as f64 / f64::from(reference.sample_rate),
            frames: 0,
            note: "Dynamic time warping is disabled in project-clock mode.".into(),
        }
    } else {
        dtw_metrics(&aligned_reference, &aligned_candidate, stems, cancel)?
    };
    let dtw_reason = (mode == ComparisonAlignment::ProjectClock)
        .then_some(Reason::Disabled)
        .or(dtw_window.reason(2))
        .or(mel_reason)
        .or(dtw.path_cost.is_none().then_some(Reason::Unavailable));
    let dtw_support = Windowed::new(dtw_window, dtw.clone(), dtw_reason);
    cancel.check()?;
    let (pitch, pitch_support) = pitch_metrics(
        &aligned_reference,
        &aligned_candidate,
        stems,
        audible,
        cancel,
    )?;
    cancel.check()?;
    let level = CompareLevel {
        reference: reference_level,
        candidate: candidate_level,
        delta,
    };
    let score = score(
        &level,
        &log_mel,
        &envelope,
        &body,
        &tilt,
        &third_octave,
        &mfcc,
        &lsd,
        &harmonics,
        &transient,
        &onset,
        near_silent,
        &mut warnings,
    );
    let validity_metrics = CompareMetricsValidity {
        level: CompareLevelValidity::new(reference_level_support, candidate_level_support),
        alignment: alignment_support,
        sample: sample_support,
        envelope_correlation: envelope_support,
        log_mel: log_mel_support,
        lsd: lsd_support,
        mfcc: mfcc_support,
        octave: octave_support,
        body: body_support,
        tilt: tilt_support,
        third_octave: third_support,
        transient: transient_support,
        onset: onset_support,
        harmonics: harmonic_support,
        dtw: dtw_support,
        pitch: pitch_support,
    };
    let coverage_score = CoverageScore::new(&validity_metrics, near_silent);
    if coverage_score.eligible_count < SCORE_WEIGHTS.len() {
        warnings.push(format!(
            "measurement validity score uses {} of {} eligible components",
            coverage_score.eligible_count,
            SCORE_WEIGHTS.len()
        ));
    }
    if pitch.status != "ok" {
        warnings.push(format!(
            "pitch not applicable: {}",
            pitch.reason.as_deref().unwrap_or("unknown")
        ));
    }
    cancel.check()?;
    Ok(CompareReport {
        reference: reference_info,
        candidate: candidate_info,
        candidate_source_sample_rate,
        comparison_sample_rate: reference.sample_rate,
        aligned_duration_s: frames as f64 / f64::from(reference.sample_rate),
        alignment,
        sample,
        level,
        log_mel,
        envelope_correlation: envelope,
        body,
        tilt,
        third_octave,
        mfcc,
        lsd,
        harmonics,
        transient,
        onset,
        dtw,
        pitch,
        score,
        warnings,
        measurement_validity: CompareMeasurementValidity {
            schema: SCHEMA,
            aligned_pcm_frames: frames,
            reference: reference_geometry,
            candidate: candidate_geometry,
            metrics: validity_metrics,
            score: coverage_score,
        },
    })
}

/// Compare two WAV files.
pub fn compare_wavs(
    reference: impl AsRef<Path>,
    candidate: impl AsRef<Path>,
    options: CompareOptions,
) -> Result<CompareReport, String> {
    let reference_path = reference.as_ref();
    let candidate_path = candidate.as_ref();
    let reference = prepare_comparison_wav(reference_path, None)?;
    let candidate = prepare_comparison_wav(candidate_path, None)?;
    check_comparison_budget(reference.shape(), candidate.shape(), options)?;
    let (reference_buffer, _) = reference.decode()?;
    let (candidate_buffer, _) = candidate.decode()?;
    compare_buffers(
        &reference_path.display().to_string(),
        &reference_buffer,
        &candidate_path.display().to_string(),
        &candidate_buffer,
        options,
    )
}

// ============================================================================
// Tests
// ============================================================================

/// Undefined LSD scores map to one. Infinities saturate and either signed zero
/// maps to positive zero.
fn lsd_score_term(level_matched_db: f64) -> f64 {
    let ratio = level_matched_db / LSD_SCALE_DB;
    if ratio.is_nan() {
        1.0
    } else {
        let clamped = ratio.clamp(0.0, 1.0);
        // `clamp` and `max` leave the sign of a zero unspecified (x86 keeps
        // -0.0), so the zero is normalised explicitly.
        if clamped == 0.0 { 0.0 } else { clamped }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn validity_noise(sample_rate: u32, frames: usize, gain: f64) -> AudioBuffer {
        let mut state = 123_u32;
        let channel: Vec<_> = (0..frames)
            .map(|_| {
                state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                (f64::from(state) / f64::from(u32::MAX) - 0.5) * 0.2 * gain
            })
            .collect();
        AudioBuffer {
            sample_rate,
            channels: vec![channel.clone(), channel],
        }
    }

    #[test]
    fn project_clock_measures_a_480_frame_delay_without_shifting_samples() {
        let rate = 48_000;
        let frames = 24_000;
        let delay = 480;
        let mut reference = validity_noise(rate, frames, 1.0);
        // Opposite polarity across channels would erase lag evidence in a mono fold.
        for sample in &mut reference.channels[1] {
            *sample = -*sample;
        }
        let mut candidate = reference.clone();
        for channel in &mut candidate.channels {
            channel.rotate_right(delay);
            channel[..delay].fill(0.0);
        }
        let compare = |reference, candidate| {
            compare_project_clock_buffers_cancellable(
                "reference",
                reference,
                "candidate",
                candidate,
                true,
                ComparisonCancellation::default(),
            )
            .unwrap()
        };
        for (left, right, sign) in [(&reference, &candidate, 1), (&candidate, &reference, -1)] {
            let report = compare(left, right);
            assert_eq!(report.alignment.mode, ComparisonAlignment::ProjectClock);
            assert_eq!(
                report.alignment.measured_lag_samples,
                Some(sign * delay as i64)
            );
            assert_eq!(report.alignment.measured_lag_ms, Some(sign as f64 * 10.0));
            assert_eq!(report.alignment.applied_shift_samples, 0);
            assert_eq!(report.alignment.applied_shift_ms, 0.0);
            assert_eq!(report.candidate_source_sample_rate, rate);
            assert_eq!(report.comparison_sample_rate, rate);
            let geometry = &report.measurement_validity;
            assert_eq!(geometry.aligned_pcm_frames, frames);
            for source in [&geometry.reference, &geometry.candidate] {
                assert_eq!(source.aligned_start_frame, 0);
                assert_eq!(source.aligned_end_frame_exclusive, frames);
            }
            assert!(report.sample.max_abs_difference > 0.1);
            assert_eq!(report.dtw.path_cost, None);
            assert_eq!(
                geometry.metrics.dtw.measurement.reason,
                Some(Reason::Disabled)
            );
        }

        let identical = compare(&reference, &reference);
        assert_eq!(identical.alignment.measured_lag_samples, Some(0));
        assert_eq!(identical.sample.max_abs_difference, 0.0);

        let silence = validity_noise(rate, frames, 0.0);
        let missing = compare(&reference, &silence);
        assert_eq!(missing.alignment.measured_lag_samples, None);
        assert_eq!(missing.alignment.applied_shift_samples, 0);
        assert_eq!(
            missing
                .measurement_validity
                .metrics
                .alignment
                .measured_lag_samples
                .reason(),
            Some(Reason::BelowFloor),
        );
    }

    #[test]
    fn measurement_validity_distinguishes_windows_floors_and_disabled_peaks() {
        let schema = "oc.audio_measurement_validity.v1";
        for rate in [44_100, 48_000] {
            for frames in [rate as usize / 5, 16_383, 16_384, 16_385] {
                let buffer = validity_noise(rate, frames, 1.0);
                let wire = serde_json::to_value(analyze_buffer("noise", &buffer)).unwrap();
                let validity = &wire["measurement_validity"];
                let octave = &validity["metrics"]["octave"];
                let peaks = &validity["metrics"]["spectral_peaks"];
                let rms = &validity["metrics"]["rms_dbfs"];
                let complete = frames >= 16_384;
                assert_eq!(validity["schema"], schema);
                assert_eq!(validity["pcm_frames"], frames);
                assert_eq!(octave["fft_size"], 16_384);
                assert_eq!(octave["hop_frames"], 8_192);
                assert_eq!(octave["analysis_frame_count"], u32::from(complete));
                assert_eq!(octave["valid"], complete);
                assert_eq!(peaks["valid"], complete);
                assert_eq!(rms["valid"], true);
                assert_eq!(rms["value"], wire["level"]["rms_dbfs"]);
                assert!(rms["value"].as_f64().unwrap() > -30.0);
                assert_eq!(wire["octave"]["energy_db"].as_array().unwrap().len(), 10);
                if complete {
                    let high = &octave["bands"][9];
                    assert_eq!(high["center_hz"], 16_000.0);
                    if rate == 44_100 {
                        assert_eq!(high["reason"], "partial_band");
                        assert_eq!(high["observed_hz"][1], 22_050.0);
                        assert!(high["coverage"].as_f64().unwrap() < 1.0);
                    } else {
                        assert_eq!(high["valid"], true);
                        assert_eq!(high["coverage"], 1.0);
                    }
                } else {
                    assert_eq!(octave["reason"], "insufficient_frames");
                    assert_eq!(peaks["reason"], "insufficient_frames");
                    assert_eq!(octave.get("value"), Some(&serde_json::Value::Null));
                    assert!(!wire["warnings"].as_array().unwrap().is_empty());
                }
            }
        }

        let silence = validity_noise(48_000, 16_384, 0.0);
        let wire = serde_json::to_value(analyze_buffer("silence", &silence)).unwrap();
        let metrics = &wire["measurement_validity"]["metrics"];
        assert_eq!(metrics["octave"]["analysis_frame_count"], 1);
        assert_eq!(metrics["octave"]["bands"][0]["reason"], "below_floor");
        assert_eq!(metrics["octave"]["bands"][0]["upper_bound_db"], -120.0);
        assert_eq!(metrics["spectral_peaks"]["reason"], "below_floor");
        assert_eq!(wire["level"]["integrated_lufs"], serde_json::Value::Null);

        let disabled =
            serde_json::to_value(analyze_buffer_with_peaks("silence", &silence, 0)).unwrap();
        assert_eq!(
            disabled["measurement_validity"]["metrics"]["spectral_peaks"]["reason"],
            "disabled"
        );
        assert_eq!(disabled["spectral_peaks"]["peaks"], serde_json::json!([]));

        let mut mono = validity_noise(16_000, 16_384, 1.0);
        mono.channels.truncate(1);
        let wire = serde_json::to_value(analyze_buffer("mono", &mono)).unwrap();
        let metrics = &wire["measurement_validity"]["metrics"];
        assert_eq!(metrics["stereo"]["reason"], "missing_channel");
        assert_eq!(metrics["octave"]["bands"][9]["reason"], "out_of_band");
        assert_eq!(metrics["octave"]["bands"][9]["coverage"], 0.0);
    }

    #[test]
    fn measurement_validity_masks_short_comparisons_and_keeps_measured_zero() {
        for rate in [44_100, 48_000] {
            for frames in [1_024, 2_047, rate as usize / 5, rate as usize / 2] {
                let reference = validity_noise(rate, frames, 1.0);
                let candidate = validity_noise(rate, frames, 0.5);
                let report = compare_buffers(
                    "reference",
                    &reference,
                    "candidate",
                    &candidate,
                    CompareOptions::default(),
                )
                .unwrap();
                assert_eq!(report.alignment.lag_samples, 0);
                assert!((report.level.delta.rms_dbfs.unwrap() + 6.0206).abs() < 0.01);
                assert!(report.score.value.is_finite());
                let wire = serde_json::to_value(report).unwrap();
                let validity = &wire["measurement_validity"];
                let metrics = &validity["metrics"];
                let components = &validity["score"]["components"];
                assert!(wire.get("valid").is_none());
                assert_eq!(validity["schema"], "oc.audio_measurement_validity.v1");
                assert_eq!(validity["aligned_pcm_frames"], frames);
                assert_eq!(metrics["log_mel"]["valid"], frames >= 2_048);
                assert_eq!(metrics["lsd"]["valid"], frames >= 2_048);
                assert_eq!(metrics["mfcc"]["valid"], frames >= 2_560);
                assert_eq!(
                    wire["third_octave"]["delta_db"].as_array().unwrap().len(),
                    30
                );
                let third = &metrics["third_octave"];
                assert_eq!(third["bands"].as_array().unwrap().len(), 30);
                for key in ["body", "tilt", "third_octave"] {
                    assert_eq!(metrics[key]["valid"], frames >= 16_384);
                    if frames < 16_384 {
                        assert_eq!(metrics[key]["reason"], "insufficient_frames");
                        assert_eq!(components[key].get("term"), Some(&serde_json::Value::Null));
                    }
                }
                for (index, band) in third["bands"].as_array().unwrap().iter().enumerate() {
                    let delta = &band["delta"];
                    // At 44.1 kHz the upper edge of the 20 kHz band exceeds Nyquist.
                    if rate == 44_100 && index == 29 {
                        assert_eq!(delta["reason"], "partial_band");
                        assert_eq!(delta.get("value"), Some(&serde_json::Value::Null));
                    } else if frames < 16_384 {
                        assert_eq!(delta["valid"], false);
                        assert_eq!(delta["reason"], "insufficient_frames");
                        assert_eq!(delta.get("value"), Some(&serde_json::Value::Null));
                        // Only the compatibility payload carries numeric placeholders.
                        assert_eq!(wire["third_octave"]["delta_db"][index], 0.0);
                    } else {
                        assert_eq!(delta["valid"], true, "rate={rate} band={index}");
                        assert!((delta["value"].as_f64().unwrap() + 6.0206).abs() < 0.01);
                    }
                }
                if frames < 2_048 {
                    for key in ["spectral", "lsd"] {
                        assert_eq!(components[key].get("term"), Some(&serde_json::Value::Null));
                    }
                }
                if frames == 1_024 {
                    assert_eq!(
                        components["density"].get("term"),
                        Some(&serde_json::Value::Null)
                    );
                }
            }

            let source = validity_noise(rate, rate as usize / 2, 1.0);
            let report =
                compare_buffers("left", &source, "right", &source, CompareOptions::default())
                    .unwrap();
            let wire = serde_json::to_value(report).unwrap();
            let delta =
                &wire["measurement_validity"]["metrics"]["third_octave"]["bands"][0]["delta"];
            assert_eq!(delta["valid"], true);
            assert_eq!(delta.get("value"), Some(&serde_json::json!(0.0)));
        }
    }

    #[test]
    fn measurement_validity_preserves_floor_bounds_and_score_coverage() {
        let short_silence = validity_noise(48_000, 1_024, 0.0);
        let report = compare_buffers(
            "silence",
            &short_silence,
            "silence",
            &short_silence,
            CompareOptions::default(),
        )
        .unwrap();
        let masked = &report.measurement_validity.score;
        assert_eq!(masked.eligible_count, 0);
        assert_eq!(masked.eligible_weight, 0.0);
        assert_eq!(masked.value, None);
        assert_eq!(report.score.value, 0.0);

        let silence = validity_noise(48_000, 2_048, 0.0);
        let report = compare_buffers(
            "silence",
            &silence,
            "silence",
            &silence,
            CompareOptions::default(),
        )
        .unwrap();
        let onset = &report.measurement_validity.metrics.onset;
        assert_eq!(onset.reference_count.value, Some(0));
        assert_eq!(onset.candidate_count.value, Some(0));
        assert_eq!(onset.density_ratio_db.value(), None);
        assert_eq!(
            report.measurement_validity.score.components["density"].term,
            Some(0.0)
        );

        let signal = validity_noise(48_000, 9_600, 1.0);
        let attenuated = validity_noise(48_000, 9_600, 0.5);
        let report = compare_buffers(
            "signal",
            &signal,
            "attenuated",
            &attenuated,
            CompareOptions::default(),
        )
        .unwrap();
        let validity = &report.measurement_validity;
        let masked = &validity.score;
        assert!(masked.eligible_weight > 0.0 && masked.eligible_weight < masked.total_weight);
        let terms: Vec<_> = masked
            .components
            .values()
            .filter(|component| component.eligible)
            .collect();
        let expected_weight: f64 = terms.iter().map(|component| component.weight).sum();
        let weighted_terms: f64 = terms
            .iter()
            .map(|component| component.term.unwrap() * component.weight)
            .sum();
        assert_eq!(terms.len(), masked.eligible_count);
        assert!((masked.eligible_weight - expected_weight).abs() < 1e-12);
        assert!(
            (masked.value.unwrap() - 100.0 * (1.0 - weighted_terms / expected_weight)).abs()
                < 1e-12
        );
        assert_eq!(masked.components["level"].term, Some(1.0));
        assert_eq!(masked.components["body"].term, None);
        assert!((validity.metrics.body.peak.bands[0].delta.value().unwrap() + 6.0206).abs() < 0.01);
        assert_eq!(report.body.low.peak_delta_db, Some(0.0));
        for historical_score in [
            report.score.value,
            report.score.previous_value,
            report.score.legacy_value,
        ] {
            assert!(historical_score.is_finite());
        }

        let signal = validity_noise(48_000, 24_000, 1.0);
        let silence = validity_noise(48_000, 24_000, 0.0);
        for (reference, candidate, floor_on_reference) in
            [(&silence, &signal, true), (&signal, &silence, false)]
        {
            let report = compare_buffers(
                "reference",
                reference,
                "candidate",
                candidate,
                CompareOptions::default(),
            )
            .unwrap();
            let metrics = &report.measurement_validity.metrics;
            let delta = &metrics.third_octave.octave.bands[0].delta;
            assert_eq!(delta.reason(), Some(Reason::BelowFloor));
            assert_eq!(delta.value(), None);
            let bound = if floor_on_reference {
                assert_eq!(delta.upper_bound_db, None);
                delta.lower_bound_db.unwrap()
            } else {
                assert_eq!(delta.lower_bound_db, None);
                -delta.upper_bound_db.unwrap()
            };
            assert!(bound > 0.0);
            assert_eq!(metrics.lsd.measurement.reason, Some(Reason::BelowFloor));
            assert_eq!(
                report.measurement_validity.score.components["body"].term,
                None
            );
        }
    }

    #[test]
    fn measurement_validity_keeps_native_and_aligned_geometry() {
        let reference = validity_noise(48_000, 24_000, 1.0);
        let candidate = validity_noise(44_100, 22_050, 1.0);
        let report = compare_buffers(
            "reference",
            &reference,
            "candidate",
            &candidate,
            CompareOptions {
                allow_mismatch: true,
                ..CompareOptions::default()
            },
        )
        .unwrap();
        let validity = &report.measurement_validity;
        let candidate = &validity.candidate;
        assert_eq!(candidate.sample_rate_hz, 44_100);
        assert_eq!(candidate.pcm_frames, 22_050);
        assert_eq!(candidate.comparison_sample_rate_hz, 48_000);
        assert_eq!(candidate.level_pcm_frames, 24_000);
        assert_eq!(candidate.nyquist_ceiling_hz, 22_050.0);
        assert_eq!(candidate.source_bandwidth_hz, None);
        assert_eq!(
            candidate.aligned_start_frame,
            report.alignment.lag_samples.max(0) as usize
        );
        assert_eq!(
            validity.reference.aligned_start_frame,
            (-report.alignment.lag_samples).max(0) as usize
        );
        for geometry in [&validity.reference, candidate] {
            assert_eq!(
                geometry.aligned_end_frame_exclusive - geometry.aligned_start_frame,
                validity.aligned_pcm_frames
            );
        }
        let high = &validity.metrics.octave.bands[9];
        assert_eq!(high.reference_coverage.coverage, 1.0);
        assert!(high.candidate_coverage.coverage < 1.0);
        assert_eq!(high.candidate_coverage.observed_hz.unwrap()[1], 22_050.0);
        assert_eq!(high.delta.reason(), Some(Reason::PartialBand));
        assert_eq!(
            validity.metrics.lsd.measurement.reason,
            Some(Reason::PartialBand)
        );
        assert_eq!(validity.metrics.tilt.high_eligible_bands, 2);
        assert!(validity.metrics.tilt.tilt_db.measurement.valid);
    }

    #[test]
    fn measurement_validity_rejects_a_band_between_bins() {
        let window = Window::fft(48_000, 16_384, 16_384, 8_192);
        let empty = BandCoverage::new([40.0, 41.0], window, 24_000.0);
        assert_eq!(empty.observed_hz, None);
        assert_eq!(empty.coverage, 0.0);
        assert_eq!(empty.reason(), Some(Reason::OutOfBand));
        let containing_bin = BandCoverage::new([40.0, 41.1], window, 24_000.0);
        assert_eq!(containing_bin.coverage, 1.0);
    }

    #[test]
    fn measurement_validity_level_windows_use_meter_hops() {
        for rate in [44_100, 48_000] {
            let boundary = rate as usize * 2 / 5;
            for frames in [boundary - 1, boundary] {
                let (level, support) =
                    level_window_measurement_validity(&validity_noise(rate, frames, 1.0));
                let integrated = support.metrics.level.unwrap().integrated_lufs;
                assert_eq!(integrated.window.sample_rate_hz, 48_000);
                assert_eq!(integrated.window.window_frames, 19_200);
                assert_eq!(integrated.window.hop_frames, 4_800);
                assert_eq!(
                    integrated.window.analysis_frame_count,
                    usize::from(frames == boundary)
                );
                assert_eq!(integrated.reading.value(), level.integrated_lufs);
                assert_eq!(integrated.reading.measurement.valid, frames == boundary);
            }
        }
    }

    #[test]
    fn lsd_score_term_preserves_nonfinite_and_boundary_behavior() {
        for (input, expected) in [
            (f64::NAN, 1.0),
            (f64::INFINITY, 1.0),
            (f64::NEG_INFINITY, 0.0),
            (-1.0, 0.0),
            (0.0, 0.0),
            (LSD_SCALE_DB * 0.5, 0.5),
            (LSD_SCALE_DB, 1.0),
            (LSD_SCALE_DB * 2.0, 1.0),
        ] {
            assert_eq!(lsd_score_term(input), expected);
        }
        for zero in [0.0, -0.0] {
            assert_eq!(lsd_score_term(zero).to_bits(), 0.0_f64.to_bits());
        }
    }

    #[test]
    fn short_alignment_search_cannot_run_past_its_frames() {
        let onset = [0.0, 0.8, 0.1, 0.3, 0.9, 0.0];
        let FluxShift {
            correlation, lag, ..
        } = best_shift(&onset, &onset, 150, ComparisonCancellation::default()).unwrap();
        assert_eq!(lag, 0);
        assert!((correlation - 1.0).abs() < 1e-12);
    }

    #[test]
    fn true_peak_estimate_sees_intersample_overshoot() {
        let rate = 48_000;
        let mut samples = Vec::with_capacity(rate as usize * 2);
        for index in 0..rate as usize {
            let value = (2.0 * std::f64::consts::PI * 12_000.0 * index as f64 / f64::from(rate)
                + std::f64::consts::FRAC_PI_4)
                .sin() as f32;
            samples.extend_from_slice(&[value, value]);
        }
        let sample_peak = samples
            .iter()
            .fold(0.0_f32, |peak, value| peak.max(value.abs()));
        let true_peak = 10.0_f64.powf(true_peak_dbfs(&samples) / 20.0);
        assert!(true_peak > f64::from(sample_peak) + 0.01);
        assert!(true_peak <= 1.01);
    }

    #[test]
    fn true_peak_estimate_agrees_with_the_limiter_detector() {
        use crate::dsp::AudioEffect;
        use oc_dsp::limiter::Limiter;
        for (frequency, phase) in [
            (12_000.0, std::f64::consts::FRAC_PI_4),
            (997.0, 0.31),
            (19_000.0, 0.7),
        ] {
            let mut samples = Vec::with_capacity(48_000 * 2);
            for index in 0..48_000 {
                let value = (2.0 * std::f64::consts::PI * frequency * index as f64 / 48_000.0
                    + phase)
                    .sin() as f32;
                samples.extend_from_slice(&[value, -value * 0.7]);
            }
            let estimate = true_peak_dbfs(&samples);
            let mut limiter = Limiter::new(48_000);
            limiter.set_param("ceiling", 0.0);
            let mut copy = samples.clone();
            let padding = (limiter.latency_samples() as usize).max(TRUE_PEAK_TAPS - 1);
            copy.resize(samples.len() + padding * 2, 0.0);
            limiter.process(&mut copy, 48_000);
            let detector = limiter.max_input_peak_dbfs();
            assert!(
                (estimate - detector).abs() < 1e-9,
                "{frequency} Hz: analysis {estimate} vs detector {detector}"
            );
            // The limiter must not alter a signal that sits below the ceiling.
            if estimate < -0.5 {
                let delay = limiter.latency_samples() as usize * 2;
                assert_eq!(&copy[delay..delay + samples.len()], samples.as_slice());
            }
        }
    }

    #[test]
    fn true_peak_drains_short_and_multichannel_inputs_at_eof() {
        for leading_frames in [0, 4095] {
            let mut stereo = vec![0.0_f32; leading_frames * 2];
            stereo.extend([0.0, -0.94, 0.0, -0.94]);
            let mut padded = stereo.clone();
            padded.resize(stereo.len() + (TRUE_PEAK_TAPS - 1) * 2, 0.0);
            let estimate = true_peak_dbfs(&stereo);
            assert!((estimate - 1.40).abs() < 0.02, "{estimate} dBTP");
            assert_eq!(estimate, true_peak_dbfs(&padded));

            let signal = stereo.chunks_exact(2).map(|frame| f64::from(frame[1]));
            for count in [1, 2, 3, 4] {
                let mut channels = vec![vec![0.0; stereo.len() / 2]; count - 1];
                channels.push(signal.clone().collect());
                let buffer = AudioBuffer {
                    sample_rate: 48_000,
                    channels,
                };
                assert_eq!(true_peak_buffer(&buffer), estimate);
                assert_eq!(buffer.frames(), stereo.len() / 2);
            }
        }
        assert_eq!(true_peak_dbfs(&[]), NEG_INF_DB);
        assert_eq!(true_peak_dbfs(&[0.0; 4]), NEG_INF_DB);
        let silent = AudioBuffer {
            sample_rate: 48_000,
            channels: vec![vec![0.0; 2]; 4],
        };
        assert_eq!(true_peak_buffer(&silent), NEG_INF_DB);
    }

    fn sine_buffer(frequency: f64, amplitude: f64, seconds: f64, rate: u32) -> AudioBuffer {
        let frames = (seconds * f64::from(rate)).round() as usize;
        let channel: Vec<f64> = (0..frames)
            .map(|index| {
                amplitude
                    * (2.0 * std::f64::consts::PI * frequency * index as f64 / f64::from(rate))
                        .sin()
            })
            .collect();
        AudioBuffer {
            sample_rate: rate,
            channels: vec![channel],
        }
    }

    fn stereo(left: Vec<f64>, right: Vec<f64>) -> AudioBuffer {
        AudioBuffer {
            sample_rate: 48_000,
            channels: vec![left, right],
        }
    }

    fn silence(rate: u32, seconds: f64) -> Vec<f64> {
        vec![0.0; (seconds * f64::from(rate)).round() as usize]
    }

    /// Deterministic broadband noise fills every mel band above the 80 dB
    /// floor so a gain change only shifts the level, not the spectral shape.
    fn broadband_buffer(amplitude: f64, seconds: f64, rate: u32) -> AudioBuffer {
        let frames = (seconds * f64::from(rate)).round() as usize;
        let mut state = 0x2545_f491_4f6c_dd1du64;
        let mut channel = Vec::with_capacity(frames);
        for _ in 0..frames {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            let value = (state >> 11) as f64 / (1u64 << 53) as f64;
            channel.push(amplitude * (value * 2.0 - 1.0));
        }
        AudioBuffer {
            sample_rate: rate,
            channels: vec![channel],
        }
    }

    #[test]
    fn level_metrics_match_analytic_sine() {
        let buffer = sine_buffer(1000.0, 0.5, 2.0, 48_000);
        let level = level_metrics(&buffer);
        assert!((level.peak_dbfs - -6.0206).abs() < 0.001, "{level:?}");
        assert!((level.rms_dbfs - -9.0309).abs() < 0.001, "{level:?}");
        assert!((level.crest_db - 3.0103).abs() < 0.001, "{level:?}");
        let lufs = level.integrated_lufs.expect("lufs");
        assert!((lufs - -9.02).abs() < 0.1, "{lufs}");
    }

    #[test]
    fn lufs_survives_a_44_1_khz_source() {
        let buffer = sine_buffer(1000.0, 0.5, 2.0, 44_100);
        let lufs = level_metrics(&buffer).integrated_lufs.expect("lufs");
        assert!((lufs - -9.02).abs() < 0.2, "{lufs}");
    }

    #[test]
    fn integrated_loudness_applies_both_gates_to_the_final_mean() {
        let power = |lufs: f64| 10.0_f64.powf((lufs - LOUDNESS_OFFSET_LU) / 10.0);
        let meter_for_hops = |hops: &[f64]| {
            let mut meter = Loudness::default();
            for &lufs in hops {
                for _ in 0..HOP_FRAMES {
                    meter.push(power(lufs));
                }
            }
            meter.integrated()
        };
        // Of the five moving windows, only the first two clear the
        // absolute gate. The relative threshold lies below the absolute one.
        let expected =
            LOUDNESS_OFFSET_LU + 10.0 * ((7.0 * power(-68.0) + power(-75.0)) / 8.0).log10();
        let actual =
            meter_for_hops(&[-68.0, -68.0, -68.0, -68.0, -75.0, -75.0, -75.0, -75.0]).unwrap();
        assert!((actual - expected).abs() < 1e-9, "{actual} vs {expected}");

        // All five windows clear the absolute gate, but only the first four
        // clear the relative gate.
        let expected =
            LOUDNESS_OFFSET_LU + 10.0 * ((10.0 * power(-20.0) + 6.0 * power(-35.0)) / 16.0).log10();
        let actual =
            meter_for_hops(&[-20.0, -20.0, -20.0, -20.0, -35.0, -35.0, -35.0, -35.0]).unwrap();
        assert!((actual - expected).abs() < 1e-9, "{actual} vs {expected}");

        assert_eq!(meter_for_hops(&[-70.0001; 4]), None);
        let above = meter_for_hops(&[-69.9999; 4]).unwrap();
        assert!((above - -69.9999).abs() < 1e-9);
        let mut meter = Loudness::default();
        for _ in 0..(4 * HOP_FRAMES - 1) {
            meter.push(power(-68.0));
        }
        assert_eq!(meter.integrated(), None);
        meter.push(power(-68.0));
        assert!((meter.integrated().unwrap() - -68.0).abs() < 1e-9);
    }

    /// The live short-term meter is the file meter's own measurement: on a
    /// steady tone the streamed 3 s reading equals the loudest 3 s window.
    #[test]
    fn streaming_short_term_loudness_matches_the_file_meter() {
        for rate in [48_000, 44_100] {
            let single = sine_buffer(1_000.0, 0.5, 4.0, rate);
            let channel = single.channels[0].clone();
            let dual = stereo(channel.clone(), channel.clone());
            let file = loudness(&dual)
                .short_term_max()
                .expect("the file meter reads");
            let mut live = oc_dsp::loudness::ShortTermLoudness::new(rate);
            let mut interleaved = Vec::with_capacity(channel.len() * 2);
            for sample in &channel {
                interleaved.push(*sample as f32);
                interleaved.push(*sample as f32);
            }
            for chunk in interleaved.chunks(4_096 * 2) {
                live.push_interleaved(chunk);
            }
            let live = live.lufs().expect("the live meter reads");
            // The file meter resamples a non-48 kHz source with a 32-tap
            // windowed sinc, which carries its own few tenths of a dB there;
            // see `lufs_survives_a_44_1_khz_source`. The live meter filters at
            // the stream's own rate, so it is compared tightly at 48 kHz.
            let tolerance = if rate == 48_000 { 0.1 } else { 0.4 };
            assert!(
                (live - file).abs() < tolerance,
                "rate {rate}: live {live} LUFS against file {file} LUFS"
            );
        }
    }

    /// The live meter is rate-aware: the same tone reads the same at 44.1 kHz
    /// as at 48 kHz, because the K-weighting is derived at the stream's rate.
    #[test]
    fn streaming_loudness_does_not_depend_on_the_stream_rate() {
        fn reading(rate: u32) -> f64 {
            let single = sine_buffer(1_000.0, 0.5, 4.0, rate);
            let channel = single.channels[0].clone();
            let mut live = oc_dsp::loudness::ShortTermLoudness::new(rate);
            let mut interleaved = Vec::with_capacity(channel.len() * 2);
            for sample in &channel {
                interleaved.push(*sample as f32);
                interleaved.push(*sample as f32);
            }
            for chunk in interleaved.chunks(4_096 * 2) {
                live.push_interleaved(chunk);
            }
            live.lufs().expect("the live meter reads")
        }
        let difference = (reading(48_000) - reading(44_100)).abs();
        assert!(difference < 0.1, "rates differ by {difference} LU");
    }

    #[test]
    fn dual_mono_is_three_lu_louder_than_mono() {
        let mono = sine_buffer(1000.0, 0.5, 2.0, 48_000);
        let channel = mono.channels[0].clone();
        let dual = stereo(channel.clone(), channel);
        let mono_lufs = level_metrics(&mono).integrated_lufs.unwrap();
        let dual_lufs = level_metrics(&dual).integrated_lufs.unwrap();
        assert!((dual_lufs - mono_lufs - 3.0103).abs() < 0.05);
        assert!((level_metrics(&dual).rms_dbfs - level_metrics(&mono).rms_dbfs).abs() < 0.001);
    }

    #[test]
    fn octave_band_energy_is_analytic_for_a_sine() {
        let buffer = sine_buffer(1000.0, 0.5, 1.0, 48_000);
        let energies = octave_energies(&buffer);
        let index = OCTAVE_CENTERS
            .iter()
            .position(|center| (*center - 1000.0).abs() < 1.0)
            .unwrap();
        // A 0.5-amplitude sine has -9.03 dB mean square and all of its energy is
        // inside the 707-1414 Hz octave band.
        assert!((energies[index] - -9.0309).abs() < 1.5, "{energies:?}");
        let neighbour = energies[index + 1];
        assert!(neighbour < -40.0, "{energies:?}");
    }

    #[test]
    fn mono_fold_octaves_distinguish_preserved_energy_from_silence() {
        let mono = sine_buffer(63.0, 0.25, 0.5, 8_000);
        assert!(mono_fold_octaves(&mono).is_err());
        let channel = &mono.channels[0];
        let dual_mono = AudioBuffer {
            sample_rate: 8_000,
            channels: vec![channel.clone(), channel.clone()],
        };
        let report = mono_fold_octaves(&dual_mono).unwrap();
        assert_eq!(report.resolution_hz, 8_000.0 / 2_048.0);
        assert!(report.bands.iter().all(|band| band.center_hz < 4_000.0));
        let sub = report
            .bands
            .iter()
            .find(|band| band.center_hz == 63.0)
            .unwrap();
        assert_eq!(sub.loss_db, Some(0.0));
        assert!(!sub.mono_at_floor);

        let silence = AudioBuffer {
            sample_rate: 8_000,
            channels: vec![vec![0.0; 4_000]; 2],
        };
        let report = mono_fold_octaves(&silence).unwrap();
        assert!(
            report
                .bands
                .iter()
                .all(|band| band.loss_db.is_none() && band.mono_at_floor)
        );
    }

    #[test]
    fn stereo_correlation_and_mid_side_track_phase() {
        let left = sine_buffer(1000.0, 0.5, 1.0, 48_000).channels.remove(0);
        let (same, _) = stereo_metrics(&stereo(left.clone(), left.clone()));
        assert!((same.correlation.unwrap() - 1.0).abs() < 1e-9);
        let inverted = stereo(left.clone(), left.iter().map(|value| -value).collect());
        let (metrics, _) = stereo_metrics(&inverted);
        assert!((metrics.correlation.unwrap() + 1.0).abs() < 1e-9);
        assert!(metrics.mid_side_ratio_db.unwrap() < -50.0);
        let (mono, _) = super::stereo_metrics(&sine_buffer(1000.0, 0.5, 1.0, 48_000));
        assert!(mono.correlation.is_none());
    }

    #[test]
    fn silence_and_section_boundaries_are_detected() {
        let rate = 48_000;
        let mut channel = silence(rate, 0.5);
        channel.extend(
            sine_buffer(1000.0, 0.5, 0.5, rate).channels[0]
                .iter()
                .copied(),
        );
        channel.extend(silence(rate, 0.5));
        let buffer = AudioBuffer {
            sample_rate: rate,
            channels: vec![channel],
        };
        let (silence_regions, sections, _, _) = silence_and_sections(&buffer);
        assert_eq!(sections.len(), 1, "{sections:?}");
        assert!((sections[0].start_s - 0.5).abs() < 0.03, "{sections:?}");
        assert!((sections[0].end_s - 1.0).abs() < 0.03, "{sections:?}");
        assert_eq!(silence_regions.len(), 2, "{silence_regions:?}");
        assert!(silence_regions[0].start_s.abs() < 0.03);
        assert!((silence_regions[0].end_s - 0.5).abs() < 0.03);
        assert!((silence_regions[1].start_s - 1.0).abs() < 0.03);
        assert!((silence_regions[1].duration_s - 0.5).abs() < 0.05);
    }

    #[test]
    fn analysis_levels_are_the_meter_levels() {
        let mono = sine_buffer(1000.0, 0.5, 2.0, 48_000);
        // WAV analysis reads f32; quantize first so both paths see the same bits.
        let channel: Vec<f64> = mono.channels[0]
            .iter()
            .map(|sample| f64::from(*sample as f32))
            .collect();
        let buffer = stereo(channel.clone(), channel);
        let report = analyze_buffer("tone.wav", &buffer);
        let interleaved: Vec<f32> = (0..buffer.frames())
            .flat_map(|frame| {
                [
                    buffer.channels[0][frame] as f32,
                    buffer.channels[1][frame] as f32,
                ]
            })
            .collect();
        let meter = measure_stereo_interleaved(&interleaved, 48_000);
        assert_eq!(report.level.peak_dbfs, meter.peak_dbfs);
        assert_eq!(report.level.rms_dbfs, meter.rms_dbfs);
        assert_eq!(report.level.crest_db, meter.crest_db);
        assert_eq!(report.level.integrated_lufs, meter.integrated_lufs);
    }

    #[test]
    fn borrowed_stereo_measurement_matches_deinterleaved_levels() {
        for (rate, frames) in [(0, 8193), (44_100, 18_000), (48_000, 144_031)] {
            let mut samples = Vec::with_capacity(frames * 2 + 1);
            for frame in 0..frames {
                let x = (frame as f64 * 0.13).sin() as f32;
                let y = (frame as f64 * 0.091).cos() as f32;
                samples.extend([0.23 * x + 0.06 * y, -0.11 * x + 0.17 * y]);
            }
            let buffer = AudioBuffer {
                sample_rate: rate,
                channels: (0..2)
                    .map(|channel| {
                        samples
                            .chunks_exact(2)
                            .map(|frame| f64::from(frame[channel]))
                            .collect()
                    })
                    .collect(),
            };
            samples.push(f32::MAX);
            let borrowed = measure_stereo_interleaved(&samples, rate);
            let deinterleaved = level_metrics(&buffer);
            assert_eq!(borrowed.peak_dbfs, deinterleaved.peak_dbfs);
            assert_eq!(borrowed.rms_dbfs, deinterleaved.rms_dbfs);
            assert_eq!(borrowed.crest_db, deinterleaved.crest_db);
            assert_eq!(borrowed.integrated_lufs, deinterleaved.integrated_lufs);
            assert_eq!(
                borrowed.short_term_max_lufs,
                deinterleaved.short_term_max_lufs
            );
        }
    }

    #[test]
    fn borrowed_stereo_measurement_checks_cancellation_during_scan() {
        let samples = vec![0.25; 16_384];
        let checks = std::cell::Cell::new(0);
        let stopped = || {
            checks.set(checks.get() + 1);
            checks.get() == 3
        };
        let result = measure_stereo_interleaved_cancellable(
            &samples,
            48_000,
            ComparisonCancellation::new(&stopped),
        );
        assert_eq!(result.unwrap_err(), "Audio comparison cancelled");
        let always_stopped = || true;
        let empty = measure_stereo_interleaved_cancellable(
            &[],
            48_000,
            ComparisonCancellation::new(&always_stopped),
        );
        assert_eq!(empty.unwrap_err(), "Audio comparison cancelled");
    }

    #[test]
    fn analysis_reports_true_peak_and_the_fundamental_peak() {
        let buffer = sine_buffer(1200.0, 0.5, 1.0, 48_000);
        let report = analyze_buffer("tone.wav", &buffer);
        assert!(
            report.true_peak_dbfs >= report.level.peak_dbfs,
            "{report:?}"
        );
        assert!(report.spectral_peaks.resolution_hz > 0.0);
        let loudest = report
            .spectral_peaks
            .peaks
            .first()
            .expect("a spectral peak");
        assert!((loudest.frequency_hz - 1200.0).abs() < 5.0, "{loudest:?}");
        assert!(loudest.relative_db.abs() < 1e-9);
    }

    #[test]
    fn spectral_peaks_rank_by_level() {
        let low = sine_buffer(500.0, 0.4, 2.0, 48_000);
        let high = sine_buffer(3000.0, 0.05, 2.0, 48_000);
        let channel: Vec<f64> = low.channels[0]
            .iter()
            .zip(&high.channels[0])
            .map(|(low, high)| low + high)
            .collect();
        let report = analyze_buffer(
            "two-tone.wav",
            &AudioBuffer {
                sample_rate: 48_000,
                channels: vec![channel],
            },
        );
        let peaks = &report.spectral_peaks.peaks;
        assert!(peaks.len() >= 2, "{peaks:?}");
        assert!((peaks[0].frequency_hz - 500.0).abs() < 5.0, "{peaks:?}");
        assert!((peaks[1].frequency_hz - 3000.0).abs() < 10.0, "{peaks:?}");
        assert!(peaks[1].relative_db < -10.0, "{peaks:?}");
    }

    #[test]
    fn wav_roundtrip_preserves_level() {
        let dir = std::env::temp_dir().join(format!("oc-analysis-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("tone.wav");
        let buffer = sine_buffer(1000.0, 0.5, 1.0, 48_000);
        let stereo: Vec<f32> = buffer.channels[0]
            .iter()
            .flat_map(|&sample| [sample as f32, sample as f32])
            .collect();
        crate::wav::write_stereo_wav(&path, &stereo, 48_000).unwrap();
        let read = read_wav(&path).unwrap();
        assert_eq!(read.sample_rate, 48_000);
        assert_eq!(read.channel_count(), 2);
        let level = level_metrics(&read);
        assert!((level.peak_dbfs - -6.0206).abs() < 0.01, "{level:?}");
        assert!((level.rms_dbfs - -9.0309).abs() < 0.01, "{level:?}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn comparison_cancellation_interrupts_active_spectral_analysis() {
        let input = sine_buffer(440.0, 0.25, 1.0, 48_000);
        let checkpoints = std::cell::Cell::new(0);
        let cancelled = || {
            checkpoints.set(checkpoints.get() + 1);
            checkpoints.get() == 45
        };
        let result = estimate_alignment(
            &input,
            &input,
            false,
            None,
            ComparisonCancellation::new(&cancelled),
        );
        assert_eq!(result.unwrap_err(), "Audio comparison cancelled");
        assert_eq!(checkpoints.get(), 45);
        assert_eq!(
            compare_buffers(
                "reference.wav",
                &input,
                "candidate.wav",
                &input,
                CompareOptions::default()
            )
            .unwrap()
            .score
            .value,
            100.0
        );
    }

    #[test]
    fn comparison_cancellation_interrupts_repeated_spectral_sweeps() {
        let input = sine_buffer(440.0, 0.25, 1.0, 48_000);
        let checks = std::cell::Cell::new(0);
        let stop = || {
            checks.set(checks.get() + 1);
            checks.get() == 3
        };
        let cancel = ComparisonCancellation::new(&stop);
        assert!(matches!(
            mfcc_metrics(&input, &input, None, cancel),
            Err("Audio comparison cancelled")
        ));
        checks.set(0);
        assert!(matches!(
            lsd_metrics(&input, &input, None, cancel),
            Err("Audio comparison cancelled")
        ));
        checks.set(0);
        assert!(matches!(
            third_octave_table(&input, &input, [24_000.0; 2], cancel),
            Err("Audio comparison cancelled")
        ));
        checks.set(0);
        assert!(matches!(
            harmonic_profile(&input, &input, cancel),
            Err("Audio comparison cancelled")
        ));
        checks.set(0);
        assert!(matches!(
            onset_metrics(&input, &input, None, cancel),
            Err("Audio comparison cancelled")
        ));
        checks.set(0);
        assert!(
            matches!(body_metrics(&input, &input, [24_000.0; 2], cancel), Err(error) if error == "Audio comparison cancelled")
        );
    }

    #[test]
    fn identical_renders_score_one_hundred() {
        let buffer = sine_buffer(440.0, 0.4, 2.0, 48_000);
        let report = compare_buffers(
            "a.wav",
            &buffer,
            "b.wav",
            &buffer,
            CompareOptions::default(),
        )
        .unwrap();
        assert!(
            (report.score.value - 100.0).abs() < 1e-9,
            "{:?}",
            report.score
        );
        assert!(report.log_mel.mean_abs_delta_db <= 1e-9);
        assert!((report.envelope_correlation.correlation.unwrap() - 1.0).abs() < 1e-9);
        assert!(report.level.delta.integrated_lufs.unwrap().abs() < 1e-9);
    }

    #[test]
    fn gain_change_is_level_and_body_but_keeps_the_legacy_score() {
        let reference = broadband_buffer(0.08, 2.0, 48_000);
        let candidate = broadband_buffer(0.04, 2.0, 48_000);
        let report = compare_buffers(
            "ref.wav",
            &reference,
            "cand.wav",
            &candidate,
            CompareOptions::default(),
        )
        .unwrap();
        let delta = report.level.delta.integrated_lufs.unwrap();
        assert!((delta + 6.0206).abs() < 0.05, "{delta}");
        assert!(report.log_mel.mean_abs_delta_db_level_matched < 0.01);
        // A 6 dB broadband gain is a level plus body error; the legacy
        // three-term score is unchanged at 75.
        assert!(
            (report.score.legacy_value - 75.0).abs() < 0.5,
            "{:?}",
            report.score
        );
        assert!(
            (report.score.value - 77.0).abs() < 0.5,
            "{:?}",
            report.score
        );
        assert!(
            (report.score.previous_value - 71.75).abs() < 0.01,
            "{:?}",
            report.score
        );
        assert_eq!(report.score.body.term, Some(1.0));
        // The 6 dB gain change is visible in the sample domain too.
        assert!(
            report.sample.max_abs_difference > 0.02,
            "{:?}",
            report.sample
        );
        assert!((report.sample.correlation.unwrap() - 1.0).abs() < 1e-9);
    }

    #[test]
    fn compare_refuses_format_mismatches_unless_allowed() {
        let reference = broadband_buffer(0.08, 2.0, 48_000);
        let longer = AudioBuffer {
            sample_rate: 48_000,
            channels: vec![vec![0.0; 3 * 48_000]],
        };
        let error = compare_buffers(
            "a.wav",
            &reference,
            "b.wav",
            &longer,
            CompareOptions::default(),
        )
        .unwrap_err();
        assert!(error.contains("length mismatch"), "{error}");
        let mut other_rate = broadband_buffer(0.08, 2.0, 44_100);
        other_rate.sample_rate = 44_100;
        let error = compare_buffers(
            "a.wav",
            &reference,
            "b.wav",
            &other_rate,
            CompareOptions::default(),
        )
        .unwrap_err();
        assert!(error.contains("sample-rate mismatch"), "{error}");
        let report = compare_buffers(
            "a.wav",
            &reference,
            "b.wav",
            &other_rate,
            CompareOptions {
                allow_mismatch: true,
                ..Default::default()
            },
        )
        .unwrap();
        assert!(report.sample.max_abs_difference.is_finite());
        assert!(
            report
                .warnings
                .iter()
                .any(|warning| warning.contains("sample-rate"))
        );
    }

    #[test]
    fn identical_renders_have_zero_sample_difference() {
        let buffer = sine_buffer(440.0, 0.4, 2.0, 48_000);
        let report = compare_buffers(
            "a.wav",
            &buffer,
            "b.wav",
            &buffer,
            CompareOptions::default(),
        )
        .unwrap();
        assert_eq!(report.sample.max_abs_difference, 0.0);
        assert!((report.sample.correlation.unwrap() - 1.0).abs() < 1e-9);
    }

    #[test]
    fn compare_is_symmetric() {
        let reference = sine_buffer(440.0, 0.5, 2.0, 48_000);
        let candidate = sine_buffer(880.0, 0.35, 2.0, 48_000);
        let forward = compare_buffers(
            "a.wav",
            &reference,
            "b.wav",
            &candidate,
            CompareOptions::default(),
        )
        .unwrap();
        let reverse = compare_buffers(
            "b.wav",
            &candidate,
            "a.wav",
            &reference,
            CompareOptions::default(),
        )
        .unwrap();
        assert!((forward.score.value - reverse.score.value).abs() < 1e-9);
        assert!(
            (forward.log_mel.mean_abs_delta_db_level_matched
                - reverse.log_mel.mean_abs_delta_db_level_matched)
                .abs()
                < 1e-9
        );
        assert!(
            (forward.envelope_correlation.correlation.unwrap()
                - reverse.envelope_correlation.correlation.unwrap())
            .abs()
                < 1e-9
        );
        assert_eq!(
            forward.alignment.lag_samples,
            -reverse.alignment.lag_samples
        );
    }

    #[test]
    fn compare_rejects_short_and_wide_inputs() {
        let short = sine_buffer(1000.0, 0.5, 0.01, 48_000);
        assert!(compare_buffers("a", &short, "b", &short, CompareOptions::default()).is_err());
        let wide = AudioBuffer {
            sample_rate: 48_000,
            channels: vec![vec![0.0; 48_000]; 3],
        };
        assert!(compare_buffers("a", &wide, "b", &wide, CompareOptions::default()).is_err());
    }

    fn mixed_buffer(parts: &[(f64, f64)], seconds: f64, rate: u32) -> AudioBuffer {
        let frames = (seconds * f64::from(rate)).round() as usize;
        let channel: Vec<f64> = (0..frames)
            .map(|index| {
                parts
                    .iter()
                    .map(|(frequency, amplitude)| {
                        amplitude
                            * (2.0 * std::f64::consts::PI * frequency * index as f64
                                / f64::from(rate))
                            .sin()
                    })
                    .sum()
            })
            .collect();
        AudioBuffer {
            sample_rate: rate,
            channels: vec![channel],
        }
    }

    #[test]
    fn body_and_tilt_follow_a_low_band_cut() {
        let reference = mixed_buffer(
            &[
                (63.0, 0.2),
                (125.0, 0.2),
                (250.0, 0.2),
                (500.0, 0.2),
                (8000.0, 0.2),
            ],
            2.0,
            48_000,
        );
        let candidate = mixed_buffer(
            &[
                (63.0, 0.1),
                (125.0, 0.1),
                (250.0, 0.1),
                (500.0, 0.1),
                (8000.0, 0.2),
            ],
            2.0,
            48_000,
        );
        let report = compare_buffers(
            "ref.wav",
            &reference,
            "cand.wav",
            &candidate,
            CompareOptions {
                stems: true,
                ..Default::default()
            },
        )
        .unwrap();
        assert!(
            (report.body.low.rms_delta_db + 6.0206).abs() < 0.2,
            "{}",
            report.body.low.rms_delta_db
        );
        assert!(
            (report.body.mid.rms_delta_db + 6.0206).abs() < 0.2,
            "{}",
            report.body.mid.rms_delta_db
        );
        let tilt = report.tilt.tilt_db.unwrap();
        assert!((tilt + 6.0206).abs() < 0.3, "{tilt}");
        assert!(!report.tilt.level_matched);
    }

    #[test]
    fn harmonic_profile_reports_a_third_harmonic() {
        let fundamental = sine_buffer(65.4, 0.2, 2.0, 48_000);
        let third = sine_buffer(3.0 * 65.4, 0.02, 2.0, 48_000);
        let candidate = AudioBuffer {
            sample_rate: 48_000,
            channels: vec![
                fundamental.channels[0]
                    .iter()
                    .zip(&third.channels[0])
                    .map(|(fundamental, third)| fundamental + third)
                    .collect(),
            ],
        };
        let report = compare_buffers(
            "ref.wav",
            &fundamental,
            "cand.wav",
            &candidate,
            CompareOptions {
                stems: true,
                ..Default::default()
            },
        )
        .unwrap();
        let harmonics = &report.harmonics;
        assert_eq!(harmonics.status, "ok");
        let f0 = harmonics.fundamental_hz[1].unwrap();
        assert!((f0 - 65.4).abs() < 0.5, "{f0}");
        let thd = harmonics.thd_percent[1].unwrap();
        assert!((8.0..12.0).contains(&thd), "{thd}");
        let distance = harmonics.distance_db.unwrap();
        assert!((distance - 5.714).abs() < 0.4, "{distance}");
    }

    #[test]
    fn flattened_crest_raises_the_crest_attack_term() {
        let mut sparse = vec![0.0; 96_000];
        for index in (0..sparse.len()).step_by(12_000) {
            sparse[index] = 0.8;
        }
        let body = sine_buffer(1000.0, 1.0, 2.0, 48_000).channels.remove(0);
        let flattened: Vec<f64> = sparse
            .iter()
            .zip(&body)
            .map(|(peak, body)| 0.4 * peak + 0.2 * body)
            .collect();
        let reference = AudioBuffer {
            sample_rate: 48_000,
            channels: vec![sparse],
        };
        let candidate = AudioBuffer {
            sample_rate: 48_000,
            channels: vec![flattened],
        };
        let report = compare_buffers(
            "ref.wav",
            &reference,
            "cand.wav",
            &candidate,
            CompareOptions {
                stems: true,
                ..Default::default()
            },
        )
        .unwrap();
        let crest = report.level.delta.crest_db.unwrap();
        assert!(crest < -10.0, "{crest}");
        let term = report.score.crest_attack.term.unwrap();
        assert!(term > 0.5, "{term}");
    }

    /// Cross-checks the score, spectral-shape, onset, DTW and pitch terms against
    /// `scripts/wav_compare.py`. Skipped when python3 or numpy is unavailable.
    /// Tolerances cover Python's JSON rounding (2 decimals for bands, dB and
    /// cents; 4 for MFCC), its 0.1 ms lag quantization, and FFT-level
    /// differences: 2.0 score points (also for `previous_value`), 0.05 dB per
    /// third-octave band and sub-gate mean, 0.005 on MFCC cosines, 0.1 dB on LSD
    /// and per-attack strength, 0.005 on onset correlation, 5 ms on onset lag,
    /// 0.01 events/s and 0.1 dB on density, and 0.02 on each new score term.
    #[test]
    fn parity_with_python_compare() {
        let probe = std::process::Command::new("python3")
            .args(["-c", "import numpy"])
            .output();
        if !matches!(probe, Ok(output) if output.status.success()) {
            eprintln!("skipping python parity test: python3 with numpy is unavailable");
            return;
        }
        let script = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../scripts/wav_compare.py")
            .canonicalize()
            .expect("compare.py path");
        let directory = std::env::temp_dir().join(format!(
            "oc-analysis-parity-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&directory).unwrap();
        let noisy = broadband_buffer(0.08, 2.0, 48_000);
        let mut high_cut = noisy.channels[0].clone();
        for (value, pair) in high_cut[1..].iter_mut().zip(noisy.channels[0].windows(2)) {
            *value = 0.5 * (pair[1] + pair[0]);
        }
        let harmonic_reference = mixed_buffer(&[(65.4, 0.2), (8000.0, 0.05)], 2.0, 48_000);
        let third = sine_buffer(3.0 * 65.4, 0.02, 2.0, 48_000);
        let harmonic_candidate = AudioBuffer {
            sample_rate: 48_000,
            channels: vec![
                harmonic_reference.channels[0]
                    .iter()
                    .zip(&third.channels[0])
                    .map(|(reference, third)| reference + third)
                    .collect(),
            ],
        };
        let pitch_reference =
            mixed_buffer(&[(220.0, 0.3), (440.0, 0.06), (660.0, 0.03)], 2.0, 48_000);
        let pitch_frequency = 220.0 * 2.0_f64.powf(18.0 / 1200.0);
        let pitch_candidate = mixed_buffer(
            &[
                (pitch_frequency, 0.3),
                (pitch_frequency * 2.0, 0.06),
                (pitch_frequency * 3.0, 0.03),
            ],
            2.0,
            48_000,
        );
        // Transients exercise the onset-strength and density terms: five attacks
        // on both sides, the candidate's clicks 26 dB weaker.
        let burst_frames = 96_000usize;
        let mut onset_reference = vec![0.0; burst_frames];
        let mut onset_candidate = vec![0.0; burst_frames];
        for index in 0..burst_frames {
            let body = 0.05 * (2.0 * std::f64::consts::PI * 220.0 * index as f64 / 48_000.0).sin();
            onset_reference[index] += body;
            onset_candidate[index] += body;
        }
        for start in [4_800usize, 24_000, 43_200, 62_400, 81_600] {
            let length = 288usize; // 6 ms at 48 kHz
            for index in 0..length {
                let window = 0.5
                    - 0.5 * (2.0 * std::f64::consts::PI * index as f64 / (length - 1) as f64).cos();
                let click =
                    window * (2.0 * std::f64::consts::PI * 3000.0 * index as f64 / 48_000.0).sin();
                onset_reference[start + index] += 0.4 * click;
                onset_candidate[start + index] += 0.02 * click;
            }
        }
        let onset_reference = AudioBuffer {
            sample_rate: 48_000,
            channels: vec![onset_reference],
        };
        let onset_candidate = AudioBuffer {
            sample_rate: 48_000,
            channels: vec![onset_candidate],
        };
        let cases: Vec<(&str, AudioBuffer, AudioBuffer)> = vec![
            (
                "tilt",
                noisy,
                AudioBuffer {
                    sample_rate: 48_000,
                    channels: vec![high_cut],
                },
            ),
            ("harmonics", harmonic_reference, harmonic_candidate),
            (
                "gain",
                broadband_buffer(0.08, 2.0, 48_000),
                broadband_buffer(0.04, 2.0, 48_000),
            ),
            ("pitch", pitch_reference, pitch_candidate),
            ("onsets", onset_reference, onset_candidate),
        ];
        for (name, reference, candidate) in cases {
            let reference_path = directory.join(format!("{name}-ref.wav"));
            let candidate_path = directory.join(format!("{name}-cand.wav"));
            let write = |path: &Path, buffer: &AudioBuffer| {
                let interleaved: Vec<f32> = (0..buffer.frames())
                    .flat_map(|frame| {
                        let sample = buffer.channels[0][frame] as f32;
                        [sample, sample]
                    })
                    .collect();
                crate::wav::write_stereo_wav(path, &interleaved, buffer.sample_rate).unwrap();
            };
            write(&reference_path, &reference);
            write(&candidate_path, &candidate);
            let json_path = directory.join(format!("{name}.json"));
            let output = std::process::Command::new("python3")
                .arg(&script)
                .arg(&reference_path)
                .arg(&candidate_path)
                .arg("--stems")
                .arg("--json")
                .arg(&json_path)
                .output()
                .expect("run compare.py");
            assert!(
                output.status.success(),
                "compare.py failed: {}",
                String::from_utf8_lossy(&output.stderr)
            );
            let python: serde_json::Value =
                serde_json::from_slice(&std::fs::read(&json_path).unwrap()).unwrap();
            let python_score = python["score"]["value"].as_f64().unwrap();
            let python_legacy = python["score"]["legacy_value"].as_f64().unwrap();
            let rust = compare_wavs(
                &reference_path,
                &candidate_path,
                CompareOptions {
                    stems: true,
                    ..Default::default()
                },
            )
            .unwrap();
            let json = serde_json::to_value(&rust).unwrap();
            for key in ["dtw", "pitch", "score", "transient", "warnings"] {
                assert!(json.get(key).is_some(), "{name}: JSON lost {key}");
            }
            for key in [
                "mean_abs_warp_ms",
                "max_abs_warp_ms",
                "median_signed_warp_ms",
                "path_cost",
                "band_ms",
                "hop_ms",
                "frames",
                "note",
            ] {
                assert!(
                    json["dtw"].get(key).is_some(),
                    "{name}: dtw JSON lost {key}"
                );
            }
            for key in [
                "f0_range_hz",
                "status",
                "reason",
                "confidence",
                "median_cents_error",
                "fraction_within_25_cents",
            ] {
                assert!(
                    json["pitch"].get(key).is_some(),
                    "{name}: pitch JSON lost {key}"
                );
            }
            assert!(
                (rust.score.value - python_score).abs() <= 2.0,
                "{name}: rust {:.3} vs python {:.3}",
                rust.score.value,
                python_score
            );
            assert!(
                (rust.score.legacy_value - python_legacy).abs() <= 1.0,
                "{name}: legacy rust {:.3} vs python {:.3}",
                rust.score.legacy_value,
                python_legacy
            );
            let python_previous = python["score"]["previous_value"].as_f64().unwrap();
            assert!(
                (rust.score.previous_value - python_previous).abs() <= 2.0,
                "{name}: previous rust {:.3} vs python {:.3}",
                rust.score.previous_value,
                python_previous
            );
            for key in ["third_octave", "mfcc", "lsd", "onset"] {
                assert!(json.get(key).is_some(), "{name}: JSON lost {key}");
            }

            let python_third = python["spectrum"]["bands"]["third_octave"]["delta_db"]
                .as_array()
                .unwrap();
            assert_eq!(
                rust.third_octave.delta_db.len(),
                python_third.len(),
                "{name}: third-octave band count"
            );
            let mut third_delta: f64 = 0.0;
            for (index, python_value) in python_third.iter().enumerate() {
                let python_value = python_value.as_f64().unwrap();
                let difference = (rust.third_octave.delta_db[index] - python_value).abs();
                third_delta = third_delta.max(difference);
                assert!(
                    difference <= 0.05,
                    "{name}: third-octave band {index} rust {} vs python {python_value}",
                    rust.third_octave.delta_db[index]
                );
            }

            let python_mfcc = &python["spectrum"]["mfcc"];
            for (label, rust_value, python_key) in [
                (
                    "mfcc mean cosine",
                    rust.mfcc.mean_cosine_distance,
                    "mean_cosine_distance",
                ),
                (
                    "mfcc vector cosine",
                    rust.mfcc.mean_vector_cosine_distance,
                    "mean_vector_cosine_distance",
                ),
            ] {
                let python_value = python_mfcc[python_key].as_f64();
                match (rust_value, python_value) {
                    (Some(rust_value), Some(python_value)) => assert!(
                        (rust_value - python_value).abs() <= 0.005,
                        "{name}: {label} rust {rust_value} vs python {python_value}"
                    ),
                    (None, None) => {}
                    _ => panic!("{name}: {label} presence"),
                }
            }

            let python_lsd = &python["spectrum"]["lsd"];
            for (label, rust_value, python_key) in [
                ("broadband", rust.lsd.broadband_db, "broadband_db"),
                (
                    "level-matched",
                    rust.lsd.level_matched_db,
                    "level_matched_db",
                ),
            ] {
                let python_value = python_lsd[python_key].as_f64().unwrap();
                assert!(
                    (rust_value - python_value).abs() <= 0.1,
                    "{name}: lsd {label} rust {rust_value} vs python {python_value}"
                );
            }

            let python_onset = &python["time"]["onset"];
            let onset = &rust.onset;
            assert!(
                onset
                    .reference_count
                    .abs_diff(python_onset["reference_count"].as_u64().unwrap() as usize)
                    <= 1,
                "{name}: onset reference count"
            );
            assert!(
                onset
                    .candidate_count
                    .abs_diff(python_onset["candidate_count"].as_u64().unwrap() as usize)
                    <= 1,
                "{name}: onset candidate count"
            );
            assert!(
                (onset.best_correlation - python_onset["best_correlation"].as_f64().unwrap()).abs()
                    <= 0.005,
                "{name}: onset correlation rust {} vs python {}",
                onset.best_correlation,
                python_onset["best_correlation"]
            );
            assert!(
                (onset.best_lag_ms - python_onset["best_lag_ms"].as_f64().unwrap()).abs() <= 5.0,
                "{name}: onset lag rust {} vs python {}",
                onset.best_lag_ms,
                python_onset["best_lag_ms"]
            );
            assert!(
                (onset.reference_density_per_s
                    - python_onset["reference_density_per_s"].as_f64().unwrap())
                .abs()
                    <= 0.01,
                "{name}: reference density"
            );
            match (
                onset.density_ratio_db,
                python_onset["density_ratio_db"].as_f64(),
            ) {
                (Some(rust_value), Some(python_value)) => assert!(
                    (rust_value - python_value).abs() <= 0.1,
                    "{name}: density ratio rust {rust_value} vs python {python_value}"
                ),
                (None, None) => {}
                _ => panic!("{name}: density ratio presence"),
            }
            assert!(
                onset
                    .paired_count
                    .abs_diff(python_onset["paired_count"].as_u64().unwrap() as usize)
                    <= 1,
                "{name}: onset paired count"
            );
            match (
                onset.onset_strength_median_db,
                python_onset["onset_strength_median_db"].as_f64(),
            ) {
                (Some(rust_value), Some(python_value)) => assert!(
                    (rust_value - python_value).abs() <= 0.1,
                    "{name}: onset strength rust {rust_value} vs python {python_value}"
                ),
                (None, None) => {}
                _ => panic!("{name}: onset strength presence"),
            }

            let python_tilt = &python["tilt"];
            for (label, rust_value, python_key) in [
                (
                    "sub-gate tilt",
                    rust.tilt.sub_gate_tilt_db,
                    "sub_gate_tilt_db",
                ),
                (
                    "sub-gate low mean",
                    rust.tilt.sub_gate_low_mean_delta_db,
                    "sub_gate_low_mean_delta_db",
                ),
                (
                    "sub-gate high mean",
                    rust.tilt.sub_gate_high_mean_delta_db,
                    "sub_gate_high_mean_delta_db",
                ),
            ] {
                let python_value = python_tilt[python_key].as_f64();
                match (rust_value, python_value) {
                    (Some(rust_value), Some(python_value)) => assert!(
                        (rust_value - python_value).abs() <= 0.05,
                        "{name}: {label} rust {rust_value} vs python {python_value}"
                    ),
                    (None, None) => {}
                    _ => panic!("{name}: {label} presence"),
                }
            }

            for (label, rust_term, component) in [
                ("mfcc", rust.score.mfcc.term, "mfcc"),
                ("third octave", rust.score.third_octave.term, "third_octave"),
                ("lsd", rust.score.lsd.term, "lsd"),
                ("onset", rust.score.onset.term, "onset"),
                ("density", rust.score.density.term, "density"),
            ] {
                let python_value = python["score"]["components"][component]["term"].as_f64();
                match (rust_term, python_value) {
                    (Some(rust_value), Some(python_value)) => assert!(
                        (rust_value - python_value).abs() <= 0.02,
                        "{name}: {label} term rust {rust_value} vs python {python_value}"
                    ),
                    (None, None) => {}
                    _ => panic!("{name}: {label} term presence"),
                }
            }
            eprintln!(
                "parity {name}: third max Δ {:.3} dB; mfcc {:?}/{:?}; lsd b {:.3}/{:.3} lm {:.3}/{:.3}; onset {}/{} corr {:.3}/{:.3} density {:?}/{:?} strength {:?}/{:?}; sub-gate {:?}/{:?}; previous {:.1}/{:.1}",
                third_delta,
                rust.mfcc.mean_cosine_distance,
                python["spectrum"]["mfcc"]["mean_cosine_distance"],
                rust.lsd.broadband_db,
                python_lsd["broadband_db"],
                rust.lsd.level_matched_db,
                python_lsd["level_matched_db"],
                rust.onset.reference_count,
                python_onset["reference_count"],
                rust.onset.best_correlation,
                python_onset["best_correlation"],
                rust.onset.density_ratio_db,
                python_onset["density_ratio_db"],
                rust.onset.onset_strength_median_db,
                python_onset["onset_strength_median_db"],
                rust.tilt.sub_gate_tilt_db,
                python_tilt["sub_gate_tilt_db"],
                rust.score.previous_value,
                python_previous,
            );

            let python_dtw = &python["time"]["dtw"];
            let dtw = &rust.dtw;
            let python_frames = python_dtw["frames"].as_u64().unwrap() as usize;
            assert!(
                dtw.frames.abs_diff(python_frames) <= 1,
                "{name}: dtw frames rust {} vs python {python_frames}",
                dtw.frames
            );
            assert!(
                (dtw.band_ms - python_dtw["band_ms"].as_f64().unwrap()).abs() <= 0.05,
                "{name}: dtw band {} vs {}",
                dtw.band_ms,
                python_dtw["band_ms"]
            );
            assert!(
                (dtw.hop_ms - python_dtw["hop_ms"].as_f64().unwrap()).abs() <= 0.01,
                "{name}: dtw hop {} vs {}",
                dtw.hop_ms,
                python_dtw["hop_ms"]
            );
            for (label, rust_value, python_value) in [
                (
                    "mean_abs_warp_ms",
                    dtw.mean_abs_warp_ms,
                    python_dtw["mean_abs_warp_ms"].as_f64(),
                ),
                (
                    "max_abs_warp_ms",
                    dtw.max_abs_warp_ms,
                    python_dtw["max_abs_warp_ms"].as_f64(),
                ),
                (
                    "median_signed_warp_ms",
                    dtw.median_signed_warp_ms,
                    python_dtw["median_signed_warp_ms"].as_f64(),
                ),
            ] {
                match (rust_value, python_value) {
                    (Some(rust_value), Some(python_value)) => assert!(
                        (rust_value - python_value).abs() <= 0.5,
                        "{name}: dtw {label} rust {rust_value} vs python {python_value}"
                    ),
                    (None, None) => {}
                    _ => panic!(
                        "{name}: dtw {label} presence rust {rust_value:?} python {python_value:?}"
                    ),
                }
            }
            match (dtw.path_cost, python_dtw["path_cost"].as_f64()) {
                (Some(rust_value), Some(python_value)) => assert!(
                    (rust_value - python_value).abs() <= 0.01_f64.max(python_value.abs() * 0.001),
                    "{name}: dtw path_cost rust {rust_value} vs python {python_value}"
                ),
                (None, None) => {}
                _ => panic!("{name}: dtw path_cost presence"),
            }

            let python_pitch = &python["pitch"];
            let pitch = &rust.pitch;
            assert_eq!(
                pitch.status,
                python_pitch["status"].as_str().unwrap(),
                "{name}: pitch status"
            );
            assert_eq!(
                pitch.reference_frames,
                python_pitch["reference_frames"].as_u64().unwrap() as usize,
                "{name}: pitch reference frames"
            );
            for (label, rust_value, python_key) in [
                (
                    "reference voiced frames",
                    pitch.reference_voiced_frames,
                    "reference_voiced_frames",
                ),
                (
                    "candidate voiced frames",
                    pitch.candidate_voiced_frames,
                    "candidate_voiced_frames",
                ),
                ("compared frames", pitch.compared_frames, "compared_frames"),
            ] {
                let python_value = python_pitch[python_key].as_u64().unwrap() as usize;
                assert!(
                    rust_value.abs_diff(python_value) <= 1,
                    "{name}: pitch {label} rust {rust_value} vs python {python_value}"
                );
            }
            match (
                pitch.median_cents_error,
                python_pitch["median_cents_error"].as_f64(),
            ) {
                (Some(cents), Some(python_cents)) => {
                    assert!(
                        (cents - python_cents).abs() <= 1.0,
                        "{name}: pitch median cents rust {cents} vs python {python_cents}"
                    );
                    let absolute = pitch.median_abs_cents_error.unwrap();
                    let python_absolute = python_pitch["median_abs_cents_error"].as_f64().unwrap();
                    assert!(
                        (absolute - python_absolute).abs() <= 1.0,
                        "{name}: pitch median |cents| rust {absolute} vs python {python_absolute}"
                    );
                    let p90 = pitch.p90_abs_cents_error.unwrap();
                    let python_p90 = python_pitch["p90_abs_cents_error"].as_f64().unwrap();
                    assert!(
                        (p90 - python_p90).abs() <= 1.0,
                        "{name}: pitch p90 rust {p90} vs python {python_p90}"
                    );
                    let fraction = pitch.fraction_within_25_cents.unwrap();
                    let python_fraction =
                        python_pitch["fraction_within_25_cents"].as_f64().unwrap();
                    assert!(
                        (fraction - python_fraction).abs() <= 0.01,
                        "{name}: pitch fraction rust {fraction} vs python {python_fraction}"
                    );
                }
                (None, None) => {
                    assert!(pitch.median_abs_cents_error.is_none());
                    assert!(pitch.fraction_within_25_cents.is_none());
                }
                _ => panic!("{name}: pitch cents presence"),
            }
            if name == "pitch" {
                assert_eq!(pitch.status, "ok", "{name}: pitch should be applicable");
                let cents = pitch.median_cents_error.unwrap();
                assert!((cents - 18.0).abs() <= 1.5, "{name}: {cents} cents");
            }
            if name == "onsets" {
                assert_eq!(rust.onset.reference_count, 5, "{name}: reference onsets");
                assert_eq!(rust.onset.candidate_count, 5, "{name}: candidate onsets");
                let strength = rust.onset.onset_strength_median_db.unwrap();
                assert!(
                    (-10.0..-1.0).contains(&strength),
                    "{name}: per-attack strength {strength} dB"
                );
                assert!(
                    rust.onset.density_ratio_db.unwrap().abs() < 0.01,
                    "{name}: density ratio"
                );
            }
            eprintln!(
                "parity {name}: dtw frames {}/{} band {:.1} ms mean {:.2}/{:?} max {:.2}/{:?} median {:?}/{:?} cost {:.3}/{:?}; pitch {} frames {}/{}, voiced {}/{}, cents {:?}/{:?}",
                dtw.frames,
                python_frames,
                dtw.band_ms,
                dtw.mean_abs_warp_ms.unwrap_or(f64::NAN),
                python_dtw["mean_abs_warp_ms"],
                dtw.max_abs_warp_ms.unwrap_or(f64::NAN),
                python_dtw["max_abs_warp_ms"],
                dtw.median_signed_warp_ms,
                python_dtw["median_signed_warp_ms"],
                dtw.path_cost.unwrap_or(f64::NAN),
                python_dtw["path_cost"],
                pitch.status,
                pitch.compared_frames,
                python_pitch["compared_frames"],
                pitch.reference_voiced_frames,
                python_pitch["reference_voiced_frames"],
                pitch.median_cents_error,
                python_pitch["median_cents_error"],
            );
        }
        let _ = std::fs::remove_dir_all(&directory);
    }

    #[test]
    fn analysis_resampler_preserves_dc_and_passband_and_rejects_out_of_band_aliases() {
        let rms_db = |signal: &[f64]| -> f64 {
            let mean_sq = signal.iter().map(|v| v * v).sum::<f64>() / signal.len() as f64;
            10.0 * mean_sq.max(1e-24).log10()
        };
        let measure = |source_rate: u32, target_rate: u32, freq_hz: f64, phase: f64| -> f64 {
            let src_frames = source_rate as usize / 2;
            let dst_frames = (src_frames as f64 * f64::from(target_rate) / f64::from(source_rate))
                .round() as usize;
            let input: Vec<f64> = (0..src_frames)
                .map(|i| {
                    (std::f64::consts::TAU * freq_hz * i as f64 / f64::from(source_rate) + phase)
                        .sin()
                })
                .collect();
            let never = || false;
            let output = resample(
                &input,
                source_rate,
                target_rate,
                dst_frames,
                ComparisonCancellation::new(&never),
            )
            .expect("resample succeeds");
            // Trim filter edges and measure interior 4,800 frames relative to a unit sine (-3.01 dB RMS).
            let interior = &output[256..256 + 4_800];
            rms_db(interior) - rms_db(&[1.0_f64 / std::f64::consts::SQRT_2])
        };

        // DC preservation across rates.
        let dc_in = vec![0.75_f64; 24_000];
        let never = || false;
        let dc_out = resample(
            &dc_in,
            96_000,
            48_000,
            12_000,
            ComparisonCancellation::new(&never),
        )
        .expect("dc resample");
        for &sample in &dc_out[64..dc_out.len() - 64] {
            assert!((sample - 0.75).abs() < 1e-12, "dc drift {sample}");
        }

        // Passband 1 kHz stays flat across starting phases.
        for phase in [0.0, 0.73, 1.57] {
            let pass_96 = measure(96_000, 48_000, 1_000.0, phase);
            assert!(pass_96.abs() < 0.05, "96->48 passband {pass_96} dB");
            let pass_88 = measure(88_200, 48_000, 1_000.0, phase);
            assert!(pass_88.abs() < 0.05, "88.2->48 passband {pass_88} dB");
        }

        // Out-of-band tones above 24 kHz are strongly rejected (>55 dB) instead of leaking at -9.5/-34 dB.
        for phase in [0.0, 0.91] {
            let alias_96 = measure(96_000, 48_000, 30_000.0, phase);
            assert!(
                alias_96 < -55.0,
                "96->48 30 kHz alias leak: {alias_96:.2} dB"
            );
            let alias_88 = measure(88_200, 48_000, 30_100.0, phase);
            assert!(
                alias_88 < -60.0,
                "88.2->48 30.1 kHz alias leak: {alias_88:.2} dB"
            );
        }
    }
}
