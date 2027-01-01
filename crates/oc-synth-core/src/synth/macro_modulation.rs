//! Acyclic routes into the shared macro controls.

use super::*;

const MACRO_SOURCES: [ModSource; 8] = [
    ModSource::Macro1,
    ModSource::Macro2,
    ModSource::Macro3,
    ModSource::Macro4,
    ModSource::Macro5,
    ModSource::Macro6,
    ModSource::Macro7,
    ModSource::Macro8,
];
const MACRO_DESTINATIONS: [ModDestination; 8] = [
    ModDestination::Macro1Value,
    ModDestination::Macro2Value,
    ModDestination::Macro3Value,
    ModDestination::Macro4Value,
    ModDestination::Macro5Value,
    ModDestination::Macro6Value,
    ModDestination::Macro7Value,
    ModDestination::Macro8Value,
];

impl ModDestination {
    /// Modulation destination for a zero-based macro control.
    pub fn macro_value(slot: usize) -> Option<Self> {
        MACRO_DESTINATIONS.get(slot).copied()
    }

    pub(super) fn macro_slot(self) -> Option<usize> {
        MACRO_DESTINATIONS.iter().position(|&target| target == self)
    }
}

const MACRO_SOURCE_SLOTS: [u8; MOD_SOURCE_TABLE.len()] = {
    let mut slots = [u8::MAX; MOD_SOURCE_TABLE.len()];
    let mut slot = 0;
    while slot < MACRO_SOURCES.len() {
        slots[MACRO_SOURCES[slot] as usize] = slot as u8;
        slot += 1;
    }
    slots
};

fn macro_slot(source: ModSource) -> Option<usize> {
    let slot = MACRO_SOURCE_SLOTS[source as usize];
    (slot != u8::MAX).then_some(slot as usize)
}

/// Why a route cannot enter an instrument's shared macro graph.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum MacroRouteError {
    /// The source is evaluated separately for each note.
    PerVoiceSource,
    /// A macro would depend on its own effective value.
    Cycle,
}

/// The dependencies of admitted macro routes. Add rows in their authored
/// order so a cycle rejects the closing row and keeps the earlier routes.
#[derive(Default)]
pub struct MacroRouteGraph {
    dependencies: [u8; 8],
}

impl MacroRouteGraph {
    /// Admit a route into the graph, leaving its previous state intact on error.
    pub fn try_add(&mut self, route: ModRoute) -> Result<(), MacroRouteError> {
        let Some(target) = route.destination.macro_slot() else {
            return Ok(());
        };
        let mut inputs = 0_u8;
        for source in std::iter::once(route.source).chain(route.auxiliary) {
            if !source.can_modulate_lfo_rate() {
                return Err(MacroRouteError::PerVoiceSource);
            }
            if let Some(slot) = macro_slot(source) {
                inputs |= 1 << slot;
            }
        }

        let mut pending = inputs;
        let mut visited = 0_u8;
        while pending != 0 {
            let slot = pending.trailing_zeros() as usize;
            if slot == target {
                return Err(MacroRouteError::Cycle);
            }
            visited |= 1 << slot;
            pending = ((pending & (pending - 1)) | self.dependencies[slot]) & !visited;
        }

        self.dependencies[target] |= inputs;
        Ok(())
    }

    fn order(&self) -> [u8; 8] {
        let mut ready = 0_u8;
        std::array::from_fn(|_| {
            let slot = (0..8)
                .find(|&slot| ready & (1 << slot) == 0 && self.dependencies[slot] & !ready == 0)
                .expect("macro graph admits only acyclic dependencies");
            ready |= 1 << slot;
            slot as u8
        })
    }
}

pub(super) struct MacroModulation {
    pub(super) values: [f64; 8],
    order: [u8; 8],
    routes: [u64; 8],
    source_mask: u64,
    needs_ticks: bool,
    slew: [f64; MAX_MOD_ROUTES],
}

impl Default for MacroModulation {
    fn default() -> Self {
        Self {
            values: [0.0; 8],
            order: [0; 8],
            routes: [0; 8],
            source_mask: 0,
            needs_ticks: false,
            slew: [0.0; MAX_MOD_ROUTES],
        }
    }
}

impl MacroModulation {
    pub(super) fn clear_routes(&mut self) {
        self.routes.fill(0);
    }

    pub(super) fn reset(&mut self, patch: &SynthPatch) {
        self.values = Self::base(patch);
        self.slew.fill(0.0);
    }

    pub(super) fn base(patch: &SynthPatch) -> [f64; 8] {
        let mut result = [0.0; 8];
        result[..4].copy_from_slice(&patch.macros);
        result[4..].copy_from_slice(&patch.extra_macros);
        result
    }

    pub(super) fn add_route(&mut self, slot: usize, compiled_index: usize) {
        self.routes[slot] |= 1 << compiled_index;
    }

    pub(super) fn prepare(&mut self, graph: MacroRouteGraph, routes: &[CompiledModRoute]) {
        self.source_mask = 0;
        self.needs_ticks = false;
        if self.routes == [0; 8] {
            return;
        }
        self.order = graph.order();
        for (index, route) in routes.iter().enumerate() {
            if !self.routes.iter().any(|mask| mask & (1 << index) != 0) {
                continue;
            }
            self.needs_ticks |= !route.immediate_slew();
            for source in std::iter::once(route.source).chain(route.auxiliary) {
                self.source_mask |= 1 << source;
                self.needs_ticks |= !MOD_SOURCE_TABLE[source as usize].is_steady_global_source();
            }
        }
    }

    pub(super) fn needs_ticks(&self) -> bool {
        self.needs_ticks
    }

    pub(super) fn cached_mod_wheel(&self) -> bool {
        !self.needs_ticks && self.source_mask & (1 << ModSource::ModWheel as u32) != 0
    }

    pub(super) fn put_values(sources: &mut [f64; MOD_SOURCE_TABLE.len()], values: &[f64; 8]) {
        for (source, value) in MACRO_SOURCES.into_iter().zip(values) {
            sources[source as usize] = *value;
        }
    }

    pub(super) fn value_for_source(macros: &[f64; 8], source: ModSource) -> f64 {
        macros[macro_slot(source).expect("source is a macro")]
    }

    fn apply(
        &mut self,
        base: [f64; 8],
        mut sources: [f64; MOD_SOURCE_TABLE.len()],
        routes: &[CompiledModRoute],
        authored_rows: &[usize],
    ) {
        self.values = base;
        for slot in self.order.map(usize::from) {
            let mut pending = self.routes[slot];
            if pending == 0 {
                continue;
            }
            let mut value = base[slot];
            while pending != 0 {
                let index = pending.trailing_zeros() as usize;
                let row = RouteGroup {
                    first: authored_rows[index] as u8,
                    len: 1,
                };
                value += row.value(&routes[index], &sources, &mut self.slew);
                pending &= pending - 1;
            }
            let value = value.clamp(UNIT_FRACTION.min, UNIT_FRACTION.max);
            self.values[slot] = value;
            sources[MACRO_SOURCES[slot] as usize] = value;
        }
    }
}

impl OpenSynth {
    pub(super) fn refresh_effective_macros(&mut self) {
        let base = MacroModulation::base(&self.patch);
        if self.macro_modulation.source_mask == 0 {
            self.macro_modulation.values = base;
            return;
        }
        let sources =
            self.global_modulation_sources_with_macros(self.macro_modulation.source_mask, &base);
        self.macro_modulation.apply(
            base,
            sources,
            &self.compiled_mod_routes,
            &self.active_mod_routes,
        );
    }

    pub(super) fn global_modulation_needs_ticks(&self) -> bool {
        self.macro_modulation.needs_ticks() || self.lfo_rate_modulation.needs_ticks()
    }
}

#[cfg(test)]
mod tests;
