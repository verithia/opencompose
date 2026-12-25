//! Schroeder-Moorer reverb — 8 parallel comb filters + 4 series allpass.
//!
//! The long-form controls (modulation, early/late, cuts, width) are additive:
//! their defaults leave the original Schroeder-Moorer signal path untouched.

use super::AudioEffect;
use super::audition::{RESIDUAL, settling_steps};
use super::biquad::{BiquadFilter, FilterType};

const NUM_COMBS: usize = 8;
const NUM_ALLPASS: usize = 4;

// Delay lengths in samples at 44100 Hz (prime-ish for minimal coloration)
const COMB_LENGTHS: [usize; NUM_COMBS] = [1557, 1617, 1491, 1422, 1277, 1356, 1188, 1116];
const ALLPASS_LENGTHS: [usize; NUM_ALLPASS] = [225, 556, 441, 341];

const MAX_PREDELAY_MS: f64 = 300.0;
const MODULATION_RATE_HZ: f64 = 0.35;
const MODULATION_MAX_SECONDS: f64 = 0.002;
/// A 0.35 Hz LFO does not need per-sample offsets.
const MODULATION_CONTROL_SAMPLES: u32 = 32;
const EARLY_MAX_SECONDS: f64 = 0.05;
const EARLY_LEFT: [(f64, f32); 4] = [(0.007, 0.50), (0.013, 0.35), (0.019, 0.25), (0.029, 0.15)];
const EARLY_RIGHT: [(f64, f32); 4] = [(0.009, 0.45), (0.015, 0.32), (0.021, 0.23), (0.031, 0.14)];

#[test]
fn typed_decay_uses_each_comb_delay_not_clamped_feedback() {
    for sample_rate in [44100, 48000, 96000] {
        let mut reverb = Reverb::new(sample_rate);
        for seconds in [0.8, 2.4] {
            reverb.set_decay_seconds(seconds);
            for comb in reverb.combs_l.iter().chain(reverb.combs_r.iter()) {
                let loops = seconds * sample_rate as f64 / comb.delay as f64;
                assert!(((comb.feedback as f64).powf(loops) - 0.001).abs() < 0.000001);
            }
        }
    }
}

/// A Schroeder-Moorer reverb with eight combs and four allpasses.
pub struct Reverb {
    combs_l: [CombFilter; NUM_COMBS],
    combs_r: [CombFilter; NUM_COMBS],
    allpass_l: [AllpassFilter; NUM_ALLPASS],
    allpass_r: [AllpassFilter; NUM_ALLPASS],
    decay: f64,
    decay_seconds: Option<f64>,
    damping: f64,
    mix: f64,
    modulation: f64,
    early_late: f64,
    stereo_width: f64,
    low_cut_hz: f64,
    high_cut_hz: f64,
    low_cut: [BiquadFilter; 2],
    high_cut: [BiquadFilter; 2],
    lfo_phase: f64,
    lfo_offsets: [f64; NUM_COMBS],
    lfo_countdown: u32,
    predelay_samples: usize,
    predelay_buf_l: Vec<f32>,
    predelay_buf_r: Vec<f32>,
    predelay_pos: usize,
    early_buf_l: Vec<f32>,
    early_buf_r: Vec<f32>,
    early_pos: usize,
    sample_rate: u32,
    decay_automated: bool,
    modulation_automated: bool,
    predelay_automated: bool,
    mix_automated: bool,
}

impl Reverb {
    /// Prepare the processor at the given sample rate.
    pub fn new(sample_rate: u32) -> Self {
        let sample_rate = sample_rate.max(1);
        let scale = sample_rate as f64 / 44100.0;
        let decay = 0.8;
        let damping = 0.3;

        let modulation_guard = (MODULATION_MAX_SECONDS * f64::from(sample_rate)).ceil() as usize;
        let make_combs = |offset: usize| -> [CombFilter; NUM_COMBS] {
            std::array::from_fn(|i| {
                let len = ((COMB_LENGTHS[i] + offset * 23) as f64 * scale) as usize;
                CombFilter::new(len, modulation_guard, decay, damping)
            })
        };

        let make_allpass = |offset: usize| -> [AllpassFilter; NUM_ALLPASS] {
            std::array::from_fn(|i| {
                let len = ((ALLPASS_LENGTHS[i] + offset * 7) as f64 * scale) as usize;
                AllpassFilter::new(len, 0.5)
            })
        };

        let predelay_max = ((MAX_PREDELAY_MS * 0.001 * sample_rate as f64) as usize).max(1);
        let early_max = ((sample_rate as f64 * EARLY_MAX_SECONDS) as usize).max(1);
        Self {
            combs_l: make_combs(0),
            combs_r: make_combs(1),
            allpass_l: make_allpass(0),
            allpass_r: make_allpass(1),
            decay,
            decay_seconds: None,
            damping,
            mix: 0.3,
            modulation: 0.0,
            early_late: 0.0,
            stereo_width: 1.0,
            low_cut_hz: 20.0,
            high_cut_hz: 20_000.0,
            low_cut: [
                BiquadFilter::new(FilterType::HighPass, 20.0, 0.707, 0.0, sample_rate),
                BiquadFilter::new(FilterType::HighPass, 20.0, 0.707, 0.0, sample_rate),
            ],
            high_cut: [
                BiquadFilter::new(FilterType::LowPass, 20_000.0, 0.707, 0.0, sample_rate),
                BiquadFilter::new(FilterType::LowPass, 20_000.0, 0.707, 0.0, sample_rate),
            ],
            lfo_phase: 0.0,
            lfo_offsets: [0.0; NUM_COMBS],
            lfo_countdown: 0,
            predelay_samples: 0,
            predelay_buf_l: vec![0.0; predelay_max],
            predelay_buf_r: vec![0.0; predelay_max],
            predelay_pos: 0,
            early_buf_l: vec![0.0; early_max],
            early_buf_r: vec![0.0; early_max],
            early_pos: 0,
            sample_rate,
            decay_automated: false,
            modulation_automated: false,
            predelay_automated: false,
            mix_automated: false,
        }
    }

    /// Low-frequency T60. For a comb with delay D, g^(T60/D)=0.001.
    /// Damping intentionally shortens high-frequency decay; this is not a
    /// promise of one broadband measured RT60 for the entire reverb network.
    pub fn set_decay_seconds(&mut self, seconds: f64) {
        if !seconds.is_finite() || seconds <= 0.0 {
            return;
        }
        self.decay_seconds = Some(seconds);
        for comb in self.combs_l.iter_mut().chain(self.combs_r.iter_mut()) {
            let delay_seconds = comb.delay as f64 / self.sample_rate as f64;
            comb.feedback = 10.0_f64.powf(-3.0 * delay_seconds / seconds) as f32;
        }
    }

    fn update_cuts(&mut self) {
        for filter in &mut self.low_cut {
            filter.set_params(self.low_cut_hz, 0.707, 0.0);
        }
        for filter in &mut self.high_cut {
            filter.set_params(self.high_cut_hz, 0.707, 0.0);
        }
    }

    /// Low-frequency T60 the current decay setting produces, in seconds.
    ///
    /// [`Self::set_decay_seconds`] states it directly; the legacy feedback
    /// parameter only fixes the per-comb loop gain, so the time follows from
    /// the longest comb delay with `g^(T60/D) = 0.001`.
    fn tail_seconds(&self) -> f64 {
        if let Some(seconds) = self.decay_seconds {
            return seconds;
        }
        let feedback = self.decay;
        if !(feedback > 0.0 && feedback < 1.0) {
            return 0.0;
        }
        let longest = self
            .combs_l
            .iter()
            .chain(self.combs_r.iter())
            .map(|comb| comb.delay)
            .max()
            .unwrap_or(0);
        let delay_seconds = longest as f64 / f64::from(self.sample_rate.max(1));
        delay_seconds * 0.001_f64.ln() / feedback.ln()
    }
}

fn advance(position: usize, len: usize) -> usize {
    if position + 1 == len { 0 } else { position + 1 }
}

fn delayed_position(position: usize, delay: usize, len: usize) -> usize {
    if position >= delay {
        position - delay
    } else {
        position + len - delay
    }
}

fn early_taps(buffer: &[f32], position: usize, taps: &[(usize, f32); 4]) -> f32 {
    let len = buffer.len();
    let mut sum = 0.0f32;
    for &(delay, gain) in taps {
        let read = delayed_position(position, delay, len);
        sum += buffer[read] * gain;
    }
    sum
}

impl AudioEffect for Reverb {
    fn audition_history(&self) -> Option<u64> {
        self.audition_history_parts()
            .map(oc_audio::AuditionHistory::total_frames)
    }

    fn audition_history_parts(&self) -> Option<oc_audio::AuditionHistory> {
        if self.decay_automated
            || self.predelay_automated
            || self.mix_automated
            || self.modulation_automated
        {
            return None;
        }
        if self.mix == 0.0 {
            return Some(oc_audio::AuditionHistory {
                signal_frames: 0,
                feedback_frames: 0,
                gain_frames: 0,
            });
        }
        let rate = f64::from(self.sample_rate);
        let early = if self.early_late > 0.0 {
            EARLY_LEFT
                .into_iter()
                .chain(EARLY_RIGHT)
                .map(|(seconds, _)| (seconds * rate) as u64)
                .max()
                .unwrap_or(0)
        } else {
            0
        };
        let mut first_tap = early;
        let mut late = 0;
        if self.early_late < 1.0 {
            let excursion = (self.modulation * MODULATION_MAX_SECONDS * rate).ceil() as u64;
            for comb in self.combs_l.iter().chain(&self.combs_r) {
                let tap = comb.delay as u64 + excursion;
                first_tap = first_tap.max(tap);
                let damping = f64::from(comb.damping);
                let feedback = f64::from(comb.feedback);
                let history = if damping == 1.0 || feedback == 0.0 {
                    // With fully closed damping the zero-initialized state
                    // cannot send signal back around the comb.
                    tap
                } else {
                    let repeats = settling_steps(feedback, RESIDUAL)?;
                    let filter = settling_steps(damping, RESIDUAL)?;
                    tap.saturating_add(repeats.saturating_mul(tap + filter))
                };
                late = late.max(history);
            }
            let cascade =
                |filters: &[AllpassFilter]| {
                    filters.iter().try_fold(0_u64, |total, filter| {
                        let repeats = settling_steps(f64::from(filter.feedback), RESIDUAL)?;
                        Some(total.saturating_add(
                            (filter.buffer.len() as u64).saturating_mul(1 + repeats),
                        ))
                    })
                };
            let diffusion = cascade(&self.allpass_l)?.max(cascade(&self.allpass_r)?);
            late = late.saturating_add(diffusion);
            first_tap = first_tap.saturating_add(diffusion);
        }
        let low_cut = if self.low_cut_hz > 20.0 {
            self.low_cut[0].audition_history()?
        } else {
            0
        };
        let high_cut = if self.high_cut_hz < 20_000.0 {
            self.high_cut[0].audition_history()?
        } else {
            0
        };
        // Only the comb feedback overlaps detector settling. The predelay,
        // cuts and series allpass diffusers remain on the ordered path.
        let direct = first_tap.min(early.max(late));
        Some(oc_audio::AuditionHistory {
            signal_frames: (self.predelay_samples as u64)
                .saturating_add(direct)
                .saturating_add(low_cut)
                .saturating_add(high_cut),
            feedback_frames: early.max(late) - direct,
            gain_frames: 0,
        })
    }

    fn seek_audition(&mut self, frame: u64) {
        self.predelay_pos = (frame % self.predelay_buf_l.len() as u64) as usize;
        self.early_pos = (frame % self.early_buf_l.len() as u64) as usize;
        for comb in self.combs_l.iter_mut().chain(&mut self.combs_r) {
            comb.pos = (frame % comb.buffer.len() as u64) as usize;
        }
        for filter in self.allpass_l.iter_mut().chain(&mut self.allpass_r) {
            filter.pos = (frame % filter.buffer.len() as u64) as usize;
        }
        if self.modulation > 0.0 {
            // An update frame arms the countdown, then the countdown consumes
            // its full length. The next update is one frame after that.
            let period = u64::from(MODULATION_CONTROL_SAMPLES) + 1;
            let within_period = frame % period;
            self.lfo_countdown = ((period - within_period) % period) as u32;
            let increment = std::f64::consts::TAU * MODULATION_RATE_HZ
                / f64::from(self.sample_rate)
                * f64::from(MODULATION_CONTROL_SAMPLES);
            self.lfo_phase = (frame.div_ceil(period) as f64 * increment) % std::f64::consts::TAU;
            let depth = self.modulation * MODULATION_MAX_SECONDS * f64::from(self.sample_rate);
            for (index, offset) in self.lfo_offsets.iter_mut().enumerate() {
                *offset = depth * (self.lfo_phase + index as f64 * 0.8).sin();
            }
        }
    }

    fn process(&mut self, buffer: &mut [f32], _sample_rate: u32) {
        let len = buffer.len();
        let wet = self.mix;
        let dry = 1.0 - self.mix;
        let early_active = self.early_late > 0.0;
        // The room size and sample rate do not change within this block.
        let tap =
            |(seconds, gain): (f64, f32)| ((seconds * self.sample_rate as f64) as usize, gain);
        let left_taps = EARLY_LEFT.map(tap);
        let right_taps = EARLY_RIGHT.map(tap);
        let late_gain = (1.0 - self.early_late) as f32;
        let early_gain = self.early_late as f32;
        let modulation_on = self.modulation > 0.0;
        let modulation_depth = self.modulation * MODULATION_MAX_SECONDS * self.sample_rate as f64;
        let low_cut_active = self.low_cut_hz > 20.0;
        let high_cut_active = self.high_cut_hz < 20_000.0;
        let width = self.stereo_width as f32;
        let mut i = 0;

        while i + 1 < len {
            let in_l = buffer[i];
            let in_r = buffer[i + 1];

            // Both wet branches read from the same continuously clocked predelay.
            let predelay_len = self.predelay_buf_l.len();
            let (pd_l, pd_r) = if self.predelay_samples == 0 {
                (in_l, in_r)
            } else {
                let read = delayed_position(self.predelay_pos, self.predelay_samples, predelay_len);
                (self.predelay_buf_l[read], self.predelay_buf_r[read])
            };
            self.predelay_buf_l[self.predelay_pos] = in_l;
            self.predelay_buf_r[self.predelay_pos] = in_r;
            self.predelay_pos = advance(self.predelay_pos, predelay_len);

            self.early_buf_l[self.early_pos] = pd_l;
            self.early_buf_r[self.early_pos] = pd_r;
            let (early_l, early_r) = if early_active {
                (
                    early_taps(&self.early_buf_l, self.early_pos, &left_taps),
                    early_taps(&self.early_buf_r, self.early_pos, &right_taps),
                )
            } else {
                (0.0, 0.0)
            };
            self.early_pos = advance(self.early_pos, self.early_buf_l.len());

            let mut offsets = [0.0f64; NUM_COMBS];
            if modulation_on {
                if self.lfo_countdown == 0 {
                    self.lfo_phase += std::f64::consts::TAU * MODULATION_RATE_HZ
                        / self.sample_rate as f64
                        * MODULATION_CONTROL_SAMPLES as f64;
                    if self.lfo_phase > std::f64::consts::TAU {
                        self.lfo_phase -= std::f64::consts::TAU;
                    }
                    for (index, offset) in self.lfo_offsets.iter_mut().enumerate() {
                        *offset = modulation_depth * (self.lfo_phase + index as f64 * 0.8).sin();
                    }
                    self.lfo_countdown = MODULATION_CONTROL_SAMPLES;
                } else {
                    self.lfo_countdown -= 1;
                }
                offsets = self.lfo_offsets;
            }

            // Parallel comb filters
            let mut wet_l = 0.0f32;
            let mut wet_r = 0.0f32;
            if modulation_on {
                for (index, comb) in self.combs_l.iter_mut().enumerate() {
                    wet_l += comb.process_modulated(pd_l, offsets[index]);
                }
                for (index, comb) in self.combs_r.iter_mut().enumerate() {
                    wet_r += comb.process_modulated(pd_r, offsets[index]);
                }
            } else {
                for comb in &mut self.combs_l {
                    wet_l += comb.process(pd_l);
                }
                for comb in &mut self.combs_r {
                    wet_r += comb.process(pd_r);
                }
            }
            wet_l /= NUM_COMBS as f32;
            wet_r /= NUM_COMBS as f32;

            // Series allpass filters
            for ap in &mut self.allpass_l {
                wet_l = ap.process(wet_l);
            }
            for ap in &mut self.allpass_r {
                wet_r = ap.process(wet_r);
            }

            let (mut out_l, mut out_r) = if early_active {
                (
                    wet_l * late_gain + early_l * early_gain,
                    wet_r * late_gain + early_r * early_gain,
                )
            } else {
                (wet_l, wet_r)
            };

            if low_cut_active {
                out_l = self.low_cut[0].process_sample(0, out_l as f64) as f32;
                out_r = self.low_cut[1].process_sample(1, out_r as f64) as f32;
            }
            if high_cut_active {
                out_l = self.high_cut[0].process_sample(0, out_l as f64) as f32;
                out_r = self.high_cut[1].process_sample(1, out_r as f64) as f32;
            }
            if self.stereo_width != 1.0 {
                let mid = (out_l + out_r) * 0.5;
                let side = (out_l - out_r) * 0.5 * width;
                out_l = mid + side;
                out_r = mid - side;
            }

            buffer[i] = in_l * dry as f32 + out_l * wet as f32;
            buffer[i + 1] = in_r * dry as f32 + out_r * wet as f32;
            i += 2;
        }
    }

    fn set_param(&mut self, name: &str, value: f64) {
        if !value.is_finite() {
            return;
        }
        match name {
            "decay_seconds" => self.set_decay_seconds(value),
            "decay" => {
                self.decay_seconds = None;
                self.decay = value.clamp(0.1, 0.99);
                for c in &mut self.combs_l {
                    c.feedback = self.decay as f32;
                }
                for c in &mut self.combs_r {
                    c.feedback = self.decay as f32;
                }
            }
            "damping" => {
                self.damping = value.clamp(0.0, 1.0);
                for c in &mut self.combs_l {
                    c.damping = self.damping as f32;
                }
                for c in &mut self.combs_r {
                    c.damping = self.damping as f32;
                }
            }
            "mix" => self.mix = value.clamp(0.0, 1.0),
            "predelay" => {
                let ms = value.clamp(0.0, MAX_PREDELAY_MS);
                self.predelay_samples = ((ms * 0.001 * self.sample_rate as f64) as usize)
                    .min(self.predelay_buf_l.len());
            }
            "modulation" => self.modulation = (value * 0.01).clamp(0.0, 1.0),
            "early_late" => self.early_late = (value * 0.01).clamp(0.0, 1.0),
            "stereo_width" => self.stereo_width = (value * 0.01).clamp(0.0, 2.0),
            "low_cut" => {
                self.low_cut_hz = value.clamp(20.0, 2_000.0);
                self.update_cuts();
            }
            "high_cut" => {
                self.high_cut_hz = value.clamp(2_000.0, 20_000.0);
                self.update_cuts();
            }
            _ => {}
        }
    }

    fn prepare_parameter(&mut self, name: &str) -> Option<oc_audio::PreparedParameterHandle> {
        match name {
            "decay" | "decay_seconds" => self.decay_automated = true,
            "modulation" => self.modulation_automated = true,
            "predelay" => self.predelay_automated = true,
            "mix" => self.mix_automated = true,
            _ => {}
        }
        None
    }

    fn get_param(&self, name: &str) -> Option<f64> {
        match name {
            "decay" => Some(self.decay),
            "decay_seconds" => self.decay_seconds,
            "predelay" => Some(self.predelay_samples as f64 / self.sample_rate as f64 * 1000.0),
            "damping" => Some(self.damping),
            "mix" => Some(self.mix),
            "modulation" => Some(self.modulation * 100.0),
            "early_late" => Some(self.early_late * 100.0),
            "stereo_width" => Some(self.stereo_width * 100.0),
            "low_cut" => Some(self.low_cut_hz),
            "high_cut" => Some(self.high_cut_hz),
            _ => None,
        }
    }

    fn reset(&mut self) {
        for c in &mut self.combs_l {
            c.reset();
        }
        for c in &mut self.combs_r {
            c.reset();
        }
        for a in &mut self.allpass_l {
            a.reset();
        }
        for a in &mut self.allpass_r {
            a.reset();
        }
        self.predelay_buf_l.fill(0.0);
        self.predelay_buf_r.fill(0.0);
        self.predelay_pos = 0;
        self.early_buf_l.fill(0.0);
        self.early_buf_r.fill(0.0);
        self.early_pos = 0;
        self.lfo_phase = 0.0;
        self.lfo_offsets = [0.0; NUM_COMBS];
        self.lfo_countdown = 0;
        for filter in &mut self.low_cut {
            filter.reset();
        }
        for filter in &mut self.high_cut {
            filter.reset();
        }
    }

    fn name(&self) -> &str {
        "Reverb"
    }

    fn bounce_tail_samples(&self) -> u32 {
        if self.mix <= 0.0 && !self.mix_automated {
            return 0;
        }
        let rate = f64::from(self.sample_rate);
        let mut decay = self.tail_seconds();
        if self.decay_automated
            && let Some(param) =
                oc_device_schema::find_device("reverb").and_then(|schema| schema.param("decay"))
        {
            decay = decay.max(param.max * 0.001);
        }
        let predelay = if self.predelay_automated {
            self.predelay_buf_l.len()
        } else {
            self.predelay_samples
        };
        ((decay * rate).round() as u32).saturating_add(predelay as u32)
    }
}

// ============================================================================
// Comb filter with damping (lowpass in feedback loop)
// ============================================================================

struct CombFilter {
    buffer: Vec<f32>,
    delay: usize,
    pos: usize,
    feedback: f32,
    damping: f32,
    damp_state: f32,
}

impl CombFilter {
    fn new(delay: usize, modulation_guard: usize, feedback: f64, damping: f64) -> Self {
        let delay = delay.max(1);
        Self {
            buffer: vec![0.0; delay + modulation_guard + 1],
            delay,
            pos: 0,
            feedback: feedback as f32,
            damping: damping as f32,
            damp_state: 0.0,
        }
    }

    fn process(&mut self, input: f32) -> f32 {
        let read = delayed_position(self.pos, self.delay, self.buffer.len());
        self.write(input, self.buffer[read])
    }

    fn process_modulated(&mut self, input: f32, offset: f64) -> f32 {
        let len = self.buffer.len();
        // Signed offsets move about the nominal comb delay in reserved
        // history. Neither end of the sweep can wrap through the write head.
        let delay = (self.delay as f64 + offset).max(1.0);
        let read = self.pos as f64 - delay;
        let read = if read < 0.0 { read + len as f64 } else { read };
        let index = read.floor() as usize;
        let fraction = read - index as f64;
        let next = advance(index, len);
        let output = (self.buffer[index] as f64 * (1.0 - fraction)
            + self.buffer[next] as f64 * fraction) as f32;
        self.write(input, output)
    }

    fn write(&mut self, input: f32, output: f32) -> f32 {
        self.damp_state = output * (1.0 - self.damping) + self.damp_state * self.damping;
        self.buffer[self.pos] = input + self.damp_state * self.feedback;
        self.pos = advance(self.pos, self.buffer.len());
        output
    }

    fn reset(&mut self) {
        // Fractional reads subtract the modulation offset from this index.
        // Reset its origin so interpolation rounds exactly as in a fresh room.
        self.pos = 0;
        self.buffer.fill(0.0);
        self.damp_state = 0.0;
    }
}

// ============================================================================
// Allpass filter
// ============================================================================

struct AllpassFilter {
    buffer: Vec<f32>,
    pos: usize,
    feedback: f32,
}

impl AllpassFilter {
    fn new(length: usize, feedback: f64) -> Self {
        Self {
            buffer: vec![0.0; length.max(1)],
            pos: 0,
            feedback: feedback as f32,
        }
    }

    fn process(&mut self, input: f32) -> f32 {
        let delayed = self.buffer[self.pos];
        let output = -input + delayed;
        self.buffer[self.pos] = input + delayed * self.feedback;
        self.pos = advance(self.pos, self.buffer.len());
        output
    }

    fn reset(&mut self) {
        self.pos = 0;
        self.buffer.fill(0.0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn noise(frames: usize) -> Vec<f32> {
        let mut buffer = vec![0.0f32; frames * 2];
        let mut state = 0x1234_5678u32;
        for sample in &mut buffer {
            state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            *sample = (state >> 8) as f32 / 8_388_608.0 - 1.0;
        }
        buffer
    }

    fn render(reverb: &mut Reverb, frames: usize) -> Vec<f32> {
        let mut buffer = noise(frames);
        reverb.process(&mut buffer, 48_000);
        buffer
    }

    fn hash(buffer: &[f32]) -> u64 {
        let mut hash = 0xcbf2_9ce4_8422_2325u64;
        for sample in buffer {
            hash ^= sample.to_bits() as u64;
            hash = hash.wrapping_mul(0x100_0000_01b3);
        }
        hash
    }

    fn legacy_reverb() -> Reverb {
        let mut reverb = Reverb::new(48_000);
        reverb.set_decay_seconds(2.4);
        reverb.set_param("predelay", 20.0);
        reverb.set_param("damping", 30.0);
        reverb.set_param("mix", 30.0);
        reverb
    }

    #[test]
    fn reset_matches_fresh_modulated_delay_at_cancellation() {
        let rate = 44_100;
        let make_room = || {
            let mut room = Reverb::new(rate);
            room.set_param("mix", 1.0);
            room.set_param("modulation", 40.0);
            room
        };
        let mut fresh = make_room();
        let mut reused = make_room();
        // Silence rotates the delay lines without exciting the filters.
        let mut silence = vec![0.0; 2 * rate as usize];
        reused.process(&mut silence, rate);

        // Nearly cancelling neighbors expose rounding at the shortest
        // comb's fractional read at frame 1,096.
        let mut expected = [0.0; 2_200];
        expected[0] = 1.0;
        expected[2] = -0.325_334_07;
        let mut actual = expected;
        fresh.process(&mut expected, rate);
        let operations = oc_test_support::operations(|| {
            reused.reset();
            reused.process(&mut actual, rate);
        });
        assert_eq!(operations, 0);
        assert!(expected[2_192].abs() < 1e-7);
        assert_ne!(expected[2_192], 0.0);
        for (i, (a, b)) in actual.iter().zip(expected).enumerate() {
            assert_eq!(a.to_bits(), b.to_bits(), "sample {i}");
        }
    }

    #[test]
    fn delay_indices_and_reflections_wrap_at_full_predelay_across_blocks() {
        for rate in [44_100, 48_000, 96_000] {
            let mut room = Reverb::new(rate);
            room.set_param("predelay", 300.0);
            room.set_param("early_late", 65.0);
            room.set_param("modulation", 40.0);
            let mut whole = noise(rate as usize);
            let mut blocks = whole.clone();
            room.process(&mut whole, rate);
            let operations = oc_test_support::operations(|| {
                room.reset();
                for block in blocks.chunks_mut(254) {
                    room.process(block, rate);
                }
            });
            assert_eq!(operations, 0);
            assert_eq!(hash(&whole), hash(&blocks));
            let taps = EARLY_LEFT.map(|(t, g)| ((t * rate as f64) as usize, g));
            let len = room.early_buf_l.len();
            for pos in 0..len {
                let mut expected = 0.0f32;
                for (seconds, gain) in EARLY_LEFT {
                    let delay = (seconds * rate as f64) as usize;
                    expected += room.early_buf_l[(pos + len - delay) % len] * gain;
                }
                assert_eq!(advance(pos, len), (pos + 1) % len);
                assert_eq!(early_taps(&room.early_buf_l, pos, &taps), expected);
            }
        }
    }

    #[test]
    fn legacy_parameters_keep_the_frozen_render() {
        let output = render(&mut legacy_reverb(), 96_000);
        assert_eq!(hash(&output), 0x0fa6_c355_199c_dd3c);
    }

    #[test]
    fn modulation_changes_the_tail_only_when_enabled() {
        let reference = render(&mut legacy_reverb(), 24_000);
        let mut modulated = legacy_reverb();
        modulated.set_param("modulation", 60.0);
        let changed = render(&mut modulated, 24_000);
        assert_ne!(reference, changed);
        let mut off = legacy_reverb();
        off.set_param("modulation", 0.0);
        assert_eq!(reference, render(&mut off, 24_000));
    }

    #[test]
    fn early_late_and_cuts_change_the_wet_signal() {
        for (name, value) in [
            ("early_late", 50.0),
            ("stereo_width", 140.0),
            ("low_cut", 400.0),
            ("high_cut", 4_000.0),
        ] {
            let reference = render(&mut legacy_reverb(), 24_000);
            let mut reverb = legacy_reverb();
            reverb.set_param(name, value);
            let changed = render(&mut reverb, 24_000);
            assert_ne!(reference, changed, "{name} did not change the tail");
        }
    }

    #[test]
    fn a_long_predelay_delays_the_wet_signal_by_the_applied_value() {
        let rate = 48_000;
        let mut reverb = Reverb::new(rate);
        reverb.set_param("mix", 100.0);
        reverb.set_param("predelay", 250.0);
        // The readback is the applied value, not the request.
        assert_eq!(reverb.get_param("predelay"), Some(250.0));

        let frames = 16_384; // 341 ms, past the 250 ms the wet path waits
        let mut buffer = vec![0.0f32; frames * 2];
        buffer[0] = 1.0;
        buffer[1] = 1.0;
        reverb.process(&mut buffer, rate);
        let first = buffer
            .chunks_exact(2)
            .position(|frame| frame[0].abs() > 1e-6 || frame[1].abs() > 1e-6)
            .expect("the wet signal arrives");
        assert!(
            first >= 12_000,
            "the wet path started at {first} frames, before the 250 ms pre-delay"
        );
    }

    #[test]
    fn reverb_predelay_moves_both_wet_branches_at_every_mix_position() {
        for rate in [8_000, 48_000, 96_000] {
            for blend in [0.0, 50.0, 100.0] {
                let mut room = Reverb::new(rate);
                room.set_param("mix", 1.0);
                room.set_param("early_late", blend);
                room.set_param("predelay", 300.0);
                let predelay = room.predelay_samples;
                let mut impulse = vec![0.0; (predelay + rate as usize / 5) * 2];
                impulse[..2].copy_from_slice(&[1.0; 2]);
                assert_eq!(
                    oc_test_support::operations(|| room.process(&mut impulse, rate)),
                    0
                );
                for (channel, (early_time, early_gain)) in
                    [EARLY_LEFT[0], EARLY_RIGHT[0]].into_iter().enumerate()
                {
                    let (offset, amplitude) = if blend == 0.0 {
                        (
                            ((1116 + channel * 23) as f64 * f64::from(rate) / 44_100.0) as usize,
                            0.125,
                        )
                    } else {
                        (
                            (early_time * f64::from(rate)) as usize,
                            early_gain * (blend * 0.01) as f32,
                        )
                    };
                    let (first, frame) = impulse
                        .as_chunks::<2>()
                        .0
                        .iter()
                        .enumerate()
                        .find(|(_, frame)| frame[channel] != 0.0)
                        .unwrap();
                    assert_eq!(first, predelay + offset, "{rate} Hz, blend {blend}");
                    assert_eq!(frame[channel], amplitude);
                }
            }
        }
    }

    #[test]
    fn reverb_clocks_predelay_and_early_history_at_zero() {
        let rate = 48_000;
        let mut room = Reverb::new(rate);
        room.set_param("mix", 1.0);
        room.set_param("predelay", 100.0);
        room.process(&mut [1.0, 0.0], rate);
        room.set_param("predelay", 0.0);
        room.process(&mut [0.0; 12_000], rate);
        room.set_param("predelay", 100.0);
        let mut silence = [0.0; 16_000];
        room.process(&mut silence, rate);
        assert!(silence.iter().all(|&sample| sample == 0.0));

        room.reset();
        room.set_param("predelay", 0.0);
        room.set_param("early_late", 100.0);
        room.process(&mut [1.0, 1.0], rate);
        room.set_param("early_late", 0.0);
        room.process(&mut [0.0; 12_000], rate);
        room.set_param("early_late", 100.0);
        room.process(&mut silence, rate);
        assert!(silence.iter().all(|&sample| sample == 0.0));

        room.reset();
        room.set_param("early_late", 0.0);
        room.process(&mut [1.0, 1.0], rate);
        room.set_param("early_late", 100.0);
        room.process(&mut silence, rate);
        for (channel, (seconds, gain)) in [EARLY_LEFT[0], EARLY_RIGHT[0]].into_iter().enumerate() {
            let tap = (seconds * f64::from(rate)) as usize;
            assert_eq!(silence[(tap - 1) * 2 + channel], gain);
        }
    }

    #[test]
    fn reverb_comb_modulation_moves_around_the_nominal_delay_without_wrapping() {
        for offset in [-19.5, 0.0, 19.5] {
            let mut comb = CombFilter::new(120, 20, 0.0, 0.0);
            let expected_delay: f64 = 120.0 + offset;
            for frame in 0..280 {
                let actual = comb.process_modulated(if frame == 0 { 1.0 } else { 0.0 }, offset);
                let distance = (f64::from(frame) - expected_delay).abs();
                let expected = (1.0 - distance).max(0.0) as f32;
                assert_eq!(actual, expected, "offset {offset}, frame {frame}");
            }
        }
    }

    #[test]
    fn a_predelay_longer_than_the_range_reports_the_clamped_value() {
        let mut reverb = Reverb::new(48_000);
        reverb.set_param("predelay", 400.0);
        assert_eq!(reverb.get_param("predelay"), Some(300.0));
    }

    #[test]
    fn width_one_hundred_is_the_bit_exact_identity() {
        let reference = render(&mut legacy_reverb(), 24_000);
        let mut reverb = legacy_reverb();
        reverb.set_param("stereo_width", 100.0);
        assert_eq!(reference, render(&mut reverb, 24_000));
    }

    #[test]
    fn extreme_settings_stay_finite() {
        let mut reverb = Reverb::new(48_000);
        reverb.set_decay_seconds(60.0);
        reverb.set_param("predelay", 100.0);
        reverb.set_param("damping", 0.0);
        reverb.set_param("modulation", 100.0);
        reverb.set_param("early_late", 100.0);
        reverb.set_param("stereo_width", 200.0);
        reverb.set_param("low_cut", 1_000.0);
        reverb.set_param("high_cut", 2_000.0);
        reverb.set_param("mix", 100.0);
        let output = render(&mut reverb, 48_000);
        assert!(output.iter().all(|value| value.is_finite()));
        assert!(output.iter().all(|value| value.abs() < 1_000.0));
    }

    #[test]
    fn reset_is_deterministic_with_every_control_active() {
        let mut reverb = Reverb::new(48_000);
        reverb.set_param("modulation", 70.0);
        reverb.set_param("early_late", 40.0);
        reverb.set_param("low_cut", 80.0);
        reverb.set_param("high_cut", 9_000.0);
        reverb.set_param("stereo_width", 130.0);
        let first = render(&mut reverb, 24_000);
        reverb.reset();
        let second = render(&mut reverb, 24_000);
        assert_eq!(first, second);
    }

    #[test]
    fn bounce_tail_follows_the_decay_and_never_moves_the_full_mix_length() {
        let rate = 48_000;
        let mut reverb = Reverb::new(rate);
        reverb.set_param("mix", 0.3);
        reverb.set_decay_seconds(2.0);
        assert_eq!(reverb.tail_samples(), 0, "the full-mix length is unchanged");
        assert_eq!(reverb.bounce_tail_samples(), 96_000);

        reverb.set_decay_seconds(0.5);
        assert_eq!(
            reverb.bounce_tail_samples(),
            24_000,
            "a short decay rings shorter"
        );

        reverb.set_param("mix", 0.0);
        assert_eq!(
            reverb.bounce_tail_samples(),
            0,
            "a dry reverb keeps nothing"
        );
    }

    #[test]
    fn bounce_tail_covers_the_predelay_and_the_legacy_feedback_decay() {
        let rate = 48_000;
        let mut reverb = Reverb::new(rate);
        reverb.set_param("mix", 0.3);
        reverb.set_param("predelay", 50.0);
        reverb.set_decay_seconds(1.0);
        assert_eq!(reverb.bounce_tail_samples(), 50_400, "1 s plus 50 ms");

        // The legacy feedback value is a loop gain, not a time; the tail
        // follows from the longest comb delay.
        reverb.set_param("decay", 0.8);
        let seconds = f64::from(reverb.bounce_tail_samples()) / f64::from(rate) - 0.05;
        assert!(
            (0.5..2.0).contains(&seconds),
            "legacy decay 0.8 rings for {seconds}s"
        );
    }
}
