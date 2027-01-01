//! Voice routes that branch before or after the shared filters.

use serde::{Deserialize, Serialize};

/// Destination of the signal independent of its parallel effects sends.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum VoiceOutput {
    #[default]
    Rack,
    Direct,
    Silent,
    OtherFilter,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct VoiceFxRoute {
    /// Linear gain into each parallel effects bus.
    pub sends: [f64; 2],
    pub output: VoiceOutput,
}

/// Effects sends for oscillator A/B/C, noise and sub, and for both filter outputs.
#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct VoiceFxRouting {
    pub sources: [VoiceFxRoute; 5],
    pub filters: [VoiceFxRoute; 2],
}

#[derive(Default)]
pub(super) struct VoiceFxFrame {
    pub rack: [f64; 2],
    pub sends: [[f64; 2]; 2],
    pub direct: [f64; 2],
}

impl VoiceFxFrame {
    pub fn add_sends(&mut self, signal: [f64; 2], route: VoiceFxRoute) {
        for (bus, gain) in self.sends.iter_mut().zip(route.sends) {
            bus[0] += signal[0] * gain;
            bus[1] += signal[1] * gain;
        }
    }

    pub fn add_output(&mut self, signal: [f64; 2], output: VoiceOutput) {
        let target = match output {
            VoiceOutput::Rack => &mut self.rack,
            VoiceOutput::Direct => &mut self.direct,
            VoiceOutput::Silent | VoiceOutput::OtherFilter => return,
        };
        target[0] += signal[0];
        target[1] += signal[1];
    }

    pub fn sum_voice(&mut self, voice: &Self, amplitude: f64) {
        for channel in 0..2 {
            self.direct[channel] += voice.direct[channel] * amplitude;
            for bus in 0..2 {
                self.sends[bus][channel] += voice.sends[bus][channel] * amplitude;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::synth::{OpenSynth, SourceFilterRoute, SynthFx, SynthFxType, SynthPatch, Waveform};

    fn energy_at(samples: &[f32], hz: f64) -> f64 {
        let (re, im) = samples
            .iter()
            .enumerate()
            .fold((0.0, 0.0), |(re, im), (i, sample)| {
                let phase = std::f64::consts::TAU * hz * i as f64 / 48_000.0;
                (
                    re + f64::from(*sample) * phase.cos(),
                    im + f64::from(*sample) * phase.sin(),
                )
            });
        re.hypot(im) / samples.len() as f64
    }

    #[test]
    fn independent_sends_keep_their_source_when_the_shared_filter_is_muted() {
        let mut routing = VoiceFxRouting::default();
        routing.sources[0].sends = [1.0, 0.0];
        routing.sources[1].sends = [0.0, 1.0];
        for (first, second) in [(1.0, 0.0), (0.0, 1.0)] {
            let mut rack = SynthFx::new(SynthFxType::ParallelRack);
            rack.set_param("gain2", first);
            rack.set_param("gain3", second);
            let patch = SynthPatch {
                oscillator_a_waveform: Waveform::Sine,
                oscillator_b_waveform: Waveform::Sine,
                oscillator_a_level: 0.1,
                oscillator_b_level: 0.1,
                oscillator_b_semitones: 12.0,
                filter_output_level: 0.0,
                source_filter_routes: Some([SourceFilterRoute::default(); 5]),
                voice_fx_routing: Some(routing),
                fx: vec![rack],
                ..SynthPatch::default()
            };
            let mut synth = OpenSynth::new(patch);
            synth.note_on(0, 69, 100);
            for _ in 0..1024 {
                synth.next_stereo(48_000);
            }
            let audio: Vec<_> = (0..12_000).map(|_| synth.next_stereo(48_000)[0]).collect();
            let a = energy_at(&audio, 440.0);
            let b = energy_at(&audio, 880.0);
            if first > 0.0 {
                assert!(a > 0.005 && 30.0 * b < a, "{a}, {b}");
            } else {
                assert!(b > 0.005 && 30.0 * a < b, "{a}, {b}");
            }
        }
    }

    #[test]
    fn an_exclusive_post_filter_send_uses_the_filtered_signal() {
        let mut routing = VoiceFxRouting::default();
        routing.filters[0] = VoiceFxRoute {
            sends: [1.0, 0.0],
            output: VoiceOutput::Silent,
        };
        let mut rack = SynthFx::new(SynthFxType::ParallelRack);
        rack.set_param("gain2", 1.0);
        let patch = SynthPatch {
            source_filter_routes: Some([SourceFilterRoute::default(); 5]),
            voice_fx_routing: Some(routing),
            fx: vec![rack],
            ..SynthPatch::default()
        };
        let render = |mut patch: SynthPatch, level: f64| {
            patch.filter_output_level = level;
            let mut synth = OpenSynth::new(patch);
            synth.note_on(0, 60, 100);
            (0..2048)
                .flat_map(|_| synth.next_stereo(48_000))
                .fold(0.0f32, |peak, sample| peak.max(sample.abs()))
        };
        assert!(render(patch.clone(), 1.0) > 0.01);
        assert_eq!(render(patch, 0.0), 0.0);
    }
}
