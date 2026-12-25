//! Stereo chorus — modulated delay with LFO.

use super::AudioEffect;
use super::audition::phase_at;
use std::f64::consts::PI;

const CENTER_MS: f64 = 7.0;
const MAX_DEPTH_MS: f64 = 20.0;

/// A stereo chorus with a 100 ms modulated delay line.
pub struct Chorus {
    buf_l: Vec<f32>,
    buf_r: Vec<f32>,
    write_pos: usize,
    lfo_phase: f64,
    rate_hz: f64,  // LFO rate
    depth_ms: f64, // modulation depth in ms
    mix: f64,
    sample_rate: u32,
    rate_automated: bool,
    depth_automated: bool,
    mix_automated: bool,
}

impl Chorus {
    /// Prepare a chorus with buffers for the given sample rate.
    pub fn new(sample_rate: u32) -> Self {
        let sample_rate = sample_rate.max(1);
        let max_delay = (sample_rate as usize / 10).max(4);
        Self {
            buf_l: vec![0.0; max_delay],
            buf_r: vec![0.0; max_delay],
            write_pos: 0,
            lfo_phase: 0.0,
            rate_hz: 1.5,
            depth_ms: 3.0,
            mix: 0.5,
            sample_rate,
            rate_automated: false,
            depth_automated: false,
            mix_automated: false,
        }
    }

    fn sweep(&self, depth_ms: f64) -> (f64, f64) {
        let samples_per_ms = f64::from(self.sample_rate) * 0.001;
        let depth = depth_ms * samples_per_ms;
        // Keep the shallow sweep at its usual centre. Raise the centre for
        // deeper sweeps to keep the interpolator at least one frame behind.
        let centre = (CENTER_MS * samples_per_ms).max(depth + 1.0);
        (centre, depth)
    }

    fn read_interpolated(buf: &[f32], pos: f64) -> f32 {
        let len = buf.len();
        let idx = pos.floor() as usize % len;
        let frac = pos.fract() as f32;
        let next = (idx + 1) % len;
        buf[idx] * (1.0 - frac) + buf[next] * frac
    }
}

impl AudioEffect for Chorus {
    fn audition_history(&self) -> Option<u64> {
        (!self.rate_automated).then(|| u64::from(self.tail_samples()))
    }

    fn seek_audition(&mut self, frame: u64) {
        self.lfo_phase = phase_at(frame, self.rate_hz / f64::from(self.sample_rate));
        self.write_pos = (frame % self.buf_l.len() as u64) as usize;
    }

    fn process(&mut self, buffer: &mut [f32], _sample_rate: u32) {
        let sr = self.sample_rate as f64;
        let buf_len = self.buf_l.len() as f64;
        let phase_inc = self.rate_hz / sr;
        let (base_delay, depth_samples) = self.sweep(self.depth_ms);
        let wet = self.mix as f32;
        let dry = 1.0 - wet;
        let len = buffer.len();
        let mut i = 0;

        while i + 1 < len {
            let in_l = buffer[i];
            let in_r = buffer[i + 1];

            // Write to buffer
            self.buf_l[self.write_pos] = in_l;
            self.buf_r[self.write_pos] = in_r;

            // LFO (stereo: L=sin, R=cos for width)
            let lfo_l = (2.0 * PI * self.lfo_phase).sin();
            let lfo_r = (2.0 * PI * self.lfo_phase + PI * 0.5).sin();

            let delay_l = base_delay + lfo_l * depth_samples;
            let delay_r = base_delay + lfo_r * depth_samples;

            let read_l = self.write_pos as f64 + buf_len - delay_l;
            let read_r = self.write_pos as f64 + buf_len - delay_r;

            let chorus_l = Self::read_interpolated(&self.buf_l, read_l);
            let chorus_r = Self::read_interpolated(&self.buf_r, read_r);

            buffer[i] = in_l * dry + chorus_l * wet;
            buffer[i + 1] = in_r * dry + chorus_r * wet;

            self.write_pos = (self.write_pos + 1) % self.buf_l.len();
            self.lfo_phase += phase_inc;
            if self.lfo_phase >= 1.0 {
                self.lfo_phase -= 1.0;
            }
            i += 2;
        }
    }

    fn set_param(&mut self, name: &str, value: f64) {
        if !value.is_finite() {
            return;
        }
        match name {
            "rate" => self.rate_hz = value.clamp(0.1, 10.0),
            "depth" => self.depth_ms = value.clamp(0.1, MAX_DEPTH_MS),
            "mix" => self.mix = value.clamp(0.0, 1.0),
            _ => {}
        }
    }

    fn prepare_parameter(&mut self, name: &str) -> Option<oc_audio::PreparedParameterHandle> {
        self.rate_automated |= name == "rate";
        self.depth_automated |= name == "depth";
        self.mix_automated |= name == "mix";
        None
    }

    fn get_param(&self, name: &str) -> Option<f64> {
        match name {
            "rate" => Some(self.rate_hz),
            "depth" => Some(self.depth_ms),
            "mix" => Some(self.mix),
            _ => None,
        }
    }

    fn reset(&mut self) {
        self.buf_l.fill(0.0);
        self.buf_r.fill(0.0);
        self.lfo_phase = 0.0;
        self.write_pos = 0;
    }

    fn tail_samples(&self) -> u32 {
        if self.mix == 0.0 && !self.mix_automated {
            return 0;
        }
        let depth_ms = if self.depth_automated {
            MAX_DEPTH_MS
        } else {
            self.depth_ms
        };
        let (centre, depth) = self.sweep(depth_ms);
        (centre + depth).ceil() as u32
    }

    fn name(&self) -> &str {
        "Chorus"
    }
}

#[test]
fn chorus_deep_sweep_reads_a_continuous_causal_tap() {
    let rate = 48_000;
    let mut chorus = Chorus::new(rate);
    chorus.set_param("rate", 1.0);
    chorus.set_param("depth", 20.0);
    chorus.set_param("mix", 1.0);
    let input: Vec<f32> = (0..rate)
        .flat_map(|frame| [frame as f32 / rate as f32; 2])
        .collect();
    let mut output = input.clone();
    assert_eq!(
        oc_test_support::operations(|| chorus.process(&mut output, rate)),
        0
    );

    for (index, [left, right]) in output.as_chunks::<2>().0.iter().enumerate().skip(2_000) {
        let phase = index as f64 / f64::from(rate) * 2.0 * PI;
        for (wet, modulation) in [(*left, phase.sin()), (*right, phase.cos())] {
            let lag_frames = index as f64 - f64::from(wet) * f64::from(rate);
            let expected = 1.0 + 960.0 * (1.0 + modulation);
            assert!((lag_frames - expected).abs() < 0.01);
        }
    }
    let max_step = output
        .as_chunks::<2>()
        .0
        .windows(2)
        .skip(2_000)
        .map(|frames| (frames[1][0] - frames[0][0]).abs())
        .fold(0.0, f32::max);
    assert!(max_step < 1.13 / rate as f32, "wet jump {max_step}");

    chorus.reset();
    let mut split = input;
    for block in split.chunks_mut(94) {
        chorus.process(block, rate);
    }
    assert_eq!(output, split);
}

#[test]
fn chorus_keeps_its_shallow_geometry_and_declares_the_longest_wet_tap() {
    let rate = 48_000;
    let mut chorus = Chorus::new(rate);
    assert_eq!(chorus.sweep(3.0), (336.0, 144.0));
    assert_eq!(chorus.tail_samples(), 480);
    chorus.set_param("mix", 0.0);
    assert_eq!(chorus.tail_samples(), 0);
    chorus.prepare_parameter("mix");
    chorus.prepare_parameter("depth");
    assert_eq!(chorus.tail_samples(), 1_921);
}
