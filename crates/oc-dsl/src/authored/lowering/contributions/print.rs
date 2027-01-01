//! Project resolved sources onto a pre-fader stage of their output.
//! An ordinary score track tap stops before an authored port's insert bus.
use super::*;

/// A print either stops at physical tracks or includes main-port processing.
/// In the second case the master is just the summing point of those outputs.
pub struct RowPrint {
    pub score: score::Project,
    pub taps: RowTaps,
}

pub enum RowTaps {
    Physical(Vec<usize>),
    /// Insert bus index per retained physical track, in score order.
    Processed(Vec<Option<usize>>),
}

impl RowTaps {
    pub fn includes_port_inserts(&self) -> bool {
        matches!(self, Self::Processed(_))
    }
}

#[derive(Debug, thiserror::Error)]
pub enum PrintError {
    #[error(transparent)]
    Invalid(#[from] LowerError),
    #[error("A pre-FX send needs the dry signal. Print the outputs separately.")]
    DryRoute,
    #[error("This insert needs a separate detector input. Keep it live.")]
    Detector,
    #[error("This print needs a built-in insert without external state.")]
    ExternalInsert,
    #[error("Automation targets an insert that would need to move with this print.")]
    LiveInsertAutomation,
    #[error("Choose the main output without auxiliary ports for this print.")]
    Auxiliary,
    #[error("Separate tracks with different pan laws or pre-fader sends before printing.")]
    MixedLaw,
    #[error("No active playback sources on the selected track.")]
    Empty,
    #[error("Choose one audible placement and instrument for this tap.")]
    Ambiguous,
    #[error("The selected performance has no such active output.")]
    Port,
    #[error("{0}")]
    Selector(crate::address::OutputSelectorError),
    #[error("The selected output has no such insert.")]
    Insert,
}

impl Project {
    /// Keep the row's full source history and the upstream inputs of its
    /// post-FX taps. The print compiler still checks the original route
    /// topology at each tap before deciding whether it can cut there.
    pub fn row_print_scope(
        &self,
        row: TrackId,
        caps: &validation::Capabilities,
    ) -> std::result::Result<Self, preview::PreviewError> {
        let plan = preview::resolve_row_print(self, row, caps)?;
        let mut retained = BTreeSet::new();
        let mut buses = BTreeSet::new();
        for node in plan.nodes {
            if node.role.main || node.role.key {
                match node.node {
                    preview::Node::Placement(id) => {
                        retained.insert(id);
                    }
                    preview::Node::Bus(id) => {
                        buses.insert(id);
                    }
                    preview::Node::Master => {}
                }
            }
        }
        let active_buses: BTreeSet<_> = self
            .buses
            .iter()
            .filter(|bus| buses.contains(&bus.id))
            .map(|bus| bus.name.as_str())
            .collect();
        let definitions: BTreeMap<_, _> = self.definitions().map(|clip| (clip.id, clip)).collect();
        let definition = |placement: &Placement| {
            let id = match &placement.content {
                PlacedContent::Inline(clip) => clip.id,
                PlacedContent::Shared(reference) => reference.id?,
            };
            definitions.get(&id).copied()
        };
        let mut active_clips = BTreeSet::new();
        let mut active_presets = BTreeSet::new();
        for placement in self.tracks.iter().flat_map(|row| &row.placements) {
            if retained.contains(&placement.id)
                && let Some(clip) = definition(placement)
            {
                active_clips.insert(clip.name.as_str());
                if let ClipContent::Instrument(content) = &clip.content {
                    active_presets
                        .extend(content.instruments.iter().map(|part| part.preset.as_str()));
                }
            }
        }
        let mut scoped = self.clone();
        for row in &mut scoped.tracks {
            for placement in &mut row.make_mut().placements {
                if retained.contains(&placement.id) {
                    continue;
                }
                let relevant_writer = definition(placement).is_some_and(|clip| {
                    let ClipContent::Automation(lane) = &clip.content else {
                        return false;
                    };
                    lane.target
                        .clip_name()
                        .is_some_and(|name| active_clips.contains(name))
                        || lane
                            .target
                            .preset_name()
                            .is_some_and(|name| active_presets.contains(name))
                        || lane
                            .target
                            .bus_name()
                            .is_some_and(|name| active_buses.contains(name))
                });
                if !relevant_writer {
                    placement.muted = true;
                }
            }
        }
        Ok(scoped)
    }
}

impl ExportScore {
    /// Preserve the compiler's placement trim and real insert bus. Cut at
    /// the recorded boundary, before any coalesced pan, fader or send.
    pub fn into_row_print(self, row: TrackId) -> std::result::Result<RowPrint, PrintError> {
        self.into_row_print_at(row, TapPoint::PostFx)
    }

    /// On an earlier cut, the caller must reinsert the result through the
    /// same output's remaining inserts before applying its mix and sends.
    pub fn into_row_print_at(
        self,
        row: TrackId,
        point: TapPoint,
    ) -> std::result::Result<RowPrint, PrintError> {
        let tracks = self.row_sources(row)?;
        let earlier = point != TapPoint::PostFx;
        if tracks.is_empty() {
            return Err(PrintError::Empty);
        }
        if earlier && tracks.len() != 1 {
            return Err(PrintError::Ambiguous);
        }
        let Self {
            mut score,
            contributions: map,
        } = self;
        if !tracks
            .iter()
            .any(|i| map.inserts.contains_key(&MixOwner::Main(*i)))
        {
            point.insert_count(0)?;
            return Ok(RowPrint {
                score,
                taps: RowTaps::Physical(tracks),
            });
        }
        // Direct tracks apply their own width-dependent pan law. An insert
        // return uses stereo balance. One sample cannot reproduce both at
        // noncentral pan or retain an independent pre-fader branch.
        if tracks.iter().any(|i| {
            let mix = &score.tracks[*i].mix;
            !map.inserts.contains_key(&MixOwner::Main(*i))
                && (mix.pan != 0.0 || mix.sends.iter().any(|s| s.pre_fader || s.pan != 0.0))
        }) {
            return Err(PrintError::MixedLaw);
        }
        let mut retained = Vec::with_capacity(tracks.len());
        let mut inserts = Vec::with_capacity(tracks.len());
        let mut buses = Vec::new();
        let mut sources = score.tracks.into_iter().enumerate();
        for index in tracks {
            let (_, mut track) = sources
                .find(|(i, _)| *i == index)
                .ok_or(LowerError::InvalidProject)?;
            if track.mix.sends.iter().any(|s| s.source.is_some()) {
                return Err(PrintError::Auxiliary);
            }
            let mut mix = score::MixState {
                stereo_balance: track.mix.stereo_balance,
                ..Default::default()
            };
            let insert = if let Some(boundary) = map.inserts.get(&MixOwner::Main(index)) {
                let (slot, count) = (boundary.slot, boundary.effects.len());
                // At Source the media still carries the independent dry path.
                let input = match map.stages.get(slot) {
                    Some(Stage::Inserts { input }) if point == TapPoint::Source => *input,
                    Some(Stage::Inserts { .. }) => return Err(PrintError::DryRoute),
                    _ => slot,
                };
                if score.buses.get(input).map(|bus| &bus.name) != track.mix.output.as_ref() {
                    return Err(LowerError::InvalidProject.into());
                }
                let bus = score
                    .buses
                    .get_mut(slot)
                    .ok_or(LowerError::InvalidProject)?;
                let inserts = bus.effects.get(..count).ok_or(LowerError::InvalidProject)?;
                if !bus.input_routes.is_empty()
                    || inserts.iter().any(|e| e.sidechain_source.is_some())
                {
                    return Err(PrintError::Detector);
                }
                if inserts
                    .iter()
                    .any(|e| matches!(e.effect_type, score::EffectType::Plugin(_)))
                {
                    return Err(PrintError::ExternalInsert);
                }
                let automations = bus.automation.len();
                tap::cut(bus, count, point)?;
                if earlier && bus.automation.len() != automations {
                    return Err(PrintError::LiveInsertAutomation);
                }
                mix.output = Some(bus.name.clone());
                buses.push(score::Bus {
                    name: std::mem::take(&mut bus.name),
                    routes_explicit: false,
                    route_entries: vec![],
                    effects: std::mem::take(&mut bus.effects),
                    gain_automation: vec![],
                    automation: std::mem::take(&mut bus.automation),
                    volume_db: 0.0,
                    mute: false,
                    solo: false,
                    input_routes: vec![],
                });
                Some(buses.len() - 1)
            } else {
                None
            };
            track.mix = mix;
            retained.push(track);
            inserts.push(insert);
        }
        score.tracks = retained;
        score.buses = buses;
        score.master = None;
        if crate::media::insert_state_files(&score).next().is_some() {
            return Err(PrintError::ExternalInsert);
        }
        Ok(RowPrint {
            score,
            taps: RowTaps::Processed(inserts),
        })
    }
}
