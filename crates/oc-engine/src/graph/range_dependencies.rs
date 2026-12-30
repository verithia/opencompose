//! Ancestry of the prepared offline mix, including detector and control feeds.

use super::prepared::{PreparedKey, PreparedSignalNames};
use super::*;
use std::collections::HashSet;

const MAX_NODES: usize = 4096;
const MAX_EDGES: usize = 24_576;

#[derive(Clone, Copy, Eq, Hash, PartialEq)]
pub(crate) enum SignalNode {
    Master,
    TrackSource(usize),
    TrackInsert(usize),
    TrackOutput(usize),
    BusInsert(usize),
    BusOutput(usize),
}

pub(crate) struct SignalDependencies {
    inputs: HashMap<SignalNode, Vec<SignalNode>>,
    pub(crate) buses: HashMap<String, usize>,
}

impl SignalDependencies {
    pub(crate) fn visit(
        &self,
        root: SignalNode,
        budget: &mut usize,
        mut visit: impl FnMut(SignalNode),
    ) -> bool {
        let mut visited = HashSet::new();
        let mut pending = vec![root];
        while let Some(node) = pending.pop() {
            if visited.insert(node) {
                visit(node);
                let sources = self
                    .inputs
                    .get(&node)
                    .map(Vec::as_slice)
                    .unwrap_or_default();
                let Some(remaining) = budget.checked_sub(1 + sources.len()) else {
                    return false;
                };
                *budget = remaining;
                pending.extend_from_slice(sources);
            }
        }
        true
    }
}

impl AudioGraph {
    pub(crate) fn signal_dependencies(&self) -> Option<SignalDependencies> {
        use SignalNode::*;
        let nodes = self
            .routing
            .len()
            .checked_mul(3)?
            .checked_add(self.bus_order.len().checked_mul(2)?)?;
        if nodes >= MAX_NODES {
            return None;
        }
        let scratch;
        let prepared = if let Some(prepared) = &self.prepared {
            prepared
        } else {
            scratch = PreparedGraph::new(self, 0).ok()?;
            &scratch
        };
        let names = PreparedSignalNames::new(self, prepared);
        let mut inputs = HashMap::<_, Vec<_>>::new();
        let mut edges = 0;
        let mut edge = |target, source| {
            edges += 1;
            if edges <= MAX_EDGES {
                inputs.entry(target).or_default().push(source);
            }
        };
        let mut chain = |target, bindings: &[(Option<String>, Option<String>)]| {
            for (key, control) in bindings {
                if let Some(control) = control.as_deref().and_then(|name| names.control(name)) {
                    edge(
                        target,
                        TrackInsert(self.control_runtimes[control].source_track),
                    );
                } else if let Some(key) = key
                    .as_deref()
                    .and_then(|name| names.key(name, matches!(target, TrackInsert(_))))
                {
                    edge(
                        target,
                        match key {
                            PreparedKey::Track(index) => TrackInsert(index),
                            PreparedKey::Bus(index) => BusInsert(index),
                        },
                    );
                }
            }
        };
        chain(Master, &prepared.master_inputs);
        for (index, track) in prepared.tracks.iter().enumerate() {
            chain(TrackInsert(index), &track.inputs);
        }
        for (index, bus) in prepared.buses.iter().enumerate() {
            chain(BusInsert(index), &bus.inputs);
        }
        for (index, (track, route)) in prepared.tracks.iter().zip(&self.routing).enumerate() {
            edge(TrackInsert(index), TrackSource(index));
            if route.mute || self.control_only.get(index) == Some(&true) {
                continue;
            }
            edge(TrackOutput(index), TrackInsert(index));
            if let Some(ride) = self.control_gains.get(index).and_then(Option::as_ref)
                && let Some(control) = self.control_runtimes.get(ride.source)
            {
                edge(TrackOutput(index), TrackInsert(control.source_track));
            }
            if track.direct_to_master {
                edge(Master, TrackOutput(index));
            }
            for ((_, bus), send) in track.send_keys.iter().zip(&route.sends) {
                if let Some(&target) = names.buses.get(bus.as_str()) {
                    edge(
                        BusInsert(target),
                        if send.pre_fader {
                            TrackInsert(index)
                        } else {
                            TrackOutput(index)
                        },
                    );
                }
            }
            for (_, bus) in &track.aux_routes {
                if let Some(&target) = names.buses.get(bus.as_str()) {
                    edge(BusInsert(target), TrackSource(index));
                }
            }
        }
        for (index, bus) in prepared.buses.iter().enumerate() {
            if !self.bus_chains.get(&bus.name)?.audible {
                continue;
            }
            edge(BusOutput(index), BusInsert(index));
            for route in &bus.routes {
                if route.target == "master" {
                    edge(Master, BusOutput(index));
                } else if let Some(&target) = names.buses.get(route.target.as_str()) {
                    edge(BusInsert(target), BusOutput(index));
                }
            }
        }
        if edges > MAX_EDGES {
            return None;
        }
        Some(SignalDependencies {
            inputs,
            buses: names
                .buses
                .into_iter()
                .map(|(name, index)| (name.to_owned(), index))
                .collect(),
        })
    }
}
