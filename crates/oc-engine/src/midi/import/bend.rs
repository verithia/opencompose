//! Channel-local RPN selection, sensitivity and wheel state in SMF order.

use super::{MidiError, Progress, RawTrack, invalid_event};
use oc_dsl::controller::BendInterval;
use oc_dsl::midi::{BEND_RANGE_MAX_SEMITONES, DEFAULT_BEND_RANGE_SEMITONES};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Clone)]
pub(super) struct RawBend {
    pub tick: u64,
    pub channel: u8,
    pub interval: BendInterval,
    pub range: f64,
    derived: bool,
}

struct ChannelBend {
    selection: (u8, u8),
    coarse: u8,
    fine: u8,
    wheel: i16,
}

impl Default for ChannelBend {
    fn default() -> Self {
        Self {
            selection: (127, 127),
            coarse: DEFAULT_BEND_RANGE_SEMITONES as u8,
            fine: 0,
            wheel: 0,
        }
    }
}

impl ChannelBend {
    fn range(&self) -> f64 {
        self.sensitivity().min(BEND_RANGE_MAX_SEMITONES)
    }

    fn sensitivity(&self) -> f64 {
        f64::from(u16::from(self.coarse) * 100 + u16::from(self.fine)) / 100.0
    }

    fn control(
        &mut self,
        tick: u64,
        controller: u8,
        value: u8,
        source: &mut RawTrack,
        warnings: &mut Vec<String>,
    ) -> bool {
        match controller {
            101 => self.selection.0 = value,
            100 => self.selection.1 = value,
            // Selecting an NRPN deselects the registered parameter.
            99 | 98 => {
                self.selection = (127, 127);
                source.ignore(format!("cc_{controller}"));
            }
            6 | 38 if self.selection == (0, 0) => {
                let previous = self.range();
                if controller == 6 {
                    self.coarse = value;
                } else {
                    self.fine = value;
                }
                let raw = self.sensitivity();
                let range = self.range();
                let wheel = self.wheel;
                if raw > range {
                    source.ignore("bend_range_clamped");
                    warnings.push(format!(
                        "Clamped bend range {raw} st to {range} st at tick {tick}"
                    ));
                }
                // Moving the sensitivity while the wheel is displaced changes
                // the sounding pitch even without a new wheel message.
                if wheel != 0 && previous != range {
                    return true;
                }
            }
            _ => source.ignore(format!("cc_{controller}")),
        }
        false
    }
}

pub(super) enum Command {
    Control(u8, u8),
    Wheel(i16),
}

pub(super) struct BendInput {
    pub tick: u64,
    pub channel: u8,
    pub source_track: usize,
    pub command: Command,
}

#[derive(Default)]
struct Stream {
    state: ChannelBend,
    receivers: BTreeSet<usize>,
    writes: TickWrites,
}

#[derive(Default)]
struct TickWrites {
    tick: u64,
    parameter: Option<usize>,
    pitch: Option<usize>,
}

impl TickWrites {
    /// Independent parameter selection and wheel changes commute. A data
    /// entry that actually changes sensitivity touches both kinds of state.
    fn record(
        &mut self,
        tick: u64,
        channel: u8,
        source: usize,
        command: &Command,
        changes_range: bool,
    ) -> Result<(), MidiError> {
        if self.tick != tick {
            *self = Self {
                tick,
                ..Default::default()
            };
        }
        let conflicts = |owner: &mut Option<usize>| *owner.get_or_insert(source) != source;
        if (matches!(command, Command::Control(..)) && conflicts(&mut self.parameter))
            || ((changes_range || matches!(command, Command::Wheel(_)))
                && conflicts(&mut self.pitch))
        {
            return Err(invalid_event(
                0,
                format!(
                    "Ambiguous simultaneous pitch commands on channel {} at tick {tick}. Place the commands in one SMF track.",
                    channel + 1
                ),
            ));
        }
        Ok(())
    }
}

/// Parallel tracks address the same MIDI channels. Sequential tracks start
/// independent sequences. Within a track the stable ordering of commands is
/// significant even if several commands share a tick.
pub(super) fn resolve(
    tracks: &mut [RawTrack],
    mut inputs: Vec<BendInput>,
    parallel: bool,
    warnings: &mut Vec<String>,
    progress: &Progress<'_>,
) -> Result<(), MidiError> {
    if inputs.is_empty() {
        return Ok(());
    }
    let key = |track, channel| (if parallel { 0 } else { track }, channel);
    let mut streams = BTreeMap::<_, Stream>::new();
    if parallel {
        progress.charge_sort(inputs.len())?;
        inputs.sort_by_key(|input| input.tick);
        for track in tracks.iter() {
            for note in &track.notes {
                progress.check()?;
                streams
                    .entry(key(track.source_track, note.channel))
                    .or_default()
                    .receivers
                    .insert(track.source_track);
            }
        }
    }
    for BendInput {
        tick,
        channel,
        source_track,
        command,
    } in inputs
    {
        progress.check()?;
        let stream = streams.entry(key(source_track, channel)).or_default();
        if !parallel {
            stream.receivers.insert(source_track);
        }
        let state = &mut stream.state;
        let before = state.range();
        let derived = match command {
            Command::Wheel(wheel) => {
                state.wheel = wheel;
                false
            }
            Command::Control(controller, value) => {
                state.control(tick, controller, value, &mut tracks[source_track], warnings)
            }
        };
        stream.writes.record(
            tick,
            channel,
            source_track,
            &command,
            state.range() != before,
        )?;
        if !derived && matches!(command, Command::Control(..)) {
            continue;
        }
        // A wheel-only stream stays with the first wheel's source.
        if stream.receivers.is_empty() {
            stream.receivers.insert(source_track);
        }
        // The scanner has already charged the source controller or wheel.
        // Only a new point on an additional track consumes extra budget.
        let mut source_credit = true;
        for &receiver in &stream.receivers {
            progress.check()?;
            let bends = &mut tracks[receiver].bends;
            // A coarse/fine pair can create an intermediate derived anchor.
            // Preserve every explicitly authored wheel write at a tie.
            if bends
                .last()
                .is_some_and(|last| last.derived && last.tick == tick && last.channel == channel)
            {
                bends.pop();
            } else if source_credit {
                source_credit = false;
            } else {
                progress.charge_output(1, 0)?;
            }
            let range = state.range();
            bends.push(RawBend {
                tick,
                channel,
                range,
                derived,
                interval: BendInterval::from_wire(state.wheel, range),
            });
        }
    }
    for ((_, channel), stream) in streams {
        for receiver in stream.receivers {
            progress.check()?;
            tracks[receiver]
                .bend_ranges
                .insert(channel, stream.state.range());
        }
    }
    Ok(())
}
