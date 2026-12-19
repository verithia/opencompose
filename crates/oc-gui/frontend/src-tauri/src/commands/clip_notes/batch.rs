use super::*;
use oc_dsl::source_map::SourceLimits;
use std::{collections::HashMap, mem};

#[derive(Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub(super) enum MemberChange {
    Update {
        event_id: EventId,
        member: usize,
        pitch: Option<u8>,
        pad: Option<String>,
        start: Option<String>,
        duration: Option<String>,
        velocity: Option<u8>,
    },
    Delete {
        event_id: EventId,
        member: usize,
    },
    Insert {
        pitch: Option<u8>,
        pad: Option<String>,
        start: String,
        duration: String,
        velocity: u8,
    },
}

pub(super) fn locate(
    events: &[InstrumentEvent],
    changes: &[MemberChange],
) -> Result<HashMap<EventId, usize>, Issue> {
    if changes.len() > SourceLimits::default().max_index_entries {
        return Err(Issue::refusal("clip.limit", "Too many clip note changes."));
    }
    // The occurrence copy preserves order but creates its own event IDs.
    Ok(events.iter().enumerate().map(|(i, e)| (e.id, i)).collect())
}

#[derive(Clone)]
struct Shared {
    position: Option<Position>,
    duration: Option<Rational>,
    velocity: Option<u8>,
}

impl Shared {
    fn new(event: &InstrumentEvent, performance: &Performance) -> Self {
        Self {
            position: event.position.clone(),
            duration: performance.duration,
            velocity: performance.velocity,
        }
    }

    fn performance(&self, original: &Performance) -> Performance {
        Performance {
            duration: self.duration,
            velocity: self.velocity,
            ..original.clone()
        }
    }

    fn matches(&self, other: &Self) -> bool {
        self.duration == other.duration
            && self.velocity == other.velocity
            && same_position(self.position.as_ref(), other.position.as_ref())
    }
}

fn same_position(a: Option<&Position>, b: Option<&Position>) -> bool {
    match (a, b) {
        (None, None) => true,
        (Some(a), Some(b)) => {
            a.bar == b.bar
                && a.beat == b.beat
                && a.subdivision == b.subdivision
                && a.exact() == b.exact()
        }
        _ => false,
    }
}

type Members = HashMap<usize, MemberChange>;

struct Variant<T> {
    shared: Shared,
    keys: Vec<T>,
}

fn variants<T: Clone>(
    keys: &[T],
    old: Shared,
    mut changes: Members,
    edit_key: impl Fn(&mut T, Option<u8>, Option<String>) -> Result<(), Issue>,
) -> Result<Vec<Variant<T>>, Issue> {
    let mut edited: Option<Variant<T>> = None;
    let mut retained = Vec::new();
    for (member, key) in keys.iter().enumerate() {
        let Some(change) = changes.remove(&member) else {
            retained.push(key.clone());
            continue;
        };
        let MemberChange::Update {
            pitch,
            pad,
            start,
            duration,
            velocity,
            ..
        } = change
        else {
            continue;
        };
        let mut key = key.clone();
        edit_key(&mut key, pitch, pad)?;
        let shared = Shared {
            position: start
                .as_deref()
                .map(position)
                .transpose()?
                .or_else(|| old.position.clone()),
            duration: duration.as_deref().map(gate).transpose()?.or(old.duration),
            velocity: velocity.map(checked_velocity).transpose()?.or(old.velocity),
        };
        if shared.matches(&old) {
            retained.push(key);
        } else {
            // Members moved together from one chord share one new position and gate.
            let variant = edited.get_or_insert_with(|| Variant {
                shared: shared.clone(),
                keys: vec![],
            });
            if !shared.matches(&variant.shared) {
                return Err(Issue::refusal(
                    "clip.chord",
                    "Edited notes from the same chord must share a position, gate and velocity.",
                ));
            }
            variant.keys.push(key);
        }
    }
    if !changes.is_empty() {
        return Err(target());
    }
    let unchanged = (!retained.is_empty()).then_some(Variant {
        shared: old,
        keys: retained,
    });
    Ok(unchanged.into_iter().chain(edited).collect())
}

struct EventVariant {
    position: Option<Position>,
    kind: EventKind,
}

fn edit_event(event: &InstrumentEvent, changes: Members) -> Result<Vec<EventVariant>, Issue> {
    match &event.kind {
        EventKind::Notes {
            pitches,
            performance,
        } => {
            let variants = variants(
                pitches,
                Shared::new(event, performance),
                changes,
                |key, pitch, pad| {
                    if pad.is_some() {
                        return Err(target());
                    }
                    if let Some(pitch) = pitch
                        && key.checked_to_midi() != Some(pitch)
                    {
                        *key = Pitch::from_midi(pitch).ok_or_else(target)?;
                    }
                    Ok(())
                },
            )?;
            Ok(variants
                .into_iter()
                .map(|variant| EventVariant {
                    position: variant.shared.position.clone(),
                    kind: EventKind::Notes {
                        pitches: variant.keys,
                        performance: variant.shared.performance(performance),
                    },
                })
                .collect())
        }
        EventKind::Hits { pads, performance } => {
            let variants = variants(
                pads,
                Shared::new(event, performance),
                changes,
                |key, pitch, pad| {
                    if pitch.is_some() {
                        return Err(target());
                    }
                    if let Some(pad) = pad {
                        *key = pad;
                    }
                    Ok(())
                },
            )?;
            Ok(variants
                .into_iter()
                .map(|variant| EventVariant {
                    position: variant.shared.position.clone(),
                    kind: EventKind::Hits {
                        pads: variant.keys,
                        performance: variant.shared.performance(performance),
                    },
                })
                .collect())
        }
        _ => Err(target()),
    }
}

fn quarters(position: &Position) -> Option<Rational> {
    position
        .exact()
        .filter(|e| e.time.is_zero() && !e.anchored)
        .map(|e| e.musical)
}

fn advance(step: StepMode, kind: &EventKind) -> Rational {
    match step {
        StepMode::Follow => length(kind),
        StepMode::Fixed(step) => step,
    }
}

pub(super) fn apply(
    events: &mut Vec<InstrumentEvent>,
    changes: Vec<MemberChange>,
    indices: HashMap<EventId, usize>,
    step: StepMode,
    inferred: bool,
    ids: &mut Ids,
) -> Result<NoteRetirements, Issue> {
    if changes.is_empty() {
        return Ok(NoteRetirements::default());
    }
    let mut edits = HashMap::<usize, Members>::new();
    let mut inserts = Vec::new();
    for change in changes {
        let (event, member) = match &change {
            MemberChange::Update {
                event_id, member, ..
            }
            | MemberChange::Delete { event_id, member } => (event_id, *member),
            MemberChange::Insert { .. } => {
                inserts.push(change);
                continue;
            }
        };
        let index = *indices.get(event).ok_or_else(target)?;
        if edits
            .entry(index)
            .or_default()
            .insert(member, change)
            .is_some()
        {
            return Err(target());
        }
    }

    let mut deleted = NoteRetirements::default();
    let mut original = mem::take(events).into_iter().enumerate().peekable();
    let mut cursor = Some(Rational::zero());
    let mut aligned = true;
    while let Some((index, mut event)) = original.next() {
        let start = event.position.as_ref().map_or(cursor, quarters);
        let old_advance = advance(step, &event.kind);
        cursor = start.and_then(|q| q.checked_add(old_advance).ok());
        let pin = || {
            start
                .map(Position::from_quarters)
                .ok_or_else(cursor_refusal)
        };
        let Some(changes) = edits.remove(&index) else {
            if !aligned && event.position.is_none() {
                event.position = Some(pin()?);
            }
            events.push(event);
            aligned = true;
            continue;
        };
        let mut next = edit_event(&event, changes)?;
        if next.is_empty()
            && (inferred || original.peek().is_some_and(|(_, e)| e.position.is_none()))
        {
            // Keep a cursor advance or an inferred extent when no chord member survives.
            let duration = match event.kind {
                EventKind::Notes { performance, .. } | EventKind::Hits { performance, .. } => {
                    performance.duration
                }
                _ => return Err(target()),
            };
            if !aligned && event.position.is_none() {
                event.position = Some(pin()?);
            }
            event.kind = EventKind::Rest { duration };
            event.channel = None;
            if inferred {
                deleted.rests.push(GeneratedRest {
                    staged: events.len(),
                    original: index,
                });
            }
            events.push(event);
            aligned = true;
        } else if next.is_empty() {
            deleted.slots.push(index);
        } else {
            for (member_group, variant) in next.drain(..).enumerate() {
                let mut position = variant.position;
                if position.is_none() && (!aligned || member_group != 0) {
                    position = Some(pin()?);
                }
                aligned = (same_position(position.as_ref(), event.position.as_ref())
                    || position
                        .as_ref()
                        .and_then(quarters)
                        .is_some_and(|q| Some(q) == start))
                    && advance(step, &variant.kind) == old_advance;
                events.push(InstrumentEvent {
                    id: if member_group == 0 {
                        event.id
                    } else {
                        EventId(ids.next()?)
                    },
                    position,
                    channel: event.channel,
                    kind: variant.kind,
                });
            }
        }
    }
    // Pasted and duplicated notes follow the edited events in request order,
    // so the editor can select them as the trailing events of the part.
    for change in inserts {
        let MemberChange::Insert {
            pitch,
            pad,
            start,
            duration,
            velocity,
        } = change
        else {
            continue;
        };
        events.push(super::new_event(
            pitch, pad, &start, &duration, velocity, ids,
        )?);
    }
    Ok(deleted)
}
