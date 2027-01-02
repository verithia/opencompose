use super::*;

const SR: u32 = 8_000;

fn route(source: ModSource, destination: ModDestination, amount: f64) -> ModRoute {
    ModRoute {
        source,
        destination,
        amount,
        ..ModRoute::default()
    }
}

fn patch() -> SynthPatch {
    SynthPatch {
        oscillator_a_waveform: Waveform::Sine,
        oscillator_a_level: 0.5,
        oscillator_b_level: 0.0,
        oscillator_c_level: 0.0,
        sub_level: 0.0,
        filter_wet: 0.0,
        lfo_rate: 5.0,
        lfo_sync: false,
        lfo_retrigger: false,
        macros: [0.5, 0.125, 0.25, 0.0],
        mod_routes: Vec::new(),
        ..Default::default()
    }
}

fn render(patch: SynthPatch) -> Vec<[f32; 2]> {
    let mut synth = OpenSynth::new(patch);
    synth.note_on(0, 60, 100);
    (0..2_048).map(|_| synth.next_stereo(SR)).collect()
}

#[test]
fn macro_routes_resolve_dependencies_once_and_feed_voice_output() {
    let mut patch = patch();
    let voice = route(ModSource::Macro3, ModDestination::VoiceAmp, 0.5);
    patch.mod_routes = vec![
        route(ModSource::Macro2, ModDestination::Macro3Value, 1.0),
        route(ModSource::Macro1, ModDestination::Macro2Value, 0.5),
        voice,
    ];
    let routed = render(patch.clone());
    patch.mod_routes = vec![voice];
    let unmodulated = render(patch.clone());
    patch.macros[2] = 0.625;
    assert_ne!(routed, unmodulated);
    assert_eq!(routed, render(patch));
}

#[test]
fn macro_routes_omit_cycles_and_evaluate_per_voice_inputs_independently() {
    let mut patch = patch();
    let valid = route(ModSource::Macro1, ModDestination::Macro2Value, 0.5);
    let cycle = ModRoute {
        auxiliary: Some(ModSource::Macro2),
        ..route(ModSource::ModWheel, ModDestination::Macro1Value, 1.0)
    };
    let self_loop = route(ModSource::Macro3, ModDestination::Macro3Value, 1.0);
    let voice_source = route(ModSource::Velocity, ModDestination::Macro2Value, 0.5);
    let independent = route(ModSource::Macro4, ModDestination::Macro3Value, 0.25);
    let voice = route(ModSource::Macro2, ModDestination::VoiceAmp, 0.5);

    let mut graph = MacroRouteGraph::default();
    assert_eq!(graph.try_add(valid), Ok(()));
    assert_eq!(graph.try_add(cycle), Err(MacroRouteError::Cycle));
    assert_eq!(graph.try_add(self_loop), Err(MacroRouteError::Cycle));
    assert_eq!(graph.try_add(voice_source), Ok(()));
    assert_eq!(graph.try_add(independent), Ok(()));

    // Cycles are still dropped while valid global and per-voice routes stay active.
    patch.mod_routes = vec![valid, voice_source, independent, voice];
    let expected = render(patch.clone());
    patch.mod_routes = vec![valid, cycle, self_loop, voice_source, independent, voice];
    assert_eq!(render(patch), expected);

    // Two overlapping voices with distinct velocities evaluate `Velocity -> Macro1`
    // independently without overwriting each other and without heap allocations.
    let mut poly = super::tests::patch();
    poly.unison_voices = 1;
    poly.macros[0] = 0.0;
    poly.oscillator_a_level = 0.0;
    poly.velocity_to_amp = 0.0;
    poly.mod_routes = vec![
        route(ModSource::Velocity, ModDestination::Macro1Value, 1.0),
        route(ModSource::Macro1, ModDestination::OscillatorALevel, 1.0),
    ];
    let mut synth = OpenSynth::new(poly);
    let mut frames = Vec::with_capacity(2048);
    let allocs = crate::test_alloc::operations(|| {
        synth.note_on(0, 48, 32);
        synth.note_on(0, 67, 96);
        for _ in 0..2048 {
            frames.push(synth.next_stereo(SR)[0] as f64);
        }
    });
    assert_eq!(allocs, 0);
    let dft = |hz: f64| {
        let (re, im) = frames[512..]
            .iter()
            .enumerate()
            .fold((0.0, 0.0), |(re, im), (i, &s)| {
                let p = std::f64::consts::TAU * hz * i as f64 / f64::from(SR);
                (re + s * p.cos(), im + s * p.sin())
            });
        re.hypot(im)
    };
    let low_hz = 440.0 * 2.0_f64.powf((48.0 - 69.0) / 12.0);
    let high_hz = 440.0 * 2.0_f64.powf((67.0 - 69.0) / 12.0);
    let ratio = dft(high_hz) / dft(low_hz).max(1e-9);
    // Oscillator level squares the control (`(96/127)^2 / (32/127)^2 = 9.0`).
    assert!(
        (ratio - 9.0).abs() < 0.8,
        "expected per-voice velocity->macro squared amplitude ratio ~9.0, got {ratio:.3}"
    );
}

#[test]
fn macro_routes_use_the_global_wheel_and_clamp_without_accumulating() {
    let mut patch = patch();
    patch.mod_routes = vec![route(
        ModSource::ModWheel,
        ModDestination::Macro1Value,
        0.75,
    )];
    let mut synth = OpenSynth::new(patch);
    synth.next_stereo(SR);
    assert_eq!(synth.macro_modulation.values[0], 0.5);
    synth.set_mod_wheel(3, 127);
    synth.set_mod_wheel(5, 32);
    for _ in 0..64 {
        synth.next_stereo(SR);
        assert_eq!(synth.macro_modulation.values[0], 1.0);
    }
    synth.set_mod_wheel(3, 0);
    synth.next_stereo(SR);
    assert_eq!(
        synth.macro_modulation.values[0],
        0.5 + 0.75 * (32.0 / 127.0)
    );
    synth.set_mod_wheel(5, 0);
    synth.next_stereo(SR);
    assert_eq!(synth.macro_modulation.values[0], 0.5);
}

fn dynamic_patch() -> SynthPatch {
    let mut patch = patch();
    patch.extra_lfos[0].rate = 7.0;
    patch.extra_lfos[0].retrigger = false;
    patch.extra_lfos[0].sync = false;
    patch.lfo_pitch_cents = 120.0;
    patch.mod_routes = vec![
        ModRoute {
            slew_up: 0.01,
            slew_down: 0.02,
            ..route(ModSource::Lfo2, ModDestination::Macro1Value, 0.5)
        },
        route(ModSource::Macro1, ModDestination::Lfo1Rate, 1.0),
    ];
    patch
}

#[test]
fn dynamic_macro_routes_drive_lfo_clocks_and_preserve_idle_history_without_allocating() {
    let patch = dynamic_patch();
    let mut idle = OpenSynth::new(patch.clone());
    let mut stepped = OpenSynth::new(patch);
    let mut silence = [1.0; 2_048];
    let operations = crate::test_alloc::operations(|| {
        idle.render_interleaved(&mut silence, SR);
        for _ in 0..1_024 {
            let phase = stepped.lfo_phase_accumulator;
            stepped.next_stereo(SR);
            let rate = 5.0 * stepped.macro_modulation.values[0].exp2();
            let increment = phase_increment_scaled(rate, 1.0 / f64::from(SR));
            assert_eq!(stepped.lfo_phase_accumulator, phase.wrapping_add(increment));
        }
        idle.note_on(0, 60, 100);
        stepped.note_on(0, 60, 100);
        for _ in 0..256 {
            assert_eq!(idle.next_stereo(SR), stepped.next_stereo(SR));
        }
    });
    assert_eq!(operations, 0);
    assert!(silence.iter().all(|&sample| sample == 0.0));
}

#[test]
fn dynamic_macro_routes_replay_seek_history() {
    let patch = dynamic_patch();
    let on = MidiEvent {
        time_samples: 1_024,
        event: MidiMessage::NoteOn {
            channel: 0,
            note: 60,
            velocity: 100,
        },
        track_index: 0,
    };
    let off = MidiEvent {
        time_samples: 3_000,
        event: MidiMessage::NoteOff {
            channel: 0,
            note: 60,
        },
        track_index: 0,
    };
    let events = [&on, &off];
    let range = 1_800..3_200;
    let full = render_track_with_patch(&events, 3_400, SR, patch.clone(), 120.0);
    let seek = try_render_track_window_with_history(
        &events,
        range.clone(),
        SR,
        patch.clone(),
        120.0,
        None,
        None,
    )
    .unwrap();
    assert_eq!(seek, full[range.start * 2..range.end * 2]);
    assert!(
        try_render_note_window(&events, range, &patch, SR, 120.0, None, None)
            .unwrap()
            .is_none()
    );
}

#[test]
fn extended_global_source_ids_feed_macro_and_rate_routes() {
    let mut p = patch();
    p.mod_routes = vec![
        route(ModSource::Constant, ModDestination::Macro1Value, 0.25),
        route(ModSource::Lfo10Y, ModDestination::Macro2Value, 0.5),
    ];
    p.macros = [0.0; 4];
    let mut synth = OpenSynth::new(p);
    synth.next_stereo(SR);
    assert_eq!(synth.macro_modulation.values[0], 0.25);
    let mask = (1_u64 << ModSource::Constant as u32) | (1_u64 << ModSource::Lfo10Y as u32);
    synth.lfo_runtime[9].path_y = 0.75;
    let inputs = synth.global_modulation_sources(mask);
    assert_eq!(inputs[ModSource::Lfo10Y as usize], 0.75);
    assert_eq!(inputs[ModSource::Constant as usize], 1.0);
    assert!(ModSource::Lfo10Y.can_modulate_lfo_rate());
    assert!(ModSource::Constant.can_modulate_lfo_rate());
}
