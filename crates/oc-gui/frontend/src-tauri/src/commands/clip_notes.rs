//! Edits address authored events and chord members, never projected MIDI.
use super::clip_scoped::{self, Base, Ids, Scope, target};
use crate::state::{AppState, clip_document::Issue};
use oc_dsl::{
    ast::Pitch,
    authored::{
        ClipContent, ClipId, EventId, EventKind, InstrumentEvent, InstrumentId, MidiChannel,
        Performance, PlacementId, Project, StepMode,
    },
    midi,
    position::{Position, PositionContext, parse_event_duration, parse_position},
    units::Rational,
};
use serde::Deserialize;

mod batch;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NoteRequest {
    placement_id: Option<PlacementId>,
    clip_id: Option<ClipId>,
    instrument_id: InstrumentId,
    scope: Scope,
    change: Change,
}

#[derive(Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
enum Change {
    Channel {
        #[serde(deserialize_with = "Deserialize::deserialize")]
        channel: Option<MidiChannel>,
    },
    Insert {
        pitch: Option<u8>,
        pad: Option<String>,
        start: String,
        duration: String,
        velocity: u8,
    },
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
    },
    Batch {
        changes: Vec<batch::MemberChange>,
    },
}

fn position(text: &str) -> Result<Position, Issue> {
    parse_position(text, PositionContext::Clip, None)
        .map_err(|e| Issue::refusal("clip.position", e.to_string()))
}

fn gate(text: &str) -> Result<Rational, Issue> {
    let q = parse_event_duration(text)
        .map_err(|e| Issue::refusal("clip.duration", e.to_string()))?
        .quarters;
    if !q.is_positive() {
        return Err(target());
    }
    Ok(q)
}

fn checked_velocity(value: u8) -> Result<u8, Issue> {
    if value == 0 || !midi::is_seven_bit(value) {
        return Err(Issue::refusal(
            "clip.velocity",
            "Velocity must be between 1 and 127.",
        ));
    }
    Ok(value)
}

fn length(kind: &EventKind) -> Rational {
    match kind {
        EventKind::Hits { performance, .. } | EventKind::Notes { performance, .. } => {
            performance.duration
        }
        EventKind::Rest { duration } => *duration,
        EventKind::Controller(_) => return Rational::zero(),
    }
    .unwrap_or(Rational::from_i128(1))
}

fn cursor_refusal() -> Issue {
    Issue::refusal(
        "clip.cursor",
        "Set an explicit position for the following event in the clip source first.",
    )
}

// An inserted note carries its own position, so it never shifts a
// sequential neighbour and can be appended after every existing event.
fn new_event(
    pitch: Option<u8>,
    pad: Option<String>,
    start: &str,
    duration: &str,
    velocity: u8,
    ids: &mut Ids,
) -> Result<InstrumentEvent, Issue> {
    let performance = Performance {
        duration: Some(gate(duration)?),
        velocity: Some(checked_velocity(velocity)?),
        dynamics: None,
        articulation: None,
        bend: None,
        expression: vec![],
    };
    let kind = match (pitch, pad) {
        (Some(key), None) => EventKind::Notes {
            pitches: vec![Pitch::from_midi(key).ok_or_else(target)?],
            performance,
        },
        (None, Some(name)) => EventKind::Hits {
            pads: vec![name],
            performance,
        },
        _ => return Err(target()),
    };
    Ok(InstrumentEvent {
        id: EventId(ids.next()?),
        position: Some(position(start)?),
        channel: None,
        kind,
    })
}

// A sequential follower (including a controller or a rest) must stay at its
// old onset. Never bake a tempo-dependent onset from one placement into all.
fn pin_successor(events: &[InstrumentEvent], step: StepMode) -> Result<Position, Issue> {
    let at = events
        .iter()
        .rposition(|e| e.position.is_some())
        .unwrap_or(0);
    let mut cursor = match &events[at].position {
        None => Rational::zero(),
        Some(p) => {
            p.exact()
                .filter(|e| e.time.is_zero() && !e.anchored)
                .ok_or_else(cursor_refusal)?
                .musical
        }
    };
    for e in &events[at..] {
        cursor = cursor
            .checked_add(match step {
                StepMode::Fixed(q) => q,
                StepMode::Follow => length(&e.kind),
            })
            .map_err(|e| Issue::refusal("clip.duration", e.to_string()))?;
    }
    Ok(Position::from_quarters(cursor))
}

impl NoteRequest {
    fn apply(self, project: &mut Project, clip: ClipId, ids: &mut Ids) -> Result<(), Issue> {
        // Copying changes every identity, never the order of parts or events.
        let ClipContent::Instrument(original) = &ids.original_definition(project)?.content else {
            return Err(target());
        };
        let original = &original.instruments;
        let part = original
            .iter()
            .position(|p| p.id == self.instrument_id)
            .ok_or_else(target)?;
        let batch = if let Change::Batch { changes } = &self.change {
            Some(batch::locate(&original[part].events, changes)?)
        } else {
            None
        };
        let at = match &self.change {
            Change::Update { event_id, .. } | Change::Delete { event_id } => original[part]
                .events
                .iter()
                .position(|e| e.id == *event_id)
                .ok_or_else(target)?,
            _ => 0,
        };
        let definition = ids.selected_definition_mut(project, clip)?;
        let inferred = definition.authored_length.is_none();
        let ClipContent::Instrument(body) = &mut definition.content else {
            return Err(target());
        };
        let instrument = body.instruments.get_mut(part).ok_or_else(target)?;
        let events = &mut instrument.events;
        match self.change {
            Change::Batch { changes } => batch::apply(
                events,
                changes,
                batch.ok_or_else(target)?,
                body.step,
                inferred,
                ids,
            )?,
            Change::Channel { channel } => instrument.midi_channel = channel,
            Change::Insert {
                pitch,
                pad,
                start,
                duration,
                velocity,
            } => events.push(new_event(pitch, pad, &start, &duration, velocity, ids)?),
            Change::Delete { .. } => {
                let duration = match &events.get(at).ok_or_else(target)?.kind {
                    EventKind::Notes { performance, .. } | EventKind::Hits { performance, .. } => {
                        performance.duration
                    }
                    _ => return Err(target()),
                };
                // A rest preserves an inferred clip extent and the advance of
                // sequential events without inventing an absolute timestamp.
                if inferred || events.get(at + 1).is_some_and(|e| e.position.is_none()) {
                    events[at].kind = EventKind::Rest { duration };
                    events[at].channel = None;
                } else {
                    events.remove(at);
                }
            }
            Change::Update {
                member,
                pitch,
                pad,
                start,
                duration,
                velocity,
                ..
            } => {
                let previous = events.get(at).ok_or_else(target)?;
                let mut event = previous.clone();
                let performance = match &mut event.kind {
                    EventKind::Notes {
                        pitches,
                        performance,
                    } if pad.is_none() => {
                        let key = pitches.get_mut(member).ok_or_else(target)?;
                        if let Some(value) = pitch
                            && key.checked_to_midi() != Some(value)
                        {
                            *key = Pitch::from_midi(value).ok_or_else(target)?;
                        }
                        performance
                    }
                    EventKind::Hits { pads, performance } if pitch.is_none() => {
                        let key = pads.get_mut(member).ok_or_else(target)?;
                        if let Some(value) = pad {
                            *key = value;
                        }
                        performance
                    }
                    _ => return Err(target()),
                };
                if let Some(v) = velocity {
                    performance.velocity = Some(checked_velocity(v)?);
                }
                if let Some(q) = duration {
                    performance.duration = Some(gate(&q)?);
                }
                if let Some(text) = start {
                    event.position = Some(position(&text)?);
                }
                if events.get(at + 1).is_some_and(|e| e.position.is_none())
                    && (event.position != previous.position
                        || body.step == StepMode::Follow
                            && length(&event.kind) != length(&previous.kind))
                {
                    events[at + 1].position = Some(pin_successor(&events[..=at], body.step)?);
                }
                events[at] = event;
            }
        }
        Ok(())
    }
}

#[tauri::command]
pub async fn clip_notes(
    state: tauri::State<'_, AppState>,
    base: Base,
    request: NoteRequest,
) -> Result<super::clip_reply::EditReply, Issue> {
    apply(&state, base, request).await
}

pub(super) async fn apply(
    state: &AppState,
    base: Base,
    request: NoteRequest,
) -> Result<super::clip_reply::EditReply, Issue> {
    let label = match &request.change {
        Change::Insert { .. } => "Insert clip note",
        Change::Delete { .. } => "Delete clip event",
        Change::Update { .. } => "Edit clip note",
        Change::Batch { .. } => "Edit clip notes",
        Change::Channel { .. } => "Instrument MIDI channel",
    };
    clip_scoped::edit(
        state,
        base,
        clip_scoped::Target::request(request.placement_id, request.clip_id, request.scope)?,
        label,
        move |project, id, ids, _| request.apply(project, id, ids),
    )
    .await
}

#[cfg(test)]
mod tests;
