//! Sample-resolution lag evidence for PCM that already shares a project clock.

use rustfft::algorithm::Radix4;
use rustfft::num_complex::Complex;
use rustfft::{Fft, FftDirection};

use super::measurement_validity::{AlignmentValidity, Reason, Scalar, Window, Windowed};
use super::{
    Alignment, AudioBuffer, ComparisonAlignment, ComparisonCancellation, alignment_max_ms,
};

const POLL_FRAMES: usize = 8192;
const MIN_CORRELATION: f64 = 0.2;
const MIN_PEAK_MARGIN: f64 = 0.01;

struct LagGeometry {
    max_lag: usize,
    fft_size: usize,
}

impl LagGeometry {
    fn new(rate: u32, frames: usize, stems: bool) -> Option<Self> {
        let max_lag =
            ((alignment_max_ms(stems) * f64::from(rate) / 1000.0) as usize).min(frames / 2);
        // Padding at least as long as the search radius makes the tested
        // portion of the circular correlation equal to linear correlation.
        let fft_size = frames.checked_add(max_lag)?.checked_next_power_of_two()?;
        Some(Self { max_lag, fft_size })
    }
}

pub(super) fn working_bytes(rate: u32, frames: usize, stems: bool) -> Option<usize> {
    let LagGeometry { max_lag, fft_size } = LagGeometry::new(rate, frames, stems)?;
    // Two spectra, two radix-4 plans and one shared execution scratch area.
    fft_size
        .checked_mul(10 * size_of::<Complex<f32>>())?
        .checked_add((2 * max_lag + 1).checked_mul(size_of::<f64>())?)
}

fn load_differences(
    spectrum: &mut [Complex<f32>],
    channel: &[f64],
    cancel: ComparisonCancellation<'_>,
) -> Result<f64, &'static str> {
    let mut previous = channel[0];
    let mut power = 0.0;
    for (samples, bins) in channel
        .chunks(POLL_FRAMES)
        .zip(spectrum.chunks_mut(POLL_FRAMES))
    {
        cancel.check()?;
        for (&sample, bin) in samples.iter().zip(bins) {
            // First differences remove DC and emphasize repeatable attacks.
            let difference = sample - previous;
            previous = sample;
            power += difference * difference;
            *bin = Complex::new(difference as f32, 0.0);
        }
    }
    spectrum[channel.len()..].fill(Complex::default());
    Ok(power)
}

pub(super) fn estimate(
    reference: &AudioBuffer,
    candidate: &AudioBuffer,
    stems: bool,
    cancel: ComparisonCancellation<'_>,
) -> Result<(Alignment, AlignmentValidity), &'static str> {
    let rate = reference.sample_rate;
    let frames = reference.frames();
    let LagGeometry { max_lag, fft_size } =
        LagGeometry::new(rate, frames, stems).ok_or("project-clock lag geometry overflow")?;
    cancel.check()?;
    let forward = Radix4::<f32>::new(fft_size, FftDirection::Forward);
    let inverse = Radix4::<f32>::new(fft_size, FftDirection::Inverse);
    let scratch_len = forward
        .get_inplace_scratch_len()
        .max(inverse.get_inplace_scratch_len());
    let mut scratch = vec![Complex::default(); scratch_len];
    let mut left = vec![Complex::default(); fft_size];
    let mut right = vec![Complex::default(); fft_size];
    let mut correlations = vec![0.0; 2 * max_lag + 1];
    let mut pairs = 0;
    for (reference, candidate) in reference.channels.iter().zip(&candidate.channels) {
        let left_power = load_differences(&mut left, reference, cancel)?;
        let right_power = load_differences(&mut right, candidate, cancel)?;
        let noise_floor = frames as f64 * 1e-12;
        if left_power < noise_floor || right_power < noise_floor {
            continue;
        }
        pairs += 1;
        forward.process_with_scratch(&mut left, &mut scratch);
        cancel.check()?;
        forward.process_with_scratch(&mut right, &mut scratch);
        for (x, y) in left.chunks_mut(POLL_FRAMES).zip(right.chunks(POLL_FRAMES)) {
            cancel.check()?;
            for (x, y) in x.iter_mut().zip(y) {
                *x = x.conj() * y;
            }
        }
        inverse.process_with_scratch(&mut left, &mut scratch);
        let scale = 1.0 / (fft_size as f64 * left_power.sqrt() * right_power.sqrt());
        let negative = left[fft_size - max_lag..].iter();
        let nonnegative = left[..=max_lag].iter();
        for (correlation, value) in correlations.iter_mut().zip(negative.chain(nonnegative)) {
            *correlation += f64::from(value.re) * scale;
        }
    }
    cancel.check()?;
    if pairs > 0 {
        for value in &mut correlations {
            *value = (*value / f64::from(pairs)).clamp(-1.0, 1.0);
        }
    }
    let magnitude = |index: usize| correlations[index].abs();
    let peak = (0..correlations.len())
        .max_by(|&a, &b| magnitude(a).total_cmp(&magnitude(b)))
        .expect("lag search includes zero");
    let runner_up = (0..correlations.len())
        .filter(|&index| {
            index.abs_diff(peak) > 1
                && (index == 0 || magnitude(index) >= magnitude(index - 1))
                && (index + 1 == correlations.len() || magnitude(index) >= magnitude(index + 1))
        })
        .map(magnitude)
        .fold(0.0_f64, f64::max);
    let reason = if pairs == 0 {
        Some(Reason::BelowFloor)
    } else if magnitude(peak) < MIN_CORRELATION
        || !magnitude(peak).is_finite()
        || (magnitude(peak) - runner_up < MIN_PEAK_MARGIN
            && !(peak == max_lag && magnitude(peak) > 1.0 - 1e-6))
    {
        Some(Reason::Unavailable)
    } else {
        None
    };
    let lag = reason.is_none().then_some(peak as i64 - max_lag as i64);
    let frames_to_ms = |frames: i64| 1000.0 * frames as f64 / f64::from(rate);
    let alignment = Alignment {
        mode: ComparisonAlignment::ProjectClock,
        lag_ms: 0.0,
        lag_samples: 0,
        applied_shift_samples: 0,
        applied_shift_ms: 0.0,
        measured_lag_samples: lag,
        measured_lag_ms: lag.map(frames_to_ms),
        spectral_corr: 0.0,
        zero_lag_corr: 0.0,
        waveform_corr: lag.map(|_| correlations[peak]),
        zero_lag_waveform_corr: (pairs > 0 && correlations[max_lag].is_finite())
            .then_some(correlations[max_lag]),
        search_ms: frames_to_ms(max_lag as i64),
        confidence: match lag {
            Some(_) if magnitude(peak) >= 0.5 => "high",
            Some(_) => "medium",
            None => "low",
        }
        .into(),
        method: "native-frame cross-correlation of channel-wise first differences".into(),
    };
    let window = Window {
        context: "whole_project_clock_span_with_fft_padding",
        fft_size: Some(fft_size),
        ..Window::new(rate, frames, frames, 1)
    };
    let support = AlignmentValidity {
        support: Windowed::new(window, alignment.clone(), reason),
        measured_lag_samples: Scalar::from_option(
            lag.map(|frames| frames as f64),
            reason.unwrap_or(Reason::Unavailable),
        ),
        applied_lag_samples: 0,
        lag_ms: Scalar::exact(0.0),
        spectral_corr: Scalar::missing(Reason::Disabled),
    };
    Ok((alignment, support))
}
