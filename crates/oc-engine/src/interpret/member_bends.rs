//! Combine instrument and note intervals while automatic MPE ownership is
//! known. This runs during preparation, before the ordinary MIDI event sort.

use super::*;
use oc_dsl::controller::BendInterval;

pub(super) struct MemberBends {
    lane: Vec<(u64, BendInterval)>,
    notes: Vec<MemberNote>,
}

pub(super) struct MemberNote {
    channel: u8,
    start: u64,
    end: u64,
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
    ) -> Option<&mut MemberNote> {
        // An explicit note may use a number inside a zone. Its ownership
        // cannot be recovered from the channel number after lowering.
        let explicit = note.channel.is_some();
        self.notes.push(MemberNote {
            channel,
            start,
            end,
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
        events: &mut Vec<MidiEvent>,
    ) -> Result<(), String> {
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
                note.emit(&self.lane, next, track_index, range, events)?;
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

    fn emit(
        &self,
        lane: &[(u64, BendInterval)],
        next: Option<&Self>,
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
        if let Some(next) = next
            && next.explicit
        {
            if !(next.start == self.end && next.starts_with_wheel)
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
