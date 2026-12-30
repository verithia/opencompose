use super::*;
use crate::address::{CanonicalOwner, CanonicalParameter, CanonicalPoint, SidechainOwner};
use FindingKind as F;
use routing::{DetectorReceiver, DetectorRequest, OutputLookup, ReceiverExpansion, RouteIssue};

/// The existing main-audio destinations shown by an output route picker.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum BusRouteTarget {
    Master,
    Bus { bus_id: BusId },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum RouteRefusal {
    Duplicate,
    Feedback,
    NeedsOutputFacts,
}

pub(super) fn output_label_bytes(clip: &str, instrument: &str, output: &OutputSelector) -> usize {
    let selector_bytes = match output {
        OutputSelector::Port(n) => n.len(),
        _ => 0,
    };
    // A quoted name may escape every byte plus delimiters.
    2 * (clip.len() + instrument.len() + selector_bytes) + 40
}

#[derive(Debug)]
pub enum BusRouteEditError {
    Invalid(Box<Finding>),
    NeedsOutputFacts,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct BusRouteOption {
    pub to: BusRouteTarget,
    pub refusal: Option<RouteRefusal>,
}

/// Stable identity of the insert selected by the detector picker.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum DetectorRouteReceiver {
    Master {
        effect_id: EffectId,
    },
    Bus {
        bus_id: BusId,
        effect_id: EffectId,
    },
    Clip {
        clip_id: ClipId,
        instrument_id: InstrumentId,
        output_id: Option<OutputConfigurationId>,
        preset_id: PresetId,
        effect_id: EffectId,
    },
}

#[derive(Debug, Serialize)]
pub struct DetectorRouteOption {
    pub receiver: DetectorRouteReceiver,
    pub owner: SidechainOwner,
    pub slot: usize,
    pub label: String,
    pub refusal: Option<RouteRefusal>,
}

#[derive(Debug, Serialize)]
pub struct OutputRouteOptions {
    pub choices: Vec<BusRouteOption>,
    pub detectors: Vec<DetectorRouteOption>,
}

impl Project {
    /// Inspect existing main and detector destinations for one instrument output.
    /// The optional index replaces a send in the effective route list. The caller
    /// supplies the staged project for an occurrence edit. An absent result means
    /// the output or editable send no longer exists.
    pub fn output_route_options(
        &self,
        clip: &str,
        instrument: &str,
        output: &OutputSelector,
        replace: Option<usize>,
        caps: &Capabilities,
    ) -> Result<Option<OutputRouteOptions>, Box<Finding>> {
        self.inspect_route_options(caps, |context, graph, report| {
            context.route_options(graph, clip, instrument, output, replace, report)
        })
    }

    /// Inspect existing main and detector destinations for one sample clip.
    /// The optional index replaces a send in the effective route list.
    pub fn sample_route_options(
        &self,
        clip: ClipId,
        replace: Option<usize>,
        caps: &Capabilities,
    ) -> Result<Option<OutputRouteOptions>, Box<Finding>> {
        self.inspect_route_options(caps, |context, graph, report| {
            context.sample_route_options(graph, clip, replace, report)
        })
    }

    fn inspect_route_options(
        &self,
        caps: &Capabilities,
        inspect: impl FnOnce(
            &Context<'_>,
            &(Graph, OutputLookup<'_>),
            &mut Report<'_>,
        ) -> Check<Option<OutputRouteOptions>>,
    ) -> Result<Option<OutputRouteOptions>, Box<Finding>> {
        let mut report = Report::new(None, caps);
        let mut context = Context::new(self, caps);
        let result = context.check(&mut report).and_then(|()| {
            let graph = context.graph(&mut report, true)?;
            graph.0.check(&mut report)?;
            inspect(&context, &graph, &mut report)
        });
        // A validation failure must never look like an empty, valid catalog.
        let status = result.as_ref().map(|_| ()).map_err(|span| *span);
        if let Some(error) = report
            .finish(status)
            .into_iter()
            .find(|f| f.severity() == Severity::Error)
        {
            return Err(Box::new(error));
        }
        Ok(result.ok().flatten())
    }

    /// Validate a staged connection to an existing destination. Feedback can
    /// only be ruled out when the routing graph binds every authored output.
    pub fn validate_bus_route_edit(&self, caps: &Capabilities) -> Result<(), BusRouteEditError> {
        let (findings, needs_output_facts) = run(self, caps, None);
        if let Some(error) = findings
            .into_iter()
            .find(|f| f.severity() == Severity::Error)
        {
            return Err(BusRouteEditError::Invalid(Box::new(error)));
        }
        if needs_output_facts {
            return Err(BusRouteEditError::NeedsOutputFacts);
        }
        Ok(())
    }
}

/// Keep outputs separate: a dependency on one auxiliary output does not
/// create feedback through an unrelated port.
#[derive(Debug, Clone, Eq, PartialEq, Hash)]
enum Node {
    Bus(BusId),
    Output(InstrumentId, CanonicalOutput),
    Sample(ClipId),
    Master,
}

struct Edge<'a> {
    to: usize,
    kind: DependencyKind,
    site: Site<'a>,
}
// Retain the exact outputs visited by the route graph only for picker requests.
// Rebuilding selected_outputs for each instrument rescans the entire clip.
struct PickerOutput<'a> {
    node: usize,
    clip: &'a ClipDefinition,
    instrument: &'a InstrumentDefinition,
    output: Option<OutputConfigurationId>,
    selector: &'a OutputSelector,
    preset: PresetId,
    chain: &'a [Effect],
}

#[derive(Default)]
struct Graph<'a> {
    ids: HashMap<Node, usize>,
    picker_outputs: Vec<PickerOutput<'a>>,
    names: Vec<String>,
    edges: Vec<Vec<Edge<'a>>>,
    needs_output_facts: bool,
}
impl<'a> Graph<'a> {
    fn node(&mut self, node: Node, name: impl FnOnce() -> String) -> usize {
        self.needs_output_facts |= matches!(node, Node::Output(_, CanonicalOutput::Named(_)));
        *self.ids.entry(node).or_insert_with(|| {
            self.names.push(name());
            self.edges.push(vec![]);
            self.edges.len() - 1
        })
    }
    fn connect(
        &mut self,
        from: usize,
        to: usize,
        kind: DependencyKind,
        site: Site<'a>,
        r: &mut Report,
    ) -> Check {
        r.expand::<Edge>(1, site)?;
        self.edges[from].push(Edge { to, kind, site });
        Ok(())
    }
    fn upstream(&self, source: usize, site: Site<'_>, r: &mut Report) -> Check<Vec<bool>> {
        let count = self.edges.len();
        r.expand::<Vec<usize>>(count, site)?;
        let mut incoming = vec![Vec::new(); count];
        for (from, row) in self.edges.iter().enumerate() {
            r.expand::<usize>(row.len(), site)?;
            for edge in row {
                incoming[edge.to].push(from);
            }
        }
        let mut seen = vec![false; count];
        let mut stack = vec![source];
        seen[source] = true;
        while let Some(node) = stack.pop() {
            for &parent in &incoming[node] {
                if !std::mem::replace(&mut seen[parent], true) {
                    stack.push(parent);
                }
            }
        }
        Ok(seen)
    }

    fn check(&self, r: &mut Report) -> Check {
        // A stack of (node, next edge) bounds traversal by graph size even
        // for a chain that exceeds the native call stack.
        let mut done = vec![false; self.edges.len()];
        let mut visiting = vec![None; self.edges.len()];
        for root in 0..self.edges.len() {
            if done[root] {
                continue;
            }
            let mut stack = vec![(root, 0usize)];
            visiting[root] = Some(0);
            while let Some((node, next)) = stack.last_mut() {
                let Some(edge) = self.edges[*node].get(*next) else {
                    done[*node] = true;
                    visiting[*node] = None;
                    stack.pop();
                    continue;
                };
                *next += 1;
                if let Some(begin) = visiting[edge.to] {
                    let mut cycle = Vec::new();
                    for &(i, k) in &stack[begin..] {
                        let e = &self.edges[i][k - 1];
                        r.reserve(self.names[i].len() + self.names[e.to].len(), edge.site)?;
                        cycle.push(Dependency {
                            from: self.names[i].clone(),
                            to: self.names[e.to].clone(),
                            kind: e.kind.clone(),
                        });
                    }
                    r.issue(edge.site, F::RoutingCycle { cycle })?;
                    return Ok(());
                }
                if !done[edge.to] {
                    visiting[edge.to] = Some(stack.len());
                    stack.push((edge.to, 0));
                }
            }
        }
        Ok(())
    }
}

impl<'a> Context<'a> {
    pub(super) fn routes(&self, r: &mut Report) -> Check<bool> {
        let (graph, _) = self.graph(r, false)?;
        graph.check(r)?;
        Ok(graph.needs_output_facts)
    }

    fn graph(&self, r: &mut Report, for_picker: bool) -> Check<(Graph<'a>, OutputLookup<'_>)> {
        let lookup = OutputLookup::new(self.project, &self.ports, self.caps);
        let mut graph = Graph::default();
        graph.node(Node::Master, || "master".into());
        for bus in &self.project.buses {
            graph.node(Node::Bus(bus.id), || {
                format!("bus({})", crate::address::format_address_name(&bus.name))
            });
        }
        let mut chains = HashMap::new();
        if for_picker {
            for preset in &self.project.presets {
                let at = r.site(preset.id.0, &preset.name);
                r.expand::<((PresetId, CanonicalOutput), &[Effect])>(preset.effects.len(), at)?;
                for group in &preset.effects {
                    if let Ok(port) = self.ports.resolve(preset.id, &group.selector)
                        && !matches!(port.support, routing::PortSupport::Unsupported(_))
                    {
                        chains
                            .entry((preset.id, port.canonical()))
                            .or_insert(group.chain.as_slice());
                    }
                }
            }
        }
        let mut sends = vec![];
        for c in self.project.definitions() {
            let site = r.site(c.id.0, &c.name);
            match &c.content {
                ClipContent::Sample(s) => {
                    let src = graph.node(Node::Sample(c.id), || {
                        format!("clip({}).mix", crate::address::format_address_name(&c.name))
                    });
                    sends.push((src, site, c.id.0, &s.mix));
                }
                ClipContent::Instrument(content) => {
                    let mut aux = HashMap::new();
                    for o in &content.outputs {
                        aux.entry(o.instrument).or_insert_with(Vec::new).push(o);
                    }
                    for d in &content.instruments {
                        let Some(preset) = self.presets.get(d.preset.as_str()) else {
                            continue;
                        };
                        let site = Site {
                            entry: Some(&d.name),
                            ..r.site(d.id.0, &c.name)
                        };
                        let mut add = |selector: &'a OutputSelector,
                                       configuration: Option<OutputConfigurationId>,
                                       id: u64,
                                       mix: Option<&'a OutputMix>|
                         -> Check {
                            let Ok(output) = self.output(preset.id, selector) else {
                                return Ok(());
                            };
                            let site = site.at(r.line(id).map(|l| l.span));
                            r.reserve(output_label_bytes(&c.name, &d.name, selector), site)?;
                            let chain = if chains.is_empty() {
                                None
                            } else {
                                chains.get(&(preset.id, output.clone())).copied()
                            };
                            let src = graph.node(Node::Output(d.id, output), || {
                                ControlTapAddress::Clip {
                                    clip: c.name.clone(),
                                    instrument: d.name.clone(),
                                    output: selector.clone(),
                                }
                                .canonical_text()
                            });
                            if let Some(chain) = chain {
                                r.expand::<PickerOutput>(1, site)?;
                                graph.picker_outputs.push(PickerOutput {
                                    node: src,
                                    clip: c,
                                    instrument: d,
                                    output: configuration,
                                    selector,
                                    preset: preset.id,
                                    chain,
                                });
                            }
                            if let Some(m) = mix {
                                sends.push((src, site, id, m));
                            }
                            Ok(())
                        };
                        if self.mixes.contains_key(&(d.id, CanonicalOutput::Port(1))) {
                            add(&OutputSelector::Main, None, d.id.0, d.main_mix.as_ref())?;
                        }
                        for o in aux.remove(&d.id).unwrap_or_default() {
                            add(&o.selector, Some(o.id), o.id.0, Some(&o.mix))?;
                        }
                    }
                }
                _ => {}
            }
        }
        for b in &self.project.buses {
            sends.push((
                graph.ids[&Node::Bus(b.id)],
                r.site(b.id.0, &b.name),
                b.id.0,
                &b.mix,
            ));
        }
        for (src, site, id, mix) in sends {
            let AuthoredRoutes::Explicit(routes) = &mix.routes else {
                continue;
            };
            let mut tokens = r
                .value(r.line(id), "routes")
                .and_then(|v| syntax::list(v).ok())
                .into_iter()
                .flatten();
            let mut named = HashSet::new();
            let mut unnamed = HashSet::new();
            for route in routes {
                if let Some(proof) = &mut r.placements
                    && matches!(route.destination, RouteDestination::Sidechain { .. })
                {
                    proof.isolation_blocked = true;
                }
                let at = site.at(tokens.next().and_then(|t| r.token(t)));
                let (to, aux) = match self.destination(route, &graph, &lookup) {
                    Ok(dest) => dest,
                    Err(issue) => {
                        graph.needs_output_facts |= matches!(*issue, F::OutputFacts { .. });
                        r.issue(at, *issue)?;
                        continue;
                    }
                };
                let unique = match &route.name {
                    Some(name) => named.insert(name),
                    None => unnamed.insert(unnamed_key((to, aux), route.scope.as_ref())),
                };
                if !unique {
                    r.issue(
                        at,
                        F::DuplicateRoute {
                            destination: route.destination.clone(),
                        },
                    )?;
                }
                let kind = if aux.is_some() {
                    DependencyKind::Sidechain
                } else {
                    DependencyKind::Main
                };
                graph.connect(src, to, kind, at, r)?;
            }
        }
        self.controls(&mut graph, r)?;
        Ok((graph, lookup))
    }

    fn route_options(
        &self,
        graph: &(Graph, OutputLookup),
        clip: &str,
        instrument: &str,
        output: &OutputSelector,
        replace: Option<usize>,
        report: &mut Report,
    ) -> Check<Option<OutputRouteOptions>> {
        let Some(source) = self.output_node(&graph.0, clip, instrument, output) else {
            return Ok(None);
        };
        let entry = self.entries[&(clip, instrument)];
        let preset = self.presets[entry.preset.as_str()];
        let Ok(port) = self.output(preset.id, output) else {
            return Ok(None);
        };
        let mix = self.mixes.get(&(entry.id, port)).and_then(|mix| *mix);
        let at = Site {
            owner: clip,
            entry: Some(instrument),
            span: None,
        };
        self.route_options_for(graph, source, mix, at, replace, report)
    }

    fn sample_route_options(
        &self,
        graph: &(Graph, OutputLookup),
        clip: ClipId,
        replace: Option<usize>,
        report: &mut Report,
    ) -> Check<Option<OutputRouteOptions>> {
        let Some(definition) = self.project.definitions().find(|c| c.id == clip) else {
            return Ok(None);
        };
        let ClipContent::Sample(sample) = &definition.content else {
            return Ok(None);
        };
        let Some(&source) = graph.0.ids.get(&Node::Sample(definition.id)) else {
            return Ok(None);
        };
        let at = Site {
            owner: &definition.name,
            entry: None,
            span: None,
        };
        self.route_options_for(graph, source, Some(&sample.mix), at, replace, report)
    }

    fn route_options_for(
        &self,
        (graph, lookup): &(Graph, OutputLookup),
        source: usize,
        mix: Option<&OutputMix>,
        at: Site<'_>,
        replace: Option<usize>,
        report: &mut Report,
    ) -> Check<Option<OutputRouteOptions>> {
        let routes = mix
            .map_or(&AuthoredRoutes::Omitted, |mix| &mix.routes)
            .effective();
        let replaced = if let Some(index) = replace {
            let Some(route) = routes
                .get(index)
                .filter(|route| !matches!(route.scope, Some(RouteScope::Placement(_))))
            else {
                return Ok(None);
            };
            Some(route)
        } else {
            None
        };

        let upstream = graph.upstream(source, at, report)?;
        report.expand::<BusRouteOption>(self.project.buses.len() + 1, at)?;
        let occupied: HashSet<_> = routes
            .iter()
            .enumerate()
            .filter(|(index, route)| Some(*index) != replace && route.name.is_none())
            .filter_map(|(_, route)| {
                let endpoint = self.destination(route, graph, lookup).ok()?;
                Some(unnamed_key(endpoint, route.scope.as_ref()))
            })
            .collect();
        let scope = replaced.and_then(|route| route.scope.as_ref());
        let unnamed = replaced.is_none_or(|route| route.name.is_none());
        let refusal = |node: usize, inputs: Option<(EffectId, u32)>| {
            if graph.needs_output_facts {
                Some(RouteRefusal::NeedsOutputFacts)
            } else if upstream[node] {
                Some(RouteRefusal::Feedback)
            } else if unnamed
                && match inputs {
                    None => occupied.contains(&unnamed_key((node, None), scope)),
                    Some((effect, count)) if count != 0 => {
                        let key = unnamed_key((node, Some((effect, 1))), scope);
                        occupied.contains(&key)
                            && (2..=count).all(|input| {
                                occupied
                                    .contains(&unnamed_key((node, Some((effect, input))), scope))
                            })
                    }
                    Some(_) => false,
                }
            {
                Some(RouteRefusal::Duplicate)
            } else {
                None
            }
        };
        let choice = |to, node| BusRouteOption {
            to,
            refusal: refusal(node, None),
        };
        let choices = std::iter::once(choice(BusRouteTarget::Master, graph.ids[&Node::Master]))
            .chain(self.project.buses.iter().map(|bus| {
                choice(
                    BusRouteTarget::Bus { bus_id: bus.id },
                    graph.ids[&Node::Bus(bus.id)],
                )
            }))
            .collect();
        let mut detectors = Vec::new();
        let mut add_chain = |node: usize,
                             owner: SidechainOwner,
                             chain: &[Effect],
                             receiver: &dyn Fn(EffectId) -> DetectorRouteReceiver|
         -> Check {
            report.charge(chain.len(), at)?;
            for (slot, effect) in chain.iter().enumerate() {
                let count = match &effect.device {
                    EffectType::Plugin(id) if HostedReceiver::parse(id).is_some() => {
                        match self.caps.sidechain_inputs.get(&effect.id).copied() {
                            Some(0) => continue,
                            Some(count) => count,
                            None => 0,
                        }
                    }
                    device if crate::validator::sidechain_inputs(device).is_some_and(|n| n > 0) => {
                        1
                    }
                    _ => continue,
                };
                let label = effect
                    .label
                    .as_deref()
                    .unwrap_or_else(|| match &effect.device {
                        EffectType::Plugin(id) => id,
                        device => device.lane_name(),
                    });
                report.expand::<DetectorRouteOption>(1, at)?;
                report.reserve(label.len() + graph.names[node].len(), at)?;
                detectors.push(DetectorRouteOption {
                    receiver: receiver(effect.id),
                    owner: owner.clone(),
                    slot,
                    label: label.to_owned(),
                    refusal: refusal(node, Some((effect.id, count))),
                });
            }
            Ok(())
        };
        if let Some(master) = &self.project.master {
            add_chain(
                graph.ids[&Node::Master],
                SidechainOwner::Master,
                &master.effects,
                &|effect_id| DetectorRouteReceiver::Master { effect_id },
            )?;
        }
        for bus in &self.project.buses {
            add_chain(
                graph.ids[&Node::Bus(bus.id)],
                SidechainOwner::Bus(bus.name.clone()),
                &bus.effects,
                &|effect_id| DetectorRouteReceiver::Bus {
                    bus_id: bus.id,
                    effect_id,
                },
            )?;
        }
        let active: HashSet<_> = self
            .project
            .tracks
            .iter()
            .filter(|row| !row.muted)
            .flat_map(|row| &row.placements)
            .filter(|placement| !placement.muted)
            .filter_map(|placement| match &placement.content {
                PlacedContent::Inline(clip) => Some(clip.id),
                PlacedContent::Shared(reference) => reference.id,
            })
            .collect();
        for output in &graph.picker_outputs {
            if !active.contains(&output.clip.id) {
                continue;
            }
            add_chain(
                output.node,
                SidechainOwner::Clip {
                    clip: output.clip.name.clone(),
                    instrument: output.instrument.name.clone(),
                    output: output.selector.clone(),
                },
                output.chain,
                &|effect_id| DetectorRouteReceiver::Clip {
                    clip_id: output.clip.id,
                    instrument_id: output.instrument.id,
                    output_id: output.output,
                    preset_id: output.preset,
                    effect_id,
                },
            )?;
        }
        Ok(Some(OutputRouteOptions { choices, detectors }))
    }

    fn output_node(
        &self,
        graph: &Graph,
        clip: &str,
        name: &str,
        selector: &OutputSelector,
    ) -> Option<usize> {
        let d = self.entries.get(&(clip, name))?;
        let p = self.presets.get(d.preset.as_str())?;
        let port = self.output(p.id, selector).ok()?;
        graph.ids.get(&Node::Output(d.id, port)).copied()
    }
    fn destination(
        &self,
        route: &Route,
        graph: &Graph,
        lookup: &OutputLookup,
    ) -> Result<Endpoint, Box<F>> {
        let bad = || {
            Box::new(F::UnknownRoute {
                destination: route.destination.clone(),
            })
        };
        let scoped = matches!(route.scope, Some(RouteScope::Placement(_)));
        match &route.destination {
            RouteDestination::Master if !scoped => Ok((graph.ids[&Node::Master], None)),
            RouteDestination::Bus(name) if !scoped => {
                let bus = self.buses.get(name.as_str()).ok_or_else(bad)?;
                Ok((graph.ids[&Node::Bus(bus.id)], None))
            }
            RouteDestination::Sidechain {
                owner,
                effect,
                input,
            } => {
                if let Some(RouteScope::Placement(name)) = route.scope.as_ref()
                    && !lookup.has_placement_name(name)
                {
                    return Err(bad());
                }
                let receivers = lookup
                    .detectors(DetectorRequest {
                        owner,
                        effect,
                        input: *input,
                        scope: route.scope.as_ref(),
                        layout: route.layout.as_deref(),
                        expansion: ReceiverExpansion::Structural,
                    })
                    .map_err(|issue| match issue {
                        RouteIssue::SidechainInput { available } => Box::new(F::SidechainInput {
                            destination: route.destination.clone(),
                            available,
                        }),
                        RouteIssue::NeedsOutputFacts => match owner {
                            crate::address::SidechainOwner::Clip { output, .. } => {
                                Box::new(F::OutputFacts {
                                    selector: output.clone(),
                                })
                            }
                            _ => bad(),
                        },
                        _ => bad(),
                    })?;
                let (node, effect) = match receivers.first().ok_or_else(bad)? {
                    DetectorReceiver::Master { effect, .. } => (Node::Master, *effect),
                    DetectorReceiver::Bus { bus, effect, .. } => (Node::Bus(*bus), *effect),
                    DetectorReceiver::Clip {
                        instrument,
                        port,
                        effect,
                        ..
                    } => (Node::Output(*instrument, port.canonical()), *effect),
                };
                Ok((
                    *graph.ids.get(&node).ok_or_else(bad)?,
                    Some((effect, *input)),
                ))
            }
            _ => Err(bad()),
        }
    }
    fn record_control_receivers(
        &self,
        impact: &mut ControlReceivers,
        receivers: &[crate::address::CanonicalTarget],
    ) {
        impact.unresolved |= receivers.is_empty();
        for receiver in receivers {
            impact.unresolved |= match &receiver.point {
                CanonicalPoint::EffectParameter { parameter, .. }
                | CanonicalPoint::InstrumentParameter { parameter } => matches!(
                    parameter,
                    CanonicalParameter::Hosted(_) | CanonicalParameter::Legacy(_)
                ),
                CanonicalPoint::LegacyControlLane { .. } => true,
                CanonicalPoint::Mix(_) | CanonicalPoint::MasterMix(_) => false,
            };
            match &receiver.owner {
                CanonicalOwner::Clip { clip, .. } => {
                    if let Some(clip) = self.clips.get(clip.as_str()) {
                        impact.clips.insert(clip.id);
                    } else {
                        impact.unresolved = true;
                    }
                }
                CanonicalOwner::Bus(bus) => {
                    if let Some(bus) = self.buses.get(bus.as_str()) {
                        impact.buses.insert(bus.id);
                    } else {
                        impact.unresolved = true;
                    }
                }
                CanonicalOwner::Master => impact.master = true,
                _ => impact.unresolved = true,
            }
        }
    }

    fn controls(&self, graph: &mut Graph<'a>, r: &mut Report) -> Check {
        let mut sources = HashMap::new();
        let mut names = HashSet::new();
        for (i, s) in self.project.controls.sources.iter().enumerate() {
            let line = r.controls.get(i).copied();
            let site = Site {
                owner: &s.name,
                entry: None,
                span: line.map(|l| l.span),
            };
            let ControlTapAddress::Clip {
                clip,
                instrument,
                output,
            } = &s.from;
            let node = self.output_node(graph, clip, instrument, output);
            if sources.insert(&s.name, node).is_some() {
                r.issue(
                    site,
                    F::DuplicateName {
                        namespace: "control source",
                        name: s.name.clone(),
                    },
                )?;
            }
            if node.is_none() {
                r.issue(
                    site.at(r.value(line, "from").and_then(|v| r.token(v))),
                    F::UnknownSource {
                        source_name: s.from.canonical_text(),
                    },
                )?;
            }
        }
        for (i, l) in self.project.controls.links.iter().enumerate() {
            let line = r.links.get(i).copied();
            let site = Site {
                owner: &l.name,
                entry: None,
                span: line.map(|l| l.span),
            };
            if !names.insert(&l.name) {
                r.issue(
                    site,
                    F::DuplicateName {
                        namespace: "control link",
                        name: l.name.clone(),
                    },
                )?;
            }
            let src = match &l.from {
                LinkSource::Declared(s) => match sources.get(s) {
                    Some(src) => *src,
                    None => {
                        r.issue(
                            site.at(r.value(line, "from").and_then(|v| r.token(v))),
                            F::UnknownSource {
                                source_name: s.clone(),
                            },
                        )?;
                        None
                    }
                },
                _ => None,
            };
            let mut rows = line
                .into_iter()
                .flat_map(|l| &l.children)
                .filter(|l| l.text.starts_with("->"));
            for t in &l.targets {
                let row = rows.next();
                let at = site.at(r.value(row, "target").and_then(|v| r.token(v)));
                let (target, _) = match self.target(&t.target, None) {
                    Ok(v) => v,
                    Err(e) => {
                        graph.needs_output_facts |= matches!(*e, F::OutputFacts { .. });
                        if let Some(impact) = r.control_receivers.as_mut() {
                            impact.unresolved = true;
                        }
                        r.issue(at, *e)?;
                        continue;
                    }
                };
                if src.is_none() && r.control_receivers.is_none() {
                    continue;
                }
                let receivers = if matches!(target.owner, CanonicalOwner::Preset(_)) {
                    self.receivers(target, at, r)?
                } else {
                    vec![target]
                };
                if let Some(impact) = r.control_receivers.as_mut() {
                    self.record_control_receivers(impact, &receivers);
                }
                let Some(from) = src else { continue };
                for receiver in receivers {
                    let node = match &receiver.owner {
                        CanonicalOwner::Clip {
                            clip,
                            instrument: Some(name),
                        } => {
                            let id = self.entries[&(clip.as_str(), name.as_str())].id;
                            if matches!(receiver.point, CanonicalPoint::InstrumentParameter { .. })
                            {
                                r.charge(graph.ids.len(), at)?;
                                let ports = graph
                                    .ids
                                    .iter()
                                    .filter_map(|(node, &to)| {
                                        matches!(node,Node::Output(entry,_) if *entry==id)
                                            .then_some(to)
                                    })
                                    .collect::<Vec<_>>();
                                for to in ports {
                                    graph.connect(from, to, DependencyKind::Control, at, r)?;
                                }
                                continue;
                            }
                            Node::Output(id, receiver.output)
                        }
                        CanonicalOwner::Clip { clip, .. } => {
                            Node::Sample(self.clips[clip.as_str()].id)
                        }
                        CanonicalOwner::Bus(b) => Node::Bus(self.buses[b.as_str()].id),
                        _ => Node::Master,
                    };
                    if let Some(&to) = graph.ids.get(&node) {
                        graph.connect(from, to, DependencyKind::Control, at, r)?;
                    }
                }
            }
        }
        Ok(())
    }
}

type Endpoint = (usize, Option<(EffectId, u32)>);

fn unnamed_key(
    (node, input): Endpoint,
    scope: Option<&RouteScope>,
) -> (usize, Option<(EffectId, u32)>, RouteScope) {
    (node, input, scope.cloned().unwrap_or_default())
}
