use super::*;
use std::f64::consts::SQRT_2;

#[test]
fn filter_drive_is_live_and_leaves_legacy_and_dry_signals_unchanged() {
    let mut filter = SynthFx::new(SynthFxType::Filter);
    assert_eq!(filter.param("drive"), Some(0.0));
    filter.set_param("cutoff", 12_000.0);
    let mut legacy = filter.clone();
    legacy.params.retain(|(name, _)| name != "drive");
    let mut chain = SynthFxChain::new();
    chain.sync_from_patch(std::slice::from_ref(&filter));
    let mut legacy_chain = SynthFxChain::new();
    legacy_chain.sync_from_patch(&[legacy]);

    let input = (0.15, -0.15);
    let render = |chain: &mut SynthFxChain| chain.process(input.0, input.1, 48_000.0);
    assert_eq!(render(&mut chain), render(&mut legacy_chain));

    assert!(SynthFxChain::supports_live_parameter(
        SynthFxType::Filter,
        "drive"
    ));
    chain.set_module_param(0, "drive", 0.8);
    let driven = render(&mut chain);
    let linear = render(&mut legacy_chain);
    assert!(driven[0] > linear[0]);
    assert_eq!(driven[0], -driven[1]);
    chain.set_module_param(0, "mix", 0.0);
    assert_eq!(render(&mut chain), [input.0, input.1]);
    chain.reset_modulation();
    assert_eq!(chain.module_value(0, "drive"), Some(0.0));
}

#[test]
fn compressor_reports_its_lookahead_latency() {
    let latency = lookahead_samples(48_000.0);
    assert_eq!(latency, 96);
    let fx = SynthFx::new(SynthFxType::Compressor);
    assert_eq!(
        fx_rack_latency(std::slice::from_ref(&fx), 48_000.0),
        latency
    );
    let mut chain = SynthFxChain::new();
    chain.sync_from_patch(std::slice::from_ref(&fx));
    assert_eq!(chain.latency_samples(), latency);

    let mut bypassed = fx;
    bypassed.set_param("limiter", 0.0);
    assert_eq!(fx_rack_latency(&[bypassed.clone()], 48_000.0), 0);
    assert!(SynthFxChain::supports_live_parameter(
        SynthFxType::Compressor,
        "limiter"
    ));
    chain.sync_live_parameter(0, "limiter", &bypassed);
    assert_eq!(chain.latency_samples(), 0);
    let mut chain = SynthFxChain::new();
    chain.sync_from_patch(&[bypassed]);
    assert_eq!(chain.latency_samples(), 0);
}

#[test]
fn live_rack_retains_the_prepared_crossover_and_room() {
    for (kind, field) in [
        (SynthFxType::Multiband, "band_count"),
        (SynthFxType::Multiband, "slope"),
        (SynthFxType::Multiband, "phase_mode"),
        (SynthFxType::Multiband, "crossover_1"),
        (SynthFxType::Multiband, "crossover_2"),
        (SynthFxType::Conv, "size"),
        (SynthFxType::Split, "count1"),
    ] {
        assert!(!SynthFxChain::supports_live_parameter(kind, field));
    }
    assert!(SynthFxChain::supports_live_parameter(
        SynthFxType::Multiband,
        "band1_threshold"
    ));
    assert!(SynthFxChain::supports_live_parameter(
        SynthFxType::Conv,
        "mix"
    ));
}

#[test]
fn effect_labels_and_numeric_types_round_trip() {
    for fx_type in SynthFxType::ALL {
        assert_eq!(SynthFxType::from_label(fx_type.label()), Some(fx_type));
        assert_eq!(
            SynthFxType::from_index(fx_type.index() as f64),
            Some(fx_type)
        );
    }
    assert_eq!(SynthFxType::from_label("EQ"), Some(SynthFxType::Eq3));
    assert_eq!(
        SynthFxType::from_label("saturation"),
        Some(SynthFxType::Distortion)
    );
    assert_eq!(
        SynthFxType::from_label("flanger"),
        Some(SynthFxType::Flanger)
    );
    assert_eq!(SynthFxType::from_index(9.0), Some(SynthFxType::Filter));
    assert_eq!(SynthFxType::from_index(99.0), None);
}

#[test]
fn numeric_fx_abi_is_append_only() {
    let expected = [
        (SynthFxType::Drive, 0),
        (SynthFxType::Compressor, 1),
        (SynthFxType::Eq3, 2),
        (SynthFxType::Delay, 3),
        (SynthFxType::Reverb, 4),
        (SynthFxType::Chorus, 5),
        (SynthFxType::Distortion, 6),
        (SynthFxType::Phaser, 7),
        (SynthFxType::Flanger, 8),
        (SynthFxType::Filter, 9),
        (SynthFxType::Utils, 10),
        (SynthFxType::Split, 11),
        (SynthFxType::Split3, 12),
        (SynthFxType::SplitMs, 13),
        (SynthFxType::Bode, 14),
        (SynthFxType::ParallelRack, 15),
        (SynthFxType::HyperD, 16),
        (SynthFxType::Conv, 17),
        (SynthFxType::Multiband, 18),
    ];
    for (fx_type, index) in expected {
        assert_eq!(fx_type.index(), index);
        assert_eq!(SynthFxType::from_index(index as f64), Some(fx_type));
    }
    assert_eq!(SynthFxType::ALL.len(), expected.len());
}

#[test]
fn default_params_are_finite_and_bounded() {
    for fx_type in SynthFxType::ALL {
        let fx = SynthFx::new(fx_type);
        assert!(!fx.params.is_empty());
        assert!(fx.params.len() <= MAX_FX_VALUE_SLOTS);
        assert!(fx.params.iter().all(|(_, value)| value.is_finite()));
    }
}

#[test]
fn empty_chain_bypasses_without_arithmetic() {
    let mut chain = SynthFxChain::new();
    for sample in [0.0, 0.25, -1.5, 3.0] {
        assert_eq!(chain.process(sample, -sample, 48_000.0), [sample, -sample]);
    }
    assert!(!chain.is_active());
}

#[test]
fn fx_rack_latency_matches_the_chain() {
    let mut delay = SynthFx::new(SynthFxType::Delay);
    delay.set_param("mix", 0.25);
    let mut distortion = SynthFx::new(SynthFxType::Distortion);
    distortion.set_param("mix", 0.5);
    let mut chain = SynthFxChain::new();
    chain.sync_from_patch(&[delay.clone(), distortion.clone()]);
    assert_eq!(
        chain.latency_samples(),
        delay_latency_samples(48_000.0) + DISTORTION_LATENCY
    );
    assert_eq!(
        fx_rack_latency(&[delay.clone(), distortion.clone()], 48_000.0),
        chain.latency_samples()
    );
    // A disabled module is not in the audio path, so it has no latency.
    delay.enabled = false;
    distortion.enabled = false;
    assert_eq!(fx_rack_latency(&[delay, distortion], 48_000.0), 0);
}

#[test]
fn delay_time_matches_seconds_from_the_editor_through_the_wet_tap() {
    let mut fx = SynthFx::new(SynthFxType::Delay);
    assert_eq!(fx.param("time"), Some(0.25));
    fx.set_param("mix", 1.0);
    fx.set_param("feedback", 0.0);
    for rate in [44_100.0, 48_000.0, 96_000.0, 192_000.0] {
        for seconds in [
            0.25,
            (MIN_DELAY_SECONDS * rate).ceil() / rate,
            MAX_DELAY_SECONDS,
        ] {
            fx.set_param("time", seconds);
            let module = FxModule::from_patch(&fx, 0);
            let mut state = DelayState::new();
            state.prepare(rate);
            let arrival = (seconds * rate).round() as usize;
            for frame in 0..=arrival {
                let input = if frame == 0 { 1.0 } else { 0.0 };
                let (left, right) = state.process(input, -input, &module, rate);
                let expected = if frame == arrival { 1.0 } else { 0.0 };
                assert!(
                    (left - expected).abs() < 1e-9 && (right + expected).abs() < 1e-9,
                    "{rate} Hz, {seconds} s at frame {frame}"
                );
            }
        }
    }
    assert_eq!(delay_time_seconds(0.0), MIN_DELAY_SECONDS);
    assert_eq!(delay_time_seconds(2.0), MAX_DELAY_SECONDS);
}

#[test]
fn stereo_delay_repeats_at_the_tap_period_after_one_alignment() {
    let rate = 8_000.0;
    let latency = delay_latency_samples(rate);
    let left = 320;
    let right = 560;
    let feedback = 0.5;
    for ping_pong in [false, true] {
        let mut fx = SynthFx::new(SynthFxType::Delay);
        fx.set_param("time", left as f64 / rate);
        fx.set_param("time_right", right as f64 / rate);
        fx.set_param("mix", 1.0);
        fx.set_param("tone", 1.0);
        fx.set_param("feedback", feedback);
        fx.set_param("ping_pong", f64::from(ping_pong));
        let period = if ping_pong { left + right } else { right };
        let duration = latency + period * (1 + decay_repeats(feedback));
        assert_eq!(
            fx_rack_drain_samples(std::slice::from_ref(&fx), rate),
            duration
        );
        let mut rack = SynthFxChain::new();
        rack.sync_from_patch(&[fx]);
        rack.prepare_live(rate);
        assert_eq!(rack.latency_samples(), latency);
        let mut peaks = [Vec::with_capacity(8), Vec::with_capacity(8)];
        let allocations = crate::test_alloc::operations(|| {
            for frame in 0..latency + 2 * (left + right) + 4 {
                let input = f64::from(frame == 0);
                let output = rack.process(input, input, rate);
                for (channel, events) in output.into_iter().zip(&mut peaks) {
                    if channel.abs() > 0.1 {
                        events.push((frame, channel));
                    }
                }
            }
        });
        assert_eq!(allocations, 0);
        let expected = if ping_pong {
            [[left, 2 * left + right], [left + right, 2 * (left + right)]]
        } else {
            [[left, 2 * left], [right, 2 * right]]
        };
        for (events, times) in peaks.into_iter().zip(expected) {
            assert_eq!(events[0], (latency + times[0], 1.0));
            assert_eq!(events[1].0, latency + times[1]);
            assert!(events[1].1 > 0.45 && events[1].1 < 0.51);
        }
    }
}

#[test]
fn tempo_delay_reuses_its_line_and_reports_a_conservative_tail() {
    let rate = 48_000.0;
    let mut delay = SynthFx::new(SynthFxType::Delay);
    delay.set_param("quarters", 2.0);
    delay.set_param("mix", 1.0);
    delay.set_param("feedback", 0.0);
    let mut rack = SynthFxChain::new();
    rack.sync_from_patch(std::slice::from_ref(&delay));
    let latency = rack.latency_samples();
    let drain = fx_rack_drain_samples(&[delay], rate);

    rack.process(1.0, -1.0, rate);
    for _ in 1..100 {
        rack.process(0.0, 0.0, rate);
    }
    let previous = rack.tail_samples;
    assert_eq!(crate::test_alloc::operations(|| rack.set_tempo(240.0)), 0);
    assert_eq!(rack.latency_samples(), latency);
    assert!(rack.tail_samples < previous);
    assert!(previous as usize <= drain);

    let arrival = latency + (0.5 * rate) as usize;
    for frame in 100..=arrival {
        let expected = f64::from(u8::from(frame == arrival));
        let [left, right] = rack.process(0.0, 0.0, rate);
        assert!((left - expected).abs() < 1e-9 && (right + expected).abs() < 1e-9);
    }
}

#[test]
fn delay_fractional_read_tracks_pitch_within_one_cent() {
    // Read a 1 kHz tone while advancing 1.5 samples per output sample:
    // the interpolated output must be 1.5 kHz within one cent.
    let sr = 48_000.0;
    let mut line = vec![0.0; 1 << 17];
    for (index, sample) in line.iter_mut().enumerate() {
        *sample = (TAU * 1_000.0 * index as f64 / sr).sin();
    }
    let taps = oc_dsp::delay_line::sinc_interp_table();
    let mut output = Vec::with_capacity(40_000);
    for step in 0..40_000 {
        output.push(sinc_read(&line, 1_000.0 + 1.5 * step as f64, taps));
    }
    let mut crossings = Vec::new();
    for pair in output.windows(2).enumerate() {
        let (index, pair) = pair;
        if pair[0] <= 0.0 && pair[1] > 0.0 {
            let fraction = -pair[0] / (pair[1] - pair[0]);
            crossings.push(index as f64 + fraction);
        }
    }
    assert!(crossings.len() > 1_000, "crossings {}", crossings.len());
    let periods = (crossings.len() - 1) as f64;
    let span = crossings[crossings.len() - 1] - crossings[0];
    let frequency = periods * sr / span;
    let cents = 1_200.0 * (frequency / 1_500.0).log2();
    assert!(
        cents.abs() < 1.0,
        "frequency {frequency} Hz ({cents:+.3} cents)"
    );
}

#[test]
fn delay_damping_filter_is_a_zdf_one_pole() {
    let sr = 48_000.0;
    for cutoff in [100.0, 250.0, 1_000.0, 5_000.0, 10_000.0] {
        let coefficient = damping_coefficient(cutoff, sr);
        let w = TAU * cutoff / sr;
        let pole = 1.0 - 2.0 * coefficient;
        let numerator = coefficient * (1.0 + w.cos()).hypot(w.sin());
        let denominator = (1.0 - pole * w.cos()).hypot(pole * w.sin());
        let gain = numerator / denominator;
        assert!(
            (20.0 * gain.log10() + 3.0103).abs() < 0.05,
            "cutoff {cutoff}: {:.3} dB",
            20.0 * gain.log10()
        );
    }
    // DC gain is exactly one: a step settles at 1.
    let coefficient = damping_coefficient(1_000.0, sr);
    let mut damping = ZdfDamping::default();
    let mut last = 0.0;
    for _ in 0..sr as usize {
        last = damping.process(1.0, coefficient);
    }
    assert!((last - 1.0).abs() < 1e-6, "step settles at {last}");
}

#[test]
fn delay_feedback_is_linear_in_the_control() {
    let steady = |feedback: f64| {
        let mut chain = SynthFxChain::new();
        let mut fx = SynthFx::new(SynthFxType::Delay);
        fx.set_param("time", 0.25);
        fx.set_param("feedback", feedback);
        fx.set_param("tone", 1.0);
        fx.set_param("mix", 1.0);
        chain.sync_from_patch(&[fx]);
        let settle = 50 * (12_000 + 3_000);
        let mut last = 0.0;
        for _ in 0..settle {
            last = chain.process(0.1, 0.1, 48_000.0)[0];
        }
        last
    };
    for feedback in [0.2, 0.5, 0.8] {
        let measured = steady(feedback);
        let expected = 0.1 / (1.0 - feedback);
        assert!(
            (measured - expected).abs() < expected * 5e-3,
            "feedback {feedback}: {measured:.6} vs {expected:.6}"
        );
    }
}

#[test]
fn delay_reports_zero_latency_and_passes_the_dry_path_immediately() {
    let latency = delay_latency_samples(48_000.0);
    assert_eq!(latency, 0);
    let run = |mix: f64| {
        let mut chain = SynthFxChain::new();
        let mut fx = SynthFx::new(SynthFxType::Delay);
        fx.set_param("time", 0.5);
        fx.set_param("feedback", 0.0);
        fx.set_param("mix", mix);
        chain.sync_from_patch(&[fx]);
        assert_eq!(chain.latency_samples(), 0);
        let mut output = Vec::new();
        for index in 0..(24_000 + 8) {
            let input = if index == 0 { 1.0 } else { 0.0 };
            output.push(chain.process(input, input, 48_000.0)[0]);
        }
        output
    };
    let bypass = run(0.0);
    assert_eq!(bypass[0], 1.0);
    let half = run(0.5);
    let dry_gain = (1.0 - 0.5f64.powi(3)).sqrt();
    let wet_gain = 0.5f64.sqrt();
    assert!((half[0] - dry_gain).abs() < 1e-9);
    assert!((half[24_000] - wet_gain).abs() < 1e-9);
}

#[test]
fn delay_staging_keeps_the_dry_until_the_wet_arrives() {
    // The dry trim compensates a wet power that is not there yet, so an
    // impulse keeps all but the wet control's committed share.
    let latency = delay_latency_samples(48_000.0);
    let echo = (delay_time_seconds(0.5) * 48_000.0) as usize;
    for mix in [0.184, 0.403, 0.75, 1.0] {
        let mut chain = SynthFxChain::new();
        let mut fx = SynthFx::new(SynthFxType::Delay);
        fx.set_param("time", 0.5);
        fx.set_param("feedback", 0.0);
        fx.set_param("mix", mix);
        chain.sync_from_patch(&[fx]);
        let mut output = Vec::new();
        for index in 0..(latency + echo + 8) {
            let input = if index == 0 { 1.0 } else { 0.0 };
            output.push(chain.process(input, input, 48_000.0)[0]);
        }
        let dry = (1.0 - mix * mix * mix).sqrt();
        assert!((output[latency] - dry).abs() < 1e-9, "mix {mix} dry");
        assert!(
            (output[latency + echo] - mix.sqrt()).abs() < 1e-9,
            "mix {mix} wet"
        );
    }
}

#[test]
fn power_split_settles_to_the_constant_power_pair() {
    let mut split = PowerSplit::new(48_000.0);
    let mut share = 0.0;
    for _ in 0..48_000 {
        share = split.share([1.0, -1.0], [1.0, -1.0], 0.25);
    }
    let (dry, _) = wet_dry_power(0.25);
    assert!((1.0 - share - dry * dry).abs() < 1e-3, "settled dry");
}

#[test]
fn power_split_keeps_the_dry_before_the_wet_arrives() {
    let mut split = PowerSplit::new(48_000.0);
    let mut share = 0.0;
    for _ in 0..24 {
        share = split.share([1.0, -1.0], [0.0, 0.0], 0.25);
    }
    assert!(
        (1.0 - share - (1.0 - 0.25f64.powi(3))).abs() < 1e-3,
        "share {share}"
    );
}

#[test]
fn power_split_stays_primed_on_a_note_onset() {
    let mut split = PowerSplit::new(48_000.0);
    for _ in 0..48_000 {
        split.share([1.0, -1.0], [1.0, -1.0], 0.25);
    }
    let share = split.share([1.0, -1.0], [0.0, 0.0], 0.25);
    assert!((share - 0.25).abs() < 1e-3, "share {share}");
}

#[test]
fn power_split_rearms_after_digital_silence() {
    let mut split = PowerSplit::new(48_000.0);
    for _ in 0..48_000 {
        split.share([1.0, -1.0], [1.0, -1.0], 0.25);
    }
    for _ in 0..48_000 {
        split.share([0.0, 0.0], [0.0, 0.0], 0.25);
    }
    let share = split.share([1.0, -1.0], [0.0, 0.0], 0.25);
    assert!((share - 0.25f64.powi(3)).abs() < 1e-3, "share {share}");
}

#[test]
fn power_split_kills_the_dry_at_full_wet() {
    let mut split = PowerSplit::new(48_000.0);
    assert_eq!(split.share([1.0, 1.0], [0.0, 0.0], 1.0), 1.0);
}

#[test]
fn delay_tail_decays_to_silence() {
    let mut chain = SynthFxChain::new();
    let mut fx = SynthFx::new(SynthFxType::Delay);
    fx.set_param("time", 0.5);
    fx.set_param("feedback", 0.2);
    fx.set_param("mix", 1.0);
    chain.sync_from_patch(&[fx]);
    for index in 0..4_800 {
        chain.process(if index == 0 { 0.5 } else { 0.0 }, 0.0, 48_000.0);
    }
    assert!(chain.tail_active());
    for _ in 0..(48_000 * 5) {
        chain.process(0.0, 0.0, 48_000.0);
    }
    assert!(!chain.tail_active());
}

fn new_fx_types() -> [SynthFxType; 4] {
    [
        SynthFxType::Distortion,
        SynthFxType::Phaser,
        SynthFxType::Flanger,
        SynthFxType::Filter,
    ]
}

fn noise(seed: &mut u64) -> f64 {
    *seed = seed
        .wrapping_mul(6_364_136_223_846_793_005)
        .wrapping_add(1_442_695_040_888_963_407);
    ((*seed >> 32) as u32 as f64 / u32::MAX as f64) * 1.2 - 0.6
}

#[test]
fn new_effects_are_finite_and_stable_at_extremes() {
    for fx_type in new_fx_types() {
        let mut chain = SynthFxChain::new();
        let mut fx = SynthFx::new(fx_type);
        match fx_type {
            SynthFxType::Distortion => {
                fx.set_param("drive", 1.0);
                fx.set_param("level", 2.0);
                fx.set_param("mix", 1.0);
            }
            SynthFxType::Phaser => {
                fx.set_param("rate", 8.0);
                fx.set_param("depth", 1.0);
                fx.set_param("feedback", 0.85);
                fx.set_param("mix", 1.0);
            }
            SynthFxType::Flanger => {
                fx.set_param("rate", 8.0);
                fx.set_param("depth", 1.0);
                fx.set_param("feedback", 0.85);
                fx.set_param("mix", 1.0);
            }
            SynthFxType::Filter => {
                fx.set_param("cutoff", 20.0);
                fx.set_param("resonance", 0.95);
                fx.set_param("mode", 2.0);
                fx.set_param("mix", 1.0);
            }
            _ => unreachable!(),
        }
        chain.sync_from_patch(&[fx]);
        let mut seed = 0x1234_5678_9abc_def0u64;
        for _ in 0..96_000 {
            let input = noise(&mut seed);
            let [left, right] = chain.process(input, -input, 48_000.0);
            assert!(left.is_finite() && right.is_finite(), "{fx_type:?}");
            assert!(
                left.abs() < 20.0 && right.abs() < 20.0,
                "{fx_type:?} {left} {right}"
            );
        }
    }
}

#[test]
fn bypassed_new_effects_are_bit_identical() {
    let mut chain = SynthFxChain::new();
    let mut modules = Vec::new();
    for fx_type in new_fx_types() {
        let mut fx = SynthFx::new(fx_type);
        fx.enabled = false;
        modules.push(fx);
    }
    chain.sync_from_patch(&modules);
    for sample in [0.0, 0.1, -0.7, 1.3, -2.0] {
        assert_eq!(chain.process(sample, -sample, 48_000.0), [sample, -sample]);
    }
}

#[test]
fn disabled_new_effects_do_not_change_the_old_chain() {
    let old = [
        SynthFxType::Drive,
        SynthFxType::Compressor,
        SynthFxType::Eq3,
        SynthFxType::Delay,
        SynthFxType::Reverb,
        SynthFxType::Chorus,
    ];
    let mut old_chain = SynthFxChain::new();
    old_chain.sync_from_patch(&old.iter().copied().map(SynthFx::new).collect::<Vec<_>>());
    let with_disabled = old
        .iter()
        .copied()
        .map(SynthFx::new)
        .chain(new_fx_types().into_iter().map(|fx_type| {
            let mut fx = SynthFx::new(fx_type);
            fx.enabled = false;
            fx
        }))
        .collect::<Vec<_>>();
    let mut combined_chain = SynthFxChain::new();
    combined_chain.sync_from_patch(&with_disabled);
    let mut seed = 0x0f0f_0f0f_1234_5678u64;
    for _ in 0..4_800 {
        let input = noise(&mut seed) * 0.5;
        assert_eq!(
            old_chain.process(input, -input, 48_000.0),
            combined_chain.process(input, -input, 48_000.0)
        );
    }
}

#[test]
fn new_effect_params_round_trip() {
    for fx_type in new_fx_types() {
        let mut fx = SynthFx::new(fx_type);
        for (index, (name, _)) in fx_type.default_params().iter().enumerate() {
            fx.set_param(name, index as f64 + 0.25);
        }
        let json = serde_json::to_vec(&fx).expect("serialize fx");
        let restored: SynthFx = serde_json::from_slice(&json).expect("deserialize fx");
        assert_eq!(restored.fx_type, fx_type);
        assert_eq!(restored.params, fx.params);
    }
}

#[test]
fn flanger_tail_decays_to_silence() {
    let mut chain = SynthFxChain::new();
    let mut fx = SynthFx::new(SynthFxType::Flanger);
    fx.set_param("rate", 0.5);
    fx.set_param("depth", 0.8);
    fx.set_param("feedback", 0.5);
    fx.set_param("mix", 1.0);
    chain.sync_from_patch(&[fx]);
    for index in 0..1_000 {
        chain.process(if index == 0 { 0.5 } else { 0.0 }, 0.0, 48_000.0);
    }
    assert!(chain.tail_active());
    for _ in 0..48_000 {
        chain.process(0.0, 0.0, 48_000.0);
    }
    assert!(!chain.tail_active());
}

#[test]
fn eq_band_types_match_the_measured_response() {
    let sr = 48_000.0;
    let bell = EqState::band_coefficients(0, 1_000.0, 12.0, EQ_TYPE_BELL as f64, 50.0, sr);
    assert!((bell.response_db(1_000.0, sr) - 12.0).abs() < 0.05);
    assert!((bell.response_db(500.0, sr) - 2.85).abs() < 0.15);
    assert!(bell.response_db(60.0, sr).abs() < 0.1);

    let low_cut = EqState::band_coefficients(0, 1_000.0, 0.0, EQ_TYPE_CUT as f64, 50.0, sr);
    assert!((low_cut.response_db(60.0, sr) + 49.2).abs() < 0.5);
    assert!((low_cut.response_db(1_000.0, sr) - 2.17).abs() < 0.15);
    let high_cut = EqState::band_coefficients(1, 1_000.0, 0.0, EQ_TYPE_CUT as f64, 50.0, sr);
    assert!((high_cut.response_db(4_000.0, sr) + 24.1).abs() < 0.5);

    let low_shelf = EqState::band_coefficients(0, 1_000.0, 12.0, EQ_TYPE_SHELF as f64, 50.0, sr);
    assert!((low_shelf.response_db(60.0, sr) - 12.0).abs() < 0.2);
    assert!((low_shelf.response_db(1_000.0, sr) - 6.0).abs() < 0.15);
    let high_shelf = EqState::band_coefficients(1, 1_000.0, 12.0, EQ_TYPE_SHELF as f64, 50.0, sr);
    assert!((high_shelf.response_db(8_000.0, sr) - 12.0).abs() < 0.2);
    assert!((high_shelf.response_db(1_000.0, sr) - 6.0).abs() < 0.15);
}

#[test]
fn cut_band_matches_the_measured_bass_high_pass() {
    // The BA preset's second EQ: CUT at 21.5 Hz, reso 45. Toggling only this
    // band on the same derived preset moved the reference by -15.7 dB at 8.18 Hz
    // and -3.4 dB at 16.36 Hz; the engine matched within 0.5 dB.
    let sr = 48_000.0;
    let cut = EqState::band_coefficients(0, 21.533, 0.0, EQ_TYPE_CUT as f64, 45.084, sr);
    for (freq, expected) in [
        (8.18_f64, -16.5_f64),
        (16.36, -4.5),
        (24.54, -0.3),
        (40.9, 0.5),
    ] {
        let measured = cut.response_db(freq, sr);
        assert!(
            (measured - expected).abs() < 1.0,
            "{freq} Hz: {measured:+.2} dB vs reference {expected:+.2} dB"
        );
    }
    // A steeper (higher-order) cut would gut the sub at twice the depth.
    assert!(cut.response_db(8.18, sr) > -17.0);
}

#[test]
fn eq_resonance_mapping_matches_the_measured_q_curve() {
    for (reso, expected) in [
        (0.0, 0.100),
        (20.0, 0.131),
        (50.0, 1.286),
        (80.0, 7.783),
        (100.0, 18.837),
    ] {
        assert!((eq_q(reso) - expected).abs() < 0.02, "reso {reso}");
    }
    assert!((eq_q(-50.0) - 0.1).abs() < 1e-12);
    assert!(eq_q(150.0) <= 18.85);
}

#[test]
fn eq_without_type_data_keeps_the_legacy_shelves() {
    let mut eq = EqState::default();
    let mut values = [0.0; MAX_FX_VALUE_SLOTS];
    values[EQ_LOW_FREQ] = 250.0;
    values[EQ_HIGH_FREQ] = 4_000.0;
    values[EQ_TYPE1] = -1.0;
    values[EQ_TYPE2] = -1.0;
    for sample in [0.25, -0.75, 0.5] {
        let (left, right) = eq.process(sample, -sample, &values, 48_000.0);
        assert!((left - sample).abs() < 1e-12);
        assert!((right + sample).abs() < 1e-12);
    }
    values[EQ_LOW_GAIN] = 12.0;
    let (lifted, _) = eq.process(0.25, 0.0, &values, 48_000.0);
    assert!(lifted > 0.25);
}

/// Steady sine through the rack, measured on an integer cycle window.
fn distortion_probe(amount: f64, amplitude: f64) -> (f64, f64, f64) {
    const FREQ: f64 = 62.5;
    const PERIOD: usize = 768;
    const CYCLES: usize = 64;
    let mut chain = SynthFxChain::new();
    let mut fx = SynthFx::new(SynthFxType::Distortion);
    fx.set_param("drive", amount);
    fx.set_param("tone", 1.0);
    fx.set_param("level", 1.0);
    fx.set_param("mix", 1.0);
    chain.sync_from_patch(&[fx]);
    let warmup = 48_000;
    let window = PERIOD * CYCLES;
    let mut samples = Vec::with_capacity(window);
    for index in 0..warmup + window {
        let phase = std::f64::consts::TAU * FREQ * index as f64 / 48_000.0;
        let [left, _] = chain.process(amplitude * phase.sin(), 0.0, 48_000.0);
        if index >= warmup {
            samples.push(left);
        }
    }
    let amplitude_at = |harmonic: usize| {
        let mut real = 0.0;
        let mut imag = 0.0;
        for (index, sample) in samples.iter().enumerate() {
            let angle =
                std::f64::consts::TAU * (harmonic * CYCLES) as f64 * index as f64 / window as f64;
            real += sample * angle.cos();
            imag -= sample * angle.sin();
        }
        2.0 * (real * real + imag * imag).sqrt() / window as f64
    };
    let fundamental = amplitude_at(1);
    let harmonics: f64 = (2..=20)
        .map(|harmonic| {
            let value = amplitude_at(harmonic);
            value * value
        })
        .sum::<f64>()
        .sqrt();
    let even: f64 = (1..=10)
        .map(|index| {
            let value = amplitude_at(index * 2);
            value * value
        })
        .sum::<f64>()
        .sqrt();
    let rms = (samples.iter().map(|sample| sample * sample).sum::<f64>() / window as f64).sqrt();
    (rms, harmonics / fundamental, even / fundamental)
}

#[test]
fn distortion_small_signal_gain_follows_the_one_pole_law() {
    assert!((distortion_gain(0.0) - 0.5).abs() < 1e-12);
    let mut previous = 0.0;
    for step in 0..=10 {
        let amount = step as f64 / 10.0;
        let expected = 0.5 / (1.0 - 0.9825 * amount);
        assert!((distortion_gain(amount) - expected).abs() < 1e-12);
        assert!(distortion_gain(amount) > previous, "amount {amount}");
        previous = distortion_gain(amount);
    }
    // Full drive is the measured +29.1 dB, not the old +16 dB sqrt trim.
    assert!((20.0 * distortion_gain(1.0).log10() - 29.1).abs() < 0.3);
    let (unity, _, _) = distortion_probe(0.0, 1e-4);
    let (hot, _, _) = distortion_probe(1.0, 1e-4);
    let measured = 20.0 * (hot / unity).log10();
    assert!(
        (measured - 35.15).abs() < 1.0,
        "measured rise {measured:.2} dB"
    );
}

#[test]
fn distortion_oversampler_is_latency_aligned_and_flat() {
    let mut oversampler = Oversampler8x::new();
    let mut impulse = Vec::new();
    for index in 0..512 {
        let input = if index == 0 { 1.0 } else { 0.0 };
        impulse.push(oversampler.process(input, |sample| sample));
    }
    let peak = impulse
        .iter()
        .enumerate()
        .max_by(|left, right| left.1.abs().total_cmp(&right.1.abs()))
        .map(|(index, _)| index)
        .unwrap();
    assert_eq!(peak, DISTORTION_LATENCY);
    let mut sine = Oversampler8x::new();
    let mut input = Vec::new();
    let mut output = Vec::new();
    for index in 0..24_000 {
        let sample = (TAU * 1_000.0 * index as f64 / 48_000.0).sin() * 0.5;
        input.push(sample);
        output.push(sine.process(sample, |value| value));
    }
    let error = |lag: usize| {
        let count = output.len() - 1_000 - lag;
        let sum: f64 = (1_000..(1_000 + count))
            .map(|index| (output[index] - input[index - lag]).powi(2))
            .sum();
        (sum / count as f64).sqrt()
    };
    assert!(
        error(DISTORTION_LATENCY) < 0.02,
        "alignment error {:.4}",
        error(DISTORTION_LATENCY)
    );
    assert!(error(DISTORTION_LATENCY - 1) > error(DISTORTION_LATENCY));
    assert!(error(DISTORTION_LATENCY + 1) > error(DISTORTION_LATENCY));
    let power: f64 = output[1_000..].iter().map(|sample| sample * sample).sum();
    let count = output.len() - 1_000;
    let gain = 20.0 * ((power / count as f64).sqrt() / (0.5 / 2.0_f64.sqrt())).log10();
    assert!(gain.abs() < 0.05, "identity gain {gain:+.3} dB");
}

#[test]
fn distortion_shaper_modes_have_distinct_transfers() {
    let inputs = [-1.0, -0.5, -0.25, 0.25, 0.5, 1.0];
    let mut signatures = Vec::new();
    for mode in [
        ShaperMode::Soft,
        ShaperMode::Hard,
        ShaperMode::Fold,
        ShaperMode::Asymmetric,
        ShaperMode::Diode,
        ShaperMode::Crush,
    ] {
        for drive in [0.2, 0.5, 0.9] {
            let transfer: Vec<f64> = inputs
                .iter()
                .map(|input| shaper_cascade(mode, 4, input * drive))
                .collect();
            assert!(transfer.iter().all(|value| value.is_finite()));
            assert!(transfer.iter().all(|value| value.abs() < 1.5));
            signatures.push(transfer);
        }
        // Every law passes through zero.
        let at_zero = shaper_cascade(mode, 4, 0.0);
        assert!(at_zero.abs() < 1e-12, "{mode:?} at zero: {at_zero}");
    }
    // The four symmetric laws are odd; the biased laws are not.
    for law in [0, 1, 2, 5] {
        for input in [0.1, 0.5, 1.0] {
            let positive = shaper_stage(law, input);
            let negative = shaper_stage(law, -input);
            assert!((positive + negative).abs() < 1e-12, "law {law} is not odd");
        }
    }
    for law in [3, 4] {
        let positive = shaper_stage(law, 0.5);
        let negative = shaper_stage(law, -0.5);
        assert!(
            (positive + negative).abs() > 1e-3,
            "law {law} is not biased"
        );
    }
    // No two modes pin the same transfer at the same drive.
    for first in 0..signatures.len() {
        for second in (first + 1)..signatures.len() {
            assert_ne!(signatures[first], signatures[second]);
        }
    }
    // The cascade stays bounded at maximum drive and stage count.
    for mode in [
        ShaperMode::Soft,
        ShaperMode::Hard,
        ShaperMode::Fold,
        ShaperMode::Asymmetric,
        ShaperMode::Diode,
        ShaperMode::Crush,
    ] {
        for input in [-10.0, -1.0, 1.0, 10.0] {
            let value = shaper_cascade(mode, 16, input * 33.168);
            assert!(value.is_finite() && value.abs() < 1.5, "{mode:?} {input}");
        }
    }
}

#[test]
fn distortion_oversampling_rejects_alias_above_minus_60_db() {
    // 5 kHz at maximum drive through the default law. Non-harmonic DFT
    // bins can only be aliases of harmonics above Nyquist.
    let mut chain = SynthFxChain::new();
    let mut fx = SynthFx::new(SynthFxType::Distortion);
    fx.set_param("drive", 1.0);
    fx.set_param("mode", ShaperMode::Soft.index() as f64);
    fx.set_param("stages", 2.0);
    fx.set_param("tone", 1.0);
    fx.set_param("level", 1.0);
    fx.set_param("mix", 1.0);
    chain.sync_from_patch(&[fx]);
    let window = 2_400;
    let mut samples = Vec::with_capacity(window);
    for index in 0..(4_800 + window) {
        let input = (TAU * 5_000.0 * index as f64 / 48_000.0).sin() * 0.5;
        let [left, _] = chain.process(input, input, 48_000.0);
        if index >= 4_800 {
            samples.push(left);
        }
    }
    let magnitude = |bin: usize| {
        let mut real = 0.0;
        let mut imag = 0.0;
        for (index, sample) in samples.iter().enumerate() {
            let angle = TAU * bin as f64 * index as f64 / window as f64;
            real += sample * angle.cos();
            imag -= sample * angle.sin();
        }
        2.0 * (real * real + imag * imag).sqrt() / window as f64
    };
    let fundamental = magnitude(250);
    assert!(fundamental > 1e-3);
    let mut worst = 0.0_f64;
    let mut worst_bin = 0;
    for bin in 1..window / 2 {
        let harmonic = (bin + 125) / 250 * 250;
        if bin.abs_diff(harmonic) <= 2 {
            continue;
        }
        let level = magnitude(bin);
        if level > worst {
            worst = level;
            worst_bin = bin;
        }
    }
    let rejection = 20.0 * (worst / fundamental).log10();
    assert!(
        rejection < -60.0,
        "alias at bin {worst_bin}: {rejection:+.1} dBc"
    );
}

#[test]
fn distortion_drive_map_is_monotone_and_trim_is_unit_at_default_mode() {
    let mut previous = 0.0;
    for value in DISTORTION_DRIVE {
        assert!(value > previous);
        previous = value;
    }
    let mut previous = 0.0;
    for step in 0..=100 {
        let amount = step as f64 / 100.0;
        let gain = distortion_gain(amount);
        assert!(gain > previous, "gain is not monotone at {amount}");
        previous = gain;
    }
    assert_eq!(distortion_trim(0.0), 1.0);
    for step in 0..=10 {
        let amount = step as f64 / 10.0;
        assert!(
            (distortion_trim(amount)
                - distortion_gain(amount) / table_lerp(&DISTORTION_DRIVE, amount))
            .abs()
                < 1e-12
        );
    }
    // The measured small-signal law still holds through the module.
    fn small_signal_gain(amount: f64) -> f64 {
        let mut chain = SynthFxChain::new();
        let mut fx = SynthFx::new(SynthFxType::Distortion);
        fx.set_param("drive", amount);
        fx.set_param("mode", 0.0);
        fx.set_param("stages", 2.0);
        fx.set_param("tone", 1.0);
        fx.set_param("level", 1.0);
        fx.set_param("mix", 1.0);
        chain.sync_from_patch(&[fx]);
        let amplitude = 1e-4;
        let mut sum = 0.0;
        let mut count = 0;
        for index in 0..24_000 {
            let input = (TAU * 1_000.0 * index as f64 / 48_000.0).sin() * amplitude;
            let [left, _] = chain.process(input, input, 48_000.0);
            if index >= 4_800 {
                sum += left * left;
                count += 1;
            }
        }
        20.0 * ((sum / count as f64).sqrt() / (amplitude / 2.0_f64.sqrt())).log10()
    }
    for amount in [0.0, 0.25, 0.5, 0.75, 1.0] {
        let measured = small_signal_gain(amount);
        let expected = 20.0 * distortion_gain(amount).log10();
        assert!(
            (measured - expected).abs() < 0.05,
            "amount {amount}: {measured:+.2} dB vs {expected:+.2} dB"
        );
    }
}

#[test]
fn distortion_zero_drive_is_a_harmonic_null() {
    let mut chain = SynthFxChain::new();
    let mut fx = SynthFx::new(SynthFxType::Distortion);
    fx.set_param("drive", 0.0);
    fx.set_param("mode", 0.0);
    fx.set_param("stages", 2.0);
    fx.set_param("tone", 1.0);
    fx.set_param("level", 1.0);
    fx.set_param("mix", 1.0);
    chain.sync_from_patch(&[fx]);
    let window = 4_800;
    let mut samples = Vec::with_capacity(window);
    for index in 0..(4_800 + window) {
        let input = (TAU * 1_000.0 * index as f64 / 48_000.0).sin() * 0.5;
        let [left, _] = chain.process(input, input, 48_000.0);
        if index >= 4_800 {
            samples.push(left);
        }
    }
    let magnitude = |bin: usize| {
        let mut real = 0.0;
        let mut imag = 0.0;
        for (index, sample) in samples.iter().enumerate() {
            let angle = TAU * bin as f64 * index as f64 / window as f64;
            real += sample * angle.cos();
            imag -= sample * angle.sin();
        }
        2.0 * (real * real + imag * imag).sqrt() / window as f64
    };
    let fundamental = magnitude(100);
    for harmonic in 2..=20 {
        let level = 20.0 * (magnitude(harmonic * 100) / fundamental).log10();
        assert!(level < -120.0, "harmonic {harmonic}: {level:.1} dBc");
    }
    let gain = 20.0 * (fundamental / 0.5).log10();
    assert!((gain + 6.0206).abs() < 0.05, "0-drive gain {gain:+.3} dB");
}

#[test]
fn distortion_thd_follows_the_multi_stage_law() {
    // Default mode (soft), two stages, 0.165-peak 62.5 Hz probe. This is the
    // new multi-stage law; the monotone drive taper and the unit trim are
    // still the measured ones. See docs/fx-delay-distortion.md.
    for (amount, expected) in [
        (0.0, 0.0),
        (0.1, 0.262),
        (0.2, 0.610),
        (0.3, 1.096),
        (0.4, 1.836),
        (0.5, 3.099),
        (0.6, 5.096),
        (0.7, 6.054),
        (0.8, 7.272),
        (0.9, 9.898),
        (1.0, 31.959),
    ] {
        let (_, thd, even) = distortion_probe(amount, 0.165);
        let percent = thd * 100.0;
        let tolerance = (expected * 0.05_f64).max(0.05_f64);
        assert!(
            (percent - expected).abs() < tolerance,
            "amount {amount}: THD {percent:.3}% vs {expected}%"
        );
        assert!(even < 1e-6, "amount {amount}: even content {even}");
    }
    let (_, thd, _) = distortion_probe(0.486_842, 0.165);
    assert!(
        (thd * 100.0 - 2.919).abs() < 0.05,
        "bass-knob THD {:.3}%",
        thd * 100.0
    );
    // Level-compensated drive: at the bass knob a 0.44-peak sine keeps its
    // RMS within 1.5 dB instead of the old 3.5 dB loss.
    let (rms44, _, _) = distortion_probe(0.486_842, 0.44);
    let gain = 20.0 * (rms44 / (0.44 / std::f64::consts::SQRT_2)).log10();
    assert!(
        (-1.5..=0.0).contains(&gain),
        "bass-knob 0.44-peak module gain {gain:+.2} dB (RMS {rms44:.4})"
    );
}

/// Steady saw through the chorus: stereo gain and the worst 50 ms window.
fn chorus_probe(mix: f64) -> (f64, f64) {
    let mut chain = SynthFxChain::new();
    let mut fx = SynthFx::new(SynthFxType::Chorus);
    fx.set_param("rate", 0.6);
    fx.set_param("depth", 0.35);
    fx.set_param("feedback", 0.0);
    fx.set_param("mix", mix);
    chain.sync_from_patch(&[fx]);
    let mut samples = Vec::new();
    for index in 0..144_000 {
        let mut input = 0.0;
        for harmonic in 1..=80 {
            let phase = std::f64::consts::TAU * 130.0 * harmonic as f64 * index as f64 / 48_000.0;
            input += phase.sin() / harmonic as f64;
        }
        let input = input * 0.18;
        let [left, right] = chain.process(input, input, 48_000.0);
        if index >= 48_000 {
            samples.push([left, right]);
        }
    }
    let rms = (samples
        .iter()
        .map(|[left, right]| (left * left + right * right) * 0.5)
        .sum::<f64>()
        / samples.len() as f64)
        .sqrt();
    let mut windows = Vec::new();
    for chunk in samples.chunks(2_400) {
        if chunk.len() == 2_400 {
            windows.push(
                (chunk
                    .iter()
                    .map(|[left, right]| (left * left + right * right) * 0.5)
                    .sum::<f64>()
                    / 2_400.0)
                    .sqrt(),
            );
        }
    }
    let mean = windows.iter().sum::<f64>() / windows.len() as f64;
    let min = windows.iter().copied().fold(f64::INFINITY, f64::min);
    (rms, min / mean)
}

#[test]
fn delay_full_wet_is_level_neutral() {
    fn probe(mix: f64) -> f64 {
        let mut chain = SynthFxChain::new();
        let mut fx = SynthFx::new(SynthFxType::Delay);
        fx.set_param("time", 0.25);
        fx.set_param("feedback", 0.0);
        fx.set_param("tone", 1.0);
        fx.set_param("mix", mix);
        chain.sync_from_patch(&[fx]);
        let mut sum = 0.0;
        let mut count = 0;
        for index in 0..96_000 {
            let mut input = 0.0;
            for harmonic in 1..=80 {
                let phase =
                    std::f64::consts::TAU * 130.0 * harmonic as f64 * index as f64 / 48_000.0;
                input += phase.sin() / harmonic as f64;
            }
            let input = input * 0.18;
            let [left, right] = chain.process(input, input, 48_000.0);
            if index >= 48_000 {
                sum += (left * left + right * right) * 0.5;
                count += 1;
            }
        }
        (sum / count as f64).sqrt()
    }
    let dry = probe(0.0);
    let wet = probe(1.0);
    let gain = 20.0 * (wet / dry).log10();
    assert!(gain.abs() < 0.2, "full-wet gain {gain:+.2} dB");
}

#[test]
fn chorus_wet_response_matches_the_measured_staging() {
    let (dry, _) = chorus_probe(0.0);
    // Equal-power quarter-sine crossfade stays near unity loudness across mix.
    for mix in [0.25, 0.5, 0.75, 1.0] {
        let (rms, _) = chorus_probe(mix);
        let gain = 20.0 * (rms / dry).log10();
        assert!(
            gain.abs() < 1.5,
            "mix {mix}: equal-power gain {gain:+.2} dB should stay near 0 dB"
        );
    }
    // The dual voice keeps the 50 % sum from notching; a single tap drops
    // the envelope towards zero as its comb crosses the dry.
    for mix in [0.25, 0.5] {
        let (_, floor) = chorus_probe(mix);
        assert!(floor > 0.6, "mix {mix}: envelope floor {floor:.2}");
    }
}

#[test]
fn chorus_wet_zero_is_the_unprocessed_signal() {
    let mut chain = SynthFxChain::new();
    let mut fx = SynthFx::new(SynthFxType::Chorus);
    fx.set_param("mix", 0.0);
    chain.sync_from_patch(&[fx]);
    for sample in [0.0, 0.1, -0.7, 1.3] {
        assert_eq!(chain.process(sample, -sample, 48_000.0), [sample, -sample]);
    }
}

#[test]
fn chorus_feedback_preserves_typical_gain_and_bounds_coherent_taps() {
    let mut fx = SynthFx::new(SynthFxType::Chorus);
    for (key, value) in [
        ("depth", 0.0),
        ("delay", 0.5),
        ("delay2", 0.5),
        ("mix", 1.0),
    ] {
        fx.set_param(key, value);
    }
    let mut chain = SynthFxChain::new();
    for sample_rate in [8_000.0, 48_000.0, 96_000.0] {
        chain.prepare_live(sample_rate);
        for (feedback, loop_gain) in [(0.1, 0.1 * SQRT_2), (0.3, 0.3 * SQRT_2), (0.9, 0.9)] {
            fx.set_param("feedback", feedback);
            chain.sync_from_patch(std::slice::from_ref(&fx));
            chain.reset();
            let expected = 0.01 * SQRT_2 / (1.0 - loop_gain);
            let mut sample = [0.0; 2];
            for _ in 0..(sample_rate as usize / 4) {
                sample = chain.process(0.01, -0.005, sample_rate);
                assert!(
                    sample
                        .iter()
                        .all(|v| v.is_finite() && v.abs() <= expected + 1e-9),
                    "{sample_rate} Hz, feedback {feedback}, sample {sample:?}"
                );
            }
            assert!((sample[0] - expected).abs() < 1e-6);
            assert!((sample[1] + expected * 0.5).abs() < 1e-6);
        }
    }
}

#[test]
fn chorus_live_feedback_changes_stay_bounded_and_recover() {
    let mut fx = SynthFx::new(SynthFxType::Chorus);
    fx.set_param("mix", 1.0);
    fx.params
        .iter_mut()
        .find(|(key, _)| key == "feedback")
        .unwrap()
        .1 = f64::NAN;
    let mut chain = SynthFxChain::new();
    chain.sync_from_patch(std::slice::from_ref(&fx));
    let sample_rate = 48_000.0;
    chain.prepare_live(sample_rate);
    assert_eq!(chain.module_value(0, "feedback"), Some(0.1));

    let peak = 0.01 * SQRT_2 / (1.0 - 0.9) + 1e-9;
    for block in 0..96 {
        let feedback = [0.299, 0.3, 0.301, std::f64::consts::FRAC_1_SQRT_2, 0.9, 1.0][block % 6];
        chain.set_module_param(0, "feedback", feedback);
        for invalid in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
            chain.set_module_param(0, "feedback", invalid);
        }
        assert_eq!(chain.module_value(0, "feedback"), Some(feedback));
        let delays = if block % 2 == 0 {
            [0.5, 40.0]
        } else {
            [40.0, 0.5]
        };
        chain.set_module_param(0, "delay", delays[0]);
        chain.set_module_param(0, "delay2", delays[1]);
        chain.set_module_param(0, "depth", if block % 2 == 0 { 0.0 } else { 1.0 });
        chain.set_module_param(0, "rate", if block % 2 == 0 { 0.01 } else { 10.0 });
        for frame in 0..128 {
            let input = if frame % 2 == 0 { 0.01 } else { -0.01 };
            let wet = chain.process(input, -0.3 * input, sample_rate);
            assert!(wet.iter().all(|v| v.is_finite() && v.abs() <= peak));
        }
    }

    chain.set_module_param(0, "feedback", 0.9);
    let mut last = [0.0; 2];
    for _ in 0..(3 * sample_rate as usize) {
        last = chain.process(0.0, 0.0, sample_rate);
        assert!(last.iter().all(|v| v.is_finite() && v.abs() <= peak));
    }
    assert!(last.iter().all(|v| v.abs() < 0.001));

    // Return to the patch's settings without requiring a state clear.
    chain.reset_modulation();
    for _ in 0..(sample_rate as usize / 4) {
        last = chain.process(0.01, -0.005, sample_rate);
    }
    let expected = 0.01 * SQRT_2 / (1.0 - 0.1 * SQRT_2);
    assert!((last[0] - expected).abs() < 1e-6);
    assert!((last[1] + expected * 0.5).abs() < 1e-6);
}

#[test]
fn compressor_ratio_reaches_limiter_values() {
    // 7 dB over a -20 dB RMS threshold at the mid band.
    let mut chain = SynthFxChain::new();
    let mut fx = SynthFx::new(SynthFxType::Compressor);
    fx.set_param("threshold", -20.0);
    fx.set_param("ratio", 1_000.0);
    fx.set_param("attack", 0.1);
    fx.set_param("release", 50.0);
    fx.set_param("makeup", 0.0);
    chain.sync_from_patch(&[fx]);
    let mut rms = 0.0;
    let mut count = 0;
    for index in 0..96_000 {
        let phase = std::f64::consts::TAU * 1_000.0 * index as f64 / 48_000.0;
        let input = 0.316 * phase.sin();
        let [left, _] = chain.process(input, input, 48_000.0);
        if index >= 48_000 {
            rms += left * left;
            count += 1;
        }
    }
    let gain = 20.0 * ((rms / count as f64).sqrt() / (0.316 / std::f64::consts::SQRT_2)).log10();
    assert!((gain + 7.0).abs() < 1.5, "gain {gain:.2} dB");
}

#[test]
fn wet_dry_crossfade_preserves_a_correlated_level() {
    let (dry, wet) = wet_dry_gains(0.0);
    assert!((dry - 1.0).abs() < 1e-12 && wet.abs() < 1e-12);
    let (dry, wet) = wet_dry_gains(1.0);
    assert!(dry.abs() < 1e-12 && (wet - 1.0).abs() < 1e-12);
    // An equal-power crossfade made every mix +3 dB hot for correlated
    // content, which compounded to +10.7 dB on the bass chain.
    for mix in [0.064, 0.146, 0.25, 0.5, 0.671] {
        let (dry, wet) = wet_dry_gains(mix);
        assert!((dry + wet - 1.0).abs() < 1e-12, "mix {mix} is not unity");
    }
}

#[test]
fn power_staging_keeps_a_decorrelated_sum_level_neutral() {
    // A delayed or reverberated copy has no fixed phase relation to the
    // dry, so its power adds: `d^2 + w^2 = 1` is the neutral split.
    for mix in [0.0, 0.25, 0.5, 0.75, 1.0] {
        let (dry, wet) = wet_dry_power(mix);
        assert!(
            (dry * dry + wet * wet - 1.0).abs() < 1e-12,
            "mix {mix} is not power-neutral"
        );
    }
    assert!((wet_dry_power(1.0).1 - 1.0).abs() < 1e-12);
}

#[test]
fn serial_wet_modules_do_not_inflate_the_chain() {
    // The bass rack runs four wet modules in series; the amplitude
    // law keeps the summed staging at unity where equal-power was +6.2 dB.
    let mut chain = SynthFxChain::new();
    let mut fx = Vec::new();
    for mix in [0.671, 0.146, 0.146, 0.064] {
        let mut module = SynthFx::new(SynthFxType::Drive);
        module.set_param("drive", 0.0);
        module.set_param("tone", 1.0);
        module.set_param("level", 1.0);
        module.set_param("mix", mix);
        fx.push(module);
    }
    chain.sync_from_patch(&fx);
    let (mut input, mut output) = (0.0, 0.0);
    for index in 0..24_000 {
        let phase = std::f64::consts::TAU * 65.0 * index as f64 / 48_000.0;
        let x = phase.sin() * 0.25;
        let [left, right] = chain.process(x, x, 48_000.0);
        if index > 12_000 {
            input += x * x;
            output += (left * left + right * right) * 0.5;
        }
    }
    let gain_db = 10.0 * (output / input).log10();
    assert!(gain_db.abs() < 0.5, "serial staging gain {gain_db:+.2} dB");
}

#[test]
fn level_out_scales_the_whole_module_output() {
    // Wet 0: the post-mix trim must scale the dry path too.
    let mut chain = SynthFxChain::new();
    let mut fx = SynthFx::new(SynthFxType::Distortion);
    fx.set_param("drive", 0.0);
    fx.set_param("mix", 0.0);
    fx.set_param("level_out", 4.0);
    chain.sync_from_patch(&[fx]);
    // The 8x shaper has a fixed latency, so the dry path is aligned.
    chain.process(0.1, -0.2, 48_000.0);
    for _ in 0..(DISTORTION_LATENCY - 1) {
        chain.process(0.0, 0.0, 48_000.0);
    }
    let (left, right) = chain.process(0.0, 0.0, 48_000.0).into();
    assert!((left - 0.4).abs() < 1e-9);
    assert!((right + 0.8).abs() < 1e-9);

    // Wet 1: the same trim scales the wet path.
    let mut chain = SynthFxChain::new();
    let mut fx = SynthFx::new(SynthFxType::Delay);
    fx.set_param("mix", 1.0);
    fx.set_param("feedback", 0.0);
    fx.set_param("level_out", 0.5);
    chain.sync_from_patch(&[fx]);
    for _ in 0..8_000 {
        chain.process(0.0, 0.0, 48_000.0);
    }
    let (left, _) = chain.process(1.0, 1.0, 48_000.0).into();
    // The first sample is delayed, so only the trim half of the path shows.
    assert!(left.abs() < 1e-9);
}

#[test]
fn omitted_params_use_the_module_defaults() {
    let fx = SynthFx {
        impulse: None,
        filter_cutoff: Default::default(),
        filter_slope: None,
        filter_peak_response: None,
        fx_type: SynthFxType::Eq3,
        enabled: true,
        params: Vec::new(),
    };
    let module = FxModule::from_patch(&fx, 0);
    assert_eq!(module.values[EQ_TYPE1], -1.0);
    assert_eq!(module.values[module.level_out_slot], 1.0);
}

#[test]
fn compressor_makeup_stays_in_decibels() {
    let mut chain = SynthFxChain::new();
    let mut fx = SynthFx::new(SynthFxType::Compressor);
    fx.set_param("threshold", 0.0);
    fx.set_param("ratio", 1.0);
    fx.set_param("makeup", 6.0);
    chain.sync_from_patch(&[fx]);
    let mut last = (0.0, 0.0);
    for _ in 0..2_000 {
        let [left, right] = chain.process(0.1, -0.1, 48_000.0);
        last = (left, right);
    }
    assert!((last.0 - 0.1995).abs() < 1e-3);
    assert!((last.1 + 0.1995).abs() < 1e-3);
}

#[test]
fn dynamics_preserve_native_and_imported_gain_ranges() {
    let fx_type = SynthFxType::Compressor;
    assert!(!SynthFxChain::supports_live_parameter(
        fx_type,
        "extended_gain_range"
    ));
    let mut fx = SynthFx::new(fx_type);
    fx.set_param("ratio", 1.0);
    fx.set_param("limiter", 0.0);
    fx.set_param("mix", 1.0);
    let mut chain = SynthFxChain::new();
    let mut measure = |fx: &SynthFx| {
        chain.sync_from_patch(std::slice::from_ref(fx));
        chain.reset();
        let mut last = [0.0; 2];
        let operations = crate::test_alloc::operations(|| {
            for _ in 0..4_800 {
                last = chain.process(0.01, -0.01, 48_000.0);
            }
        });
        assert_eq!(operations, 0);
        last[0]
    };
    let reference = measure(&fx);

    fx.set_param("makeup", 42.0);
    let native_db = 20.0 * (measure(&fx) / reference).log10();
    assert!((native_db - 12.0).abs() < 1e-4);
    fx.set_param("extended_gain_range", 1.0);
    let imported_db = 20.0 * (measure(&fx) / reference).log10();
    assert!((imported_db - 36.0).abs() < 1e-4);
    fx.set_param("makeup", 30.0);
    let imported_mid_db = 20.0 * (measure(&fx) / reference).log10();
    assert!((imported_mid_db - 30.0).abs() < 1e-4);

    fx.set_param("makeup", 0.0);
    fx.set_param("band1_gain", -19.5);
    let imported_db = 20.0 * (measure(&fx) / reference).log10();
    assert!((imported_db + 19.5).abs() < 1e-4);
    fx.set_param("extended_gain_range", 0.0);
    let native_db = 20.0 * (measure(&fx) / reference).log10();
    assert!((native_db + 12.0).abs() < 1e-4);
}

fn rms_of(samples: &[f64]) -> f64 {
    (samples.iter().map(|value| value * value).sum::<f64>() / samples.len() as f64).sqrt()
}

fn sine_rms(fx: SynthFx, freq: f64, seconds: f64) -> (f64, f64) {
    let mut chain = SynthFxChain::new();
    chain.sync_from_patch(&[fx]);
    let total = (seconds * 48_000.0) as usize;
    let skip = total / 4;
    let mut left = Vec::with_capacity(total);
    let mut right = Vec::with_capacity(total);
    for index in 0..total {
        let phase = TAU * freq * index as f64 / 48_000.0;
        let input = phase.sin() * 0.5;
        let [l, r] = chain.process(input, input, 48_000.0);
        if index >= skip {
            left.push(l);
            right.push(r);
        }
    }
    (rms_of(&left), rms_of(&right))
}

fn goertzel(samples: &[f64], freq: f64) -> f64 {
    let omega = TAU * freq / 48_000.0;
    let coefficient = 2.0 * omega.cos();
    let (mut s1, mut s2) = (0.0, 0.0);
    for sample in samples {
        let s0 = sample + coefficient * s1 - s2;
        s2 = s1;
        s1 = s0;
    }
    (s1 * s1 + s2 * s2 - coefficient * s1 * s2).max(0.0).sqrt() / samples.len() as f64
}

#[test]
fn every_adjacent_module_runs_in_series() {
    // A module-skipping bug in the splitter walk would leave one of these
    // trims unapplied; two serial half-gain modules must be 0.25x.
    let mut fx = SynthFx::new(SynthFxType::Filter);
    fx.set_param("mix", 0.0);
    fx.set_param("level_out", 0.5);
    let mut chain = SynthFxChain::new();
    chain.sync_from_patch(&[fx.clone(), fx]);
    let [left, right] = chain.process(0.8, -0.4, 48_000.0);
    assert!((left - 0.2).abs() < 1e-12, "{left}");
    assert!((right + 0.1).abs() < 1e-12, "{right}");
}

#[test]
fn utils_filters_match_the_measured_response() {
    let mut fx = SynthFx::new(SynthFxType::Utils);
    fx.set_param("hpf", 400.0);
    fx.set_param("lpf", 20_000.0);
    // One 2-pole stage is -3 dB at the corner, the LR4 pair -6 dB; the
    // measured curve is -5.7 dB at 400 Hz and -24.6 dB at 200 Hz.
    let (corner_db, _) = sine_rms(fx.clone(), 400.0, 0.4);
    let (octave_db, _) = sine_rms(fx.clone(), 200.0, 0.4);
    let (above_db, _) = sine_rms(fx.clone(), 800.0, 0.4);
    let corner = 20.0 * (corner_db / (0.5 / std::f64::consts::SQRT_2)).log10();
    let octave = 20.0 * (octave_db / (0.5 / std::f64::consts::SQRT_2)).log10();
    let above = 20.0 * (above_db / (0.5 / std::f64::consts::SQRT_2)).log10();
    assert!((corner + 6.0).abs() < 0.7, "400 Hz {corner:+.2} dB");
    assert!((octave + 24.5).abs() < 1.5, "200 Hz {octave:+.2} dB");
    assert!(above > -1.0, "800 Hz {above:+.2} dB");

    // The LPF is a single 2-pole Butterworth: -3 dB at the corner and
    // -12 dB one octave up, unlike the 24 dB/oct HPF.
    let mut low = SynthFx::new(SynthFxType::Utils);
    low.set_param("hpf", 20.0);
    low.set_param("lpf", 1_000.0);
    let (corner, _) = sine_rms(low.clone(), 1_000.0, 0.4);
    let (octave, _) = sine_rms(low, 2_000.0, 0.4);
    let corner = 20.0 * (corner / (0.5 / std::f64::consts::SQRT_2)).log10();
    let octave = 20.0 * (octave / (0.5 / std::f64::consts::SQRT_2)).log10();
    assert!((corner + 3.0).abs() < 0.7, "1 kHz {corner:+.2} dB");
    assert!((octave + 12.0).abs() < 1.0, "2 kHz {octave:+.2} dB");
}

#[test]
fn utils_neutral_setting_is_level_neutral() {
    let fx = SynthFx::new(SynthFxType::Utils);
    let (left, right) = sine_rms(fx, 1_000.0, 0.4);
    let reference = 0.5 / std::f64::consts::SQRT_2;
    assert!((left / reference - 1.0).abs() < 0.002, "{left}");
    assert!((right / reference - 1.0).abs() < 0.002, "{right}");
}

#[test]
fn utils_width_balance_and_polarity_transform_as_expected() {
    let run = |params: &[(&str, f64)], left: f64, right: f64| {
        let mut fx = SynthFx::new(SynthFxType::Utils);
        for (name, value) in params {
            fx.set_param(name, *value);
        }
        let mut chain = SynthFxChain::new();
        chain.sync_from_patch(&[fx]);
        let total = 24_000;
        let mut out = Vec::with_capacity(total);
        for index in 0..total {
            let phase = TAU * 1_000.0 * index as f64 / 48_000.0;
            let input = phase.sin() * 0.25;
            let [l, r] = chain.process(input * left, input * right, 48_000.0);
            if index > 4_000 {
                out.push((l, r));
            }
        }
        out
    };
    // Pure side input doubles at width 200 and vanishes at width 0.
    let doubled = run(&[("width", 200.0)], 1.0, -1.0);
    let (l, r) = doubled[0];
    assert!((l - (-r)).abs() < 1e-9);
    let side = rms_of(
        &doubled
            .iter()
            .map(|(l, r)| (l - r) * 0.5)
            .collect::<Vec<_>>(),
    );
    let mid = rms_of(
        &doubled
            .iter()
            .map(|(l, r)| (l + r) * 0.5)
            .collect::<Vec<_>>(),
    );
    assert!(side > 1e-3 && mid < 1e-6, "side {side} mid {mid}");
    let collapsed = run(&[("width", 0.0)], 1.0, -1.0);
    assert!(
        collapsed
            .iter()
            .all(|(l, r)| l.abs() < 1e-9 && r.abs() < 1e-9)
    );

    // Linear balance mutes the opposite channel, and polarity inverts it.
    let left_only = run(&[("balance", -100.0)], 1.0, 1.0);
    assert!(rms_of(&left_only.iter().map(|(_, r)| *r).collect::<Vec<_>>()) < 1e-6);
    let inverted = run(&[("polarity_l", 1.0)], 1.0, 1.0);
    assert!(inverted.iter().all(|(l, r)| (l + r).abs() < 1e-9));
}

#[test]
fn empty_splitters_are_magnitude_flat() {
    for fx_type in [
        SynthFxType::Split,
        SynthFxType::Split3,
        SynthFxType::SplitMs,
    ] {
        let fx = SynthFx::new(fx_type);
        let mut chain = SynthFxChain::new();
        chain.sync_from_patch(&[fx]);
        let mut seed = 0x1020_3040_5060_7080u64;
        let mut input_energy = 0.0;
        let mut output_energy = 0.0;
        for index in 0..48_000 {
            let sample = noise(&mut seed) * 0.2;
            let [l, r] = chain.process(sample, -sample, 48_000.0);
            if index > 4_800 {
                input_energy += sample * sample;
                output_energy += (l * l + r * r) * 0.5;
            }
        }
        let gain = 10.0 * (output_energy / input_energy).log10();
        assert!(gain.abs() < 0.1, "{fx_type:?} gain {gain:+.2} dB");
    }
}

#[test]
fn a_splitter_only_processes_its_branch_children() {
    // High band gets a 200 Hz low-pass; the 100 Hz low band stays clean.
    let mut split = SynthFx::new(SynthFxType::Split);
    split.set_param("freq", 500.0);
    split.set_param("count1", 0.0);
    split.set_param("count2", 1.0);
    let mut filter = SynthFx::new(SynthFxType::Filter);
    filter.set_param("cutoff", 200.0);
    filter.set_param("resonance", 0.0);
    filter.set_param("mix", 1.0);
    let mut chain = SynthFxChain::new();
    chain.sync_from_patch(&[split, filter]);
    let mut low = Vec::new();
    let mut high = Vec::new();
    for index in 0..24_000 {
        let low_input = (TAU * 100.0 * index as f64 / 48_000.0).sin() * 0.25;
        if index > 4_800 {
            low.push(chain.process(low_input, low_input, 48_000.0)[0]);
        }
    }
    let mut chain = SynthFxChain::new();
    chain.sync_from_patch(&[
        {
            let mut split = SynthFx::new(SynthFxType::Split);
            split.set_param("freq", 500.0);
            split.set_param("count1", 0.0);
            split.set_param("count2", 1.0);
            split
        },
        {
            let mut filter = SynthFx::new(SynthFxType::Filter);
            filter.set_param("cutoff", 200.0);
            filter.set_param("resonance", 0.0);
            filter.set_param("mix", 1.0);
            filter
        },
    ]);
    for index in 0..24_000 {
        let high_input = (TAU * 4_000.0 * index as f64 / 48_000.0).sin() * 0.25;
        if index > 4_800 {
            high.push(chain.process(high_input, high_input, 48_000.0)[0]);
        }
    }
    assert!(rms_of(&low) > 0.15, "low {}", rms_of(&low));
    assert!(rms_of(&high) < 0.002, "high {}", rms_of(&high));
}

#[test]
fn notch_rejects_the_center_and_passes_both_sides() {
    let amplitude = |frequency: f64| {
        let mut filter = SynthFx::new(SynthFxType::Filter);
        filter.set_param("mode", 3.0);
        filter.set_param("cutoff", 1000.0);
        let mut chain = SynthFxChain::new();
        chain.sync_from_patch(&[filter]);
        let mut peak = 0.0_f64;
        for i in 0..4800 {
            let x = (std::f64::consts::TAU * frequency * i as f64 / 48000.0).sin();
            let [left, _] = chain.process(x, x, 48000.0);
            if i >= 2400 {
                peak = peak.max(left.abs());
            }
        }
        peak
    };
    assert!(amplitude(1000.0) < 1e-8);
    assert!(amplitude(100.0) > 0.9);
    assert!(amplitude(10000.0) > 0.9);
}

#[test]
fn parallel_rack_sums_branches_with_their_gains() {
    // Branch 1 is dry; branch 2 is a pass-through filter scaled by one half.
    let mut parallel = SynthFx::new(SynthFxType::ParallelRack);
    parallel.set_param("count2", 1.0);
    parallel.set_param("gain2", 0.5);
    let mut filter = SynthFx::new(SynthFxType::Filter);
    filter.set_param("mix", 0.0);
    let mut chain = SynthFxChain::new();
    chain.sync_from_patch(&[parallel.clone(), filter.clone()]);
    let [left, right] = chain.process(0.2, -0.4, 48_000.0);
    assert!((left - 0.3).abs() < 1e-12, "{left}");
    assert!((right + 0.6).abs() < 1e-12, "{right}");

    parallel.set_param("return2", 0.25);
    chain.sync_from_patch(&[parallel.clone(), filter.clone()]);
    let [left, right] = chain.process(0.2, -0.4, 48_000.0);
    assert!((left - 0.225).abs() < 1e-12);
    assert!((right + 0.45).abs() < 1e-12);

    // A muted branch contributes exactly zero and leaves the dry path.
    parallel.set_param("gain2", 0.0);
    chain.sync_from_patch(&[parallel, filter]);
    let [left, right] = chain.process(0.2, -0.4, 48_000.0);
    assert!((left - 0.2).abs() < 1e-12, "{left}");
    assert!((right + 0.4).abs() < 1e-12, "{right}");
}

#[test]
fn split_band_gains_scale_and_mute_only_their_band() {
    let freq = 500.0;
    let mut split = SynthFx::new(SynthFxType::Split);
    split.set_param("freq", freq);
    split.set_param("gain2", 0.5);
    let mut chain = SynthFxChain::new();
    chain.sync_from_patch(&[split.clone()]);
    let mut reference = CrossoverState::default();
    let mut seed = 0x0bad_f00d_dead_beefu64;
    for _ in 0..4_096 {
        let input = noise(&mut seed) * 0.3;
        let (lows, highs) = reference.split_2(input, -input, freq, 48_000.0);
        let [left, right] = chain.process(input, -input, 48_000.0);
        let expected_left = lows[0] + highs[0] * 0.5;
        let expected_right = lows[1] + highs[1] * 0.5;
        assert!((left - expected_left).abs() < 1e-12);
        assert!((right - expected_right).abs() < 1e-12);
    }

    // Muting the high band leaves the low band exactly as the crossover
    // produced it.
    split.set_param("gain2", 0.0);
    let mut chain = SynthFxChain::new();
    chain.sync_from_patch(&[split]);
    let mut reference = CrossoverState::default();
    let mut seed = 0x0bad_f00d_dead_beefu64;
    for _ in 0..4_096 {
        let input = noise(&mut seed) * 0.3;
        let (lows, _) = reference.split_2(input, -input, freq, 48_000.0);
        let [left, right] = chain.process(input, -input, 48_000.0);
        assert!((left - lows[0]).abs() < 1e-12);
        assert!((right - lows[1]).abs() < 1e-12);
    }
}

#[test]
fn mid_side_band_gain_mutes_the_side_band() {
    let mut split = SynthFx::new(SynthFxType::SplitMs);
    split.set_param("gain1", 1.0);
    split.set_param("gain2", 0.0);
    let mut chain = SynthFxChain::new();
    chain.sync_from_patch(&[split]);
    let [left, right] = chain.process(0.2, -0.2, 48_000.0);
    assert!(left.abs() < 1e-12 && right.abs() < 1e-12);
}

#[test]
fn nested_split_processes_its_inner_chain() {
    // The outer low band feeds a nested split whose high band is low-passed
    // at 100 Hz. The outer high band is muted, so a 1 kHz tone can only
    // reach the output through the nested chain and is removed there.
    let mut outer = SynthFx::new(SynthFxType::Split);
    outer.set_param("freq", 500.0);
    outer.set_param("count1", 1.0);
    outer.set_param("count2", 0.0);
    outer.set_param("gain2", 0.0);
    let mut inner = SynthFx::new(SynthFxType::Split);
    inner.set_param("freq", 200.0);
    inner.set_param("count1", 0.0);
    inner.set_param("count2", 1.0);
    let mut filter = SynthFx::new(SynthFxType::Filter);
    filter.set_param("cutoff", 100.0);
    filter.set_param("resonance", 0.0);
    filter.set_param("mix", 1.0);
    let mut chain = SynthFxChain::new();
    chain.sync_from_patch(&[outer, inner, filter]);
    let mut high = Vec::new();
    for index in 0..24_000 {
        let input = (TAU * 1_000.0 * index as f64 / 48_000.0).sin() * 0.25;
        if index > 4_800 {
            high.push(chain.process(input, input, 48_000.0)[0]);
        }
    }
    assert!(rms_of(&high) < 0.005, "high {}", rms_of(&high));

    let mut chain = SynthFxChain::new();
    chain.sync_from_patch(&[
        {
            let mut outer = SynthFx::new(SynthFxType::Split);
            outer.set_param("freq", 500.0);
            outer.set_param("count1", 1.0);
            outer.set_param("count2", 0.0);
            outer.set_param("gain2", 0.0);
            outer
        },
        {
            let mut inner = SynthFx::new(SynthFxType::Split);
            inner.set_param("freq", 200.0);
            inner.set_param("count1", 0.0);
            inner.set_param("count2", 1.0);
            inner
        },
        {
            let mut filter = SynthFx::new(SynthFxType::Filter);
            filter.set_param("cutoff", 100.0);
            filter.set_param("resonance", 0.0);
            filter.set_param("mix", 1.0);
            filter
        },
    ]);
    let mut low = Vec::new();
    for index in 0..24_000 {
        let input = (TAU * 100.0 * index as f64 / 48_000.0).sin() * 0.25;
        if index > 4_800 {
            low.push(chain.process(input, input, 48_000.0)[0]);
        }
    }
    assert!(rms_of(&low) > 0.05, "low {}", rms_of(&low));
}

#[test]
fn bode_frequency_shift_moves_a_sine() {
    let mut fx = SynthFx::new(SynthFxType::Bode);
    fx.set_param("shift", 10.0);
    fx.set_param("range", 1_000.0);
    fx.set_param("output_width", 0.0);
    fx.set_param("mono_input", 1.0);
    let mut chain = SynthFxChain::new();
    chain.sync_from_patch(&[fx]);
    let mut output = Vec::new();
    for index in 0..48_000 {
        let input = (TAU * 1_000.0 * index as f64 / 48_000.0).sin() * 0.5;
        let [l, _] = chain.process(input, input, 48_000.0);
        if index > 4_800 {
            output.push(l);
        }
    }
    let lower = goertzel(&output, 900.0);
    let centre = goertzel(&output, 1_000.0);
    let upper = goertzel(&output, 1_100.0);
    assert!(lower > 0.1 && upper > 0.1, "{lower} {upper}");
    assert!(centre < lower * 0.05, "carrier {centre}");

    // Output mix selects one sideband; width spreads them to L/R.
    let mut mono = SynthFx::new(SynthFxType::Bode);
    mono.set_param("shift", 10.0);
    mono.set_param("range", 1_000.0);
    mono.set_param("output_mix", -100.0);
    mono.set_param("output_width", 100.0);
    mono.set_param("mono_input", 1.0);
    let mut chain = SynthFxChain::new();
    chain.sync_from_patch(&[mono]);
    let mut output = Vec::new();
    for index in 0..48_000 {
        let input = (TAU * 1_000.0 * index as f64 / 48_000.0).sin() * 0.5;
        let [l, r] = chain.process(input, input, 48_000.0);
        if index > 4_800 {
            output.push((l, r));
        }
    }
    let left = rms_of(&output.iter().map(|(l, _)| *l).collect::<Vec<_>>());
    let right = rms_of(&output.iter().map(|(_, r)| *r).collect::<Vec<_>>());
    assert!((left - right).abs() < 1e-9, "{left} {right}");
    let lower = goertzel(&output.iter().map(|(l, _)| *l).collect::<Vec<_>>(), 900.0);
    let upper = goertzel(&output.iter().map(|(l, _)| *l).collect::<Vec<_>>(), 1_100.0);
    assert!(lower > 0.1 && upper < lower * 0.05, "{lower} {upper}");
}

#[test]
fn bode_zero_shift_is_a_neutral_delay() {
    let mut fx = SynthFx::new(SynthFxType::Bode);
    fx.set_param("shift", 0.0);
    fx.set_param("range", 100.0);
    let mut chain = SynthFxChain::new();
    chain.sync_from_patch(&[fx]);
    let mut seed = 0xdead_beef_1234_5678u64;
    let mut input = Vec::new();
    let mut output = Vec::new();
    for _ in 0..1_000 {
        let sample = noise(&mut seed) * 0.2;
        input.push(sample);
        output.push(chain.process(sample, sample, 48_000.0));
    }
    let latency = oc_dsp::frequency_shift::QUADRATURE_LATENCY;
    for index in latency..input.len() {
        assert!((output[index][0] - input[index - latency]).abs() < 1e-9);
        assert!((output[index][1] - input[index - latency]).abs() < 1e-9);
    }
}

#[test]
fn new_fx_families_stay_finite_at_extremes() {
    let cases: [(SynthFxType, &[(&str, f64)]); 5] = [
        (
            SynthFxType::Utils,
            &[
                ("hpf", 400.0),
                ("lpf", 50.0),
                ("lf_mono", 1.0),
                ("lf_xover", 400.0),
                ("width", 800.0),
                ("balance", -100.0),
                ("polarity_l", 1.0),
                ("polarity_r", 1.0),
                ("mix", 1.0),
                ("level_out", 4.0),
            ],
        ),
        (SynthFxType::Split, &[("freq", 20.0)]),
        (SynthFxType::Split3, &[("freq", 20.0), ("freq2", 20.0)]),
        (SynthFxType::SplitMs, &[]),
        (
            SynthFxType::Bode,
            &[
                ("shift", 100.0),
                ("range", 5_000.0),
                ("feedback", 0.95),
                ("delay", 0.01),
                ("output_mix", 100.0),
                ("output_width", 100.0),
                ("mix", 1.0),
            ],
        ),
    ];
    for (fx_type, params) in cases {
        let mut fx = SynthFx::new(fx_type);
        for (name, value) in params {
            fx.set_param(name, *value);
        }
        let mut chain = SynthFxChain::new();
        chain.sync_from_patch(&[fx]);
        let mut seed = 0x1234_5678_9abc_def0u64;
        for _ in 0..48_000 {
            let input = noise(&mut seed);
            let [l, r] = chain.process(input, -input, 48_000.0);
            assert!(l.is_finite() && r.is_finite(), "{fx_type:?}");
            assert!(l.abs() < 20.0 && r.abs() < 20.0, "{fx_type:?} {l} {r}");
        }
    }
}

fn render_left(fx: SynthFx, samples: usize, mono: bool) -> Vec<f64> {
    let mut chain = SynthFxChain::new();
    chain.sync_from_patch(&[fx]);
    let mut seed = 0x9e37_79b9_7f4a_7c15u64;
    let mut output = Vec::with_capacity(samples);
    for _ in 0..samples {
        let input = noise(&mut seed) * 0.25;
        let [left, _] = chain.process(input, if mono { input } else { -input }, 48_000.0);
        output.push(left);
    }
    output
}

fn rms_difference(a: &[f64], b: &[f64]) -> f64 {
    let energy = a
        .iter()
        .zip(b)
        .map(|(left, right)| (left - right) * (left - right))
        .sum::<f64>();
    (energy / a.len() as f64).sqrt()
}

#[test]
fn hyperd_impulse_response_is_a_diffuse_network() {
    let mut chain = SynthFxChain::new();
    let mut fx = SynthFx::new(SynthFxType::HyperD);
    fx.set_param("mix", 1.0);
    fx.set_param("depth", 0.5);
    fx.set_param("feedback", 0.6);
    chain.sync_from_patch(&[fx]);
    let mut output = Vec::new();
    for index in 0..9_600 {
        let input = if index == 0 { 1.0 } else { 0.0 };
        let [left, _] = chain.process(input, 0.0, 48_000.0);
        output.push(left);
    }
    let peak = output
        .iter()
        .fold(0.0_f64, |peak, value| peak.max(value.abs()));
    let floor = peak * 1e-3;
    let significant = output.iter().filter(|value| value.abs() > floor).count();
    let last = output
        .iter()
        .rposition(|value| value.abs() > floor)
        .unwrap_or(0);
    // A single modulated delay would expose one tap; the diffuser spreads
    // the impulse over many taps and several milliseconds.
    assert!(significant >= 16, "only {significant} taps");
    assert!(last > 240, "tail ends after {last} samples");
}

#[test]
fn hyperd_modulation_phase_changes_the_output() {
    let patch = || {
        let mut fx = SynthFx::new(SynthFxType::HyperD);
        fx.set_param("rate", 0.4);
        fx.set_param("depth", 0.5);
        fx.set_param("mix", 1.0);
        fx
    };
    let render = |phase: f64, depth: f64| {
        let mut fx = patch();
        fx.set_param("depth", depth);
        let mut chain = SynthFxChain::new();
        chain.sync_from_patch(&[fx]);
        chain.hyperds[0].as_mut().unwrap().phase = phase;
        let mut seed = 0x0f0f_1234_5678_9abcu64;
        let mut output = Vec::new();
        for _ in 0..24_000 {
            let input = noise(&mut seed) * 0.2;
            output.push(chain.process(input, input, 48_000.0)[0]);
        }
        output
    };
    let first = render(0.0, 0.5);
    let second = render(0.37, 0.5);
    let modulated = rms_difference(&first, &second) / rms_of(&first);
    assert!(modulated > 0.05, "phase difference {modulated:.4}");
    // With the LFO depth at zero the network is static, so the start phase
    // must not matter: the difference is modulation, not a fixed offset.
    let static_first = render(0.0, 0.0);
    let static_second = render(0.37, 0.0);
    assert!(rms_difference(&static_first, &static_second) < 1e-12);
}

#[test]
fn hyperd_side_is_wide_and_the_mono_sum_is_exact() {
    let mut fx = SynthFx::new(SynthFxType::HyperD);
    fx.set_param("mix", 1.0);
    let mut chain = SynthFxChain::new();
    chain.sync_from_patch(&[fx]);
    let mut seed = 0xdead_beef_cafe_babeu64;
    let (mut side_energy, mut mid_energy) = (0.0, 0.0);
    let mut worst_error = 0.0_f64;
    for index in 0..48_000 {
        let input = noise(&mut seed) * 0.25;
        let [left, right] = chain.process(input, input, 48_000.0);
        if index > 4_800 {
            let mid = (left + right) * 0.5;
            let side = (left - right) * 0.5;
            mid_energy += mid * mid;
            side_energy += side * side;
            let error = ((left + right) - 2.0 * input).abs();
            worst_error = worst_error.max(error);
        }
    }
    let ratio = 10.0 * (side_energy / mid_energy).log10();
    assert!(ratio > -6.0, "side/mid only {ratio:+.2} dB");
    assert!(worst_error < 1e-12, "mono sum error {worst_error:e}");
}

#[test]
fn hyperd_is_loudness_sane() {
    let output = render_left(
        {
            let mut fx = SynthFx::new(SynthFxType::HyperD);
            fx.set_param("mix", 1.0);
            fx
        },
        48_000,
        true,
    );
    let input_rms = 0.15 / 3.0_f64.sqrt();
    let gain = 20.0 * (rms_of(&output) / input_rms).log10();
    assert!(gain.abs() < 6.0, "wet gain {gain:+.2} dB");
}

#[test]
fn convolution_ir_generation_is_deterministic() {
    let mut first = ConvState::new();
    let mut second = ConvState::new();
    first.prepare(48_000.0, 2, 1.0);
    second.prepare(48_000.0, 2, 1.0);
    for channel in 0..2 {
        assert_eq!(first.taps(channel), second.taps(channel));
    }
    // A rate round-trip must not leave state in the generator.
    first.prepare(96_000.0, 2, 1.0);
    first.prepare(48_000.0, 2, 1.0);
    assert_eq!(first.taps(0), second.taps(0));
    assert_eq!(first.taps(1), second.taps(1));
    let mut other = ConvState::new();
    other.prepare(48_000.0, 0, 1.0);
    assert_ne!(first.taps(0), other.taps(0));
}

#[test]
fn supplied_convolution_impulses_preserve_channels_gain_and_timing() {
    let mut fx = SynthFx::new(SynthFxType::Conv);
    fx.set_param("damp", 0.0);
    fx.set_param("predelay", 0.0);
    fx.set_param("width", 1.0);
    fx.set_param("mix", 1.0);
    fx.set_param("input_gain", 0.5);
    let mut chain = SynthFxChain::new();
    let render = |chain: &mut SynthFxChain, fx: &SynthFx| {
        chain.sync_from_patch(std::slice::from_ref(fx));
        assert_eq!(
            fx_rack_drain_samples(std::slice::from_ref(fx), 48_000.0),
            CONV_LATENCY + 2
        );
        let mut output = [[0.0; 2]; CONV_LATENCY + 4];
        let operations = crate::test_alloc::operations(|| {
            chain.reset();
            for (index, frame) in output.iter_mut().enumerate() {
                let input = f64::from(index == 0);
                *frame = chain.process(input, input, 48_000.0);
            }
        });
        assert_eq!(operations, 0);
        output
    };
    fx.impulse = Some(std::sync::Arc::new(
        ConvolutionImpulse::new(48_000, vec![1.0, 0.0, 0.25], Vec::new()).unwrap(),
    ));
    let mono = render(&mut chain, &fx);
    assert!(mono.iter().all(|frame| frame[0] == frame[1]));
    assert!((mono[CONV_LATENCY][0] - 0.5).abs() < 1e-9);
    assert!((mono[CONV_LATENCY + 2][1] - 0.125).abs() < 1e-9);
    fx.impulse = Some(std::sync::Arc::new(
        ConvolutionImpulse::new(48_000, vec![1.0, 0.0, 0.25], vec![0.25, 0.0, 0.0]).unwrap(),
    ));
    let stereo = render(&mut chain, &fx);
    assert!((stereo[CONV_LATENCY][0] - 0.5).abs() < 1e-9);
    assert!((stereo[CONV_LATENCY][1] - 0.125).abs() < 1e-9);
    fx.set_param("mix", 0.0);
    chain.sync_from_patch(&[fx.clone()]);
    let dry = (0..=CONV_LATENCY)
        .map(|i| chain.process(f64::from(i == 0), f64::from(i == 0), 48_000.0))
        .last()
        .unwrap();
    assert_eq!(dry, [1.0, 1.0]);
    let restored: SynthFx = serde_json::from_str(&serde_json::to_string(&fx).unwrap()).unwrap();
    assert_eq!(restored.impulse, fx.impulse);
}

#[test]
fn convolution_duration_scale_keeps_tap_timing_and_controls_aliasing() {
    let mut taps = vec![0.0; 256];
    taps[64] = 1.0;
    let impulse = ConvolutionImpulse::new(48_000, taps, Vec::new()).unwrap();
    let mut state = ConvState::new();
    for (scale, tap) in [(0.25, 16), (1.0, 64), (2.0, 128)] {
        let impulse = std::sync::Arc::new(impulse.clone().with_duration_scale(scale));
        let json = serde_json::to_string(&impulse).unwrap();
        let restored: ConvolutionImpulse = serde_json::from_str(&json).unwrap();
        assert_eq!(&restored, &*impulse);
        let mut fx = SynthFx::new(SynthFxType::Conv);
        fx.set_param("mix", 1.0);
        fx.set_param("predelay", 0.0);
        fx.set_param("damp", 0.0);
        fx.impulse = Some(impulse.clone());
        state.set_impulse(Some(&impulse));
        let operations = crate::test_alloc::operations(|| state.prepare(48_000.0, 0, 1.0));
        assert_eq!(operations, 0);
        assert_eq!(
            fx_rack_drain_samples(&[fx], 48_000.0),
            CONV_LATENCY + state.taps(0).len() - 1,
        );
        let (peak, _) = state
            .taps(0)
            .iter()
            .enumerate()
            .max_by(|a, b| a.1.total_cmp(b.1))
            .unwrap();
        assert_eq!(peak, tap);
    }

    let measure = |frequency: f64| {
        let signal: Vec<f32> = (0..256)
            .map(|i| (TAU * frequency * f64::from(i)).cos() as f32)
            .collect();
        (16..48)
            .map(|i| interpolate_impulse(&signal, f64::from(i) * 4.0, 4.0).powi(2))
            .sum::<f64>()
    };
    assert!(measure(0.05) > 10.0);
    assert!(measure(0.35) < 0.001);
}

#[test]
fn convolution_tone_filters_only_the_wet_return_and_reports_its_tail() {
    let mut fx = SynthFx::new(SynthFxType::Conv);
    fx.set_param("predelay", 0.0);
    fx.set_param("damp", 0.0);
    fx.set_param("width", 1.0);
    fx.impulse = Some(std::sync::Arc::new(
        ConvolutionImpulse::new(48_000, vec![1.0], Vec::new()).unwrap(),
    ));
    let mut chain = SynthFxChain::new();
    let mut run = |tone, mix, hz: f64| {
        fx.set_param("tone", tone);
        fx.set_param("mix", mix);
        chain.sync_from_patch(std::slice::from_ref(&fx));
        chain.reset();
        let tail = fx_rack_drain_samples(std::slice::from_ref(&fx), 48_000.0);
        let mut energy = 0.0;
        let operations = crate::test_alloc::operations(|| {
            for index in 0..4_800 {
                let sample = (TAU * hz * f64::from(index) / 48_000.0).sin();
                let [left, right] = chain.process(sample, sample, 48_000.0);
                assert_eq!(left, right);
                if index >= 2_400 {
                    energy += left * left;
                }
            }
        });
        assert_eq!(operations, 0);
        (energy, tail)
    };
    let (neutral, neutral_tail) = run(0.0, 1.0, 200.0);
    assert_eq!(neutral_tail, CONV_LATENCY);
    let (darker, dark_tail) = run(-1.0, 1.0, 200.0);
    assert!(dark_tail > 2 * CONV_LATENCY);
    assert!(darker < neutral * 0.05);
    let (brighter_low, _) = run(0.8, 1.0, 200.0);
    let (brighter_high, _) = run(0.8, 1.0, 8_000.0);
    assert!(brighter_high > 100.0 * brighter_low);
    assert_eq!(run(-1.0, 0.0, 200.0), run(1.0, 0.0, 200.0));
}

#[test]
fn convolution_matches_direct_convolution() {
    let mut chain = SynthFxChain::new();
    let mut fx = SynthFx::new(SynthFxType::Conv);
    fx.set_param("size", 0.1);
    fx.set_param("damp", 0.0);
    fx.set_param("predelay", 0.0);
    fx.set_param("width", 1.0);
    fx.set_param("mix", 1.0);
    chain.sync_from_patch(&[fx]);
    let taps = chain.convolutions[0].taps(0).to_vec();
    let total = CONV_LATENCY + taps.len() + 2 * CONV_BLOCK;
    let mut output = Vec::with_capacity(total);
    for index in 0..total {
        let input = if index == 0 { 1.0 } else { 0.0 };
        output.push(chain.process(input, input, 48_000.0)[0]);
    }
    let peak = taps
        .iter()
        .fold(0.0_f64, |peak, value| peak.max(value.abs()));
    for (index, tap) in taps.iter().enumerate() {
        let measured = output[CONV_LATENCY + index];
        assert!(
            (measured - tap).abs() < peak * 1e-9,
            "tap {index}: {measured} vs {tap}"
        );
    }
}

#[test]
fn convolution_latency_and_crossfade_are_exact() {
    let patch = |mix: f64| {
        let mut fx = SynthFx::new(SynthFxType::Conv);
        fx.set_param("size", 0.1);
        fx.set_param("damp", 0.0);
        fx.set_param("predelay", 0.0);
        fx.set_param("width", 1.0);
        fx.set_param("mix", mix);
        fx
    };
    let run = |mix: f64| {
        let mut chain = SynthFxChain::new();
        chain.sync_from_patch(&[patch(mix)]);
        assert_eq!(chain.latency_samples(), CONV_LATENCY);
        let mut seed = 0x1122_3344_5566_7788u64;
        let mut output = Vec::new();
        for _ in 0..4_096 {
            let input = noise(&mut seed) * 0.2;
            output.push(chain.process(input, input, 48_000.0));
        }
        output
    };
    let dry = run(0.0);
    let wet = run(1.0);
    let mixed = run(0.5);
    // Drive the same input again and check the dry path sample by sample.
    let mut chain = SynthFxChain::new();
    chain.sync_from_patch(&[patch(0.0)]);
    let mut seed = 0x1122_3344_5566_7788u64;
    let mut inputs = Vec::new();
    for index in 0..4_096 {
        let input = noise(&mut seed) * 0.2;
        inputs.push(input);
        let [left, _] = chain.process(input, input, 48_000.0);
        assert_eq!(left, dry[index][0]);
        if index < CONV_LATENCY {
            assert_eq!(left, 0.0);
        } else {
            assert_eq!(left, inputs[index - CONV_LATENCY]);
        }
    }
    for index in 0..4_096 {
        for channel in 0..2 {
            let expected = dry[index][channel] + (wet[index][channel] - dry[index][channel]) * 0.5;
            assert!((mixed[index][channel] - expected).abs() < 1e-12);
        }
    }
}

#[test]
fn convolution_tail_decays_below_minus_120_db() {
    for (preset, conv_preset) in CONV_PRESETS.iter().enumerate() {
        let mut chain = SynthFxChain::new();
        let mut fx = SynthFx::new(SynthFxType::Conv);
        fx.set_param("size", (preset as f64 + 0.5) / CONV_IR_PRESETS as f64);
        fx.set_param("damp", 0.0);
        fx.set_param("predelay", 0.0);
        fx.set_param("mix", 1.0);
        chain.sync_from_patch(&[fx]);
        let samples = (conv_preset.seconds * 48_000.0) as usize;
        let total = CONV_LATENCY + samples + 2 * CONV_BLOCK;
        let mut peak = 0.0_f64;
        let mut output = Vec::with_capacity(total);
        for index in 0..total {
            let input = if index == 0 { 1.0 } else { 0.0 };
            let [left, right] = chain.process(input, input, 48_000.0);
            peak = peak.max(left.abs()).max(right.abs());
            output.push(left);
        }
        let documented = CONV_LATENCY + samples;
        let tail = output[documented..]
            .iter()
            .fold(0.0_f64, |peak, value| peak.max(value.abs()));
        let level = 20.0 * (tail / peak).max(1e-30).log10();
        assert!(level < -120.0, "preset {preset} tail {level:.1} dB");
        assert!(peak < 2.0 && peak > 1e-3, "preset {preset} peak {peak}");
    }
}

/// Building a rack must not build an IR bank for a module the rack does not
/// hold: pools stay empty until a convolution module is synced into the rack.
#[test]
fn a_rack_without_a_convolution_module_generates_no_ir() {
    let generated = |slot: &ConvState| slot.taps(0).len() > CONV_BLOCK;
    let mut chain = SynthFxChain::new();
    assert!(
        chain.convolutions.is_empty(),
        "empty rack must not allocate convolution slots at construction"
    );
    chain.sync_from_patch(&[SynthFx::new(SynthFxType::Reverb)]);
    assert!(
        chain.convolutions.is_empty(),
        "a rack with no convolution module must not allocate convolution state"
    );
    // The module that does exist prepares its own slot and nothing else.
    chain.sync_from_patch(&[SynthFx::new(SynthFxType::Conv)]);
    assert_eq!(chain.convolutions.len(), 1);
    assert!(generated(&chain.convolutions[0]));
}

#[test]
fn convolution_reset_is_idempotent() {
    let mut state = ConvState::new();
    state.prepare(48_000.0, 1, 1.0);
    let mut seed = 0x0102_0304_0506_0708u64;
    for _ in 0..4_096 {
        let input = noise(&mut seed) * 0.2;
        state.process(input, input, &conv_values(0.5), 48_000.0);
    }
    state.reset();
    state.reset();
    let mut first = Vec::new();
    for index in 0..2_048 {
        let input = if index == 0 { 1.0 } else { 0.0 };
        first.push(state.process(input, input, &conv_values(0.5), 48_000.0));
    }
    let mut fresh = ConvState::new();
    fresh.prepare(48_000.0, 1, 1.0);
    let mut second = Vec::new();
    for index in 0..2_048 {
        let input = if index == 0 { 1.0 } else { 0.0 };
        second.push(fresh.process(input, input, &conv_values(0.5), 48_000.0));
    }
    assert_eq!(first, second);

    let mut hyperd = HyperDState::new();
    hyperd.reset();
    hyperd.reset();
    let mut silence = [0.0; MAX_FX_VALUE_SLOTS];
    silence[4] = 1.0;
    for _ in 0..1_024 {
        let (left, right) = hyperd.process(0.0, 0.0, &silence, 48_000.0);
        assert_eq!((left, right), (0.0, 0.0));
    }
}

fn conv_values(size: f64) -> [f64; MAX_FX_VALUE_SLOTS] {
    let mut values = [0.0; MAX_FX_VALUE_SLOTS];
    values[0] = size;
    values[1] = 0.0;
    values[2] = 0.0;
    values[3] = 1.0;
    values[4] = 1.0;
    values
}

#[test]
fn convolution_and_hyperd_wet_levels_are_sane() {
    for fx_type in [SynthFxType::Conv, SynthFxType::HyperD] {
        let output = render_left(
            {
                let mut fx = SynthFx::new(fx_type);
                fx.set_param("mix", 1.0);
                fx
            },
            48_000,
            true,
        );
        let gain = 20.0 * (rms_of(&output) / (0.15 / 3.0_f64.sqrt())).log10();
        assert!(gain.abs() < 6.0, "{fx_type:?} wet gain {gain:+.2} dB");
    }
}

#[test]
fn bode_swap_ab_exchanges_the_two_sidebands() {
    let render = |swap: f64| {
        let mut fx = SynthFx::new(SynthFxType::Bode);
        fx.set_param("shift", 50.0);
        fx.set_param("range", 100.0);
        fx.set_param("output_mix", 0.0);
        fx.set_param("output_width", 100.0);
        fx.set_param("mix", 1.0);
        fx.set_param("level_out", 1.0);
        fx.set_param("swap_ab", swap);
        let mut chain = SynthFxChain::new();
        chain.sync_from_patch(&[fx]);
        let mut out = Vec::with_capacity(4_096);
        for index in 0..4_096 {
            let input = (TAU * 1_000.0 * index as f64 / 48_000.0).sin() * 0.3;
            out.push(chain.process(input, input, 48_000.0));
        }
        out
    };
    let plain = render(0.0);
    let swapped = render(1.0);
    // Past the Hilbert latency, swapping A/B makes L the old R exactly.
    for index in 200..plain.len() {
        assert!((swapped[index][0] - plain[index][1]).abs() < 1e-6);
        assert!((swapped[index][1] - plain[index][0]).abs() < 1e-6);
    }
    assert!(rms_of(&plain.iter().map(|frame| frame[0]).collect::<Vec<_>>()) > 1e-3);
}

#[test]
fn multiband_global_makeup_applies_only_to_the_wet_path() {
    for phase_mode in [0.0, 2.0] {
        let mut fx = SynthFx::new(SynthFxType::Multiband);
        fx.set_param("phase_mode", phase_mode);
        for mix in [0.0, 0.5, 1.0] {
            fx.set_param("mix", mix);
            fx.set_param("makeup", 0.0);
            let (plain_left, plain_right) = sine_rms(fx.clone(), 440.0, 0.5);
            fx.set_param("makeup", 6.0);
            let (gain_left, gain_right) = sine_rms(fx.clone(), 440.0, 0.5);
            let expected = 1.0 + mix * (10.0_f64.powf(6.0 / 20.0) - 1.0);
            assert!(
                (gain_left / plain_left - expected).abs() < 0.01,
                "phase {phase_mode}, mix {mix}: gained {gain_left}, plain {plain_left}"
            );
            assert!((gain_right / plain_right - expected).abs() < 0.01);
        }
    }
}

/// Pearson correlation of two equal-length windows.
fn correlation(a: &[f64], b: &[f64]) -> f64 {
    let n = a.len().min(b.len()) as f64;
    let mean_a = a.iter().sum::<f64>() / n;
    let mean_b = b.iter().sum::<f64>() / n;
    let mut covariance = 0.0;
    let mut variance_a = 0.0;
    let mut variance_b = 0.0;
    for (x, y) in a.iter().zip(b) {
        covariance += (x - mean_a) * (y - mean_b);
        variance_a += (x - mean_a) * (x - mean_a);
        variance_b += (y - mean_b) * (y - mean_b);
    }
    covariance / (variance_a * variance_b).sqrt()
}

fn reverb_fx(size: f64, damp: f64) -> SynthFx {
    let mut fx = SynthFx::new(SynthFxType::Reverb);
    fx.set_param("size", size);
    fx.set_param("damp", damp);
    fx.set_param("predelay", 0.0);
    fx.set_param("width", 1.0);
    fx.set_param("mix", 1.0);
    fx
}

fn reverb_chain(size: f64, damp: f64) -> SynthFxChain {
    let mut chain = SynthFxChain::new();
    chain.sync_from_patch(&[reverb_fx(size, damp)]);
    chain
}

/// Band-limited noise burst -> reverb; returns the fitted -60 dB decay time.
fn noise_band_rt60(size: f64, band: usize) -> f64 {
    let mut chain = reverb_chain(size, 0.0);
    let burst = 24_000usize;
    let total = burst + 48_000 * 8;
    let low = low_pass(REVERB_BAND_HZ[0], LR4_STAGE_Q, 48_000.0);
    let high = high_pass(REVERB_BAND_HZ[1], LR4_STAGE_Q, 48_000.0);
    let mut states = [BiquadState::default(); 4];
    let mut seed = 0x51ed_270b_9a3c_1f77u64;
    let mut tail = Vec::with_capacity(total - burst);
    for frame in 0..total {
        let mut input = noise(&mut seed);
        for stage in 0..2 {
            input = match band {
                0 => states[stage].process(&low, input),
                1 => {
                    let value = states[stage].process(&low, input);
                    states[stage + 2].process(&high, value)
                }
                _ => states[stage + 2].process(&high, input),
            };
        }
        let input = if frame < burst { input * 0.35 } else { 0.0 };
        let [left, _] = chain.process(input, input, 48_000.0);
        if frame >= burst {
            tail.push(left);
        }
    }
    let window = 2_400;
    let hop = 1_200;
    let mut points = Vec::new();
    let mut start = 0;
    while start + window <= tail.len() {
        let rms = rms_of(&tail[start..start + window]);
        points.push((start as f64 / 48_000.0, 20.0 * rms.max(1e-15).log10()));
        start += hop;
    }
    let peak = points
        .iter()
        .map(|point| point.1)
        .fold(f64::NEG_INFINITY, f64::max);
    let fitted: Vec<_> = points
        .iter()
        .copied()
        .filter(|point| point.1 <= peak - 5.0 && point.1 >= peak - 25.0)
        .collect();
    assert!(fitted.len() >= 3, "band {band} decay is too short to fit");
    let count = fitted.len() as f64;
    let mean_time = fitted.iter().map(|point| point.0).sum::<f64>() / count;
    let mean_db = fitted.iter().map(|point| point.1).sum::<f64>() / count;
    let slope = fitted
        .iter()
        .map(|point| (point.0 - mean_time) * (point.1 - mean_db))
        .sum::<f64>()
        / fitted
            .iter()
            .map(|point| (point.0 - mean_time).powi(2))
            .sum::<f64>();
    -60.0 / slope
}

#[test]
fn reverb_size_maps_to_the_pinned_rt60_table() {
    let table = [
        (0.0, 0.585),
        (0.1, 0.772),
        (0.2, 1.019),
        (0.3, 1.344),
        (0.4, 1.773),
        (0.5, 2.340),
        (0.6, 3.088),
        (0.7, 4.074),
        (0.8, 5.376),
        (0.9, 7.094),
        (1.0, 9.360),
    ];
    for (size, seconds) in table {
        assert!(
            (reverb_rt60_mid(size) - seconds).abs() < 0.01,
            "size {size}: {} vs {seconds}",
            reverb_rt60_mid(size)
        );
    }
    for pair in table.windows(2) {
        assert!(reverb_rt60_mid(pair[1].0) > reverb_rt60_mid(pair[0].0));
    }
    // No band may reach unity: the loop always loses energy.
    let delay = 0.037;
    for size in [0.0, 0.5, 1.0] {
        let mid = reverb_rt60_mid(size);
        assert!(reverb_band_gain(mid * REVERB_LOW_RATIO, delay) < 1.0);
        assert!(reverb_band_gain(mid, delay) < 1.0);
        assert!(reverb_band_gain(mid * REVERB_HIGH_RATIO, delay) < 1.0);
    }
}

#[test]
fn reverb_rt60_is_pinned_per_band_at_three_sizes() {
    let sizes = [0.25f64, 0.5, 0.6];
    for size in sizes {
        let mid_target = reverb_rt60_mid(size);
        let low = noise_band_rt60(size, 0);
        let mid = noise_band_rt60(size, 1);
        let high = noise_band_rt60(size, 2);
        assert!(
            (mid - mid_target).abs() < mid_target * 0.12,
            "size {size} mid {mid:.3} vs {mid_target:.3}"
        );
        assert!(
            (low - mid_target * REVERB_LOW_RATIO).abs() < mid_target * 0.18,
            "size {size} low {low:.3}"
        );
        assert!(
            (high - mid_target * REVERB_HIGH_RATIO).abs() < mid_target * 0.25,
            "size {size} high {high:.3}"
        );
        assert!(low > mid * 0.95, "size {size}: low {low:.3} mid {mid:.3}");
        assert!(
            high < mid * 0.85,
            "size {size}: high {high:.3} mid {mid:.3}"
        );
    }
}

#[test]
fn reverb_tail_is_stereo_decorrelated() {
    let mut chain = reverb_chain(0.6, 0.4);
    let mut seed = 0xabcd_ef01_2345_6789u64;
    let mut left = Vec::new();
    let mut right = Vec::new();
    for frame in 0..(48_000 * 4) {
        let input = if frame < 24_000 {
            noise(&mut seed) * 0.25
        } else {
            0.0
        };
        let [l, r] = chain.process(input, input, 48_000.0);
        if frame >= 48_000 {
            left.push(l);
            right.push(r);
        }
    }
    let correlation = correlation(&left, &right);
    assert!(
        correlation.abs() < 0.10,
        "tail correlation {correlation:.3}"
    );
    let left_rms = rms_of(&left);
    let right_rms = rms_of(&right);
    let balance = 20.0 * (left_rms / right_rms).log10();
    assert!(balance.abs() < 1.5, "channel balance {balance:+.2} dB");
    assert!(left_rms > 1e-4);
}

#[test]
fn reverb_damping_filter_does_not_detune_the_tail() {
    // The damping stage is a static one-pole; a real filter cannot shift a
    // tone, but the test pins it against a future modulated design.
    let damping = |damp: f64, input: f64, state: &mut f64| {
        let pole = damp * (-TAU * REVERB_DAMP_HZ / 48_000.0).exp();
        let output = input * (1.0 - pole) + *state * pole;
        *state = output;
        output
    };
    for damp in [0.2, 0.5, 0.9] {
        let mut state = 0.0;
        let mut crossings = 0;
        let mut previous = 0.0;
        let mut count = 0;
        for frame in 0..48_000 {
            let input = (TAU * 1_000.0 * frame as f64 / 48_000.0).sin();
            let output = damping(damp, input, &mut state);
            if frame > 4_800 {
                if previous <= 0.0 && output > 0.0 {
                    crossings += 1;
                }
                previous = output;
                count += 1;
            }
        }
        let frequency = crossings as f64 * 48_000.0 / count as f64;
        assert!(
            (frequency - 1_000.0).abs() < 0.5,
            "damp {damp}: {frequency:.2} Hz"
        );
    }
    // The tank delays are fixed integers, so the tail cannot be detuned by
    // a time-varying read.
    let mut state = ReverbState::new();
    let lengths = state.lengths;
    let mut fx = SynthFx::new(SynthFxType::Reverb);
    fx.set_param("size", 0.6);
    fx.set_param("damp", 0.9);
    fx.set_param("mix", 1.0);
    let module = FxModule::from_patch(&fx, 0);
    for _ in 0..4_800 {
        state.process(0.25, -0.25, &module, 48_000.0);
    }
    assert_eq!(state.lengths, lengths);
}

#[test]
fn reverb_predelay_is_sample_exact() {
    let onset = |predelay: f64| {
        let mut chain = SynthFxChain::new();
        let mut fx = reverb_fx(0.4, 0.0);
        fx.set_param("predelay", predelay);
        chain.sync_from_patch(&[fx]);
        for frame in 0..48_000 {
            let input = if frame == 0 { 1.0 } else { 0.0 };
            let [left, _] = chain.process(input, input, 48_000.0);
            if left.abs() > 1e-12 {
                return frame;
            }
        }
        usize::MAX
    };
    let short = onset(0.05);
    let long = onset(0.15);
    assert_eq!(long - short, 4_800);
    assert!(short < 48_000 && long < 48_000);
}

#[test]
fn reverb_wet_zero_is_a_bit_exact_bypass() {
    let mut fx = reverb_fx(0.35, 0.3377);
    fx.set_param("mix", 0.0);
    let mut chain = SynthFxChain::new();
    chain.sync_from_patch(&[fx]);
    let mut seed = 0xfeed_face_1234_5678u64;
    for _ in 0..48_000 {
        let input = noise(&mut seed) * 0.5;
        assert_eq!(chain.process(input, -input, 48_000.0), [input, -input]);
    }
}

#[test]
fn reverb_reports_zero_latency_and_passes_the_dry_path() {
    let fx = reverb_fx(0.5, 0.4);
    assert_eq!(fx_rack_latency(std::slice::from_ref(&fx), 48_000.0), 0);
    let mut chain = SynthFxChain::new();
    chain.sync_from_patch(&[fx]);
    assert_eq!(chain.latency_samples(), 0);
    // A wet-0 module is a bit-exact bypass: the tank is not on the dry path.
    let mut bypass = reverb_fx(0.5, 0.4);
    bypass.set_param("mix", 0.0);
    let mut chain = SynthFxChain::new();
    chain.sync_from_patch(&[bypass]);
    assert_eq!(chain.process(1.0, -0.5, 48_000.0), [1.0, -0.5]);
}

#[test]
fn reverb_long_burst_decays_at_the_extremes() {
    let mut chain = SynthFxChain::new();
    let mut fx = reverb_fx(1.0, 1.0);
    fx.set_param("predelay", 0.2);
    chain.sync_from_patch(&[fx]);
    let mut seed = 0x0bad_c0de_dead_beefu64;
    let mut peak = 0.0f64;
    let mut windows = Vec::new();
    let mut second_rms = 0.0f64;
    let mut second_count = 0;
    let mut last = 0.0f64;
    for frame in 0..(31 * 48_000) {
        let input = if frame < 48_000 {
            noise(&mut seed) * 0.5
        } else {
            0.0
        };
        let [left, right] = chain.process(input, input, 48_000.0);
        assert!(left.is_finite() && right.is_finite());
        peak = peak.max(left.abs()).max(right.abs());
        if frame >= 48_000 {
            second_rms += left * left;
            second_count += 1;
            if frame >= 30 * 48_000 {
                last = last.max(left.abs());
            }
            if second_count == 48_000 {
                windows.push((second_rms / 48_000.0).sqrt());
                second_rms = 0.0;
                second_count = 0;
            }
        }
    }
    assert!(peak < 2.0, "peak {peak}");
    assert!(last < 1e-6, "tail still at {last:.3e} after 30 s");
    for pair in windows.windows(2) {
        assert!(
            pair[1] <= pair[0] * 1.25 + 1e-12,
            "decay stalled: {:.3e} -> {:.3e}",
            pair[0],
            pair[1]
        );
    }
}

#[test]
fn reverb_has_no_dc_buildup() {
    let mut chain = reverb_chain(1.0, 1.0);
    let mut last = 0.0f64;
    for frame in 0..(31 * 48_000) {
        let input = if frame < 48_000 { 0.5 } else { 0.0 };
        let [left, _] = chain.process(input, input, 48_000.0);
        if frame >= 30 * 48_000 {
            last = last.max(left.abs());
        }
    }
    assert!(last < 1e-6, "DC residue {last:.3e} after 30 s");
}

#[test]
fn reverb_buffer_budget_is_pinned() {
    let state = ReverbState::new();
    assert_eq!(state.allocated_bytes(), 1_223_936);
    let chain = SynthFxChain::new();
    assert!(
        chain.reverbs.is_empty(),
        "an empty rack allocates no reverb pools until synced"
    );
    // Processing never resizes the buffers.
    let mut chain = reverb_chain(0.6, 0.4);
    assert_eq!(chain.reverbs.len(), 1);
    for _ in 0..4_800 {
        chain.process(0.1, -0.1, 48_000.0);
    }
    assert_eq!(chain.reverbs[0].allocated_bytes(), 1_223_936);
    // Every rate snaps to a prime that still fits the 96 kHz capacity.
    let mut state = ReverbState::new();
    for rate in [44_100.0, 48_000.0, 96_000.0] {
        state.prepare(rate);
        for line in 0..REVERB_TOTAL_LINES {
            assert!(is_prime(state.lengths[line]), "rate {rate} line {line}");
            assert!(state.lengths[line] <= state.lines[line].len());
        }
    }
}

fn reset_probe_fx(fx_type: SynthFxType) -> SynthFx {
    let mut fx = SynthFx::new(fx_type);
    // Low normalized time controls and feedback expose stale delay histories.
    match fx_type {
        SynthFxType::Delay => {
            fx.set_param("time", 0.005);
            fx.set_param("feedback", 0.6);
            fx.set_param("mix", 0.7);
        }
        SynthFxType::Reverb => {
            fx.set_param("predelay", 0.0);
            fx.set_param("mix", 0.7);
        }
        SynthFxType::Bode => {
            fx.set_param("shift", 40.0);
            fx.set_param("feedback", 0.5);
            fx.set_param("delay", 0.005);
        }
        SynthFxType::Eq3 => {
            fx.set_param("low", 6.0);
            fx.set_param("high", -3.0);
        }
        SynthFxType::Multiband => {
            fx.set_param("lookahead", 2.0);
            fx.set_param("band1_threshold", -18.0);
            fx.set_param("band1_ratio", 4.0);
        }
        _ => {}
    }
    fx
}

#[test]
fn reset_restores_fresh_output_for_every_effect_without_heap_operations() {
    for fx_type in SynthFxType::ALL {
        let fx = reset_probe_fx(fx_type);
        let mut used = SynthFxChain::new();
        let mut fresh = SynthFxChain::new();
        let rate = 44_100.0;
        used.sample_rate = rate;
        fresh.sample_rate = rate;
        used.sync_from_patch(std::slice::from_ref(&fx));
        fresh.sync_from_patch(std::slice::from_ref(&fx));
        for frame in 0..4096 {
            let input = 0.5 * (frame as f64 * 0.13).sin() + if frame == 0 { 0.4 } else { 0.0 };
            used.process(input, -input * 0.7, rate);
        }
        // Exercise base restoration as well as the history reset. The first
        // process call applies these live controls to any prepared processors.
        used.set_module_param(0, "mix", 0.1);
        used.set_module_param(0, "limiter", 0.0);
        used.set_module_param(0, "phase_mode", 2.0);
        used.set_module_param(0, "lookahead", 8.0);
        used.process(0.3, -0.2, rate);
        let operations = crate::test_alloc::operations(|| used.reset());
        assert_eq!(
            operations, 0,
            "reset allocated or freed memory for {fx_type:?}"
        );
        assert!(!used.tail_active(), "pending tail for {fx_type:?}");
        assert_eq!(
            used.latency_samples(),
            fresh.latency_samples(),
            "{fx_type:?}"
        );
        assert_eq!(used.tail_samples, fresh.tail_samples, "{fx_type:?}");
        assert_eq!(
            used.modules[0].values, fresh.modules[0].values,
            "{fx_type:?}"
        );
        for frame in 0..8192 {
            let input = if frame < 256 {
                0.2 * (frame as f64 * 0.19).cos()
            } else {
                0.0
            };
            let actual = used.process(input, input * 0.3, rate);
            let expected = fresh.process(input, input * 0.3, rate);
            assert_eq!(actual, expected, "{fx_type:?} frame {frame}");
        }
    }
}

#[test]
fn multiband_global_threshold_updates_down_knees_in_place() {
    let mut routed = SynthFx::new(SynthFxType::Multiband);
    for (name, value) in [
        ("band1_threshold", -23.0),
        ("band1_threshold_below", -36.0),
        ("band1_ratio", 4.0),
        ("band1_ratio_below", 2.0),
        ("band1_range", 60.0),
        ("band2_threshold", -13.0),
        ("band2_threshold_below", -28.0),
        ("band2_ratio", 4.0),
        ("band2_ratio_below", 2.0),
        ("band2_range", 60.0),
    ] {
        routed.set_param(name, value);
    }
    let mut fixed = routed.clone();
    // A patch without the fader entry still addresses its authored knees.
    fixed.params.retain(|(name, _)| name != "global_threshold");
    let ceiling = oc_dsp::multiband::MAX_THRESHOLD_DB;
    fixed.set_param("band1_threshold", ceiling - 2.25 * (ceiling + 23.0));
    fixed.set_param("band1_threshold_below", ceiling - 2.25 * (ceiling + 36.0));
    fixed.set_param("band2_threshold", ceiling - 2.25 * (ceiling + 13.0));
    fixed.set_param("band2_threshold_below", ceiling - 2.25 * (ceiling + 28.0));
    let mut live = SynthFxChain::new();
    live.sync_from_patch(&[routed]);
    let mut authored = SynthFxChain::new();
    authored.sync_from_patch(&[fixed]);
    let operations = crate::test_alloc::operations(|| {
        live.set_module_param(0, "global_threshold", 0.75);
        for frame in 0..8_192 {
            let time = frame as f64 / 48_000.0;
            let input = 0.2 * (std::f64::consts::TAU * 75.0 * time).sin()
                + 0.05 * (std::f64::consts::TAU * 800.0 * time).sin();
            assert_eq!(
                live.process(input, input, 48_000.0),
                authored.process(input, input, 48_000.0)
            );
        }
    });
    assert_eq!(operations, 0);

    // Below midpoint (global_threshold < 0.5), downward knees rise toward the
    // ceiling while upward knees stay at their authored thresholds instead of
    // lifting above 0 dBFS.
    let mut low_routed = SynthFx::new(SynthFxType::Multiband);
    low_routed.set_param("extended_gain_range", 1.0);
    low_routed.set_param("global_threshold", 0.085);
    low_routed.set_param("band2_threshold", -15.0);
    low_routed.set_param("band2_threshold_below", -28.0);
    low_routed.set_param("band2_ratio", 4.0);
    low_routed.set_param("band2_ratio_below", 4.0);
    low_routed.set_param("band2_range", 60.0);
    low_routed.set_param("band2_knee", 0.0);
    let mut low_fixed = low_routed.clone();
    low_fixed
        .params
        .retain(|(name, _)| name != "global_threshold");
    let low_scale = (0.085 / MULTIBAND_THRESHOLD_MIDPOINT).powi(2);
    low_fixed.set_param("band2_threshold", ceiling - low_scale * (ceiling - (-15.0)));
    let mut low_live = SynthFxChain::new();
    low_live.sync_from_patch(&[low_routed]);
    let mut low_authored = SynthFxChain::new();
    low_authored.sync_from_patch(&[low_fixed]);
    for frame in 0..4_096 {
        let x = 0.08 * (TAU * 800.0 * frame as f64 / 48_000.0).sin();
        assert_eq!(
            low_live.process(x, x, 48_000.0),
            low_authored.process(x, x, 48_000.0)
        );
    }
}

#[test]
fn reset_discards_an_observed_tail_and_is_idempotent() {
    let mut chain = SynthFxChain::new();
    let fx = [
        reset_probe_fx(SynthFxType::Delay),
        reset_probe_fx(SynthFxType::Reverb),
        reset_probe_fx(SynthFxType::Conv),
    ];
    chain.sync_from_patch(&fx);
    let mut tail_peak = 0.0f64;
    for frame in 0..12_000 {
        let input = if frame == 0 { 1.0 } else { 0.0 };
        let output = chain.process(input, input, 48_000.0);
        if frame >= 4096 {
            tail_peak = tail_peak.max(output[0].abs()).max(output[1].abs());
        }
    }
    assert!(tail_peak > 1e-8, "fixture must produce a real pending tail");
    assert!(chain.tail_active());
    assert_eq!(
        crate::test_alloc::operations(|| {
            chain.reset();
            chain.reset();
        }),
        0
    );
    assert!(!chain.tail_active());
    for frame in 0..12_000 {
        assert_eq!(
            chain.process(0.0, 0.0, 48_000.0),
            [0.0, 0.0],
            "frame {frame}"
        );
    }
}

#[test]
fn reset_keeps_prepared_storage_and_convolution_ir() {
    let mut chain = SynthFxChain::new();
    let fx = [
        reset_probe_fx(SynthFxType::Conv),
        reset_probe_fx(SynthFxType::Delay),
        reset_probe_fx(SynthFxType::Multiband),
        reset_probe_fx(SynthFxType::Compressor),
    ];
    chain.sample_rate = 96_000.0;
    chain.sync_from_patch(&fx);
    for frame in 0..512 {
        chain.process(if frame == 0 { 1.0 } else { 0.0 }, 0.0, 96_000.0);
    }
    let convolution = &chain.convolutions[0];
    let ir_taps = convolution.left.taps.to_vec();
    let ir_spectra: Vec<_> = convolution
        .left
        .spectra_re
        .iter()
        .zip(convolution.left.spectra_im.iter())
        .map(|(&re, &im)| (re, im))
        .collect();
    let ir_identity = (
        convolution.ir_rate,
        convolution.ir_preset,
        convolution.left.ir_samples,
    );
    let storage = (
        convolution.left.taps.as_ptr(),
        convolution.left.spectra_re.as_ptr(),
        convolution.left.history_re.as_ptr(),
        chain.delays[0].left.as_ptr(),
        chain.delays[0].taps.unwrap().as_ptr(),
        chain.multibands[2].compressor.as_deref().unwrap() as *const MultibandCompressor,
        chain.compressors[3].compander.as_deref().unwrap() as *const Compander,
    );
    assert_eq!(crate::test_alloc::operations(|| chain.reset()), 0);
    let convolution = &chain.convolutions[0];
    assert_eq!(
        storage,
        (
            convolution.left.taps.as_ptr(),
            convolution.left.spectra_re.as_ptr(),
            convolution.left.history_re.as_ptr(),
            chain.delays[0].left.as_ptr(),
            chain.delays[0].taps.unwrap().as_ptr(),
            chain.multibands[2].compressor.as_deref().unwrap() as *const MultibandCompressor,
            chain.compressors[3].compander.as_deref().unwrap() as *const Compander,
        )
    );
    assert_eq!(
        ir_identity,
        (
            convolution.ir_rate,
            convolution.ir_preset,
            convolution.left.ir_samples
        )
    );
    assert_eq!(convolution.left.taps.as_ref(), ir_taps.as_slice());
    for ((&re, &im), expected) in convolution
        .left
        .spectra_re
        .iter()
        .zip(convolution.left.spectra_im.iter())
        .zip(ir_spectra)
    {
        assert_eq!((re, im), expected);
    }
    assert_eq!(chain.sample_rate, 96_000.0);
}

#[test]
fn three_time_effects_match_three_independent_racks_without_runtime_allocation() {
    for fx_type in [
        SynthFxType::Delay,
        SynthFxType::Reverb,
        SynthFxType::Chorus,
        SynthFxType::Flanger,
        SynthFxType::Bode,
        SynthFxType::Conv,
    ] {
        let modules: Vec<_> = (0..3)
            .map(|index| {
                let mut fx = reset_probe_fx(fx_type);
                fx.set_param("mix", 0.4 + index as f64 * 0.2);
                fx.set_param("time", 0.005 + index as f64 * 0.002);
                fx.set_param("rate", 0.2 + index as f64 * 0.3);
                fx.set_param("size", 0.2 + index as f64 * 0.15);
                fx
            })
            .collect();
        let mut combined = SynthFxChain::new();
        combined.sync_from_patch(&modules);
        assert_eq!(
            combined.modules[..3]
                .iter()
                .map(|module| module.time_slot)
                .collect::<Vec<_>>(),
            vec![0, 1, 2]
        );
        let mut independent: Vec<_> = modules
            .iter()
            .map(|fx| {
                let mut chain = SynthFxChain::new();
                chain.sync_from_patch(std::slice::from_ref(fx));
                chain
            })
            .collect();
        // The delay time is a normalized logarithmic control. Cover all
        // three wet arrivals as well as their fixed dry-path latencies.
        let frames = if fx_type == SynthFxType::Delay {
            combined.latency_samples()
                + modules
                    .iter()
                    .map(|fx| {
                        delay_time_samples(fx.param("time").unwrap(), 48_000.0).ceil() as usize
                    })
                    .sum::<usize>()
                + 1024
        } else {
            6144
        };
        let mut output_peak = 0.0f64;
        let mut late_peak = 0.0f64;
        let operations = crate::test_alloc::operations(|| {
            for frame in 0..frames {
                let left = if frame < 512 {
                    0.2 * (frame as f64 * 0.17).sin()
                } else {
                    0.0
                };
                let right = if frame == 1777 { 0.4 } else { left * -0.7 };
                let actual = combined.process(left, right, 48_000.0);
                let peak = actual[0].abs().max(actual[1].abs());
                output_peak = output_peak.max(peak);
                if frame >= frames - 1024 {
                    late_peak = late_peak.max(peak);
                }
                let mut expected = [left, right];
                for chain in &mut independent {
                    expected = chain.process(expected[0], expected[1], 48_000.0);
                }
                assert_eq!(actual, expected, "{fx_type:?} frame {frame}");
            }
        });
        assert_eq!(operations, 0, "runtime heap operations for {fx_type:?}");
        assert!(output_peak > 1e-8, "{fx_type:?} probe must produce audio");
        if fx_type == SynthFxType::Delay {
            assert!(
                late_peak > 1e-8,
                "delay probe must reach the final wet arrival"
            );
        }
        assert_eq!(crate::test_alloc::operations(|| combined.reset()), 0);
        for _ in 0..512 {
            assert_eq!(combined.process(0.0, 0.0, 48_000.0), [0.0, 0.0]);
        }
    }
}

#[test]
fn every_rack_slot_can_own_an_independent_time_effect() {
    let modules = vec![SynthFx::new(SynthFxType::Flanger); MAX_SYNTH_FX];
    let mut chain = SynthFxChain::new();
    chain.sync_from_patch(&modules);
    assert_eq!(chain.flangers.len(), MAX_SYNTH_FX);
    for (slot, module) in chain.modules.iter().enumerate() {
        assert_eq!(module.time_slot, slot);
    }
    for (index, first) in chain.flangers.iter().enumerate() {
        for second in &chain.flangers[index + 1..] {
            assert_ne!(first.left.as_ptr(), second.left.as_ptr());
            assert_ne!(first.right.as_ptr(), second.right.as_ptr());
        }
    }
    assert_eq!(
        crate::test_alloc::operations(|| {
            for _ in 0..64 {
                chain.process(0.1, -0.1, 48_000.0);
            }
            chain.reset();
        }),
        0
    );
}

#[test]
fn time_state_capacity_is_retained_across_topology_changes() {
    let modules = vec![reset_probe_fx(SynthFxType::Reverb); 3];
    let mut mixed = modules.clone();
    mixed[1] = reset_probe_fx(SynthFxType::Chorus);
    let mut chain = SynthFxChain::new();
    // Pre-warm both pools so the topology-swap check proves retained capacity
    // is reused without allocating on subsequent swaps.
    chain.sync_from_patch(&mixed);
    chain.sync_from_patch(&modules);
    for frame in 0..4096 {
        chain.process(if frame == 0 { 1.0 } else { 0.0 }, 0.3, 48_000.0);
    }
    let pointers: Vec<_> = chain
        .reverbs
        .iter()
        .map(|state| state.lines[0].as_ptr())
        .collect();
    let capacity = chain.reverbs.capacity();
    let allocations = crate::test_alloc::operations(|| {
        chain.sync_from_patch(&modules[..1]);
        chain.sync_from_patch(&mixed);
        chain.sync_from_patch(&modules);
    });
    assert_eq!(allocations, 0);
    assert_eq!(chain.reverbs.capacity(), capacity);
    assert_eq!(chain.reverbs.len(), 3);
    assert_eq!(
        chain
            .reverbs
            .iter()
            .map(|state| state.lines[0].as_ptr())
            .collect::<Vec<_>>(),
        pointers
    );
    assert!(!chain.tail_active());
    for _ in 0..4096 {
        assert_eq!(chain.process(0.0, 0.0, 48_000.0), [0.0, 0.0]);
    }
    let mut fresh = SynthFxChain::new();
    fresh.sync_from_patch(&modules);
    for frame in 0..1024 {
        let input = if frame < 64 { 0.2 } else { 0.0 };
        assert_eq!(
            chain.process(input, -input, 48_000.0),
            fresh.process(input, -input, 48_000.0)
        );
    }
}

#[test]
fn parameter_only_sync_keeps_time_histories_without_heap_operations() {
    let mut modules = vec![reset_probe_fx(SynthFxType::Delay); 3];
    let mut edited = SynthFxChain::new();
    let mut continuous = SynthFxChain::new();
    edited.sync_from_patch(&modules);
    continuous.sync_from_patch(&modules);
    // Change the control just before the first echo can traverse the full
    // rack. A fixed short window could finish before even the dry latency.
    let warmup = edited.latency_samples()
        + delay_time_samples(modules[0].param("time").unwrap(), 48_000.0).ceil() as usize
        - 64;
    for frame in 0..warmup {
        let input = if frame < 128 { 0.4 } else { 0.0 };
        edited.process(input, input, 48_000.0);
        continuous.process(input, input, 48_000.0);
    }
    modules[2].set_param("mix", 0.9);
    continuous.set_module_param(2, "mix", 0.9);
    assert_eq!(
        crate::test_alloc::operations(|| edited.sync_from_patch(&modules)),
        0
    );
    assert!(edited.tail_active());
    let mut peak = 0.0f64;
    for frame in 0..4096 {
        let actual = edited.process(0.0, 0.0, 48_000.0);
        let expected = continuous.process(0.0, 0.0, 48_000.0);
        peak = peak.max(actual[0].abs());
        assert_eq!(actual, expected, "frame {frame}");
    }
    assert!(
        peak > 1e-8,
        "parameter editing should preserve an audible tail"
    );
}

#[test]
fn rack_layout_aligns_nested_siblings_and_skips_disabled_or_bypassed_children() {
    let rate = 48_000.0;
    let mut outer = SynthFx::new(SynthFxType::ParallelRack);
    outer.set_param("count1", 2.0);
    outer.set_param("count2", 1.0);
    outer.set_param("gain1", 0.5);
    outer.set_param("gain2", 0.5);
    let mut inner = SynthFx::new(SynthFxType::SplitMs);
    inner.set_param("count1", 1.0);
    let mut bode = SynthFx::new(SynthFxType::Bode);
    bode.set_param("mix", 0.0);
    let mut distortion = SynthFx::new(SynthFxType::Distortion);
    distortion.set_param("mix", 0.0);
    let mut modules = [outer, inner, bode.clone(), distortion, bode];
    let mut chain = SynthFxChain::new();
    modules[0].enabled = false;
    chain.sync_from_patch(&modules);
    chain.prepare_live(rate);

    let check = |chain: &mut SynthFxChain, modules: &[SynthFx], latency, gain| {
        assert_eq!(fx_rack_latency(modules, rate), latency);
        assert_eq!(chain.latency_samples(), latency);
        let operations = crate::test_alloc::operations(|| {
            chain.reset();
            for frame in 0..=latency + 1 {
                let input = if frame == 0 { [0.25, -0.125] } else { [0.0; 2] };
                let expected = if frame == latency {
                    [0.25 * gain, -0.125 * gain]
                } else {
                    [0.0; 2]
                };
                assert_eq!(
                    chain.process(input[0], input[1], rate),
                    expected,
                    "frame {frame}"
                );
            }
        });
        assert_eq!(operations, 0);
    };
    check(&mut chain, &modules, QUADRATURE_LATENCY, 1.0);

    modules[0].enabled = true;
    assert_eq!(
        crate::test_alloc::operations(|| chain.sync_live_parameter(0, "enabled", &modules[0])),
        0
    );
    check(
        &mut chain,
        &modules,
        DISTORTION_LATENCY + QUADRATURE_LATENCY,
        1.0,
    );
    modules[0].set_param("gain2", 0.0);
    chain.sync_live_parameter(0, "gain2", &modules[0]);
    check(&mut chain, &modules, 2 * QUADRATURE_LATENCY, 0.5);
    modules[1].set_param("bypass1", 1.0);
    chain.sync_live_parameter(1, "bypass1", &modules[1]);
    check(&mut chain, &modules, QUADRATURE_LATENCY, 0.5);
}

#[test]
fn rack_bode_mixes_coincident_wet_and_dry_and_reports_fixed_latency() {
    let rate = 48_000.0;
    for mix in [0.0, 0.25, 0.5, 1.0] {
        for enabled in [false, true] {
            let mut module = SynthFx::new(SynthFxType::Bode);
            module.enabled = enabled;
            module.set_param("mix", mix);
            let mut chain = SynthFxChain::new();
            chain.sync_from_patch(std::slice::from_ref(&module));
            let latency = if enabled { QUADRATURE_LATENCY } else { 0 };
            assert_eq!(fx_rack_latency(&[module], rate), latency);
            assert_eq!(chain.latency_samples(), latency);
            for frame in 0..=2 * QUADRATURE_LATENCY {
                let impulse = if frame == 0 { [0.5, -0.25] } else { [0.0; 2] };
                let compensated_reference = if frame == latency {
                    [0.5, -0.25]
                } else {
                    [0.0; 2]
                };
                let actual = chain.process(impulse[0], impulse[1], rate);
                assert_eq!(actual, compensated_reference, "mix {mix}, frame {frame}");
            }
        }
    }
}

#[test]
fn rack_wet_zero_serial_dry_delays_play_out_before_the_idle_shortcut() {
    let rate = 48_000.0;
    let modules = [
        SynthFxType::Delay,
        SynthFxType::Conv,
        SynthFxType::Distortion,
        SynthFxType::Bode,
    ]
    .map(|kind| {
        let mut module = SynthFx::new(kind);
        module.set_param("mix", 0.0);
        module
    });
    let mut chain = SynthFxChain::new();
    chain.sync_from_patch(&modules);
    let latency =
        delay_latency_samples(rate) + CONV_LATENCY + DISTORTION_LATENCY + QUADRATURE_LATENCY;
    assert_eq!(chain.latency_samples(), latency);
    assert_eq!(chain.tail_samples as usize, latency);
    let operations = crate::test_alloc::operations(|| {
        assert_eq!(chain.process(0.125, -0.25, rate), [0.0; 2]);
        for frame in 1..=latency {
            assert!(chain.tail_active(), "queued frame {frame}");
            let expected = if frame == latency {
                [0.125, -0.25]
            } else {
                [0.0; 2]
            };
            assert_eq!(chain.process(0.0, 0.0, rate), expected, "frame {frame}");
        }
        assert!(!chain.tail_active());
        // An idle renderer can now skip a gap without replaying old samples.
        for _ in 0..latency {
            assert_eq!(chain.process(0.0, 0.0, rate), [0.0; 2]);
        }
    });
    assert_eq!(operations, 0);
}

#[test]
fn rack_serial_convolution_keeps_both_predelays_and_complete_impulse_responses() {
    let rate = 48_000.0;
    let mut conv = SynthFx::new(SynthFxType::Conv);
    conv.set_param("size", 0.5);
    conv.set_param("mix", 1.0);
    conv.set_param("damp", 0.0);
    conv.set_param("predelay", 0.2);
    let modules = [conv.clone(), conv];
    let mut chain = SynthFxChain::new();
    chain.sync_from_patch(&modules);
    let mut continuous = SynthFxChain::new();
    continuous.sync_from_patch(&modules);
    let end = 2 * (CONV_LATENCY + 9_600 + 19_200 - 1);
    assert_eq!(chain.tail_samples as usize, end);
    let mut late_peak = 0.0_f64;
    let operations = crate::test_alloc::operations(|| {
        for frame in 0..=end + 256 {
            let input = if frame == 0 { 0.5 } else { 0.0 };
            let expected = continuous.process(input, input, rate);
            if frame == 0 || chain.tail_active() {
                assert_eq!(chain.process(input, input, rate), expected, "frame {frame}");
                if frame > 19_328 {
                    late_peak = late_peak.max(expected[0].abs());
                }
            } else {
                assert!(frame > end);
                assert!(expected.iter().all(|sample| sample.abs() < 1e-10));
            }
        }
    });
    assert_eq!(operations, 0);
    assert!(late_peak > 1e-4);
}

#[test]
fn direct_output_uses_live_rack_latency_and_reset_discards_pending_samples() {
    let mut compressor = SynthFx::new(SynthFxType::Compressor);
    let mut chain = SynthFxChain::new();
    chain.sync_from_patch(std::slice::from_ref(&compressor));
    chain.prepare_direct_output(true);
    chain.prepare_live(48_000.0);
    let latency = chain.latency_samples();
    assert!(latency > 0);
    let silence = [0.0; 2];
    let sends = [silence; 2];
    let impulse = [0.25, -0.5];
    let process = |chain: &mut SynthFxChain, direct: [f64; 2]| {
        chain.process_with_sends(silence, sends, direct, 48_000.0)
    };

    let operations = crate::test_alloc::operations(|| {
        assert_eq!(process(&mut chain, impulse), silence);
        for _ in 1..latency {
            assert_eq!(process(&mut chain, silence), silence);
        }
        assert_eq!(process(&mut chain, silence), impulse);

        assert_eq!(process(&mut chain, impulse), silence);
        chain.reset();
        for _ in 0..=latency {
            assert_eq!(process(&mut chain, silence), silence);
        }

        assert_eq!(process(&mut chain, impulse), silence);
        compressor.set_param("limiter", 0.0);
        chain.sync_live_parameter(0, "limiter", &compressor);
        assert_eq!(chain.latency_samples(), 0);
        assert_eq!(process(&mut chain, impulse), impulse);
        compressor.set_param("limiter", 1.0);
        chain.sync_live_parameter(0, "limiter", &compressor);
        assert_eq!(chain.latency_samples(), latency);
        for _ in 0..=latency {
            assert_eq!(process(&mut chain, silence), silence);
        }
    });
    assert_eq!(operations, 0);
}

#[test]
fn peak_filter_shapes_its_center_and_passes_both_outer_bands() {
    let measure = |frequency: f64, resonance: f64| {
        let mut filter = SynthFx::new(SynthFxType::Filter);
        filter.set_param("mode", 4.0);
        filter.set_param("cutoff", 800.0);
        filter.set_param("resonance", resonance);
        let mut chain = SynthFxChain::new();
        chain.sync_from_patch(&[filter]);
        let mut energy = 0.0;
        for index in 0..12_000 {
            let sample = 0.1 * (TAU * frequency * index as f64 / 48_000.0).sin();
            let [left, right] = chain.process(sample, -sample, 48_000.0);
            assert_eq!(left, -right);
            if index >= 6_000 {
                energy += left * left;
            }
        }
        (energy / 30.0).sqrt()
    };
    let low = measure(80.0, 0.0);
    let center = measure(800.0, 0.0);
    let high = measure(8_000.0, 0.0);
    assert!((low - 1.0).abs() < 0.04, "{low}");
    assert!((center - 0.5).abs() < 0.01, "{center}");
    assert!((high - 1.0).abs() < 0.04, "{high}");
    assert!(measure(800.0, 0.5) > 1.9);
}

#[test]
fn imported_rack_filter_adds_the_requested_poles_only_to_the_wet_path() {
    fn level(mode: f64, slope: RackFilterSlope) -> f64 {
        let mut fx = SynthFx::new(SynthFxType::Filter);
        fx.filter_slope = Some(slope);
        let module = FxModule::from_patch(&fx, 0);
        let mut values = [0.0; MAX_FX_VALUE_SLOTS];
        values[0] = 1000.0;
        values[2] = mode;
        let mut filter = FilterState::default();
        assert_eq!(
            filter.process(0.2, -0.4, &values, 48000., &module),
            (0.2, -0.4)
        );
        values[3] = 1.0;
        let freq = if mode == 0.0 { 4000.0 } else { 250.0 };
        let mut power = 0.0;
        for i in 0..4800 {
            let x = (2.0 * PI * freq * i as f64 / 48000.).sin();
            let (l, r) = filter.process(x, 0., &values, 48000., &module);
            if i >= 2400 {
                assert!(r.abs() < 1e-10);
                power += l * l;
            }
        }
        10.0 * (power / 1200.0).log10()
    }
    use RackFilterSlope::*;
    for mode in [0., 1.] {
        let gains = [Db6, Db12, Db18, Db24].map(|s| level(mode, s));
        for pair in gains.windows(2) {
            assert!((11.0..14.0).contains(&(pair[0] - pair[1])), "{gains:?}");
        }
    }
}

#[test]
fn imported_rack_filter_preserves_the_four_pole_corner_and_separate_makeup() {
    let level = |slope, mode, resonance, variation, freq: f64| {
        let mut fx = SynthFx::new(SynthFxType::Filter);
        fx.filter_slope = Some(slope);
        let module = FxModule::from_patch(&fx, 0);
        let mut values = [0.0; MAX_FX_VALUE_SLOTS];
        values[0] = 1000.0;
        values[1] = resonance;
        values[2] = mode;
        values[3] = 1.0;
        values[6] = variation;
        let mut filter = FilterState::default();
        let mut power = 0.0;
        for i in 0..9600 {
            let input = 0.1 * (TAU * freq * i as f64 / 48_000.0).sin();
            let (wet, other) = filter.process(input, -input, &values, 48_000.0, &module);
            assert_eq!(wet, -other);
            if i >= 4800 {
                power += wet * wet;
            }
        }
        power.sqrt()
    };
    use RackFilterSlope::{Db12, Db24};
    for mode in [0., 1.] {
        let at_corner = |slope, resonance| level(slope, mode, resonance, 0.0, 1000.0);
        assert!((at_corner(Db24, 0.0) / at_corner(Db12, 0.0) - 0.5).abs() < 1e-6);
        assert!((at_corner(Db24, 0.65) / at_corner(Db12, 0.65) - 1.0).abs() < 0.02);
        let stopband = if mode == 0.0 { 4000.0 } else { 250.0 };
        assert!(
            level(Db24, mode, 0.65, 0.0, stopband) / level(Db12, mode, 0.65, 0.0, stopband) < 0.08
        );
        let low = at_corner(Db24, 0.65);
        let half = level(Db24, mode, 0.65, 0.5, 1000.0);
        let high = level(Db24, mode, 0.65, 1.0, 1000.0);
        assert!((half - 0.5 * (low + high)).abs() < 1e-10);
        assert!((high / low - 3.6).abs() < 1e-10);
    }
}

#[test]
fn imported_peak_shapes_the_corner_and_passband_independently() {
    let measure = |slope, peak_response, freq: f64, resonance, variation| {
        let mut fx = SynthFx::new(SynthFxType::Filter);
        fx.filter_slope = Some(slope);
        fx.filter_peak_response = Some(peak_response);
        let module = FxModule::from_patch(&fx, 0);
        let mut values = [0.0; MAX_FX_VALUE_SLOTS];
        values[0] = 1000.0;
        values[1] = resonance;
        values[2] = 4.0;
        values[3] = 1.0;
        values[6] = variation;
        let mut filter = FilterState::default();
        let mut power = 0.0;
        for i in 0..9600 {
            let input = 0.1 * (TAU * freq * i as f64 / 48_000.0).sin();
            let (wet, _) = filter.process(input, 0.0, &values, 48_000.0, &module);
            if i >= 4800 {
                power += wet * wet;
            }
        }
        (power / 24.0).sqrt()
    };
    use RackFilterSlope::{Db12, Db24};
    assert!((measure(Db12, FilterPeakResponse::TptResonant, 1000.0, 0.0, 0.0) - 0.5).abs() < 1e-9);
    assert!((measure(Db24, FilterPeakResponse::TptResonant, 1000.0, 0.0, 0.0) - 0.25).abs() < 1e-9);
    // Explicit Bell peak response overrides the slope-based TPT resonant peak:
    // at r = 0.65, Bell applies its own passband/band-gain law instead of TPT's 1.3..1.4 gain.
    let tpt_center = measure(Db12, FilterPeakResponse::TptResonant, 1000.0, 0.65, 0.0);
    let bell_center = measure(Db12, FilterPeakResponse::Bell, 1000.0, 0.65, 0.0);
    assert!(
        (bell_center - tpt_center).abs() > 0.2,
        "explicit Bell response ({bell_center}) must diverge from TptResonant ({tpt_center})"
    );
    for slope in [Db12, Db24] {
        let center = measure(slope, FilterPeakResponse::TptResonant, 1000.0, 0.65, 0.0);
        assert!((1.3..1.4).contains(&center));
        for sideband in [100.0, 10_000.0] {
            assert!(
                (measure(slope, FilterPeakResponse::TptResonant, sideband, 0.65, 1.0) - 1.0).abs()
                    < 0.02
            );
            assert!(
                (measure(slope, FilterPeakResponse::TptResonant, sideband, 0.65, 0.0) - 1.0 / 3.6)
                    .abs()
                    < 0.005
            );
        }
    }
}

#[test]
fn formant_filter_produces_vowel_resonances_that_move_with_cutoff_and_variation() {
    let measure_band = |cutoff: f64, resonance: f64, variation: f64, probe_hz: f64| {
        let mut fx = SynthFx::new(SynthFxType::Filter);
        fx.filter_cutoff = RackFilterCutoff::FullRange;
        let module = FxModule::from_patch(&fx, 0);
        let mut values = [0.0; MAX_FX_VALUE_SLOTS];
        values[0] = cutoff;
        values[1] = resonance;
        values[2] = 5.0; // Formant mode
        values[3] = 1.0;
        values[6] = variation;
        let mut filter = FilterState::default();
        let mut power = 0.0;
        for i in 0..9_600 {
            let input = 0.1 * (TAU * probe_hz * i as f64 / 48_000.0).sin();
            let (wet, _) = filter.process(input, 0.0, &values, 48_000.0, &module);
            assert!(wet.is_finite());
            if i >= 4_800 {
                power += wet * wet;
            }
        }
        (power / 24.0).sqrt()
    };
    // Back vowel (variation = 0.1) keeps F2 near ~850 Hz (low energy at 1950 Hz);
    // front vowel (variation = 0.9) shifts F2 up near ~1950 Hz.
    let back_f2_low = measure_band(150.0, 0.5, 0.1, 880.0);
    let back_f2_high = measure_band(150.0, 0.5, 0.1, 1_950.0);
    let front_f2_high = measure_band(150.0, 0.5, 0.9, 1_950.0);
    assert!(
        back_f2_low > back_f2_high * 1.5,
        "back vowel should concentrate F2 near 880 Hz: low={back_f2_low} high={back_f2_high}"
    );
    assert!(
        front_f2_high > back_f2_high * 2.0,
        "front vowel variation should raise 1950 Hz F2 resonance: front={front_f2_high} back={back_f2_high}"
    );
    // Even at sub-20 Hz normalized cutoff (e.g. heavy negative modulation),
    // formant mode stays vocal rather than collapsing like a low-pass filter.
    let low_cutoff_f1 = measure_band(12.0, 0.3, 0.65, 580.0);
    assert!(
        low_cutoff_f1 > 0.5,
        "formant filter must remain vocal at low normalized cutoff: {low_cutoff_f1}"
    );
}

#[test]
fn fx_schema_matches_default_params_exactly() {
    use oc_dsp::schema::synth::{self, SupportStatus, SynthValueKind};
    use std::collections::BTreeMap;

    let catalog = synth::synth_catalog();
    assert_eq!(SynthFxType::ALL.len(), catalog.fx_types.len());
    for fx_type in SynthFxType::ALL {
        let spec = &catalog.fx_types[fx_type.index()];
        assert_eq!(spec.index, fx_type.index(), "{fx_type:?}");
        assert_eq!(spec.id, fx_type.label(), "{fx_type:?}");
        assert_eq!(spec.status, SupportStatus::Working, "{fx_type:?}");
        assert!(spec.note.is_none(), "{fx_type:?} unexpected note");

        let mut schema_map = BTreeMap::new();
        for param in spec.params {
            if param.kind == SynthValueKind::String {
                assert_eq!(
                    (fx_type, param.key),
                    (SynthFxType::Conv, "ir_file"),
                    "unexpected string FX param {}.{}",
                    spec.id,
                    param.key
                );
                assert_eq!(param.min, 0.0);
                assert_eq!(param.max, 0.0);
                assert_eq!(param.step, 0.0);
                continue;
            }
            assert!(
                schema_map.insert(param.key, param).is_none(),
                "duplicate schema key {}.{}",
                spec.id,
                param.key
            );
        }
        let mut dsp_map = BTreeMap::new();
        for &(key, default) in fx_type.default_params() {
            assert!(
                dsp_map.insert(key, default).is_none(),
                "duplicate dsp default key {}.{}",
                spec.id,
                key
            );
        }
        assert!(
            schema_map.keys().eq(dsp_map.keys()),
            "{} schema keys {:?} != dsp keys {:?}",
            spec.id,
            schema_map.keys().collect::<Vec<_>>(),
            dsp_map.keys().collect::<Vec<_>>()
        );
        for (key, dsp_default) in dsp_map {
            let param = schema_map[key];
            assert_eq!(param.default, dsp_default, "{}.{key} default", spec.id);
            assert!(
                param.min.is_finite()
                    && param.max.is_finite()
                    && param.min < param.max
                    && param.step > 0.0,
                "{}.{key} bounds",
                spec.id
            );
            assert!(
                (param.min..=param.max).contains(&param.default),
                "{}.{key} default outside bounds",
                spec.id
            );
            if param.kind == SynthValueKind::Enum {
                assert!(!param.options.is_empty(), "{}.{key} enum options", spec.id);
                assert_eq!(param.min, 0.0, "{}.{key} enum min", spec.id);
                assert_eq!(
                    param.max,
                    (param.options.len() - 1) as f64,
                    "{}.{key} enum max",
                    spec.id
                );
                assert_eq!(param.step, 1.0, "{}.{key} enum step", spec.id);
                assert!(
                    param.options.iter().any(|o| o.id as f64 == param.default),
                    "{}.{key} enum default",
                    spec.id
                );
            }
            if param.kind == SynthValueKind::Bool {
                assert_eq!((param.min, param.max, param.step), (0.0, 1.0, 1.0));
                assert!(param.default == 0.0 || param.default == 1.0);
            }
        }
    }
}

#[test]
fn rack_morph_hp12_dj_band_reject_allpass_phaser_and_comb_responses_and_rt_safety() {
    let sr = 48_000.0;
    let measure = |mode: f64,
                   cutoff: f64,
                   resonance: f64,
                   variation: f64,
                   slope: Option<RackFilterSlope>,
                   freq: f64| {
        let mut fx = SynthFx::new(SynthFxType::Filter);
        fx.filter_cutoff = RackFilterCutoff::FullRange;
        fx.filter_slope = slope;
        fx.set_param("mode", mode);
        fx.set_param("cutoff", cutoff);
        fx.set_param("resonance", resonance);
        fx.set_param("variation", variation);
        fx.set_param("mix", 1.0);
        let mut chain = SynthFxChain::new();
        chain.sync_from_patch(&[fx]);
        chain.prepare_live(sr);
        let settle = 6_000usize;
        let window = 6_000usize;
        let mut energy = 0.0;
        let ops = crate::test_alloc::operations(|| {
            for n in 0..settle + window {
                let x = (TAU * freq * n as f64 / sr).sin();
                let [y, _] = chain.process(x, x, sr);
                assert!(y.is_finite());
                if n >= settle {
                    energy += y * y;
                }
            }
        });
        assert_eq!(ops, 0, "rack filter mode {mode} allocated on audio thread");
        (2.0 * energy / window as f64).sqrt()
    };

    // LNH24 (mode 8, Db24) @ 100 Hz: LP at var=0 attenuates 1 kHz; Notch (0.5) & HP (1.0) pass 1 kHz.
    let lp_1k = measure(8.0, 100.0, 0.1, 0.0, Some(RackFilterSlope::Db24), 1_000.0);
    let notch_1k = measure(8.0, 100.0, 0.1, 0.5, Some(RackFilterSlope::Db24), 1_000.0);
    let hp_1k = measure(8.0, 100.0, 0.1, 1.0, Some(RackFilterSlope::Db24), 1_000.0);
    let notch_100 = measure(8.0, 100.0, 0.1, 0.5, Some(RackFilterSlope::Db24), 100.0);
    assert!(lp_1k < 0.05, "LNH24 var=0 must attenuate 1 kHz: {lp_1k}");
    assert!(
        (notch_1k - 1.0).abs() < 0.15,
        "LNH24 var=0.5 passband: {notch_1k}"
    );
    assert!(
        (hp_1k - 1.0).abs() < 0.15,
        "LNH24 var=1.0 passband: {hp_1k}"
    );
    assert!(
        notch_100 < 0.25,
        "LNH24 var=0.5 notch at cutoff: {notch_100}"
    );

    // HP12 (mode 11): unity 10 kHz passband at r=0.65; secondary peak moves upward with variation.
    let hp12_pass = measure(11.0, 500.0, 0.65, 0.5, None, 10_000.0);
    assert!(
        (hp12_pass - 1.0).abs() < 0.1,
        "HP12 passband must stay unity: {hp12_pass}"
    );
    let peak_hi_at_mid = measure(11.0, 500.0, 0.65, 0.5, None, 2_000.0);
    let peak_hi_at_75 = measure(11.0, 500.0, 0.65, 0.75, None, 2_000.0);
    assert!(
        peak_hi_at_75 > peak_hi_at_mid * 1.25,
        "HP12 variation=0.75 must boost 2 kHz: mid={peak_hi_at_mid} hi={peak_hi_at_75}"
    );

    // DJ Mixer (mode 12): center u=0.5 (~442 Hz in FullRange 8.2..22k) is flat unity.
    let center_hz =
        (RackFilterCutoff::FullRange.bounds().0 * RackFilterCutoff::FullRange.bounds().1).sqrt();
    let dj_center_lo = measure(12.0, center_hz, 0.4, 0.0, None, 100.0);
    let dj_center_hi = measure(12.0, center_hz, 0.4, 0.0, None, 4_000.0);
    assert!((dj_center_lo - 1.0).abs() < 0.05 && (dj_center_hi - 1.0).abs() < 0.05);
    let dj_lp_hi = measure(12.0, 40.0, 0.2, 0.0, None, 4_000.0);
    let dj_hp_lo = measure(12.0, 4_000.0, 0.2, 0.0, None, 100.0);
    assert!(
        dj_lp_hi < 0.2,
        "DJ LP side must attenuate 4 kHz: {dj_lp_hi}"
    );
    assert!(
        dj_hp_lo < 0.2,
        "DJ HP side must attenuate 100 Hz: {dj_hp_lo}"
    );

    // BandReject (mode 13): unity passband at 50 Hz & 10 kHz, wider stopband with variation.
    let br_lo = measure(13.0, 1_000.0, 0.4, 0.35, None, 50.0);
    let br_hi = measure(13.0, 1_000.0, 0.4, 0.35, None, 10_000.0);
    assert!((br_lo - 1.0).abs() < 0.1 && (br_hi - 1.0).abs() < 0.1);
    let br_side_narrow = measure(13.0, 1_000.0, 0.5, 0.0, None, 1_414.0);
    let br_side_wide = measure(13.0, 1_000.0, 0.5, 0.333, None, 1_414.0);
    assert!(
        br_side_wide < br_side_narrow * 0.4,
        "BandReject variation must widen stopband: narrow={br_side_narrow} wide={br_side_wide}"
    );

    // All-pass (mode 14), Phaser (mode 15), and Comb + (mode 16) at low cutoffs keep broadband energy.
    let ap_1k = measure(14.0, 20.0, 0.5, 0.0, None, 1_000.0);
    assert!(
        (ap_1k - 1.0).abs() < 0.05,
        "All-pass must stay unity at 20 Hz cutoff: {ap_1k}"
    );
    let ph_1k = measure(15.0, 10.0, 0.4, 0.0, None, 1_000.0);
    assert!(
        ph_1k > 0.4,
        "Phaser at 10 Hz cutoff must not collapse 1 kHz: {ph_1k}"
    );
    let comb_1k = measure(16.0, 20.0, 0.5, 0.5, None, 1_000.0);
    assert!(
        comb_1k > 0.4,
        "Comb+ at 20 Hz cutoff must not collapse 1 kHz: {comb_1k}"
    );
}

#[test]
fn process_rate_change_and_live_conv_size_perform_zero_heap_operations() {
    let fx = [
        SynthFx::new(SynthFxType::Compressor),
        SynthFx::new(SynthFxType::Multiband),
        SynthFx::new(SynthFxType::Delay),
        SynthFx::new(SynthFxType::Reverb),
        SynthFx::new(SynthFxType::Conv),
    ];
    let mut chain = SynthFxChain::new();
    chain.sync_from_patch(&fx);
    chain.prepare_live(48_000.0);
    let operations = crate::test_alloc::operations(|| {
        chain.set_module_param(4, "size", 0.9);
        for rate in [44_100.0, 96_000.0] {
            for frame in 0..1_024 {
                let x = 0.2 * (TAU * 330.0 * frame as f64 / rate).sin();
                let [l, r] = chain.process(x, -x, rate);
                assert!(l.is_finite() && r.is_finite());
            }
        }
    });
    assert_eq!(operations, 0, "rate change or live conv size allocated");
}

#[test]
fn empty_chain_allocates_minimal_heap_bytes() {
    let chain = SynthFxChain::new();
    assert!(chain.reverbs.is_empty());
    assert!(chain.delays.is_empty());
    assert!(chain.convolutions.is_empty());
    assert!(chain.bode_delays.is_empty());
    assert!(chain.choruses.is_empty());
    assert!(chain.flangers.is_empty());
    assert!(chain.distortions.iter().all(Option::is_none));
    assert!(chain.hyperds.iter().all(Option::is_none));
}

#[test]
fn multiband_high_global_threshold_and_hf_peak_detector_stay_accurate() {
    let rate = 48_000.0;
    let mut fx = SynthFx::new(SynthFxType::Multiband);
    fx.set_param("extended_gain_range", 1.0);
    fx.set_param("slope", 2.0);
    fx.set_param("global_threshold", 1.0);
    for prefix in ["band1", "band2", "band3"] {
        fx.set_param(&format!("{prefix}_threshold"), -30.0);
        fx.set_param(&format!("{prefix}_threshold_below"), -40.0);
        fx.set_param(&format!("{prefix}_range"), 60.0);
        fx.set_param(&format!("{prefix}_ratio"), 4.0);
        fx.set_param(&format!("{prefix}_ratio_below"), 1.0);
        fx.set_param(&format!("{prefix}_attack"), 2.0);
        fx.set_param(&format!("{prefix}_release"), 50.0);
        fx.set_param(&format!("{prefix}_knee"), 0.0);
    }
    fx.set_param("mix", 1.0);
    let mut chain = SynthFxChain::new();
    chain.sync_from_patch(&[fx]);
    // At global_threshold = 1.0 with extended_gain_range = 1.0, band2 threshold
    // drops below -100 dBFS, so a -80 dBFS 1 kHz sine is compressed well below -80 dBFS.
    let amp = 10f64.powf(-80.0 / 20.0);
    let mut energy = 0.0;
    for frame in 0..24_000 {
        let x = amp * (TAU * 1_000.0 * frame as f64 / rate).sin();
        let [l, _] = chain.process(x, x, rate);
        if frame >= 12_000 {
            energy += l * l;
        }
    }
    let out_db = 20.0 * (2.0 * energy / 12_000.0).sqrt().max(1e-20).log10();
    assert!(
        out_db < -86.0,
        "extended_gain_range must allow compression below -60 dBFS: got {out_db:+.2} dBFS"
    );

    // Linear-domain HF peak detector tracks a 6 kHz tone with < 0.8 dB droop vs true peak.
    let mut hf = SynthFx::new(SynthFxType::Multiband);
    hf.set_param("slope", 2.0);
    hf.set_param("band3_threshold", -20.0);
    hf.set_param("band3_threshold_below", -60.0);
    hf.set_param("band3_range", 60.0);
    hf.set_param("band3_ratio", 4.0);
    hf.set_param("band3_ratio_below", 1.0);
    hf.set_param("band3_attack", 1.0);
    hf.set_param("band3_release", 80.0);
    hf.set_param("band3_knee", 0.0);
    hf.set_param("mix", 1.0);
    let mut hf_chain = SynthFxChain::new();
    hf_chain.sync_from_patch(&[hf]);
    // 0 dBFS peak sine at 6 kHz -> 20 dB over -20 dB threshold -> at 4:1 ratio
    // target gain reduction is 15 dB -> expected peak ≈ -15 dBFS.
    let mut peak = 0.0_f64;
    for frame in 0..24_000 {
        let x = (TAU * 6_000.0 * frame as f64 / rate).sin();
        let [l, _] = hf_chain.process(x, x, rate);
        if frame >= 16_000 {
            peak = peak.max(l.abs());
        }
    }
    let peak_db = 20.0 * peak.max(1e-20).log10();
    assert!(
        (peak_db - (-15.0)).abs() < 0.8,
        "6 kHz peak detector should settle near -15 dBFS: got {peak_db:+.2} dBFS"
    );
}

#[test]
fn chorus_mix_zero_transition_has_no_level_step() {
    let (dry, _) = chorus_probe(0.0);
    let (tiny, _) = chorus_probe(0.001);
    let step_db = 20.0 * (tiny / dry).log10();
    assert!(
        step_db.abs() < 0.05,
        "chorus mix 0 -> 0.001 step must be smooth: {step_db:+.4} dB"
    );
}

#[test]
fn split3_close_crossovers_sum_flat_within_a_hundredth_of_a_db() {
    let rate = 48_000.0;
    let mut fx = SynthFx::new(SynthFxType::Split3);
    fx.set_param("freq", 400.0);
    fx.set_param("freq2", 800.0);
    fx.set_param("low", 1.0);
    fx.set_param("mid", 1.0);
    fx.set_param("high", 1.0);
    let mut chain = SynthFxChain::new();
    chain.sync_from_patch(&[fx]);
    for hz in [100.0, 400.0, 566.0, 800.0, 2_000.0, 4_000.0] {
        chain.reset();
        let mut energy = 0.0;
        let settle = 4_800;
        let window = 9_600;
        for frame in 0..(settle + window) {
            let x = (TAU * hz * frame as f64 / rate).sin();
            let [l, _] = chain.process(x, x, rate);
            if frame >= settle {
                energy += l * l;
            }
        }
        let db = 20.0 * (2.0 * energy / window as f64).sqrt().log10();
        assert!(
            db.abs() < 0.05,
            "Split3 400/800 Hz sum at {hz} Hz deviated: {db:+.4} dB"
        );
    }
}

#[test]
fn utils_lf_mono_has_flat_mid_and_no_crossover_peak_on_side() {
    let rate = 48_000.0;
    let mut fx = SynthFx::new(SynthFxType::Utils);
    fx.set_param("lf_mono", 1.0);
    fx.set_param("lf_xover", 120.0);
    let mut chain = SynthFxChain::new();
    chain.sync_from_patch(&[fx]);
    let measure = |chain: &mut SynthFxChain, side: bool| {
        chain.reset();
        let mut energy = 0.0;
        let settle = 12_000;
        let window = 24_000;
        for frame in 0..(settle + window) {
            let x = (TAU * 120.0 * frame as f64 / rate).sin();
            let r_in = if side { -x } else { x };
            let [l, r] = chain.process(x, r_in, rate);
            if frame >= settle {
                let component = if side { (l - r) * 0.5 } else { (l + r) * 0.5 };
                energy += component * component;
            }
        }
        20.0 * (2.0 * energy / window as f64).sqrt().log10()
    };
    let mid_db = measure(&mut chain, false);
    let side_db = measure(&mut chain, true);
    assert!(
        mid_db.abs() < 0.05,
        "Utils LF-Mono mid at crossover must stay flat: {mid_db:+.4} dB"
    );
    assert!(
        (side_db - (-6.02)).abs() < 0.15,
        "Utils LF-Mono side at LR4 crossover must be -6.02 dB: {side_db:+.4} dB"
    );
}

#[test]
fn eq3_biquad_mode_applies_mid_band_gain_at_geometric_center() {
    let rate = 48_000.0;
    let measure = |mid_db: f64| {
        let mut fx = SynthFx::new(SynthFxType::Eq3);
        fx.set_param("type1", 0.0);
        fx.set_param("type2", 0.0);
        fx.set_param("low_freq", 250.0);
        fx.set_param("high_freq", 4_000.0);
        fx.set_param("low", 0.0);
        fx.set_param("mid", mid_db);
        fx.set_param("high", 0.0);
        let mut chain = SynthFxChain::new();
        chain.sync_from_patch(&[fx]);
        let mut energy = 0.0;
        for frame in 0..9_600 {
            let x = (TAU * 1_000.0 * frame as f64 / rate).sin();
            let [l, _] = chain.process(x, x, rate);
            if frame >= 4_800 {
                energy += l * l;
            }
        }
        20.0 * (2.0 * energy / 4_800.0).sqrt().log10()
    };
    let flat = measure(0.0);
    let boosted = measure(6.0);
    assert!(
        flat.abs() < 0.05,
        "Eq3 mid=0 must stay unity: {flat:+.4} dB"
    );
    assert!(
        (boosted - 6.0).abs() < 0.25,
        "Eq3 biquad mode mid=+6 dB at sqrt(250*4000)=1 kHz: {boosted:+.4} dB"
    );
}

#[test]
fn reverb_extreme_shelf_trims_never_overshoot_unity_loop_gain() {
    let rate = 48_000.0;
    let mut fx = SynthFx::new(SynthFxType::Reverb);
    fx.set_param("size", 1.0);
    fx.set_param("low", 1.0);
    fx.set_param("high", 0.0);
    fx.set_param("damp", 0.0);
    fx.set_param("predelay", 0.0);
    fx.set_param("mix", 1.0);
    let mut chain = SynthFxChain::new();
    chain.sync_from_patch(&[fx]);
    let mut early_rms = 0.0;
    let mut late_rms = 0.0;
    for frame in 0..(4 * 48_000) {
        let x = if frame < 4_800 {
            0.2 * (TAU * 2_700.0 * frame as f64 / rate).sin()
        } else {
            0.0
        };
        let [l, r] = chain.process(x, -x, rate);
        assert!(l.is_finite() && r.is_finite());
        let p = 0.5 * (l * l + r * r);
        if (24_000..48_000).contains(&frame) {
            early_rms += p;
        } else if frame >= 3 * 48_000 {
            late_rms += p;
        }
    }
    assert!(
        late_rms < early_rms * 0.6,
        "extreme low=1/high=0 shelf trims must still decay monotonically: early={early_rms} late={late_rms}"
    );
}

#[test]
fn hyperd_preserves_existing_stereo_width_and_exact_mono_sum() {
    let rate = 48_000.0;
    let mut fx = SynthFx::new(SynthFxType::HyperD);
    fx.set_param("mix", 1.0);
    let mut chain = SynthFxChain::new();
    chain.sync_from_patch(&[fx]);
    let mut seed = 0x55aa_1357_2468_9abcu64;
    let mut in_energy = 0.0;
    let mut out_energy = 0.0;
    for frame in 0..24_000 {
        let x = noise(&mut seed) * 0.25;
        let [l, r] = chain.process(x, -x, rate);
        if frame >= 4_800 {
            in_energy += x * x;
            out_energy += 0.5 * (l * l + r * r);
        }
    }
    let ratio = (out_energy / in_energy).sqrt();
    assert!(
        (ratio - 1.0).abs() < 0.05,
        "pure-side input at mix=1 must preserve existing stereo width: ratio={ratio:.4}"
    );

    chain.reset();
    let mut max_sum_err = 0.0_f64;
    for _ in 0..12_000 {
        let l_in = noise(&mut seed) * 0.3;
        let r_in = noise(&mut seed) * 0.2;
        let [l_out, r_out] = chain.process(l_in, r_in, rate);
        max_sum_err = max_sum_err.max(((l_out + r_out) - (l_in + r_in)).abs());
    }
    assert!(
        max_sum_err < 1e-12,
        "HyperD mono sum must remain exact on asymmetric stereo: {max_sum_err:e}"
    );
}

#[test]
fn drive_4x_oversampling_rejects_aliasing_and_reports_latency() {
    let mut fx = SynthFx::new(SynthFxType::Drive);
    fx.set_param("drive", 1.0);
    fx.set_param("tone", 1.0);
    fx.set_param("level", 1.0);
    fx.set_param("mix", 1.0);
    let mut chain = SynthFxChain::new();
    chain.sync_from_patch(&[fx.clone()]);
    assert_eq!(chain.latency_samples(), DRIVE_LATENCY);
    assert_eq!(fx_rack_latency(&[fx], 48_000.0), DRIVE_LATENCY);

    let window = 2_400;
    let mut samples = Vec::with_capacity(window);
    for index in 0..(4_800 + window) {
        let input = (TAU * 5_000.0 * index as f64 / 48_000.0).sin() * 0.5;
        let [l, _] = chain.process(input, input, 48_000.0);
        if index >= 4_800 {
            samples.push(l);
        }
    }
    let fundamental = goertzel(&samples, 5_000.0);
    // 7th harmonic (35 kHz -> 13 kHz) and 9th harmonic (45 kHz -> 3 kHz) fold
    // straight into the audible band without oversampling; 4x must reject them.
    let alias_13k = goertzel(&samples, 13_000.0);
    let alias_3k = goertzel(&samples, 3_000.0);
    let worst_alias = alias_13k.max(alias_3k);
    let rejection = 20.0 * (worst_alias / fundamental.max(1e-12)).log10();
    assert!(
        rejection < -50.0,
        "4x oversampled Drive must reject in-band 7th/9th-harmonic aliases: {rejection:+.1} dBc"
    );
}

#[test]
fn delay_bandpass_feedback_and_stereo_link_operate_passively() {
    let mut fx = SynthFx::new(SynthFxType::Delay);
    fx.set_param("time", 0.01);
    fx.set_param("time_right", 0.05);
    fx.set_param("link", 1.0);
    fx.set_param("bw", 1.0);
    fx.set_param("tone", 0.5);
    fx.set_param("feedback", 0.99);
    fx.set_param("mix", 1.0);
    let mut chain = SynthFxChain::new();
    chain.sync_from_patch(&[fx]);
    let mut max_diff = 0.0_f64;
    let mut max_abs = 0.0_f64;
    for i in 0..8_000 {
        let x = if i == 0 { 1.0 } else { 0.0 };
        let [l, r] = chain.process(x, x, 48_000.0);
        max_diff = max_diff.max((l - r).abs());
        max_abs = max_abs.max(l.abs().max(r.abs()));
    }
    assert!(
        max_diff < 1e-12,
        "link=1 must lock R delay time to L: {max_diff:e}"
    );
    assert!(
        max_abs < 1.5,
        "passive bandpass feedback must stay bounded: {max_abs}"
    );
}

#[test]
fn reverb_modes_feedback_shelves_and_vintage_preserve_buffer_budget() {
    let mut outputs = Vec::new();
    for (mode, vintage, fb) in [(0.0, 0.0, 0.5), (1.0, 0.0, 0.5), (2.0, 0.7, 0.85)] {
        let mut fx = SynthFx::new(SynthFxType::Reverb);
        fx.set_param("mode", mode);
        fx.set_param("vintage", vintage);
        fx.set_param("feedback", fb);
        fx.set_param("low_freq", 180.0);
        fx.set_param("high_freq", 5_500.0);
        fx.set_param("mix", 1.0);
        fx.set_param("predelay", 0.0);
        let mut chain = SynthFxChain::new();
        chain.sync_from_patch(&[fx]);
        assert_eq!(chain.reverbs[0].allocated_bytes(), 1_223_936);
        let mut out = Vec::with_capacity(4_800);
        for i in 0..4_800 {
            let x = if i == 0 { 1.0 } else { 0.0 };
            let [l, r] = chain.process(x, x, 48_000.0);
            assert!(l.is_finite() && r.is_finite());
            out.push(l);
        }
        assert_eq!(chain.reverbs[0].allocated_bytes(), 1_223_936);
        outputs.push(out);
    }
    assert!(
        rms_difference(&outputs[0], &outputs[1]) > 1e-3,
        "Plate must differ from Hall"
    );
    assert!(
        rms_difference(&outputs[0], &outputs[2]) > 1e-3,
        "Vintage must differ from Hall"
    );
}

#[test]
fn distortion_pre_post_svf_and_zero_drive_bypass_align_cleanly() {
    // High-pass post SVF attenuates 200 Hz while passing 4 kHz.
    let mut hp = SynthFx::new(SynthFxType::Distortion);
    hp.set_param("drive", 0.4);
    hp.set_param("tone", 0.5);
    hp.set_param("filter_pos", 0.0);
    hp.set_param("filter_shape", 1.0);
    hp.set_param("level", 1.0);
    hp.set_param("mix", 1.0);
    let (low_rms, _) = sine_rms(hp.clone(), 200.0, 0.25);
    let (high_rms, _) = sine_rms(hp, 4_000.0, 0.25);
    assert!(
        high_rms > low_rms * 3.0,
        "HP filter_shape=1 must attenuate 200 Hz vs 4 kHz: low={low_rms} high={high_rms}"
    );

    // Zero-drive bypass preserves exact DISTORTION_LATENCY alignment.
    let mut zero = SynthFx::new(SynthFxType::Distortion);
    zero.set_param("drive", 0.0);
    zero.set_param("filter_pos", 2.0);
    zero.set_param("level", 1.0);
    zero.set_param("mix", 1.0);
    let mut chain = SynthFxChain::new();
    chain.sync_from_patch(&[zero]);
    let mut peak_idx = 0;
    let mut peak_val = 0.0;
    for i in 0..256 {
        let x = if i == 0 { 1.0 } else { 0.0 };
        let [l, _] = chain.process(x, x, 48_000.0);
        if l.abs() > peak_val {
            peak_val = l.abs();
            peak_idx = i;
        }
    }
    assert_eq!(peak_idx, DISTORTION_LATENCY);
}

#[test]
fn phaser_flanger_chorus_bode_hyperd_conv_new_controls_work() {
    // 1. Phaser bipolar feedback, 10 poles and dual-bank depth2 stay finite and bounded.
    let mut p1 = SynthFx::new(SynthFxType::Phaser);
    p1.set_param("feedback", -0.8);
    p1.set_param("poles", 10.0);
    p1.set_param("depth2", 0.7);
    p1.set_param("cutoff", 1_400.0);
    p1.set_param("mix", 1.0);
    let out_p1 = render_left(p1, 4_800, true);
    assert!(out_p1.iter().all(|v| v.is_finite() && v.abs() < 4.0));

    // 2. Flanger negative feedback stays bounded and differs from positive feedback.
    let mut fl_pos = SynthFx::new(SynthFxType::Flanger);
    fl_pos.set_param("feedback", 0.75);
    fl_pos.set_param("mix", 0.5);
    let mut fl_neg = fl_pos.clone();
    fl_neg.set_param("feedback", -0.75);
    let a = render_left(fl_pos, 4_800, true);
    let b = render_left(fl_neg, 4_800, true);
    assert!(rms_difference(&a, &b) > 1e-2);

    // 3. Chorus LPF darkens wet return.
    let mut ch_open = SynthFx::new(SynthFxType::Chorus);
    ch_open.set_param("mix", 1.0);
    ch_open.set_param("lpf", 20_000.0);
    let mut ch_dark = ch_open.clone();
    ch_dark.set_param("lpf", 600.0);
    let (open_hi, _) = sine_rms(ch_open, 5_000.0, 0.25);
    let (dark_hi, _) = sine_rms(ch_dark, 5_000.0, 0.25);
    assert!(dark_hi < open_hi * 0.35, "chorus lpf must attenuate 5 kHz");

    // 4. HyperD Dimension Expander adds pure side while preserving exact mono sum.
    let mut hd = SynthFx::new(SynthFxType::HyperD);
    hd.set_param("mix", 0.0);
    hd.set_param("dim_size", 0.6);
    hd.set_param("dim_wet", 0.8);
    hd.set_param("unison", 6.0);
    let mut chain = SynthFxChain::new();
    chain.sync_from_patch(&[hd]);
    let mut seed = 0x1234_5678_9abc_def0u64;
    let mut side_energy = 0.0;
    let mut max_mono_err = 0.0_f64;
    for _ in 0..8_000 {
        let x = noise(&mut seed) * 0.3;
        let [l, r] = chain.process(x, x, 48_000.0);
        side_energy += (l - r).powi(2);
        max_mono_err = max_mono_err.max(((l + r) - 2.0 * x).abs());
    }
    assert!(side_energy > 1.0, "dim_wet must produce stereo width");
    assert!(
        max_mono_err < 1e-12,
        "dim_wet must preserve exact mono sum: {max_mono_err:e}"
    );

    // 5. Bode blur diffuses feedback return cleanly.
    let mut bode_dry = SynthFx::new(SynthFxType::Bode);
    bode_dry.set_param("shift", 15.0);
    bode_dry.set_param("range", 400.0);
    bode_dry.set_param("feedback", 0.6);
    bode_dry.set_param("delay", 0.02);
    let mut bode_blur = bode_dry.clone();
    bode_blur.set_param("blur", 0.85);
    let bd = render_left(bode_dry, 8_000, true);
    let bb = render_left(bode_blur, 8_000, true);
    assert!(bb.iter().all(|v| v.is_finite() && v.abs() < 4.0));
    assert!(
        rms_difference(&bd, &bb) > 1e-3,
        "Bode blur must diffuse feedback"
    );

    // 6. Conv decay shortens IR and prunes silent trailing partitions.
    let mut full = ConvState::new();
    full.prepare(48_000.0, 2, 1.0);
    let mut short = ConvState::new();
    short.prepare(48_000.0, 2, 0.1);
    assert!(
        short.left.partitions < full.left.partitions,
        "Conv decay=0.1 must prune trailing partitions: {} vs {}",
        short.left.partitions,
        full.left.partitions
    );
}

#[test]
fn process_block_matches_per_sample_across_serial_routers_and_sends_without_allocations() {
    // 1. Nested Split + ParallelRack + serial time/nonlinear FX.
    let mut split = SynthFx::new(SynthFxType::Split);
    split.set_param("count_a", 2.0);
    split.set_param("count_b", 3.0);
    let mut drive = SynthFx::new(SynthFxType::Drive);
    drive.set_param("drive", 0.55);
    drive.set_param("mix", 0.7);
    let mut delay = SynthFx::new(SynthFxType::Delay);
    delay.set_param("time", 0.12);
    delay.set_param("feedback", 0.45);
    delay.set_param("mix", 0.4);
    let mut parallel = SynthFx::new(SynthFxType::ParallelRack);
    parallel.set_param("count_a", 1.0);
    parallel.set_param("count_b", 1.0);
    let mut phaser = SynthFx::new(SynthFxType::Phaser);
    phaser.set_param("mix", 0.6);
    let mut chorus = SynthFx::new(SynthFxType::Chorus);
    chorus.set_param("mix", 0.5);
    let mut reverb = SynthFx::new(SynthFxType::Reverb);
    reverb.set_param("mix", 0.35);
    let mut utils = SynthFx::new(SynthFxType::Utils);
    utils.set_param("level_out", 0.85);
    let modules = vec![split, drive, delay, parallel, phaser, chorus, reverb, utils];

    let mut per_sample = SynthFxChain::new();
    per_sample.sync_from_patch(&modules);
    per_sample.prepare_live(48_000.0);
    let mut block_chain = SynthFxChain::new();
    block_chain.sync_from_patch(&modules);
    block_chain.prepare_live(48_000.0);

    let total_frames = 512;
    let mut seed = 0xCAFE_BABE_1234_5678u64;
    let input: Vec<[f64; 2]> = (0..total_frames)
        .map(|i| {
            let env = if i < 256 { 0.4 } else { 0.0 };
            [noise(&mut seed) * env, noise(&mut seed) * env]
        })
        .collect();
    let expected: Vec<[f64; 2]> = input
        .iter()
        .map(|&[l, r]| per_sample.process(l, r, 48_000.0))
        .collect();

    let mut actual = input.clone();
    let chunk_sizes = [1, 7, 16, 32, 37, 64, 128, 227];
    let allocs = crate::test_alloc::operations(|| {
        let mut cursor = 0;
        for size in chunk_sizes {
            let end = (cursor + size).min(actual.len());
            block_chain.process_block(&mut actual[cursor..end], 48_000.0);
            cursor = end;
        }
    });
    assert_eq!(allocs, 0, "process_block must perform zero heap operations");
    assert_eq!(
        actual, expected,
        "process_block must match per-sample bit-for-bit"
    );

    // 2. ParallelRack sends + direct-out bypass.
    let mut top_par = SynthFx::new(SynthFxType::ParallelRack);
    top_par.set_param("count_a", 1.0);
    top_par.set_param("count_b", 1.0);
    top_par.set_param("count_c", 1.0);
    let send_modules = vec![
        top_par,
        SynthFx::new(SynthFxType::Filter),
        SynthFx::new(SynthFxType::Flanger),
        SynthFx::new(SynthFxType::Bode),
        SynthFx::new(SynthFxType::HyperD),
    ];
    let mut send_sample = SynthFxChain::new();
    send_sample.sync_from_patch(&send_modules);
    send_sample.direct_enabled = true;
    send_sample.prepare_live(48_000.0);
    let mut send_block = SynthFxChain::new();
    send_block.sync_from_patch(&send_modules);
    send_block.direct_enabled = true;
    send_block.prepare_live(48_000.0);

    let sends: Vec<[[f64; 2]; 2]> = (0..256)
        .map(|i| {
            let s = (i as f64 * 0.09).sin() * 0.2;
            [[s, -s], [s * 0.5, s * 0.3]]
        })
        .collect();
    let direct: Vec<[f64; 2]> = (0..256)
        .map(|i| {
            [
                (i as f64 * 0.05).cos() * 0.15,
                (i as f64 * 0.07).sin() * 0.15,
            ]
        })
        .collect();
    let expected_sends: Vec<[f64; 2]> = (0..256)
        .map(|i| send_sample.process_with_sends(input[i], sends[i], direct[i], 48_000.0))
        .collect();
    let mut actual_sends = input[..256].to_vec();
    let send_allocs = crate::test_alloc::operations(|| {
        send_block.process_block_with_sends(&mut actual_sends, &sends, &direct, 48_000.0);
    });
    assert_eq!(send_allocs, 0);
    assert_eq!(actual_sends, expected_sends);

    // 3. Linear-phase Multiband batched block path matches per-sample and performs zero heap ops.
    let mut mb = SynthFx::new(SynthFxType::Multiband);
    mb.set_param("phase", 1.0); // Linear phase
    mb.set_param("mix", 1.0);
    let mut mb_sample = SynthFxChain::new();
    mb_sample.sync_from_patch(std::slice::from_ref(&mb));
    mb_sample.prepare_live(48_000.0);
    let mut mb_block = SynthFxChain::new();
    mb_block.sync_from_patch(&[mb]);
    mb_block.prepare_live(48_000.0);
    let mb_expected: Vec<[f64; 2]> = input
        .iter()
        .map(|&[l, r]| mb_sample.process(l, r, 48_000.0))
        .collect();
    let mut mb_actual = input.clone();
    let mb_allocs = crate::test_alloc::operations(|| {
        mb_block.process_block(&mut mb_actual, 48_000.0);
    });
    assert_eq!(
        mb_allocs, 0,
        "linear-phase multiband block must not allocate"
    );
    let max_err = mb_actual
        .iter()
        .zip(&mb_expected)
        .map(|(a, b)| (a[0] - b[0]).abs().max((a[1] - b[1]).abs()))
        .fold(0.0_f64, f64::max);
    assert!(
        max_err < 1e-12,
        "linear-phase multiband process_block deviated by {max_err:e}"
    );
}

#[test]
fn parameter_smoothers_suppress_clicks_and_preserve_static_snaps() {
    // Stepping Drive.mix from 0 to 1 on a DC/steady input glides smoothly instead of jumping in 1 sample.
    let mut fx = SynthFx::new(SynthFxType::Drive);
    fx.set_param("drive", 0.9);
    fx.set_param("mix", 0.0);
    let mut chain = SynthFxChain::new();
    chain.sync_from_patch(&[fx]);
    chain.prepare_live(48_000.0);
    let mut last = 0.0;
    for _ in 0..128 {
        last = chain.process(0.5, 0.5, 48_000.0)[0];
    }
    chain.set_module_param(0, "mix", 1.0);
    let mut max_step = 0.0_f64;
    let mut final_val = last;
    for _ in 0..2_048 {
        let cur = chain.process(0.5, 0.5, 48_000.0)[0];
        max_step = max_step.max((cur - last).abs());
        last = cur;
        final_val = cur;
    }
    let total_delta = (final_val - 0.5).abs();
    assert!(
        total_delta > 0.05,
        "drive mix change must audibly move output"
    );
    assert!(
        max_step < total_delta * 0.1,
        "smoothed mix step jumped {max_step} out of total delta {total_delta}"
    );

    // Stepping Filter.cutoff from 250 Hz to 10 kHz mid-stream avoids sharp discontinuities.
    let mut flt = SynthFx::new(SynthFxType::Filter);
    flt.set_param("cutoff", 250.0);
    flt.set_param("resonance", 0.4);
    flt.set_param("mix", 1.0);
    let mut fchain = SynthFxChain::new();
    fchain.sync_from_patch(&[flt]);
    fchain.prepare_live(48_000.0);
    let mut prev = 0.0;
    for i in 0..256 {
        let x = (TAU * 2_000.0 * i as f64 / 48_000.0).sin() * 0.5;
        prev = fchain.process(x, x, 48_000.0)[0];
    }
    fchain.set_module_param(0, "cutoff", 10_000.0);
    let first_after = {
        let x = (TAU * 2_000.0 * 256.0 / 48_000.0).sin() * 0.5;
        fchain.process(x, x, 48_000.0)[0]
    };
    assert!(
        (first_after - prev).abs() < 0.15,
        "filter cutoff step should glide smoothly: jump={}",
        (first_after - prev).abs()
    );

    // Output trim (`level_out`) ramps cleanly over 2 ms and lands bit-exact on target.
    // Use flat default Eq3 (zero gain change, unity DC pass) to isolate level_out.
    let mut flat = SynthFx::new(SynthFxType::Eq3);
    flat.set_param("level_out", 0.0);
    let mut uchain = SynthFxChain::new();
    uchain.sync_from_patch(&[flat]);
    uchain.prepare_live(48_000.0);
    assert_eq!(uchain.process(1.0, 1.0, 48_000.0), [0.0, 0.0]);
    uchain.set_module_param(0, "level_out", 1.0);
    let s1 = uchain.process(1.0, 1.0, 48_000.0)[0];
    assert!(
        s1 > 0.0 && s1 < 0.05,
        "level_out should ramp over 2 ms rather than jumping to 1.0: s1={s1}"
    );
    let mut settled = 0.0;
    for _ in 0..120 {
        settled = uchain.process(1.0, 1.0, 48_000.0)[0];
    }
    assert_eq!(settled, 1.0, "level_out ramp must land bit-exact on target");
}

#[test]
fn denormal_and_nan_inputs_stay_finite_and_flush_to_zero() {
    assert_eq!(flush_denormal(1e-30), 0.0);
    assert_eq!(flush_denormal(-1e-30), 0.0);
    assert_eq!(flush_denormal(f64::NAN), 0.0);
    assert_eq!(flush_denormal(f64::INFINITY), 0.0);
    assert_eq!(flush_denormal(1e-10), 1e-10);

    for fx_type in [
        SynthFxType::Drive,
        SynthFxType::Distortion,
        SynthFxType::Delay,
        SynthFxType::Reverb,
        SynthFxType::Phaser,
        SynthFxType::Flanger,
        SynthFxType::Filter,
        SynthFxType::Eq3,
        SynthFxType::Bode,
        SynthFxType::HyperD,
    ] {
        let mut fx = reset_probe_fx(fx_type);
        fx.set_param("mix", 0.7);
        let mut chain = SynthFxChain::new();
        chain.sync_from_patch(&[fx]);
        chain.prepare_live(48_000.0);
        let mut block = [[0.0; 2]; 128];
        block[0] = [f64::NAN, f64::INFINITY];
        block[1] = [f64::NEG_INFINITY, -f64::NAN];
        block[2] = [0.5, -0.5];
        chain.process_block(&mut block, 48_000.0);
        for (i, frame) in block.iter().enumerate() {
            assert!(
                frame[0].is_finite() && frame[1].is_finite(),
                "{fx_type:?} emitted non-finite output at frame {i}: {frame:?}"
            );
        }
        // Long silence tail must stay finite and free of subnormal outputs.
        let mut tail = [[0.0; 2]; 64];
        for _ in 0..256 {
            tail.fill([0.0; 2]);
            chain.process_block(&mut tail, 48_000.0);
            for frame in &tail {
                assert!(frame[0].is_finite() && frame[1].is_finite());
                assert!(
                    frame[0] == 0.0 || frame[0].abs() >= 1e-300,
                    "{fx_type:?} emitted subnormal left sample: {:e}",
                    frame[0]
                );
            }
        }
    }
}
