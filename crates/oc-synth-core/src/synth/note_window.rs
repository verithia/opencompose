//! Rebuild the voices that cross the beginning of an offline dry source window.

use super::{
    EnvStage, EnvelopeStageSteps, IDLE_POLL_FRAMES, MAX_VOICES, MidiEvent, MidiMessage, OpenSynth,
    SynthPatch, render_track_with_constructor,
};
use oc_device_schema::synth::AMPLITUDE_FRACTION;
use std::ops::Range;
use std::sync::atomic::{AtomicBool, Ordering};

/// The audible span and the tail cost used when partitioning a dry program.
pub struct NoteProgramBounds {
    pub span: Range<u64>,
    /// Conservative release length after each note-off, in sample frames.
    pub release_frames: u64,
}

impl SynthPatch {
    /// Bound the half-open audible span of an ordered, paired dry note program.
    /// Pitch and voice modulation can change the sound within the span.
    /// `None` leaves the source's full history on the ordinary render path.
    pub fn note_program_span(&self, events: &[MidiEvent], sample_rate: u32) -> Option<Range<u64>> {
        self.note_program_bounds(events, sample_rate)
            .map(|bounds| bounds.span)
    }

    /// Use one release bound for both source admission and individual voice cuts.
    pub fn note_program_bounds(
        &self,
        events: &[MidiEvent],
        sample_rate: u32,
    ) -> Option<NoteProgramBounds> {
        self.dry_note_bounds(events, sample_rate, true)
    }

    /// Bound the audible lifetime when replay keeps the original note order.
    /// A note-off releases every matching voice, including repeated attacks.
    pub fn note_program_replay_span(
        &self,
        events: &[MidiEvent],
        sample_rate: u32,
    ) -> Option<Range<u64>> {
        self.dry_note_bounds(events, sample_rate, false)
            .map(|bounds| bounds.span)
    }

    fn dry_note_bounds(
        &self,
        events: &[MidiEvent],
        sample_rate: u32,
        require_disjoint_gates: bool,
    ) -> Option<NoteProgramBounds> {
        if sample_rate == 0 || !self.has_dry_note_sources() {
            return None;
        }
        let notes = OpenSynth::shiftable_note_program(events)?;
        let (Some(first), Some(last)) = (notes.first(), notes.last()) else {
            return Some(NoteProgramBounds {
                span: 0..0,
                release_frames: 0,
            });
        };
        let mut held = [0_u128; 16];
        for event in notes {
            let (channel, note, on) = match event.event {
                MidiMessage::NoteOn {
                    channel,
                    note,
                    velocity,
                } => (channel, note, velocity != 0),
                MidiMessage::NoteOff { channel, note } => (channel, note, false),
                _ => return None,
            };
            let key = 1_u128 << note;
            let held = &mut held[usize::from(channel)];
            if require_disjoint_gates && (*held & key != 0) == on {
                return None;
            }
            if on {
                *held |= key;
            } else {
                *held &= !key;
            }
        }
        if held.into_iter().any(|keys| keys != 0) {
            return None;
        }
        // An empty mono key stack releases the last voice too. Its glide
        // pitch can still reach an attack inside the release tail.
        let release = self.release_frame_bound(sample_rate)?;
        Some(NoteProgramBounds {
            span: first.time_samples..last.time_samples.checked_add(release)?,
            release_frames: release,
        })
    }

    /// Upper bound on frames from note-off until the amplitude voice expires.
    ///
    /// Includes key damping and rounding in the per-sample phase advance.
    /// Returns `None` if the sample rate or envelope cannot establish a bound.
    fn release_frame_bound(&self, sample_rate: u32) -> Option<u64> {
        if sample_rate == 0
            || !self.release.is_finite()
            || self.release < 0.0
            || !(AMPLITUDE_FRACTION.min..=AMPLITUDE_FRACTION.max).contains(&self.amp_damping)
        {
            return None;
        }
        let steps =
            EnvelopeStageSteps::new(0.0, 0.0, 0.0, 0.0, self.release, f64::from(sample_rate));
        // Key damping multiplies the duration by at most two. The short-note
        // factor can only reduce that scale.
        let scale = if self.amp_damping == 0.0 { 1.0 } else { 2.0 };
        let step = (steps.release / scale).min(1.0);
        // Before the phase reaches one, rounded addition can lose at most
        // one epsilon of phase since both inputs are at most one. Round the
        // resulting lower speed down and its reciprocal up for an upper bound.
        let minimum_step = (step - f64::EPSILON).next_down();
        if minimum_step <= 0.0 {
            return None;
        }
        let frames = (1.0 / minimum_step).next_up().ceil();
        (frames < u64::MAX as f64).then_some(frames as u64)
    }
}

/// Render an exact stereo slice of a fixed-tempo dry note program.
///
/// Event times and the half-open window use absolute sample positions. The
/// patch carries the output trim, or `pending_trim` resolves it during the
/// render. A lifetime pass runs the normal note allocator and amplitude
/// envelope. Polyphonic voices replay only surviving attacks. Mono voices
/// keep their glide pitch and replay the final connected phrase.
///
/// `Ok(None)` declines programs that need a continuous instrument history.
pub fn try_render_note_window(
    events: &[&MidiEvent],
    window: Range<usize>,
    patch: &SynthPatch,
    sample_rate: u32,
    tempo: f64,
    cancel: Option<&AtomicBool>,
    pending_trim: Option<&dyn Fn() -> f64>,
) -> Result<Option<Vec<f32>>, String> {
    check_cancel(cancel)?;
    // The lifetime pass can resolve each release independently when the amp
    // envelope is finite and nonnegative. Public typed patches can bypass the
    // parameter loader, so check those controls here as well.
    let amplitude = AMPLITUDE_FRACTION.min..=AMPLITUDE_FRACTION.max;
    if (patch.monophonic && !patch.can_shift_fresh_notes())
        || !patch.has_dry_note_sources()
        || patch.has_dynamic_amp_envelope()
        || patch.sub_contiguous_phase
        || patch
            .noise_sample
            .as_ref()
            .is_some_and(|source| source.random_start != 0.0)
        || !amplitude.contains(&patch.sustain)
        || !amplitude.contains(&patch.amp_damping)
        || !patch.amp_curve.is_finite()
        || [patch.attack, patch.decay, patch.release]
            .into_iter()
            .any(|duration| !duration.is_finite() || duration < 0.0)
        || OpenSynth::shiftable_note_start(events.iter().copied()).is_none()
    {
        return Ok(None);
    }
    if window.start > window.end {
        return Err("invalid native render window".into());
    }
    let start = window.start;
    let prefix_end = events.partition_point(|event| event.time_samples < start as u64);
    if sample_rate == 0 || !super::valid_tempo(tempo) {
        return Err("invalid native render clock".into());
    }
    let mut synth =
        OpenSynth::try_new_with_tempo(patch.clone(), tempo).map_err(|error| error.to_string())?;
    synth.prepare_fixed_render();
    synth.rebuild_modulator_increments(sample_rate);
    if !synth.can_seek_note_clock() {
        return Ok(None);
    }
    let needs_prefix = start > 0 && !window.is_empty();
    render_track_with_constructor(
        &events[prefix_end..],
        window,
        sample_rate,
        tempo,
        None,
        cancel,
        pending_trim,
        || {
            if needs_prefix {
                synth.prepare_note_window(&events[..prefix_end], start, sample_rate, cancel)?;
            }
            Ok(synth)
        },
    )
    .map(Some)
}

fn check_cancel(cancel: Option<&AtomicBool>) -> Result<(), String> {
    if cancel.is_some_and(|flag| flag.load(Ordering::Relaxed)) {
        return Err("render cancelled".into());
    }
    Ok(())
}

// After the last key lifts, the next attack resets oscillator, filter and
// envelope state, even with legato enabled. A glide can still inherit pitch
// from a releasing voice. Keep all events at the boundary in their MIDI order.
fn mono_restart(prefix: &[&MidiEvent], legato: bool) -> u64 {
    let mut keys = [0_u128; 16];
    let mut restart = u64::MAX;
    for event in prefix {
        match event.event {
            MidiMessage::NoteOn {
                channel,
                note,
                velocity: 1..,
            } => {
                if !legato || keys.iter().all(|&held| held == 0) {
                    restart = event.time_samples;
                }
                keys[usize::from(channel)] |= 1 << note;
            }
            MidiMessage::NoteOff { channel, note } | MidiMessage::NoteOn { channel, note, .. } => {
                keys[usize::from(channel)] &= !(1 << note);
            }
            _ => {}
        }
    }
    restart
}

impl OpenSynth {
    // A freely running triangle reads only its phase. Voices can be rebuilt
    // on that clock even when they cannot be copied to another placement.
    // Stateful modulation, including a restart by a discarded note, needs
    // its original history.
    fn can_seek_note_clock(&self) -> bool {
        !self.global_modulation_needs_ticks()
            && !self.lfo_point_modulation.is_active()
            && self.lfo_runtime.iter().enumerate().all(|(lane, runtime)| {
                if self.lfo_lanes & (1 << lane) == 0 {
                    return true;
                }
                let retrigger = if lane == 0 {
                    self.patch.lfo_retrigger
                } else {
                    self.patch.extra_lfos[lane - 1].retrigger
                };
                runtime.direct_triangle && !retrigger
            })
    }

    fn prepare_note_window(
        &mut self,
        prefix: &[&MidiEvent],
        start: usize,
        sample_rate: u32,
        cancel: Option<&AtomicBool>,
    ) -> Result<(), String> {
        let mono = self.patch.monophonic;
        let restart = if mono {
            mono_restart(prefix, self.patch.legato)
        } else {
            u64::MAX
        };
        let mut remaining = prefix;
        while let Some(first) = remaining.first() {
            let time = first.time_samples;
            while let Some((event, rest)) = remaining.split_first() {
                if event.time_samples != time {
                    break;
                }
                check_cancel(cancel)?;
                self.send_midi(&event.event)?;
                remaining = rest;
            }
            let next = remaining
                .first()
                .map_or(start, |event| event.time_samples as usize);
            if time >= restart {
                self.replay_active_frames(time as usize..next, sample_rate, cancel)?;
            } else {
                self.advance_voice_lifetimes(next - time as usize, sample_rate, cancel)?;
            }
        }
        if mono {
            return Ok(());
        }

        let age_at_start = self.age;
        let rendered_at_start = self.rendered_frames;
        let mut live_ids = [0; MAX_VOICES];
        let live_ids = &mut live_ids[..self.voices.len()];
        for (id, voice) in live_ids.iter_mut().zip(&self.voices) {
            *id = voice.age;
        }
        let oldest_voice_frame = self.voices.first().map(|voice| voice.note_on_frame);
        self.reset();

        self.rebuild_modulator_increments(sample_rate);
        if let Some(oldest_voice_frame) = oldest_voice_frame {
            // The surviving voices remain in allocation order. Replaying
            // them in that order also preserves the floating-point voice sum.
            self.rendered_frames = oldest_voice_frame;
            if oldest_voice_frame > 0 {
                self.rebuild_envelope_steps(sample_rate);
            }
            let mut note_id = 0;
            let mut frame = None;
            for event in prefix {
                check_cancel(cancel)?;
                if let MidiMessage::NoteOn { velocity: 1.., .. } = event.event {
                    note_id += 1;
                    if live_ids.binary_search(&note_id).is_err() {
                        continue;
                    }
                    self.age = note_id - 1;
                } else if frame.is_none() {
                    continue;
                }
                let time = event.time_samples as usize;
                if let Some(previous) = frame {
                    self.replay_active_frames(previous..time, sample_rate, cancel)?;
                } else {
                    // Voice ages exclude idle gaps. The modulation clock includes
                    // them, so jump to the absolute onset of the oldest survivor.
                    self.advance_modulator_clocks(self.modulator_increments, time);
                }
                self.send_midi(&event.event)?;
                frame = Some(time);
            }
            self.replay_active_frames(
                frame.expect("a surviving note has an event")..start,
                sample_rate,
                cancel,
            )?;
        } else {
            self.advance_modulator_clocks(self.modulator_increments, start);
            if rendered_at_start > 0 {
                self.rebuild_envelope_steps(sample_rate);
            }
        }
        self.age = age_at_start;
        self.rendered_frames = rendered_at_start;
        Ok(())
    }

    fn advance_voice_lifetimes(
        &mut self,
        frames: usize,
        sample_rate: u32,
        cancel: Option<&AtomicBool>,
    ) -> Result<(), String> {
        if self.envelope_steps_sample_rate != sample_rate {
            self.rebuild_envelope_steps(sample_rate);
        }
        // The normal renderer processes the event's frame even when there are
        // no voices. After the final voice expires, idle skips leave the
        // synth's counter unchanged until the next event.
        let mut elapsed = 1;
        let mut index = 0;
        while let Some(voice) = self.voices.get_mut(index) {
            let mut expired = None;
            if voice.amplitude_stage != EnvStage::Sustain {
                for frame in 0..frames {
                    if frame.is_multiple_of(IDLE_POLL_FRAMES) {
                        check_cancel(cancel)?;
                    }
                    if !voice
                        .tick_amplitude(self.envelope_steps.amplitude, &self.envelope_curves[0])
                        || (voice.amplitude_stage == EnvStage::Release
                            && voice.amplitude_level <= 0.0)
                    {
                        expired = Some(frame + 1);
                        break;
                    }
                    if voice.amplitude_stage == EnvStage::Sustain {
                        break;
                    }
                }
            }
            // A mono retrigger inherits only the previous pitch. Preserve the
            // exact recurrence (including rounding) without running the VCOs.
            if self.patch.monophonic && expired.is_none() {
                let glide = self.patch.glide_time;
                let coefficient = super::Voice::glide_coefficient(glide, f64::from(sample_rate));
                for frame in 0..frames {
                    if frame.is_multiple_of(IDLE_POLL_FRAMES) {
                        check_cancel(cancel)?;
                    }
                    let old = voice.pitch_note;
                    voice.advance_pitch(glide, coefficient);
                    if voice.pitch_note == old {
                        break;
                    }
                }
            }
            if let Some(expired) = expired {
                elapsed = elapsed.max(expired);
                let voice = self.voices.remove(index);
                self.recycle_voice(voice);
            } else {
                elapsed = frames;
                index += 1;
            }
        }
        self.rendered_frames = self.rendered_frames.wrapping_add(elapsed as u64);
        Ok(())
    }

    fn replay_active_frames(
        &mut self,
        frames: Range<usize>,
        sample_rate: u32,
        cancel: Option<&AtomicBool>,
    ) -> Result<(), String> {
        for _ in frames {
            check_cancel(cancel)?;
            self.next_stereo_before_master(sample_rate);
            // Mono can fall silent in the last release. The ordinary renderer
            // leaves the voice age unchanged through the remaining gap.
            if self.patch.monophonic && self.voices.is_empty() {
                break;
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::synth::{FilterModel, WarpMode, Waveform, render_track_with_patch};

    fn note(time_samples: u64, note: u8, velocity: u8) -> MidiEvent {
        MidiEvent {
            time_samples,
            event: MidiMessage::NoteOn {
                channel: 0,
                note,
                velocity,
            },
            track_index: 0,
        }
    }

    fn off(time_samples: u64, note: u8) -> MidiEvent {
        MidiEvent {
            event: MidiMessage::NoteOff { channel: 0, note },
            ..self::note(time_samples, note, 0)
        }
    }

    #[test]
    fn note_replay_bounds_repeated_attacks_without_certifying_independent_voices() {
        let patch = SynthPatch {
            release: 0.05,
            ..Default::default()
        };
        let events = [
            note(2_000, 60, 90),
            note(2_050, 60, 95),
            off(2_080, 60),
            off(2_100, 60),
        ];
        assert!(patch.note_program_bounds(&events, 8_000).is_none());
        let span = patch.note_program_replay_span(&events, 8_000).unwrap();
        assert_eq!(span.start, 2_000);
        let samples = render_track_with_patch(
            &events.iter().collect::<Vec<_>>(),
            span.end as usize + 500,
            8_000,
            patch,
            120.0,
        );
        assert!(
            samples[span.start as usize * 2..span.end as usize * 2]
                .iter()
                .any(|sample| *sample != 0.0)
        );
        assert!(
            samples[span.end as usize * 2..]
                .iter()
                .all(|sample| *sample == 0.0)
        );
    }

    #[test]
    fn release_bound_includes_the_rounded_final_tick() {
        let sample_rate = 48_000;
        let patch = SynthPatch {
            release: 1.8,
            amp_damping: 0.0,
            ..Default::default()
        };
        let bound = patch.release_frame_bound(sample_rate).unwrap();
        assert_eq!(bound, 86_401);
        assert_eq!(patch.release_frame_bound(0), None);

        let mut synth = OpenSynth::try_new_with_tempo(patch, 120.0).unwrap();
        synth.send_midi(&note(0, 60, 100).event).unwrap();
        synth
            .advance_voice_lifetimes(96_000, sample_rate, None)
            .unwrap();
        synth.send_midi(&off(96_000, 60).event).unwrap();
        synth
            .advance_voice_lifetimes(bound as usize - 1, sample_rate, None)
            .unwrap();
        assert_eq!(synth.voices.len(), 1);
        synth.advance_voice_lifetimes(1, sample_rate, None).unwrap();
        assert!(synth.voices.is_empty());
    }

    #[test]
    fn dry_note_span_bounds_damped_release_across_pitch_modulation() {
        let patch = SynthPatch {
            release: 0.028,
            amp_damping: 1.0,
            lfo_pitch_cents: 18.0,
            ..Default::default()
        };
        let events = [note(700, 24, 111), off(21_000, 24)];
        let sample_rate = 48_000;
        let span = patch.note_program_span(&events, sample_rate).unwrap();
        assert_eq!(span.start, 700);
        assert!(span.end > 21_000 + (patch.release * f64::from(sample_rate)) as u64);
        assert!(!patch.can_shift_fresh_notes());
        let pcm = render_track_with_patch(
            &events.iter().collect::<Vec<_>>(),
            span.end as usize + 1_000,
            sample_rate,
            patch.clone(),
            120.0,
        );
        assert!(
            pcm[21_000 * 2..span.end as usize * 2]
                .iter()
                .any(|v| v.abs() > 0.01)
        );
        assert!(
            pcm[span.end as usize * 2..]
                .iter()
                .all(|v| v.to_bits() == 0)
        );
        assert!(patch.note_program_span(&events[..1], sample_rate).is_none());
        assert!(
            patch
                .note_program_span(
                    &[note(70, 24, 100), note(140, 24, 97), off(297, 24)],
                    sample_rate
                )
                .is_none()
        );
    }

    #[test]
    fn mono_glide_has_a_bounded_tail_but_keeps_its_attack_history() {
        let patch = SynthPatch {
            monophonic: true,
            glide_time: 0.07,
            release: 0.12,
            ..Default::default()
        };
        let events = [
            note(900, 48, 100),
            note(1_500, 52, 96),
            off(2_100, 52),
            off(3_900, 48),
        ];
        let rate = 48_000;
        let span = patch.note_program_span(&events, rate).unwrap();
        assert_eq!(span.start, 900);
        let input = events.iter().collect::<Vec<_>>();
        let slice = try_render_note_window(&input, 1900..2400, &patch, rate, 120.0, None, None)
            .unwrap()
            .unwrap();
        let full = render_track_with_patch(&input, span.end as usize + 500, rate, patch, 120.0);
        assert_eq!(slice, full[3800..4800]);
        assert!(
            full[7800..span.end as usize * 2]
                .iter()
                .any(|x| x.abs() > 0.001)
        );
        assert!(full[span.end as usize * 2..].iter().all(|x| *x == 0.0));
    }

    #[test]
    fn mono_windows_retain_glide_through_restarts_and_legato_key_returns() {
        let events = [
            note(102, 40, 101),
            off(802, 40),
            note(802, 55, 94),
            note(1651, 65, 92),
            off(2104, 65),
            off(2930, 55),
            note(3100, 37, 113),
            note(3340, 67, 92),
            note(3404, 67, 0),
            off(3960, 37),
            note(8200, 51, 105),
            off(9800, 51),
        ];
        let input: Vec<_> = events.iter().collect();
        for legato in [false, true] {
            for glide_time in [0.0, 0.081] {
                let patch = SynthPatch {
                    monophonic: true,
                    legato,
                    glide_time,
                    release: 0.195,
                    amp_damping: 0.7,
                    noise_level: 0.2,
                    unison_voices: 2,
                    oscillator_random_phase: 0.9,
                    detune_cents: 7.0,
                    filter_model: FilterModel::Ladder,
                    ..Default::default()
                };
                let full = render_track_with_patch(&input, 12_000, 8000, patch.clone(), 120.0);
                for start in [
                    0, 12, 802, 803, 1800, 2240, 3000, 3101, 3405, 4096, 8100, 8700,
                ] {
                    let end = start + 3000;
                    let part =
                        try_render_note_window(&input, start..end, &patch, 8000, 120.0, None, None)
                            .unwrap()
                            .unwrap();
                    assert!(
                        part.iter()
                            .zip(&full[start * 2..end * 2])
                            .all(|(a, b)| a.to_bits() == b.to_bits()),
                        "start={start}, glide={glide_time}, legato={legato}"
                    );
                }
            }
        }
    }

    #[test]
    fn note_window_preserves_held_and_releasing_voices_and_their_future_steals() {
        let patch = SynthPatch {
            polyphony: 3,
            oscillator_a_waveform: Waveform::Wavetable,
            oscillator_a_wavetable_position: 0.61,
            oscillator_a_warp_mode: WarpMode::Pwm,
            oscillator_a_warp_amount: 0.43,
            oscillator_random_phase: 0.8,
            unison_voices: 2,
            detune_cents: 13.0,
            noise_level: 0.23,
            attack: 0.002,
            decay: 0.013,
            release: 0.07,
            amp_damping: 0.7,
            filter_model: FilterModel::Ladder,
            filter_envelope_amount: 2.0,
            ..Default::default()
        };
        let events = [
            MidiEvent {
                time_samples: 0,
                event: MidiMessage::ProgramChange {
                    channel: 0,
                    program: 42,
                },
                track_index: 0,
            },
            note(201, 48, 102),
            off(244, 48),
            note(3_901, 92, 105),
            note(3_997, 92, 0),
            note(4_010, 60, 91),
            note(4_440, 63, 96),
            off(4_482, 63),
            off(4_730, 63),
            note(4_730, 67, 95),
            note(4_780, 69, 100),
            note(4_871, 67, 0),
            note(4_960, 67, 85),
            off(6_160, 60),
            note(6_160, 67, 0),
            note(6_175, 69, 0),
            note(11_010, 71, 97),
            note(11_400, 71, 0),
        ];
        let events: Vec<_> = events.iter().collect();
        for sample_rate in [32_000, 48_000] {
            let expected =
                render_track_with_patch(&events, 12_000, sample_rate, patch.clone(), 120.0);
            assert!(expected.iter().any(|sample| sample.abs() > 0.01));
            for window in [
                0..102,
                115..501,
                3_901..4_501,
                4_729..4_961,
                4_730..5_730,
                4_780..5_001,
                4_800..6_400,
                4_960..5_300,
                6_175..7_975,
                9_600..11_900,
            ] {
                let actual = try_render_note_window(
                    &events,
                    window.clone(),
                    &patch,
                    sample_rate,
                    120.0,
                    None,
                    None,
                )
                .unwrap()
                .unwrap();
                assert!(
                    actual
                        .iter()
                        .map(|value| value.to_bits())
                        .eq(expected[window.start * 2..window.end * 2]
                            .iter()
                            .map(|value| value.to_bits())),
                    "window {window:?} at {sample_rate} Hz"
                );
            }
        }
    }

    #[test]
    fn running_lfo_keeps_absolute_phase_across_held_notes_and_idle_gaps() {
        let events = [
            note(1_990, 59, 111),
            off(4_300, 59),
            note(12_301, 66, 91),
            note(13_014, 61, 88),
            off(15_901, 66),
            off(20_751, 61),
            note(26_007, 69, 81),
        ];
        let events: Vec<_> = events.iter().collect();
        let mut patch = SynthPatch {
            lfo_pitch_cents: 15.0,
            lfo_sync: true,
            release: 0.12,
            ..Default::default()
        };
        assert!(!patch.can_shift_fresh_notes());
        let reference = render_track_with_patch(&events, 30_000, 8_000, patch.clone(), 142.0);
        for start in [550, 2_414, 8_000, 12_301, 15_326, 16_032, 21_217, 24_000] {
            let actual =
                try_render_note_window(&events, start..30_000, &patch, 8_000, 142.0, None, None)
                    .unwrap()
                    .unwrap();
            assert!(
                actual
                    .iter()
                    .zip(&reference[start * 2..])
                    .all(|(a, b)| a.to_bits() == b.to_bits()),
                "start {start}"
            );
        }
        patch.lfo_smooth = 0.8;
        assert!(
            try_render_note_window(&events, 6_000..12_000, &patch, 8_000, 142.0, None, None)
                .unwrap()
                .is_none()
        );
    }

    #[test]
    fn note_window_declines_patch_or_midi_history_and_honors_cancellation() {
        let events = [note(0, 64, 102), note(112, 64, 0)];
        let events: Vec<_> = events.iter().collect();
        let base = SynthPatch::default();
        for patch in [
            SynthPatch {
                monophonic: true,
                lfo_pitch_cents: 15.0,
                ..base.clone()
            },
            SynthPatch {
                lfo_pitch_cents: 15.0,
                lfo_retrigger: true,
                ..base.clone()
            },
            SynthPatch {
                sustain: f64::NAN,
                ..base.clone()
            },
        ] {
            assert!(
                try_render_note_window(&events, 110..221, &patch, 48_000, 120.0, None, None)
                    .unwrap()
                    .is_none()
            );
        }

        let bend = MidiEvent {
            time_samples: 70,
            event: MidiMessage::PitchBend {
                channel: 0,
                value: 1000,
            },
            track_index: 0,
        };
        assert!(
            try_render_note_window(
                &[events[0], &bend, events[1]],
                110..221,
                &base,
                48_000,
                120.0,
                None,
                None
            )
            .unwrap()
            .is_none()
        );
        let cancelled = AtomicBool::new(true);
        assert!(
            try_render_note_window(
                &events,
                110..221,
                &base,
                48_000,
                120.0,
                Some(&cancelled),
                None
            )
            .is_err()
        );
    }

    #[test]
    fn pending_trim_matches_the_calibrated_slice_of_a_held_note() {
        let events = [note(202, 48, 110), off(3_709, 48)];
        let events: Vec<_> = events.iter().collect();
        let patch = SynthPatch::default();
        let db = -5.5;
        let calibrated = SynthPatch {
            loudness_gain: 10.0_f64.powf(db / 20.0),
            ..patch.clone()
        };
        let range = 3_187..4_007;
        let reference = render_track_with_patch(&events, range.end, 48_000, calibrated, 120.0);
        let calls = std::cell::Cell::new(0);
        let resolve = || {
            calls.set(calls.get() + 1);
            db
        };
        let actual = try_render_note_window(
            &events,
            range.clone(),
            &patch,
            48_000,
            120.0,
            None,
            Some(&resolve),
        )
        .unwrap()
        .unwrap();
        assert_eq!(calls.get(), 1);
        assert!(
            actual
                .iter()
                .map(|v| v.to_bits())
                .eq(reference[range.start * 2..range.end * 2]
                    .iter()
                    .map(|v| v.to_bits()))
        );
    }
}
