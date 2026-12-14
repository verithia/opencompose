//! Sample gain and forward playback between MIDI events.

use super::{EnvStage, RuntimeRegion, SampleVoice};

#[inline]
pub(super) fn interpolate(current: f32, next: f32, fraction: f64) -> f64 {
    f64::from(current) * (1.0 - fraction) + f64::from(next) * fraction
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
        for frame in mix {
            if !steady && !voice.advance_envelope(rate) {
                break;
            }
            // Cast truncates toward zero. Use the same running f64 position
            // as next_stereo, including the last fractional sample of a slice.
            let position = voice.position.max(0.0);
            let index = position as usize;
            let Some(current) = frames.get(index) else {
                voice.finished = true;
                break;
            };
            let next = frames.get(index + 1).unwrap_or(current);
            let fraction = position - index as f64;
            let left = interpolate(current[0], next[0], fraction);
            let right = if N == 1 {
                left
            } else {
                interpolate(current[1], next[1], fraction)
            };
            voice.position += step;
            let (left, right) = self.scale((left, right), voice.env_level);
            frame[0] += left;
            frame[1] += right;
        }
    }
}
