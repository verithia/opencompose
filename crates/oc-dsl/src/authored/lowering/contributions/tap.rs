//! Resolve a listening point on the same lowering that owns the signal.
//! Generated balance effects are outside the authored insert chain.
use super::*;
use std::num::NonZeroUsize;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TapPoint {
    Source,
    AfterInsert(NonZeroUsize),
    PostFx,
}

impl TapPoint {
    /// Number of authored insert slots upstream of the tap, including bypassed slots.
    pub fn insert_count(self, total: usize) -> std::result::Result<usize, PrintError> {
        match self {
            Self::Source => Ok(0),
            Self::PostFx => Ok(total),
            Self::AfterInsert(n) if n.get() <= total => Ok(n.get()),
            Self::AfterInsert(_) => Err(PrintError::Insert),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OutputTap {
    pub point: TapPoint,
    /// Explicit output port, one-based. Omission means the main output.
    pub port: Option<OutputSelector>,
}

pub enum TapNode {
    Physical(usize),
    Bus(usize),
}

pub enum CaptureStage {
    Physical(usize),
    Bus {
        slot: usize,
        effects: usize,
        effect_id: Option<EffectId>,
    },
}

pub struct PerformanceStage {
    pub stage: CaptureStage,
    pub clip: ClipId,
    pub instrument: Option<InstrumentId>,
    pub output: Option<OutputConfigurationId>,
    pub port: u32,
}

/// A direct main port has no lowered insert bus. Both isolated previews
/// and synchronized captures must validate that boundary identically.
struct OutputBoundary {
    insert: Option<MixOwner>,
    port: u32,
    output: Option<OutputConfigurationId>,
}

impl ExportScore {
    /// A row can contain simultaneous performances with different inserts.
    /// Its selected preview must leave just one main contributor. Other
    /// sources can still be required as detector inputs.
    pub fn row_tap(
        &mut self,
        row: TrackId,
        tap: &OutputTap,
    ) -> std::result::Result<TapNode, PrintError> {
        let tracks = self.row_sources(row)?;
        let index = match tracks.as_slice() {
            [] => return Err(PrintError::Empty),
            [one] => *one,
            _ => return Err(PrintError::Ambiguous),
        };
        match self.output_boundary(index, tap)?.insert {
            None => Ok(TapNode::Physical(index)),
            Some(owner) => self.insert_tap(owner, tap.point).map(TapNode::Bus),
        }
    }

    fn output_boundary(
        &self,
        index: usize,
        tap: &OutputTap,
    ) -> std::result::Result<OutputBoundary, PrintError> {
        let source = &self.contributions.sources[index];
        let port = match &tap.port {
            None | Some(OutputSelector::Main) => 1,
            Some(OutputSelector::Output(n)) => *n,
            Some(selector @ OutputSelector::Port(_)) => {
                let Performance::Instrument { preset, .. } = &source.performance else {
                    return Err(PrintError::Port);
                };
                let ports = self
                    .contributions
                    .ports
                    .get(preset)
                    .ok_or(PrintError::Port)?;
                ports
                    .lookup(selector)
                    .ok_or_else(|| PrintError::Selector(ports.error(selector)))?
            }
        };
        if port == 1 {
            if source.main.is_none() {
                return Err(PrintError::Port);
            }
            let owner = MixOwner::Main(index);
            let insert = self
                .contributions
                .inserts
                .contains_key(&owner)
                .then_some(owner);
            if insert.is_none() {
                tap.point.insert_count(0)?;
            }
            return Ok(OutputBoundary {
                insert,
                port,
                output: None,
            });
        }
        self.contributions
            .stages
            .iter()
            .find_map(|stage| match stage {
                Stage::Input {
                    owner:
                        owner @ MixOwner::Additional {
                            source,
                            port: number,
                            output,
                        },
                    ..
                } if *source == index && *number == port => Some(OutputBoundary {
                    insert: Some(*owner),
                    port,
                    output: Some(*output),
                }),
                _ => None,
            })
            .ok_or(PrintError::Port)
    }

    /// Locate an authored bus's insert boundary on this unmodified graph.
    pub fn bus_capture_stage(
        &self,
        bus: BusId,
        point: TapPoint,
    ) -> std::result::Result<CaptureStage, PrintError> {
        self.capture_insert_stage(MixOwner::Bus(bus), point)
    }

    /// Locate one exact performance/output on this unmodified graph. Sample
    /// lanes reused by other placements cannot expose an individual placement.
    pub fn placement_capture_stage(
        &self,
        target: PlacementId,
        instrument: Option<InstrumentId>,
        tap: &OutputTap,
    ) -> std::result::Result<PerformanceStage, PrintError> {
        let mut sources = self
            .contributions
            .sources
            .iter()
            .enumerate()
            .filter(|(_, source)| {
                source.tap_row().is_some()
                    && match &source.performance {
                        Performance::Instrument { placement, id, .. } => {
                            *placement == target
                                && instrument.is_none_or(|instrument| instrument == *id)
                        }
                        Performance::Sample { clips } => {
                            instrument.is_none()
                                && !clips.is_empty()
                                && clips.iter().all(|pass| pass.placement == target)
                        }
                    }
            });
        let (index, source) = sources.next().ok_or(PrintError::Empty)?;
        if sources.next().is_some() {
            return Err(PrintError::Ambiguous);
        }
        let OutputBoundary {
            insert,
            port,
            output,
        } = self.output_boundary(index, tap)?;
        let stage = match insert {
            None => CaptureStage::Physical(index),
            Some(owner) => self.capture_insert_stage(owner, tap.point)?,
        };
        let instrument = match source.performance {
            Performance::Instrument { id, .. } => Some(id),
            Performance::Sample { .. } => None,
        };
        Ok(PerformanceStage {
            stage,
            clip: source.clip,
            instrument,
            output,
            port,
        })
    }

    fn capture_insert_stage(
        &self,
        owner: MixOwner,
        point: TapPoint,
    ) -> std::result::Result<CaptureStage, PrintError> {
        let boundary = self
            .contributions
            .inserts
            .get(&owner)
            .ok_or(PrintError::Port)?;
        let effects = point.insert_count(boundary.effects.len())?;
        let effect_id = match point {
            TapPoint::AfterInsert(slot) => boundary.effects.get(slot.get() - 1).copied(),
            _ => None,
        };
        Ok(CaptureStage::Bus {
            slot: boundary.slot,
            effects,
            effect_id,
        })
    }

    pub fn bus_tap(
        &mut self,
        bus: &crate::authored::Bus,
        point: TapPoint,
    ) -> std::result::Result<usize, PrintError> {
        let index = self.insert_tap(MixOwner::Bus(bus.id), point)?;
        // An explicit bus mute closes every send, including pre-fader taps.
        self.score.buses[index].mute = bus.muted;
        Ok(index)
    }

    fn insert_tap(
        &mut self,
        owner: MixOwner,
        point: TapPoint,
    ) -> std::result::Result<usize, PrintError> {
        let boundary = self
            .contributions
            .inserts
            .get(&owner)
            .ok_or(PrintError::Port)?;
        let (slot, count) = (boundary.slot, boundary.effects.len());
        let bus = self
            .score
            .buses
            .get_mut(slot)
            .ok_or(LowerError::InvalidProject)?;
        cut(bus, count, point)?;
        // The requested stage is isolated in this disposable score. Its
        // detector sources remain connected, but its sends have no consumers.
        bus.routes_explicit = false;
        bus.route_entries.clear();
        bus.volume_db = 0.0;
        bus.gain_automation.clear();
        bus.mute = false;
        Ok(slot)
    }
}

pub(super) fn cut(
    bus: &mut score::Bus,
    count: usize,
    point: TapPoint,
) -> std::result::Result<(), PrintError> {
    let keep = point.insert_count(count)?;
    if bus.effects.len() < count {
        return Err(LowerError::InvalidProject.into());
    }
    bus.effects.truncate(keep);
    // Lowering writes indexed effect lanes. Removed inserts cannot own
    // automation in the projected score.
    bus.automation.retain(|lane| {
        lane.effect_lane()
            .and_then(|(fx, _)| fx.strip_prefix("fx"))
            .and_then(|n| n.parse::<NonZeroUsize>().ok())
            .is_some_and(|n| n.get() <= keep)
    });
    Ok(())
}
