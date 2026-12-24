//! Six-stage first-order allpass phaser with a swept centre frequency.

use super::AudioEffect;
use super::delay::feedback_echo_tail;
use std::f64::consts::PI;

const STAGES: usize = 6;
const STAGGER: [f64; STAGES] = [1.0, 1.32, 1.74, 2.30, 3.04, 4.02];
const CENTER_HZ: f64 = 600.0;
const MAX_STAGE_ANGLE: f64 = PI * 0.45;
const MAX_FEEDBACK: f64 = 0.95;

fn stage_coefficient(frequency: f64, rate: f64) -> f64 {
    // Limit each stage before prewarping. Crossing Nyquist reverses the
    // tangent's sign and puts the pole outside the unit circle.
    let tangent = (PI * frequency / rate).min(MAX_STAGE_ANGLE).tan();
    (1.0 - tangent) / (1.0 + tangent)
}

/// A six-stage allpass phaser with a swept centre frequency.
pub struct Phaser {
    state_x: [[f64; STAGES]; 2],
    state_y: [[f64; STAGES]; 2],
    feedback_state: [f64; 2],
    phase: f64,
    rate_hz: f64,
    depth: f64,
    feedback: f64,
    mix: f64,
    sample_rate: u32,
    depth_automated: bool,
    feedback_automated: bool,
    mix_automated: bool,
}

impl Phaser {
    /// Prepare the processor at the given sample rate.
    pub fn new(sample_rate: u32) -> Self {
        Self {
            state_x: [[0.0; STAGES]; 2],
            state_y: [[0.0; STAGES]; 2],
            feedback_state: [0.0; 2],
            phase: 0.0,
            rate_hz: 0.5,
            depth: 0.5,
            feedback: 0.3,
            mix: 0.5,
            sample_rate: sample_rate.max(1),
            depth_automated: false,
            feedback_automated: false,
            mix_automated: false,
        }
    }
}

impl AudioEffect for Phaser {
    fn process(&mut self, buffer: &mut [f32], _sample_rate: u32) {
        let sample_rate = self.sample_rate as f64;
        let phase_inc = (self.rate_hz / sample_rate).fract();
        let wet = self.mix;
        let dry = 1.0 - wet;

        for frame in buffer.as_chunks_mut::<2>().0 {
            for (channel, sample) in frame.iter_mut().enumerate() {
                let lfo = (2.0 * PI * (self.phase + channel as f64 * 0.25)).sin();
                let centre = CENTER_HZ * 2.0_f64.powf(lfo * self.depth * 2.5);
                let input = *sample as f64;
                let mut signal = input + self.feedback * self.feedback_state[channel].tanh();

                for (stage, &stagger) in STAGGER.iter().enumerate() {
                    let coefficient = stage_coefficient(centre * stagger, sample_rate);
                    let output = coefficient * signal + self.state_x[channel][stage]
                        - coefficient * self.state_y[channel][stage];
                    self.state_x[channel][stage] = signal;
                    self.state_y[channel][stage] = if output.abs() < 1e-20 { 0.0 } else { output };
                    signal = self.state_y[channel][stage];
                }

                self.feedback_state[channel] = signal;
                *sample = (input * dry + signal * wet) as f32;
            }

            self.phase += phase_inc;
            if self.phase >= 1.0 {
                self.phase -= 1.0;
            }
        }
    }

    fn set_param(&mut self, name: &str, value: f64) {
        if !value.is_finite() {
            return;
        }
        match name {
            "rate" => self.rate_hz = value.clamp(0.05, 10.0),
            "depth" => self.depth = value.clamp(0.0, 1.0),
            "feedback" => self.feedback = value.clamp(0.0, MAX_FEEDBACK),
            "mix" => self.mix = value.clamp(0.0, 1.0),
            _ => {}
        }
    }

    fn prepare_parameter(&mut self, name: &str) -> Option<oc_audio::PreparedParameterHandle> {
        match name {
            "depth" => self.depth_automated = true,
            "feedback" => self.feedback_automated = true,
            "mix" => self.mix_automated = true,
            _ => {}
        }
        None
    }

    fn get_param(&self, name: &str) -> Option<f64> {
        match name {
            "rate" => Some(self.rate_hz),
            "depth" => Some(self.depth),
            "feedback" => Some(self.feedback),
            "mix" => Some(self.mix),
            _ => None,
        }
    }

    fn reset(&mut self) {
        self.state_x = [[0.0; STAGES]; 2];
        self.state_y = [[0.0; STAGES]; 2];
        self.feedback_state = [0.0; 2];
        self.phase = 0.0;
    }

    fn tail_samples(&self) -> u32 {
        if self.mix == 0.0 && !self.mix_automated {
            return 0;
        }
        let depth = if self.depth_automated {
            1.0
        } else {
            self.depth
        };
        let feedback = if self.feedback_automated {
            MAX_FEEDBACK
        } else {
            self.feedback
        };
        let rate = f64::from(self.sample_rate);
        let spread = 2.0_f64.powf(depth * 2.5);
        let pass = STAGGER.into_iter().fold(0_u32, |total, stagger| {
            // The coefficient is monotone over the sweep. Its largest
            // magnitude sets a stage's settling time for each feedback pass.
            let centre = CENTER_HZ * stagger;
            let pole = stage_coefficient(centre / spread, rate)
                .abs()
                .max(stage_coefficient(centre * spread, rate).abs());
            total.saturating_add(1 + (1e-4_f64.ln() / pole.ln()).ceil() as u32)
        });
        feedback_echo_tail(pass, feedback, 0)
    }

    fn name(&self) -> &str {
        "Phaser"
    }
}

#[test]
fn phaser_changes_the_signal_and_bypasses_exactly_at_mix_zero() {
    let original: Vec<f32> = (0..9600)
        .flat_map(|i| {
            let sample = (2.0 * PI * 440.0 * i as f64 / 48000.0).sin() as f32 * 0.4;
            [sample, sample]
        })
        .collect();
    let mut effect = Phaser::new(48000);
    effect.set_param("depth", 0.8);
    effect.set_param("feedback", 0.5);
    effect.set_param("mix", 0.5);
    let mut audio = original.clone();
    effect.process(&mut audio, 48000);
    assert!(audio.iter().all(|v| v.is_finite()));
    let difference: f64 = audio
        .iter()
        .zip(&original)
        .map(|(a, b)| (*a - *b).abs() as f64)
        .sum();
    assert!(difference > 1.0);

    effect.reset();
    effect.set_param("mix", 0.0);
    let mut audio = original.clone();
    effect.process(&mut audio, 48000);
    assert_eq!(audio, original);
}

#[test]
fn phaser_stays_bounded_at_extreme_settings() {
    let mut effect = Phaser::new(48000);
    effect.set_param("rate", 10.0);
    effect.set_param("depth", 1.0);
    effect.set_param("feedback", 0.95);
    effect.set_param("mix", 1.0);
    let mut audio: Vec<f32> = (0..96000)
        .flat_map(|i| {
            let sample = (2.0 * PI * 110.0 * i as f64 / 48000.0).sin() as f32;
            [sample, sample]
        })
        .collect();
    effect.process(&mut audio, 48000);
    assert!(audio.iter().all(|v| v.is_finite() && v.abs() <= 4.0));
}

#[test]
fn phaser_sweep_peak_stays_stable_across_sample_rates() {
    for sample_rate in [
        8_000, 16_000, 22_050, 24_000, 32_000, 44_100, 48_000, 96_000, 192_000,
    ] {
        for feedback in [0.0, 0.95] {
            let mut effect = Phaser::new(sample_rate);
            effect.set_param("rate", 0.05);
            effect.set_param("depth", 1.0);
            effect.set_param("feedback", feedback);
            effect.set_param("mix", 1.0);
            let mut audio = vec![0.0; sample_rate as usize];
            // The right channel starts at the top of its sweep in every rate.
            audio[..2].copy_from_slice(&[-0.5, 1.0]);
            effect.process(&mut audio, sample_rate);
            assert!(
                audio.iter().all(|v| v.is_finite() && v.abs() <= 2.0),
                "{sample_rate} Hz, feedback {feedback}"
            );
            assert!(audio.iter().any(|v| v.abs() > 0.05));
            assert!(audio[audio.len() - 64..].iter().all(|v| v.abs() < 0.001));
        }
    }
}

#[test]
fn phaser_live_changes_ignore_nonfinite_values_and_reset_to_a_fresh_state() {
    let sample_rate = 24_000;
    let settings = [
        ("rate", 10.0),
        ("depth", 1.0),
        ("feedback", 0.95),
        ("mix", 1.0),
    ];
    let input: Vec<f32> = (0..(sample_rate / 5))
        .flat_map(|i| {
            let sample =
                (2.0 * PI * 110.0 * f64::from(i) / f64::from(sample_rate)).sin() as f32 * 0.4;
            [sample, -sample]
        })
        .collect();
    let mut whole = Phaser::new(sample_rate);
    let mut split = Phaser::new(sample_rate);
    for (param, value) in settings {
        whole.set_param(param, value);
        split.set_param(param, value);
    }
    let mut one_block = input.clone();
    whole.process(&mut one_block, sample_rate);
    let mut many_blocks = input.clone();
    for block in many_blocks.chunks_mut(74) {
        for (param, value) in settings {
            for invalid in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
                split.set_param(param, invalid);
            }
            assert_eq!(split.get_param(param), Some(value));
        }
        split.process(block, sample_rate);
    }
    assert_eq!(one_block, many_blocks);
    assert!(many_blocks.iter().all(|v| v.is_finite() && v.abs() <= 4.0));

    for (param, value) in [
        ("rate", 0.5),
        ("depth", 0.5),
        ("feedback", 0.3),
        ("mix", 0.0),
    ] {
        split.set_param(param, value);
    }
    let mut dry = input.clone();
    split.process(&mut dry, sample_rate);
    assert_eq!(dry, input);

    split.set_param("mix", 0.5);
    split.reset();
    let mut reset = input.clone();
    split.process(&mut reset, sample_rate);
    let mut fresh = input;
    Phaser::new(sample_rate).process(&mut fresh, sample_rate);
    assert_eq!(reset, fresh);
}

#[test]
fn phaser_declares_ring_out_for_its_filter_and_feedback() {
    for rate in [8_000, 24_000, 48_000, 192_000] {
        let mut effect = Phaser::new(rate);
        effect.set_param("mix", 1.0);
        effect.set_param("depth", 1.0);
        effect.set_param("feedback", 0.0);
        let no_feedback = effect.tail_samples();
        assert!(no_feedback > 0);
        for feedback in [0.0, 0.95] {
            effect.set_param("feedback", feedback);
            let tail = effect.tail_samples() as usize;
            let mut signal = vec![0.0; (tail + rate as usize / 10) * 2];
            signal[..2].copy_from_slice(&[1.0, 1.0]);
            effect.reset();
            effect.process(&mut signal, rate);
            assert!(
                signal[2..tail * 2]
                    .iter()
                    .any(|sample| sample.abs() > 0.001)
            );
            assert!(
                signal[tail * 2..]
                    .iter()
                    .all(|sample| sample.abs() < 0.0005)
            );
        }
        assert!(effect.tail_samples() > no_feedback);
    }
}
