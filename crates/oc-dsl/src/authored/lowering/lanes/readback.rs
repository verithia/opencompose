//! Compact provenance for the authored writes on the prepared playback score.
use super::*;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum AutomationReadOwner {
    Performance(PerformanceId),
    Bus(BusId),
    Master,
}

/// Coordinates of one authored writer in the matching prepared score.
/// Generated resets are excluded so a read always names a source.
#[derive(Debug)]
pub struct AutomationRead {
    pub clip: ClipId,
    pub placement: PlacementId,
    pub start: Rational,
    pub end: Rational,
    pub output: Option<routing::PortId>,
    pub slot: AutomationScoreSlot,
}

#[derive(Debug, Clone, Copy)]
pub enum AutomationScoreSlot {
    Track {
        owner: usize,
        /// Pool slot for an automation lane, or gain vector slot for gain.
        index: usize,
        gain: bool,
    },
    Bus {
        owner: usize,
        index: usize,
        gain: bool,
    },
    Master {
        index: usize,
        gain: bool,
    },
}

pub(in crate::authored::lowering) type ReadIndex =
    BTreeMap<AutomationReadOwner, Vec<AutomationRead>>;
type Receiver = (AutomationReadOwner, Option<routing::PortId>);

pub(super) struct Writers<'a> {
    index: &'a mut ReadIndex,
    tracks: BTreeMap<usize, PerformanceId>,
    inserts: BTreeMap<usize, Receiver>,
    faders: BTreeMap<usize, Receiver>,
}

impl<'a> Writers<'a> {
    pub(super) fn new<'b>(
        index: &'a mut ReadIndex,
        input: &Project,
        plan: &Schedule<'_>,
        nodes: &mixer::Nodes,
        bindings: impl Iterator<Item = &'b Binding>,
    ) -> Self {
        let mut wanted_tracks = BTreeSet::new();
        let mut wanted_inserts = BTreeSet::new();
        let mut wanted_faders = BTreeSet::new();
        for binding in bindings {
            match binding.owner {
                Owner::Track(index) => wanted_tracks.insert(index),
                Owner::Bus(index) if binding.parameter.is_empty() => wanted_faders.insert(index),
                Owner::Bus(index) => wanted_inserts.insert(index),
                Owner::Master => false,
            };
        }
        let buses = if wanted_inserts.is_empty() && wanted_faders.is_empty() {
            BTreeMap::new()
        } else {
            input
                .buses
                .iter()
                .map(|bus| (bus.name.as_str(), bus.id))
                .collect()
        };
        let owner = |key: &NodeOwner| match key {
            NodeOwner::Bus(name) => buses
                .get(name.as_str())
                .map(|id| (AutomationReadOwner::Bus(*id), None)),
            NodeOwner::Output(performance, port) => Some((
                AutomationReadOwner::Performance(*performance),
                Some(port.clone()),
            )),
            NodeOwner::Sample(_) => None,
        };
        let bus_slots = |map: &BTreeMap<NodeOwner, usize>, wanted: &BTreeSet<usize>| {
            if wanted.is_empty() {
                return BTreeMap::new();
            }
            map.iter()
                .filter(|(_, index)| wanted.contains(*index))
                .filter_map(|(key, &index)| Some((index, owner(key)?)))
                .collect()
        };
        let mut cursor = 0;
        let mut instances = plan.instances.keys();
        let tracks = wanted_tracks
            .into_iter()
            .filter_map(|index| {
                let performance = *instances.nth(index - cursor)?;
                cursor = index + 1;
                Some((index, performance))
            })
            .collect();
        Self {
            index,
            tracks,
            inserts: bus_slots(&nodes.inserts, &wanted_inserts),
            faders: bus_slots(&nodes.faders, &wanted_faders),
        }
    }

    pub(super) fn record(
        &mut self,
        score: &score::Project,
        binding: &Binding,
        write: &Write,
        end: Rational,
    ) {
        let gain = binding.parameter.is_empty();
        let (receiver, slot) = match binding.owner {
            Owner::Track(owner) => {
                let track = &score.tracks[owner];
                let index = if gain {
                    track.gain_automation.len()
                } else {
                    // The lowered track appends automation after the source clips.
                    track.clips.len()
                };
                let port = gain.then_some(routing::PortId::Number(1));
                (
                    self.tracks
                        .get(&owner)
                        .map(|performance| (AutomationReadOwner::Performance(*performance), port)),
                    AutomationScoreSlot::Track { owner, index, gain },
                )
            }
            Owner::Bus(owner) => {
                let bus = &score.buses[owner];
                let index = if gain {
                    bus.gain_automation.len()
                } else {
                    bus.automation.len()
                };
                let slots = if gain { &self.faders } else { &self.inserts };
                (
                    slots.get(&owner).cloned(),
                    AutomationScoreSlot::Bus { owner, index, gain },
                )
            }
            Owner::Master => {
                let index = score.master.as_ref().map_or(0, |master| {
                    if gain {
                        master.gain_automation.len()
                    } else {
                        master.automation.len()
                    }
                });
                (
                    Some((AutomationReadOwner::Master, None)),
                    AutomationScoreSlot::Master { index, gain },
                )
            }
        };
        if let Some((owner, port)) = receiver {
            self.index.entry(owner).or_default().push(AutomationRead {
                clip: write.clip,
                placement: write.placement,
                start: write.window.start,
                end,
                output: port,
                slot,
            });
        }
    }
}
