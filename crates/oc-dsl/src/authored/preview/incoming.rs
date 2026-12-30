//! Project the direct inputs of one authored receiver using the preview route resolver.
use super::*;
use crate::address::SidechainOwner;

#[derive(Clone, Copy)]
pub enum IncomingTarget<'a> {
    Master,
    Bus(&'a Bus),
    Placement {
        row: usize,
        slot: usize,
        placement: PlacementId,
        clip: &'a str,
        instrument: Option<&'a InstrumentDefinition>,
    },
}

impl IncomingTarget<'_> {
    pub fn key(self) -> (Node, Option<InstrumentId>) {
        match self {
            Self::Master => (Node::Master, None),
            Self::Bus(bus) => (Node::Bus(bus.id), None),
            Self::Placement {
                placement,
                instrument,
                ..
            } => (
                Node::Placement(placement),
                instrument.map(|instrument| instrument.id),
            ),
        }
    }

    pub(super) fn matches_destination(self, destination: &RouteDestination) -> bool {
        match (self, destination) {
            (Self::Master, RouteDestination::Master) => true,
            (Self::Bus(bus), RouteDestination::Bus(name)) => &bus.name == name,
            (
                Self::Master,
                RouteDestination::Sidechain {
                    owner: SidechainOwner::Master,
                    ..
                },
            ) => true,
            (
                Self::Bus(bus),
                RouteDestination::Sidechain {
                    owner: SidechainOwner::Bus(name),
                    ..
                },
            ) => &bus.name == name,
            (
                Self::Placement {
                    clip, instrument, ..
                },
                RouteDestination::Sidechain {
                    owner:
                        SidechainOwner::Clip {
                            clip: name,
                            instrument: part,
                            ..
                        },
                    ..
                },
            ) => clip == name && instrument.is_none_or(|instrument| &instrument.name == part),
            _ => false,
        }
    }

    pub(super) fn may_receive_from(self, clip: &ClipDefinition) -> bool {
        let matches = |mix: &OutputMix| {
            mix.routes
                .effective()
                .iter()
                .any(|route| self.matches_destination(&route.destination))
        };
        match &clip.content {
            ClipContent::Automation(_) => false,
            ClipContent::Sample(sample) => matches(&sample.mix),
            ClipContent::Instrument(_) if matches!(self, Self::Master) => true,
            ClipContent::Instrument(body) => {
                body.instruments
                    .iter()
                    .filter_map(|part| part.main_mix.as_ref())
                    .any(matches)
                    || body.outputs.iter().any(|output| matches(&output.mix))
            }
        }
    }

    pub(super) fn expansion(self) -> ReceiverExpansion {
        match self {
            Self::Placement { row, slot, .. } => ReceiverExpansion::Placement { row, slot },
            _ => ReceiverExpansion::Uses,
        }
    }

    pub(super) fn matches_receiver(self, route: &RouteRef) -> bool {
        match self {
            Self::Master => route.to == Node::Master,
            Self::Bus(bus) => route.to == Node::Bus(bus.id),
            Self::Placement {
                placement,
                instrument,
                ..
            } => route.receiver.is_some_and(|receiver| {
                receiver.placement == placement
                    && instrument.is_none_or(|instrument| receiver.instrument == instrument.id)
            }),
        }
    }
}

/// A route's authored source on the same immutable arrangement snapshot.
#[derive(Clone, Copy, Debug)]
pub enum IncomingSourceSlot {
    Bus(usize),
    Placement {
        row: usize,
        slot: usize,
        clip: DefinitionSlot,
    },
}

impl IncomingSourceSlot {
    pub fn resolve(self, project: &Project) -> Option<IncomingSource<'_>> {
        match self {
            Self::Bus(slot) => Some(IncomingSource::Bus(project.buses.get(slot)?)),
            Self::Placement { row, slot, clip } => {
                let track = project.tracks.get(row)?;
                Some(IncomingSource::Placement {
                    track,
                    placement: track.placements.get(slot)?,
                    clip: clip.get(project)?,
                })
            }
        }
    }
}

#[derive(Clone, Copy)]
pub enum IncomingSource<'a> {
    Bus(&'a Bus),
    Placement {
        track: &'a TrackRow,
        placement: &'a Placement,
        clip: &'a ClipDefinition,
    },
}

impl<'a> IncomingSource<'a> {
    /// Look up the same source mix entry the outgoing route editor owns.
    pub fn authored_route(self, route: &RouteRef) -> Option<&'a Route> {
        let index = route.index?;
        let mix = match self {
            Self::Bus(bus) => &bus.mix,
            Self::Placement { clip, .. } => match &clip.content {
                ClipContent::Sample(sample) => &sample.mix,
                ClipContent::Instrument(body) => {
                    if let Some(output) = route.output {
                        &body.outputs.iter().find(|out| out.id == output)?.mix
                    } else {
                        body.instruments
                            .iter()
                            .find(|part| Some(part.id) == route.instrument)?
                            .main_mix
                            .as_ref()?
                    }
                }
                ClipContent::Automation(_) => return None,
            },
        };
        mix.routes.effective().get(index)
    }
}

/// Read direct authored inputs in bus and arrangement order without building
/// the preview graph, expanding playback passes, or decoding any resources.
pub fn visit_incoming<'a>(
    project: &'a Project,
    capabilities: &'a validation::Capabilities,
    target: IncomingTarget<'a>,
    mut emit: impl FnMut(IncomingSourceSlot, RouteRef),
) -> Result<usize> {
    let declarations = project
        .tracks
        .len()
        .saturating_add(project.presets.len())
        .saturating_add(project.buses.len())
        .saturating_add(project.clips.len());
    let placements = project.tracks.iter().fold(0usize, |count, track| {
        count.saturating_add(track.placements.len())
    });
    if declarations.saturating_add(placements) > MAX_PREVIEW_ITEMS {
        return Err(PreviewError::Limit);
    }
    let catalog = PortCatalog::new(project, capabilities);
    let receivers = Receivers::new(project, &catalog, capabilities);
    let mut remaining = MAX_PREVIEW_ITEMS - declarations;
    let mut count = 0;
    let mut visit = |source, routes: &[RouteRef]| -> Result<()> {
        remaining = remaining
            .checked_sub(routes.len() + 1)
            .ok_or(PreviewError::Limit)?;
        for route in routes {
            count += 1;
            emit(source, *route);
        }
        Ok(())
    };
    for (slot, bus) in project.buses.iter().enumerate() {
        let mut routes = Vec::new();
        receivers.mix(&mut routes, None, None, Some(&bus.mix), Some(target))?;
        visit(IncomingSourceSlot::Bus(slot), &routes)?;
    }
    let clips = project
        .clips
        .iter()
        .enumerate()
        .map(|(index, clip)| {
            (
                clip.id,
                (
                    DefinitionSlot::TopLevel { index, id: clip.id },
                    clip.as_ref(),
                ),
            )
        })
        .collect::<BTreeMap<_, _>>();
    let mut templates = BTreeMap::new();
    for (row, track) in project.tracks.iter().enumerate() {
        for (slot, placement) in track.placements.iter().enumerate() {
            let (definition, clip) = match &placement.content {
                PlacedContent::Inline(clip) => (
                    DefinitionSlot::Inline {
                        row,
                        slot,
                        id: clip.id,
                    },
                    clip.as_ref(),
                ),
                PlacedContent::Shared(reference) => *clips
                    .get(&reference.id.ok_or(PreviewError::Invalid)?)
                    .ok_or(PreviewError::Invalid)?,
            };
            let routes = match templates.entry(clip.id) {
                std::collections::btree_map::Entry::Occupied(entry) => entry.into_mut(),
                std::collections::btree_map::Entry::Vacant(entry) => {
                    entry.insert(receivers.clip(clip, Some(target))?)
                }
            };
            visit(
                IncomingSourceSlot::Placement {
                    row,
                    slot,
                    clip: definition,
                },
                routes,
            )?;
        }
    }
    Ok(count)
}
