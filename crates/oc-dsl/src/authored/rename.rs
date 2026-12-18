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
        let all = || self.tracks.iter().flat_map(|track| &track.placements);
        let old = all()
            .find(|p| p.id == id)
            .ok_or(RenameError::Missing)?
            .name
            .clone();
        if old.as_deref() == Some(new) {
            return Ok(());
        }
        let mut occupied = all().any(|p| p.id != id && p.name.as_deref() == Some(new));
        let mut copies = 1;
        self.visit_routes(|r| {
            if let Some(RouteScope::Placement(name)) = &r.scope {
                occupied |= name == new;
                copies += usize::from(old.as_ref() == Some(name));
            }
        });
        if occupied {
            return Err(RenameError::Duplicate);
        }
        reserve_name(bytes, copies, new)?;
        for row in &mut self.tracks {
            if row.placements.iter().any(|p| p.id == id) {
                for p in &mut row.make_mut().placements {
                    if p.id == id {
                        p.name = Some(new.into())
                    }
                }
            }
        }
        if let Some(old) = old {
            self.visit_routes(|route| {
                if let Some(RouteScope::Placement(symbol)) = &mut route.scope
                    && *symbol == old
                {
                    new.clone_into(symbol)
                }
            });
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
        for c in self.definitions() {
            if c.id == id {
                old = Some(c.name.clone())
            } else if c.name == new {
                return Err(RenameError::Duplicate);
            }
        }
        let old = old.ok_or(RenameError::Missing)?;
        if old == new {
            return Ok(());
        }
        // A declaration must not capture another use's unresolved symbol.
        let mut occupied = false;
        let mut copies = 1;
        for placement in self.tracks.iter().flat_map(|track| &track.placements) {
            if let PlacedContent::Shared(reference) = &placement.content {
                occupied |= reference.name == new;
                copies += usize::from(reference.id == Some(id));
            }
        }
        self.visit_clip_references(|symbol| {
            occupied |= symbol == new;
            copies += usize::from(*symbol == old);
        });
        if occupied {
            return Err(RenameError::Duplicate);
        }
        reserve_name(bytes, copies, new)?;
        for c in self.definitions_mut() {
            if c.id == id {
                new.clone_into(&mut c.make_mut().name)
            }
        }
        for p in self.placements_mut() {
            if let PlacedContent::Shared(r) = &mut p.content
                && r.id == Some(id)
            {
                new.clone_into(&mut r.name)
            }
        }
        self.visit_clip_references(|symbol| {
            if *symbol == old {
                new.clone_into(symbol)
            }
        });
        self.revision = revision;
        Ok(())
    }

    pub(super) fn visit_clip_references(&mut self, mut visit: impl FnMut(&mut String)) {
        for c in self.definitions_mut() {
            if matches!(c.content, ClipContent::Instrument(_)) {
                continue;
            }
            let reference = match &mut c.make_mut().content {
                ClipContent::Automation(a) => address_symbol(&mut a.target),
                ClipContent::Sample(s) => s.tune.as_mut().and_then(|t| t.reference.as_mut()),
                ClipContent::Instrument(_) => None,
            };
            if let Some(symbol) = reference {
                visit(symbol)
            }
        }
        for source in &mut self.controls.sources {
            let ControlTapAddress::Clip { clip, .. } = &mut source.from;
            visit(clip)
        }
        for target in self.controls.links.iter_mut().flat_map(|l| &mut l.targets) {
            if let Some(symbol) = address_symbol(&mut target.target) {
                visit(symbol)
            }
        }
        self.visit_routes(|route| {
            if let RouteDestination::Sidechain {
                owner: SidechainOwner::Clip { clip, .. },
                ..
            } = &mut route.destination
            {
                visit(clip)
            }
        });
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
        self.clips.iter().chain(
            self.tracks
                .iter()
                .flat_map(|t| &t.placements)
                .filter_map(|p| match &p.content {
                    PlacedContent::Inline(c) => Some(c),
                    _ => None,
                }),
        )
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

    /// Every placement. Each track row is copied if another project shares it.
    pub(super) fn placements_mut(&mut self) -> impl Iterator<Item = &mut Placement> {
        self.tracks
            .iter_mut()
            .flat_map(|t| &mut t.make_mut().placements)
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
