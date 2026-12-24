//! Linear-phase crossover design and overlap-add processing.

use super::{
    DIRECT_FRAMES, LINEAR_DELAY, LINEAR_FFT, LINEAR_MAX_BLOCK, LINEAR_TAPS, MAX_BANDS, Slope,
};
use crate::fft::{Complex, Fft};

const DESIGN_FFT: usize = 16_384;
const LINEAR_KAISER_BETA: f64 = 10.0;
// Keep the control clock on the input timeline, independent of host buffers.
const CONTROL_FRAMES: usize = LINEAR_DELAY / 2;

struct Response {
    spectrum: Vec<Complex>,
    head: Vec<f64>,
}

impl Response {
    fn new() -> Self {
        Self {
            spectrum: vec![Complex::default(); MAX_BANDS * LINEAR_FFT],
            head: vec![0.0; MAX_BANDS * DIRECT_FRAMES],
        }
    }
}

fn bessel_i0(x: f64) -> f64 {
    let mut sum = 1.0;
    let mut term = 1.0;
    let mut k = 1.0;
    loop {
        let factor = x / (2.0 * k);
        term *= factor * factor;
        sum += term;
        if term <= 1e-14 * sum {
            return sum;
        }
        k += 1.0;
    }
}

fn kaiser_window(length: usize, beta: f64) -> Vec<f64> {
    let denominator = bessel_i0(beta);
    let half = (length - 1) as f64 / 2.0;
    (0..length)
        .map(|index| {
            let x = (index as f64 - half) / half;
            bessel_i0(beta * (1.0 - x * x).max(0.0).sqrt()) / denominator
        })
        .collect()
}

pub(super) struct LinearSplitter {
    sample_rate: f64,
    bands: usize,
    freqs: [f64; MAX_BANDS - 1],
    target: [f64; MAX_BANDS - 1],
    clock: usize,
    started: bool,
    fading: bool,
    slope: Slope,
    fft: Fft,
    design_fft: Fft,
    input: Vec<Complex>,
    scratch: Vec<Complex>,
    current: Response,
    previous: Response,
    previous_input: Vec<Complex>,
    pub(super) pending: usize,
    overlap: Vec<f64>,
    design_time: Vec<Complex>,
    remainder: Vec<f64>,
    window: Vec<f64>,
    #[cfg(test)]
    designs: usize,
}

impl LinearSplitter {
    pub(super) fn new(sample_rate: u32) -> Self {
        // The owning crossover starts in Minimum mode. Reserve scratch now,
        // but only design FIRs when Linear is selected.
        Self {
            sample_rate: sample_rate.max(1) as f64,
            bands: 2,
            freqs: [0.0; MAX_BANDS - 1],
            target: [1_000.0; MAX_BANDS - 1],
            clock: 0,
            started: false,
            fading: false,
            slope: Slope::Oct24,
            fft: Fft::new(LINEAR_FFT),
            design_fft: Fft::new(DESIGN_FFT),
            input: vec![Complex::default(); 2 * LINEAR_FFT],
            scratch: vec![Complex::default(); LINEAR_FFT],
            current: Response::new(),
            previous: Response::new(),
            previous_input: vec![Complex::default(); LINEAR_FFT],
            pending: 0,
            overlap: vec![0.0; MAX_BANDS * 2 * (LINEAR_TAPS - 1)],
            design_time: vec![Complex::default(); DESIGN_FFT],
            remainder: vec![0.0; DESIGN_FFT / 2 + 1],
            window: kaiser_window(LINEAR_TAPS, LINEAR_KAISER_BETA),
            #[cfg(test)]
            designs: 0,
        }
    }

    pub(super) fn configure(&mut self, bands: usize, freqs: [f64; MAX_BANDS - 1], slope: Slope) {
        self.bands = bands.clamp(2, MAX_BANDS);
        self.target = freqs;
        self.slope = slope;
        self.design_response(0);
        self.reset_state();
    }

    pub(super) fn set_frequencies(&mut self, freqs: [f64; MAX_BANDS - 1]) {
        self.target = freqs;
    }

    pub(super) fn frames_until_update(&self) -> usize {
        CONTROL_FRAMES - self.clock
    }

    fn design_response(&mut self, first_changed: usize) {
        self.freqs = self.target;
        // Moving an upper split leaves every band below it untouched.
        let bins = first_changed * LINEAR_FFT;
        let taps = first_changed * DIRECT_FRAMES;
        self.current.spectrum[..bins].copy_from_slice(&self.previous.spectrum[..bins]);
        self.current.head[..taps].copy_from_slice(&self.previous.head[..taps]);
        // Each split takes a fraction of the previous high band. Evaluate
        // each transition only once per bin, including in a four-band rack.
        self.remainder.fill(1.0);
        for band in 0..self.bands {
            self.prepare_mask(band);
            if band >= first_changed {
                self.design_band(band);
            }
        }
    }

    fn prepare_mask(&mut self, band: usize) {
        let order = self.slope.order() as f64;
        for (index, remainder) in self.remainder.iter_mut().enumerate() {
            let gain = if band + 1 == self.bands {
                *remainder
            } else {
                // Preserve the static splitter's rounding for both masks.
                let hz = index as f64 * self.sample_rate / DESIGN_FFT as f64;
                let ratio = (hz / self.freqs[band]).powf(order);
                let low = *remainder * (1.0 / (1.0 + ratio));
                *remainder *= ratio / (1.0 + ratio);
                low
            };
            self.design_time[index] = Complex { re: gain, im: 0.0 };
            if index > 0 && index < DESIGN_FFT / 2 {
                self.design_time[DESIGN_FFT - index] = Complex { re: gain, im: 0.0 };
            }
        }
    }

    fn design_band(&mut self, band: usize) {
        #[cfg(test)]
        {
            self.designs += 1;
        }
        let offset = band * LINEAR_FFT;
        self.design_fft.inverse(&mut self.design_time);
        for value in self.scratch.iter_mut() {
            *value = Complex::default();
        }
        for tap in 0..LINEAR_TAPS {
            let index =
                (tap as isize - LINEAR_DELAY as isize).rem_euclid(DESIGN_FFT as isize) as usize;
            self.scratch[tap].re = self.design_time[index].re * self.window[tap];
        }
        for (tap, sample) in self.current.head[band * DIRECT_FRAMES..][..DIRECT_FRAMES]
            .iter_mut()
            .zip(&self.scratch)
        {
            *tap = sample.re;
        }
        self.fft.forward(&mut self.scratch);
        self.current.spectrum[offset..offset + LINEAR_FFT].copy_from_slice(&self.scratch);
    }

    pub(super) fn reset_state(&mut self) {
        self.clock = 0;
        self.started = false;
        self.fading = false;
        self.pending = 0;
        self.input.fill(Complex::default());
        self.scratch.fill(Complex::default());
        self.overlap.fill(0.0);
    }

    /// Split one block. `out` uses a `[band][channel][LINEAR_MAX_BLOCK]` layout.
    pub(super) fn split(&mut self, left: &[f64], right: &[f64], out: &mut [f64], frames: usize) {
        debug_assert!(frames <= LINEAR_MAX_BLOCK);
        let mut offset = 0;
        while offset < frames {
            let active = self.bands - 1;
            let change = (0..active).find(|&i| self.target[i] != self.freqs[i]);
            if self.clock == 0 && (change.is_some() || self.fading) {
                // Old short blocks have emitted their heads. Finish their
                // tails with the responses that were active on input.
                if self.pending != 0 {
                    self.convolve_block(self.pending, None);
                    self.pending = 0;
                }
                self.fading = change.is_some() && self.started;
                if let Some(first_changed) = change {
                    std::mem::swap(&mut self.previous, &mut self.current);
                    self.design_response(first_changed);
                }
            }
            let mut span = frames - offset;
            if self.fading || (change.is_some() && self.clock != 0) {
                span = span.min(self.frames_until_update());
            }
            self.split_span(&left[offset..], &right[offset..], &mut out[offset..], span);
            self.started = true;
            self.clock = (self.clock + span) % CONTROL_FRAMES;
            offset += span;
        }
    }

    fn split_span(&mut self, left: &[f64], right: &[f64], out: &mut [f64], frames: usize) {
        if self.pending > 0 && self.pending + frames > DIRECT_FRAMES {
            // These samples have already been emitted. Only their tail is new.
            self.convolve_block(self.pending, None);
            self.pending = 0;
        }
        let end = self.pending + frames;
        for (channel, source) in [left, right].into_iter().enumerate() {
            let input = &mut self.input[channel * LINEAR_FFT..][..end];
            // Weight each *input* once. The complete impulse response of
            // that sample, including later blocks, then has the same blend.
            for (i, slot) in input[self.pending..].iter_mut().enumerate() {
                let value = source[i];
                let old = if self.fading {
                    value * (CONTROL_FRAMES - 1 - self.clock - i) as f64 / CONTROL_FRAMES as f64
                } else {
                    0.0
                };
                *slot = Complex::new(value - old, old);
            }
            if frames < DIRECT_FRAMES {
                for band in 0..self.bands {
                    let lane = band * 2 + channel;
                    let taps = &self.current.head[band * DIRECT_FRAMES..][..end];
                    let previous = &self.previous.head[band * DIRECT_FRAMES..][..end];
                    let overlap = &self.overlap[lane * (LINEAR_TAPS - 1)..][..end];
                    let output = &mut out[lane * LINEAR_MAX_BLOCK..][..frames];
                    for (i, dst) in output.iter_mut().enumerate() {
                        let pos = self.pending + i;
                        let samples = input[..=pos].iter().rev().zip(taps);
                        let local = if self.fading {
                            samples
                                .zip(previous)
                                .map(|((sample, tap), old)| sample.re * tap + sample.im * old)
                                .sum::<f64>()
                        } else {
                            samples.map(|(sample, tap)| sample.re * tap).sum::<f64>()
                        };
                        *dst = local + overlap[pos];
                    }
                }
            }
        }
        if frames < DIRECT_FRAMES {
            self.pending = end;
        } else {
            self.convolve_block(frames, Some(out));
        }
    }

    fn convolve_block(&mut self, frames: usize, mut output: Option<&mut [f64]>) {
        for channel in 0..2 {
            let input_offset = channel * LINEAR_FFT;
            let input = &mut self.input[input_offset..][..LINEAR_FFT];
            input[frames..].fill(Complex::default());
            if self.fading {
                for (old, sample) in self.previous_input.iter_mut().zip(&mut input[..frames]) {
                    *old = Complex::new(sample.im, 0.0);
                    sample.im = 0.0;
                }
                self.previous_input[frames..].fill(Complex::default());
                self.fft.forward(&mut self.previous_input);
            }
            self.fft.forward(input);
            for band in 0..self.bands {
                let h_offset = band * LINEAR_FFT;
                for (index, sample) in input.iter().enumerate() {
                    let y = sample.times(self.current.spectrum[h_offset + index]);
                    self.scratch[index] = if self.fading {
                        y.plus(
                            self.previous_input[index]
                                .times(self.previous.spectrum[h_offset + index]),
                        )
                    } else {
                        y
                    };
                }
                self.fft.inverse(&mut self.scratch);
                let overlap_offset = (band * 2 + channel) * (LINEAR_TAPS - 1);
                if let Some(out) = output.as_deref_mut() {
                    let out_offset = (band * 2 + channel) * LINEAR_MAX_BLOCK;
                    for frame in 0..frames {
                        out[out_offset + frame] =
                            self.scratch[frame].re + self.overlap[overlap_offset + frame];
                    }
                }
                for tap in 0..(LINEAR_TAPS - 1) {
                    let convolution = self.scratch[frames + tap].re;
                    let previous = if frames + tap < LINEAR_TAPS - 1 {
                        self.overlap[overlap_offset + frames + tap]
                    } else {
                        0.0
                    };
                    self.overlap[overlap_offset + tap] = convolution + previous;
                }
            }
        }
    }

    pub(super) fn latency_samples(&self) -> u32 {
        LINEAR_DELAY as u32
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const OLD: [f64; 3] = [90.0, 900.0, 4_000.0];
    const NEW: [f64; 3] = [375.0, 2_500.0, 12_000.0];

    fn splitter(freqs: [f64; 3]) -> LinearSplitter {
        let mut split = LinearSplitter::new(48_000);
        split.configure(MAX_BANDS, freqs, Slope::Oct48);
        split
    }

    #[test]
    fn retuning_matches_two_static_responses_weighted_at_input_time() {
        let mut moving = splitter(OLD);
        let mut low = splitter(OLD);
        let mut high = splitter(NEW);
        let mut actual = vec![0.0; MAX_BANDS * 2 * LINEAR_MAX_BLOCK];
        let mut from = actual.clone();
        let mut to = actual.clone();
        let mut frame = 0;
        // Leave a short direct head pending when the target changes, then
        // straddle both ends of the fade and drain both impulse responses.
        for len in [73, 460, 7, 31, 146, 63, 11, 561, 2_048] {
            if frame == 73 {
                moving.set_frequencies(NEW);
            }
            let mut left = vec![0.0; len];
            let mut right = left.clone();
            let mut old = [left.clone(), left.clone()];
            let mut new = old.clone();
            for i in 0..len {
                let t = frame + i;
                if t < 1_300 {
                    left[i] = (t as f64 * 0.071).sin();
                    right[i] = (t as f64 * 1.653).cos();
                }
                let ramp = (t + 1).saturating_sub(CONTROL_FRAMES).min(CONTROL_FRAMES) as f64
                    / CONTROL_FRAMES as f64;
                for (channel, sample) in [left[i], right[i]].into_iter().enumerate() {
                    old[channel][i] = sample * (1.0 - ramp);
                    new[channel][i] = sample * ramp;
                }
            }
            low.split(&old[0], &old[1], &mut from, len);
            high.split(&new[0], &new[1], &mut to, len);
            moving.split(&left, &right, &mut actual, len);
            for lane in 0..MAX_BANDS * 2 {
                for i in 0..len {
                    let k = lane * LINEAR_MAX_BLOCK + i;
                    let diff = actual[k] - (from[k] + to[k]);
                    assert!(
                        diff.abs() < 1e-10,
                        "lane {lane} frame {} error {diff}",
                        frame + i
                    );
                }
            }
            frame += len;
        }
    }

    #[test]
    fn dense_updates_preserve_the_delayed_sum_and_bound_design_work() {
        let mut split = splitter(OLD);
        let mut out = vec![0.0; MAX_BANDS * 2 * LINEAR_MAX_BLOCK];
        let input = |i: usize| (i as f64 * 0.174).sin();
        let before = split.designs;
        let operations = oc_test_support::operations(|| {
            for frame in 0..8 * CONTROL_FRAMES {
                let x = frame as f64 / (8 * CONTROL_FRAMES) as f64;
                split.set_frequencies([
                    90.0 + 120.0 * x,
                    910.0 + 200.0 * x,
                    4_000.0 + 10_000.0 * x,
                ]);
                split.split(&[input(frame)], &[-input(frame)], &mut out, 1);
                let delayed = frame.checked_sub(LINEAR_DELAY).map_or(0.0, input);
                for (c, expected) in [delayed, -delayed].into_iter().enumerate() {
                    let sum: f64 = (0..MAX_BANDS)
                        .map(|band| out[(2 * band + c) * LINEAR_MAX_BLOCK])
                        .sum();
                    assert!((sum - expected).abs() < 1e-10, "frame {frame} sum {sum}");
                }
            }
            // The first update moves split 2 alone. Its lowest band reuses
            // the prepared response. All later ticks change all three splits.
            let designs = (MAX_BANDS - 1) + 7 * MAX_BANDS;
            assert_eq!(split.designs - before, designs);
            // Reset discards both tails. The first frequency applies without
            // fading from the previous run, ignoring intermediate writes.
            split.reset_state();
            split.set_frequencies(OLD);
            split.set_frequencies(NEW);
            split.split(&[0.0; 512], &[0.0; 512], &mut out, 512);
            assert!(!split.fading);
            assert_eq!(split.freqs, NEW);
            assert_eq!(split.designs - before, designs + MAX_BANDS);
            for lane in out.chunks_exact(LINEAR_MAX_BLOCK) {
                assert!(lane[..512].iter().all(|&v| v == 0.0));
            }
        });
        assert_eq!(operations, 0);
    }
}
