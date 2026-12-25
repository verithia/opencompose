//! Place authored content and its new definitions in one document edit.
use super::{
    clip_instruments,
    clip_reply::EditReply,
    clip_scoped::{Base, Ids, publication, target},
    clip_tracks::{self, TrackPosition},
    sample_market::unique_name,
    shared::run_blocking,
};
use crate::state::{
    AppState,
    clip_document::{
        Candidate, Issue,
        splice::{append_definitions, append_placement},
    },
};
use oc_dsl::{
    address::{Address, RouteDestination, RouteScope, SidechainOwner},
    authored::{
        AuthoredRoutes, AutomationClip, AutomationPoint, BoundaryFades, Bus, ClipContent,
        ClipDefinition, ClipId, ClipReference, DefinitionSlot, Extent, InstrumentClip, Master,
        OutputMix, PlacedContent, Placement, PlacementId, PointId, Project, ProjectRange, Route,
        Shared, StepMode, TrackId, TrackRow, Value,
    },
    position::{Position, PositionContext, parse_event_duration, parse_position},
    timing::ProjectClock,
    units::{MAX_PARSE_DENOMINATOR, Rational},
};
use serde::{Deserialize, Serialize};
use std::{
    collections::{HashMap, HashSet},
    path::Path,
};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Request {
    base: Base,
    track_id: Option<TrackId>,
    start: Option<String>,
    duration: Option<String>,
    source: Source,
}

#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
enum Source {
    Track {
        position: TrackPosition,
        label: String,
    },
    Blank {},
    Reuse {
        clip_id: ClipId,
    },
    Instrument {
        source: clip_instruments::Source,
    },
    Automation {
        target: Address,
        value: Value,
    },
}

#[derive(Serialize)]
pub(crate) struct Created {
    snapshot: EditReply,
    track_id: TrackId,
    placement_id: Option<PlacementId>,
}

fn range_error(message: String) -> Issue {
    Issue::refusal("clip.range", message)
}

pub(super) fn musical_start(project: &Project, text: &str) -> Result<Rational, Issue> {
    let properties = project.properties();
    let position = parse_position(text, PositionContext::Project, Some(&properties))
        .map_err(|error| range_error(error.to_string()))?;
    if position.time_terms().is_some() {
        return Err(range_error(
            "Choose a position on the musical timeline.".into(),
        ));
    }
    let start = position
        .resolve_musical_exact(Some(&properties))
        .map_err(range_error)?;
    if start.is_negative() {
        return Err(range_error(
            "Choose a position at or after the beginning.".into(),
        ));
    }
    Ok(start)
}

fn clip_length(
    project: &Project,
    start: Rational,
    duration: Option<&str>,
    extent: Option<Extent>,
) -> Result<Rational, Issue> {
    if let Some(duration) = duration {
        let length = parse_event_duration(duration)
            .map_err(|error| range_error(error.to_string()))?
            .quarters;
        if !length.is_positive() {
            return Err(range_error("Choose a positive clip length.".into()));
        }
        return Ok(length);
    }
    if let Some(Extent::Musical(length)) = &extent
        && length.is_positive()
    {
        return Ok(*length);
    }
    let clock = ProjectClock::new(&project.properties()).map_err(range_error)?;
    if let Some(Extent::Seconds(seconds)) = extent
        && seconds.is_positive()
    {
        let end = clock
            .quarter_at_seconds(
                clock
                    .seconds_at_quarter(start.to_f64())
                    .map_err(range_error)?
                    + seconds.to_f64(),
            )
            .map_err(range_error)?;
        return Rational::from_f64_bounded(end - start.to_f64(), MAX_PARSE_DENOMINATOR)
            .filter(|length| length.is_positive())
            .ok_or_else(|| range_error("The clip does not fit the timeline.".into()));
    }
    let bar = clock
        .bar_beat_floor_at_quarter(start.to_f64())
        .map_err(range_error)?
        .bar;
    let meter = clock.meter_at_bar(bar).map_err(range_error)?;
    Rational::new(
        4 * i128::from(meter.numerator),
        i128::from(meter.denominator),
    )
    .map_err(|error| range_error(error.to_string()))
}

pub(super) fn row(
    project: &mut Project,
    ids: &mut Ids,
    track: Option<TrackId>,
    label: &str,
) -> Result<usize, Issue> {
    if let Some(id) = track {
        return project
            .tracks
            .iter()
            .position(|track| track.id == id)
            .ok_or_else(target);
    }
    let names: HashSet<&str> = project.tracks.iter().map(|row| row.name.as_str()).collect();
    let name = unique_name(label, |name| names.contains(name));
    project.tracks.push(oc_dsl::authored::Shared::new(TrackRow {
        id: TrackId(ids.next()?),
        name,
        color: None,
        muted: false,
        placements: vec![],
    }));
    Ok(project.tracks.len() - 1)
}

pub(super) fn placement(id: PlacementId, content: PlacedContent, pass: ProjectRange) -> Placement {
    Placement {
        id,
        content,
        pass,
        name: None,
        offset: None,
        loop_length: None,
        fades: BoundaryFades {
            fade_in: None,
            fade_out: None,
            fade_in_curve: None,
            fade_out_curve: None,
            crossfade: None,
        },
        trim: None,
        muted: false,
        take_group: None,
        take: None,
        stereo_offset: None,
    }
}

fn notes() -> ClipContent {
    ClipContent::Instrument(InstrumentClip {
        step: StepMode::Follow,
        instruments: vec![],
        outputs: vec![],
    })
}

fn automation(ids: &mut Ids, target: Address, value: Value) -> Result<ClipContent, Issue> {
    Ok(ClipContent::Automation(Box::new(AutomationClip {
        target,
        receiver: None,
        value_mapping: None,
        step: StepMode::Follow,
        smoothing: None,
        hold: true,
        mode: None,
        lfo: None,
        amount: None,
        points: vec![AutomationPoint {
            id: PointId(ids.next()?),
            position: Some(Position::from_quarters(Rational::zero())),
            value,
            curve: None,
            curvature: None,
            tension: None,
            bezier: None,
        }],
    })))
}

pub(super) fn audition_definition(
    project: &Project,
    id: ClipId,
) -> Option<&Shared<ClipDefinition>> {
    project.clips.iter().find(|clip| clip.id == id).or_else(|| {
        project
            .tracks
            .iter()
            .flat_map(|track| &track.placements)
            .find_map(|placement| match &placement.content {
                PlacedContent::Inline(clip) if clip.id == id => Some(clip),
                _ => None,
            })
    })
}

fn mixes(clip: &ClipDefinition) -> impl Iterator<Item = &OutputMix> {
    let (parts, outputs, sample) = match &clip.content {
        ClipContent::Instrument(clip) => {
            (clip.instruments.as_slice(), clip.outputs.as_slice(), None)
        }
        ClipContent::Sample(clip) => ([].as_slice(), [].as_slice(), Some(&clip.mix)),
        ClipContent::Automation(_) => ([].as_slice(), [].as_slice(), None),
    };
    parts
        .iter()
        .filter_map(|part| part.main_mix.as_ref())
        .chain(outputs.iter().map(|output| &output.mix))
        .chain(sample)
}

fn audition_buses(project: &Project, clip: &ClipDefinition) -> Vec<Shared<Bus>> {
    fn receiver_bus(route: &Route) -> Option<&str> {
        match &route.destination {
            RouteDestination::Bus(name)
            | RouteDestination::Sidechain {
                owner: SidechainOwner::Bus(name),
                ..
            } => Some(name),
            _ => None,
        }
    }

    let mut pending: Vec<_> = mixes(clip)
        .flat_map(|mix| mix.routes.effective())
        .filter_map(receiver_bus)
        .collect();
    if pending.is_empty() {
        return vec![];
    }
    let by_name: HashMap<_, _> = project
        .buses
        .iter()
        .map(|bus| (bus.name.as_str(), bus))
        .collect();
    let mut reached = HashSet::new();
    while let Some(name) = pending.pop() {
        if reached.insert(name)
            && let Some(bus) = by_name.get(name)
        {
            pending.extend(bus.mix.routes.effective().iter().filter_map(receiver_bus));
        }
    }
    project
        .buses
        .iter()
        .filter(|bus| reached.contains(bus.name.as_str()))
        .cloned()
        .collect()
}

fn discard_arrangement_routes(clip: &mut Shared<ClipDefinition>, buses: &mut [Shared<Bus>]) {
    // A definition has one performance at project zero. Only unscoped
    // sends to this clip can bind to its instruments in that performance.
    let keep = |route: &Route, name: &str| {
        !matches!(route.scope, Some(RouteScope::Placement(_)))
            && !matches!(
                &route.destination,
                RouteDestination::Sidechain { owner: SidechainOwner::Clip { clip, .. }, .. }
                    if clip != name
            )
    };
    let needs_filter = |mix: &OutputMix| {
        mix.routes
            .effective()
            .iter()
            .any(|route| !keep(route, &clip.name))
    };
    for bus in buses {
        if needs_filter(&bus.mix)
            && let AuthoredRoutes::Explicit(routes) = &mut bus.make_mut().mix.routes
        {
            routes.retain(|route| keep(route, &clip.name));
        }
    }
    if mixes(clip).any(needs_filter) {
        let clip = clip.make_mut();
        let filter = |mix: &mut OutputMix| {
            if let AuthoredRoutes::Explicit(routes) = &mut mix.routes {
                routes.retain(|route| keep(route, &clip.name));
            }
        };
        match &mut clip.content {
            ClipContent::Sample(clip) => filter(&mut clip.mix),
            ClipContent::Instrument(clip) => {
                for mix in clip
                    .instruments
                    .iter_mut()
                    .filter_map(|part| part.main_mix.as_mut())
                {
                    filter(mix);
                }
                for output in &mut clip.outputs {
                    filter(&mut output.mix);
                }
            }
            ClipContent::Automation(_) => {}
        }
    }
}

/// Give the streaming preview resolver one fresh performance of the definition.
/// Only downstream mix channels can receive audio from this performance.
pub(super) fn definition_project(
    project: &Project,
    id: ClipId,
) -> Result<(Project, PlacementId), Issue> {
    let mut clip = audition_definition(project, id).ok_or_else(target)?.clone();
    let mut buses = audition_buses(project, &clip);
    discard_arrangement_routes(&mut clip, &mut buses);
    let presets = match &clip.content {
        ClipContent::Automation(_) => return Err(target()),
        ClipContent::Sample(_) => vec![],
        ClipContent::Instrument(clip) => {
            let names: HashSet<_> = clip
                .instruments
                .iter()
                .map(|part| part.preset.as_str())
                .collect();
            project
                .presets
                .iter()
                .filter(|p| names.contains(p.name.as_str()))
                .cloned()
                .collect()
        }
    };
    let start = Rational::zero();
    let extent = clip
        .extent()
        .map_err(|error| range_error(error.to_string()))?;
    let length = clip_length(project, start, None, Some(extent))?;
    let name = clip.name.clone();
    let mut preview = Project {
        version: project.version.clone(),
        clock: project.clock.clone(),
        clips: vec![clip],
        presets,
        buses,
        master: project.master.clone(),
        length_spellings: project.length_spellings.clone(),
        ..Project::default()
    };
    let mut ids = Ids::for_project(&preview, ClipId(0), None)?;
    let row = row(&mut preview, &mut ids, None, "Preview")?;
    let placement = place_definition(&mut preview, &mut ids, row, id, name, start, length)?;
    Ok((preview, placement))
}

fn place_definition(
    project: &mut Project,
    ids: &mut Ids,
    row: usize,
    clip_id: ClipId,
    name: String,
    start: Rational,
    length: Rational,
) -> Result<PlacementId, Issue> {
    let placement_id = PlacementId(ids.next()?);
    let end = start
        .checked_add(length)
        .map_err(|error| range_error(error.to_string()))?;
    project.tracks[row].make_mut().placements.push(placement(
        placement_id,
        PlacedContent::Shared(ClipReference {
            name,
            id: Some(clip_id),
        }),
        ProjectRange {
            start: Position::from_quarters(start),
            end: Position::from_quarters(end),
        },
    ));
    Ok(placement_id)
}

pub(super) fn stage(
    mut project: Project,
    text: &str,
    request: Request,
    font: Option<&Path>,
) -> Result<(Candidate, TrackId, Option<PlacementId>), Issue> {
    let Request {
        track_id,
        start,
        duration,
        source,
        ..
    } = request;
    let source = match source {
        Source::Track { position, label }
            if track_id.is_none() && start.is_none() && duration.is_none() =>
        {
            let (next, track) = clip_tracks::stage(project, text, position, &label)?;
            return Ok((next, track, None));
        }
        Source::Track { .. } => return Err(target()),
        source => source,
    };
    let start = musical_start(&project, start.as_deref().ok_or_else(target)?)?;
    let mut ids = Ids::for_project(&project, ClipId(0), None)?;
    let (presets, clips) = (project.presets.len(), project.clips.len());
    let mut add_master = false;
    let (clip_id, length, name) = if let Source::Reuse { clip_id } = source {
        let clip = project
            .clips
            .iter()
            .find(|clip| clip.id == clip_id)
            .ok_or_else(target)?;
        let extent = clip
            .extent()
            .map_err(|error| range_error(error.to_string()))?;
        (
            clip_id,
            clip_length(&project, start, duration.as_deref(), Some(extent))?,
            clip.name.clone(),
        )
    } else {
        let length = clip_length(&project, start, duration.as_deref(), None)?;
        let (label, content, instrument) = match source {
            Source::Blank {} => ("MIDI Clip", notes(), None),
            Source::Instrument { source } => ("MIDI Clip", notes(), Some(source)),
            Source::Automation { target, value } => {
                if matches!(target, Address::MasterMix { .. }) && project.master.is_none() {
                    project.master = Some(Master {
                        gain: None,
                        loudness: None,
                        effects: vec![],
                    });
                    add_master = true;
                }
                ("Automation", automation(&mut ids, target, value)?, None)
            }
            _ => return Err(target()),
        };
        let names: HashSet<&str> = project
            .definitions()
            .map(|clip| clip.name.as_str())
            .collect();
        let name = unique_name(label, |name| names.contains(name));
        let clip_id = ClipId(ids.next()?);
        project
            .clips
            .push(oc_dsl::authored::Shared::new(ClipDefinition {
                id: clip_id,
                name: name.clone(),
                color: None,
                authored_length: Some(length),
                content,
            }));
        if let Some(instrument) = instrument {
            let definition = DefinitionSlot::TopLevel {
                index: clips,
                id: clip_id,
            };
            let mut staged =
                clip_instruments::add(&mut project, definition, &mut ids, instrument, font, None)?;
            staged.clear_keep();
        }
        (clip_id, length, name)
    };
    let row = row(&mut project, &mut ids, track_id, "Track")?;
    let placement_id = place_definition(&mut project, &mut ids, row, clip_id, name, start, length)?;
    let track_id = project.tracks[row].id;
    let append_new = project.clips.len() != clips || project.presets.len() != presets;
    project.revision = project
        .revision
        .checked_add(1)
        .ok_or_else(|| Issue::refusal("clip.limit", "The clip revision limit was reached."))?;
    let next = Candidate::from_edit(project, |canonical| {
        let placed = append_placement(text, canonical, row)?;
        if append_new {
            append_definitions(placed, canonical, presets, clips, add_master)
        } else {
            Ok(placed)
        }
    })?;
    Ok((next, track_id, Some(placement_id)))
}

#[tauri::command]
pub(crate) async fn clip_create(
    request: Request,
    state: tauri::State<'_, AppState>,
) -> Result<Created, Issue> {
    let base = request.base;
    let (label, stamp) = match &request.source {
        Source::Track { .. } => ("Add track", None),
        Source::Instrument { source } => ("Add instrument clip", source.inventory_stamp()),
        Source::Automation { .. } => ("Add automation clip", None),
        _ => ("Add clip", None),
    };
    let (project, text, font) = {
        let inner = state.lock_inner();
        base.check(&inner)?;
        let doc = inner.authored.as_ref().ok_or_else(target)?;
        (
            doc.project.clone(),
            inner.dsl_source.clone(),
            inner.audio.soundfont_path.clone(),
        )
    };
    let (next, track_id, placement_id) =
        run_blocking(move || Ok(stage(project, &text, request, font.as_deref())))
            .await
            .map_err(publication)??;
    let mut inner = state.lock_inner();
    base.check(&inner)?;
    let _inventory = stamp
        .map(|stamp| {
            oc_host::pin_plugin_inventory_generation(stamp)
                .ok_or_else(clip_instruments::stale_inventory)
        })
        .transpose()?;
    let snapshot = base.publish(&mut inner, Some(next), label)?;
    Ok(Created {
        snapshot,
        track_id,
        placement_id,
    })
}

#[cfg(test)]
mod tests;
