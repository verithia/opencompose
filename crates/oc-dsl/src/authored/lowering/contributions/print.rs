//! Project the already resolved sources onto a common post-insert output.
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

impl ExportScore {
    /// Preserve the compiler's placement trim and real insert bus. Cut at
    /// the recorded boundary, before any coalesced pan, fader or send.
    pub fn into_row_print(self, row: TrackId) -> std::result::Result<RowPrint, PrintError> {
        let tracks = self.row_sources(row)?;
        if tracks.is_empty() {
            return Err(PrintError::Empty);
        }
        let Self {
            mut score,
            contributions: map,
        } = self;
        if !tracks
            .iter()
            .any(|i| map.inserts.contains_key(&MixOwner::Main(*i)))
        {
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
            let insert = if let Some(&(slot, count)) = map.inserts.get(&MixOwner::Main(index)) {
                // A split insert means the dry path also has a consumer.
                if matches!(map.stages.get(slot), Some(Stage::Inserts { .. })) {
                    return Err(PrintError::DryRoute);
                }
                let bus = score
                    .buses
                    .get_mut(slot)
                    .ok_or(LowerError::InvalidProject)?;
                if bus.effects.len() < count || track.mix.output.as_ref() != Some(&bus.name) {
                    return Err(LowerError::InvalidProject.into());
                }
                tap::cut(bus, count, TapPoint::PostFx)?;
                if !bus.input_routes.is_empty()
                    || bus.effects.iter().any(|e| e.sidechain_source.is_some())
                {
                    return Err(PrintError::Detector);
                }
                if bus
                    .effects
                    .iter()
                    .any(|e| matches!(e.effect_type, score::EffectType::Plugin(_)))
                {
                    return Err(PrintError::ExternalInsert);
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
