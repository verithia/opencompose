//! Bounded, native-rate stereo measurements on a shared offline time grid.

use std::ops::Range;
use std::path::Path;

use rustfft::num_complex::Complex;
use serde::Serialize;

use super::comparison_inputs::require_complete_passage;
use super::measurement_validity::{
    BandCoverage, ChannelOrigin, Measurement, Reason, Scalar, Window, band_bins,
};
use super::{
    AudioBuffer, ComparisonCancellation, NEG_INF_DB, WindowSpectrum, band_edges, decode_wav_frames,
    power_db, source_window_frames,
};
use crate::audio_clip::{self, PassageEvent};
use crate::encode::MAX_SAMPLE_RATE;

mod focused;
pub use focused::{BandEvidence, analyze_band};

pub const SCHEMA: &str = "oc.audio_stereo_evidence.v1";
const MAX_SECONDS: f64 = 4.0;
const AVERAGING_WINDOWS: usize = 3;
const MIN_PHASE_COHERENCE: f64 = 0.25;
const CANCELLED: &str = "Stereo evidence cancelled";

/// The requested interval in the source file's own time coordinates.
#[derive(Clone, Copy)]
pub struct StereoPassage {
    pub start_s: f64,
    pub duration_s: f64,
}

/// PCM already at its source rate. Provenance refers to this file or buffer.
#[derive(Clone, Copy)]
pub struct StereoInput<'a> {
    pub buffer: &'a AudioBuffer,
    pub first_frame: usize,
    pub channel_origin: ChannelOrigin,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ChannelContent {
    Mono,
    DuplicatedMono,
    DualMono,
    StereoPair,
    Undetermined,
}

#[derive(Debug, Serialize)]
pub struct StereoSource {
    pub sample_rate_hz: u32,
    pub pcm_channels: usize,
    pub source_channels: Option<usize>,
    pub channel_origin: ChannelOrigin,
    pub channel_content: ChannelContent,
    /// The file's sampling limit. A recording or codec may band-limit further.
    pub nyquist_ceiling_hz: f64,
    pub source_bandwidth_hz: Option<f64>,
}

#[derive(Debug, Serialize)]
pub struct StereoEvidence {
    pub schema: &'static str,
    pub source: StereoSource,
    pub passage: FrameSpan,
    pub window: Window,
    pub taper: &'static str,
    pub averaging_windows: usize,
    pub group_start_hop_frames: usize,
    pub unmeasured_tail_frames: usize,
    pub floor_dbfs: f64,
    pub min_phase_coherence: f64,
    pub phase_convention: &'static str,
    pub bands: StereoBands<BandCoverage>,
    pub frames: Vec<StereoFrame>,
}

#[derive(Debug, Serialize)]
pub struct FrameSpan {
    pub start_frame: usize,
    pub end_frame_exclusive: usize,
}

#[derive(Debug, Serialize)]
pub struct StereoBands<T> {
    pub broadband: T,
    pub low_25_120_hz: T,
    pub high_12_16_khz: T,
    pub octave_16_khz: T,
}

impl<T> From<[T; 4]> for StereoBands<T> {
    fn from([broadband, low_25_120_hz, high_12_16_khz, octave_16_khz]: [T; 4]) -> Self {
        Self {
            broadband,
            low_25_120_hz,
            high_12_16_khz,
            octave_16_khz,
        }
    }
}

#[derive(Debug, Serialize)]
pub struct StereoFrame {
    pub span: Option<FrameSpan>,
    pub center_frame: Option<f64>,
    pub center_s: Option<f64>,
    pub complete_windows: usize,
    pub context_complete: bool,
    pub measurements: StereoBands<StereoBandReading>,
}

#[derive(Debug, Serialize)]
pub struct StereoBandReading {
    pub ild_db: Scalar,
    pub phase: Measurement<SignedPhase>,
    pub coherence: Scalar,
    pub mid_dbfs: Scalar,
    pub side_dbfs: Scalar,
    pub mono_fold_loss_db: Scalar,
}

#[derive(Debug, Serialize)]
pub struct SignedPhase {
    pub sin: f64,
    pub cos: f64,
}

/// Read and measure a file passage without resampling or channel conversion.
pub fn analyze_file(
    path: &Path,
    passage: StereoPassage,
    cancelled: &dyn Fn() -> bool,
) -> Result<StereoEvidence, String> {
    let cancel = ComparisonCancellation::with_message(cancelled, CANCELLED);
    let (buffer, first_frame, channel_origin) = read_file(path, passage, MAX_SECONDS, cancel)?;
    measure(
        StereoInput {
            buffer: &buffer,
            first_frame,
            channel_origin,
        },
        cancel,
    )
}

fn read_file(
    path: &Path,
    passage: StereoPassage,
    max_seconds: f64,
    cancel: ComparisonCancellation<'_>,
) -> Result<(AudioBuffer, usize, ChannelOrigin), String> {
    cancel.check()?;
    let StereoPassage {
        start_s,
        duration_s,
    } = passage;
    if !start_s.is_finite() || start_s < 0.0 || !(0.0 < duration_s && duration_s <= max_seconds) {
        return Err(format!(
            "Stereo evidence needs a finite nonnegative start and a duration greater than 0 and at most {max_seconds} seconds"
        ));
    }
    let (buffer, first_frame, channel_origin) = if path
        .extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("wav"))
    {
        let mut reader = crate::wav::open_reader(path)
            .map_err(|error| format!("{}: {error}", path.display()))?;
        let spec = reader.spec();
        validate_format(spec.sample_rate, usize::from(spec.channels))?;
        let range = source_window_frames(
            spec.sample_rate,
            reader.duration() as usize,
            start_s,
            duration_s,
        )?;
        let (buffer, _) = decode_wav_frames(path, &mut reader, range.clone(), range.len(), cancel)?;
        (buffer, range.start, ChannelOrigin::PcmInput)
    } else {
        let (buffer, first_frame) = read_native_passage(path, passage, cancel)?;
        (buffer, first_frame, ChannelOrigin::DecodedNative)
    };
    Ok((buffer, first_frame, channel_origin))
}

fn read_native_passage(
    path: &Path,
    passage: StereoPassage,
    cancel: ComparisonCancellation<'_>,
) -> Result<(AudioBuffer, usize), String> {
    let mut channels = Vec::<Vec<f64>>::new();
    let extent = audio_clip::visit_native_passage(
        path,
        passage.start_s,
        passage.duration_s,
        || cancel.check().map_err(Into::into),
        |event| {
            match event {
                PassageEvent::Start {
                    frames,
                    channels: count,
                    ..
                } => {
                    for _ in 0..count {
                        let mut channel = Vec::new();
                        channel
                            .try_reserve_exact(frames)
                            .map_err(|_| "Cannot reserve stereo evidence PCM")?;
                        channels.push(channel);
                    }
                }
                PassageEvent::Samples(samples) => {
                    let count = channels.len();
                    for frame in samples.chunks_exact(count) {
                        for (channel, &sample) in channels.iter_mut().zip(frame) {
                            channel.push(f64::from(sample));
                        }
                    }
                }
            }
            Ok(())
        },
    )?;
    require_complete_passage(
        channels[0].len(),
        extent.requested_frames,
        extent.source_frames,
        f64::from(extent.sample_rate),
    )?;
    Ok((
        AudioBuffer {
            sample_rate: extent.sample_rate,
            channels,
        },
        extent.first_frame,
    ))
}

fn validate_format(rate: u32, channels: usize) -> Result<(), &'static str> {
    if !(1..=MAX_SAMPLE_RATE).contains(&rate) || !matches!(channels, 1 | 2) {
        return Err(
            "Stereo evidence requires mono or stereo PCM at a sample rate of 1 to 192000 Hz",
        );
    }
    Ok(())
}

/// Measure a bounded PCM passage. Use native input when source stereo is known.
pub fn analyze_pcm(input: StereoInput<'_>) -> Result<StereoEvidence, String> {
    measure(input, ComparisonCancellation::default())
}

fn describe(
    input: StereoInput<'_>,
    max_seconds: f64,
) -> Result<(StereoSource, FrameSpan, Option<Reason>), String> {
    let StereoInput {
        buffer,
        first_frame,
        channel_origin,
    } = input;
    let rate = buffer.sample_rate;
    let pcm_frames = buffer.frames();
    let pcm_channels = buffer.channel_count();
    validate_format(rate, pcm_channels)?;
    if pcm_frames == 0 || pcm_frames > max_seconds as usize * rate as usize {
        return Err("Stereo evidence PCM is empty or exceeds the passage budget".into());
    }
    let passage = FrameSpan {
        start_frame: first_frame,
        end_frame_exclusive: first_frame
            .checked_add(pcm_frames)
            .ok_or("Stereo evidence frame range overflow")?,
    };
    for channel in &buffer.channels {
        if channel.len() != pcm_frames || channel.iter().any(|sample| !sample.is_finite()) {
            return Err("Stereo evidence requires equal-length channels and finite samples".into());
        }
    }
    let (source_channels, channel_content, channel_reason) = match channel_origin {
        ChannelOrigin::PcmInput | ChannelOrigin::DecodedNative => {
            match buffer.channels.as_slice() {
                [left, right] if left == right => {
                    let content = if right.iter().any(|&sample| sample != 0.0) {
                        ChannelContent::DualMono
                    } else {
                        ChannelContent::Undetermined
                    };
                    (Some(2), content, None)
                }
                [_, _] => (Some(2), ChannelContent::StereoPair, None),
                _ => (Some(1), ChannelContent::Mono, Some(Reason::MissingChannel)),
            }
        }
        ChannelOrigin::DecodedMonoDuplicated => {
            if pcm_channels != 2 || buffer.channels[0] != buffer.channels[1] {
                return Err(
                    "Duplicated mono provenance requires two identical PCM channels".into(),
                );
            }
            (
                Some(1),
                ChannelContent::DuplicatedMono,
                Some(Reason::MissingChannel),
            )
        }
        ChannelOrigin::DecodedToStereo => (
            None,
            ChannelContent::Undetermined,
            Some(Reason::Unavailable),
        ),
    };
    let nyquist = f64::from(rate) * 0.5;
    Ok((
        StereoSource {
            sample_rate_hz: rate,
            pcm_channels,
            source_channels,
            channel_origin,
            channel_content,
            nyquist_ceiling_hz: nyquist,
            source_bandwidth_hz: None,
        },
        passage,
        channel_reason,
    ))
}

fn measure(
    input: StereoInput<'_>,
    cancel: ComparisonCancellation<'_>,
) -> Result<StereoEvidence, String> {
    let (source, passage, channel_reason) = describe(input, MAX_SECONDS)?;
    let buffer = input.buffer;
    let rate = buffer.sample_rate;
    let first_frame = input.first_frame;
    let pcm_frames = buffer.frames();
    let nyquist = source.nyquist_ceiling_hz;
    // Choose a power-of-two transform with bins at most 3 Hz apart so the
    // shared low band stays resolved while duration stays bounded across rates.
    let n_fft = (rate as usize).div_ceil(3).next_power_of_two().max(4);
    let hop = n_fft / 2;
    let window = Window::fft(rate, pcm_frames, n_fft, hop);
    let bin_count = n_fft / 2 + 1;
    let nominal = [
        [0.0, nyquist],
        [25.0, 120.0],
        [12_000.0, 16_000.0],
        band_edges(16_000.0, std::f64::consts::SQRT_2),
    ];
    let coverage = nominal.map(|edges| BandCoverage::new(edges, window, nyquist));
    let ranges: [_; 4] = std::array::from_fn(|band| match band {
        0 => 0..bin_count, // Broadband includes both real-only endpoints.
        _ if coverage[band].reason().is_some() => 0..0,
        _ => band_bins(nominal[band], f64::from(rate) / n_fft as f64, bin_count),
    });
    let complete = window.analysis_frame_count;
    let analyzed_frames = if complete == 0 {
        0
    } else {
        (complete - 1) * hop + n_fft
    };
    let mut frames = Vec::with_capacity(complete.div_ceil(AVERAGING_WINDOWS).max(1));
    let mut spectra = (complete > 0 && channel_reason.is_none()).then(|| PairSpectrum::new(n_fft));
    for first in (0..complete.max(1)).step_by(AVERAGING_WINDOWS) {
        cancel.check()?;
        let count = (complete - first).min(AVERAGING_WINDOWS);
        let mut sums = [CrossPower::default(); 4];
        if let Some(spectra) = &mut spectra {
            for index in first..first + count {
                cancel.check()?;
                let offset = index * hop;
                spectra.sum(&buffer.channels, offset..offset + n_fft, &ranges, &mut sums);
            }
        }
        let context_complete = count == AVERAGING_WINDOWS;
        let measurements: [_; 4] = std::array::from_fn(|band| {
            let reason = channel_reason
                .or(coverage[band].reason())
                .or(window.reason(1));
            match reason {
                Some(reason) => StereoBandReading::missing(reason),
                None => sums[band].read(count, context_complete),
            }
        });
        let span = (count > 0).then(|| FrameSpan {
            start_frame: first_frame + first * hop,
            end_frame_exclusive: first_frame + (first + count - 1) * hop + n_fft,
        });
        let center_frame = span.as_ref().map(|span| {
            span.start_frame as f64 + (span.end_frame_exclusive - span.start_frame - 1) as f64 * 0.5
        });
        frames.push(StereoFrame {
            span,
            center_frame,
            center_s: center_frame.map(|frame| frame / f64::from(rate)),
            complete_windows: count,
            context_complete,
            measurements: measurements.into(),
        });
    }
    Ok(StereoEvidence {
        schema: SCHEMA,
        source,
        passage,
        window,
        taper: "symmetric_hann",
        averaging_windows: AVERAGING_WINDOWS,
        group_start_hop_frames: AVERAGING_WINDOWS * hop,
        unmeasured_tail_frames: pcm_frames - analyzed_frames,
        floor_dbfs: NEG_INF_DB,
        min_phase_coherence: MIN_PHASE_COHERENCE,
        phase_convention: "left_times_conjugate_right_positive_for_left_phase_lead",
        bands: coverage.into(),
        frames,
    })
}

struct PairSpectrum {
    spectrum: WindowSpectrum,
    left: Vec<Complex<f64>>,
    right: Vec<Complex<f64>>,
}

impl PairSpectrum {
    fn new(size: usize) -> Self {
        Self {
            spectrum: WindowSpectrum::new(size),
            left: vec![Complex::default(); size],
            right: vec![Complex::default(); size],
        }
    }

    fn sum(
        &mut self,
        channels: &[Vec<f64>],
        samples: Range<usize>,
        ranges: &[Range<usize>],
        totals: &mut [CrossPower],
    ) {
        self.spectrum
            .transform(&channels[0][samples.clone()], &mut self.left);
        if let Some(channel) = channels.get(1) {
            self.spectrum.transform(&channel[samples], &mut self.right);
        }
        let scale = self.spectrum.normalization(1);
        for (range, totals) in ranges.iter().zip(totals) {
            for bin in range.clone() {
                let left = self.left[bin];
                let right = if channels.len() == 1 {
                    left
                } else {
                    self.right[bin]
                };
                let weight = scale * self.spectrum.one_sided_weight(bin);
                totals.left += left.norm_sqr() * weight;
                totals.right += right.norm_sqr() * weight;
                totals.cross += left * right.conj() * weight;
                totals.mid += ((left + right) * 0.5).norm_sqr() * weight;
                totals.side += ((left - right) * 0.5).norm_sqr() * weight;
            }
        }
    }
}

#[derive(Clone, Copy, Default)]
struct CrossPower {
    left: f64,
    right: f64,
    cross: Complex<f64>,
    mid: f64,
    side: f64,
}

impl CrossPower {
    fn read(self, count: usize, context_complete: bool) -> StereoBandReading {
        if [
            self.left,
            self.right,
            self.cross.re,
            self.cross.im,
            self.mid,
            self.side,
        ]
        .iter()
        .any(|value| !value.is_finite())
        {
            return StereoBandReading::missing(Reason::Unavailable);
        }
        let count = count as f64;
        let reading = |power| Scalar::at_floor(power_db(power / count), NEG_INF_DB);
        let left = reading(self.left);
        let right = reading(self.right);
        let mid = reading(self.mid);
        let mean = reading(self.left * 0.5 + self.right * 0.5);
        let mut fold_loss = Scalar::delta(&mid, &mean);
        if let Some(loss) = fold_loss.value() {
            fold_loss = Scalar::exact(loss.max(0.0));
        }
        let coherence = if left.value().is_none() || right.value().is_none() {
            Scalar::missing(Reason::BelowFloor)
        } else if !context_complete {
            Scalar::missing(Reason::InsufficientFrames)
        } else {
            let normalized_cross = self.cross.norm() / self.left.sqrt() / self.right.sqrt();
            Scalar::exact(normalized_cross.powi(2).clamp(0.0, 1.0))
        };
        let phase = match coherence.value() {
            Some(value) if value >= MIN_PHASE_COHERENCE => {
                let unit = self.cross / self.cross.norm();
                Measurement::exact(SignedPhase {
                    sin: unit.im,
                    cos: unit.re,
                })
            }
            Some(_) => Measurement::missing(Reason::LowCoherence),
            None => Measurement::missing(coherence.reason().unwrap_or(Reason::Unavailable)),
        };
        StereoBandReading {
            ild_db: Scalar::delta(&right, &left),
            phase,
            coherence,
            mid_dbfs: mid,
            side_dbfs: reading(self.side),
            mono_fold_loss_db: fold_loss,
        }
    }
}

impl StereoBandReading {
    fn missing(reason: Reason) -> Self {
        Self {
            ild_db: Scalar::missing(reason),
            phase: Measurement::missing(reason),
            coherence: Scalar::missing(reason),
            mid_dbfs: Scalar::missing(reason),
            side_dbfs: Scalar::missing(reason),
            mono_fold_loss_db: Scalar::missing(reason),
        }
    }
}

#[cfg(test)]
mod tests;
