//! Oscillator and envelope controls evaluated by the per-voice matrix.

#[cfg(test)]
mod tests;

use super::*;
use oc_device_schema::synth::{
    ENVELOPE_DECAY_SECONDS, ENVELOPE_RELEASE_SECONDS, ENVELOPE_STAGE_SECONDS, NATIVE_PITCH_OFFSET,
    UNISON_DETUNE_HALF_SPAN,
};

const OSCILLATOR_PITCH: [ModDestination; 3] = [
    ModDestination::OscillatorAPitch,
    ModDestination::OscillatorBPitch,
    ModDestination::OscillatorCPitch,
];
const OSCILLATOR_FINE: [ModDestination; 3] = [
    ModDestination::OscillatorAFineTune,
    ModDestination::OscillatorBFineTune,
    ModDestination::OscillatorCFineTune,
];
const OSCILLATOR_PAN: [ModDestination; 3] = [
    ModDestination::OscillatorAPan,
    ModDestination::OscillatorBPan,
    ModDestination::OscillatorCPan,
];
const OSCILLATOR_DETUNE: [ModDestination; 3] = [
    ModDestination::OscillatorADetune,
    ModDestination::OscillatorBDetune,
    ModDestination::OscillatorCDetune,
];
const ENVELOPE: [[ModDestination; 4]; 4] = [
    [
        ModDestination::Env1Attack,
        ModDestination::Env1Decay,
        ModDestination::Env1Sustain,
        ModDestination::Env1Release,
    ],
    [
        ModDestination::Env2Attack,
        ModDestination::Env2Decay,
        ModDestination::Env2Sustain,
        ModDestination::Env2Release,
    ],
    [
        ModDestination::Env3Attack,
        ModDestination::Env3Decay,
        ModDestination::Env3Sustain,
        ModDestination::Env3Release,
    ],
    [
        ModDestination::Env4Attack,
        ModDestination::Env4Decay,
        ModDestination::Env4Sustain,
        ModDestination::Env4Release,
    ],
];

impl ModDestination {
    /// Pitch destination for a zero-based oscillator slot (A, B or C).
    pub fn oscillator_pitch(slot: usize) -> Option<Self> {
        OSCILLATOR_PITCH.get(slot).copied()
    }

    /// Fine tune in cents for a zero-based oscillator slot (A, B or C).
    pub fn oscillator_fine_tune(slot: usize) -> Option<Self> {
        OSCILLATOR_FINE.get(slot).copied()
    }

    /// Stereo balance for a zero-based oscillator slot (A, B or C).
    pub fn oscillator_pan(slot: usize) -> Option<Self> {
        OSCILLATOR_PAN.get(slot).copied()
    }

    /// Unison detune half-span in cents for a zero-based oscillator slot.
    pub fn oscillator_detune(slot: usize) -> Option<Self> {
        OSCILLATOR_DETUNE.get(slot).copied()
    }

    pub(super) fn oscillator_detune_slot(self) -> Option<usize> {
        OSCILLATOR_DETUNE.iter().position(|&target| target == self)
    }

    /// Attack time for a zero-based envelope slot (Env 1 through Env 4).
    pub fn envelope_attack(slot: usize) -> Option<Self> {
        ENVELOPE.get(slot).map(|controls| controls[0])
    }

    /// Decay time for a zero-based envelope slot (Env 1 through Env 4).
    pub fn envelope_decay(slot: usize) -> Option<Self> {
        ENVELOPE.get(slot).map(|controls| controls[1])
    }

    /// Sustain level for a zero-based envelope slot (Env 1 through Env 4).
    pub fn envelope_sustain(slot: usize) -> Option<Self> {
        ENVELOPE.get(slot).map(|controls| controls[2])
    }

    /// Release time for a zero-based envelope slot (Env 1 through Env 4).
    pub fn envelope_release(slot: usize) -> Option<Self> {
        ENVELOPE.get(slot).map(|controls| controls[3])
    }

    pub(super) fn controls_oscillator_pitch(self) -> bool {
        OSCILLATOR_PITCH.contains(&self) || OSCILLATOR_FINE.contains(&self)
    }

    pub(super) fn envelope_slot(self) -> Option<(usize, usize)> {
        ENVELOPE
            .iter()
            .enumerate()
            .find_map(|(envelope, controls)| {
                controls
                    .iter()
                    .position(|&target| target == self)
                    .map(|control| (envelope, control))
            })
    }
}

#[derive(Default)]
pub(super) struct OscillatorModulation {
    pub pitch: [f64; 3],
    pub fine: [f64; 3],
    pub hz: [f64; 3],
    pub pan: [f64; 3],
    pub detune: [f64; 3],
}

impl OscillatorModulation {
    /// The cached ratio is exact when the modulation contributes zero.
    pub(super) fn pitch_ratio(&self, slot: usize, base_semitones: f64, base_ratio: f64) -> f64 {
        let offset = self.pitch_offset(slot);
        if offset == 0.0 {
            base_ratio
        } else {
            let semitones =
                (base_semitones + offset).clamp(NATIVE_PITCH_OFFSET.min, NATIVE_PITCH_OFFSET.max);
            2f64.powf(semitones / 12.0)
        }
    }

    pub(super) fn pitch_offset(&self, slot: usize) -> f64 {
        self.pitch[slot] + self.fine[slot].clamp(TUNING_FINE.min, TUNING_FINE.max) / 100.0
    }

    pub(super) fn pan(&self, slot: usize, base: f64) -> f64 {
        let offset = self.pan[slot];
        let pan = if offset == 0.0 { base } else { base + offset };
        pan.clamp(BIPOLAR_MODULATION.min, BIPOLAR_MODULATION.max)
    }
}

/// A voice reuses its stack layout until a route moves the effective detune.
#[derive(Clone, Copy, Debug, Default)]
pub(super) struct UnisonDetune {
    count: usize,
    cents: f64,
    ratios: [f64; MAX_UNISON_VOICES],
    gain: f64,
}

impl UnisonDetune {
    pub(super) fn layout(
        &mut self,
        count: usize,
        base: f64,
        offset: f64,
    ) -> Option<(&[f64; MAX_UNISON_VOICES], f64)> {
        if count < 2 || offset == 0.0 {
            return None;
        }
        let cents = (base + offset).clamp(UNISON_DETUNE_HALF_SPAN.min, UNISON_DETUNE_HALF_SPAN.max);
        if !cents.is_finite() || cents == base {
            return None;
        }
        if self.count != count || self.cents != cents {
            self.count = count;
            self.cents = cents;
            // The stack is uniformly spaced in cents. One exponent supplies
            // both the half-step for even counts and the full geometric step.
            let half_step = 2f64.powf(cents / (1200.0 * (count - 1) as f64));
            let step = half_step * half_step;
            let mut ratio = if count.is_multiple_of(2) {
                half_step
            } else {
                1.0
            };
            for index in count / 2..count {
                self.ratios[index] = ratio;
                self.ratios[count - 1 - index] = ratio.recip();
                ratio *= step;
            }
            self.gain = unison_voice_gain(count, cents);
        }
        Some((&self.ratios, self.gain))
    }
}

pub(super) type EnvelopeOffsets = [[f64; 4]; 4];

#[derive(Clone, Copy, Default)]
pub(super) struct EnvelopeRouteGroup {
    pub route: RouteGroup,
    pub envelope: usize,
    pub control: usize,
}

#[derive(Default)]
pub(super) struct EnvelopeModulation {
    normalized: EnvelopeOffsets,
    squared_sustain_controls: bool,
}

impl EnvelopeModulation {
    pub(super) fn new(patch: &SynthPatch) -> Self {
        let sustain_control = |gain: f64| {
            if patch.squared_sustain_controls {
                gain.max(0.0).sqrt()
            } else {
                gain
            }
        };
        let envelope = |attack, decay, sustain, release| {
            [
                ENVELOPE_STAGE_SECONDS.normalize(attack).unwrap_or(0.0),
                ENVELOPE_DECAY_SECONDS.normalize(decay).unwrap_or(0.0),
                sustain,
                ENVELOPE_RELEASE_SECONDS.normalize(release).unwrap_or(0.0),
            ]
        };
        Self {
            squared_sustain_controls: patch.squared_sustain_controls,
            normalized: [
                envelope(
                    patch.attack,
                    patch.decay,
                    sustain_control(patch.sustain),
                    patch.release,
                ),
                envelope(
                    patch.filter_attack,
                    patch.filter_decay,
                    sustain_control(patch.filter_sustain),
                    patch.filter_release,
                ),
                envelope(
                    patch.env3_attack,
                    patch.env3_decay,
                    patch.env3_sustain,
                    patch.env3_release,
                ),
                envelope(
                    patch.env4_attack,
                    patch.env4_decay,
                    patch.env4_sustain,
                    patch.env4_release,
                ),
            ],
        }
    }

    pub(super) fn steps(
        &self,
        voice: &Voice,
        mut steps: EnvelopeSteps,
        offsets: EnvelopeOffsets,
        sample_rate: f64,
    ) -> EnvelopeSteps {
        for (index, (step, stage)) in [
            (&mut steps.amplitude, voice.amplitude_stage),
            (&mut steps.filter, voice.filter_stage),
            (&mut steps.env3, voice.env3_stage),
            (&mut steps.env4, voice.env4_stage),
        ]
        .into_iter()
        .enumerate()
        {
            let [attack, decay, sustain, release] = offsets[index];
            let base = self.normalized[index];
            match stage {
                EnvStage::Attack if attack != 0.0 => {
                    let duration = ENVELOPE_STAGE_SECONDS
                        .denormalize(base[0] + attack)
                        .unwrap_or(0.0);
                    let minimum = if index == 0 {
                        MIN_ENVELOPE_ATTACK_SECONDS
                    } else {
                        0.0
                    };
                    step.attack = EnvelopeStageSteps::advance(duration.max(minimum), sample_rate);
                    step.attack_linear = duration < minimum;
                }
                EnvStage::Decay | EnvStage::Sustain => {
                    if stage == EnvStage::Decay && decay != 0.0 {
                        let duration = ENVELOPE_DECAY_SECONDS
                            .denormalize(base[1] + decay)
                            .unwrap_or(0.0);
                        step.decay = EnvelopeStageSteps::advance(duration, sample_rate);
                    }
                    if sustain != 0.0 {
                        let control = (base[2] + sustain)
                            .clamp(AMPLITUDE_FRACTION.min, AMPLITUDE_FRACTION.max);
                        step.sustain = if self.squared_sustain_controls && index < 2 {
                            control * control
                        } else {
                            control
                        };
                    }
                }
                EnvStage::Release if release != 0.0 => {
                    let duration = ENVELOPE_RELEASE_SECONDS
                        .denormalize(base[3] + release)
                        .unwrap_or(0.0);
                    step.release = EnvelopeStageSteps::advance(duration, sample_rate);
                }
                _ => {}
            }
        }
        steps
    }
}

impl SynthPatch {
    /// Whether the parameter stream assigns any matrix slot to amp release.
    pub fn params_target_amp_release(params: &[(String, ParamValue)]) -> bool {
        params.iter().any(|(key, value)| {
            matches!(route_param(key), Some((_, "destination")))
                && param_as_f64(value)
                    .is_some_and(|id| mod_destination_from_value(id) == ModDestination::Env1Release)
        })
    }

    /// Declared release duration for a parameter-only source, including its matrix.
    pub fn params_amp_release_seconds(params: &[(String, ParamValue)]) -> Option<f64> {
        let declared = || {
            params
                .iter()
                .find(|(name, _)| matches!(name.as_str(), "amp.release" | "release"))
                .and_then(|(_, value)| value.as_f64())
        };
        if !Self::params_target_amp_release(params) {
            return declared();
        }
        let mut patch = Self::default();
        for (key, value) in params {
            if (matches!(key.as_str(), "amp.release" | "release" | "amp.damping")
                || route_param(key).is_some())
                && let Some(value) = param_as_f64(value)
            {
                patch.set_param(key, value);
            }
        }
        patch
            .modulated_damped_amp_release_seconds()
            .or_else(declared)
    }

    pub(super) fn has_dynamic_amp_envelope(&self) -> bool {
        self.mod_routes.iter().take(MAX_MOD_ROUTES).any(|route| {
            route.amount != 0.0
                && route
                    .destination
                    .envelope_slot()
                    .is_some_and(|(slot, _)| slot == 0)
        })
    }

    /// Conservative amp release bound in seconds, before keytrack damping.
    pub fn max_amp_release_seconds(&self) -> f64 {
        let source_peak = |source| {
            if source == ModSource::Keytrack {
                67.0 / 60.0
            } else {
                1.0
            }
        };
        let depth: f64 = self
            .mod_routes
            .iter()
            .take(MAX_MOD_ROUTES)
            .filter(|route| route.destination == ModDestination::Env1Release)
            .map(|route| {
                let peak = source_peak(route.source) * route.auxiliary.map_or(1.0, source_peak);
                shape_mod_value(peak * route.amount.abs(), route.curve)
            })
            .sum();
        if depth == 0.0 {
            return self.release;
        }
        let base = ENVELOPE_RELEASE_SECONDS
            .normalize(self.release)
            .unwrap_or(0.0);
        ENVELOPE_RELEASE_SECONDS
            .denormalize(base + depth)
            .unwrap_or(ENVELOPE_RELEASE_SECONDS.domain.max)
    }

    /// Conservative amp release bound including the largest damping multiplier.
    pub fn max_damped_amp_release_seconds(&self) -> f64 {
        self.max_amp_release_seconds() * self.release_damping_bound()
    }

    /// Extended release bound for a source with positive modulation headroom.
    pub fn modulated_damped_amp_release_seconds(&self) -> Option<f64> {
        let upper = self.max_amp_release_seconds();
        (upper > self.release).then(|| upper * self.release_damping_bound())
    }

    fn release_damping_bound(&self) -> f64 {
        if self.amp_damping > 0.0 { 2.0 } else { 1.0 }
    }
}
