//! Identity-aware graph edits. A binding with a single source or a
//! single automation target cannot be split across independent definitions.
use super::super::rename::address_symbol;
use super::*;

fn dependency(value: Dependency) -> EditError {
    EditError::Dependency(Box::new(value))
}

fn preset_symbol(target: &mut Address) -> Option<&mut String> {
    match target {
        Address::PresetParameter { preset, .. } | Address::PresetOutputEffect { preset, .. } => {
            Some(preset)
        }
        _ => None,
    }
}

fn reference(c: &ClipDefinition) -> PlacedContent {
    PlacedContent::Shared(ClipReference {
        name: c.name.clone(),
        id: Some(c.id),
    })
}

impl Project {
    pub(super) fn share(&mut self, id: PlacementId) -> Result<()> {
        let p = self.placed_mut(id)?;
        let PlacedContent::Inline(c) = &p.content else {
            return Err(EditError::Target);
        };
        let r = reference(c);
        let PlacedContent::Inline(owned) = std::mem::replace(&mut p.content, r) else {
            unreachable!()
        };
        self.clips.push(owned);
        Ok(())
    }
    pub(super) fn inline(&mut self, id: PlacementId) -> Result<()> {
        let PlacedContent::Shared(r) = &self.placed(id)?.content else {
            return Err(EditError::Target);
        };
        let index = self
            .clips
            .iter()
            .position(|c| Some(c.id) == r.id)
            .ok_or(EditError::Target)?;
        if let Some(other) = self.tracks.iter().flat_map(|t| &t.placements).find(|p| {
            p.id != id && matches!(&p.content,PlacedContent::Shared(other) if other.id==r.id)
        }) {
            return Err(dependency(Dependency::Placement(other.id)));
        }
        let clip = self.clips.remove(index);
        self.placed_mut(id)?.content = PlacedContent::Inline(clip);
        Ok(())
    }
    fn preset_uses(&mut self, mut visit: impl FnMut(&mut String)) {
        for c in self.definitions_mut() {
            match &mut c.make_mut().content {
                ClipContent::Instrument(i) => {
                    for d in &mut i.instruments {
                        visit(&mut d.preset)
                    }
                }
                ClipContent::Automation(a) => {
                    if let Some(s) = preset_symbol(&mut a.target) {
                        visit(s)
                    }
                }
                _ => {}
            }
        }
        for t in self.controls.links.iter_mut().flat_map(|l| &mut l.targets) {
            if let Some(s) = preset_symbol(&mut t.target) {
                visit(s)
            }
        }
    }
    fn check_preset_name(&mut self, name: &str) -> Result<()> {
        let mut used = self.presets.iter().any(|p| p.name == name);
        self.preset_uses(|s| used |= s == name);
        if used {
            return Err(RenameError::Duplicate.into());
        }
        Ok(())
    }
    pub(super) fn rename_preset(
        &mut self,
        id: PresetId,
        name: &str,
        bytes: &mut usize,
    ) -> Result<()> {
        let index = self
            .presets
            .iter()
            .position(|p| p.id == id)
            .ok_or(EditError::Target)?;
        if self.presets[index].name == name {
            return Ok(());
        }
        self.check_preset_name(name)?;
        let old = self.presets[index].name.clone();
        let mut copies = 1;
        self.preset_uses(|s| copies += usize::from(*s == old));
        super::super::rename::reserve_name(bytes, copies, name)?;
        name.clone_into(&mut self.presets[index].make_mut().name);
        self.preset_uses(|s| {
            if *s == old {
                name.clone_into(s)
            }
        });
        Ok(())
    }
    pub(super) fn unique_preset(
        &mut self,
        id: InstrumentId,
        name: &str,
        ids: &mut Ids,
    ) -> Result<()> {
        self.check_preset_name(name)?;
        let (clip, entry) = self
            .definitions()
            .find_map(|c| match &c.content {
                ClipContent::Instrument(i) => i
                    .instruments
                    .iter()
                    .find(|d| d.id == id)
                    .map(|d| (c.name.clone(), d.clone())),
                _ => None,
            })
            .ok_or(EditError::Target)?;
        let copy = self
            .presets
            .iter()
            .find(|p| p.name == entry.preset)
            .ok_or(EditError::Target)?;
        ids.reserve(copy)?;
        let mut copy = PresetDefinition::clone(copy);
        let local=self.definitions().any(|c|matches!(&c.content,ClipContent::Automation(a) if matches!(&a.target,Address::ClipParameter{clip:n,instrument,..} if *n==clip && *instrument==entry.name)));
        for c in self.definitions() {
            if let ClipContent::Automation(a) = &c.content
                && a.target.preset_name() == Some(&entry.preset)
                && !(local && matches!(a.target, Address::PresetParameter { .. }))
            {
                return Err(dependency(Dependency::Automation(c.id)));
            }
        }
        self.copy_links(&entry.preset, name, preset_symbol, ids)?;
        copy.id = PresetId(ids.next()?);
        name.clone_into(&mut copy.name);
        for e in copy.effects.iter_mut().flat_map(|g| &mut g.chain) {
            e.id = EffectId(ids.next()?);
        }
        self.presets.push(copy.into());
        for c in self.definitions_mut() {
            let owns = matches!(&c.content, ClipContent::Instrument(i) if i.instruments.iter().any(|d| d.id == id));
            if owns
                && let ClipContent::Instrument(i) = &mut c.make_mut().content
                && let Some(d) = i.instruments.iter_mut().find(|d| d.id == id)
            {
                name.clone_into(&mut d.preset);
            }
        }
        Ok(())
    }
    fn copy_links(
        &mut self,
        old: &str,
        new: &str,
        symbol: fn(&mut Address) -> Option<&mut String>,
        ids: &mut Ids,
    ) -> Result<()> {
        for link in &mut self.controls.links {
            let mut targets = Vec::new();
            for t in &mut link.targets {
                if symbol(&mut t.target).is_some_and(|s| s == old) {
                    ids.reserve(t)?;
                    ids.reserve(&new)?;
                    let mut copy = t.clone();
                    new.clone_into(symbol(&mut copy.target).ok_or(EditError::Target)?);
                    targets.push(copy)
                }
            }
            link.targets.extend(targets)
        }
        Ok(())
    }
    pub(super) fn unique_clip(&mut self, id: PlacementId, name: &str, ids: &mut Ids) -> Result<()> {
        let placement = self.placed(id)?;
        let PlacedContent::Shared(r) = &placement.content else {
            return Err(EditError::Target);
        };
        let copy = self
            .clips
            .iter()
            .find(|c| Some(c.id) == r.id)
            .ok_or(EditError::Target)?;
        ids.reserve(copy)?;
        let mut copy = ClipDefinition::clone(copy);
        let selected = placement.name.clone();
        let old = copy.name.clone();
        self.copy_clip(&mut copy, name, ids)?;
        self.placed_mut(id)?.content = reference(&copy);
        self.clips.push(copy.into());
        let mut budget = Ok(());
        self.route_lists(|routes| {
            let mut additions = Vec::new();
            for r in routes.iter_mut() {
                let RouteDestination::Sidechain {
                    owner: SidechainOwner::Clip { clip, .. },
                    ..
                } = &mut r.destination
                else {
                    continue;
                };
                if clip != &old {
                    continue;
                }
                if budget.is_err() {
                    return;
                }
                if let Some(RouteScope::Placement(n)) = &r.scope {
                    if selected.as_ref() == Some(n) {
                        budget = ids.reserve(&name);
                        if budget.is_err() {
                            return;
                        }
                        name.clone_into(clip);
                    }
                    continue;
                }
                budget = ids.reserve(r).and_then(|_| ids.reserve(&name));
                if budget.is_err() {
                    return;
                }
                let mut next = r.clone();
                if let RouteDestination::Sidechain {
                    owner: SidechainOwner::Clip { clip, .. },
                    ..
                } = &mut next.destination
                {
                    name.clone_into(clip)
                }
                if let Some(n) = &mut next.name {
                    *n = format!("{n}_{}", id.0)
                }
                additions.push(next);
            }
            routes.extend(additions);
        });
        budget
    }
    pub(super) fn copy_clip(
        &mut self,
        c: &mut ClipDefinition,
        name: &str,
        ids: &mut Ids,
    ) -> Result<()> {
        let mut used = self.definitions().any(|c| c.name == name)
            || self
                .tracks
                .iter()
                .flat_map(|t| &t.placements)
                .any(|p| matches!(&p.content,PlacedContent::Shared(r) if r.name==name));
        self.visit_clip_references(|s| used |= s == name);
        if used {
            return Err(RenameError::Duplicate.into());
        }
        self.single_target_dependencies(&c.name)?;
        self.copy_links(&c.name, name, address_symbol, ids)?;
        c.id = ClipId(ids.next()?);
        name.clone_into(&mut c.name);
        match &mut c.content {
            ClipContent::Instrument(i) => {
                let mut map = BTreeMap::new();
                for d in &mut i.instruments {
                    let fresh = InstrumentId(ids.next()?);
                    map.insert(d.id, fresh);
                    d.id = fresh;
                    for e in &mut d.events {
                        e.id = EventId(ids.next()?);
                    }
                }
                for o in &mut i.outputs {
                    o.instrument = *map.get(&o.instrument).ok_or(EditError::Target)?;
                    o.id = OutputConfigurationId(ids.next()?);
                }
            }
            ClipContent::Automation(a) => {
                for point in &mut a.points {
                    point.id = PointId(ids.next()?);
                }
            }
            ClipContent::Sample(_) => {}
        }
        Ok(())
    }
    fn single_target_dependencies(&self, name: &str) -> Result<()> {
        for c in self.definitions() {
            match &c.content {
                ClipContent::Automation(a) if a.target.clip_name() == Some(name) => {
                    return Err(dependency(Dependency::Automation(c.id)));
                }
                ClipContent::Sample(s)
                    if s.tune.as_ref().and_then(|t| t.reference.as_deref()) == Some(name) =>
                {
                    return Err(dependency(Dependency::Tune(c.id)));
                }
                _ => {}
            }
        }
        if let Some(s) = self
            .controls
            .sources
            .iter()
            .find(|s| s.from.clip_name() == name)
        {
            return Err(dependency(Dependency::Source(s.name.clone())));
        }
        Ok(())
    }
    pub(super) fn delete(&mut self, id: Definition) -> Result<()> {
        let name = match id {
            Definition::Clip(id) => {
                let c = self
                    .clips
                    .iter()
                    .find(|c| c.id == id)
                    .ok_or(EditError::Target)?;
                if let Some(p) = self
                    .tracks
                    .iter()
                    .flat_map(|t| &t.placements)
                    .find(|p| matches!(&p.content,PlacedContent::Shared(r) if r.id==Some(id)))
                {
                    return Err(dependency(Dependency::Placement(p.id)));
                }
                self.single_target_dependencies(&c.name)?;
                let name = c.name.clone();
                let mut dep = None;
                self.visit_routes(|r|{
                    if matches!(&r.destination,RouteDestination::Sidechain{owner:SidechainOwner::Clip{clip,..},..} if *clip==name){
                        dep=Some(Dependency::Sidechain{destination:r.destination.clone(),scope:r.scope.clone().unwrap_or_default(),name:r.name.clone()})
                    }
                });
                if let Some(dep) = dep {
                    return Err(dependency(dep));
                }
                name
            }
            Definition::Preset(id) => {
                let name = self
                    .presets
                    .iter()
                    .find(|p| p.id == id)
                    .ok_or(EditError::Target)?
                    .name
                    .clone();
                for c in self.definitions() {
                    match &c.content {
                        ClipContent::Instrument(i) => {
                            if let Some(d) = i.instruments.iter().find(|d| d.preset == name) {
                                return Err(dependency(Dependency::Instrument(d.id)));
                            }
                        }
                        ClipContent::Automation(a) if a.target.preset_name() == Some(&name) => {
                            return Err(dependency(Dependency::Automation(c.id)));
                        }
                        _ => {}
                    }
                }
                name
            }
        };
        for l in &self.controls.links {
            for (index, t) in l.targets.iter().enumerate() {
                if match id {
                    Definition::Clip(_) => t.target.clip_name(),
                    Definition::Preset(_) => t.target.preset_name(),
                } == Some(&name)
                {
                    return Err(dependency(Dependency::Link {
                        link: l.name.clone(),
                        index,
                    }));
                }
            }
        }
        match id {
            Definition::Clip(id) => self.clips.retain(|c| c.id != id),
            Definition::Preset(id) => self.presets.retain(|p| p.id != id),
        }
        Ok(())
    }
}
