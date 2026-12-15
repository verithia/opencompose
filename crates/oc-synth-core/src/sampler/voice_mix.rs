//! Sample gain and forward playback between MIDI events.

use super::{EnvStage, RuntimeRegion, SampleVoice};

#[inline]
pub(super) fn interpolate(current: f32, next: f32, fraction: f64) -> f64 {
    f64::from(current) * (1.0 - fraction) + f64::from(next) * fraction
}

#[inline]
fn read_forward<const N: usize>(frames: &[[f32; N]], position: f64) -> Option<(f64, f64)> {
    // Preserve the running f64 position and the last fractional sample of a slice.
    let position = position.max(0.0);
    let index = position as usize;
    let current = frames.get(index)?;
    let next = frames.get(index + 1).unwrap_or(current);
    let fraction = position - index as f64;
    let left = interpolate(current[0], next[0], fraction);
    let right = if N == 1 {
        left
    } else {
        interpolate(current[1], next[1], fraction)
    };
    Some((left, right))
}

/// These factors are constant for a voice between MIDI events. Keep their
/// multiplication order at each frame so the final f32 rounds identically.
pub(super) struct VoiceMix {
    velocity: f64,
    gain: f64,
    balance: [f64; 2],
    unison: [f64; 2],
    mono: bool,
}

impl VoiceMix {
    #[inline]
    pub(super) fn new(
        region: &RuntimeRegion,
        voice: &SampleVoice,
        gain: f64,
        pan: f64,
        mono: bool,
    ) -> Self {
        // Region and patch pan use the balance law (centre is unity). The unison
        // spread uses the pan law instead, preserving the sum at the extremes.
        let pan = (region.pan + pan).clamp(-1.0, 1.0);
        Self {
            velocity: region.gain * voice.velocity_gain,
            gain,
            balance: [1.0 - pan.max(0.0), 1.0 + pan.min(0.0)],
            unison: [1.0 - voice.unison_pan, 1.0 + voice.unison_pan],
            mono,
        }
    }

    #[inline]
    pub(super) fn scale(&self, (left, right): (f64, f64), envelope: f64) -> (f64, f64) {
        let (left, right) = if self.mono {
            let sum = left + right;
            (sum, sum)
        } else {
            (left, right)
        };
        let gain = self.velocity * envelope * self.gain;
        (
            left * gain * self.balance[0] * self.unison[0],
            right * gain * self.balance[1] * self.unison[1],
        )
    }

    pub(super) fn mix_forward(
        &self,
        voice: &mut SampleVoice,
        region: &RuntimeRegion,
        rate: f64,
        mix: &mut [[f64; 2]],
    ) {
        // RuntimeRegion clamps the exclusive end to the decoded frame count.
        // Slice once so the interpolation neighbor never crosses a region.
        let end = region.end as usize;
        let pcm = &region.sample.frames;
        if region.sample.channels == 1 {
            self.mix_frames(voice, &pcm.as_chunks::<1>().0[..end], rate, mix);
        } else {
            self.mix_frames(voice, &pcm.as_chunks::<2>().0[..end], rate, mix);
        }
    }

    fn mix_frames<const N: usize>(
        &self,
        voice: &mut SampleVoice,
        frames: &[[f32; N]],
        rate: f64,
        mix: &mut [[f64; 2]],
    ) {
        let step = voice.increment();
        // Sustain cannot change until the next MIDI boundary.
        let steady = voice.env_stage == EnvStage::Sustain;
        // Common stereo one-shots have no fold-down or pan factors. The
        // envelope is fixed through this span. Hoist its gain in the same
        // order as scale(), omitting only exact multiplications by +1.
        if N == 2 && steady && !self.mono && self.balance == [1.0; 2] && self.unison == [1.0; 2] {
            let gain = self.velocity * voice.env_level * self.gain;
            let mut position = voice.position;
            for frame in mix {
                let Some((left, right)) = read_forward(frames, position) else {
                    voice.finished = true;
                    break;
                };
                position += step;
                frame[0] += left * gain;
                frame[1] += right * gain;
            }
            voice.position = position;
            return;
        }
        for frame in mix {
            if !steady && !voice.advance_envelope(rate) {
                break;
            }
            let Some((left, right)) = read_forward(frames, voice.position) else {
                voice.finished = true;
                break;
            };
            voice.position += step;
            let (left, right) = self.scale((left, right), voice.env_level);
            frame[0] += left;
            frame[1] += right;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::envelope::ReleaseRamp;
    use super::*;

    fn voice(position: f64, env_stage: EnvStage) -> SampleVoice {
        SampleVoice {
            channel: 0,
            note: 60,
            region: 0,
            owner: 0,
            note_ratio: 1.0,
            bend_ratio: 1.0,
            rate_scale: 1.0,
            position,
            reverse: false,
            unison_pan: 0.0,
            velocity_gain: 1.0,
            envelope: super::super::AmpEnvelope::default(),
            env_level: 0.73,
            env_stage,
            release_ramp: ReleaseRamp::default(),
            key_down: false,
            group: None,
            age: 0,
            finished: false,
        }
    }

    fn mix(mono: bool, pan: f64) -> VoiceMix {
        VoiceMix {
            velocity: 0.8,
            gain: 0.6,
            balance: [1.0 - pan.max(0.0), 1.0 + pan.min(0.0)],
            unison: [1.0, 1.0],
            mono,
        }
    }

    fn ordinary(
        mix: &VoiceMix,
        voice: &mut SampleVoice,
        frames: &[[f32; 2]],
        target: &mut [[f64; 2]],
    ) {
        let step = voice.increment();
        let steady = voice.env_stage == EnvStage::Sustain;
        for frame in target {
            if !steady && !voice.advance_envelope(48_000.0) {
                break;
            }
            let Some((left, right)) = read_forward(frames, voice.position) else {
                voice.finished = true;
                break;
            };
            voice.position += step;
            let (left, right) = mix.scale((left, right), voice.env_level);
            frame[0] = left;
            frame[1] = right;
        }
    }

    #[test]
    fn steady_centered_stereo_fast_path_matches_the_ordinary_mix() {
        let frames = [[0.25_f32, -0.5], [0.75, 0.125], [-0.5, 0.375], [0.0, 1.0]];
        let mut fast_voice = voice(3.25, EnvStage::Sustain);
        let mut ordinary_voice = voice(3.25, EnvStage::Sustain);
        let centered = mix(false, 0.0);
        let mut fast = [[0.0_f64; 2]; 6];
        let mut reference = [[0.0_f64; 2]; 6];
        centered.mix_frames(&mut fast_voice, &frames, 48_000.0, &mut fast);
        ordinary(&centered, &mut ordinary_voice, &frames, &mut reference);
        assert_eq!(fast, reference);
        assert_eq!(
            fast_voice.position.to_bits(),
            ordinary_voice.position.to_bits()
        );
        assert_eq!(fast_voice.finished, ordinary_voice.finished);
    }

    #[test]
    fn panned_or_modulated_stereo_uses_the_ordinary_mix() {
        let frames = [[0.25_f32, -0.5], [0.75, 0.125], [-0.5, 0.375]];
        for (mono, pan, stage) in [
            (false, 0.25, EnvStage::Sustain),
            (false, 0.0, EnvStage::Attack),
            (true, 0.0, EnvStage::Sustain),
        ] {
            let mut actual_voice = voice(0.5, stage);
            let mut reference_voice = voice(0.5, stage);
            let mix = mix(mono, pan);
            let mut actual = [[0.0_f64; 2]; 3];
            let mut reference = [[0.0_f64; 2]; 3];
            mix.mix_frames(&mut actual_voice, &frames, 48_000.0, &mut actual);
            ordinary(&mix, &mut reference_voice, &frames, &mut reference);
            assert_eq!(actual, reference);
            assert_eq!(
                actual_voice.position.to_bits(),
                reference_voice.position.to_bits()
            );
            assert_eq!(actual_voice.finished, reference_voice.finished);
        }
    }
}
