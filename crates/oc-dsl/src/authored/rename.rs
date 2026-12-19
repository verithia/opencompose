//! A rename preflights every fallible condition before changing any owner.
//! Session identity lives in the project. Text references stay readable.
use super::*;
use crate::address::SidechainOwner;

type ClipNameLookup<'a> = dyn Fn(&str) -> Option<usize> + 'a;

#[derive(Debug, PartialEq, Eq, thiserror::Error)]
pub enum RenameError {
    #[error("missing identity")]
    Missing,
    #[error("name is already bound")]
    Duplicate,
    #[error("invalid name")]
    InvalidName,
    #[error("revision exhausted")]
    Revision,
    #[error("renamed references exceed the document byte budget")]
    Limit,
}

/// The storage slot of a clip definition, checked against its identity on access.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DefinitionSlot {
    TopLevel { index: usize, id: ClipId },
    Inline { row: usize, slot: usize, id: ClipId },
}

impl DefinitionSlot {
    pub fn id(self) -> ClipId {
        match self {
            Self::TopLevel { id, .. } | Self::Inline { id, .. } => id,
        }
    }

    pub fn get(self, project: &Project) -> Option<&Shared<ClipDefinition>> {
        let (clip, id) = match self {
            Self::TopLevel { index, id } => (project.clips.get(index)?, id),
            Self::Inline { row, slot, id } => {
                let PlacedContent::Inline(clip) =
                    &project.tracks.get(row)?.placements.get(slot)?.content
                else {
                    return None;
                };
                (clip, id)
            }
        };
        (clip.id == id).then_some(clip)
    }

    pub fn get_mut(self, project: &mut Project) -> Option<&mut ClipDefinition> {
        self.get(project)?;
        match self {
            Self::TopLevel { index, .. } => Some(project.clips[index].make_mut()),
            Self::Inline { row, slot, .. } => {
                let PlacedContent::Inline(clip) =
                    &mut project.tracks[row].make_mut().placements[slot].content
                else {
                    return None;
                };
                Some(clip.make_mut())
            }
        }
    }
}

#[derive(Clone, Copy)]
enum ClipMixSlot {
    Main(usize),
    Output(usize),
    Sample,
}

#[derive(Clone, Copy)]
enum RouteOwner {
    Bus(usize),
    Clip(DefinitionSlot, ClipMixSlot),
}

impl RouteOwner {
    fn mix_mut(self, project: &mut Project) -> Option<&mut OutputMix> {
        match self {
            Self::Bus(bus) => Some(&mut project.buses.get_mut(bus)?.make_mut().mix),
            Self::Clip(slot, output) => match (&mut slot.get_mut(project)?.content, output) {
                (ClipContent::Instrument(clip), ClipMixSlot::Main(i)) => {
                    clip.instruments.get_mut(i)?.main_mix.as_mut()
                }
                (ClipContent::Instrument(clip), ClipMixSlot::Output(i)) => {
                    Some(&mut clip.outputs.get_mut(i)?.mix)
                }
                (ClipContent::Sample(clip), ClipMixSlot::Sample) => Some(&mut clip.mix),
                _ => None,
            },
        }
    }
}

#[derive(Clone, Copy)]
struct RouteSlot {
    owner: RouteOwner,
    index: usize,
}

impl RouteSlot {
    fn get_mut(self, project: &mut Project) -> Option<&mut Route> {
        let AuthoredRoutes::Explicit(routes) = &mut self.owner.mix_mut(project)?.routes else {
            return None;
        };
        routes.get_mut(self.index)
    }

    fn visit_mix(owner: RouteOwner, mix: &OutputMix, visit: &mut impl FnMut(Self, &Route)) {
        if let AuthoredRoutes::Explicit(routes) = &mix.routes {
            for (index, route) in routes.iter().enumerate() {
                visit(Self { owner, index }, route);
            }
        }
    }

    fn visit_clip(slot: DefinitionSlot, clip: &ClipContent, visit: &mut impl FnMut(Self, &Route)) {
        match clip {
            ClipContent::Automation(_) => {}
            ClipContent::Sample(clip) => {
                Self::visit_mix(
                    RouteOwner::Clip(slot, ClipMixSlot::Sample),
                    &clip.mix,
                    visit,
                );
            }
            ClipContent::Instrument(clip) => {
                for (i, instrument) in clip.instruments.iter().enumerate() {
                    if let Some(mix) = &instrument.main_mix {
                        Self::visit_mix(RouteOwner::Clip(slot, ClipMixSlot::Main(i)), mix, visit);
                    }
                }
                for (i, output) in clip.outputs.iter().enumerate() {
                    Self::visit_mix(
                        RouteOwner::Clip(slot, ClipMixSlot::Output(i)),
                        &output.mix,
                        visit,
                    );
                }
            }
        }
    }

    fn visit_buses(project: &Project, visit: &mut impl FnMut(Self, &Route)) {
        for (i, bus) in project.buses.iter().enumerate() {
            Self::visit_mix(RouteOwner::Bus(i), &bus.mix, visit);
        }
    }
}

enum ClipReference {
    Definition(DefinitionSlot),
    Route(RouteSlot),
    ControlSource(usize),
    ControlTarget(usize, usize),
}

impl ClipReference {
    fn symbol_mut(self, project: &mut Project) -> Option<&mut String> {
        match self {
            Self::Definition(slot) => match &mut slot.get_mut(project)?.content {
                ClipContent::Automation(clip) => address_symbol(&mut clip.target),
                ClipContent::Sample(clip) => clip.tune.as_mut()?.reference.as_mut(),
                ClipContent::Instrument(_) => None,
            },
            Self::Route(slot) => match &mut slot.get_mut(project)?.destination {
                RouteDestination::Sidechain {
                    owner: SidechainOwner::Clip { clip, .. },
                    ..
                } => Some(clip),
                _ => None,
            },
            Self::ControlSource(index) => {
                let ControlTapAddress::Clip { clip, .. } =
                    &mut project.controls.sources[index].from;
                Some(clip)
            }
            Self::ControlTarget(link, index) => {
                address_symbol(&mut project.controls.links[link].targets[index].target)
            }
        }
    }
}

pub(super) fn reserve_name(bytes: &mut usize, copies: usize, new: &str) -> Result<(), RenameError> {
    let needed = copies.checked_mul(new.len()).ok_or(RenameError::Limit)?;
    *bytes = bytes.checked_sub(needed).ok_or(RenameError::Limit)?;
    Ok(())
}

impl Project {
    pub fn rename_placement(&mut self, id: PlacementId, new: &str) -> Result<(), RenameError> {
        let mut bytes = crate::source_map::SourceLimits::default().max_source_bytes();
        self.rename_placement_bounded(id, new, &mut bytes)
    }

    pub(super) fn rename_placement_bounded(
        &mut self,
        id: PlacementId,
        new: &str,
        bytes: &mut usize,
    ) -> Result<(), RenameError> {
        let revision = self.next_revision(new)?;
        let (row, slot) = self.placement_slot(id).ok_or(RenameError::Missing)?;
        let old = self.tracks[row].placements[slot].name.as_deref();
        if old == Some(new) {
            return Ok(());
        }
        let mut occupied = self
            .tracks
            .iter()
            .flat_map(|track| &track.placements)
            .any(|p| p.id != id && p.name.as_deref() == Some(new));
        let mut references = Vec::new();
        let mut visit = |slot, route: &Route| {
            if let Some(RouteScope::Placement(name)) = &route.scope {
                occupied |= name == new;
                if old == Some(name.as_str()) {
                    references.push(slot);
                }
            }
        };
        for (slot, clip) in self.definition_slots() {
            RouteSlot::visit_clip(slot, &clip.content, &mut visit);
        }
        RouteSlot::visit_buses(self, &mut visit);
        if occupied {
            return Err(RenameError::Duplicate);
        }
        reserve_name(bytes, 1 + references.len(), new)?;
        self.tracks[row].make_mut().placements[slot].name = Some(new.into());
        for slot in references {
            let Some(RouteScope::Placement(name)) =
                &mut slot.get_mut(self).expect("checked route slot").scope
            else {
                unreachable!("checked placement scope");
            };
            new.clone_into(name);
        }
        self.revision = revision;
        Ok(())
    }

    pub fn rename_clip(&mut self, id: ClipId, new: &str) -> Result<(), RenameError> {
        let mut bytes = crate::source_map::SourceLimits::default().max_source_bytes();
        self.rename_clip_bounded(id, new, &mut bytes)
    }

    pub(super) fn rename_clip_bounded(
        &mut self,
        id: ClipId,
        new: &str,
        bytes: &mut usize,
    ) -> Result<(), RenameError> {
        let revision = self.next_revision(new)?;
        let mut old = None;
        for (slot, clip) in self.definition_slots() {
            if clip.id == id {
                old = Some((slot, clip.name.as_str()));
            } else if clip.name == new {
                return Err(RenameError::Duplicate);
            }
        }
        let (definition, old) = old.ok_or(RenameError::Missing)?;
        if old == new {
            return Ok(());
        }
        // A declaration must not capture another use's unresolved symbol.
        let mut occupied = false;
        let mut placements = Vec::new();
        for (row, track) in self.tracks.iter().enumerate() {
            for (slot, placement) in track.placements.iter().enumerate() {
                if let PlacedContent::Shared(reference) = &placement.content {
                    occupied |= reference.name == new;
                    if reference.id == Some(id) {
                        placements.push((row, slot));
                    }
                }
            }
        }
        let mut references = Vec::new();
        self.clip_references(|reference, symbol| {
            occupied |= symbol == new;
            if symbol == old {
                references.push(reference);
            }
        });
        if occupied {
            return Err(RenameError::Duplicate);
        }
        reserve_name(bytes, 1 + placements.len() + references.len(), new)?;
        // Checked slots are stable because this edit changes names in place.
        new.clone_into(&mut definition.get_mut(self).expect("checked clip slot").name);
        for (row, slot) in placements {
            let PlacedContent::Shared(reference) =
                &mut self.tracks[row].make_mut().placements[slot].content
            else {
                unreachable!("checked shared clip reference");
            };
            new.clone_into(&mut reference.name);
        }
        for reference in references {
            new.clone_into(reference.symbol_mut(self).expect("checked clip reference"));
        }
        self.revision = revision;
        Ok(())
    }

    pub(super) fn visit_clip_references(&self, mut visit: impl FnMut(&str)) {
        self.clip_references(|_, name| visit(name));
    }

    fn clip_references(&self, mut visit: impl FnMut(ClipReference, &str)) {
        fn route_ref(slot: RouteSlot, route: &Route, visit: &mut impl FnMut(ClipReference, &str)) {
            if let RouteDestination::Sidechain {
                owner: SidechainOwner::Clip { clip, .. },
                ..
            } = &route.destination
            {
                visit(ClipReference::Route(slot), clip);
            }
        }
        for (slot, definition) in self.definition_slots() {
            let name = match &definition.content {
                ClipContent::Automation(clip) => clip.target.clip_name(),
                ClipContent::Sample(clip) => {
                    clip.tune.as_ref().and_then(|t| t.reference.as_deref())
                }
                ClipContent::Instrument(_) => None,
            };
            if let Some(name) = name {
                visit(ClipReference::Definition(slot), name);
            }
            RouteSlot::visit_clip(slot, &definition.content, &mut |slot, route| {
                route_ref(slot, route, &mut visit);
            });
        }
        RouteSlot::visit_buses(self, &mut |slot, route| route_ref(slot, route, &mut visit));
        for (i, source) in self.controls.sources.iter().enumerate() {
            let ControlTapAddress::Clip { clip, .. } = &source.from;
            visit(ClipReference::ControlSource(i), clip);
        }
        for (i, link) in self.controls.links.iter().enumerate() {
            for (j, target) in link.targets.iter().enumerate() {
                if let Some(clip) = target.target.clip_name() {
                    visit(ClipReference::ControlTarget(i, j), clip);
                }
            }
        }
    }

    fn next_revision(&self, name: &str) -> Result<u64, RenameError> {
        if name.is_empty() || name.chars().any(char::is_control) {
            return Err(RenameError::InvalidName);
        }
        self.revision.checked_add(1).ok_or(RenameError::Revision)
    }

    pub fn definitions(&self) -> impl Iterator<Item = &ClipDefinition> {
        self.definition_handles().map(|clip| &**clip)
    }

    pub(super) fn definition_handles(&self) -> impl Iterator<Item = &Shared<ClipDefinition>> {
        self.definition_slots().map(|(_, clip)| clip)
    }

    fn definition_slots(&self) -> impl Iterator<Item = (DefinitionSlot, &Shared<ClipDefinition>)> {
        self.clips
            .iter()
            .enumerate()
            .map(|(index, clip)| (DefinitionSlot::TopLevel { index, id: clip.id }, clip))
            .chain(self.tracks.iter().enumerate().flat_map(|(row, track)| {
                track
                    .placements
                    .iter()
                    .enumerate()
                    .filter_map(move |(slot, placement)| match &placement.content {
                        PlacedContent::Inline(clip) => Some((
                            DefinitionSlot::Inline {
                                row,
                                slot,
                                id: clip.id,
                            },
                            clip,
                        )),
                        _ => None,
                    })
            }))
    }

    /// Every definition handle. Copying happens only where a caller
    /// writes, but reaching an inline definition copies its track row.
    pub(super) fn definitions_mut(&mut self) -> impl Iterator<Item = &mut Shared<ClipDefinition>> {
        self.clips.iter_mut().chain(
            self.tracks
                .iter_mut()
                .filter(|t| {
                    t.placements
                        .iter()
                        .any(|p| matches!(p.content, PlacedContent::Inline(_)))
                })
                .flat_map(|t| &mut t.make_mut().placements)
                .filter_map(|p| match &mut p.content {
                    PlacedContent::Inline(c) => Some(c),
                    _ => None,
                }),
        )
    }

    /// Track and placement ordinals in the current authored document.
    pub fn placement_slot(&self, id: PlacementId) -> Option<(usize, usize)> {
        self.tracks.iter().enumerate().find_map(|(row, track)| {
            track
                .placements
                .iter()
                .position(|p| p.id == id)
                .map(|slot| (row, slot))
        })
    }

    /// The placement with this identity. Only its own track row is copied
    /// when another project shares it.
    pub fn placement_mut(&mut self, id: PlacementId) -> Option<&mut Placement> {
        let (row, slot) = self.placement_slot(id)?;
        Some(&mut self.tracks[row].make_mut().placements[slot])
    }

    pub fn top_level_clip_slot(&self, id: ClipId) -> Option<DefinitionSlot> {
        let index = self.clips.iter().position(|clip| clip.id == id)?;
        Some(DefinitionSlot::TopLevel { index, id })
    }

    /// Resolve a located placement. A retained name lookup must agree with
    /// both the spelling and the live identity in the placement reference.
    pub fn placed_clip_slot(
        &self,
        row: usize,
        slot: usize,
        shared_index: Option<&ClipNameLookup<'_>>,
    ) -> Option<DefinitionSlot> {
        match &self.tracks.get(row)?.placements.get(slot)?.content {
            PlacedContent::Shared(reference) => {
                let id = reference.id?;
                if let Some(index) = shared_index {
                    let index = index(&reference.name)?;
                    let clip = self.clips.get(index)?;
                    (clip.id == id && clip.name == reference.name)
                        .then_some(DefinitionSlot::TopLevel { index, id })
                } else {
                    self.top_level_clip_slot(id)
                }
            }
            PlacedContent::Inline(clip) => Some(DefinitionSlot::Inline {
                row,
                slot,
                id: clip.id,
            }),
        }
    }

    /// The clip definition with this identity. Only that definition and, for
    /// an inline clip, its track row are copied when another project shares them.
    pub fn definition_mut(&mut self, id: ClipId) -> Option<&mut ClipDefinition> {
        let definition = self.top_level_clip_slot(id).or_else(|| {
            self.tracks.iter().enumerate().find_map(|(row, track)| {
                let slot = track.placements.iter().position(|placement| {
                    matches!(&placement.content, PlacedContent::Inline(clip) if clip.id == id)
                })?;
                Some(DefinitionSlot::Inline { row, slot, id })
            })
        })?;
        definition.get_mut(self)
    }

    pub(super) fn visit_routes(&mut self, mut visit: impl FnMut(&mut Route)) {
        self.route_lists(|routes| routes.iter_mut().for_each(&mut visit))
    }
    pub(super) fn route_lists(&mut self, mut visit: impl FnMut(&mut Vec<Route>)) {
        let mut mix = |m: &mut OutputMix| {
            if let AuthoredRoutes::Explicit(routes) = &mut m.routes {
                visit(routes)
            }
        };
        for bus in &mut self.buses {
            mix(&mut bus.make_mut().mix)
        }
        for c in self.definitions_mut() {
            match &mut c.make_mut().content {
                ClipContent::Instrument(i) => {
                    for m in i.instruments.iter_mut().filter_map(|d| d.main_mix.as_mut()) {
                        mix(m)
                    }
                    for o in &mut i.outputs {
                        mix(&mut o.mix)
                    }
                }
                ClipContent::Sample(s) => mix(&mut s.mix),
                ClipContent::Automation(_) => {}
            }
        }
    }
}
pub(super) fn address_symbol(target: &mut Address) -> Option<&mut String> {
    match target {
        Address::ClipParameter { clip, .. }
        | Address::ClipMix { clip, .. }
        | Address::ClipOutputEffect { clip, .. } => Some(clip),
        _ => None,
    }
}
