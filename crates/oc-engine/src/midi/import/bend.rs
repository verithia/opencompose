//! Channel-local RPN selection, sensitivity and wheel state in SMF order.

use super::RawTrack;
use oc_dsl::controller::BendInterval;
use oc_dsl::midi::{BEND_RANGE_MAX_SEMITONES, DEFAULT_BEND_RANGE_SEMITONES};

#[derive(Clone)]
pub(super) struct RawBend {
    pub tick: u64,
    pub channel: u8,
    pub interval: BendInterval,
    pub range: f64,
    derived: bool,
}

pub(super) struct ChannelBend {
    selection: (u8, u8),
    coarse: u8,
    fine: u8,
    wheel: i16,
}

impl Default for ChannelBend {
    fn default() -> Self {
        Self {
            selection: (127, 127),
            coarse: DEFAULT_BEND_RANGE_SEMITONES as u8,
            fine: 0,
            wheel: 0,
        }
    }
}

impl ChannelBend {
    pub(super) fn range(&self) -> f64 {
        self.sensitivity().min(BEND_RANGE_MAX_SEMITONES)
    }

    fn sensitivity(&self) -> f64 {
        f64::from(u16::from(self.coarse) * 100 + u16::from(self.fine)) / 100.0
    }
}

impl RawTrack {
    pub(super) fn bend_control(
        &mut self,
        tick: u64,
        channel: u8,
        controller: u8,
        value: u8,
        warnings: &mut Vec<String>,
    ) {
        let state = self.bend_states.entry(channel).or_default();
        match controller {
            101 => state.selection.0 = value,
            100 => state.selection.1 = value,
            // Selecting an NRPN deselects the registered parameter.
            99 | 98 => {
                state.selection = (127, 127);
                self.ignore(format!("cc_{controller}"));
            }
            6 | 38 if state.selection == (0, 0) => {
                let previous = state.range();
                if controller == 6 {
                    state.coarse = value;
                } else {
                    state.fine = value;
                }
                let raw = state.sensitivity();
                let range = state.range();
                let wheel = state.wheel;
                if raw > range {
                    self.ignore("bend_range_clamped");
                    warnings.push(format!(
                        "Clamped bend range {raw} st to {range} st at tick {tick}"
                    ));
                }
                // Moving the sensitivity while the wheel is displaced changes
                // the sounding pitch even without a new wheel message.
                if wheel != 0 && previous != range {
                    self.record_bend(tick, channel, wheel, true);
                }
            }
            _ => self.ignore(format!("cc_{controller}")),
        }
    }

    pub(super) fn record_bend(&mut self, tick: u64, channel: u8, wheel: i16, derived: bool) {
        let state = self.bend_states.entry(channel).or_default();
        state.wheel = wheel;
        let range = state.range();
        // A coarse/fine pair and a following wheel write can describe one
        // change. Replace only a derived point, never an authored wheel event.
        if self
            .bends
            .last()
            .is_some_and(|last| last.derived && last.tick == tick && last.channel == channel)
        {
            self.bends.pop();
        }
        self.bends.push(RawBend {
            tick,
            channel,
            range,
            derived,
            interval: BendInterval::from_wire(wheel, range),
        });
    }
}
