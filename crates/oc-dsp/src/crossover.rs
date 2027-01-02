//! Mode-dependent multiband crossover.
//!
//! The split tree is progressive: split 1 separates band 1 from the rest, split
//! 2 separates band 2 from the rest, and so on. Every split carries a
//! complementary allpass for the bands below it, so the sum of the bands is a
//! cascade of allpasses and therefore flat in magnitude.
//!
//! Phase modes:
//! - `Minimum` uses the IIR splits directly; zero latency.
//! - `Dynamic` adds a program-dependent allpass blend to each compensation path.
//!   The blend falls to zero on stationary program, so the steady-state sum is
//!   the same as `Minimum`; on transients it bends the low-band group delay.
//! - `Linear` replaces the split with per-band linear-phase FIRs designed from
//!   the same magnitude shapes. The sum of the FIRs is an exact delta, so the
//!   band sum is flat, at the cost of group delay and pre-ringing.
//!
//! The IIR topology is our own: a Butterworth base chain squared (Linkwitz-Riley
//! alignment) for 12 dB/oct and steeper, and a single first-order section for
//! 6 dB/oct. The compensation allpass is the complementary sum of the same
//! sections, which reduces to a cascade of Butterworth-pole allpass sections.

mod linear;

use crate::audition::{RESIDUAL, settling_steps};
use linear::LinearSplitter;
use std::f64::consts::PI;

/// Largest number of bands a crossover can split into.
pub const MAX_BANDS: usize = 4;

/// Lowest crossover frequency the design accepts.
pub const MIN_FREQ_HZ: f64 = 20.0;
/// Splits are clamped below this fraction of the sample rate.
const MAX_FREQ_RATIO: f64 = 0.45;
/// Limit the number of filter designs while keeping control steps short.
const IIR_CONTROL_RATE: f64 = 6_000.0;
/// Smooth in log-frequency so a move spans comparable intervals at either end of the dial.
const IIR_RETUNE_SECONDS: f64 = 0.010;
/// Limit each retune on wide jumps, where a one-pole would start with its largest step.
const IIR_MAX_RETUNE_LOG_PER_SECOND: f64 = 72.0;
/// Finish the transition exactly once it is within about two hundredths of a cent.
const IIR_RETUNE_EPSILON: f64 = 0.00001;

/// Linear-mode FIR length (odd, centred at `LINEAR_DELAY`).
pub const LINEAR_TAPS: usize = 2049;
/// Latency of the linear-phase FIR in samples.
pub const LINEAR_DELAY: usize = (LINEAR_TAPS - 1) / 2;
/// FFT size the linear splitter uses.
pub const LINEAR_FFT: usize = 4096;
/// Largest block the linear splitter accepts without re-planning.
pub const LINEAR_MAX_BLOCK: usize = LINEAR_FFT - LINEAR_TAPS + 1;
/// A rack can supply one frame at a time. Emit the front of the same FIR
/// directly while accumulating enough input for an overlap-add update.
const DIRECT_FRAMES: usize = 256;

/// Program-dependent alignment constants for `Dynamic` mode.
const DYNAMIC_CORNER_HZ: f64 = 90.0;
const DYNAMIC_FAST_ATTACK_MS: f64 = 1.0;
const DYNAMIC_FAST_RELEASE_MS: f64 = 80.0;
const DYNAMIC_SLOW_ATTACK_MS: f64 = 80.0;
const DYNAMIC_SLOW_RELEASE_MS: f64 = 500.0;
/// Fast/slow energy ratio that maps to full alignment.
const DYNAMIC_SENSITIVITY_DB: f64 = 6.0;
/// Level changes below this fast/slow difference are left alone, so stationary
/// program never modulates the alignment phase.
const DYNAMIC_DEADBAND_DB: f64 = 1.5;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
/// How crossover bands are aligned in phase.
pub enum PhaseMode {
    Minimum,
    Dynamic,
    Linear,
}

impl PhaseMode {
    /// Every phase mode in selector order.
    pub const ALL: [Self; 3] = [Self::Minimum, Self::Dynamic, Self::Linear];

    /// Resolve the numeric selector stored in a patch.
    pub fn from_code(code: f64) -> Option<Self> {
        match code.round() as i32 {
            0 => Some(Self::Minimum),
            1 => Some(Self::Dynamic),
            2 => Some(Self::Linear),
            _ => None,
        }
    }

    /// The numeric selector stored in a patch.
    pub fn code(self) -> f64 {
        match self {
            Self::Minimum => 0.0,
            Self::Dynamic => 1.0,
            Self::Linear => 2.0,
        }
    }

    /// Whether this mode uses the linear-phase FIR path.
    pub fn is_linear(self) -> bool {
        self == Self::Linear
    }
}

/// Band split slope in dB per octave.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Slope {
    Oct6,
    Oct12,
    Oct24,
    Oct36,
    Oct48,
}

impl Slope {
    /// Every slope in selector order.
    pub const ALL: [Self; 5] = [
        Self::Oct6,
        Self::Oct12,
        Self::Oct24,
        Self::Oct36,
        Self::Oct48,
    ];

    /// Resolve the numeric selector stored in a patch.
    pub fn from_code(code: f64) -> Option<Self> {
        match code.round() as i32 {
            0 => Some(Self::Oct6),
            1 => Some(Self::Oct12),
            2 => Some(Self::Oct24),
            3 => Some(Self::Oct36),
            4 => Some(Self::Oct48),
            _ => None,
        }
    }

    /// The numeric selector stored in a patch.
    pub fn code(self) -> f64 {
        match self {
            Self::Oct6 => 0.0,
            Self::Oct12 => 1.0,
            Self::Oct24 => 2.0,
            Self::Oct36 => 3.0,
            Self::Oct48 => 4.0,
        }
    }

    /// Filter order in dB/oct divided by six.
    pub fn order(self) -> usize {
        match self {
            Self::Oct6 => 1,
            Self::Oct12 => 2,
            Self::Oct24 => 4,
            Self::Oct36 => 6,
            Self::Oct48 => 8,
        }
    }

    /// The slope as a signed dB-per-octave magnitude.
    pub fn db_per_octave(self) -> f64 {
        self.order() as f64 * 6.0
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Passband {
    Low,
    High,
    All,
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum SectionSpec {
    FirstOrder,
    Biquad { q: f64 },
}

/// One first- or second-order section, transposed direct form II.
#[derive(Debug, Clone, Copy, Default)]
struct Section {
    b0: f64,
    b1: f64,
    b2: f64,
    a1: f64,
    a2: f64,
    z1: [f64; 2],
    z2: [f64; 2],
}

impl Section {
    fn audition_history(&self) -> Option<u64> {
        if self.a2 == 0.0 {
            return settling_steps(self.a1.abs(), RESIDUAL);
        }
        // Roots of the denominator used by the prepared section. Conjugate
        // poles share one decay envelope and real poles can settle in series.
        let discriminant = self.a1 * self.a1 - 4.0 * self.a2;
        if discriminant < 0.0 {
            return settling_steps(self.a2.sqrt(), RESIDUAL);
        }
        let root = discriminant.sqrt();
        let first = settling_steps(((-self.a1 + root) * 0.5).abs(), RESIDUAL)?;
        let second = settling_steps(((-self.a1 - root) * 0.5).abs(), RESIDUAL)?;
        Some(first.saturating_add(second))
    }

    fn process(&mut self, channel: usize, input: f64) -> f64 {
        let output = self.b0 * input + self.z1[channel];
        self.z1[channel] = self.b1 * input - self.a1 * output + self.z2[channel];
        self.z2[channel] = self.b2 * input - self.a2 * output;
        output
    }

    fn reset(&mut self) {
        self.z1 = [0.0; 2];
        self.z2 = [0.0; 2];
    }

    fn design(&mut self, spec: SectionSpec, kind: Passband, k: f64) {
        match (spec, kind) {
            (SectionSpec::FirstOrder, Passband::All) => design_first_order_allpass(self, k),
            (SectionSpec::Biquad { q }, Passband::All) => design_biquad_allpass(self, k, q),
            (SectionSpec::FirstOrder, _) => design_first_order(self, k, kind),
            (SectionSpec::Biquad { q }, _) => design_biquad(self, k, q, kind),
        }
    }

    fn retune(&mut self, spec: SectionSpec, kind: Passband, previous_k: f64, next_k: f64) {
        self.design(spec, kind, next_k);
        match spec {
            SectionSpec::FirstOrder => {
                // The delay is proportional to the integrator state divided
                // by 1 + k. Keep the integrator state across cutoff changes.
                let scale = (1.0 + previous_k) / (1.0 + next_k);
                for z in &mut self.z1 {
                    *z *= scale;
                }
            }
            SectionSpec::Biquad { q } => {
                // In bilinear integrator coordinates the delay difference is
                // proportional to 1/D and the sum to k/D, where D = 1+k/Q+k².
                // The same scaling applies to low, high and allpass outputs.
                let norm = |k: f64| 1.0 + k / q + k * k;
                let difference_scale = norm(previous_k) / norm(next_k);
                let sum_scale = difference_scale * (next_k / previous_k);
                for channel in 0..2 {
                    let (z1, z2) = (self.z1[channel], self.z2[channel]);
                    let sum = sum_scale * (z1 + z2);
                    let difference = difference_scale * (z1 - z2);
                    self.z1[channel] = 0.5 * (sum + difference);
                    self.z2[channel] = 0.5 * (sum - difference);
                }
            }
        }
    }
}

const MAX_BASE_SECTIONS: usize = 2;
const MAX_SECTIONS: usize = MAX_BASE_SECTIONS * 2;

#[derive(Debug, Clone, Copy, Default)]
struct Chain {
    sections: [Section; MAX_SECTIONS],
    count: usize,
}

impl Chain {
    fn audition_history(&self) -> Option<u64> {
        self.sections[..self.count]
            .iter()
            .try_fold(0_u64, |history, section| {
                Some(history.saturating_add(section.audition_history()?))
            })
    }

    fn process(&mut self, channel: usize, input: f64) -> f64 {
        let mut value = input;
        for section in self.sections[..self.count].iter_mut() {
            value = section.process(channel, value);
        }
        value
    }

    fn design(&mut self, specs: &[SectionSpec], kind: Passband, copies: usize, k: f64) {
        *self = Self::default();
        self.count = specs.len() * copies;
        for (section, &spec) in self.sections[..self.count]
            .iter_mut()
            .zip(specs.iter().cycle())
        {
            section.design(spec, kind, k);
        }
    }

    fn retune(&mut self, specs: &[SectionSpec], kind: Passband, previous_k: f64, next_k: f64) {
        for (section, &spec) in self.sections[..self.count]
            .iter_mut()
            .zip(specs.iter().cycle())
        {
            section.retune(spec, kind, previous_k, next_k);
        }
    }
}

/// Butterworth pole sections for orders 1..=4.
///
/// The Q values are `1 / (2 cos θ)` over the Butterworth pole angles.
fn butterworth_specs(order: usize, out: &mut [SectionSpec; MAX_BASE_SECTIONS]) -> usize {
    if order % 2 == 1 {
        out[0] = SectionSpec::FirstOrder;
        let pairs = (order - 1) / 2;
        for index in 0..pairs {
            let k = (index + 1) as f64;
            let q = 1.0 / (2.0 * (k * PI / order as f64).cos());
            out[index + 1] = SectionSpec::Biquad { q };
        }
        1 + pairs
    } else {
        let pairs = order / 2;
        for (index, slot) in out[..pairs].iter_mut().enumerate() {
            let angle = (2 * index + 1) as f64 * PI / (2.0 * order as f64);
            let q = 1.0 / (2.0 * angle.cos());
            *slot = SectionSpec::Biquad { q };
        }
        pairs
    }
}

fn design_first_order(section: &mut Section, k: f64, kind: Passband) {
    let norm = 1.0 + k;
    match kind {
        Passband::Low => {
            section.b0 = k / norm;
            section.b1 = k / norm;
        }
        Passband::High => {
            section.b0 = 1.0 / norm;
            section.b1 = -1.0 / norm;
        }
        Passband::All => unreachable!(),
    }
    section.b2 = 0.0;
    section.a1 = (k - 1.0) / norm;
    section.a2 = 0.0;
}

fn design_biquad(section: &mut Section, k: f64, q: f64, kind: Passband) {
    let norm = 1.0 + k / q + k * k;
    let (b0, b1, b2) = match kind {
        Passband::Low => (k * k / norm, 2.0 * k * k / norm, k * k / norm),
        Passband::High => (1.0 / norm, -2.0 / norm, 1.0 / norm),
        Passband::All => unreachable!(),
    };
    section.b0 = b0;
    section.b1 = b1;
    section.b2 = b2;
    section.a1 = 2.0 * (k * k - 1.0) / norm;
    section.a2 = (1.0 - k / q + k * k) / norm;
}

fn design_first_order_allpass(section: &mut Section, k: f64) {
    let a1 = (k - 1.0) / (k + 1.0);
    section.b0 = a1;
    section.b1 = 1.0;
    section.b2 = 0.0;
    section.a1 = a1;
    section.a2 = 0.0;
}

fn design_biquad_allpass(section: &mut Section, k: f64, q: f64) {
    let a = 1.0 / q;
    let norm = 1.0 + a * k + k * k;
    let a1 = 2.0 * (k * k - 1.0) / norm;
    let a2 = (1.0 - a * k + k * k) / norm;
    section.b0 = a2;
    section.b1 = a1;
    section.b2 = 1.0;
    section.a1 = a1;
    section.a2 = a2;
}

#[derive(Debug, Clone, Copy)]
struct Split {
    low: Chain,
    high: Chain,
    specs: [SectionSpec; MAX_BASE_SECTIONS],
    count: usize,
    copies: usize,
    high_sign: f64,
    k: f64,
}

impl Split {
    fn new(freq: f64, slope: Slope, sr: f64) -> Self {
        let order = slope.order();
        let base = (order / 2).max(1);
        let mut specs = [SectionSpec::FirstOrder; MAX_BASE_SECTIONS];
        let count = butterworth_specs(base, &mut specs);
        let mut split = Self {
            low: Chain::default(),
            high: Chain::default(),
            specs,
            count,
            copies: if order == 1 { 1 } else { 2 },
            high_sign: if order > 1 && base % 2 == 1 {
                -1.0
            } else {
                1.0
            },
            k: 0.0,
        };
        split.snap_frequency(freq, sr, &mut []);
        split
    }

    fn design_compensation(&self, allpass: &mut [Chain]) {
        if self.copies > 1 {
            for chain in allpass {
                chain.design(&self.specs[..self.count], Passband::All, 1, self.k);
            }
        }
    }

    fn snap_frequency(&mut self, freq: f64, sr: f64, allpass: &mut [Chain]) {
        self.k = (PI * freq / sr).tan();
        let specs = &self.specs[..self.count];
        self.low.design(specs, Passband::Low, self.copies, self.k);
        self.high.design(specs, Passband::High, self.copies, self.k);
        self.design_compensation(allpass);
    }

    fn retune(&mut self, freq: f64, sr: f64, allpass: &mut [Chain]) {
        let next_k = (PI * freq / sr).tan();
        if next_k == self.k {
            return;
        }
        let specs = &self.specs[..self.count];
        self.low.retune(specs, Passband::Low, self.k, next_k);
        self.high.retune(specs, Passband::High, self.k, next_k);
        for chain in allpass {
            chain.retune(specs, Passband::All, self.k, next_k);
        }
        self.k = next_k;
    }

    fn process(&mut self, left: f64, right: f64) -> ([f64; 2], [f64; 2]) {
        let low = [self.low.process(0, left), self.low.process(1, right)];
        let high = [
            self.high_sign * self.high.process(0, left),
            self.high_sign * self.high.process(1, right),
        ];
        (low, high)
    }
}

/// Corner-frequency-modulated first-order allpass for `Dynamic` phase alignment.
///
/// Modulating the allpass coefficient directly keeps `|H(e^{jw})| == 1` across
/// every frequency and every control value in `0..=1`, avoiding the cancellation
/// notch produced by linearly blending dry and phase-inverted wet paths.
#[derive(Debug, Clone, Copy, Default)]
struct DynamicStage {
    section: Section,
    a_idle: f64,
    a_active: f64,
    k_idle: f64,
    k: f64,
}

impl DynamicStage {
    fn configure(&mut self, sr: f64) {
        self.section = Section::default();
        // Exact dyadic near-Nyquist idle pole (`k = 255` -> `a = 254/256`) keeps
        // phase rotation negligible on stationary program without per-sample
        // transcendentals and preserves an invertible bilinear integrator state.
        self.k_idle = 255.0;
        self.a_idle = (self.k_idle - 1.0) / (self.k_idle + 1.0);
        let active_freq = DYNAMIC_CORNER_HZ.min(sr * MAX_FREQ_RATIO);
        let k_active = (PI * active_freq / sr).tan().min(self.k_idle);
        self.a_active = (k_active - 1.0) / (k_active + 1.0);
        self.k = self.k_idle;
        design_first_order_allpass(&mut self.section, self.k);
    }

    fn set_control(&mut self, control: f64) {
        let next_k = if control <= 0.0 {
            self.k_idle
        } else {
            let t = control.clamp(0.0, 1.0);
            let a = self.a_idle + t * (self.a_active - self.a_idle);
            (1.0 + a) / (1.0 - a)
        };
        if (next_k - self.k).abs() > 1e-12 {
            self.section
                .retune(SectionSpec::FirstOrder, Passband::All, self.k, next_k);
            self.k = next_k;
        }
    }

    fn process(&mut self, channel: usize, input: f64) -> f64 {
        self.section.process(channel, input)
    }

    fn reset(&mut self) {
        self.k = self.k_idle;
        design_first_order_allpass(&mut self.section, self.k);
        self.section.reset();
    }
}

/// Fast/slow peak tracker that returns a 0..1 transient control.
#[derive(Debug, Clone, Copy, Default)]
struct TransientControl {
    fast: f64,
    slow: f64,
    fast_attack: f64,
    fast_release: f64,
    slow_attack: f64,
    slow_release: f64,
}

impl TransientControl {
    fn configure(&mut self, sr: f64) {
        self.fast_attack = time_coefficient(DYNAMIC_FAST_ATTACK_MS, sr);
        self.fast_release = time_coefficient(DYNAMIC_FAST_RELEASE_MS, sr);
        self.slow_attack = time_coefficient(DYNAMIC_SLOW_ATTACK_MS, sr);
        self.slow_release = time_coefficient(DYNAMIC_SLOW_RELEASE_MS, sr);
        self.reset();
    }

    fn process(&mut self, left: f64, right: f64) -> f64 {
        // Mean-square energy: a steady periodic signal settles both stages to
        // the same value, so only level changes produce a control signal.
        let level = 0.5 * (left * left + right * right);
        self.fast = follow(self.fast, level, self.fast_attack, self.fast_release);
        self.slow = follow(self.slow, level, self.slow_attack, self.slow_release);
        if self.slow <= 1e-15 {
            return 0.0;
        }
        let difference_db = 10.0 * (self.fast / self.slow).log10();
        ((difference_db - DYNAMIC_DEADBAND_DB) / DYNAMIC_SENSITIVITY_DB).clamp(0.0, 1.0)
    }

    fn reset(&mut self) {
        self.fast = 0.0;
        self.slow = 0.0;
    }
}

fn follow(value: f64, target: f64, attack: f64, release: f64) -> f64 {
    let coefficient = if target > value { attack } else { release };
    coefficient * value + (1.0 - coefficient) * target
}

fn time_coefficient(ms: f64, sr: f64) -> f64 {
    (-1.0 / (ms.max(0.01) * 0.001 * sr)).exp()
}

/// A two-to-four band splitter with minimum, dynamic or linear phase alignment.
pub struct MultibandCrossover {
    sample_rate: f64,
    bands: usize,
    freqs: [f64; MAX_BANDS - 1],
    slope: Slope,
    phase: PhaseMode,
    splits: [Split; MAX_BANDS - 1],
    allpass: [[Chain; MAX_BANDS]; MAX_BANDS - 1],
    dynamic_stages: [[DynamicStage; MAX_BANDS]; MAX_BANDS - 1],
    transient: TransientControl,
    iir_motion: IirFrequencyMotion,
    linear: Option<Box<LinearSplitter>>,
    mix_position: Option<u32>,
    mix_transition_frames: u32,
    last_active_mix: f64,
}

struct IirFrequencyMotion {
    started: bool,
    retuned: bool,
    pending: bool,
    remaining: usize,
    control_frames: usize,
    weight: f64,
    max_step: f64,
    log_freqs: [f64; MAX_BANDS - 1],
}

impl IirFrequencyMotion {
    fn new(sr: f64, freqs: [f64; MAX_BANDS - 1]) -> Self {
        let control_frames = (sr / IIR_CONTROL_RATE).round().clamp(1.0, 64.0) as usize;
        Self {
            started: false,
            retuned: false,
            pending: false,
            remaining: 0,
            control_frames,
            weight: -(-(control_frames as f64) / (sr * IIR_RETUNE_SECONDS)).exp_m1(),
            max_step: control_frames as f64 * IIR_MAX_RETUNE_LOG_PER_SECOND / sr,
            log_freqs: freqs.map(f64::ln),
        }
    }

    fn snap(
        &mut self,
        splits: &mut [Split],
        allpass: &mut [[Chain; MAX_BANDS]; MAX_BANDS - 1],
        freqs: [f64; MAX_BANDS - 1],
        sr: f64,
    ) {
        self.pending = false;
        self.remaining = 0;
        self.log_freqs = freqs.map(f64::ln);
        for (index, (split, freq)) in splits.iter_mut().zip(freqs).enumerate() {
            split.snap_frequency(freq, sr, &mut allpass[index][..index]);
        }
    }

    fn advance(
        &mut self,
        splits: &mut [Split],
        allpass: &mut [[Chain; MAX_BANDS]; MAX_BANDS - 1],
        freqs: [f64; MAX_BANDS - 1],
        sr: f64,
    ) {
        if !self.started {
            self.started = true;
            if self.pending {
                self.snap(splits, allpass, freqs, sr);
            }
        }
        if self.remaining == 0 && self.pending {
            self.pending = false;
            for (index, ((split, current), target)) in splits
                .iter_mut()
                .zip(&mut self.log_freqs)
                .zip(freqs)
                .enumerate()
            {
                let target_log = target.ln();
                let difference = target_log - *current;
                if difference == 0.0 {
                    continue;
                }
                let next_freq = if difference.abs() <= IIR_RETUNE_EPSILON {
                    *current = target_log;
                    target
                } else {
                    *current += (difference * self.weight).clamp(-self.max_step, self.max_step);
                    if *current == target_log {
                        target
                    } else {
                        self.pending = true;
                        current.exp()
                    }
                };
                split.retune(next_freq, sr, &mut allpass[index][..index]);
                self.remaining = self.control_frames;
            }
        }
        if self.remaining > 0 {
            self.remaining -= 1;
        }
    }
}

impl MultibandCrossover {
    /// A two-band 1 kHz 24 dB/oct minimum-phase splitter.
    pub fn new(sample_rate: u32) -> Self {
        let sample_rate = sample_rate.max(1);
        let sr = f64::from(sample_rate);
        let initial_freq = 1_000.0_f64.min(sr * MAX_FREQ_RATIO);
        let freqs = [initial_freq; MAX_BANDS - 1];
        let mut crossover = Self {
            sample_rate: sr,
            bands: 2,
            freqs,
            slope: Slope::Oct24,
            phase: PhaseMode::Minimum,
            splits: [Split::new(initial_freq, Slope::Oct24, sr); MAX_BANDS - 1],
            allpass: [[Chain::default(); MAX_BANDS]; MAX_BANDS - 1],
            dynamic_stages: [[DynamicStage::default(); MAX_BANDS]; MAX_BANDS - 1],
            transient: TransientControl::default(),
            iir_motion: IirFrequencyMotion::new(sr, freqs),
            linear: None,
            mix_position: None,
            mix_transition_frames: (sr * 0.003).round().max(1.0) as u32,
            last_active_mix: 0.0,
        };
        crossover.transient.configure(sr);
        for row in &mut crossover.dynamic_stages {
            for stage in row {
                stage.configure(sr);
            }
        }
        crossover
    }

    /// Set band count, ascending crossover frequencies, slope and phase mode;
    /// values are clamped and sorted.
    pub fn configure(
        &mut self,
        bands: usize,
        freqs: [f64; MAX_BANDS - 1],
        slope: Slope,
        phase: PhaseMode,
    ) {
        self.bands = bands.clamp(2, MAX_BANDS);
        self.freqs = self.sorted_frequencies(freqs);
        self.slope = slope;
        self.phase = phase;

        self.allpass = [[Chain::default(); MAX_BANDS]; MAX_BANDS - 1];
        for (index, (split, freq)) in self.splits[..self.bands - 1]
            .iter_mut()
            .zip(self.freqs)
            .enumerate()
        {
            *split = Split::new(freq, slope, self.sample_rate);
            split.design_compensation(&mut self.allpass[index][..index]);
        }
        self.iir_motion = IirFrequencyMotion::new(self.sample_rate, self.freqs);
        for row in &mut self.dynamic_stages {
            for stage in row {
                stage.reset();
            }
        }
        self.mix_position = None;
        self.transient.reset();
        if phase.is_linear() {
            let sr = self.sample_rate.round().max(1.0) as u32;
            self.linear
                .get_or_insert_with(|| Box::new(LinearSplitter::new(sr)))
                .configure(self.bands, self.freqs, self.slope);
        } else if let Some(linear) = &mut self.linear {
            linear.reset_state();
        }
    }

    /// Update the IIR crossover sample rate in place without heap allocations.
    pub fn set_sample_rate_rt(&mut self, sample_rate: u32) {
        let sr = f64::from(sample_rate.max(1));
        if (self.sample_rate - sr).abs() < 0.5 {
            return;
        }
        self.sample_rate = sr;
        self.mix_transition_frames = (sr * 0.003).round().max(1.0) as u32;
        self.freqs = self.sorted_frequencies(self.freqs);
        self.allpass = [[Chain::default(); MAX_BANDS]; MAX_BANDS - 1];
        for (index, (split, freq)) in self.splits[..self.bands - 1]
            .iter_mut()
            .zip(self.freqs)
            .enumerate()
        {
            *split = Split::new(freq, self.slope, sr);
            split.design_compensation(&mut self.allpass[index][..index]);
        }
        self.iir_motion = IirFrequencyMotion::new(sr, self.freqs);
        self.transient.configure(sr);
        self.transient.reset();
        for row in &mut self.dynamic_stages {
            for stage in row {
                stage.configure(sr);
                stage.reset();
            }
        }
        if let Some(linear) = &mut self.linear {
            linear.set_sample_rate_rt(sr, self.freqs);
        }
        self.mix_position = None;
    }

    /// Set frequency targets for the existing topology and preserve its render history.
    pub fn set_frequencies(&mut self, freqs: [f64; MAX_BANDS - 1]) {
        let sorted = self.sorted_frequencies(freqs);
        let active = self.bands - 1;
        let changed = self.freqs[..active] != sorted[..active];
        self.freqs = sorted;
        if changed {
            if self.phase.is_linear() {
                if let Some(linear) = &mut self.linear {
                    linear.set_frequencies(sorted);
                }
            } else {
                self.iir_motion.retuned |= self.iir_motion.started;
                self.iir_motion.pending = true;
            }
        }
    }

    fn sorted_frequencies(&self, mut freqs: [f64; MAX_BANDS - 1]) -> [f64; MAX_BANDS - 1] {
        let upper = self.sample_rate * MAX_FREQ_RATIO;
        let lower = MIN_FREQ_HZ.min(upper);
        for (freq, previous) in freqs.iter_mut().zip(self.freqs) {
            let value = if freq.is_nan() { previous } else { *freq };
            *freq = value.clamp(lower, upper);
        }
        freqs[..self.bands - 1].sort_unstable_by(f64::total_cmp);
        freqs
    }

    /// Process one stereo frame with the IIR split (Minimum or Dynamic).
    pub fn process_frame(&mut self, left: f64, right: f64) -> [[f64; 2]; MAX_BANDS] {
        let mut bands = [[0.0; 2]; MAX_BANDS];
        let mut lows = [[0.0; 2]; MAX_BANDS - 1];
        let mut stage = [left, right];
        let split_count = self.bands - 1;
        self.iir_motion.advance(
            &mut self.splits[..split_count],
            &mut self.allpass,
            self.freqs,
            self.sample_rate,
        );
        for (split, low_slot) in self.splits[..split_count].iter_mut().zip(lows.iter_mut()) {
            let (low, high) = split.process(stage[0], stage[1]);
            *low_slot = low;
            stage = high;
        }
        let control = if self.phase == PhaseMode::Dynamic {
            self.transient.process(left, right)
        } else {
            0.0
        };
        for band in 0..self.bands {
            let mut frame = if band < self.bands - 1 {
                lows[band]
            } else {
                stage
            };
            for split in (band + 1)..(self.bands - 1) {
                if self.allpass[split][band].count > 0 {
                    frame = [
                        self.allpass[split][band].process(0, frame[0]),
                        self.allpass[split][band].process(1, frame[1]),
                    ];
                }
                if self.phase == PhaseMode::Dynamic {
                    let stage = &mut self.dynamic_stages[split][band];
                    stage.set_control(control);
                    frame = [stage.process(0, frame[0]), stage.process(1, frame[1])];
                }
            }
            bands[band] = frame;
        }
        bands
    }

    /// At partial wet levels both paths must share the crossover phase.
    /// Raw bypass can be in opposite phase. Crossfade only on entering or
    /// leaving bypass, keeping the initial and settled endpoints exact.
    pub(crate) fn mix_bands(
        &mut self,
        raw: [f64; 2],
        neutral: [f64; 2],
        wet: [f64; 2],
        amount: f64,
    ) -> [f64; 2] {
        let length = self.mix_transition_frames;
        let position = self
            .mix_position
            .get_or_insert(if amount > 0.0 { length } else { 0 });
        if amount > 0.0 {
            self.last_active_mix = amount;
            *position = (*position + 1).min(length);
        } else {
            *position = position.saturating_sub(1);
            if *position == 0 {
                return raw;
            }
        }
        let active = if self.last_active_mix >= 1.0 {
            wet
        } else {
            std::array::from_fn(|i| neutral[i] + (wet[i] - neutral[i]) * self.last_active_mix)
        };
        if *position == length {
            return active;
        }
        let fraction = f64::from(*position) / f64::from(length);
        std::array::from_fn(|i| raw[i] + (active[i] - raw[i]) * fraction)
    }

    /// Prepare the initial response once the preset is complete.
    pub(crate) fn prepare_linear(&mut self) {
        if self.phase.is_linear() {
            let sr = self.sample_rate.round().max(1.0) as u32;
            self.linear
                .get_or_insert_with(|| Box::new(LinearSplitter::new(sr)))
                .prepare();
        }
    }

    /// Maximum input span sharing the current linear crossover targets.
    pub(crate) fn linear_frames_until_update(&self) -> usize {
        self.linear
            .as_deref()
            .map_or(linear::CONTROL_FRAMES, LinearSplitter::frames_until_update)
    }

    pub(crate) fn linear_parameter_clock(&self) -> (u32, u32) {
        (
            self.linear_frames_until_update() as u32,
            linear::CONTROL_FRAMES as u32,
        )
    }

    /// Split one block for `Linear` mode. `out` uses a
    /// `[band][channel][LINEAR_MAX_BLOCK]` layout.
    pub fn linear_split(&mut self, left: &[f64], right: &[f64], out: &mut [f64], frames: usize) {
        let sr = self.sample_rate.round().max(1.0) as u32;
        self.linear
            .get_or_insert_with(|| Box::new(LinearSplitter::new(sr)))
            .split(left, right, out, frames);
    }

    /// Reported latency in samples, zero unless the phase mode is linear.
    pub fn latency_samples(&self) -> u32 {
        if self.phase.is_linear() {
            self.linear
                .as_deref()
                .map_or(LINEAR_DELAY as u32, LinearSplitter::latency_samples)
        } else {
            0
        }
    }

    /// Per-band split history before its compensated output, excluding latency.
    pub(crate) fn audition_history(&self) -> Option<[u64; MAX_BANDS]> {
        if self.phase.is_linear() {
            // Every band has the full centred FIR support. The graph accounts
            // for the centre delay, leaving only the preceding half here.
            let history = (LINEAR_TAPS - 1).checked_sub(self.latency_samples() as usize)?;
            return self
                .linear
                .as_deref()
                .is_none_or(LinearSplitter::static_audition)
                .then_some([history as u64; MAX_BANDS]);
        }
        if self.iir_motion.retuned || (self.phase == PhaseMode::Dynamic && self.bands > 2) {
            return None;
        }
        let split_count = self.bands - 1;
        let mut history = [0; MAX_BANDS];
        let mut high_path = 0_u64;
        for (index, active) in self.splits[..split_count].iter().enumerate() {
            // Preset frequencies written before processing snap on the first
            // frame. The estimate uses that design without advancing its clock.
            let initial;
            let split = if self.iir_motion.pending {
                initial = Split::new(self.freqs[index], self.slope, self.sample_rate);
                &initial
            } else {
                active
            };
            history[index] = high_path.saturating_add(split.low.audition_history()?);
            high_path = high_path.saturating_add(split.high.audition_history()?);
            if index != 0 {
                let mut companion = Chain::default();
                split.design_compensation(std::slice::from_mut(&mut companion));
                let alignment = companion.audition_history()?;
                for earlier in &mut history[..index] {
                    *earlier = earlier.saturating_add(alignment);
                }
            }
        }
        history[split_count] = high_path;
        Some(history)
    }

    pub(crate) fn audition_mix_is_settled(&self, mix: f64) -> bool {
        self.phase.is_linear()
            || self.mix_position.is_none_or(|position| {
                position
                    == if mix > 0.0 {
                        self.mix_transition_frames
                    } else {
                        0
                    }
            })
    }

    /// Clear every split, all-pass stage and linear buffer.
    pub fn reset(&mut self) {
        self.iir_motion.started = false;
        self.iir_motion.retuned = false;
        self.iir_motion.snap(
            &mut self.splits[..self.bands - 1],
            &mut self.allpass,
            self.freqs,
            self.sample_rate,
        );
        for row in &mut self.dynamic_stages {
            for stage in row {
                stage.reset();
            }
        }
        self.mix_position = None;
        self.transient.reset();
        if let Some(linear) = &mut self.linear {
            linear.reset_state();
        }
    }

    /// Configured band count.
    pub fn bands(&self) -> usize {
        self.bands
    }

    /// Configured phase mode.
    pub fn phase(&self) -> PhaseMode {
        self.phase
    }

    /// Configured split slope.
    pub fn slope(&self) -> Slope {
        self.slope
    }

    /// Target crossover frequencies, with active splits in ascending order.
    pub fn freqs(&self) -> [f64; MAX_BANDS - 1] {
        self.freqs
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SR: u32 = 48_000;

    fn sine(freq: f64, amplitude: f64, frames: usize) -> Vec<f64> {
        (0..frames)
            .map(|frame| {
                (std::f64::consts::TAU * freq * frame as f64 / SR as f64).sin() * amplitude
            })
            .collect()
    }

    fn rms(samples: &[f64]) -> f64 {
        (samples.iter().map(|value| value * value).sum::<f64>() / samples.len() as f64).sqrt()
    }

    fn level_db(samples: &[f64], start: usize) -> f64 {
        20.0 * rms(&samples[start..]).log10()
    }

    fn configured(bands: usize, slope: Slope, phase: PhaseMode) -> MultibandCrossover {
        let mut crossover = MultibandCrossover::new(SR);
        crossover.configure(bands, [250.0, 1_000.0, 6_000.0], slope, phase);
        crossover
    }

    fn iir_band(
        crossover: &mut MultibandCrossover,
        freq: f64,
        amplitude: f64,
        frames: usize,
        band: usize,
    ) -> Vec<f64> {
        let input = sine(freq, amplitude, frames);
        input
            .iter()
            .map(|sample| {
                let split = crossover.process_frame(*sample, *sample);
                split[band][0]
            })
            .collect()
    }

    fn linear_band(
        crossover: &mut MultibandCrossover,
        freq: f64,
        amplitude: f64,
        frames: usize,
        band: usize,
    ) -> Vec<f64> {
        let input = sine(freq, amplitude, frames);
        let mut output = vec![0.0; frames];
        let mut buffer = vec![0.0; MAX_BANDS * 2 * LINEAR_MAX_BLOCK];
        let mut offset = 0;
        while offset < frames {
            let block = (frames - offset).min(LINEAR_MAX_BLOCK);
            crossover.linear_split(
                &input[offset..offset + block],
                &input[offset..offset + block],
                &mut buffer,
                block,
            );
            for frame in 0..block {
                output[offset + frame] = buffer[(band * 2) * LINEAR_MAX_BLOCK + frame];
            }
            offset += block;
        }
        output
    }

    fn band(
        crossover: &mut MultibandCrossover,
        freq: f64,
        amplitude: f64,
        frames: usize,
        band: usize,
    ) -> Vec<f64> {
        if crossover.phase().is_linear() {
            linear_band(crossover, freq, amplitude, frames, band)
        } else {
            iir_band(crossover, freq, amplitude, frames, band)
        }
    }

    fn sum_bands(
        crossover: &mut MultibandCrossover,
        freq: f64,
        amplitude: f64,
        frames: usize,
    ) -> Vec<f64> {
        let bands = crossover.bands();
        let mut output = vec![0.0; frames];
        for index in 0..bands {
            let band = band(crossover, freq, amplitude, frames, index);
            for (target, value) in output.iter_mut().zip(band) {
                *target += value;
            }
        }
        output
    }

    #[test]
    fn dfii_retune_preserves_the_equivalent_bilinear_integrator_state() {
        let states = |state: &mut [f64; 2], spec, kind, k, input| {
            let SectionSpec::Biquad { q } = spec else {
                let delta = k / (1.0 + k) * (input - state[0]);
                let low = state[0] + delta;
                state[0] = low + delta;
                return match kind {
                    Passband::Low => low,
                    Passband::High => input - low,
                    Passband::All => 2.0 * low - input,
                };
            };
            let damping = 1.0 / q;
            let band = (state[0] + k * (input - state[1])) / (1.0 + k * damping + k * k);
            let low = state[1] + k * band;
            state[0] = 2.0 * band - state[0];
            state[1] = 2.0 * low - state[1];
            match kind {
                Passband::Low => low,
                Passband::High => input - damping * band - low,
                Passband::All => input - 2.0 * damping * band,
            }
        };
        for spec in [
            SectionSpec::FirstOrder,
            SectionSpec::Biquad {
                q: 1.306_562_964_876_376_6,
            },
        ] {
            for kind in [Passband::Low, Passband::High, Passband::All] {
                let mut section = Section::default();
                let mut integrators = [[0.0; 2]; 2];
                let mut previous = 0.25;
                section.design(spec, kind, previous);
                for k in [0.25, 0.0013, 6.3, 0.35, 0.0013] {
                    section.retune(spec, kind, previous, k);
                    previous = k;
                    for frame in 0..64 {
                        let input = (frame as f64 * 0.8).sin() * 0.20;
                        for (channel, state) in integrators.iter_mut().enumerate() {
                            let value = if channel == 0 { input } else { 0.12 - input };
                            let expected = states(state, spec, kind, k, value);
                            let result = section.process(channel, value);
                            assert!(
                                (result - expected).abs() < 2e-10,
                                "{spec:?} {kind:?} at k={k}: {result} vs {expected}"
                            );
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn iir_new_cutoffs_take_effect_before_a_first_frame_and_after_reset() {
        for mode in [PhaseMode::Minimum, PhaseMode::Dynamic] {
            for slope in Slope::ALL {
                let target = [8_000.0, 40.0, 900.0];
                let sorted = [40.0, 900.0, 8_000.0];
                let mut edited = configured(4, slope, mode);
                let mut reference = configured(4, slope, mode);
                edited.set_frequencies(target);
                assert_eq!(edited.freqs(), sorted);
                reference.configure(4, sorted, slope, mode);
                for _ in 0..256 {
                    assert_eq!(
                        edited.process_frame(0.2, -0.1),
                        reference.process_frame(0.2, -0.1)
                    );
                }

                let next = [150.0, 2_400.0, 11_000.0];
                edited.set_frequencies(next);
                edited.process_frame(0.2, -0.1);
                assert!(edited.iir_motion.remaining > 0);
                edited.reset();
                assert_eq!(edited.freqs(), next);
                reference.configure(4, next, slope, mode);
                for _ in 0..256 {
                    assert_eq!(
                        edited.process_frame(0.05, 0.4),
                        reference.process_frame(0.05, 0.4)
                    );
                }
            }
        }
    }

    #[test]
    fn each_iir_split_moves_its_band_boundary_on_a_running_instrument() {
        for mode in [PhaseMode::Minimum, PhaseMode::Dynamic] {
            for (split, tone, corner) in [
                (0, 400.0, 600.0),
                (1, 1_600.0, 2_500.0),
                (2, 9_000.0, 14_000.0),
            ] {
                let mut crossover = configured(4, Slope::Oct24, mode);
                let input = sine(tone, 0.25, 52_000);
                let mut before = 0.0;
                let mut after = 0.0;
                for (position, &sample) in input.iter().enumerate() {
                    if position == 28_000 {
                        let mut target = crossover.freqs();
                        target[split] = corner;
                        let control = (crossover.transient.fast, crossover.transient.slow);
                        crossover.set_frequencies(target);
                        assert_eq!(
                            (crossover.transient.fast, crossover.transient.slow),
                            control
                        );
                    }
                    let sample = crossover.process_frame(sample, -sample)[split][0];
                    if (24_000..28_000).contains(&position) {
                        before += sample * sample;
                    }
                    if position >= 48_000 {
                        after += sample * sample;
                    }
                }
                assert!(
                    after > before * 9.0,
                    "{mode:?} split {split}: {before} to {after}"
                );
                assert!(!crossover.iir_motion.pending);
                assert_eq!(crossover.iir_motion.remaining, 0);
            }
        }
    }

    #[test]
    fn extreme_iir_sweeps_are_finite_allocation_free_and_independent_of_update_partition() {
        let input = sine(1_277.0, 0.27, 20_000);
        let control_values = [
            [20.0, 25.0, 32.0],
            [19_000.0, 7_000.0, 21_600.0],
            [30.0, 800.0, 4_000.0],
        ];
        for mode in [PhaseMode::Minimum, PhaseMode::Dynamic] {
            let mut first = configured(4, Slope::Oct48, mode);
            let mut second = configured(4, Slope::Oct48, mode);
            let mut peak = 0.0_f64;
            let operations = oc_test_support::operations(|| {
                for (frame, &sample) in input.iter().enumerate() {
                    let target = control_values[(frame / 23) % control_values.len()];
                    if frame.is_multiple_of(23) {
                        first.set_frequencies(target);
                    }
                    second.set_frequencies(target);
                    let expected = first.process_frame(sample, 0.08 - sample);
                    let actual = second.process_frame(sample, 0.08 - sample);
                    assert_eq!(actual, expected);
                    for value in actual.into_iter().flatten() {
                        assert!(value.is_finite(), "{mode:?} frame {frame}");
                        peak = peak.max(value.abs());
                    }
                }
            });
            assert_eq!(operations, 0);
            assert!(peak < 1.2, "{mode:?}: peak {peak} during sweep");
        }
    }

    #[test]
    fn minimum_and_dynamic_stay_finite_for_rates_below_the_normal_cutoff_floor() {
        for rate in [0, 1, 20, 40, 100] {
            let mut crossover = MultibandCrossover::new(rate);
            let max = f64::from(rate.max(1)) * MAX_FREQ_RATIO;
            crossover.configure(
                4,
                [f64::INFINITY, f64::NAN, -20.0],
                Slope::Oct48,
                PhaseMode::Dynamic,
            );
            crossover.set_frequencies([12_000.0, 9.0, 23.0]);
            assert!(
                crossover
                    .freqs()
                    .into_iter()
                    .all(|freq| (MIN_FREQ_HZ.min(max)..=max).contains(&freq))
            );
            for _ in 0..100 {
                assert!(
                    crossover
                        .process_frame(0.25, -0.75)
                        .into_iter()
                        .flatten()
                        .all(f64::is_finite)
                );
            }
        }
    }

    #[test]
    fn crossover_sums_flat_for_every_slope_and_phase_mode() {
        let frequencies = [60.0, 250.0, 900.0, 2_500.0, 9_000.0, 16_000.0];
        let mut worst: f64 = 0.0;
        for phase in PhaseMode::ALL {
            for slope in Slope::ALL {
                let mut crossover = configured(3, slope, phase);
                for freq in frequencies {
                    let frames = if phase == PhaseMode::Dynamic {
                        72_000
                    } else {
                        48_000
                    };
                    let input = sine(freq, 0.2, frames);
                    let sum = sum_bands(&mut crossover, freq, 0.2, frames);
                    let latency = crossover.latency_samples() as usize;
                    let start = frames / 2;
                    let deviation = level_db(&sum, start + latency) - level_db(&input, start);
                    worst = worst.max(deviation.abs());
                    assert!(
                        deviation.abs() <= 0.05,
                        "{phase:?} {slope:?} at {freq} Hz summed to {deviation} dB"
                    );
                }
            }
        }
        println!("crossover flatness: worst deviation {worst:.5} dB");
    }

    #[test]
    fn slope_matches_the_nominal_value_for_12_24_and_48() {
        for phase in PhaseMode::ALL {
            for (slope, low, high) in [
                (Slope::Oct12, 1_000.0, 2_000.0),
                (Slope::Oct24, 2_000.0, 4_000.0),
                (Slope::Oct48, 1_500.0, 3_000.0),
            ] {
                let mut crossover = configured(2, slope, phase);
                let frames = if phase == PhaseMode::Dynamic {
                    72_000
                } else {
                    48_000
                };
                let low_db = level_db(&band(&mut crossover, low, 0.25, frames, 0), frames / 2);
                let high_db = level_db(&band(&mut crossover, high, 0.25, frames, 0), frames / 2);
                let measured = low_db - high_db;
                let nominal = slope.db_per_octave();
                println!(
                    "slope {phase:?} {:?}: {measured:.3} dB/oct (nominal {nominal})",
                    slope
                );
                assert!(
                    (measured - nominal).abs() <= 1.0,
                    "{phase:?} {slope:?} measured {measured} dB/oct, nominal {nominal}"
                );
            }
        }
    }

    #[test]
    fn linear_sum_is_the_delayed_input() {
        let mut crossover = configured(4, Slope::Oct48, PhaseMode::Linear);
        let frames = 24_000;
        let input = sine(700.0, 0.4, frames);
        let mut sum = vec![0.0; frames];
        let mut buffer = vec![0.0; MAX_BANDS * 2 * LINEAR_MAX_BLOCK];
        let mut offset = 0;
        while offset < frames {
            let block = (frames - offset).min(LINEAR_MAX_BLOCK);
            crossover.linear_split(
                &input[offset..offset + block],
                &input[offset..offset + block],
                &mut buffer,
                block,
            );
            for frame in 0..block {
                for band in 0..4 {
                    sum[offset + frame] += buffer[(band * 2) * LINEAR_MAX_BLOCK + frame];
                }
            }
            offset += block;
        }
        let latency = LINEAR_DELAY;
        for frame in latency..frames {
            let error = (sum[frame] - input[frame - latency]).abs();
            assert!(
                error < 1e-9,
                "reconstruction error {error} at frame {frame}"
            );
        }
    }

    #[test]
    fn latency_is_per_phase_mode() {
        for phase in PhaseMode::ALL {
            let crossover = configured(2, Slope::Oct24, phase);
            let expected = if phase == PhaseMode::Linear {
                LINEAR_DELAY as u32
            } else {
                0
            };
            assert_eq!(crossover.latency_samples(), expected);
        }
    }

    #[test]
    fn sample_clocked_linear_rack_matches_each_channel_and_band_of_a_full_block() {
        let mut split = configured(4, Slope::Oct36, PhaseMode::Linear);
        let left = sine(478.0, 0.35, LINEAR_MAX_BLOCK);
        let right = sine(3_675.0, 0.25, LINEAR_MAX_BLOCK);
        let mut expected = vec![0.0; MAX_BANDS * 2 * LINEAR_MAX_BLOCK];
        let mut chunk = expected.clone();
        split.linear_split(&left, &right, &mut expected, LINEAR_MAX_BLOCK);
        let visits = oc_test_support::operations(|| {
            for step in [1, 47, 65, 96, 127, 128, 191, 255] {
                split.reset();
                let mut pos = 0;
                while pos < LINEAR_MAX_BLOCK {
                    // Enter the normal block path with an incomplete group.
                    let size = if pos < 1_400 { step } else { 320 };
                    let frames = size.min(LINEAR_MAX_BLOCK - pos);
                    split.linear_split(&left[pos..], &right[pos..], &mut chunk, frames);
                    if pos < 1_400 {
                        assert_eq!(
                            split.linear.as_deref().expect("linear splitter").pending,
                            (pos + frames) % DIRECT_FRAMES
                        );
                    }
                    for lane in 0..MAX_BANDS * 2 {
                        let offset = lane * LINEAR_MAX_BLOCK;
                        for i in 0..frames {
                            let diff = chunk[offset + i] - expected[offset + pos + i];
                            assert!(diff.abs() < 1e-10, "lane {lane} frame {}: {diff}", pos + i);
                        }
                    }
                    pos += frames;
                }
            }
        });
        assert_eq!(visits, 0);
    }

    #[test]
    fn block_splitting_does_not_change_the_linear_result() {
        let input = sine(330.0, 0.3, 20_000);
        let mut single = configured(3, Slope::Oct24, PhaseMode::Linear);
        let mut one_shot = vec![0.0; input.len()];
        let mut buffer = vec![0.0; MAX_BANDS * 2 * LINEAR_MAX_BLOCK];
        let mut offset = 0;
        while offset < input.len() {
            let block = (input.len() - offset).min(LINEAR_MAX_BLOCK);
            single.linear_split(
                &input[offset..offset + block],
                &input[offset..offset + block],
                &mut buffer,
                block,
            );
            for frame in 0..block {
                for band in 0..3 {
                    one_shot[offset + frame] += buffer[(band * 2) * LINEAR_MAX_BLOCK + frame];
                }
            }
            offset += block;
        }

        let mut piecewise = configured(3, Slope::Oct24, PhaseMode::Linear);
        let mut pieces = vec![0.0; input.len()];
        let mut offset = 0;
        let sizes = [37usize, 500, 1_000, 1_024];
        let mut index = 0;
        while offset < input.len() {
            let block = sizes[index % sizes.len()];
            index += 1;
            let end = (offset + block).min(input.len());
            let count = end - offset;
            piecewise.linear_split(&input[offset..end], &input[offset..end], &mut buffer, count);
            for frame in 0..count {
                for band in 0..3 {
                    pieces[offset + frame] += buffer[(band * 2) * LINEAR_MAX_BLOCK + frame];
                }
            }
            offset = end;
        }
        for frame in 0..input.len() {
            assert!(
                (one_shot[frame] - pieces[frame]).abs() < 1e-9,
                "block-size dependence at frame {frame}"
            );
        }
    }

    #[test]
    fn linear_splitter_allocates_lazily_and_retunes_without_allocating_on_sample_rate_change() {
        let mut crossover = MultibandCrossover::new(48_000);
        assert!(
            crossover.linear.is_none(),
            "minimum-phase crossover must not allocate linear FIR state eagerly"
        );
        crossover.configure(
            2,
            [1_000.0; MAX_BANDS - 1],
            Slope::Oct24,
            PhaseMode::Minimum,
        );
        assert!(crossover.linear.is_none());

        crossover.configure(2, [1_000.0; MAX_BANDS - 1], Slope::Oct24, PhaseMode::Linear);
        assert!(crossover.linear.is_some());

        let mut buffer = vec![0.0; MAX_BANDS * 2 * LINEAR_MAX_BLOCK];
        let sr_high = 96_000_u32;
        let tone_hz = 1_500.0;
        let frames = 4_096;
        let input: Vec<f64> = (0..frames)
            .map(|i| (2.0 * PI * tone_hz * i as f64 / f64::from(sr_high)).sin())
            .collect();

        let allocs = oc_test_support::operations(|| {
            crossover.set_sample_rate_rt(sr_high);
            let mut offset = 0;
            while offset < frames {
                let block = (frames - offset).min(LINEAR_MAX_BLOCK);
                crossover.linear_split(
                    &input[offset..offset + block],
                    &input[offset..offset + block],
                    &mut buffer,
                    block,
                );
                offset += block;
            }
        });
        assert_eq!(allocs, 0, "linear rate update must stay allocation-free");

        // Compare against a freshly constructed 96 kHz linear splitter on the same 1.5 kHz tone:
        // band 1 (high band above 1 kHz) must carry the majority of energy, not be mistuned to 2 kHz.
        let mut fresh = MultibandCrossover::new(sr_high);
        fresh.configure(2, [1_000.0; MAX_BANDS - 1], Slope::Oct24, PhaseMode::Linear);
        let mut fresh_buf = vec![0.0; MAX_BANDS * 2 * LINEAR_MAX_BLOCK];
        let mut low_energy = 0.0;
        let mut high_energy = 0.0;
        let mut offset = 0;
        crossover.reset();
        while offset < frames {
            let block = (frames - offset).min(LINEAR_MAX_BLOCK);
            crossover.linear_split(
                &input[offset..offset + block],
                &input[offset..offset + block],
                &mut buffer,
                block,
            );
            fresh.linear_split(
                &input[offset..offset + block],
                &input[offset..offset + block],
                &mut fresh_buf,
                block,
            );
            for i in 0..block {
                let frame_idx = offset + i;
                if frame_idx >= LINEAR_DELAY + 512 {
                    let lo = buffer[i];
                    let hi = buffer[2 * LINEAR_MAX_BLOCK + i];
                    low_energy += lo * lo;
                    high_energy += hi * hi;
                    assert!(
                        (lo - fresh_buf[i]).abs() < 1e-9
                            && (hi - fresh_buf[2 * LINEAR_MAX_BLOCK + i]).abs() < 1e-9,
                        "retuned linear splitter diverged from fresh 96 kHz splitter at frame {frame_idx}"
                    );
                }
            }
            offset += block;
        }
        assert!(
            high_energy > low_energy * 4.0,
            "1.5 kHz tone above 1 kHz split at 96 kHz should dominate high band (high={high_energy}, low={low_energy})"
        );
    }

    #[test]
    fn dynamic_stage_stays_unity_magnitude_at_mid_transient_control() {
        let mut stage = DynamicStage::default();
        stage.configure(SR as f64);
        for control in [0.0, 0.25, 0.5, 0.75, 1.0] {
            for freq in [90.0, 250.0, 600.0, 1_000.0, 4_000.0, 12_000.0] {
                stage.reset();
                stage.set_control(control);
                let input = sine(freq, 0.25, 8_000);
                let output: Vec<f64> = input.iter().map(|&s| stage.process(0, s)).collect();
                let deviation = level_db(&output, 4_000) - level_db(&input, 4_000);
                assert!(
                    deviation.abs() < 0.05,
                    "DynamicStage at control={control}, freq={freq} Hz deviated by {deviation:.3} dB"
                );
            }
        }
    }
}
