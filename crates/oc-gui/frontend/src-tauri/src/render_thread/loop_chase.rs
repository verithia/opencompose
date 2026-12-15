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

fn score_chase<'a>(events: impl Iterator<Item = (usize, &'a MidiMessage)>) -> Vec<usize> {
    let mut state = ChaseState::default();
    for (index, event) in events {
        state.push(index, event);
    }
    state.events()
}

fn performance_chase(events: &[ScheduledCommand]) -> Vec<usize> {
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
    /// Catch a newly admitted lane up to the current DSP cursor.
    pub(super) fn replay_channel_state(&mut self, lane: usize) -> Result<(), String> {
        let score_end = self.track_event_cursors[lane];
        let performance_end = self.performance_cursors[lane];
        let score = self.events_by_track[lane][..score_end]
            .iter()
            .map(|&index| (index, &self.events[index].event));
        let chase = LaneChase {
            score_end,
            performance_end,
            score: score_chase(score),
            performance: performance_chase(&self.performance_events[lane][..performance_end]),
        };
        self.dispatch_lane_chase(lane, self.dsp_cursor, &chase)
    }

    pub(super) fn restore_loop_chase(&mut self, frame: u64) -> Result<(), String> {
        let chase = self.loop_chase.take().unwrap_or_else(|| {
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
            self.dispatch_lane_chase(lane, frame, events)?;
        }
        self.loop_chase = Some(chase);
        self.render_cursor = frame;
        self.dsp_cursor = frame;
        self.seek_target = None;
        self.preroll_deadline = None;
        Ok(())
    }

    fn dispatch_lane_chase(
        &mut self,
        lane: usize,
        frame: u64,
        chase: &LaneChase,
    ) -> Result<(), String> {
        enum Event<'a> {
            Score(&'a MidiMessage),
            Performance(&'a ScheduledCommand),
        }
        let source = &mut self.renderers[lane];
        source.set_project_frame(frame);
        let sounding = lane_sounding(&mut self.sounding, lane);
        let events = chase
            .score
            .iter()
            .map(|&index| Event::Score(&self.events[index].event))
            .chain(
                chase
                    .performance
                    .iter()
                    .map(|&index| Event::Performance(&self.performance_events[lane][index])),
            );
        let count = chase.score.len() + chase.performance.len();
        let batch = source.chase_batch_messages();
        for (index, event) in events.enumerate() {
            match event {
                Event::Score(message) => {
                    source.send(message)?;
                    track_sounding(sounding, message);
                }
                Event::Performance(command) => {
                    source.send_performance_at(command, 0, 1)?;
                    track_sounding_command(sounding, command.channel, &command.message);
                }
            }
            if let Some(batch) = batch
                && ((index + 1).is_multiple_of(batch) || index + 1 == count)
            {
                // Deliver these events before submitting the first audible
                // block, which needs its full event capacity. The lane's own
                // output scratch is overwritten when the graph renders.
                let batches_left = (count - index - 1).div_ceil(batch) as u64;
                let transport = self
                    .transport
                    .as_ref()
                    .expect("a project with source lanes has a transport")
                    .at_sample(frame.saturating_sub(batches_left + 1));
                source.render_into(
                    1,
                    self.sample_rate,
                    transport,
                    &mut self.source_outputs[lane],
                );
                if source.processing_failed() {
                    return Err("Hosted instrument failed while restoring channel state".into());
                }
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_large_hosted_chase_leaves_the_first_audible_blocks_midi_queue_free() {
        use oc_dsl::performance::{PerformanceEvent, PerformanceTimeline};
        use oc_host::vst2::MAX_PENDING_MIDI;

        let _executor = oc_host::application_main::ApplicationMainExecutor::ensure_test_executor()
            .expect("test application executor");
        let mut project = oc_dsl::parse(
            "@project\n  tempo: 120\n@preset tone | source: vst2, plugin: \"test.fixture.vst2.tone\"\n\
             @track lead | preset: tone, instrument: synth/lead\n",
        )
        .unwrap();
        let mut events = Vec::new();
        for channel in 0..16 {
            for controller in (0..81).filter(|&controller| controller != 64) {
                events.push(PerformanceEvent {
                    quarter: events.len() as f64 / 1000.0,
                    channel,
                    message: ChannelCommand::ControlChange {
                        controller,
                        // CC7 sets the fixture gain. Keep the held tone audible.
                        value: if controller == 7 { 100 } else { 0 },
                    },
                });
            }
        }
        assert_eq!(events.len(), 1_280);
        events.push(PerformanceEvent {
            quarter: 2.0,
            channel: 0,
            message: ChannelCommand::NoteOn {
                note: 60,
                velocity: 100,
            },
        });
        // This valid burst leaves no room for restoration events in the
        // first audible block. The tone must already hold the chased key.
        events.extend((0..MAX_PENDING_MIDI).map(|_| PerformanceEvent {
            quarter: 5.0,
            channel: 0,
            message: ChannelCommand::ControlChange {
                controller: 1,
                value: 0,
            },
        }));
        events.push(PerformanceEvent {
            quarter: 6.0,
            channel: 0,
            message: ChannelCommand::NoteOff {
                note: 60,
                velocity: 0,
            },
        });
        project.tracks[0].performance = Some(PerformanceTimeline { events });

        let mut state = RenderState::new(8_000);
        state.load_project(&project, PathBuf::new()).unwrap();
        let region = LoopRegion {
            start: 20_000,
            end: 20_256,
        };
        state.start_playing();
        for _ in 0..2 {
            state.begin_seek(SeekTarget::LoopStart(region)).unwrap();
            assert_eq!(state.dsp_cursor, region.start);
            assert!(!state.processing_failed());
            let head = state.render_chunk(128);
            assert_eq!(head.len(), 256);
            assert!(head.iter().any(|sample| sample.abs() > 0.01));
            assert!(!state.processing_failed());
        }
    }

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
