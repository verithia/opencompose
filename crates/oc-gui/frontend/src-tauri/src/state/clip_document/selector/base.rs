//! Optimistic merge witness for a single occurrence or definition. Hash only
//! the resolved input to the transform, including matches beyond a read page.
//! This is a stale-read check, never a grant or a substitute for publication
//! checks on the freshly staged document.
use super::{ClipDocument, Issue, MatchedEvents};
use crate::state::clip_document::ClipSession;
use oc_dsl::authored::{ClipContent, PlacedContent};
use sha2::{Digest, Sha256};

fn missing() -> Issue {
    Issue::refusal("clip.stale", "Read the selected events again.")
}

pub(crate) fn event_base(
    document: &ClipDocument,
    source: &str,
    selector: &str,
    version: (u64, u64, u64),
    groups: &[MatchedEvents],
) -> Result<Option<String>, Issue> {
    let mut nonempty = groups.iter().filter(|group| !group.events.is_empty());
    let Some(group) = nonempty.next() else {
        return Ok(None);
    };
    // Never implicitly merge an edit across owners or loop passes.
    if nonempty.next().is_some() {
        return Ok(None);
    }
    let project = &document.project;
    let clip = group.clip.get(project).ok_or_else(missing)?;
    let reader = document
        .session
        .as_ref()
        .and_then(|session| session.readback(source))
        .ok_or_else(missing)?;
    let parsed = group
        .clip
        .at_ordinal(reader.project())
        .ok_or_else(missing)?;
    let mut digest = Sha256::new();

    append(
        &mut digest,
        &(
            "oc.events.v2",
            version,
            selector,
            clip.id,
            &clip.name,
            clip.authored_length,
            group.instrument,
            group.events.len(),
            &project.clock,
        ),
    )?;
    if let Some(at) = group.occurrence {
        let (row, slot) =
            ClipSession::placement_slot(document.session.as_ref(), project, at.placement)
                .ok_or_else(missing)?;
        let placement = &project.tracks[row].placements[slot];
        if !matches!(placement.content, PlacedContent::Shared(_)) {
            return Ok(None);
        }
        append(
            &mut digest,
            &(at.track, placement, at.pass, at.start, at.end, at.origin),
        )?;
    }
    let Some(uses) = document.indexed_clip_uses(group.clip) else {
        return Ok(None);
    };
    append(&mut digest, &(uses,))?;
    match (&clip.content, &parsed.content, group.instrument_ordinal) {
        (ClipContent::Instrument(body), ClipContent::Instrument(parsed), Some(index)) => {
            let part = body.instruments.get(index).ok_or_else(missing)?;
            let parsed = parsed.instruments.get(index).ok_or_else(missing)?;
            append(
                &mut digest,
                &(
                    &part.name,
                    &part.preset,
                    part.midi_channel,
                    &part.transpose,
                    &body.step,
                ),
            )?;
            for point in &group.events {
                append(
                    &mut digest,
                    &(
                        point.source_start,
                        point.source_end,
                        point.project_start,
                        point.project_end,
                        part.events.get(point.ordinal).ok_or_else(missing)?,
                        event_line(
                            source,
                            reader,
                            parsed.events.get(point.ordinal).ok_or_else(missing)?.id.0,
                        )?,
                    ),
                )?;
            }
        }
        (ClipContent::Automation(lane), ClipContent::Automation(parsed), None) => {
            append(
                &mut digest,
                &(
                    &lane.target,
                    &lane.receiver,
                    &lane.value_mapping,
                    &lane.step,
                    &lane.mode,
                    lane.hold,
                    &lane.smoothing,
                    &lane.lfo,
                ),
            )?;
            let mut next = 0;
            for point in &group.events {
                append(&mut digest, &(point.source_start, point.project_start))?;
                // A point move or outgoing curve edit also depends on the
                // immediately adjacent endpoints, even outside the range.
                let end = (point.ordinal + 2).min(lane.points.len());
                for ordinal in next.max(point.ordinal.saturating_sub(1))..end {
                    append(
                        &mut digest,
                        &(
                            lane.points.get(ordinal).ok_or_else(missing)?,
                            event_line(
                                source,
                                reader,
                                parsed.points.get(ordinal).ok_or_else(missing)?.id.0,
                            )?,
                        ),
                    )?;
                }
                next = end;
            }
        }
        _ => return Err(missing()),
    }
    Ok(Some(format!("{:x}", digest.finalize())))
}

fn append(digest: &mut Sha256, value: &impl serde::Serialize) -> Result<(), Issue> {
    serde_json::to_writer(digest, value).map_err(|_| missing())
}

fn event_line<'a>(
    source: &'a str,
    reader: &oc_dsl::authored::OwnedEditSession,
    parser_id: u64,
) -> Result<&'a str, Issue> {
    let span = reader.line_span(parser_id).ok_or_else(missing)?;
    let start = source[..span.start()]
        .rfind(['\r', '\n'])
        .map_or(0, |offset| offset + 1);
    let end = source[span.end()..]
        .find(['\r', '\n'])
        .map_or(source.len(), |offset| span.end() + offset);
    Ok(&source[start..end])
}
