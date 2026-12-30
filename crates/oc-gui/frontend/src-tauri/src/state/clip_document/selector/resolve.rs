use super::*;

use crate::state::clip_document::ClipSession;
use oc_dsl::{
    authored::{ClipContent, PlacedContent, PlacementSpan, Project},
    position::{Position, PositionContext},
};

impl Selector {
    pub(crate) fn resolve<'a>(
        &self,
        document: &'a ClipDocument,
    ) -> Result<ResolvedSelector<'a>, Issue> {
        let project = &document.project;
        let index = document.integrity().map(|i| &i.declarations);
        use oc_dsl::authored::FormOwner;
        let root = match &self.root {
            Root::Header => ResolvedRoot::Form(FormOwner::Header),
            Root::Marker(name) => ResolvedRoot::Form(FormOwner::Marker(marker_index(
                project,
                document.session.as_ref(),
                name,
            )?)),
            Root::Section(name) => {
                ResolvedRoot::Form(FormOwner::Section(section_index(document, name)?))
            }
            Root::Project => ResolvedRoot::Project,
            Root::Preset(address) => ResolvedRoot::Preset(match address {
                Address::Id(id) => ClipSession::preset_slot(
                    document.session.as_ref(),
                    project,
                    oc_dsl::authored::PresetId(*id),
                )
                .ok_or_else(|| missing("preset"))?,
                Address::Name(name) => document.named_preset_slot(name)?,
            }),
            Root::Bus(address) => ResolvedRoot::Bus(match address {
                Address::Id(id) => ClipSession::bus_slot(
                    document.session.as_ref(),
                    project,
                    oc_dsl::authored::BusId(*id),
                )
                .ok_or_else(|| missing("bus"))?,
                Address::Name(name) => declarations::named(
                    "bus",
                    index.map(|d| &d.buses),
                    &project.buses,
                    name,
                    |r| (&r.name, Some(r.id.0)),
                )?,
            }),
            Root::Track(address) => {
                let row = match address {
                    Address::Id(id) => {
                        ClipSession::track_slot(document.session.as_ref(), project, TrackId(*id))
                            .ok_or_else(|| missing("track"))?
                    }
                    Address::Name(name) => declarations::named(
                        "track",
                        index.map(|d| &d.tracks),
                        &project.tracks,
                        name,
                        |r| (&r.name, Some(r.id.0)),
                    )?,
                };
                ResolvedRoot::Track {
                    row,
                    id: project.tracks[row].id,
                }
            }
            Root::Placement(address) => {
                let (row, slot) = placement(document, address)?;
                let id = project.tracks[row].placements[slot].id;
                ResolvedRoot::Placement {
                    row,
                    slot,
                    id,
                    pass: self.pass,
                }
            }
            Root::Clip(address) => ResolvedRoot::Clip(definition(document, address)?),
        };
        let clock = project
            .prepared_clock()
            .ok_or_else(|| timing("Invalid project clock."))?;
        if let ResolvedRoot::Placement {
            row,
            slot,
            pass: Some(pass),
            ..
        } = root
        {
            let placement = &project.tracks[row].placements[slot];
            let span = clock.placement_span(placement).map_err(timing)?;
            if pass > span.pass_count().map_err(timing)? {
                return Err(missing("pass"));
            }
        }
        let range = self
            .time
            .as_ref()
            .map(|scope| window(document, &clock, root, scope))
            .transpose()?;
        let instrument = self
            .instrument
            .as_ref()
            .map(|address| {
                let slot = match root {
                    ResolvedRoot::Clip(slot) => slot,
                    ResolvedRoot::Placement { row, slot, .. } => {
                        placed_definition(document, row, slot)?
                    }
                    _ => return Err(unsupported("This selector does not identify a clip.")),
                };
                let clip = slot.get(project).ok_or_else(|| missing("clip"))?;
                let ClipContent::Instrument(body) = &clip.content else {
                    return Err(unsupported("This clip has no instruments."));
                };
                one(
                    "instrument",
                    body.instruments
                        .iter()
                        .enumerate()
                        .filter_map(|(ordinal, part)| {
                            address
                                .matches(Some(part.name.as_str()), part.id.0)
                                .then_some(((ordinal, part.id), Some(part.id.0)))
                        }),
                )
            })
            .transpose()?;
        Ok(ResolvedSelector {
            root,
            range,
            document,
            clock,
            instrument,
        })
    }
}

impl ClipDocument {
    pub(crate) fn named_preset_slot(&self, name: &str) -> Result<usize, Issue> {
        declarations::named(
            "preset",
            self.integrity().map(|i| &i.declarations.presets),
            &self.project.presets,
            name,
            |r| (&r.name, Some(r.id.0)),
        )
    }
}

impl ResolvedSelector<'_> {
    pub(crate) fn clock(&self) -> &PreparedClock {
        &self.clock
    }

    pub(crate) fn instrument_slot(&self) -> Option<usize> {
        self.instrument.map(|(index, _)| index)
    }

    pub(crate) fn instrument_id(&self) -> Option<InstrumentId> {
        self.instrument.map(|(_, id)| id)
    }

    /// Match placement intervals using the selector's time mode.
    pub(crate) fn placements(&self) -> Result<Vec<PlacementInterval>, Issue> {
        let mode = self.range.map_or(MatchMode::Onset, |window| window.mode);
        self.placement_intervals(mode)
    }

    /// An arrangement overview includes every intersecting placement.
    pub(crate) fn overview(&self) -> Result<Vec<PlacementInterval>, Issue> {
        self.placement_intervals(MatchMode::Overlap)
    }

    fn placement_intervals(&self, mode: MatchMode) -> Result<Vec<PlacementInterval>, Issue> {
        let mut budget = MAX_WORK;
        Ok(self
            .intervals(&mut budget, mode)?
            .into_iter()
            .map(|(interval, _)| interval)
            .collect())
    }

    pub(super) fn intervals(
        &self,
        budget: &mut usize,
        mode: MatchMode,
    ) -> Result<Vec<(PlacementInterval, PlacementSpan)>, Issue> {
        let project = &self.document.project;
        let mut intervals = Vec::new();
        let mut collect_row = |row: usize, wanted: Option<DefinitionSlot>| -> Result<(), Issue> {
            let track: &oc_dsl::authored::TrackRow = project
                .tracks
                .get(row)
                .ok_or_else(|| missing("track"))?
                .as_ref();
            charge(budget, track.placements.len())?;
            for (slot, item) in track.placements.iter().enumerate() {
                if wanted.is_some_and(|wanted| match &item.content {
                    PlacedContent::Shared(reference) => reference.id != Some(wanted.id()),
                    PlacedContent::Inline(clip) => clip.id != wanted.id(),
                }) {
                    continue;
                }
                if let Some(interval) = self.interval(row, slot, None, mode)? {
                    charge_output(intervals.len())?;
                    intervals.push(interval);
                }
            }
            Ok(())
        };
        match self.root {
            ResolvedRoot::Form(_) => {
                return Err(unsupported(
                    "Use a form query for a declaration, or project.section(name) for its placements.",
                ));
            }
            ResolvedRoot::Preset(_) => {
                return Err(unsupported("A preset has no authored placements."));
            }
            ResolvedRoot::Bus(_) => {
                return Err(unsupported(
                    "A bus is a render tap and has no authored placements.",
                ));
            }
            ResolvedRoot::Project => {
                for row in 0..project.tracks.len() {
                    collect_row(row, None)?;
                }
            }
            ResolvedRoot::Track { row, id } => {
                if project.tracks.get(row).is_none_or(|track| track.id != id) {
                    return Err(missing("track"));
                }
                collect_row(row, None)?;
            }
            ResolvedRoot::Placement {
                row,
                slot,
                id,
                pass,
            } => {
                if project
                    .tracks
                    .get(row)
                    .and_then(|track| track.placements.get(slot))
                    .is_none_or(|item| item.id != id)
                {
                    return Err(missing("placement"));
                }
                if let Some(interval) = self.interval(row, slot, pass, mode)? {
                    intervals.push(interval);
                }
            }
            ResolvedRoot::Clip(clip) => {
                if self.range.is_some() {
                    return Err(unsupported(
                        "Use a project or placement selector for a time range on the arrangement.",
                    ));
                }
                match clip {
                    DefinitionSlot::Inline { row, slot, .. } => {
                        if let Some(interval) = self.interval(row, slot, None, mode)? {
                            intervals.push(interval);
                        }
                    }
                    DefinitionSlot::TopLevel { index, .. } => {
                        if let Some(rows) = self
                            .document
                            .session
                            .as_ref()
                            .and_then(ClipSession::integrity)
                            .and_then(|proof| proof.referencing_rows(index))
                        {
                            for row in rows {
                                collect_row(row, Some(clip))?;
                            }
                        } else {
                            for row in 0..project.tracks.len() {
                                collect_row(row, Some(clip))?;
                            }
                        }
                    }
                }
            }
        }
        intervals.sort_unstable_by_key(|(key, _)| (key.row, key.start, key.placement));
        Ok(intervals)
    }

    fn interval(
        &self,
        row: usize,
        slot: usize,
        pass: Option<u32>,
        mode: MatchMode,
    ) -> Result<Option<(PlacementInterval, PlacementSpan)>, Issue> {
        let track = &self.document.project.tracks[row];
        let item = &track.placements[slot];
        let span = self.clock.placement_span(item).map_err(timing)?;
        if self
            .range
            .is_some_and(|range| !range.intersects(span.start, span.end))
        {
            return Ok(None);
        }
        let (start, end) = if let Some(pass) = pass {
            let window = self.clock.pass_window(item, span, pass).map_err(timing)?;
            (window.start, window.end)
        } else {
            (span.start, span.end)
        };
        let (clipped_start, clipped_end) = if let Some(range) = self.range {
            if !(Window { mode, ..range }).matches(start, Some(end)) {
                return Ok(None);
            }
            (start.max(range.start), end.min(range.end))
        } else {
            (start, end)
        };
        let clip = placed_definition(self.document, row, slot)?;
        Ok(Some((
            PlacementInterval {
                row,
                slot,
                track: track.id,
                placement: item.id,
                clip,
                start,
                end,
                clipped_start,
                clipped_end,
                pass,
                pass_count: span.pass_count().map_err(timing)?,
            },
            span,
        )))
    }
}

/// A placement's reported clip must agree with the live owner slot.
fn placed_definition(
    document: &ClipDocument,
    row: usize,
    slot: usize,
) -> Result<DefinitionSlot, Issue> {
    ClipSession::placed_clip_slot(document.session.as_ref(), &document.project, row, slot)
        .ok_or_else(|| missing("placement clip"))
}

fn placement(document: &ClipDocument, address: &Address) -> Result<(usize, usize), Issue> {
    let project = &document.project;
    match address {
        Address::Id(id) => {
            ClipSession::placement_slot(document.session.as_ref(), project, PlacementId(*id))
                .ok_or_else(|| missing("placement"))
        }
        Address::Name(name) => {
            if let Some(proof) = document.session.as_ref().and_then(ClipSession::integrity) {
                return proof
                    .named_placement_slot(project, name)
                    .ok_or_else(|| missing("placement"));
            }
            one(
                "placement",
                project.tracks.iter().enumerate().flat_map(|(row, track)| {
                    track
                        .placements
                        .iter()
                        .enumerate()
                        .filter_map(move |(slot, placement)| {
                            address
                                .matches(placement.name.as_deref(), placement.id.0)
                                .then_some(((row, slot), Some(placement.id.0)))
                        })
                }),
            )
        }
    }
}

fn definition(document: &ClipDocument, address: &Address) -> Result<DefinitionSlot, Issue> {
    let project = &document.project;
    let name = match address {
        Address::Name(name) => name,
        Address::Id(id) => {
            return ClipSession::definition_slot(
                document.session.as_ref(),
                project,
                oc_dsl::authored::ClipId(*id),
            )
            .ok_or_else(|| missing("clip"));
        }
    };
    if let Some(proof) = document.session.as_ref().and_then(ClipSession::integrity) {
        return proof
            .named_definition(project, name)
            .ok_or_else(|| missing("clip"));
    }
    one(
        "clip",
        project
            .definition_slots()
            .filter_map(|(slot, clip)| (&clip.name == name).then_some((slot, Some(clip.id.0)))),
    )
}

pub(crate) fn marker_index(
    project: &Project,
    session: Option<&ClipSession>,
    name: &str,
) -> Result<usize, Issue> {
    let slots = session
        .and_then(ClipSession::integrity)
        .map(|i| &i.declarations.markers);
    declarations::named("marker", slots, &project.markers, name, |r| (&r.name, None))
}

fn section_index(document: &ClipDocument, name: &str) -> Result<usize, Issue> {
    let slots = document.integrity().map(|i| &i.declarations.sections);
    declarations::named("section", slots, &document.project.sections, name, |r| {
        (&r.name, None)
    })
}

fn window(
    document: &ClipDocument,
    clock: &PreparedClock,
    root: ResolvedRoot,
    time: &TimeRestriction,
) -> Result<Window, Issue> {
    let project = &document.project;
    let (start, end, mode) = match time {
        TimeRestriction::Section(name) => {
            let section = &project.sections[section_index(document, name)?];
            (
                clock
                    .project_position(&section.pass.start)
                    .map_err(timing)?,
                clock.project_position(&section.pass.end).map_err(timing)?,
                MatchMode::Onset,
            )
        }
        TimeRestriction::Range { start, end, mode } => {
            let context = if matches!(root, ResolvedRoot::Clip(_)) {
                PositionContext::Clip
            } else {
                PositionContext::Project
            };
            let properties = project.properties();
            let read = |text| {
                let position = Position::parse(text, context, Some(&properties)).map_err(timing)?;
                match context {
                    PositionContext::Clip => {
                        require_clock_context(
                            position.time_terms().is_some_and(|time| !time.is_zero()),
                        )?;
                        position.resolve_musical_exact(None).map_err(timing)
                    }
                    _ => clock.project_position(&position).map_err(timing),
                }
            };
            (read(start.as_str())?, read(end.as_str())?, *mode)
        }
    };
    if start.is_negative() || end <= start {
        return Err(timing(
            "The range requires a nonnegative start and a later end.",
        ));
    }
    Ok(Window { start, end, mode })
}

pub(super) fn require_clock_context(needs_placement: bool) -> Result<(), Issue> {
    if needs_placement {
        return Err(timing(
            "An elapsed clip position requires an explicit placement clock.",
        ));
    }
    Ok(())
}

pub(super) fn one<T>(
    kind: &str,
    mut candidates: impl Iterator<Item = (T, Option<u64>)>,
) -> Result<T, Issue> {
    let (first, first_id) = candidates.next().ok_or_else(|| missing(kind))?;
    let Some((_, second_id)) = candidates.next() else {
        return Ok(first);
    };
    let mut issue = Issue::refusal(
        "clip.selector_ambiguous",
        format!("Multiple {kind} objects match the selector."),
    );
    let ids = first_id
        .into_iter()
        .chain(second_id)
        .chain(candidates.take(6).filter_map(|(_, id)| id))
        .map(|id| id.to_string())
        .collect::<Vec<_>>();
    if !ids.is_empty() {
        issue.hint = format!("Use one of the matching {kind} IDs: {}.", ids.join(", ")).into();
    }
    Err(issue)
}

pub(super) fn missing(kind: &str) -> Issue {
    Issue::refusal(
        "clip.selector_missing",
        format!("No {kind} matches the selector."),
    )
}

pub(super) fn unsupported(message: &'static str) -> Issue {
    Issue::refusal("clip.selector_unsupported", message)
}

pub(super) fn charge_output(len: usize) -> Result<(), Issue> {
    if len >= MAX_MATCHES {
        return Err(limit());
    }
    Ok(())
}
