//! Deterministic offline scheduling uses the production graph and routing path.
use super::*;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

fn project() -> Project {
    oc_dsl::parse("@project\n@track left | instrument: audio/clip\n  mix: | output: a\n@track right | instrument: audio/clip\n  mix: | output: y\n@bus a\n  routes: [b, z, master]\n@bus b\n  routes: [z, master]\n  effects:\n    - gain: factor=0.00000001\n@bus y\n  routes: [z, master]\n@bus z\n  routes: [master]\n").unwrap()
}
fn graph() -> AudioGraph {
    AudioGraph::from_project(&project(), 48_000)
}
fn same_stems(a: &StemCapture, b: &StemCapture) {
    assert_eq!(a.tracks, b.tracks);
    assert_eq!(a.buses, b.buses);
    assert_eq!(a.master_inputs, b.master_inputs);
    assert_eq!(a.pre_master, b.pre_master);
}

#[test]
fn offline_bus_dag_preserves_serial_rounding_and_stem_order() {
    let mut serial = graph();
    let mut parallel = graph();
    assert_eq!(serial.bus_order, ["a", "b", "y", "z"]);
    assert_eq!(parallel.parallel_bus_barriers(4).unwrap(), [0, 1, 0, 3]);
    let tracks = vec![vec![100_000_000.0; 128], vec![-100_000_000.0; 128]];
    let mut a = StemCapture::default();
    let mut b = StemCapture::default();
    let x = serial.mix_processed_with_workers(
        &mut tracks.clone(),
        None,
        Some(&mut a),
        &HashMap::new(),
        1,
    );
    let y = parallel.mix_processed_with_workers(
        &mut tracks.clone(),
        None,
        Some(&mut b),
        &HashMap::new(),
        4,
    );
    assert_eq!(x, y);
    assert!(x.iter().all(|v| *v == 0.0));
    same_stems(&a, &b);
}

#[test]
fn undelayed_bus_routes_share_source_without_copying_into_delay_scratch() {
    let mut graph = graph();
    graph.prepare(2).unwrap();
    let prepared = graph.prepared.take().unwrap();
    let plan = &prepared.buses[0];
    assert_eq!(plan.name, "a");
    assert!(
        graph
            .bus_route_delays
            .values()
            .all(StereoDelayCompensator::is_empty)
    );
    graph.bus_chains.get_mut("b").unwrap().buffer.resize(4, 0.0);
    graph.bus_chains.get_mut("z").unwrap().buffer.resize(4, 0.0);
    let source = [0.25, -0.25, -0.5, 0.5];
    let mut routed = vec![42.0; 4];
    let mut master = [0.0; 4];
    let mut capture = StemCapture {
        capture_master_inputs: true,
        ..StemCapture::default()
    };
    graph.route_prepared_bus(
        plan,
        &source,
        &mut routed,
        &mut master,
        &mut Some(&mut capture),
    );
    assert_eq!(master, source);
    assert_eq!(graph.bus_chains["b"].buffer, source);
    assert_eq!(graph.bus_chains["z"].buffer, source);
    assert_eq!(
        capture.master_inputs,
        [("bus:a".to_owned(), source.to_vec())]
    );
    assert_eq!(routed, [42.0; 4]);
}

#[test]
fn compensated_bus_fanout_mixes_directly_and_preserves_capture_and_delay_history() {
    let mut graph = graph();
    graph.prepare(6).unwrap();
    let prepared = graph.prepared.take().unwrap();
    let plan = &prepared.buses[0];
    assert_eq!(plan.name, "a");
    let mut expected_delays: HashMap<_, _> = [("b", 1), ("z", 7), ("master", 3)]
        .into_iter()
        .map(|(target, frames)| {
            graph.bus_route_delays.insert(
                (plan.name.clone(), target.to_owned()),
                StereoDelayCompensator::new(frames),
            );
            (target, StereoDelayCompensator::new(frames))
        })
        .collect();

    let mut scratch = vec![42.0; 12];
    for (block, frames) in [2, 6, 1, 5, 6, 3].into_iter().enumerate() {
        let source: Vec<_> = (0..frames * 2)
            .map(|index| ((block * 13 + index) as f32 - 17.0) * -0.0625)
            .collect();
        let mut expected = HashMap::new();
        for (&target, delay) in &mut expected_delays {
            let mut delayed = source.clone();
            delay.process(&mut delayed);
            expected.insert(target, delayed);
        }
        let mut master = vec![0.125; source.len()];
        let mut capture = StemCapture {
            capture_master_inputs: true,
            ..StemCapture::default()
        };
        if block == 3 {
            // A shorter destination still consumes the entire delay input.
            master.truncate(4);
        }
        for name in ["b", "z"] {
            graph.bus_chains.get_mut(name).unwrap().buffer = vec![-0.5; source.len()];
        }
        if block == 4 {
            graph.route_prepared_bus(
                plan,
                &source,
                &mut scratch,
                &mut master,
                &mut Some(&mut capture),
            );
            assert_eq!(
                capture.master_inputs,
                [("bus:a".to_owned(), expected["master"].clone())]
            );
        } else {
            scratch.fill(42.0);
            let operations = crate::test_alloc::operations(|| {
                graph.route_prepared_bus(plan, &source, &mut scratch, &mut master, &mut None);
            });
            assert_eq!(operations, 0);
            if block != 3 {
                assert!(scratch.iter().all(|&sample| sample == 42.0));
            }
        }
        for name in ["b", "z"] {
            let mut sum = vec![-0.5; source.len()];
            sum_buffer(&mut sum, &expected[name], 1.0);
            assert_eq!(graph.bus_chains[name].buffer, sum);
        }
        let mut sum = vec![0.125; master.len()];
        sum_buffer(&mut sum, &expected["master"], 1.0);
        assert_eq!(master, sum);
    }
}

#[test]
fn streaming_fanout_returns_bus_storage_without_copying_into_route_scratch() {
    let mut graph = graph();
    graph.prepare(2).unwrap();
    graph
        .prepared
        .as_mut()
        .unwrap()
        .route_source
        .resize(4, 42.0);
    let bus_storage = graph.bus_chains["a"].buffer.as_ptr();
    let mut tracks = [vec![0.25, -0.25, -0.5, 0.5], vec![0.0; 4]];
    let mut output = [0.0; 4];
    let aux = HashMap::new();
    let operations = crate::test_alloc::operations(|| {
        graph
            .process_into(&mut tracks, None, &aux, &mut output)
            .unwrap();
    });
    assert_eq!(operations, 0);
    assert_eq!(output, [0.5, -0.5, -1.0, 1.0]);
    assert_eq!(graph.bus_chains["a"].buffer.as_ptr(), bus_storage);
    assert_eq!(graph.prepared.as_ref().unwrap().route_source, [42.0; 4]);
}

struct Delay {
    state: StereoDelayCompensator,
    frames: u32,
}
impl AudioEffect for Delay {
    fn process(&mut self, buffer: &mut [f32], _: u32) {
        self.state.process(buffer);
    }
    fn latency_samples(&self) -> u32 {
        self.frames
    }
    fn set_param(&mut self, _: &str, _: f64) {}
    fn get_param(&self, _: &str) -> Option<f64> {
        None
    }
    fn reset(&mut self) {
        self.state = StereoDelayCompensator::new(self.frames);
    }
    fn name(&self) -> &str {
        "Test delay"
    }
}
fn dynamic_graph() -> AudioGraph {
    let mut p = project();
    p.buses[1].effects = oc_dsl::parse("@project\n@master\n  effects:\n    - compression: threshold=-24dB, ratio=4:1, attack=1ms, release=20ms, sidechain=a\n").unwrap().master.unwrap().effects;
    let mut graph = AudioGraph::from_project(&p, 48_000);
    for (name, frames) in [("a", 3), ("y", 7)] {
        graph
            .bus_chains
            .get_mut(name)
            .unwrap()
            .chain
            .effects
            .push(Box::new(Delay {
                state: StereoDelayCompensator::new(frames),
                frames,
            }));
    }
    graph
}

#[test]
fn final_offline_mix_transfers_the_master_after_pan_detection_pdc_and_stem_capture() {
    for workers in [1, 4] {
        let frames = 257;
        let mut reusable = dynamic_graph();
        let mut disposable = dynamic_graph();
        for graph in [&mut reusable, &mut disposable] {
            graph.master_chain.effects.push(Box::new(Delay {
                state: StereoDelayCompensator::new(5),
                frames: 5,
            }));
            graph.prepare(frames).unwrap();
        }
        let master = |graph: &AudioGraph| graph.prepared.as_ref().unwrap().master.as_ptr();
        let kept = master(&reusable);
        let transferred = master(&disposable);
        let mut tracks = vec![vec![0.125; frames * 2], vec![0.25; frames * 2]];
        // The first nonidentical channels occur beyond the audible prefix.
        tracks[0][frames * 2 - 1] = -0.125;
        let mut expected = StemCapture::default();
        let mut actual = StemCapture::default();
        let reference = reusable.mix_processed_with_workers(
            &mut tracks.clone(),
            None,
            Some(&mut expected),
            &HashMap::new(),
            workers,
        );
        let output = disposable.mix_processed_once(
            &mut tracks,
            None,
            Some(&mut actual),
            &HashMap::new(),
            workers,
            None,
        );
        assert_eq!(output.as_ptr(), transferred);
        assert!(disposable.prepared.is_none());
        assert_eq!(master(&reusable), kept);
        assert_ne!(reference.as_ptr(), kept);
        assert_eq!(output.len(), frames * 2);
        assert!(output.iter().any(|sample| *sample != 0.0));
        assert!(
            output
                .iter()
                .map(|x| x.to_bits())
                .eq(reference.iter().map(|x| x.to_bits()))
        );
        assert_eq!(disposable.track_widths()[0], SourceWidth::Stereo);
        assert_eq!(disposable.track_widths(), reusable.track_widths());
        assert_eq!(disposable.master_chain.latency_samples(), 5);
        assert!(disposable.pre_master_latency_samples() > 0);
        same_stems(&expected, &actual);
    }
}

#[test]
fn empty_final_mix_cannot_return_a_previous_block() {
    let mut graph = graph();
    let mut tracks = vec![vec![0.25; 64], vec![0.5; 64]];
    assert!(!graph.mix_processed(&mut tracks, None).is_empty());
    assert!(
        graph
            .mix_processed_once(
                &mut [Vec::new(), Vec::new()],
                None,
                None,
                &HashMap::new(),
                1,
                None,
            )
            .is_empty()
    );
}

#[test]
fn offline_bus_dag_keeps_sidechain_pdc_ramps_and_multiblock_state_exact() {
    let mut a = dynamic_graph();
    let mut b = dynamic_graph();
    for (block, frames) in [37, 256, 1024, 17, 256, 1024].into_iter().enumerate() {
        if block == 2 {
            a.bus_chains.get_mut("y").unwrap().audible = false;
            b.bus_chains.get_mut("y").unwrap().audible = false;
        }
        if block == 4 {
            a.bus_chains.get_mut("y").unwrap().audible = true;
            b.bus_chains.get_mut("y").unwrap().audible = true;
        }
        let tracks: Vec<Vec<f32>> = (0..2)
            .map(|channel| {
                (0..frames * 2)
                    .map(|i| {
                        ((i + block * 1024) as f32 * 0.03).sin() * (0.2 + channel as f32 * 0.1)
                    })
                    .collect()
            })
            .collect();
        let mut sa = StemCapture::default();
        let mut sb = StemCapture::default();
        let x = a.mix_processed_with_workers(
            &mut tracks.clone(),
            None,
            Some(&mut sa),
            &HashMap::new(),
            1,
        );
        let y = b.mix_processed_with_workers(
            &mut tracks.clone(),
            None,
            Some(&mut sb),
            &HashMap::new(),
            4,
        );
        assert_eq!(x, y, "block {block}");
        same_stems(&sa, &sb);
        assert_eq!(
            a.pre_master_latency_samples(),
            b.pre_master_latency_samples()
        );
        assert!(a.pre_master_latency_samples() > 0);
    }
}

struct Dependency(&'static str);
impl AudioEffect for Dependency {
    fn process(&mut self, _: &mut [f32], _: u32) {}
    fn control_source(&self) -> Option<&str> {
        Some(self.0)
    }
    fn set_param(&mut self, _: &str, _: f64) {}
    fn get_param(&self, _: &str) -> Option<f64> {
        None
    }
    fn reset(&mut self) {}
    fn name(&self) -> &str {
        "Test control edge"
    }
}
#[test]
fn offline_bus_barriers_include_control_edges_and_refuse_backwards_plans() {
    let mut graph = graph();
    graph
        .bus_chains
        .get_mut("y")
        .unwrap()
        .chain
        .effects
        .push(Box::new(Dependency("b")));
    assert_eq!(graph.parallel_bus_barriers(4).unwrap()[2], 2);
    graph
        .bus_chains
        .get_mut("a")
        .unwrap()
        .chain
        .effects
        .push(Box::new(Dependency("z")));
    assert!(graph.parallel_bus_barriers(4).is_none());
    assert!(graph.parallel_bus_barriers(1).is_none());
}

struct Rendezvous {
    entered: Arc<AtomicUsize>,
    active: Arc<AtomicUsize>,
    peak: Arc<AtomicUsize>,
}
impl AudioEffect for Rendezvous {
    fn process(&mut self, _: &mut [f32], _: u32) {
        let active = self.active.fetch_add(1, Ordering::SeqCst) + 1;
        self.peak.fetch_max(active, Ordering::SeqCst);
        self.entered.fetch_add(1, Ordering::SeqCst);
        let start = Instant::now();
        while self.entered.load(Ordering::SeqCst) < 2 && start.elapsed() < Duration::from_secs(1) {
            std::thread::yield_now();
        }
        self.active.fetch_sub(1, Ordering::SeqCst);
    }
    fn set_param(&mut self, _: &str, _: f64) {}
    fn get_param(&self, _: &str) -> Option<f64> {
        None
    }
    fn reset(&mut self) {}
    fn name(&self) -> &str {
        "Test rendezvous"
    }
}
#[test]
fn offline_bus_dag_actually_overlaps_independent_ready_nodes() {
    let mut graph = graph();
    let entered = Arc::new(AtomicUsize::new(0));
    let active = Arc::new(AtomicUsize::new(0));
    let peak = Arc::new(AtomicUsize::new(0));
    for name in ["a", "y"] {
        graph
            .bus_chains
            .get_mut(name)
            .unwrap()
            .chain
            .effects
            .push(Box::new(Rendezvous {
                entered: entered.clone(),
                active: active.clone(),
                peak: peak.clone(),
            }));
    }
    graph.mix_processed_with_workers(
        &mut [vec![0.1; 128], vec![0.2; 128]],
        None,
        None,
        &HashMap::new(),
        4,
    );
    assert!(
        peak.load(Ordering::SeqCst) >= 2,
        "ready nodes must execute concurrently"
    );
}
