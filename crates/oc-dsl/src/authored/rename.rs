//! A rename preflights every fallible condition before changing any owner.
//! Session identity lives in the project. Text references stay readable.
use super::*;
use crate::address::SidechainOwner;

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
}

impl Project {
    pub fn rename_placement(&mut self, id: PlacementId, new: &str) -> Result<(), RenameError> {
        let revision = self.next_revision(new)?;
        let all = || self.tracks.iter().flat_map(|track| &track.placements);
        let old = all()
            .find(|p| p.id == id)
            .ok_or(RenameError::Missing)?
            .name
            .clone();
        if all().any(|p| p.id != id && p.name.as_deref() == Some(new)) {
            return Err(RenameError::Duplicate);
        }
        for p in self
            .tracks
            .iter_mut()
            .flat_map(|track| &mut track.placements)
        {
            if p.id == id {
                p.name = Some(new.into())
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
        // Reopening resolves shared references by name. A rename must not
        // turn an unrelated, unresolved placement into a use of this clip.
        if self.clips.iter().any(|clip| clip.id == id)
            && self.tracks.iter().flat_map(|t| &t.placements).any(
                |p| matches!(&p.content,PlacedContent::Shared(r) if r.name==new && r.id!=Some(id)),
            )
        {
            return Err(RenameError::Duplicate);
        }
        let rename = |symbol: &mut String| {
            if *symbol == old {
                new.clone_into(symbol)
            }
        };
        let address = |target: &mut Address| match target {
            Address::ClipParameter { clip, .. }
            | Address::ClipMix { clip, .. }
            | Address::ClipOutputEffect { clip, .. } => rename(clip),
            _ => {}
        };
        for c in self.definitions_mut() {
            if c.id == id {
                new.clone_into(&mut c.name)
            }
            match &mut c.content {
                ClipContent::Automation(a) => address(&mut a.target),
                ClipContent::Sample(s) => {
                    if let Some(reference) = s.tune.as_mut().and_then(|t| t.reference.as_mut()) {
                        rename(reference)
                    }
                }
                ClipContent::Instrument(_) => {}
            }
        }
        for p in self.tracks.iter_mut().flat_map(|t| &mut t.placements) {
            if let PlacedContent::Shared(r) = &mut p.content
                && r.id == Some(id)
            {
                new.clone_into(&mut r.name)
            }
        }
        for source in &mut self.controls.sources {
            let ControlTapAddress::Clip { clip, .. } = &mut source.from;
            rename(clip)
        }
        for target in self.controls.links.iter_mut().flat_map(|l| &mut l.targets) {
            address(&mut target.target)
        }
        self.visit_routes(|route| {
            if let RouteDestination::Sidechain {
                owner: SidechainOwner::Clip { clip, .. },
                ..
            } = &mut route.destination
            {
                rename(clip)
            }
        });
        self.revision = revision;
        Ok(())
    }

    fn next_revision(&self, name: &str) -> Result<u64, RenameError> {
        if name.is_empty() || name.chars().any(char::is_control) {
            return Err(RenameError::InvalidName);
        }
        self.revision.checked_add(1).ok_or(RenameError::Revision)
    }

    pub fn definitions(&self) -> impl Iterator<Item = &ClipDefinition> {
        self.clips.iter().chain(
            self.tracks
                .iter()
                .flat_map(|t| &t.placements)
                .filter_map(|p| match &p.content {
                    PlacedContent::Inline(c) => Some(c.as_ref()),
                    _ => None,
                }),
        )
    }
    fn definitions_mut(&mut self) -> impl Iterator<Item = &mut ClipDefinition> {
        self.clips.iter_mut().chain(
            self.tracks
                .iter_mut()
                .flat_map(|t| &mut t.placements)
                .filter_map(|p| match &mut p.content {
                    PlacedContent::Inline(c) => Some(c.as_mut()),
                    _ => None,
                }),
        )
    }
    fn visit_routes(&mut self, mut visit: impl FnMut(&mut Route)) {
        let mut mix = |m: &mut OutputMix| {
            if let AuthoredRoutes::Explicit(routes) = &mut m.routes {
                routes.iter_mut().for_each(&mut visit)
            }
        };
        for bus in &mut self.buses {
            mix(&mut bus.mix)
        }
        for c in self.definitions_mut() {
            match &mut c.content {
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
