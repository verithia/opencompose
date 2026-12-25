//! Backward input requirements for a disposable offline mix.

use super::*;
use std::ops::Range;

/// All windows are absolute frames on the graph's uncompensated render clock.
/// An empty input window needs no PCM. The master still runs through `end`.
#[derive(Debug)]
pub(crate) struct AuditionPlan {
    pub start: u64,
    pub end: u64,
    pub tracks: Vec<Range<u64>>,
    pub buses: Vec<Range<u64>>,
    active_buses: Vec<bool>,
    bus_effects: Vec<Vec<Range<u64>>>,
    master_effects: Vec<Range<u64>>,
}

impl AuditionPlan {
    /// Stop instrument output at the ordinary offline source horizon.
    /// Bus and master feedback, alignment and lookahead drain independently.
    pub(crate) fn limit_sources(&mut self, horizon: u64) -> u64 {
        let frames = self.end.min(horizon);
        for input in &mut self.tracks {
            input.end = input.end.min(frames);
            input.start = input.start.min(input.end);
        }
        frames
    }
}

#[derive(Clone, Copy)]
enum Node {
    Master,
    Bus(usize),
    Track(usize),
}

struct Inputs<'a> {
    graph: &'a AudioGraph,
    tracks: HashMap<&'a str, usize>,
    buses: HashMap<&'a str, usize>,
    controls: HashMap<&'a str, usize>,
    track_order: Vec<usize>,
    track_output: Vec<Demand>,
    bus_output: Vec<Demand>,
}

/// Deadlines for the first tap, the complete echo train, and the full input
/// including detector warm-up. Keep them separate at every fan-in.
#[derive(Clone, Debug, Default)]
struct Demand {
    direct_start: u64,
    signal_start: u64,
    frames: Range<u64>,
}

impl Demand {
    fn audible(frames: Range<u64>) -> Self {
        Self {
            direct_start: frames.start,
            signal_start: frames.start,
            frames,
        }
    }

    fn add_history(&mut self, signal: u64, feedback: u64, gain: u64) {
        // A delay shifts every deadline. Echoes add on the signal path.
        // An envelope can settle while a feedback loop fills in either
        // direction. Its deadline is the first tap, not the last repeat.
        self.direct_start = self.direct_start.saturating_sub(signal);
        self.signal_start = self
            .signal_start
            .saturating_sub(signal)
            .saturating_sub(feedback);
        self.frames.start = self
            .frames
            .start
            .saturating_sub(signal)
            .min(self.signal_start)
            .min(self.direct_start.saturating_sub(gain));
    }

    fn before_delay(&self, frames: u32) -> Self {
        let delay = u64::from(frames);
        Self {
            direct_start: self.direct_start.saturating_sub(delay),
            signal_start: self.signal_start.saturating_sub(delay),
            frames: self.frames.start.saturating_sub(delay)..self.frames.end.saturating_sub(delay),
        }
    }

    fn include(&mut self, other: Self) {
        if other.frames.is_empty() {
            return;
        }
        if self.frames.is_empty() {
            *self = other;
        } else {
            self.direct_start = self.direct_start.min(other.direct_start);
            self.signal_start = self.signal_start.min(other.signal_start);
            self.frames.start = self.frames.start.min(other.frames.start);
            self.frames.end = self.frames.end.max(other.frames.end);
        }
    }
}

impl AudioGraph {
    /// Plan a cold audition on a fresh graph with final source latencies.
    /// `start..end` addresses the latency-compensated master. An unbounded
    /// processor or unavailable dependency leaves this window to origin replay.
    pub(crate) fn audition_plan(&self, start: u64, end: u64) -> Option<AuditionPlan> {
        if start >= end
            || self.send_cursor != 0
            || self.spectrum.is_some()
            || self.live_controls.is_some()
            || self.preset_macros.is_some()
            || self.key_plan.order.len() != self.routing.len()
            || self.latency_signature != self.current_latency_signature()
        {
            return None;
        }
        // Offline mix output removes the master's insert latency. It retains
        // pre-master alignment on the public timeline.
        let latency = u64::from(self.master_chain.latency_samples());
        let raw_start = start.checked_add(latency)?;
        let raw_end = end.checked_add(latency)?;
        let scratch;
        let prepared = if let Some(prepared) = &self.prepared {
            prepared
        } else {
            scratch = PreparedGraph::new(self, 0).ok()?;
            &scratch
        };
        prepared
            .preflight(
                self,
                &vec![Vec::new(); self.routing.len()],
                &HashMap::new(),
                0,
            )
            .ok()?;
        let mut inputs = Inputs::new(self, prepared);
        let mut master_effects = Vec::new();
        let master = inputs.chain(
            Node::Master,
            &self.master_chain,
            &prepared.master_inputs,
            Demand::audible(raw_start..raw_end),
            Some(&mut master_effects),
        )?;

        // The renderer already orders returns and key producers before their
        // consumers. Walking that order backwards lets each output collect
        // every consumer's request before the insert chain is visited.
        let mut buses = vec![Demand::default(); prepared.buses.len()];
        let mut active_buses = vec![false; prepared.buses.len()];
        let mut bus_effects = vec![Vec::new(); prepared.buses.len()];
        for (index, bus) in prepared.buses.iter().enumerate().rev() {
            let node = self.bus_chains.get(&bus.name)?;
            if node.audible {
                for route in &bus.routes {
                    let downstream = if route.target == "master" {
                        &master
                    } else if let Some(&target) = inputs.buses.get(route.target.as_str()) {
                        if target <= index {
                            return None;
                        }
                        &buses[target]
                    } else {
                        continue;
                    };
                    let window =
                        before_delay(downstream, self.bus_route_delays.get(&route.delay_key));
                    inputs.bus_output[index].include(window);
                }
            }
            let output = inputs.bus_output[index].clone();
            active_buses[index] = !output.frames.is_empty();
            buses[index] = inputs.chain(
                Node::Bus(index),
                &node.chain,
                &bus.inputs,
                output,
                Some(&mut bus_effects[index]),
            )?;
        }

        let mut tracks = vec![Demand::default(); self.routing.len()];
        for (index, plan) in prepared.tracks.iter().enumerate() {
            let route = &self.routing[index];
            if route.mute || self.control_only.get(index) == Some(&true) {
                continue;
            }
            let mut post_fader = if plan.direct_to_master {
                before_delay(&master, self.direct_delays.get(index))
            } else {
                Demand::default()
            };
            for (send, (_, bus)) in plan.send_keys.iter().enumerate() {
                let Some(&target) = inputs.buses.get(bus.as_str()) else {
                    continue;
                };
                let window = before_delay(&buses[target], self.send_delays.get(&(index, send)));
                let destination = if route.sends[send].pre_fader {
                    &mut inputs.track_output[index]
                } else {
                    &mut post_fader
                };
                destination.include(window);
            }
            for (send, (_, bus)) in plan.aux_routes.iter().enumerate() {
                if let Some(&target) = inputs.buses.get(bus.as_str()) {
                    // Auxiliary outputs go straight from the source to a bus.
                    let window =
                        before_delay(&buses[target], self.aux_send_delays.get(&(index, send)));
                    tracks[index].include(window);
                }
            }
            if let Some(ride) = self.control_gains.get(index).and_then(Option::as_ref) {
                // A gain ride sees the pre-fader feed, including a track's own.
                inputs.control(ride.source, &post_fader, None)?;
            }
            inputs.track_output[index].include(post_fader);
        }

        for &index in self.key_plan.order.iter().rev() {
            let output = inputs.track_output[index].clone();
            let window = inputs.chain(
                Node::Track(index),
                &self.track_chains[index],
                &prepared.tracks[index].inputs,
                output,
                None,
            )?;
            tracks[index].include(window);
        }

        let mut plan = AuditionPlan {
            start: raw_start,
            end: raw_end,
            tracks: tracks.into_iter().map(|window| window.frames).collect(),
            buses: buses.into_iter().map(|window| window.frames).collect(),
            active_buses,
            bus_effects,
            master_effects,
        };
        plan.start = std::iter::once(&master.frames)
            .chain(&plan.buses)
            .chain(&plan.tracks)
            .chain(&plan.master_effects)
            .chain(plan.bus_effects.iter().flatten())
            .filter(|window| !window.is_empty())
            .fold(raw_start, |first, window| first.min(window.start));
        Some(plan)
    }

    /// Position fresh clocks at the start of the replay. Route delays and
    /// static mixer gains start in their freshly built state.
    pub(crate) fn seek_audition(&mut self, frame: u64) {
        if frame == 0 {
            return;
        }
        for chain in self
            .track_chains
            .iter_mut()
            .chain(self.bus_chains.values_mut().map(|bus| &mut bus.chain))
            .chain(std::iter::once(&mut self.master_chain))
        {
            for effect in &mut chain.effects {
                effect.seek_audition(frame);
            }
        }
        for control in &mut self.control_runtimes {
            control.seek_audition(frame);
        }
        self.send_cursor = frame;
    }

    /// Apply the bus gate and insert windows after preparing the render span.
    /// Route delay lines still run continuously for required buses.
    pub(crate) fn set_audition_bus_windows(&mut self, plan: &AuditionPlan) {
        if let Some(prepared) = &mut self.prepared {
            assert_eq!(prepared.buses.len(), plan.active_buses.len());
            prepared
                .silent_spill_buses
                .resize(plan.active_buses.len(), false);
            for (skip, active) in prepared
                .silent_spill_buses
                .iter_mut()
                .zip(&plan.active_buses)
            {
                *skip |= !active;
            }
            for (bus, windows) in prepared.buses.iter().zip(&plan.bus_effects) {
                if let Some(node) = self.bus_chains.get_mut(&bus.name) {
                    set_chain_windows(&mut node.chain, plan.start, windows);
                }
            }
            set_chain_windows(&mut self.master_chain, plan.start, &plan.master_effects);
        }
    }
}

impl<'a> Inputs<'a> {
    fn new(graph: &'a AudioGraph, prepared: &'a PreparedGraph) -> Self {
        let mut track_order = vec![0; graph.routing.len()];
        for (position, &track) in graph.key_plan.order.iter().enumerate() {
            track_order[track] = position;
        }
        Self {
            graph,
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
            track_order,
            track_output: vec![Demand::default(); graph.routing.len()],
            bus_output: vec![Demand::default(); prepared.buses.len()],
        }
    }

    fn chain(
        &mut self,
        owner: Node,
        chain: &EffectChain,
        signals: &[(Option<String>, Option<String>)],
        mut window: Demand,
        mut execution: Option<&mut Vec<Range<u64>>>,
    ) -> Option<Demand> {
        if let Some(execution) = execution.as_mut() {
            execution.resize(chain.effects.len(), 0..0);
        }
        for (index, (effect, (key, control))) in chain.effects.iter().zip(signals).enumerate().rev()
        {
            if window.frames.is_empty() {
                break;
            }
            if !chain.ramps.is_empty() {
                return None;
            }
            let control = control
                .as_deref()
                .and_then(|name| self.controls.get(name).copied());
            let key = if control.is_some() {
                // The DSP chain dispatches a resolved control ahead of a key.
                None
            } else {
                key.as_deref().and_then(|name| self.key(owner, name))
            };
            let (main_delay, key_delay) = effect.audition_sidechain_delays();
            if key.is_none() && main_delay != 0 {
                // A missing tap bypasses the delay in the processing wrapper.
                // Reject this mismatch with the PDC on a partially bound graph.
                return None;
            }
            let latency = effect.latency_samples().checked_sub(main_delay)?;
            // A lookahead detector can read all the way through the latest
            // output frame. Only exact alignment lines shift the upper bound.
            let history = effect.audition_history_parts()?;
            window.add_history(
                history.signal_frames.saturating_add(u64::from(latency)),
                history.feedback_frames,
                history.gain_frames,
            );
            let mut run = window.frames.clone();
            if let Some(key) = key {
                let used = window.before_delay(key_delay);
                if !used.frames.is_empty() {
                    run.start = run.start.min(used.frames.start);
                }
                match (owner, key) {
                    (Node::Track(consumer), Node::Track(source))
                        if self.track_order[source] >= self.track_order[consumer] =>
                    {
                        return None;
                    }
                    (Node::Bus(consumer), Node::Bus(source)) if source >= consumer => return None,
                    _ => {}
                }
                match key {
                    Node::Track(source) => self.track_output[source].include(used),
                    Node::Bus(source) => self.bus_output[source].include(used),
                    Node::Master => unreachable!("only tracks and buses publish key taps"),
                }
            }
            if let Some(control) = control {
                self.control(control, &window, Some(owner))?;
            }
            window = window.before_delay(main_delay);
            if !window.frames.is_empty() {
                run.start = run.start.min(window.frames.start);
            }
            if let Some(execution) = execution.as_mut() {
                execution[index] = run;
            }
        }
        Some(window)
    }

    fn key(&self, owner: Node, name: &str) -> Option<Node> {
        if let Some(&track) = self.tracks.get(name) {
            Some(Node::Track(track))
        } else if matches!(owner, Node::Track(_)) {
            None
        } else {
            self.buses.get(name).copied().map(Node::Bus)
        }
    }

    fn control(&mut self, index: usize, window: &Demand, owner: Option<Node>) -> Option<()> {
        if window.frames.is_empty() {
            return Some(());
        }
        let runtime = self.graph.control_runtimes.get(index)?;
        let source = runtime.source_track;
        if matches!(owner, Some(Node::Track(track)) if self.track_order[source] >= self.track_order[track])
        {
            return None;
        }
        let history = runtime.audition_history()?;
        // A mute silences the control follower's audio, whereas a key tap is
        // still pre-mute. The follower's LFO still runs over the silent feed.
        if !self.graph.routing[source].mute || matches!(owner, Some(Node::Track(_))) {
            // A track insert needs a full-size buffer at its feed's node to
            // advance the follower before the consumer, even when muted.
            let mut required = window.clone();
            required.add_history(history, 0, 0);
            self.track_output[source].include(required);
        }
        Some(())
    }
}

fn set_chain_windows(chain: &mut EffectChain, start: u64, windows: &[Range<u64>]) {
    if windows.is_empty() {
        return;
    }
    debug_assert_eq!(chain.effects.len(), windows.len());
    for (effect, window) in chain.effects.iter_mut().zip(windows) {
        if !window.is_empty() && window.start != start {
            effect.seek_audition(window.start);
        }
    }
    chain.audition = Some(effect_blocks::AuditionChain {
        cursor: start,
        windows: windows.to_vec(),
    });
}

fn before_delay(window: &Demand, line: Option<&StereoDelayCompensator>) -> Demand {
    window.before_delay(line.map_or(0, StereoDelayCompensator::delay_frames))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    const RATE: u32 = 48_000;

    #[test]
    fn feedback_taps_overlap_gain_settling_but_add_on_the_signal_path() {
        let mut demand = Demand::audible(1_000..2_000);
        demand.add_history(3, 0, 100);
        demand.add_history(5, 30, 0);
        assert_eq!(demand.frames, 892..2_000);
        assert_eq!(demand.signal_start, 962);
        demand.add_history(7, 80, 0);
        assert_eq!(demand.frames, 875..2_000);
        assert_eq!(demand.signal_start, 875);
        demand.add_history(2, 0, 120);
        assert_eq!(demand.frames, 863..2_000);
        assert_eq!(demand.direct_start, 983);
        assert_eq!(demand.signal_start, 873);
    }

    struct Probe {
        line: StereoDelayCompensator,
        history: Option<u64>,
        latency: u32,
        clock: Arc<AtomicU64>,
        frames: Arc<AtomicU64>,
    }

    impl Probe {
        fn new(history: Option<u32>, latency: u32) -> Self {
            Self {
                line: StereoDelayCompensator::new(latency + history.unwrap_or(0)),
                history: history.map(u64::from),
                latency,
                clock: Arc::default(),
                frames: Arc::default(),
            }
        }
    }

    impl AudioEffect for Probe {
        fn process(&mut self, buffer: &mut [f32], _: u32) {
            assert!(self.history.is_some(), "unreachable bus ran its insert");
            self.frames
                .fetch_add((buffer.len() / 2) as u64, Ordering::Relaxed);
            self.line.process(buffer);
        }

        fn process_with_sidechain(
            &mut self,
            buffer: &mut [f32],
            key: &[f32],
            rate: u32,
            _: Option<PluginTransport>,
        ) {
            for (sample, key) in buffer.iter_mut().zip(key) {
                *sample += *key * 0.25;
            }
            self.process(buffer, rate);
        }

        fn set_param(&mut self, _: &str, _: f64) {}
        fn get_param(&self, _: &str) -> Option<f64> {
            None
        }
        fn reset(&mut self) {
            self.line.reset();
        }
        fn name(&self) -> &str {
            "audition probe"
        }
        fn latency_samples(&self) -> u32 {
            self.latency
        }
        fn audition_history(&self) -> Option<u64> {
            self.history
        }
        fn seek_audition(&mut self, frame: u64) {
            self.clock.store(frame, Ordering::Relaxed);
        }
    }

    fn routing_graph() -> AudioGraph {
        let mut project = oc_dsl::parse(
            r#"@project
@track direct | instrument: keys/piano
  mix: | send(color: 25%)
@track group | instrument: keys/piano
  mix: | output: space
@track key | instrument: keys/piano
@bus color
  routes: [space, master]
@bus space
  routes: [master]
@bus off
  routes: [master]
"#,
        )
        .unwrap();
        project.tracks[2].mix.mute = true;
        let mut graph =
            AudioGraph::try_from_project_with_source_latencies(&project, RATE, &[0, 20, 0])
                .unwrap();
        for (track, history) in graph.track_chains.iter_mut().zip([7, 2, 11]) {
            track.effects.push(Box::new(Probe::new(Some(history), 0)));
        }
        graph
            .bus_chains
            .get_mut("color")
            .unwrap()
            .chain
            .effects
            .push(Box::new(Probe::new(Some(13), 5)));
        graph
            .bus_chains
            .get_mut("space")
            .unwrap()
            .chain
            .effects
            .push(Box::new(SidechainEffect::new(
                Box::new(Probe::new(Some(17), 0)),
                "key".into(),
            )));
        graph.bus_chains.get_mut("off").unwrap().audible = false;
        graph
            .master_chain
            .effects
            .push(Box::new(Probe::new(Some(3), 9)));
        graph.prepare(0).unwrap();
        graph
    }

    #[test]
    fn reverse_windows_cover_direct_main_send_bus_fanout_and_muted_key() {
        let mut cold = routing_graph();
        cold.bus_chains
            .get_mut("off")
            .unwrap()
            .chain
            .effects
            .push(Box::new(Probe::new(None, 0)));
        cold.prepare(0).unwrap();
        let plan = cold.audition_plan(100, 140).unwrap();
        assert_eq!(cold.pre_master_latency_samples(), 20);
        assert_eq!(plan.start, 40);
        assert_eq!(plan.end, 149);
        assert_eq!(plan.tracks, [40..134, 78..149, 49..129]);
        let buses: HashMap<_, _> = cold
            .bus_names()
            .iter()
            .map(String::as_str)
            .zip(&plan.buses)
            .collect();
        assert_eq!(buses["color"], &(47..134));
        assert_eq!(buses["space"], &(80..149));
        assert!(buses["off"].is_empty());

        let frames = plan.end as usize;
        let mut full: Vec<Vec<f32>> = (0..3)
            .map(|track| {
                (0..frames * 2)
                    .map(|sample| ((sample * (track + 1)) % 11) as f32 / 16.0)
                    .collect()
            })
            .collect();
        let mut sliced: Vec<_> = full
            .iter()
            .zip(&plan.tracks)
            .map(|(samples, needed)| {
                (plan.start * 2..plan.end * 2)
                    .map(|sample| {
                        if needed.contains(&(sample / 2)) {
                            samples[sample as usize]
                        } else {
                            0.0
                        }
                    })
                    .collect()
            })
            .collect();
        let span = (plan.end - plan.start) as usize;
        cold.prepare(span).unwrap();
        cold.seek_audition(plan.start);
        cold.set_audition_bus_windows(&plan);
        let full_pcm = routing_graph().mix(&mut full);
        let cold_pcm = cold.mix(&mut sliced);
        assert_eq!(
            cold_pcm[(109 - plan.start as usize) * 2..],
            full_pcm[109 * 2..]
        );
    }

    #[test]
    fn keyed_alignment_and_wrapped_clocks_are_applied_on_the_correct_input() {
        let project = oc_dsl::parse(
            r#"@project
@track source | instrument: keys/piano
@track key | instrument: keys/piano
"#,
        )
        .unwrap();
        let mut graph =
            AudioGraph::try_from_project_with_source_latencies(&project, RATE, &[0, 42]).unwrap();
        graph.routing[1].mute = true;
        let probe = Probe::new(Some(7), 5);
        let clock = Arc::clone(&probe.clock);
        graph.track_chains[0]
            .effects
            .push(Box::new(SidechainEffect::new(
                Box::new(probe),
                "key".into(),
            )));
        let probe = Probe::new(Some(0), 0);
        let control_clock = Arc::clone(&probe.clock);
        graph.master_chain.effects.push(Box::new(ControlEffect::new(
            Box::new(probe),
            "unbound".into(),
        )));
        graph.prepare(128).unwrap();
        let plan = graph.audition_plan(100, 125).unwrap();
        assert_eq!(plan.tracks, [46..83, 88..125]);
        assert_eq!(plan.start, 46);
        graph.seek_audition(plan.start);
        assert_eq!(clock.load(Ordering::Relaxed), 46);
        assert_eq!(control_clock.load(Ordering::Relaxed), 46);
        assert_eq!(graph.send_cursor, 46);
    }

    #[test]
    fn cascaded_gain_detectors_settle_together_while_delay_taps_and_pdc_add() {
        let project = oc_dsl::parse(
            r#"@project
@track dry | instrument: keys/piano
@track wet | instrument: keys/piano
  mix: | output: space
@bus space
  effects:
    - compression: threshold=-18dB, ratio=4:1, release=180ms, lookahead=3ms
@master
  effects:
    - limiter: ceiling=-1dB, release=100ms, lookahead=8ms, true_peak=true
"#,
        )
        .unwrap();
        let mut graph =
            AudioGraph::try_from_project_with_source_latencies(&project, RATE, &[]).unwrap();
        let bus = graph.bus_chains.get_mut("space").unwrap();
        let compressor = bus.chain.effects[0].audition_history_parts().unwrap();
        bus.chain
            .effects
            .insert(0, Box::new(Probe::new(Some(30), 11)));
        let limiter = graph.master_chain.effects[0]
            .audition_history_parts()
            .unwrap();
        graph
            .master_chain
            .effects
            .push(Box::new(Probe::new(Some(13), 7)));
        graph.prepare(0).unwrap();
        assert!(limiter.gain_frames > 0 && compressor.gain_frames > 0);
        assert!(limiter.signal_frames > 0 && compressor.signal_frames > 0);

        let start = u64::from(RATE) * 60;
        let end = start + 100;
        let master_latency = u64::from(graph.master_chain.latency_samples());
        let bus_latency = u64::from(graph.pre_master_latency_samples());
        let master_signal = start - 13 - limiter.signal_frames;
        let master_input = master_signal - limiter.gain_frames;
        let bus_signal = master_signal - 30 - compressor.signal_frames - bus_latency;
        let bus_input = bus_signal - limiter.gain_frames.max(compressor.gain_frames);
        let plan = graph.audition_plan(start, end).unwrap();
        assert!(bus_latency > 11 && master_latency > 7);
        assert_eq!(plan.end, end + master_latency);
        assert_eq!(plan.start, bus_input);
        assert_eq!(plan.buses.len(), 1);
        assert_eq!(plan.buses[0], bus_input..plan.end);
        assert_eq!(
            plan.tracks,
            [
                master_input - bus_latency..plan.end - bus_latency,
                bus_input..plan.end,
            ]
        );
        let additive_start = bus_signal - limiter.gain_frames - compressor.gain_frames;
        assert!(plan.start > additive_start);
    }

    #[cfg(feature = "plugin-host")]
    #[test]
    fn diagonal_master_skips_unused_preroll_and_keeps_tails_through_silence() {
        let project = oc_dsl::parse(
            "@project\n@track pulse | instrument: keys/piano\n  mix: | output: wet\n@bus wet\n",
        )
        .unwrap();
        let build = || {
            let mut graph = AudioGraph::from_project(&project, RATE);
            graph
                .bus_chains
                .get_mut("wet")
                .unwrap()
                .chain
                .effects
                .push(Box::new(Probe::new(Some(17), 0)));
            graph
                .master_chain
                .effects
                .push(Box::new(Probe::new(Some(11), 2)));
            let last = Probe::new(Some(7), 3);
            let clock = Arc::clone(&last.clock);
            let frames = Arc::clone(&last.frames);
            graph.master_chain.effects.push(Box::new(last));
            graph.set_block_sources(Some(&[]));
            graph.prepare(19).unwrap();
            (graph, clock, frames)
        };
        let (mut reference, _, _) = build();
        let (mut cold, clock, rendered_frames) = build();
        let plan = cold.audition_plan(100, 144).unwrap();
        assert_eq!(plan.start, 65);
        assert_eq!(plan.master_effects, [82..149, 95..149]);
        cold.seek_audition(plan.start);
        cold.set_audition_bus_windows(&plan);
        assert_eq!(clock.load(Ordering::Relaxed), 95);
        let mut pool = crate::block_workers::BlockWorkers::offline(2, "audition-master").unwrap();
        let mut batch = cold.offline_master_batch().unwrap();
        let mut expected = Vec::new();
        let mut actual = Vec::new();
        for (graph, output, start) in [
            (&mut reference, &mut expected, 0),
            (&mut cold, &mut actual, plan.start),
        ] {
            for cursor in (start..plan.end).step_by(19) {
                let end = plan.end.min(cursor + 19);
                let pcm = (cursor..end)
                    .flat_map(|frame| if frame == 67 { [0.7, -0.7] } else { [0.0; 2] })
                    .collect::<Vec<_>>();
                let samples = pcm.len();
                let transport = PluginTransport::new(cursor, RATE, 120.0);
                let mut tracks = [pcm];
                if start == 0 {
                    output.extend_from_slice(graph.mix_processed_block(
                        &mut tracks,
                        samples,
                        Some(&transport),
                        None,
                        &HashMap::new(),
                        None,
                    ));
                } else {
                    assert!(
                        graph
                            .append_post_insert_mix(
                                &mut tracks,
                                &transport,
                                samples,
                                &mut pool,
                                output,
                                Some(&mut batch),
                            )
                            .unwrap()
                    );
                }
            }
            if start != 0 {
                batch.finish(graph, output, &mut pool, None).unwrap();
            }
        }
        assert_eq!(rendered_frames.load(Ordering::Relaxed), 54);
        assert_eq!(
            actual[(105 - plan.start as usize) * 2..],
            expected[105 * 2..]
        );
        assert_eq!(expected[107 * 2..107 * 2 + 2], [0.7, -0.7]);
    }

    #[test]
    fn control_gain_reads_its_feed_through_an_unrouted_track() {
        let project = oc_dsl::parse(
            r#"@project
@control_source env | from: track(key), attack: 1ms, release: 3ms
@track program | instrument: keys/piano
  mix: | control(env: -12dB)
@track key | instrument: keys/piano
  mix: | output: off
@bus off
  routes: [master]
"#,
        )
        .unwrap();
        let mut graph =
            AudioGraph::try_from_project_with_source_latencies(&project, 1_000, &[]).unwrap();
        graph.bus_chains.get_mut("off").unwrap().audible = false;
        graph.track_chains[1]
            .effects
            .push(Box::new(Probe::new(Some(6), 0)));
        graph.prepare(0).unwrap();
        let plan = graph.audition_plan(1_000, 1_050).unwrap();
        assert_eq!(plan.tracks, [1_000..1_050, 911..1_050]);
        assert_eq!(plan.start, 911);
        assert!(plan.buses[0].is_empty());
    }

    #[test]
    fn origin_fallback_covers_unbounded_active_effects_and_invalid_windows() {
        let mut graph = routing_graph();
        assert!(graph.audition_plan(10, 10).is_none());
        assert!(graph.audition_plan(u64::MAX - 1, u64::MAX).is_none());
        graph
            .master_chain
            .effects
            .push(Box::new(Probe::new(None, 0)));
        graph.prepare(0).unwrap();
        assert!(graph.audition_plan(100, 150).is_none());
    }
}
