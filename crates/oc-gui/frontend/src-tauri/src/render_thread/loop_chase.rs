//! Event state for re-entering a loop without rendering its full prefix.

use super::*;
use oc_dsl::performance::ChannelCommand;
use oc_synth::{
    performance::ScheduledCommand,
    synth::{MAX_VOICES, NativeVoiceEvent},
};
use std::collections::VecDeque;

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
    voice_counts: [usize; SOUNDING_CHANNELS],
    all_sound_off_clears_sustain: bool,
}

impl ChaseState {
    fn new(all_sound_off_clears_sustain: bool) -> Self {
        Self {
            all_sound_off_clears_sustain,
            ..Self::default()
        }
    }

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
                    self.remove_voice(VoiceKey::Native(old));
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
                        if self.all_sound_off_clears_sustain
                            && let Some(pedal) = self.pedal.get_mut(usize::from(*channel))
                        {
                            *pedal = false;
                            self.controls.remove(&Control::Cc(*channel, 64));
                        }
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
        self.remove_voice(key);
        if let Some(count) = self.voice_counts.get_mut(usize::from(channel)) {
            *count += 1;
        }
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

    fn remove_voice(&mut self, key: VoiceKey) {
        if let Some(voice) = self.voices.remove(&key)
            && let Some(count) = self.voice_counts.get_mut(usize::from(voice.channel))
        {
            *count -= 1;
        }
    }

    fn note_off(&mut self, key: VoiceKey, index: usize) {
        if let Some(voice) = self.voices.get_mut(&key) {
            if self.pedal.get(usize::from(voice.channel)) == Some(&true) {
                voice.off.get_or_insert(index);
            } else {
                self.remove_voice(key);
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
        self.voices.retain(|_, voice| {
            let keep = retain(voice);
            if !keep && let Some(count) = self.voice_counts.get_mut(usize::from(voice.channel)) {
                *count -= 1;
            }
            keep
        });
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

fn performance_message(command: &ScheduledCommand) -> MidiMessage {
    let channel = command.channel;
    // Select with the same MIDI rules as a score lane. Dispatch the
    // original command so performance note-offs retain their velocity.
    match command.message {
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
    }
}

mod seek_controls;
mod sustain;
pub(super) use seek_controls::SeekControls;
pub(super) use sustain::SustainHistory;

const EVENTS_PER_TURN: usize = 512;

struct LaneScan {
    score: ChaseState,
    performance: ChaseState,
    score_pos: usize,
    performance_pos: usize,
    score_end: usize,
    performance_end: usize,
}

impl LaneScan {
    fn new(source: &SmartSource, score_end: usize, performance_end: usize) -> Self {
        let clears_pedal = source.all_sound_off_clears_sustain();
        Self {
            score: ChaseState::new(clears_pedal),
            performance: ChaseState::new(clears_pedal),
            score_pos: 0,
            performance_pos: 0,
            score_end,
            performance_end,
        }
    }

    fn advance(&mut self, state: &RenderState, lane: usize, budget: usize) -> bool {
        let end = self.score_pos.saturating_add(budget).min(self.score_end);
        for &index in &state.events_by_track[lane][self.score_pos..end] {
            self.score.push(index, &state.events[index].event);
        }
        let remaining = budget - (end - self.score_pos);
        self.score_pos = end;
        let end = self
            .performance_pos
            .saturating_add(remaining)
            .min(self.performance_end);
        for index in self.performance_pos..end {
            let command = &state.performance_events[lane][index];
            self.performance.push(index, &performance_message(command));
        }
        self.performance_pos = end;
        self.score_pos == self.score_end && end == self.performance_end
    }

    fn finish(self) -> LaneChase {
        LaneChase {
            score_end: self.score_end,
            performance_end: self.performance_end,
            score: self.score.events(),
            performance: self.performance.events(),
        }
    }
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
    scan: Option<LaneScan>,
}

#[derive(Default)]
pub(super) struct ReplayCursor {
    lane: usize,
    offset: usize,
}

pub(super) struct JoiningLane {
    lane: usize,
    frame: u64,
    stage: JoinStage,
}

enum JoinStage {
    Scan(Box<LaneScan>),
    Deliver(LaneChase, usize),
}

impl RenderState {
    /// A deferred lane may join after its slot in an unfinished rewind.
    pub(super) fn replay_channel_state(&mut self, lane: usize) -> Result<(), String> {
        let frame = match &self.loop_replay {
            Some(cursor) if lane < cursor.lane => self.seek_target.unwrap_or(self.dsp_cursor),
            _ => self.dsp_cursor,
        };
        let scan = LaneScan::new(
            &self.renderers[lane],
            self.track_event_cursors[lane],
            self.performance_cursors[lane],
        );
        self.joining_lane = Some(JoiningLane {
            lane,
            frame,
            stage: JoinStage::Scan(Box::new(scan)),
        });
        self.resume_joining_lane()
    }

    pub(super) fn resume_joining_lane(&mut self) -> Result<(), String> {
        let mut job = self.joining_lane.take().expect("admitted lane");
        let (events, offset) = match job.stage {
            JoinStage::Scan(mut scan) => {
                if !scan.advance(self, job.lane, EVENTS_PER_TURN) {
                    job.stage = JoinStage::Scan(scan);
                    self.joining_lane = Some(job);
                    return Ok(());
                }
                (scan.finish(), 0)
            }
            JoinStage::Deliver(events, offset) => (events, offset),
        };
        if let Some(next) = self.dispatch_lane_chase(job.lane, job.frame, &events, offset)? {
            job.stage = JoinStage::Deliver(events, next);
            self.joining_lane = Some(job);
        }
        Ok(())
    }

    /// Prepare one lane in slices. Use spare lookahead before the first seam.
    pub(super) fn prepare_loop_slice(&mut self, frame: u64) -> bool {
        if self
            .loop_chase
            .as_ref()
            .is_some_and(|chase| chase.frame != frame)
        {
            self.loop_chase = None;
        }
        let mut chase = self.loop_chase.take().unwrap_or_else(|| LoopChase {
            frame,
            lanes: Vec::new(),
            scan: None,
        });
        let lane = chase.lanes.len();
        if lane < self.renderers.len() {
            let scan = chase.scan.get_or_insert_with(|| {
                let score_end = self.events_by_track[lane]
                    .partition_point(|&index| self.events[index].time_samples < frame);
                let performance_end =
                    self.performance_events[lane].partition_point(|event| event.sample < frame);
                LaneScan::new(&self.renderers[lane], score_end, performance_end)
            });
            if scan.advance(self, lane, EVENTS_PER_TURN) {
                chase
                    .lanes
                    .push(chase.scan.take().expect("active lane scan").finish());
            }
        }
        self.loop_chase = Some(chase);
        lane < self.renderers.len()
    }

    pub(super) fn restore_loop_chase(&mut self, frame: u64) -> Result<(), String> {
        self.seek_target = Some(frame);
        self.preroll_deadline = None;
        self.loop_replay = Some(ReplayCursor::default());
        self.resume_loop_chase(frame)
    }

    #[cfg(test)]
    pub(super) fn drain_loop_chase(&mut self) {
        for _ in 0..1000 {
            if self.loop_replay.is_none() {
                return;
            }
            self.resume_loop_chase(self.seek_target.unwrap()).unwrap();
        }
        panic!("loop chase did not finish");
    }

    /// Yield to the command pump after one scan slice or one delivery batch.
    pub(super) fn resume_loop_chase(&mut self, frame: u64) -> Result<(), String> {
        if self.prepare_loop_slice(frame) {
            return Ok(());
        }
        let chase = self.loop_chase.take().expect("prepared loop");
        let mut cursor = self.loop_replay.take().expect("loop replay in progress");
        if let Some(events) = chase.lanes.get(cursor.lane) {
            let lane = cursor.lane;
            let pending = self.deferred.as_ref().is_some_and(|d| d.is_pending(lane));
            if !pending
                && let Some(next) = self.dispatch_lane_chase(lane, frame, events, cursor.offset)?
            {
                cursor.offset = next;
            } else {
                self.track_event_cursors[lane] = events.score_end;
                self.performance_cursors[lane] = events.performance_end;
                cursor.lane += 1;
                cursor.offset = 0;
            }
        }
        if cursor.lane == chase.lanes.len() {
            self.render_cursor = frame;
            self.dsp_cursor = frame;
            self.seek_target = None;
            self.history_gaps.fill(true);
            self.history_graph_gap = true;
        } else {
            self.loop_replay = Some(cursor);
        }
        self.loop_chase = Some(chase);
        Ok(())
    }

    fn dispatch_lane_chase(
        &mut self,
        lane: usize,
        frame: u64,
        chase: &LaneChase,
        offset: usize,
    ) -> Result<Option<usize>, String> {
        enum Event<'a> {
            Score(&'a MidiMessage),
            Performance(&'a ScheduledCommand),
        }
        let source = &mut self.renderers[lane];
        if offset == 0 {
            source.set_project_frame(frame);
        }
        let sounding = lane_sounding(&mut self.sounding, lane);
        let count = chase.score.len() + chase.performance.len();
        let batch = source.chase_batch_messages();
        let end = (offset + batch.unwrap_or(EVENTS_PER_TURN)).min(count);
        for index in offset..end {
            let event = if let Some(&score) = chase.score.get(index) {
                Event::Score(&self.events[score].event)
            } else {
                let command = chase.performance[index - chase.score.len()];
                Event::Performance(&self.performance_events[lane][command])
            };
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
        Ok((end < count).then_some(end))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn all_sound_off_clears_chased_sustain_only_for_sources_that_reset_it() {
        let cc = |channel, controller, value| MidiMessage::ControlChange {
            channel,
            controller,
            value,
        };
        let on = |channel| MidiMessage::NoteOn {
            channel,
            note: 60,
            velocity: 100,
        };
        let off = |channel| MidiMessage::NoteOff { channel, note: 60 };
        let events = [
            cc(0, 64, 127),
            cc(1, 64, 127),
            on(0),
            off(0),
            cc(0, 120, 0),
            on(0),
            off(0),
            on(1),
            off(1),
        ];

        let mut clears_pedal = ChaseState::new(true);
        let mut keeps_pedal = ChaseState::new(false);
        for (index, event) in events.iter().enumerate() {
            clears_pedal.push(index, event);
            keeps_pedal.push(index, event);
        }
        assert_eq!(clears_pedal.events(), [1, 7, 8]);
        assert_eq!(keeps_pedal.events(), [0, 1, 5, 6, 7, 8]);
    }

    #[test]
    fn open_synth_loop_chase_does_not_revive_notes_released_after_all_sound_off() {
        let score = oc_dsl::parse(
            r#"@project
  tempo: 120
@preset p | source: builtin, plugin: "builtin.open_synth"
  params: {amp.release: 0.02s, amp.sustain: 0.9, control_brightness_cc: 120}
@track keys | preset: p, instrument: synth/lead
  automation: sustain {1:1=100%}
  automation: brightness {1:2=0%}
  @phrase lead [1:3 - 1:4]
    C4 q mf
"#,
        )
        .unwrap();
        let performance = oc_dsl::parse(
            r#"@project
  tempo: 120
@preset p | source: builtin, plugin: "builtin.open_synth"
  params: {amp.release: 0.02s, amp.sustain: 0.9}
@track keys | preset: p, instrument: synth/lead
  performance: { @0 ch0 cc 64 127; @1 ch0 cc 120 0; @2 ch0 note_on 60 90; @3 ch0 note_off 60 0; }
"#,
        )
        .unwrap();
        let region = LoopRegion {
            start: 20_000,
            end: 20_256,
        };

        for project in [score, performance] {
            let mut state = RenderState::new(8_000);
            state.load_project(&project, PathBuf::new()).unwrap();
            state.start_playing();
            let mut heard_note = false;
            while state.render_cursor < region.start {
                let frames = (region.start - state.render_cursor).min(CHUNK_FRAMES as u64);
                let prefix = state.render_chunk(frames as usize);
                assert_eq!(prefix.len(), frames as usize * 2);
                heard_note |= prefix.iter().any(|sample| sample.abs() > 0.001);
            }
            assert!(heard_note);
            let frames = (region.end - region.start) as usize;
            let reference = state.render_chunk(frames);
            assert_eq!(reference.len(), frames * 2);
            assert!(reference.iter().all(|sample| sample.abs() < 0.001));

            state.begin_seek(SeekTarget::LoopStart(region)).unwrap();
            state.drain_loop_chase();
            let head = state.render_chunk(frames);
            assert_eq!(head.len(), reference.len());
            assert!(head.iter().all(|sample| sample.abs() < 0.001));
        }
    }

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
        state.begin_seek(SeekTarget::LoopStart(region)).unwrap();
        let scan = state.loop_chase.as_ref().unwrap().scan.as_ref().unwrap();
        assert_eq!(scan.performance_pos, EVENTS_PER_TURN);
        assert_eq!(state.dsp_cursor, 0);
        state.seek_to(0).unwrap();
        assert!(state.loop_replay.is_none());
        while state.prepare_loop_slice(region.start) {}
        state.begin_seek(SeekTarget::LoopStart(region)).unwrap();
        assert_eq!(state.loop_replay.as_ref().unwrap().offset, 128);
        // Discard the partially delivered batch before a fresh pass.
        state.seek_to(0).unwrap();
        assert!(state.loop_replay.is_none());
        state.performance_cursors[0] = 1281;
        state.replay_channel_state(0).unwrap();
        assert!(state.joining_lane.is_some());
        while state.joining_lane.is_some() {
            state.resume_joining_lane().unwrap();
        }
        state.rewind_for_seek().unwrap();
        for _ in 0..2 {
            state.begin_seek(SeekTarget::LoopStart(region)).unwrap();
            assert!(state.loop_replay.is_some(), "hosted batches must yield");
            state.drain_loop_chase();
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
            let mut state = ChaseState::new(true);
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
