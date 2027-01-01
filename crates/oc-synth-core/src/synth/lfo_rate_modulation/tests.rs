use super::*;

const SR: u32 = 8_000;
const INV_SR: f64 = 1.0 / SR as f64;

fn patch() -> SynthPatch {
    SynthPatch {
        oscillator_a_waveform: Waveform::Sine,
        oscillator_a_level: 0.5,
        oscillator_b_level: 0.0,
        oscillator_c_level: 0.0,
        noise_level: 0.0,
        sub_level: 0.0,
        filter_wet: 0.0,
        velocity_to_amp: 0.0,
        lfo_pitch_cents: 120.0,
        lfo_rate: 5.0,
        lfo_sync: false,
        lfo_retrigger: false,
        mod_routes: Vec::new(),
        ..Default::default()
    }
}

fn voice_on(synth: &mut OpenSynth) {
    synth.note_on(0, 60, 110);
}

fn render(patch: SynthPatch) -> Vec<[f32; 2]> {
    let mut synth = OpenSynth::new(patch);
    voice_on(&mut synth);
    (0..4_096).map(|_| synth.next_stereo(SR)).collect()
}

fn rate(source: ModSource, amount: f64) -> ModRoute {
    ModRoute {
        source,
        destination: ModDestination::Lfo1Rate,
        amount,
        ..Default::default()
    }
}

#[test]
fn lfo_rate_ids_and_learn_targets_round_trip_all_lanes() {
    let mut patch = patch();
    for slot in 0..10 {
        let target = ModDestination::lfo_rate(slot).unwrap();
        let id = 70 + slot as u8;
        assert_eq!(mod_destination_value(target), Some(id));
        assert_eq!(mod_destination_from_value(f64::from(id)), target);
        let key = if slot == 0 {
            "lfo.rate".to_owned()
        } else {
            format!("lfo{}.rate", slot + 1)
        };
        assert!(
            oc_device_schema::synth::synth_catalog()
                .mod_learn_targets
                .iter()
                .any(|entry| entry.control == key && entry.destination == usize::from(id))
        );
        patch.mod_routes.push(ModRoute {
            destination: target,
            ..rate(ModSource::Macro1, 0.5)
        });
    }
    assert_eq!(ModDestination::lfo_rate(10), None);
    let params = patch.to_ocp_params().unwrap();
    let mut decoded = SynthPatch::default();
    decoded.apply_params(Some(&params));
    for (slot, route) in decoded.mod_routes.iter().take(10).enumerate() {
        assert_eq!(Some(route.destination), ModDestination::lfo_rate(slot));
        assert_eq!(route.amount, 0.5);
    }
}

#[test]
fn lfo_rate_polarity_and_auxiliary_match_audio_from_the_effective_hz() {
    let patch = patch();
    let reference = render(patch.clone());
    for (source, invert_aux, bipolar, expected_rate) in [
        (1.0, false, false, 10.0),
        (1.0, true, false, 2.5),
        (0.0, false, true, 2.5),
        (0.5, false, true, 5.0),
        (0.0, false, false, 5.0),
    ] {
        let mut routed = patch.clone();
        routed.macros = [source, 1.0, 0.0, 0.0];
        routed.mod_routes.push(ModRoute {
            bipolar,
            auxiliary: Some(ModSource::Macro2),
            auxiliary_inverted: invert_aux,
            ..rate(ModSource::Macro1, 1.0)
        });
        let output = render(routed);
        let mut expected = patch.clone();
        expected.lfo_rate = expected_rate;
        assert_eq!(output, render(expected));
        assert_eq!(output == reference, expected_rate == patch.lfo_rate);
    }
}

#[test]
fn lfo_rate_integrates_previous_lfo_output_without_jumping_phase() {
    let mut patch = patch();
    patch.extra_lfos[0].rate = 10.0;
    patch.extra_lfos[0].sync = false;
    patch.extra_lfos[0].retrigger = false;
    patch.mod_routes.push(rate(ModSource::Lfo2, 1.0));
    let mut synth = OpenSynth::new(patch);
    voice_on(&mut synth);
    let mut lower = u64::MAX;
    let mut upper = 0;
    for _ in 0..800 {
        let phase = synth.lfo_phase_accumulator;
        let prior_output = synth.lfo_runtime[1].output;
        let previous = phase_increment_scaled(5.0 * prior_output.exp2(), INV_SR);
        synth.next_stereo(SR);
        let increment = synth.lfo_phase_accumulator.wrapping_sub(phase);
        assert_eq!(increment, previous);
        lower = lower.min(increment);
        upper = upper.max(increment);
    }
    assert_eq!(lower, phase_increment_scaled(5.0, INV_SR));
    assert_eq!(upper, phase_increment_scaled(10.0, INV_SR));

    let phase = synth.lfo_phase_accumulator;
    synth.set_param("mod.1.amount", 0.0);
    assert_eq!(synth.lfo_phase_accumulator, phase);
    synth.next_stereo(SR);
    assert_eq!(
        synth.lfo_phase_accumulator,
        phase.wrapping_add(phase_increment_scaled(5.0, INV_SR))
    );
    synth.set_param("lfo.retrigger", 1.0);
    synth.set_param("lfo.phase", 90.0);
    voice_on(&mut synth);
    assert_eq!(synth.lfo_phase_accumulator, phase_accumulator(0.25));
}

#[test]
fn lfo_rate_leaves_stopped_and_per_voice_routes_ineffective() {
    for (sync, hz, source, auxiliary) in [
        (true, 5.0, ModSource::AmpEnvelope, None),
        (false, 0.0, ModSource::Macro1, None),
        (false, 5.0, ModSource::AmpEnvelope, None),
        (false, 5.0, ModSource::Macro1, Some(ModSource::Velocity)),
    ] {
        let mut patch = patch();
        patch.lfo_sync = sync;
        patch.lfo_rate = hz;
        patch.macros[0] = 1.0;
        let unrouted = render(patch.clone());
        patch.mod_routes.push(ModRoute {
            auxiliary,
            ..rate(source, 1.0)
        });
        assert_eq!(render(patch), unrouted);
    }
}

#[test]
fn lfo_rate_synced_pcm_matches_clock_from_legacy_and_straight_divisions() {
    for sync_div in [
        None,
        Some(
            LFO_SYNC_DIVISIONS
                .iter()
                .position(|&beats| beats == 1.0)
                .unwrap(),
        ),
    ] {
        let mut synced = patch();
        synced.lfo_rate = 0.0; // The unused free clock may be stopped.
        synced.lfo_rate_x10 = true;
        synced.lfo_sync = true;
        synced.lfo_division = 2;
        synced.lfo_sync_div = sync_div;
        let unrouted = render(synced.clone());
        synced.mod_routes.push(rate(ModSource::Constant, 1.0));
        let output = render(synced);
        let mut expected = patch();
        expected.lfo_rate = 4.0; // 120 BPM, one beat per cycle, doubled.
        assert_eq!(output, render(expected));
        assert_ne!(output, unrouted);
    }
}

#[test]
fn lfo_rate_synced_dotted_and_triplet_clocks_follow_live_tempo() {
    let mut patch = patch();
    patch.lfo_sync = true;
    patch.lfo_sync_div = Some(
        LFO_SYNC_DIVISIONS
            .iter()
            .position(|&beats| beats == 1.5)
            .unwrap(),
    );
    patch.extra_lfos[8].sync = true;
    patch.extra_lfos[8].sync_div = Some(
        LFO_SYNC_DIVISIONS
            .iter()
            .position(|&beats| beats == 2.0 / 3.0)
            .unwrap(),
    );
    patch.mod_routes = vec![
        rate(ModSource::ModWheel, 1.0),
        ModRoute {
            destination: ModDestination::Lfo10Rate,
            ..rate(ModSource::ModWheel, -1.0)
        },
    ];
    let mut synth = OpenSynth::new(patch);
    voice_on(&mut synth);
    for (tempo, wheel, dotted_hz, triplet_hz) in [
        (90.0, 0, 1.0, 2.25),
        (90.0, 127, 2.0, 1.125),
        (150.0, 127, 2.5 / 1.5 * 2.0, 1.875),
        (150.0, 0, 2.5 / 1.5, 3.75),
    ] {
        let dotted_phase = synth.lfo_phase_accumulator;
        let triplet_phase = synth.extra_lfo_phase_accumulators[8];
        synth.set_tempo(tempo, SR).unwrap();
        synth.set_mod_wheel(0, wheel);
        assert_eq!(synth.lfo_phase_accumulator, dotted_phase);
        assert_eq!(synth.extra_lfo_phase_accumulators[8], triplet_phase);
        synth.next_stereo(SR);
        assert_eq!(
            synth.lfo_phase_accumulator.wrapping_sub(dotted_phase),
            phase_increment_scaled(dotted_hz, INV_SR)
        );
        assert_eq!(
            synth.extra_lfo_phase_accumulators[8].wrapping_sub(triplet_phase),
            phase_increment_scaled(triplet_hz, INV_SR)
        );
    }
}

#[test]
fn lfo_rate_source_grid_steps_without_phase_jumps_and_matches_rendered_pcm() {
    for (step, dotted, triplet, expected) in [
        (21, false, false, [2.0, 4.0, 16.0, 0.5, 0.125]),
        (22, true, false, [8.0 / 3.0, 8.0, 32.0, 2.0 / 3.0, 0.25]),
        (23, false, true, [3.0, 8.0, 32.0, 1.0, 0.25]),
    ] {
        let mut preset = patch();
        preset.lfo_sync = true;
        preset.lfo_rate_states[0] =
            LfoSyncGrid::new(f64::from(step) / 42.0, dotted, triplet).map(LfoRateState::SyncGrid);
        preset.mod_routes.push(rate(ModSource::Macro1, 0.25));
        let mut live = OpenSynth::new(preset.clone());
        voice_on(&mut live);
        for ((macro_value, depth), hz) in [
            (0.0, 0.25),
            (0.5, 0.25),
            (1.0, 0.25),
            (0.5, -0.25),
            (1.0, -0.25),
        ]
        .into_iter()
        .zip(expected)
        {
            let phase = live.lfo_phase_accumulator;
            live.set_param("macro.1", macro_value);
            live.set_param("mod.1.amount", depth);
            assert_eq!(live.lfo_phase_accumulator, phase);
            live.next_stereo(SR);
            assert_eq!(
                live.lfo_phase_accumulator.wrapping_sub(phase),
                phase_increment_scaled(hz, INV_SR)
            );
            preset.macros[0] = macro_value;
            preset.mod_routes[0].amount = depth;
            let mut reference = patch();
            reference.lfo_rate = hz;
            assert_eq!(render(preset.clone()), render(reference));
        }
    }
}

fn clock_patch() -> SynthPatch {
    let mut patch = patch();
    patch.extra_lfos[0].shape_type = LfoShapeType::ChaosB;
    patch.extra_lfos[0].smooth = 0.16;
    patch.extra_lfos[0].rate = 15.0;
    patch.extra_lfos[0].sync = false;
    patch.extra_lfos[0].retrigger = false;
    patch.mod_routes.push(ModRoute {
        slew_up: 0.03,
        slew_down: 0.04,
        ..rate(ModSource::Lfo2, 1.0)
    });
    patch
}

#[test]
fn lfo_rate_clock_keeps_smooth_chaotic_history_through_silent_spans() {
    let patch = clock_patch();
    let mut fast = OpenSynth::new(patch.clone());
    let mut stepped = OpenSynth::new(patch.clone());
    let mut silence = vec![f32::NAN; 2_000];
    let allocations = crate::test_alloc::operations(|| {
        fast.render_interleaved(&mut silence, SR);
        for _ in 0..1_000 {
            stepped.next_stereo(SR);
        }
        voice_on(&mut fast);
        voice_on(&mut stepped);
        for _ in 0..256 {
            assert_eq!(fast.next_stereo(SR), stepped.next_stereo(SR));
        }
        fast.reset();
    });
    assert_eq!(allocations, 0);
    assert!(silence.iter().all(|&sample| sample == 0.0));
    let mut fresh = OpenSynth::new(patch.clone());
    voice_on(&mut fast);
    voice_on(&mut fresh);
    for _ in 0..256 {
        assert_eq!(fast.next_stereo(SR), fresh.next_stereo(SR));
    }
}

fn clock_notes() -> [MidiEvent; 2] {
    let note_on = MidiEvent {
        time_samples: 1_000,
        event: MidiMessage::NoteOn {
            channel: 0,
            note: 60,
            velocity: 110,
        },
        track_index: 0,
    };
    let note_off = MidiEvent {
        time_samples: 3_500,
        event: MidiMessage::NoteOff {
            channel: 0,
            note: 60,
        },
        track_index: 0,
    };
    [note_on, note_off]
}

#[test]
fn lfo_rate_source_free_clock_can_start_from_zero_and_stop_again() {
    let mut imported = patch();
    imported.lfo_rate = 0.0;
    imported.lfo_rate_states[0] = Some(LfoRateState::NormalizedFree);
    imported.mod_routes.push(rate(ModSource::Macro1, 1.0));
    let mut live = OpenSynth::new(imported.clone());
    voice_on(&mut live);
    for (value, hz) in [(0.0, 0.0), (0.5, 6.25), (1.0, 100.0), (0.0, 0.0)] {
        let phase = live.lfo_phase_accumulator;
        live.set_param("macro.1", value);
        live.next_stereo(SR);
        assert_eq!(
            live.lfo_phase_accumulator.wrapping_sub(phase),
            phase_increment_scaled(hz, INV_SR)
        );
        imported.macros[0] = value;
        let mut reference = patch();
        reference.lfo_rate = hz;
        assert_eq!(render(imported.clone()), render(reference));
    }
    live.set_param("lfo.rate", 0.25);
    live.set_param("mod.1.amount", -1.0);
    live.set_param("macro.1", 1.0);
    let phase = live.lfo_phase_accumulator;
    live.next_stereo(SR);
    assert_eq!(live.lfo_phase_accumulator, phase);
}

fn straight_grid() -> Option<LfoRateState> {
    LfoSyncGrid::new(0.5, false, false).map(LfoRateState::SyncGrid)
}

#[test]
fn lfo_rate_seek_replays_dynamic_history() {
    for (sync, grid) in [(false, None), (true, None), (true, straight_grid())] {
        let mut patch = clock_patch();
        patch.lfo_sync = sync;
        patch.lfo_division = 2;
        patch.lfo_rate_states[0] = grid;
        patch.mod_routes[0].amount = 0.25;
        let notes = clock_notes();
        let events = [&notes[0], &notes[1]];
        let range = 1_600..3_900;
        let full = render_track_with_patch(&events, 4_000, SR, patch.clone(), 120.0);
        assert_ne!(
            full,
            render_track_with_patch(
                &events,
                4_000,
                SR,
                {
                    let mut unrouted = patch.clone();
                    unrouted.mod_routes.clear();
                    unrouted
                },
                120.0
            )
        );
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
            try_render_note_window(&events, range.clone(), &patch, SR, 120.0, None, None)
                .unwrap()
                .is_none()
        );
    }
}

#[test]
fn lfo_rate_seek_keeps_bulk_clock_for_steady_routes() {
    for (sync, grid) in [(false, None), (true, None), (true, straight_grid())] {
        let mut patch = patch();
        patch.lfo_sync = sync;
        patch.lfo_division = 2;
        patch.lfo_rate_states[0] = grid;
        let notes = clock_notes();
        let events = [&notes[0], &notes[1]];
        let range = 1_600..3_900;
        patch.macros[0] = 1.0;
        patch.mod_routes = vec![rate(ModSource::Macro1, 1.0)];
        let full = render_track_with_patch(&events, 4_000, SR, patch.clone(), 120.0);
        let seek = try_render_note_window(&events, range.clone(), &patch, SR, 120.0, None, None)
            .unwrap()
            .expect("a steady rate route can use the closed-form seek");
        assert_eq!(seek, full[range.start * 2..range.end * 2]);
    }
}

#[test]
fn lfo_rate_handles_live_wheel_changes_and_clamps_before_times_ten() {
    let mut patch = patch();
    patch.lfo_rate = 80.0;
    patch.lfo_rate_x10 = true;
    patch.mod_routes.push(rate(ModSource::ModWheel, 1.0));
    let mut synth = OpenSynth::new(patch);
    for (wheel, hz) in [(0, 800.0), (127, 1_000.0), (0, 800.0)] {
        let phase = synth.lfo_phase_accumulator;
        synth.set_mod_wheel(7, wheel);
        synth.next_stereo(SR);
        assert_eq!(
            synth.lfo_phase_accumulator,
            phase.wrapping_add(phase_increment_scaled(hz, INV_SR))
        );
    }
}
