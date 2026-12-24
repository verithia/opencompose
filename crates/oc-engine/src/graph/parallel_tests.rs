//! Streaming blocks on block workers against the serial prepared block.

use super::*;
use std::fmt::Write as _;

const RATE: u32 = 48_000;
const MAX_FRAMES: usize = 4096;

/// Deterministic generator so a failing layout can be rebuilt from its seed.
struct Lcg(u64);

impl Lcg {
    fn next(&mut self) -> u64 {
        self.0 = self
            .0
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        self.0 >> 33
    }

    fn below(&mut self, bound: u64) -> u64 {
        self.next() % bound
    }
}

/// A delay that reports its latency, so routes need compensation lines.
struct Latent {
    line: StereoDelayCompensator,
    frames: u32,
}

impl AudioEffect for Latent {
    fn process(&mut self, buffer: &mut [f32], _: u32) {
        self.line.process(buffer);
    }
    fn latency_samples(&self) -> u32 {
        self.frames
    }
    fn set_param(&mut self, _: &str, _: f64) {}
    fn get_param(&self, _: &str) -> Option<f64> {
        None
    }
    fn reset(&mut self) {
        self.line = StereoDelayCompensator::new(self.frames);
    }
    fn name(&self) -> &str {
        "Test latency"
    }
}

/// A random routing graph: tracks into buses, buses into later buses and the
/// master, some buses keyed by earlier buses, some tracks keyed by tracks.
fn layout(seed: u64) -> (Project, Vec<(String, u32)>) {
    let mut rng = Lcg(seed);
    let buses = 6 + rng.below(14) as usize;
    let tracks = 3 + rng.below(5) as usize;
    let mut text = String::from("@project\n  tempo: 128\n    @2:1+3/16q 97\n");
    for track in 0..tracks {
        let target = rng.below(buses as u64);
        writeln!(text, "@track t{track} | instrument: audio/clip").unwrap();
        text.push_str("  effects:\n");
        writeln!(
            text,
            "    - gain: factor={}",
            0.4 + rng.below(50) as f64 / 100.0
        )
        .unwrap();
        if track > 0 && rng.below(3) == 0 {
            writeln!(
                text,
                "    - compression: threshold=-30dB, ratio=4:1, attack=1ms, release=30ms, sidechain=t{}",
                rng.below(track as u64)
            )
            .unwrap();
        }
        if rng.below(2) == 0 {
            let send = rng.below(buses as u64);
            writeln!(text, "  mix: | output: b{target}, send(b{send}: 35%)").unwrap();
        } else {
            writeln!(text, "  mix: | output: b{target}").unwrap();
        }
    }
    let mut latent = Vec::new();
    for bus in 0..buses {
        let mut routes = Vec::new();
        for later in bus + 1..buses {
            if rng.below(4) == 0 {
                routes.push(format!("b{later}"));
            }
        }
        if routes.is_empty() || rng.below(3) == 0 {
            routes.push("master".into());
        }
        writeln!(text, "@bus b{bus}\n  routes: [{}]", routes.join(", ")).unwrap();
        text.push_str("  effects:\n");
        writeln!(
            text,
            "    - gain: factor={}",
            0.5 + rng.below(40) as f64 / 100.0
        )
        .unwrap();
        if bus > 0 && rng.below(3) == 0 {
            writeln!(
                text,
                "    - compression: threshold=-26dB, ratio=3:1, attack=2ms, release=40ms, sidechain=b{}",
                rng.below(bus as u64)
            )
            .unwrap();
        }
        if rng.below(3) == 0 {
            latent.push((format!("b{bus}"), 1 + rng.below(90) as u32));
        }
    }
    (
        oc_dsl::parse(&text).expect("generated layout parses"),
        latent,
    )
}

fn prepared_graph(project: &Project, latent: &[(String, u32)]) -> AudioGraph {
    let mut graph = AudioGraph::from_project(project, RATE);
    for (bus, frames) in latent {
        graph
            .bus_chains
            .get_mut(bus)
            .expect("generated bus")
            .chain
            .effects
            .push(Box::new(Latent {
                line: StereoDelayCompensator::new(*frames),
                frames: *frames,
            }));
    }
    graph.invalidate_latency_plan();
    graph.prepare(MAX_FRAMES).expect("prepared");
    graph
}

fn tracks(count: usize, start: u64, frames: usize, seed: u64) -> Vec<Vec<f32>> {
    (0..count)
        .map(|track| {
            (0..frames * 2)
                .map(|sample| {
                    let time = (start * 2 + sample as u64) as f32;
                    let rate = 0.011 + (seed % 7) as f32 * 0.003 + track as f32 * 0.0017;
                    (time * rate).sin() * 0.3
                })
                .collect()
        })
        .collect()
}

#[test]
fn worker_blocks_match_the_serial_block_bit_for_bit_on_random_layouts() {
    let mut workers = BlockWorkers::new(4, "ocp-test-block", || {}).expect("workers");
    for seed in 1..=24u64 {
        let (project, latent) = layout(seed);
        let mut serial = prepared_graph(&project, &latent);
        let mut parallel = prepared_graph(&project, &latent);
        let shape = parallel.parallel_shape();
        assert_eq!(shape.scheduled_buses, project.buses.len(), "seed {seed}");
        let clock = Arc::new(oc_dsl::timing::ProjectClock::new(&project.properties).unwrap());
        let transport = PluginTransport::new(0, RATE, 128.0).with_clock(clock);
        let mut cursor = 0u64;
        for (block, frames) in [1024, 4096, 37, 4096, 4096, 1, 4096]
            .into_iter()
            .enumerate()
        {
            // Silence a bus mid-stream so its return drops out and comes back.
            let toggled = format!("b{}", seed as usize % project.buses.len());
            let audible = block != 3;
            serial.bus_chains.get_mut(&toggled).unwrap().audible = audible;
            parallel.bus_chains.get_mut(&toggled).unwrap().audible = audible;
            let input = tracks(project.tracks.len(), cursor, frames, seed);
            let at = transport.at_sample(cursor);
            let aux = HashMap::new();
            let mut expected = vec![0.0; frames * 2];
            let mut serial_input = input.clone();
            serial
                .process_prepared(PreparedGraphBlock {
                    tracks: &mut serial_input,
                    transport: Some(&at),
                    aux: &aux,
                    output: &mut expected,
                })
                .unwrap();
            let mut actual = vec![f32::NAN; frames * 2];
            let mut parallel_input = input;
            let mut result = Ok(());
            // The render thread takes jobs too, so this also covers the
            // buses it runs, besides ranking, tables and the master gather.
            let operations = crate::test_alloc::operations(|| {
                result = parallel.process_prepared_with_workers(
                    PreparedGraphBlock {
                        tracks: &mut parallel_input,
                        transport: Some(&at),
                        aux: &aux,
                        output: &mut actual,
                    },
                    &mut workers,
                );
            });
            result.unwrap();
            assert_eq!(operations, 0, "seed {seed} block {block}");
            assert!(expected.iter().any(|sample| *sample != 0.0), "seed {seed}");
            let same = expected
                .iter()
                .zip(&actual)
                .all(|(a, b)| a.to_bits() == b.to_bits());
            assert!(same, "seed {seed} block {block}");
            assert_eq!(serial_input, parallel_input, "seed {seed} block {block}");
            cursor += frames as u64;
        }
    }
}

#[test]
fn buses_are_ranked_by_the_costliest_path_to_the_master() {
    let project = oc_dsl::parse(
        "@project\n@track t | instrument: audio/clip\n  mix: | output: head\n@bus head\n  routes: [tail]\n@bus wide\n  routes: [master]\n@bus tail\n  routes: [master]\n",
    )
    .unwrap();
    let mut graph = AudioGraph::from_project(&project, RATE);
    graph.prepare(MAX_FRAMES).unwrap();
    let prepared = graph.prepared.as_mut().unwrap();
    let names: Vec<String> = prepared.buses.iter().map(|bus| bus.name.clone()).collect();
    let plan = prepared
        .parallel
        .as_mut()
        .and_then(|plan| plan.buses.as_mut())
        .expect("scheduled buses");
    let index = |name: &str| names.iter().position(|bus| bus == name).unwrap();
    // `wide` alone outweighs `head`, but `head` starts the heavier chain.
    for (name, cost) in [("head", 10), ("wide", 500), ("tail", 900)] {
        plan.queue.cost[index(name)].store(cost, Ordering::Relaxed);
    }
    plan.reset_queue(|_| false);
    let order: Vec<&str> = plan.order.iter().map(|&bus| names[bus].as_str()).collect();
    assert_eq!(order, ["head", "tail", "wide"]);
    assert_eq!(plan.rank[index("head")], 910);
}

/// A bus device that fails on the audio thread.
struct Panicking;

impl AudioEffect for Panicking {
    fn process(&mut self, _: &mut [f32], _: u32) {
        panic!("device failure");
    }
    fn set_param(&mut self, _: &str, _: f64) {}
    fn get_param(&self, _: &str) -> Option<f64> {
        None
    }
    fn reset(&mut self) {}
    fn name(&self) -> &str {
        "Test panic"
    }
}

#[test]
fn a_panicking_bus_unwinds_the_block_without_stranding_workers() {
    let mut workers = BlockWorkers::new(4, "ocp-test-block", || {}).expect("workers");
    let (project, latent) = layout(7);
    let mut failing = AudioGraph::from_project(&project, RATE);
    failing
        .bus_chains
        .get_mut("b0")
        .unwrap()
        .chain
        .effects
        .push(Box::new(Panicking));
    failing.prepare(MAX_FRAMES).unwrap();
    let frames = 512;
    let mut input = tracks(project.tracks.len(), 0, frames, 7);
    let mut output = vec![0.0; frames * 2];
    let aux = HashMap::new();
    let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        failing.process_prepared_with_workers(
            PreparedGraphBlock {
                tracks: &mut input,
                transport: None,
                aux: &aux,
                output: &mut output,
            },
            &mut workers,
        )
    }));
    assert!(outcome.is_err(), "the failure reaches the render thread");

    // The same workers still render a healthy graph exactly.
    let mut serial = prepared_graph(&project, &latent);
    let mut parallel = prepared_graph(&project, &latent);
    let input = tracks(project.tracks.len(), 0, frames, 7);
    let mut expected = vec![0.0; frames * 2];
    serial
        .process_prepared(PreparedGraphBlock {
            tracks: &mut input.clone(),
            transport: None,
            aux: &aux,
            output: &mut expected,
        })
        .unwrap();
    let mut actual = vec![0.0; frames * 2];
    parallel
        .process_prepared_with_workers(
            PreparedGraphBlock {
                tracks: &mut input.clone(),
                transport: None,
                aux: &aux,
                output: &mut actual,
            },
            &mut workers,
        )
        .unwrap();
    assert_eq!(expected, actual);
}

/// A layout whose tracks read no keys, so its sources join the schedule:
/// pre- and post-fader sends, direct tracks, polarity, buses keyed by tracks
/// and by earlier buses, and auxiliary sends.
fn flow_layout(seed: u64) -> (Project, Vec<(String, u32)>) {
    let mut rng = Lcg(seed);
    let buses = 2 + rng.below(12) as usize;
    let tracks = 3 + rng.below(8) as usize;
    let mut text = String::from("@project\n  tempo: 120\n");
    for track in 0..tracks {
        writeln!(text, "@track t{track} | instrument: audio/clip").unwrap();
        text.push_str("  effects:\n");
        writeln!(
            text,
            "    - gain: factor={}",
            0.4 + rng.below(50) as f64 / 100.0
        )
        .unwrap();
        let mut mix = Vec::new();
        if rng.below(4) != 0 {
            mix.push(format!("output: b{}", rng.below(buses as u64)));
        }
        for _ in 0..rng.below(3) {
            let bus = rng.below(buses as u64);
            let level = 10 + rng.below(80);
            if rng.below(2) == 0 {
                mix.push(format!("send(b{bus}: {{level: {level}%, tap: pre}})"));
            } else {
                mix.push(format!("send(b{bus}: {level}%)"));
            }
        }
        if rng.below(4) == 0 {
            mix.push("polarity: invert".into());
        }
        mix.push(format!(
            "vol: -{}dB, pan: {}",
            rng.below(12),
            rng.below(21) as f64 / 10.0 - 1.0
        ));
        writeln!(text, "  mix: | {}", mix.join(", ")).unwrap();
    }
    let mut latent = Vec::new();
    for bus in 0..buses {
        let mut routes = Vec::new();
        for later in bus + 1..buses {
            if rng.below(4) == 0 {
                routes.push(format!("b{later}"));
            }
        }
        if routes.is_empty() || rng.below(3) == 0 {
            routes.push("master".into());
        }
        writeln!(text, "@bus b{bus}\n  routes: [{}]", routes.join(", ")).unwrap();
        text.push_str("  effects:\n");
        writeln!(
            text,
            "    - gain: factor={}",
            0.5 + rng.below(40) as f64 / 100.0
        )
        .unwrap();
        if rng.below(3) == 0 {
            let key = if bus > 0 && rng.below(2) == 0 {
                format!("b{}", rng.below(bus as u64))
            } else {
                format!("t{}", rng.below(tracks as u64))
            };
            writeln!(
                text,
                "    - compression: threshold=-26dB, ratio=3:1, attack=2ms, release=40ms, sidechain={key}"
            )
            .unwrap();
        }
        if rng.below(3) == 0 {
            latent.push((format!("b{bus}"), 1 + rng.below(90) as u32));
        }
    }
    (
        oc_dsl::parse(&text).expect("generated layout parses"),
        latent,
    )
}

/// Test sources: each renders a tone into its own buffer; a track's
/// auxiliary output is half the sum of its sources.
struct ToneSources {
    tracks: Vec<usize>,
    rendered: Vec<std::cell::UnsafeCell<Vec<f32>>>,
    aux: Vec<std::cell::UnsafeCell<Vec<f32>>>,
    start: u64,
    frames: usize,
}

// SAFETY: every cell is touched by the one job the `BlockSources` contract
// gives it, or only read after that job.
unsafe impl Sync for ToneSources {}

impl ToneSources {
    fn new(tracks: Vec<usize>, track_count: usize) -> Self {
        let buffer = || std::cell::UnsafeCell::new(Vec::with_capacity(MAX_FRAMES * 2));
        Self {
            rendered: tracks.iter().map(|_| buffer()).collect(),
            aux: (0..track_count).map(|_| buffer()).collect(),
            tracks,
            start: 0,
            frames: 0,
        }
    }

    fn tone(&self, source: usize, out: &mut Vec<f32>) {
        out.clear();
        out.extend((0..self.frames * 2).map(|sample| {
            let time = (self.start * 2 + sample as u64) as f32;
            let side = if sample % 2 == 0 { 1.0 } else { 0.8 };
            (time * (0.007 + source as f32 * 0.0013)).sin() * 0.25 * side
        }));
    }

    /// The serial reference: every source summed into its track in source
    /// order, and the auxiliary map.
    fn mix_serially(&self, tracks: &mut [Vec<f32>]) -> HashMap<(usize, usize), Vec<f32>> {
        let mut aux: HashMap<(usize, usize), Vec<f32>> = HashMap::new();
        let mut tone = Vec::new();
        for track in 0..tracks.len() {
            aux.insert((track, 0), vec![0.0; self.frames * 2]);
        }
        for (source, &track) in self.tracks.iter().enumerate() {
            self.tone(source, &mut tone);
            for (out, sample) in tracks[track].iter_mut().zip(&tone) {
                *out += sample;
            }
            for (out, sample) in aux.get_mut(&(track, 0)).unwrap().iter_mut().zip(&tone) {
                *out += sample * 0.5;
            }
        }
        aux
    }
}

impl BlockSources for ToneSources {
    fn source_tracks(&self) -> &[usize] {
        &self.tracks
    }

    unsafe fn render(&self, source: usize) {
        // SAFETY: one job per source.
        self.tone(source, unsafe { &mut *self.rendered[source].get() });
    }

    unsafe fn mix_track(&self, track: usize, buffer: &mut [f32]) {
        // SAFETY: one job per track, after its sources.
        let aux = unsafe { &mut *self.aux[track].get() };
        aux.clear();
        aux.resize(self.frames * 2, 0.0);
        for (source, _) in self.tracks.iter().enumerate().filter(|(_, t)| **t == track) {
            // SAFETY: the source has rendered and nothing writes it now.
            let tone = unsafe { &*self.rendered[source].get() };
            for ((out, aux), sample) in buffer.iter_mut().zip(aux.iter_mut()).zip(tone) {
                *out += sample;
                *aux += sample * 0.5;
            }
        }
    }

    unsafe fn aux(&self, track: usize, pair: usize) -> Option<&[f32]> {
        // SAFETY: the track has mixed; readers only read.
        (pair == 0).then(|| unsafe { (*self.aux[track].get()).as_slice() })
    }
}

#[test]
fn sources_scheduled_with_tracks_and_buses_match_the_serial_block_bit_for_bit() {
    let mut workers = BlockWorkers::new(4, "ocp-test-block", || {}).expect("workers");
    let mut scheduled_layouts = 0;
    for seed in 1..=32u64 {
        let (project, latent) = flow_layout(seed);
        let track_count = project.tracks.len();
        let mut rng = Lcg(seed ^ 0x5eed);
        // Some tracks hear several sources, some none.
        let source_tracks: Vec<usize> = (0..track_count + rng.below(6) as usize)
            .map(|_| rng.below(track_count as u64) as usize)
            .collect();
        let build = || {
            let mut graph = AudioGraph::from_project(&project, RATE);
            for (track, route) in graph.routing.iter_mut().enumerate() {
                if (track + seed as usize).is_multiple_of(3) {
                    route.aux_sends.push(AuxSendRoute {
                        pair: 0,
                        bus: format!("b{}", (track + 1) % project.buses.len()),
                        amount: 0.6,
                        pan: -0.3,
                    });
                }
            }
            // Latent tracks give the other tracks' direct and send routes
            // compensation delays.
            for (track, chain) in graph.track_chains.iter_mut().enumerate() {
                if (track + seed as usize) % 4 == 1 {
                    let frames = 7 + track as u32 * 5;
                    chain.effects.push(Box::new(Latent {
                        line: StereoDelayCompensator::new(frames),
                        frames,
                    }));
                }
            }
            for (bus, frames) in &latent {
                graph
                    .bus_chains
                    .get_mut(bus)
                    .unwrap()
                    .chain
                    .effects
                    .push(Box::new(Latent {
                        line: StereoDelayCompensator::new(*frames),
                        frames: *frames,
                    }));
            }
            graph.invalidate_latency_plan();
            graph.prepare(MAX_FRAMES).expect("prepared");
            graph
        };
        let mut serial = build();
        let mut flow = build();
        flow.set_block_sources(Some(&source_tracks));
        let shape = flow.parallel_shape();
        assert_eq!(shape.scheduled_sources, source_tracks.len(), "seed {seed}");
        scheduled_layouts += 1;
        let mut sources = ToneSources::new(source_tracks.clone(), track_count);
        let mut cursor = 0u64;
        for (block, frames) in [1024, 4096, 37, 4096, 4096, 1, 4096]
            .into_iter()
            .enumerate()
        {
            // Mute a track mid-stream so its gate ramps out, sits silent
            // while its delay lines advance, and ramps back in.
            let muted = seed as usize % track_count;
            let mute = (2..=4).contains(&block);
            serial.routing[muted].mute = mute;
            flow.routing[muted].mute = mute;
            // Move every send level once, so the send ramps glide.
            if block == 3 {
                for graph in [&mut serial, &mut flow] {
                    for route in &mut graph.routing {
                        for send in &mut route.sends {
                            send.amount *= 0.5;
                        }
                    }
                }
            }
            sources.start = cursor;
            sources.frames = frames;
            let at = PluginTransport::new(cursor, RATE, 120.0);
            let mut serial_tracks = vec![vec![0.0; frames * 2]; track_count];
            let aux = sources.mix_serially(&mut serial_tracks);
            let mut expected = vec![0.0; frames * 2];
            serial
                .process_prepared(PreparedGraphBlock {
                    tracks: &mut serial_tracks,
                    transport: Some(&at),
                    aux: &aux,
                    output: &mut expected,
                })
                .unwrap();
            let mut flow_tracks = vec![vec![0.0; frames * 2]; track_count];
            let mut actual = vec![f32::NAN; frames * 2];
            let mut result = Ok(false);
            let operations = crate::test_alloc::operations(|| {
                result = flow.process_prepared_with_sources(
                    &mut flow_tracks,
                    Some(&at),
                    &mut actual,
                    &mut workers,
                    &sources,
                );
            });
            assert!(result.unwrap(), "seed {seed} block {block} is scheduled");
            assert_eq!(operations, 0, "seed {seed} block {block}");
            assert!(expected.iter().any(|sample| *sample != 0.0), "seed {seed}");
            let same = expected
                .iter()
                .zip(&actual)
                .all(|(a, b)| a.to_bits() == b.to_bits());
            assert!(same, "seed {seed} block {block}");
            assert_eq!(serial_tracks, flow_tracks, "seed {seed} block {block}");
            cursor += frames as u64;
        }
    }
    assert!(scheduled_layouts > 0);
}

#[test]
fn graphs_the_schedule_cannot_order_leave_their_sources_untouched() {
    let mut workers = BlockWorkers::new(4, "ocp-test-block", || {}).expect("workers");
    // A track keyed by another track runs in key order, outside the schedule.
    let project = oc_dsl::parse(
        "@project\n@track kick | instrument: audio/clip\n\
         @track bass | instrument: audio/clip\n  effects:\n    \
         - compression: threshold=-30dB, ratio=4:1, attack=1ms, release=30ms, sidechain=kick\n\
         @bus b0\n  routes: [master]\n@bus b1\n  routes: [master]\n",
    )
    .unwrap();
    let mut graph = AudioGraph::from_project(&project, RATE);
    graph.prepare(MAX_FRAMES).unwrap();
    graph.set_block_sources(Some(&[0, 1]));
    assert_eq!(graph.parallel_shape().scheduled_sources, 0);
    let mut sources = ToneSources::new(vec![0, 1], 2);
    sources.frames = 256;
    let mut tracks = vec![vec![0.0; 512]; 2];
    let mut output = vec![0.0; 512];
    let scheduled = graph
        .process_prepared_with_sources(&mut tracks, None, &mut output, &mut workers, &sources)
        .unwrap();
    assert!(!scheduled);
    assert!(sources.rendered.iter().all(|cell| {
        // SAFETY: no job is running.
        unsafe { (*cell.get()).is_empty() }
    }));
    assert!(tracks.iter().flatten().all(|sample| *sample == 0.0));
}

/// A project without tracks still runs its block: the master chain and
/// fader process the block's silence.
#[test]
fn a_project_without_tracks_schedules_an_empty_block() {
    let mut workers = BlockWorkers::new(4, "ocp-test-block", || {}).expect("workers");
    let project = oc_dsl::parse(
        "@project\n@bus b0\n  routes: [master]\n@master\n  effects:\n    - gain: factor=0.5\n",
    )
    .unwrap();
    let mut graph = AudioGraph::from_project(&project, RATE);
    graph.prepare(MAX_FRAMES).unwrap();
    graph.set_block_sources(Some(&[]));
    let sources = ToneSources::new(Vec::new(), 0);
    let mut output = vec![f32::NAN; 2048];
    let scheduled = graph
        .process_prepared_with_sources(&mut [], None, &mut output, &mut workers, &sources)
        .unwrap();
    assert!(scheduled);
    assert!(output.iter().all(|sample| *sample == 0.0));
}

/// A graph that is one chain keeps no worker busy beside the render thread,
/// so its blocks do not wake any: waking a parked worker can cost more than
/// the whole block, and a short exact-history seek then misses its deadline.
#[test]
fn a_single_chain_runs_on_the_render_thread_alone() {
    let chain = oc_dsl::parse(
        "@project\n@track lead | instrument: audio/clip\n  mix: | output: b0\n@bus b0\n  routes: [b1]\n@bus b1\n  routes: [master]\n",
    )
    .unwrap();
    let mut graph = AudioGraph::from_project(&chain, RATE);
    graph.prepare(MAX_FRAMES).unwrap();
    graph.set_block_sources(Some(&[0]));
    let width = |graph: &AudioGraph| {
        let parallel = graph.prepared.as_ref().unwrap().parallel.as_ref().unwrap();
        (
            parallel.buses.as_ref().unwrap().width,
            parallel.flow.as_ref().unwrap().width,
        )
    };
    assert_eq!(width(&graph), (1, 1));

    let (wide, _) = flow_layout(3);
    let mut graph = AudioGraph::from_project(&wide, RATE);
    graph.prepare(MAX_FRAMES).unwrap();
    graph.set_block_sources(Some(&(0..wide.tracks.len()).collect::<Vec<_>>()));
    assert!(width(&graph).1 >= wide.tracks.len());
}

#[test]
fn offline_track_jobs_mix_sparse_blocks_and_bus_tails_bit_for_bit() {
    // One track job writes a single impulse, with no extra source jobs.
    struct Impulse;
    impl BlockSources for Impulse {
        fn source_tracks(&self) -> &[usize] {
            &[]
        }

        unsafe fn render(&self, _: usize) {
            unreachable!()
        }

        unsafe fn mix_track(&self, _: usize, buffer: &mut [f32]) {
            if !buffer.is_empty() {
                buffer[..2].copy_from_slice(&[0.5, -0.2]);
            }
        }

        unsafe fn aux(&self, _: usize, _: usize) -> Option<&[f32]> {
            None
        }
    }

    let project = oc_dsl::parse(
        "@project\n@track a | instrument: audio/clip\n  mix: | output: room\n\
         @track b | instrument: audio/clip\n  mix: | output: hall\n\
         @bus room\n  routes: [hall]\n  effects:\n    - reverb: decay=0.6s, mix=35%\n\
         @bus hall\n  routes: [master]\n  effects:\n    - reverb: decay=0.8s, mix=40%\n",
    )
    .unwrap();
    let mut serial = AudioGraph::from_project(&project, RATE);
    let mut flow = AudioGraph::from_project(&project, RATE);
    let mut workers = BlockWorkers::offline(2, "offline-mix-test").unwrap();
    let mut tail = false;
    for block in 0..16 {
        let mut tracks = vec![Vec::new(); 2];
        let mut inputs = vec![vec![0.0; 2 * MAX_FRAMES]; 2];
        if block < 2 {
            tracks[block].resize(2 * MAX_FRAMES, 0.0);
            inputs[block][..2].copy_from_slice(&[0.5, -0.2]);
        }
        let at = PluginTransport::new((block * MAX_FRAMES) as u64, RATE, 120.0);
        let expected = serial.mix_processed(&mut inputs, Some(at.clone()));
        let mut actual = vec![f32::NAN; 2 * MAX_FRAMES];
        assert!(
            flow.process_offline_with_sources(
                &mut tracks,
                Some(&at),
                &mut actual,
                &mut workers,
                &Impulse
            )
            .unwrap()
        );
        assert!(
            actual
                .iter()
                .zip(&expected)
                .all(|(a, b)| a.to_bits() == b.to_bits()),
            "block {block}"
        );
        tail |= block > 1 && expected.iter().any(|&sample| sample != 0.0);
    }
    assert!(tail);
}

#[cfg(feature = "plugin-host")]
#[test]
fn scratch_spill_workers_skip_unfed_buses_but_keep_routed_descendants() {
    use std::sync::Arc;
    use std::sync::atomic::AtomicUsize;

    struct Count(Arc<AtomicUsize>);
    impl AudioEffect for Count {
        fn process(&mut self, _: &mut [f32], _: u32) {
            self.0.fetch_add(1, Ordering::Relaxed);
        }
        fn set_param(&mut self, _: &str, _: f64) {}
        fn get_param(&self, _: &str) -> Option<f64> {
            None
        }
        fn reset(&mut self) {}
        fn name(&self) -> &str {
            "Count"
        }
    }

    let project = oc_dsl::parse(
        "@project\n@track t | instrument: audio/clip\n  mix: | output: head\n@bus head\n  routes: [tail]\n@bus unused\n  routes: [tail]\n@bus tail\n  routes: [master]\n",
    )
    .unwrap();
    let mut workers = BlockWorkers::offline(4, "spill-reachability-test").unwrap();
    for (parallel, autonomous) in [(false, false), (true, false), (true, true)] {
        let mut graph = AudioGraph::from_project(&project, RATE);
        let unused = Arc::new(AtomicUsize::new(0));
        let tail = Arc::new(AtomicUsize::new(0));
        for (bus, count) in [("unused", &unused), ("tail", &tail)] {
            graph
                .bus_chains
                .get_mut(bus)
                .unwrap()
                .chain
                .effects
                .push(Box::new(Count(Arc::clone(count))));
        }
        graph.prepare(MAX_FRAMES).unwrap();
        // A bus with its own moving state stays scheduled even when
        // none of the prepared source spans feeds it.
        graph.skip_unfed_spill_buses(|index| index == 0, |name| autonomous && name == "unused");
        let mut reference = AudioGraph::from_project(&project, RATE);
        reference.prepare(MAX_FRAMES).unwrap();
        for amplitude in [0.0, 0.25, 0.0] {
            let expected = reference.mix_processed_block(
                &mut [vec![amplitude; 512]],
                512,
                None,
                None,
                &HashMap::new(),
                None,
            );
            let output = graph.mix_processed_block(
                &mut [if amplitude == 0.0 {
                    Vec::new()
                } else {
                    vec![amplitude; 512]
                }],
                512,
                None,
                None,
                &HashMap::new(),
                parallel.then_some(&mut workers),
            );
            assert!(
                output
                    .iter()
                    .map(|s| s.to_bits())
                    .eq(expected.iter().map(|s| s.to_bits()))
            );
            assert_eq!(output.iter().any(|&sample| sample != 0.0), amplitude != 0.0);
        }
        assert_eq!(unused.load(Ordering::Relaxed) > 0, autonomous);
        assert!(tail.load(Ordering::Relaxed) >= 3);
    }
}

#[cfg(feature = "plugin-host")]
#[test]
fn post_insert_jobs_follow_each_blocks_active_inputs_without_allocating() {
    const TRACKS: usize = 257;
    const SAMPLES: usize = 128;
    let mut score =
        String::from("@project\n@bus sum\n  routes: [master]\n@bus idle\n  routes: [sum]\n");
    for i in 0..TRACKS {
        writeln!(
            score,
            "@track lane{i} | instrument: audio/clip\n  mix: | output: sum"
        )
        .unwrap();
    }
    let project = oc_dsl::parse(&score).unwrap();
    let mut graph = AudioGraph::from_project(&project, RATE);
    let mut reference = AudioGraph::from_project(&project, RATE);
    let mut workers = BlockWorkers::offline(4, "sparse-mix").unwrap();
    graph.set_block_sources(Some(&[]));
    graph.prepare(SAMPLES / 2).unwrap();
    graph.skip_unfed_spill_buses(|_| true, |_| false);
    let mut output = Vec::with_capacity(SAMPLES);
    for (index, count) in [TRACKS, 1, 0, 65, 2, TRACKS].into_iter().enumerate() {
        let mut tracks = vec![Vec::new(); TRACKS];
        for track in tracks.iter_mut().rev().take(count) {
            track.resize(SAMPLES, 0.001);
        }
        let at = PluginTransport::new((index * SAMPLES / 2) as u64, RATE, 120.0);
        let expected = reference.mix_processed_block(
            &mut tracks.clone(),
            SAMPLES,
            Some(&at),
            None,
            &HashMap::new(),
            None,
        );
        output.clear();
        let operations = crate::test_alloc::operations(|| {
            assert!(
                graph
                    .append_post_insert_mix(
                        &mut tracks,
                        &at,
                        SAMPLES,
                        &mut workers,
                        &mut output,
                        None
                    )
                    .unwrap()
            );
        });
        assert_eq!(operations, 0);
        let plan = graph
            .prepared
            .as_ref()
            .unwrap()
            .parallel
            .as_ref()
            .unwrap()
            .flow
            .as_ref()
            .unwrap();
        // The reached return keeps running even with no current input.
        assert_eq!(plan.order.len(), count + 1);
        assert!(
            output
                .iter()
                .map(|v| v.to_bits())
                .eq(expected.iter().map(|v| v.to_bits()))
        );
    }
}

#[cfg(feature = "plugin-host")]
#[test]
fn offline_master_diagonals_preserve_state_across_batches_and_partial_blocks() {
    let score = oc_dsl::parse(
        "@project\n@track lane | instrument: audio/clip\n@master\n  vol: -3dB\n  effects:\n    - compression: threshold=-16dB, ratio=4:1\n    - multiband: phase_mode=linear, band_count=four_bands\n    - limiter: ceiling=-2dB, lookahead=5ms",
    ).unwrap();
    let mut graph = AudioGraph::from_project(&score, RATE);
    let mut reference = AudioGraph::from_project(&score, RATE);
    let mut pool = BlockWorkers::offline(3, "master-batch").unwrap();
    graph.set_block_sources(Some(&[]));
    graph.prepare(512).unwrap();
    reference.prepare(512).unwrap();
    let mut batch = graph.offline_master_batch().unwrap();
    let mut pcm = Vec::new();
    let mut expected = Vec::new();
    let mut rng = Lcg(4123);
    let mut batches = 0;
    for block in 0..70 {
        let frames = if block == 69 { 17 } else { 512 };
        let at = PluginTransport::new((block * 512) as u64, RATE, 120.);
        let mut tracks = [(0..2 * frames)
            .map(|_| (rng.below(1024) as f32 - 512.) / 640.)
            .collect::<Vec<_>>()];
        expected.extend_from_slice(reference.mix_processed_block(
            &mut tracks.clone(),
            frames * 2,
            Some(&at),
            None,
            &HashMap::new(),
            None,
        ));
        assert!(
            graph
                .append_post_insert_mix(
                    &mut tracks,
                    &at,
                    frames * 2,
                    &mut pool,
                    &mut pcm,
                    Some(&mut batch)
                )
                .unwrap()
        );
        if batch.full() || block == 69 {
            batch.finish(&mut graph, &mut pcm, &mut pool, None).unwrap();
            batches += 1;
            assert_eq!(pcm.len(), expected.len());
            assert!(
                pcm.iter()
                    .zip(&expected)
                    .all(|(x, y)| x.to_bits() == y.to_bits())
            );
        }
    }
    assert_eq!(batches, 2);
    assert!(pcm.iter().any(|x| x.abs() > 0.01));
    let cancel = crate::render_cancel::CancelToken::new();
    cancel.cancel();
    let at = PluginTransport::new((pcm.len() / 2) as u64, RATE, 120.);
    let mut tracks = [vec![0.; 128]];
    assert!(
        graph
            .append_post_insert_mix(&mut tracks, &at, 128, &mut pool, &mut pcm, Some(&mut batch))
            .unwrap()
    );
    assert_eq!(
        batch
            .finish(&mut graph, &mut pcm, &mut pool, Some(&cancel))
            .unwrap_err(),
        crate::render_cancel::CANCELLED_MESSAGE
    );
}
