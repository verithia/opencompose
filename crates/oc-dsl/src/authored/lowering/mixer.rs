//! Project route taps onto the score graph. A bus chain has a single
//! post-fader fan-out. Separate its input, insert and fader only when a
//! branch needs another tap.
use super::*;
use crate::{
    address::{EffectSelector, OutputSelector, RouteEntry, SidechainOwner},
    ast::ParamValue,
};
use contributions::{
    Edge, EdgeId, InsertBoundary, Link, MixOwner, Performance, Receiver, Routing, Stage, Target,
};
use routing::{
    DetectorReceiver, DetectorRequest, OutputLookup, PortId, PortSupport, ReceiverExpansion,
    RouteIssue, UseId,
};
use score_adapter::params;

pub(super) fn effects(chain: &[Effect], budget: &mut Budget) -> Result<Vec<score::Effect>> {
    budget.charge(chain.len())?;
    chain
        .iter()
        .map(|e| {
            if let EffectType::Plugin(id) = &e.device {
                budget.payload(id.len())?;
            }
            budget.payload(e.label.as_ref().map_or(0, String::len))?;
            if e.invalid_eq_widths().next().is_some() {
                return Err(LowerError::InvalidProject);
            }
            let mut attributes = params(&e.attributes, budget)?;
            let mut bypass = false;
            if let Some(i) = attributes.iter().position(|(name, _)| name == "bypass") {
                let ParamValue::Bool(b) = attributes.remove(i).1 else {
                    return Err(gap("bypass", PlaybackGap::ParameterValue));
                };
                bypass = b;
            }
            Ok(score::Effect {
                label: e.label.clone(),
                effect_type: e.device.clone(),
                params: attributes,
                bypass,
                sidechain_source: None,
            })
        })
        .collect()
}

pub(super) fn db(level: Option<Level>) -> Result<f64> {
    let n = match level {
        Some(Level::Db(n)) => n,
        Some(Level::Percent(n)) => 20.0 * (n / 100.0).log10(),
        None => 0.0,
        Some(Level::Silence) => f64::NEG_INFINITY,
    };
    if !n.is_finite() {
        return Err(gap("level", PlaybackGap::ParameterValue));
    }
    Ok(n)
}

pub(super) fn amount(level: Option<Level>) -> Result<f64> {
    let value = match level {
        Some(Level::Percent(n)) => n / 100.0,
        Some(Level::Silence) => 0.0,
        _ => 10.0_f64.powf(db(level)? / 20.0),
    };
    if !(0.0..=4.0).contains(&value) {
        return Err(gap("route level", PlaybackGap::ParameterValue));
    }
    Ok(value)
}

fn balance(pan: f64) -> score::Effect {
    use oc_device_schema::stereo_matrix::{LEFT_FROM_LEFT, RIGHT_FROM_RIGHT};
    score::Effect {
        label: None,
        effect_type: EffectType::StereoMatrix,
        params: vec![
            (
                LEFT_FROM_LEFT.id.into(),
                ParamValue::Percentage((1.0 - pan.max(0.0)) * 100.0),
            ),
            (
                RIGHT_FROM_RIGHT.id.into(),
                ParamValue::Percentage((1.0 + pan.min(0.0)) * 100.0),
            ),
        ],
        bypass: false,
        sidechain_source: None,
    }
}

// A user bus may legally have the same spelling as a rendered source.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum NodeOwner {
    Bus(String),
    Output(PerformanceId, PortId),
    Sample(String),
}
#[derive(Default)]
pub(super) struct Nodes {
    pub inserts: BTreeMap<NodeOwner, usize>,
    pub faders: BTreeMap<NodeOwner, usize>,
    pub silent: BTreeSet<NodeOwner>,
}

struct Mixer<'a, 'g, 'm> {
    contributions: Option<&'m mut ContributionMap>,
    repeated_instruments: Option<BTreeSet<InstrumentId>>,
    lookup: &'g OutputLookup<'a>,
    bus_names: BTreeMap<BusId, &'a str>,
    buses: Vec<score::Bus>,
    by_name: BTreeMap<String, usize>,
    nodes: Nodes,
    keys: BTreeMap<(Target, usize), (u32, usize)>,
    master_chain: Option<score::Master>,
    sink: Option<usize>,
    master: Option<usize>,
}

impl Mixer<'_, '_, '_> {
    fn add(&mut self, name: String, stage: Stage) -> Result<usize> {
        let id = self.buses.len();
        if name == "master" || self.by_name.insert(name.clone(), id).is_some() {
            return Err(LowerError::InvalidProject);
        }
        if let Some(map) = self.contributions.as_deref_mut() {
            map.stages.push(stage);
        }
        self.buses.push(score::Bus {
            name,
            routes_explicit: true,
            route_entries: vec![],
            effects: vec![],
            gain_automation: vec![],
            automation: vec![],
            volume_db: 0.0,
            mute: false,
            solo: false,
            input_routes: vec![],
        });
        Ok(id)
    }
    fn stage(&mut self, stage: Stage) -> Result<usize> {
        // Session names cannot contain control characters.
        self.add(format!("\u{1f}stage.{}", self.buses.len()), stage)
    }
    fn name(&self, target: Target) -> &str {
        match target {
            Target::Master => "master",
            Target::Bus(i) => &self.buses[i].name,
        }
    }
    fn record(&mut self, id: EdgeId, target: Target, link: Link) {
        if let Some(map) = self.contributions.as_deref_mut() {
            map.edges.push(Edge { id, target, link });
        }
    }
    fn connect(&mut self, bus: usize, target: Target, link: Link) {
        let route = self.buses[bus].route_entries.len();
        self.record(EdgeId::Route { bus, route }, target, link);
        let entry = RouteEntry::plain_name(self.name(target));
        self.buses[bus].route_entries.push(entry);
    }
    fn through(&mut self, from: usize, stage: Stage) -> Result<usize> {
        let dst = self.stage(stage)?;
        self.connect(from, Target::Bus(dst), Link::Internal);
        Ok(dst)
    }
    fn sink(&mut self) -> Result<Target> {
        if self.sink.is_none() {
            let sink = self.stage(Stage::Sink)?;
            self.buses[sink].mute = true;
            self.connect(sink, Target::Master, Link::Internal);
            self.sink = Some(sink);
        }
        Ok(Target::Bus(self.sink.unwrap()))
    }
    fn master(&mut self) -> Result<Target> {
        if self.master.is_none() {
            let send = self.stage(Stage::MasterSum)?;
            self.connect(send, Target::Master, Link::Internal);
            self.master = Some(send);
        }
        Ok(Target::Bus(self.master.unwrap()))
    }
    fn output(&mut self, source: usize, track: &mut score::Track, target: Target) {
        let link = match target {
            Target::Master => Link::ImplicitMaster,
            Target::Bus(_) => {
                track.mix.output = Some(self.name(target).into());
                Link::Internal
            }
        };
        self.record(EdgeId::Output { source }, target, link);
    }
    fn disconnect(&mut self, source: usize, track: &mut score::Track) -> Result<()> {
        let sink = self.sink()?;
        self.output(source, track, sink);
        Ok(())
    }
    fn detector(
        &mut self,
        receiver: Receiver,
        effect_id: EffectId,
        slot: usize,
        input: u32,
        route: &Route,
    ) -> Result<Target> {
        let unsupported = || {
            gap(
                route.destination.canonical_text(),
                PlaybackGap::SidechainSend,
            )
        };
        let target = match receiver {
            Receiver::Master => Some(Target::Master),
            Receiver::Inserts(index) => Some(Target::Bus(index)),
            Receiver::Dormant { .. } => None,
        };
        if let Some(target) = target
            && let Some(&(selected, index)) = self.keys.get(&(target, slot))
        {
            // The mixer sums feeds for a single detector. Never fold two
            // distinct native input ports into that same detector.
            if selected != input {
                return Err(unsupported());
            }
            return Ok(Target::Bus(index));
        }
        // Dormant keys still need distinct destinations when multiple
        // definition-wide sends leave the same bus. None has a return.
        let key = self.stage(Stage::Detector {
            receiver,
            slot,
            input,
        })?;
        let sink = self.sink()?;
        self.connect(key, sink, Link::Internal);
        if let Some(target) = target {
            let source = self.buses[key].name.clone();
            let chain = match target {
                Target::Master => &mut self.master_chain.as_mut().ok_or_else(unsupported)?.effects,
                Target::Bus(index) => &mut self.buses[index].effects,
            };
            let effect = chain.get_mut(slot).ok_or_else(unsupported)?;
            if matches!(&effect.effect_type, EffectType::Plugin(_)) {
                // An explicit host index is checked against the loaded inventory
                // at preparation, including the first input.
                let index = ParamValue::Number(f64::from(input - 1));
                if effect
                    .params
                    .iter()
                    .any(|(name, value)| name == "sidechain_input" && value != &index)
                {
                    return Err(unsupported());
                }
                if !effect
                    .params
                    .iter()
                    .any(|(name, _)| name == "sidechain_input")
                {
                    effect.params.push(("sidechain_input".into(), index));
                }
            }
            effect.sidechain_source = Some(source);
            self.keys.insert((target, slot), (input, key));
            self.record(EdgeId::Sidechain { detector: key }, target, Link::Internal);
            self.index_detector(key, effect_id, route);
        }
        Ok(Target::Bus(key))
    }
    fn index_detector(&mut self, key: usize, effect_id: EffectId, route: &Route) {
        let Some(map) = self.contributions.as_deref_mut() else {
            return;
        };
        let Stage::Detector {
            receiver,
            slot,
            input,
        } = map.stages[key]
        else {
            return;
        };
        let RouteDestination::Sidechain { owner, .. } = &route.destination else {
            return;
        };
        let (chain, owner, alias): (_, _, Option<&str>) = match (receiver, owner) {
            (Receiver::Master, SidechainOwner::Master) => {
                let Some(master) = &self.master_chain else {
                    return;
                };
                (&master.effects, SidechainOwner::Master, None)
            }
            (Receiver::Inserts(index), SidechainOwner::Bus(name)) => (
                &self.buses[index].effects,
                SidechainOwner::Bus(name.clone()),
                None,
            ),
            (
                Receiver::Inserts(index),
                SidechainOwner::Clip {
                    clip, instrument, ..
                },
            ) => {
                let (source, port) = match map.stage_owner(index) {
                    Some(MixOwner::Main(source)) => (source, 1),
                    Some(MixOwner::Additional { source, port, .. }) => (source, port),
                    _ => return,
                };
                let Performance::Instrument { id, preset, .. } = &map.sources[source].performance
                else {
                    return;
                };
                // Scoped sends can create a key for only one use of a
                // repeated clip. An unscoped tap still cannot select it.
                let repeated = self.repeated_instruments.get_or_insert_with(|| {
                    let mut seen = BTreeSet::new();
                    map.sources
                        .iter()
                        .filter_map(|source| match &source.performance {
                            Performance::Instrument { id, .. } if !seen.insert(*id) => Some(*id),
                            _ => None,
                        })
                        .collect()
                });
                if repeated.contains(id) {
                    return;
                }
                let output = if port == 1 {
                    OutputSelector::Main
                } else {
                    OutputSelector::Output(port)
                };
                (
                    &self.buses[index].effects,
                    SidechainOwner::Clip {
                        clip: clip.clone(),
                        instrument: instrument.clone(),
                        output,
                    },
                    self.lookup.catalog().port_alias(*preset, port),
                )
            }
            _ => return,
        };
        let label = chain[slot].label.as_deref().filter(|label| {
            chain
                .iter()
                .position(|effect| effect.label.as_deref() == Some(*label))
                == Some(slot)
        });
        map.record_detector(
            key,
            effect_id,
            RouteDestination::Sidechain {
                owner,
                effect: EffectSelector::Position(slot + 1),
                input,
            },
            label,
            alias,
        );
    }
    fn destinations(&mut self, route: &Route, budget: &mut Budget) -> Result<Vec<Target>> {
        let unsupported = |form| gap(route.destination.canonical_text(), form);
        if route.layout.is_some() {
            return Err(unsupported(PlaybackGap::SendRouteLayout));
        }
        let scoped = matches!(route.scope, Some(RouteScope::Placement(_)));
        match &route.destination {
            RouteDestination::Master if !scoped => Ok(vec![Target::Master]),
            RouteDestination::Bus(name) if !scoped => self
                .by_name
                .get(name)
                .map(|&index| vec![Target::Bus(index)])
                .ok_or_else(|| LowerError::UnknownBus(name.clone())),
            RouteDestination::Sidechain {
                owner,
                effect,
                input,
            } => {
                let resolve = |expansion| {
                    self.lookup
                        .detectors(DetectorRequest {
                            owner,
                            effect,
                            input: *input,
                            scope: route.scope.as_ref(),
                            layout: route.layout.as_deref(),
                            expansion,
                        })
                        .map_err(|issue| match issue {
                            RouteIssue::NeedsOutputFacts => {
                                unsupported(PlaybackGap::OutputSelector)
                            }
                            _ => unsupported(PlaybackGap::SidechainSend),
                        })
                };
                let mut receivers = resolve(ReceiverExpansion::Uses)?;
                // An unplaced or entirely muted definition keeps a dormant
                // detector node for its authored send, with no audible return.
                if !scoped
                    && !receivers.iter().any(|receiver| {
                        !matches!(receiver, DetectorReceiver::Clip { active: false, .. })
                    })
                {
                    receivers = resolve(ReceiverExpansion::Structural)?;
                }
                budget.charge(receivers.len())?;
                let mut targets = Vec::new();
                for receiver in receivers {
                    let (receiver, effect, slot, support) = match receiver {
                        DetectorReceiver::Master {
                            effect,
                            slot,
                            support,
                            ..
                        } => (Receiver::Master, effect, slot, support),
                        DetectorReceiver::Bus {
                            bus,
                            effect,
                            slot,
                            support,
                            ..
                        } => {
                            let owner = NodeOwner::Bus(self.bus_names[&bus].into());
                            (
                                Receiver::Inserts(self.nodes.inserts[&owner]),
                                effect,
                                slot,
                                support,
                            )
                        }
                        DetectorReceiver::Clip {
                            use_id,
                            port,
                            effect,
                            slot,
                            active,
                            support,
                            ..
                        } => {
                            let receiver = match use_id {
                                UseId::Placement {
                                    placement,
                                    instrument,
                                } if active => {
                                    let owner = NodeOwner::Output(
                                        PerformanceId {
                                            placement,
                                            instrument,
                                        },
                                        port.id.clone(),
                                    );
                                    let index =
                                        *self.nodes.inserts.get(&owner).ok_or_else(|| {
                                            unsupported(PlaybackGap::SidechainSend)
                                        })?;
                                    Receiver::Inserts(index)
                                }
                                UseId::Placement { .. } if !scoped => continue,
                                _ => Receiver::Dormant {
                                    use_id,
                                    port: port
                                        .number
                                        .ok_or_else(|| unsupported(PlaybackGap::OutputSelector))?,
                                },
                            };
                            (receiver, effect, slot, support)
                        }
                    };
                    match support {
                        PortSupport::Ready => {
                            targets.push(self.detector(receiver, effect, slot, *input, route)?)
                        }
                        PortSupport::Unsupported(form) => return Err(unsupported(form)),
                        PortSupport::NeedsFacts => {
                            return Err(unsupported(PlaybackGap::OutputSelector));
                        }
                    }
                }
                Ok(targets)
            }
            _ => Err(unsupported(PlaybackGap::BusRouteScope)),
        }
    }
    fn begin(
        &mut self,
        owner: &NodeOwner,
        input: usize,
        mix: &OutputMix,
        chain: &[Effect],
        budget: &mut Budget,
    ) -> Result<()> {
        let fx = effects(chain, budget)?;
        let slot = if matches!(&mix.routes,AuthoredRoutes::Explicit(routes) if routes.iter().any(|r|r.tap==Some(RouteTap::PreFx)))
        {
            self.through(input, Stage::Inserts { input })?
        } else {
            input
        };
        if let Some(map) = self.contributions.as_deref_mut() {
            let Some(Stage::Input { owner, .. }) = map.stages.get(input) else {
                return Err(LowerError::InvalidProject);
            };
            let boundary = InsertBoundary {
                slot,
                effects: chain.iter().map(|effect| effect.id).collect(),
            };
            if map.inserts.insert(*owner, boundary).is_some() {
                return Err(LowerError::InvalidProject);
            }
        }
        self.buses[slot].effects = fx;
        if self.nodes.inserts.insert(owner.to_owned(), slot).is_some() {
            return Err(LowerError::InvalidProject);
        }
        Ok(())
    }
    fn finish(
        &mut self,
        owner: &NodeOwner,
        input: usize,
        mix: &OutputMix,
        budget: &mut Budget,
    ) -> Result<()> {
        let insert = self.nodes.inserts[owner];
        let fader = if matches!(&mix.routes,AuthoredRoutes::Explicit(routes) if routes.iter().any(|r|r.tap==Some(RouteTap::Pre)))
        {
            self.through(insert, Stage::Fader { input })?
        } else {
            insert
        };
        self.nodes.faders.insert(owner.to_owned(), fader);
        let pan = mix.pan.unwrap_or_default();
        if pan != 0.0 {
            self.buses[fader].effects.push(balance(pan))
        }
        if matches!(mix.gain, Some(Level::Percent(0.0) | Level::Silence)) {
            self.nodes.silent.insert(owner.to_owned());
            self.buses[fader].mute = true
        } else {
            self.buses[fader].volume_db = db(mix.gain)?
        }
        match &mix.routes {
            AuthoredRoutes::Omitted => self.connect(fader, Target::Master, Link::ImplicitMaster),
            AuthoredRoutes::Explicit(routes) => {
                for (ordinal, route) in routes.iter().enumerate() {
                    let destinations = self.destinations(route, budget)?;
                    let mut stage = match route.tap.unwrap_or_default() {
                        RouteTap::Post => fader,
                        RouteTap::Pre => insert,
                        RouteTap::PreFx => input,
                    };
                    let pan = route.pan.unwrap_or_default();
                    let gain = amount(route.level)?;
                    if gain != 1.0 || pan != 0.0 || route.name.is_some() {
                        stage = self.through(stage, Stage::Send { input, ordinal })?;
                        if gain == 0.0 {
                            self.buses[stage].mute = true
                        } else {
                            self.buses[stage].volume_db = db(route.level)?
                        }
                        if pan != 0.0 {
                            self.buses[stage].effects.push(balance(pan))
                        }
                    }
                    for destination in destinations {
                        self.connect(stage, destination, Link::route(ordinal, route));
                    }
                }
                if self.buses[fader].route_entries.is_empty() {
                    let sink = self.sink()?;
                    self.connect(fader, sink, Link::Internal);
                }
            }
        }
        Ok(())
    }
}

fn send(target: String, source: Option<score::SendSource>) -> score::Send {
    score::Send {
        target,
        amount: 1.0,
        source,
        pre_fader: false,
        pan: 0.0,
        destination: None,
        tap: RouteTap::Post,
        layout: None,
        scope: RouteScope::All,
        name: None,
    }
}

fn has_destination(mix: &OutputMix) -> bool {
    // Omission sends to master. Even a sidechain-only or zero-level send
    // retains the voice, regardless of the current fader or mute state.
    Routing::from(mix) != Routing::Disconnected
}

pub(super) fn project(
    input: &Project,
    plan: &mut Schedule,
    lookup: &OutputLookup,
    output: &mut score::Project,
    samples: &BTreeMap<String, &OutputMix>,
    purpose: ScorePurpose,
    contributions: Option<&mut ContributionMap>,
) -> Result<Nodes> {
    let catalog = lookup.catalog();
    let mut mixer = Mixer {
        contributions,
        repeated_instruments: None,
        lookup,
        bus_names: input
            .buses
            .iter()
            .map(|bus| (bus.id, bus.name.as_str()))
            .collect(),
        buses: Vec::new(),
        by_name: BTreeMap::new(),
        nodes: Nodes::default(),
        keys: BTreeMap::new(),
        master_chain: input
            .master
            .as_ref()
            .map(|master| -> Result<_> {
                Ok(score::Master {
                    effects: effects(&master.effects, &mut plan.budget)?,
                    gain_automation: vec![],
                    automation: vec![],
                    volume_db: db(master.gain)?,
                    loudness_target: master.loudness,
                    input_routes: vec![],
                })
            })
            .transpose()?,
        sink: None,
        master: None,
    };
    let mut nodes = Vec::new();
    for b in &input.buses {
        let index = mixer.add(
            b.name.clone(),
            Stage::Input {
                owner: MixOwner::Bus(b.id),
                routing: (&b.mix).into(),
            },
        )?;
        mixer.buses[index].mute = b.muted;
        let owner = NodeOwner::Bus(b.name.clone());
        mixer.begin(&owner, index, &b.mix, &b.effects, &mut plan.budget)?;
        nodes.push((owner, index, &b.mix));
    }
    let default_mix = OutputMix::default();
    let mut checked_presets = BTreeSet::new();
    // The adapter emits the ordered instrument instances first. Sample
    // tracks follow that prefix and never enter the instrument port pass.
    for (source_index, (track, instance)) in output
        .tracks
        .iter_mut()
        .zip(plan.instances.values_mut())
        .enumerate()
    {
        let key = &track.name;
        debug_assert_eq!(key, &instance.name);
        let ClipContent::Instrument(c) = &instance.clip.content else {
            unreachable!()
        };
        if checked_presets.insert(instance.preset.id)
            && let Some(selector) = catalog.unresolved_insert_group(instance.preset)
        {
            return Err(gap(selector.canonical_text(), PlaybackGap::OutputSelector));
        }
        let selected = catalog
            .selected_outputs(c, instance.id.instrument, instance.preset.id)
            .map_err(|_| gap(instance.label(), PlaybackGap::OutputSelector))?;
        // A placement owns the performance, not the preset or its fader.
        // Apply the same source trim before the per-port inserts. Extra
        // ports bypass the main buffer and have their own internal edge.
        let trim = amount(instance.placement.trim)?;
        let mut main = None;
        let mut connected_extra = false;
        for selected in selected {
            if selected.main {
                main = Some(selected);
                continue;
            }
            let mix = selected.mix.ok_or(LowerError::InvalidProject)?;
            connected_extra |= has_destination(mix);
            let unsupported = || {
                gap(
                    selected.selector.canonical_text(),
                    PlaybackGap::OutputSelector,
                )
            };
            let number = match selected.port.support {
                PortSupport::Ready => selected.port.number.ok_or_else(unsupported)?,
                PortSupport::Unsupported(form) => {
                    return Err(gap(selected.selector.canonical_text(), form));
                }
                PortSupport::NeedsFacts => return Err(unsupported()),
            };
            let source = score::SendSource {
                owner: key.clone(),
                output: number.try_into().map_err(|_| unsupported())?,
            };
            let index = mixer.stage(Stage::Input {
                owner: MixOwner::Additional {
                    source: source_index,
                    output: selected.configuration.ok_or(LowerError::InvalidProject)?,
                    port: number,
                },
                routing: mix.into(),
            })?;
            let chain = catalog
                .chain(instance.preset, &selected.port)
                .unwrap_or_default();
            let owner = NodeOwner::Output(instance.id, selected.port.id);
            mixer.begin(&owner, index, mix, chain, &mut plan.budget)?;
            nodes.push((owner, index, mix));
            mixer.record(
                EdgeId::Send {
                    source: source_index,
                    send: track.mix.sends.len(),
                },
                Target::Bus(index),
                Link::Internal,
            );
            let mut port_feed = send(mixer.buses[index].name.clone(), Some(source));
            port_feed.amount = trim;
            track.mix.sends.push(port_feed);
        }
        let main_mix = main.as_ref().map(|main| main.mix.unwrap_or(&default_mix));
        if let Some(map) = mixer.contributions.as_deref_mut() {
            if let Some(index) = catalog.verified_ports(instance.preset.id) {
                map.ports
                    .entry(instance.preset.id)
                    .or_insert_with(|| index.clone());
            }
            map.sources[source_index].main = main_mix.map(Into::into);
        }
        if purpose == ScorePurpose::Playback
            && !connected_extra
            && !main_mix.is_some_and(has_destination)
        {
            // Keep the routing graph and automation receivers. Prune both
            // sides of the note-to-span mapping before checking ownership.
            track.phrases[0].events.clear();
            instance.events.clear();
            if let Some(map) = mixer.contributions.as_deref_mut()
                && let Performance::Instrument { notes, .. } =
                    &mut map.sources[source_index].performance
            {
                notes.clear();
            }
        }
        let (Some(main), Some(mix)) = (main, main_mix) else {
            mixer.disconnect(source_index, track)?;
            continue;
        };
        if main.port.support != PortSupport::Ready {
            return Err(gap(
                main.selector.canonical_text(),
                PlaybackGap::OutputSelector,
            ));
        }
        if trim != 1.0 {
            plan.budget.charge(1)?;
            plan.budget.payload("factor".len())?;
            track.effects.push(score::Effect {
                label: None,
                effect_type: EffectType::Gain,
                params: vec![("factor".into(), ParamValue::Number(trim))],
                bypass: false,
                sidechain_source: None,
            });
        }
        let chain = catalog
            .chain(instance.preset, &main.port)
            .unwrap_or_default();
        if !chain.is_empty() {
            let index = mixer.stage(Stage::Input {
                owner: MixOwner::Main(source_index),
                routing: mix.into(),
            })?;
            let owner = NodeOwner::Output(instance.id, main.port.id);
            mixer.begin(&owner, index, mix, chain, &mut plan.budget)?;
            nodes.push((owner, index, mix));
            mixer.output(source_index, track, Target::Bus(index));
        }
    }
    for (owner, index, mix) in nodes {
        mixer.finish(&owner, index, mix, &mut plan.budget)?;
    }
    let instances = plan
        .instances
        .values()
        .map(Some)
        .chain(std::iter::repeat(None));
    for (source_index, (track, instance)) in output.tracks.iter_mut().zip(instances).enumerate() {
        if track.mix.output.is_some() {
            continue;
        }
        let mix = match instance {
            Some(instance) => instance.instrument.main_mix.as_ref(),
            None => samples.get(&track.name).copied(),
        };
        let Some(mix) = mix else {
            mixer.output(source_index, track, Target::Master);
            continue;
        };
        let silent = matches!(mix.gain, Some(Level::Silence | Level::Percent(0.0)));
        if silent {
            mixer.nodes.silent.insert(if let Some(instance) = instance {
                NodeOwner::Output(instance.id, PortId::Number(1))
            } else {
                NodeOwner::Sample(track.name.clone())
            });
        } else {
            track.mix.volume_db = db(mix.gain)?
        }
        track.mix.pan = mix.pan.unwrap_or_default();
        if let AuthoredRoutes::Explicit(routes) = &mix.routes {
            mixer.disconnect(source_index, track)?;
            for (ordinal, r) in routes.iter().enumerate() {
                for mut dest in mixer.destinations(r, &mut plan.budget)? {
                    if dest == Target::Master {
                        dest = mixer.master()?
                    }
                    let mut s = send(mixer.name(dest).into(), None);
                    s.tap = match r.tap.unwrap_or_default() {
                        RouteTap::PreFx | RouteTap::Pre => RouteTap::Pre,
                        RouteTap::Post => RouteTap::Post,
                    };
                    s.pre_fader = s.tap == RouteTap::Pre;
                    s.amount = if silent && !s.pre_fader {
                        0.0
                    } else {
                        amount(r.level)?
                    };
                    s.pan = r.pan.unwrap_or_default();
                    s.name = r.name.clone();
                    mixer.record(
                        EdgeId::Send {
                            source: source_index,
                            send: track.mix.sends.len(),
                        },
                        dest,
                        Link::route(ordinal, r),
                    );
                    track.mix.sends.push(s);
                }
            }
        } else if silent {
            mixer.disconnect(source_index, track)?
        } else {
            mixer.output(source_index, track, Target::Master);
        }
    }
    output.buses = mixer.buses;
    output.master = mixer.master_chain;
    Ok(mixer.nodes)
}
