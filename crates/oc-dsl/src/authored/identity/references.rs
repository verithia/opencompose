//! Check unchanged selectors against the remapped identities of their receivers.
use super::*;
use routing::{
    AutomationReceiver, DetectorReceiver, DetectorRequest, OutputLookup, PortCatalog,
    ReceiverExpansion, UseId, resolve_effect,
};
use std::collections::HashSet;

#[derive(Debug, PartialEq, Eq)]
enum Target {
    Effect(EffectId),
    Output(OutputConfigurationId),
    Detector(EffectId, UseId),
    ChannelDetector(EffectId),
}

pub(in crate::authored) struct Index<'a> {
    project: &'a Project,
    catalog: &'a PortCatalog,
    lookup: OutputLookup<'a>,
    presets: HashMap<&'a str, &'a PresetDefinition>,
    buses: HashMap<&'a str, &'a Bus>,
    clips: HashMap<&'a str, &'a ClipDefinition>,
}

impl<'a> Index<'a> {
    pub(in crate::authored) fn new(
        project: &'a Project,
        catalog: &'a PortCatalog,
        caps: &'a validation::Capabilities,
    ) -> Self {
        Self {
            project,
            catalog,
            lookup: OutputLookup::new(project, catalog, caps),
            presets: project
                .presets
                .iter()
                .map(|p| (p.name.as_str(), &**p))
                .collect(),
            buses: project
                .buses
                .iter()
                .map(|b| (b.name.as_str(), &**b))
                .collect(),
            clips: project
                .definitions()
                .map(|c| (c.name.as_str(), c))
                .collect(),
        }
    }

    fn instrument(
        &self,
        clip: &str,
        instrument: &str,
    ) -> Option<(
        &'a InstrumentClip,
        &'a InstrumentDefinition,
        &'a PresetDefinition,
    )> {
        let ClipContent::Instrument(content) = &self.clips.get(clip)?.content else {
            return None;
        };
        let part = content
            .instruments
            .iter()
            .find(|part| part.name == instrument)?;
        Some((content, part, self.presets.get(part.preset.as_str())?))
    }

    fn chain(
        &self,
        preset: &'a PresetDefinition,
        selector: &OutputSelector,
    ) -> Option<&'a [Effect]> {
        let port = self.catalog.resolve(preset.id, selector).ok()?;
        self.catalog.chain(preset, &port)
    }

    fn address(&self, address: &Address) -> Option<Target> {
        let chain = match address {
            Address::PresetOutputEffect { preset, output, .. } => {
                self.chain(self.presets.get(preset.as_str())?, output)?
            }
            Address::ClipOutputEffect { .. } => {
                let receivers = self
                    .lookup
                    .clip_output_effect_receivers(address, ReceiverExpansion::Structural)
                    .ok()?;
                let AutomationReceiver { effect, .. } = receivers.first()?;
                return Some(Target::Effect(*effect));
            }
            Address::BusEffect { bus, .. } => &self.buses.get(bus.as_str())?.effects,
            Address::MasterEffect { .. } => &self.project.master.as_ref()?.effects,
            Address::ClipMix {
                clip,
                instrument: Some(instrument),
                output: Some(selector),
                ..
            } => {
                let (content, part, preset) = self.instrument(clip, instrument)?;
                let port = self.catalog.resolve(preset.id, selector).ok()?;
                let selected = self
                    .catalog
                    .selected_outputs(content, part.id, preset.id)
                    .ok()?;
                return selected
                    .into_iter()
                    .find(|output| output.port.id == port.id)?
                    .configuration
                    .map(Target::Output);
            }
            _ => return None,
        };
        let (_, effect) = resolve_effect(chain, address.effect_selector()?)?;
        Some(Target::Effect(effect.id))
    }

    pub(in crate::authored) fn effect_id(&self, address: &Address) -> Option<EffectId> {
        match self.address(address)? {
            Target::Effect(id) => Some(id),
            _ => None,
        }
    }

    pub(in crate::authored) fn detector_id(&self, route: &Route) -> Option<EffectId> {
        match self.detector(route)? {
            Target::Detector(id, _) | Target::ChannelDetector(id) => Some(id),
            _ => None,
        }
    }

    fn detector(&self, route: &Route) -> Option<Target> {
        let RouteDestination::Sidechain {
            owner,
            effect,
            input,
        } = &route.destination
        else {
            return None;
        };
        let resolved = self
            .lookup
            .detectors(DetectorRequest {
                owner,
                effect,
                input: *input,
                scope: route.scope.as_ref(),
                layout: route.layout.as_deref(),
                expansion: ReceiverExpansion::Structural,
            })
            .ok()?;
        match resolved.first()? {
            DetectorReceiver::Bus { effect, .. } | DetectorReceiver::Master { effect, .. } => {
                Some(Target::ChannelDetector(*effect))
            }
            DetectorReceiver::Clip { effect, use_id, .. } => {
                Some(Target::Detector(*effect, *use_id))
            }
        }
    }
}

// Event values and playback settings cannot rebind an existing selector.
// Use this check only when the reader proves every other owner is retained.
// Changes to a port, name, preset or placement scope require full resolution.
pub(super) fn retained(previous: &Project, next: &Project, owner: EditOwner) -> bool {
    match owner {
        EditOwner::Bus(_) => true, // reconcile_owner already checked the bus signature.
        EditOwner::Clip(index) => same_receivers(&previous.clips[index], &next.clips[index]),
        EditOwner::Track(index) => {
            let (old, new) = (&previous.tracks[index], &next.tracks[index]);
            old.id == new.id
                && old.name == new.name
                && old.placements.len() == new.placements.len()
                && old.placements.iter().zip(&new.placements).all(|(a, b)| {
                    a.id == b.id
                        && a.name == b.name
                        && match (&a.content, &b.content) {
                            (PlacedContent::Inline(a), PlacedContent::Inline(b)) => {
                                same_receivers(a, b)
                            }
                            (PlacedContent::Shared(a), PlacedContent::Shared(b)) => a == b,
                            _ => false,
                        }
                })
        }
        EditOwner::Tracks(..) => false,
    }
}

fn same_receivers(a: &ClipDefinition, b: &ClipDefinition) -> bool {
    if a.id != b.id || a.name != b.name {
        return false;
    }
    match (&a.content, &b.content) {
        (ClipContent::Sample(a), ClipContent::Sample(b)) => a.mix.routes == b.mix.routes,
        (ClipContent::Automation(a), ClipContent::Automation(b)) => {
            a.target == b.target && a.receiver == b.receiver
        }
        (ClipContent::Instrument(a), ClipContent::Instrument(b)) => {
            a.outputs == b.outputs
                && a.instruments.len() == b.instruments.len()
                && a.instruments.iter().zip(&b.instruments).all(|(a, b)| {
                    a.id == b.id
                        && a.name == b.name
                        && a.preset == b.preset
                        && a.main_mix == b.main_mix
                })
        }
        _ => false,
    }
}

pub(super) fn check(previous: &Project, next: &Project) -> Result<(), IdentityError> {
    crate::probe::record(crate::probe::Stage::DocumentIndex);
    let caps = validation::Capabilities::default();
    let old_catalog = PortCatalog::new(previous, &caps);
    let new_catalog = PortCatalog::new(next, &caps);
    let old = Index::new(previous, &old_catalog, &caps);
    let new = Index::new(next, &new_catalog, &caps);
    let old_clips: HashMap<_, _> = previous.definitions().map(|clip| (clip.id, clip)).collect();
    for clip in next.definitions() {
        let Some(prior) = old_clips.get(&clip.id) else {
            continue;
        };
        if let (ClipContent::Automation(first), ClipContent::Automation(second)) =
            (&prior.content, &clip.content)
            && first.target == second.target
        {
            unchanged(
                old.address(&first.target),
                new.address(&second.target),
                "automation",
            )?;
        }
    }
    for (before, after) in super::by_name(&previous.controls.links, &next.controls.links, |link| {
        &link.name
    }) {
        let targets: HashSet<_> = before
            .targets
            .iter()
            .map(|target| target.target.canonical_text())
            .collect();
        for target in &after.targets {
            if targets.contains(&target.target.canonical_text()) {
                unchanged(
                    old.address(&target.target),
                    new.address(&target.target),
                    "control link",
                )?;
            }
        }
    }
    let old_mixes = mixes(previous);
    for (id, mix) in mixes(next) {
        let (Some(AuthoredRoutes::Explicit(before)), AuthoredRoutes::Explicit(after)) =
            (old_mixes.get(&id), mix)
        else {
            continue;
        };
        let key = |route: &Route| (route.destination.clone(), route.scope.clone());
        let previous: HashSet<_> = before.iter().map(key).collect();
        for route in after {
            if previous.contains(&key(route)) {
                unchanged(old.detector(route), new.detector(route), "sidechain")?;
            }
        }
    }
    Ok(())
}

fn unchanged(
    old: Option<Target>,
    new: Option<Target>,
    owner: &'static str,
) -> Result<(), IdentityError> {
    if old.is_some() && old != new {
        return Err(IdentityError::ReferenceRebound { owner });
    }
    Ok(())
}

pub(in crate::authored) fn mixes(project: &Project) -> HashMap<u64, &AuthoredRoutes> {
    let mut routes: HashMap<_, _> = project
        .buses
        .iter()
        .map(|bus| (bus.id.0, &bus.mix.routes))
        .collect();
    for clip in project.definitions() {
        match &clip.content {
            ClipContent::Sample(sample) => {
                routes.insert(clip.id.0, &sample.mix.routes);
            }
            ClipContent::Instrument(instrument) => {
                for part in &instrument.instruments {
                    if let Some(mix) = &part.main_mix {
                        routes.insert(part.id.0, &mix.routes);
                    }
                }
                for output in &instrument.outputs {
                    routes.insert(output.id.0, &output.mix.routes);
                }
            }
            ClipContent::Automation(_) => {}
        }
    }
    routes
}
