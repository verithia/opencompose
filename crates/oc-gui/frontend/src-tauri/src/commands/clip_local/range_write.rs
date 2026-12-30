//! A fragment can replace the written events of one sequence. The existing
//! content writer keeps unselected events, source trivia and pass isolation.
use super::*;
use crate::state::clip_document::selector::{MatchMode, ResolvedSelector};
use oc_dsl::authored::{ClipContent, EventId, InstrumentEvent};

pub(crate) fn is_local(target: &ResolvedSelector<'_>) -> bool {
    target.range.is_some() || matches!(target.root, ResolvedRoot::Placement { pass: Some(_), .. })
}

fn scope() -> Issue {
    Issue::refusal(
        "clip.scope",
        "Select an onset range on clip(name).instrument(name) or an explicit placement pass with one instrument.",
    )
}

pub(super) fn stage(
    document: &ClipDocument,
    source: &str,
    selector: &str,
    dsl: &str,
    make_unique: bool,
) -> Result<BatchTransform, Issue> {
    let parsed = Selector::parse(selector)?;
    let resolved = parsed.resolve(document)?;
    match resolved.root {
        ResolvedRoot::Clip(_)
            if resolved.range.is_some() && resolved.instrument_id().is_some() && !make_unique => {}
        ResolvedRoot::Placement { pass: Some(_), .. } => {}
        _ => return Err(scope()),
    }
    if resolved
        .range
        .is_some_and(|window| window.mode != MatchMode::Onset)
    {
        return Err(scope());
    }
    let groups = resolved.events()?;
    let [group] = groups.as_slice() else {
        return Err(scope());
    };
    let part = group.instrument_ordinal.ok_or_else(scope)?;
    // A pass read can include material held across a trim. A rewrite owns
    // attacks written within the selected interval.
    let selected: Vec<_> = group
        .events
        .iter()
        .filter(|event| {
            group.occurrence.is_none_or(|pass| {
                event
                    .written_project_start
                    .is_some_and(|start| start >= pass.start && start < pass.end)
            })
        })
        .map(|event| event.ordinal)
        .collect();
    if selected.is_empty() {
        return Err(Issue::refusal(
            "clip.empty",
            "No attacks matched the selector.",
        ));
    }

    let mut replacement = Vec::new();
    for line in dsl.lines().map(str::trim).filter(|line| !line.is_empty()) {
        if replacement.len() >= super::MAX_WRITE_EVENTS {
            return Err(Issue::refusal(
                "clip.limit",
                "The replacement has too many events.",
            ));
        }
        let event = oc_dsl::authored::parse_event_line(line, EventId(0))
            .map_err(|error| Issue::from(error).located(line))?;
        let position = event.position.as_ref().ok_or_else(|| {
            Issue::refusal(
                "clip.position",
                "Supply an explicit position on each replacement row.",
            )
        })?;
        resolved.check_new_onset(group.occurrence, position)?;
        replacement.push(event);
    }

    let request = group.occurrence.map(|pass| pass::Request {
        id: pass.placement,
        pass: NonZeroU64::new(u64::from(pass.pass)),
        make_unique,
    });
    let placement = group.occurrence.map(|pass| (pass.track, pass.placement));
    let mut patches = clip_scoped::batch_patches(
        document.project.clone(),
        document.session.as_ref().ok_or_else(target)?,
        source,
        group.clip.id(),
        request,
        move |project, id, ids| apply(project, id, ids, part, selected, replacement),
    )?;
    if !source.ends_with(['\r', '\n']) {
        for (range, text) in &mut patches.edits {
            if range.start == source.len() && range.end == range.start {
                text.truncate(text.trim_end_matches(['\r', '\n']).len());
            }
        }
    }
    Ok(BatchTransform { placement, patches })
}

fn apply(
    project: &mut Project,
    id: ClipId,
    ids: &mut clip_scoped::Ids,
    part: usize,
    selected: Vec<usize>,
    replacement: Vec<InstrumentEvent>,
) -> Result<(), Issue> {
    let clip = ids.selected_definition_mut(project, id)?;
    let ClipContent::Instrument(body) = &mut clip.content else {
        return Err(target());
    };
    let part = body.instruments.get_mut(part).ok_or_else(target)?;
    let last = selected.last().copied();
    let mut ordinals = selected.into_iter().peekable();
    let mut replacement = replacement.into_iter();
    let mut events = Vec::with_capacity(part.events.len());
    for (ordinal, old) in std::mem::take(&mut part.events).into_iter().enumerate() {
        if ordinals.next_if(|slot| *slot == ordinal).is_none() {
            events.push(old);
            continue;
        }
        if let Some(mut event) = replacement.next() {
            event.id = old.id;
            events.push(event);
        }
        if Some(ordinal) == last {
            for mut event in replacement.by_ref() {
                event.id = EventId(ids.next()?);
                events.push(event);
            }
        }
    }
    part.events = events;
    Ok(())
}
