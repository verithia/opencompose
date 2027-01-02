//! Linear-phase crossover design and overlap-add processing.

use std::sync::OnceLock;

use super::{
    DIRECT_FRAMES, LINEAR_DELAY, LINEAR_FFT, LINEAR_MAX_BLOCK, LINEAR_TAPS, MAX_BANDS, Slope,
};
use crate::fft::{BlockFft, Complex, Fft};

const DESIGN_FFT: usize = 16_384;
const LINEAR_KAISER_BETA: f64 = 10.0;
// Keep the control clock on the input timeline, independent of host buffers.
pub(super) const CONTROL_FRAMES: usize = LINEAR_DELAY / 2;

// A target belongs to the clock edge that sampled it. Later writes must
// never leak into half of a filter bank that is still being prepared.
#[derive(Clone, Copy)]
struct Design {
    freqs: [f64; MAX_BANDS - 1],
    first_changed: usize,
    next_band: usize,
}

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

fn linear_fft_plan() -> &'static Fft {
    static PLAN: OnceLock<Fft> = OnceLock::new();
    PLAN.get_or_init(|| Fft::new(LINEAR_FFT))
}

fn design_fft_plan() -> &'static Fft {
    static PLAN: OnceLock<Fft> = OnceLock::new();
    PLAN.get_or_init(|| Fft::new(DESIGN_FFT))
}

fn linear_kaiser_window() -> &'static [f64] {
    static WINDOW: OnceLock<Box<[f64]>> = OnceLock::new();
    WINDOW
        .get_or_init(|| kaiser_window(LINEAR_TAPS, LINEAR_KAISER_BETA).into_boxed_slice())
        .as_ref()
}

pub(super) struct LinearSplitter {
    sample_rate: f64,
    bands: usize,
    freqs: [f64; MAX_BANDS - 1],
    target: [f64; MAX_BANDS - 1],
    clock: usize,
    started: bool,
    live_response: bool,
    dry: Vec<[f64; 2]>,
    dry_pos: usize,
    fading: bool,
    slope: Slope,
    fft: &'static Fft,
    design_fft: &'static Fft,
    block_fft: BlockFft,
    response_fft: BlockFft,
    response_bins: Vec<f64>,
    input: Vec<Complex>,
    scratch: Vec<Complex>,
    current: Response,
    previous: Response,
    pub(super) pending: usize,
    overlap: Vec<f64>,
    design: Option<Design>,
    taps: Vec<f64>,
    design_time: Vec<Complex>,
    design_bins: Vec<f64>,
    remainder: Vec<f64>,
    bin_powers: Vec<f64>,
    window: &'static [f64],
    #[cfg(test)]
    designs: usize,
}

impl LinearSplitter {
    pub(super) fn new(sample_rate: u32) -> Self {
        Self {
            sample_rate: sample_rate.max(1) as f64,
            bands: 2,
            freqs: [0.0; MAX_BANDS - 1],
            target: [1_000.0; MAX_BANDS - 1],
            clock: 0,
            started: false,
            live_response: false,
            dry: vec![[0.; 2]; LINEAR_DELAY],
            dry_pos: 0,
            fading: false,
            slope: Slope::Oct24,
            fft: linear_fft_plan(),
            design_fft: design_fft_plan(),
            block_fft: BlockFft::new(LINEAR_FFT),
            response_fft: BlockFft::new(LINEAR_FFT / 4),
            response_bins: vec![0.; LINEAR_FFT / 2],
            input: vec![Complex::default(); 2 * LINEAR_FFT],
            scratch: vec![Complex::default(); LINEAR_FFT],
            current: Response::new(),
            previous: Response::new(),
            pending: 0,
            overlap: vec![0.0; MAX_BANDS * 2 * (LINEAR_TAPS - 1)],
            design: None,
            taps: vec![0.0; MAX_BANDS * LINEAR_TAPS],
            design_time: vec![Complex::default(); DESIGN_FFT],
            design_bins: vec![0.0; DESIGN_FFT / 2 + 1],
            remainder: vec![0.0; DESIGN_FFT / 2 + 1],
            bin_powers: vec![0.0; DESIGN_FFT / 2 + 1],
            window: linear_kaiser_window(),
            #[cfg(test)]
            designs: 0,
        }
    }

    pub(super) fn configure(&mut self, bands: usize, freqs: [f64; MAX_BANDS - 1], slope: Slope) {
        self.bands = bands.clamp(2, MAX_BANDS);
        self.target = freqs;
        self.slope = slope;
        // A preset can change all structural parameters in succession.
        // Defer initial design until the owner has applied every write.
        self.freqs = [0.0; MAX_BANDS - 1];
        self.reset_state();
    }

    /// Update the sample rate in place without heap allocation and invalidate
    /// cached crossover spectra so the next prepare/split redesigns for `sr`.
    pub(super) fn set_sample_rate_rt(
        &mut self,
        sample_rate: f64,
        target_freqs: [f64; MAX_BANDS - 1],
    ) {
        self.sample_rate = sample_rate;
        self.target = target_freqs;
        self.freqs = [0.0; MAX_BANDS - 1];
        self.reset_state();
    }

    pub(super) fn set_frequencies(&mut self, freqs: [f64; MAX_BANDS - 1]) {
        self.target = freqs;
    }

    pub(super) fn frames_until_update(&self) -> usize {
        CONTROL_FRAMES - self.clock
    }

    pub(super) fn prepare(&mut self) {
        let active = self.bands - 1;
        if self.started || self.freqs[..active] == self.target[..active] {
            return;
        }
        for (i, power) in self.bin_powers.iter_mut().enumerate() {
            *power =
                (i as f64 * self.sample_rate / DESIGN_FFT as f64).powi(self.slope.order() as i32);
        }
        self.begin_design(0);
        self.design_until(CONTROL_FRAMES);
        self.install_response();
    }

    fn begin_design(&mut self, first_changed: usize) {
        self.design = Some(Design {
            freqs: self.target,
            first_changed,
            next_band: 0,
        });
        self.remainder.fill(1.0);
    }

    fn design_until(&mut self, end: usize) {
        let Some(mut design) = self.design else {
            return;
        };
        // Distribute the long inverse FFTs across the control period. The
        // midpoint of each slot avoids the direct-head convolution flush.
        let slot = CONTROL_FRAMES / MAX_BANDS;
        while design.next_band < self.bands - usize::from(self.started)
            && design.next_band * slot + slot / 2 < end
        {
            let band = design.next_band;
            self.prepare_mask(band, design.freqs);
            if band >= design.first_changed {
                self.design_band(band);
            }
            design.next_band += 1;
        }
        self.design = Some(design);
    }

    fn install_response(&mut self) {
        let Some(design) = self.design.take() else {
            return;
        };
        debug_assert_eq!(design.next_band, self.bands - usize::from(self.started));
        self.freqs = design.freqs;
        self.live_response = self.started;
        std::mem::swap(&mut self.previous, &mut self.current);
        let first_changed = design.first_changed;
        // Moving an upper split leaves every band below it untouched.
        let bins = first_changed * LINEAR_FFT;
        let taps = first_changed * DIRECT_FRAMES;
        self.current.spectrum[..bins].copy_from_slice(&self.previous.spectrum[..bins]);
        self.current.head[..taps].copy_from_slice(&self.previous.head[..taps]);
        for band in first_changed..design.next_band {
            self.install_band(band);
        }
    }

    fn prepare_mask(&mut self, band: usize, freqs: [f64; MAX_BANDS - 1]) {
        let order = self.slope.order();
        if self.started {
            // The ordered bin powers depend only on the structural
            // slope and sample rate. Retuning changes one scalar per split.
            let split_power = freqs[band].powi(order as i32);
            for ((bin, rest), power) in self
                .design_bins
                .iter_mut()
                .zip(&mut self.remainder)
                .zip(&self.bin_powers)
            {
                let factor = *rest / (split_power + power);
                *rest = factor * power;
                *bin = factor * split_power;
            }
            return;
        }
        for (index, remainder) in self.remainder.iter_mut().enumerate() {
            let gain = if band + 1 == self.bands {
                *remainder
            } else {
                // Full initial preparation preserves the reference rounding.
                let hz = index as f64 * self.sample_rate / DESIGN_FFT as f64;
                let x = hz / freqs[band];
                let ratio = x.powf(order as f64);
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
        let taps = &mut self.taps[band * LINEAR_TAPS..][..LINEAR_TAPS];
        if self.started {
            // The live design needs only the central taps of a real, even
            // response. Fold it into the existing convolution plan. The
            // mask resolution and Kaiser window stay the same.
            self.design_fft.inverse_even_prefix(
                &self.design_bins,
                &mut self.block_fft,
                &mut self.scratch,
                &mut taps[LINEAR_DELAY..],
            );
            let (negative, nonnegative) = taps.split_at_mut(LINEAR_DELAY);
            for (tap, weight) in nonnegative.iter_mut().zip(&self.window[LINEAR_DELAY..]) {
                *tap *= *weight;
            }
            // The centered window is even, so one half supplies both sides.
            for (tap, mirror) in negative.iter_mut().zip(nonnegative[1..].iter().rev()) {
                *tap = *mirror;
            }
        } else {
            self.design_fft.inverse(&mut self.design_time);
            for (tap, value) in taps.iter_mut().enumerate() {
                let index =
                    (tap as isize - LINEAR_DELAY as isize).rem_euclid(DESIGN_FFT as isize) as usize;
                *value = self.design_time[index].re;
            }
            for (value, weight) in taps.iter_mut().zip(self.window) {
                *value *= *weight;
            }
        }
    }

    fn install_band(&mut self, band: usize) {
        let offset = band * LINEAR_FFT;
        let taps = &self.taps[band * LINEAR_TAPS..][..LINEAR_TAPS];
        self.current.head[band * DIRECT_FRAMES..][..DIRECT_FRAMES]
            .copy_from_slice(&taps[..DIRECT_FRAMES]);
        let response = &mut self.current.spectrum[offset..][..LINEAR_FFT];
        if !self.started {
            response[LINEAR_TAPS..].fill(Complex::default());
            for (sample, tap) in response.iter_mut().zip(taps) {
                *sample = Complex::new(*tap, 0.0);
            }
            self.fft.forward(response);
            return;
        }
        // A live kernel is even about its centre. Transform its positive
        // half as a real cosine series, then apply the quarter-cycle delay.
        // Only the Nyquist bin needs a separate alternating sum.
        const _: () = assert!(LINEAR_FFT == 4 * LINEAR_DELAY);
        let half = LINEAR_FFT / 2;
        let positive_taps = &taps[LINEAR_DELAY..];
        self.design_bins[..positive_taps.len()].copy_from_slice(positive_taps);
        self.design_bins[positive_taps.len()..=half].fill(0.0);
        let mut nyquist = positive_taps[0];
        for (i, &x) in positive_taps[1..].iter().enumerate() {
            nyquist += if i % 2 == 0 { -2. * x } else { 2. * x };
        }
        self.fft.inverse_even_prefix(
            &self.design_bins[..=half],
            &mut self.response_fft,
            &mut self.scratch[..LINEAR_FFT / 4],
            &mut self.response_bins,
        );
        let gain = LINEAR_FFT as f64;
        for (group, bins) in response[..half]
            .chunks_exact_mut(4)
            .zip(self.response_bins.chunks_exact(4))
        {
            group[0] = Complex::new(gain * bins[0], 0.);
            group[1] = Complex::new(0., -gain * bins[1]);
            group[2] = Complex::new(-gain * bins[2], 0.);
            group[3] = Complex::new(0., gain * bins[3]);
        }
        response[half] = Complex::new(nyquist, 0.);
        let (lower, upper) = response.split_at_mut(half);
        for (x, y) in upper[1..].iter_mut().zip(lower.iter().rev()) {
            *x = y.conj();
        }
    }

    pub(super) fn reset_state(&mut self) {
        // A fresh pass must start with the canonical cold response even
        // when the last sweep ended exactly on the new initial setting.
        self.dry.fill([0.; 2]);
        self.dry_pos = 0;
        if self.live_response || self.design.is_some() {
            self.freqs.fill(0.0);
            self.live_response = false;
        }
        self.design = None;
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
        // Direct callers can omit block preparation. A frame-zero automation
        // point can also supersede the initial preset after preparation.
        if !self.started && frames > 0 {
            self.prepare();
        }
        let mut offset = 0;
        while offset < frames {
            let active = self.bands - 1;
            if self.clock == 0 {
                if self.design.is_some() || self.fading {
                    // Pending input still belongs to the previous response pair.
                    if self.pending != 0 {
                        self.convolve_block(self.pending, None);
                        self.pending = 0;
                    }
                    self.fading = self.design.is_some();
                    self.install_response();
                }
                if let Some(first) = (0..active).find(|&i| self.target[i] != self.freqs[i]) {
                    self.begin_design(first);
                }
            }
            let mut span = frames - offset;
            let updating = self.fading
                || self.design.is_some()
                || self.target[..active] != self.freqs[..active];
            if updating {
                span = span.min(self.frames_until_update());
            }
            // Fill the direct head across short host callbacks. Let the FFT
            // that completes it supply the newly requested frames as well.
            if span < DIRECT_FRAMES {
                span = span.min(DIRECT_FRAMES - self.pending);
            }
            if updating {
                self.design_until(self.clock + span);
            }
            self.split_span(&left[offset..], &right[offset..], &mut out[offset..], span);
            self.update_residual(&left[offset..], &right[offset..], &mut out[offset..], span);
            self.started = true;
            self.clock = (self.clock + span) % CONTROL_FRAMES;
            offset += span;
        }
    }

    // The complementary masks sum to one. Their windowed impulse
    // responses therefore add to a pure delay, including during a fade
    // weighted at input time. Keep the delay warm before the first move.
    fn update_residual(&mut self, left: &[f64], right: &[f64], out: &mut [f64], frames: usize) {
        let last = (self.bands - 1) * 2 * LINEAR_MAX_BLOCK;
        let mut i = 0;
        while i < frames {
            let len = (frames - i).min(LINEAR_DELAY - self.dry_pos);
            let delay = &mut self.dry[self.dry_pos..self.dry_pos + len];
            if self.live_response {
                for (k, &[l, r]) in delay.iter().enumerate() {
                    out[last + i + k] = l;
                    out[last + LINEAR_MAX_BLOCK + i + k] = r;
                }
            }
            for (k, values) in delay.iter_mut().enumerate() {
                *values = [left[i + k], right[i + k]];
            }
            self.dry_pos = (self.dry_pos + len) % LINEAR_DELAY;
            i += len;
        }
        if self.live_response {
            let (bands, residual) = out.split_at_mut(last);
            for (lane_index, lane) in bands.chunks_exact(LINEAR_MAX_BLOCK).enumerate() {
                let c = (lane_index % 2) * LINEAR_MAX_BLOCK;
                for (dst, src) in residual[c..][..frames].iter_mut().zip(lane) {
                    *dst -= src;
                }
            }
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
            if end < DIRECT_FRAMES {
                for band in 0..self.bands - usize::from(self.live_response) {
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
        if end < DIRECT_FRAMES {
            self.pending = end;
        } else {
            self.convolve_block(end, Some(out));
            self.pending = 0;
        }
    }

    fn convolve_block(&mut self, frames: usize, mut output: Option<&mut [f64]>) {
        // Short spans pay the cost of a full convolution many times per
        // period. Pack their two real inputs as we do for each fade branch.
        // Keep independent channels for long stationary overlap-add runs.
        let packed = self.live_response || frames <= CONTROL_FRAMES;
        if packed {
            // Both channels see the same real FIR. A complex transform of
            // L + iR applies it to both at once. Transpose the two weighted
            // input rows in place so a fade still takes two forward FFTs.
            let (current, previous) = self.input.split_at_mut(LINEAR_FFT);
            for (a, b) in current[..frames].iter_mut().zip(&mut previous[..frames]) {
                std::mem::swap(&mut a.im, &mut b.re);
            }
        }
        let inputs = if packed && !self.fading { 1 } else { 2 };
        for input in self.input.chunks_exact_mut(LINEAR_FFT).take(inputs) {
            input[frames..].fill(Complex::default());
            if packed {
                self.block_fft.forward(input);
            } else {
                self.fft.forward(input);
            }
        }
        let (first, second) = self.input.split_at(LINEAR_FFT);
        for band in 0..self.bands - usize::from(self.live_response) {
            let start = band * LINEAR_FFT;
            let response = &self.current.spectrum[start..][..LINEAR_FFT];
            if packed {
                if self.fading {
                    let old = &self.previous.spectrum[start..][..LINEAR_FFT];
                    let current = first.iter().zip(response);
                    let previous = second.iter().zip(old);
                    for (dest, ((input, kernel), (old_input, old_kernel))) in
                        self.scratch.iter_mut().zip(current.zip(previous))
                    {
                        *dest = input * kernel + old_input * old_kernel;
                    }
                } else {
                    for (dest, (input, kernel)) in
                        self.scratch.iter_mut().zip(first.iter().zip(response))
                    {
                        *dest = input * kernel;
                    }
                }
                self.block_fft.inverse(&mut self.scratch);
                for channel in 0..2 {
                    let lane = 2 * band + channel;
                    Self::emit(
                        self.pending,
                        &self.scratch,
                        &mut self.overlap,
                        output.as_deref_mut(),
                        frames,
                        lane,
                        |x| if channel == 0 { x.re } else { x.im },
                    );
                }
            } else {
                // Preserve the single-response operation order and rounding.
                for (channel, input) in [first, second].into_iter().enumerate() {
                    for i in 0..LINEAR_FFT {
                        self.scratch[i] = input[i] * response[i];
                    }
                    self.fft.inverse(&mut self.scratch);
                    Self::emit(
                        self.pending,
                        &self.scratch,
                        &mut self.overlap,
                        output.as_deref_mut(),
                        frames,
                        2 * band + channel,
                        |x| x.re,
                    );
                }
            }
        }
    }

    fn emit(
        skip: usize,
        convolution: &[Complex],
        overlap: &mut [f64],
        output: Option<&mut [f64]>,
        frames: usize,
        lane: usize,
        component: impl Fn(Complex) -> f64,
    ) {
        let tail = &mut overlap[lane * (LINEAR_TAPS - 1)..][..LINEAR_TAPS - 1];
        if let Some(out) = output {
            let output = &mut out[lane * LINEAR_MAX_BLOCK..][..frames - skip];
            for frame in skip..frames {
                output[frame - skip] = component(convolution[frame]) + tail[frame];
            }
        }
        for tap in 0..tail.len() {
            let previous = tail.get(frames + tap).copied().unwrap_or(0.0);
            tail[tap] = component(convolution[frames + tap]) + previous;
        }
    }

    pub(super) fn latency_samples(&self) -> u32 {
        LINEAR_DELAY as u32
    }

    pub(super) fn static_audition(&self) -> bool {
        let active = self.bands - 1;
        // Preset writes before the first frame select the initial response.
        // Running redesigns can use different masks and a different clock phase.
        !self.started
            || (!self.live_response
                && !self.fading
                && self.design.is_none()
                && self.freqs[..active] == self.target[..active])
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
    fn prepared_small_blocks_spread_work_and_never_publish_half_a_response() {
        let mut split = splitter(OLD);
        let mut out = vec![0.0; MAX_BANDS * 2 * LINEAR_MAX_BLOCK];
        let zero = [0.0; 64];
        let mut impulse = zero;
        impulse[5] = 0.7;
        let operations = oc_test_support::operations(|| {
            split.prepare();
            split.prepare();
            assert_eq!(split.designs, MAX_BANDS);
            for block in 0..64 {
                let frame = block * zero.len();
                if frame == CONTROL_FRAMES {
                    split.set_frequencies(NEW);
                }
                if frame == CONTROL_FRAMES + 128 {
                    split.set_frequencies(OLD);
                    // Re-preparing a host buffer cannot disturb a design or
                    // discard the overlap while the clock is running.
                    split.prepare();
                }
                let before = split.designs;
                split.split(&impulse, &zero, &mut out, zero.len());
                assert!(split.designs - before <= 1, "frame {frame}");
                let expected = if (2 * CONTROL_FRAMES..3 * CONTROL_FRAMES).contains(&frame) {
                    NEW
                } else {
                    OLD
                };
                assert_eq!(split.freqs, expected, "frame {frame}");
                for lane in out.chunks_exact(LINEAR_MAX_BLOCK).skip(1).step_by(2) {
                    assert!(lane[..zero.len()].iter().all(|&value| value.abs() < 1e-12));
                }
            }
            assert_eq!(split.designs, MAX_BANDS + 2 * (MAX_BANDS - 1));
        });
        assert_eq!(operations, 0);
    }

    #[test]
    fn reset_discards_partial_design_and_the_next_upper_split_reuses_lower_bands() {
        let mut split = splitter(OLD);
        let mut out = vec![0.0; MAX_BANDS * 2 * LINEAR_MAX_BLOCK];
        let zero = [0.0; CONTROL_FRAMES];
        split.split(&zero, &zero, &mut out, CONTROL_FRAMES);
        split.set_frequencies(NEW);
        split.split(&zero, &zero, &mut out, CONTROL_FRAMES / 2);
        assert!(split.design.is_some());
        split.reset_state();
        split.set_frequencies(OLD);
        split.split(&zero, &zero, &mut out, CONTROL_FRAMES);
        assert!(split.design.is_none());
        let before = split.designs;
        let upper = [OLD[0], OLD[1], NEW[2]];
        split.set_frequencies(upper);
        split.split(&zero, &zero, &mut out, CONTROL_FRAMES);
        split.split(&zero, &zero, &mut out, 1);
        assert_eq!(split.freqs, upper);
        assert_eq!(split.designs, before + 1);
        for (old, new) in split.previous.spectrum[..2 * LINEAR_FFT]
            .iter()
            .zip(&split.current.spectrum)
        {
            assert_eq!((old.re, old.im), (new.re, new.im));
        }
        split.reset_state();
        split.prepare();
        let mut cold = splitter(upper);
        cold.prepare();
        assert_eq!(split.current.head, cold.current.head);
        for (a, b) in split.current.spectrum.iter().zip(&cold.current.spectrum) {
            assert_eq!((a.re, a.im), (b.re, b.im));
        }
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
                if t < 1_760 {
                    left[i] = (t as f64 * 0.071).sin();
                    right[i] = (t as f64 * 1.653).cos();
                }
                let ramp = (t + 1)
                    .saturating_sub(2 * CONTROL_FRAMES)
                    .min(CONTROL_FRAMES) as f64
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
            // The initial snap and seven designs, independent of host size.
            let designs = MAX_BANDS + 7 * (MAX_BANDS - 1);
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
