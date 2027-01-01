//! Static authored routing scope for one replacement preview selection.
//!
//! Resolve off the audio thread on the exact checked snapshot used for
//! preparation. Neither the document nor the normal playback/export score
//! carries this state. These are structural roles, not cursor activity.
//! A renderer must consume *edges* and keep main and detector processing
//! separate where their contributing inputs differ.

use super::*;
use lowering::PerformanceId;
use routing::{
    DetectorReceiver, DetectorRequest, OutputLookup, PortCatalog, ReceiverExpansion, UseId,
};
use std::collections::BTreeMap;

mod incoming;
pub use incoming::{IncomingSource, IncomingSourceSlot, IncomingTarget, visit_incoming};

/// Cap the request before deduplication, then independently cap the graph
/// expanded across uses of shared definitions.
pub const MAX_PREVIEW_ITEMS: usize = MAX_EDGES;

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum PreviewError {
    #[error("preview selection or expanded routing exceeds the limit")]
    Limit,
    #[error("unknown preview track {0:?}")]
    Track(TrackId),
    #[error("unknown preview placement {0:?}")]
    Placement(PlacementId),
    #[error("the detector receiver needs native output names")]
    NeedsOutputFacts,
    #[error("invalid authored routing snapshot")]
    Invalid,
    #[error(
        "cannot preview a selection affected by control links or with unresolved control receivers"
    )]
    Control,
}

type Result<T> = std::result::Result<T, PreviewError>;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(tag = "kind", content = "id", rename_all = "snake_case")]
pub enum Node {
    Placement(PlacementId),
    Bus(BusId),
    Master,
}

/// The main signal and detector contributions are independent. In
/// particular, a main connection upstream of a key can be key-only.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
pub struct Role {
    pub main: bool,
    pub key: bool,
}

#[derive(Debug, Clone, Copy, Serialize)]
pub struct Participation {
    pub node: Node,
    pub muted: bool,
    pub role: Role,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct Detector {
    pub effect: EffectId,
    pub input: u32,
}

#[derive(Debug, Clone, Copy, Serialize)]
pub struct RouteRef {
    /// Absent on buses and samples. An instrument's implicit main has no
    /// output configuration ID.
    pub instrument: Option<InstrumentId>,
    pub output: Option<OutputConfigurationId>,
    /// Zero-based within that mix on this snapshot. None is implicit master.
    pub index: Option<usize>,
    pub to: Node,
    /// A clip detector identifies the performance receiving the key.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub receiver: Option<PerformanceId>,
    /// Exact insert and its one-based auxiliary port.
    pub detector: Option<Detector>,
}

#[derive(Debug, Clone, Copy, Serialize)]
pub struct Edge {
    pub from: Node,
    pub route: RouteRef,
    pub role: Role,
}

#[derive(Debug, Serialize)]
pub struct Plan {
    /// Retain the two independent owners even when their union is unchanged.
    pub tracks: BTreeSet<TrackId>,
    pub placements: BTreeSet<PlacementId>,
    /// Unmuted requested audio sources, including disconnected ones.
    pub roots: BTreeSet<PlacementId>,
    /// Audio nodes only. Never infer automation exclusion from this list.
    pub nodes: Vec<Participation>,
    pub edges: Vec<Edge>,
}

struct Receivers<'a> {
    buses: BTreeMap<&'a str, BusId>,
    presets: BTreeMap<&'a str, PresetId>,
    lookup: OutputLookup<'a>,
    catalog: &'a PortCatalog,
}

impl<'a> Receivers<'a> {
    fn new(
        project: &'a Project,
        catalog: &'a PortCatalog,
        caps: &'a validation::Capabilities,
    ) -> Self {
        Self {
            buses: project
                .buses
                .iter()
                .map(|bus| (bus.name.as_str(), bus.id))
                .collect(),
            presets: project
                .presets
                .iter()
                .map(|p| (p.name.as_str(), p.id))
                .collect(),
            lookup: OutputLookup::new(project, catalog, caps),
            catalog,
        }
    }

    fn mix(
        &self,
        paths: &mut Vec<RouteRef>,
        instrument: Option<InstrumentId>,
        output: Option<OutputConfigurationId>,
        mix: Option<&OutputMix>,
        target: Option<IncomingTarget<'_>>,
    ) -> Result<()> {
        let implicit = RouteRef {
            instrument,
            output,
            index: None,
            to: Node::Master,
            detector: None,
            receiver: None,
        };
        let Some(AuthoredRoutes::Explicit(routes)) = mix.map(|m| &m.routes) else {
            if target.is_some_and(|wanted| !matches!(wanted, IncomingTarget::Master)) {
                return Ok(());
            }
            if paths.len() >= MAX_PREVIEW_ITEMS {
                return Err(PreviewError::Limit);
            }
            paths.push(implicit);
            return Ok(());
        };
        if routes.len() > MAX_PREVIEW_ITEMS - paths.len() {
            return Err(PreviewError::Limit);
        }
        let bus = |name: &str| self.buses.get(name).copied().ok_or(PreviewError::Invalid);
        for (index, route) in routes.iter().enumerate() {
            if target.is_some_and(|wanted| !wanted.matches_destination(&route.destination)) {
                continue;
            }
            let entry = RouteRef {
                index: Some(index),
                ..implicit
            };
            match &route.destination {
                RouteDestination::Master => paths.push(entry),
                RouteDestination::Bus(name) => paths.push(RouteRef {
                    to: Node::Bus(bus(name)?),
                    ..entry
                }),
                RouteDestination::Sidechain {
                    owner,
                    effect,
                    input,
                } => {
                    let receivers = self
                        .lookup
                        .detectors(DetectorRequest {
                            owner,
                            effect,
                            input: *input,
                            scope: route.scope.as_ref(),
                            layout: route.layout.as_deref(),
                            expansion: target
                                .map_or(ReceiverExpansion::Uses, IncomingTarget::expansion),
                        })
                        .map_err(|issue| match issue {
                            routing::RouteIssue::NeedsOutputFacts => PreviewError::NeedsOutputFacts,
                            _ => PreviewError::Invalid,
                        })?;
                    for receiver in receivers {
                        let (to, performance, effect) = match receiver {
                            DetectorReceiver::Master { effect, .. } => (Node::Master, None, effect),
                            DetectorReceiver::Bus { bus, effect, .. } => {
                                (Node::Bus(bus), None, effect)
                            }
                            DetectorReceiver::Clip {
                                use_id:
                                    UseId::Placement {
                                        placement,
                                        instrument,
                                    },
                                effect,
                                ..
                            } => (
                                Node::Placement(placement),
                                Some(PerformanceId {
                                    placement,
                                    instrument,
                                }),
                                effect,
                            ),
                            _ => return Err(PreviewError::Invalid),
                        };
                        let resolved = RouteRef {
                            to,
                            receiver: performance,
                            detector: Some(Detector {
                                effect,
                                input: *input,
                            }),
                            ..entry
                        };
                        if target.is_none_or(|wanted| wanted.matches_receiver(&resolved)) {
                            if paths.len() >= MAX_PREVIEW_ITEMS {
                                return Err(PreviewError::Limit);
                            }
                            paths.push(resolved);
                        }
                    }
                }
            }
        }
        Ok(())
    }

    fn clip(
        &self,
        clip: &ClipDefinition,
        target: Option<IncomingTarget<'_>>,
    ) -> Result<Vec<RouteRef>> {
        if target.is_some_and(|target| !target.may_receive_from(clip)) {
            return Ok(Vec::new());
        }
        let mut paths = Vec::new();
        match &clip.content {
            ClipContent::Sample(s) => self.mix(&mut paths, None, None, Some(&s.mix), target)?,
            ClipContent::Instrument(c) => {
                for instrument in &c.instruments {
                    let preset = *self
                        .presets
                        .get(instrument.preset.as_str())
                        .ok_or(PreviewError::Invalid)?;
                    for output in self
                        .catalog
                        .selected_outputs(c, instrument.id, preset)
                        .map_err(|_| PreviewError::Invalid)?
                    {
                        self.mix(
                            &mut paths,
                            Some(instrument.id),
                            output.configuration,
                            output.mix,
                            target,
                        )?;
                    }
                }
            }
            ClipContent::Automation(_) => {}
        }
        Ok(paths)
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct RootTarget {
    pub instrument: Option<InstrumentId>,
    pub output: Option<OutputConfigurationId>,
}

impl RootTarget {
    fn is_filtered(self) -> bool {
        self.instrument.is_some() || self.output.is_some()
    }

    fn matches_route(self, route: &RouteRef) -> bool {
        self.instrument
            .is_none_or(|id| route.instrument == Some(id))
            && self.output.is_none_or(|id| route.output == Some(id))
    }

    fn matches_receiver(self, route: &RouteRef) -> bool {
        self.instrument
            .is_none_or(|id| route.receiver.is_some_and(|r| r.instrument == id))
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ScopeBoundary {
    Master,
    RowPrint,
}

#[derive(Default)]
struct Graph {
    roles: BTreeMap<Node, Participation>,
    edges: Vec<Edge>,
}

impl Graph {
    fn add(&mut self, node: Node, muted: bool, routes: &[RouteRef]) -> Result<()> {
        if self.roles.len() + self.edges.len() + 1 + routes.len() > MAX_PREVIEW_ITEMS {
            return Err(PreviewError::Limit);
        }
        self.roles.insert(
            node,
            Participation {
                node,
                muted,
                role: Role::default(),
            },
        );
        self.edges.extend(routes.iter().map(|&route| Edge {
            from: node,
            route,
            role: Role::default(),
        }));
        Ok(())
    }

    fn mark(&mut self, roots: &BTreeSet<PlacementId>, target: RootTarget, boundary: ScopeBoundary) {
        let pre_fader = boundary == ScopeBoundary::RowPrint;
        let mut incoming = BTreeMap::<Node, Vec<usize>>::new();
        let mut outgoing = BTreeMap::<Node, Vec<usize>>::new();
        for (i, edge) in self.edges.iter().enumerate() {
            if !self.roles[&edge.from].muted && !self.roles[&edge.route.to].muted {
                incoming.entry(edge.route.to).or_default().push(i);
                outgoing.entry(edge.from).or_default().push(i);
            }
        }

        // Only unmuted main paths that can reach master are audible.
        let mut returns = BTreeSet::from([Node::Master]);
        let mut stack = if pre_fader {
            Vec::new()
        } else {
            vec![Node::Master]
        };
        while let Some(node) = stack.pop() {
            for &i in incoming.get(&node).into_iter().flatten() {
                let edge = &self.edges[i];
                if edge.route.detector.is_none() && returns.insert(edge.from) {
                    stack.push(edge.from);
                }
            }
        }
        stack.extend(roots.iter().copied().map(Node::Placement).filter(|node| {
            if pre_fader {
                true
            } else if !target.is_filtered() {
                returns.contains(node)
            } else {
                outgoing.get(node).into_iter().flatten().any(|&i| {
                    let edge = &self.edges[i];
                    edge.route.detector.is_none()
                        && target.matches_route(&edge.route)
                        && returns.contains(&edge.route.to)
                })
            }
        }));
        let mut keys = Vec::new();
        while let Some(node) = stack.pop() {
            let role = &mut self.roles.get_mut(&node).unwrap().role;
            if role.main {
                continue;
            }
            role.main = true;
            let filtered_root =
                target.is_filtered() && matches!(node, Node::Placement(p) if roots.contains(&p));
            for &i in outgoing.get(&node).into_iter().flatten() {
                let edge = &mut self.edges[i];
                if !pre_fader
                    && edge.route.detector.is_none()
                    && returns.contains(&edge.route.to)
                    && (!filtered_root || target.matches_route(&edge.route))
                {
                    edge.role.main = true;
                    stack.push(edge.route.to);
                }
            }
            for &i in incoming.get(&node).into_iter().flatten() {
                let edge = &mut self.edges[i];
                if edge.route.detector.is_some()
                    && (!filtered_root || target.matches_receiver(&edge.route))
                {
                    edge.role.key = true;
                    keys.push(edge.from);
                }
            }
        }

        // Follow only incoming edges from each dependency seed. Do not
        // enable unrelated dry sends from nodes that happen to be retained.
        while let Some(node) = keys.pop() {
            let role = &mut self.roles.get_mut(&node).unwrap().role;
            if role.key {
                continue;
            }
            role.key = true;
            for &i in incoming.get(&node).into_iter().flatten() {
                let edge = &mut self.edges[i];
                edge.role.key = true;
                keys.push(edge.from);
            }
        }
    }
}

/// Resolve an entire replacement atomically. Only an explicit empty request
/// clears solo (Ok(None)). A requested scope without a main path stays silent.
/// The caller owns document identity, revision and preview generation checks.
pub fn resolve(
    project: &Project,
    tracks: &[TrackId],
    placements: &[PlacementId],
) -> std::result::Result<Option<Plan>, PreviewError> {
    resolve_with(
        project,
        tracks,
        placements,
        &validation::Capabilities::default(),
    )
}

/// Use locally prepared native output facts when resolving a preview selection.
pub fn resolve_with(
    project: &Project,
    tracks: &[TrackId],
    placements: &[PlacementId],
    capabilities: &validation::Capabilities,
) -> Result<Option<Plan>> {
    resolve_targets_with(
        project,
        tracks,
        placements,
        RootTarget::default(),
        capabilities,
    )
}

/// Resolve a preview selection with optional instrument/output root narrowing,
/// keeping upstream detector-only dependencies intact without leaking their
/// audible sends into the isolated mix.
pub fn resolve_targets_with(
    project: &Project,
    tracks: &[TrackId],
    placements: &[PlacementId],
    target: RootTarget,
    capabilities: &validation::Capabilities,
) -> Result<Option<Plan>> {
    resolve_scope(
        project,
        tracks,
        placements,
        target,
        capabilities,
        ScopeBoundary::Master,
    )
}

/// A pre-fader print starts at the row's physical sources. Its dependencies
/// can feed receivers on those sources, even when there is no master path.
pub(super) fn resolve_row_print(
    project: &Project,
    row: TrackId,
    capabilities: &validation::Capabilities,
) -> Result<Plan> {
    resolve_scope(
        project,
        &[row],
        &[],
        RootTarget::default(),
        capabilities,
        ScopeBoundary::RowPrint,
    )?
    .ok_or(PreviewError::Track(row))
}

fn resolve_scope(
    project: &Project,
    tracks: &[TrackId],
    placements: &[PlacementId],
    target: RootTarget,
    capabilities: &validation::Capabilities,
    boundary: ScopeBoundary,
) -> Result<Option<Plan>> {
    let pre_fader = boundary == ScopeBoundary::RowPrint;
    if tracks.is_empty() && placements.is_empty() {
        return Ok(None);
    }
    if tracks.len().saturating_add(placements.len()) > MAX_PREVIEW_ITEMS {
        return Err(PreviewError::Limit);
    }
    if project.check_session().is_err() {
        return Err(PreviewError::Invalid);
    }
    let (findings, controls) = validation::preview_receivers(project, capabilities);
    if findings
        .iter()
        .any(|f| f.severity() == validation::Severity::Error)
    {
        return Err(PreviewError::Invalid);
    }
    if !pre_fader && controls.unresolved {
        return Err(PreviewError::Control);
    }
    let tracks = tracks.iter().copied().collect::<BTreeSet<_>>();
    let placements = placements.iter().copied().collect::<BTreeSet<_>>();
    let mut unknown_tracks = tracks.clone();
    let mut unknown_placements = placements.clone();
    let mut roots = BTreeSet::new();
    let mut controlled = Vec::new();
    let catalog = PortCatalog::new(project, capabilities);
    let receivers = Receivers::new(project, &catalog, capabilities);
    let mut graph = Graph::default();
    graph.add(Node::Master, false, &[])?;
    if controls.master {
        controlled.push(Node::Master);
    }
    for bus in &project.buses {
        let mut routes = Vec::new();
        receivers.mix(&mut routes, None, None, Some(&bus.mix), None)?;
        graph.add(Node::Bus(bus.id), bus.muted, &routes)?;
        if controls.buses.contains(&bus.id) {
            controlled.push(Node::Bus(bus.id));
        }
    }
    let clips = project
        .definitions()
        .map(|clip| (clip.id, clip))
        .collect::<BTreeMap<_, _>>();
    let mut templates = BTreeMap::new();
    for row in &project.tracks {
        let selected = unknown_tracks.remove(&row.id);
        for p in &row.placements {
            let direct = unknown_placements.remove(&p.id);
            let muted = row.muted || p.muted;
            let clip = match &p.content {
                PlacedContent::Inline(clip) => clip.as_ref(),
                PlacedContent::Shared(r) => clips
                    .get(&r.id.ok_or(PreviewError::Invalid)?)
                    .copied()
                    .ok_or(PreviewError::Invalid)?,
            };
            if matches!(clip.content, ClipContent::Automation(_)) {
                continue;
            }
            if !muted && (selected || direct) {
                roots.insert(p.id);
            }
            // Resolve each logical output once. Expand only compact typed
            // references across uses, never shared strings or event payloads.
            let routes = match templates.entry(clip.id) {
                std::collections::btree_map::Entry::Occupied(entry) => entry.into_mut(),
                std::collections::btree_map::Entry::Vacant(entry) => {
                    entry.insert(receivers.clip(clip, None)?)
                }
            };
            let node = Node::Placement(p.id);
            graph.add(node, muted, routes)?;
            if controls.clips.contains(&clip.id) {
                controlled.push(node);
            }
        }
    }
    if let Some(id) = unknown_tracks.first() {
        return Err(PreviewError::Track(*id));
    }
    if let Some(id) = unknown_placements.first() {
        return Err(PreviewError::Placement(*id));
    }
    graph.mark(&roots, target, boundary);
    if !pre_fader
        && controlled.into_iter().any(|node| {
            let role = graph.roles[&node].role;
            role.main || role.key
        })
    {
        return Err(PreviewError::Control);
    }
    Ok(Some(Plan {
        tracks,
        placements,
        roots,
        nodes: graph.roles.into_values().collect(),
        edges: graph.edges,
    }))
}
