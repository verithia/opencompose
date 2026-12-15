//! Event state for re-entering a loop without rendering its full prefix.

use super::*;
use oc_dsl::performance::ChannelCommand;
use oc_synth::{
    performance::ScheduledCommand,
    synth::{MAX_VOICES, NativeVoiceEvent},
};

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum VoiceKey {
    Midi(u8, u8),
    Native(u64),
}

struct Voice {
    channel: u8,
    on: usize,
    off: Option<usize>,
    pitch: Option<usize>,
}

#[derive(PartialEq, Eq, Hash)]
enum Control {
    Program(u8),
    Bend(u8),
    Pressure(u8),
    Cc(u8, u8),
    PolyPressure(u8, u8),
    NoteExpression(u8, u8, String),
    Parameter(String),
}

impl Control {
    fn note_expression_on(&self, channel: u8) -> bool {
        matches!(*self, Self::PolyPressure(ch, _) | Self::NoteExpression(ch, _, _) if ch == channel)
    }
}

#[derive(Default)]
struct ChaseState {
    controls: HashMap<Control, usize>,
    program_banks: HashMap<u8, [Option<usize>; 2]>,
    voices: HashMap<VoiceKey, Voice>,
    native_tokens: VecDeque<u64>,
    pedal: [bool; SOUNDING_CHANNELS],
}

impl ChaseState {
    fn push(&mut self, index: usize, event: &MidiMessage) {
        use MidiMessage::*;
        let control = match event {
            NoteOn {
                channel,
                note,
                velocity,
            } if *velocity > 0 => {
                self.note_on(VoiceKey::Midi(*channel, *note), *channel, index);
                return;
            }
            NoteOn { channel, note, .. } | NoteOff { channel, note } => {
                self.note_off(VoiceKey::Midi(*channel, *note), index);
                return;
            }
            NativeVoice(NativeVoiceEvent::On { token, channel, .. }) => {
                if self.native_tokens.len() == MAX_VOICES
                    && let Some(old) = self.native_tokens.pop_front()
                {
                    self.voices.remove(&VoiceKey::Native(old));
                }
                self.native_tokens.push_back(*token);
                self.note_on(VoiceKey::Native(*token), *channel, index);
                return;
            }
            NativeVoice(NativeVoiceEvent::Off { token }) => {
                self.note_off(VoiceKey::Native(*token), index);
                return;
            }
            NativeVoice(NativeVoiceEvent::Pitch { token, .. }) => {
                if let Some(voice) = self.voices.get_mut(&VoiceKey::Native(*token)) {
                    voice.pitch = Some(index);
                }
                return;
            }
            ProgramChange { channel, .. } => {
                // Bank selection takes effect at the program change. Keep
                // that bank and any later selection for the next change.
                self.program_banks.insert(
                    *channel,
                    [0, 32].map(|cc| self.controls.get(&Control::Cc(*channel, cc)).copied()),
                );
                Control::Program(*channel)
            }
            PitchBend { channel, .. } => Control::Bend(*channel),
            ChannelPressure { channel, .. } => Control::Pressure(*channel),
            PolyPressure { channel, note, .. } => Control::PolyPressure(*channel, *note),
            NoteExpression {
                channel,
                note,
                expression,
                ..
            } => Control::NoteExpression(*channel, *note, expression.clone()),
            PluginParam { name, .. } => Control::Parameter(name.clone()),
            ControlChange14 {
                channel,
                controller,
                ..
            } => Control::Cc(*channel, *controller),
            ControlChange {
                channel,
                controller,
                value,
            } => {
                match controller {
                    64 => self.set_pedal(*channel, *value >= 64),
                    120 => {
                        self.retain_voices(|voice| voice.channel != *channel);
                        return;
                    }
                    121 => {
                        self.set_pedal(*channel, false);
                        self.controls
                            .retain(|control, _| !control.note_expression_on(*channel));
                    }
                    123 => {
                        let pedal = self.pedal_down(*channel);
                        self.retain_voices(|voice| {
                            if voice.channel != *channel {
                                return true;
                            }
                            if pedal && voice.off.is_none() {
                                voice.off = Some(index);
                            }
                            pedal
                        });
                        return;
                    }
                    _ => {}
                }
                Control::Cc(*channel, *controller)
            }
        };
        self.controls.insert(control, index);
    }

    fn note_on(&mut self, key: VoiceKey, channel: u8, index: usize) {
        self.voices.insert(
            key,
            Voice {
                channel,
                on: index,
                off: None,
                pitch: None,
            },
        );
    }

    fn note_off(&mut self, key: VoiceKey, index: usize) {
        if let Some(voice) = self.voices.get_mut(&key) {
            if self.pedal.get(usize::from(voice.channel)) == Some(&true) {
                voice.off.get_or_insert(index);
            } else {
                self.voices.remove(&key);
                if let VoiceKey::Native(token) = key {
                    self.native_tokens.retain(|&stored| stored != token);
                }
            }
        }
    }

    fn pedal_down(&self, channel: u8) -> bool {
        self.pedal.get(usize::from(channel)) == Some(&true)
    }

    fn set_pedal(&mut self, channel: u8, engaged: bool) {
        if let Some(pedal) = self.pedal.get_mut(usize::from(channel)) {
            *pedal = engaged;
        }
        if !engaged {
            self.retain_voices(|voice| voice.channel != channel || voice.off.is_none());
        }
    }

    fn retain_voices(&mut self, mut retain: impl FnMut(&mut Voice) -> bool) {
        self.voices.retain(|_, voice| retain(voice));
        self.native_tokens
            .retain(|&token| self.voices.contains_key(&VoiceKey::Native(token)));
    }

    fn events(self) -> Vec<usize> {
        let mut controls = Vec::new();
        let mut notes = Vec::new();
        for (kind, index) in self.controls {
            if matches!(
                kind,
                Control::PolyPressure(..) | Control::NoteExpression(..)
            ) {
                notes.push(index);
            } else {
                controls.push(index);
            }
        }
        controls.extend(self.program_banks.into_values().flatten().flatten());
        controls.sort_unstable();
        controls.dedup();
        for voice in self.voices.into_values() {
            notes.extend(
                [Some(voice.on), voice.off, voice.pitch]
                    .into_iter()
                    .flatten(),
            );
        }
        notes.sort_unstable();
        notes.dedup();
        controls.extend(notes);
        controls
    }
}

pub(super) fn score_chase<'a>(
    events: impl Iterator<Item = (usize, &'a MidiMessage)>,
) -> Vec<usize> {
    let mut state = ChaseState::default();
    for (index, event) in events {
        state.push(index, event);
    }
    state.events()
}

pub(super) fn performance_chase(events: &[ScheduledCommand]) -> Vec<usize> {
    let mut state = ChaseState::default();
    for (index, command) in events.iter().enumerate() {
        let channel = command.channel;
        // Select with the same MIDI rules as a score lane. Dispatch the
        // original command so performance note-offs retain their velocity.
        let event = match command.message {
            ChannelCommand::NoteOn { note, velocity } => MidiMessage::NoteOn {
                channel,
                note,
                velocity,
            },
            ChannelCommand::NoteOff { note, .. } => MidiMessage::NoteOff { channel, note },
            ChannelCommand::ControlChange { controller, value } => MidiMessage::ControlChange {
                channel,
                controller,
                value,
            },
            ChannelCommand::ProgramChange { program } => {
                MidiMessage::ProgramChange { channel, program }
            }
            ChannelCommand::PitchBend { value } => MidiMessage::PitchBend { channel, value },
            ChannelCommand::ChannelPressure { pressure } => {
                MidiMessage::ChannelPressure { channel, pressure }
            }
            ChannelCommand::PolyPressure { note, pressure } => MidiMessage::PolyPressure {
                channel,
                note,
                pressure,
            },
        };
        state.push(index, &event);
    }
    state.events()
}

struct LaneChase {
    score_end: usize,
    performance_end: usize,
    score: Vec<usize>,
    performance: Vec<usize>,
}

pub(super) struct LoopChase {
    pub(super) frame: u64,
    lanes: Vec<LaneChase>,
}

impl RenderState {
    pub(super) fn restore_loop_chase(&mut self, frame: u64) -> Result<(), String> {
        let chase = self.loop_chase.get_or_insert_with(|| {
            let lanes = self
                .events_by_track
                .iter()
                .zip(&self.performance_events)
                .map(|(score, performance)| {
                    let score_end =
                        score.partition_point(|&event| self.events[event].time_samples < frame);
                    let performance_end = performance.partition_point(|event| event.sample < frame);
                    LaneChase {
                        score_end,
                        performance_end,
                        score: score_chase(
                            score[..score_end]
                                .iter()
                                .map(|&event| (event, &self.events[event].event)),
                        ),
                        performance: performance_chase(&performance[..performance_end]),
                    }
                })
                .collect();
            LoopChase { frame, lanes }
        });
        debug_assert_eq!(chase.frame, frame);
        for (lane, events) in chase.lanes.iter().enumerate() {
            self.track_event_cursors[lane] = events.score_end;
            self.performance_cursors[lane] = events.performance_end;
            if self
                .deferred
                .as_ref()
                .is_some_and(|deferred| deferred.is_pending(lane))
            {
                continue;
            }
            let source = &mut self.renderers[lane];
            source.set_project_frame(frame);
            let sounding = lane_sounding(&mut self.sounding, lane);
            for &index in &events.score {
                let event = &self.events[index].event;
                source.send(event)?;
                track_sounding(sounding, event);
            }
            for &index in &events.performance {
                let command = &self.performance_events[lane][index];
                source.send_performance_at(command, 0, 1)?;
                track_sounding_command(sounding, command.channel, &command.message);
            }
        }
        self.render_cursor = frame;
        self.dsp_cursor = frame;
        self.seek_target = None;
        self.preroll_deadline = None;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn short_native_notes_do_not_evict_a_held_bass_from_the_loop_chase() {
        let native_on = |token, channel, note| {
            MidiMessage::NativeVoice(NativeVoiceEvent::On {
                token,
                channel,
                note,
                velocity: 100,
            })
        };
        let native_off = |token| MidiMessage::NativeVoice(NativeVoiceEvent::Off { token });
        let cc = |controller, value| MidiMessage::ControlChange {
            channel: 1,
            controller,
            value,
        };

        for release in [None, Some(64), Some(120), Some(121), Some(123)] {
            let mut state = ChaseState::default();
            state.push(0, &native_on(1, 0, 36));
            for token in 2..=201 {
                if matches!(release, Some(64 | 121)) {
                    state.push(1, &cc(64, 127));
                }
                state.push(2, &native_on(token, 1, 60));
                match release {
                    None => state.push(3, &native_off(token)),
                    Some(cc_number @ (64 | 121)) => {
                        state.push(3, &native_off(token));
                        state.push(4, &cc(cc_number, 0));
                    }
                    Some(cc_number) => state.push(4, &cc(cc_number, 0)),
                }
            }
            assert!(state.native_tokens.iter().copied().eq([1]));
            assert!(state.events().contains(&0));
        }
    }
}
