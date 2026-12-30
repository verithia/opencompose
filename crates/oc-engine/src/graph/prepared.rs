//! Prepared scratch and preflight for bounded graph blocks.

use super::*;
#[cfg(feature = "plugin-host")]
use crate::render_memory::PcmBudget;
use std::cell::UnsafeCell;
#[cfg(feature = "plugin-host")]
use std::collections::HashSet;

/// Why independent tracks cannot be suspended during exact history replay.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SeekHistoryGraph {
    SharedRouting,
    ExternalTrackInputs,
    RouteDelay,
    Analysis,
}

/// A graph block was refused before any audio or DSP state was consumed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PreparationError {
    NotPrepared,
    TransportRange(oc_audio::TransportRangeError),
    ChainProcessing(EffectChainProcessError),
    CapacityExceeded,
    InvalidBuffer,
    TopologyChanged,
    LatencyChanged,
    SampleRateChanged,
    DevicePreparation(oc_audio::BlockPreparationError),
}

impl std::fmt::Display for PreparationError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(match self {
            Self::TransportRange(_) => "The graph block exceeds the transport sample domain",
            Self::ChainProcessing(_) => "Prepare the effect chain after its processing failure",
            Self::NotPrepared => "Prepare the audio graph before processing",
            Self::CapacityExceeded => "The graph block exceeds its prepared capacity",
            Self::InvalidBuffer => "The graph requires stereo buffers within the output block",
            Self::TopologyChanged => "The graph topology changed and requires preparation",
            Self::LatencyChanged => "The graph latency changed and requires preparation",
            Self::DevicePreparation(_) => "An audio device could not prepare its block capacity",
            Self::SampleRateChanged => {
                "The graph sample rate changed; rebuild its devices before preparation"
            }
        })
    }
}

impl std::error::Error for PreparationError {}

pub(super) trait SignalLookup {
    fn signal(&self, name: &str) -> Option<&[f32]>;
}

impl SignalLookup for HashMap<String, Vec<f32>> {
    fn signal(&self, name: &str) -> Option<&[f32]> {
        self.get(name).map(Vec::as_slice)
    }
}

fn sample_capacity(samples: usize) -> Result<Vec<f32>, PreparationError> {
    let mut buffer = Vec::new();
    buffer
        .try_reserve_exact(samples)
        .map_err(|_| PreparationError::CapacityExceeded)?;
    Ok(buffer)
}

struct SignalBuffer {
    active: bool,
    samples: Vec<f32>,
}

/// One named signal. Its cell lets the bus job that owns the signal publish it
/// through a [`SignalSlot`] while other jobs read other signals.
struct SignalCell(UnsafeCell<SignalBuffer>);

pub(super) struct PreparedSignals {
    values: HashMap<String, SignalCell>,
}

// SAFETY: shared access only reads, except through `SignalSlot::set`, whose
// contract excludes every concurrent access to the signal it writes.
unsafe impl Sync for PreparedSignals {}

impl PreparedSignals {
    fn new(names: impl Iterator<Item = String>, samples: usize) -> Result<Self, PreparationError> {
        let mut values = HashMap::new();
        for name in names {
            if let std::collections::hash_map::Entry::Vacant(entry) = values.entry(name) {
                entry.insert(SignalCell(UnsafeCell::new(SignalBuffer {
                    active: false,
                    samples: sample_capacity(samples)?,
                })));
            }
        }
        Ok(Self { values })
    }

    pub(super) fn clear(&mut self) {
        for value in self.values.values_mut() {
            value.0.get_mut().active = false;
        }
    }

    pub(super) fn set(&mut self, name: &str, samples: &[f32]) {
        if let Some(value) = self.values.get_mut(name) {
            let value = value.0.get_mut();
            value.samples.clear();
            value.samples.extend_from_slice(samples);
            value.active = true;
        }
    }

    pub(super) fn has(&self, name: &str) -> bool {
        self.values.contains_key(name)
    }

    /// A handle that publishes `name`, or a null handle when it is absent.
    pub(super) fn slot(&self, name: &str) -> SignalSlot {
        SignalSlot(
            self.values
                .get(name)
                .map_or(std::ptr::null_mut(), |value| value.0.get()),
        )
    }
}

/// Publishes one signal from the job that produces it.
#[derive(Clone, Copy)]
pub(super) struct SignalSlot(*mut SignalBuffer);

// SAFETY: the pointer is only dereferenced by `set`, whose caller guarantees
// exclusive access to the signal for the call.
unsafe impl Send for SignalSlot {}
// SAFETY: as above.
unsafe impl Sync for SignalSlot {}

impl SignalSlot {
    pub(super) const NONE: Self = Self(std::ptr::null_mut());

    pub(super) fn is_none(self) -> bool {
        self.0.is_null()
    }

    /// Publish `samples` as the signal's value for this block.
    ///
    /// # Safety
    /// The signals outlive the call, and no other thread reads or writes this
    /// signal until the caller's job hands it on with release ordering.
    pub(super) unsafe fn set(self, samples: &[f32]) {
        debug_assert!(!self.is_none());
        // SAFETY: guaranteed by the caller.
        let value = unsafe { &mut *self.0 };
        // Capacity is reserved at preparation for the longest block, so this
        // copy does not allocate.
        value.samples.clear();
        value.samples.extend_from_slice(samples);
        value.active = true;
    }
}

impl SignalLookup for PreparedSignals {
    fn signal(&self, name: &str) -> Option<&[f32]> {
        self.values.get(name).and_then(|value| {
            // SAFETY: a signal is written only through `&mut self` or by the
            // one job that owns its slot, and that job finishes before any
            // reader of the signal starts.
            let value = unsafe { &*value.0.get() };
            value.active.then_some(value.samples.as_slice())
        })
    }
}

pub(super) struct PreparedRoute {
    pub(super) target: String,
    pub(super) delay_key: (String, String),
}

pub(super) struct PreparedBus {
    pub(super) name: String,
    pub(super) routes: Vec<PreparedRoute>,
    latency: u32,
    pub(super) inputs: Vec<(Option<String>, Option<String>)>,
}

pub(super) struct PreparedTrack {
    pub(super) send_keys: Vec<(usize, String)>,
    send_names: Vec<String>,
    pub(super) direct_to_master: bool,
    pub(super) aux_routes: Vec<(usize, String)>,
    latency: u32,
    pub(super) inputs: Vec<(Option<String>, Option<String>)>,
}

#[cfg(any(feature = "plugin-host", test))]
pub(super) enum PreparedKey {
    Track(usize),
    Bus(usize),
}

/// Resolve inputs at the same stage boundaries as the prepared mixer.
#[cfg(any(feature = "plugin-host", test))]
pub(super) struct PreparedSignalNames<'a> {
    tracks: HashMap<&'a str, usize>,
    pub(super) buses: HashMap<&'a str, usize>,
    controls: HashMap<&'a str, usize>,
}

#[cfg(any(feature = "plugin-host", test))]
impl<'a> PreparedSignalNames<'a> {
    pub(super) fn new(graph: &'a AudioGraph, prepared: &'a PreparedGraph) -> Self {
        Self {
            tracks: graph
                .track_names
                .iter()
                .enumerate()
                .map(|(index, name)| (name.as_str(), index))
                .collect(),
            buses: prepared
                .buses
                .iter()
                .enumerate()
                .map(|(index, bus)| (bus.name.as_str(), index))
                .collect(),
            controls: graph
                .control_runtimes
                .iter()
                .enumerate()
                .map(|(index, control)| (control.name.as_str(), index))
                .collect(),
        }
    }

    pub(super) fn key(&self, name: &str, track_only: bool) -> Option<PreparedKey> {
        if let Some(&index) = self.tracks.get(name) {
            Some(PreparedKey::Track(index))
        } else if track_only {
            None
        } else {
            self.buses.get(name).copied().map(PreparedKey::Bus)
        }
    }

    pub(super) fn control(&self, name: &str) -> Option<usize> {
        self.controls.get(name).copied()
    }
}

pub(super) struct PreparedGraph {
    pub(super) max_samples: usize,
    sample_rate: u32,
    pub(super) master: Vec<f32>,
    pub(super) route_source: Vec<f32>,
    pub(super) routed: Vec<f32>,
    pub(super) send_buffer: Vec<f32>,
    pub(super) track_taps: PreparedSignals,
    pub(super) taps: PreparedSignals,
    pub(super) controls: PreparedSignals,
    pub(super) tracks: Vec<PreparedTrack>,
    pub(super) buses: Vec<PreparedBus>,
    /// Buses that cannot affect the output of this offline scratch replay.
    pub(super) silent_spill_buses: Vec<bool>,
    pub(super) master_inputs: Vec<(Option<String>, Option<String>)>,
    master_latency: u32,
    latency_invalidated: bool,
    /// Work that block workers may run concurrently; taken while in use.
    pub(super) parallel: Option<super::parallel::ParallelPlan>,
    /// Empty for normal blocks. A suspended track publishes silence without
    /// processing its chain or advancing its routing stages.
    pub(super) seek_suspended: Vec<bool>,
}

fn inputs(chain: &EffectChain) -> Vec<(Option<String>, Option<String>)> {
    chain
        .effects
        .iter()
        .map(|effect| {
            (
                effect.sidechain_source().map(str::to_owned),
                effect.control_source().map(str::to_owned),
            )
        })
        .collect()
}

fn same_inputs(chain: &EffectChain, prepared: &[(Option<String>, Option<String>)]) -> bool {
    chain.effects.len() == prepared.len()
        && chain
            .effects
            .iter()
            .zip(prepared)
            .all(|(effect, (key, control))| {
                effect.sidechain_source() == key.as_deref()
                    && effect.control_source() == control.as_deref()
            })
}

impl PreparedGraph {
    pub(super) fn new(graph: &AudioGraph, max_samples: usize) -> Result<Self, PreparationError> {
        let mut prepared = Self {
            max_samples,
            sample_rate: graph.sample_rate,
            master: sample_capacity(max_samples)?,
            route_source: sample_capacity(if graph.bus_chains.is_empty() {
                0
            } else {
                max_samples
            })?,
            routed: sample_capacity(if graph.bus_chains.is_empty() {
                0
            } else {
                max_samples
            })?,
            send_buffer: sample_capacity(
                if graph.routing.iter().any(|route| !route.sends.is_empty()) {
                    max_samples
                } else {
                    0
                },
            )?,
            track_taps: PreparedSignals::new(
                graph
                    .key_plan
                    .tapped_tracks()
                    .filter_map(|index| graph.track_names.get(index).cloned()),
                max_samples,
            )?,
            taps: PreparedSignals::new(
                graph
                    .bus_chains
                    .values()
                    .flat_map(|bus| bus.chain.sidechain_sources())
                    .chain(graph.master_chain.sidechain_sources())
                    .map(str::to_owned),
                max_samples,
            )?,
            controls: PreparedSignals::new(
                graph
                    .control_runtimes
                    .iter()
                    .map(|runtime| runtime.name.clone()),
                max_samples / 2,
            )?,
            tracks: graph
                .routing
                .iter()
                .enumerate()
                .map(|(index, route)| PreparedTrack {
                    send_keys: route
                        .sends
                        .iter()
                        .map(|send| (index, send.bus.clone()))
                        .collect(),
                    send_names: route.sends.iter().map(|send| send.bus.clone()).collect(),
                    direct_to_master: route.direct_to_master,
                    aux_routes: route
                        .aux_sends
                        .iter()
                        .map(|send| (send.pair, send.bus.clone()))
                        .collect(),
                    latency: graph
                        .source_latencies
                        .get(index)
                        .copied()
                        .unwrap_or(0)
                        .saturating_add(
                            graph
                                .track_chains
                                .get(index)
                                .map_or(0, EffectChain::latency_samples),
                        ),
                    inputs: graph
                        .track_chains
                        .get(index)
                        .map(inputs)
                        .unwrap_or_default(),
                })
                .collect(),
            buses: graph
                .bus_order
                .iter()
                .filter_map(|name| {
                    graph.bus_chains.get(name).map(|bus| PreparedBus {
                        name: name.clone(),
                        routes: effective_bus_routes(bus)
                            .into_iter()
                            .map(|target| PreparedRoute {
                                delay_key: (name.clone(), target.clone()),
                                target,
                            })
                            .collect(),
                        latency: bus.chain.latency_samples(),
                        inputs: inputs(&bus.chain),
                    })
                })
                .collect(),
            silent_spill_buses: Vec::new(),
            master_inputs: inputs(&graph.master_chain),
            master_latency: graph.master_chain.latency_samples(),
            latency_invalidated: graph.latency_signature.is_empty(),
            parallel: None,
            seek_suspended: Vec::with_capacity(graph.routing.len()),
        };
        prepared.parallel = Some(super::parallel::ParallelPlan::new(graph, &prepared.buses));
        Ok(prepared)
    }

    pub(super) fn preflight(
        &self,
        graph: &AudioGraph,
        tracks: &[Vec<f32>],
        aux: &HashMap<(usize, usize), Vec<f32>>,
        samples: usize,
    ) -> Result<(), PreparationError> {
        if graph.sample_rate != self.sample_rate {
            return Err(PreparationError::SampleRateChanged);
        }
        if samples > self.max_samples {
            return Err(PreparationError::CapacityExceeded);
        }
        if !samples.is_multiple_of(2)
            || tracks.len() != self.tracks.len()
            || tracks
                .iter()
                .any(|track| track.len() > samples || track.len() % 2 != 0)
            || aux
                .values()
                .any(|track| track.len() > samples || track.len() % 2 != 0)
        {
            return Err(PreparationError::InvalidBuffer);
        }
        if !graph.key_plan.cycle.is_empty()
            || graph.routing.len() != self.tracks.len()
            || graph.bus_chains.len() != self.buses.len()
            || graph
                .bus_order
                .iter()
                .zip(&self.buses)
                .any(|(name, bus)| name != &bus.name)
            || !same_inputs(&graph.master_chain, &self.master_inputs)
        {
            return Err(PreparationError::TopologyChanged);
        }
        if graph.master_chain.latency_samples() != self.master_latency
            || graph.latency_signature.is_empty() != self.latency_invalidated
        {
            return Err(PreparationError::LatencyChanged);
        }
        for (index, track) in self.tracks.iter().enumerate() {
            let route = &graph.routing[index];
            if route.direct_to_master != track.direct_to_master
                || route.sends.len() != track.send_names.len()
                || route
                    .sends
                    .iter()
                    .zip(&track.send_names)
                    .any(|(send, name)| &send.bus != name)
                || route.aux_sends.len() != track.aux_routes.len()
                || route
                    .aux_sends
                    .iter()
                    .zip(&track.aux_routes)
                    .any(|(send, (pair, bus))| send.pair != *pair || &send.bus != bus)
                || graph
                    .track_chains
                    .get(index)
                    .is_none_or(|chain| !same_inputs(chain, &track.inputs))
            {
                return Err(PreparationError::TopologyChanged);
            }
            let latency = graph
                .source_latencies
                .get(index)
                .copied()
                .unwrap_or(0)
                .saturating_add(graph.track_chains[index].latency_samples());
            if latency != track.latency {
                return Err(PreparationError::LatencyChanged);
            }
        }
        for bus in &self.buses {
            let Some(node) = graph.bus_chains.get(&bus.name) else {
                return Err(PreparationError::TopologyChanged);
            };
            let routes_match = if node.routes.is_empty() {
                bus.routes.len() == 1 && bus.routes[0].target == "master"
            } else {
                node.routes.len() == bus.routes.len()
                    && node
                        .routes
                        .iter()
                        .zip(&bus.routes)
                        .all(|(name, route)| name == &route.target)
            };
            if node.buffer.capacity() < samples {
                return Err(PreparationError::CapacityExceeded);
            }
            if !routes_match || !same_inputs(&node.chain, &bus.inputs) {
                return Err(PreparationError::TopologyChanged);
            }
            if node.chain.latency_samples() != bus.latency {
                return Err(PreparationError::LatencyChanged);
            }
        }
        Ok(())
    }
}

/// Caller-owned resources for one bounded prepared graph block.
pub struct PreparedGraphBlock<'a> {
    pub tracks: &'a mut [Vec<f32>],
    pub transport: Option<&'a PluginTransport>,
    pub aux: &'a HashMap<(usize, usize), Vec<f32>>,
    pub output: &'a mut [f32],
}

impl AudioGraph {
    /// Count the graph's whole-span PCM before the offline mixer sizes scratch
    /// or captures physical taps. Streaming block preparation has its own bound.
    #[cfg(feature = "plugin-host")]
    pub(crate) fn admit_offline_pcm(
        &self,
        budget: &mut PcmBudget,
        frames: usize,
        capture: Option<&StemCapture>,
    ) -> Result<(), String> {
        let has_buses = !self.bus_chains.is_empty();
        budget.stereo(frames, 1 + 2 * usize::from(has_buses))?;
        budget.stereo(frames, self.bus_chains.len())?;
        // BusPlan allocates one routing span per distinct destination of
        // another bus. Track sends are already in the bus buffer here. The
        // optional combined source/track plan has its own admission check.
        if self.bus_chains.len() > 1 {
            let targets: HashSet<_> = self
                .bus_chains
                .values()
                .flat_map(|bus| bus.routes.iter())
                .filter(|name| self.bus_chains.contains_key(*name))
                .collect();
            budget.stereo(frames, targets.len())?;
        }
        budget.stereo(
            frames,
            usize::from(self.routing.iter().any(|route| !route.sends.is_empty())),
        )?;
        budget.stereo(frames, self.key_plan.tapped_tracks().count())?;
        let sidechains: HashSet<_> = self
            .bus_chains
            .values()
            .flat_map(|bus| bus.chain.sidechain_sources())
            .chain(self.master_chain.sidechain_sources())
            .collect();
        budget.stereo(frames, sidechains.len())?;
        // Published taps are shared. Each keyed insert still reserves a
        // private alignment buffer capped by its own processing quantum.
        for chain in self
            .track_chains
            .iter()
            .chain(self.bus_chains.values().map(|bus| &bus.chain))
            .chain(std::iter::once(&self.master_chain))
        {
            for effect in &chain.effects {
                if effect.sidechain_source().is_some() {
                    budget.stereo(EffectChain::preparation_frames(effect.as_ref(), frames), 1)?;
                }
            }
        }
        // Each control has a runtime reader and a prepared graph signal.
        budget.stereo(frames, self.control_runtimes.len())?;
        if let Some(capture) = capture {
            if capture.selection.tracks {
                budget.stereo(frames, self.routing.len())?;
            }
            budget.stereo(
                frames,
                self.bus_chains
                    .keys()
                    .filter(|name| capture.selection.captures_bus(name))
                    .count(),
            )?;
            if capture.capture_master_inputs {
                budget.stereo(
                    frames,
                    self.routing
                        .iter()
                        .filter(|route| route.direct_to_master)
                        .count(),
                )?;
                for bus in self.bus_chains.values() {
                    budget.stereo(
                        frames,
                        effective_bus_routes(bus)
                            .iter()
                            .filter(|target| target.as_str() == "master")
                            .count(),
                    )?;
                }
            }
            if capture.capture_master_inputs || capture.selection.pre_master {
                budget.stereo(frames, 1)?;
            }
        }
        Ok(())
    }

    /// Admit suspension only where every track owns its entire signal path
    /// before the stateless master sum. Sidechains and control inputs use the
    /// graph's resolved dependencies.
    pub fn independent_seek_tracks(&self) -> Result<(), SeekHistoryGraph> {
        if !self.bus_chains.is_empty()
            || !self.master_chain.effects.is_empty()
            || self
                .routing
                .iter()
                .any(|route| !route.sends.is_empty() || !route.aux_sends.is_empty())
        {
            return Err(SeekHistoryGraph::SharedRouting);
        }
        if self.has_track_inputs()
            || self.key_plan.taps.contains(&true)
            || !self.control_runtimes.is_empty()
            || self.control_gains.iter().any(Option::is_some)
            || self.control_only.contains(&true)
        {
            return Err(SeekHistoryGraph::ExternalTrackInputs);
        }
        if self.direct_delays.iter().any(|delay| !delay.is_empty()) {
            return Err(SeekHistoryGraph::RouteDelay);
        }
        if self.spectrum.is_some() {
            return Err(SeekHistoryGraph::Analysis);
        }
        Ok(())
    }

    /// Set the prepared track mask for a discarded seek-history block. The
    /// reader owns source suspension and clears the mask before audible work.
    pub fn set_seek_track_suspension(&mut self, tracks: &[bool]) {
        assert!(tracks.is_empty() || tracks.len() == self.routing.len());
        if let Some(prepared) = self.prepared.as_mut() {
            prepared.seek_suspended.clear();
            prepared.seek_suspended.extend_from_slice(tracks);
        }
    }

    /// Allocate block scratch and compile routing lookups outside processing.
    /// Re-run after structural edits or an effect's reported latency changes.
    /// A sample-rate change requires rebuilding the graph's devices first.
    pub fn prepare(&mut self, max_frames: usize) -> Result<(), PreparationError> {
        let max_samples = max_frames
            .checked_mul(2)
            .filter(|samples| *samples <= isize::MAX as usize / std::mem::size_of::<f32>())
            .ok_or(PreparationError::CapacityExceeded)?;
        for chain in &mut self.track_chains {
            chain
                .prepare_block(max_frames)
                .map_err(PreparationError::DevicePreparation)?;
        }
        self.master_chain
            .prepare_block(max_frames)
            .map_err(PreparationError::DevicePreparation)?;
        for bus in self.bus_chains.values_mut() {
            bus.chain
                .prepare_block(max_frames)
                .map_err(PreparationError::DevicePreparation)?;
            if bus.buffer.capacity() < max_samples {
                bus.buffer
                    .try_reserve(max_samples - bus.buffer.len())
                    .map_err(|_| PreparationError::CapacityExceeded)?;
            }
        }
        for runtime in &mut self.control_runtimes {
            runtime.prepare(max_frames)?;
        }
        let feeds = self
            .control_runtimes
            .iter()
            .map(|runtime| (runtime.name.clone(), runtime.source_track))
            .collect();
        let key_plan = KeyPlan::build(
            &self.track_names,
            &self.track_chains,
            &self.bus_chains,
            &self.master_chain,
            &feeds,
        );
        if self.key_plan != key_plan {
            self.key_plan = key_plan;
            self.invalidate_latency_plan();
        }
        self.refresh_latency_compensation();
        self.prepared = Some(PreparedGraph::new(self, max_samples)?);
        Ok(())
    }

    /// Turn observed post-insert spans into source reads for a fresh graph.
    /// Keep interior gaps so line state advances. A changing mix keeps its
    /// full delay history. A bus that needs its own clock remains a root
    /// even when no source reaches it.
    #[cfg(feature = "plugin-host")]
    pub(crate) fn plan_source_feeds(
        &mut self,
        mut spans: Vec<std::ops::Range<usize>>,
        static_mix: bool,
        capture: bool,
        required: Option<&HashSet<&str>>,
    ) -> Vec<std::ops::Range<usize>> {
        if !capture && (static_mix || required.is_some()) {
            self.skip_unfed_spill_buses(
                |index| !spans[index].is_empty(),
                |name| required.is_some_and(|buses| buses.contains(name)),
            );
        }
        for (index, span) in spans.iter_mut().enumerate() {
            let delay = self.track_route_delay_frames(index) as usize;
            // In a fresh, independently routed mix, an empty source never
            // writes anything into its delay. An active source still needs
            // its entire delay history under automation, including gaps.
            let empty_feed = span.start >= span.end && required.is_some();
            if capture || self.is_key_source(index) || (!static_mix && delay != 0 && !empty_feed) {
                *span = 0..usize::MAX;
            } else if span.start < span.end {
                span.end = span.end.saturating_add(delay);
            }
        }
        spans
    }

    /// Exclude unfed buses in a fresh scratch mix of the entire source spool.
    /// The caller admits only zero-preserving inserts with no key/control
    /// inputs, and supplies full source spans rather than block activity.
    #[cfg(feature = "plugin-host")]
    pub(crate) fn skip_unfed_spill_buses(
        &mut self,
        has_pcm: impl Fn(usize) -> bool,
        must_run: impl Fn(&str) -> bool,
    ) {
        let Some(prepared) = self.prepared.as_mut() else {
            return;
        };
        let indices: HashMap<_, _> = prepared
            .buses
            .iter()
            .enumerate()
            .map(|(index, bus)| (bus.name.as_str(), index))
            .collect();
        let mut pending = Vec::new();
        let mut silent = vec![true; prepared.buses.len()];
        let visit = |name: &str, silent: &mut [bool], pending: &mut Vec<usize>| {
            if let Some(&index) = indices.get(name)
                && std::mem::replace(&mut silent[index], false)
            {
                pending.push(index);
            }
        };
        for (index, track) in prepared.tracks.iter().enumerate() {
            if has_pcm(index) {
                for bus in &track.send_names {
                    visit(bus, &mut silent, &mut pending);
                }
            }
        }
        for bus in &prepared.buses {
            if must_run(&bus.name) {
                visit(&bus.name, &mut silent, &mut pending);
            }
        }
        // Follow prepared routes transitively, including a retained bus
        // that receives only a return from an upstream bus.
        while let Some(index) = pending.pop() {
            for route in &prepared.buses[index].routes {
                visit(&route.target, &mut silent, &mut pending);
            }
        }
        prepared.silent_spill_buses = silent;
    }

    /// Process one bounded stereo block into caller-owned output. A preparation
    /// error leaves the input buffers, output and DSP state untouched.
    pub fn process_into(
        &mut self,
        tracks: &mut [Vec<f32>],
        transport: Option<PluginTransport>,
        aux: &HashMap<(usize, usize), Vec<f32>>,
        output: &mut [f32],
    ) -> Result<(), PreparationError> {
        self.process_prepared(PreparedGraphBlock {
            tracks,
            transport: transport.as_ref(),
            aux,
            output,
        })
    }

    /// Process with a caller-borrowed clock, including empty and rejected blocks.
    /// Effect compatibility adapters may clone it temporarily; the caller keeps
    /// its backing alive until all processing has returned.
    pub fn process_prepared(
        &mut self,
        block: PreparedGraphBlock<'_>,
    ) -> Result<(), PreparationError> {
        self.process_prepared_on(block, None)
    }

    /// Process like [`Self::process_prepared`], running independent track and
    /// bus chains on `workers`. The output is identical to the serial block.
    pub fn process_prepared_with_workers(
        &mut self,
        block: PreparedGraphBlock<'_>,
        workers: &mut crate::block_workers::BlockWorkers,
    ) -> Result<(), PreparationError> {
        self.process_prepared_on(block, Some(workers))
    }

    fn process_prepared_on(
        &mut self,
        block: PreparedGraphBlock<'_>,
        mut workers: Option<&mut crate::block_workers::BlockWorkers>,
    ) -> Result<(), PreparationError> {
        let PreparedGraphBlock {
            tracks,
            transport,
            aux,
            output,
        } = block;
        self.check_prepared(tracks, aux, output.len())?;
        if let Some(transport) = transport {
            transport
                .checked_block_end(output.len() / 2)
                .map_err(PreparationError::TransportRange)?;
        }
        if let Some(error) = self
            .track_chains
            .iter()
            .chain(self.bus_chains.values().map(|bus| &bus.chain))
            .chain(std::iter::once(&self.master_chain))
            .find_map(|chain| chain.boundary.failure())
        {
            return Err(PreparationError::ChainProcessing(error));
        }
        if output.is_empty() {
            return Ok(());
        }
        if let Some(controls) = &self.live_controls {
            controls.latch();
        }
        if let Some(macros) = &self.preset_macros {
            macros.latch();
        }
        let mut prepared = self.prepared.take().unwrap();
        self.set_streaming_idle_gate(true);
        match workers.as_deref_mut() {
            Some(workers) if workers.parallelism() > 1 => {
                self.process_track_effects_parallel(tracks, transport, &mut prepared, workers);
            }
            _ => self.process_track_effects_prepared(tracks, transport, None, &mut prepared),
        }
        self.mix_prepared(
            tracks,
            PreparedMixOptions {
                transport,
                stems: None,
                aux_buffers: aux,
                bus_workers: 1,
                block_workers: workers
                    .filter(|workers| workers.parallelism() > 1)
                    .map(super::BusWorkers::Reusable),
                samples: output.len(),
            },
            &mut prepared,
        );
        output.copy_from_slice(&prepared.master);
        self.prepared = Some(prepared);
        Ok(())
    }

    pub(super) fn prepared_controls(&self, prepared: &mut PreparedGraph, frames: usize) {
        prepared.controls.clear();
        for runtime in &self.control_runtimes {
            prepared.controls.set(&runtime.name, runtime.values(frames));
        }
    }
}

impl AudioGraph {
    pub(super) fn check_prepared(
        &self,
        tracks: &[Vec<f32>],
        aux: &HashMap<(usize, usize), Vec<f32>>,
        samples: usize,
    ) -> Result<(), PreparationError> {
        self.prepared
            .as_ref()
            .ok_or(PreparationError::NotPrepared)?
            .preflight(self, tracks, aux, samples)
    }

    /// Return true when offline scratch had to be rebuilt. Scheduled work
    /// must validate its buffers against the new plan before dispatch.
    pub(super) fn prepare_if_needed(
        &mut self,
        tracks: &[Vec<f32>],
        aux: &HashMap<(usize, usize), Vec<f32>>,
        samples: usize,
    ) -> Result<bool, PreparationError> {
        if self.check_prepared(tracks, aux, samples).is_ok() {
            return Ok(false);
        }
        self.prepare(samples.div_ceil(2))?;
        Ok(true)
    }

    pub(super) fn route_prepared_bus(
        &mut self,
        plan: &PreparedBus,
        source: &[f32],
        routed: &mut Vec<f32>,
        master: &mut [f32],
        stems: &mut Option<&mut StemCapture>,
    ) {
        for route in &plan.routes {
            let to_master = route.target == "master";
            let capture = if to_master {
                stems.as_deref_mut()
            } else {
                None
            };
            let mut target = if to_master {
                Some(&mut *master)
            } else {
                self.bus_chains
                    .get_mut(&route.target)
                    .map(|bus| bus.buffer.as_mut_slice())
            };
            let delay = self.bus_route_delays.get_mut(&route.delay_key);
            let signal = if let Some(delay) = delay.filter(|delay| !delay.is_empty()) {
                if capture.is_none()
                    && let Some(target) = target.as_deref_mut()
                    && target.len() >= source.len()
                {
                    delay.mix_into(source, target);
                    continue;
                }
                // A captured stem needs the delayed samples separately. A
                // short or missing destination still consumes the full block.
                routed.clear();
                routed.extend_from_slice(source);
                delay.process(routed);
                routed.as_slice()
            } else {
                source
            };
            if let Some(capture) = capture {
                if capture.capture_master_inputs {
                    capture
                        .master_inputs
                        .push((format!("bus:{}", plan.name), signal.to_vec()));
                }
                if capture.align_master_exports && capture.selection.captures_bus(&plan.name) {
                    if let Some((name, samples)) = capture.buses.last_mut()
                        && *name == plan.name
                    {
                        sum_buffer(samples, signal, 1.0);
                    } else {
                        capture.buses.push((plan.name.clone(), signal.to_vec()));
                    }
                }
            }
            if let Some(target) = target {
                sum_buffer(target, signal, 1.0);
            }
        }
    }
}
