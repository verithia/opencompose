//! Combine instrument and note intervals while automatic MPE ownership is
//! known. This runs during preparation, before the ordinary MIDI event sort.

use super::automation::pitch_lanes::{ContinuousPitchLane, PitchBudget, PreparedPitchLane};
use super::*;
use oc_dsl::controller::BendInterval;
use oc_dsl::midi::{WIRE_CHANNEL_MAX, WIRE_CHANNEL_MIN, wire_to_channel};

pub(super) struct MemberBends {
    discrete: Vec<(u64, BendInterval)>,
    continuous: Vec<ContinuousPitchLane>,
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
        let mut discrete = Vec::new();
        let mut continuous = Vec::new();
        for source in track.automation() {
            if source.muted
                || !oc_dsl::automation::is_pitch_bend_lane(&source.param)
                || profile.control_param(&source.param).is_some()
                || profile.control_cc14(&source.param).is_some()
                || profile.control_cc(&source.param).is_some()
            {
                continue;
            }
            match super::automation::pitch_lanes::prepare_lane(source, clock, settings.sample_rate)?
            {
                PreparedPitchLane::Discrete(anchors) => discrete.extend(anchors),
                PreparedPitchLane::Continuous(lane) => continuous.push(lane),
            }
        }
        if discrete.is_empty() && continuous.is_empty() {
            return Ok(None);
        }
        discrete.sort_by_key(|&(time, _)| time);
        continuous.sort_by_key(|lane| lane.start_sample);
        Ok(Some(Self {
            discrete,
            continuous,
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
        budget: &mut PitchBudget,
        events: &mut Vec<MidiEvent>,
    ) -> Result<(), String> {
        let ownership = Ownership::from_events(zones, track_start, events);
        for note in &mut self.notes {
            ownership.apply_pedal(note);
        }
        ownership.check_master_entries(&self.notes, &self.discrete, &self.continuous, events)?;
        self.notes.sort_by_key(|n| (n.channel, n.start));
        let mut staged = Vec::new();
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
                note.emit(
                    &self.discrete,
                    &self.continuous,
                    next,
                    master_reuse,
                    track_index,
                    range,
                    budget,
                    &mut staged,
                )?;
            }
        }
        events
            .try_reserve(staged.len())
            .map_err(|_| "could not reserve MPE pitch bend events".to_string())?;
        events.extend(staged);
        Ok(())
    }
}

fn held_lane_before(
    discrete: &[(u64, BendInterval)],
    continuous: &[ContinuousPitchLane],
    time: u64,
) -> Option<BendInterval> {
    let disc = discrete
        .partition_point(|&(t, _)| t <= time)
        .checked_sub(1)
        .map(|i| discrete[i]);
    let cont = continuous
        .iter()
        .filter(|lane| lane.start_sample <= time)
        .max_by_key(|lane| lane.start_sample)
        .map(|lane| {
            let probe = time.min(lane.end_sample.saturating_sub(1));
            (probe, BendInterval::from_cents(lane.cents_at_sample(probe)))
        });
    match (disc, cont) {
        (Some((dt, dv)), Some((ct, cv))) => Some(if ct >= dt { cv } else { dv }),
        (Some((_, dv)), None) => Some(dv),
        (None, Some((_, cv))) => Some(cv),
        (None, None) => None,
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
    fn first_bend(
        &self,
        discrete: &[(u64, BendInterval)],
        continuous: &[ContinuousPitchLane],
        nonzero_discrete: &[u64],
    ) -> Option<u64> {
        if self.explicit {
            return None;
        }
        let center = BendInterval::from_cents(0.0);
        if held_lane_before(discrete, continuous, self.start).is_some_and(|v| v != center) {
            return Some(self.start);
        }
        let next = nonzero_discrete.partition_point(|&time| time < self.start);
        let disc_first = nonzero_discrete.get(next).copied();
        let cont_first = continuous
            .iter()
            .filter_map(|lane| lane.first_nonzero_in(self.start, self.end))
            .min();
        disc_first
            .into_iter()
            .chain(cont_first)
            .chain(
                self.offsets
                    .iter()
                    .filter_map(|&(time, value)| (value != center).then_some(time)),
            )
            .min()
            .filter(|&time| time < self.end)
    }

    #[allow(clippy::too_many_arguments)]
    fn emit(
        &self,
        discrete: &[(u64, BendInterval)],
        continuous: &[ContinuousPitchLane],
        next: Option<&Self>,
        master_reuse: bool,
        track_index: usize,
        range: f64,
        budget: &mut PitchBudget,
        events: &mut Vec<MidiEvent>,
    ) -> Result<(), String> {
        if continuous.is_empty() {
            return self.emit_discrete_only(
                discrete,
                next,
                master_reuse,
                track_index,
                range,
                budget,
                events,
            );
        }
        let error_owner = format!("MPE member {} combined pitch", self.channel + 1);
        let center = BendInterval::from_cents(0.0);
        let mut last_emitted: Option<(u64, i16)> = None;
        let mut push_wire = |time_samples: u64,
                             value: i16,
                             force: bool,
                             budget: &mut PitchBudget|
         -> Result<(), String> {
            if let Some((prev_time, prev_val)) = last_emitted {
                if time_samples == prev_time {
                    if let Some(entry) = events.last_mut() {
                        entry.event = MidiMessage::PitchBend {
                            channel: self.channel,
                            value,
                        };
                    }
                    last_emitted = Some((time_samples, value));
                    return Ok(());
                }
                if !force && prev_val == value {
                    return Ok(());
                }
            }
            budget.charge_event()?;
            events.push(MidiEvent {
                time_samples,
                track_index,
                event: MidiMessage::PitchBend {
                    channel: self.channel,
                    value,
                },
            });
            last_emitted = Some((time_samples, value));
            Ok(())
        };
        let to_wire = |interval: BendInterval, offset: BendInterval| -> Result<i16, String> {
            BendInterval::from_semitones(interval.semitones() + offset.semitones())
                .to_wire(range)
                .map_err(|reason| format!("{error_owner} at ±{range}st: {reason}"))
        };

        // Partition [self.start, self.end) at offset changes and discrete anchors
        // so each sub-interval has a constant note offset and samples only the
        // active continuous lanes overlapping this sounding note.
        let mut boundaries = Vec::with_capacity(self.offsets.len() + 2);
        boundaries.push(self.start);
        for &(t, _) in &self.offsets {
            if t > self.start && t < self.end {
                boundaries.push(t);
            }
        }
        let first_disc = discrete.partition_point(|&(t, _)| t < self.start);
        for &(t, _) in &discrete[first_disc..] {
            if t >= self.end {
                break;
            }
            if t > self.start {
                boundaries.push(t);
            }
        }
        let effective_end = if self.end == u64::MAX {
            continuous
                .iter()
                .map(|l| l.end_sample)
                .chain(discrete.last().map(|&(t, _)| t.saturating_add(1)))
                .chain(self.offsets.last().map(|&(t, _)| t.saturating_add(1)))
                .max()
                .unwrap_or(self.start)
                .max(self.start)
        } else {
            self.end
        };
        if effective_end > self.start {
            boundaries.push(effective_end);
        }
        boundaries.sort_unstable();
        boundaries.dedup();

        let mut offset = center;
        let mut offset_idx = 0usize;
        let mut disc_idx = first_disc;
        let mut held = held_lane_before(discrete, continuous, self.start).unwrap_or(center);
        let has_prior_lane = held_lane_before(discrete, continuous, self.start).is_some();

        for sub in boundaries.windows(2) {
            let (sub_start, sub_end) = (sub[0], sub[1]);
            let mut changed = false;
            while let Some(&(t, movement)) = self.offsets.get(offset_idx) {
                if t > sub_start {
                    break;
                }
                offset = movement;
                changed = true;
                offset_idx += 1;
            }
            let mut disc_at_start = false;
            while let Some(&(t, interval)) = discrete.get(disc_idx) {
                if t > sub_start {
                    break;
                }
                held = interval;
                disc_at_start = true;
                disc_idx += 1;
                budget.charge_candidate()?;
                push_wire(sub_start, to_wire(held, offset)?, true, budget)?;
            }
            let covered_at_start = continuous
                .iter()
                .any(|lane| lane.start_sample <= sub_start && sub_start < lane.end_sample);
            if !disc_at_start
                && !covered_at_start
                && (changed || (sub_start == self.start && has_prior_lane))
            {
                budget.charge_candidate()?;
                push_wire(
                    sub_start,
                    to_wire(held, offset)?,
                    sub_start == self.start,
                    budget,
                )?;
            }
            let offset_cents = offset.semitones() * 100.0;
            for lane in continuous {
                if lane.end_sample <= sub_start || lane.start_sample >= sub_end {
                    continue;
                }
                let lo = sub_start.max(lane.start_sample);
                let hi = sub_end.min(lane.end_sample);
                if lo >= hi {
                    continue;
                }
                lane.sample_window_into(
                    lo,
                    hi,
                    offset_cents,
                    range,
                    &error_owner,
                    budget,
                    &mut push_wire,
                )?;
                held = BendInterval::from_cents(lane.cents_at_sample(hi - 1));
            }
        }
        // Handle a zero-length note or offset right at self.start if effective_end == self.start.
        if boundaries.len() == 1 {
            while let Some(&(t, movement)) = self.offsets.get(offset_idx) {
                if t > self.start {
                    break;
                }
                offset = movement;
                offset_idx += 1;
            }
            if has_prior_lane || offset != center {
                budget.charge_candidate()?;
                push_wire(self.start, to_wire(held, offset)?, true, budget)?;
            }
        }

        if self.end == u64::MAX {
            return Ok(());
        }
        if master_reuse || next.is_some_and(|n| n.explicit) {
            if !next.is_some_and(|n| n.start == self.end && n.starts_with_wheel)
                && (held != center || offset != center)
            {
                budget.charge_candidate()?;
                push_wire(self.end, to_wire(center, center)?, true, budget)?;
            }
        } else if offset != center && next.is_none_or(|n| n.start != self.end || held == center) {
            budget.charge_candidate()?;
            push_wire(self.end, to_wire(held, center)?, true, budget)?;
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn emit_discrete_only(
        &self,
        lane: &[(u64, BendInterval)],
        next: Option<&Self>,
        master_reuse: bool,
        track_index: usize,
        range: f64,
        budget: &mut PitchBudget,
        events: &mut Vec<MidiEvent>,
    ) -> Result<(), String> {
        let mut write = |time_samples,
                         interval: BendInterval,
                         offset: BendInterval,
                         budget: &mut PitchBudget|
         -> Result<(), String> {
            budget.charge_candidate()?;
            let combined = BendInterval::from_semitones(interval.semitones() + offset.semitones());
            let value = combined.to_wire(range).map_err(|reason| {
                format!(
                    "MPE member {} combined pitch at ±{range}st: {reason}",
                    self.channel + 1
                )
            })?;
            budget.charge_event()?;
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
                    write(time, held, offset, budget)?;
                }
            } else if changed || (time == self.start && first > 0) {
                write(time, held, offset, budget)?;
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
                write(self.end, center, center, budget)?;
            }
        } else if offset != center && next.is_none_or(|n| n.start != self.end || held == center) {
            write(self.end, held, center, budget)?;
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
        discrete: &[(u64, BendInterval)],
        continuous: &[ContinuousPitchLane],
        events: &[MidiEvent],
    ) -> Result<(), String> {
        if self.zones.is_none() || self.master_starts.iter().all(Vec::is_empty) {
            return Ok(());
        }
        let center = BendInterval::from_cents(0.0);
        let nonzero: Vec<_> = discrete
            .iter()
            .filter_map(|&(time, value)| (value != center).then_some(time))
            .collect();
        let mut boundaries = Vec::with_capacity(notes.len() * 2);
        for note in notes {
            let (on, off) = note.voice_indices;
            let key_up = (events[off].time_samples, off);
            let first_bend = note.first_bend(discrete, continuous, &nonzero);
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
