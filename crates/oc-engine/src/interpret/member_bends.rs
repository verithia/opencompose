//! Combine instrument and note intervals while automatic MPE ownership is
//! known. This runs during preparation, before the ordinary MIDI event sort.

use super::*;
use oc_dsl::controller::BendInterval;
use oc_dsl::midi::{WIRE_CHANNEL_MAX, WIRE_CHANNEL_MIN, wire_to_channel};

pub(super) struct MemberBends {
    lane: Vec<(u64, BendInterval)>,
    notes: Vec<MemberNote>,
}

pub(super) struct MemberNote {
    channel: u8,
    start: u64,
    end: u64,
    voice_indices: (usize, usize),
    static_bend: BendInterval,
    explicit: bool,
    starts_with_wheel: bool,
    offsets: Vec<(u64, BendInterval)>,
}

impl MemberBends {
    pub(super) fn prepare(
        track: &Track,
        clock: &oc_dsl::timing::ProjectClock,
        settings: &InterpretSettings,
        profile: &InstrumentProfile,
    ) -> Result<Option<Self>, String> {
        if !settings.mpe.is_some_and(|mpe| mpe.enabled())
            && profile.mpe_channel_for_note(0).is_none()
        {
            return Ok(None);
        }
        let mut lane = Vec::new();
        for source in track.automation() {
            if source.muted
                || !oc_dsl::automation::is_pitch_bend_lane(&source.param)
                || profile.control_param(&source.param).is_some()
                || profile.control_cc14(&source.param).is_some()
                || profile.control_cc(&source.param).is_some()
            {
                continue;
            }
            for (sample, point) in lane_points(source, clock, settings.sample_rate)? {
                let interval =
                    BendInterval::from_point(&point.value).map_err(|error| error.to_string())?;
                lane.push((sample, interval));
            }
        }
        if lane.is_empty() {
            return Ok(None);
        }
        lane.sort_by_key(|&(time, _)| time);
        Ok(Some(Self {
            lane,
            notes: Vec::new(),
        }))
    }

    pub(super) fn note(
        &mut self,
        note: &NoteEvent,
        channel: u8,
        start: u64,
        end: u64,
        voice_indices: (usize, usize),
    ) -> Option<&mut MemberNote> {
        // An explicit note may use a number inside a zone. Its ownership
        // cannot be recovered from the channel number after lowering.
        let explicit = note.channel.is_some();
        self.notes.push(MemberNote {
            channel,
            start,
            end,
            voice_indices,
            static_bend: BendInterval::from_cents(note.pitch_bend.unwrap_or(0.0)),
            explicit,
            starts_with_wheel: note.pitch_bend.is_some()
                || note
                    .vibrato
                    .as_ref()
                    .is_some_and(|v| v.delay_s.unwrap_or(0.0) == 0.0),
            offsets: Vec::new(),
        });
        if explicit {
            None
        } else {
            self.notes.last_mut()
        }
    }

    pub(super) fn emit(
        mut self,
        track_index: usize,
        range: f64,
        zones: Option<MpeConfig>,
        track_start: usize,
        events: &mut Vec<MidiEvent>,
    ) -> Result<(), String> {
        let ownership = Ownership::from_events(zones, track_start, events);
        for note in &mut self.notes {
            ownership.apply_pedal(note);
        }
        ownership.check_master_entries(&self.notes, &self.lane, events)?;
        self.notes.sort_by_key(|n| (n.channel, n.start));
        let mut notes = self.notes.into_iter().peekable();
        while let Some(mut note) = notes.next() {
            // A member has one wheel. Plain automatic notes can share it,
            // but independent expression cannot be represented on that wire.
            while let Some(next) = notes.peek()
                && next.channel == note.channel
                && next.start < note.end
            {
                if note.explicit != next.explicit
                    || !note.offsets.is_empty()
                    || !next.offsets.is_empty()
                {
                    return Err(format!(
                        "MPE channel {} has overlapping notes requiring independent pitch wheels",
                        note.channel + 1
                    ));
                }
                note.end = note.end.max(next.end);
                notes.next();
            }
            if !note.explicit {
                let next = notes.peek().filter(|next| next.channel == note.channel);
                let master_reuse = ownership.master_reuse(&note, next);
                note.emit(&self.lane, next, master_reuse, track_index, range, events)?;
            }
        }
        Ok(())
    }
}

impl MemberNote {
    pub(super) fn offset(&mut self, time: u64, cents: f64) {
        if time < self.end {
            self.offsets.push((time, BendInterval::from_cents(cents)));
        }
    }

    /// A master can release while a centered note is still playing. Check
    /// the first independent movement, including a held interval at entry.
    fn first_bend(&self, lane: &[(u64, BendInterval)], nonzero: &[u64]) -> Option<u64> {
        if self.explicit {
            return None;
        }
        let center = BendInterval::from_cents(0.0);
        let entry = lane.partition_point(|&(time, _)| time < self.start);
        if lane.get(entry).is_none_or(|p| p.0 != self.start)
            && lane[..entry]
                .last()
                .is_some_and(|&(_, value)| value != center)
        {
            return Some(self.start);
        }
        let next = nonzero.partition_point(|&time| time < self.start);
        nonzero
            .get(next)
            .copied()
            .into_iter()
            .chain(
                self.offsets
                    .iter()
                    .filter_map(|&(time, value)| (value != center).then_some(time)),
            )
            .min()
            .filter(|&time| time < self.end)
    }

    fn emit(
        &self,
        lane: &[(u64, BendInterval)],
        next: Option<&Self>,
        master_reuse: bool,
        track_index: usize,
        range: f64,
        events: &mut Vec<MidiEvent>,
    ) -> Result<(), String> {
        let mut write =
            |time_samples, interval: BendInterval, offset: BendInterval| -> Result<(), String> {
                let combined =
                    BendInterval::from_semitones(interval.semitones() + offset.semitones());
                let value = combined.to_wire(range).map_err(|reason| {
                    format!(
                        "MPE member {} combined pitch at ±{range}st: {reason}",
                        self.channel + 1
                    )
                })?;
                events.push(MidiEvent {
                    time_samples,
                    track_index,
                    event: MidiMessage::PitchBend {
                        channel: self.channel,
                        value,
                    },
                });
                Ok(())
            };
        let center = BendInterval::from_cents(0.0);
        // Seek the held value, then visit only the anchors within this note.
        let first = lane.partition_point(|&(time, _)| time < self.start);
        let mut held = lane[..first]
            .last()
            .map_or(center, |&(_, interval)| interval);
        let mut anchors = lane[first..]
            .iter()
            .copied()
            .take_while(|&(time, _)| time < self.end)
            .peekable();
        let mut changes = self.offsets.iter().copied().peekable();
        let mut time = self.start;
        let mut offset = center;
        loop {
            // At a tie compose the new expression with the new lane value.
            // Multiple authored lane writes retain their relative order.
            let changed = changes.peek().is_some_and(|p| p.0 == time);
            while let Some((_, movement)) = changes.next_if(|p| p.0 == time) {
                offset = movement;
            }
            if anchors.peek().is_some_and(|p| p.0 == time) {
                while let Some((_, interval)) = anchors.next_if(|p| p.0 == time) {
                    held = interval;
                    write(time, held, offset)?;
                }
            } else if changed || (time == self.start && first > 0) {
                write(time, held, offset)?;
            }
            let Some(next_time) = anchors
                .peek()
                .map(|p| p.0)
                .into_iter()
                .chain(changes.peek().map(|p| p.0))
                .min()
            else {
                break;
            };
            time = next_time;
        }
        // Release removes this note's contribution, never a different
        // member's. Do not leak a held interval into a later explicit note.
        if self.end == u64::MAX {
            return Ok(());
        }
        if master_reuse || next.is_some_and(|n| n.explicit) {
            if !next.is_some_and(|n| n.start == self.end && n.starts_with_wheel)
                && (held != center || offset != center)
            {
                write(self.end, center, center)?;
            }
        } else if offset != center && next.is_none_or(|n| n.start != self.end || held == center) {
            write(self.end, held, center)?;
        }
        Ok(())
    }
}

type EventOrder = (u64, usize);

/// Only emitted controls affect key-up. A source may apply master CC64 to
/// its members and reuse an idle member for an explicitly addressed master
/// note. Neither operation changes the authored MIDI destinations.
#[derive(Default)]
struct Ownership {
    pedals: [Vec<(EventOrder, bool)>; 16],
    master_starts: [Vec<EventOrder>; 16],
    zones: Option<MpeConfig>,
}

impl Ownership {
    fn master(&self, member: u8) -> Option<u8> {
        let zones = self.zones?;
        let public = wire_to_channel(member)?;
        let contains = |range: MpeMemberRange| {
            (range.first.min(range.last)..=range.first.max(range.last)).contains(&public)
        };
        if zones.lower.is_some_and(contains) {
            Some(WIRE_CHANNEL_MIN)
        } else if zones.upper.is_some_and(contains) {
            Some(WIRE_CHANNEL_MAX)
        } else {
            None
        }
    }

    fn from_events(zones: Option<MpeConfig>, start: usize, events: &[MidiEvent]) -> Self {
        let mut result = Self {
            zones,
            ..Default::default()
        };
        for (index, event) in events.iter().enumerate().skip(start) {
            match event.event {
                MidiMessage::ControlChange {
                    channel,
                    controller: 64,
                    value,
                } => {
                    for member in WIRE_CHANNEL_MIN..=WIRE_CHANNEL_MAX {
                        if member == channel || result.master(member) == Some(channel) {
                            result.pedals[member as usize]
                                .push(((event.time_samples, index), value >= 64));
                        }
                    }
                }
                MidiMessage::NoteOn { channel, .. }
                    if channel == WIRE_CHANNEL_MIN || channel == WIRE_CHANNEL_MAX =>
                {
                    result.master_starts[channel as usize].push((event.time_samples, index));
                }
                _ => {}
            }
        }
        for points in &mut result.pedals {
            points.sort_unstable_by_key(|p| p.0);
            points.dedup_by_key(|p| p.1);
        }
        for starts in &mut result.master_starts {
            starts.sort_unstable();
        }
        result
    }

    fn sounding_end(&self, channel: u8, key_up: EventOrder) -> u64 {
        let controls = &self.pedals[channel as usize];
        let next = controls.partition_point(|p| p.0 < key_up);
        if next > 0 && controls[next - 1].1 {
            controls.get(next).map_or(u64::MAX, |point| point.0.0)
        } else {
            key_up.0
        }
    }

    fn apply_pedal(&self, note: &mut MemberNote) {
        let lift = self.sounding_end(note.channel, (note.end, note.voice_indices.1));
        // A finite vibrato ends as authored. The static note bend remains
        // part of the held pitch until the pedal actually releases it.
        if lift > note.end && note.offsets.last().is_some_and(|p| p.1 != note.static_bend) {
            note.offsets.push((note.end, note.static_bend));
        }
        note.end = lift;
    }

    /// OpenSynth may allocate a master note to a key-up member, even
    /// under sustain. When the zone is full it may steal a held member.
    /// Reject ambiguous overlap without predicting a voice-stealing choice.
    fn check_master_entries(
        &self,
        notes: &[MemberNote],
        lane: &[(u64, BendInterval)],
        events: &[MidiEvent],
    ) -> Result<(), String> {
        if self.zones.is_none() || self.master_starts.iter().all(Vec::is_empty) {
            return Ok(());
        }
        let center = BendInterval::from_cents(0.0);
        let nonzero: Vec<_> = lane
            .iter()
            .filter_map(|&(time, value)| (value != center).then_some(time))
            .collect();
        let mut boundaries = Vec::with_capacity(notes.len() * 2);
        for note in notes {
            let (on, off) = note.voice_indices;
            let key_up = (events[off].time_samples, off);
            let first_bend = note.first_bend(lane, &nonzero);
            if first_bend.is_some()
                && key_up.0 < note.end
                && let Some(master) = self.master(note.channel)
            {
                let starts = &self.master_starts[master as usize];
                let next = starts.partition_point(|&onset| onset < key_up);
                if starts.get(next).is_some_and(|&(time, _)| time < note.end) {
                    return Err("MPE master note may reuse a sustained bent member. Release the pedal first or select an independent channel.".into());
                }
            }
            boundaries.push(((note.start, on), note, true, first_bend));
            boundaries.push((key_up, note, false, first_bend));
        }
        boundaries.sort_unstable_by_key(|edge| edge.0);
        let mut down = [0usize; 16];
        let mut expressive = [0usize; 16];
        let mut reserved_until = [0u64; 16];
        for (_, note, pressed, first_bend) in boundaries {
            let channel = note.channel;
            let bent = first_bend.is_some();
            let index = channel as usize;
            if !pressed {
                down[index] -= 1;
                expressive[index] -= usize::from(bent);
                continue;
            }
            if first_bend.is_some_and(|time| time < reserved_until[index]) {
                return Err("MPE member bend may retune a sounding master note. Release the master note and pedal first or select an independent channel.".into());
            }
            down[index] += 1;
            expressive[index] += usize::from(bent);
            let master = self.master(channel).unwrap_or(channel);
            let requested = down[master as usize];
            if requested == 0 {
                continue;
            }
            // Both scans are bounded by the channel count, independent of polyphony.
            let mut free = 0;
            let mut independent = false;
            for member in WIRE_CHANNEL_MIN..=WIRE_CHANNEL_MAX {
                if self.master(member) == Some(master) {
                    free += usize::from(down[member as usize] == 0);
                    independent |= expressive[member as usize] > 0;
                }
            }
            if independent && requested > free {
                return Err("MPE zone has too few free members for a master note and independent pitch bends.".into());
            }
            if channel == master {
                // Each possible destination has its own pedal history at key-up,
                // including both master and direct member CC64. An exhausted
                // zone can also steal a member with its key down.
                let off = note.voice_indices.1;
                let key_up = (events[off].time_samples, off);
                for member in WIRE_CHANNEL_MIN..=WIRE_CHANNEL_MAX {
                    let slot = member as usize;
                    if self.master(member) == Some(master) && (down[slot] == 0 || requested > free)
                    {
                        let release = self.sounding_end(member, key_up);
                        reserved_until[slot] = reserved_until[slot].max(release);
                    }
                }
            }
        }
        Ok(())
    }

    fn master_reuse(&self, note: &MemberNote, next: Option<&MemberNote>) -> bool {
        let Some(master) = self.master(note.channel) else {
            return false;
        };
        let starts = &self.master_starts[master as usize];
        let index = starts.partition_point(|&(time, _)| time < note.end);
        starts
            .get(index)
            .is_some_and(|&(time, _)| next.is_none_or(|n| time < n.start))
    }
}
