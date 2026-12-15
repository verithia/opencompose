//! An SMF device owns notes and controllers by channel across all file tracks.
use super::*;

pub(super) fn coalesce(
    mut payloads: Vec<TrackPayload>,
    reports: &mut [TrackReport],
) -> Result<Vec<TrackPayload>, MidiError> {
    let mut groups = (0..payloads.len()).collect::<Vec<_>>();
    let mut by_channel = BTreeMap::<u8, Vec<(usize, &mut PayloadEvent)>>::new();
    for (owner, payload) in payloads.iter_mut().enumerate() {
        for event in &mut payload.events {
            by_channel
                .entry(event.channel)
                .or_default()
                .push((owner, event));
        }
    }
    let mut shared = BTreeSet::new();
    for (channel, mut events) in by_channel {
        let owners = events
            .iter()
            .map(|(owner, _)| *owner)
            .collect::<BTreeSet<_>>();
        if owners.len() < 2 {
            continue;
        }
        shared.insert(channel);
        check_channel(channel, &owners, &mut events, reports)?;
        let first = *owners.first().expect("shared channel owners");
        for owner in owners {
            let first = root(&mut groups, first);
            let owner = root(&mut groups, owner);
            groups[first.max(owner)] = first.min(owner);
        }
    }

    let mut combined = Vec::<TrackPayload>::new();
    let mut index_by_group = BTreeMap::new();
    let mut programs = BTreeSet::new();
    for (owner, payload) in payloads.into_iter().enumerate() {
        let group = root(&mut groups, owner);
        let index = *index_by_group.entry(group).or_insert_with(|| {
            let index = combined.len();
            combined.push(TrackPayload {
                name: payload.name,
                events: Vec::new(),
            });
            index
        });
        reports[owner].smf_track = index + 1;
        let stream = &mut combined[index].events;
        for mut event in payload.events {
            if matches!(event.kind, EventKind::Program(_))
                && shared.contains(&event.channel)
                && !programs.insert(event.channel)
            {
                continue;
            }
            event.sequence = stream.len();
            stream.push(event);
        }
    }
    Ok(combined)
}

fn root(groups: &mut [usize], mut index: usize) -> usize {
    while groups[index] != index {
        groups[index] = groups[groups[index]];
        index = groups[index];
    }
    index
}

fn check_channel(
    channel: u8,
    owners: &BTreeSet<usize>,
    events: &mut [(usize, &mut PayloadEvent)],
    reports: &[TrackReport],
) -> Result<(), MidiError> {
    let refuse = |reason| MidiError::InvalidExport {
        message: format!(
            "MIDI channel {channel} {reason}. Assign separate channels to these performances"
        ),
    };
    let program = |owner: usize| {
        let report = &reports[owner];
        (report.channel == channel)
            .then_some(report.program)
            .flatten()
    };
    let expected = program(*owners.first().expect("shared channel owners"));
    if owners.iter().any(|&owner| program(owner) != expected) {
        return Err(refuse("has incompatible program settings"));
    }

    let mut pedal_changes = BTreeMap::new();
    for (owner, event) in events.iter_mut() {
        match event.kind {
            EventKind::Cc {
                controller: 64,
                value,
            } => {
                let down = value >= 64;
                if pedal_changes
                    .insert((*owner, event.tick), down)
                    .is_some_and(|first| first != down)
                {
                    return Err(refuse("has conflicting sustain changes at one tick"));
                }
                // The outgoing note release precedes its pedal lift. The
                // incoming pedal takes effect before the next attack.
                event.rank = if down { RANK_SUSTAIN } else { RANK_SUSTAIN_OFF };
            }
            EventKind::Cc { .. } | EventKind::Bend(_) | EventKind::Pressure(_) => {
                return Err(refuse(
                    "has independent channel automation without a shared baseline",
                ));
            }
            _ => {}
        }
    }
    events.sort_by_key(|(owner, event)| (event.tick, event.rank, *owner, event.sequence));
    let mut notes = [None; 128];
    let mut pedal = None;
    for (owner, event) in events {
        match event.kind {
            EventKind::NoteOn { key, .. } => {
                if notes[usize::from(key)].replace(*owner).is_some() {
                    return Err(refuse("has overlapping notes on the same key"));
                }
                if pedal.is_some_and(|held| held != *owner) {
                    return Err(refuse("has overlapping sustain and notes"));
                }
            }
            EventKind::NoteOff { key } if notes[usize::from(key)].take() != Some(*owner) => {
                return Err(refuse("has incompatible key releases"));
            }
            EventKind::Cc {
                controller: 64,
                value,
            } => {
                if let Some(held) = pedal.filter(|held| held != owner) {
                    if value < 64 && pedal_changes.get(&(held, event.tick)) == Some(&false) {
                        continue;
                    }
                    return Err(refuse("has competing sustain receivers"));
                }
                if value >= 64 && notes.iter().flatten().any(|&active| active != *owner) {
                    return Err(refuse("has overlapping sustain and notes"));
                }
                pedal = (value >= 64).then_some(*owner);
            }
            _ => {}
        }
    }
    Ok(())
}
