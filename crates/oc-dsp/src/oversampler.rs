//! Shared sample-rate conversion for built-in effects.

pub(crate) mod fir;
pub(crate) mod polyphase;

/// Taps in the base-rate decimator.
const TAPS: usize = 65;
const PHASES: usize = 4;
/// Whole base-rate groups needed to hold the high-rate decimator window.
const SHAPED_GROUPS: usize = TAPS.div_ceil(PHASES);
/// Base-rate samples kept; the longest interpolation branch walks back this far.
const HISTORY: usize = 17;
/// Input taps of the longest polyphase branch.
const PHASE_TAPS: usize = TAPS.div_ceil(PHASES);
/// Taps every interpolation branch carries; only phase 0 carries `PHASE_TAPS`.
const SHARED_TAPS: usize = PHASE_TAPS - 1;
/// Partial sums per channel in the decimator dot product.
const DOWN_CHAINS: usize = 8;
pub const LATENCY: usize = 16; // two 32-high-rate-sample FIR group delays / 4
/// Oldest contributing input frame relative to the uncompensated wet output.
pub(crate) const MAX_INPUT_LAG: usize = (2 * (TAPS - 1)) / 4;
/// Post-latency FIR ringout in base-rate frames.
pub const TAIL_SAMPLES: usize = MAX_INPUT_LAG - LATENCY;

pub struct Oversampler4x {
    coefficients: [f64; TAPS],
    /// Tap-major upsample branches, with each phase's interpolation gain
    /// folded into its coefficient. Exact: the phase count is a power of two.
    up: [[f64; PHASES]; SHARED_TAPS],
    up_oldest: f64,
    /// History kept doubled as a mirror, so a tap walks back from the write head
    /// without a modulo and without a bounds check.
    input: [[f64; 2]; 2 * HISTORY],
    shaped: [[[f64; 2]; PHASES]; 2 * SHAPED_GROUPS],
    input_pos: usize,
    shaped_pos: usize,
}

impl Default for Oversampler4x {
    fn default() -> Self {
        Self::new()
    }
}

impl Oversampler4x {
    pub fn new() -> Self {
        // Nyquist-centered 4x interpolating FIR (fc = 0.125 = base Nyquist / 4)
        // with Kaiser beta = 6.5: stays flat across the audible band at 44.1/48 kHz
        // while retaining >70 dB image/alias rejection at 31+ kHz and preserving
        // the 16-sample shared latency contract.
        const CUTOFF: f64 = 0.125;
        const KAISER_BETA: f64 = 6.5;
        let center = (TAPS - 1) as f64 * 0.5;
        let mut coefficients = std::array::from_fn(|i| {
            let x = i as f64 - center;
            2.0 * CUTOFF
                * crate::kernel::sinc(2.0 * CUTOFF * x)
                * crate::kernel::kaiser(i, TAPS, KAISER_BETA)
        });
        let sum: f64 = coefficients.iter().sum();
        for value in &mut coefficients {
            *value /= sum;
        }
        let up = std::array::from_fn(|tap| {
            std::array::from_fn(|phase| coefficients[phase + PHASES * tap] * PHASES as f64)
        });
        Self {
            coefficients,
            up,
            up_oldest: coefficients[TAPS - 1] * PHASES as f64,
            input: [[0.0; 2]; 2 * HISTORY],
            shaped: [[[0.0; 2]; PHASES]; 2 * SHAPED_GROUPS],
            input_pos: 0,
            shaped_pos: 0,
        }
    }

    /// Push one base-rate frame and shape each of its four high-rate samples.
    /// Returns the base-rate wet frame, delayed by `LATENCY` base samples.
    pub fn process<F>(&mut self, frame: [f64; 2], shape: F) -> [f64; 2]
    where
        F: FnMut([f64; 2]) -> [f64; 2],
    {
        self.process_with::<DOWN_CHAINS, F>(frame, shape)
    }

    /// The four interpolation branches read the same input window, so one pass
    /// fills them all and their eight partial sums (two channels each)
    /// interleave. `CHAINS` sets how many partial sums the decimator keeps.
    fn process_with<const CHAINS: usize, F>(&mut self, frame: [f64; 2], mut shape: F) -> [f64; 2]
    where
        F: FnMut([f64; 2]) -> [f64; 2],
    {
        self.input[self.input_pos] = frame;
        self.input[self.input_pos + HISTORY] = frame;
        let window: &[[f64; 2]; HISTORY] = self.input[self.input_pos + 1..][..HISTORY]
            .try_into()
            .unwrap();
        let mut branches = interpolate(window[1..].try_into().unwrap(), &self.up);
        let [left, right] = window[0];
        branches[0][0] += self.up_oldest * left;
        branches[0][1] += self.up_oldest * right;

        // The mirrored window ends at phase zero. The three later phases of
        // this group fit beyond that endpoint without overwriting any tap.
        let shaped = branches.map(&mut shape);
        let head = self.shaped_pos + SHAPED_GROUPS;
        self.shaped[self.shaped_pos] = shaped;
        self.shaped[head] = shaped;
        let start = head * PHASES + 1 - TAPS;
        let window = &self.shaped.as_flattened()[start..][..TAPS];
        let wet = dot2::<CHAINS>(&self.coefficients, window);
        self.shaped_pos += 1;
        if self.shaped_pos == SHAPED_GROUPS {
            self.shaped_pos = 0;
        }
        self.input_pos += 1;
        if self.input_pos == HISTORY {
            self.input_pos = 0;
        }
        wet
    }

    /// Advance an all-zero block for a shaper that maps zero to positive zero.
    /// Returns false with both cursors intact while either FIR has history.
    pub fn advance_quiet(&mut self, frames: usize) -> bool {
        if self.input[..HISTORY]
            .iter()
            .chain(self.shaped[..SHAPED_GROUPS].as_flattened())
            .flatten()
            .any(|sample| sample.to_bits() != 0)
        {
            return false;
        }
        self.input_pos = (self.input_pos + frames % HISTORY) % HISTORY;
        self.shaped_pos = (self.shaped_pos + frames % SHAPED_GROUPS) % SHAPED_GROUPS;
        true
    }

    pub fn reset(&mut self) {
        self.input = [[0.0; 2]; 2 * HISTORY];
        self.shaped = [[[0.0; 2]; PHASES]; 2 * SHAPED_GROUPS];
        self.input_pos = 0;
        self.shaped_pos = 0;
    }
}

// Preserve each lane's tap order. Pairing the channels lets NEON keep both
// accumulators live without extracting individual products from tap vectors.
#[cfg(all(target_arch = "aarch64", target_feature = "neon"))]
#[inline]
fn interpolate(
    frames: &[[f64; 2]; SHARED_TAPS],
    coefficients: &[[f64; PHASES]; SHARED_TAPS],
) -> [[f64; 2]; PHASES] {
    use core::arch::aarch64::{vaddq_f64, vdupq_n_f64, vld1q_f64, vmulq_n_f64, vst1q_f64};

    // SAFETY: NEON is enabled for the target. Every load and store addresses
    // an entire stereo pair.
    unsafe {
        let mut sums = [vdupq_n_f64(0.0); PHASES];
        for (frame, coefficients) in frames.iter().rev().zip(coefficients) {
            let frame = vld1q_f64(frame.as_ptr());
            for (sum, &coefficient) in sums.iter_mut().zip(coefficients) {
                *sum = vaddq_f64(*sum, vmulq_n_f64(frame, coefficient));
            }
        }
        let mut branches = [[0.0; 2]; PHASES];
        for (branch, sum) in branches.iter_mut().zip(sums) {
            vst1q_f64(branch.as_mut_ptr(), sum);
        }
        branches
    }
}

#[cfg(not(all(target_arch = "aarch64", target_feature = "neon")))]
#[inline]
fn interpolate(
    frames: &[[f64; 2]; SHARED_TAPS],
    coefficients: &[[f64; PHASES]; SHARED_TAPS],
) -> [[f64; 2]; PHASES] {
    let mut sums = [[0.0; 2]; PHASES];
    for (&[left, right], coefficients) in frames.iter().rev().zip(coefficients) {
        for (sum, &coefficient) in sums.iter_mut().zip(coefficients) {
            sum[0] += coefficient * left;
            sum[1] += coefficient * right;
        }
    }
    sums
}

/// Two-channel FIR dot product over a mirrored window: tap `i` reads
/// `[start - i]`. `CHAINS` partial sums per channel break the dependent add
/// chain; the reduction is a balanced tree, so `CHAINS` is a power of two.
#[inline(always)]
fn dot2<const CHAINS: usize>(coefficients: &[f64], window: &[[f64; 2]]) -> [f64; 2] {
    debug_assert!(CHAINS.is_power_of_two());
    let taps = coefficients.len();
    let start = taps - 1;
    let mut sums = [[0.0; 2]; CHAINS];
    let mut tap = 0;
    while tap + CHAINS <= taps {
        for (chain, sum) in sums.iter_mut().enumerate() {
            let coefficient = coefficients[tap + chain];
            let index = start - tap - chain;
            sum[0] += coefficient * window[index][0];
            sum[1] += coefficient * window[index][1];
        }
        tap += CHAINS;
    }
    while tap < taps {
        sums[0][0] += coefficients[tap] * window[start - tap][0];
        sums[0][1] += coefficients[tap] * window[start - tap][1];
        tap += 1;
    }
    let mut width = CHAINS;
    while width > 1 {
        let half = width / 2;
        for chain in 0..half {
            sums[chain][0] += sums[chain + half][0];
            sums[chain][1] += sums[chain + half][1];
        }
        width = half;
    }
    sums[0]
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The pre-mirror form, kept as the reference the rings have to reproduce.
    struct ModuloForm {
        coefficients: [f64; TAPS],
        input: [[f64; HISTORY]; 2],
        shaped: [[f64; TAPS]; 2],
        input_pos: usize,
        shaped_pos: usize,
    }

    impl ModuloForm {
        fn new(coefficients: [f64; TAPS]) -> Self {
            Self {
                coefficients,
                input: [[0.0; HISTORY]; 2],
                shaped: [[0.0; TAPS]; 2],
                input_pos: 0,
                shaped_pos: 0,
            }
        }

        fn process<const CHAINS: usize, F>(&mut self, frame: [f64; 2], mut shape: F) -> [f64; 2]
        where
            F: FnMut([f64; 2]) -> [f64; 2],
        {
            for (channel, &value) in frame.iter().enumerate() {
                self.input[channel][self.input_pos] = value;
            }
            let mut wet = [0.0; 2];
            for phase in 0..4 {
                let mut up = [0.0; 2];
                for (channel, up_channel) in up.iter_mut().enumerate() {
                    for tap in (phase..TAPS).step_by(4) {
                        let index = (self.input_pos + HISTORY - tap / 4) % HISTORY;
                        *up_channel += self.coefficients[tap] * self.input[channel][index] * 4.0;
                    }
                }
                let shaped = shape(up);
                for (channel, &value) in shaped.iter().enumerate() {
                    self.shaped[channel][self.shaped_pos] = value;
                }
                if phase == 0 {
                    for (channel, wet_channel) in wet.iter_mut().enumerate() {
                        let mut sums = [0.0; CHAINS];
                        for tap in 0..TAPS {
                            sums[tap % CHAINS] += self.coefficients[tap]
                                * self.shaped[channel][(self.shaped_pos + TAPS - tap) % TAPS];
                        }
                        let mut width = CHAINS;
                        while width > 1 {
                            let half = width / 2;
                            for chain in 0..half {
                                sums[chain] += sums[chain + half];
                            }
                            width = half;
                        }
                        *wet_channel = sums[0];
                    }
                }
                self.shaped_pos = (self.shaped_pos + 1) % TAPS;
            }
            self.input_pos = (self.input_pos + 1) % HISTORY;
            wet
        }
    }

    fn frame_for(index: usize) -> [f64; 2] {
        let left = ((index as f64) * 0.7311).sin() * 0.7;
        let right = ((index as f64) * 0.4127 + 1.3).cos() * 0.5;
        [left, right]
    }

    fn shape(frame: [f64; 2]) -> [f64; 2] {
        // A memoryless nonlinearity of the kind the colour devices use, so an
        // index error anywhere in the history cannot cancel out.
        [
            (frame[0] * 1.7).tanh() + 0.05 * frame[0] * frame[1],
            (frame[1] * 2.3).tanh() - 0.02 * frame[0],
        ]
    }

    #[test]
    fn interpolation_preserves_scalar_sums_for_asymmetric_stereo() {
        let oversampler = Oversampler4x::new();
        let samples = [
            -0.0,
            f64::from_bits(1),
            f64::from(f32::MAX),
            -0.75,
            0.3125,
            -f64::from(f32::MAX),
        ];
        for offset in 0..samples.len() {
            let frames = std::array::from_fn(|tap| {
                [
                    samples[(offset + tap) % samples.len()],
                    samples[(offset + tap * 3 + 1) % samples.len()],
                ]
            });
            let expected: [[f64; 2]; PHASES] = std::array::from_fn(|phase| {
                std::array::from_fn(|channel| {
                    frames
                        .iter()
                        .rev()
                        .zip(&oversampler.up)
                        .fold(0.0, |sum, (frame, coeff)| {
                            sum + coeff[phase] * frame[channel]
                        })
                })
            });
            let actual = interpolate(&frames, &oversampler.up);
            assert_eq!(
                actual.map(|frame| frame.map(f64::to_bits)),
                expected.map(|frame| frame.map(f64::to_bits))
            );
        }
    }

    #[test]
    fn mirrored_rings_render_the_modulo_form_bit_for_bit() {
        // Compare the production reduction, including the last tap in chain
        // zero, with the same sums read from a per-phase modulo ring.
        let mut actual = Oversampler4x::new();
        let mut reference = ModuloForm::new(actual.coefficients);
        for index in 0..4096 {
            let frame = frame_for(index);
            let expected = reference.process::<DOWN_CHAINS, _>(frame, shape);
            let rendered = actual.process(frame, shape);
            assert_eq!(
                expected.map(f64::to_bits),
                rendered.map(f64::to_bits),
                "frame {index} differs"
            );
            assert_eq!(reference.input_pos, actual.input_pos);
        }
    }

    #[test]
    fn group_ring_advance_and_reset_match_processing_silence() {
        let mut fast = Oversampler4x::new();
        let mut reference = Oversampler4x::new();
        let mut fresh = Oversampler4x::new();
        assert_eq!(
            oc_test_support::operations(|| {
                for index in 0..41 {
                    let frame = frame_for(index);
                    assert_eq!(fast.process(frame, shape), reference.process(frame, shape));
                }
                assert!(!fast.advance_quiet(75));
                for _ in 0..(MAX_INPUT_LAG + 2) {
                    assert_eq!(
                        fast.process([0.0; 2], shape),
                        reference.process([0.0; 2], shape)
                    );
                }
                assert!(fast.advance_quiet(75));
                for _ in 0..75 {
                    reference.process([0.0; 2], shape);
                }
                for index in 0..41 {
                    let frame = frame_for(index);
                    assert_eq!(fast.process(frame, shape), reference.process(frame, shape));
                }
                fast.reset();
                for index in 0..41 {
                    let frame = frame_for(index);
                    assert_eq!(fast.process(frame, shape), fresh.process(frame, shape));
                }
            }),
            0
        );
    }

    #[test]
    fn split_decimator_moves_no_output_sample() {
        // The production split re-associates the 65-tap sum. Its error is far
        // below one 16-bit step, so every sample must quantise to the same word.
        let mut split = Oversampler4x::new();
        let mut sequential = Oversampler4x::new();
        let mut worst: f64 = 0.0;
        for index in 0..8192 {
            let frame = frame_for(index);
            let a = split.process(frame, shape);
            let b = sequential.process_with::<1, _>(frame, shape);
            for channel in 0..2 {
                worst = worst.max((a[channel] - b[channel]).abs());
                let wa = (a[channel] * 32768.0).round().clamp(-32768.0, 32767.0) as i16;
                let wb = (b[channel] * 32768.0).round().clamp(-32768.0, 32767.0) as i16;
                assert_eq!(
                    wa, wb,
                    "16-bit word differs at frame {index} channel {channel}"
                );
            }
        }
        assert!(
            worst < 1e-14,
            "float drift {worst:e} is too large to be rounding"
        );
    }

    #[test]
    fn kaiser_kernel_keeps_audible_passband_flat_and_rejects_images() {
        let oversampler = Oversampler4x::new();
        let center = (TAPS - 1) as f64 * 0.5;
        let response_db = |hz: f64, sr: f64| {
            let f = hz / (4.0 * sr);
            let mag: f64 = oversampler
                .coefficients
                .iter()
                .enumerate()
                .map(|(i, &c)| c * (std::f64::consts::TAU * f * (i as f64 - center)).cos())
                .sum::<f64>()
                .abs();
            20.0 * mag.max(1e-15).log10()
        };
        // Round-trip (upsample + downsample) passband flatness.
        assert!(2.0 * response_db(18_000.0, 44_100.0) > -0.75);
        assert!(2.0 * response_db(20_000.0, 48_000.0) > -1.0);
        // Single-pass decimator stopband rejection against folded distortion harmonics.
        assert!(response_db(31_600.0, 48_000.0) < -65.0);
        assert!(response_db(33_000.0, 48_000.0) < -65.0);
    }

    #[test]
    fn tap_rings_are_the_modulo_indices() {
        for position in 0..HISTORY {
            let head = position + HISTORY;
            for phase in 0..4 {
                let taps = (TAPS - phase).div_ceil(4);
                for k in 0..taps {
                    let tap = phase + 4 * k;
                    // The mirrored read sits `HISTORY` later than the ring read
                    // and carries the same sample.
                    assert!(head - k < 2 * HISTORY);
                    assert_eq!(
                        (head - k) % HISTORY,
                        (position + HISTORY - tap / 4) % HISTORY
                    );
                }
            }
        }
    }

    /// Per-frame cost of the upsample/downsample pair, for the profiles that
    /// quote the oversampler's share of a synth or bus track. `KIND` picks the
    /// shape: 0 linear, 1 tanh, 2 the saturator's gain-tanh-normalise law.
    #[test]
    #[ignore = "performance probe; run with --ignored --nocapture"]
    fn oversampler_cost_probe() {
        const FRAMES: u64 = 1_000_000;
        const ROUNDS: usize = 5;
        for _ in 0..2 {
            probe::<1, 2>(FRAMES, ROUNDS);
            probe::<2, 2>(FRAMES, ROUNDS);
            probe::<4, 2>(FRAMES, ROUNDS);
            probe::<8, 2>(FRAMES, ROUNDS);
            probe::<DOWN_CHAINS, 0>(FRAMES, ROUNDS);
            probe::<DOWN_CHAINS, 1>(FRAMES, ROUNDS);
        }
    }

    fn probe<const CHAINS: usize, const KIND: u8>(frames: u64, rounds: usize) {
        let gain = 10.0_f64.powf(0.16 * 24.0 / 20.0);
        let norm = gain.tanh();
        let shape = |frame: [f64; 2]| match KIND {
            0 => frame,
            1 => [frame[0].tanh(), frame[1].tanh()],
            _ => [
                (gain * frame[0]).tanh() / norm,
                (gain * frame[1]).tanh() / norm,
            ],
        };
        let mut oversampler = Oversampler4x::new();
        let mut sink = 0.0;
        for index in 0..4096 {
            let value = ((index % 4800) as f64 / 4800.0).sin() * 0.6;
            sink += oversampler.process_with::<CHAINS, _>([value, -value], shape)[0];
        }
        let mut samples = Vec::with_capacity(rounds);
        for _ in 0..rounds {
            let start = std::time::Instant::now();
            for index in 0..frames {
                let value = ((index % 4800) as f64 / 4800.0).sin() * 0.6;
                sink += oversampler.process_with::<CHAINS, _>([value, -value], shape)[0];
            }
            samples.push(start.elapsed().as_secs_f64() * 1e9 / frames as f64);
        }
        samples.sort_by(|a, b| a.partial_cmp(b).unwrap());
        println!(
            "chains {CHAINS} {}: median {:.2} ns/frame  min {:.2}  max {:.2}  (sink {sink:e})",
            ["linear   ", "tanh     ", "saturator"][KIND as usize],
            samples[rounds / 2],
            samples[0],
            samples[rounds - 1]
        );
    }
}
