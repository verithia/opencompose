//! Prepared stereo playback for the file-backed noise source.

use crate::sampler::DecodedSample;
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

/// Portable settings for a noise layer played by each synth voice.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct NoiseSample {
    pub sample: PathBuf,
    pub one_shot: bool,
    pub track_pitch: bool,
    pub root_note: u8,
    pub tune_cents: f64,
    pub start: f64,
    pub random_start: f64,
    pub lowest_note: u8,
    pub highest_note: u8,
}

impl NoiseSample {
    pub(super) fn validate(&self) -> Result<(), &'static str> {
        if self.sample.as_os_str().is_empty() {
            return Err("noise sample path is missing");
        }
        if self.lowest_note > self.highest_note
            || self.highest_note > 127
            || self.root_note > 127
            || !(-19_200.0..=19_200.0).contains(&self.tune_cents)
            || !(0.0..=1.0).contains(&self.start)
            || !(0.0..=1.0).contains(&self.random_start)
        {
            return Err("invalid noise sample playback settings");
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Copy)]
pub(super) struct NoiseSampleCursor {
    frame: f64,
    frames_per_second: f64,
}

impl Default for NoiseSampleCursor {
    fn default() -> Self {
        Self {
            frame: f64::INFINITY,
            frames_per_second: 0.0,
        }
    }
}

impl NoiseSampleCursor {
    pub(super) fn start(
        &mut self,
        sample: &DecodedSample,
        patch: &NoiseSample,
        note: u8,
        random: f64,
    ) {
        self.frame = if (patch.lowest_note..=patch.highest_note).contains(&note) {
            let phase = patch.start + patch.random_start * random;
            let phase = if patch.one_shot {
                phase.min(1.0)
            } else {
                phase.rem_euclid(1.0)
            };
            phase * sample.frame_count() as f64
        } else {
            f64::INFINITY
        };
        self.frames_per_second = f64::from(sample.rate()) * (patch.tune_cents / 1200.0).exp2();
    }

    pub(super) fn next(
        &mut self,
        sample: &DecodedSample,
        patch: &NoiseSample,
        pitch: f64,
        color_offset: f64,
        inv_sample_rate: f64,
    ) -> [f64; 2] {
        let frames = sample.frame_count();
        if self.frame >= frames as f64 {
            return [0.0; 2];
        }

        let index = self.frame as usize;
        let adjacent = if patch.one_shot {
            (index + 1).min(frames - 1)
        } else {
            (index + 1) % frames
        };
        let fraction = self.frame - index as f64;
        let result = std::array::from_fn(|channel| {
            let channel = channel.min(sample.channels() - 1);
            let a = f64::from(sample.at(index, channel));
            let b = f64::from(sample.at(adjacent, channel));
            a + (b - a) * fraction
        });

        let mut rate = if patch.track_pitch {
            self.frames_per_second * ((pitch - f64::from(patch.root_note)) / 12.0).exp2()
        } else {
            self.frames_per_second
        };
        if color_offset != 0.0 {
            // Color modulation shifts noise sample playback rate asymmetrically
            // (-32 octaves down, +8 octaves up) matching imported static color pitch.
            let octaves = color_offset * if color_offset < 0.0 { 32.0 } else { 8.0 };
            rate *= octaves.clamp(-8.0, 8.0).exp2();
        }
        self.frame += rate * inv_sample_rate;
        if !patch.one_shot && self.frame >= frames as f64 {
            self.frame %= frames as f64;
        }
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sampler::SamplePool;
    use crate::synth::{OpenSynth, PreparedSynthPatch, SynthPatch, document::PatchDocument};

    #[test]
    fn noise_sample_one_shot_keeps_stereo_stops_retriggers_and_reloads() {
        let directory = oc_test_support::temp_dir("opensynth-noise", "one-shot");
        let asset = directory.join("hit.wav");
        let spec = hound::WavSpec {
            channels: 2,
            sample_rate: 8_000,
            bits_per_sample: 16,
            sample_format: hound::SampleFormat::Int,
        };
        let mut wave = hound::WavWriter::create(&asset, spec).unwrap();
        for value in [12_000_i16, 8_000, 5_000, 4_000, 3_000, 2_000, 1_000, 500] {
            wave.write_sample(value).unwrap();
            wave.write_sample(-value).unwrap();
        }
        wave.finalize().unwrap();
        let mut document = PatchDocument {
            version: PatchDocument::PORTABLE_VERSION,
            name: "noise".into(),
            author: "test".into(),
            category: "test".into(),
            use_policy: "test generated".into(),
            patch: SynthPatch {
                noise_sample: Some(NoiseSample {
                    sample: "hit.wav".into(),
                    one_shot: true,
                    track_pitch: true,
                    root_note: 72,
                    tune_cents: 0.0,
                    start: 0.0,
                    random_start: 0.0,
                    lowest_note: 0,
                    highest_note: 127,
                }),
                oscillator_a_level: 0.0,
                oscillator_b_level: 0.0,
                oscillator_c_level: 0.0,
                sub_level: 0.0,
                filter_wet: 0.0,
                attack: 0.0,
                decay: 0.0,
                sustain: 1.0,
                noise_level: 1.0,
                ..Default::default()
            },
        };
        let state = directory.join("state.json");
        std::fs::write(&state, document.to_json().unwrap()).unwrap();
        let patch = PatchDocument::read_at(&state).unwrap();
        assert_eq!(
            patch.noise_sample.as_ref().unwrap().sample,
            asset.canonicalize().unwrap()
        );

        let mut pool = SamplePool::default();
        pool.begin_evidence();
        let mut synth = PreparedSynthPatch::try_new_in(patch.clone(), &mut pool)
            .unwrap()
            .into_instrument(120.0);
        let evidence = pool.finish_evidence().unwrap();
        assert!(!evidence.incomplete);
        assert_eq!(evidence.files[0].canonical, asset.canonicalize().unwrap());
        let allocations = crate::test_alloc::operations(|| {
            synth.note_on(0, 72, 127);
            let hit: [[f32; 2]; 8] = std::array::from_fn(|_| synth.next_stereo(8_000));
            assert!(
                hit.iter()
                    .all(|[left, right]| *left > 0.001 && *right == -*left)
            );
            assert_eq!(synth.next_stereo(8_000), [0.0; 2]);
            synth.note_on(0, 72, 127);
            assert_eq!(synth.next_stereo(8_000), hit[0]);
            synth.reset();
            synth.note_on(0, 60, 127);
            for _ in 0..16 {
                assert!(synth.next_stereo(8_000)[0] > 0.001);
            }
            assert_eq!(synth.next_stereo(8_000), [0.0; 2]);
        });
        assert_eq!(allocations, 0);

        document.patch = patch;
        let settings = document.patch.noise_sample.as_mut().unwrap();
        settings.one_shot = false;
        let decoded = pool.kit_layer(&settings.sample, false).unwrap();
        let mut cursor = NoiseSampleCursor::default();
        cursor.start(&decoded, settings, 72, 0.0);
        let looped: [[f64; 2]; 16] =
            std::array::from_fn(|_| cursor.next(&decoded, settings, 72.0, 0.0, 1.0 / 8_000.0));
        assert_ne!(looped[0], [0.0; 2]);
        assert_eq!(looped[..8], looped[8..]);

        let settings = document.patch.noise_sample.as_mut().unwrap();
        settings.one_shot = true;
        settings.start = 1.0;
        let mut synth = OpenSynth::new(document.patch);
        synth.note_on(0, 72, 127);
        assert_eq!(synth.next_stereo(8_000), [0.0; 2]);
    }

    #[test]
    fn noise_sample_with_fixed_start_can_seek_by_note_replay() {
        let directory = oc_test_support::temp_dir("opensynth-noise", "seek");
        let asset = directory.join("hit.wav");
        let spec = hound::WavSpec {
            channels: 2,
            sample_rate: 8_000,
            bits_per_sample: 16,
            sample_format: hound::SampleFormat::Int,
        };
        let mut wave = hound::WavWriter::create(&asset, spec).unwrap();
        for value in [12_000_i16, 8_000, 5_000, 4_000, 3_000, 2_000, 1_000, 500] {
            wave.write_sample(value).unwrap();
            wave.write_sample(-value).unwrap();
        }
        wave.finalize().unwrap();
        let patch = SynthPatch {
            noise_sample: Some(NoiseSample {
                sample: asset,
                one_shot: true,
                track_pitch: false,
                root_note: 72,
                tune_cents: 0.0,
                start: 0.0,
                random_start: 0.0,
                lowest_note: 0,
                highest_note: 127,
            }),
            oscillator_a_level: 0.0,
            oscillator_b_level: 0.0,
            oscillator_c_level: 0.0,
            sub_level: 0.0,
            filter_wet: 0.0,
            noise_level: 1.0,
            ..Default::default()
        };
        let note = crate::synth::MidiEvent {
            time_samples: 20,
            event: crate::synth::MidiMessage::NoteOn {
                channel: 0,
                note: 72,
                velocity: 127,
            },
            track_index: 0,
        };
        let events = [&note];
        let full = crate::synth::render_track_with_patch(&events, 40, 8_000, patch.clone(), 120.0);
        let window = 23..35;
        let crop = crate::synth::try_render_note_window(
            &events,
            window.clone(),
            &patch,
            8_000,
            120.0,
            None,
            None,
        )
        .unwrap()
        .expect("a fixed noise start can use note replay");
        assert_eq!(crop, full[window.start * 2..window.end * 2]);
        assert!(crop.iter().any(|sample| sample.abs() > 0.001));
    }
}
