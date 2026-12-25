//! Exact-length body-band transforms. Planning and workspace admission
//! share the same convolution geometry, including after alignment.

use super::{AudioBuffer, ComparisonCancellation};
use rustfft::algorithm::{BluesteinsAlgorithm, Radix4};
use rustfft::num_complex::Complex;
use rustfft::{Fft, FftDirection, FftPlanner};
use std::ops::Range;
use std::sync::Arc;

type FftPlan = Arc<dyn Fft<f64>>;

pub(super) fn smooth_fft_len(mut frames: usize) -> bool {
    for prime in [2, 3, 5, 7] {
        while frames > 1 && frames.is_multiple_of(prime) {
            frames /= prime;
        }
    }
    frames == 1
}

fn body_convolution_len(frames: usize) -> Option<usize> {
    frames
        .checked_mul(2)?
        .checked_sub(1)?
        .checked_next_power_of_two()
}

pub(super) fn working_bytes(frames: usize) -> Option<usize> {
    // Admission precedes alignment, which may turn a smooth length into an
    // awkward one. For the radix-4 Bluestein route, charge N for data, N for
    // outer twiddles, M for the convolution multiplier, 2M for radix-4
    // twiddle capacity, and 2M for execution scratch. Smooth RustFFT plans
    // need less space: their mixed-radix stages have no prime convolution,
    // and the two plan trees, scratch and data fit within twelve N slots.
    let inner = body_convolution_len(frames)?;
    frames
        .checked_mul(2)?
        .checked_add(inner.checked_mul(5)?)?
        .checked_mul(size_of::<Complex<f64>>())
}

pub(super) struct BodyFft {
    forward: FftPlan,
    inverse: Option<FftPlan>,
    spectrum: Vec<Complex<f64>>,
    scratch: Vec<Complex<f64>>,
}

impl BodyFft {
    pub(super) fn new(frames: usize) -> Result<Self, String> {
        let (forward, inverse): (FftPlan, Option<FftPlan>) = if smooth_fft_len(frames) {
            let mut planner = FftPlanner::<f64>::new();
            (
                planner.plan_fft_forward(frames),
                Some(planner.plan_fft_inverse(frames)),
            )
        } else {
            let inner_len =
                body_convolution_len(frames).ok_or("comparison body FFT length overflow")?;
            let inner = Arc::new(Radix4::<f64>::new(inner_len, FftDirection::Forward));
            (Arc::new(BluesteinsAlgorithm::new(frames, inner)), None)
        };
        let scratch_len = inverse
            .as_ref()
            .map_or(0, |fft| fft.get_inplace_scratch_len())
            .max(forward.get_inplace_scratch_len());
        Ok(Self {
            forward,
            inverse,
            spectrum: vec![Complex::new(0.0, 0.0); frames],
            scratch: vec![Complex::new(0.0, 0.0); scratch_len],
        })
    }

    /// The half-open bin range follows the exact-length transform's grid.
    pub(super) fn band_bins(rate: u32, frames: usize, edges: [f64; 2]) -> Range<usize> {
        let bin_hz = f64::from(rate) / frames as f64;
        let bins = frames / 2 + 1;
        let bin_at_or_above = |hz: f64| {
            // The multiply matches the transform's frequency test at edges.
            let mut bin = ((hz / bin_hz).ceil() as usize).min(bins);
            if bin > 0 && ((bin - 1) as f64) * bin_hz >= hz {
                bin -= 1;
            }
            if bin < bins && (bin as f64) * bin_hz < hz {
                bin += 1;
            }
            bin
        };
        bin_at_or_above(edges[0])..bin_at_or_above(edges[1])
    }

    /// Peak of a brick-wall FFT band split over all channels.
    pub(super) fn band_peak(
        &mut self,
        buffer: &AudioBuffer,
        bins: &Range<usize>,
        cancel: ComparisonCancellation<'_>,
    ) -> Result<f64, &'static str> {
        let frames = buffer.frames();
        let scale = 1.0 / frames as f64;
        let mut peak = 0.0_f64;
        for channel in &buffer.channels {
            for (index, (slot, &sample)) in self.spectrum.iter_mut().zip(channel).enumerate() {
                if index.is_multiple_of(4_096) {
                    cancel.check()?;
                }
                *slot = Complex::new(sample, 0.0);
            }
            cancel.check()?;
            self.forward
                .process_with_scratch(&mut self.spectrum, &mut self.scratch);
            for (bin, slot) in self.spectrum.iter_mut().enumerate() {
                if bin.is_multiple_of(4_096) {
                    cancel.check()?;
                }
                if !bins.contains(&bin) {
                    *slot = Complex::new(0.0, 0.0);
                }
            }
            let inverse = if let Some(inverse) = &self.inverse {
                inverse
            } else {
                // Conjugation gives the inverse with the same Bluestein plan.
                // The final conjugation leaves the measured real part intact.
                for (index, slot) in self.spectrum.iter_mut().enumerate() {
                    if index.is_multiple_of(4_096) {
                        cancel.check()?;
                    }
                    *slot = slot.conj();
                }
                &self.forward
            };
            cancel.check()?;
            inverse.process_with_scratch(&mut self.spectrum, &mut self.scratch);
            for (index, value) in self.spectrum.iter().enumerate() {
                if index.is_multiple_of(4_096) {
                    cancel.check()?;
                }
                peak = peak.max((value.re * scale).abs());
            }
        }
        Ok(peak)
    }
}
