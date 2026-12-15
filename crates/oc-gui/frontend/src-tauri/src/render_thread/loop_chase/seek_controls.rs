//! Locate controls at an ordinary seek destination without scanning its note prefix.

use super::*;

#[derive(Default)]
struct ControlIndex(HashMap<Control, Vec<usize>>);

impl ControlIndex {
    fn push(&mut self, index: usize, message: &MidiMessage) {
        let key = match message {
            MidiMessage::ProgramChange { channel, .. } => Control::Program(*channel),
            MidiMessage::PitchBend { channel, .. } => Control::Bend(*channel),
            MidiMessage::ChannelPressure { channel, .. } => Control::Pressure(*channel),
            MidiMessage::ControlChange {
                channel,
                controller,
                ..
            }
            | MidiMessage::ControlChange14 {
                channel,
                controller,
                ..
            } => Control::Cc(*channel, *controller),
            MidiMessage::PluginParam { name, .. } => Control::Parameter(name.clone()),
            _ => return,
        };
        self.0.entry(key).or_default().push(index);
    }

    fn between(&self, start: usize, end: usize, include_parameters: bool) -> Vec<usize> {
        let latest = |events: &[usize], end| {
            events
                .partition_point(|&index| index < end)
                .checked_sub(1)
                .map(|i| events[i])
        };
        let mut controls = Vec::with_capacity(self.0.len());
        for (key, events) in &self.0 {
            if !include_parameters && matches!(key, Control::Parameter(_)) {
                continue;
            }
            let Some(index) = latest(events, end).filter(|&index| index >= start) else {
                continue;
            };
            if let Control::Program(channel) = *key {
                // Select the bank the program change consumed, even if
                // another bank selection is pending at the destination.
                for cc in [0, 32] {
                    if let Some(bank) = self.0.get(&Control::Cc(channel, cc))
                        && let Some(bank_index) = latest(bank, index).filter(|&i| i >= start)
                    {
                        controls.push(bank_index);
                    }
                }
            }
            controls.push(index);
        }
        controls.sort_unstable();
        controls.dedup();
        controls
    }
}

#[derive(Default)]
pub(in crate::render_thread) struct SeekControls {
    score: ControlIndex,
    performance: ControlIndex,
}

impl RenderState {
    pub(in crate::render_thread) fn seek_controls_for_lane(&self, lane: usize) -> SeekControls {
        let mut controls = SeekControls::default();
        for (i, &index) in self.events_by_track[lane].iter().enumerate() {
            controls.score.push(i, &self.events[index].event);
        }
        for (index, command) in self.performance_events[lane].iter().enumerate() {
            controls
                .performance
                .push(index, &performance_message(command));
        }
        controls
    }

    pub(in crate::render_thread) fn restore_reduced_seek_lane(
        &mut self,
        lane: usize,
        frame: u64,
    ) -> Result<(), String> {
        let transport = self
            .transport
            .as_ref()
            .map(|t| t.at_sample(self.dsp_cursor));
        if !self.renderers[lane].rewind_from(transport) {
            self.rebuild_source(lane)?;
        }
        lane_sounding(&mut self.sounding, lane).fill(0);
        self.source_chains[lane].reset();
        self.source_delays[lane]
            .iter_mut()
            .for_each(|sample| *sample = 0.0);
        for delay in &mut self.aux_delays[lane] {
            delay.iter_mut().for_each(|sample| *sample = 0.0);
        }
        self.install_seek_controls(lane, frame, 0, 0, true)
    }

    pub(in crate::render_thread) fn restore_skipped_seek_lane(
        &mut self,
        lane: usize,
        frame: u64,
    ) -> Result<(), String> {
        let source = &mut self.renderers[lane];
        let words = lane_sounding(&mut self.sounding, lane);
        let performance = !self.performance_events[lane].is_empty();
        let batch = source.chase_batch_messages();
        let transport = self.transport.as_ref();
        let output = &mut self.source_outputs[lane];
        let sample_rate = self.sample_rate;
        let mut queued = 0;
        let flush = |source: &mut SmartSource, output: &mut SourceOutput| -> Result<(), String> {
            let transport = transport
                .expect("loaded source has a transport")
                .at_sample(frame.saturating_sub(1));
            source.render_into(1, sample_rate, transport, output);
            if source.processing_failed() {
                return Err("Hosted instrument failed while releasing seek notes".into());
            }
            Ok(())
        };
        for (word_index, word) in words.iter_mut().enumerate() {
            let mut active = std::mem::take(word);
            while active != 0 {
                let index = word_index * 64 + active.trailing_zeros() as usize;
                active &= active - 1;
                let channel = (index / SOUNDING_NOTES) as u8;
                let note = (index % SOUNDING_NOTES) as u8;
                if performance {
                    source.send_performance_at(
                        &ScheduledCommand {
                            sample: frame,
                            channel,
                            message: ChannelCommand::NoteOff { note, velocity: 0 },
                        },
                        0,
                        1,
                    )?;
                } else {
                    source.send(&MidiMessage::NoteOff { channel, note })?;
                }
                if let Some(batch) = batch {
                    queued += 1;
                    if queued == batch {
                        flush(source, output)?;
                        queued = 0;
                    }
                }
            }
        }
        if queued != 0 {
            flush(source, output)?;
        }
        self.install_seek_controls(
            lane,
            frame,
            self.track_event_cursors[lane],
            self.performance_cursors[lane],
            false,
        )
    }

    fn install_seek_controls(
        &mut self,
        lane: usize,
        frame: u64,
        score_start: usize,
        performance_start: usize,
        include_parameters: bool,
    ) -> Result<(), String> {
        let score_events = &self.events_by_track[lane];
        let score_end =
            score_events.partition_point(|&index| self.events[index].time_samples < frame);
        let performance_end =
            self.performance_events[lane].partition_point(|command| command.sample < frame);
        let controls = &self.seek_controls[lane];
        let chase = LaneChase {
            score_end,
            performance_end,
            score: controls
                .score
                .between(score_start, score_end, include_parameters)
                .iter()
                .map(|&position| score_events[position])
                .collect(),
            performance: controls
                .performance
                .between(performance_start, performance_end, false),
        };
        self.track_event_cursors[lane] = score_end;
        self.performance_cursors[lane] = performance_end;
        let mut offset = 0;
        while let Some(next) = self.dispatch_lane_chase(lane, frame, &chase, offset)? {
            offset = next;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn control_index_retains_the_program_bank_and_excludes_destination_events() {
        let cc = |controller, value| MidiMessage::ControlChange {
            channel: 0,
            controller,
            value,
        };
        let mut index = ControlIndex::default();
        index.push(2, &cc(0, 3));
        index.push(3, &cc(32, 11));
        index.push(
            5,
            &MidiMessage::ProgramChange {
                channel: 0,
                program: 29,
            },
        );
        index.push(10, &cc(0, 6));
        index.push(20, &cc(1, 109));
        for i in 21..20_000 {
            index.push(
                i,
                &MidiMessage::NoteOn {
                    channel: 0,
                    note: 60,
                    velocity: 100,
                },
            );
        }
        index.push(20_000, &cc(1, 0));
        assert_eq!(index.between(0, 20_000, false), [2, 3, 5, 10, 20]);
        assert_eq!(index.between(4, 20_000, false), [5, 10, 20]);
        assert_eq!(index.between(21, 20_001, false), [20_000]);
    }
}
