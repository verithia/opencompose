mod control_units_tests {
    use super::*;

    const RATE: u32 = 48_000;
    const BLOCK: usize = 128;

    // Exercise the authored path, including unit validation and lowering.
    fn source(device: &str, setting: &str, curve: Option<(&str, &str, &str)>) -> String {
        let lane = curve.map(|(parameter, start, end)| {
            format!("@clip Sweep | automation: master.fx1.{parameter}\n  @0 {start}\n  @4 {end}\n@track Controls\n  clip: Sweep [0 - 4]\n")
        }).unwrap_or_default();
        format!(
            "@project \"Controls\"\n  tempo: 120\n{lane}@master\n  effects:\n    - {device}: {setting}\n"
        )
    }

    fn graph(text: &str) -> AudioGraph {
        let project = oc_dsl::authored::parse(text).unwrap().lower().unwrap();
        let mut graph = AudioGraph::try_from_project_with_source_latencies(
            &project,
            RATE,
            &vec![0; project.tracks.len()],
        )
        .unwrap();
        graph.prepare(BLOCK).unwrap();
        graph
    }

    #[test]
    fn constant_lane_and_static_setting_have_the_same_signal_including_the_tail() {
        for (device, param, value, readback, expected) in [
            ("delay", "mix", "43.75%", "mix", 0.4375),
            ("compression", "mix", "40%", "mix", 0.4),
            ("gain", "mix", "0.4%", "mix", 0.004),
            ("reverb", "decay", "1.3s", "decay_seconds", 1.3),
            ("reverb_fdn", "mix", "43.75%", "mix", 43.75),
            ("exciter", "amount", "43.75%", "amount", 0.4375),
            (
                "compression",
                "stereo_link",
                "43.75%",
                "stereo_link",
                0.4375,
            ),
        ] {
            let mut fixed = graph(&source(device, &format!("{param}={value}"), None));
            let mut moving = graph(&source(device, "", Some((param, value, value))));
            let mut tail = false;
            for block in 0..192 {
                let mut a = [0.0; BLOCK * 2];
                if block == 0 {
                    a[0] = 0.5;
                    a[1] = -0.125;
                }
                let mut b = a;
                fixed.master_chain.process(&mut a, RATE);
                moving.master_chain.process(&mut b, RATE);
                assert!(
                    a.iter().zip(b).all(|(x, y)| (x - y).abs() < 1e-6),
                    "{device}.{param}, block {block}"
                );
                tail |= block > 1 && a.iter().any(|v| v.abs() > 1e-7);
            }
            if matches!(device, "delay" | "reverb" | "reverb_fdn") {
                assert!(tail, "empty {device} tail");
            }
            for chain in [&fixed.master_chain, &moving.master_chain] {
                let actual = chain.effects[0].get_param(readback).unwrap();
                assert!(
                    (actual - expected).abs() < 1e-6,
                    "{device}.{param} read back {actual}"
                );
            }
        }
    }

    #[test]
    fn seek_and_rewind_keep_the_dsp_unit_and_the_static_reverb_mode() {
        for (device, setting, parameter, start, end, active, middle, restored, initial) in [
            (
                "delay", "mix=30%", "mix", "20%", "60%", "mix", 0.4, "mix", 0.3,
            ),
            (
                "reverb",
                "decay=1.5s",
                "decay",
                "1s",
                "3s",
                "decay_seconds",
                2.0,
                "decay_seconds",
                1.5,
            ),
            (
                "reverb",
                "decay=0.7",
                "decay",
                "1s",
                "3s",
                "decay_seconds",
                2.0,
                "decay",
                0.7,
            ),
        ] {
            let mut graph = graph(&source(device, setting, Some((parameter, start, end))));
            let chain = &mut graph.master_chain;
            let calls = crate::test_alloc::operations(|| {
                chain.process_with_transport(
                    &mut [0.0; 2],
                    RATE,
                    Some(PluginTransport::new(48_000, RATE, 120.0)),
                );
            });
            assert_eq!(calls, 0);
            let value = chain.effects[0].get_param(active).unwrap();
            assert!(
                (value - middle).abs() < 1e-6,
                "{device}.{parameter} at midpoint was {value}"
            );
            assert_eq!(crate::test_alloc::operations(|| chain.reset()), 0);
            let original = chain.effects[0].get_param(restored).unwrap();
            assert!(
                (original - initial).abs() < 1e-6,
                "failed to restore {setting}, got {original}"
            );
            if restored == "decay" {
                assert_eq!(chain.effects[0].get_param("decay_seconds"), None);
            }
        }
    }

    #[test]
    fn prepared_taps_preserve_a_quiet_impulse_through_a_ramp_and_reset() {
        for (device, parameter, delay) in [
            ("compression", "lookahead", 960),
            ("compression", "max_lookahead", 960),
            ("de_esser", "lookahead", 720),
        ] {
            let mut graph = graph(&source(device, "", Some((parameter, "0ms", "10ms"))));
            let chain = &mut graph.master_chain;
            assert_eq!(chain.latency_samples(), delay);
            for pass in 0..2 {
                let mut signal = [0.0; 2048];
                signal[0] = 0.0001;
                let allocations = crate::test_alloc::operations(|| {
                    if pass == 1 {
                        chain.reset();
                    }
                    for block in signal.chunks_mut(BLOCK * 2) {
                        chain.process(block, RATE);
                    }
                });
                assert_eq!(allocations, 0, "{device}.{parameter}, pass {pass}");
                assert_eq!(chain.latency_samples(), delay);
                let location = signal.iter().position(|&x| x.abs() > 1e-6);
                assert_eq!(location, Some(delay as usize * 2), "{device}.{parameter}");
            }
        }
    }

    #[test]
    fn linear_multiband_uses_offsets_for_a_dense_lane_and_replays_after_reset() {
        let text = source(
            "multiband",
            "phase_mode=linear, band_count=four_bands, band1_range=6dB, band1_ratio_below=2:1",
            Some(("band1_threshold_below", "-50dB", "-20dB")),
        );
        let mut prepared = graph(&text);
        let chain = &mut prepared.master_chain;
        assert!(chain.effects[0].supports_param_offsets());
        assert_eq!(chain.effects[0].get_param("band1_ratio_below"), Some(2.0));
        let mut runs = [[0.001; BLOCK * 32]; 2];
        let ops = crate::test_alloc::operations(|| {
            for (i, samples) in runs.iter_mut().enumerate() {
                if i != 0 {
                    chain.reset();
                }
                for block in samples.chunks_exact_mut(BLOCK * 2) {
                    chain.process(block, RATE);
                }
            }
        });
        assert_eq!(ops, 0);
        assert_eq!(runs[0], runs[1]);
        assert!(runs[0][2048..].iter().any(|x| x.abs() > 0.0009));
        let last = chain.effects[0].get_param("band1_threshold_below").unwrap();
        assert!((-50.0..-49.0).contains(&last) && last > -50.0, "{last}");
    }

    #[test]
    fn clocked_crossover_matches_dense_writes_through_a_clipped_sweep() {
        check_clipped_sweep(false);
        check_clipped_sweep(true);
    }

    fn check_clipped_sweep(with_restore: bool) {
        use oc_dsp::multiband::MultibandCompressor;
        let clock =
            Arc::new(ProjectClock::new(&project("@project\n  tempo: 120\n").properties).unwrap());
        let name = "crossover_1";
        let mut sweep = lane(
            name,
            960,
            &[
                (BarBeat::new(1, 1, 2), ParamValue::Number(100.0)),
                (BarBeat::new(1, 1, 170), ParamValue::Number(430.0)),
            ],
        );
        sweep.time_range = Some(TimeRange {
            start: BarBeat::new(1, 1, 2),
            end: BarBeat::new(1, 1, 141),
        });
        let compile = |source: &AutomationLane| {
            compile_lane(name, source, None, &clock, RATE, "master", 0).unwrap()
        };
        let mut restore = lane(
            name,
            960,
            &[(BarBeat::new(1, 1, 141), ParamValue::Number(150.0))],
        );
        restore.time_range = Some(TimeRange {
            start: BarBeat::new(1, 1, 141),
            end: BarBeat::new(1, 1, 280),
        });
        let writers = |next: &AutomationLane| {
            let mut writers = vec![compile(&sweep)];
            if with_restore {
                writers.push(compile(next));
            }
            writers
        };
        let mut oracle = writers(&restore);
        let device = || {
            let mut fx = MultibandCompressor::new(RATE);
            fx.set_param("phase_mode", 2.0);
            fx.set_param("band1_solo", 1.0);
            fx
        };
        let mut dense = device();
        dense.prepare_parameter(name);
        let prepare = |next: &AutomationLane| {
            AutomatedEffect::new(Box::new(device()), writers(next), RATE, None, clock.clone())
                .unwrap()
        };
        let mut sparse = prepare(&restore);
        assert!(sparse.independent_writers);
        if with_restore {
            restore.time_range.as_mut().unwrap().start = BarBeat::new(1, 1, 140);
            assert!(!prepare(&restore).independent_writers);
        }
        assert_eq!(sparse.parameter_clock("band1_makeup"), None);
        let mut writes = 0;
        let mut position = 0;
        for frames in [137, 512, 1181, 100, 1137, 991, 2011] {
            let mut a: Vec<f32> = (0..frames * 2)
                .map(|i| (i as f32 * 0.03).sin() * 0.4)
                .collect();
            let mut b = a.clone();
            for offset in 0..frames {
                for lane in &mut oracle {
                    if let Some(value) = lane.next_value(None, None) {
                        assert!(dense.queue_param_at(name, value, offset));
                    }
                }
            }
            dense.process(&mut a, RATE);
            let count = crate::test_alloc::operations(|| sparse.process(&mut b, RATE));
            assert_eq!(count, 0);
            assert_eq!(a, b, "clock drift after {position} frames");
            assert_eq!(dense.get_param(name), sparse.get_param(name));
            position += frames;
            writes += sparse.events.len();
        }
        assert!((5..30).contains(&writes), "wrote {writes} points");
    }

    #[test]
    fn multiband_crossover_automation_moves_every_split_without_changing_latency() {
        for phase in ["minimum", "dynamic", "linear"] {
            for (band, splits, destination, probe) in [
                (1, [140, 1_500, 6_500], 600, 320.0),
                (2, [180, 600, 6_500], 2_600, 1_300.0),
                (3, [180, 650, 2_400], 10_500, 5_400.0),
            ] {
                let [first, second, third] = splits;
                let parameter = format!("crossover_{band}");
                let initial = splits[band - 1];
                let text = format!(
                    "@project\n  tempo: 120\n@clip Sweep | automation: master.fx1.{parameter}\n  @0 {initial}Hz curve=stairs\n  @1 {destination}Hz\n  @2 {destination}Hz\n@track Controls\n  clip: Sweep [0 - 2]\n@master\n  effects:\n    - multiband: phase_mode={phase}, band_count=four_bands, crossover_1={first}Hz, crossover_2={second}Hz, crossover_3={third}Hz, band{band}_solo=true\n"
                );
                let mut prepared = graph(&text);
                let chain = &mut prepared.master_chain;
                let latency = chain.latency_samples();
                let mut samples: Vec<_> = (0..RATE as usize)
                    .flat_map(|frame| {
                        let radians =
                            std::f64::consts::TAU * probe * frame as f64 / f64::from(RATE);
                        [(radians.sin() * 0.1) as f32; 2]
                    })
                    .collect();
                let allocations = crate::test_alloc::operations(|| {
                    for block in samples.chunks_mut(BLOCK * 2) {
                        chain.process(block, RATE);
                    }
                });
                assert_eq!(allocations, 0, "{phase}, {parameter}");
                assert_eq!(chain.latency_samples(), latency, "{phase}, {parameter}");
                assert_eq!(
                    chain.effects[0].get_param(&parameter),
                    Some(f64::from(destination))
                );
                let rms = |start: usize, end: usize| {
                    let energy = samples[start * 2..end * 2]
                        .iter()
                        .step_by(2)
                        .map(|sample| f64::from(*sample).powi(2))
                        .sum::<f64>();
                    (energy / (end - start) as f64).sqrt()
                };
                let before = rms(4_000, 8_000);
                let after = rms(34_000, 38_000);
                assert!(
                    before < 0.016 && after > 0.045,
                    "{phase}, {parameter}: probe {probe} Hz measured {before:.4} before and {after:.4} after"
                );
            }
        }
    }

    #[test]
    fn multiband_detector_labels_select_the_key_on_each_band() {
        for band in 1..=4 {
            let key = format!("band{band}_detector");
            for (mode, value) in [("in_band", 0.0), ("key", 1.0)] {
                let graph = graph(&source("multiband", &format!("{key}={mode}"), None));
                assert_eq!(graph.master_chain.effects[0].get_param(&key), Some(value));
            }
        }
    }
}
