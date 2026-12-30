use super::{
    resolve::{missing, require_clock_context, unsupported},
    *,
};
use oc_dsl::{
    authored::{AutomationClip, ClipContent, InstrumentDefinition, StepMode},
    position::Position,
};

impl ResolvedSelector<'_> {
    /// A moved attack or inserted key must stay in
    /// the played part of the selected pass and in the half-open query window.
    pub(crate) fn check_new_onset(
        &self,
        occurrence: Option<Occurrence>,
        position: &Position,
    ) -> Result<(), Issue> {
        check_position(occurrence, Some(position))?;
        let origin = occurrence.map_or(Rational::zero(), |o| o.origin);
        let at = self
            .clock
            .local_position(origin, position)
            .map_err(timing)?;
        if occurrence.is_some_and(|pass| at < pass.start || at >= pass.end)
            || self.range.is_some_and(|window| !window.contains(at))
        {
            return Err(Issue::refusal(
                "clip.scope",
                "The new position is outside the selected time window.",
            ));
        }
        Ok(())
    }

    pub(crate) fn events(&self) -> Result<Vec<MatchedEvents>, Issue> {
        let mut matching = Matching {
            selector: self,
            work: MAX_WORK,
            remaining_events: MAX_MATCHES,
            remaining_groups: MAX_MATCHES,
            groups: Vec::new(),
        };
        if let ResolvedRoot::Clip(clip) = self.root {
            matching.clip(clip, None)?;
        } else {
            for (interval, span) in self.intervals(&mut matching.work, MatchMode::Overlap)? {
                let clip = interval
                    .clip
                    .get(&self.document.project)
                    .ok_or_else(|| missing("clip"))?;
                if matches!(clip.content, ClipContent::Sample(_)) {
                    if matches!(self.root, ResolvedRoot::Placement { .. }) {
                        return Err(unsupported(
                            "This sample clip has no authored events or points.",
                        ));
                    }
                    continue;
                }
                let Some(passes) = (match interval.pass {
                    Some(pass) => Some(pass..=pass),
                    None => span
                        .intersecting_passes(interval.clipped_start, interval.clipped_end)
                        .map_err(timing)?,
                }) else {
                    continue;
                };
                charge(
                    &mut matching.work,
                    (*passes.end() - *passes.start() + 1) as usize,
                )?;
                let placement =
                    &self.document.project.tracks[interval.row].placements[interval.slot];
                for pass in passes {
                    let window = self
                        .clock
                        .pass_window(placement, span, pass)
                        .map_err(timing)?;
                    matching.clip(
                        interval.clip,
                        Some(Occurrence {
                            track: interval.track,
                            placement: interval.placement,
                            pass,
                            start: window.start,
                            end: window.end,
                            origin: window.origin,
                        }),
                    )?;
                }
            }
        }
        Ok(matching.groups)
    }
}

struct Matching<'a, 'd> {
    selector: &'a ResolvedSelector<'d>,
    work: usize,
    remaining_events: usize,
    remaining_groups: usize,
    groups: Vec<MatchedEvents>,
}

impl Matching<'_, '_> {
    fn clip(&mut self, clip: DefinitionSlot, occurrence: Option<Occurrence>) -> Result<(), Issue> {
        let definition = clip
            .get(&self.selector.document.project)
            .ok_or_else(|| missing("clip"))?;
        match &definition.content {
            ClipContent::Instrument(body) => {
                let instrument = self.selector.instrument;
                charge(
                    &mut self.work,
                    instrument.map_or(body.instruments.len(), |_| 1),
                )?;
                let mut entry = |index, part: &InstrumentDefinition| {
                    let mut events = MatchedEvents {
                        clip,
                        instrument: Some(part.id),
                        instrument_ordinal: Some(index),
                        occurrence,
                        events: Vec::new(),
                    };
                    self.instrument(body.step, part, &mut events)?;
                    self.push(events)
                };
                if let Some((index, id)) = instrument {
                    let part = body
                        .instruments
                        .get(index)
                        .filter(|part| part.id == id)
                        .ok_or_else(|| missing("instrument"))?;
                    entry(index, part)?;
                } else {
                    for (index, part) in body.instruments.iter().enumerate() {
                        entry(index, part)?;
                    }
                }
            }
            ClipContent::Automation(lane) => {
                let mut events = MatchedEvents {
                    clip,
                    instrument: None,
                    instrument_ordinal: None,
                    occurrence,
                    events: Vec::new(),
                };
                self.points(lane, &mut events)?;
                self.push(events)?;
            }
            ClipContent::Sample(_) => {
                return Err(unsupported(
                    "This sample clip has no authored events or points.",
                ));
            }
        }
        Ok(())
    }

    fn instrument(
        &mut self,
        step: StepMode,
        part: &InstrumentDefinition,
        group: &mut MatchedEvents,
    ) -> Result<(), Issue> {
        charge(&mut self.work, part.events.len())?;
        let origin = group
            .occurrence
            .map_or(Rational::zero(), |occurrence| occurrence.origin);
        let mut cursor = origin;
        for (ordinal, event) in part.events.iter().enumerate() {
            check_position(group.occurrence, event.position.as_ref())?;
            let (start, end) = self
                .selector
                .clock
                .event_time(origin, step, &mut cursor, event)
                .map_err(timing)?;
            self.event(group, ordinal, start, end)?;
        }
        Ok(())
    }

    fn points(&mut self, lane: &AutomationClip, group: &mut MatchedEvents) -> Result<(), Issue> {
        charge(&mut self.work, lane.points.len())?;
        let origin = group
            .occurrence
            .map_or(Rational::zero(), |occurrence| occurrence.origin);
        let mut cursor = origin;
        for (ordinal, point) in lane.points.iter().enumerate() {
            check_position(group.occurrence, point.position.as_ref())?;
            let at = self
                .selector
                .clock
                .point_time(origin, lane.step, &mut cursor, point)
                .map_err(timing)?;
            self.event(group, ordinal, at, None)?;
        }
        Ok(())
    }

    fn event(
        &mut self,
        group: &mut MatchedEvents,
        ordinal: usize,
        start: Rational,
        end: Option<Rational>,
    ) -> Result<(), Issue> {
        let (origin, project_start, project_end) = if let Some(occurrence) = group.occurrence {
            let pass_window = Window {
                start: occurrence.start,
                end: occurrence.end,
                mode: MatchMode::Overlap,
            };
            if !pass_window.matches(start, end) {
                return Ok(());
            }
            let clipped_start = start.max(occurrence.start);
            let clipped_end = end.map(|end| end.min(occurrence.end));
            if self.selector.range.is_some_and(|range| match range.mode {
                MatchMode::Onset => start < occurrence.start || !range.contains(start),
                MatchMode::Overlap => !range.matches(clipped_start, clipped_end),
            }) {
                return Ok(());
            }
            (occurrence.origin, Some(clipped_start), clipped_end)
        } else {
            if self
                .selector
                .range
                .is_some_and(|range| !range.matches(start, end))
            {
                return Ok(());
            }
            (Rational::zero(), None, None)
        };
        charge(&mut self.remaining_events, 1)?;
        group.events.push(MatchedEvent {
            ordinal,
            source_start: start.checked_sub(origin).map_err(timing)?,
            source_end: end
                .map(|end| end.checked_sub(origin))
                .transpose()
                .map_err(timing)?,
            written_project_start: group.occurrence.map(|_| start),
            project_start,
            project_end,
        });
        Ok(())
    }

    fn push(&mut self, events: MatchedEvents) -> Result<(), Issue> {
        if events.events.is_empty()
            && matches!(
                self.selector.root,
                ResolvedRoot::Project | ResolvedRoot::Track { .. }
            )
        {
            return Ok(());
        }
        charge(&mut self.remaining_groups, 1)?;
        self.groups.push(events);
        Ok(())
    }
}

fn check_position(
    occurrence: Option<Occurrence>,
    position: Option<&Position>,
) -> Result<(), Issue> {
    if occurrence.is_none() {
        require_clock_context(
            position
                .and_then(Position::time_terms)
                .is_some_and(|time| !time.is_zero()),
        )?;
    }
    Ok(())
}
