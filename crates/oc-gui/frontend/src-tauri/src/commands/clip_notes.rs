//! Edits address authored events and chord members, never projected MIDI.
use super::clip_scoped::{self, Base, Ids, Scope, target};
use crate::state::{AppState, clip_document::Issue};
use oc_dsl::{
    ast::Pitch,
    authored::{
        ClipContent, ClipId, EventId, EventKind, Extent, InstrumentClip, InstrumentEvent,
        InstrumentId, MidiChannel, Performance, PlacementId, Project, StepMode,
    },
    midi,
    position::{Position, PositionContext, parse_event_duration, parse_position},
    units::Rational,
};
use serde::{Deserialize, Serialize};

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

#[derive(Debug, Serialize)]
pub struct NoteReply {
    #[serde(flatten)]
    edit: super::clip_reply::EditReply,
    /// Pre-edit ordinals whose events have no surviving slot, excluding retained rests.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    retired_event_slots: Vec<usize>,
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

#[derive(Clone, Copy)]
struct GeneratedRest {
    staged: usize,
    original: usize,
}

#[derive(Default)]
struct NoteRetirements {
    rests: Vec<GeneratedRest>,
    slots: Vec<usize>,
}

// Work backwards through generated rests so a removed follower never claims
// the cursor. A retained implicit follower still needs the preceding cursor.
fn removable_rests(
    events: &[InstrumentEvent],
    rests: &[GeneratedRest],
    keep: Option<usize>,
) -> Vec<GeneratedRest> {
    let mut removable = Vec::<GeneratedRest>::new();
    for &rest in rests.iter().rev() {
        let next = rest.staged + 1;
        if keep != Some(rest.staged)
            && (removable.last().is_some_and(|rest| rest.staged == next)
                || events
                    .get(next)
                    .is_none_or(|event| event.position.is_some()))
        {
            removable.push(rest);
        }
    }
    removable
}

fn prune_generated_rests(body: &mut InstrumentClip, part: usize, deleted: &mut NoteRetirements) {
    let rests = &deleted.rests;
    let events = &body.instruments[part].events;
    let mut removable = removable_rests(events, rests, None);
    if removable.is_empty() {
        return;
    }
    let mut optional = removable.iter().rev().map(|rest| rest.staged).peekable();
    let mut survivor_end = Rational::zero();
    let mut latest_rest: Option<(usize, Rational)> = None;
    let extent = body.visit_event_ends(|instrument, index, end| {
        if instrument == part && optional.next_if_eq(&index).is_some() {
            if latest_rest.is_none_or(|(_, latest)| end > latest) {
                latest_rest = Some((index, end));
            }
        } else {
            survivor_end = survivor_end.max(end);
        }
    });
    if !matches!(extent, Ok(Extent::Musical(_))) {
        return;
    }
    if let Some((index, end)) = latest_rest
        && end > survivor_end
    {
        // A rest that defines the extent may also depend on earlier rests.
        removable = removable_rests(events, rests, Some(index));
    }
    let mut index = 0;
    body.instruments[part].events.retain(|_| {
        let rest = removable.pop_if(|rest| rest.staged == index);
        index += 1;
        if let Some(rest) = rest {
            deleted.slots.push(rest.original);
        }
        rest.is_none()
    });
}

impl NoteRequest {
    #[cfg(test)]
    fn apply(self, project: &mut Project, clip: ClipId, ids: &mut Ids) -> Result<(), Issue> {
        self.apply_with_retirements(project, clip, ids).map(|_| ())
    }

    fn apply_with_retirements(
        self,
        project: &mut Project,
        clip: ClipId,
        ids: &mut Ids,
    ) -> Result<Vec<usize>, Issue> {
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
        let mut deleted = NoteRetirements::default();
        match self.change {
            Change::Batch { changes } => {
                deleted = batch::apply(
                    events,
                    changes,
                    batch.ok_or_else(target)?,
                    body.step,
                    inferred,
                    ids,
                )?
            }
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
                    if inferred {
                        deleted.rests.push(GeneratedRest {
                            staged: at,
                            original: at,
                        });
                    }
                } else {
                    events.remove(at);
                    deleted.slots.push(at);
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
        prune_generated_rests(body, part, &mut deleted);
        Ok(deleted.slots)
    }
}

#[tauri::command]
pub async fn clip_notes(
    state: tauri::State<'_, AppState>,
    base: Base,
    request: NoteRequest,
) -> Result<NoteReply, Issue> {
    apply(&state, base, request).await
}

pub(super) async fn apply(
    state: &AppState,
    base: Base,
    request: NoteRequest,
) -> Result<NoteReply, Issue> {
    let label = match &request.change {
        Change::Insert { .. } => "Insert clip note",
        Change::Delete { .. } => "Delete clip event",
        Change::Update { .. } => "Edit clip note",
        Change::Batch { .. } => "Edit clip notes",
        Change::Channel { .. } => "Instrument MIDI channel",
    };
    let target =
        clip_scoped::Target::request(request.placement_id, request.clip_id, request.scope)?;
    let (edit, retired_event_slots) = clip_scoped::edit_staged_with_result(
        state,
        base,
        label,
        move |project, session, source, _| {
            let mut retired = Vec::new();
            let next = clip_scoped::stage(project, session, source, target, |doc, id, ids| {
                retired = request.apply_with_retirements(doc, id, ids)?;
                Ok(())
            })?;
            Ok((next, retired))
        },
        |_| Ok(()),
    )
    .await?;
    Ok(NoteReply {
        edit,
        retired_event_slots,
    })
}

#[cfg(test)]
mod tests;
