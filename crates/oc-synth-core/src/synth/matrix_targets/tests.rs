use super::*;

const RATE: u32 = 16_000;

const DETUNE_KEYS: [&str; 3] = ["osc.a.detune", "osc.b.detune", "osc.c.detune"];
const UNISON_KEYS: [&str; 3] = ["osc.a.unison", "osc.b.unison", "osc.c.unison"];

fn test_patch() -> SynthPatch {
    SynthPatch {
        oscillator_a_waveform: Waveform::Sine,
        oscillator_b_waveform: Waveform::Sine,
        oscillator_c_waveform: Waveform::Sine,
        oscillator_a_level: 0.3,
        oscillator_b_level: 0.3,
        oscillator_c_level: 0.3,
        oscillator_a_semitones: 0.0,
        oscillator_b_semitones: 0.0,
        oscillator_c_semitones: 0.0,
        sub_level: 0.0,
        noise_level: 0.0,
        ring_mod_level: 0.0,
        filter_wet: 0.0,
        filter2_enabled: false,
        unison_voices: 1,
        oscillator_b_unison: 1,
        oscillator_c_unison: 1,
        velocity_to_amp: 0.0,
        lfo_pitch_cents: 0.0,
        macros: [1.0, 0.0, 0.0, 0.0],
        mod_routes: Vec::new(),
        fx: Vec::new(),
        ..Default::default()
    }
}

fn route(destination: ModDestination, amount: f64) -> ModRoute {
    ModRoute {
        source: ModSource::Macro1,
        destination,
        amount,
        ..Default::default()
    }
}

fn audio(patch: SynthPatch, note: u8, rate: u32, frames: usize, gate: usize) -> Vec<[f32; 2]> {
    let mut synth = OpenSynth::new(patch);
    synth.note_on(0, note, 127);
    (0..frames)
        .map(|frame| {
            if frame == gate {
                synth.note_off(0, note);
            }
            synth.next_stereo(rate)
        })
        .collect()
}

#[test]
fn unison_detune_routes_match_static_half_span_and_isolate_each_oscillator() {
    for (slot, key) in DETUNE_KEYS.into_iter().enumerate() {
        let mut patch = test_patch();
        let pans = [
            &mut patch.oscillator_a_pan,
            &mut patch.oscillator_b_pan,
            &mut patch.oscillator_c_pan,
        ];
        for (index, pan) in pans.into_iter().enumerate() {
            *pan = if index == slot { -1.0 } else { 1.0 };
        }
        for unison in UNISON_KEYS {
            assert!(patch.set_param(unison, 5.0));
        }
        assert!(patch.set_param(key, 12.0));
        let destination = ModDestination::oscillator_detune(slot).unwrap();
        assert_eq!(mod_destination_value(destination), Some(65 + slot as u8));
        let original = audio(patch.clone(), 62, RATE, 2048, 2048);

        for (amount, cents) in [(0.18, 30.0), (1.0, 100.0), (-1.0, 0.0)] {
            let mut dynamic = patch.clone();
            dynamic.mod_routes = vec![route(destination, amount)];
            let mut tuned = OpenSynth::new(patch.clone());
            tuned.note_on(0, 62, 127);
            // A live detune edit and a route both retain the note's starting
            // phases. A patch set to zero before note-on starts a coherent stack.
            tuned.set_param(key, cents);
            let dynamic = audio(dynamic, 62, RATE, 2048, 2048);
            let tuned: Vec<_> = (0..2048).map(|_| tuned.next_stereo(RATE)).collect();
            assert!(
                dynamic
                    .iter()
                    .zip(&tuned)
                    .all(|(a, b)| (a[0] - b[0]).abs() < 1e-6)
            );
            assert!(
                dynamic
                    .iter()
                    .zip(&original)
                    .all(|(a, b)| a[1].to_bits() == b[1].to_bits())
            );
            assert!(
                dynamic
                    .iter()
                    .zip(&original)
                    .any(|(a, b)| (a[0] - b[0]).abs() > 0.01)
            );
        }

        patch.macros[0] = 0.0;
        patch.mod_routes = vec![route(destination, 1.0)];
        assert_eq!(audio(patch.clone(), 62, RATE, 2048, 2048), original);
        assert!(patch.set_param(UNISON_KEYS[slot], 1.0));
        let one_voice = audio(patch.clone(), 62, RATE, 2048, 2048);
        patch.macros[0] = 1.0;
        assert_eq!(audio(patch, 62, RATE, 2048, 2048), one_voice);
    }
}

#[test]
fn unison_detune_routes_preserve_centre_and_reject_aliased_upper_members() {
    let mut patch = test_patch();
    patch.oscillator_b_level = 0.0;
    patch.oscillator_c_level = 0.0;
    patch.unison_voices = 2;
    patch.stereo_width = 1.0;
    patch.mod_routes = vec![route(ModDestination::OscillatorADetune, 1.0)];
    let frames = audio(patch, 96, 4000, 2048, 2048);
    assert!(frames.iter().all(|frame| frame[0] == 0.0));
    assert!(frames.iter().any(|frame| frame[1].abs() > 1e-3));

    for count in 2..=MAX_UNISON_VOICES {
        let mut layout = UnisonDetune::default();
        let (ratios, gain) = layout.layout(count, 0.0, 83.0).unwrap();
        let (_, fixed, fixed_gain) = unison_layout(count, 83.0);
        assert_eq!(gain, fixed_gain);
        assert!(
            ratios[..count]
                .iter()
                .zip(&fixed[..count])
                .all(|(a, b)| (a - b).abs() < 1e-14)
        );
        if !count.is_multiple_of(2) {
            assert_eq!(ratios[count / 2], 1.0);
        }
    }
}

#[test]
fn unison_detune_routes_keep_muted_stack_phases_and_note_velocity_independent() {
    let mut patch = test_patch();
    patch.oscillator_quality = 0;
    patch.oscillator_b_unison = 4;
    patch.oscillator_c_unison = 5;
    patch.mod_routes = [
        ModDestination::OscillatorBDetune,
        ModDestination::OscillatorCDetune,
    ]
    .into_iter()
    .map(|destination| ModRoute {
        source: ModSource::Velocity,
        destination,
        amount: 0.5,
        ..Default::default()
    })
    .collect();
    let mut audible = OpenSynth::new(patch.clone());
    patch.oscillator_b_level = 0.0;
    patch.oscillator_c_level = 0.0;
    let mut warm = OpenSynth::new(patch);
    for synth in [&mut audible, &mut warm] {
        synth.note_on(0, 61, 127);
        synth.note_on(0, 66, 64);
        for _ in 0..257 {
            synth.next_stereo(RATE);
        }
    }
    for (active, inactive) in audible.voices.iter().zip(&warm.voices) {
        assert_eq!(active.phases[PHASE_B], inactive.phases[PHASE_B]);
        assert_eq!(active.phases[PHASE_C], inactive.phases[PHASE_C]);
        assert_eq!(active.phases_b, inactive.phases_b);
        assert_eq!(active.phases_c, inactive.phases_c);
        for slot in [1, 2] {
            assert_eq!(active.unison_detune[slot].cents, active.velocity * 50.0);
        }
    }
    assert_ne!(
        warm.voices[0].unison_detune[1].cents,
        warm.voices[1].unison_detune[1].cents
    );
}

#[test]
fn unison_detune_routes_replay_from_seek_and_reset_without_allocating() {
    let mut patch = test_patch();
    patch.release = 0.04;
    patch.lfo_rate = 3.17;
    for key in UNISON_KEYS {
        assert!(patch.set_param(key, 9.0));
    }
    patch.mod_routes = OSCILLATOR_DETUNE
        .into_iter()
        .map(|destination| ModRoute {
            source: ModSource::Lfo,
            destination,
            amount: 0.45,
            ..Default::default()
        })
        .collect();
    let note = |time_samples, note, velocity| MidiEvent {
        time_samples,
        track_index: 0,
        event: MidiMessage::NoteOn {
            channel: 0,
            note,
            velocity,
        },
    };
    let events = [
        note(151, 61, 103),
        note(802, 61, 0),
        note(1844, 65, 127),
        note(1968, 71, 90),
    ];
    let events = events.iter().collect::<Vec<_>>();
    let full = render_track_with_patch(&events, 4096, RATE, patch.clone(), 120.0);
    for start in [400, 1700, 2500] {
        let window = try_render_note_window(&events, start..4096, &patch, RATE, 120.0, None, None)
            .unwrap()
            .unwrap();
        assert_eq!(window, full[start * 2..]);
    }

    let mut synth = OpenSynth::new(patch);
    let mut first = [[0.0; 2]; 512];
    let mut second = [[0.0; 2]; 512];
    assert_eq!(
        crate::test_alloc::operations(|| {
            for buffer in [&mut first, &mut second] {
                synth.reset();
                synth.note_on(0, 68, 117);
                for frame in buffer {
                    *frame = synth.next_stereo(RATE);
                }
            }
        }),
        0
    );
    assert_eq!(first, second);
}

fn hz(audio: &[[f32; 2]], rate: u32, channel: usize) -> f64 {
    let crossings: Vec<_> = audio
        .windows(2)
        .enumerate()
        .filter_map(|(index, window)| {
            let (left, right) = (f64::from(window[0][channel]), f64::from(window[1][channel]));
            (left <= 0.0 && right > 0.0).then(|| index as f64 - left / (right - left))
        })
        .collect();
    (crossings.len() - 1) as f64 * f64::from(rate) / (crossings.last().unwrap() - crossings[0])
}

#[test]
fn matrix_targets_tune_only_the_selected_oscillator_in_semitones_and_cents() {
    for slot in 0..3 {
        let mut patch = test_patch();
        let pans = [
            &mut patch.oscillator_a_pan,
            &mut patch.oscillator_b_pan,
            &mut patch.oscillator_c_pan,
        ];
        for (index, pan) in pans.into_iter().enumerate() {
            *pan = if index == slot { -1.0 } else { 1.0 };
        }
        let dry = audio(patch.clone(), 60, RATE, 4096, 4096);
        let dry_hz = hz(&dry[256..], RATE, 0);
        assert!((dry_hz - 261.6256).abs() < 0.02, "slot {slot}: {dry_hz}");
        for (destination, expected_ratio) in [
            (ModDestination::oscillator_pitch(slot).unwrap(), 2.0),
            (
                ModDestination::oscillator_fine_tune(slot).unwrap(),
                2f64.powf(1.0 / 12.0),
            ),
        ] {
            patch.mod_routes = vec![route(destination, 1.0)];
            let tuned = audio(patch.clone(), 60, RATE, 4096, 4096);
            assert!((hz(&tuned[256..], RATE, 0) / dry_hz - expected_ratio).abs() < 1.0e-4);
            assert!(
                dry.iter()
                    .zip(tuned)
                    .all(|(a, b)| a[1].to_bits() == b[1].to_bits())
            );
        }

        patch.mod_routes = vec![route(ModDestination::oscillator_pitch(slot).unwrap(), 1.0)];
        let above_nyquist = audio(patch, 96, 8_000, 2048, 2048);
        assert!(
            above_nyquist.iter().all(|frame| frame[0] == 0.0),
            "slot {slot}"
        );
        assert!(above_nyquist.iter().any(|frame| frame[1].abs() > 1e-3));
    }
}

#[test]
fn matrix_targets_pan_a_single_oscillator_and_leave_zero_modulation_bit_exact() {
    for slot in 0..3 {
        let mut patch = test_patch();
        let levels = [
            &mut patch.oscillator_a_level,
            &mut patch.oscillator_b_level,
            &mut patch.oscillator_c_level,
        ];
        for (index, level) in levels.into_iter().enumerate() {
            if index != slot {
                *level = 0.0;
            }
        }
        let dry = audio(patch.clone(), 60, RATE, 1024, 1024);
        assert!(
            dry.iter()
                .all(|frame| frame[0].to_bits() == frame[1].to_bits())
        );
        for amount in [-1.0, 1.0] {
            patch.mod_routes = vec![route(ModDestination::oscillator_pan(slot).unwrap(), amount)];
            let panned = audio(patch.clone(), 60, RATE, 1024, 1024);
            let near = usize::from(amount > 0.0);
            assert!(
                panned
                    .iter()
                    .zip(&dry)
                    .all(|(frame, dry)| frame[near].to_bits() == dry[near].to_bits()
                        && frame[1 - near] == 0.0)
            );
        }
        patch.macros[0] = 0.0;
        let zero = audio(patch.clone(), 60, RATE, 1024, 1024);
        assert_eq!(zero, dry);

        patch.mod_routes = vec![route(ModDestination::oscillator_pitch(slot).unwrap(), 1.0)];
        assert_eq!(audio(patch, 60, RATE, 1024, 1024), dry);
    }
}

#[test]
fn matrix_targets_keep_note_specific_pan_on_its_own_midi_channel() {
    let mut patch = test_patch();
    patch.oscillator_b_level = 0.0;
    patch.oscillator_c_level = 0.0;
    patch.mod_routes = vec![ModRoute {
        source: ModSource::ModWheel,
        destination: ModDestination::OscillatorAPan,
        amount: 1.0,
        ..Default::default()
    }];
    let mut chord = OpenSynth::new(patch.clone());
    let mut reference = OpenSynth::new(patch);
    chord
        .send_midi(&MidiMessage::ControlChange {
            channel: 0,
            controller: 1,
            value: 127,
        })
        .unwrap();
    reference
        .send_midi(&MidiMessage::ControlChange {
            channel: 0,
            controller: 1,
            value: 127,
        })
        .unwrap();
    for synth in [&mut chord, &mut reference] {
        synth.note_on(0, 60, 127);
        synth.note_on(1, 69, 127);
    }
    reference
        .send_midi(&MidiMessage::ControlChange {
            channel: 0,
            controller: 120,
            value: 0,
        })
        .unwrap();
    let mut audible = false;
    for _ in 0..1024 {
        let frame = chord.next_stereo(RATE);
        let alone = reference.next_stereo(RATE);
        assert_eq!(frame[0].to_bits(), alone[0].to_bits());
        audible |= (frame[1] - alone[1]).abs() > 1e-3;
    }
    assert!(audible);
}

#[test]
fn matrix_targets_apply_adsr_in_each_native_envelope_coordinate() {
    let controls = ["amp", "filter_env", "env3", "env4"];
    let sources = [
        ModSource::AmpEnvelope,
        ModSource::FilterEnvelope,
        ModSource::Env3,
        ModSource::Env4,
    ];
    let bases = [0.005, 0.008, 0.3, 0.01];
    let offsets = [0.09, 0.1, 0.25, 0.08];
    let fields = ["attack", "decay", "sustain", "release"];
    for (slot, (prefix, source)) in controls.into_iter().zip(sources).enumerate() {
        let mut base = test_patch();
        base.mod_routes = vec![ModRoute {
            source,
            destination: ModDestination::OscillatorAPan,
            amount: 0.8,
            ..Default::default()
        }];
        for (field, value) in fields.into_iter().zip(bases) {
            assert!(base.set_param(&format!("{prefix}.{field}"), value));
        }
        let original = audio(base.clone(), 60, RATE, 3200, 1600);
        let mut modulated = base.clone();
        modulated.mod_routes.extend(
            ENVELOPE[slot]
                .into_iter()
                .zip(offsets)
                .map(|(destination, amount)| route(destination, amount)),
        );
        let native_values = [
            ENVELOPE_STAGE_SECONDS
                .denormalize(ENVELOPE_STAGE_SECONDS.normalize(bases[0]).unwrap() + offsets[0])
                .unwrap(),
            ENVELOPE_DECAY_SECONDS
                .denormalize(ENVELOPE_DECAY_SECONDS.normalize(bases[1]).unwrap() + offsets[1])
                .unwrap(),
            bases[2] + offsets[2],
            ENVELOPE_RELEASE_SECONDS
                .denormalize(ENVELOPE_RELEASE_SECONDS.normalize(bases[3]).unwrap() + offsets[3])
                .unwrap(),
        ];
        for (field, value) in fields.into_iter().zip(native_values) {
            assert!(base.set_param(&format!("{prefix}.{field}"), value));
        }
        let changed = audio(modulated, 60, RATE, 3200, 1600);
        let expected = audio(base, 60, RATE, 3200, 1600);
        for segment in [0..256, 256..900, 1300..1600, 1680..2300] {
            assert_ne!(original[segment.clone()], changed[segment], "{prefix}");
        }
        assert_eq!(changed, expected, "{prefix}");
    }
}

#[test]
fn squared_sustain_modulates_the_control_before_converting_to_gain() {
    let mut base = test_patch();
    base.squared_sustain_controls = true;
    base.sustain = 0.0625;
    base.attack = 0.001;
    base.decay = 0.005;
    let mut modulated = base.clone();
    modulated.mod_routes.push(route(ENVELOPE[0][2], 0.25));
    base.sustain = 0.25;
    assert_eq!(
        audio(modulated, 60, RATE, 3200, 1600),
        audio(base, 60, RATE, 3200, 1600)
    );
}

#[test]
fn matrix_targets_roundtrip_all_new_destinations_through_parameters_and_json() {
    let new_destinations = &MOD_DESTINATION_TABLE[40..];
    for (chunk_idx, chunk) in new_destinations.chunks(MAX_MOD_ROUTES).enumerate() {
        let base_id = 40 + chunk_idx * MAX_MOD_ROUTES;
        let mut patch = test_patch();
        patch.mod_routes = chunk
            .iter()
            .copied()
            .map(|destination| route(destination, 0.075))
            .collect();
        let parameters = patch.to_ocp_params().unwrap();
        let mut numeric = SynthPatch::default();
        numeric.apply_params(Some(&parameters));
        let json = serde_json::to_string(&patch).unwrap();
        let decoded: SynthPatch = serde_json::from_str(&json).unwrap();
        for (index, &destination) in chunk.iter().enumerate() {
            assert_eq!(
                mod_destination_value(destination),
                Some((base_id + index) as u8)
            );
            assert_eq!(numeric.mod_routes[index].destination, destination);
            assert_eq!(decoded.mod_routes[index].destination, destination);
        }
        let expected = audio(patch, 60, RATE, 3200, 1600);
        assert_eq!(audio(numeric, 60, RATE, 3200, 1600), expected);
        assert_eq!(audio(decoded, 60, RATE, 3200, 1600), expected);
    }
}

#[test]
fn matrix_targets_recompute_release_bounds_and_skip_static_lifetime_proofs_only_when_needed() {
    let mut patch = test_patch();
    patch.release = 0.01;
    patch.mod_routes = vec![route(ModDestination::Env1Release, 0.25)];
    let note_on = MidiEvent {
        time_samples: 0,
        track_index: 0,
        event: MidiMessage::NoteOn {
            channel: 0,
            note: 60,
            velocity: 127,
        },
    };
    let note_off = MidiEvent {
        time_samples: 400,
        track_index: 0,
        event: MidiMessage::NoteOff {
            channel: 0,
            note: 60,
        },
    };
    let events = [&note_on, &note_off];
    assert!(
        try_render_note_window(&events, 800..1600, &patch, RATE, 120.0, None, None)
            .unwrap()
            .is_none()
    );

    let end = 400 + (patch.max_amp_release_seconds() * f64::from(RATE)).ceil() as usize;
    let samples = audio(patch.clone(), 60, RATE, end + 32, 400);
    assert!(samples[800..1600].iter().any(|frame| frame[0].abs() > 1e-3));
    assert!(samples[end + 1..].iter().all(|frame| *frame == [0.0; 2]));

    let params = patch.to_ocp_params().unwrap();
    assert_eq!(
        SynthPatch::params_amp_release_seconds(&params),
        Some(patch.max_amp_release_seconds())
    );
    patch.mod_routes[0].destination = ModDestination::Env2Release;
    assert_eq!(patch.max_amp_release_seconds(), patch.release);
    assert!(
        try_render_note_window(&events, 800..1600, &patch, RATE, 120.0, None, None)
            .unwrap()
            .is_some()
    );
}

#[test]
fn matrix_targets_render_release_and_reset_without_allocating() {
    let mut patch = test_patch();
    patch.filter2_enabled = true;
    patch.oscillator_a_waveform = Waveform::Wavetable;
    patch.mod_routes = vec![
        route(ModDestination::OscillatorAPitch, 0.2),
        route(ModDestination::OscillatorBFineTune, 0.1),
        route(ModDestination::OscillatorCPan, -0.4),
        route(ModDestination::FilterOutputLevel, -0.1),
        route(ModDestination::Filter2OutputLevel, 0.1),
        route(ModDestination::Env1Attack, 0.08),
        ModRoute {
            source: ModSource::FilterEnvelope,
            destination: ModDestination::Env1Release,
            amount: 0.1,
            auxiliary: Some(ModSource::Macro1),
            slew_up: 0.001,
            ..Default::default()
        },
        ModRoute {
            source: ModSource::AmpEnvelope,
            destination: ModDestination::Env2Decay,
            amount: 0.1,
            ..Default::default()
        },
    ];
    let mut synth = OpenSynth::new(patch);
    synth.prepare_live_parameters(RATE);
    let mut first = [[0.0; 2]; 4096];
    let mut second = [[0.0; 2]; 4096];
    let allocations = crate::test_alloc::operations(|| {
        for buffer in [&mut first, &mut second] {
            synth.reset();
            synth.set_live_parameter("osc.a.pitch_track", 0.0);
            synth.set_live_parameter("filter.level_out", 0.9);
            synth.set_live_parameter("filter2.level_out", 0.8);
            synth.note_on(0, 60, 127);
            for (index, frame) in buffer.iter_mut().enumerate() {
                if index == 512 {
                    synth.note_off(0, 60);
                }
                *frame = synth.next_stereo(RATE);
            }
        }
    });
    assert_eq!(allocations, 0);
    assert_eq!(first, second);
    assert!(first.iter().flatten().any(|sample| sample.abs() > 1e-3));
}

#[test]
fn matrix_targets_tune_the_sub_in_semitones_and_cents() {
    let mut patch = test_patch();
    patch.oscillator_a_pan = 1.0;
    patch.oscillator_b_pan = 1.0;
    patch.oscillator_c_pan = 1.0;
    patch.oscillator_c_semitones = 2.0;
    patch.sub_level = 0.4;
    patch.sub_pan = -1.0;
    patch.sub_semitones = -12.0;
    for (destination, key, scale, base) in [
        (ModDestination::SubPitch, "sub.semitones", 48.0, -12.0),
        (ModDestination::SubFineTune, "sub.fine", 100.0, 0.0),
    ] {
        for amount in [-0.25, 0.0, 0.5] {
            let mut dynamic = patch.clone();
            dynamic.mod_routes = vec![ModRoute {
                pitch_range: 48.0,
                ..route(destination, amount)
            }];
            let mut expected = patch.clone();
            assert!(expected.set_param(key, base + scale * amount));
            let actual = audio(dynamic, 55, RATE, 2048, 2048);
            let expected = audio(expected, 55, RATE, 2048, 2048);
            assert!(actual == expected, "{destination:?}, amount {amount}");
        }
    }
}
