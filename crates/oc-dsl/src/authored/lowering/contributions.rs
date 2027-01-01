//! Export provenance for one checked score. All indices are zero-based in
//! that score. Rebuild the map after editing the document.
use super::*;
mod print;
mod tap;
use crate::address::{EffectSelector, OutputSelector, RouteDestination, SidechainOwner};
pub use print::{PrintError, RowPrint, RowTaps};
use std::collections::HashMap;
pub use tap::{CaptureStage, OutputTap, PerformanceStage, TapNode, TapPoint};

/// A lowered performance and its matching graph coordinates.
#[derive(Debug)]
pub struct ExportScore {
    pub score: score::Project,
    pub contributions: ContributionMap,
}

impl ExportScore {
    /// Select a row's pre-fader taps without muting other rows that may
    /// still supply detector inputs to its processing graph.
    pub fn into_row_taps(self, row: TrackId) -> Result<(score::Project, Vec<usize>)> {
        let selected = self.row_sources(row)?;
        Ok((self.score, selected))
    }

    fn row_sources(&self, row: TrackId) -> Result<Vec<usize>> {
        let map = &self.contributions;
        if !map.rows.contains_key(&row) || self.score.tracks.len() != map.sources.len() {
            return Err(LowerError::InvalidProject);
        }
        let selected = map
            .sources
            .iter()
            .enumerate()
            .filter_map(|(slot, source)| (source.tap_row() == Some(row)).then_some(slot))
            .collect();
        Ok(selected)
    }
}

/// No paths, printed names or device state are needed to identify a signal.
#[derive(Debug, Default, PartialEq)]
pub struct ContributionMap {
    rows: BTreeMap<TrackId, Row>,
    placements: BTreeMap<PlacementId, PlacementOrigin>,
    owners: BTreeMap<ClipId, BTreeSet<TrackId>>,
    pub(super) sources: Vec<Source>,
    pub(super) stages: Vec<Stage>,
    /// Graph insert boundary and authored slots before fader balance.
    pub(super) inserts: HashMap<MixOwner, InsertBoundary>,
    pub(super) ports: HashMap<PresetId, std::sync::Arc<crate::address::PortIndex>>,
    pub(super) edges: Vec<Edge>,
    detectors: HashMap<RouteDestination, Option<(usize, EffectId)>>,
}

#[derive(Debug, PartialEq)]
pub(super) struct InsertBoundary {
    pub slot: usize,
    pub effects: Vec<EffectId>,
}

#[derive(Debug, PartialEq)]
pub struct Row {
    pub muted: bool,
    pub placements: Vec<PlacementId>,
}

#[derive(Debug, PartialEq)]
pub struct PlacementOrigin {
    pub row: TrackId,
    pub clip: ClipId,
    pub muted: bool,
    pub kind: PlacementKind,
    /// Pass index in placement order. Muted rows and placements have none.
    pub passes: Vec<Pass>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PlacementKind {
    Instrument,
    Sample,
    Automation,
}

/// Absolute quarter coordinates. The end is exclusive. The origin includes slip.
#[derive(Debug, PartialEq, Eq)]
pub struct Pass {
    pub start: Rational,
    pub end: Rational,
    pub origin: Rational,
}

#[derive(Debug, PartialEq, Eq, Clone, Copy)]
pub struct PassId {
    pub placement: PlacementId,
    pub pass: usize,
}

#[derive(Debug, PartialEq, Eq)]
pub struct NoteOrigin {
    pub occurrence: PassId,
    pub event: EventId,
    /// Zero-based note or pad index within the authored event.
    pub member: usize,
    pub channel: u8,
}

#[derive(Debug, PartialEq)]
pub enum Performance {
    Instrument {
        /// The placement owns one performance. Another placement of the same
        /// clip and instrument is a different performance with its own tail.
        placement: PlacementId,
        id: InstrumentId,
        preset: PresetId,
        /// One per score note in phrase order, including every chord tone.
        notes: Vec<NoteOrigin>,
    },
    Sample {
        /// One per score audio clip on this source in insertion order.
        clips: Vec<PassId>,
    },
}

#[derive(Debug, PartialEq)]
pub struct Source {
    /// A source feeds exactly one visible row. Reusing its clip on another
    /// row produces another tap, even when both placements overlap.
    pub row: TrackId,
    /// A preview retains this source only to drive a sidechain.
    pub(super) detector_only: bool,
    pub clip: ClipId,
    pub performance: Performance,
    /// None when the author selects only additional outputs.
    pub main: Option<Routing>,
}

impl Source {
    /// Detector dependencies participate in playback without contributing
    /// to a selected dry stem, even on the same row as the requested part.
    pub fn tap_row(&self) -> Option<TrackId> {
        (!self.detector_only).then_some(self.row)
    }
}

#[derive(Debug, PartialEq, Eq, Clone, Copy, Hash)]
pub enum Routing {
    ImplicitMaster,
    Disconnected,
    Sends,
}

impl From<&OutputMix> for Routing {
    fn from(mix: &OutputMix) -> Self {
        match &mix.routes {
            AuthoredRoutes::Omitted => Self::ImplicitMaster,
            AuthoredRoutes::Explicit(routes) if routes.is_empty() => Self::Disconnected,
            AuthoredRoutes::Explicit(_) => Self::Sends,
        }
    }
}

#[derive(Debug, PartialEq, Eq, Clone, Copy, Hash)]
pub enum MixOwner {
    Bus(BusId),
    Main(usize),
    Additional {
        source: usize,
        output: OutputConfigurationId,
        port: u32,
    },
}

#[derive(Debug, PartialEq, Eq, Clone, Copy, Hash)]
pub enum Receiver {
    Master,
    Inserts(usize),
    Dormant { use_id: routing::UseId, port: u32 },
}

/// Indexed by score bus. Split stages point straight to the input of
/// the same output mix, even when inserts and fader both split off.
#[derive(Debug, PartialEq, Eq, Clone, Copy, Hash)]
pub enum Stage {
    Input {
        owner: MixOwner,
        routing: Routing,
    },
    Inserts {
        input: usize,
    },
    Fader {
        input: usize,
    },
    Send {
        input: usize,
        ordinal: usize,
    },
    Detector {
        receiver: Receiver,
        slot: usize,
        input: u32,
    },
    Sink,
    MasterSum,
}

#[derive(Debug, PartialEq, Eq, Clone, Copy, PartialOrd, Ord)]
pub enum EdgeId {
    Output { source: usize },
    Send { source: usize, send: usize },
    Route { bus: usize, route: usize },
    Sidechain { detector: usize },
}

#[derive(Debug, PartialEq, Eq, PartialOrd, Ord, Clone, Copy)]
pub enum Target {
    Master,
    Bus(usize),
}

/// For a split send, the final edge carries its authored parameters.
/// The stage or score send already applies them to the signal.
#[derive(Debug, PartialEq, Clone, Copy)]
pub enum Link {
    Internal,
    ImplicitMaster,
    Route {
        ordinal: usize,
        tap: RouteTap,
        level: Option<Level>,
        pan: Option<f64>,
    },
}

impl Link {
    pub(super) fn route(ordinal: usize, route: &Route) -> Self {
        Self::Route {
            ordinal,
            tap: route.tap.unwrap_or_default(),
            level: route.level,
            pan: route.pan,
        }
    }
}

#[derive(Debug, PartialEq)]
pub struct Edge {
    pub id: EdgeId,
    pub target: Target,
    pub link: Link,
}

impl ContributionMap {
    /// Physical post-fader output in this lowering, before send level and pan.
    /// Pre-FX and pre-fader routes can split a named bus over three nodes.
    pub fn bus_output(&self, id: BusId) -> Option<usize> {
        let input = self.stages.iter().position(
            |stage| matches!(stage, Stage::Input { owner: MixOwner::Bus(bus), .. } if *bus == id),
        )?;
        let mut output = input;
        for (slot, stage) in self.stages.iter().enumerate() {
            match stage {
                Stage::Fader { input: origin } if *origin == input => return Some(slot),
                Stage::Inserts { input: origin } if *origin == input => output = slot,
                _ => {}
            }
        }
        Some(output)
    }

    /// Resolve a detector input in the checked lowering. An
    /// unscoped clip address must identify one active performance. Rebuild
    /// this map after an edit.
    pub fn detector_input(&self, target: &RouteDestination) -> Option<(usize, EffectId)> {
        self.detectors.get(target).copied().flatten()
    }

    pub(super) fn stage_owner(&self, bus: usize) -> Option<MixOwner> {
        let input = match *self.stages.get(bus)? {
            Stage::Input { owner, .. } => return Some(owner),
            Stage::Inserts { input } | Stage::Fader { input } | Stage::Send { input, .. } => input,
            _ => return None,
        };
        match self.stages[input] {
            Stage::Input { owner, .. } => Some(owner),
            _ => None,
        }
    }

    pub(super) fn record_detector(
        &mut self,
        index: usize,
        effect_id: EffectId,
        target: RouteDestination,
        label: Option<&str>,
        port_alias: Option<&str>,
    ) {
        let RouteDestination::Sidechain {
            owner,
            effect,
            input,
        } = target
        else {
            return;
        };
        let (mut owners, mut effects) = (vec![owner.clone()], vec![effect]);
        if let SidechainOwner::Clip {
            clip,
            instrument,
            output,
        } = owner
        {
            let alternatives = (output == OutputSelector::Main)
                .then_some(OutputSelector::Output(1))
                .into_iter()
                .chain(port_alias.map(|alias| OutputSelector::Port(alias.into())));
            owners.extend(alternatives.map(|output| SidechainOwner::Clip {
                clip: clip.clone(),
                instrument: instrument.clone(),
                output,
            }));
        }
        effects.extend(label.map(|label| EffectSelector::Label(label.into())));
        for owner in owners {
            for effect in &effects {
                let target = RouteDestination::Sidechain {
                    owner: owner.clone(),
                    effect: effect.clone(),
                    input,
                };
                let resolved = Some((index, effect_id));
                self.detectors
                    .entry(target)
                    .and_modify(|existing| {
                        if *existing != resolved {
                            *existing = None;
                        }
                    })
                    .or_insert(resolved);
            }
        }
    }

    pub fn rows(&self) -> &BTreeMap<TrackId, Row> {
        &self.rows
    }
    pub fn placements(&self) -> &BTreeMap<PlacementId, PlacementOrigin> {
        &self.placements
    }
    /// The complete set of active rows using this clip, including silent passes.
    pub fn owners(&self, clip: ClipId) -> Option<&BTreeSet<TrackId>> {
        self.owners.get(&clip)
    }
    /// Indexed by score track.
    pub fn sources(&self) -> &[Source] {
        &self.sources
    }
    /// Indexed by score bus.
    pub fn stages(&self) -> &[Stage] {
        &self.stages
    }
    pub fn edges(&self) -> &[Edge] {
        &self.edges
    }
    /// Shared utilities have no individual owner. For the master sum,
    /// attribute the incoming sends separately before summing.
    pub fn owner(&self, edge: &Edge) -> Option<MixOwner> {
        match edge.id {
            EdgeId::Output { source } => self
                .sources
                .get(source)?
                .main
                .map(|_| MixOwner::Main(source)),
            EdgeId::Send { source, .. } => {
                if edge.link == Link::Internal
                    && let Target::Bus(bus) = edge.target
                {
                    return self.stage_owner(bus);
                }
                Some(MixOwner::Main(source))
            }
            EdgeId::Route { bus, .. } => self.stage_owner(bus),
            EdgeId::Sidechain { .. } => None,
        }
    }

    pub(super) fn row(&mut self, row: &TrackRow) {
        self.rows.insert(
            row.id,
            Row {
                muted: row.muted,
                placements: row.placements.iter().map(|p| p.id).collect(),
            },
        );
    }

    pub(super) fn placement(&mut self, row: &TrackRow, p: &Placement, clip: &ClipDefinition) {
        let kind = match clip.content {
            ClipContent::Instrument(_) => PlacementKind::Instrument,
            ClipContent::Sample(_) => PlacementKind::Sample,
            ClipContent::Automation(_) => PlacementKind::Automation,
        };
        self.placements.insert(
            p.id,
            PlacementOrigin {
                row: row.id,
                clip: clip.id,
                muted: p.muted,
                kind,
                passes: Vec::new(),
            },
        );
        if !row.muted && !p.muted {
            self.owners.entry(clip.id).or_default().insert(row.id);
        }
    }

    pub(super) fn pass(&mut self, occurrence: &Occurrence<'_>) -> Result<()> {
        let w = occurrence.window;
        self.placements
            .get_mut(&occurrence.placement.id)
            .ok_or(LowerError::InvalidProject)?
            .passes
            .push(Pass {
                start: w.start,
                end: w.end,
                origin: w.origin,
            });
        Ok(())
    }
}

#[cfg(test)]
mod tests;
