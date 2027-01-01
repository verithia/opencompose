//! Fractional-delay feedback filters for the voice filter section.

use super::FilterModel;
use oc_device_schema::synth::UNIT_FRACTION;
use std::f64::consts::TAU;

// Covers the full cutoff range through sample rates up to 192 kHz. The
// power-of-two ring wraps without division and bounds memory per voice.
const HISTORY_LEN: usize = 32_768;
const HISTORY_MASK: usize = HISTORY_LEN - 1;
const MAX_FEEDBACK: f64 = 0.96;
const HISTORY_HEADROOM: f64 = 16.0;

#[derive(Debug, Clone, Copy, Default)]
pub(super) struct CombCoefficients {
    delay: f64,
    feedback: f64,
    direct: f64,
    tap: f64,
    highpass: f64,
    lowpass: f64,
    smooth: f64,
}

impl CombCoefficients {
    pub(super) fn new(
        model: FilterModel,
        cutoff: f64,
        resonance: f64,
        variation: f64,
        sample_rate: f64,
    ) -> Option<Self> {
        enum DampingKind {
            None,
            Band,
            Highpass,
            Lowpass,
        }
        let (sign, damping) = match model {
            FilterModel::CombPositive => (1.0, DampingKind::None),
            FilterModel::CombNegative => (-1.0, DampingKind::None),
            FilterModel::DampedCombPositive => (1.0, DampingKind::Band),
            FilterModel::DampedCombNegative => (-1.0, DampingKind::Band),
            FilterModel::HighpassCombPositive => (1.0, DampingKind::Highpass),
            FilterModel::HighpassCombNegative => (-1.0, DampingKind::Highpass),
            FilterModel::LowpassCombPositive => (1.0, DampingKind::Lowpass),
            FilterModel::LowpassCombNegative => (-1.0, DampingKind::Lowpass),
            _ => return None,
        };
        let variation = UNIT_FRACTION.clamp(variation).unwrap_or(0.5);
        let one_pole = |hz: f64| -(-TAU * hz / sample_rate).exp_m1();
        // Single-sided comb loop damping removes either low-frequency buildup
        // (highpass feedback damping) or upper-harmonic ringing (lowpass
        // feedback damping), while band-damped combs apply both edges.
        let high_edge = 180.0 * 2f64.powf(-10.0 * variation);
        let low_edge = (2400.0 * 2f64.powf(6.0 * variation)).min(sample_rate * 0.45);
        let (highpass, lowpass) = match damping {
            DampingKind::None => (0.0, 1.0),
            DampingKind::Band => (one_pole(high_edge), one_pole(low_edge)),
            DampingKind::Highpass => (one_pole(high_edge), 1.0),
            DampingKind::Lowpass => (0.0, one_pole(low_edge)),
        };
        let feedback = (resonance * (1.0 + resonance * (0.6 - 0.6 * resonance))).min(MAX_FEEDBACK);
        Some(Self {
            delay: (sample_rate / cutoff).clamp(2.0, (HISTORY_LEN - 2) as f64),
            feedback: sign * feedback,
            direct: 0.5 / (1.0 + resonance),
            tap: sign * (0.34 * resonance * (1.0 - resonance)),
            highpass,
            lowpass,
            smooth: one_pole(125.0),
        })
    }
}

#[derive(Debug, Clone, Default)]
pub(super) struct CombState {
    history: Box<[f32]>,
    cursor: usize,
    written: usize,
    low_edge: f64,
    high_edge: f64,
    delay: f64,
}

impl CombState {
    pub(super) fn prepare(&mut self) {
        self.history = vec![0.0; HISTORY_LEN].into_boxed_slice();
    }

    pub(super) fn reset(&mut self) {
        // Restrict reads to samples written since the reset, so note-on and
        // model switching never clear the whole ring on the audio thread.
        self.written = 0;
        self.cursor = 0;
        self.delay = 0.0;
        self.low_edge = 0.0;
        self.high_edge = 0.0;
    }

    #[inline]
    fn read(&self, offset: usize) -> f64 {
        if offset <= self.written {
            self.history[(self.cursor.wrapping_sub(offset)) & HISTORY_MASK] as f64
        } else {
            0.0
        }
    }

    #[inline]
    pub(super) fn process(&mut self, input: f64, c: CombCoefficients) -> f64 {
        if self.delay == 0.0 {
            self.delay = c.delay;
        }
        self.delay += (c.delay - self.delay) * c.smooth;
        let offset = self.delay as usize;
        let fraction = self.delay - offset as f64;
        let first = self.read(offset);
        let delayed = first + fraction * (self.read(offset + 1) - first);
        self.low_edge += (delayed - self.low_edge) * c.highpass;
        let highpass = delayed - self.low_edge;
        self.high_edge += (highpass - self.high_edge) * c.lowpass;
        let feedback = self.high_edge;
        let loop_sample = input + c.feedback * feedback;
        // Moving taps and damping can transiently combine old and new energy.
        // Limit the state on overload; normal feedback remains linear.
        self.history[self.cursor] = loop_sample.clamp(-HISTORY_HEADROOM, HISTORY_HEADROOM) as f32;
        self.cursor = (self.cursor + 1) & HISTORY_MASK;
        self.written = (self.written + 1).min(HISTORY_MASK);
        c.direct * loop_sample + c.tap * feedback
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tone_gain(model: FilterModel, frequency: f64, variation: f64, sample_rate: f64) -> f64 {
        let mut state = CombState::default();
        state.prepare();
        let c = CombCoefficients::new(model, 500.0, 0.65, variation, sample_rate).unwrap();
        let mut energy = 0.0;
        let settle = (sample_rate * 0.25) as usize;
        for n in 0..2 * settle {
            let input = (TAU * n as f64 * frequency / sample_rate).sin();
            let output = state.process(input, c);
            if n >= settle {
                energy += output * output;
            }
        }
        (2.0 * energy / settle as f64).sqrt()
    }

    #[test]
    fn comb_polarity_exchanges_the_peaks_and_nulls() {
        for sample_rate in [44_100.0, 96_000.0, 192_000.0] {
            let positive = FilterModel::CombPositive;
            let negative = FilterModel::CombNegative;
            assert!(
                tone_gain(positive, 500.0, 0.5, sample_rate)
                    > 5.0 * tone_gain(positive, 250.0, 0.5, sample_rate)
            );
            assert!(
                tone_gain(negative, 250.0, 0.5, sample_rate)
                    > 5.0 * tone_gain(negative, 500.0, 0.5, sample_rate)
            );
        }
    }

    #[test]
    fn damped_comb_variation_moves_the_low_frequency_feedback_edge() {
        let model = FilterModel::DampedCombPositive;
        let dark = tone_gain(model, 20.0, 0.0, 48_000.0);
        let open = tone_gain(model, 20.0, 1.0, 48_000.0);
        assert!(open > 2.0 * dark, "{open}, {dark}");
    }

    #[test]
    fn sweeping_a_resonant_comb_stays_bounded_and_reset_discards_history() {
        let sample_rate = 192_000.0;
        let mut state = CombState::default();
        state.prepare();
        for n in 0..80_000 {
            let position = (n % 2048) as f64 / 2048.0;
            let c = CombCoefficients::new(
                FilterModel::DampedCombPositive,
                8.2 * 2f64.powf(position * 11.4),
                1.0,
                position,
                sample_rate,
            )
            .unwrap();
            let output = state.process((n as f64 * 0.031).sin(), c);
            assert!(output.is_finite() && output.abs() < HISTORY_HEADROOM);
        }
        state.reset();
        let c =
            CombCoefficients::new(FilterModel::CombPositive, 666.0, 1.0, 0.5, sample_rate).unwrap();
        for _ in 0..HISTORY_LEN {
            assert_eq!(state.process(0.0, c), 0.0);
        }
    }
}

#[cfg(test)]
mod voice_tests {
    use crate::synth::{FilterModel, ModDestination, ModRoute, ModSource, OpenSynth, SynthPatch};

    #[test]
    fn comb_macro_variation_routes_change_each_filter_independently() {
        let patch = SynthPatch {
            filter_model: FilterModel::DampedCombPositive,
            filter2_model: FilterModel::DampedCombPositive,
            filter_cutoff: 650.0,
            filter2_cutoff: 650.0,
            filter_resonance: 0.7,
            filter2_resonance: 0.7,
            filter_wet: 1.0,
            filter2_wet: 1.0,
            filter_variation: 0.0,
            filter2_variation: 0.0,
            tuning_transpose: -24.0,
            ..SynthPatch::default()
        };
        let render = |destination: ModDestination, second_filter: bool, amount: f64| {
            let mut patch = patch.clone();
            patch.filter2_enabled = second_filter;
            patch.filter_wet = if second_filter { 0.0 } else { 1.0 };
            patch.macros[0] = 1.0;
            patch.mod_routes = vec![ModRoute {
                source: ModSource::Macro1,
                destination,
                amount,
                ..ModRoute::default()
            }];
            let mut synth = OpenSynth::new(patch);
            synth.note_on(0, 48, 96);
            (0..4_096)
                .map(|_| synth.next_stereo(48_000)[0])
                .collect::<Vec<_>>()
        };
        for (second, active, inactive) in [
            (
                false,
                ModDestination::FilterVariation,
                ModDestination::Filter2Variation,
            ),
            (
                true,
                ModDestination::Filter2Variation,
                ModDestination::FilterVariation,
            ),
        ] {
            let baseline = render(active, second, 0.0);
            let routed = render(active, second, 1.0);
            let unrelated = render(inactive, second, 1.0);
            assert_eq!(unrelated, baseline);
            let difference: f32 = routed
                .iter()
                .zip(&baseline)
                .map(|(a, b)| (a - b).powi(2))
                .sum();
            assert!(difference > 0.01, "{second}: {difference}");
        }
    }
}
