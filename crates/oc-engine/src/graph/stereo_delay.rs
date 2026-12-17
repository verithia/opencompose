use std::collections::TryReserveError;

use oc_dsp::simd;

use super::gain_ramp::GainRamp;

/// Streaming stereo delay that aligns parallel audio paths.
pub struct StereoDelayCompensator {
    buffer: Vec<f32>,
    position: usize,
}

impl StereoDelayCompensator {
    pub fn new(delay_frames: u32) -> Self {
        Self {
            buffer: vec![0.0; delay_frames as usize * 2],
            position: 0,
        }
    }

    pub fn is_empty(&self) -> bool {
        self.buffer.is_empty()
    }

    pub fn delay_frames(&self) -> u32 {
        (self.buffer.len() / 2) as u32
    }

    pub fn reset(&mut self) {
        self.buffer.fill(0.0);
        self.position = 0;
    }

    pub(super) fn set_frames(&mut self, frames: u32) {
        if self.delay_frames() != frames {
            *self = Self::new(frames);
        }
    }

    /// Resize off the callback, retaining queued samples when the delay is unchanged.
    pub fn try_set_frames(&mut self, frames: u32) -> Result<(), TryReserveError> {
        if self.delay_frames() != frames {
            let size = frames as usize * 2;
            let mut buffer = Vec::new();
            buffer.try_reserve_exact(size)?;
            buffer.resize(size, 0.0);
            *self = Self {
                buffer,
                position: 0,
            };
        }
        Ok(())
    }

    // Process a contiguous slice at a time. A short delay can wrap more than
    // once in one block and a caller can start on either stereo sample.
    fn for_each_span(&mut self, samples: usize, mut apply: impl FnMut(usize, &mut [f32])) {
        let size = self.buffer.len();
        if size == 0 {
            return;
        }
        let mut offset = 0;
        while offset < samples {
            let count = (samples - offset).min(size - self.position);
            let end = self.position + count;
            apply(offset, &mut self.buffer[self.position..end]);
            self.position = if end == size { 0 } else { end };
            offset += count;
        }
    }

    pub(super) fn process(&mut self, samples: &mut [f32]) {
        self.for_each_span(samples.len(), |offset, ring| {
            samples[offset..offset + ring.len()].swap_with_slice(ring);
        });
    }

    /// Keep a gated route aligned while discarding its delayed output.
    pub(super) fn advance_silent(&mut self, samples: usize) {
        let size = self.buffer.len();
        if size == 0 {
            return;
        }
        if samples >= size {
            self.buffer.fill(0.0);
            self.position = (self.position + samples % size) % size;
        } else {
            self.for_each_span(samples, |_, ring| ring.fill(0.0));
        }
    }

    /// Add the delayed stereo source to the destination.
    pub fn mix_into(&mut self, source: &[f32], target: &mut [f32]) {
        self.mix_into_panned(source, target, 1.0, 1.0);
    }

    /// Add the delay's tail while feeding silence into the line.
    pub fn mix_silence_into(&mut self, target: &mut [f32]) {
        self.for_each_span(target.len(), |offset, ring| {
            simd::accumulate_channel_gains(
                &mut target[offset..offset + ring.len()],
                ring,
                1.0,
                1.0,
            );
            ring.fill(0.0);
        });
    }

    pub(super) fn mix_into_panned(
        &mut self,
        source: &[f32],
        target: &mut [f32],
        gain_l: f32,
        gain_r: f32,
    ) {
        if self.is_empty() {
            simd::accumulate_channel_gains(target, source, gain_l, gain_r);
            return;
        }
        let samples = source.len().min(target.len());
        let delay = self.buffer.len();
        let overwrites_ring = samples > delay;
        self.for_each_span(samples.min(delay), |offset, ring| {
            let end = offset + ring.len();
            let (left, right) = if offset % 2 == 0 {
                (gain_l, gain_r)
            } else {
                (gain_r, gain_l)
            };
            simd::accumulate_channel_gains(&mut target[offset..end], ring, left, right);
            if !overwrites_ring {
                ring.copy_from_slice(&source[offset..end]);
            }
        });
        if overwrites_ring {
            // After one delay's worth of output, every sample comes from this
            // block. Mix directly from that input, then keep only its tail.
            simd::accumulate_channel_gains(
                &mut target[delay..samples],
                &source[..samples - delay],
                gain_l,
                gain_r,
            );
            self.buffer
                .copy_from_slice(&source[samples - delay..samples]);
            self.position = 0;
        }
    }

    pub(super) fn mix_into_panned_ramped(
        &mut self,
        source: &[f32],
        target: &mut [f32],
        pan: (f32, f32),
        ramp: &mut GainRamp,
    ) {
        if self.is_empty() {
            for (index, (target, source)) in target.iter_mut().zip(source).enumerate() {
                let gain = if index % 2 == 0 { pan.0 } else { pan.1 } * ramp.next();
                *target += source * gain;
            }
            return;
        }
        self.for_each_span(source.len().min(target.len()), |offset, ring| {
            let end = offset + ring.len();
            for (index, ((output, input), delayed)) in target[offset..end]
                .iter_mut()
                .zip(&source[offset..end])
                .zip(ring)
                .enumerate()
            {
                let gain = if (offset + index) % 2 == 0 {
                    pan.0
                } else {
                    pan.1
                } * ramp.next();
                *output += *delayed * gain;
                *delayed = *input;
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::VecDeque;

    #[test]
    fn compensation_matches_scalar_delay_across_block_and_ring_boundaries() {
        for delay_frames in [0, 1, 5, 23, 128] {
            let mut delay = StereoDelayCompensator::new(delay_frames);
            let mut reference = VecDeque::from(vec![0.0; delay_frames as usize * 2]);
            for count in [1, 129, 0, 14, 3, 264] {
                let source: Vec<_> = (0..count).map(|index| index as f32 * -0.017).collect();
                let mut expected = vec![0.271; count];
                let mut actual = expected.clone();
                for (index, (&input, output)) in source.iter().zip(&mut expected).enumerate() {
                    reference.push_back(input);
                    let gain = if index % 2 == 0 { 0.87 } else { -0.15 };
                    *output += reference.pop_front().unwrap() * gain;
                }
                assert_eq!(
                    crate::test_alloc::operations(|| {
                        delay.mix_into_panned(&source, &mut actual, 0.87, -0.15);
                    }),
                    0
                );
                assert_eq!(actual, expected, "delay {delay_frames}, block {count}");

                delay.advance_silent(count / 3);
                for _ in 0..count / 3 {
                    reference.push_back(0.0);
                    reference.pop_front();
                }

                let mut replaced = vec![0.413; count / 2];
                let mut expected = replaced.clone();
                for input in &mut expected {
                    reference.push_back(*input);
                    *input = reference.pop_front().unwrap();
                }
                delay.process(&mut replaced);
                assert_eq!(replaced, expected);

                let mut drained = vec![-0.101; count / 4];
                let mut expected = drained.clone();
                for output in &mut expected {
                    reference.push_back(0.0);
                    *output += reference.pop_front().unwrap();
                }
                assert_eq!(
                    crate::test_alloc::operations(|| delay.mix_silence_into(&mut drained)),
                    0
                );
                assert_eq!(drained, expected);
            }

            delay.reset();
            let mut tail = [0.0; 64];
            delay.mix_silence_into(&mut tail);
            assert!(tail.iter().all(|&sample| sample == 0.0));
        }
    }
}
