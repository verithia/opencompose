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
        let port = match &tap.port {
            None | Some(OutputSelector::Main) => 1,
            Some(OutputSelector::Output(n)) => *n,
            Some(selector @ OutputSelector::Port(_)) => {
                let Performance::Instrument { preset, .. } =
                    &self.contributions.sources[index].performance
                else {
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
        let owner = if port == 1 {
            if self.contributions.sources[index].main.is_none() {
                return Err(PrintError::Port);
            }
            MixOwner::Main(index)
        } else {
            self.contributions
                .stages
                .iter()
                .find_map(|stage| match stage {
                    Stage::Input {
                        owner:
                            owner @ MixOwner::Additional {
                                source,
                                port: number,
                                ..
                            },
                        ..
                    } if *source == index && *number == port => Some(*owner),
                    _ => None,
                })
                .ok_or(PrintError::Port)?
        };
        if port == 1 && !self.contributions.inserts.contains_key(&owner) {
            return match tap.point {
                TapPoint::AfterInsert(_) => Err(PrintError::Insert),
                _ => Ok(TapNode::Physical(index)),
            };
        }
        self.insert_tap(owner, tap.point).map(TapNode::Bus)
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
        let &(slot, count) = self
            .contributions
            .inserts
            .get(&owner)
            .ok_or(PrintError::Port)?;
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
