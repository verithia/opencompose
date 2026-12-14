use super::*;
use oc_dsl::authored::parse;

const RATE: u32 = 48000;

fn pulse(frame: usize, left: f32, right: f32) -> Vec<f32> {
    let mut samples = vec![0.0; 128];
    samples[2 * frame..2 * frame + 2].copy_from_slice(&[left, right]);
    samples
}

fn render(
    doc: &oc_dsl::authored::Project,
    mut input: Vec<Vec<f32>>,
    latency: &[u32],
) -> ContributionRender {
    let export = doc.lower_with_contributions().unwrap();
    let build = || {
        AudioGraph::try_from_project_with_source_latencies(&export.score, RATE, latency).unwrap()
    };
    let expected =
        build().mix_processed_with_workers(&mut input.clone(), None, None, &HashMap::new(), 1);
    let mut graph = build();
    let mut capture =
        Capture::plan(&export.score, &export.contributions, RATE, 1 << 20, None).unwrap();
    capture.prepare(&mut graph, 64, 64).unwrap();
    let mix = graph
        .mix_offline(
            &mut input,
            None,
            None,
            &HashMap::new(),
            3,
            Some(&mut capture),
        )
        .unwrap();
    assert!(identical(&mix, &expected));
    capture.finish(mix, RATE, export.contributions).unwrap()
}

fn plane(result: &ContributionRender, owner: ContributionOwner) -> &Contribution {
    result
        .contributors
        .iter()
        .find(|s| s.owner == owner)
        .unwrap()
}

#[test]
fn master_helper_preserves_both_delays_pan_and_merged_sends() {
    let doc = parse(r#"@track first
  @clip a [0 - 1] | sample: "a.wav", routes: [master: {name: dry, level: 25%}, master: {name: more, level: 25%}]
@track second
  @clip b [0 - 1] | sample: "b.wav", vol: -9dB, routes: [master: {tap: pre, pan: -0.5}]
@track third
  @clip c [0 - 1] | sample: "c.wav""#).unwrap();
    let input = vec![
        pulse(0, 0.25, -0.125),
        pulse(2, 0.125, 0.25),
        pulse(5, -0.25, 0.125),
    ];
    let result = render(&doc, input, &[0, 2, 5]);
    assert_eq!(result.contributors.len(), 3);
    let first = plane(&result, ContributionOwner::Row(doc.tracks[0].id));
    assert_eq!(first.edges.len(), 2);
    assert_eq!(first.samples, pulse(5, 0.125, -0.0625));
    let second = plane(&result, ContributionOwner::Row(doc.tracks[1].id));
    assert_eq!(second.samples, pulse(5, 0.125, 0.125));
    assert_eq!(result.pre_master, pulse(5, 0.0, 0.1875));
}

#[test]
fn nested_returns_shared_rows_and_disconnected_signals_count_exactly_once() {
    let doc = parse(
        r#"@bus a | routes: [master, b: 50%]
@bus b
@clip s | sample: "shared.wav"
@track first
  clip: s [0 - 1]
  @clip wet [1 - 2] | sample: "wet.wav", routes: [a]
@track second
  clip: s [2 - 3]
@track off
  @clip unused [0 - 1] | sample: "unused.wav", routes: []"#,
    )
    .unwrap();
    let input = vec![
        pulse(0, 0.25, 0.125),
        pulse(0, -0.125, 0.25),
        pulse(0, 1.0, 1.0),
    ];
    let result = render(&doc, input, &[0, 0, 0]);
    assert_eq!(result.contributors.len(), 3);
    let rows: Arc<[TrackId]> = [doc.tracks[0].id, doc.tracks[1].id].into();
    assert_eq!(
        plane(&result, ContributionOwner::Shared(rows)).samples,
        pulse(0, 0.25, 0.125)
    );
    assert_eq!(
        plane(&result, ContributionOwner::Bus(doc.buses[0].id)).samples,
        pulse(0, -0.125, 0.25)
    );
    assert_eq!(
        plane(&result, ContributionOwner::Bus(doc.buses[1].id)).samples,
        pulse(0, -0.0625, 0.125)
    );
    assert_eq!(result.pre_master, pulse(0, 0.0625, 0.5));
}

#[test]
fn non_unity_helper_and_corrupt_taps_fail_closed() {
    let doc = parse("@track t\n  @clip a [0 - 1] | sample: \"a.wav\", routes: [master]").unwrap();
    let export = doc.lower_with_contributions().unwrap();
    let mut graph =
        AudioGraph::try_from_project_with_source_latencies(&export.score, RATE, &[0]).unwrap();
    let mut capture =
        Capture::plan(&export.score, &export.contributions, RATE, 1 << 20, None).unwrap();
    assert!(capture.admit(usize::MAX).is_err());
    let bus = capture.helper.as_ref().unwrap().name.clone();
    graph.bus_chains.get_mut(&bus).unwrap().gain = 0.5;
    assert!(capture.prepare(&mut graph, 64, 64).is_err());
    graph.bus_chains.get_mut(&bus).unwrap().gain = 1.0;
    capture.prepare(&mut graph, 64, 64).unwrap();
    capture.terminal(Terminal::Helper, &pulse(0, 0.125, 0.25));
    assert!(capture.error.is_some());
}

#[test]
fn grouped_roundoff_is_bounded_and_a_corrupt_plane_is_rejected() {
    let doc = parse(
        r#"@track one
  @clip direct [0 - 1] | sample: "one.wav"
  @clip parallel [1 - 2] | sample: "parallel.wav", routes: [master]
@track two
  @clip inverse [0 - 1] | sample: "two.wav""#,
    )
    .unwrap();
    // The master adds the compensating signal before the small send.
    // Row grouping adds the small send first and rounds it away.
    let tiny = 2.0_f32.powi(-26);
    let result = render(
        &doc,
        vec![
            pulse(0, 1.0, -0.25),
            pulse(0, tiny, 0.0),
            pulse(0, -1.0, 0.25),
        ],
        &[0, 0, 0],
    );
    assert_eq!(result.pre_master, pulse(0, tiny, 0.0));
    assert_eq!(result.peak_error, f64::from(tiny));
    assert!(result.peak_error <= result.peak_bound);

    let doc = parse("@track t\n  @clip a [0 - 1] | sample: \"a.wav\"").unwrap();
    let export = doc.lower_with_contributions().unwrap();
    let mut graph =
        AudioGraph::try_from_project_with_source_latencies(&export.score, RATE, &[0]).unwrap();
    let mut capture =
        Capture::plan(&export.score, &export.contributions, RATE, 1 << 20, None).unwrap();
    capture.prepare(&mut graph, 64, 64).unwrap();
    let expected = pulse(3, 0.25, -0.125);
    capture.direct(0, &expected);
    capture.verify(&expected);
    assert!(capture.check().is_ok());
    capture.planes[0].samples[6] += 0.001;
    assert!(
        capture
            .finish(expected, RATE, export.contributions)
            .is_err()
    );
}

#[test]
fn missing_or_corrupt_terminal_never_publishes_a_reference() {
    let doc = parse("@track t\n  @clip a [0 - 1] | sample: \"a.wav\"").unwrap();
    let export = doc.lower_with_contributions().unwrap();
    let mut graph =
        AudioGraph::try_from_project_with_source_latencies(&export.score, RATE, &[0]).unwrap();
    let mut capture =
        Capture::plan(&export.score, &export.contributions, RATE, 1 << 20, None).unwrap();
    capture.prepare(&mut graph, 64, 64).unwrap();
    let expected = pulse(0, 0.25, -0.125);
    capture.direct(0, &pulse(0, f32::from_bits(0.25_f32.to_bits() + 1), -0.125));
    capture.verify(&expected);
    assert!(capture.check().is_err());
    assert!(
        capture
            .finish(expected, RATE, export.contributions)
            .is_err()
    );
}

#[test]
fn additional_port_contributes_without_its_unselected_main_or_detector() {
    let doc = parse(
        r#"@preset p | source: clap, plugin: "instrument"
@bus program
  effects:
    - compression: ratio=4:1
@clip a
  - voice | preset: p
    C4 q
  - voice.out2 | routes: [master]
@track instrument
  clip: a [0 - 1]
@track detector
  @clip key [0 - 1] | sample: "key.wav", routes: [program.fx1.sidechain1]"#,
    )
    .unwrap();
    let export = doc.lower_with_contributions().unwrap();
    // Feed the prepared graph synthetic port buffers, without loading a host.
    let mut graph =
        AudioGraph::try_from_project_with_source_latencies(&export.score, RATE, &[0, 0]).unwrap();
    let mut capture =
        Capture::plan(&export.score, &export.contributions, RATE, 1 << 20, None).unwrap();
    capture.prepare(&mut graph, 64, 64).unwrap();
    let mut inputs = vec![pulse(0, 1.0, 0.25), pulse(0, 0.5, -0.5)];
    // A requested output cannot silently disappear. Other silent terminals
    // would still reconstruct exactly if a missing auxiliary pair were skipped.
    for incomplete in [HashMap::new(), HashMap::from([((0, 1), vec![0.0; 126])])] {
        assert_eq!(
            graph.mix_offline(&mut inputs, None, None, &incomplete, 1, Some(&mut capture)),
            Err(PreparationError::InvalidBuffer)
        );
    }
    let pair = pulse(0, 0.125, -0.25);
    let aux = HashMap::from([((0, 1), pair.clone())]);
    let mix = graph
        .mix_offline(&mut inputs, None, None, &aux, 1, Some(&mut capture))
        .unwrap();
    let result = capture.finish(mix, RATE, export.contributions).unwrap();
    assert_eq!(result.pre_master, pair);
    assert_eq!(
        plane(&result, ContributionOwner::Row(doc.tracks[0].id)).samples,
        pair
    );
    assert!(
        !result
            .contributors
            .iter()
            .any(|s| s.owner == ContributionOwner::Row(doc.tracks[1].id))
    );
}

#[test]
fn silence_cannot_hide_a_missing_or_duplicated_live_tap() {
    let doc = parse(
        r#"@bus wet
@track dry
  @clip a [0 - 1] | sample: "a.wav"
@track parallel
  @clip b [0 - 1] | sample: "b.wav", routes: [master, wet]"#,
    )
    .unwrap();
    // A cold graph skips the muted sink, but all four live taps must fire,
    // even where their entire waveform is zero.
    for counts in [
        [1, 1, 1, 1],
        [0, 1, 1, 1],
        [2, 1, 1, 1],
        [1, 0, 1, 1],
        [1, 2, 1, 1],
        [1, 1, 0, 1],
        [1, 1, 2, 1],
        [1, 1, 1, 0],
        [1, 1, 1, 2],
    ] {
        let export = doc.lower_with_contributions().unwrap();
        let mut graph =
            AudioGraph::try_from_project_with_source_latencies(&export.score, RATE, &[0, 0])
                .unwrap();
        let mut capture =
            Capture::plan(&export.score, &export.contributions, RATE, 1 << 20, None).unwrap();
        capture.prepare(&mut graph, 64, 64).unwrap();
        let helper = capture.helper.as_ref().unwrap();
        let name = helper.name.clone();
        let send = *helper.sends.keys().next().unwrap();
        let silence = [0.0; 128];
        for _ in 0..counts[0] {
            capture.direct(0, &silence);
        }
        for _ in 0..counts[1] {
            capture.bus("wet", 0, &silence);
        }
        for _ in 0..counts[2] {
            capture.send(send, &silence, (1.0, 1.0), 1.0);
        }
        for _ in 0..counts[3] {
            capture.bus(&name, 0, &silence);
        }
        capture.verify(&silence);
        assert_eq!(
            capture
                .finish(silence.to_vec(), RATE, export.contributions)
                .is_ok(),
            counts == [1; 4],
            "{counts:?}"
        );
    }
}

#[test]
fn a_settled_muted_bus_can_skip_its_terminal_but_a_live_zero_send_is_counted() {
    let mut doc = parse(
        r#"@bus wet
@track row
  @clip a [0 - 1] | sample: "a.wav", routes: [master: 0%, wet]"#,
    )
    .unwrap();
    doc.buses[0].muted = true;
    let result = render(&doc, vec![pulse(0, 0.5, 0.25)], &[0]);
    assert!(result.pre_master.iter().all(|s| *s == 0.0));
    assert_eq!(
        plane(&result, ContributionOwner::Row(doc.tracks[0].id))
            .edges
            .len(),
        1
    );
    assert_eq!(
        plane(&result, ContributionOwner::Bus(doc.buses[0].id))
            .edges
            .len(),
        1
    );
}

#[test]
fn a_stale_contribution_graph_refuses_before_consuming_the_input() {
    let export = parse("@track t\n  @clip a [0 - 1] | sample: \"a.wav\"")
        .unwrap()
        .lower_with_contributions()
        .unwrap();
    let mut graph =
        AudioGraph::try_from_project_with_source_latencies(&export.score, RATE, &[0]).unwrap();
    let mut capture =
        Capture::plan(&export.score, &export.contributions, RATE, 1 << 20, None).unwrap();
    capture.prepare(&mut graph, 64, 64).unwrap();
    graph.routing[0].direct_to_master = false;
    let mut inputs = vec![pulse(0, 0.125, -0.25)];
    let original = inputs.clone();
    assert_eq!(
        graph.mix_offline(
            &mut inputs,
            None,
            None,
            &HashMap::new(),
            1,
            Some(&mut capture)
        ),
        Err(PreparationError::TopologyChanged)
    );
    assert_eq!(inputs, original);
    assert!(capture.check().is_err());
}

#[test]
fn master_helper_requires_every_distinct_input_after_coalescing() {
    let doc = parse(r#"@track t
  @clip a [0 - 1] | sample: "a.wav", routes: [master: {name: a, level: 25%}, master: {name: b, tap: pre}]"#).unwrap();
    let export = doc.lower_with_contributions().unwrap();
    for remove in [true, false] {
        let mut graph =
            AudioGraph::try_from_project_with_source_latencies(&export.score, RATE, &[0]).unwrap();
        let mut capture =
            Capture::plan(&export.score, &export.contributions, RATE, 1 << 20, None).unwrap();
        let name = capture.helper.as_ref().unwrap().name.clone();
        let sends = &mut graph.routing[0].sends;
        assert_eq!(sends.iter().filter(|s| s.bus == name).count(), 2);
        let index = sends.iter().position(|s| s.bus == name).unwrap();
        if remove {
            sends.remove(index);
        } else {
            sends[index].amount = 0.0;
        }
        assert!(capture.prepare(&mut graph, 64, 64).is_err());
    }
}

#[test]
fn budget_includes_full_route_scratch_and_actual_delay_storage() {
    let doc = parse(
        r#"@bus wet
@track t
  @clip a [0 - 1] | sample: "a.wav", routes: [master, wet]"#,
    )
    .unwrap();
    let export = doc.lower_with_contributions().unwrap();
    // Source, wet/sink/helper buses, two owners, helper replay, master,
    // reference, double-precision norm, two route buffers and send buffer.
    let bytes = 14 * 64 * 2 * size_of::<f32>();
    let small = Capture::plan(&export.score, &export.contributions, RATE, bytes - 1, None).unwrap();
    assert!(small.admit(64).is_err());
    let mut graph =
        AudioGraph::try_from_project_with_source_latencies(&export.score, RATE, &[0]).unwrap();
    let mut capture =
        Capture::plan(&export.score, &export.contributions, RATE, bytes, None).unwrap();
    capture.prepare(&mut graph, 64, 64).unwrap();
    assert!(graph.prepared.as_ref().unwrap().parallel.is_none());
    let input = vec![0.0; 128];
    let mut sources = vec![input.clone()];
    let mix = graph
        .mix_offline(
            &mut sources,
            None,
            None,
            &HashMap::new(),
            1,
            Some(&mut capture),
        )
        .unwrap();
    assert!(graph.prepared.is_none());
    assert_eq!(
        capture
            .finish(mix, RATE, export.contributions)
            .unwrap()
            .pre_master,
        input
    );

    let dry = parse("@track a\n  @clip x [0 - 1] | sample: \"a.wav\"\n@track b\n  @clip y [0 - 1] | sample: \"b.wav\"").unwrap().lower_with_contributions().unwrap();
    let mut graph =
        AudioGraph::try_from_project_with_source_latencies(&dry.score, RATE, &[0, 4]).unwrap();
    // Two sources, two owners and four common planes fit. The delay does not.
    let mut capture =
        Capture::plan(&dry.score, &dry.contributions, RATE, 8 * 64 * 8, None).unwrap();
    capture.admit(64).unwrap();
    assert!(capture.prepare(&mut graph, 64, 64).is_err());
    assert!(capture.reference.is_empty());
    assert!(capture.planes.iter().all(|p| p.samples.is_empty()));
}

#[test]
fn device_preparation_failure_or_changed_latency_refuses_capture_before_dsp() {
    struct Probe {
        refuse: bool,
        latency: u32,
    }
    impl AudioEffect for Probe {
        fn prepare_block(&mut self, _: usize) -> Result<(), oc_audio::BlockPreparationError> {
            if self.refuse {
                return Err(oc_audio::BlockPreparationError::CapacityExceeded);
            }
            self.latency = 7;
            Ok(())
        }
        fn process(&mut self, _: &mut [f32], _: u32) {
            panic!("unexpected processing");
        }
        fn set_param(&mut self, _: &str, _: f64) {}
        fn get_param(&self, _: &str) -> Option<f64> {
            None
        }
        fn reset(&mut self) {}
        fn name(&self) -> &str {
            "probe"
        }
        fn latency_samples(&self) -> u32 {
            self.latency
        }
    }
    let doc = parse("@track t\n  @clip a [0 - 1] | sample: \"a.wav\"").unwrap();
    let export = doc.lower_with_contributions().unwrap();
    for refuse in [true, false] {
        let mut graph =
            AudioGraph::try_from_project_with_source_latencies(&export.score, RATE, &[0]).unwrap();
        graph
            .master_chain
            .effects
            .push(Box::new(Probe { refuse, latency: 0 }));
        let mut capture =
            Capture::plan(&export.score, &export.contributions, RATE, 1 << 20, None).unwrap();
        assert!(capture.prepare(&mut graph, 64, 64).is_err());
        assert_eq!(
            graph.master_chain.latency_samples(),
            if refuse { 0 } else { 7 }
        );
        assert!(capture.reference.is_empty());
        assert!(capture.check().is_err());
    }
}

#[test]
fn independent_rows_keep_their_owners_and_channels_across_a_large_fan_in() {
    const ROWS: usize = 24;
    let source = (0..ROWS)
        .map(|i| {
            let routes = if i % 2 == 0 { ", routes: [master]" } else { "" };
            format!("@track row{i}\n  @clip voice{i} [0 - 1] | sample: \"voice.wav\"{routes}\n")
        })
        .collect::<String>();
    let doc = parse(&source).unwrap();
    let inputs: Vec<_> = (0..ROWS).map(|i| pulse(i, 0.25, -0.125)).collect();
    let result = render(&doc, inputs.clone(), &[0; ROWS]);
    assert_eq!(result.contributors.len(), ROWS);
    for (track, expected) in doc.tracks.iter().zip(inputs) {
        let owner = ContributionOwner::Row(track.id);
        assert_eq!(plane(&result, owner).samples, expected);
    }
    assert_eq!(result.peak_error, 0.0);
}

#[test]
fn source_growth_and_first_delay_plan_require_admission_before_allocation() {
    let export = parse(
        r#"@track a
  @clip x [0 - 1] | sample: "a.wav"
@track b
  @clip y [0 - 1] | sample: "b.wav""#,
    )
    .unwrap()
    .lower_with_contributions()
    .unwrap();
    // Eight ordinary planes plus two source Vec growth margins.
    let mut capture = Capture::plan(
        &export.score,
        &export.contributions,
        RATE,
        10 * 64 * 8,
        None,
    )
    .unwrap();
    capture.admit_sources(60, 2, &[0, 4], &[0, 0]).unwrap();
    // Even if the next phase asks for fewer frames, the extended sources
    // remain live when PDC allocates its first delay lines.
    assert!(capture.admit_sources(60, 2, &[0, 5], &[]).is_err());
    assert!(capture.admit_sources(60, 2, &[0, 4], &[1, 0]).is_err());
    assert!(capture.admit_sources(60, 3, &[], &[]).is_err());
    assert!(capture.admit_sources(60, 2, &[u64::MAX], &[]).is_err());
    assert_eq!(capture.source_frames, 64);
    capture.graph(&export.score, RATE, &[0, 0], None).unwrap();
    assert!(capture.graph(&export.score, RATE, &[0, 1], None).is_err());
    assert!(capture.reference.is_empty());
}

#[test]
fn loudness_admission_includes_retained_planes_and_the_48k_meter() {
    let export = parse(
        r#"@track a
  @clip x [0 - 1] | sample: "a.wav"
@master | loudness: -14LUFS"#,
    )
    .unwrap()
    .lower_with_contributions()
    .unwrap();
    let plan = |rate, budget| {
        Capture::plan(&export.score, &export.contributions, rate, budget, None).unwrap()
    };
    let frames = 8000;
    let input_rate_bytes = plan(48_000, usize::MAX).admit(frames).unwrap();
    let meter_bytes = plan(8000, usize::MAX).admit(frames).unwrap();
    assert!(meter_bytes > input_rate_bytes);
    // Six principal stereo planes plus four concurrent resampled f64
    // buffers, even before the limiter and channel copies.
    assert!(meter_bytes >= (frames * 6 + 48_000 * 4) * 8);
    assert!(plan(8000, input_rate_bytes).admit(frames).is_err());
    assert!(plan(8000, meter_bytes - 1).admit(frames).is_err());
    assert!(plan(8000, meter_bytes).admit(frames).is_ok());
    assert!(plan(8000, usize::MAX).admit(usize::MAX).is_err());
}

#[test]
fn a_panicking_bus_worker_ends_on_its_owner_and_refuses_the_pass() {
    use std::sync::atomic::{AtomicBool, Ordering};
    struct Fault {
        owner: Option<std::thread::ThreadId>,
        ended: Arc<AtomicBool>,
    }
    impl AudioEffect for Fault {
        fn process(&mut self, _: &mut [f32], _: u32) {
            self.owner = Some(std::thread::current().id());
            panic!("synthetic offline fault");
        }
        fn end_processing(&mut self) {
            self.ended.store(
                self.owner == Some(std::thread::current().id()),
                Ordering::Release,
            );
        }
        fn set_param(&mut self, _: &str, _: f64) {}
        fn get_param(&self, _: &str) -> Option<f64> {
            None
        }
        fn reset(&mut self) {}
        fn name(&self) -> &str {
            "fault"
        }
    }
    let export = parse(
        r#"@bus a
@bus b
@track row
  @clip clip [0 - 1] | sample: "a.wav", routes: [a, b]"#,
    )
    .unwrap()
    .lower_with_contributions()
    .unwrap();
    let mut capture =
        Capture::plan(&export.score, &export.contributions, RATE, 1 << 20, None).unwrap();
    let mut graph = capture.graph(&export.score, RATE, &[0], None).unwrap();
    let ended = Arc::new(AtomicBool::new(false));
    let count = graph.bus_chains.len();
    let bus = &export.score.buses[0].name;
    graph
        .bus_chains
        .get_mut(bus)
        .unwrap()
        .chain
        .effects
        .push(Box::new(Fault {
            owner: None,
            ended: ended.clone(),
        }));
    capture.prepare(&mut graph, 64, 64).unwrap();
    assert!(graph.parallel_bus_barriers(4).is_some());
    let warnings = crate::render_warnings::RequestWarnings::default();
    warnings.run(|| {
        let mut input = [pulse(0, 1.0, 1.0)];
        let _ = graph.mix_offline(
            &mut input,
            None,
            None,
            &HashMap::new(),
            4,
            Some(&mut capture),
        );
    });
    assert_eq!(graph.bus_chains.len(), count);
    assert!(ended.load(Ordering::Acquire));
    assert!(!warnings.is_empty());
    assert!(capture.check().is_err());
    assert!(!capture.verified);
}
