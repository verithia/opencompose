//! A preview can omit audio and disconnect sends. Its automation still
//! belongs to the original authored receivers and arrangement clock.
use super::*;
use contributions::ExportScore;
use preview::Node;

impl preview::Plan {
    /// Instruments on retained main and key routes, including instrument
    /// receivers. Port probes and media checks must agree on this scope.
    pub fn retained_instruments(&self) -> BTreeSet<InstrumentId> {
        let mut retained = BTreeSet::new();
        for edge in &self.edges {
            if edge.role.main || edge.role.key {
                retained.extend(edge.route.instrument);
                retained.extend(edge.route.receiver.map(|receiver| receiver.instrument));
            }
        }
        retained
    }
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
struct Slot {
    instrument: Option<InstrumentId>,
    output: Option<OutputConfigurationId>,
    index: Option<usize>,
}

/// Active edges for one clip definition or one bus on a fixed snapshot.
#[derive(Default, PartialEq, Eq, PartialOrd, Ord)]
struct PreviewMask(BTreeSet<Slot>);

impl PreviewMask {
    /// Retain the exact slot of a resolved preview edge, including an
    /// implicit master connection when its index is absent.
    fn retain(&mut self, route: &preview::RouteRef) {
        self.0.insert(Slot {
            instrument: route.instrument,
            output: route.output,
            index: route.index,
        });
    }

    fn apply(
        &self,
        mix: &mut OutputMix,
        instrument: Option<InstrumentId>,
        output: Option<OutputConfigurationId>,
    ) {
        let keep = |index| {
            self.0.contains(&Slot {
                instrument,
                output,
                index,
            })
        };
        match &mut mix.routes {
            AuthoredRoutes::Omitted if !keep(None) => {
                // Omission means master. Disconnection must be explicit.
                mix.routes = AuthoredRoutes::Explicit(Vec::new());
            }
            AuthoredRoutes::Explicit(routes) => {
                let mut index = 0;
                routes.retain(|_| {
                    let retained = keep(Some(index));
                    index += 1;
                    retained
                });
            }
            _ => {}
        }
    }

    fn clip(&self, clip: &mut ClipDefinition, excluded: &mut BTreeSet<InstrumentId>) {
        match &mut clip.content {
            ClipContent::Sample(_) => {}
            ClipContent::Instrument(c) => {
                let retained: BTreeSet<_> =
                    self.0.iter().filter_map(|slot| slot.instrument).collect();
                let mut explicit = BTreeSet::new();
                for output in &mut c.outputs {
                    explicit.insert(output.instrument);
                    self.apply(&mut output.mix, Some(output.instrument), Some(output.id));
                }
                for part in &mut c.instruments {
                    if !retained.contains(&part.id) {
                        excluded.insert(part.id);
                    }
                    if let Some(mix) = &mut part.main_mix {
                        self.apply(mix, Some(part.id), None);
                    } else if !explicit.contains(&part.id) {
                        // A default main is implicit in the document. Only
                        // materialize it if the preview must cut that route.
                        let mut mix = OutputMix::default();
                        self.apply(&mut mix, Some(part.id), None);
                        if mix != OutputMix::default() {
                            part.main_mix = Some(mix);
                        }
                    }
                }
            }
            ClipContent::Automation(_) => {}
        }
    }
}

pub(super) struct Scope<'a> {
    pub original: &'a Project,
    pub excluded: BTreeSet<InstrumentId>,
    pub omitted_end: Rational,
    // A sample has no shared voice history. Uses with the same routing
    // can share one projected mix even when they occupy different rows.
    sample_groups: BTreeMap<PlacementId, usize>,
    sample_mixes: Vec<OutputMix>,
}

impl Scope<'_> {
    pub(super) fn sample_mix(&self, placement: PlacementId) -> Result<(usize, &OutputMix)> {
        let group = *self
            .sample_groups
            .get(&placement)
            .ok_or(LowerError::InvalidProject)?;
        Ok((group, &self.sample_mixes[group]))
    }
}

/// An immutable checked snapshot and its resolved graph. A caller cannot
/// substitute a partial mask or reuse placement IDs from another document.
pub struct ResolvedPreview<'a> {
    project: &'a Project,
    capabilities: validation::Capabilities,
    plan: preview::Plan,
}

#[derive(Debug, thiserror::Error)]
pub enum PreviewLowerError {
    #[error("preview requires two independent input mixes for bus {0:?}")]
    SplitBus(BusId),
    #[error("preview requires separate send histories for uses of clip {0:?}")]
    SplitUses(ClipId),
    #[error(transparent)]
    Lower(#[from] LowerError),
}

impl<'a> ResolvedPreview<'a> {
    /// Resolve a replacement, leaving a cancellation point before lowering.
    /// An empty selection clears preview without creating a score.
    pub fn resolve(
        project: &'a Project,
        tracks: &[TrackId],
        placements: &[PlacementId],
    ) -> std::result::Result<Option<Self>, preview::PreviewError> {
        Self::resolve_with(
            project,
            tracks,
            placements,
            &validation::Capabilities::default(),
        )
    }

    /// Capture the same native receiver facts for resolving and lowering.
    pub fn resolve_with(
        project: &'a Project,
        tracks: &[TrackId],
        placements: &[PlacementId],
        caps: &validation::Capabilities,
    ) -> std::result::Result<Option<Self>, preview::PreviewError> {
        Self::resolve_targets_with(
            project,
            tracks,
            placements,
            preview::RootTarget::default(),
            caps,
        )
    }

    /// Resolve a selection with optional instrument/output root narrowing
    /// using the same detector-only dependency graph as track preview.
    pub fn resolve_targets_with(
        project: &'a Project,
        tracks: &[TrackId],
        placements: &[PlacementId],
        target: preview::RootTarget,
        caps: &validation::Capabilities,
    ) -> std::result::Result<Option<Self>, preview::PreviewError> {
        Ok(
            preview::resolve_targets_with(project, tracks, placements, target, caps)?.map(|plan| {
                Self {
                    project,
                    capabilities: caps.clone(),
                    plan,
                }
            }),
        )
    }

    /// Probe only instrument outputs retained by the same main and detector
    /// edges used to mask the score. A detector can itself target an instrument.
    pub fn native_output_probes(
        &self,
        named_tap: Option<InstrumentId>,
    ) -> Result<Vec<(PresetId, score::PresetDef)>> {
        let retained = self.plan.retained_instruments();
        self.project.output_probes_for(Some(&retained), named_tap)
    }

    /// Written time bounds of the requested sources. Detector-only
    /// dependencies can have earlier or later material without extending it.
    pub fn window_seconds(&self) -> Result<Option<(f64, f64)>> {
        let clock = Clock::new(&self.project.properties())?;
        let mut range: Option<(Rational, Rational)> = None;
        for placement in self
            .project
            .tracks
            .iter()
            .flat_map(|track| &track.placements)
        {
            if self.plan.roots.contains(&placement.id) {
                let (start, _, length) = clock.span(placement)?;
                let end = start.checked_add(length)?;
                range = Some(range.map_or((start, end), |(first, last)| {
                    (first.min(start), last.max(end))
                }));
            }
        }
        range
            .map(|(start, end)| Ok((clock.seconds(start)?, clock.seconds(end)?)))
            .transpose()
    }

    /// Consume the selection once. An inaudible selection has no score.
    pub fn lower(
        self,
    ) -> std::result::Result<(preview::Plan, Option<score::Project>), PreviewLowerError> {
        let score = self.lower_score(None)?;
        Ok((self.plan, score))
    }

    /// Lower the selection and retain provenance indexed by its score.
    pub fn lower_with_contributions(
        self,
    ) -> std::result::Result<(preview::Plan, Option<ExportScore>), PreviewLowerError> {
        let mut contributions = ContributionMap::default();
        let score = self.lower_score(Some(&mut contributions))?;
        Ok((
            self.plan,
            score.map(|score| ExportScore {
                score,
                contributions,
            }),
        ))
    }

    fn lower_score(
        &self,
        contributions: Option<&mut ContributionMap>,
    ) -> std::result::Result<Option<score::Project>, PreviewLowerError> {
        self.plan
            .nodes
            .iter()
            .any(|p| p.node == Node::Master && p.role.main)
            .then(|| self.score(contributions))
            .transpose()
    }

    fn score(
        &self,
        contributions: Option<&mut ContributionMap>,
    ) -> std::result::Result<score::Project, PreviewLowerError> {
        let plan = &self.plan;
        let roles: BTreeMap<_, _> = plan.nodes.iter().map(|p| (p.node, p.role)).collect();
        let mut masks = BTreeMap::<Node, PreviewMask>::new();
        // A placement may contain both a main instrument and a key-only
        // instrument. Its aggregate role is insufficient for dry taps.
        let mut main_parts = BTreeSet::new();
        for edge in &plan.edges {
            if contributions.is_some()
                && edge.role.main
                && let (Node::Placement(placement), Some(instrument)) =
                    (edge.from, edge.route.instrument)
            {
                main_parts.insert(PerformanceId {
                    placement,
                    instrument,
                });
            }
            // A single bus processing history works only when the ordinary
            // inputs agree all the way upstream. Detector edges stay auxiliary.
            if let Node::Bus(id) = edge.route.to
                && edge.route.detector.is_none()
                && roles[&edge.route.to].main
                && roles[&edge.route.to].key
                && edge.role.main != edge.role.key
            {
                return Err(PreviewLowerError::SplitBus(id));
            }
            if edge.role.main || edge.role.key {
                masks.entry(edge.from).or_default().retain(&edge.route);
            }
        }

        let mut project = self.project.clone();
        // Resolution proves these declarations cannot drive a retained receiver.
        project.controls = ControlDefinitions::default();
        let mut disconnected = BTreeSet::new();
        for bus in &mut project.buses {
            let bus = bus.make_mut();
            match masks.get(&Node::Bus(bus.id)) {
                Some(mask) => mask.apply(&mut bus.mix, None, None),
                None => {
                    // Keep the receiver identity but never translate dormant
                    // plug-in parameters or instantiate the insert chain.
                    disconnected.insert(bus.name.clone());
                    bus.muted = true;
                    bus.mix = OutputMix {
                        routes: AuthoredRoutes::Explicit(Vec::new()),
                        ..Default::default()
                    };
                    bus.effects.clear();
                }
            }
        }
        // Automation has no audio edges. Preserve it independently except
        // for writers whose entire bus is absent from this processing graph.
        let mut automation = BTreeSet::new();
        let mut samples = BTreeMap::new();
        for clip in self.project.definitions() {
            match &clip.content {
                ClipContent::Sample(s) => {
                    samples.insert(clip.id, &s.mix);
                }
                ClipContent::Automation(lane)
                    if lane
                        .target
                        .bus_name()
                        .is_none_or(|name| !disconnected.contains(name)) =>
                {
                    automation.insert(clip.id);
                }
                _ => {}
            }
        }
        let mut groups = BTreeMap::new();
        let mut scope = Scope {
            original: self.project,
            excluded: BTreeSet::new(),
            omitted_end: Rational::zero(),
            sample_groups: BTreeMap::new(),
            sample_mixes: Vec::new(),
        };
        let clock = Clock::new(&self.project.properties()).map_err(LowerError::from)?;
        let mut clips = BTreeMap::new();
        for row in &mut project.tracks {
            if row.muted {
                continue;
            }
            for placement in &mut row.make_mut().placements {
                if placement.muted {
                    continue;
                }
                let id = match &placement.content {
                    PlacedContent::Inline(clip) => clip.id,
                    PlacedContent::Shared(r) => {
                        r.id.ok_or(LowerError::MissingClip(placement.id))?
                    }
                };
                if automation.contains(&id) {
                    continue;
                }
                if let Some(mask) = masks.get(&Node::Placement(placement.id)) {
                    if let Some(&source) = samples.get(&id) {
                        let main = roles[&Node::Placement(placement.id)].main;
                        let group = *groups.entry((id, main, mask)).or_insert_with(|| {
                            let mut mix = source.clone();
                            mask.apply(&mut mix, None, None);
                            let index = scope.sample_mixes.len();
                            scope.sample_mixes.push(mix);
                            index
                        });
                        scope.sample_groups.insert(placement.id, group);
                        continue;
                    }
                    if let Some(other) = clips.insert(id, mask)
                        && other != mask
                    {
                        // Even disjoint uses may share a voice tail or insert.
                        return Err(PreviewLowerError::SplitUses(id));
                    }
                    continue;
                }
                // An absent audio mask always means omission. Include skipped
                // writers and audio in the horizon without expanding repeats.
                let (start, _, total) = clock.span(placement).map_err(LowerError::from)?;
                scope.omitted_end = scope
                    .omitted_end
                    .max(start.checked_add(total).map_err(LowerError::from)?);
                placement.muted = true;
            }
        }
        for clip in project.definitions_mut() {
            if let Some(mask) = clips.get(&clip.id) {
                mask.clip(clip.make_mut(), &mut scope.excluded);
            }
        }
        let mut contributions = contributions;
        let score = project.checked_for_lowering()?.project_score(
            ScorePurpose::Playback,
            &self.capabilities,
            None,
            contributions.as_deref_mut(),
            Some(&scope),
        )?;
        // Detector-only audio must reach its receiver, never the selected
        // row's stem. Sample groups above guarantee one role per source.
        if let Some(map) = contributions {
            for source in &mut map.sources {
                source.detector_only = match &source.performance {
                    contributions::Performance::Instrument { placement, id, .. } => !main_parts
                        .contains(&PerformanceId {
                            placement: *placement,
                            instrument: *id,
                        }),
                    contributions::Performance::Sample { clips } => {
                        let placement = clips.first().ok_or(LowerError::InvalidProject)?.placement;
                        !roles
                            .get(&Node::Placement(placement))
                            .ok_or(LowerError::InvalidProject)?
                            .main
                    }
                };
            }
        }
        Ok(score)
    }
}
