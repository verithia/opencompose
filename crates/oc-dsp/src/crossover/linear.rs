//! Linear-phase crossover design and overlap-add processing.

use super::{
    DIRECT_FRAMES, LINEAR_DELAY, LINEAR_FFT, LINEAR_MAX_BLOCK, LINEAR_TAPS, MAX_BANDS, Slope,
};
use crate::fft::{Complex, Fft};

const DESIGN_FFT: usize = 16_384;
const LINEAR_KAISER_BETA: f64 = 10.0;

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
    slope: Slope,
    fft: Fft,
    design_fft: Fft,
    input: Vec<Complex>,
    scratch: Vec<Complex>,
    h_freq: Vec<Complex>,
    head: Vec<f64>,
    pub(super) pending: usize,
    overlap: Vec<f64>,
    design_time: Vec<Complex>,
    design_mask: Vec<f64>,
    window: Vec<f64>,
}

impl LinearSplitter {
    pub(super) fn new(sample_rate: u32) -> Self {
        let mut splitter = Self {
            sample_rate: sample_rate as f64,
            bands: 2,
            freqs: [1_000.0; MAX_BANDS - 1],
            slope: Slope::Oct24,
            fft: Fft::new(LINEAR_FFT),
            design_fft: Fft::new(DESIGN_FFT),
            input: vec![Complex::default(); 2 * LINEAR_FFT],
            scratch: vec![Complex::default(); LINEAR_FFT],
            h_freq: vec![Complex::default(); MAX_BANDS * LINEAR_FFT],
            head: vec![0.0; MAX_BANDS * DIRECT_FRAMES],
            pending: 0,
            overlap: vec![0.0; MAX_BANDS * 2 * (LINEAR_TAPS - 1)],
            design_time: vec![Complex::default(); DESIGN_FFT],
            design_mask: vec![0.0; DESIGN_FFT / 2 + 1],
            window: kaiser_window(LINEAR_TAPS, LINEAR_KAISER_BETA),
        };
        splitter.configure(2, [1_000.0; MAX_BANDS - 1], Slope::Oct24);
        splitter
    }

    pub(super) fn configure(&mut self, bands: usize, freqs: [f64; MAX_BANDS - 1], slope: Slope) {
        self.bands = bands.clamp(2, MAX_BANDS);
        self.freqs = freqs;
        self.slope = slope;
        for band in 0..MAX_BANDS {
            self.design_band(band);
        }
        self.reset_state();
    }

    fn design_band(&mut self, band: usize) {
        let offset = band * LINEAR_FFT;
        if band >= self.bands {
            self.h_freq[offset..offset + LINEAR_FFT].fill(Complex::default());
            return;
        }
        let order = self.slope.order() as f64;
        for index in 0..=DESIGN_FFT / 2 {
            let freq = index as f64 * self.sample_rate / DESIGN_FFT as f64;
            let mut gain = 1.0;
            for split in 0..band {
                gain *= high_factor(freq, self.freqs[split], order);
            }
            if band + 1 < self.bands {
                gain *= low_factor(freq, self.freqs[band], order);
            }
            self.design_mask[index] = gain;
            self.design_time[index] = Complex { re: gain, im: 0.0 };
            if index > 0 && index < DESIGN_FFT / 2 {
                self.design_time[DESIGN_FFT - index] = Complex { re: gain, im: 0.0 };
            }
        }
        self.design_fft.inverse(&mut self.design_time);
        for value in self.scratch.iter_mut() {
            *value = Complex::default();
        }
        for tap in 0..LINEAR_TAPS {
            let index =
                (tap as isize - LINEAR_DELAY as isize).rem_euclid(DESIGN_FFT as isize) as usize;
            self.scratch[tap].re = self.design_time[index].re * self.window[tap];
        }
        for (tap, sample) in self.head[band * DIRECT_FRAMES..][..DIRECT_FRAMES]
            .iter_mut()
            .zip(&self.scratch)
        {
            *tap = sample.re;
        }
        self.fft.forward(&mut self.scratch);
        self.h_freq[offset..offset + LINEAR_FFT].copy_from_slice(&self.scratch);
    }

    pub(super) fn reset_state(&mut self) {
        self.pending = 0;
        self.input.fill(Complex::default());
        self.scratch.fill(Complex::default());
        self.overlap.fill(0.0);
    }

    /// Split one block. `out` uses a `[band][channel][LINEAR_MAX_BLOCK]` layout.
    pub(super) fn split(&mut self, left: &[f64], right: &[f64], out: &mut [f64], frames: usize) {
        if frames == 0 {
            return;
        }
        debug_assert!(frames <= LINEAR_MAX_BLOCK);
        if self.pending > 0 && self.pending + frames > DIRECT_FRAMES {
            // These samples have already been emitted. Only their tail is new.
            self.convolve_block(self.pending, None);
            self.pending = 0;
        }
        let end = self.pending + frames;
        for (channel, source) in [left, right].into_iter().enumerate() {
            let input = &mut self.input[channel * LINEAR_FFT..][..end];
            for (slot, &value) in input[self.pending..].iter_mut().zip(&source[..frames]) {
                *slot = Complex { re: value, im: 0.0 };
            }
            if frames < DIRECT_FRAMES {
                for band in 0..self.bands {
                    let lane = band * 2 + channel;
                    let taps = &self.head[band * DIRECT_FRAMES..][..end];
                    let overlap = &self.overlap[lane * (LINEAR_TAPS - 1)..][..end];
                    let output = &mut out[lane * LINEAR_MAX_BLOCK..][..frames];
                    for (i, dst) in output.iter_mut().enumerate() {
                        let pos = self.pending + i;
                        let local = input[..=pos]
                            .iter()
                            .rev()
                            .zip(taps)
                            .map(|(sample, tap)| sample.re * tap)
                            .sum::<f64>();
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
            self.input[input_offset + frames..input_offset + LINEAR_FFT].fill(Complex::default());
            self.fft
                .forward(&mut self.input[input_offset..input_offset + LINEAR_FFT]);
            for band in 0..self.bands {
                let h_offset = band * LINEAR_FFT;
                for index in 0..LINEAR_FFT {
                    let sample = self.input[input_offset + index];
                    let response = self.h_freq[h_offset + index];
                    self.scratch[index] = sample.times(response);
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

fn low_factor(freq: f64, corner: f64, order: f64) -> f64 {
    if freq <= 0.0 {
        return 1.0;
    }
    let ratio = (freq / corner).powf(order);
    1.0 / (1.0 + ratio)
}

fn high_factor(freq: f64, corner: f64, order: f64) -> f64 {
    if freq <= 0.0 {
        return 0.0;
    }
    let ratio = (freq / corner).powf(order);
    ratio / (1.0 + ratio)
}
