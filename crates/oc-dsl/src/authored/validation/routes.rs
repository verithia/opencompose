use super::*;
use crate::address::{CanonicalOwner, CanonicalPoint, SidechainOwner};
use FindingKind as F;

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
#[derive(Default)]
struct Graph<'a> {
    ids: HashMap<Node, usize>,
    names: Vec<String>,
    edges: Vec<Vec<Edge<'a>>>,
}
impl<'a> Graph<'a> {
    fn node(&mut self, node: Node, name: impl FnOnce() -> String) -> usize {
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
    pub(super) fn routes(&self, r: &mut Report) -> Check {
        let mut graph = Graph::default();
        graph.node(Node::Master, || "master".into());
        for bus in &self.project.buses {
            graph.node(Node::Bus(bus.id), || {
                format!("bus({})", crate::address::format_address_name(&bus.name))
            });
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
                        let mut add = |selector: &OutputSelector,
                                       id: u64,
                                       mix: Option<&'a OutputMix>|
                         -> Check {
                            let Ok(output) = self.output(preset.id, selector) else {
                                return Ok(());
                            };
                            let site = site.at(r.line(id).map(|l| l.span));
                            let selector_bytes = match selector {
                                OutputSelector::Port(n) => n.len(),
                                _ => 0,
                            };
                            // A quoted name may escape every byte plus delimiters.
                            r.reserve(
                                2 * (c.name.len() + d.name.len() + selector_bytes) + 40,
                                site,
                            )?;
                            let src = graph.node(Node::Output(d.id, output), || {
                                ControlTapAddress::Clip {
                                    clip: c.name.clone(),
                                    instrument: d.name.clone(),
                                    output: selector.clone(),
                                }
                                .canonical_text()
                            });
                            if let Some(m) = mix {
                                sends.push((src, site, id, m));
                            }
                            Ok(())
                        };
                        if self.mixes.contains_key(&(d.id, CanonicalOutput::Port(1))) {
                            add(&OutputSelector::Main, d.id.0, d.main_mix.as_ref())?;
                        }
                        for o in aux.remove(&d.id).unwrap_or_default() {
                            add(&o.selector, o.id.0, Some(&o.mix))?;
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
            let tokens = r
                .value(r.line(id), "routes")
                .and_then(|v| syntax::list(v).ok())
                .unwrap_or_default();
            let mut named = HashSet::new();
            let mut unnamed = HashSet::new();
            for (i, route) in routes.iter().enumerate() {
                let at = site.at(tokens.get(i).and_then(|t| r.token(t)));
                let (to, aux) = match self.destination(route, &graph) {
                    Ok(dest) => dest,
                    Err(issue) => {
                        r.issue(at, *issue)?;
                        continue;
                    }
                };
                let unique = match &route.name {
                    Some(name) => named.insert(name),
                    None => unnamed.insert((to, aux, route.scope.clone().unwrap_or_default())),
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
        graph.check(r)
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
    fn destination(&self, route: &Route, graph: &Graph) -> Result<Endpoint, Box<F>> {
        let bad = || {
            Box::new(F::UnknownRoute {
                destination: route.destination.clone(),
            })
        };
        let scoped = if let Some(RouteScope::Placement(n)) = &route.scope {
            Some(
                self.project
                    .tracks
                    .iter()
                    .flat_map(|t| &t.placements)
                    .find(|p| p.name.as_ref() == Some(n))
                    .ok_or_else(bad)?,
            )
        } else {
            None
        };
        match &route.destination {
            RouteDestination::Master if scoped.is_none() => Ok((graph.ids[&Node::Master], None)),
            RouteDestination::Bus(name) if scoped.is_none() => {
                let b = self.buses.get(name.as_str()).ok_or_else(bad)?;
                Ok((graph.ids[&Node::Bus(b.id)], None))
            }
            RouteDestination::Sidechain {
                owner,
                effect,
                input,
            } => {
                let (node, chain) = match owner {
                    SidechainOwner::Bus(b) => {
                        let b = self.buses.get(b.as_str()).ok_or_else(bad)?;
                        (graph.ids[&Node::Bus(b.id)], b.effects.as_slice())
                    }
                    SidechainOwner::Clip {
                        clip,
                        instrument,
                        output,
                    } => {
                        if let Some(p) = scoped {
                            let name = match &p.content {
                                PlacedContent::Inline(c) => &c.name,
                                PlacedContent::Shared(s) => &s.name,
                            };
                            if name != clip {
                                return Err(bad());
                            }
                        }
                        let node = self
                            .output_node(graph, clip, instrument, output)
                            .ok_or_else(bad)?;
                        let p = self.instrument_preset(clip, instrument).ok_or_else(bad)?;
                        let port = self.output(p.id, output).map_err(|_| bad())?;
                        (node, self.chain(p, &port).ok_or_else(bad)?)
                    }
                };
                let (_, fx) = targets::effect(chain, effect).ok_or_else(bad)?;
                let available = crate::validator::sidechain_inputs(&fx.device)
                    .map(|n| n as u32)
                    .or_else(|| self.caps.sidechain_inputs.get(&fx.id).copied());
                if let Some(count) = available
                    && (*input == 0 || *input > count)
                {
                    return Err(Box::new(F::SidechainInput {
                        destination: route.destination.clone(),
                        available: count,
                    }));
                }
                Ok((node, Some((fx.id, *input))))
            }
            _ => Err(bad()),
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
                let (target, _) = match self.target(&t.target) {
                    Ok(v) => v,
                    Err(e) => {
                        r.issue(at, *e)?;
                        continue;
                    }
                };
                let Some(from) = src else { continue };
                let receivers = if matches!(target.owner, CanonicalOwner::Preset(_)) {
                    self.receivers(target, at, r)?
                } else {
                    vec![target]
                };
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
