//! True-peak mastering limiter with polyphase oversampling and lookahead.
//!
//! Parameter ids (unit, range, default):
//! - `ceiling` (dBTP with `true_peak=1`, otherwise dBFS, -12..0, -0.3)
//! - `release` (ms, 5..500, 50)
//! - `release_mode` (0 = fast, 1 = auto, 2 = punch, 3 = sustain, 1)
//! - `lookahead` (ms, 0..20, 5)
//! - `true_peak` (0/1, 1)
//! - `oversampling` (0 = 4x, 1 = 8x, 2 = 16x, 0)
//! - `link` (percent, 0..100, 100)
//!
//! A static sample-peak limiter can use zero latency. True-peak mode reports
//! at least the delay required for the two interpolation windows.
//!
//! Detection uses a polyphase windowed-sinc interpolator (32 taps per phase,
//! Blackman-Harris window) over the same 32-frame support at every factor, so
//! the detector group delay stays ~16 frames; only the phase grid gets finer.
//! A second detector checks the gain-shaped signal before it reaches the
//! output. Both stages fit in the requested lookahead when it is long enough.
//! After graph preparation, processing allocates nothing and takes no locks.

use super::AudioEffect;
use super::audition::{RESIDUAL, settling_steps};
use super::monotonic_window::MonotonicMaxWindow;
use oc_audio::AuditionHistory;
use std::sync::OnceLock;

const MAX_LOOKAHEAD_MS: f64 = 20.0;
/// Default polyphase count for the true-peak detector.
pub const TRUE_PEAK_PHASES: usize = 4;
/// FIR taps per true-peak phase.
pub const TRUE_PEAK_TAPS: usize = 32;
/// Largest polyphase count the detector accepts.
pub const TRUE_PEAK_MAX_PHASES: usize = 16;
/// Selectable detector factors; index 0 is the original 4x path.
pub const OVERSAMPLING_FACTORS: [usize; 3] = [TRUE_PEAK_PHASES, 8, 16];
/// Headroom for the program detector's finite phase grid.
const TP_SAFETY: f64 = 0.995;
const OUTPUT_PEAK_TAPS: usize = TRUE_PEAK_TAPS * 2;
const OUTPUT_PEAK_PHASES: usize = 8;
/// The output guard must see every sample in an interpolation window before
/// any of them leave its delay. The main detector keeps its own FIR support.
const OUTPUT_PEAK_DELAY: usize = OUTPUT_PEAK_TAPS - 1;
const TRUE_PEAK_MIN_DELAY: usize = TRUE_PEAK_TAPS - 1 + OUTPUT_PEAK_DELAY;
/// Recheck peaks close to the ceiling at the finer phase grid and leave room
/// for the guard's own gain changes once it engages.
const OUTPUT_PEAK_TRIGGER: f64 = 0.997;
const OUTPUT_PEAK_SAFETY: f64 = 0.99;
const OUTPUT_PEAK_RELEASE_MS: f64 = 5.0;
/// Auto release reaches `AUTO_RELEASE_SCALE` times the knob at full depth.
const AUTO_RELEASE_SCALE: f64 = 3.0;
/// Punch release depends on the current gain reduction only.
const PUNCH_RELEASE_SCALE: f64 = 1.2;
/// Sustain release depends on the programme-duration memory only.
const SUSTAIN_RELEASE_SCALE: f64 = 5.0;
/// Gain reduction treated as full program depth for the auto release.
const AUTO_DEPTH_DB: f64 = 12.0;
/// Time constants for the auto release's sustained-limiting memory.
const AUTO_SUSTAIN_RISE_S: f64 = 2.0;
const AUTO_SUSTAIN_FALL_S: f64 = 3.0;
/// Decay of the peak program-depth memory that shapes the release tail.
const AUTO_MEMORY_FALL_S: f64 = 3.0;
/// 0.5 dB buckets from 0 to 24 dB.
const GR_HISTOGRAM_BUCKETS: usize = 49;

/// Windowed-sinc interpolation coefficients, shared with offline analysis.
pub fn true_peak_coefficients() -> Vec<f64> {
    true_peak_coefficients_for(TRUE_PEAK_PHASES)
}

/// Coefficients for `phases` interpolated points per input frame.
pub fn true_peak_coefficients_for(phases: usize) -> Vec<f64> {
    interpolation_coefficients(phases.clamp(1, TRUE_PEAK_MAX_PHASES), TRUE_PEAK_TAPS)
}

fn interpolation_coefficients(phases: usize, taps: usize) -> Vec<f64> {
    let length = phases * taps;
    let center = (length as f64 - 1.0) / 2.0;
    let mut coeffs = vec![0.0_f64; length];
    for (index, coefficient) in coeffs.iter_mut().enumerate() {
        let x = (index as f64 - center) / phases as f64;
        let sinc = if x.abs() < 1e-9 {
            1.0
        } else {
            let pix = std::f64::consts::PI * x;
            pix.sin() / pix
        };
        let phase = 2.0 * std::f64::consts::PI * index as f64 / (length - 1) as f64;
        let window = 0.42 - 0.5 * phase.cos() + 0.08 * (2.0 * phase).cos();
        *coefficient = sinc * window;
    }
    coeffs
}

// Interpolation depends on the phase count alone. Share each immutable
// kernel across detectors and sample rates, including offline analysis.
fn prepared_coefficients(phases: usize) -> &'static [f64] {
    static TABLES: [OnceLock<Vec<f64>>; TRUE_PEAK_MAX_PHASES] =
        [const { OnceLock::new() }; TRUE_PEAK_MAX_PHASES];
    let phases = phases.clamp(1, TRUE_PEAK_MAX_PHASES);
    TABLES[phases - 1].get_or_init(|| true_peak_coefficients_for(phases))
}

fn interpolated_peaks<const PHASES: usize>(
    history: &[[f64; 2]],
    table: &[[f64; PHASES]],
    peaks: &mut [f64; 2],
) {
    let mut left = [0.0_f64; PHASES];
    let mut right = [0.0_f64; PHASES];
    // Read each stereo tap once and keep the independent phase sums
    // adjacent for vectorization.
    for (frame, coefficients) in history.iter().rev().zip(table) {
        for phase in 0..PHASES {
            left[phase] += frame[0] * coefficients[phase];
            right[phase] += frame[1] * coefficients[phase];
        }
    }
    for phase in 0..PHASES {
        peaks[0] = peaks[0].max(left[phase].abs());
        peaks[1] = peaks[1].max(right[phase].abs());
    }
}

/// Polyphase true-peak detector over interleaved stereo frames.
pub struct TruePeakDetector {
    phases: usize,
    coeffs: &'static [f64],
    history: [[f64; 2]; 2 * TRUE_PEAK_TAPS],
    position: usize,
}

impl Default for TruePeakDetector {
    fn default() -> Self {
        Self::new()
    }
}

impl TruePeakDetector {
    /// A detector with the default phase count.
    pub fn new() -> Self {
        Self::with_phases(TRUE_PEAK_PHASES)
    }

    /// A detector with the phase count clamped to the supported range.
    pub fn with_phases(phases: usize) -> Self {
        Self::from_coefficients(prepared_coefficients(phases))
    }

    fn from_coefficients(coeffs: &'static [f64]) -> Self {
        Self {
            phases: coeffs.len() / TRUE_PEAK_TAPS,
            coeffs,
            history: [[0.0; 2]; 2 * TRUE_PEAK_TAPS],
            position: 0,
        }
    }

    /// Peak of each channel across every interpolated phase this frame.
    pub fn peak_stereo(&mut self, left: f32, right: f32) -> (f64, f64) {
        self.peak_stereo_f64(f64::from(left), f64::from(right))
    }

    /// Preserve the precision of decoded buffers as well as the render tap.
    pub fn peak_stereo_f64(&mut self, left: f64, right: f64) -> (f64, f64) {
        // Mirror the ring so every FIR walks one contiguous window, newest first.
        let frame = [left, right];
        self.history[self.position] = frame;
        self.history[self.position + TRUE_PEAK_TAPS] = frame;
        let history = &self.history[self.position + 1..][..TRUE_PEAK_TAPS];
        let mut peaks = [left.abs(), right.abs()];
        // The standard oversampling factors share the output guard's tap
        // traversal. Each phase still accumulates its taps in source order.
        match self.phases {
            4 => interpolated_peaks(history, self.coeffs.as_chunks::<4>().0, &mut peaks),
            8 => interpolated_peaks(history, self.coeffs.as_chunks::<8>().0, &mut peaks),
            16 => interpolated_peaks(history, self.coeffs.as_chunks::<16>().0, &mut peaks),
            _ => {
                for phase in 0..self.phases {
                    let (mut l, mut r) = (0.0, 0.0);
                    for (frame, coefficients) in history
                        .iter()
                        .rev()
                        .zip(self.coeffs.chunks_exact(self.phases))
                    {
                        l += frame[0] * coefficients[phase];
                        r += frame[1] * coefficients[phase];
                    }
                    peaks[0] = peaks[0].max(l.abs());
                    peaks[1] = peaks[1].max(r.abs());
                }
            }
        }
        self.position = (self.position + 1) % TRUE_PEAK_TAPS;
        (peaks[0], peaks[1])
    }

    /// Peak across the two channels and every interpolated phase this frame.
    pub fn peak(&mut self, left: f32, right: f32) -> f64 {
        let (peak_l, peak_r) = self.peak_stereo(left, right);
        peak_l.max(peak_r)
    }

    /// Configured polyphase count.
    pub fn phases(&self) -> usize {
        self.phases
    }

    /// Clear the sample history and phase position.
    pub fn reset(&mut self) {
        self.history.fill([0.0; 2]);
        self.position = 0;
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
/// Release law used by the limiter envelope.
pub enum ReleaseMode {
    Fast,
    Auto,
    Punch,
    Sustain,
}

impl ReleaseMode {
    fn from_value(value: f64) -> Self {
        match value.round() as i32 {
            0 => Self::Fast,
            2 => Self::Punch,
            3 => Self::Sustain,
            _ => Self::Auto,
        }
    }

    fn value(self) -> f64 {
        match self {
            Self::Fast => 0.0,
            Self::Auto => 1.0,
            Self::Punch => 2.0,
            Self::Sustain => 3.0,
        }
    }
}

/// These time constants depend only on the prepared sample rate. All three
/// detector chains use the same coefficients, even across release mode changes.
#[derive(Clone, Copy)]
struct ProgramCoefficients {
    sustain_rise: f64,
    sustain_fall: f64,
    memory_decay: f64,
}

impl ProgramCoefficients {
    fn new(rate: f64) -> Self {
        Self {
            sustain_rise: 1.0 - (-1.0 / (AUTO_SUSTAIN_RISE_S * rate)).exp(),
            sustain_fall: 1.0 - (-1.0 / (AUTO_SUSTAIN_FALL_S * rate)).exp(),
            memory_decay: (-1.0 / (AUTO_MEMORY_FALL_S * rate)).exp(),
        }
    }
}

/// Release law settings shared by every detector chain.
struct Release {
    mode: ReleaseMode,
    release_ms: f64,
    fast_coeff: f64,
    sample_rate: f64,
    threshold_db: f64,
    program: ProgramCoefficients,
}

/// One detector chain: the lookahead peak window and the release programme
/// memory of one signal, either the linked sum or a single channel.
struct Detector {
    window: MonotonicMaxWindow,
    envelope: f64,
    program_depth: f64,
    program_memory: f64,
    program_sustain: f64,
}

impl Detector {
    fn with_capacity(capacity: usize) -> Self {
        Self {
            window: MonotonicMaxWindow::with_capacity(capacity),
            envelope: 0.0,
            program_depth: 0.0,
            program_memory: 0.0,
            program_sustain: 0.0,
        }
    }

    fn clear(&mut self) {
        self.window.clear();
        self.envelope = 0.0;
        self.program_depth = 0.0;
        self.program_memory = 0.0;
        self.program_sustain = 0.0;
    }

    fn update_program(&mut self, peak: f64, ceiling_lin: f64, release: &Release) {
        if peak > ceiling_lin {
            self.program_sustain += (1.0 - self.program_sustain) * release.program.sustain_rise;
        } else {
            self.program_sustain -= self.program_sustain * release.program.sustain_fall;
        }
        let depth_db = if self.envelope > ceiling_lin {
            linear_to_db(self.envelope) - release.threshold_db
        } else {
            0.0
        };
        self.program_depth = (depth_db / AUTO_DEPTH_DB).clamp(0.0, 1.0);
        self.program_memory = if self.program_depth > self.program_memory {
            self.program_depth
        } else {
            self.program_memory * release.program.memory_decay
        };
    }

    fn release_value(&self, release: &Release) -> f64 {
        let tau_ms = match release.mode {
            ReleaseMode::Fast => return release.fast_coeff,
            ReleaseMode::Auto => {
                let program = self
                    .program_depth
                    .max(self.program_memory)
                    .max(self.program_sustain);
                release.release_ms * (1.0 + AUTO_RELEASE_SCALE * program)
            }
            ReleaseMode::Punch => {
                release.release_ms * (1.0 + PUNCH_RELEASE_SCALE * self.program_depth)
            }
            ReleaseMode::Sustain => {
                release.release_ms * (1.0 + SUSTAIN_RELEASE_SCALE * self.program_sustain)
            }
        };
        if tau_ms == release.release_ms {
            release.fast_coeff
        } else {
            (-1.0 / (tau_ms * 0.001 * release.sample_rate)).exp()
        }
    }

    fn held_peak(&mut self, incoming: f64, lookahead: usize) -> f64 {
        // Retain the peak until the delayed sample leaves the lookahead buffer.
        self.window.push(incoming, lookahead)
    }

    fn gain(&mut self, peak: f64, ceiling_lin: f64, release: &Release) -> f64 {
        // Envelope: instant attack, fast or program-dependent release.
        if peak > self.envelope {
            self.envelope = peak;
        } else {
            self.update_program(peak, ceiling_lin, release);
            let coeff = self.release_value(release);
            self.envelope = coeff * self.envelope + (1.0 - coeff) * peak;
        }

        if self.envelope > ceiling_lin {
            ceiling_lin / self.envelope
        } else {
            1.0
        }
    }
}

/// The automated detector's right edge can move in either direction. A ring
/// of maxima lets it query a different interval every frame without losing
/// peaks or scanning the full history.
struct PeakHistory {
    tree: Vec<[f64; 2]>,
    leaves: usize,
    position: usize,
}

impl PeakHistory {
    fn new(frames: usize) -> Self {
        let leaves = frames.next_power_of_two();
        Self {
            tree: vec![[0.0; 2]; leaves * 2],
            leaves,
            position: 0,
        }
    }

    fn clear(&mut self) {
        self.tree.fill([0.0; 2]);
        self.position = 0;
    }

    fn max(a: [f64; 2], b: [f64; 2]) -> [f64; 2] {
        [a[0].max(b[0]), a[1].max(b[1])]
    }

    fn push(&mut self, frame: [f64; 2]) {
        let mut node = self.leaves + self.position;
        self.tree[node] = frame;
        while node > 1 {
            node /= 2;
            self.tree[node] = Self::max(self.tree[2 * node], self.tree[2 * node + 1]);
        }
        self.position = (self.position + 1) & (self.leaves - 1);
    }

    fn maximum(&self, newest_age: usize, oldest_age: usize) -> [f64; 2] {
        let current = self.position + self.leaves - 1;
        let start = (current - oldest_age) & (self.leaves - 1);
        let end = (current - newest_age) & (self.leaves - 1);
        if start <= end {
            self.range_maximum(start, end + 1)
        } else {
            Self::max(
                self.range_maximum(start, self.leaves),
                self.range_maximum(0, end + 1),
            )
        }
    }

    fn range_maximum(&self, start: usize, end: usize) -> [f64; 2] {
        let mut start = self.leaves + start;
        let mut end = self.leaves + end;
        let mut peak = [0.0; 2];
        while start < end {
            if start & 1 != 0 {
                peak = Self::max(peak, self.tree[start]);
                start += 1;
            }
            if end & 1 != 0 {
                end -= 1;
                peak = Self::max(peak, self.tree[end]);
            }
            start /= 2;
            end /= 2;
        }
        peak
    }
}

struct OutputPeakKernel {
    coarse: Vec<[f64; OUTPUT_PEAK_PHASES]>,
    fine: Vec<[f64; OUTPUT_PEAK_PHASES]>,
    max_weight: f64,
    max_delta: f64,
}

impl OutputPeakKernel {
    fn new(table: &[f64]) -> Self {
        let (coarse, fine): (Vec<_>, Vec<_>) = table
            .chunks_exact(OUTPUT_PEAK_PHASES * 2)
            .map(|tap| {
                (
                    std::array::from_fn(|phase| tap[2 * phase]),
                    std::array::from_fn(|phase| tap[2 * phase + 1]),
                )
            })
            .unzip();
        let mut max_weight = 1.0_f64;
        let mut max_delta = 0.0_f64;
        for phase in 0..OUTPUT_PEAK_PHASES {
            for offset in 0..2 {
                let weight = table[2 * phase + offset..]
                    .iter()
                    .step_by(2 * OUTPUT_PEAK_PHASES)
                    .map(|coefficient| coefficient.abs())
                    .sum::<f64>();
                max_weight = max_weight.max(weight);
            }
            let delta = coarse
                .iter()
                .zip(&fine)
                .map(|(even, odd)| (even[phase] - odd[phase]).abs())
                .sum::<f64>();
            max_delta = max_delta.max(delta);
        }
        Self {
            coarse,
            fine,
            max_weight,
            max_delta,
        }
    }
}

fn output_peak_kernels() -> &'static [OutputPeakKernel; 2] {
    static KERNELS: OnceLock<[OutputPeakKernel; 2]> = OnceLock::new();
    KERNELS.get_or_init(|| {
        let short = prepared_coefficients(OUTPUT_PEAK_PHASES * 2);
        let long = interpolation_coefficients(OUTPUT_PEAK_PHASES * 2, OUTPUT_PEAK_TAPS);
        [OutputPeakKernel::new(short), OutputPeakKernel::new(&long)]
    })
}

struct OutputPeakGuard {
    kernels: &'static [OutputPeakKernel; 2],
    history: [[f64; 2]; 2 * OUTPUT_PEAK_TAPS],
    program_gains: [[f64; 2]; OUTPUT_PEAK_TAPS],
    sample_max: MonotonicMaxWindow,
    position: usize,
    release_coeff: f64,
    linked: Detector,
    channels: [Detector; 2],
}

impl OutputPeakGuard {
    fn new(sample_rate: u32) -> Self {
        Self {
            kernels: output_peak_kernels(),
            history: [[0.0; 2]; 2 * OUTPUT_PEAK_TAPS],
            program_gains: [[1.0; 2]; OUTPUT_PEAK_TAPS],
            sample_max: MonotonicMaxWindow::with_capacity(OUTPUT_PEAK_TAPS),
            position: 0,
            release_coeff: (-1.0 / (OUTPUT_PEAK_RELEASE_MS * 0.001 * f64::from(sample_rate))).exp(),
            linked: Detector::with_capacity(OUTPUT_PEAK_TAPS),
            channels: [(); 2].map(|()| Detector::with_capacity(OUTPUT_PEAK_TAPS)),
        }
    }

    fn clear(&mut self) {
        self.history.fill([0.0; 2]);
        self.program_gains.fill([1.0; 2]);
        self.sample_max.clear();
        self.position = 0;
        self.linked.clear();
        self.channels.iter_mut().for_each(Detector::clear);
    }

    fn limit(
        &mut self,
        input: [f64; 2],
        program_gains: [f64; 2],
        ceiling: f64,
        link: f64,
    ) -> ([f64; 2], f64) {
        self.history[self.position] = input;
        self.history[self.position + OUTPUT_PEAK_TAPS] = input;
        let history = &self.history[self.position + 1..][..OUTPUT_PEAK_TAPS];
        self.program_gains[self.position] = program_gains;
        let mut peaks = input.map(f64::abs);
        let trigger = ceiling * OUTPUT_PEAK_TRIGGER;
        let max_sample = self
            .sample_max
            .push(peaks[0].max(peaks[1]).max(0.0), OUTPUT_PEAK_TAPS - 1);
        // The short kernel also checks a reconstruction that can read higher
        // than the longer kernel. Coefficient sums certify quiet windows,
        // and the phase differences bound the samples between coarse phases.
        for kernel in self.kernels {
            if max_sample * kernel.max_weight > trigger {
                let mut interpolated = [0.0; 2];
                interpolated_peaks(history, &kernel.coarse, &mut interpolated);
                if interpolated[0].max(interpolated[1]) + max_sample * kernel.max_delta > trigger {
                    interpolated_peaks(history, &kernel.fine, &mut interpolated);
                }
                peaks[0] = peaks[0].max(interpolated[0]);
                peaks[1] = peaks[1].max(interpolated[1]);
            }
        }
        self.position = (self.position + 1) % OUTPUT_PEAK_TAPS;
        let frame = history[0];
        let release = self.release_coeff;
        let gain = |detector: &mut Detector, incoming| {
            let incoming = if incoming > trigger {
                incoming / OUTPUT_PEAK_SAFETY
            } else {
                incoming
            };
            let peak = detector.held_peak(incoming, OUTPUT_PEAK_DELAY);
            detector.envelope = peak.max(release * detector.envelope + (1.0 - release) * peak);
            // The peak and its envelope are nonnegative. Unity gain needs no divide.
            if detector.envelope > ceiling {
                ceiling / detector.envelope
            } else {
                1.0
            }
        };
        let linked = gain(&mut self.linked, peaks[0].max(peaks[1]));
        let mut gains = [linked; 2];
        if link < 1.0 {
            for channel in 0..2 {
                let own = gain(&mut self.channels[channel], peaks[channel]);
                gains[channel] = link * linked + (1.0 - link) * own;
            }
        }
        let program_gains = self.program_gains[self.position];
        let applied = (program_gains[0] * gains[0]).min(program_gains[1] * gains[1]);
        ([frame[0] * gains[0], frame[1] * gains[1]], applied)
    }
}

/// Summary of the gain-reduction distribution over all processed frames.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct GainReductionSummary {
    pub max_db: f64,
    pub mean_db: f64,
    /// Percentiles over every frame, including untouched frames.
    pub p50_db: f64,
    pub p95_db: f64,
    pub p99_db: f64,
    pub limited_fraction: f64,
}

/// A lookahead limiter with linked or per-channel detection.
pub struct Limiter {
    ceiling_db: f64,
    ceiling_lin: f64,
    release_ms: f64,
    release_coeff: f64,
    release_mode: ReleaseMode,
    program: ProgramCoefficients,
    lookahead_ms: f64,
    // Lookahead ring (max length, current delay selected by read offset)
    lookahead_buf_l: Vec<f32>,
    lookahead_buf_r: Vec<f32>,
    lookahead_pos: usize,
    lookahead_len: usize,
    automated_peaks: Option<PeakHistory>,
    true_peak: bool,
    phase_tables: [&'static [f64]; OVERSAMPLING_FACTORS.len()],
    oversampler: TruePeakDetector,
    output_peak: OutputPeakGuard,
    /// Channel link in percent: 100 uses the linked detector, 0 each channel.
    link_percent: f64,
    /// Detector chain over the linked stereo peak.
    linked: Detector,
    /// Detector chains for the left and right channels.
    channels: [Detector; 2],
    last_gr_db: f64,
    max_gr_db: f64,
    gr_sum_db: f64,
    gr_frames: u64,
    gr_limited_frames: u64,
    gr_histogram: [u64; GR_HISTOGRAM_BUCKETS],
    /// Detector peak of the current frame and the maximum since reset.
    // A zero value means no sample has been measured. Processed peaks
    // are floored in linear units before storage, including silence.
    last_input_peak: f64,
    max_input_peak: f64,
    sample_rate: u32,
}

impl Limiter {
    /// Prepare a limiter with the default ceiling, release and lookahead.
    pub fn new(sample_rate: u32) -> Self {
        let max_lookahead =
            ((sample_rate as f64 * MAX_LOOKAHEAD_MS * 0.001) as usize).max(TRUE_PEAK_MIN_DELAY);
        let default_lookahead =
            ((sample_rate as f64 * 5.0 * 0.001) as usize).max(TRUE_PEAK_MIN_DELAY);
        // Resolve all selectable tables here. Parameter automation must never
        // enter the one-time initializer, even on the first factor change.
        let phase_tables = OVERSAMPLING_FACTORS.map(prepared_coefficients);
        let mut s = Self {
            ceiling_db: -0.3,
            ceiling_lin: db_to_lin(-0.3),
            release_ms: 50.0,
            release_coeff: 0.0,
            release_mode: ReleaseMode::Auto,
            program: ProgramCoefficients::new(sample_rate as f64),
            lookahead_ms: 5.0,
            lookahead_buf_l: vec![0.0; max_lookahead + 1],
            lookahead_buf_r: vec![0.0; max_lookahead + 1],
            lookahead_pos: 0,
            lookahead_len: default_lookahead.min(max_lookahead),
            automated_peaks: None,
            true_peak: true,
            phase_tables,
            oversampler: TruePeakDetector::from_coefficients(phase_tables[0]),
            output_peak: OutputPeakGuard::new(sample_rate),
            link_percent: 100.0,
            linked: Detector::with_capacity(max_lookahead + 1),
            channels: [
                Detector::with_capacity(max_lookahead + 1),
                Detector::with_capacity(max_lookahead + 1),
            ],
            last_gr_db: 0.0,
            max_gr_db: 0.0,
            gr_sum_db: 0.0,
            gr_frames: 0,
            gr_limited_frames: 0,
            gr_histogram: [0; GR_HISTOGRAM_BUCKETS],
            last_input_peak: 0.0,
            max_input_peak: 0.0,
            sample_rate,
        };
        s.update_coeff();
        s
    }

    fn update_coeff(&mut self) {
        self.release_coeff = (-1.0 / (self.release_ms * 0.001 * self.sample_rate as f64)).exp();
    }

    fn update_lookahead(&mut self) {
        let max_frames = self.lookahead_buf_l.len() - 1;
        let requested = (self.sample_rate as f64 * self.lookahead_ms * 0.001) as usize;
        let lookahead = if self.lookahead_ms > 0.0 {
            requested.clamp(1, max_frames)
        } else {
            0
        };
        let lookahead = if self.true_peak {
            lookahead.max(TRUE_PEAK_MIN_DELAY)
        } else {
            lookahead
        };
        if lookahead != self.lookahead_len {
            self.lookahead_len = lookahead;
            if self.automated_peaks.is_none() {
                self.clear_lookahead();
            }
        }
    }

    fn output_delay(&self) -> usize {
        if self.automated_peaks.is_some() {
            self.lookahead_buf_l.len() - 1
        } else {
            self.lookahead_len
        }
    }

    fn clear_lookahead(&mut self) {
        self.lookahead_buf_l.fill(0.0);
        self.lookahead_buf_r.fill(0.0);
        self.lookahead_pos = 0;
        self.linked.window.clear();
        for detector in &mut self.channels {
            detector.window.clear();
        }
        self.output_peak.clear();
        if let Some(history) = &mut self.automated_peaks {
            history.clear();
        }
    }

    fn record_gain_reduction(&mut self, gr_db: f64) {
        self.last_gr_db = gr_db;
        self.max_gr_db = self.max_gr_db.max(gr_db);
        self.gr_sum_db += gr_db;
        self.gr_frames += 1;
        if gr_db > 0.0 {
            self.gr_limited_frames += 1;
        }
        let bucket = ((gr_db.max(0.0) / 0.5) as usize).min(GR_HISTOGRAM_BUCKETS - 1);
        self.gr_histogram[bucket] += 1;
    }

    /// Peak and mean gain reduction in dB over all frames since construction or
    /// `reset`, including frames where the limiter passed audio untouched.
    pub fn gain_reduction_stats(&self) -> (f64, f64) {
        let mean = if self.gr_frames == 0 {
            0.0
        } else {
            self.gr_sum_db / self.gr_frames as f64
        };
        (self.max_gr_db, mean)
    }

    /// Current-frame detector peak in dBFS (inter-sample when true peak is on).
    pub fn input_peak_dbfs(&self) -> f64 {
        metered_peak_db(self.last_input_peak)
    }

    /// Maximum detector peak seen since construction or `reset`, in dBFS.
    pub fn max_input_peak_dbfs(&self) -> f64 {
        metered_peak_db(self.max_input_peak)
    }

    /// Headroom to the ceiling in dB: positive below, negative above.
    pub fn ceiling_margin_db(&self) -> f64 {
        self.ceiling_db - self.input_peak_dbfs()
    }

    /// Percentile summary of gain reduction since construction or `reset`.
    pub fn gain_reduction_summary(&self) -> GainReductionSummary {
        let total = self.gr_frames.max(1) as f64;
        let percentile = |fraction: f64| {
            let target = (fraction * self.gr_frames as f64).ceil().max(1.0) as u64;
            let mut cumulative = 0_u64;
            for (bucket, &count) in self.gr_histogram.iter().enumerate() {
                cumulative += count;
                if cumulative >= target {
                    return bucket as f64 * 0.5;
                }
            }
            (GR_HISTOGRAM_BUCKETS - 1) as f64 * 0.5
        };
        GainReductionSummary {
            max_db: self.max_gr_db,
            mean_db: if self.gr_frames == 0 {
                0.0
            } else {
                self.gr_sum_db / total
            },
            p50_db: percentile(0.50),
            p95_db: percentile(0.95),
            p99_db: percentile(0.99),
            limited_fraction: self.gr_limited_frames as f64 / total,
        }
    }
}

impl AudioEffect for Limiter {
    fn audition_history(&self) -> Option<u64> {
        self.audition_history_parts()
            .map(AuditionHistory::total_frames)
    }

    fn audition_history_parts(&self) -> Option<AuditionHistory> {
        if self.automated_peaks.is_some() {
            return None;
        }
        let (scale, program_pole) = match self.release_mode {
            ReleaseMode::Fast => (1.0, 0.0),
            ReleaseMode::Punch => (1.0 + PUNCH_RELEASE_SCALE, 0.0),
            ReleaseMode::Auto => (
                1.0 + AUTO_RELEASE_SCALE,
                self.program
                    .memory_decay
                    .max(1.0 - self.program.sustain_fall),
            ),
            ReleaseMode::Sustain => (1.0 + SUSTAIN_RELEASE_SCALE, 1.0 - self.program.sustain_fall),
        };
        let release = settling_steps(self.release_coeff.powf(1.0 / scale), RESIDUAL)?;
        // Program memory only modulates the release rate. Warm it for one
        // time constant, while the gain envelope itself uses the −60 dB
        // estimate for the slowest release. Long program-dependent dynamics
        // can retain an audible difference after this audition interval.
        let program = settling_steps(program_pole, (-1.0_f64).exp())?;
        let true_peak = if self.true_peak {
            // The main lookahead max window already fits in compensated
            // latency. Keep the detector FIR, guard FIR and guard max window.
            let filters = (TRUE_PEAK_TAPS - 1 + 2 * OUTPUT_PEAK_DELAY) as u64;
            filters + settling_steps(self.output_peak.release_coeff, RESIDUAL)?
        } else {
            0
        };
        Some(AuditionHistory {
            signal_frames: true_peak,
            feedback_frames: 0,
            gain_frames: release.max(program),
        })
    }

    fn prepare_parameter(&mut self, name: &str) -> Option<oc_audio::PreparedParameterHandle> {
        if self.automated_peaks.is_none()
            && oc_device_schema::automation::reserves_latency("limiter", name)
        {
            self.automated_peaks = Some(PeakHistory::new(self.lookahead_buf_l.len()));
            self.clear_lookahead();
        }
        None
    }

    fn process(&mut self, buffer: &mut [f32], _sample_rate: u32) {
        let len = buffer.len();
        let ceil = if self.true_peak {
            self.ceiling_lin * TP_SAFETY
        } else {
            self.ceiling_lin
        };
        let ring_len = self.lookahead_buf_l.len();
        let output_delay = self.output_delay();
        let audio_delay = output_delay - if self.true_peak { OUTPUT_PEAK_DELAY } else { 0 };
        let detector_age = output_delay - self.lookahead_len;
        let release = Release {
            mode: self.release_mode,
            release_ms: self.release_ms,
            fast_coeff: self.release_coeff,
            sample_rate: self.sample_rate as f64,
            // Include true-peak headroom and preserve the linear-to-dB round trip.
            threshold_db: linear_to_db(ceil),
            program: self.program,
        };
        let split = self.link_percent < 100.0;
        let link = self.link_percent / 100.0;
        let mut i = 0;

        while i + 1 < len {
            let in_l = buffer[i];
            let in_r = buffer[i + 1];

            self.lookahead_buf_l[self.lookahead_pos] = in_l;
            self.lookahead_buf_r[self.lookahead_pos] = in_r;
            let read = (self.lookahead_pos + ring_len - audio_delay) % ring_len;
            let out_l = self.lookahead_buf_l[read] as f64;
            let out_r = self.lookahead_buf_r[read] as f64;
            self.lookahead_pos = if self.lookahead_pos + 1 == ring_len {
                0
            } else {
                self.lookahead_pos + 1
            };

            let (incoming_l, incoming_r) = if self.true_peak {
                self.oversampler.peak_stereo(in_l, in_r)
            } else {
                ((in_l as f64).abs(), (in_r as f64).abs())
            };
            let incoming = incoming_l.max(incoming_r);
            self.max_input_peak = self.max_input_peak.max(incoming.max(1e-12));

            let (peak, channels) = if let Some(history) = &mut self.automated_peaks {
                history.push([incoming_l, incoming_r]);
                // The oldest input is on its way out. The knob changes only
                // the newest frame that can influence its program gain.
                let channels = history.maximum(detector_age, output_delay);
                (channels[0].max(channels[1]), channels)
            } else {
                let peak = self.linked.held_peak(incoming, self.lookahead_len);
                let channels = if split {
                    [
                        self.channels[0].held_peak(incoming_l, self.lookahead_len),
                        self.channels[1].held_peak(incoming_r, self.lookahead_len),
                    ]
                } else {
                    [0.0; 2]
                };
                (peak, channels)
            };
            let linked_gain = self.linked.gain(peak, ceil, &release);
            self.last_input_peak = peak.max(1e-12);

            // At partial link the applied gain is the amplitude blend of the
            // linked detector and that channel's own detector.
            let (gain_l, gain_r) = if split {
                let own_l = self.channels[0].gain(channels[0], ceil, &release);
                let own_r = self.channels[1].gain(channels[1], ceil, &release);
                (
                    link * linked_gain + (1.0 - link) * own_l,
                    link * linked_gain + (1.0 - link) * own_r,
                )
            } else {
                (linked_gain, linked_gain)
            };
            let (mut output, mut applied) = ([out_l * gain_l, out_r * gain_r], gain_l.min(gain_r));
            if self.true_peak {
                let (guarded, output_gain) =
                    self.output_peak
                        .limit(output, [gain_l, gain_r], self.ceiling_lin, link);
                output = guarded;
                // Show the attack as it opens, and include any additional
                // attenuation reaching the output.
                applied = applied.min(output_gain);
            }
            self.record_gain_reduction(if applied < 1.0 {
                -linear_to_db(applied)
            } else {
                0.0
            });

            buffer[i] = output[0] as f32;
            buffer[i + 1] = output[1] as f32;
            i += 2;
        }
    }

    fn set_param(&mut self, name: &str, value: f64) {
        if !value.is_finite() {
            return;
        }
        match name {
            "ceiling" => {
                self.ceiling_db = value.clamp(-12.0, 0.0);
                self.ceiling_lin = db_to_lin(self.ceiling_db);
            }
            "release" => {
                self.release_ms = value.clamp(5.0, 500.0);
                self.update_coeff();
            }
            "release_mode" => {
                self.release_mode = ReleaseMode::from_value(value);
            }
            "lookahead" => {
                self.lookahead_ms = value.clamp(0.0, MAX_LOOKAHEAD_MS);
                self.update_lookahead();
            }
            "true_peak" => {
                let enabled = value >= 0.5;
                if enabled != self.true_peak {
                    self.true_peak = enabled;
                    self.oversampler.reset();
                    self.update_lookahead();
                    if self.automated_peaks.is_some() {
                        self.clear_lookahead();
                    } else {
                        self.output_peak.clear();
                    }
                }
            }
            "oversampling" => {
                let index = value
                    .round()
                    .clamp(0.0, (self.phase_tables.len() - 1) as f64)
                    as usize;
                if OVERSAMPLING_FACTORS[index] != self.oversampler.phases() {
                    // A grid change starts a fresh FIR history. Rewriting the
                    // current setting keeps the entire stream continuous.
                    self.oversampler =
                        TruePeakDetector::from_coefficients(self.phase_tables[index]);
                }
            }
            "link" => {
                let percent = value.clamp(0.0, 100.0);
                let was_full = self.link_percent >= 100.0;
                if percent != self.link_percent {
                    self.link_percent = percent;
                    // Per-channel detectors only pause while link == 100%. Clear
                    // stale state when leaving full link, but keep active channel
                    // detectors continuous during partial-link automation sweeps.
                    if was_full && percent < 100.0 {
                        for detector in &mut self.channels {
                            detector.clear();
                        }
                        self.output_peak
                            .channels
                            .iter_mut()
                            .for_each(Detector::clear);
                    }
                }
            }
            _ => {}
        }
    }

    fn get_param(&self, name: &str) -> Option<f64> {
        match name {
            "ceiling" => Some(self.ceiling_db),
            "release" => Some(self.release_ms),
            "release_mode" => Some(self.release_mode.value()),
            "lookahead" => Some(self.lookahead_ms),
            "true_peak" => Some(if self.true_peak { 1.0 } else { 0.0 }),
            "oversampling" => Some(
                OVERSAMPLING_FACTORS
                    .iter()
                    .position(|&factor| factor == self.oversampler.phases())
                    .unwrap_or(0) as f64,
            ),
            "link" => Some(self.link_percent),
            _ => None,
        }
    }

    fn reset(&mut self) {
        self.last_gr_db = 0.0;
        self.max_gr_db = 0.0;
        self.gr_sum_db = 0.0;
        self.gr_frames = 0;
        self.gr_limited_frames = 0;
        self.gr_histogram = [0; GR_HISTOGRAM_BUCKETS];
        self.last_input_peak = 0.0;
        self.max_input_peak = 0.0;
        self.clear_lookahead();
        self.linked.clear();
        for detector in &mut self.channels {
            detector.clear();
        }
        self.oversampler.reset();
    }

    fn name(&self) -> &str {
        "Limiter"
    }

    fn latency_samples(&self) -> u32 {
        self.output_delay() as u32
    }

    fn gain_reduction_db(&self) -> f64 {
        self.last_gr_db
    }

    fn max_gain_reduction_db(&self) -> f64 {
        self.max_gr_db
    }

    fn ceiling_margin_db(&self) -> Option<f64> {
        Some(self.ceiling_margin_db())
    }
}

fn db_to_lin(db: f64) -> f64 {
    10.0_f64.powf(db / 20.0)
}

fn linear_to_db(lin: f64) -> f64 {
    20.0 * lin.max(1e-12).log10()
}

fn metered_peak_db(peak: f64) -> f64 {
    if peak == 0.0 {
        f64::NEG_INFINITY
    } else {
        linear_to_db(peak)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn output_guard_window_matches_scan_without_allocating() {
        let mut window = MonotonicMaxWindow::with_capacity(OUTPUT_PEAK_TAPS);
        let mut history = [[0.0_f64; 2]; OUTPUT_PEAK_TAPS];
        let operations = oc_test_support::operations(|| {
            for pass in 0..2 {
                window.clear();
                history.fill([0.0; 2]);
                for index in 0..OUTPUT_PEAK_TAPS * 9 {
                    let frame = match (pass, index) {
                        (0, 1) => [f64::NAN; 2],
                        (0, _) => [(OUTPUT_PEAK_TAPS * 9 - index) as f64, -((index % 7) as f64)],
                        _ => [(index % 19) as f64, -((index % 11) as f64)],
                    };
                    history[index % OUTPUT_PEAK_TAPS] = frame;
                    let scanned = history
                        .iter()
                        .map(|[left, right]| left.abs().max(right.abs()))
                        .fold(0.0, f64::max);
                    let peak = frame[0].abs().max(frame[1].abs()).max(0.0);
                    assert_eq!(window.push(peak, OUTPUT_PEAK_TAPS - 1), scanned);
                }
            }
        });
        assert_eq!(operations, 0);
    }

    #[test]
    fn input_peak_meters_keep_their_floor_hold_and_reset() {
        let mut limiter = Limiter::new(48_000);
        limiter.set_param("true_peak", 0.0);
        limiter.set_param("lookahead", 1.0);
        assert_eq!(limiter.input_peak_dbfs(), f64::NEG_INFINITY);
        assert_eq!(limiter.max_input_peak_dbfs(), f64::NEG_INFINITY);

        limiter.process(&mut [0.0, 0.0], 48_000);
        assert_eq!(limiter.input_peak_dbfs(), linear_to_db(0.0));
        assert_eq!(limiter.max_input_peak_dbfs(), linear_to_db(0.0));

        limiter.process(&mut [0.125, -0.5], 48_000);
        limiter.process(&mut [0.0; 96], 48_000);
        assert_eq!(limiter.input_peak_dbfs(), linear_to_db(0.5));
        assert_eq!(limiter.max_input_peak_dbfs(), linear_to_db(0.5));
        assert_eq!(limiter.ceiling_margin_db(), -0.3 - linear_to_db(0.5));

        limiter.process(&mut [0.0, 0.0], 48_000);
        assert_eq!(limiter.input_peak_dbfs(), linear_to_db(0.0));
        assert_eq!(limiter.max_input_peak_dbfs(), linear_to_db(0.5));

        limiter.reset();
        assert_eq!(limiter.input_peak_dbfs(), f64::NEG_INFINITY);
        assert_eq!(limiter.max_input_peak_dbfs(), f64::NEG_INFINITY);
    }

    /// Independent windowed-sinc peak measurement for one channel.
    fn measured_channel_peak(signal: &[f32], channel: usize, phases: usize, taps: usize) -> f64 {
        let length = phases * taps;
        let center = (length as f64 - 1.0) / 2.0;
        let mut coeffs = vec![0.0_f64; length];
        for (index, coefficient) in coeffs.iter_mut().enumerate() {
            let x = (index as f64 - center) / phases as f64;
            let sinc = if x.abs() < 1e-9 {
                1.0
            } else {
                let pix = std::f64::consts::PI * x;
                pix.sin() / pix
            };
            let phase = 2.0 * std::f64::consts::PI * index as f64 / (length - 1) as f64;
            *coefficient = sinc * (0.42 - 0.5 * phase.cos() + 0.08 * (2.0 * phase).cos());
        }
        let mut history = vec![0.0_f64; taps];
        let mut position = 0;
        let mut peak = 0.0_f64;
        for frame in signal.chunks_exact(2) {
            history[position] = frame[channel] as f64;
            for phase in 0..phases {
                let mut sum = 0.0;
                for tap in 0..taps {
                    let index = (position + taps - tap) % taps;
                    sum += history[index] * coeffs[tap * phases + phase];
                }
                peak = peak.max(sum.abs());
            }
            position = (position + 1) % taps;
        }
        peak
    }

    /// Independent windowed-sinc peak measurement for test assertions.
    fn measured_peak(signal: &[f32], phases: usize, taps: usize) -> f64 {
        measured_channel_peak(signal, 0, phases, taps)
            .max(measured_channel_peak(signal, 1, phases, taps))
    }

    fn assert_output_true_peak(signal: &[f32], ceiling_db: f64) {
        let mut padded = signal.to_vec();
        // Measure the compensated finite result with silence outside the
        // render. The independent FIR must also see its last real samples.
        padded.resize(padded.len() + 64 * 2, 0.0);
        let sample_peak = padded
            .iter()
            .map(|x| f64::from(x.abs()))
            .fold(0.0, f64::max);
        let peak = sample_peak
            .max(measured_peak(&padded, 16, 32))
            .max(measured_peak(&padded, 32, 64));
        assert!(
            peak <= db_to_lin(ceiling_db) + 2e-6,
            "measured {:.4} dBTP above {ceiling_db} dBTP",
            linear_to_db(peak)
        );
    }

    fn hot_sine(frequency: f64, amplitude: f64, phase: f64, frames: usize) -> Vec<f32> {
        (0..frames)
            .flat_map(|i| {
                let t = i as f64 / 48_000.0;
                let sample = (2.0 * std::f64::consts::PI * frequency * t + phase).sin() * amplitude;
                [sample as f32, sample as f32]
            })
            .collect()
    }

    /// Left channel driven 6 dB over a -1 dB ceiling, right channel quiet.
    fn panned_burst(frames: usize) -> Vec<f32> {
        (0..frames)
            .flat_map(|i| {
                let t = i as f64 / 48_000.0;
                let tone = (2.0 * std::f64::consts::PI * 1_000.0 * t).sin();
                [(tone * 2.0) as f32, (tone * 0.05) as f32]
            })
            .collect()
    }

    fn channel_rms(signal: &[f32], channel: usize, start: usize, end: usize) -> f64 {
        let frames = &signal[start * 2..end * 2];
        let sum: f64 = frames
            .chunks_exact(2)
            .map(|frame| {
                let value = f64::from(frame[channel]);
                value * value
            })
            .sum();
        (sum / (frames.len() / 2) as f64).sqrt()
    }

    /// Attenuation in dB of one channel between two renders of the same input.
    fn channel_gain_reduction_db(input: &[f32], output: &[f32], channel: usize) -> f64 {
        let (start, end) = (12_000, 36_000);
        20.0 * (channel_rms(input, channel, start, end) / channel_rms(output, channel, start, end))
            .log10()
    }

    /// Scalar reference with the time constants and threshold evaluated on
    /// each release sample. Zero lookahead makes the input peak the held peak.
    fn reference_gain(
        d: &mut Detector,
        peak: f64,
        ceiling: f64,
        rate: f64,
        ms: f64,
        mode: ReleaseMode,
    ) -> f64 {
        if peak > d.envelope {
            d.envelope = peak;
        } else {
            if peak > ceiling {
                let rise = 1.0 - (-1.0 / (AUTO_SUSTAIN_RISE_S * rate)).exp();
                d.program_sustain += (1.0 - d.program_sustain) * rise;
            } else {
                let fall = 1.0 - (-1.0 / (AUTO_SUSTAIN_FALL_S * rate)).exp();
                d.program_sustain -= d.program_sustain * fall;
            }
            d.program_depth = if d.envelope > ceiling {
                ((linear_to_db(d.envelope) - linear_to_db(ceiling)) / AUTO_DEPTH_DB).clamp(0.0, 1.0)
            } else {
                0.0
            };
            d.program_memory = if d.program_depth > d.program_memory {
                d.program_depth
            } else {
                d.program_memory * (-1.0 / (AUTO_MEMORY_FALL_S * rate)).exp()
            };
            let tau = match mode {
                ReleaseMode::Fast => ms,
                ReleaseMode::Auto => {
                    ms * (1.0
                        + AUTO_RELEASE_SCALE
                            * d.program_depth.max(d.program_memory).max(d.program_sustain))
                }
                ReleaseMode::Punch => ms * (1.0 + PUNCH_RELEASE_SCALE * d.program_depth),
                ReleaseMode::Sustain => ms * (1.0 + SUSTAIN_RELEASE_SCALE * d.program_sustain),
            };
            let coeff = (-1.0 / (tau * 0.001 * rate)).exp();
            d.envelope = coeff * d.envelope + (1.0 - coeff) * peak;
        }
        if d.envelope > ceiling {
            ceiling / d.envelope
        } else {
            1.0
        }
    }

    #[test]
    fn program_coefficients_match_per_sample_release_bits_without_allocations() {
        use ReleaseMode::*;
        for rate in [44_100, 48_000, 96_000] {
            let mut limiter = Limiter::new(rate);
            limiter.set_param("lookahead", 0.0);
            limiter.set_param("link", 37.0);
            for true_peak in [false, true] {
                let mut oversampler = TruePeakDetector::new();
                let mut reference =
                    [(); 3].map(|()| Detector::with_capacity(TRUE_PEAK_MIN_DELAY + 1));
                assert_eq!(
                    oc_test_support::operations(|| {
                        limiter.reset();
                        limiter.set_param("true_peak", if true_peak { 1.0 } else { 0.0 });
                    }),
                    0
                );
                for (mode, ms, db) in [
                    (Auto, 50.0, -0.3),
                    (Fast, 5.0, -7.2),
                    (Sustain, 500.0, -12.0),
                    (Punch, 17.0, 0.0),
                    (Auto, 81.5, -2.1),
                ] {
                    let input: Vec<f32> = (0..1024)
                        .flat_map(|i| match i % 256 {
                            0..=31 => [0.07, -0.04],
                            32..=96 => [1.75, -0.13],
                            97..=143 => [-0.25, 1.05],
                            _ => [0.12, -0.06],
                        })
                        .collect();
                    let mut output = input.clone();
                    let allocations = oc_test_support::operations(|| {
                        limiter.set_param("release_mode", mode.value());
                        limiter.set_param("release", ms);
                        limiter.set_param("ceiling", db);
                        for block in output.chunks_mut(74) {
                            limiter.process(block, rate);
                        }
                    });
                    assert_eq!(allocations, 0);
                    let ceiling = db_to_lin(db) * if true_peak { TP_SAFETY } else { 1.0 };
                    let lookahead = limiter.lookahead_len;
                    for (frame, actual) in input.chunks_exact(2).zip(output.chunks_exact(2)) {
                        let (l, r) = if true_peak {
                            oversampler.peak_stereo(frame[0], frame[1])
                        } else {
                            (f64::from(frame[0]).abs(), f64::from(frame[1]).abs())
                        };
                        let mut gain = |index: usize, peak| {
                            let peak = reference[index].held_peak(peak, lookahead);
                            reference_gain(
                                &mut reference[index],
                                peak,
                                ceiling,
                                f64::from(rate),
                                ms,
                                mode,
                            )
                        };
                        let linked = gain(0, l.max(r));
                        for (channel, peak) in [l, r].into_iter().enumerate() {
                            let mix = 0.37 * linked + (1.0 - 0.37) * gain(channel + 1, peak);
                            if !true_peak {
                                let sample = (f64::from(frame[channel]) * mix) as f32;
                                assert_eq!(
                                    actual[channel].to_bits(),
                                    sample.to_bits(),
                                    "{mode:?} at {rate}"
                                );
                            }
                        }
                    }
                    let bits = |d: &Detector| {
                        [
                            d.envelope,
                            d.program_sustain,
                            d.program_depth,
                            d.program_memory,
                        ]
                        .map(f64::to_bits)
                    };
                    for (actual, expected) in std::iter::once(&limiter.linked)
                        .chain(&limiter.channels)
                        .zip(&reference)
                    {
                        assert_eq!(bits(actual), bits(expected), "{mode:?} at {rate}");
                    }
                }
            }
        }
    }

    #[test]
    fn sample_peak_attack_and_fast_release_match_direct_window_maxima() {
        for rate in [44_100, 48_000, 96_000] {
            let mut input = hot_sine(997.0, 0.9, 0.0, 4800);
            input[401] = -1.6;
            input[6200] = 2.4;
            for ms in [0.0, 1.0] {
                let mut actual = input.clone();
                let mut limiter = Limiter::new(rate);
                limiter.set_param("true_peak", 0.0);
                limiter.set_param("release_mode", 0.0);
                limiter.set_param("lookahead", ms);
                limiter.process(&mut actual, rate);
                let delay = (rate as f64 * ms / 1000.0) as usize;
                assert_eq!(limiter.latency_samples() as usize, delay);
                // A direct window maximum checks the deque independently,
                // including both endpoints and the initial empty delay line.
                let mut envelope = 0.0_f64;
                for (frame, output) in actual.chunks_exact(2).enumerate() {
                    let begin = frame.saturating_sub(delay) * 2;
                    let peak = input[begin..(frame + 1) * 2]
                        .iter()
                        .map(|v| v.abs() as f64)
                        .fold(0.0_f64, f64::max);
                    let release = limiter.release_coeff;
                    envelope = if peak > envelope {
                        peak
                    } else {
                        release * envelope + (1.0 - release) * peak
                    };
                    let gain = if envelope > limiter.ceiling_lin {
                        limiter.ceiling_lin / envelope
                    } else {
                        1.0
                    };
                    for ch in 0..2 {
                        let sample = if frame < delay {
                            0.0
                        } else {
                            input[begin + ch]
                        };
                        assert_eq!(
                            output[ch],
                            (sample as f64 * gain) as f32,
                            "{rate} Hz, {ms} ms, frame {frame}"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn defaults_are_a_mastering_limiter() {
        let limiter = Limiter::new(48_000);
        assert_eq!(limiter.get_param("true_peak"), Some(1.0));
        assert_eq!(limiter.get_param("release_mode"), Some(1.0));
        assert_eq!(limiter.get_param("lookahead"), Some(5.0));
        assert_eq!(limiter.get_param("link"), Some(100.0));
        assert_eq!(limiter.latency_samples(), 240);
    }

    #[test]
    fn delayed_impulse_never_exceeds_declared_ceiling() {
        for rate in [44_100, 48_000, 96_000] {
            for release in [5.0, 50.0, 500.0] {
                for release_mode in [0.0, 1.0] {
                    for true_peak in [0.0, 1.0] {
                        let mut limiter = Limiter::new(rate);
                        limiter.set_param("ceiling", -1.0);
                        limiter.set_param("release", release);
                        limiter.set_param("release_mode", release_mode);
                        limiter.set_param("true_peak", true_peak);
                        let mut signal = vec![0.0; rate as usize / 10 * 2];
                        signal[0] = 4.0;
                        signal[1] = -2.0;
                        limiter.process(&mut signal, rate);
                        let peak = signal.iter().fold(0.0_f32, |p, x| p.max(x.abs()));
                        assert!(
                            peak as f64 <= db_to_lin(-1.0) + 1e-6,
                            "ceiling overshoot: rate={rate}, release={release}, mod={release_mode}, tp={true_peak}, peak={peak}"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn true_peak_ceiling_holds_on_an_intersample_peak_signal() {
        let mut limiter = Limiter::new(48_000);
        limiter.set_param("ceiling", -1.0);
        limiter.set_param("lookahead", 5.0);
        limiter.set_param("release", 100.0);
        limiter.set_param("release_mode", 1.0);
        limiter.set_param("true_peak", 1.0);
        // 12 kHz at 45 degrees has 0.707 sample peaks but a 1.0 true peak.
        let mut signal = hot_sine(12_000.0, 1.0, std::f64::consts::FRAC_PI_4, 24_000);
        limiter.process(&mut signal, 48_000);
        let sample_peak = signal.iter().fold(0.0_f32, |p, x| p.max(x.abs()));
        let true_peak = measured_peak(&signal, 4, 32);
        assert!(
            true_peak <= db_to_lin(-1.0) + 1e-3,
            "4x true peak {true_peak} exceeds ceiling"
        );
        assert!(sample_peak as f64 <= true_peak + 1e-6);
    }

    #[test]
    fn short_lookahead_true_peak_protects_both_stream_edges_and_split_blocks() {
        for (case, rate) in [8_000, 44_100, 48_000, 96_000, 192_000]
            .into_iter()
            .enumerate()
        {
            for (factor, lookahead) in [0.0, 0.1, 1.0].into_iter().enumerate() {
                let mut limiter = Limiter::new(rate);
                limiter.prepare_block(16).unwrap();
                limiter.set_param("lookahead", lookahead);
                limiter.set_param("oversampling", factor as f64);
                limiter.set_param("link", [0.0, 50.0, 100.0][(case + factor) % 3]);
                limiter.set_param("release", 5.0);
                limiter.set_param("release_mode", ((case + factor) % 4) as f64);
                assert_eq!(limiter.get_param("lookahead"), Some(lookahead));
                let latency = limiter.latency_samples() as usize;
                assert!(latency >= TRUE_PEAK_MIN_DELAY);
                let mut input = vec![0.0; 146];
                input[..4].copy_from_slice(&[0.94, 0.0, 0.94, 0.0]);
                input[30..34].copy_from_slice(&[0.94, -0.94, 0.94, -0.94]);
                input[54..68].copy_from_slice(&[
                    -0.75, 0.24, -0.25, 0.73, 3.7, -1.7, 0.96, 0.82, 0.73, 0.31, -0.8, -1.6, -0.93,
                    0.8,
                ]);
                input[142..].copy_from_slice(&[0.94, -0.94, 0.94, -0.94]);
                let len = input.len();
                input.resize(len + latency * 2, 0.0);
                let mut partitioned = input.clone();
                limiter.process(&mut input, rate);
                assert!(input[..latency * 2].iter().all(|&value| value == 0.0));
                let output = &input[latency * 2..];
                assert!(output[len - 2] > 0.08 && output[len - 1] < -0.08);
                assert_output_true_peak(output, -0.3);

                limiter.reset();
                let operations = oc_test_support::operations(|| {
                    for block in partitioned.chunks_mut(32) {
                        limiter.process(block, rate);
                    }
                });
                assert_eq!(operations, 0);
                assert_eq!(partitioned, input, "rate {rate}, lookahead {lookahead}");
                let mut drained = [0.0; OUTPUT_PEAK_TAPS * 2];
                limiter.process(&mut drained, rate);
                assert_eq!(drained, [0.0; OUTPUT_PEAK_TAPS * 2]);
            }
        }
    }

    #[test]
    fn short_true_peak_parameter_updates_preserve_the_prepared_delay() {
        let rate = 48_000;
        let mut limiter = Limiter::new(rate);
        limiter.prepare_block(32).unwrap();
        limiter.set_param("true_peak", 0.0);
        limiter.set_param("lookahead", 0.0);
        assert_eq!(limiter.latency_samples(), 0);
        let mut signal = [0.05; (TRUE_PEAK_MIN_DELAY + 10) * 2];
        signal[20..].fill(0.0);
        let operations = oc_test_support::operations(|| {
            limiter.set_param("true_peak", 1.0);
            limiter.process(&mut signal[..10], rate);
            limiter.set_param("lookahead", 0.1);
            limiter.set_param("true_peak", 1.0);
            limiter.set_param("oversampling", 2.0);
            limiter.process(&mut signal[10..], rate);
        });
        assert_eq!(operations, 0);
        assert_eq!(limiter.latency_samples(), TRUE_PEAK_MIN_DELAY as u32);
        assert!(
            signal[..TRUE_PEAK_MIN_DELAY * 2]
                .iter()
                .all(|&value| value == 0.0)
        );
        assert_eq!(&signal[TRUE_PEAK_MIN_DELAY * 2..], &[0.05; 20]);
        limiter.set_param("lookahead", 10.0);
        assert_eq!(limiter.latency_samples(), 480);
        limiter.set_param("true_peak", 0.0);
        assert_eq!(limiter.latency_samples(), 480);
        limiter.set_param("lookahead", 0.0);
        assert_eq!(limiter.latency_samples(), 0);
    }

    #[test]
    fn reserved_lookahead_matches_the_aligned_static_setting() {
        let rate = 48_000;
        let input = program(1536, 1.8);
        for true_peak in [0.0, 1.0] {
            for lookahead in [0.0, 5.0, 20.0] {
                let render = |reserve| {
                    let mut limiter = Limiter::new(rate);
                    limiter.set_param("true_peak", true_peak);
                    if reserve {
                        limiter.prepare_parameter("lookahead");
                    }
                    limiter.set_param("lookahead", lookahead);
                    limiter.set_param("link", 37.0);
                    let latency = limiter.latency_samples() as usize * 2;
                    if reserve {
                        assert_eq!(latency, 960 * 2);
                    }
                    let mut output = input.clone();
                    output.resize(input.len() + latency, 0.0);
                    for block in output.chunks_mut(74) {
                        limiter.process(block, rate);
                    }
                    output.split_off(latency)
                };
                assert_eq!(render(true), render(false), "{true_peak}, {lookahead} ms");
            }
        }
    }

    #[test]
    fn reserved_lookahead_moves_the_attack_without_moving_audio() {
        let rate = 48_000;
        let mut limiter = Limiter::new(rate);
        limiter.set_param("true_peak", 0.0);
        limiter.set_param("ceiling", -6.0);
        limiter.prepare_parameter("lookahead");
        limiter.prepare_block(13).unwrap();
        let delay = limiter.latency_samples() as usize;
        assert_eq!(delay, 960);

        let mut input = vec![0.2; 512 * 2];
        input[256 * 2..258 * 2].fill(2.0);
        let render = |limiter: &mut Limiter, lookahead: f64| {
            let mut output = input.clone();
            output.resize(input.len() + delay * 2, 0.0);
            let allocations = oc_test_support::operations(|| {
                for (frame, stereo) in output.chunks_exact_mut(2).enumerate() {
                    // Turn around repeatedly so either end of a ramp must
                    // reuse the same pending audio and detector history.
                    let phase = (frame % 64).abs_diff(32) as f64 / 32.0;
                    limiter.set_param("lookahead", lookahead * phase);
                    limiter.process(stereo, rate);
                }
            });
            assert_eq!(allocations, 0);
            assert_eq!(limiter.latency_samples() as usize, delay);
            assert!(output[..delay * 2].iter().all(|&x| x == 0.0));
            output.split_off(delay * 2)
        };
        let immediate = render(&mut limiter, 0.0);
        limiter.reset();
        let automated = render(&mut limiter, 20.0);
        assert_eq!(&immediate[..256 * 2], &input[..256 * 2]);
        assert!(automated[..256 * 2].iter().any(|&x| x < 0.1));
        assert!(
            automated
                .iter()
                .all(|&x| x > 0.0 && f64::from(x) <= db_to_lin(-6.0) + 1e-6)
        );
        for frame in 256..258 {
            assert!(automated[frame * 2] > 0.4);
        }
    }

    #[test]
    fn reserved_lookahead_automation_keeps_the_true_peak_ceiling_at_eof() {
        let rate = 48_000;
        let mut limiter = Limiter::new(rate);
        limiter.prepare_parameter("lookahead");
        let delay = limiter.latency_samples() as usize;
        let mut input = program(1024, 1.8);
        input.extend([0.94, -0.94, 0.94, -0.94]);
        let len = input.len();
        input.resize(len + delay * 2, 0.0);
        let allocations = oc_test_support::operations(|| {
            for (index, stereo) in input.chunks_exact_mut(2).enumerate() {
                let phase = (index % 84).abs_diff(42) as f64;
                limiter.set_param("lookahead", 20.0 * phase / 42.0);
                limiter.process(stereo, rate);
            }
        });
        assert_eq!(allocations, 0);
        assert_eq!(limiter.latency_samples() as usize, delay);
        let output = &input[delay * 2..];
        assert_eq!(output.len(), len);
        assert!(output[len - 2] > 0.05 && output[len - 1] < -0.05);
        assert_output_true_peak(output, -0.3);
    }

    #[test]
    fn true_peak_detection_limits_intersample_overshoot_that_sample_peak_ignores() {
        let input = hot_sine(12_000.0, 1.0, std::f64::consts::FRAC_PI_4, 24_000);
        let mut sample_peak = input.clone();
        let mut limiter = Limiter::new(48_000);
        limiter.set_param("ceiling", -1.0);
        limiter.set_param("true_peak", 0.0);
        limiter.process(&mut sample_peak, 48_000);
        let sample_peak_overshoot = measured_peak(&sample_peak, 4, 32);
        assert!(
            sample_peak_overshoot > db_to_lin(-1.0),
            "sample-peak mode must leave the intersample overshoot audible"
        );

        let mut true_peak = input;
        let mut limiter = Limiter::new(48_000);
        limiter.set_param("ceiling", -1.0);
        limiter.set_param("true_peak", 1.0);
        limiter.process(&mut true_peak, 48_000);
        assert!(measured_peak(&true_peak, 4, 32) <= db_to_lin(-1.0) + 1e-3);
    }

    #[test]
    fn ceiling_accuracy_is_within_a_tenth_of_a_db() {
        for release_mode in [0.0, 1.0] {
            let mut limiter = Limiter::new(48_000);
            limiter.set_param("ceiling", -1.0);
            limiter.set_param("true_peak", 1.0);
            limiter.set_param("lookahead", 5.0);
            limiter.set_param("release_mode", release_mode);
            let mut signal = hot_sine(1_000.0, 1.0, 0.0, 48_000);
            limiter.process(&mut signal, 48_000);
            let peak_db = linear_to_db(measured_peak(&signal, 8, 32));
            assert!(
                (peak_db - -1.0).abs() <= 0.1,
                "release mode {release_mode}: ceiling accuracy {peak_db} dB"
            );
        }
    }

    #[test]
    fn gain_reduction_readout_matches_applied_attenuation() {
        let mut limiter = Limiter::new(48_000);
        limiter.set_param("ceiling", -6.0);
        limiter.set_param("true_peak", 1.0);
        let mut signal = hot_sine(1_000.0, 1.0, 0.0, 48_000);
        let input = measured_peak(&signal, 8, 32);
        limiter.process(&mut signal, 48_000);
        let output = measured_peak(&signal, 8, 32);
        let applied = linear_to_db(input) - linear_to_db(output);
        assert!(
            (limiter.gain_reduction_db() - applied).abs() <= 0.2,
            "reported GR {} vs applied {applied}",
            limiter.gain_reduction_db()
        );
    }

    #[test]
    fn gain_reduction_metering_reports_current_max_margin_and_distribution() {
        let mut limiter = Limiter::new(48_000);
        limiter.set_param("ceiling", -6.0);
        limiter.set_param("true_peak", 1.0);
        limiter.set_param("release", 100.0);
        let mut signal = hot_sine(1_000.0, 1.0, 0.0, 24_000);
        limiter.process(&mut signal, 48_000);

        let summary = limiter.gain_reduction_summary();
        assert!(limiter.gain_reduction_db() > 0.0);
        assert!((limiter.max_gain_reduction_db() - summary.max_db).abs() < 1e-9);
        assert!(summary.max_db > limiter.gain_reduction_db() - 1e-9);
        assert!((summary.mean_db - summary.p50_db).abs() < 1.5);
        assert!(summary.limited_fraction > 0.9);
        // The 1 kHz tone sits at its steady reduction: margin is tiny but the
        // detector never reports more than the ceiling input.
        let margin = limiter.ceiling_margin_db();
        assert!((margin + 6.0).abs() < 0.05, "margin {margin}");
        let peak_db = limiter.max_input_peak_dbfs();
        assert!((peak_db - 0.0).abs() < 0.05, "input peak {peak_db}");
    }

    #[test]
    fn lookahead_opens_the_attack_before_the_peak_reaches_the_output() {
        let mut limiter = Limiter::new(48_000);
        limiter.set_param("ceiling", -6.0);
        limiter.set_param("lookahead", 5.0);
        limiter.set_param("release_mode", 1.0);
        let latency = limiter.latency_samples() as usize;
        assert_eq!(latency, 240);

        let frames = 2048;
        let impulse_frame = 1000;
        let mut first_gr = None;
        let mut first_output = None;
        let mut out = Vec::with_capacity(frames);
        for frame in 0..frames {
            let mut buffer = [0.0_f32; 2];
            if frame == impulse_frame {
                buffer[0] = 1.0;
                buffer[1] = -1.0;
            }
            limiter.process(&mut buffer, 48_000);
            if first_gr.is_none() && limiter.gain_reduction_db() > 0.0 {
                first_gr = Some(frame);
            }
            if first_output.is_none() && buffer[0].abs() > 1e-9 {
                first_output = Some(frame);
            }
            out.extend_from_slice(&buffer);
        }
        assert_eq!(first_gr, Some(impulse_frame));
        assert_eq!(first_output, Some(impulse_frame + latency));
        assert_eq!(
            first_output.unwrap() - first_gr.unwrap(),
            latency,
            "attack must open one lookahead ahead of the output peak"
        );
        assert!(measured_peak(&out, 4, 32) <= db_to_lin(-6.0) + 1e-3);
    }

    #[test]
    fn signal_below_the_ceiling_passes_unchanged() {
        let input = hot_sine(997.0, 0.4, 0.3, 8192);
        for (true_peak, lookahead) in [(0.0, 0.0), (1.0, 0.0), (1.0, 5.0)] {
            let mut delayed = input.clone();
            let mut limiter = Limiter::new(48_000);
            limiter.set_param("true_peak", true_peak);
            limiter.set_param("lookahead", lookahead);
            limiter.process(&mut delayed, 48_000);
            let latency = limiter.latency_samples() as usize * 2;
            assert_eq!(&delayed[latency..], &input[..input.len() - latency]);
            assert!(delayed[..latency].iter().all(|sample| *sample == 0.0));
        }
    }

    #[test]
    fn release_is_monotonic_after_the_peak_ends() {
        for release_mode in [0.0, 1.0] {
            let mut limiter = Limiter::new(48_000);
            limiter.set_param("ceiling", -3.0);
            limiter.set_param("release", 60.0);
            limiter.set_param("release_mode", release_mode);
            let mut burst = hot_sine(1_000.0, 1.0, 0.0, 4800);
            limiter.process(&mut burst, 48_000);
            let mut silence = vec![0.0_f32; 48_000];
            let mut previous = limiter.gain_reduction_db();
            assert!(previous > 0.0);
            for frame in silence.chunks_exact_mut(2) {
                limiter.process(frame, 48_000);
                let gr = limiter.gain_reduction_db();
                assert!(
                    gr <= previous + 1e-9,
                    "release mode {release_mode} rose from {previous} to {gr}"
                );
                previous = gr;
            }
            assert!(previous < 0.01, "tail did not settle: {previous} dB");
        }
    }

    /// Frames for the envelope to fall from 6 dB to 1 dB after a burst.
    fn release_tail_frames(limiter: &mut Limiter, amplitude: f64) -> usize {
        let mut burst = hot_sine(1_000.0, amplitude, 0.0, 9600);
        limiter.process(&mut burst, 48_000);
        let mut frames = 0;
        let mut start = None;
        while frames < 96_000 {
            let mut buffer = [0.0_f32; 2];
            limiter.process(&mut buffer, 48_000);
            let gr = limiter.gain_reduction_db();
            if start.is_none() && gr <= 6.0 {
                start = Some(frames);
            }
            if let Some(start) = start
                && gr <= 1.0
            {
                return frames - start;
            }
            frames += 1;
        }
        frames
    }

    #[test]
    fn auto_release_tail_depends_on_the_program_but_fast_does_not() {
        let fast_shallow = {
            let mut limiter = Limiter::new(48_000);
            limiter.set_param("ceiling", -3.0);
            limiter.set_param("release", 60.0);
            limiter.set_param("release_mode", 0.0);
            release_tail_frames(&mut limiter, 1.78)
        };
        let fast_deep = {
            let mut limiter = Limiter::new(48_000);
            limiter.set_param("ceiling", -3.0);
            limiter.set_param("release", 60.0);
            limiter.set_param("release_mode", 0.0);
            release_tail_frames(&mut limiter, 7.08)
        };
        let auto_shallow = {
            let mut limiter = Limiter::new(48_000);
            limiter.set_param("ceiling", -3.0);
            limiter.set_param("release", 60.0);
            limiter.set_param("release_mode", 1.0);
            release_tail_frames(&mut limiter, 1.78)
        };
        let auto_deep = {
            let mut limiter = Limiter::new(48_000);
            limiter.set_param("ceiling", -3.0);
            limiter.set_param("release", 60.0);
            limiter.set_param("release_mode", 1.0);
            release_tail_frames(&mut limiter, 7.08)
        };
        assert!(
            fast_deep.abs_diff(fast_shallow) <= fast_shallow / 20,
            "fast release should ignore program depth: {fast_shallow} vs {fast_deep}"
        );
        assert!(
            auto_deep > auto_shallow * 12 / 10,
            "auto release tail must grow with depth: {auto_shallow} vs {auto_deep}"
        );
        println!(
            "release tail 6->1 dB in ms: fast {:.1} (shallow) / {:.1} (deep), auto {:.1} (shallow) / {:.1} (deep)",
            fast_shallow as f64 / 48.0,
            fast_deep as f64 / 48.0,
            auto_shallow as f64 / 48.0,
            auto_deep as f64 / 48.0
        );
    }

    #[test]
    fn steady_tone_limit_does_not_pump() {
        let mut limiter = Limiter::new(48_000);
        limiter.set_param("ceiling", -3.0);
        limiter.set_param("release", 50.0);
        limiter.set_param("release_mode", 1.0);
        let mut tone = hot_sine(1_000.0, 1.0, 0.0, 96_000);
        limiter.process(&mut tone, 48_000);
        // Skip the attack and the program-memory ramp-in, then measure ripple.
        let settled: Vec<f64> = tone
            .chunks_exact(2)
            .skip(12_000)
            .collect::<Vec<_>>()
            .chunks(480)
            .map(|block| {
                let power =
                    block.iter().map(|frame| frame[0] * frame[0]).sum::<f32>() / block.len() as f32;
                linear_to_db((power.sqrt() as f64).max(1e-12))
            })
            .collect();
        let first = settled[0];
        let ripple = settled
            .iter()
            .fold(0.0_f64, |ripple, level| ripple.max((level - first).abs()));
        assert!(ripple < 0.01, "steady-tone pumping ripple {ripple} dB");
    }

    #[test]
    fn partition_and_reset_are_exact() {
        let input: Vec<f32> = (0..4096).map(|i| (i as f32 * 0.17).sin() * 3.0).collect();
        let mut whole = input.clone();
        let mut limiter = Limiter::new(48_000);
        limiter.process(&mut whole, 48_000);
        limiter.reset();
        let mut partitioned = input;
        for block in partitioned.chunks_mut(34) {
            limiter.process(block, 48_000);
        }
        assert_eq!(whole, partitioned);
    }

    fn program(frames: usize, amplitude: f64) -> Vec<f32> {
        (0..frames)
            .flat_map(|i| {
                let t = i as f64 / 48_000.0;
                let left = (2.0 * std::f64::consts::PI * 997.0 * t).sin() * amplitude;
                let right = (2.0 * std::f64::consts::PI * 997.0 * t + 0.4).sin() * amplitude * 0.9;
                [left as f32, right as f32]
            })
            .collect()
    }

    fn faded_sine(frequency: f64, amplitude: f64, phase: f64, frames: usize) -> Vec<f32> {
        let fade = 4_800;
        (0..frames)
            .flat_map(|i| {
                let t = i as f64 / 48_000.0;
                let window = if i < fade {
                    0.5 - 0.5 * (std::f64::consts::PI * i as f64 / fade as f64).cos()
                } else if i + fade > frames {
                    0.5 - 0.5 * (std::f64::consts::PI * (frames - 1 - i) as f64 / fade as f64).cos()
                } else {
                    1.0
                };
                let sample =
                    (2.0 * std::f64::consts::PI * frequency * t + phase).sin() * amplitude * window;
                [sample as f32, sample as f32]
            })
            .collect()
    }

    fn bass_note(frames: usize) -> Vec<f32> {
        (0..frames)
            .flat_map(|i| {
                let t = i as f64 / 48_000.0;
                let sample = 2.0 * (2.0 * std::f64::consts::PI * 55.0 * t).sin()
                    + 0.4 * (2.0 * std::f64::consts::PI * 110.0 * t).sin();
                [sample as f32, (sample * 0.95) as f32]
            })
            .collect()
    }

    fn dense_mix(frames: usize) -> Vec<f32> {
        let mut state = 0x51ed_2f13u32;
        (0..frames)
            .flat_map(|i| {
                let mut noise = || {
                    state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                    (state >> 8) as f64 / 8_388_608.0 - 1.0
                };
                let t = i as f64 / 48_000.0;
                let beat = t % 0.5;
                let kick = if beat < 0.12 {
                    let sweep = 55.0 + 90.0 * (-beat / 0.02).exp();
                    (2.0 * std::f64::consts::PI * sweep * t).sin() * (-beat / 0.05).exp() * 1.6
                } else {
                    0.0
                };
                let snare_phase = t % 1.0;
                let snare = if snare_phase < 0.15 {
                    noise() * (-snare_phase / 0.04).exp() * 0.9
                } else {
                    0.0
                };
                let bass = 0.7 * (2.0 * std::f64::consts::PI * 82.4 * t).sin()
                    + 0.3 * (2.0 * std::f64::consts::PI * 164.8 * t).sin();
                let chord = 0.3 * (2.0 * std::f64::consts::PI * 261.6 * t).sin()
                    + 0.25 * (2.0 * std::f64::consts::PI * 329.6 * t).sin()
                    + 0.2 * (2.0 * std::f64::consts::PI * 392.0 * t).sin();
                let tail = if t > 3.75 {
                    0.6 * (2.0 * std::f64::consts::PI * 196.0 * t).sin()
                } else {
                    0.0
                };
                let left = kick + snare + bass + chord + tail + 0.12 * noise();
                let right = kick * 0.9 + snare + bass * 0.95 + chord * 1.05 + tail + 0.12 * noise();
                [left as f32, right as f32]
            })
            .collect()
    }

    fn style_limiter(release_mode: f64) -> Limiter {
        let mut limiter = Limiter::new(48_000);
        limiter.set_param("release_mode", release_mode);
        limiter
    }

    fn release_time_to_63_ms(mut limiter: Limiter, programme: &[f32]) -> f64 {
        let mut buffer = programme.to_vec();
        limiter.process(&mut buffer, 48_000);
        let initial = limiter.gain_reduction_db();
        assert!(initial > 0.0, "programme must engage the limiter");
        let target = initial * 0.37;
        for frame in 0..48_000 * 15 {
            let mut block = [0.0_f32; 2];
            limiter.process(&mut block, 48_000);
            if limiter.gain_reduction_db() <= target {
                return frame as f64 / 48.0;
            }
        }
        f64::NAN
    }

    fn gain_modulation_db(mut limiter: Limiter, programme: &[f32], skip_frames: usize) -> f64 {
        let mut values = Vec::new();
        for (index, frame) in programme.chunks_exact(2).enumerate() {
            let mut block = [frame[0], frame[1]];
            limiter.process(&mut block, 48_000);
            if index >= skip_frames {
                values.push(limiter.gain_reduction_db());
            }
        }
        let mean = values.iter().sum::<f64>() / values.len() as f64;
        (values
            .iter()
            .map(|value| (value - mean) * (value - mean))
            .sum::<f64>()
            / values.len() as f64)
            .sqrt()
    }

    #[test]
    fn default_lookahead_holds_output_ceiling_during_gain_changes() {
        let mut input = program(4096, 1.9);
        input.extend(program(512, 0.05));
        input.extend([-0.94, 0.78, -0.94, 0.78]);
        let mut limiter = Limiter::new(48_000);
        assert_eq!(limiter.get_param("oversampling"), Some(0.0));
        let latency = limiter.latency_samples() as usize;
        assert_eq!(latency, 240);
        let length = input.len();
        input.resize(length + latency * 2, 0.0);
        limiter.process(&mut input, 48_000);
        let output = &input[latency * 2..];
        assert_eq!(output.len(), length);
        assert_output_true_peak(output, -0.3);
    }

    #[test]
    fn oversampling_is_a_parameter() {
        let mut limiter = Limiter::new(48_000);
        assert_eq!(limiter.oversampler.phases(), 4);
        limiter.set_param("oversampling", 1.0);
        assert_eq!(limiter.get_param("oversampling"), Some(1.0));
        assert_eq!(limiter.oversampler.phases(), 8);
        limiter.set_param("oversampling", 2.0);
        assert_eq!(limiter.oversampler.phases(), 16);
        limiter.set_param("oversampling", 9.0);
        assert_eq!(limiter.get_param("oversampling"), Some(2.0));
        limiter.set_param("oversampling", 0.0);
        assert_eq!(limiter.oversampler.phases(), 4);
    }

    #[test]
    fn oversampling_switches_and_reset_are_heap_free() {
        let mut limiter = Limiter::new(48_000);
        let operations = oc_test_support::operations(|| {
            for enabled in [1.0, 0.0, 1.0] {
                limiter.set_param("true_peak", enabled);
                for index in [1.0, 2.0, 0.0, 0.0, 2.0, 1.0] {
                    limiter.set_param("oversampling", index);
                    let mut frame = [1.8, -0.4];
                    limiter.process(&mut frame, 48_000);
                    std::hint::black_box(frame);
                }
                limiter.reset();
            }
        });
        assert_eq!(operations, 0);
    }

    #[test]
    fn oversampling_changes_match_fresh_detectors_and_repeated_writes_keep_history() {
        for rate in [44_100, 48_000, 96_000] {
            let mut actual = Limiter::new(rate);
            let mut reference = Limiter::new(rate);
            for limiter in [&mut actual, &mut reference] {
                limiter.set_param("lookahead", 1.0);
                limiter.set_param("link", 41.0);
            }
            for (block, (setting, phases)) in [
                (0.0, 4),
                (0.49, 4),
                (0.5, 8),
                (1.49, 8),
                (1.5, 16),
                (9.0, 16),
                (1.0, 8),
                (-1.0, 4),
                (2.0, 16),
                (0.0, 4),
            ]
            .into_iter()
            .enumerate()
            {
                actual.set_param("oversampling", setting);
                if phases != reference.oversampler.phases() {
                    reference.oversampler = TruePeakDetector::with_phases(phases);
                }
                assert_eq!(actual.oversampler.phases(), phases);
                assert_eq!(actual.oversampler.position, reference.oversampler.position);
                assert_eq!(actual.oversampler.history, reference.oversampler.history);
                let mut output: [f32; 82] = std::array::from_fn(|i| {
                    let t = (block * 82 + i) as f32;
                    (t * 0.74).sin() * if i % 2 == 0 { 1.65 } else { 1.1 }
                });
                let mut expected = output;
                actual.process(&mut output, rate);
                reference.process(&mut expected, rate);
                assert_eq!(output.map(f32::to_bits), expected.map(f32::to_bits));
                assert_eq!(
                    actual.gain_reduction_summary(),
                    reference.gain_reduction_summary()
                );
                assert_eq!(
                    actual.input_peak_dbfs().to_bits(),
                    reference.input_peak_dbfs().to_bits()
                );
            }
        }
    }

    #[test]
    fn true_peak_tables_match_the_generated_filter_for_every_phase_count() {
        for phases in (0..=TRUE_PEAK_MAX_PHASES).chain([usize::MAX]) {
            let detector = TruePeakDetector::with_phases(phases);
            let fresh = true_peak_coefficients_for(phases);
            assert_eq!(detector.phases(), phases.clamp(1, TRUE_PEAK_MAX_PHASES));
            assert!(
                detector
                    .coeffs
                    .iter()
                    .map(|c| c.to_bits())
                    .eq(fresh.iter().map(|c| c.to_bits()))
            );
        }
    }

    #[test]
    fn stereo_phase_sums_match_the_scalar_detector_across_wrap_and_reset() {
        for phases in 1..=TRUE_PEAK_MAX_PHASES {
            let mut detector = TruePeakDetector::with_phases(phases);
            let coefficients = true_peak_coefficients_for(phases);
            for pass in 0..2 {
                detector.reset();
                let mut history = [[0.0; 2]; TRUE_PEAK_TAPS];
                for n in 0..3 * TRUE_PEAK_TAPS {
                    let t = (n + pass) as f64;
                    let input = [(t * 0.41).sin(), (t * 1.73).cos()];
                    history.rotate_right(1);
                    history[0] = input;
                    let mut expected = input.map(f64::abs);
                    for phase in 0..phases {
                        for ch in 0..2 {
                            let mut sum = 0.;
                            for (tap, frame) in history.iter().enumerate() {
                                sum += frame[ch] * coefficients[tap * phases + phase];
                            }
                            expected[ch] = expected[ch].max(sum.abs());
                        }
                    }
                    assert_eq!(
                        detector.peak_stereo_f64(input[0], input[1]),
                        (expected[0], expected[1])
                    );
                }
            }
        }
    }

    #[test]
    fn quiet_output_guard_preserves_delay_gain_and_release_across_ring_wraps() {
        let mut guard = OutputPeakGuard::new(48_000);
        let mut inputs = Vec::new();
        let mut gains = Vec::new();
        for pass in 0..2 {
            guard.clear();
            inputs.clear();
            gains.clear();
            let mut envelope = 0.0_f64;
            for n in 0..3 * OUTPUT_PEAK_TAPS {
                let angle = (n + pass) as f64 * 0.26;
                let input = [angle.sin() * 0.02, angle.cos() * 0.03];
                let program_gains = [0.85 + angle.sin() * 0.04, 0.95 + angle.cos() * 0.03];
                inputs.push(input);
                gains.push(program_gains);

                let first = n.saturating_sub(OUTPUT_PEAK_DELAY);
                let peak = inputs[first..=n]
                    .iter()
                    .flatten()
                    .map(|sample| sample.abs())
                    .fold(0.0, f64::max);
                let release = guard.release_coeff;
                envelope = peak.max(release * envelope + (1.0 - release) * peak);
                let (frame, applied) = guard.limit(input, program_gains, 0.8, 1.0);
                let (expected, previous_gain) = n
                    .checked_sub(OUTPUT_PEAK_DELAY)
                    .map_or(([0.0; 2], [1.0; 2]), |index| (inputs[index], gains[index]));
                assert_eq!(frame.map(f64::to_bits), expected.map(f64::to_bits));
                assert_eq!(
                    applied.to_bits(),
                    previous_gain[0].min(previous_gain[1]).to_bits()
                );
                assert_eq!(guard.linked.envelope.to_bits(), envelope.to_bits());
            }
        }
    }

    #[test]
    fn oversampling_improves_the_intersample_peak_estimate() {
        // 12 kHz at 45 degrees: sample peaks 0.707, true peak 1.0, and the
        // true peak falls between the 4x grid points.
        let input = faded_sine(12_000.0, 1.0, std::f64::consts::FRAC_PI_4, 96_000);
        let mut errors = Vec::new();
        for (label, phases) in [("4x", 4), ("8x", 8), ("16x", 16)] {
            let mut detector = TruePeakDetector::with_phases(phases);
            let mut peak = 0.0_f64;
            for frame in input.chunks_exact(2) {
                peak = peak.max(detector.peak(frame[0], frame[1]));
            }
            let error_db = linear_to_db(peak);
            println!("{label} true-peak error {error_db:+.4} dB");
            errors.push(error_db);
        }
        assert!(
            errors[0] < -0.1,
            "the 4x grid must miss this peak: {} dB",
            errors[0]
        );
        assert!(errors[1].abs() <= errors[0].abs());
        assert!(errors[2].abs() <= errors[1].abs());
    }

    #[test]
    fn release_styles_measure_distinctly() {
        let bass = bass_note(120_000);
        let mix = dense_mix(192_000);
        let mut rows = Vec::new();
        for (label, mode) in [
            ("fast", 0.0),
            ("auto", 1.0),
            ("punch", 2.0),
            ("sustain", 3.0),
        ] {
            let bass_release = release_time_to_63_ms(style_limiter(mode), &bass);
            let bass_modulation = gain_modulation_db(style_limiter(mode), &bass, 24_000);
            let mix_release = release_time_to_63_ms(style_limiter(mode), &mix);
            let mix_modulation = gain_modulation_db(style_limiter(mode), &mix, 24_000);
            println!(
                "{label:8} bass t63 {bass_release:7.1} ms mod {bass_modulation:.3} dB | \
                 mix t63 {mix_release:7.1} ms mod {mix_modulation:.3} dB"
            );
            rows.push((
                label,
                bass_release,
                bass_modulation,
                mix_release,
                mix_modulation,
            ));
        }
        let fast = rows[0];
        let auto = rows[1];
        let punch = rows[2];
        let sustain = rows[3];
        assert!(fast.3 < punch.3, "fast must release faster than punch");
        assert!(
            punch.3 < auto.3 * 0.95,
            "punch must release faster than auto"
        );
        assert!(
            sustain.3 > auto.3 * 1.05,
            "sustain must release slower than auto"
        );
        for row in &rows {
            assert!(row.1.is_finite() && row.1 > 0.0);
            assert!(row.3.is_finite() && row.3 > 0.0);
            assert!(row.2 < 0.05, "steady bass note must not pump: {row:?}");
            assert!(row.4 > 0.01, "dense mix must modulate the gain: {row:?}");
        }
    }

    #[test]
    #[ignore]
    fn oversampling_cost_report() {
        let frames = 48_000 * 5;
        let input = program(frames, 1.9);
        for (label, index) in [("4x", 0.0), ("8x", 1.0), ("16x", 2.0)] {
            let mut best = f64::INFINITY;
            for _ in 0..3 {
                let mut buffer = input.clone();
                let mut limiter = Limiter::new(48_000);
                limiter.set_param("oversampling", index);
                let start = std::time::Instant::now();
                limiter.process(&mut buffer, 48_000);
                best = best.min(start.elapsed().as_secs_f64());
            }
            let ns_per_frame = best * 1.0e9 / frames as f64;
            println!(
                "{label:4} {ns_per_frame:8.1} ns/frame  {:.1}x realtime",
                (frames as f64 / 48_000.0) / best
            );
        }
    }

    #[test]
    fn two_instances_are_bit_identical() {
        let input: Vec<f32> = (0..48_000)
            .flat_map(|i| {
                let t = i as f64 / 48_000.0;
                let sample = (2.0 * std::f64::consts::PI * 220.0 * t).sin()
                    + 0.4 * (2.0 * std::f64::consts::PI * 3_100.0 * t).sin();
                [sample as f32, (sample * 0.9) as f32]
            })
            .collect();
        let mut first = input.clone();
        let mut second = input;
        let mut a = Limiter::new(48_000);
        let mut b = Limiter::new(48_000);
        a.process(&mut first, 48_000);
        b.process(&mut second, 48_000);
        assert_eq!(first, second);
        assert_eq!(a.gain_reduction_summary(), b.gain_reduction_summary());
    }

    #[test]
    fn link_is_a_parameter_clamped_to_its_range() {
        let mut limiter = Limiter::new(48_000);
        assert_eq!(limiter.get_param("link"), Some(100.0));
        limiter.set_param("link", 40.0);
        assert_eq!(limiter.get_param("link"), Some(40.0));
        limiter.set_param("link", -5.0);
        assert_eq!(limiter.get_param("link"), Some(0.0));
        limiter.set_param("link", 250.0);
        assert_eq!(limiter.get_param("link"), Some(100.0));
    }

    fn burst_limiter(link: f64) -> Limiter {
        let mut limiter = Limiter::new(48_000);
        limiter.set_param("ceiling", -1.0);
        limiter.set_param("release", 200.0);
        limiter.set_param("link", link);
        limiter
    }

    fn assert_ceiling_holds(signal: &[f32]) {
        for channel in 0..2 {
            let peak = measured_channel_peak(signal, channel, 4, 32);
            assert!(
                peak <= db_to_lin(-1.0) + 1e-3,
                "channel {channel} true peak {peak} exceeds the ceiling"
            );
        }
    }

    #[test]
    fn full_link_ducks_both_channels_equally() {
        let input = panned_burst(48_000);
        let mut signal = input.clone();
        burst_limiter(100.0).process(&mut signal, 48_000);
        let left = channel_gain_reduction_db(&input, &signal, 0);
        let right = channel_gain_reduction_db(&input, &signal, 1);
        println!("link 100 %: left {left:.3} dB, right {right:.3} dB");
        assert!(left > 6.0, "left channel must be limited: {left} dB");
        assert!(
            (left - right).abs() <= 0.1,
            "link 100 %: left {left} dB, right {right} dB"
        );
        assert_ceiling_holds(&signal);
    }

    #[test]
    fn zero_link_limits_each_channel_on_its_own_level() {
        let input = panned_burst(48_000);
        let mut signal = input.clone();
        burst_limiter(0.0).process(&mut signal, 48_000);
        let left = channel_gain_reduction_db(&input, &signal, 0);
        let right = channel_gain_reduction_db(&input, &signal, 1);
        println!("link 0 %: left {left:.3} dB, right {right:.3} dB");
        assert!(left > 6.0, "left channel must still be limited: {left} dB");
        assert!(
            right.abs() <= 0.01,
            "link 0 %: right channel moved by {right} dB"
        );
        assert_ceiling_holds(&signal);
    }

    #[test]
    fn partial_link_blends_the_two_detectors() {
        let input = panned_burst(48_000);
        let mut linked = input.clone();
        burst_limiter(100.0).process(&mut linked, 48_000);
        let linked_left = channel_gain_reduction_db(&input, &linked, 0);
        let linked_right = channel_gain_reduction_db(&input, &linked, 1);

        let mut half = input.clone();
        burst_limiter(50.0).process(&mut half, 48_000);
        let left = channel_gain_reduction_db(&input, &half, 0);
        let right = channel_gain_reduction_db(&input, &half, 1);

        // The left channel's own detector equals the linked one.
        assert!(
            (left - linked_left).abs() <= 0.1,
            "left {left} vs {linked_left}"
        );
        // The right channel blends the linked gain with unity in amplitude.
        let blend = 0.5 * 10.0_f64.powf(-linked_right / 20.0) + 0.5;
        let predicted = -20.0 * blend.log10();
        println!("link 50 %: left {left:.3} dB, right {right:.3} dB (predicted {predicted:.3})");
        assert!(
            (right - predicted).abs() <= 0.1,
            "link 50 %: right {right} dB, predicted {predicted} dB"
        );
        assert!(right > 0.01 && right < linked_right - 0.5);
        assert_ceiling_holds(&half);
    }

    #[test]
    fn automating_partial_link_preserves_channel_detector_state() {
        let mut limiter = burst_limiter(60.0);
        let mut audio = vec![0.0f32; 4_800 * 2];
        for frame in audio.chunks_exact_mut(2) {
            frame[0] = 2.0;
            frame[1] = 0.0;
        }
        // Drive the limiter well into gain reduction on L, then step link from
        // 60% to 40% mid-signal; the ceiling must hold on the very next sample.
        limiter.process(&mut audio[..2_400 * 2], 48_000);
        limiter.set_param("link", 40.0);
        limiter.process(&mut audio[2_400 * 2..], 48_000);
        let ceiling = db_to_lin(-1.0) + 1e-3;
        for (idx, frame) in audio[2_400 * 2..].chunks_exact(2).enumerate() {
            assert!(
                f64::from(frame[0]).abs() <= ceiling,
                "link automation overshoot at +{idx}: {}",
                frame[0]
            );
        }
    }
}
