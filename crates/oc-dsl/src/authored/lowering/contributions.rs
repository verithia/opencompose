//! Export provenance for one checked score. All indices are zero-based in
//! that score. Rebuild the map after editing the document.
use super::*;

/// A lowered performance and its matching graph coordinates.
#[derive(Debug)]
pub struct ExportScore {
    pub score: score::Project,
    pub contributions: ContributionMap,
}

impl ExportScore {
    /// Select the pre-fader taps on one arrangement row. A shared sample uses
    /// one physical track across placements, so filter its passes before mixing.
    /// Consuming the export keeps these temporary mutes out of the document.
    pub fn into_row_taps(mut self, row: TrackId) -> Result<(score::Project, Vec<usize>)> {
        let map = &self.contributions;
        if !map.rows.contains_key(&row) || self.score.tracks.len() != map.sources.len() {
            return Err(LowerError::InvalidProject);
        }
        let belongs = |id: &PlacementId| {
            map.placements
                .get(id)
                .map(|p| p.row == row)
                .ok_or(LowerError::InvalidProject)
        };
        let mut selected = Vec::new();
        for (index, source) in map.sources.iter().enumerate() {
            if !map
                .owners(source.clip)
                .is_some_and(|owners| owners.contains(&row))
            {
                continue;
            }
            let audible = match &source.performance {
                Performance::Instrument { placement, .. } => belongs(placement)?,
                Performance::Sample { clips } => {
                    let track = &mut self.score.tracks[index];
                    if track.clips.audio_count() != clips.len() {
                        return Err(LowerError::InvalidProject);
                    }
                    let mut any = false;
                    for (audio, pass) in track.audio_clips_mut().zip(clips) {
                        let keep = belongs(&pass.placement)?;
                        audio.muted |= !keep;
                        any |= keep;
                    }
                    any
                }
            };
            if audible {
                selected.push(index);
            }
        }
        Ok((self.score, selected))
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
    pub(super) edges: Vec<Edge>,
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

#[derive(Debug, PartialEq, Eq)]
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
    pub clip: ClipId,
    pub performance: Performance,
    /// None when the author selects only additional outputs.
    pub main: Option<Routing>,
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

    fn stage_owner(&self, bus: usize) -> Option<MixOwner> {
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
