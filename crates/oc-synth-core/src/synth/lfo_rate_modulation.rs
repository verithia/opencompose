//! Global routes into frequency increments for shared LFO clocks.

use super::*;

const LFO_RATE_DESTINATIONS: [ModDestination; 10] = [
    ModDestination::Lfo1Rate,
    ModDestination::Lfo2Rate,
    ModDestination::Lfo3Rate,
    ModDestination::Lfo4Rate,
    ModDestination::Lfo5Rate,
    ModDestination::Lfo6Rate,
    ModDestination::Lfo7Rate,
    ModDestination::Lfo8Rate,
    ModDestination::Lfo9Rate,
    ModDestination::Lfo10Rate,
];

impl ModDestination {
    /// Rate destination for a zero-based LFO slot.
    pub fn lfo_rate(slot: usize) -> Option<Self> {
        LFO_RATE_DESTINATIONS.get(slot).copied()
    }

    pub(super) fn lfo_rate_slot(self) -> Option<usize> {
        LFO_RATE_DESTINATIONS
            .iter()
            .position(|&destination| destination == self)
    }
}

impl ModSource {
    /// Global sources that can feed an instrument-wide LFO clock.
    pub fn can_modulate_lfo_rate(self) -> bool {
        self.is_steady_global_source()
            || self == Self::Step
            || matches!(
                self,
                Self::Lfo
                    | Self::Lfo2
                    | Self::Lfo3
                    | Self::Lfo4
                    | Self::Lfo5
                    | Self::Lfo6
                    | Self::Lfo7
                    | Self::Lfo8
                    | Self::Lfo9
                    | Self::Lfo10
                    | Self::LfoY
                    | Self::Lfo2Y
                    | Self::Lfo3Y
                    | Self::Lfo4Y
                    | Self::Lfo5Y
                    | Self::Lfo6Y
                    | Self::Lfo7Y
                    | Self::Lfo8Y
                    | Self::Lfo9Y
                    | Self::Lfo10Y
            )
    }

    // These sources only change at parameter and MIDI event boundaries.
    pub(super) fn is_steady_global_source(self) -> bool {
        matches!(
            self,
            Self::Macro1
                | Self::Macro2
                | Self::Macro3
                | Self::Macro4
                | Self::Macro5
                | Self::Macro6
                | Self::Macro7
                | Self::Macro8
                | Self::Constant
                | Self::ModWheel
        )
    }
}

impl ModRoute {
    pub(super) fn supports_lfo_rate_sources(self) -> bool {
        self.source.can_modulate_lfo_rate()
            && self.auxiliary.is_none_or(ModSource::can_modulate_lfo_rate)
    }
}

/// A retained rhythmic selector position and its available timing variants.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct LfoSyncGrid {
    position: f64,
    dotted: bool,
    triplet: bool,
}

impl LfoSyncGrid {
    /// Build a grid from a normalized position in slow-to-fast order.
    pub fn new(position: f64, dotted: bool, triplet: bool) -> Option<Self> {
        (0.0..=1.0).contains(&position).then_some(Self {
            position,
            dotted,
            triplet,
        })
    }

    pub(super) fn is_valid(self) -> bool {
        (0.0..=1.0).contains(&self.position)
    }

    /// Resolve the beat duration at a signed offset from the authored position.
    pub fn beats(self, offset: f64) -> f64 {
        const STRAIGHT: [f64; 15] = [
            128.0, 64.0, 32.0, 16.0, 8.0, 4.0, 2.0, 1.0, 0.5, 0.25, 0.125, 0.0625, 0.03125,
            0.015625, 0.0078125,
        ];
        const LAST_POSITION: f64 = (LFO_SYNC_DIVISIONS.len() - 1) as f64;
        let step = ((self.position + offset).clamp(0.0, 1.0) * LAST_POSITION).round() as usize;
        let factor = match step % 3 {
            2 if self.triplet => 2.0 / 3.0,
            1 | 2 if self.dotted => 0.75,
            _ => 1.0,
        };
        STRAIGHT[step / 3] * factor
    }
}

/// Rate control law retained by a source-backed or portable patch.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub enum LfoRateState {
    NormalizedFree,
    SyncGrid(LfoSyncGrid),
}

impl LfoRateState {
    pub(super) fn is_valid(self) -> bool {
        match self {
            Self::NormalizedFree => true,
            Self::SyncGrid(grid) => grid.is_valid(),
        }
    }
}

#[derive(Clone, Copy)]
pub(super) enum LfoClockRate {
    Free {
        hz: f64,
        x10: bool,
    },
    NormalizedFree {
        hz: f64,
        position: f64,
        x10: bool,
    },
    Synced {
        hz: f64,
    },
    Grid {
        grid: LfoSyncGrid,
        beats_per_second: f64,
    },
}

impl LfoClockRate {
    pub(super) fn normalized_free(hz: f64, x10: bool) -> Self {
        Self::NormalizedFree {
            hz,
            position: (hz / LFO_RATE_HZ.max).sqrt().sqrt(),
            x10,
        }
    }

    fn is_stopped(self) -> bool {
        matches!(self, Self::Free { hz: 0.0, .. })
    }

    pub(super) fn effective_hz(self, offset: f64) -> f64 {
        match self {
            Self::Free { hz, x10 } => free_lfo_rate(hz * offset.exp2(), x10),
            Self::NormalizedFree { hz, position, x10 } => {
                let hz = if offset == 0.0 {
                    hz
                } else {
                    let position = (position + offset).clamp(0.0, 1.0);
                    position.powi(4) * LFO_RATE_HZ.max
                };
                free_lfo_rate(hz, x10)
            }
            Self::Synced { hz } => hz * offset.exp2(),
            Self::Grid {
                grid,
                beats_per_second,
            } => beats_per_second / grid.beats(offset),
        }
    }
}

#[derive(Clone, Copy, Default)]
struct LfoRateRoute {
    compiled_index: u8,
    authored_index: u8,
    slot: u8,
}

pub(super) struct LfoRateModulation {
    routes: [LfoRateRoute; MAX_MOD_ROUTES],
    count: usize,
    source_mask: u64,
    ticks: bool,
    clocks: [LfoClockRate; 10],
    slew: [f64; MAX_MOD_ROUTES],
}

impl Default for LfoRateModulation {
    fn default() -> Self {
        Self {
            routes: [LfoRateRoute::default(); MAX_MOD_ROUTES],
            count: 0,
            source_mask: 0,
            ticks: false,
            clocks: [LfoClockRate::Free {
                hz: 0.0,
                x10: false,
            }; 10],
            slew: [0.0; MAX_MOD_ROUTES],
        }
    }
}

impl LfoRateModulation {
    pub(super) fn add_route(&mut self, compiled_index: usize, authored_index: usize, slot: usize) {
        self.routes[self.count] = LfoRateRoute {
            compiled_index: compiled_index as u8,
            authored_index: authored_index as u8,
            slot: slot as u8,
        };
        self.count += 1;
    }

    pub(super) fn clear_routes(&mut self) {
        self.count = 0;
    }

    pub(super) fn reset(&mut self) {
        self.slew.fill(0.0);
    }

    pub(super) fn is_active(&self) -> bool {
        self.source_mask != 0
    }

    pub(super) fn needs_ticks(&self) -> bool {
        self.ticks
    }

    pub(super) fn cached_mod_wheel(&self) -> bool {
        !self.ticks && self.source_mask & (1 << ModSource::ModWheel as u32) != 0
    }

    pub(super) fn prepare(&mut self, clocks: [LfoClockRate; 10], routes: &[CompiledModRoute]) {
        self.source_mask = 0;
        self.ticks = false;
        self.clocks = clocks;
        for rate_route in &self.routes[..self.count] {
            if self.clocks[rate_route.slot as usize].is_stopped() {
                continue;
            }
            let route = &routes[rate_route.compiled_index as usize];
            self.ticks |= !route.immediate_slew();
            for source in std::iter::once(route.source).chain(route.auxiliary) {
                self.source_mask |= 1 << source;
                self.ticks |= !MOD_SOURCE_TABLE[source as usize].is_steady_global_source();
            }
        }
    }

    fn apply(
        &mut self,
        increments: &mut [u64; 11],
        routes: &[CompiledModRoute],
        sources: &[f64; MOD_SOURCE_TABLE.len()],
        inv_sr: f64,
    ) {
        let mut offsets = [0.0; 10];
        for rate_route in &self.routes[..self.count] {
            if self.clocks[rate_route.slot as usize].is_stopped() {
                continue;
            }
            let route = &routes[rate_route.compiled_index as usize];
            // Key the slew memory by the authored row so a live edit to an
            // earlier route cannot move another rate's smoothing history.
            let row = RouteGroup {
                first: rate_route.authored_index,
                len: 1,
            };
            offsets[rate_route.slot as usize] += row.value(route, sources, &mut self.slew);
        }
        for (slot, offset) in offsets.into_iter().enumerate() {
            if offset == 0.0 || !offset.is_finite() {
                continue;
            }
            // Scale the resolved clock without changing its authored setting.
            let hz = self.clocks[slot].effective_hz(offset);
            increments[slot] = phase_increment_scaled(hz, inv_sr);
        }
    }
}

impl OpenSynth {
    pub(super) fn current_modulator_increments(&mut self, inv_sr: f64) -> [u64; 11] {
        if self.macro_modulation.needs_ticks() {
            self.refresh_effective_macros();
        }
        if self.lfo_rate_modulation.is_active() && self.global_modulation_needs_ticks() {
            self.modulated_increments(inv_sr)
        } else {
            self.modulator_increments
        }
    }

    pub(super) fn modulated_increments(&mut self, inv_sr: f64) -> [u64; 11] {
        let mut increments = self.modulator_increments;
        // Read the LFO outputs from the preceding tick. Self-routes and
        // feedback between lanes then follow the same causal ordering.
        let sources = self.global_modulation_sources(self.lfo_rate_modulation.source_mask);
        self.lfo_rate_modulation.apply(
            &mut increments,
            &self.compiled_mod_routes,
            &sources,
            inv_sr,
        );
        increments
    }
}

#[cfg(test)]
mod tests;
