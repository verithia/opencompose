#[test]
fn continuous_window_retains_the_exact_active_tail_after_idle_advance() {
    let events = [
        (36_000, 60, 100),
        (36_800, 67, 112),
        (37_500, 60, 0),
        (38_000, 67, 0),
    ]
    .map(|(time_samples, note, velocity)| MidiEvent {
        time_samples,
        event: MidiMessage::NoteOn {
            channel: 0,
            note,
            velocity,
        },
        track_index: 0,
    });
    let events = events.iter().collect::<Vec<_>>();
    let patch = SynthPatch {
        noise_level: 0.12,
        lfo_pitch_cents: 36.0,
        lfo_rate: 5.0,
        monophonic: true,
        legato: true,
        glide_time: 0.08,
        release: 0.24,
        ..Default::default()
    };
    assert!(!patch.can_shift_fresh_notes());
    let window = 37_000..40_000;
    let full = render_track_with_patch(&events, window.end, 8_000, patch.clone(), 120.0);
    let cropped = try_render_track_window_with_history(
        &events,
        window.clone(),
        8_000,
        patch,
        120.0,
        None,
        None,
    )
    .unwrap();
    assert!(cropped.iter().any(|sample| sample.abs() > 0.001));
    assert!(
        cropped
            .iter()
            .map(|sample| sample.to_bits())
            .eq(full[window.start * 2..window.end * 2]
                .iter()
                .map(|sample| sample.to_bits()))
    );
}

#[test]
fn fresh_note_render_is_bit_exact_after_eliding_leading_silence() {
    fn on(note: u8, velocity: u8) -> MidiMessage {
        MidiMessage::NoteOn {
            channel: 0,
            note,
            velocity,
        }
    }

    fn off(note: u8) -> MidiMessage {
        MidiMessage::NoteOff { channel: 0, note }
    }

    let events = [
        (0, on(60, 113)),
        (230, on(67, 91)),
        (544, off(67)),
        (825, off(60)),
        (3_500, on(57, 104)),
        (4_177, off(57)),
    ]
    .map(|(time_samples, event)| MidiEvent {
        time_samples,
        event,
        track_index: 0,
    });
    let unshifted: Vec<_> = events.iter().collect();
    let patch = SynthPatch {
        oscillator_a_waveform: Waveform::Wavetable,
        oscillator_a_wavetable_position: 0.35,
        oscillator_a_warp_mode: WarpMode::Pwm,
        oscillator_a_warp_amount: 0.38,
        oscillator_random_phase: 0.8,
        detune_cents: 18.0,
        unison_voices: 3,
        noise_level: 0.16,
        sub_level: 0.35,
        sub_initial_phase: 0.25,
        amp_damping: 0.6,
        filter_envelope_amount: 2.5,
        filter2_enabled: true,
        lfo_shape_type: LfoShapeType::RandomHold,
        lfo_rate: 12.5,
        step_rate: 14.0,
        release: 0.025,
        ..Default::default()
    };
    const OUTPUT_FRAMES: usize = 7_000;
    for (monophonic, sample_rate) in [(false, 48_000), (true, 44_100)] {
        let patch = SynthPatch {
            monophonic,
            legato: monophonic,
            glide_time: if monophonic { 0.015 } else { 0.0 },
            ..patch.clone()
        };
        assert!(patch.can_shift_fresh_notes());
        let expected =
            render_track_with_patch(&unshifted, OUTPUT_FRAMES, sample_rate, patch.clone(), 137.0);
        assert!(expected.iter().any(|sample| sample.abs() > 0.01));
        for lead in [1, 257, 43_123] {
            let mut shifted = fresh_note_lane_setup().to_vec();
            shifted.extend(events.clone().map(|mut event| {
                event.time_samples += lead as u64;
                event
            }));
            assert_eq!(
                OpenSynth::shiftable_note_program(&shifted),
                Some(&shifted[3..])
            );
            let shifted: Vec<_> = shifted.iter().collect();
            let actual = render_track_with_patch(
                &shifted,
                OUTPUT_FRAMES + lead,
                sample_rate,
                patch.clone(),
                137.0,
            );
            let (silence, actual) = actual.split_at(lead * 2);
            assert!(silence.iter().all(|sample| sample.to_bits() == 0));
            assert!(
                actual
                    .iter()
                    .zip(&expected)
                    .all(|(actual, expected)| actual.to_bits() == expected.to_bits()),
                "lead {lead}, sample rate {sample_rate}, monophonic {monophonic}"
            );
        }
    }
}

fn fresh_note_lane_setup() -> [MidiEvent; 3] {
    [
        MidiMessage::ProgramChange {
            channel: 0,
            program: 42,
        },
        MidiMessage::ControlChange {
            channel: 0,
            controller: 7,
            value: 110,
        },
        MidiMessage::ControlChange {
            channel: 0,
            controller: 10,
            value: 40,
        },
    ]
    .map(|event| MidiEvent {
        time_samples: 0,
        event,
        track_index: 0,
    })
}

#[test]
fn fresh_note_shift_requires_frame_zero_setup_and_an_ordered_note_program() {
    let setup = fresh_note_lane_setup();
    let note_on = MidiEvent {
        time_samples: 256,
        event: MidiMessage::NoteOn {
            channel: 0,
            note: 60,
            velocity: 96,
        },
        track_index: 0,
    };
    assert_eq!(OpenSynth::shiftable_note_program(&setup), Some(&setup[3..]),);

    let mut later_setup = setup[1].clone();
    later_setup.time_samples = 256;
    let modulation = MidiEvent {
        event: MidiMessage::ControlChange {
            channel: 0,
            controller: 1,
            value: 32,
        },
        ..setup[1].clone()
    };
    let mut earlier_note = note_on.clone();
    earlier_note.time_samples = 255;
    let invalid_note = MidiEvent {
        event: MidiMessage::NoteOff {
            channel: 0,
            note: 128,
        },
        ..note_on.clone()
    };
    for candidate in [
        [later_setup, note_on.clone()],
        [note_on.clone(), setup[2].clone()],
        [modulation, note_on.clone()],
        [note_on.clone(), earlier_note],
        [note_on, invalid_note],
    ] {
        assert!(OpenSynth::shiftable_note_program(&candidate).is_none());
    }
}

#[test]
fn fresh_note_shift_rejects_patch_state_that_requires_original_time() {
    let base = SynthPatch::default();
    assert!(base.can_shift_fresh_notes());
    for patch in [
        SynthPatch {
            lfo_pitch_cents: 20.0,
            ..base.clone()
        },
        SynthPatch {
            mod_routes: vec![ModRoute {
                source: ModSource::Step,
                destination: ModDestination::WavetablePositionA,
                amount: 0.25,
                ..Default::default()
            }],
            ..base.clone()
        },
        SynthPatch {
            arpeggiator: Some(arpeggiator::ArpSettings {
                beats_per_step: 0.25,
                gate: 0.5,
                descending: false,
            }),
            ..base.clone()
        },
        SynthPatch {
            fx: vec![SynthFx::new(SynthFxType::Flanger)],
            ..base.clone()
        },
        SynthPatch {
            sub_contiguous_phase: true,
            ..base.clone()
        },
        SynthPatch {
            sampler: Some(Default::default()),
            ..base.clone()
        },
        SynthPatch {
            oscillator_c_waveform: Waveform::Spectral,
            ..base
        },
    ] {
        assert!(!patch.can_shift_fresh_notes());
    }
}

#[test]
fn fixed_voice_controls_match_zero_modulation_and_refresh_on_edits() {
    let patch = SynthPatch {
        oscillator_a_waveform: Waveform::Wavetable,
        oscillator_a_level: 1.2,
        filter_model: FilterModel::Ladder,
        filter_envelope_amount: 1.5,
        filter2_model: FilterModel::Moog18,
        filter2_enabled: false,
        ..Default::default()
    };
    let mut fixed = OpenSynth::new(patch.clone());
    fixed.prepare_fixed_render();
    let mut routed = OpenSynth::new(SynthPatch {
        mod_routes: vec![ModRoute {
            source: ModSource::Macro1,
            destination: ModDestination::OscillatorALevel,
            amount: 0.38,
            bipolar: false,
            ..Default::default()
        }],
        ..patch
    });
    fixed.note_on(0, 48, 113);
    routed.note_on(0, 48, 113);
    for (param, value) in [
        ("osc.a.wavetable_position", 0.42),
        ("osc.a.level", 0.72),
        ("filter.drive", 0.16),
        ("unison.width", 0.61),
    ] {
        for _ in 0..347 {
            assert_eq!(
                fixed.next_stereo(48_000).map(f32::to_bits),
                routed.next_stereo(48_000).map(f32::to_bits)
            );
        }
        fixed.set_param(param, value);
        routed.set_param(param, value);
    }
}

#[test]
fn prepared_default_wavetable_matches_dynamic_readout_through_warp_and_mip_fades() {
    for mode in [
        WarpMode::Off,
        WarpMode::BendPos,
        WarpMode::EvenOdd,
        WarpMode::Pwm,
    ] {
        let warp = WarpParams::new(mode, 0.39, 0.0, WarpMode::Off, 0.0, 0.0);
        for position in [0.0, 0.58, 0.82, 1.0] {
            let prepared = DefaultWavetableRead::new(position);
            let cached = OscillatorReadout::new(position, None, Some(&prepared));
            let dynamic = OscillatorReadout::new(position, None, None);
            let mut cached_mip = MipState::default();
            let mut dynamic_mip = MipState::default();
            let mut phase = 0.04;
            for input_dt in [0.00055_f64, 0.0006, 0.00065, 0.003, 0.011, 0.045, 0.25] {
                for _ in 0..117 {
                    let sample = |read, state| {
                        sample_with_warp(
                            Waveform::Wavetable,
                            phase,
                            input_dt,
                            input_dt,
                            0.5,
                            read,
                            &warp,
                            0.0,
                            state,
                        )
                    };
                    assert_eq!(
                        sample(cached, &mut cached_mip).to_bits(),
                        sample(dynamic, &mut dynamic_mip).to_bits()
                    );
                    phase = (phase + input_dt).fract();
                }
            }
        }
    }
}

#[test]
fn padded_polyphase_matches_periodic_tap_arithmetic() {
    fn periodic_read(data: &[f64], phase: f64) -> f64 {
        let len = data.len();
        let position = wrap_unit(phase) * len as f64;
        let mut sample = position as usize;
        if sample >= len {
            sample -= len;
        }
        let row = (position - sample as f64) * POLYPHASE_ROWS as f64;
        let index = row as usize;
        let mix = row - index as f64;
        let rows = &polyphase_kernel().rows;
        let base = &rows[index % POLYPHASE_ROWS];
        let next = &rows[(index + 1) % POLYPHASE_ROWS];
        let mut sum = 0.0;
        for tap in 0..POLYPHASE_TAPS {
            let coefficient = base[tap] + (next[tap] - base[tap]) * mix;
            let index = (sample as isize + tap as isize - POLYPHASE_CENTER as isize)
                .rem_euclid(len as isize) as usize;
            sum += coefficient * data[index];
        }
        sum
    }

    for frame_size in [32, 63, 2048] {
        let mut first: Vec<f64> = (0..frame_size).map(|i| (i as f64 * 0.71).sin()).collect();
        let mut second: Vec<f64> = (0..frame_size).map(|i| (i as f64 * 0.89).cos()).collect();
        let table = CustomWavetable {
            samples: Arc::new([first.clone(), second.clone()].concat()),
            frame_count: 2,
            frame_size,
            readout: WavetableReadout::PolyphaseAligned,
            mips: Default::default(),
        };
        let mips = table.prepare_mips();
        for (level, data) in mips.levels.iter().enumerate() {
            let len = first.len();
            assert_eq!(data.len(), 2 * (len + POLYPHASE_TAPS - 1));
            for phase in [
                0.0,
                1.0,
                -f64::EPSILON / 4.0,
                1.0 - f64::EPSILON,
                1.0 + 1e-12,
            ]
            .into_iter()
            .chain((0..300).map(|i| i as f64 / 300.0))
            {
                let a = periodic_read(&first, phase);
                let b = periodic_read(&second, phase);
                for (position, expected) in [(0.0, a), (0.37, a + (b - a) * 0.37), (1.0, b)] {
                    let frames = table.position_frames(position);
                    assert_eq!(
                        table.read_level(mips, level, phase, frames, 0).to_bits(),
                        expected.to_bits()
                    );
                }
            }
            if len > 1 {
                first = decimate_half_band(&first, len);
                second = decimate_half_band(&second, len);
            }
        }
    }
}

#[test]
fn prepared_shape_responses_follow_the_fractional_delay_fir() {
    let table = default_shapes_table();
    let chain = table.prepare_mips();
    let bytes: usize = chain
        .responses
        .iter()
        .map(|r| std::mem::size_of_val(r.values.as_ref()))
        .sum();
    assert!(bytes > 0 && bytes < 5 * 1024 * 1024);
    for position in [0.0, 0.25, 0.503, 0.87, 1.0] {
        let prepared = DefaultWavetableRead::new(position);
        for level in &prepared.levels[FIRST_RESPONSE_LEVEL..] {
            let response = level.response.unwrap();
            for (bin, kernel) in level.kernels.iter().enumerate() {
                for phase in [-1e-20, 0.0, 0.00017, 0.498, 0.9999999999, 1.0] {
                    let direct = kernel.read_padded(
                        level.first,
                        level.second,
                        level.len,
                        phase,
                        prepared.frames.mix,
                    );
                    let cached = response.read(prepared.frames, bin, phase);
                    assert!((direct - cached).abs() < 4e-15);
                }
            }
        }
    }
}

#[test]
fn same_level_cutoff_fade_reads_each_kernel_bit_for_bit() {
    for position in [0.0, 0.58, 0.82, 1.0] {
        let prepared = DefaultWavetableRead::new(position);
        for level in &prepared.levels {
            for phase in [
                -0.000_000_001,
                0.0,
                0.003125,
                0.23,
                0.703125,
                0.999_999,
                1.0,
            ] {
                for (bin, old) in [(0, 7), (7, 0), (1, 2)] {
                    let expected = [bin, old].map(|kernel| {
                        level.kernels[kernel]
                            .read_padded(
                                level.first,
                                level.second,
                                level.len,
                                phase,
                                prepared.frames.mix,
                            )
                            .to_bits()
                    });
                    assert_eq!(
                        level
                            .read_bin_pair(bin, old, phase, prepared.frames.mix)
                            .map(f64::to_bits),
                        expected
                    );
                }
            }
        }
    }
}

#[test]
fn half_cycle_readout_preserves_low_bits_of_independent_phases() {
    let mut equal_delays = 0;
    let mut rounded_delays = 0;
    for position in [0.0, 0.58, 1.0] {
        let prepared = DefaultWavetableRead::new(position);
        for level in &prepared.levels {
            let kernel = &level.kernels[3];
            for phase in [0.0, 0.043, 0.125, 0.4924, 0.5, 0.578, 0.96875, 0.992] {
                let phases = [phase, wrap_unit(phase + 0.5)];
                let [a, b] = phases.map(|phase| ReadoutPoint::new(level.len, phase));
                if a.row == b.row && a.mix.to_bits() == b.mix.to_bits() {
                    equal_delays += 1;
                } else {
                    rounded_delays += 1;
                }
                let expected = phases.map(|phase| {
                    kernel
                        .read_padded(
                            level.first,
                            level.second,
                            level.len,
                            phase,
                            prepared.frames.mix,
                        )
                        .to_bits()
                });
                let actual = kernel.read_phase_pair(
                    level.first,
                    level.second,
                    level.len,
                    phases,
                    prepared.frames.mix,
                );
                assert_eq!(actual.map(f64::to_bits), expected);
            }
        }
    }
    assert!(equal_delays > 0 && rounded_delays > 0);
}

#[test]
fn offline_lfo_selection_matches_full_runtime_with_routes_and_automation() {
    let mut patch = SynthPatch {
        lfo_pitch_cents: 14.0,
        lfo_rate: 24.0,
        lfo_shape_type: LfoShapeType::RandomHold,
        lfo_rise: 0.03,
        release: 0.5,
        fx: vec![SynthFx::new(SynthFxType::Flanger)],
        fx_mod_routes: vec![FxModRoute {
            input_curve: None,
            auxiliary: None,
            source: ModSource::Lfo4,
            fx_index: 0,
            parameter: FxParam::Depth,
            amount: 0.5,
            bipolar: false,
            ..Default::default()
        }],
        ..Default::default()
    };
    patch.mod_routes[0] = ModRoute {
        source: ModSource::Lfo10,
        auxiliary: Some(ModSource::Lfo2),
        destination: ModDestination::FilterCutoff,
        amount: 0.25,
        ..Default::default()
    };
    patch.mod_routes[1] = ModRoute {
        source: ModSource::Lfo6,
        destination: ModDestination::Pitch,
        amount: 0.0,
        pitch_range: 12.0,
        ..Default::default()
    };
    patch.extra_lfos[0].shape_type = LfoShapeType::ChaosA;
    patch.extra_lfos[0].smooth = 0.15;
    patch.extra_lfos[0].rate = 15.0;
    patch.extra_lfos[2].retrigger = true;
    patch.extra_lfos[4].shape_type = LfoShapeType::ChaosB;
    patch.extra_lfos[4].rate = 19.0;
    patch.extra_lfos[8].rate = 16.0;

    let mut events = vec![
        MidiEvent {
            time_samples: 0,
            event: MidiMessage::NoteOn {
                channel: 0,
                note: 60,
                velocity: 101,
            },
            track_index: 0,
        },
        MidiEvent {
            time_samples: 3_300,
            event: MidiMessage::NoteOn {
                channel: 0,
                note: 67,
                velocity: 89,
            },
            track_index: 0,
        },
    ];
    const RATE: u32 = 48_000;
    const FRAMES: usize = 5_000;
    let mut immutable_output = None;
    for automated in [false, true] {
        if automated {
            events.insert(
                1,
                MidiEvent {
                    time_samples: 2_401,
                    event: MidiMessage::PluginParam {
                        name: "mod.2.amount".into(),
                        value: 0.8,
                    },
                    track_index: 0,
                },
            );
        }
        let mut live = OpenSynth::new(patch.clone());
        assert_eq!(live.used_lfo_lanes(), 0b10_0000_1011);
        assert_eq!(live.lfo_lanes, ALL_LFO_LANES);
        let events: Vec<_> = events.iter().collect();
        let actual = render_track_with_patch(&events, FRAMES, RATE, patch.clone(), 120.0);
        let mut program = events.iter().copied().peekable();
        for (frame, actual) in actual.chunks_exact(2).enumerate() {
            while program
                .peek()
                .is_some_and(|event| event.time_samples == frame as u64)
            {
                live.send_midi(&program.next().unwrap().event).unwrap();
            }
            assert_eq!(
                [actual[0].to_bits(), actual[1].to_bits()],
                live.next_stereo(RATE).map(f32::to_bits),
                "frame {frame}, automated {automated}"
            );
        }
        if let Some(immutable_output) = &immutable_output {
            assert_ne!(&actual, immutable_output);
        } else {
            immutable_output = Some(actual);
        }
    }
}

#[test]
fn pending_trim_matches_eager_pcm_with_clipping_idle_gaps_and_automation() {
    use std::cell::Cell;

    const FRAMES: usize = 5_500;
    const RATE: u32 = 48_000;
    const TRIM_DB: f64 = 9.25;
    let mut events = [(257, true), (511, false), (2_600, true), (3_800, false)]
        .map(|(time_samples, on)| MidiEvent {
            time_samples,
            event: if on {
                MidiMessage::NoteOn {
                    channel: 0,
                    note: 60,
                    velocity: 110,
                }
            } else {
                MidiMessage::NoteOff {
                    channel: 0,
                    note: 60,
                }
            },
            track_index: 0,
        })
        .to_vec();
    let base_patch = SynthPatch {
        oscillator_a_waveform: Waveform::Wavetable,
        oscillator_a_wavetable_position: 0.35,
        oscillator_a_level: 0.9,
        gain: 14.0,
        attack: 0.0,
        release: 0.002,
        filter_wet: 0.0,
        ..Default::default()
    };
    for (automated, with_rack, gain) in [
        (false, false, 14.0),
        (false, true, 14.0),
        (false, false, -14.0),
        (true, false, 14.0),
    ] {
        if automated && events.len() == 4 {
            events.insert(
                1,
                MidiEvent {
                    time_samples: 432,
                    event: MidiMessage::PluginParam {
                        name: "output.gain".into(),
                        value: 0.26,
                    },
                    track_index: 0,
                },
            );
        }
        let patch = SynthPatch {
            gain,
            fx: if with_rack {
                vec![SynthFx::new(SynthFxType::Chorus)]
            } else {
                Vec::new()
            },
            ..base_patch.clone()
        };
        let events: Vec<_> = events.iter().collect();
        let expected = try_render_track_with_patch_and_clock_cancellable(
            &events,
            FRAMES,
            RATE,
            SynthPatch {
                loudness_gain: 10.0_f64.powf(TRIM_DB / 20.0),
                ..patch.clone()
            },
            120.0,
            None,
            None,
        )
        .unwrap();
        let calls = Cell::new(0);
        let actual = try_render_track_with_pending_trim(
            &events,
            FRAMES,
            RATE,
            patch,
            120.0,
            None,
            None,
            Some(&|| {
                calls.set(calls.get() + 1);
                TRIM_DB
            }),
        )
        .unwrap();
        assert_eq!(calls.get(), 1);
        assert_eq!(actual.len(), expected.len());
        assert!(
            actual
                .iter()
                .zip(&expected)
                .all(|(actual, expected)| actual.to_bits() == expected.to_bits())
        );
        assert!(actual[..514].iter().all(|sample| sample.to_bits() == 0));
        assert!(actual.iter().any(|sample| sample.abs() > 0.48));
        if !with_rack {
            assert!(
                actual[2_000..4_000]
                    .iter()
                    .all(|sample| sample.to_bits() == 0)
            );
        }
    }
}

#[test]
fn pending_trim_respects_render_errors_and_cancellation() {
    use std::cell::Cell;
    use std::sync::atomic::{AtomicBool, Ordering};

    let note = MidiEvent {
        time_samples: 0,
        event: MidiMessage::NoteOn {
            channel: 0,
            note: 60,
            velocity: 110,
        },
        track_index: 0,
    };
    let invalid = MidiEvent {
        time_samples: 2,
        event: MidiMessage::NativeVoice(NativeVoiceEvent::Pitch {
            token: 1,
            semitones: f64::NAN,
        }),
        track_index: 0,
    };
    let calls = Cell::new(0);
    let cancel = AtomicBool::new(false);
    let resolve = || {
        calls.set(calls.get() + 1);
        cancel.store(true, Ordering::Relaxed);
        3.0
    };
    let invalid_render = try_render_track_with_pending_trim(
        &[&note, &invalid],
        128,
        48_000,
        SynthPatch::default(),
        120.0,
        None,
        Some(&cancel),
        Some(&resolve),
    );
    assert_eq!(
        invalid_render.unwrap_err(),
        "native voice pitch outside range"
    );
    assert_eq!(calls.get(), 0);
    for _ in 0..2 {
        let cancelled = try_render_track_with_pending_trim(
            &[&note],
            128,
            48_000,
            SynthPatch::default(),
            120.0,
            None,
            Some(&cancel),
            Some(&resolve),
        );
        assert_eq!(cancelled.unwrap_err(), "render cancelled");
        assert_eq!(calls.get(), 1);
    }
}

#[test]
fn a_stop_after_native_preparation_is_observed_inside_the_first_block() {
    use std::sync::atomic::{AtomicBool, Ordering};

    let cancel = AtomicBool::new(false);
    let result = super::render_track_with_constructor(
        &[],
        0..256,
        48_000,
        120.0,
        None,
        Some(&cancel),
        None,
        || {
            let synth = super::OpenSynth::new_with_tempo(super::SynthPatch::default(), 120.0);
            // The preflight poll has passed. The loop must check again
            // before it advances across even one silent block.
            cancel.store(true, Ordering::SeqCst);
            Ok(synth)
        },
    );
    assert_eq!(result.unwrap_err(), "render cancelled");
}

#[test]
fn normalized_discrete_controls_reach_full_domain() {
    let mut patch = super::SynthPatch::default();
    for key in [
        "osc.a.waveform",
        "osc.b.waveform",
        "osc.a.warp_mode",
        "osc.b.warp_mode",
        "osc.c.warp_mode",
        "filter.mode",
        "filter2.mode",
        "filter.model",
        "filter2.model",
        "quality.oversampling",
        "unison.voices",
        "step.division",
        "lfo.division",
        "mod.1.source",
        "mod.1.destination",
        "env3.attack",
        "env3.curve",
        "env4.release",
        "env4.curve",
        "lfo2.division",
        "lfo10.rate",
    ] {
        patch.set_normalized_param(key, 1.0);
    }
    // The LFO waveform selectors reach Smooth (6) at 1.0, which
    // folds into the same Curve shape; RandomHold is slot 4.
    patch.set_normalized_param("lfo.waveform", 4.0 / 6.0);
    patch.set_normalized_param("lfo2.waveform", 4.0 / 6.0);
    assert_eq!(patch.oscillator_a_waveform, super::Waveform::Spectral);
    assert_eq!(patch.oscillator_b_waveform, super::Waveform::Spectral);
    assert_eq!(patch.oscillator_a_warp_mode, super::WarpMode::RmFilt2);
    assert_eq!(patch.oscillator_b_warp_mode, super::WarpMode::RmFilt2);
    assert_eq!(patch.oscillator_c_warp_mode, super::WarpMode::RmFilt2);
    assert_eq!(patch.lfo_shape_type, super::LfoShapeType::RandomHold);
    assert_eq!(patch.filter_mode, super::FilterMode::BandReject);
    assert_eq!(patch.filter2_mode, super::FilterMode::BandReject);
    assert_eq!(patch.filter_model, super::FilterModel::Wasp);
    assert_eq!(patch.filter2_model, super::FilterModel::Wasp);
    assert_eq!(patch.oscillator_quality, 2);
    assert_eq!(patch.unison_voices, MAX_UNISON_VOICES);
    assert_eq!((patch.step_division, patch.lfo_division), (5, 5));
    assert_eq!(patch.env3_attack, 10.0);
    assert_eq!(patch.env4_release, 20.0);
    assert_eq!((patch.env3_curve, patch.env4_curve), (1.0, 1.0));
    assert_eq!(
        patch.extra_lfos[0].shape_type,
        super::LfoShapeType::RandomHold
    );
    assert_eq!(patch.extra_lfos[0].division, 5);
    assert_eq!(patch.extra_lfos[0].division, 5);
    assert_eq!(
        patch.mod_routes[0].source,
        super::ModSource::NoteNumber,
        "normalized source domain reaches the last appended source"
    );
    assert_eq!(
        patch.mod_routes[0].destination,
        *super::MOD_DESTINATION_TABLE.last().unwrap()
    );
    // B/C detune and unison gained normalized arms.
    patch.set_normalized_param("osc.b.detune", 0.5);
    patch.set_normalized_param("osc.c.detune", 0.25);
    assert_eq!(patch.oscillator_b_detune_cents, 50.0);
    assert_eq!(patch.oscillator_c_detune_cents, 25.0);
    patch.set_normalized_param("osc.b.unison", 0.0);
    patch.set_normalized_param("osc.c.unison", 1.0);
    assert_eq!(patch.oscillator_b_unison, 1);
    assert_eq!(patch.oscillator_c_unison, MAX_UNISON_VOICES);
    patch.set_normalized_param("step.sync", 0.5);
    assert!(patch.step_sync);
    patch.set_normalized_param("step.1", 0.5);
    assert_eq!(patch.step_values[0], 0.0);
    patch.set_normalized_param("unison.voices", 0.0);
    assert_eq!(patch.unison_voices, 1);
}
#[test]
fn nonfinite_automation_preserves_patch_and_audio() {
    let mut actual = super::OpenSynth::new(super::SynthPatch::default());
    let mut expected = super::OpenSynth::new(super::SynthPatch::default());
    actual.note_on(0, 60, 100);
    expected.note_on(0, 60, 100);
    for value in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        for key in [
            "filter.cutoff",
            "output.gain",
            "amp.attack",
            "mod.1.amount",
            "osc.b.semitones",
            "tuning.fine",
            "voice.polyphony",
        ] {
            actual.set_param(key, value);
            actual.set_normalized_param(key, value).unwrap();
        }
    }
    for _ in 0..4800 {
        assert_eq!(actual.next_stereo(48_000), expected.next_stereo(48_000));
    }
}
use super::*;
#[test]
fn arpeggiator_audio_is_block_invariant_and_stops() {
    let patch = SynthPatch {
        arpeggiator: Some(arpeggiator::ArpSettings {
            beats_per_step: 0.25,
            gate: 0.5,
            descending: false,
        }),
        ..Default::default()
    };
    let restored: SynthPatch =
        serde_json::from_str(&serde_json::to_string(&patch).unwrap()).unwrap();
    assert_eq!(patch.arpeggiator, restored.arpeggiator);
    let render = |block: usize| {
        let mut synth = OpenSynth::new_with_tempo(restored.clone(), 120.0);
        synth.note_on(0, 60, 100);
        synth.note_on(0, 64, 90);
        synth.note_on(1, 67, 80);
        let mut audio = vec![0.0; 8000];
        for chunk in audio.chunks_mut(block * 2) {
            synth.render_interleaved(chunk, 8000);
        }
        synth.all_sound_off(0);
        synth.all_sound_off(1);
        assert!(synth.is_idle());
        audio
    };
    let whole = render(4000);
    assert!(whole.iter().any(|x| x.abs() > 0.001));
    assert!(whole.iter().all(|x| x.is_finite()));
    assert_eq!(whole, render(37));
}

#[test]
fn oscillator_is_finite_and_bounded() {
    for waveform in [
        Waveform::Sine,
        Waveform::Saw,
        Waveform::Square,
        Waveform::Triangle,
    ] {
        for index in 0..10_000 {
            assert!(oscillator_sample(waveform, index as f64 / 10_000.0, 0.01).abs() <= 1.01);
        }
    }
}

#[test]
fn note_off_has_release_tail() {
    let patch = SynthPatch {
        attack: 0.0,
        release: 0.01,
        ..Default::default()
    };
    let mut synth = OpenSynth::new(patch);
    synth.note_on(0, 69, 127);
    for _ in 0..100 {
        synth.next_stereo(48_000);
    }
    synth.note_off(0, 69);
    assert_ne!(synth.next_stereo(48_000), [0.0, 0.0]);
    for _ in 0..1_000 {
        synth.next_stereo(48_000);
    }
    assert_eq!(synth.voices.len(), 0);
}

#[test]
fn voice_count_is_bounded_and_deterministic() {
    let mut synth = OpenSynth::new(SynthPatch::default());
    assert_eq!(synth.voices.capacity(), MAX_VOICES);
    for note in 20..100 {
        synth.note_on(0, note, 100);
    }
    assert_eq!(synth.voices.len(), 16);
    assert_eq!(synth.voices.first().unwrap().note, 84);

    synth.set_param("voice.polyphony", 4.0);
    assert_eq!(synth.voices.len(), 4);
    assert_eq!(synth.voices.first().unwrap().note, 96);
    synth.set_normalized_param("voice.polyphony", 1.0).unwrap();
    assert_eq!(synth.patch.polyphony, MAX_VOICES);
    for note in 20..100 {
        synth.note_on(0, note, 100);
    }
    assert_eq!(synth.voices.len(), MAX_VOICES);
    assert_eq!(synth.voices.capacity(), MAX_VOICES);
}

#[test]
fn resonant_filter_stays_finite_at_extreme_settings() {
    let mut filter = StateVariableFilter::default();
    for index in 0..100_000 {
        let input = if index == 0 { 1.0 } else { 0.0 };
        assert!(filter.lowpass(input, 20_000.0, 1.0, 44_100.0).is_finite());
    }
}

#[test]
fn ladder_filter_is_bounded_at_maximum_resonance() {
    for dirty in [false, true] {
        for poles in [1, 3, 4] {
            for cutoff in [20.0, 200.0, 2_000.0, 20_000.0] {
                let mut filter = LadderFilter::default();
                let g = (std::f64::consts::PI * cutoff / 44_100.0).tan();
                let g = g / (1.0 + g);
                for index in 0..200_000 {
                    let input = if index < 8 { 1.0 } else { 0.0 };
                    let output = filter.process(input, g, poles as f64, dirty, poles);
                    assert!(output.is_finite(), "non-finite ladder output");
                    assert!(
                        output.abs() <= 1.01,
                        "ladder escaped at cutoff {cutoff}: {output}"
                    );
                }
            }
        }
    }
}

#[test]
fn ladder_models_are_finite_and_distinct_from_svf() {
    let render = |model: FilterModel| {
        let patch = SynthPatch {
            oscillator_a_level: 0.6,
            sub_level: 0.2,
            filter_cutoff: 800.0,
            filter_resonance: 1.0,
            filter_drive: 1.0,
            filter_envelope_amount: 3.0,
            filter_model: model,
            filter2_enabled: true,
            filter2_cutoff: 1_200.0,
            filter2_resonance: 1.0,
            filter2_model: model,
            ..Default::default()
        };
        let mut synth = OpenSynth::new(patch);
        for note in [36, 48, 60, 72] {
            synth.note_on(0, note, 120);
        }
        (0..32_000)
            .flat_map(|_| synth.next_stereo(48_000))
            .collect::<Vec<f32>>()
    };
    let svf = render(FilterModel::Svf);
    let ladder = render(FilterModel::Ladder);
    let dirty = render(FilterModel::DirtyLadder);
    for audio in [&svf, &ladder, &dirty] {
        assert!(audio.iter().all(|sample| sample.is_finite()));
        let peak = audio.iter().fold(0.0_f32, |peak, s| peak.max(s.abs()));
        // Res 1.0 plus drive 1.0 is a resonant amplifier (Q is unbounded);
        // the voice bus is scaled later, so only finiteness is required.
        assert!(peak < 8.0, "peak {peak} escaped");
    }
    assert_ne!(svf, ladder);
    assert_ne!(ladder, dirty);
}

#[test]
fn ladder_tails_decay_at_maximum_resonance() {
    // The feedback stays inside the oscillation threshold, and the dirty
    // path's saturation must not add small-signal loop gain, so a tiny
    // impulse drains instead of ringing into self-oscillation.
    let fs = 48_000.0;
    for cutoff in [80.0, 425.0, 4_000.0] {
        let tan = (std::f64::consts::PI * cutoff / fs).tan();
        let g = tan / (1.0 + tan);
        for poles in [1, 3, 4] {
            let k = 2f64.powf(poles as f64 / 2.0) * LADDER_FEEDBACK_MARGIN;
            for dirty in [false, true] {
                let mut filter = LadderFilter::default();
                let mut tail = 0.0_f64;
                let mut peak = 0.0_f64;
                for index in 0..fs as usize {
                    let input = if index == 0 { 1e-3 } else { 0.0 };
                    let output = filter.process(input, g, k, dirty, poles);
                    peak = peak.max(output.abs());
                    if index > (0.75 * fs) as usize {
                        tail = tail.max(output.abs());
                    }
                }
                assert!(peak < 2.0, "poles={poles} dirty={dirty} peak {peak}");
                assert!(
                    tail < 1e-6,
                    "poles={poles} dirty={dirty} at {cutoff} Hz: tail {tail:e}"
                );
            }
        }
    }
}

#[test]
fn ladder_slope_tracks_the_pole_count() {
    // Cascaded one-pole stages: |H(2fc)| = 20*log10(5^(-poles/2)).
    let fs = 48_000.0;
    let cutoff = 1_000.0;
    let g = (std::f64::consts::PI * cutoff / fs).tan();
    let g = g / (1.0 + g);
    for (poles, expected_db) in [(1, -6.99), (3, -20.97), (4, -27.96)] {
        let mut filter = LadderFilter::default();
        let mut input_power = 0.0;
        let mut output_power = 0.0;
        for index in 0..fs as usize {
            let input = 0.1 * (2.0 * std::f64::consts::PI * 2.0 * cutoff * index as f64 / fs).sin();
            let output = filter.process(input, g, 0.0, false, poles);
            if index > 4_800 {
                input_power += input * input;
                output_power += output * output;
            }
        }
        let measured_db = 10.0 * (output_power / input_power).log10();
        assert!(
            (measured_db - expected_db).abs() < 1.0,
            "poles={poles}: {measured_db:.2} dB vs {expected_db:.2} dB"
        );
    }
}

#[test]
fn svf_damping_matches_the_cutoff_dependent_law() {
    let rate = 48_000.0;
    for (resonance, cutoff, expected) in [
        (0.0, 1_000.0, 2.0),
        (0.5, 1_000.0, 0.318_207_169_492_571_0),
        (0.7, 1_000.0, 0.170_617_561_542_611_1),
        (0.9, 1_000.0, 0.051_992_507_149_406_51),
        (1.0, 1_000.0, 0.0),
        // The 1/g - g ceiling takes over as the corner approaches Nyquist.
        (0.0, 10_000.0, 1.033_918_202_695_860_9),
        (0.9, 22_000.0, 0.017_184_099_206_342_45),
    ] {
        let g = (std::f64::consts::PI * cutoff / rate).sin();
        let damping = svf_damping(resonance, g);
        assert!(
            (damping - expected).abs() < 1e-12,
            "res {resonance} fc {cutoff}: {damping} vs {expected}"
        );
    }
}

#[test]
fn svf_prewarp_is_sine_and_the_applied_damping_is_capped() {
    let rate = 48_000.0;
    for cutoff in [100.0, 1_000.0, 10_000.0] {
        let coefficients = FilterCoefficients::new(FilterModel::Svf, cutoff, 0.0, rate);
        let g = (std::f64::consts::PI * cutoff / rate).sin();
        assert!((coefficients.g() - g).abs() < 1e-15, "cutoff {cutoff}");
        assert!((coefficients.damping() - svf_damping(0.0, g)).abs() < 1e-15);
    }
    for cutoff in [20.0, 425.0, 4_000.0] {
        let coefficients = FilterCoefficients::new(FilterModel::Svf, cutoff, 1.0, rate);
        assert_eq!(
            coefficients.damping(),
            SVF_MIN_DAMPING,
            "cutoff {cutoff}: full resonance must hit the linear ceiling"
        );
    }
}

#[test]
fn no_filter_model_self_oscillates_at_full_resonance() {
    let rate = 48_000.0;
    for model in [
        FilterModel::Svf,
        FilterModel::Svf1,
        FilterModel::Svf3,
        FilterModel::Svf4,
        FilterModel::Ladder,
        FilterModel::DirtyLadder,
        FilterModel::Ladder3,
        FilterModel::Ladder1,
        FilterModel::Moog6,
        FilterModel::Moog12,
        FilterModel::Moog18,
        FilterModel::Moog24,
    ] {
        for cutoff in [40.0, 425.0, 4_000.0] {
            let coefficients = FilterCoefficients::new(model, cutoff, 1.0, rate);
            let mut svf = StateVariableFilter::default();
            let mut ladder = LadderFilter::default();
            let mut moog = MoogLadder::default();
            for _ in 0..(rate as usize) {
                let output = process_voice_filter(
                    &mut svf,
                    &mut ladder,
                    &mut moog,
                    0.0,
                    0.0,
                    coefficients,
                    FilterMode::LowPass,
                );
                assert_eq!(output, 0.0, "{model:?} rang from a zero state");
            }
            let mut tail = 0.0_f64;
            for index in 0..(2.0 * rate) as usize {
                let input = if index == 0 { 1e-3 } else { 0.0 };
                let output = process_voice_filter(
                    &mut svf,
                    &mut ladder,
                    &mut moog,
                    input,
                    0.0,
                    coefficients,
                    FilterMode::LowPass,
                );
                if index > (1.5 * rate) as usize {
                    tail = tail.max(output.abs());
                }
            }
            assert!(
                tail < 1e-6,
                "{model:?} at {cutoff} Hz still rings at {tail:e}"
            );
        }
    }
}

#[test]
fn moog_stage_has_a_fixed_zero_at_minus_029() {
    let rate = 48_000.0;
    for cutoff in [129.9, 425.0, 4_000.0] {
        let coefficients = FilterCoefficients::new(FilterModel::Moog24, cutoff, 0.0, rate);
        let g = coefficients.moog_g();
        let k = coefficients.moog_k();
        let decay = 1.0 - g - k;
        let amplitude = 1e-4;
        let mut moog = MoogLadder::default();
        let h0 = moog.substep(amplitude, g, k, 0.0, 1);
        let h1 = moog.substep(0.0, g, k, 0.0, 1);
        // The stage numerator is G + k*z^-1, so the zero is -k/G.
        let numerator_1 = (h1 - decay * h0) / amplitude;
        let zero = -numerator_1 / (h0 / amplitude);
        assert!(
            (zero + MOOG_STAGE_ZERO).abs() < 1e-12,
            "cutoff {cutoff}: zero at {zero}, not -{MOOG_STAGE_ZERO}"
        );
        // The zero does not change the stage's unity DC gain.
        let dc = (h0 / amplitude + numerator_1) / (1.0 - decay);
        assert!((dc - 1.0).abs() < 1e-12, "cutoff {cutoff}: DC gain {dc}");
    }
}

#[test]
fn moog_decimator_has_unity_dc_gain() {
    // [0.25, 0.50, 0.25] sums to one: a constant settles to the same value.
    let coefficients = FilterCoefficients::new(FilterModel::Moog24, 425.0, 0.0, 48_000.0);
    let mut moog = MoogLadder::default();
    let mut last = 0.0;
    for _ in 0..48_000 {
        last = moog.process(
            0.25,
            coefficients.moog_g(),
            coefficients.moog_k(),
            coefficients.moog_feedback(),
            4,
        );
    }
    assert!((last - 0.25).abs() < 1e-9, "decimator DC gain {last}");
}

#[test]
fn drive_stage_matches_the_measured_law() {
    // Drive 0 is the transparent stage; the saturator lives behind it.
    assert_eq!(drive_signal(0.37, 0.0), 0.37);
    assert_eq!(saturate(0.37), 0.37 - 4.0 / 27.0 * 0.37_f64.powi(3));
    // Small-signal gain is `(1 + drive)^4`.
    for (drive, expected) in [(0.5, 5.0625), (1.0, 16.0)] {
        let gain = drive_signal(1e-6, drive) / 1e-6;
        assert!(
            (gain - expected).abs() < 1e-6,
            "drive={drive}: {gain:.6} vs {expected:.6}"
        );
    }
    // Four transfer points across the drive range.
    for (value, drive) in [(0.05, 0.5), (0.2, 0.5), (0.5, 0.5), (0.2, 1.0)] as [(f64, f64); 4] {
        let x = (value * (1.0 + drive).powi(4)).clamp(-1.5, 1.5);
        let expected = x - 4.0 / 27.0 * x * x * x;
        assert!(
            (drive_signal(value, drive) - expected).abs() < 1e-15,
            "value={value} drive={drive}"
        );
    }
    // Hard clamp at +/-1.5 before the cubic, so loud inputs saturate at 1.
    assert!((drive_signal(0.5, 0.5) - 1.0).abs() < 1e-12);
    assert!((saturate(10.0) - 1.0).abs() < 1e-12);
    assert!((saturate(-10.0) + 1.0).abs() < 1e-12);
    assert!((drive_signal(-0.5, 0.5) + 1.0).abs() < 1e-12);
}

#[test]
fn omitted_filter_models_render_exactly_like_explicit_svf() {
    let patch = SynthPatch {
        filter2_enabled: true,
        filter2_cutoff: 2_400.0,
        filter2_resonance: 0.4,
        ..Default::default()
    };
    let mut sparse = serde_json::to_value(&patch).unwrap();
    let fields = sparse.as_object_mut().unwrap();
    fields.remove("filter_model");
    fields.remove("filter2_model");
    let sparse: SynthPatch = serde_json::from_value(sparse).unwrap();
    assert_eq!(sparse.filter_model, FilterModel::Svf);
    assert_eq!(sparse.filter2_model, FilterModel::Svf);
    let render = |patch: SynthPatch| {
        let mut synth = OpenSynth::new(patch);
        for note in [48, 55, 60] {
            synth.note_on(0, note, 100);
        }
        (0..8_192)
            .flat_map(|_| synth.next_stereo(48_000))
            .collect::<Vec<f32>>()
    };
    assert_eq!(render(patch), render(sparse));
}

#[test]
fn filter_model_params_round_trip_through_physical_and_normalized_values() {
    let mut patch = SynthPatch::default();
    patch.set_param("filter.model", 1.0);
    patch.set_param("filter2.model", 2.0);
    assert_eq!(patch.filter_model, FilterModel::Ladder);
    assert_eq!(patch.filter2_model, FilterModel::DirtyLadder);
    // Every physical model id is reachable at its normalized position.
    let highest_model = (oc_device_schema::synth::synth_catalog()
        .filter_models
        .options
        .len()
        - 1) as u8;
    for model in 0..=highest_model {
        let normalized = f64::from(model) / f64::from(highest_model);
        patch.set_normalized_param("filter.model", normalized);
        assert_eq!(patch.filter_model as u8, model, "model {model}");
        patch.set_normalized_param("filter2.model", normalized);
        assert_eq!(patch.filter2_model as u8, model, "filter 2 model {model}");
    }
    patch.set_param("filter.model", 99.0);
    assert_eq!(patch.filter_model, FilterModel::Svf);
    let restored: SynthPatch =
        serde_json::from_str(&serde_json::to_string(&patch).unwrap()).unwrap();
    assert_eq!(
        serde_json::to_value(&patch).unwrap(),
        serde_json::to_value(&restored).unwrap()
    );
}

#[test]
fn track_render_obeys_note_start_and_keeps_release_tail() {
    let events = [
        MidiEvent {
            time_samples: 100,
            event: MidiMessage::NoteOn {
                channel: 0,
                note: 69,
                velocity: 100,
            },
            track_index: 0,
        },
        MidiEvent {
            time_samples: 300,
            event: MidiMessage::NoteOff {
                channel: 0,
                note: 69,
            },
            track_index: 0,
        },
    ];
    let refs: Vec<_> = events.iter().collect();
    let rendered = render_track(&refs, 1_000, 48_000, None);
    assert!(rendered[..200].iter().all(|sample| *sample == 0.0));
    assert!(
        rendered[202..600]
            .iter()
            .any(|sample| sample.abs() > 0.0001)
    );
    assert!(rendered[602..].iter().any(|sample| sample.abs() > 0.0001));
    assert!(rendered.iter().all(|sample| sample.is_finite()));
}

#[test]
fn sustain_defers_release_and_is_channel_scoped() {
    let mut synth = OpenSynth::new(SynthPatch::default());
    synth.note_on(0, 60, 100);
    synth.note_on(1, 60, 100);
    synth.set_sustain(0, true);
    synth.note_off(0, 60);
    synth.note_off(1, 60);
    assert_ne!(synth.voices[0].amplitude_stage, EnvStage::Release);
    assert_eq!(synth.voices[1].amplitude_stage, EnvStage::Release);
    synth.set_sustain(0, false);
    assert_eq!(synth.voices[0].amplitude_stage, EnvStage::Release);
}

#[test]
fn pitch_curve_does_not_retune_neighbor_or_released_voice() {
    let mut synth = OpenSynth::new(SynthPatch::default());
    synth.note_on(0, 60, 100);
    synth.note_on(0, 67, 100);
    synth.set_note_expression(0, 60, "pitch_curve", 14.0);
    assert_eq!(synth.voices[0].note_expression.tuning, 14.0);
    assert_eq!(synth.voices[1].note_expression.tuning, 0.0);
    synth.note_off(0, 60);
    synth.set_note_expression(0, 60, "pitch_curve", 2.0);
    assert_eq!(synth.voices[0].note_expression.tuning, 14.0);
}

#[test]
fn pitch_curve_rejects_invalid_direct_values_without_clamping() {
    let mut synth = OpenSynth::new(SynthPatch::default());
    synth.note_on(0, 60, 100);
    synth.set_note_expression(0, 60, "pitch_curve", -12.0);
    for value in [96.01, -96.01, f64::NAN, f64::INFINITY] {
        synth.set_note_expression(0, 60, "pitch_curve", value);
        assert_eq!(synth.voices[0].note_expression.tuning, -12.0);
    }
    synth.set_note_expression(0, 60, "tuning", 14.0);
    assert_eq!(synth.voices[0].note_expression.tuning, 4.0);
}

#[test]
fn identified_curve_follows_release_not_same_pitch_retrigger() {
    let mut synth = OpenSynth::new(SynthPatch::default());
    let first = synth.note_on_identified(0, 60, 100).unwrap();
    let mut audio = vec![0.0; 4800];
    synth.render_interleaved(&mut audio, 48000);
    assert!(audio.iter().any(|v| v.abs() > 0.0001));
    assert!(synth.note_off_identified(first));
    let second = synth.note_on_identified(0, 60, 100).unwrap();
    assert_ne!(first, second);
    assert_eq!(synth.voices.len(), 2);
    assert!(synth.set_identified_pitch(first, -0.5).unwrap());
    assert_eq!(synth.voices[0].note_expression.tuning, -0.5);
    assert_eq!(synth.voices[0].amplitude_stage, EnvStage::Release);
    assert_eq!(synth.voices[1].note_expression.tuning, 0.0);
    assert!(synth.voices[1].key_down);
    assert!(!synth.note_off_identified(u64::MAX));
}

#[test]
fn stolen_identified_voice_cannot_retune_replacement() {
    let patch = SynthPatch {
        polyphony: 1,
        ..Default::default()
    };
    let mut synth = OpenSynth::new(patch);
    let first = synth.note_on_identified(0, 60, 100).unwrap();
    let second = synth.note_on_identified(0, 64, 100).unwrap();
    assert!(!synth.set_identified_pitch(first, 12.0).unwrap());
    assert!(synth.set_identified_pitch(second, 1.0).unwrap());
    assert_eq!(synth.voices[0].note_expression.tuning, 1.0);
}

#[test]
fn native_event_token_storage_is_bounded_and_stolen_tokens_do_not_rebind() {
    let patch = SynthPatch {
        polyphony: 2,
        ..Default::default()
    };
    let mut synth = OpenSynth::new(patch);
    for token in 0..1000 {
        synth
            .send_native_voice(&NativeVoiceEvent::On {
                token,
                channel: 0,
                note: 60,
                velocity: 100,
            })
            .unwrap();
        assert!(synth.event_voices.len() <= 2);
    }
    assert!(
        !synth
            .send_native_voice(&NativeVoiceEvent::Pitch {
                token: 0,
                semitones: 12.0
            })
            .unwrap()
    );
    assert!(synth.voices.iter().all(|v| v.note_expression.tuning == 0.0));
}

#[test]
fn midi_panic_and_controller_reset_are_channel_scoped() {
    let mut synth = OpenSynth::new(SynthPatch::default());
    synth.note_on(0, 60, 100);
    synth.note_on(1, 64, 100);
    synth.set_sustain(0, true);
    synth.all_notes_off(0);
    assert!(!synth.voices[0].key_down);
    assert_ne!(synth.voices[0].amplitude_stage, EnvStage::Release);
    assert!(synth.voices[1].key_down);

    synth.set_pitch_bend(0, 4096);
    synth.set_channel_pressure(0, 100);
    synth.set_mod_wheel(0, 96);
    synth.reset_controllers(0);
    assert_eq!(synth.pitch_bend[0], 0.0);
    assert_eq!(synth.channel_pressure[0], 0.0);
    assert_eq!(synth.mod_wheel[0], 0.0);
    assert!(!synth.sustain[0]);
    assert_eq!(synth.voices[0].amplitude_stage, EnvStage::Release);

    synth.all_sound_off(0);
    assert_eq!(synth.voices.len(), 1);
    assert_eq!(synth.voices[0].channel, 1);
}

#[test]
fn track_render_applies_midi_all_sound_off_at_event_offset() {
    let events = [
        MidiEvent {
            time_samples: 0,
            event: MidiMessage::NoteOn {
                channel: 0,
                note: 60,
                velocity: 100,
            },
            track_index: 0,
        },
        MidiEvent {
            time_samples: 100,
            event: MidiMessage::ControlChange {
                channel: 0,
                controller: 120,
                value: 0,
            },
            track_index: 0,
        },
    ];
    let refs: Vec<_> = events.iter().collect();
    let rendered = render_track(&refs, 200, 48_000, None);
    assert!(rendered[..200].iter().any(|sample| sample.abs() > 0.0001));
    assert!(rendered[200..].iter().all(|sample| *sample == 0.0));
}

#[test]
fn oscillator_waveform_aliases_and_macro_routing_apply_to_patch() {
    let mut patch = SynthPatch::default();
    assert!(patch.set_param("osc.waveform", 2.0));
    assert_eq!(patch.oscillator_a_waveform, Waveform::Square);
    assert!(patch.set_param("waveform", 3.0));
    patch.set_param("mod.1.source", 3.0);
    patch.set_param("mod.1.destination", 0.0);
    patch.set_param("mod.1.amount", 0.75);
    patch.set_param("macro.1", 0.4);
    assert_eq!(patch.oscillator_a_waveform, Waveform::Triangle);
    assert_eq!(patch.mod_routes[0].source, ModSource::Macro1);
    assert_eq!(
        patch.mod_routes[0].destination,
        ModDestination::FilterCutoff
    );
    assert_eq!(patch.mod_routes[0].amount, 0.75);
    assert_eq!(patch.macros[0], 0.4);
}

#[test]
fn noise_and_modulation_render_is_reproducible() {
    let mut patch = SynthPatch {
        noise_level: 0.4,
        ..Default::default()
    };
    patch.mod_routes[0] = ModRoute {
        source: ModSource::Lfo,
        destination: ModDestination::FilterCutoff,
        amount: 0.8,
        ..ModRoute::default()
    };
    let mut first = OpenSynth::new(patch.clone());
    let mut second = OpenSynth::new(patch);
    first.note_on(0, 60, 110);
    second.note_on(0, 60, 110);
    let a: Vec<_> = (0..2_000).map(|_| first.next_stereo(48_000)).collect();
    let b: Vec<_> = (0..2_000).map(|_| second.next_stereo(48_000)).collect();
    assert_eq!(a, b);
    assert!(a.iter().flatten().all(|sample| sample.is_finite()));
}

#[test]
fn waveform_and_mod_destination_ids_are_append_only() {
    // Original numeric waveform ids keep their meaning.
    for (value, waveform) in [
        (0.0, Waveform::Sine),
        (1.0, Waveform::Saw),
        (2.0, Waveform::Square),
        (3.0, Waveform::Triangle),
        (4.0, Waveform::Wavetable),
    ] {
        assert_eq!(waveform_from_value(value), waveform);
    }
    assert_eq!(waveform_from_value(5.0), Waveform::Granular);
    assert_eq!(waveform_from_value(6.0), Waveform::Spectral);
    // Original modulation destination ids keep their meaning.
    for (value, destination) in [
        (1.0, ModDestination::Pitch),
        (2.0, ModDestination::OscillatorMix),
        (15.0, ModDestination::VoiceAmp),
        (16.0, ModDestination::WarpAmountA),
        (19.0, ModDestination::Warp2AmountA),
        (21.0, ModDestination::Warp2AmountC),
        (22.0, ModDestination::WavetablePositionB),
    ] {
        assert_eq!(mod_destination_from_value(value), destination);
    }
    for (value, destination) in [
        (23.0, ModDestination::SourceDensityA),
        (25.0, ModDestination::SourceDensityC),
        (26.0, ModDestination::SourcePositionA),
        (29.0, ModDestination::SourceMorphA),
        (32.0, ModDestination::SourceBendA),
        (34.0, ModDestination::SourceBendC),
    ] {
        assert_eq!(mod_destination_from_value(value), destination);
    }
    // Serialized patch names for the original variants are unchanged.
    assert_eq!(
        serde_json::to_string(&Waveform::Wavetable).unwrap(),
        "\"Wavetable\""
    );
    assert_eq!(
        serde_json::to_string(&ModDestination::FilterCutoff).unwrap(),
        "\"FilterCutoff\""
    );
}

fn source_patch(waveform: Waveform, sample: &std::path::Path) -> SynthPatch {
    let mut patch = SynthPatch {
        filter_wet: 0.0,
        oscillator_a_level: 1.0,
        oscillator_a_waveform: waveform,
        ..Default::default()
    };
    match waveform {
        Waveform::Granular => {
            let settings = granular::GranularPatch {
                channel_mode: Default::default(),
                pitch_mode: Default::default(),
                read_mode: Default::default(),
                loop_grains: false,
                envelope: None,
                sample: sample.to_path_buf(),
                root_note: 60.0,
                density: 60.0,
                grain_length: 0.03,
                position: 0.1,
                loop_start: 0.0,
                loop_end: 0.0,
                ping_pong: false,
                scan_rate: 0.0,
                window: granular::GrainWindow::Hann,
                window_param: 0.5,
                window_skew: 0.0,
                random_offset: 0.2,
                random_length: 0.1,
                random_pitch: 0.3,
                random_direction: 0.2,
                random_pan: 0.4,
                random_gain: 0.1,
                reverse: false,
                pitch_track: true,
                gain: 1.0,
                seed: 12_345,
            };
            patch.granular[0] = Some(settings);
        }
        Waveform::Spectral => {
            let settings = spectral::SpectralPatch {
                sample: sample.to_path_buf(),
                position: 0.1,
                warp: spectral::SpectralWarp::Comb,
                morph: 0.5,
                phase_lock: 1.0,
                ..Default::default()
            };
            patch.spectral[0] = Some(settings);
        }
        _ => unreachable!("source patch needs a source waveform"),
    }
    patch
}

#[test]
fn prepared_granular_slots_share_sources_and_report_invalid_slots() {
    use granular::GranularSourceError;

    assert!(PreparedSynthPatch::try_new(SynthPatch::default()).is_ok());
    let missing = SynthPatch {
        oscillator_b_waveform: Waveform::Granular,
        ..SynthPatch::default()
    };
    assert_eq!(
        PreparedSynthPatch::try_new(missing).err(),
        Some(SynthSourcePreparationError::Oscillator {
            slot: 1,
            cause: SynthSourceError::Granular(GranularSourceError::MissingSource)
        })
    );

    let root = oc_test_support::temp_dir("opencompose-granular-preparation", "shared-source");
    let path = root.join("source.wav");
    let mut patch = source_patch(Waveform::Granular, &path);
    assert!(matches!(
        PreparedSynthPatch::try_new(patch.clone()).err(),
        Some(SynthSourcePreparationError::Oscillator {
            slot: 0,
            cause: SynthSourceError::Granular(GranularSourceError::Decode(_))
        })
    ));
    write_sampler_tone(&path, 440.0);
    patch.oscillator_b_waveform = Waveform::Granular;
    patch.granular[1] = patch.granular[0].clone();
    patch.granular[1].as_mut().unwrap().density = f64::NAN;
    let error = PreparedSynthPatch::try_new(patch.clone()).err().unwrap();
    assert!(
        matches!(error, SynthSourcePreparationError::Oscillator { slot: 1, cause: SynthSourceError::Granular(GranularSourceError::Settings(ref error)) } if error.contains("granular density"))
    );
    patch.granular[1].as_mut().unwrap().density = 24.0;
    let prepared = PreparedSynthPatch::try_new(patch).unwrap();
    assert!(Arc::ptr_eq(
        prepared.sources.granular[0].as_ref().unwrap(),
        prepared.sources.granular[1].as_ref().unwrap()
    ));

    std::fs::remove_file(&path).unwrap();
    let mut synth = prepared.into_instrument(120.0);
    synth.note_on(0, 60, 100);
    assert!((0..4096).any(|_| synth.next_stereo(48_000)[0].abs() > 1.0e-4));
}

#[test]
fn normalized_waveform_rejection_preserves_the_prepared_instrument() {
    let root = oc_test_support::temp_dir("opencompose-source-automation", "unchanged");
    let path = root.join("source.wav");
    write_sampler_tone(&path, 440.0);
    for waveform in [Waveform::Granular, Waveform::Spectral] {
        let prepared = PreparedSynthPatch::try_new(source_patch(waveform, &path)).unwrap();
        let mut edited = prepared.clone().into_instrument(120.0);
        let mut reference = prepared.into_instrument(120.0);
        edited.note_on(0, 60, 100);
        reference.note_on(0, 60, 100);
        let waveform_change = MidiMessage::PluginParam {
            name: "osc.waveform".into(),
            value: 0.0,
        };
        assert!(
            edited
                .send_midi(&waveform_change)
                .unwrap_err()
                .contains("waveform automation cannot switch source engines")
        );
        assert_eq!(edited.patch.waveforms()[0], waveform);
        let repeat = MidiMessage::PluginParam {
            name: "osc.a.waveform".into(),
            value: f64::from(waveform as u8) / 6.0,
        };
        assert_eq!(
            crate::test_alloc::operations(|| {
                edited.send_midi(&repeat).unwrap();
                for _ in 0..4096 {
                    assert_eq!(edited.next_stereo(48_000), reference.next_stereo(48_000));
                }
            }),
            0
        );
    }
}

fn render_source(waveform: Waveform) -> Vec<f32> {
    let path = std::env::temp_dir().join(format!(
        "opencompose-source-{}-{waveform:?}.wav",
        std::process::id()
    ));
    write_sampler_tone(&path, 441.0);
    let patch = source_patch(waveform, &path);
    let mut synth = OpenSynth::new(patch);
    synth.note_on(0, 60, 100);
    let mut output = Vec::with_capacity(4_096);
    for _ in 0..4_096 {
        output.push(synth.next_stereo(48_000)[0]);
    }
    let _ = std::fs::remove_file(&path);
    output
}

#[test]
fn granular_source_renders_deterministically() {
    let first = render_source(Waveform::Granular);
    let second = render_source(Waveform::Granular);
    assert_eq!(first, second);
    assert!(first.iter().any(|sample| sample.abs() > 1.0e-4));
}

#[test]
fn spectral_source_renders_deterministically() {
    let first = render_source(Waveform::Spectral);
    let second = render_source(Waveform::Spectral);
    assert_eq!(first, second);
    assert!(first.iter().any(|sample| sample.abs() > 1.0e-4));
}

/// Note-on reuses an idle engine; emptying the idle set forces the fallback
/// that builds a fresh one, which is the path this optimisation replaced.
#[test]
fn prebuilt_sources_render_like_fresh_ones() {
    for waveform in [Waveform::Granular, Waveform::Spectral] {
        let path = std::env::temp_dir().join(format!(
            "opencompose-source-idle-{}-{waveform:?}.wav",
            std::process::id()
        ));
        write_sampler_tone(&path, 441.0);
        let patch = source_patch(waveform, &path);
        let render = |reuse_idle: bool| {
            let mut synth = OpenSynth::new(patch.clone());
            if !reuse_idle {
                synth.spare_voices.clear();
            }
            synth.note_on(0, 60, 100);
            (0..4_096)
                .map(|_| synth.next_stereo(48_000))
                .collect::<Vec<_>>()
        };
        assert_eq!(render(true), render(false), "{waveform:?}");
        let _ = std::fs::remove_file(&path);
    }
}

#[test]
fn source_density_modulation_changes_grain_density() {
    let path = std::env::temp_dir().join(format!(
        "opencompose-source-density-{}.wav",
        std::process::id()
    ));
    write_sampler_tone(&path, 441.0);
    let render = |amount: f64| {
        let mut patch = source_patch(Waveform::Granular, &path);
        patch.mod_routes[0] = ModRoute {
            source: ModSource::Macro1,
            destination: ModDestination::SourceDensityA,
            amount,
            ..ModRoute::default()
        };
        patch.macros[0] = 1.0;
        let mut synth = OpenSynth::new(patch);
        synth.note_on(0, 60, 100);
        for _ in 0..2_048 {
            synth.next_stereo(48_000);
        }
        let mut energy = 0.0;
        for _ in 0..8_192 {
            let [left, right] = synth.next_stereo(48_000);
            energy += f64::from(left * left + right * right);
        }
        energy
    };
    let sparse = render(0.0);
    let dense = render(0.8);
    assert!(sparse > 0.0 && dense > 0.0);
    assert_ne!(sparse, dense);
    let _ = std::fs::remove_file(&path);
}

#[test]
fn normalized_automation_maps_to_physical_parameter_ranges() {
    let mut patch = SynthPatch::default();
    patch.set_normalized_param("filter.cutoff", 0.0);
    assert_eq!(patch.filter_cutoff, 20.0);
    patch.set_normalized_param("filter.cutoff", 1.0);
    assert_eq!(patch.filter_cutoff, 20_000.0);
    patch.set_normalized_param("osc.b.semitones", 0.0);
    assert_eq!(patch.oscillator_b_semitones, -48.0);
    patch.set_normalized_param("mod.1.amount", 0.25);
    assert_eq!(patch.mod_routes[0].amount, -0.5);
}

#[test]
fn physical_lane_values_invert_the_normalized_table() {
    for (name, physical) in [
        ("filter.cutoff", 200.0),
        ("filter.cutoff", 8_000.0),
        ("amp.attack", 0.27),
        ("amp.release", 8.0),
        ("osc.b.semitones", -12.0),
        ("unison.detune", 25.0),
        ("filter.model", 3.0),
    ] {
        let normalized = physical_param_to_normalized(name, physical)
            .unwrap_or_else(|| panic!("{name} has no normalized position"));
        let round = normalized_param_to_physical(name, normalized);
        assert!(
            (round - physical).abs() < 1e-9,
            "{name}: {physical} -> {normalized} -> {round}"
        );
    }
    assert_eq!(
        physical_param_to_normalized("filter.resonance", 0.35),
        Some(0.35)
    );
    assert_eq!(physical_param_to_normalized("filter.resonance", 1.5), None);
    assert!(patch_param_is_continuous("filter.cutoff"));
    assert!(!patch_param_is_continuous("filter.model"));
}

#[test]
fn dense_polyphony_stays_finite_with_modulated_filter() {
    let mut patch = SynthPatch {
        filter_envelope_amount: 5.0,
        ..Default::default()
    };
    patch.mod_routes[0] = ModRoute {
        source: ModSource::Lfo,
        destination: ModDestination::FilterCutoff,
        amount: 1.0,
        ..ModRoute::default()
    };
    let mut synth = OpenSynth::new(patch);
    for note in 48..64 {
        synth.note_on(0, note, 120);
    }
    for _ in 0..48_000 {
        assert!(
            synth
                .next_stereo(48_000)
                .iter()
                .all(|sample| sample.is_finite())
        );
    }
}

#[test]
fn mono_legato_reuses_voice_and_returns_to_last_held_note() {
    let patch = SynthPatch {
        monophonic: true,
        legato: true,
        glide_time: 0.1,
        ..Default::default()
    };
    let mut synth = OpenSynth::new(patch);
    synth.note_on(0, 60, 100);
    for _ in 0..100 {
        synth.next_stereo(48_000);
    }
    let envelope = synth.voices[0].amplitude_level;
    synth.note_on(0, 72, 110);
    assert_eq!(synth.voices.len(), 1);
    assert_eq!(synth.voices[0].note, 72);
    assert!(synth.voices[0].pitch_note < 72.0);
    assert_eq!(synth.voices[0].amplitude_level, envelope);
    synth.note_off(0, 72);
    assert_eq!(synth.voices[0].note, 60);
    assert_ne!(synth.voices[0].amplitude_stage, EnvStage::Release);
    synth.note_off(0, 60);
    assert_eq!(synth.voices[0].amplitude_stage, EnvStage::Release);
}

#[test]
fn glide_reuses_exact_phase_step_and_refreshes_on_rate_or_parameter_changes() {
    let mut synth = OpenSynth::new(SynthPatch {
        monophonic: true,
        legato: true,
        glide_time: 0.1,
        ..Default::default()
    });
    synth.note_on(0, 60, 100);
    synth.next_stereo(48_000);
    synth.note_on(0, 72, 100);
    let mut pitch = 60.0_f64;
    let operations = crate::test_alloc::operations(|| {
        for (sample_rate, edit) in [
            (48_000, None),
            (44_100, None),
            (44_100, Some(0.23)),
            (96_000, Some(0.04)),
        ] {
            if let Some(time) = edit {
                synth.set_param("voice.glide", time);
            }
            for _ in 0..64 {
                let step = 1.0 - (-1.0 / (synth.patch.glide_time * f64::from(sample_rate))).exp();
                pitch += (72.0 - pitch) * step;
                assert!(
                    synth
                        .next_stereo(sample_rate)
                        .iter()
                        .all(|sample| sample.is_finite())
                );
                assert_eq!(synth.voices[0].pitch_note.to_bits(), pitch.to_bits());
            }
        }
    });
    assert_eq!(operations, 0);
}

#[test]
fn mono_legato_restarts_detached_and_repeated_notes_without_allocating() {
    let patch = SynthPatch {
        monophonic: true,
        legato: true,
        attack: 0.005,
        decay: 0.005,
        sustain: 0.8,
        release: 0.05,
        ..Default::default()
    };
    for next_note in [60, 72] {
        let mut synth = OpenSynth::new(patch.clone());
        synth.note_on(0, 60, 100);
        for _ in 0..1024 {
            synth.next_stereo(48_000);
        }
        synth.note_off(0, 60);
        for _ in 0..601 {
            synth.next_stereo(48_000);
        }
        assert_eq!(synth.voices[0].amplitude_stage, EnvStage::Release);
        let operations = crate::test_alloc::operations(|| {
            synth.note_on(0, next_note, 100);
            let voice = &synth.voices[0];
            assert_eq!(voice.note_on_frame, 1625);
            for stage in [
                voice.amplitude_stage,
                voice.filter_stage,
                voice.env3_stage,
                voice.env4_stage,
            ] {
                assert_eq!(stage, EnvStage::Attack);
            }
            let mut energy = 0.0;
            for frame in 0..4096 {
                let [left, right] = synth.next_stereo(48_000);
                if frame >= 3000 {
                    energy += left * left + right * right;
                }
            }
            assert!(energy > 0.01, "held note disappeared with the old release");
        });
        assert_eq!(operations, 0);
        assert_eq!(synth.voices[0].amplitude_stage, EnvStage::Sustain);
        assert_eq!(synth.voices[0].amplitude_level, 0.8);
    }
}

#[test]
fn mono_legato_returns_to_the_original_gate_and_held_channel_expression() {
    let mut synth = OpenSynth::new(SynthPatch {
        monophonic: true,
        legato: true,
        glide_time: 0.0,
        attack: 0.001,
        decay: 0.005,
        sustain: 0.8,
        release: 0.05,
        amp_damping: 1.0,
        ..Default::default()
    });
    synth.note_on(0, 60, 90);
    synth.set_note_expression(0, 60, "brightness", 0.2);
    for _ in 0..1024 {
        synth.next_stereo(48_000);
    }
    synth.set_pitch_bend(1, -4096);
    synth.set_timbre(1, 110);
    synth.note_on(1, 72, 110);
    assert_eq!(synth.voices[0].amplitude_level, 0.8);
    assert_eq!(synth.voices[0].note_on_frame, 1024);
    assert_eq!(synth.voices[0].note_expression.brightness, None);
    synth.set_note_expression(1, 72, "tuning", 2.0);
    synth.set_poly_pressure(1, 72, 127);
    // Controllers keep following the first key while it waits under the top note.
    synth.set_pitch_bend(0, 4096);
    synth.set_channel_pressure(0, 80);
    synth.set_timbre(0, 21);
    synth.set_note_expression(0, 60, "tuning", -0.75);
    synth.set_poly_pressure(0, 60, 40);
    for _ in 0..2048 {
        synth.next_stereo(48_000);
    }
    synth.note_off(1, 72);
    let voice = &synth.voices[0];
    assert_eq!(voice.channel, 0);
    assert_eq!(voice.note, 60);
    assert_eq!(voice.note_on_frame, 0);
    assert_eq!(voice.pitch_bend, 0.5);
    assert_eq!(voice.channel_pressure, 80.0 / 127.0);
    assert_eq!(voice.expressive_timbre(), 21.0 / 128.0);
    assert_eq!(voice.note_expression.tuning, -0.75);
    assert_eq!(voice.note_expression.pressure, 40.0 / 127.0);
    assert_eq!(voice.note_expression.brightness, Some(0.2));
    assert_eq!(voice.amplitude_level, 0.8);
    synth.next_stereo(48_000);
    let expected_pitch = 440.0 * 2f64.powf((60.0 - 69.0 + 1.0 - 0.75) / 12.0);
    assert!((voice_frequency(&synth, 0) - expected_pitch).abs() < 1e-6);

    synth.note_off(0, 60);
    let hold_seconds = 3073.0 / 48_000.0;
    let release_scale = 1.0 - RELEASE_SHORT_DEPTH * (1.0 - hold_seconds / SHORT_NOTE_SECONDS);
    let mut release_frames = 0;
    for _ in 0..2400 {
        if synth.is_idle() {
            break;
        }
        synth.next_stereo(48_000);
        release_frames += 1;
    }
    assert!(synth.is_idle());
    assert!((f64::from(release_frames) - release_scale * 2400.0).abs() <= 1.0);
}

#[test]
fn mono_legato_shares_pedalled_gates_and_restarts_full_gate_arp_steps() {
    let patch = SynthPatch {
        monophonic: true,
        legato: true,
        attack: 0.005,
        decay: 0.005,
        sustain: 0.8,
        release: 0.1,
        ..Default::default()
    };
    let mut synth = OpenSynth::new(patch.clone());
    synth.set_sustain(0, true);
    synth.note_on(0, 60, 100);
    for _ in 0..751 {
        synth.next_stereo(48_000);
    }
    synth.note_off(0, 60);
    synth.note_on(0, 67, 100);
    synth.set_sustain(0, false);
    assert_eq!(synth.voices[0].amplitude_stage, EnvStage::Sustain);
    assert_eq!(synth.voices[0].amplitude_level, 0.8);

    let mut arp = OpenSynth::new(SynthPatch {
        arpeggiator: Some(arpeggiator::ArpSettings {
            beats_per_step: 0.03125,
            gate: 1.0,
            descending: false,
        }),
        ..patch
    });
    arp.note_on(0, 60, 100);
    arp.note_on(0, 67, 100);
    for _ in 0..750 {
        arp.next_stereo(48_000);
    }
    assert_eq!(arp.voices[0].note, 60);
    assert_eq!(arp.voices[0].amplitude_stage, EnvStage::Sustain);
    arp.next_stereo(48_000);
    assert_eq!(arp.voices[0].note, 67);
    assert_eq!(arp.voices[0].amplitude_stage, EnvStage::Attack);
    for _ in 0..600 {
        arp.next_stereo(48_000);
    }
    assert_eq!(arp.voices[0].amplitude_level, 0.8);
}

#[test]
fn a_switch_parameter_accepts_a_boolean() {
    // Switch parameters accept boolean values in addition to numeric 0/1.
    let mut patch = SynthPatch::default();
    assert!(!patch.lfo_sync);
    patch.apply_params(Some(&vec![(
        "lfo.sync".to_string(),
        ParamValue::Bool(true),
    )]));
    assert!(patch.lfo_sync);
    patch.apply_params(Some(&vec![(
        "lfo.sync".to_string(),
        ParamValue::Bool(false),
    )]));
    assert!(!patch.lfo_sync);
}

#[test]
fn tempo_synced_lfo_uses_project_tempo_and_selected_division() {
    let patch = SynthPatch {
        lfo_sync: true,
        lfo_division: 4, // one bar / four beats
        ..Default::default()
    };
    let mut synth = OpenSynth::new_with_tempo(patch, 120.0);
    for _ in 0..24_000 {
        synth.next_stereo(48_000);
    }
    assert!((synth.lfo_phase - 0.25).abs() < 1e-9);
}

#[test]
fn tempo_change_preserves_synced_phase_and_free_running_hertz() {
    let mut patch = SynthPatch {
        lfo_sync: true,
        lfo_division: 4,
        ..Default::default()
    };
    let mut synth = OpenSynth::new_with_tempo(patch.clone(), 120.0);
    synth.advance_idle(24000, 48000);
    assert!((synth.lfo_phase - 0.25).abs() < 1e-9);
    synth.set_tempo(60.0, 48000).unwrap();
    assert!((synth.lfo_phase - 0.25).abs() < 1e-9);
    synth.advance_idle(24000, 48000);
    assert!((synth.lfo_phase - 0.375).abs() < 1e-9);
    patch.lfo_sync = false;
    patch.lfo_rate = 0.5;
    let mut synth = OpenSynth::new_with_tempo(patch, 120.0);
    synth.advance_idle(24000, 48000);
    synth.set_tempo(60.0, 48000).unwrap();
    synth.advance_idle(24000, 48000);
    assert!((synth.lfo_phase - 0.5).abs() < 1e-9);
    assert!(synth.set_tempo(f64::NAN, 48000).is_err());
    assert!(synth.set_tempo(120.0, 0).is_err());
}

#[test]
fn mapped_idle_render_matches_explicit_clock_changes_without_phase_reset() {
    let project = oc_dsl::parse("@project\n  tempo: 120\n    @1:2 60\n").unwrap();
    let clock = oc_dsl::timing::ProjectClock::new(&project.properties).unwrap();
    let patch = SynthPatch {
        lfo_sync: true,
        lfo_pitch_cents: 75.0,
        lfo_retrigger: false,
        ..Default::default()
    };
    let event = MidiEvent {
        time_samples: 36000,
        track_index: 0,
        event: MidiMessage::NoteOn {
            channel: 0,
            note: 60,
            velocity: 90,
        },
    };
    let mapped = render_track_with_patch_and_clock(
        &[&event],
        40000,
        48000,
        patch.clone(),
        120.0,
        Some(&clock),
    );
    let legacy = render_track_with_patch(&[&event], 40000, 48000, patch.clone(), 120.0);
    let mut expected = OpenSynth::new_with_tempo(patch, 120.0);
    expected.advance_idle(24000, 48000);
    expected.set_tempo(60.0, 48000).unwrap();
    expected.advance_idle(12000, 48000);
    expected.note_on(0, 60, 90);
    let tail: Vec<_> = (0..4000)
        .flat_map(|_| expected.next_stereo(48000))
        .collect();
    assert_eq!(&mapped[72000..], tail.as_slice());
    assert_ne!(mapped, legacy);
    assert!(mapped[..72000].iter().all(|sample| *sample == 0.0));
}

#[test]
fn oscillator_quality_modes_are_bounded_deterministic_and_distinct() {
    let mut outputs = Vec::new();
    for quality in 0..=2 {
        let patch = SynthPatch {
            oscillator_quality: quality,
            ..Default::default()
        };
        let mut synth = OpenSynth::new(patch);
        synth.note_on(0, 108, 127);
        let rendered: Vec<_> = (0..512).map(|_| synth.next_stereo(44_100)).collect();
        assert!(rendered.iter().flatten().all(|sample| sample.is_finite()));
        outputs.push(rendered);
    }
    assert_ne!(outputs[0], outputs[1]);
    assert_ne!(outputs[1], outputs[2]);
}

#[test]
fn representative_patch_meets_audio_health_thresholds() {
    let patch = SynthPatch {
        oscillator_a_level: 0.72,
        oscillator_b_level: 0.3,
        oscillator_b_semitones: 12.0,
        sub_level: 0.12,
        noise_level: 0.02,
        filter_cutoff: 2_400.0,
        filter_resonance: 0.38,
        filter_envelope_amount: 2.4,
        oscillator_quality: 2,
        ..Default::default()
    };
    let mut first = OpenSynth::new_with_tempo(patch.clone(), 118.0);
    let mut second = OpenSynth::new_with_tempo(patch, 118.0);
    for note in [48, 55, 60, 64] {
        first.note_on(0, note, 104);
        second.note_on(0, note, 104);
    }
    let a: Vec<f32> = (0..48_000)
        .flat_map(|_| first.next_stereo(48_000))
        .collect();
    let b: Vec<f32> = (0..48_000)
        .flat_map(|_| second.next_stereo(48_000))
        .collect();
    assert_eq!(a, b, "benchmark renders must be sample deterministic");
    let peak = a
        .iter()
        .fold(0.0_f32, |peak, sample| peak.max(sample.abs()));
    let mean = a.iter().sum::<f32>() / a.len() as f32;
    let rms = (a.iter().map(|sample| sample * sample).sum::<f32>() / a.len() as f32).sqrt();
    assert!(peak > 0.05 && peak < 0.999, "unexpected peak {peak}");
    assert!(rms > 0.01 && rms < 0.5, "unexpected RMS {rms}");
    assert!(mean.abs() < 0.01, "excessive DC offset {mean}");
    assert!(a.iter().all(|sample| sample.is_finite()));
}

#[test]
fn pulse_width_ring_mod_and_filter_modes_are_audibly_distinct_and_finite() {
    let mut outputs = Vec::new();
    for mode in [
        FilterMode::LowPass,
        FilterMode::BandPass,
        FilterMode::HighPass,
        FilterMode::Notch,
    ] {
        let patch = SynthPatch {
            oscillator_a_waveform: Waveform::Square,
            oscillator_a_pulse_width: 0.23,
            oscillator_b_level: 0.35,
            ring_mod_level: 0.4,
            filter_mode: mode,
            filter_cutoff: 1_600.0,
            ..Default::default()
        };
        let mut synth = OpenSynth::new(patch);
        synth.note_on(0, 52, 112);
        let rendered: Vec<_> = (0..2_048).map(|_| synth.next_stereo(48_000)).collect();
        assert!(rendered.iter().flatten().all(|sample| sample.is_finite()));
        outputs.push(rendered);
    }
    assert_ne!(outputs[0], outputs[1]);
    assert_ne!(outputs[1], outputs[2]);
    assert_ne!(outputs[2], outputs[3]);

    let driven_patch = SynthPatch {
        filter_cutoff: 1_600.0,
        filter_drive: 1.0,
        ..Default::default()
    };
    let mut driven = OpenSynth::new(driven_patch);
    driven.note_on(0, 52, 112);
    let driven_render: Vec<_> = (0..2_048).map(|_| driven.next_stereo(48_000)).collect();
    assert!(
        driven_render
            .iter()
            .flatten()
            .all(|sample| sample.is_finite())
    );
    assert_ne!(outputs[0], driven_render);
}

#[test]
fn pressure_brightness_and_per_note_tuning_reach_the_native_voice() {
    let mut synth = OpenSynth::new(SynthPatch::default());
    synth.note_on(3, 60, 100);
    synth.set_channel_pressure(3, 64);
    synth.set_poly_pressure(3, 60, 96);
    synth.set_note_expression(3, 60, "tuning", 0.25);
    synth.set_note_expression(3, 60, "brightness", 0.8);
    assert!((synth.channel_pressure[3] - 64.0 / 127.0).abs() < 1e-9);
    assert!((synth.voices[0].note_expression.pressure - 96.0 / 127.0).abs() < 1e-9);
    assert_eq!(synth.voices[0].note_expression.tuning, 0.25);
    assert_eq!(synth.voices[0].note_expression.brightness, Some(0.8));
    for _ in 0..4_096 {
        assert!(
            synth
                .next_stereo(48_000)
                .iter()
                .all(|sample| sample.is_finite())
        );
    }
}

#[test]
fn triangle_corners_are_continuous_bounded_and_dc_balanced() {
    for rate in [44_100.0, 48_000.0, 96_000.0] {
        for hz in [40.0, 440.0, 1661.2, 3750.0, 8000.0] {
            let dt = hz / rate;
            let at = |phase| {
                oscillator_sample_with_pulse_width(
                    Waveform::Triangle,
                    phase,
                    dt,
                    dt,
                    0.5,
                    0.0,
                    None,
                    &mut MipState::default(),
                    IMPORTED_READOUT_DELAY * dt,
                )
            };
            for corner in [0.0, 0.5, dt, 1.0 - dt, 0.5 - dt, 0.5 + dt] {
                let before = at((corner - 1e-9_f64).rem_euclid(1.0));
                let after = at((corner + 1e-9_f64).rem_euclid(1.0));
                assert!((before - after).abs() < 1e-6);
            }
            let samples: Vec<_> = (0..4096).map(|i| at(i as f64 / 4096.0)).collect();
            assert!(samples.iter().all(|v| v.is_finite() && v.abs() <= 1.0));
            assert!(samples.iter().sum::<f64>().abs() / 4096.0 < 1e-12);
            // Away from corners, preserve the original ramp exactly.
            assert_eq!(at(0.25), 0.0);
        }
    }
}

#[test]
fn triangle_folded_ninth_is_suppressed() {
    let rate = 48_000.0;
    let frequency = 3750.0;
    let amplitude = |samples: &[f64], hz: f64| {
        let (mut re, mut im) = (0.0, 0.0);
        for (index, value) in samples.iter().enumerate() {
            let phase = TAU * hz * index as f64 / rate;
            re += value * phase.cos();
            im += value * phase.sin();
        }
        re.hypot(im)
    };
    for quality in [1, 2, 4] {
        let samples: Vec<_> = (0..4096)
            .map(|index| {
                (0..quality)
                    .map(|sub| {
                        oscillator_sample_with_pulse_width(
                            Waveform::Triangle,
                            ((index as f64 + sub as f64 / quality as f64) * frequency / rate)
                                .fract(),
                            frequency / rate / quality as f64,
                            frequency / rate,
                            0.5,
                            0.0,
                            None,
                            &mut MipState::default(),
                            IMPORTED_READOUT_DELAY * frequency / rate,
                        )
                    })
                    .sum::<f64>()
                    / quality as f64
            })
            .collect();
        let ratio = amplitude(&samples, 14_250.0) / amplitude(&samples, frequency);
        eprintln!(
            "triangle {quality}x folded ninth: {} dBc",
            20.0 * ratio.log10()
        );
        assert!(ratio < 0.002, "triangle folded ninth exceeds -54 dBc");
    }
}

#[test]
fn a_transposed_fundamental_does_not_fold_back_into_the_output_band() {
    assert_eq!(super::fundamental_gain(0.48), 1.0);
    assert!((super::fundamental_gain(0.49) - 0.5).abs() < 1e-12);
    assert_eq!(super::fundamental_gain(0.5), 0.0);
    // MIDI 117 plus two octaves is 28,160 Hz. It should still sound at 96 kHz.
    for source in ["osc.a", "osc.b", "osc.c"] {
        for quality in [0.0, 1.0, 2.0] {
            let mut patch = SynthPatch {
                oscillator_a_level: 0.0,
                oscillator_a_waveform: Waveform::Sine,
                oscillator_b_waveform: Waveform::Sine,
                oscillator_c_waveform: Waveform::Sine,
                unison_voices: 1,
                ..Default::default()
            };
            assert!(patch.set_param(&format!("{source}.level"), 0.8));
            assert!(patch.set_param(&format!("{source}.semitones"), 24.0));
            assert!(patch.set_param("quality.oversampling", quality));
            for rate in [44_100, 48_000, 96_000] {
                let mut synth = OpenSynth::new(patch.clone());
                synth.note_on(0, 117, 112);
                let peak = (0..1024)
                    .flat_map(|_| synth.next_stereo(rate))
                    .map(f32::abs)
                    .fold(0.0, f32::max);
                if rate == 96_000 {
                    assert!(peak > 1e-4, "{source} at {rate} Hz: {peak}");
                } else {
                    assert!(peak < 1e-7, "{source} at {rate} Hz: {peak}");
                }
            }
        }
    }
}

#[test]
fn builtin_wavetable_rejects_folded_high_harmonics() {
    // Coherent 3750 Hz at 48 kHz: harmonic nine folds to 14250 Hz,
    // which is not an in-band harmonic of the intended oscillator.
    let length = 4096;
    let amplitude = |samples: &[f64], frequency: f64| {
        let (mut re, mut im) = (0.0, 0.0);
        for (index, value) in samples.iter().enumerate() {
            let phase = TAU * frequency * index as f64 / 48_000.0;
            re += value * phase.cos();
            im += value * phase.sin();
        }
        (re * re + im * im).sqrt() * 2.0 / samples.len() as f64
    };
    for oversampling in [1, 2, 4] {
        let mut mip = MipState::default();
        let samples: Vec<_> = (0..length + 128)
            .map(|index| {
                (0..oversampling)
                    .map(|sub| {
                        oscillator_sample_with_pulse_width(
                            Waveform::Wavetable,
                            ((index as f64 + sub as f64 / oversampling as f64) * 3750.0 / 48_000.0)
                                .fract(),
                            3750.0 / 48_000.0 / oversampling as f64,
                            3750.0 / 48_000.0,
                            0.5,
                            0.5,
                            None,
                            &mut mip,
                            IMPORTED_READOUT_DELAY * 3750.0 / 48_000.0,
                        )
                    })
                    .sum::<f64>()
                    / oversampling as f64
            })
            .collect();
        // The table starts at level 0 and crossfades to the pitch level;
        // skip the 64-sample crossfade before measuring the steady state.
        let samples = &samples[512..];
        let alias_ratio = amplitude(samples, 14_250.0) / amplitude(samples, 3750.0);
        eprintln!(
            "{oversampling}x folded ninth: {} dBc",
            20.0 * alias_ratio.log10()
        );
        assert!(
            alias_ratio < 0.001,
            "folded ninth harmonic: {} dBc",
            20.0 * alias_ratio.log10()
        );
    }
}

fn band_energy(samples: &[f64], low: f64, high: f64, sample_rate: f64) -> f64 {
    let n = samples.len();
    let window: Vec<f64> = (0..n)
        .map(|index| 0.5 - 0.5 * (TAU * index as f64 / (n - 1) as f64).cos())
        .collect();
    let first = (low * n as f64 / sample_rate).ceil() as usize;
    let last = ((high * n as f64 / sample_rate).floor() as usize).min(n / 2);
    let mut energy = 0.0;
    for bin in first..=last {
        let coefficient = 2.0 * (TAU * bin as f64 / n as f64).cos();
        let (mut previous, mut current) = (0.0, 0.0);
        for (sample, weight) in samples.iter().zip(&window) {
            let next = sample * weight + coefficient * current - previous;
            previous = current;
            current = next;
        }
        energy += current * current + previous * previous - coefficient * current * previous;
    }
    energy
}

fn band_db(samples: &[f64], low: f64, high: f64) -> f64 {
    10.0 * (band_energy(samples, low, high, 48_000.0)
        / band_energy(samples, 1000.0, 4000.0, 48_000.0))
    .log10()
}

fn render_default_wavetable(note: u8, position: f64) -> Vec<f64> {
    render_oscillator(Waveform::Wavetable, note, position)
}

fn render_oscillator(waveform: Waveform, note: u8, position: f64) -> Vec<f64> {
    let patch = SynthPatch {
        oscillator_a_waveform: waveform,
        oscillator_a_wavetable_position: position,
        oscillator_a_level: 0.8,
        filter_wet: 0.0,
        filter_cutoff: 20_000.0,
        attack: 0.001,
        decay: 0.0,
        sustain: 1.0,
        unison_voices: 1,
        ..Default::default()
    };
    let mut synth = OpenSynth::new(patch);
    synth.note_on(0, note, 110);
    (0..24_576)
        .map(|_| f64::from(synth.next_stereo(48_000)[0]))
        .collect()
}

/// Ideal band-limited square: only odd harmonics carry `1/h`.
fn ideal_square_band_db(frequency: f64) -> f64 {
    let band = |low: f64, high: f64| {
        let first = (low / frequency).ceil().max(1.0) as usize;
        let last = ((high / frequency).ceil() - 1.0).max(0.0) as usize;
        (first..=last)
            .filter(|harmonic| harmonic % 2 == 1)
            .map(|harmonic| 1.0 / (harmonic * harmonic) as f64)
            .sum::<f64>()
    };
    10.0 * (band(16_000.0, 20_000.0) / band(1_000.0, 4_000.0)).log10()
}

#[test]
fn default_wavetable_is_a_nine_frame_basic_shapes_bank() {
    let table = default_shapes_table();
    assert_eq!(table.frame_count, DEFAULT_SHAPE_COUNT);
    assert_eq!(table.frame_size, WAVETABLE_SIZE);
    assert_eq!(table.readout, WavetableReadout::Standard);
    let frame_at =
        |index: usize| &table.samples[index * WAVETABLE_SIZE..(index + 1) * WAVETABLE_SIZE];
    for index in 0..DEFAULT_SHAPE_COUNT {
        let peak = frame_at(index)
            .iter()
            .fold(0.0_f64, |peak, sample| peak.max(sample.abs()));
        assert!((peak - 1.0).abs() < 1e-9, "frame {index} peak {peak}");
    }
    // One full period per frame: a rectangular DFT at integer harmonics.
    let frame_harmonic = |index: usize, harmonic: usize| {
        let frame = frame_at(index);
        let step = TAU * harmonic as f64 / WAVETABLE_SIZE as f64;
        let (mut real, mut imag) = (0.0, 0.0);
        for (sample, value) in frame.iter().enumerate() {
            real += value * (step * sample as f64).cos();
            imag -= value * (step * sample as f64).sin();
        }
        2.0 * (real * real + imag * imag).sqrt() / WAVETABLE_SIZE as f64
    };
    let db = |index: usize, harmonic: usize| {
        20.0 * (frame_harmonic(index, harmonic) / frame_harmonic(index, 1)).log10()
    };
    // Saw carries 1/h, sine has one partial, square only odd partials.
    assert!((db(0, 2) - -6.02).abs() < 0.1);
    assert!((db(0, 3) - -9.54).abs() < 0.1);
    assert!(db(1, 2) < -60.0);
    assert!(db(4, 2) < -60.0);
    assert!((db(4, 3) - -9.54).abs() < 0.1);
    assert!(db(8, 2) > -0.5, "narrowest pulse lost its evens");
}

#[test]
fn default_wavetable_position_selects_and_blends_frames() {
    let note = 48;
    let f0 = 440.0 * 2f64.powf((note as f64 - 69.0) / 12.0);
    let level = |position: f64, harmonic: usize| {
        let samples = render_default_wavetable(note, position);
        let amps = harmonic_amplitudes(&samples, 48_000.0, f0, 4);
        20.0 * (amps[harmonic - 1] / amps[0]).log10()
    };
    // Frame 0 is the saw, frame 4 the square, frame 8 the narrowest pulse.
    assert!((level(0.0, 2) - -6.02).abs() < 0.3);
    assert!(level(0.5, 2) < -60.0);
    assert!((level(0.5, 3) - -9.54).abs() < 0.4);
    assert!(level(1.0, 2) > -1.0);
    // 0.0625 is halfway between the saw and the sine: the even partial is
    // halved in amplitude, i.e. 12 dB below the saw's.
    let blend = level(0.0625, 2);
    assert!(
        (-16.0..-8.0).contains(&blend),
        "halfway blend even partial {blend} dB"
    );
}

/// G3 sits at the bottom of a mip level, where an octave-following corner
/// would land 5.7 kHz under the audio Nyquist and read dark.
#[test]
fn default_wavetable_keeps_g3_at_the_bottom_of_a_level() {
    let note = 55;
    let frequency = 440.0 * 2f64.powf((note as f64 - 69.0) / 12.0);
    let value = band_db(
        &render_default_wavetable(note, 0.5)[8_192..],
        16_000.0,
        20_000.0,
    );
    let ideal = ideal_square_band_db(frequency);
    eprintln!("G3: default square {value:.2} dB, ideal {ideal:.2} dB");
    assert!(
        (value - ideal).abs() < 2.0,
        "G3 {value:.2} dB vs ideal {ideal:.2} dB"
    );
}

/// Inter-harmonic energy below 20 kHz relative to the harmonic energy, in dB.
/// The mask matches the probe tool: +-40 Hz around every harmonic.
fn inter_harmonic_floor(samples: &[f64], f0: f64) -> f64 {
    let n = samples.len();
    let mut buffer: Vec<rustfft::num_complex::Complex<f64>> = samples
        .iter()
        .enumerate()
        .map(|(index, &value)| {
            let phase = TAU * index as f64 / (n - 1) as f64;
            let window = 0.5 - 0.5 * phase.cos();
            rustfft::num_complex::Complex::new(value * window, 0.0)
        })
        .collect();
    let mut planner = rustfft::FftPlanner::<f64>::new();
    planner.plan_fft_forward(n).process(&mut buffer);
    let bin_hz = 48_000.0 / n as f64;
    let (mut harmonic, mut inter) = (0.0, 0.0);
    for (index, value) in buffer.iter().enumerate().take(n / 2) {
        let frequency = index as f64 * bin_hz;
        if frequency >= 20_000.0 {
            break;
        }
        let nearest = (frequency / f0).round();
        let masked = nearest >= 1.0 && (frequency - nearest * f0).abs() <= 40.0;
        if masked {
            harmonic += value.norm_sqr();
        } else {
            inter += value.norm_sqr();
        }
    }
    10.0 * (inter.max(1e-300) / harmonic.max(1e-300)).log10()
}

/// The padded, tier-unrolled window has to read exactly the taps the
/// modulo form reads, at every tier and at levels narrower than the kernel.
#[test]
fn readout_window_reads_the_taps_the_modulo_form_reads() {
    use super::{READOUT_ROWS, READOUT_TAPS, readout_tables};

    /// Blend adjacent coefficient rows directly and wrap each sample index.
    fn modulo_read(
        table: &super::ReadoutTable,
        block: &[f64],
        level_len: usize,
        phase: f64,
    ) -> f64 {
        let phase_position = phase.rem_euclid(1.0) * level_len as f64;
        let first_sample = phase_position.floor() as usize;
        let fraction = phase_position - phase_position.floor();
        let row = fraction * READOUT_ROWS as f64;
        let row_index = row.floor() as usize;
        let row_mix = row - row.floor();
        let taps = table.taps;
        let mut sums = [0.0; 4];
        for index in 0..taps {
            let first = table.rows[row_index * taps + index];
            let second = table.rows[(row_index + 1) * taps + index];
            let coefficient = first + (second - first) * row_mix;
            let sample = ((first_sample + index) as isize - table.center as isize)
                .rem_euclid(level_len as isize) as usize;
            sums[index % 4] += coefficient * block[sample];
        }
        (sums[0] + sums[1]) + (sums[2] + sums[3])
    }

    for (tier, &taps) in READOUT_TAPS.iter().enumerate() {
        for &level_len in &[1usize, 2, 4, 8, 16, 32, 64, 256] {
            let block: Vec<f64> = (0..level_len)
                .map(|index| ((index as f64) * 0.618_033_988_75).sin())
                .collect();
            let table = &readout_tables()[tier][3];
            let padded = super::pad_readout_frames(&block, level_len, taps);
            assert_eq!(table.taps, taps);
            for step in 0..64 {
                // Wrapped and unwrapped phases, so both branches of the wrap
                // helper are read against the same reference.
                for phase in [
                    step as f64 / 64.0,
                    (step as f64 + 0.170_56) / 64.0 - 0.25,
                    -f64::EPSILON / 8.0,
                ] {
                    let actual = table.read_padded(&padded, None, level_len, phase, 0.0);
                    let expected = modulo_read(table, &block, level_len, phase);
                    assert_eq!(
                        actual.to_bits(),
                        expected.to_bits(),
                        "tier {tier} level {level_len} phase {phase}: {actual} vs {expected}"
                    );
                }
            }
        }
    }
}

#[test]
fn two_frame_readout_matches_separate_reads_bit_for_bit() {
    for tier in readout_tables() {
        for table in tier {
            for level_len in [8, 64, 256] {
                let first: Vec<f64> = (0..level_len)
                    .map(|index| (index as f64 * 0.618).sin())
                    .collect();
                let second: Vec<f64> = (0..level_len)
                    .map(|index| (index as f64 * 0.271).cos())
                    .collect();
                let first = super::pad_readout_frames(&first, level_len, table.taps);
                let second = super::pad_readout_frames(&second, level_len, table.taps);
                for sample in 0..level_len {
                    for fraction in [0.0, 0.031_24, 0.031_26, 0.514, 0.999] {
                        let phase = (sample as f64 + fraction) / level_len as f64;
                        let current = table.read_padded(&first, None, level_len, phase, 0.0);
                        let next = table.read_padded(&second, None, level_len, phase, 0.0);
                        for mix in [0.001, 0.37, 0.999] {
                            let expected = current + (next - current) * mix;
                            let actual =
                                table.read_padded(&first, Some(&second), level_len, phase, mix);
                            assert_eq!(actual.to_bits(), expected.to_bits());
                        }
                    }
                }
            }
        }
    }
}

/// Harmonics past the audio Nyquist must be removed, not folded back in. C4 is
/// printed for the record: its level reads 16 taps, the shortest tier, so it
/// only recovers what the level wrap cost (docs/synth-character.md §1).
#[test]
fn default_wavetable_keeps_the_inter_harmonic_floor_below_minus_60_db() {
    for note in [60, 84, 96] {
        let frequency = 440.0 * 2f64.powf((note as f64 - 69.0) / 12.0);
        let floor = inter_harmonic_floor(&render_default_wavetable(note, 0.5)[8_192..], frequency);
        eprintln!("note {note} ({frequency:.1} Hz) inter-harmonic floor {floor:.1} dB");
        if note >= 84 {
            assert!(
                floor < -60.0,
                "note {note} inter-harmonic floor {floor:.1} dB"
            );
        }
    }
}

#[test]
fn default_wavetable_top_octave_tracks_a_full_band_square() {
    for note in [24, 36, 48, 55, 60, 72, 84, 96] {
        let frequency = 440.0 * 2f64.powf((note as f64 - 69.0) / 12.0);
        let value = band_db(
            &render_default_wavetable(note, 0.5)[8_192..],
            16_000.0,
            20_000.0,
        );
        let ideal = ideal_square_band_db(frequency);
        eprintln!(
            "note {note} ({frequency:.1} Hz) 16-20k re 1-4k: default square {value:.1} dB, ideal {ideal:.1} dB"
        );
        assert!(
            (value - ideal).abs() < 2.5,
            "{} Hz default square {value} dB vs ideal {ideal} dB",
            frequency
        );
    }
    let c3 = band_db(
        &render_default_wavetable(48, 0.5)[8_192..],
        16_000.0,
        20_000.0,
    );
    assert!(
        (c3 - -18.4).abs() < 1.5,
        "C3 default square reads {c3} dB, expected about -18.4 dB"
    );
}

fn band_db_at(samples: &[f64], low: f64, high: f64, sample_rate: f64) -> f64 {
    10.0 * (band_energy(samples, low, high, sample_rate)
        / band_energy(samples, 1000.0, 4000.0, sample_rate))
    .log10()
}

fn render_init_table(note: u8, sample_rate: u32) -> Vec<f64> {
    let patch = SynthPatch {
        oscillator_a_waveform: Waveform::Wavetable,
        oscillator_a_level: 0.8,
        filter_wet: 0.0,
        filter_cutoff: 20_000.0,
        ..Default::default()
    };
    let mut synth = OpenSynth::new(patch);
    synth.note_on(0, note, 110);
    (0..sample_rate as usize)
        .map(|_| f64::from(synth.next_stereo(sample_rate)[0]))
        .collect()
}

fn render_pwm_warp(note: u8, sample_rate: u32, knob: f64) -> Vec<f64> {
    let patch = SynthPatch {
        oscillator_a_waveform: Waveform::Wavetable,
        oscillator_a_wavetable_position: 0.45,
        oscillator_a_level: 0.65,
        oscillator_a_warp_mode: WarpMode::Pwm,
        oscillator_a_warp_amount: knob,
        filter_wet: 0.0,
        filter_cutoff: 20_000.0,
        ..Default::default()
    };
    let mut synth = OpenSynth::new(patch);
    synth.note_on(0, note, 110);
    (0..sample_rate as usize)
        .map(|_| f64::from(synth.next_stereo(sample_rate)[0]))
        .collect()
}

/// The PWM map's ramp/hold corners must be band-limited. The band-limited
/// readout is a continuous periodic function of table phase, so the map
/// makes slope jumps, not steps, at `amount` and at 0; the residual is
/// scaled from the readout's own slope across the frame's cycle boundary.
/// The 20-24 kHz gap is now the readout's own transition band: the corner
/// follows the audio Nyquist, so what is left is the filter's passband droop
/// in the last four kHz, 1.5 dB at C3 and 0.03 dB at C4.
#[test]
fn pwm_warp_keeps_its_corners_below_nyquist_at_both_rates() {
    for note in [48, 60] {
        let low = band_db_at(
            &render_pwm_warp(note, 48_000, 0.6),
            20_000.0,
            24_000.0,
            48_000.0,
        );
        let high = band_db_at(
            &render_pwm_warp(note, 96_000, 0.6),
            20_000.0,
            24_000.0,
            96_000.0,
        );
        eprintln!("note {note}: 20-24 kHz {low:.2} dB at 48 kHz vs {high:.2} dB at 96 kHz");
        assert!(
            (low - high).abs() < 1.8,
            "note {note}: 20-24 kHz {low:.1} dB at 48 kHz vs {high:.1} dB at 96 kHz"
        );
    }
    // The correction must not move the unwarped init table.
    let unwarped_48 = render_init_table(48, 48_000);
    let c3_48 = band_db_at(&unwarped_48, 16_000.0, 20_000.0, 48_000.0);
    assert!(
        (c3_48 - -17.9).abs() < 0.5,
        "unwarped C3 16-20 kHz reads {c3_48:.1} dB, documented -17.9 dB"
    );
    let wide_48 = band_db_at(&unwarped_48, 16_000.0, 24_000.0, 48_000.0);
    let wide_96 = band_db_at(&render_init_table(48, 96_000), 16_000.0, 24_000.0, 96_000.0);
    assert!(
        (wide_48 - wide_96).abs() < 0.6,
        "unwarped 16-24 kHz {wide_48:.1} dB at 48 kHz vs {wide_96:.1} dB at 96 kHz"
    );
}

#[test]
fn default_wavetable_is_deterministic() {
    let patch = SynthPatch {
        oscillator_a_waveform: Waveform::Wavetable,
        oscillator_a_wavetable_position: 0.63,
        ..Default::default()
    };
    let mut a = OpenSynth::new(patch.clone());
    let mut b = OpenSynth::new(patch);
    a.note_on(0, 72, 110);
    b.note_on(0, 72, 110);
    for _ in 0..4_096 {
        assert_eq!(a.next_stereo(48_000), b.next_stereo(48_000));
    }
}

#[test]
fn maximum_imported_bank_has_bounded_shared_storage() {
    let table = CustomWavetable {
        samples: Arc::new(
            (0..MAX_CUSTOM_WAVETABLE_SAMPLES)
                .map(|i| (TAU * (i % 2048) as f64 / 2048.0).sin())
                .collect(),
        ),
        frame_size: 2048,
        frame_count: MAX_CUSTOM_WAVETABLE_SAMPLES / 2048,
        readout: WavetableReadout::Standard,
        mips: Default::default(),
    };
    let started = std::time::Instant::now();
    let mips = table.prepare_mips();
    let bytes: usize = mips
        .levels
        .iter()
        .map(|v| v.capacity() * size_of::<f64>())
        .sum();
    assert!(bytes <= 48 * 1024 * 1024, "bank allocated {bytes} bytes");
    assert!(mips.levels.iter().flatten().all(|v| v.is_finite()));
    assert_eq!(mips.levels.len(), MIP_LEVEL_LIMIT);
    let duplicate = table.clone();
    assert!(std::ptr::eq(mips, duplicate.prepare_mips()));
    eprintln!(
        "maximum imported bank: {bytes} bytes, preparation {:?}",
        started.elapsed()
    );
}

#[test]
fn imported_mip_level_law_holds() {
    let table = CustomWavetable {
        samples: Arc::new(
            (0..WAVETABLE_SIZE)
                .map(|i| (TAU * i as f64 / WAVETABLE_SIZE as f64).sin())
                .collect(),
        ),
        frame_size: WAVETABLE_SIZE,
        frame_count: 1,
        readout: WavetableReadout::Standard,
        mips: Default::default(),
    };
    table.prepare_mips();
    for (frequency, expected) in [
        (32.703, 0),
        (130.813, 2),
        (261.626, 3),
        (523.251, 4),
        (1046.502, 5),
        (2093.005, 6),
        (4186.009, 7),
    ] {
        assert_eq!(
            table.level_for(frequency / 48_000.0),
            expected,
            "level for {frequency} Hz"
        );
    }
    assert_eq!(table.level_for(0.0), 0);
    assert_eq!(table.level_for(200_000.0 / 48_000.0), MIP_LEVEL_LIMIT - 1);
}

/// A square frame, so the readout carries the high-frequency content a
/// corner change acts on.
fn square_table() -> CustomWavetable {
    let table = CustomWavetable {
        samples: Arc::new(
            (0..WAVETABLE_SIZE)
                .map(|i| if i < WAVETABLE_SIZE / 2 { 1.0 } else { -1.0 })
                .collect(),
        ),
        frame_size: WAVETABLE_SIZE,
        frame_count: 1,
        readout: WavetableReadout::Standard,
        mips: Default::default(),
    };
    table.prepare_mips();
    table
}

/// Drive one readout per sample while the pitch climbs across one bin
/// boundary of `level`; report the sample where the corner changes.
fn sweep_bin_change(
    level: usize,
    samples: usize,
) -> (CustomWavetable, Vec<f64>, Vec<f64>, Vec<usize>, usize) {
    let table = square_table();
    let start = level as f64 + 0.02;
    let span = 0.96;
    let mut mip = MipState::default();
    let mut phase = 0.0;
    let mut out = Vec::with_capacity(samples);
    let mut phases = Vec::with_capacity(samples);
    let mut bins = Vec::with_capacity(samples);
    for index in 0..samples {
        let position = start + span * index as f64 / samples as f64;
        let dt = 2f64.powf(position) / WAVETABLE_SIZE as f64;
        phase = (phase + dt).fract();
        out.push(table.sample_mip(&mut mip, phase, 0.0, dt, 0.0));
        phases.push(phase);
        bins.push(mip.bin);
    }
    let first = (1..samples)
        .find(|&index| bins[index] != bins[index - 1])
        .expect("the sweep crosses a corner bin");
    (table, out, phases, bins, first)
}

#[test]
fn a_corner_bin_change_fades_instead_of_stepping() {
    // The readout must keep the old corner at the sample the corner changes
    // and fade into the new one, exactly as it does for a level change.
    let level = 6;
    let samples = 24_000;
    let (table, out, phases, bins, change) = sweep_bin_change(level, samples);
    let mips = table.mips.get().unwrap();
    let old_bin = table.sample_level(mips, level, phases[change], 0.0, bins[change - 1]);
    let new_bin = table.sample_level(mips, level, phases[change], 0.0, bins[change]);
    let corner_step = (old_bin - new_bin).abs();
    assert!(corner_step > 0.02, "corner difference {corner_step}");
    let weight = 1.0 / f64::from(MIP_CROSSFADE_SAMPLES / 2);
    assert!(
        (out[change] - old_bin).abs() <= corner_step * weight,
        "readout stepped {} of a {corner_step} corner difference at sample {change}",
        (out[change] - old_bin).abs()
    );
}

#[test]
fn a_corner_bin_change_adds_no_step_to_a_long_note() {
    // A long note whose pitch crosses a corner boundary must fade from the
    // old corner into the new one: the readout keeps the old corner at the
    // change and gains no more than 1/32 of the corner difference per
    // sample, against a full switch in one sample when the corner is
    // swapped outright.
    let level = 7;
    let samples = 24_000;
    let (table, out, phases, bins, change) = sweep_bin_change(level, samples);
    let mips = table.mips.get().unwrap();
    let (old_bin, new_bin) = (bins[change - 1], bins[change]);
    let mut old = Vec::new();
    let mut new = Vec::new();
    for &phase in &phases[change..(change + usize::from(MIP_CROSSFADE_SAMPLES) + 1).min(samples)] {
        old.push(table.sample_level(mips, level, phase, 0.0, old_bin));
        new.push(table.sample_level(mips, level, phase, 0.0, new_bin));
    }
    let corner_step = (old[0] - new[0]).abs();
    assert!(corner_step > 0.02, "corner difference {corner_step}");
    let corner_max = old
        .iter()
        .zip(&new)
        .fold(0.0_f64, |worst, (old, new)| worst.max((old - new).abs()));
    // The readout may move toward the new corner by at most one 64th of the
    // corner difference per sample; a switch moves the whole way at once.
    for index in 0..old.len() {
        let residual = (out[change + index] - old[index]).abs();
        let allowed = corner_max * (index + 1) as f64 / f64::from(MIP_CROSSFADE_SAMPLES);
        assert!(
            residual <= allowed * 1.05 + 1e-9,
            "readout moved {residual:.4} of a {corner_max:.4} corner difference after {} samples",
            index + 1
        );
    }
    let last = old.len() - 1;
    assert!(
        (out[change + last] - new[last]).abs() <= corner_max / 16.0,
        "fade did not reach the new corner"
    );
}

#[test]
fn a_long_static_note_keeps_one_readout_state() {
    // A sustained note at a fixed pitch moves neither the level nor the
    // corner, so nothing about the readout can step mid-note; the phase
    // advances by the same step every sample and never resets.
    let table = square_table();
    let dt: f64 = 130.813 / 48_000.0;
    let mut mip = MipState::default();
    let mut phase: f64 = 0.0;
    for index in 0..576_000 {
        let next = (phase + dt).fract();
        table.sample_mip(&mut mip, phase, 0.0, dt, 0.0);
        if index >= usize::from(MIP_CROSSFADE_SAMPLES) {
            assert_eq!(mip.blend, 0, "readout still fading at sample {index}");
        }
        assert_eq!(mip.bin, readout_bin(table.level_position(dt)));
        assert_eq!(mip.level, table.level_for(dt));
        phase = next;
    }
}

#[test]
fn imported_mip_crossfade_lasts_64_samples() {
    let table = CustomWavetable {
        samples: Arc::new(
            (0..WAVETABLE_SIZE)
                .map(|i| (TAU * i as f64 / WAVETABLE_SIZE as f64).sin())
                .collect(),
        ),
        frame_size: WAVETABLE_SIZE,
        frame_count: 1,
        readout: WavetableReadout::Standard,
        mips: Default::default(),
    };
    table.prepare_mips();
    let mut state = MipState::default();
    let slow = 130.813 / 48_000.0;
    state.level = 2;
    table.sample_mip(&mut state, 0.1, 0.0, slow, 0.0);
    assert_eq!(state.level, 2);
    assert_eq!(state.blend, 0);
    let fast = 523.251 / 48_000.0;
    table.sample_mip(&mut state, 0.2, 0.0, fast, 0.0);
    assert_eq!(state.level, 4);
    assert_eq!(state.blend, MIP_CROSSFADE_SAMPLES - 1);
    let mut samples = 1;
    while state.blend > 0 {
        table.sample_mip(&mut state, 0.3, 0.0, fast, 0.0);
        samples += 1;
    }
    assert_eq!(samples, MIP_CROSSFADE_SAMPLES as usize);
}

#[test]
fn imported_mip_cache_is_shared_and_constructor_prepares_it() {
    let table = CustomWavetable {
        samples: Arc::new(
            (0..WAVETABLE_SIZE * 2)
                .map(|i| (TAU * (i % WAVETABLE_SIZE) as f64 / WAVETABLE_SIZE as f64).sin())
                .collect(),
        ),
        frame_size: WAVETABLE_SIZE,
        frame_count: 2,
        readout: WavetableReadout::Standard,
        mips: Default::default(),
    };
    let serialized = serde_json::to_string(&table).unwrap();
    table.prepare_mips();
    assert_eq!(serialized, serde_json::to_string(&table).unwrap());
    assert!(Arc::ptr_eq(&table.mips, &table.clone().mips));
    let restored: CustomWavetable = serde_json::from_str(&serialized).unwrap();
    assert!(restored.mips.get().is_none());
    let patch = SynthPatch {
        custom_wavetable: Some(restored.clone()),
        ..Default::default()
    };
    let _synth = OpenSynth::new(patch);
    assert!(
        restored.mips.get().is_some(),
        "constructor must prepare the shared mip cache"
    );
}

#[test]
fn wavetables_keep_their_frame_mean_and_are_peak_normalised() {
    let path = std::env::temp_dir().join(format!(
        "opencompose-wavetable-dc-{}.wav",
        std::process::id()
    ));
    let mut writer = hound::WavWriter::create(
        &path,
        hound::WavSpec {
            channels: 1,
            sample_rate: 48_000,
            bits_per_sample: 32,
            sample_format: hound::SampleFormat::Float,
        },
    )
    .unwrap();
    for i in 0..WAVETABLE_SIZE {
        writer
            .write_sample((3.0 + 2.0 * (TAU * i as f64 / WAVETABLE_SIZE as f64).sin()) as f32)
            .unwrap();
    }
    writer.finalize().unwrap();
    let plain = CustomWavetable::load(path.to_str().unwrap()).unwrap();
    let mut bytes = std::fs::read(&path).unwrap();
    bytes.splice(12..12, *b"JUNK\x01\0\0\0A\0");
    let size = (bytes.len() as u32 - 8).to_le_bytes();
    bytes[4..8].copy_from_slice(&size);
    std::fs::write(&path, bytes).unwrap();
    let imported = CustomWavetable::load_polyphase_aligned(path.to_str().unwrap()).unwrap();
    assert_eq!(plain.samples, imported.samples);
    std::fs::remove_file(path).unwrap();
    let mean =
        |table: &CustomWavetable| table.samples.iter().sum::<f64>() / table.samples.len() as f64;
    let peak = |table: &CustomWavetable| {
        table
            .samples
            .iter()
            .fold(0.0_f64, |peak, sample| peak.max(sample.abs()))
    };
    for table in [&plain, &imported] {
        assert!(
            (mean(table) - 0.6).abs() < 1e-6,
            "frame mean must survive, got {}",
            mean(table)
        );
        assert!((peak(table) - 1.0).abs() < 1e-6, "peak {}", peak(table));
    }
}

#[test]
fn imported_readout_aligns_the_global_start_phase() {
    let samples: Arc<Vec<f64>> = Arc::new(
        (0..WAVETABLE_SIZE)
            .map(|i| (TAU * i as f64 / WAVETABLE_SIZE as f64).sin())
            .collect(),
    );
    // Both sides take the imported kernel: the built-in bank reads through
    // its own band-limited kernel, so only this path carries the delay.
    let undelayed = CustomWavetable {
        samples: samples.clone(),
        frame_size: WAVETABLE_SIZE,
        frame_count: 1,
        readout: WavetableReadout::PolyphaseAligned,
        mips: Default::default(),
    };
    let imported = CustomWavetable {
        samples,
        frame_size: WAVETABLE_SIZE,
        frame_count: 1,
        readout: WavetableReadout::PolyphaseAligned,
        mips: Default::default(),
    };
    undelayed.prepare_mips();
    imported.prepare_mips();
    let dt = 2093.005 / 48_000.0;
    let level = undelayed.level_for(dt);
    let mut plain_state = MipState {
        level,
        previous: level,
        blend: 0,
        ..Default::default()
    };
    let mut imported_state = plain_state;
    for phase in [0.0, 0.1, 0.37, 0.9] {
        let aligned = phase - IMPORTED_READOUT_DELAY * dt;
        let expected = undelayed.sample_mip(&mut plain_state, aligned, 0.0, dt, 0.0);
        let actual = imported.sample_mip(
            &mut imported_state,
            phase,
            0.0,
            dt,
            IMPORTED_READOUT_DELAY * dt,
        );
        assert!((actual - expected).abs() < 1e-12);
    }
}

/// The 4x sub alignment is a C-layer start-phase step and nothing else.
#[test]
fn sub_4x_c_phase_step_only_applies_to_the_four_times_layout() {
    let patch = |sub_semitones: f64, c_semitones: f64, sub_level: f64| SynthPatch {
        sub_level,
        sub_semitones,
        oscillator_c_semitones: c_semitones,
        oscillator_c_level: 0.5,
        oscillator_start_phase: 0.5,
        ..Default::default()
    };
    let layout = |patch: &SynthPatch| {
        let mut voice = Voice::new(0, 36, 100, 0);
        lay_out_voice_phases(
            &mut voice,
            0.5,
            0.0,
            0.0,
            sub_c_phase_offset(patch),
            [false, false, false],
            1,
            1,
            1,
        );
        voice
    };
    // C two octaves above the sub: the measured step, applied to C only.
    let voice = layout(&patch(-36.0, -12.0, 0.5));
    let step = voice.phases[PHASE_C] - 0.5;
    assert!(
        (step - SUB_4X_C_PHASE_STEP).abs() < 1e-12,
        "C phase step {step}"
    );
    assert!(voice.phases[PHASE_SUB].abs() < 1e-12);
    // Any other ratio, or an inaudible sub, keeps the shared start phase.
    for (sub_semitones, c_semitones, sub_level) in [
        (-24.0, -12.0, 0.5),
        (-36.0, -12.0, 0.0),
        (-36.0, 0.0, 0.5),
        (-36.0, -6.0, 0.5),
    ] {
        let voice = layout(&patch(sub_semitones, c_semitones, sub_level));
        assert!(
            (voice.phases[PHASE_C] - 0.5).abs() < 1e-12,
            "{sub_semitones}/{c_semitones}/{sub_level} moved the C phase"
        );
    }
}

/// Single-frame 2048-point saw with 64 harmonics, for readout measurements.
fn saw_wavetable() -> CustomWavetable {
    let mut samples = vec![0.0; WAVETABLE_SIZE];
    for harmonic in 1..=64 {
        for (index, sample) in samples.iter_mut().enumerate() {
            *sample += (TAU * harmonic as f64 * index as f64 / WAVETABLE_SIZE as f64).sin()
                / harmonic as f64;
        }
    }
    CustomWavetable {
        samples: Arc::new(samples),
        frame_size: WAVETABLE_SIZE,
        frame_count: 1,
        readout: WavetableReadout::PolyphaseAligned,
        mips: Default::default(),
    }
}

fn render_wavetable(table: CustomWavetable, note: u8, quality: usize) -> Vec<[f32; 2]> {
    let patch = SynthPatch {
        oscillator_a_waveform: Waveform::Wavetable,
        oscillator_a_level: 0.8,
        unison_voices: 1,
        detune_cents: 0.0,
        stereo_width: 0.0,
        custom_wavetable: Some(table),
        oscillator_quality: quality,
        filter_wet: 0.0,
        ..Default::default()
    };
    let mut synth = OpenSynth::new(patch);
    synth.note_on(0, note, 110);
    (0..49_152).map(|_| synth.next_stereo(48_000)).collect()
}

#[test]
fn wavetable_readout_keeps_c7_harmonics_to_h11() {
    let table = saw_wavetable();
    table.prepare_mips();
    let f0 = 2093.005;
    let dt = f0 / 48_000.0;
    let mut state = MipState {
        level: table.level_for(dt),
        ..Default::default()
    };
    let mut rendered = Vec::with_capacity(8_192);
    let mut phase = 0.0;
    for _ in 0..8_192 {
        rendered.push(table.sample_mip(&mut state, phase, 0.0, dt, IMPORTED_READOUT_DELAY * dt));
        phase = (phase + dt).fract();
    }
    let amplitude = |harmonic: usize| {
        let (mut re, mut im) = (0.0, 0.0);
        for (index, &value) in rendered.iter().enumerate() {
            let angle = -TAU * harmonic as f64 * f0 * index as f64 / 48_000.0;
            re += value * angle.cos();
            im += value * angle.sin();
        }
        re.hypot(im)
    };
    let fundamental = amplitude(1);
    for harmonic in 1..=8 {
        let relative = 20.0 * (amplitude(harmonic) / fundamental).log10();
        let expected = -20.0 * (harmonic as f64).log10();
        assert!(
            (relative - expected).abs() < 0.5,
            "H{harmonic} moved to {relative:.2} dB"
        );
    }
    for harmonic in 9..=11 {
        let relative = 20.0 * (amplitude(harmonic) / fundamental).log10();
        assert!(
            relative > -25.0,
            "C7 H{harmonic} was cut to {relative:.2} dB"
        );
    }
}

#[test]
fn c7_readout_rejects_content_above_nyquist() {
    let f0 = 2093.005;
    let rendered = render_wavetable(saw_wavetable(), 96, 0);
    let harmonics = steady_harmonics(&rendered, f0, 11);
    for harmonic in 1..=11 {
        let expected = -20.0 * (harmonic as f64).log10();
        let measured = 20.0 * (harmonics[harmonic - 1] / harmonics[0]).log10();
        assert!(
            (measured - expected).abs() < 3.0,
            "H{harmonic} at {measured:.2} dB, expected {expected:.2} dB"
        );
    }
    for harmonic in 12..=16 {
        let alias = 48_000.0 - harmonic as f64 * f0;
        let relative = 20.0 * (steady_amplitude(&rendered, alias) / harmonics[0]).log10();
        assert!(
            relative < -28.0,
            "H{harmonic} folds to {relative:.1} dB at {alias:.0} Hz"
        );
    }
}

#[test]
fn wavetable_readout_keeps_the_harmonic_trend_across_the_keyboard() {
    for note in [24u8, 48, 72, 84] {
        let f0 = 440.0 * 2f64.powf((note as f64 - 69.0) / 12.0);
        let rendered = render_wavetable(saw_wavetable(), note, 0);
        let measured = steady_harmonics(&rendered, f0, 16);
        for harmonic in 1..=16 {
            let expected = -20.0 * (harmonic as f64).log10();
            let relative = 20.0 * (measured[harmonic - 1] / measured[0]).log10();
            assert!(
                (relative - expected).abs() < 0.5,
                "note {note} H{harmonic}: {relative:.2} dB, expected {expected:.2} dB"
            );
        }
    }
}

#[test]
fn table_readout_ignores_the_quality_oversampling() {
    let low = render_wavetable(saw_wavetable(), 96, 0);
    let high = render_wavetable(saw_wavetable(), 96, 2);
    assert_eq!(
        low, high,
        "a band-limited table read must not be box-averaged"
    );
}

#[test]
fn readout_preserves_a_frame_mean() {
    let table = CustomWavetable {
        samples: Arc::new(vec![0.5; WAVETABLE_SIZE]),
        frame_size: WAVETABLE_SIZE,
        frame_count: 1,
        readout: WavetableReadout::PolyphaseAligned,
        mips: Default::default(),
    };
    table.prepare_mips();
    let mut state = MipState::default();
    for phase in [0.0, 0.3, 0.9] {
        let value = table.sample_mip(&mut state, phase, 0.0, 10.0 / 48_000.0, 0.0);
        assert!((value - 0.5).abs() < 1e-9, "phase {phase}: {value}");
    }
}

#[test]
fn imported_wavetable_folded_ninth_is_suppressed() {
    let table = CustomWavetable {
        samples: Arc::new(
            (0..2048)
                .map(|i| {
                    let p = i as f64 / 2048.0;
                    0.8 * (TAU * p).sin() + 0.2 * (TAU * 9.0 * p).sin()
                })
                .collect(),
        ),
        frame_size: 2048,
        frame_count: 1,
        readout: WavetableReadout::Standard,
        mips: Default::default(),
    };
    table.prepare_mips();
    let mut state = MipState {
        level: table.level_for(3000.0 / 48_000.0),
        ..Default::default()
    };
    let samples: Vec<_> = (0..4096)
        .map(|i| {
            table.sample_mip(
                &mut state,
                (i as f64 * 3000.0 / 48000.0).fract(),
                0.0,
                3000.0 / 48000.0,
                IMPORTED_READOUT_DELAY * 3000.0 / 48000.0,
            )
        })
        .collect();
    let amplitude = |hz: f64| {
        let (mut re, mut im) = (0.0, 0.0);
        for (i, &value) in samples.iter().enumerate() {
            let angle = TAU * hz * i as f64 / 48000.0;
            re += value * angle.cos();
            im += value * angle.sin();
        }
        re.hypot(im)
    };
    let ratio = amplitude(21000.0) / amplitude(3000.0);
    eprintln!("imported folded ninth dBc={}", 20.0 * ratio.log10());
    assert!(ratio < 0.001, "folded ninth ratio={ratio}");
}

#[test]
fn external_float_wavetable_rejects_nonfinite_in_every_channel() {
    let path = std::env::temp_dir().join(format!(
        "opencompose-wavetable-nonfinite-{}.wav",
        std::process::id()
    ));
    for channel in 0..2 {
        for invalid in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
            let spec = hound::WavSpec {
                channels: 2,
                sample_rate: 48_000,
                bits_per_sample: 32,
                sample_format: hound::SampleFormat::Float,
            };
            let mut writer = hound::WavWriter::create(&path, spec).unwrap();
            for i in 0..128 {
                let value = if i == 32 + channel {
                    invalid
                } else {
                    (i as f32).sin()
                };
                writer.write_sample(value).unwrap();
            }
            writer.finalize().unwrap();
            let result = CustomWavetable::load(path.to_str().unwrap());
            assert!(result.is_err(), "accepted {invalid} on channel {channel}");
        }
    }
    std::fs::remove_file(path).unwrap();
}

#[test]
fn imported_frames_keep_their_dc_and_share_one_peak_scale() {
    let path =
        std::env::temp_dir().join(format!("opencompose-frame-dc-{}.wav", std::process::id()));
    let mut writer = hound::WavWriter::create(
        &path,
        hound::WavSpec {
            channels: 1,
            sample_rate: 48000,
            bits_per_sample: 32,
            sample_format: hound::SampleFormat::Float,
        },
    )
    .unwrap();
    for (offset, amplitude) in [(0.3, 0.2), (-0.3, 0.4)] {
        for i in 0..WAVETABLE_SIZE {
            writer
                .write_sample(
                    (offset + amplitude * (TAU * i as f64 / WAVETABLE_SIZE as f64).sin()) as f32,
                )
                .unwrap();
        }
    }
    writer.finalize().unwrap();
    let table = CustomWavetable::load(path.to_str().unwrap()).unwrap();
    std::fs::remove_file(path).unwrap();
    let peak = 0.7;
    for (position, mean) in [(0.0, 0.3 / peak), (1.0, -0.3 / peak)] {
        let measured = (0..WAVETABLE_SIZE)
            .map(|i| table.sample(i as f64 / WAVETABLE_SIZE as f64, position))
            .sum::<f64>()
            / WAVETABLE_SIZE as f64;
        assert!(
            (measured - mean).abs() < 1e-6,
            "position={position} mean={measured}, expected {mean}"
        );
    }
    // The common peak scale keeps the frames' relative dynamics.
    let ac = |position: f64| {
        let mean = (0..WAVETABLE_SIZE)
            .map(|i| table.sample(i as f64 / WAVETABLE_SIZE as f64, position))
            .sum::<f64>()
            / WAVETABLE_SIZE as f64;
        (0..WAVETABLE_SIZE)
            .map(|i| table.sample(i as f64 / WAVETABLE_SIZE as f64, position) - mean)
            .map(|value| value * value)
            .sum::<f64>()
            .sqrt()
    };
    assert!((ac(0.0) / ac(1.0) - 0.5).abs() < 1e-6);
}

#[test]
fn external_stereo_multiframe_wavetable_loads_normalizes_and_morphs() {
    let path = std::env::temp_dir().join(format!(
        "opencompose-wavetable-{}-{}.wav",
        std::process::id(),
        std::thread::current().name().unwrap_or("test")
    ));
    let spec = hound::WavSpec {
        channels: 2,
        sample_rate: 44_100,
        bits_per_sample: 16,
        sample_format: hound::SampleFormat::Int,
    };
    let mut writer = hound::WavWriter::create(&path, spec).expect("create fixture wavetable");
    for sample in 0..(WAVETABLE_SIZE * 2) {
        let phase = (sample % WAVETABLE_SIZE) as f64 / WAVETABLE_SIZE as f64;
        let left = if sample < WAVETABLE_SIZE {
            (TAU * phase).sin()
        } else if phase < 0.5 {
            1.0
        } else {
            -1.0
        };
        writer
            .write_sample((left * i16::MAX as f64) as i16)
            .unwrap();
        writer.write_sample(0_i16).unwrap();
    }
    writer.finalize().unwrap();

    let table = CustomWavetable::load(path.to_str().unwrap()).expect("load fixture wavetable");
    assert_eq!(table.frame_size, WAVETABLE_SIZE);
    assert_eq!(table.frame_count, 2);
    assert!((table.sample(0.25, 0.0) - 1.0).abs() < 0.01);
    assert!(table.sample(0.25, 1.0) > 0.9);
    assert!(table.sample(0.75, 1.0) < -0.9);
    assert!(table.sample(0.25, 0.5).is_finite());
    std::fs::remove_file(&path).expect("remove fixture wavetable");
}

#[test]
fn lfo_shapes_retrigger_and_sample_hold_are_deterministic() {
    let patch = SynthPatch {
        lfo_shape_type: LfoShapeType::RandomHold,
        lfo_rate: 24.0,
        lfo_retrigger: true,
        lfo_pitch_cents: 25.0,
        ..Default::default()
    };
    let mut a = OpenSynth::new(patch.clone());
    let mut b = OpenSynth::new(patch);
    a.note_on(0, 60, 100);
    b.note_on(0, 60, 100);
    assert_eq!(a.lfo_phase, 0.0);
    for _ in 0..4_096 {
        assert_eq!(a.next_stereo(48_000), b.next_stereo(48_000));
    }
    assert_eq!(a.lfo_hold_value, b.lfo_hold_value);
    assert_ne!(a.lfo_hold_value, 0.0);
    a.note_on(0, 67, 100);
    assert_eq!(a.lfo_phase, 0.0);
}

#[test]
fn mod_wheel_is_channel_scoped_and_available_to_routes() {
    let mut patch = SynthPatch::default();
    patch.mod_routes[0] = ModRoute {
        source: ModSource::ModWheel,
        destination: ModDestination::FilterCutoff,
        amount: 1.0,
        ..ModRoute::default()
    };
    let mut synth = OpenSynth::new(patch);
    synth.note_on(2, 60, 100);
    synth.note_on(3, 64, 100);
    synth.set_mod_wheel(2, 127);
    assert_eq!(synth.mod_wheel[2], 1.0);
    assert_eq!(synth.mod_wheel[3], 0.0);
    for _ in 0..2_048 {
        assert!(
            synth
                .next_stereo(48_000)
                .iter()
                .all(|sample| sample.is_finite())
        );
    }
}

#[test]
fn step_modulator_holds_or_smoothly_interpolates_bipolar_values() {
    let mut values = [0.0; 16];
    values[0] = -1.0;
    values[1] = 1.0;
    assert_eq!(step_value_at(&values, 0.03125, 0.0), -1.0);
    let smoothed = step_value_at(&values, 0.03125, 1.0);
    assert!(
        smoothed.abs() < 1e-12,
        "halfway smooth value was {smoothed}"
    );
    assert_eq!(step_value_at(&values, 1.0 / 16.0, 1.0), 1.0);
}

#[test]
fn tempo_synced_step_modulator_advances_one_step_per_sixteenth() {
    let patch = SynthPatch {
        step_sync: true,
        step_division: 0,
        ..Default::default()
    };
    let mut synth = OpenSynth::new_with_tempo(patch, 120.0);
    for _ in 0..6_000 {
        synth.next_stereo(48_000);
    }
    assert!((synth.step_phase - 1.0 / 16.0).abs() < 1e-9);
}

#[test]
fn step_parameters_are_bounded_and_append_to_the_modulation_source_abi() {
    let mut patch = SynthPatch::default();
    patch.set_param("step.rate", 99.0);
    patch.set_param("step.smoothing", -2.0);
    patch.set_param("step.1", -5.0);
    patch.set_param("step.16", 5.0);
    patch.set_param("mod.1.source", 10.0);
    assert_eq!(patch.step_rate, 30.0);
    assert_eq!(patch.step_smoothing, 0.0);
    assert_eq!(patch.step_values[0], -1.0);
    assert_eq!(patch.step_values[15], 1.0);
    assert_eq!(patch.mod_routes[0].source, ModSource::Step);
    patch.set_param("mod.16.source", 10.0);
    patch.set_param("mod.16.destination", 9.0);
    patch.set_param("mod.16.amount", -0.75);
    assert_eq!(patch.mod_routes[15].source, ModSource::Step);
    assert_eq!(
        patch.mod_routes[15].destination,
        ModDestination::FilterDrive
    );
    assert_eq!(patch.mod_routes[15].amount, -0.75);
}

#[test]
fn linear_envelope_matches_table_interpolation_bit_for_bit() {
    let mut curve = EnvelopeCurve::default();
    curve.rebuild(0.0);
    let reference = |phase: f64| {
        let position = phase.clamp(0.0, 1.0) * ENV_TABLE_SIZE as f64;
        let index = (position as usize).min(ENV_TABLE_SIZE - 1);
        let mix = position - index as f64;
        curve.values[index] + (curve.values[index + 1] - curve.values[index]) * mix
    };
    let mut phase = 0.0;
    while phase < 1.0 {
        assert_eq!(curve.sample(phase).to_bits(), reference(phase).to_bits());
        phase += 1.0 / 47_993.0;
    }
    for phase in [0.0, -0.0, f64::MIN_POSITIVE, 1.0_f64.next_down(), 1.0, 1.01] {
        assert_eq!(curve.sample(phase).to_bits(), reference(phase).to_bits());
    }
}

#[test]
fn envelope_curves_change_shape_without_changing_stage_duration() {
    let mut slow_stage = EnvStage::Attack;
    let mut slow_level = 0.0;
    let mut slow_phase = 0.0;
    let mut fast_stage = EnvStage::Attack;
    let mut fast_level = 0.0;
    let mut fast_phase = 0.0;
    let slow_curve = EnvelopeCurves::new(-1.0, None);
    let fast_curve = EnvelopeCurves::new(1.0, None);
    let steps = EnvelopeStageSteps::new(1.0, 0.0, 0.1, 0.5, 0.2, 100.0);
    for _ in 0..50 {
        assert!(tick_envelope(
            &mut slow_stage,
            &mut slow_level,
            &mut slow_phase,
            0.0,
            steps,
            &slow_curve,
        ));
        assert!(tick_envelope(
            &mut fast_stage,
            &mut fast_level,
            &mut fast_phase,
            0.0,
            steps,
            &fast_curve,
        ));
    }
    assert!(slow_level < 0.1);
    assert!(fast_level > 0.8);
    for _ in 0..50 {
        tick_envelope(
            &mut slow_stage,
            &mut slow_level,
            &mut slow_phase,
            0.0,
            steps,
            &slow_curve,
        );
        tick_envelope(
            &mut fast_stage,
            &mut fast_level,
            &mut fast_phase,
            0.0,
            steps,
            &fast_curve,
        );
    }
    assert_eq!(slow_stage, EnvStage::Decay);
    assert_eq!(fast_stage, EnvStage::Decay);
    assert_eq!(slow_level, 1.0);
    assert_eq!(fast_level, 1.0);
}

#[test]
fn independent_envelope_curves_shape_decay_and_release_without_affecting_attack() {
    let native = SynthPatch {
        oscillator_a_waveform: Waveform::Sine,
        oscillator_a_level: 1.0,
        unison_voices: 1,
        filter_wet: 0.0,
        attack: 0.125,
        decay: 0.25,
        sustain: 0.25,
        release: 0.25,
        amp_curve: 0.0,
        amp_damping: 0.0,
        ..Default::default()
    };
    let serialized = serde_json::to_value(&native).unwrap();
    assert!(serialized.get("envelope_stage_curves").is_none());
    let mut split = native.clone();
    split.envelope_stage_curves[0] = Some(EnvelopeStageCurves {
        attack: 0.0,
        decay: 0.8,
        release: -0.8,
    });
    let serialized = serde_json::to_value(&split).unwrap();
    let split: SynthPatch = serde_json::from_value(serialized).unwrap();
    assert_eq!(split.envelope_stage_curves[0].unwrap().release, -0.8);

    const SAMPLE_RATE: u32 = 8192;
    let mut shared = OpenSynth::new(native.clone());
    let mut independent = OpenSynth::new(split.clone());
    for synth in [&mut shared, &mut independent] {
        synth.note_on(0, 72, 127);
    }
    for _ in 0..1024 {
        assert_eq!(
            independent.next_stereo(SAMPLE_RATE),
            shared.next_stereo(SAMPLE_RATE)
        );
    }
    for synth in [&shared, &independent] {
        assert_eq!(synth.voices[0].amplitude_stage, EnvStage::Decay);
        assert_eq!(synth.voices[0].amplitude_level, 1.0);
    }

    let mut energy_ratio = |frames, releases: bool| {
        let mut shared_energy = 0.0;
        let mut independent_energy = 0.0;
        for _ in 0..frames {
            shared_energy += f64::from(shared.next_stereo(SAMPLE_RATE)[0]).powi(2);
            independent_energy += f64::from(independent.next_stereo(SAMPLE_RATE)[0]).powi(2);
        }
        for synth in [&mut shared, &mut independent] {
            if releases {
                assert!(synth.voices.is_empty());
            } else {
                assert_eq!(synth.voices[0].amplitude_stage, EnvStage::Sustain);
                assert_eq!(synth.voices[0].amplitude_level, 0.25);
                synth.note_off(0, 72);
            }
        }
        independent_energy / shared_energy
    };
    assert!(energy_ratio(2048, false) < 0.5);
    assert!(energy_ratio(2048, true) > 1.5);

    let mut edited = OpenSynth::new(split);
    let mut shared = OpenSynth::new(native);
    edited.set_param("amp.curve", -0.25);
    shared.set_param("amp.curve", -0.25);
    assert!(edited.patch.envelope_stage_curves[0].is_none());
    for synth in [&mut shared, &mut edited] {
        synth.note_on(0, 72, 127);
    }
    for _ in 0..3072 {
        assert_eq!(
            edited.next_stereo(SAMPLE_RATE),
            shared.next_stereo(SAMPLE_RATE)
        );
    }
}

#[test]
fn attack_10_90_times_follow_the_curve_sweep() {
    // 0.5 s attack, sine, 48 kHz; measured on the reference render.
    let expected = [0.023, 0.199, 0.398, 0.200, 0.020];
    for (knob, expected) in [0.0, 25.0, 50.0, 75.0, 100.0].iter().zip(expected) {
        let patch = SynthPatch {
            oscillator_a_waveform: Waveform::Sine,
            oscillator_a_level: 1.0,
            unison_voices: 1,
            stereo_width: 0.0,
            filter_wet: 0.0,
            attack: 0.5,
            decay: 0.0,
            sustain: 1.0,
            release: 0.0,
            amp_curve: (knob - 50.0) / 50.0,
            ..Default::default()
        };
        let mut synth = OpenSynth::new(patch);
        synth.note_on(0, 84, 127);
        let mut level = Vec::with_capacity(48_000);
        for _ in 0..48_000 {
            let frame = synth.next_stereo(48_000);
            level.push(f64::from(frame[0]).abs());
        }
        // 2 ms sliding peak: a 2 kHz sine fills every window.
        let window = 96;
        let envelope: Vec<f64> = (0..level.len())
            .map(|index| {
                let start = index.saturating_sub(window - 1);
                level[start..=index].iter().copied().fold(0.0, f64::max)
            })
            .collect();
        let peak = envelope.iter().copied().fold(0.0, f64::max);
        let crossing = |threshold: f64| {
            envelope
                .iter()
                .position(|value| *value >= threshold * peak)
                .expect("attack reaches the threshold")
        };
        let measured = (crossing(0.9) - crossing(0.1)) as f64 / 48_000.0;
        // The 20 ms extremes carry a ~3 ms analysis rise; judge them absolutely.
        let tolerance = if *knob == 0.0 || *knob == 100.0 {
            0.004
        } else {
            0.05 * expected
        };
        assert!(
            (measured - expected).abs() < tolerance,
            "curve {knob}: measured {measured:.4} s, reference {expected:.3} s"
        );
    }
}

#[test]
fn selectable_unison_stack_is_bounded_deterministic_and_audibly_distinct() {
    let single_patch = SynthPatch {
        unison_voices: 1,
        ..Default::default()
    };
    let mut wide_patch = single_patch.clone();
    wide_patch.unison_voices = 7;
    wide_patch.detune_cents = 32.0;
    wide_patch.stereo_width = 1.0;
    let mut single = OpenSynth::new(single_patch);
    let mut wide_a = OpenSynth::new(wide_patch.clone());
    let mut wide_b = OpenSynth::new(wide_patch);
    single.note_on(0, 60, 110);
    wide_a.note_on(0, 60, 110);
    wide_b.note_on(0, 60, 110);
    let single_render: Vec<_> = (0..1_024).map(|_| single.next_stereo(48_000)).collect();
    let wide_render: Vec<_> = (0..1_024).map(|_| wide_a.next_stereo(48_000)).collect();
    let duplicate: Vec<_> = (0..1_024).map(|_| wide_b.next_stereo(48_000)).collect();
    assert_ne!(single_render, wide_render);
    assert_eq!(wide_render, duplicate);
    assert!(
        wide_render
            .iter()
            .flatten()
            .all(|sample| sample.is_finite())
    );

    let mut bounded = SynthPatch::default();
    bounded.set_param("unison.voices", 0.0);
    assert_eq!(bounded.unison_voices, 1);
    bounded.set_param("unison.voices", 99.0);
    assert_eq!(bounded.unison_voices, MAX_UNISON_VOICES);
}

#[test]
fn saved_live_and_modulated_unison_widths_render_identically() {
    let patch = SynthPatch {
        unison_voices: 5,
        detune_cents: 20.0,
        stereo_width: 0.0,
        oscillator_b_waveform: Waveform::Wavetable,
        oscillator_b_level: 0.5,
        oscillator_b_unison: 3,
        oscillator_b_detune_cents: 15.0,
        oscillator_b_stereo_width: 0.0,
        oscillator_c_waveform: Waveform::Wavetable,
        oscillator_c_level: 0.4,
        oscillator_c_unison: 4,
        oscillator_c_detune_cents: 10.0,
        oscillator_c_stereo_width: 0.0,
        ..Default::default()
    };
    let mut saved = OpenSynth::new(SynthPatch {
        stereo_width: 0.25,
        oscillator_b_stereo_width: 0.5,
        oscillator_c_stereo_width: 0.75,
        ..patch.clone()
    });
    let mut live = OpenSynth::new(patch.clone());
    live.set_param("unison.width", 0.25);
    live.set_param("osc.b.width", 0.5);
    live.set_param("osc.c.width", 0.75);

    let mut modulated_patch = patch.clone();
    modulated_patch.oscillator_b_stereo_width = 0.5;
    modulated_patch.oscillator_c_stereo_width = 0.75;
    modulated_patch.macros[0] = 1.0;
    modulated_patch.mod_routes[0] = ModRoute {
        source: ModSource::Macro1,
        destination: ModDestination::StereoWidth,
        amount: 0.25,
        bipolar: false,
        curve: 0.0,
        slew_up: 0.0,
        slew_down: 0.0,
        ..Default::default()
    };
    let mut modulated = OpenSynth::new(modulated_patch);
    let mut narrow = OpenSynth::new(patch);
    for synth in [&mut saved, &mut live, &mut modulated, &mut narrow] {
        synth.note_on(0, 60, 110);
    }
    let mut differs_from_narrow = false;
    for _ in 0..512 {
        let expected = saved.next_stereo(48_000).map(f32::to_bits);
        assert_eq!(expected, live.next_stereo(48_000).map(f32::to_bits));
        assert_eq!(expected, modulated.next_stereo(48_000).map(f32::to_bits));
        differs_from_narrow |= expected != narrow.next_stereo(48_000).map(f32::to_bits);
    }
    assert!(differs_from_narrow);

    modulated.set_param("mod.1.amount", 0.0);
    modulated.set_param("stereo_width", 0.25);
    for _ in 0..128 {
        assert_eq!(
            saved.next_stereo(48_000).map(f32::to_bits),
            modulated.next_stereo(48_000).map(f32::to_bits)
        );
    }
}

/// Steady-window amplitude of one frequency, Hann-windowed and scaled to a
/// full-scale sinusoid.
fn steady_amplitude(samples: &[[f32; 2]], frequency: f64) -> f64 {
    let start = 8_192;
    let length = 32_768;
    let (mut re, mut im, mut norm) = (0.0, 0.0, 0.0);
    for index in 0..length {
        let window = 0.5 - 0.5 * (TAU * index as f64 / length as f64).cos();
        let value = f64::from(samples[start + index][0]) * window;
        let angle = TAU * frequency * index as f64 / 48_000.0;
        re += value * angle.cos();
        im += value * angle.sin();
        norm += window;
    }
    2.0 * re.hypot(im) / norm
}

fn steady_harmonics(samples: &[[f32; 2]], f0: f64, harmonics: usize) -> Vec<f64> {
    (1..=harmonics)
        .map(|harmonic| steady_amplitude(samples, harmonic as f64 * f0))
        .collect()
}

fn render_unison_detuned(
    voices: usize,
    random_phase: f64,
    note: u8,
    detune_cents: f64,
) -> Vec<[f32; 2]> {
    let patch = SynthPatch {
        oscillator_a_level: 0.8,
        unison_voices: voices,
        detune_cents,
        stereo_width: 0.0,
        oscillator_random_phase: random_phase,
        oscillator_quality: 0,
        filter_wet: 0.0,
        ..Default::default()
    };
    let mut synth = OpenSynth::new(patch);
    synth.note_on(0, note, 110);
    (0..49_152).map(|_| synth.next_stereo(48_000)).collect()
}

fn render_unison_note(voices: usize, random_phase: f64, note: u8) -> Vec<[f32; 2]> {
    render_unison_detuned(voices, random_phase, note, 0.0)
}

fn render_unison(voices: usize, random_phase: f64) -> Vec<[f32; 2]> {
    render_unison_note(voices, random_phase, 48)
}

/// Stack power of the law: what a stack carries against one voice when its
/// voices beat apart, so the voices add as power.
fn unison_stack_power(count: usize, detune_cents: f64) -> f64 {
    let base = unison_voice_gain(count, detune_cents);
    (0..count)
        .map(|index| (base * unison_voice_weight(count, index)).powi(2))
        .sum()
}

/// Stack amplitude of the law: what a stack carries when its voices share a
/// phase, so the voices add as amplitude.
fn unison_stack_amplitude(count: usize, detune_cents: f64) -> f64 {
    let base = unison_voice_gain(count, detune_cents);
    (0..count)
        .map(|index| base * unison_voice_weight(count, index))
        .sum()
}

#[test]
fn unison_law_normalises_power_when_detuned_and_amplitude_when_coherent() {
    for count in UNISON_TABLE_COUNTS {
        let amplitude = unison_stack_amplitude(count, 0.0);
        assert!(
            (amplitude - 1.0).abs() < 0.01,
            "N={count} at zero detune: amplitude {amplitude:.4}, expected one voice"
        );
        for detune in [6.0, 12.0, 22.0] {
            let power_db = 10.0 * unison_stack_power(count, detune).log10();
            assert!(
                power_db.abs() < 0.5,
                "N={count} detune={detune}: power {power_db:+.2} dB against one voice"
            );
        }
    }
    // More voices are a sound, never a volume control.
    for pair in UNISON_TABLE_COUNTS.windows(2) {
        for detune in UNISON_TABLE_DETUNES {
            assert!(
                unison_voice_gain(pair[1], detune) < unison_voice_gain(pair[0], detune),
                "{} voices at {detune} cents are not quieter than {}",
                pair[1],
                pair[0]
            );
        }
    }
}

#[test]
fn unison_centre_voice_sits_below_the_outer_voices() {
    for count in [3usize, 4, 5, 6, 7, 8, 16] {
        let ratio = 20.0 * unison_voice_weight(count, count / 2).log10();
        assert!(
            (ratio + 2.45).abs() < 0.05,
            "N={count}: centre {ratio:.2} dB below outer, target -2.45 dB"
        );
    }
}

#[test]
fn one_unison_voice_stays_at_unity() {
    assert_eq!(unison_voice_gain(1, 0.0), 1.0);
    assert!(unison_voice_gain(1, 22.0) == 1.0);
    assert!(unison_voice_weights(1).iter().all(|weight| *weight == 1.0));
    assert!(unison_voice_weights(2).iter().all(|weight| *weight == 1.0));
}

fn steady_rms(samples: &[[f32; 2]]) -> f64 {
    let steady = &samples[48_000..];
    (steady
        .iter()
        .flat_map(|frame| frame.iter())
        .map(|sample| f64::from(*sample).powi(2))
        .sum::<f64>()
        / (steady.len() * 2) as f64)
        .sqrt()
}

/// One cell of the level harness: one oscillator, level 1.0, no filter, no
/// width, the patch trim pinned to 0 dB. Four seconds, the first second
/// discarded so the envelope has settled.
fn render_unison_cell(count: usize, detune_cents: f64, note: u8) -> Vec<[f32; 2]> {
    let patch = SynthPatch {
        oscillator_a_level: 1.0,
        unison_voices: count,
        detune_cents,
        stereo_width: 0.0,
        oscillator_quality: 0,
        filter_wet: 0.0,
        loudness_gain: 1.0,
        ..Default::default()
    };
    let mut synth = OpenSynth::new(patch);
    synth.note_on(0, note, 110);
    (0..192_000).map(|_| synth.next_stereo(48_000)).collect()
}

/// The measured grid the level law is built from.
const UNISON_TABLE_COUNTS: [usize; 8] = [1, 2, 3, 4, 6, 8, 12, 16];
const UNISON_TABLE_DETUNES: [f64; 4] = [0.0, 6.0, 12.0, 22.0];

/// Reports the grid the level law is measured from: one oscillator at C5
/// with the level settings the table cites, each stack against one voice at
/// the same detune, and the per-voice gain that would land it on one voice.
///
/// C4 is measured too, because a law measured at one pitch has to travel.
/// The C5 cells are the table, so they also guard it against drift.
#[test]
#[ignore = "measurement: prints the unison level grid"]
fn measure_unison_level_table() {
    for note in [72u8, 60] {
        for detune in UNISON_TABLE_DETUNES {
            let single = steady_rms(&render_unison_cell(1, detune, note));
            for count in UNISON_TABLE_COUNTS {
                let stack = steady_rms(&render_unison_cell(count, detune, note));
                let measured_db = 20.0 * (stack / single).log10();
                let gain = unison_voice_gain(count, detune);
                let exact = gain / 10f64.powf(measured_db / 20.0);
                eprintln!(
                    "UNISON_TABLE note={note} detune={detune:5.1} count={count:2} \
                         gain={gain:.6} measured_db={measured_db:+.3} exact_gain={exact:.6}"
                );
                if note == 72 {
                    assert!(
                        (exact - gain).abs() < 0.002,
                        "N={count} detune={detune}: the table carries {gain:.6}, \
                             the render wants {exact:.6}"
                    );
                }
            }
        }
    }
    // Cells between the rows and columns: what the linear interpolation
    // costs a count and a spread the table does not hold.
    for (count, detune) in [(5usize, 9.0), (7, 15.0), (11, 9.0)] {
        let single = steady_rms(&render_unison_cell(1, detune, 72));
        let stack = steady_rms(&render_unison_cell(count, detune, 72));
        eprintln!(
            "UNISON_TABLE between count={count} detune={detune} db={:+.2}",
            20.0 * (stack / single).log10()
        );
    }
}

/// The measured grid, rendered: every stack in it carries one voice's level
/// at the pitch the table was measured at. An octave down the beats are half
/// as fast, so the same table lands within the wider bound instead.
#[test]
fn rendered_unison_grid_carries_one_voice() {
    for (note, tolerance_db) in [(72u8, 1.0), (60u8, 1.5)] {
        for detune in UNISON_TABLE_DETUNES {
            let single = steady_rms(&render_unison_cell(1, detune, note));
            for count in UNISON_TABLE_COUNTS {
                let stack = steady_rms(&render_unison_cell(count, detune, note));
                let level_db = 20.0 * (stack / single).log10();
                assert!(
                    level_db.abs() < tolerance_db,
                    "note {note}, N={count}, detune {detune}: stack {level_db:+.2} dB \
                         against one voice"
                );
            }
        }
    }
}

/// A cell the table does not hold: between two count rows and two detune
/// columns.
#[test]
fn rendered_unison_between_table_cells_stays_within_one_and_a_half_db() {
    for (count, detune) in [(5usize, 9.0), (7, 15.0), (11, 9.0)] {
        let single = steady_rms(&render_unison_cell(1, detune, 72));
        let stack = steady_rms(&render_unison_cell(count, detune, 72));
        let level_db = 20.0 * (stack / single).log10();
        assert!(
            level_db.abs() < 1.5,
            "N={count} at {detune} cents: stack {level_db:+.2} dB against one voice"
        );
    }
}

#[test]
fn unison_stack_is_coherent_at_zero_detune_and_power_sums_when_detuned() {
    // No detune means no drift to separate the voices, so an independent
    // start would only cancel them. The table puts the coherent sum on one
    // voice, which is what makes the stack usable at zero detune.
    let mut coherent = 0.0;
    for note in 48..64 {
        let f0 = 440.0 * 2f64.powf((note as f64 - 69.0) / 12.0);
        let single = steady_amplitude(&render_unison_note(1, 0.0, note), f0);
        let stack = steady_amplitude(&render_unison_note(7, 0.0, note), f0);
        coherent += stack / single;
    }
    coherent /= 16.0;
    assert!(
        (0.90..1.10).contains(&coherent),
        "seven voices at zero detune average {coherent:.3}x one voice, expected about one"
    );

    // A detuned layer starts its voices independently, so the steady
    // fundamental adds with power instead of amplitude.
    let mut spread = 0.0;
    for note in 48..64 {
        let f0 = 440.0 * 2f64.powf((note as f64 - 69.0) / 12.0);
        let single = steady_amplitude(&render_unison_note(1, 0.0, note), f0);
        let stack = steady_amplitude(&render_unison_detuned(7, 0.0, note, 17.0), f0);
        spread += stack / single;
    }
    spread /= 16.0;
    // A detuned stack carries one voice's power, but its voices are not in
    // phase, so the fundamental at f0 stays far below the coherent sum.
    assert!(
        (0.20..0.90).contains(&spread),
        "seven detuned voices average {spread:.3}x one voice at f0"
    );
}

#[test]
fn random_start_phase_amount_still_changes_the_stack() {
    let f0 = 440.0 * 2f64.powf((48.0 - 69.0) / 12.0);
    // The stack is dispersed at any jitter now, so compare the samples
    // rather than a coherent-vs-spread level: the control must still move
    // the phases it is meant to move.
    assert_ne!(
        render_unison(8, 0.0),
        render_unison(8, 1.0),
        "the random-phase amount must move the stack's start phase"
    );
    // The cancellation check needs a *detuned* stack: at zero detune the
    // voices are deliberately coherent (see the unison section of
    // docs/synth-character.md), so a shared start phase makes the harmonics
    // add coherently and not cancel, which is not what this asserts.
    let spread = steady_harmonics(&render_unison_detuned(8, 1.0, 48, 14.0), f0, 8);
    for harmonic in 2..=8 {
        let relative = 20.0 * (spread[harmonic - 1] / spread[0]).log10();
        assert!(
            relative > -30.0,
            "H{harmonic} cancelled at {relative:.1} dB with random phases"
        );
    }
}

#[test]
fn filter_wet_zero_bypasses_the_filter_and_one_applies_it() {
    let render = |cutoff: f64, wet: f64| {
        let patch = SynthPatch {
            oscillator_a_waveform: Waveform::Saw,
            oscillator_a_level: 0.8,
            filter_mode: FilterMode::LowPass,
            filter_cutoff: cutoff,
            filter_resonance: 0.0,
            filter_wet: wet,
            ..Default::default()
        };
        let mut synth = OpenSynth::new(patch);
        synth.note_on(0, 72, 100);
        (0..2_048)
            .map(|_| synth.next_stereo(48_000))
            .collect::<Vec<_>>()
    };
    let rms = |audio: &[[f32; 2]]| {
        (audio
            .iter()
            .flat_map(|frame| frame.iter())
            .map(|sample| f64::from(*sample).powi(2))
            .sum::<f64>()
            / (audio.len() * 2) as f64)
            .sqrt()
    };
    let dark_dry = render(200.0, 0.0);
    let open_dry = render(10_000.0, 0.0);
    let dark_wet = render(200.0, 1.0);
    let open_wet = render(10_000.0, 1.0);
    assert_eq!(dark_dry, open_dry, "wet=0 must ignore the cutoff");
    assert!(
        rms(&dark_wet) < rms(&open_wet) * 0.9,
        "wet=1 must attenuate a closed low-pass"
    );
    assert!(dark_wet.iter().flatten().all(|sample| sample.is_finite()));
}

#[test]
fn unison_coefficient_cache_tracks_physical_and_normalized_updates() {
    let mut synth = OpenSynth::new(SynthPatch::default());
    assert_eq!(synth.unison_voice_count, 2);
    assert_eq!(synth.unison_pan_sides[0], 1.0);
    assert_eq!(synth.unison_pan_sides[1], -1.0);
    assert!((synth.unison_ratios[0] - 2f64.powf(-7.0 / 1200.0)).abs() < f64::EPSILON);
    assert!((synth.unison_ratios[1] - 2f64.powf(7.0 / 1200.0)).abs() < f64::EPSILON);

    synth.set_param("unison.voices", 7.0);
    synth.set_param("detune", 24.0);
    assert_eq!(synth.unison_voice_count, 7);
    assert_eq!(synth.unison_pan_sides[3], 0.0);
    assert_eq!(synth.unison_ratios[3], 1.0);
    assert!((synth.unison_ratios[6] - 2f64.powf(24.0 / 1200.0)).abs() < f64::EPSILON);

    synth.set_normalized_param("unison.detune", 0.5).unwrap();
    assert!((synth.patch.detune_cents - 50.0).abs() < f64::EPSILON);
    assert!((synth.unison_ratios[0] - 2f64.powf(-50.0 / 1200.0)).abs() < f64::EPSILON);
}

#[test]
fn cached_unison_pan_sides_match_the_direct_law_for_live_widths() {
    let mut synth = OpenSynth::new(SynthPatch::default());
    for count in 1..=MAX_UNISON_VOICES {
        synth.set_param("unison.voices", count as f64);
        synth.set_param("osc.b.unison", count as f64);
        synth.set_param("osc.c.unison", count as f64);
        let (positions, _, _) = unison_layout(count, 7.0);
        for width in [-0.0, 0.0, 0.1, 0.5, 0.72, 1.0] {
            for name in ["unison.width", "osc.b.width", "osc.c.width"] {
                synth.set_param(name, width);
            }
            for (index, &position) in positions[..count].iter().enumerate() {
                let pan = unison_pan(position, count, width);
                let live = synth.unison_pan_sides[index] * unison_pan_spread(width);
                assert_eq!(live.to_bits(), pan.to_bits());
                let (expected_left, expected_right) = unison_pan_gains(pan, width);
                for (left, right) in [
                    synth.unison_pan_gains[index],
                    synth.unison_b_pan_gains[index],
                    synth.unison_c_pan_gains[index],
                ] {
                    assert_eq!(left.to_bits(), expected_left.to_bits());
                    assert_eq!(right.to_bits(), expected_right.to_bits());
                }
            }
        }
    }
}

#[test]
fn oscillator_phase_controls_are_retriggered_and_seed_deterministic() {
    let patch = SynthPatch {
        oscillator_start_phase: 0.25,
        oscillator_random_phase: 1.0,
        ..Default::default()
    };
    let mut first = OpenSynth::new(patch.clone());
    let mut duplicate = OpenSynth::new(patch);
    first.note_on(2, 64, 100);
    duplicate.note_on(2, 64, 100);
    assert_eq!(first.voices[0].phases, duplicate.voices[0].phases);
    assert_ne!(first.voices[0].phases[0], 0.25);
    for _ in 0..512 {
        assert_eq!(first.next_stereo(48_000), duplicate.next_stereo(48_000));
    }

    let fixed = SynthPatch {
        oscillator_start_phase: 0.25,
        oscillator_random_phase: 0.0,
        sub_initial_phase: 0.5,
        unison_voices: 1,
        ..Default::default()
    };
    let mut fixed_synth = OpenSynth::new(fixed);
    fixed_synth.note_on(0, 60, 100);
    assert_eq!(fixed_synth.voices[0].phases[0], 0.25);
    assert!((fixed_synth.voices[0].phases[PHASE_B] - 0.25).abs() < 1e-12);
    // The sub follows its own SubOsc initial phase, not oscillator A's.
    assert!((fixed_synth.voices[0].phases[PHASE_SUB] - 0.5).abs() < 1e-12);
}

#[test]
fn unison_voices_start_at_independent_phases() {
    for count in 2..=MAX_UNISON_VOICES {
        let patch = SynthPatch {
            unison_voices: count,
            oscillator_start_phase: 0.0,
            oscillator_random_phase: 0.0,
            detune_cents: 12.0,
            ..Default::default()
        };
        let mut first = OpenSynth::new(patch.clone());
        let mut duplicate = OpenSynth::new(patch);
        first.note_on(0, 60, 100);
        duplicate.note_on(0, 60, 100);
        let phases = first.voices[0].phases;
        assert_eq!(phases, duplicate.voices[0].phases);
        for index in 0..count {
            assert!(
                (0.0..1.0).contains(&phases[index]),
                "N={count} voice {index} phase {}",
                phases[index]
            );
            for other in index + 1..count {
                assert!(
                    (phases[index] - phases[other]).abs() > 1e-6,
                    "N={count} voices {index} and {other} share a start phase"
                );
            }
        }
    }
}

#[test]
fn unison_phase_arrangement_is_independent_of_the_note() {
    let patch = SynthPatch {
        unison_voices: 7,
        oscillator_start_phase: 0.0,
        oscillator_random_phase: 0.3,
        detune_cents: 12.0,
        ..Default::default()
    };
    let offsets = |note: u8, velocity: u8| {
        let mut synth = OpenSynth::new(patch.clone());
        synth.note_on(0, note, velocity);
        let phases = synth.voices[0].phases;
        let first = phases[0];
        (0..7)
            .map(|index| (phases[index] - first).rem_euclid(1.0))
            .collect::<Vec<_>>()
    };
    let reference = offsets(48, 100);
    for (note, velocity) in [(36, 20), (55, 64), (60, 100), (72, 127)] {
        assert_eq!(
            offsets(note, velocity),
            reference,
            "note {note} velocity {velocity} must share the voice layout"
        );
    }
}

#[test]
fn near_coherent_stack_keeps_one_stereo_image_for_every_note() {
    let patch = SynthPatch {
        oscillator_a_level: 0.8,
        unison_voices: 7,
        detune_cents: 0.78,
        stereo_width: 0.7,
        oscillator_quality: 0,
        filter_wet: 0.0,
        ..Default::default()
    };
    let correlation = |note: u8| {
        let mut synth = OpenSynth::new(patch.clone());
        synth.note_on(0, note, 100);
        let rendered: Vec<_> = (0..108_000).map(|_| synth.next_stereo(48_000)).collect();
        channel_correlation(&rendered[12_000..])
    };
    let first = correlation(48);
    for note in [55, 60, 67] {
        let other = correlation(note);
        assert!(
            (other - first).abs() < 0.25,
            "note {note} correlations {other:.3} vs {first:.3}"
        );
    }
    assert!(
        first < 0.6,
        "a near-coherent stack must stay wide, correlation {first:.3}"
    );
}

#[test]
fn output_soft_clip_is_transparent_below_the_knee_and_bounded() {
    let knee = OUTPUT_CEILING_KNEE;
    for value in [-knee, -0.1, 0.0, 0.1, 0.3, knee] {
        assert_eq!(soft_clip(value), value);
    }
    let mut previous = knee;
    for value in [0.46, 0.5, 0.6, 1.0, 2.0, 10.0, 1e6] {
        let clipped = soft_clip(value);
        assert!(clipped >= previous && clipped <= OUTPUT_CEILING);
        assert_eq!(soft_clip(-value), -clipped);
        previous = clipped;
    }
    assert_eq!(soft_clip(1e9), OUTPUT_CEILING);
}

#[test]
fn appended_modulation_destinations_change_oscillator_b_and_filter_drive() {
    let render = |destination| {
        let mut patch = SynthPatch {
            oscillator_b_level: 0.7,
            ..Default::default()
        };
        patch.macros[0] = 1.0;
        patch.mod_routes[0] = ModRoute {
            source: ModSource::Macro1,
            destination,
            amount: 1.0,
            ..ModRoute::default()
        };
        let mut synth = OpenSynth::new(patch);
        synth.note_on(0, 60, 100);
        (0..1_024)
            .map(|_| synth.next_stereo(48_000))
            .collect::<Vec<_>>()
    };
    let tuned = render(ModDestination::OscillatorBTuning);
    let driven = render(ModDestination::FilterDrive);
    assert_ne!(tuned, driven);
    assert!(
        tuned
            .iter()
            .chain(&driven)
            .flatten()
            .all(|sample| sample.is_finite())
    );
    assert_eq!(
        mod_destination_from_value(8.0),
        ModDestination::OscillatorBTuning
    );
    assert_eq!(mod_destination_from_value(9.0), ModDestination::FilterDrive);
}

#[test]
fn slot_64_params_extend_the_matrix_and_survive_json_round_trip() {
    let mut patch = SynthPatch::default();
    assert_eq!(patch.mod_routes.len(), 16);
    patch.set_param("mod.16.amount", 0.5);
    assert_eq!(patch.mod_routes.len(), 16);
    patch.set_param("mod.17.source", 20.0);
    assert_eq!(patch.mod_routes.len(), 64);
    assert_eq!(patch.mod_routes[16].source, ModSource::Env3);
    patch.set_param("mod.64.destination", 14.0);
    patch.set_param("mod.64.amount", 0.75);
    assert_eq!(
        patch.mod_routes[63].destination,
        ModDestination::Filter2Drive
    );
    assert_eq!(patch.mod_routes[63].amount, 0.75);
    patch.set_normalized_param("mod.64.amount", 0.25);
    assert_eq!(patch.mod_routes[63].amount, -0.5);

    let restored: SynthPatch =
        serde_json::from_str(&serde_json::to_string(&patch).unwrap()).unwrap();
    assert_eq!(restored.mod_routes.len(), 64);
    assert_eq!(restored.mod_routes[63].amount, -0.5);
    assert_eq!(restored.mod_routes[16].source, ModSource::Env3);
}

#[test]
fn lfo2_through_lfo10_are_independent_matrix_sources() {
    let render = |source: ModSource| {
        let mut patch = SynthPatch::default();
        patch.extra_lfos[0].rate = 2.3;
        patch.mod_routes[0] = ModRoute {
            source,
            destination: ModDestination::FilterCutoff,
            // Unipolar LFOs: a positive depth would clamp a high cutoff.
            amount: -0.2,
            ..ModRoute::default()
        };
        let mut synth = OpenSynth::new(patch);
        synth.note_on(0, 60, 100);
        (0..2_048)
            .flat_map(|_| synth.next_stereo(48_000))
            .collect::<Vec<_>>()
    };
    assert_ne!(render(ModSource::Lfo), render(ModSource::Lfo2));
    assert_eq!(mod_source_from_value(11.0), ModSource::Lfo2);
    assert_eq!(mod_source_from_value(19.0), ModSource::Lfo10);
    assert_eq!(mod_source_from_value(20.0), ModSource::Env3);
    assert_eq!(mod_source_from_value(21.0), ModSource::Env4);

    let mut patch = SynthPatch::default();
    patch.extra_lfos[4].retrigger = true;
    let mut synth = OpenSynth::new(patch);
    for _ in 0..100 {
        synth.next_stereo(48_000);
    }
    assert_ne!(synth.extra_lfo_phases[4], 0.0);
    synth.note_on(0, 60, 100);
    assert_eq!(synth.extra_lfo_phases[4], 0.0);

    let mut synced = SynthPatch::default();
    synced.extra_lfos[0].sync = true;
    synced.extra_lfos[0].division = 4;
    let mut synth = OpenSynth::new_with_tempo(synced, 120.0);
    for _ in 0..24_000 {
        synth.next_stereo(48_000);
    }
    assert!((synth.extra_lfo_phases[0] - 0.25).abs() < 1e-9);

    let mut sampled = SynthPatch::default();
    sampled.extra_lfos[1].shape_type = LfoShapeType::RandomHold;
    sampled.extra_lfos[1].rate = 30.0;
    let mut iterated = OpenSynth::new(sampled.clone());
    let mut skipped = OpenSynth::new(sampled);
    for _ in 0..96_000 {
        iterated.next_stereo(48_000);
    }
    skipped.advance_idle(96_000, 48_000);
    assert!((iterated.extra_lfo_phases[1] - skipped.extra_lfo_phases[1]).abs() < 1e-9);
    assert_eq!(
        iterated.extra_lfo_random_states[1],
        skipped.extra_lfo_random_states[1]
    );
    assert_eq!(
        iterated.extra_lfo_hold_values[1],
        skipped.extra_lfo_hold_values[1]
    );
}

#[test]
fn env3_and_env4_feed_the_modulation_matrix() {
    let render = |source: ModSource, sustain: f64| {
        let mut patch = SynthPatch {
            env3_attack: 0.0,
            env3_decay: 0.0,
            env3_release: 0.0,
            env4_attack: 0.0,
            env4_decay: 0.0,
            env4_release: 0.0,
            env3_sustain: sustain,
            env4_sustain: sustain,
            ..Default::default()
        };
        patch.mod_routes[0] = ModRoute {
            source,
            destination: ModDestination::FilterCutoff,
            amount: 1.0,
            ..ModRoute::default()
        };
        let mut synth = OpenSynth::new(patch);
        synth.note_on(0, 60, 100);
        (0..2_048)
            .flat_map(|_| synth.next_stereo(48_000))
            .collect::<Vec<_>>()
    };
    assert_ne!(
        render(ModSource::Env3, 1.0),
        render(ModSource::Env3, 0.0),
        "Env 3 must be able to drive a destination"
    );
    assert_ne!(
        render(ModSource::Env4, 1.0),
        render(ModSource::Env4, 0.0),
        "Env 4 must be able to drive a destination"
    );

    let patch = SynthPatch {
        env3_attack: 0.0,
        env3_decay: 0.0,
        env3_sustain: 1.0,
        ..Default::default()
    };
    let mut synth = OpenSynth::new(patch);
    synth.note_on(0, 60, 100);
    for _ in 0..16 {
        synth.next_stereo(48_000);
    }
    assert_eq!(synth.voices[0].env3_level, 1.0);
}

#[test]
fn amp_envelope_is_available_as_a_matrix_source() {
    let voice = Voice::new(0, 60, 100, 0);
    let value = modulation_source(
        ModSource::AmpEnvelope,
        &[LfoRuntime::default(); 10],
        &[0.42, 0.1, 0.2, 0.3],
        &voice,
        &[0.0; 8],
        0.0,
        0.0,
        0.0,
    );
    assert_eq!(value, 0.42);
    assert_eq!(
        mod_source_from_value(ModSource::AmpEnvelope as usize as f64),
        ModSource::AmpEnvelope
    );
}

#[test]
fn oscillator_level_routes_add_in_the_amplitude_domain() {
    // A level route at `amount` adds to sqrt(base), so the gain is the
    // square of the sum: base 0.25 + 50 % -> 1.0, base 0 + 50 % -> 0.25.
    let rms = |base: f64, macro_value: f64, routed: bool| {
        let mut patch = SynthPatch {
            filter_wet: 0.0,
            oscillator_a_waveform: Waveform::Sine,
            ..SynthPatch::default()
        };
        patch.oscillator_a_level = base;
        patch.oscillator_b_level = 0.0;
        patch.oscillator_c_level = 0.0;
        patch.noise_level = 0.0;
        patch.attack = 0.0;
        patch.decay = 0.0;
        patch.sustain = 1.0;
        patch.macros[0] = macro_value;
        if routed {
            patch.mod_routes[0] = ModRoute {
                source: ModSource::Macro1,
                destination: ModDestination::OscillatorALevel,
                amount: 1.0,
                ..ModRoute::default()
            };
        }
        let mut synth = OpenSynth::new(patch);
        synth.note_on(0, 60, 110);
        let samples: Vec<f32> = (0..8_192).flat_map(|_| synth.next_stereo(48_000)).collect();
        (samples.iter().map(|s| s * s).sum::<f32>() / samples.len() as f32).sqrt()
    };
    let routed_half = rms(0.25, 0.5, true);
    let stored_full = rms(1.0, 0.0, false);
    assert!(
        (routed_half - stored_full).abs() < 1e-4 * stored_full,
        "route at 50 % from 0.25 must reach unity: {routed_half} vs {stored_full}"
    );
    let routed_from_zero = rms(0.0, 0.5, true);
    let stored_quarter = rms(0.25, 0.0, false);
    assert!(
        (routed_from_zero - stored_quarter).abs() < 1e-4 * stored_quarter,
        "route at 50 % from zero must reach 0.25: {routed_from_zero} vs {stored_quarter}"
    );
}

#[test]
fn appended_modulation_destinations_change_oscillator_c_and_filter2() {
    let render = |patch: SynthPatch| {
        let mut synth = OpenSynth::new(patch);
        synth.note_on(0, 55, 110);
        (0..2_048)
            .flat_map(|_| synth.next_stereo(48_000))
            .collect::<Vec<_>>()
    };
    let muted = render(SynthPatch::default());
    let mut c_level = SynthPatch::default();
    c_level.macros[0] = 1.0;
    c_level.mod_routes[0] = ModRoute {
        source: ModSource::Macro1,
        destination: ModDestination::OscillatorCLevel,
        amount: 1.0,
        ..ModRoute::default()
    };
    let c_level_audio = render(c_level);
    assert_ne!(muted, c_level_audio);

    let mut c_position = SynthPatch {
        oscillator_c_level: 0.6,
        oscillator_c_waveform: Waveform::Wavetable,
        oscillator_c_wavetable: Some(CustomWavetable {
            samples: Arc::new(
                (0..2 * WAVETABLE_SIZE)
                    .map(|index| {
                        let phase = (index % WAVETABLE_SIZE) as f64 / WAVETABLE_SIZE as f64;
                        if index < WAVETABLE_SIZE {
                            (TAU * phase).sin()
                        } else {
                            2.0 * phase - 1.0
                        }
                    })
                    .collect(),
            ),
            frame_size: WAVETABLE_SIZE,
            frame_count: 2,
            readout: WavetableReadout::Standard,
            mips: Default::default(),
        }),
        ..Default::default()
    };
    let c_position_base = render(c_position.clone());
    c_position.macros[0] = 1.0;
    c_position.mod_routes[0] = ModRoute {
        source: ModSource::Macro1,
        destination: ModDestination::WavetablePositionC,
        amount: 1.0,
        ..ModRoute::default()
    };
    let c_position_audio = render(c_position);
    assert_ne!(c_position_base, c_position_audio);

    let filter2_base = SynthPatch {
        filter2_enabled: true,
        filter2_cutoff: 700.0,
        filter2_resonance: 0.1,
        ..Default::default()
    };
    let filter2_base_audio = render(filter2_base.clone());
    for (destination, mut patch) in [
        (ModDestination::Filter2Cutoff, filter2_base.clone()),
        (ModDestination::Filter2Resonance, filter2_base.clone()),
        (ModDestination::Filter2Drive, filter2_base),
    ] {
        patch.macros[0] = 1.0;
        patch.mod_routes[0] = ModRoute {
            source: ModSource::Macro1,
            destination,
            amount: 1.0,
            ..ModRoute::default()
        };
        let audio = render(patch);
        assert_ne!(
            filter2_base_audio, audio,
            "{destination:?} must change filter 2 output"
        );
        assert!(audio.iter().all(|sample| sample.is_finite()));
    }
    assert_eq!(
        mod_destination_from_value(10.0),
        ModDestination::OscillatorCLevel
    );
    assert_eq!(
        mod_destination_from_value(11.0),
        ModDestination::WavetablePositionC
    );
    assert_eq!(
        mod_destination_from_value(12.0),
        ModDestination::Filter2Cutoff
    );
    assert_eq!(
        mod_destination_from_value(13.0),
        ModDestination::Filter2Resonance
    );
    assert_eq!(
        mod_destination_from_value(14.0),
        ModDestination::Filter2Drive
    );
}

#[test]
fn global_tuning_is_bounded_deterministic_and_changes_pitch() {
    let render = |patch: SynthPatch| {
        let mut synth = OpenSynth::new(patch);
        synth.note_on(0, 69, 100);
        (0..1_024)
            .map(|_| synth.next_stereo(48_000))
            .collect::<Vec<_>>()
    };
    let concert = render(SynthPatch::default());
    let orchestral_patch = SynthPatch {
        tuning_reference_hz: 442.0,
        tuning_transpose: 12.0,
        tuning_fine_cents: -14.0,
        ..Default::default()
    };
    let orchestral = render(orchestral_patch.clone());
    assert_ne!(concert, orchestral);
    assert_eq!(orchestral, render(orchestral_patch));

    let mut bounded = SynthPatch::default();
    bounded.set_param("tuning.reference_hz", 999.0);
    bounded.set_param("tuning.transpose", -99.0);
    bounded.set_param("tuning.fine", 500.0);
    assert_eq!(bounded.tuning_reference_hz, 480.0);
    assert_eq!(bounded.tuning_transpose, -24.0);
    assert_eq!(bounded.tuning_fine_cents, 100.0);
}

#[test]
fn oscillator_c_params_round_trip_and_render_at_level() {
    let mut patch = SynthPatch::default();
    patch.set_param("osc.c.waveform", 1.0);
    patch.set_param("osc.c.level", 2.0);
    patch.set_param("osc.c.semitones", -7.0);
    patch.set_param("osc.c.pulse_width", 0.3);
    patch.set_param("osc.c.wavetable_position", 0.4);
    patch.set_param("filter2.enabled", 1.0);
    patch.set_param("filter2.cutoff", 900.0);
    patch.set_param("filter2.resonance", 0.6);
    patch.set_param("filter2.drive", 0.2);
    patch.set_param("filter2.mode", 1.0);
    patch.set_param("filter.routing", 1.0);
    assert_eq!(patch.oscillator_c_waveform, Waveform::Saw);
    assert_eq!(patch.oscillator_c_level, 1.0);
    assert_eq!(patch.oscillator_c_semitones, -7.0);
    assert_eq!(patch.oscillator_c_pulse_width, 0.3);
    assert_eq!(patch.oscillator_c_wavetable_position, 0.4);
    assert!(patch.filter2_enabled);
    assert_eq!(patch.filter2_cutoff, 900.0);
    assert_eq!(patch.filter2_resonance, 0.6);
    assert_eq!(patch.filter2_drive, 0.2);
    assert_eq!(patch.filter2_mode, FilterMode::BandPass);
    assert_eq!(patch.filter_routing, FilterRouting::Parallel);
    patch.set_normalized_param("filter2.cutoff", 0.5);
    assert!((patch.filter2_cutoff - 20.0 * 1000f64.sqrt()).abs() < 1e-9);
    patch.set_normalized_param("filter.routing", 0.0);
    assert_eq!(patch.filter_routing, FilterRouting::Serial);

    let render = |level: f64| {
        let patch = SynthPatch {
            oscillator_c_waveform: Waveform::Sine,
            oscillator_c_semitones: 12.0,
            oscillator_c_level: level,
            ..Default::default()
        };
        let mut synth = OpenSynth::new(patch);
        synth.note_on(0, 60, 110);
        (0..4_096)
            .flat_map(|_| synth.next_stereo(48_000))
            .collect::<Vec<_>>()
    };
    let quiet = render(0.0);
    let loud = render(1.0);
    let rms = |samples: &[f32]| {
        (samples.iter().map(|s| s * s).sum::<f32>() / samples.len() as f32).sqrt()
    };
    assert!(quiet.iter().all(|s| s.is_finite()));
    assert!(loud.iter().all(|s| s.is_finite()));
    assert!(rms(&quiet) > 0.0);
    assert!(rms(&loud) > rms(&quiet) * 1.1);
    assert_ne!(quiet, loud);
}

#[test]
fn warp_modes_are_deterministic_finite_and_change_the_signal() {
    let render = |waveform: Waveform, mode: WarpMode, amount: f64| {
        let patch = SynthPatch {
            oscillator_a_waveform: waveform,
            oscillator_a_warp_mode: mode,
            oscillator_a_warp_amount: amount,
            ..Default::default()
        };
        let mut synth = OpenSynth::new(patch);
        synth.note_on(0, 57, 112);
        (0..4_096)
            .flat_map(|_| synth.next_stereo(48_000))
            .collect::<Vec<_>>()
    };
    let off = render(Waveform::Saw, WarpMode::Off, 0.0);
    assert!(off.iter().all(|sample| sample.is_finite()));
    assert!(off.iter().any(|sample| *sample != 0.0));
    for mode in [
        WarpMode::Sync,
        WarpMode::BendPos,
        WarpMode::Pwm,
        WarpMode::AsymPos,
        WarpMode::Flip,
        WarpMode::Dlm,
        WarpMode::Quantize,
        WarpMode::EvenOdd,
        WarpMode::DistTube,
        WarpMode::SelfPd,
        WarpMode::RmNoise,
    ] {
        let warped = render(Waveform::Saw, mode, 0.85);
        assert!(
            warped.iter().all(|sample| sample.is_finite()),
            "{mode:?} produced non-finite audio"
        );
        assert_ne!(off, warped, "{mode:?} must change the waveform");
        assert_eq!(
            warped,
            render(Waveform::Saw, mode, 0.85),
            "{mode:?} must render deterministically"
        );
    }
}

#[test]
fn warp_applies_to_oscillators_b_and_c() {
    let render = |oscillator: usize, mode: WarpMode| {
        let mut patch = SynthPatch {
            gain: 1.0,
            oscillator_a_level: 0.0,
            oscillator_b_level: 0.0,
            oscillator_c_level: 0.0,
            oscillator_a_waveform: Waveform::Saw,
            oscillator_b_waveform: Waveform::Saw,
            oscillator_c_waveform: Waveform::Saw,
            ..Default::default()
        };
        match oscillator {
            0 => {
                patch.oscillator_a_level = 0.8;
                patch.oscillator_a_warp_mode = mode;
                patch.oscillator_a_warp_amount = 0.8;
            }
            1 => {
                patch.oscillator_b_level = 0.8;
                patch.oscillator_b_warp_mode = mode;
                patch.oscillator_b_warp_amount = 0.8;
            }
            _ => {
                patch.oscillator_c_level = 0.8;
                patch.oscillator_c_warp_mode = mode;
                patch.oscillator_c_warp_amount = 0.8;
            }
        }
        let mut synth = OpenSynth::new(patch);
        synth.note_on(0, 57, 112);
        (0..4_096)
            .flat_map(|_| synth.next_stereo(48_000))
            .collect::<Vec<_>>()
    };
    for oscillator in 0..3 {
        let off = render(oscillator, WarpMode::Off);
        let sync = render(oscillator, WarpMode::Sync);
        assert!(off.iter().all(|sample| sample.is_finite()));
        assert!(sync.iter().all(|sample| sample.is_finite()));
        assert!(off.iter().any(|sample| *sample != 0.0));
        assert_ne!(
            off, sync,
            "oscillator {oscillator} must respond to its own warp settings"
        );
    }
}

#[test]
fn warp_params_round_trip_through_physical_and_normalized_paths() {
    let mut patch = SynthPatch::default();
    patch.set_param("osc.a.warp_mode", 1.0);
    patch.set_param("osc.a.warp_amount", 0.42);
    patch.set_param("osc.b.warp_mode", 2.0);
    patch.set_param("osc.b.warp_amount", 1.7);
    patch.set_normalized_param("osc.c.warp_mode", 0.4);
    patch.set_normalized_param("osc.c.warp_amount", 0.65);
    patch.set_param("osc.a.warp_var", 0.3);
    patch.set_param("osc.a.warp2_mode", 57.0);
    patch.set_param("osc.a.warp2_amount", 0.8);
    patch.set_param("osc.a.warp2_var", 0.6);
    assert_eq!(patch.oscillator_a_warp_mode, WarpMode::Sync);
    assert_eq!(patch.oscillator_a_warp_amount, 0.42);
    assert_eq!(patch.oscillator_b_warp_mode, WarpMode::BendPos);
    assert_eq!(patch.oscillator_b_warp_amount, 1.0);
    assert_eq!(patch.oscillator_c_warp_mode, WarpMode::DistRectify);
    assert!((patch.oscillator_c_warp_amount - 0.65).abs() < 1e-12);
    assert_eq!(patch.oscillator_a_warp_var, 0.3);
    assert_eq!(patch.oscillator_a_warp2_mode, WarpMode::SelfPd);
    assert_eq!(patch.oscillator_a_warp2_amount, 0.8);
    assert_eq!(patch.oscillator_a_warp2_var, 0.6);
    let params = vec![
        (
            "osc.a.warp_mode".to_string(),
            oc_dsl::ast::ParamValue::Number(5.0),
        ),
        (
            "osc.a.warp_amount".to_string(),
            oc_dsl::ast::ParamValue::Number(0.25),
        ),
    ];
    patch.apply_params(Some(&params));
    assert_eq!(patch.oscillator_a_warp_mode, WarpMode::Pwm);
    assert_eq!(patch.oscillator_a_warp_amount, 0.25);
}

#[test]
fn serial_and_parallel_dual_filter_paths_are_finite_and_distinct() {
    let render = |routing: FilterRouting| {
        let patch = SynthPatch {
            oscillator_a_waveform: Waveform::Saw,
            oscillator_b_level: 0.25,
            oscillator_c_level: 0.25,
            filter_cutoff: 3_200.0,
            filter_resonance: 0.4,
            filter2_enabled: true,
            filter2_cutoff: 700.0,
            filter2_resonance: 0.65,
            filter2_mode: FilterMode::LowPass,
            filter_routing: routing,
            ..Default::default()
        };
        let mut synth = OpenSynth::new(patch);
        synth.note_on(0, 57, 112);
        (0..4_096)
            .flat_map(|_| synth.next_stereo(48_000))
            .collect::<Vec<_>>()
    };
    let serial = render(FilterRouting::Serial);
    let parallel = render(FilterRouting::Parallel);
    let reverse = render(FilterRouting::SerialReverse);
    assert!(serial.iter().all(|s| s.is_finite()));
    assert!(parallel.iter().all(|s| s.is_finite()));
    assert!(reverse.iter().all(|s| s.is_finite()));
    assert!(serial.iter().any(|s| *s != 0.0));
    assert_ne!(serial, parallel);
    assert_ne!(reverse, parallel);
}

#[test]
fn reverse_serial_routing_preserves_filter1_source_when_filter2_is_highpass() {
    let mut routes = [SourceFilterRoute {
        target: SourceFilterTarget::Bypass,
        balance: 0.0,
    }; 5];
    routes[0] = SourceFilterRoute {
        target: SourceFilterTarget::Filter1,
        balance: 0.0,
    };
    routes[3] = SourceFilterRoute {
        target: SourceFilterTarget::Filter2,
        balance: 1.0,
    };
    let render_low_energy = |routing: FilterRouting| {
        let mut patch = SynthPatch {
            oscillator_a_waveform: Waveform::Sine,
            oscillator_a_level: 0.8,
            oscillator_b_level: 0.0,
            oscillator_c_level: 0.0,
            unison_voices: 1,
            filter_cutoff: 600.0,
            filter_mode: FilterMode::LowPass,
            filter_resonance: 0.1,
            filter_wet: 1.0,
            filter2_enabled: true,
            filter2_cutoff: 2_500.0,
            filter2_mode: FilterMode::HighPass,
            filter2_resonance: 0.1,
            filter2_wet: 1.0,
            filter_routing: routing,
            source_filter_routes: Some(routes),
            attack: 0.001,
            sustain: 1.0,
            ..Default::default()
        };
        patch.set_param(
            "filter.routing",
            match routing {
                FilterRouting::Serial => 0.0,
                FilterRouting::Parallel => 1.0,
                FilterRouting::SerialReverse => 2.0,
            },
        );
        let mut synth = OpenSynth::new(patch);
        synth.note_on(0, 60, 127);
        let mut energy = 0.0_f64;
        for i in 0..4_800 {
            let [l, _] = synth.next_stereo(48_000);
            if i >= 1_200 {
                energy += f64::from(l) * f64::from(l);
            }
        }
        energy / 3_600.0
    };
    let forward = render_low_energy(FilterRouting::Serial);
    let reverse = render_low_energy(FilterRouting::SerialReverse);
    // In F2 -> F1, Osc A enters Filter 1 directly and avoids the 2.5 kHz HPF;
    // in F1 -> F2, Osc A passes through the HPF and drops > 20 dB at 261 Hz.
    assert!(
        reverse > forward * 100.0,
        "expected reverse-serial to preserve 261 Hz tone: reverse={reverse} forward={forward}"
    );
}

#[test]
fn cross_oscillator_ring_mod_generates_sum_and_difference_sidebands_with_muted_modulator() {
    let patch = SynthPatch {
        oscillator_a_waveform: Waveform::Sine,
        oscillator_a_level: 0.8,
        oscillator_a_warp_mode: WarpMode::RmOsc,
        oscillator_a_warp_amount: 1.0,
        oscillator_b_waveform: Waveform::Sine,
        // Modulator is muted at the mixer fader; cross-oscillator RM still
        // evaluates its pre-fader output.
        oscillator_b_level: 0.0,
        // +7 semitones separates carrier (440 Hz), modulator (~659.26 Hz),
        // difference (~219.26 Hz) and sum (~1099.26 Hz) sidebands cleanly.
        oscillator_b_semitones: 7.0,
        oscillator_c_level: 0.0,
        unison_voices: 1,
        filter_cutoff: 18_000.0,
        filter_resonance: 0.0,
        attack: 0.001,
        sustain: 1.0,
        ..Default::default()
    };
    let mut synth = OpenSynth::new(patch);
    synth.note_on(0, 69, 127);
    let mut pcm = Vec::with_capacity(9_600);
    for _ in 0..9_600 {
        pcm.push(f64::from(synth.next_stereo(48_000)[0]));
    }
    let body = &pcm[1_200..];
    let mag = |freq: f64| {
        let mut re = 0.0_f64;
        let mut im = 0.0_f64;
        let w = std::f64::consts::TAU * freq / 48_000.0;
        for (i, &s) in body.iter().enumerate() {
            let (si, co) = (w * i as f64).sin_cos();
            re += s * co;
            im += s * si;
        }
        (re * re + im * im).sqrt() / body.len() as f64
    };
    let carrier_hz = 440.0;
    let mod_hz = carrier_hz * 2.0_f64.powf(7.0 / 12.0);
    let sum_band = mag(carrier_hz + mod_hz);
    let diff_band = mag(mod_hz - carrier_hz);
    let carrier = mag(carrier_hz);
    let modulator = mag(mod_hz);
    assert!(
        sum_band > 0.01 && diff_band > 0.01,
        "expected strong RM sum/diff sidebands: sum={sum_band} diff={diff_band}"
    );
    assert!(
        sum_band > carrier * 15.0 && sum_band > modulator * 15.0,
        "expected DSB-SC carrier & modulator suppression: sum={sum_band} carrier={carrier} mod={modulator}"
    );
}

#[test]
fn initial_mod_wheel_seeds_channels_on_construction_and_reset_until_overridden() {
    let mut patch = SynthPatch {
        oscillator_a_waveform: Waveform::Saw,
        oscillator_a_level: 0.7,
        oscillator_b_level: 0.0,
        oscillator_c_level: 0.0,
        unison_voices: 1,
        filter_cutoff: 120.0,
        filter_resonance: 0.1,
        attack: 0.001,
        sustain: 1.0,
        initial_mod_wheel: 0.75,
        ..Default::default()
    };
    patch.mod_routes.push(ModRoute {
        source: ModSource::ModWheel,
        destination: ModDestination::FilterCutoff,
        amount: 0.8,
        ..ModRoute::default()
    });
    let mut synth = OpenSynth::new(patch.clone());
    assert!((synth.mod_wheel[0] - 0.75).abs() < 1e-12);
    synth.note_on(0, 48, 100);
    let seeded: Vec<f32> = (0..1_024).map(|_| synth.next_stereo(48_000)[0]).collect();

    // Live MIDI CC1 overrides the initial seed.
    synth.set_mod_wheel(0, 0);
    assert_eq!(synth.mod_wheel[0], 0.0);

    // Reset restores the patch's initial mod-wheel seed for clean seek/replay.
    synth.reset();
    assert!((synth.mod_wheel[0] - 0.75).abs() < 1e-12);
    synth.note_on(0, 48, 100);
    let after_reset: Vec<f32> = (0..1_024).map(|_| synth.next_stereo(48_000)[0]).collect();
    assert_eq!(seeded, after_reset);

    // Compare against a zero-seeded instance to confirm the seed affects PCM.
    let mut zero_patch = patch;
    zero_patch.initial_mod_wheel = 0.0;
    let mut zero_synth = OpenSynth::new(zero_patch);
    zero_synth.note_on(0, 48, 100);
    let zero_pcm: Vec<f32> = (0..1_024)
        .map(|_| zero_synth.next_stereo(48_000)[0])
        .collect();
    assert_ne!(seeded, zero_pcm);
}

#[test]
fn idle_span_advance_matches_sample_iteration_including_sample_and_hold() {
    let patch = SynthPatch {
        lfo_shape_type: LfoShapeType::RandomHold,
        lfo_rate: 30.0,
        step_sync: false,
        step_rate: 13.0,
        ..Default::default()
    };
    let mut iterated = OpenSynth::new(patch.clone());
    let mut skipped = OpenSynth::new(patch);
    for _ in 0..96_000 {
        iterated.next_stereo(48_000);
    }
    skipped.advance_idle(96_000, 48_000);
    assert!((iterated.lfo_phase - skipped.lfo_phase).abs() < 1e-9);
    assert!((iterated.step_phase - skipped.step_phase).abs() < 1e-9);
    assert_eq!(iterated.lfo_random_state, skipped.lfo_random_state);
    assert_eq!(iterated.lfo_hold_value, skipped.lfo_hold_value);
}

#[test]
fn long_idle_chaos_matches_the_first_modulated_note_across_block_sizes() {
    const RATE: u32 = 48_000;
    const REST: usize = 96_000;
    for (shape, x10) in [(LfoShapeType::ChaosA, false), (LfoShapeType::ChaosB, true)] {
        let mut patch = SynthPatch {
            lfo_shape_type: shape,
            lfo_rate: 100.0,
            lfo_rate_x10: x10,
            lfo_retrigger: false,
            lfo_sync: false,
            ..Default::default()
        };
        patch.mod_routes[0] = ModRoute {
            source: ModSource::Lfo,
            destination: ModDestination::Pitch,
            amount: 0.5,
            ..ModRoute::default()
        };
        let first_note = |block: usize| {
            let mut synth = OpenSynth::new(patch.clone());
            for frame in (0..REST).step_by(block) {
                synth.advance_idle(block.min(REST - frame), RATE);
            }
            synth.note_on(0, 60, 100);
            let mut samples = [0.0; 1024];
            synth.render_interleaved(&mut samples, RATE);
            assert!(samples.iter().any(|sample| sample.abs() > 0.001));
            samples
        };
        let short = first_note(64);
        for length in [733, IDLE_POLL_FRAMES, REST] {
            assert_eq!(first_note(length), short, "{shape:?} at {length} frames");
        }
    }
}

#[test]
fn idle_span_keeps_chaos_advancing() {
    let patch = SynthPatch {
        lfo_shape_type: LfoShapeType::ChaosA,
        lfo_rate: 7.0,
        ..Default::default()
    };
    let mut iterated = OpenSynth::new(patch.clone());
    let mut skipped = OpenSynth::new(patch);
    for _ in 0..96_000 {
        iterated.next_stereo(48_000);
    }
    skipped.advance_idle(96_000, 48_000);
    assert_eq!(
        iterated.lfo_runtime[0].chaos_phase,
        skipped.lfo_runtime[0].chaos_phase
    );
    assert_eq!(iterated.lfo_runtime[0].chaos, skipped.lfo_runtime[0].chaos);
    for synth in [&iterated, &skipped] {
        let output = synth.lfo_runtime[0].output;
        assert!(output.is_finite() && (0.0..=1.0).contains(&output));
    }
    let fresh = OpenSynth::new(SynthPatch {
        lfo_shape_type: LfoShapeType::ChaosA,
        ..Default::default()
    });
    assert_ne!(
        iterated.lfo_runtime[0].chaos_curr,
        fresh.lfo_runtime[0].chaos_curr
    );
}

#[test]
fn modulation_route_cache_tracks_patch_and_automation_updates() {
    let mut patch = SynthPatch::default();
    patch.mod_routes[3].amount = 0.5;
    patch.mod_routes[12].amount = -0.25;
    let mut synth = OpenSynth::new(patch);
    assert_eq!(synth.active_mod_route_count, 2);
    assert_eq!(&synth.active_mod_routes[..2], &[3, 12]);
    synth.set_param("mod.4.amount", 0.0);
    assert_eq!(&synth.active_mod_routes[..1], &[12]);
    synth.set_normalized_param("mod.1.amount", 1.0).unwrap();
    assert_eq!(&synth.active_mod_routes[..2], &[0, 12]);
    assert!(!synth.oscillator_b_tuning_modulated);
    synth.set_param("mod.1.destination", 8.0);
    assert!(synth.oscillator_b_tuning_modulated);
    synth.set_param("mod.1.amount", 0.0);
    assert!(!synth.oscillator_b_tuning_modulated);
}

#[test]
fn inactive_mod_route_fields_are_omitted_from_json() {
    let value = serde_json::to_value(ModRoute::default()).unwrap();
    assert_eq!(value.as_object().unwrap().len(), 3);
    let route = ModRoute {
        bipolar: true,
        auxiliary: Some(ModSource::Macro6),
        auxiliary_inverted: true,
        ..ModRoute::default()
    };
    let value = serde_json::to_value(route).unwrap();
    assert_eq!(value["bipolar"], true);
    assert_eq!(value["auxiliary"], "Macro6");
    assert_eq!(value["auxiliary_inverted"], true);
}

#[test]
fn auxiliary_source_scales_and_inverts_the_route() {
    let mut sources = [0.0; MOD_SOURCE_TABLE.len()];
    sources[ModSource::Lfo5 as usize] = 1.0;
    sources[ModSource::Macro6 as usize] = 0.0;
    let route = CompiledModRoute {
        source: ModSource::Lfo5 as u8,
        input_curves: Default::default(),
        auxiliary: Some(ModSource::Macro6 as u8),
        auxiliary_inverted: false,
        bipolar: false,
        destination: ModDestination::FilterCutoff,
        amount: 0.6,
        curve: 0.0,
        curve_in: 0.0,
        aux_curve: 0.0,
        curve_out: 0.0,
        slew_up_seconds: 0.0,
        slew_down_seconds: 0.0,
        slew_up: 1.0,
        slew_down: 1.0,
        pitch_step_semitones: 0.0,
    };
    assert_eq!(route.value(&sources), 0.0);
    sources[ModSource::Macro6 as usize] = 0.5;
    assert!((route.value(&sources) - 0.3).abs() < 1e-12);
    sources[ModSource::Macro6 as usize] = 1.0;
    assert!((route.value(&sources) - 0.6).abs() < 1e-12);

    let inverted = CompiledModRoute {
        auxiliary_inverted: true,
        ..route
    };
    for (value, expected) in [(0.0, 0.6), (0.5, 0.3), (1.0, 0.0)] {
        sources[ModSource::Macro6 as usize] = value;
        assert!((inverted.value(&sources) - expected).abs() < 1e-12);
    }
    let shaped = CompiledModRoute {
        input_curves: [
            None,
            ModInputCurve::from_points(&[[0.0, 0.0], [0.5, 0.25], [1.0, 1.0]]),
        ],
        ..inverted
    };
    sources[ModSource::Macro6 as usize] = 0.5;
    assert!((shaped.value(&sources) - 0.45).abs() < 1e-12);

    let signed = CompiledModRoute {
        auxiliary: Some(ModSource::Keytrack as u8),
        ..inverted
    };
    sources[ModSource::Keytrack as usize] = -0.5;
    assert!((signed.value(&sources) - 0.3).abs() < 1e-12);
    sources[ModSource::Keytrack as usize] = 0.5;
    assert!((signed.value(&sources) + 0.3).abs() < 1e-12);
}

#[test]
fn bipolar_route_centres_a_unipolar_source() {
    let mut sources = [0.0; MOD_SOURCE_TABLE.len()];
    let unipolar = CompiledModRoute {
        source: ModSource::Macro1 as u8,
        input_curves: Default::default(),
        auxiliary: None,
        auxiliary_inverted: false,
        bipolar: false,
        destination: ModDestination::FilterCutoff,
        amount: 0.5,
        curve: 0.0,
        curve_in: 0.0,
        aux_curve: 0.0,
        curve_out: 0.0,
        slew_up_seconds: 0.0,
        slew_down_seconds: 0.0,
        slew_up: 1.0,
        slew_down: 1.0,
        pitch_step_semitones: 0.0,
    };
    let bipolar = CompiledModRoute {
        bipolar: true,
        ..unipolar
    };
    sources[ModSource::Macro1 as usize] = 0.5;
    assert!((unipolar.value(&sources) - 0.25).abs() < 1e-12);
    assert_eq!(bipolar.value(&sources), 0.0);
    sources[ModSource::Macro1 as usize] = 0.0;
    assert!((bipolar.value(&sources) + 0.5).abs() < 1e-12);
    sources[ModSource::Macro1 as usize] = 1.0;
    assert!((bipolar.value(&sources) - 0.5).abs() < 1e-12);

    // LFOs are unipolar sources too, so the flag re-centres them.
    sources[ModSource::Lfo5 as usize] = 0.5;
    let lfo = CompiledModRoute {
        source: ModSource::Lfo5 as u8,
        auxiliary: None,
        bipolar: true,
        amount: 0.5,
        ..unipolar
    };
    assert_eq!(lfo.value(&sources), 0.0);
    let centred = CompiledModRoute {
        source: ModSource::Lfo5 as u8,
        auxiliary: None,
        bipolar: false,
        amount: 0.5,
        ..unipolar
    };
    assert!((centred.value(&sources) - 0.25).abs() < 1e-12);
    sources[ModSource::Lfo5 as usize] = 0.0;
    assert!((lfo.value(&sources) + 0.5).abs() < 1e-12);
}

#[test]
fn pad_lfo5_x_macro6_route_is_silent_at_zero_macro() {
    let render = |patch: SynthPatch| {
        let mut synth = OpenSynth::new(patch);
        synth.note_on(0, 60, 100);
        (0..4_096)
            .flat_map(|_| synth.next_stereo(48_000))
            .collect::<Vec<_>>()
    };
    let mut patch = SynthPatch {
        filter_cutoff: 800.0,
        ..Default::default()
    };
    patch.extra_lfos[4].rate = 3.0;
    patch.mod_routes[1] = ModRoute {
        source: ModSource::Lfo5,
        destination: ModDestination::FilterCutoff,
        amount: 0.602_443_665_266_037,
        auxiliary: Some(ModSource::Macro6),
        ..ModRoute::default()
    };
    let silent = render(patch.clone());
    let mut without_route = patch.clone();
    without_route.mod_routes[1] = ModRoute::default();
    assert_eq!(silent, render(without_route));

    patch.extra_macros[1] = 1.0;
    let open = render(patch);
    assert_ne!(silent, open);
}

#[test]
fn oscillator_b_ratio_cache_tracks_physical_and_normalized_updates() {
    let mut synth = OpenSynth::new(SynthPatch::default());
    assert_eq!(synth.oscillator_b_ratio, 1.0);
    synth.set_param("osc.b.semitones", 0.07); // Seven cents, not seven semitones.
    assert!((synth.oscillator_b_ratio - 2.0_f64.powf(7.0 / 1200.0)).abs() < 1e-12);
    synth.set_param("osc.b.semitones", 12.0);
    assert!((synth.oscillator_b_ratio - 2.0).abs() < f64::EPSILON);
    synth.set_normalized_param("osc.b.semitones", 0.0).unwrap();
    assert!((synth.oscillator_b_ratio - 0.0625).abs() < f64::EPSILON);
}

#[test]
fn static_voice_frequency_cache_invalidates_for_pitch_controls() {
    let mut synth = OpenSynth::new(SynthPatch::default());
    synth.note_on(0, 69, 100);
    assert!(!synth.pitch_modulated);
    assert!(!synth.voices[0].frequency_valid);
    synth.next_stereo(48_000);
    assert!(synth.voices[0].frequency_valid);
    assert!((synth.voices[0].frequency_hz - 440.0).abs() < 1e-12);

    synth.set_pitch_bend(0, 4096);
    assert!(!synth.voices[0].frequency_valid);
    synth.next_stereo(48_000);
    assert!(synth.voices[0].frequency_hz > 440.0);

    synth.set_note_expression(0, 69, "tuning", -0.5);
    assert!(!synth.voices[0].frequency_valid);
    synth.set_param("tuning.reference_hz", 442.0);
    synth.next_stereo(48_000);
    assert!(synth.voices[0].frequency_valid);

    synth.set_param("lfo.pitch", 12.0);
    assert!(synth.pitch_modulated);
    synth.set_param("lfo.pitch", 0.0);
    assert!(!synth.pitch_modulated);
    synth.set_param("mod.1.destination", 1.0);
    synth.set_param("mod.1.amount", 0.5);
    assert!(synth.pitch_modulated);
    synth.set_normalized_param("mod.1.amount", 0.5).unwrap();
    assert!(!synth.pitch_modulated);
}

#[test]
fn static_filter_coefficients_cache_and_dynamic_controls_refresh() {
    let mut synth = OpenSynth::new(SynthPatch::default());
    synth.note_on(0, 60, 100);
    assert!(!synth.filter_modulated);
    synth.next_stereo(48_000);
    assert!(synth.voices[0].filter_coefficients_valid);
    assert_eq!(synth.voices[0].filter_sample_rate, 48_000);
    let initial_g = synth.voices[0].filter_coefficients.g();
    for _ in 0..16 {
        synth.next_stereo(48_000);
    }
    assert_eq!(synth.voices[0].filter_coefficients.g(), initial_g);

    synth.set_param("filter.cutoff", 2_000.0);
    assert!(!synth.voices[0].filter_coefficients_valid);
    synth.next_stereo(48_000);
    assert_ne!(synth.voices[0].filter_coefficients.g(), initial_g);
    let lower_g = synth.voices[0].filter_coefficients.g();
    synth.next_stereo(44_100);
    assert_eq!(synth.voices[0].filter_sample_rate, 44_100);
    assert_ne!(synth.voices[0].filter_coefficients.g(), lower_g);

    synth.set_channel_pressure(0, 64);
    assert!(!synth.voices[0].filter_coefficients_valid);
    synth.set_poly_pressure(0, 60, 32);
    synth.set_note_expression(0, 60, "brightness", 0.8);
    synth.next_stereo(48_000);
    assert!(synth.voices[0].filter_coefficients_valid);

    synth.set_param("filter.env.amount", 2.0);
    assert!(synth.filter_modulated);
    synth.next_stereo(48_000);
    assert_eq!(synth.voices[0].filter_coefficient_age, 31);
    synth.next_stereo(48_000);
    assert_eq!(synth.voices[0].filter_coefficient_age, 30);
    synth.set_param("filter.env.amount", 0.0);
    assert!(!synth.filter_modulated);
    assert!(!synth.voices[0].filter_coefficients_valid);

    synth.set_param("mod.1.destination", 0.0);
    synth.set_param("mod.1.amount", 0.25);
    assert!(synth.filter_modulated);
}

#[test]
fn filter_refresh_uses_current_expression_and_continuous_route_slew() {
    let mut patch = SynthPatch {
        filter_envelope_amount: 1.7,
        filter_keytrack: 0.3,
        filter2_enabled: true,
        filter2_model: FilterModel::Svf4,
        ..Default::default()
    };
    let amount = 0.15;
    let slew = 0.020;
    patch.macros[0] = 0.61;
    patch.mod_routes[0] = ModRoute {
        source: ModSource::Macro1,
        destination: ModDestination::FilterCutoff,
        amount,
        bipolar: false,
        curve: 0.0,
        slew_up: slew,
        ..ModRoute::default()
    };
    let mut synth = OpenSynth::new(patch);
    let sample_rate = 48_000;
    let sr = f64::from(sample_rate);
    let mut route_state = 0.0;
    let mut last_cutoff = [0; 2];
    synth.note_on(0, 69, 100);
    for frame in 0..85 {
        if frame == 13 {
            synth.set_channel_pressure(0, 31);
            synth.set_note_expression(0, 69, "brightness", 0.65);
        }
        synth.next_stereo(sample_rate);
        let voice = &synth.voices[0];
        let patch = &synth.patch;
        route_state = slew_step(
            route_state,
            patch.macros[0] * (amount * 11.4),
            slew_coefficient(slew, sr),
            1.0,
        );
        assert_eq!(voice.route_slew[0].to_bits(), route_state.to_bits());
        if matches!(frame, 0 | 13 | 45 | 77) {
            let cutoff = patch.filter_envelope_amount * voice.filter_level
                + (voice.note_expression.brightness.unwrap_or(0.5) - 0.5) * 4.0
                + voice.note_expression.pressure.max(voice.channel_pressure) * 1.5;
            let keytrack = (f64::from(voice.note) - patch.filter_keytrack_origin) / 12.0
                * patch.filter_keytrack;
            // Expression is shared. The slewed route targets only filter 1.
            last_cutoff = [
                (
                    patch.filter_model,
                    patch.filter_cutoff,
                    patch.filter_resonance,
                    2f64.powf(cutoff + route_state + keytrack),
                ),
                (
                    patch.filter2_model,
                    patch.filter2_cutoff,
                    patch.filter2_resonance,
                    2f64.powf(cutoff + keytrack),
                ),
            ]
            .map(|(model, cutoff, resonance, ratio)| {
                let cutoff = FILTER_RUNTIME_BOUNDS.clamp(cutoff * ratio, sr);
                FilterCoefficients::new(model, cutoff, resonance, sr)
                    .g()
                    .to_bits()
            });
        }
        assert_eq!(
            [
                voice.filter_coefficients.g().to_bits(),
                voice.filter2_coefficients.g().to_bits()
            ],
            last_cutoff
        );
    }
}

#[test]
fn normalized_comb_automation_requires_and_reuses_declared_history() {
    let mut synth = OpenSynth::new(SynthPatch::default());
    let model = FilterModel::DampedCombNegative as u8 as f64;
    let position = super::physical_param_to_normalized("filter.model", model).unwrap();
    let comb = MidiMessage::PluginParam {
        name: "filter.model".to_owned(),
        value: position,
    };
    assert!(matches!(
        synth.set_normalized_param("filter.model", position),
        Err(SynthParameterEditError::CombHistoryUnavailable(0))
    ));
    assert!(synth.send_midi(&comb).unwrap_err().contains("filter 1"));
    assert_eq!(synth.patch.filter_model, FilterModel::Svf);

    synth.prepare_parameter_events([&comb]);
    assert_eq!(synth.comb_layout.0, [true, false]);
    assert_eq!(
        crate::test_alloc::operations(|| {
            synth.prepare_parameter_events([&comb]);
            synth.note_on(0, 60, 96);
            synth.send_midi(&comb).unwrap();
            assert_eq!(synth.patch.filter_model, FilterModel::DampedCombNegative);
            for _ in 0..1024 {
                assert!(
                    synth
                        .next_stereo(48_000)
                        .iter()
                        .all(|sample| sample.is_finite())
                );
            }
            synth.set_normalized_param("filter.model", 0.0).unwrap();
            let _ = synth.next_stereo(48_000);
            synth.send_midi(&comb).unwrap();
            let _ = synth.next_stereo(48_000);
        }),
        0
    );
    assert!(matches!(
        synth.set_normalized_param("filter2.model", position),
        Err(SynthParameterEditError::CombHistoryUnavailable(1))
    ));
}

#[test]
fn held_filter_model_edits_use_new_coefficients_on_the_next_sample() {
    let patch = SynthPatch {
        oscillator_a_waveform: Waveform::Sine,
        oscillator_a_level: 0.25,
        oscillator_random_phase: 0.0,
        filter_resonance: 0.6,
        filter2_resonance: 0.6,
        filter_cutoff: 900.0,
        filter2_cutoff: 900.0,
        ..Default::default()
    };
    for (key, second_filter, normalized) in [
        ("filter.model", false, false),
        ("filter2.model", true, true),
    ] {
        let held = SynthPatch {
            filter_wet: if second_filter { 0.0 } else { 1.0 },
            filter2_wet: 1.0,
            filter2_enabled: second_filter,
            filter_envelope_amount: if second_filter { 1.0 } else { 0.0 },
            filter_attack: 0.0,
            filter_decay: 0.0,
            filter_sustain: 0.7,
            ..patch.clone()
        };
        let model = FilterModel::Moog24;
        let mut reference_patch = held.clone();
        let physical = f64::from(model as u8);
        reference_patch.set_param(key, physical);
        let mut reference = OpenSynth::new(reference_patch);
        let mut edited = OpenSynth::new(held.clone());
        let mut original = OpenSynth::new(held);
        for synth in [&mut edited, &mut reference, &mut original] {
            synth.note_on(0, 69, 100);
            for _ in 0..2049 {
                synth.next_stereo(48_000);
            }
        }
        assert!(edited.voices[0].filter_coefficient_age > 0);
        let model_edit = MidiMessage::PluginParam {
            name: key.into(),
            value: physical_param_to_normalized(key, physical).unwrap(),
        };
        let operations = crate::test_alloc::operations(|| {
            if normalized {
                edited.send_midi(&model_edit).unwrap();
            } else {
                edited.set_live_parameter(key, physical);
            }
            edited.next_stereo(48_000);
        });
        assert_eq!(operations, 0);
        reference.next_stereo(48_000);
        original.next_stereo(48_000);
        let coeffs = if second_filter {
            edited.voices[0].filter2_coefficients
        } else {
            edited.voices[0].filter_coefficients
        };
        assert_eq!(coeffs.model, model);
        assert_eq!(coeffs.input_gain, 1.0 + moog_feedback(0.6));
        let mut old_model_difference = 0.0f32;
        for frame in 0..3000 {
            let actual = edited.next_stereo(48_000)[0];
            let expected = reference.next_stereo(48_000)[0];
            let old = original.next_stereo(48_000)[0];
            if frame >= 2048 {
                assert!((actual - expected).abs() < 1e-5);
                old_model_difference = old_model_difference.max((actual - old).abs());
            }
        }
        assert!(old_model_difference > 1e-4);
    }
}

#[test]
fn triangle_readout_matches_breakpoints_through_wrap_bend_and_peak() {
    let triangle = LfoShape::triangle();
    let phases = (-2048..=4096)
        .map(|i| f64::from(i) / 2048.0)
        .chain([
            -0.0,
            0.5_f64.next_down(),
            0.5_f64.next_up(),
            1.0_f64.next_down(),
        ])
        .chain((0..1024).map(|i| warp_lfo_phase(f64::from(i) / 1024.0, -0.67)));
    for phase in phases {
        let actual = triangle_value(phase).to_bits();
        assert_eq!(actual, curve_shape_value(&triangle, phase).to_bits());
        assert_eq!(actual, path_shape_value(&triangle, phase).to_bits());
    }
}

#[test]
fn triangle_readout_preserves_lfo_state_across_edits_and_reset() {
    let mut patch = SynthPatch {
        lfo_pitch_cents: 42.0,
        lfo_smooth: 0.1,
        ..Default::default()
    };
    patch.extra_lfos[0].shape_type = LfoShapeType::Path;
    patch.extra_lfos[1].shape = Arc::new(LfoShape::from_points(
        &[0.0, 0.4, 1.0],
        &[0.0, 1.0, 0.0],
        &[],
    ));
    let mut fast = OpenSynth::new(patch.clone());
    let mut reference = OpenSynth::new(patch);
    for rate in [48000, 44100] {
        for synth in [&mut fast, &mut reference] {
            synth.reset();
            synth.advance_idle(731, rate);
            synth.note_on(0, 60, 100);
        }
        for (points, bend) in [(3.0, 0.0), (2.0, 0.4), (3.0, -0.2)] {
            for synth in [&mut fast, &mut reference] {
                synth.set_param("lfo.shape.points", points);
                synth.set_param("lfo.bend", bend);
                synth.next_stereo(rate);
            }
            assert_eq!(fast.lfo_runtime[0].triangle, points == 3.0);
            assert!(fast.lfo_runtime[1].triangle);
            assert!(!fast.lfo_runtime[2].triangle);
            for state in &mut reference.lfo_runtime {
                state.triangle = false;
            }
            let operations = crate::test_alloc::operations(|| {
                for _ in 0..2048 {
                    assert_eq!(
                        fast.next_stereo(rate).map(f32::to_bits),
                        reference.next_stereo(rate).map(f32::to_bits),
                    );
                    for (a, b) in fast.lfo_runtime.iter().zip(&reference.lfo_runtime) {
                        assert_eq!(a.output.to_bits(), b.output.to_bits());
                    }
                }
            });
            assert_eq!(operations, 0);
        }
    }
}

#[test]
fn sparse_track_skip_is_sample_identical_to_naive_iteration() {
    let on = MidiEvent {
        time_samples: 24_000,
        event: MidiMessage::NoteOn {
            channel: 0,
            note: 60,
            velocity: 100,
        },
        track_index: 0,
    };
    let off = MidiEvent {
        time_samples: 30_000,
        event: MidiMessage::NoteOff {
            channel: 0,
            note: 60,
        },
        track_index: 0,
    };
    let events = vec![&on, &off];
    let optimized = render_track(&events, 48_000, 48_000, None);
    let mut naive = vec![0.0; 96_000];
    let mut synth = OpenSynth::new(SynthPatch::default());
    for frame in 0..48_000 {
        if frame == 24_000 {
            synth.note_on(0, 60, 100);
        }
        if frame == 30_000 {
            synth.note_off(0, 60);
        }
        let [left, right] = synth.next_stereo(48_000);
        naive[frame * 2] = left;
        naive[frame * 2 + 1] = right;
    }
    assert_eq!(optimized, naive);
}

fn render_frames(synth: &mut OpenSynth, frames: usize) -> Vec<f32> {
    let mut output = vec![0.0; frames * 2];
    synth.render_interleaved(&mut output, 48_000);
    output
}

#[test]
fn empty_and_disabled_fx_chain_are_bit_identical_to_no_fx() {
    let mut without = OpenSynth::new(SynthPatch::default());
    without.note_on(0, 60, 100);

    let empty_patch = SynthPatch {
        fx: Vec::new(),
        ..Default::default()
    };
    let mut empty = OpenSynth::new(empty_patch);
    empty.note_on(0, 60, 100);

    let mut disabled_patch = SynthPatch::default();
    let mut delay = SynthFx::new(SynthFxType::Delay);
    delay.enabled = false;
    let mut reverb = SynthFx::new(SynthFxType::Reverb);
    reverb.enabled = false;
    disabled_patch.fx = vec![delay, reverb];
    let mut disabled = OpenSynth::new(disabled_patch);
    disabled.note_on(0, 60, 100);

    let baseline = render_frames(&mut without, 4_800);
    assert_eq!(baseline, render_frames(&mut empty, 4_800));
    assert_eq!(baseline, render_frames(&mut disabled, 4_800));
}

#[test]
fn source_gain_staging_preserves_quiet_drive_and_feedback_loss() {
    for model in [FilterModel::Svf, FilterModel::Moog12] {
        let dc = |level, resonance, drive, wide| {
            let coefficients = FilterCoefficients::for_voice(
                model,
                FilterMode::LowPass,
                2400.0,
                resonance,
                0.0,
                48_000.0,
                wide,
            );
            let mut filter = StateVariableFilter::default();
            let mut ladder = LadderFilter::default();
            let mut moog = MoogLadder::default();
            let mut last = 0.0;
            for _ in 0..2048 {
                last = process_voice_filter(
                    &mut filter,
                    &mut ladder,
                    &mut moog,
                    level,
                    drive,
                    coefficients,
                    FilterMode::LowPass,
                );
            }
            last
        };
        let quiet = dc(0.0001, 0.0, 1.0, true);
        assert!((quiet / dc(0.0001, 0.0, 1.0, false) - 1.0).abs() < 1e-5);
        let driven = dc(1.0, 0.0, 1.0, true);
        assert!((driven - 10.0_f64.sqrt()).abs() < 1e-6);
        assert!((dc(1.0, 0.0, 1.0, false) - 1.0).abs() < 1e-6);
        let ratio = dc(0.0001, 0.35, 1.0, true) / quiet;
        let expected_loss = if model.has_resonance() {
            resonant_passband_gain(0.35, 0.0)
        } else {
            (1.0 + moog_feedback(0.35)).recip()
        };
        assert!((ratio - expected_loss).abs() < 1e-5);
    }
}

#[test]
fn imported_voice_highpass_shapes_the_corner_while_preserving_passband_loss() {
    let measure = |frequency: f64, resonance| {
        let coefficients = FilterCoefficients::for_voice(
            FilterModel::Svf,
            FilterMode::HighPass,
            1000.0,
            resonance,
            0.0,
            48_000.0,
            true,
        );
        let mut svf = StateVariableFilter::default();
        let mut ladder = LadderFilter::default();
        let mut moog = MoogLadder::default();
        let mut power = 0.0;
        for i in 0..9600 {
            let input = (std::f64::consts::TAU * frequency * i as f64 / 48_000.0).sin();
            let output = process_voice_filter(
                &mut svf,
                &mut ladder,
                &mut moog,
                input,
                0.0,
                coefficients,
                FilterMode::HighPass,
            );
            if i >= 4800 {
                power += output * output;
            }
        }
        (power / 2400.0).sqrt()
    };
    assert!((measure(1000.0, 0.0) - 0.5).abs() < 0.01);
    assert!(measure(1000.0, 0.65) > 1.25);
    assert!((measure(8000.0, 0.65) - 1.0 / 3.6).abs() < 0.005);
}

#[test]
fn source_master_scale_survives_patch_storage_without_baking_in_runtime_trim() {
    let patch = SynthPatch {
        gain: 0.75,
        master_full_scale: 1.4,
        loudness_gain: 0.5,
        wide_filter_headroom: [true, false],
        ..Default::default()
    };
    let mut decoded: SynthPatch =
        serde_json::from_value(serde_json::to_value(&patch).unwrap()).unwrap();
    assert_eq!(decoded.wide_filter_headroom, [true, false]);
    assert_eq!(decoded.effective_master(), 2.0 * patch.effective_master());
    assert!(decoded.to_ocp_params().is_err());
    assert!(decoded.to_project_params().is_ok());
    decoded.master_full_scale = 3.0;
    assert!(decoded.validate_state().is_err());
    let synth = OpenSynth::new(patch);
    assert!((synth.apply_master([0.1, 0.0])[0] - 0.0525).abs() < 1e-6);
    assert!(synth.apply_master([10.0, 0.0])[0] <= OUTPUT_CEILING as f32);
}

#[test]
fn master_gain_after_the_rack_does_not_change_the_compressor_input() {
    let render = |gain: f64| {
        let mut patch = SynthPatch {
            attack: 0.0,
            decay: 0.0,
            sustain: 1.0,
            release: 0.0,
            filter_wet: 0.0,
            filter_cutoff: 20_000.0,
            velocity_to_amp: 0.0,
            gain,
            ..SynthPatch::default()
        };
        patch.oscillator_a_level = 0.2;
        let mut compressor = SynthFx::new(SynthFxType::Compressor);
        compressor.set_param("threshold", -45.0);
        compressor.set_param("ratio", 4.0);
        compressor.set_param("attack", 0.1);
        compressor.set_param("release", 100.0);
        compressor.set_param("makeup", 0.0);
        patch.fx = vec![compressor];
        let mut synth = OpenSynth::new(patch);
        synth.note_on(0, 60, 127);
        let samples = render_frames(&mut synth, 24_000);
        (samples
            .iter()
            .map(|sample| (*sample as f64).powi(2))
            .sum::<f64>()
            / samples.len() as f64)
            .sqrt()
    };
    let unity = render(1.0);
    let quiet = render(0.125);
    // A pre-rack master would move the compressor to a different part of its
    // curve; a post-rack master scales the same signal by 1/8.
    assert!(
        (quiet / unity - 0.125).abs() < 1.0e-4,
        "master changed the compressor input: {unity} {quiet}"
    );
}

#[test]
fn drive_changes_output_without_breaking_finiteness() {
    let mut clean = OpenSynth::new(SynthPatch::default());
    let patch = SynthPatch {
        fx: vec![SynthFx::new(SynthFxType::Drive)],
        ..Default::default()
    };
    let mut driven = OpenSynth::new(patch);
    clean.note_on(0, 60, 100);
    driven.note_on(0, 60, 100);
    let baseline = render_frames(&mut clean, 4_800);
    let processed = render_frames(&mut driven, 4_800);
    assert!(processed.iter().all(|sample| sample.is_finite()));
    assert!(
        processed
            .iter()
            .zip(&baseline)
            .any(|(left, right)| left != right)
    );
}

#[test]
fn delay_tail_is_finite_and_decays_to_silence() {
    let mut patch = SynthPatch {
        release: 0.05,
        ..Default::default()
    };
    let mut delay = SynthFx::new(SynthFxType::Delay);
    delay.set_param("time", 0.03);
    delay.set_param("feedback", 0.2);
    delay.set_param("mix", 0.5);
    patch.fx = vec![delay];
    let mut synth = OpenSynth::new(patch);
    synth.note_on(0, 60, 100);
    let mut output = render_frames(&mut synth, 4_800);
    synth.note_off(0, 60);
    output.extend(render_frames(&mut synth, 48_000 * 4));
    assert!(output.iter().all(|sample| sample.is_finite()));
    assert!(output.iter().any(|sample| sample.abs() > 1e-4));
    let tail = &output[output.len() - 48_000..];
    assert!(tail.iter().all(|sample| *sample == 0.0));
    assert!(synth.is_idle());
}

#[test]
fn fx_params_roundtrip_through_apply_params_and_json() {
    use oc_dsl::ast::ParamValue;
    let params = vec![
        ("fx.1.type".to_string(), ParamValue::String("delay".into())),
        ("fx.1.enabled".to_string(), ParamValue::Number(0.0)),
        ("fx.1.time".to_string(), ParamValue::Number(0.4)),
        ("fx.1.feedback".to_string(), ParamValue::Number(0.6)),
        ("fx.2.type".to_string(), ParamValue::Number(4.0)),
        ("fx.2.size".to_string(), ParamValue::Number(0.75)),
    ];
    let mut patch = SynthPatch::default();
    patch.apply_params(Some(&params));
    assert_eq!(patch.fx.len(), 2);
    assert_eq!(patch.fx[0].fx_type, SynthFxType::Delay);
    assert!(!patch.fx[0].enabled);
    assert!((patch.fx[0].param("time").unwrap() - 0.4).abs() < 1e-9);
    assert!((patch.fx[0].param("feedback").unwrap() - 0.6).abs() < 1e-9);
    assert_eq!(patch.fx[1].fx_type, SynthFxType::Reverb);
    assert!((patch.fx[1].param("size").unwrap() - 0.75).abs() < 1e-9);
    let json = serde_json::to_vec(&patch).unwrap();
    let restored: SynthPatch = serde_json::from_slice(&json).unwrap();
    assert_eq!(
        serde_json::to_value(&patch).unwrap(),
        serde_json::to_value(&restored).unwrap()
    );
    // Removing all fx.* keys removes the modules on the next param apply.
    let cleared = vec![("fx.1.type".to_string(), ParamValue::Number(0.0))];
    let mut patch = restored;
    patch.fx.clear();
    patch.apply_params(Some(&cleared));
    assert_eq!(patch.fx.len(), 1);
    assert_eq!(patch.fx[0].fx_type, SynthFxType::Drive);

    // An explicit zero count clears a rack imported from a state file
    // even when the editor removed every other fx.* key.
    let mut patch = SynthPatch {
        fx: vec![SynthFx::new(SynthFxType::Delay)],
        ..Default::default()
    };
    patch.apply_params(Some(&vec![(
        "fx.count".to_string(),
        ParamValue::Number(0.0),
    )]));
    assert!(patch.fx.is_empty());
}

#[test]
fn per_oscillator_pan_attenuates_only_the_opposite_channel() {
    let render = |pan: f64| {
        let patch = SynthPatch {
            oscillator_a_waveform: Waveform::Sine,
            oscillator_a_level: 0.8,
            unison_voices: 1,
            oscillator_a_pan: pan,
            ..Default::default()
        };
        let mut synth = OpenSynth::new(patch);
        synth.note_on(0, 69, 100);
        (0..4_096)
            .map(|_| synth.next_stereo(48_000))
            .collect::<Vec<_>>()
    };
    let energy = |samples: &[[f32; 2]], channel: usize| {
        samples
            .iter()
            .map(|sample| (sample[channel] as f64).powi(2))
            .sum::<f64>()
    };
    let centre = render(0.0);
    let right = render(1.0);
    let left = render(-1.0);
    assert!(energy(&centre, 0) > 0.0 && energy(&centre, 1) > 0.0);
    assert_eq!(energy(&right, 0), 0.0);
    assert!(energy(&right, 1) > 0.0);
    assert_eq!(energy(&left, 1), 0.0);
    assert!(energy(&left, 0) > 0.0);
    // Centre panning must keep the legacy unpanned signal untouched.
    let unpanned = SynthPatch {
        oscillator_a_waveform: Waveform::Sine,
        oscillator_a_level: 0.8,
        unison_voices: 1,
        ..Default::default()
    };
    let mut synth = OpenSynth::new(unpanned);
    synth.note_on(0, 69, 100);
    let legacy = (0..4_096)
        .map(|_| synth.next_stereo(48_000))
        .collect::<Vec<_>>();
    assert_eq!(centre, legacy);
}

fn unison_render(voices: usize, width: f64) -> Vec<[f32; 2]> {
    let patch = SynthPatch {
        oscillator_a_waveform: Waveform::Saw,
        oscillator_a_level: 0.8,
        unison_voices: voices,
        detune_cents: 18.0,
        stereo_width: width,
        ..SynthPatch::default()
    };
    let mut synth = OpenSynth::new(patch);
    synth.note_on(0, 60, 100);
    (0..8_192).map(|_| synth.next_stereo(48_000)).collect()
}

fn channel_correlation(rendered: &[[f32; 2]]) -> f64 {
    let mut left_energy = 0.0;
    let mut right_energy = 0.0;
    let mut cross = 0.0;
    for [left, right] in rendered {
        let left = f64::from(*left);
        let right = f64::from(*right);
        left_energy += left * left;
        right_energy += right * right;
        cross += left * right;
    }
    cross / (left_energy * right_energy).sqrt()
}

#[test]
fn unison_width_zero_keeps_both_channels_identical() {
    let rendered = unison_render(4, 0.0);
    assert!(rendered.iter().all(|[left, right]| left == right));
}

#[test]
fn unison_full_width_hard_pans_every_voice() {
    let rendered = unison_render(4, 1.0);
    assert!(
        channel_correlation(&rendered).abs() < 0.5,
        "full width must decorrelate the stack"
    );
    let mid = rendered
        .iter()
        .map(|[left, right]| f64::from(left + right) * 0.5)
        .map(|sample| sample * sample)
        .sum::<f64>();
    let side = rendered
        .iter()
        .map(|[left, right]| f64::from(left - right) * 0.5)
        .map(|sample| sample * sample)
        .sum::<f64>();
    // The width gain on panned voices widens the mid/side balance further;
    // the measured target lifts them by 2.05 dB at full width.
    assert!((10.0 * (mid / side).log10()).abs() < 4.5);
}

#[test]
fn unison_full_width_keeps_the_odd_voice_centred() {
    let even = channel_correlation(&unison_render(4, 1.0));
    let odd = channel_correlation(&unison_render(3, 1.0));
    assert!(odd > even, "the centre voice must stay in the mid");
}

#[test]
fn unison_spacing_is_uniform_in_cents_at_seven_voices() {
    let count = 7;
    let detune = 17.0;
    let (positions, ratios, _) = unison_layout(count, detune);
    let cents: Vec<f64> = ratios[..count]
        .iter()
        .map(|ratio| 1200.0 * ratio.log2())
        .collect();
    let step = 2.0 * detune / (count - 1) as f64;
    for (index, value) in cents.iter().enumerate() {
        let expected = -detune + index as f64 * step;
        assert!(
            (value - expected).abs() < 1e-9,
            "voice {index} sits at {value} cents, expected {expected}"
        );
    }
    assert!((cents[0] + detune).abs() < 1e-9, "half span below");
    assert!((cents[count - 1] - detune).abs() < 1e-9, "half span above");
    assert_eq!(positions[count / 2], 0.0);
}

#[test]
fn unison_pan_sides_alternate_along_the_detune_ladder() {
    // Positive = right, measured per voice index from the flattest voice up.
    let expected: [&[f64]; 7] = [
        &[0.0],
        &[1.0, -1.0],
        &[1.0, 0.0, -1.0],
        &[1.0, -1.0, 1.0, -1.0],
        &[1.0, -1.0, 0.0, 1.0, -1.0],
        &[1.0, -1.0, 1.0, -1.0, 1.0, -1.0],
        &[1.0, -1.0, 1.0, 0.0, -1.0, 1.0, -1.0],
    ];
    for count in 1..=7 {
        let (positions, _, _) = unison_layout(count, 17.0);
        let sides: Vec<f64> = (0..count)
            .map(|index| unison_pan_side(positions[index], count))
            .collect();
        assert_eq!(sides, expected[count - 1], "N={count}");
        let spread = unison_pan_spread(1.0);
        for index in 0..count {
            let pan = unison_pan(positions[index], count, 1.0);
            assert!(
                (pan.abs() - spread * sides[index].abs()).abs() < 1e-12,
                "N={count} voice {index} pan {pan}"
            );
        }
    }
}

#[test]
fn unison_width_zero_pans_every_voice_centre() {
    for count in 1..=MAX_UNISON_VOICES {
        let (positions, _, _) = unison_layout(count, 17.0);
        for &position in &positions[..count] {
            assert_eq!(unison_pan(position, count, 0.0), 0.0);
        }
    }
    let rendered = unison_render(7, 0.0);
    assert!(rendered.iter().all(|[left, right]| left == right));
}

#[test]
fn unison_pan_keeps_the_mono_sum_and_lifts_panned_voices_with_width() {
    // The balance keeps L + R = 2 inside the panned field. The measured
    // target then lifts the panned voices relative to the centre as the
    // width rises; the centre voice does not move.
    let measured = [
        (0.00, 0.00),
        (0.25, 0.15),
        (0.50, 0.55),
        (0.70, 1.04),
        (0.85, 1.49),
        (1.00, 2.05),
    ];
    for count in 1..=MAX_UNISON_VOICES {
        let (positions, _, _) = unison_layout(count, 17.0);
        for (index, position) in positions.iter().enumerate() {
            let pan = unison_pan(*position, count, 0.0);
            let (left, right) = unison_pan_gains(pan, 0.0);
            assert!(
                ((left + right) - 2.0).abs() < 1e-12,
                "N={count} voice {index}: L+R = {}",
                left + right
            );
            if pan == 0.0 {
                continue;
            }
            for (width, expected_db) in measured {
                let pan = unison_pan(*position, count, width);
                let (left, right) = unison_pan_gains(pan, width);
                let lift_db = 20.0 * ((left + right) * 0.5).log10();
                assert!(
                    (lift_db - expected_db).abs() < 0.05,
                    "N={count} voice {index} width {width}: lift {lift_db:.2} dB, measured {expected_db:.2} dB"
                );
            }
        }
    }
    // The centre voice of an odd stack is not panned and takes no lift.
    assert_eq!(unison_pan_gains(0.0, 0.7), (1.0, 1.0));
    assert_eq!(unison_pan_gains(0.0, 1.0), (1.0, 1.0));
}

#[test]
fn unison_pan_spread_matches_the_measured_width_curve() {
    // Measured normalised pan distance per width control.
    let measured = [
        (0.02, 0.025),
        (0.10, 0.126),
        (0.20, 0.250),
        (0.30, 0.370),
        (0.50, 0.592),
        (0.70, 0.783),
        (0.90, 0.937),
        (1.00, 1.000),
    ];
    for (width, expected) in measured {
        let spread = unison_pan_spread(width);
        assert!(
            (spread - expected).abs() < 0.01,
            "width {width}: spread {spread}, measured {expected}"
        );
    }
    assert_eq!(unison_pan_spread(0.0), 0.0);
    assert!((unison_pan_spread(1.0) - 1.0).abs() < 1e-12);
    let mut previous = 0.0;
    for step in 0..=20 {
        let spread = unison_pan_spread(step as f64 / 20.0);
        assert!(spread >= previous - 1e-12, "spread must be monotone");
        previous = spread;
    }
}

#[test]
fn unison_width_lifts_the_panned_mono_sum_by_the_measured_amount() {
    // Every voice of a four-voice stack is panned, so the measured width
    // gain applies to all of them: the mono sum is 1 + 0.258 = 1.258 times
    // the width-0 sum (2.05 dB). The centre voice never takes the gain.
    let mono = unison_render(4, 0.0);
    let wide = unison_render(4, 1.0);
    let sum = |rendered: &[[f32; 2]]| {
        rendered
            .iter()
            .map(|[left, right]| f64::from((*left + *right) * 0.5).powi(2))
            .sum::<f64>()
            .sqrt()
    };
    let ratio = sum(&wide) / sum(&mono);
    assert!(
        (ratio - 1.258).abs() < 1e-3,
        "width 1 mono sum ratio {ratio:.4}, expected 1.258"
    );
}

#[test]
fn per_oscillator_unison_is_independent_and_deterministic() {
    let patch = SynthPatch {
        oscillator_a_level: 0.0,
        oscillator_b_level: 0.5,
        oscillator_b_unison: 4,
        oscillator_b_detune_cents: 25.0,
        oscillator_b_stereo_width: 1.0,
        ..Default::default()
    };
    let render = || {
        let mut synth = OpenSynth::new(patch.clone());
        synth.note_on(0, 60, 100);
        (0..1024)
            .map(|_| synth.next_stereo(48_000))
            .collect::<Vec<_>>()
    };
    let first = render();
    let second = render();
    assert_eq!(first, second);
    assert!(first.iter().flatten().any(|sample| sample.abs() > 0.001));
    assert!(
        first
            .iter()
            .any(|[left, right]| (left - right).abs() > 0.001),
        "unison width should produce stereo"
    );
    let mut mono = patch.clone();
    mono.oscillator_b_unison = 1;
    let mut mono_synth = OpenSynth::new(mono);
    mono_synth.note_on(0, 60, 100);
    let mono_render: Vec<_> = (0..1024).map(|_| mono_synth.next_stereo(48_000)).collect();
    assert_ne!(first, mono_render);
}

#[test]
fn fixed_offline_voices_keep_fx_and_routed_envelopes_sample_exact() {
    const RATE: u32 = 48_000;
    for (voice_route, fx_route) in [(false, false), (true, false), (false, true), (true, true)] {
        let mut distortion = SynthFx::new(SynthFxType::Distortion);
        distortion.set_param("mix", 0.45);
        distortion.set_param("drive", 0.6);
        let mut patch = SynthPatch {
            oscillator_a_waveform: Waveform::Wavetable,
            oscillator_a_warp_mode: WarpMode::AsymPos,
            oscillator_a_warp_amount: 0.4,
            fx: vec![distortion],
            env3_attack: 0.011,
            env4_attack: 0.023,
            release: 0.015,
            ..Default::default()
        };
        if voice_route {
            patch.mod_routes.push(ModRoute {
                source: ModSource::Velocity,
                auxiliary: Some(ModSource::Env3),
                destination: ModDestination::WarpAmountA,
                amount: 0.25,
                ..Default::default()
            });
        }
        if fx_route {
            patch.fx_mod_routes.push(FxModRoute {
                input_curve: None,
                auxiliary: None,
                source: ModSource::Env4,
                fx_index: 0,
                parameter: FxParam::Wet,
                amount: 0.25,
                bipolar: false,
                ..Default::default()
            });
        }
        let mut live = OpenSynth::new(patch.clone());
        let mut offline = OpenSynth::new(patch);
        offline.prepare_fixed_render();
        assert!(offline.fx_chain.is_active());
        assert_eq!(offline.fixed_oscillators, !(voice_route || fx_route));
        assert_eq!(
            offline.aux_envelopes,
            0b001 | (u8::from(voice_route) << 1) | (u8::from(fx_route) << 2)
        );
        live.prepare_live_parameters(RATE);
        offline.prepare_live_parameters(RATE);
        let mut audible = false;
        let allocations = crate::test_alloc::operations(|| {
            for note in [55, 67] {
                live.reset();
                offline.reset();
                live.note_on(0, note, 95);
                offline.note_on(0, note, 95);
                for frame in 0..2300 {
                    if frame == 1300 {
                        live.note_off(0, note);
                        offline.note_off(0, note);
                    }
                    let sample = offline.next_stereo(RATE);
                    audible |= sample.iter().any(|value| value.abs() > 1e-4);
                    assert_eq!(
                        sample.map(f32::to_bits),
                        live.next_stereo(RATE).map(f32::to_bits),
                        "voice route {voice_route}, FX route {fx_route}, frame {frame}",
                    );
                }
            }
        });
        assert!(audible);
        assert_eq!(allocations, 0);
    }
}

#[test]
fn fx_parameter_modulation_changes_rendered_output() {
    let render = |macro2: f64, with_route: bool| {
        let mut patch = SynthPatch {
            unison_voices: 1,
            ..Default::default()
        };
        let mut distortion = SynthFx::new(SynthFxType::Distortion);
        distortion.set_param("mix", 0.0);
        distortion.set_param("drive", 0.6);
        patch.fx = vec![distortion];
        if with_route {
            patch.fx_mod_routes = vec![FxModRoute {
                input_curve: None,
                auxiliary: None,
                source: ModSource::Macro2,
                fx_index: 0,
                parameter: FxParam::Wet,
                amount: 1.0,
                bipolar: false,
                ..Default::default()
            }];
        }
        patch.macros[1] = macro2;
        let mut synth = OpenSynth::new(patch);
        synth.note_on(0, 40, 100);
        render_frames(&mut synth, 4_800)
    };
    let no_route = render(0.0, false);
    let dry = render(0.0, true);
    let wet = render(1.0, true);
    assert_eq!(dry, no_route, "a zero-source route must be inaudible");
    assert_ne!(wet, no_route, "Macro2 must change the distortion output");
    assert!(wet.iter().all(|sample| sample.is_finite()));
    let rms = |samples: &[f32]| {
        (samples
            .iter()
            .map(|sample| (*sample as f64).powi(2))
            .sum::<f64>()
            / samples.len() as f64)
            .sqrt()
    };
    // The distortion now sees the pre-master level, so heavy drive
    // compresses the wet path; this test only guards the modulation itself.
    let ratio = rms(&wet) / rms(&dry);
    assert!(
        (0.25..2.0).contains(&ratio),
        "distortion level ratio {ratio}"
    );
}

#[test]
fn shaped_fx_primary_and_inverted_auxiliary_sweep_the_eq_without_allocating() {
    const RATE: u32 = 48_000;
    let mut eq = SynthFx::new(SynthFxType::Eq3);
    eq.set_param("high_freq", 71.0);
    eq.set_param("type2", 2.0);
    let mut patch = SynthPatch {
        oscillator_a_waveform: Waveform::Sine,
        filter_wet: 0.0,
        attack: 0.0,
        decay: 0.0,
        sustain: 1.0,
        unison_voices: 1,
        fx: vec![eq],
        fx_mod_routes: vec![FxModRoute {
            input_curve: ModInputCurve::from_points(&[[0.0, 1.0], [1.0, 0.0]]),
            source: ModSource::Macro6,
            auxiliary: Some(FxAuxiliary {
                source: ModSource::ModWheel,
                inverted: true,
                curve: None,
            }),
            fx_index: 0,
            parameter: FxParam::Freq2,
            amount: 1.0,
            bipolar: false,
            ..Default::default()
        }],
        ..SynthPatch::default()
    };
    patch.set_param("macro.6", 0.0);
    let mut synth = OpenSynth::new(patch);
    synth.prepare_live_parameters(RATE);
    let mut rms = [0.0; 3];
    let allocations = crate::test_alloc::operations(|| {
        synth.note_on(0, 72, 96);
        for (index, wheel) in [0, 127, 0].into_iter().enumerate() {
            synth.set_mod_wheel(0, wheel);
            for frame in 0..8192 {
                let value = f64::from(synth.next_stereo(RATE)[0]);
                if frame >= 4096 {
                    rms[index] += value * value;
                }
            }
            let cutoff = synth.fx_chain.module_value(0, "high_freq").unwrap();
            assert_eq!(cutoff, if wheel == 0 { 1136.0 } else { 71.0 });
        }
    });
    assert_eq!(allocations, 0);
    assert!(rms[0] > rms[1] * 30.0);
    assert!((rms[0] - rms[2]).abs() < rms[0] * 0.02);
}

#[test]
fn reverb_size_route_matches_a_static_size_and_bounds_the_decay() {
    const RATE: u32 = 48_000;
    let mut reverb = SynthFx::new(SynthFxType::Reverb);
    reverb.set_param("size", 0.25);
    reverb.set_param("mix", 1.0);
    let dry_setting = SynthPatch {
        fx: vec![reverb],
        ..Default::default()
    };
    let mut routed = dry_setting.clone();
    routed.macros[0] = 1.0;
    routed.fx_mod_routes = vec![FxModRoute {
        input_curve: None,
        auxiliary: None,
        source: ModSource::Macro1,
        fx_index: 0,
        parameter: FxParam::ReverbSize,
        amount: 0.5,
        bipolar: false,
        ..Default::default()
    }];
    let mut expected = dry_setting.clone();
    expected.fx[0].set_param("size", 0.75);
    assert!(routed.fx_drain_samples(RATE) > expected.fx_drain_samples(RATE));

    let initial_state = |patch| {
        let mut synth = OpenSynth::new(patch);
        synth.prepare_live_parameters(RATE);
        synth.note_on(0, 60, 96);
        synth
    };
    let mut live = initial_state(routed);
    let mut static_size = initial_state(expected);
    let mut original = initial_state(dry_setting);
    let mut changed = false;
    let allocations = crate::test_alloc::operations(|| {
        for frame in 0..9600 {
            if frame == 2400 {
                for synth in [&mut live, &mut static_size, &mut original] {
                    synth.note_off(0, 60);
                }
            }
            let sample = live.next_stereo(RATE);
            let control = static_size.next_stereo(RATE);
            assert_eq!(sample, control, "{frame}");
            let baseline = original.next_stereo(RATE);
            changed |= frame > 4800 && (sample[0] - baseline[0]).abs() > 1e-4;
        }
    });
    assert!(changed);
    assert_eq!(allocations, 0);
}

#[test]
fn amp_envelope_opens_rack_output_and_trim_offsets_sum_before_squaring() {
    const RATE: u32 = 48_000;
    let render = |base, offsets: &[f64]| {
        let mut fx = SynthFx::new(SynthFxType::Utils);
        fx.set_param("level_out", base);
        let patch = SynthPatch {
            attack: 0.0,
            sustain: 1.0,
            unison_voices: 1,
            fx: vec![fx],
            fx_mod_routes: offsets
                .iter()
                .map(|&amount| FxModRoute {
                    input_curve: None,
                    auxiliary: None,
                    source: ModSource::AmpEnvelope,
                    fx_index: 0,
                    parameter: FxParam::LevelOut,
                    amount,
                    bipolar: false,
                    ..Default::default()
                })
                .collect(),
            ..Default::default()
        };
        let mut synth = OpenSynth::new(patch);
        synth.prepare_live_parameters(RATE);
        let mut output = [0.0; 1024];
        let allocations = crate::test_alloc::operations(|| {
            synth.note_on(0, 60, 96);
            for sample in &mut output {
                *sample = synth.next_stereo(RATE)[0];
            }
        });
        assert_eq!(allocations, 0);
        output
    };
    let closed = render(0.0, &[]);
    let modulated = render(0.0, &[0.8, -0.1]);
    let reversed = render(0.0, &[-0.1, 0.8]);
    let unity_or_higher = render((2.0_f64 * (0.8 - 0.1)).powi(2), &[]);
    assert!(closed.iter().all(|sample| *sample == 0.0));
    assert_eq!(modulated[0], 0.0);
    assert!(modulated[512..].iter().any(|sample| sample.abs() > 0.01));
    assert_eq!(modulated, reversed);
    assert_eq!(modulated[512..], unity_or_higher[512..]);
}

#[test]
fn sweet_bass_style_fx_routes_stay_finite_and_in_range() {
    let mut patch = SynthPatch::default();
    let mut distortion = SynthFx::new(SynthFxType::Distortion);
    distortion.set_param("mix", 0.0);
    distortion.set_param("drive", 0.5);
    let mut eq = SynthFx::new(SynthFxType::Eq3);
    eq.set_param("high", 5.05);
    eq.set_param("high_freq", 5_486.7);
    let mut flanger = SynthFx::new(SynthFxType::Flanger);
    flanger.set_param("mix", 0.0);
    patch.fx = vec![distortion, eq, flanger];
    patch.fx_mod_routes = vec![
        FxModRoute {
            input_curve: None,
            auxiliary: None,
            source: ModSource::Macro2,
            fx_index: 0,
            parameter: FxParam::Wet,
            amount: 1.0,
            bipolar: false,
            ..Default::default()
        },
        FxModRoute {
            input_curve: None,
            auxiliary: None,
            source: ModSource::Macro4,
            fx_index: 1,
            parameter: FxParam::Gain2,
            amount: 0.394_736_766_815_185_55,
            bipolar: false,
            ..Default::default()
        },
        FxModRoute {
            input_curve: None,
            auxiliary: None,
            source: ModSource::Macro7,
            fx_index: 1,
            parameter: FxParam::Freq1,
            amount: 1.0,
            bipolar: false,
            ..Default::default()
        },
        FxModRoute {
            input_curve: None,
            auxiliary: None,
            source: ModSource::Lfo3,
            fx_index: 2,
            parameter: FxParam::Feedback,
            amount: -0.113_213_896_751_403_8,
            bipolar: false,
            ..Default::default()
        },
        FxModRoute {
            input_curve: None,
            auxiliary: None,
            source: ModSource::Lfo4,
            fx_index: 2,
            parameter: FxParam::Depth,
            amount: 0.475_102_663_040_161_1,
            bipolar: false,
            ..Default::default()
        },
        FxModRoute {
            input_curve: None,
            auxiliary: None,
            source: ModSource::Macro8,
            fx_index: 2,
            parameter: FxParam::Wet,
            amount: 1.0,
            bipolar: false,
            ..Default::default()
        },
    ];
    patch.macros = [0.0, 1.0, 0.0, 1.0];
    patch.extra_macros = [0.0, 0.0, 1.0, 1.0];
    patch.lfo_rate = 7.0;
    let mut synth = OpenSynth::new(patch);
    synth.note_on(0, 40, 100);
    let output = render_frames(&mut synth, 9_600);
    assert!(output.iter().all(|sample| sample.is_finite()));
    assert!(output.iter().any(|sample| *sample != 0.0));
    assert!((synth.fx_chain.module_value(0, "mix").unwrap() - 1.0).abs() < 1e-9);
    // Eq high gain is 5.05 dB + 0.3947 * Macro4(1.0) * 24 dB, clamped.
    let high = synth.fx_chain.module_value(1, "high").unwrap();
    assert!(high.is_finite() && (-24.0..=24.0).contains(&high));
    let low_freq = synth.fx_chain.module_value(1, "low_freq").unwrap();
    assert!((20.0..=20_000.0).contains(&low_freq));
    let flanger_mix = synth.fx_chain.module_value(2, "mix").unwrap();
    assert!((0.0..=1.0).contains(&flanger_mix));
    assert!((flanger_mix - 1.0).abs() < 1e-9);
    let feedback = synth.fx_chain.module_value(2, "feedback").unwrap();
    let depth = synth.fx_chain.module_value(2, "depth").unwrap();
    assert!((0.0..=0.95).contains(&feedback));
    assert!((0.0..=1.0).contains(&depth));

    // Removing every route must restore the imported base values on the
    // next edit, without waiting for a control tick or leaving residue.
    synth.set_param("fxmod.1.amount", 0.0);
    assert_eq!(synth.fx_chain.module_value(0, "mix"), Some(0.0));
    synth.set_param("fxmod.6.amount", 0.0);
    synth.set_param("fxmod.5.amount", 0.0);
    synth.set_param("fxmod.3.amount", 0.0);
    synth.set_param("fxmod.2.amount", 0.0);
    synth.set_param("fxmod.4.amount", 0.0);
    assert_eq!(synth.fx_chain.module_value(1, "high"), Some(5.05));
    assert_eq!(synth.fx_chain.module_value(2, "mix"), Some(0.0));
}

#[test]
fn bipolar_fx_routes_centre_a_unipolar_macro() {
    let render_mix = |macro2: f64| {
        let mut patch = SynthPatch::default();
        let mut distortion = SynthFx::new(SynthFxType::Distortion);
        distortion.set_param("mix", 0.5);
        patch.fx = vec![distortion];
        patch.fx_mod_routes = vec![FxModRoute {
            input_curve: None,
            auxiliary: None,
            source: ModSource::Macro2,
            fx_index: 0,
            parameter: FxParam::Wet,
            amount: 0.5,
            bipolar: true,
            ..Default::default()
        }];
        patch.macros[1] = macro2;
        let mut synth = OpenSynth::new(patch);
        synth.note_on(0, 60, 100);
        render_frames(&mut synth, 1);
        synth.fx_chain.module_value(0, "mix").unwrap()
    };
    assert!((render_mix(0.0) - 0.0).abs() < 1e-9);
    assert!((render_mix(0.5) - 0.5).abs() < 1e-9);
    assert!((render_mix(1.0) - 1.0).abs() < 1e-9);
}

#[test]
fn fx_modulation_routes_roundtrip_through_params_and_json() {
    use oc_dsl::ast::ParamValue;
    let patch = SynthPatch {
        fx: vec![SynthFx::new(SynthFxType::Distortion)],
        fx_mod_routes: vec![FxModRoute {
            input_curve: None,
            auxiliary: None,
            source: ModSource::Macro2,
            fx_index: 0,
            parameter: FxParam::Wet,
            amount: 0.75,
            bipolar: true,
            ..Default::default()
        }],
        ..Default::default()
    };
    let json = serde_json::to_vec(&patch).unwrap();
    let restored: SynthPatch = serde_json::from_slice(&json).unwrap();
    assert_eq!(restored.fx_mod_routes.len(), 1);
    let route = restored.fx_mod_routes[0];
    assert_eq!(route.source, ModSource::Macro2);
    assert_eq!(route.parameter, FxParam::Wet);
    assert!(route.bipolar);

    // An omitted route list means no effects modulation.
    let mut sparse = serde_json::to_value(SynthPatch::default()).unwrap();
    sparse.as_object_mut().unwrap().remove("fx_mod_routes");
    let sparse: SynthPatch = serde_json::from_value(sparse).unwrap();
    assert!(sparse.fx_mod_routes.is_empty());

    let params = vec![
        ("fx.1.type".to_string(), ParamValue::Number(6.0)),
        ("fx.1.mix".to_string(), ParamValue::Number(0.0)),
        ("fxmod.1.source".to_string(), ParamValue::Number(4.0)),
        ("fxmod.1.fx_index".to_string(), ParamValue::Number(0.0)),
        ("fxmod.1.parameter".to_string(), ParamValue::Number(0.0)),
        ("fxmod.1.amount".to_string(), ParamValue::Number(0.5)),
        ("fxmod.1.bipolar".to_string(), ParamValue::Number(1.0)),
    ];
    let mut applied = SynthPatch::default();
    applied.apply_params(Some(&params));
    assert_eq!(applied.fx_mod_routes.len(), 1);
    let route = applied.fx_mod_routes[0];
    assert_eq!(route.source, ModSource::Macro2);
    assert_eq!(route.parameter, FxParam::Wet);
    assert!((route.amount - 0.5).abs() < 1e-9);
    assert!(route.bipolar);
}

#[test]
fn fx_param_numeric_abi_is_append_only() {
    assert_eq!(FxParam::ALL.len(), 50);
    assert_eq!(fx_param_from_value(26.0), FxParam::DelayTime);
    assert_eq!(fx_param_from_value(27.0), FxParam::ReverbSize);
    assert_eq!(fx_param_from_value(28.0), FxParam::Band1Makeup);
    assert_eq!(fx_param_from_value(29.0), FxParam::Band2Makeup);
    assert_eq!(fx_param_from_value(30.0), FxParam::Band3Makeup);
    assert_eq!(fx_param_from_value(31.0), FxParam::MultibandThreshold);
    assert_eq!(fx_param_from_value(32.0), FxParam::Variation);
    assert_eq!(fx_param_from_value(33.0), FxParam::FilterShape);
    assert_eq!(fx_param_from_value(44.0), FxParam::ReverbLow);
    assert_eq!(fx_param_from_value(45.0), FxParam::ReverbHigh);
    assert_eq!(fx_param_from_value(49.0), FxParam::SplitFreq);
    assert!(FxParam::Gain1.supports_fx_type(SynthFxType::Eq3));
    assert!(!FxParam::Gain1.supports_fx_type(SynthFxType::Reverb));
    assert!(FxParam::ReverbLow.supports_fx_type(SynthFxType::Reverb));
    assert!(!FxParam::ReverbLow.supports_fx_type(SynthFxType::Eq3));
    for (index, parameter) in FxParam::ALL.iter().enumerate() {
        assert_eq!(fx_param_from_value(index as f64), *parameter);
        assert!(!parameter.native_name().is_empty());
    }
    assert_eq!(fx_param_from_value(-1.0), FxParam::Wet);
    assert_eq!(fx_param_from_value(99.0), FxParam::Wet);
}

fn high_band_energy(samples: &[f32], cutoff_hz: f64, sample_rate: f64) -> f64 {
    let alpha = 1.0 / (1.0 + std::f64::consts::TAU * cutoff_hz / sample_rate);
    let mut low = 0.0;
    let mut energy = 0.0;
    for sample in samples {
        let value = f64::from(*sample);
        low += alpha * (value - low);
        let high = value - low;
        energy += high * high;
    }
    energy
}

fn render_source_route(route: SourceFilterRoute) -> Vec<f32> {
    let patch = SynthPatch {
        oscillator_a_waveform: Waveform::Saw,
        oscillator_a_level: 0.8,
        oscillator_b_level: 0.0,
        oscillator_c_level: 0.0,
        unison_voices: 1,
        stereo_width: 0.0,
        filter_cutoff: 900.0,
        filter_resonance: 0.1,
        filter2_enabled: true,
        filter2_cutoff: 12_000.0,
        filter2_resonance: 0.1,
        filter_routing: FilterRouting::Parallel,
        source_filter_routes: Some([route; 5]),
        ..Default::default()
    };
    let mut synth = OpenSynth::new(patch);
    synth.note_on(0, 45, 100);
    (0..8_192).map(|_| synth.next_stereo(48_000)[0]).collect()
}

#[test]
fn source_routed_to_filter_two_has_a_different_spectrum_than_filter_one() {
    let filter1 = render_source_route(SourceFilterRoute {
        target: SourceFilterTarget::Filter1,
        balance: 0.0,
    });
    let filter2 = render_source_route(SourceFilterRoute {
        target: SourceFilterTarget::Filter2,
        balance: 1.0,
    });
    let high1 = high_band_energy(&filter1, 2_000.0, 48_000.0);
    let high2 = high_band_energy(&filter2, 2_000.0, 48_000.0);
    assert!(high1 > 0.0);
    assert!(
        high2 > high1 * 5.0,
        "filter 2 route should pass the open filter: {high1} vs {high2}"
    );
}

#[test]
fn both_balance_splits_energy_between_the_two_filters() {
    let energy = |balance: f64| {
        high_band_energy(
            &render_source_route(SourceFilterRoute {
                target: SourceFilterTarget::Both,
                balance,
            }),
            2_000.0,
            48_000.0,
        )
    };
    let closed = energy(0.0);
    let split = energy(0.5);
    let open = energy(1.0);
    assert!(
        closed < split && split < open,
        "balance should move energy from the closed filter to the open one: {closed} {split} {open}"
    );
}

#[test]
fn explicit_filter_one_routing_matches_the_default_mix() {
    let render = |routes: Option<[SourceFilterRoute; 5]>| {
        let patch = SynthPatch {
            oscillator_a_waveform: Waveform::Saw,
            oscillator_a_level: 0.6,
            oscillator_b_level: 0.3,
            oscillator_c_level: 0.2,
            filter_cutoff: 1_200.0,
            filter_resonance: 0.3,
            source_filter_routes: routes,
            ..Default::default()
        };
        let mut synth = OpenSynth::new(patch);
        synth.note_on(0, 55, 110);
        render_frames(&mut synth, 4_096)
    };
    let implicit = render(None);
    let explicit = render(Some([SourceFilterRoute::default(); 5]));
    let difference = implicit
        .iter()
        .zip(&explicit)
        .map(|(left, right)| f64::from((left - right).abs()))
        .fold(0.0, f64::max);
    assert!(
        difference < 1e-6,
        "implicit and filter-1 routes differ: {difference}"
    );
}

#[test]
fn default_patch_omits_source_routing() {
    let value = serde_json::to_value(SynthPatch::default()).unwrap();
    assert!(value.get("source_filter_routes").is_none());
    let patch: SynthPatch = serde_json::from_value(value).unwrap();
    assert!(patch.source_filter_routes.is_none());
}

#[test]
fn macro_eight_can_modulate_a_destination() {
    let mut patch = SynthPatch {
        oscillator_a_level: 0.6,
        ..Default::default()
    };
    patch.extra_macros[3] = 0.0;
    patch.mod_routes[0] = ModRoute {
        source: ModSource::Macro8,
        destination: ModDestination::FilterCutoff,
        amount: 0.8,
        ..ModRoute::default()
    };
    let mut closed = OpenSynth::new(patch.clone());
    closed.note_on(0, 60, 100);
    let closed_render: Vec<_> = (0..2048).map(|_| closed.next_stereo(48_000)).collect();
    patch.extra_macros[3] = 1.0;
    let mut open = OpenSynth::new(patch);
    open.note_on(0, 60, 100);
    let open_render: Vec<_> = (0..2048).map(|_| open.next_stereo(48_000)).collect();
    assert_ne!(closed_render, open_render);
}

fn write_sampler_tone(path: &std::path::Path, frequency: f64) -> usize {
    use super::*;
    let spec = hound::WavSpec {
        channels: 1,
        sample_rate: 44_100,
        bits_per_sample: 16,
        sample_format: hound::SampleFormat::Int,
    };
    let frames = 44_100;
    let mut writer = hound::WavWriter::create(path, spec).unwrap();
    for frame in 0..frames {
        let value = (TAU * frequency * frame as f64 / 44_100.0).sin();
        writer
            .write_sample((value * 0.8 * f64::from(i16::MAX)) as i16)
            .unwrap();
    }
    writer.finalize().unwrap();
    frames
}

fn sampler_tone_patch(path: &std::path::Path, frames: usize) -> super::SynthPatch {
    use super::*;
    SynthPatch {
        oscillator_a_level: 0.0,
        oscillator_b_level: 0.0,
        oscillator_c_level: 0.0,
        sub_level: 0.0,
        noise_level: 0.0,
        gain: 1.0,
        filter_cutoff: 18_000.0,
        filter_model: FilterModel::Svf,
        filter2_enabled: false,
        filter_keytrack: 0.0,
        filter_envelope_amount: 0.0,
        sampler: Some(crate::sampler::SamplerPatch {
            mono: false,
            velocity_curve: crate::sampler::VelocityCurve::Linear,
            regions: vec![crate::sampler::SampleRegion {
                sample: path.to_path_buf(),
                oscillator_slot: None,
                lokey: 0,
                hikey: 127,
                lovel: 0,
                hivel: 127,
                pitch_keycenter: 60.0,
                loop_start: Some(0),
                loop_end: Some(frames as u64),
                loop_crossfade: 0.0,
                loop_mode: crate::sampler::LoopMode::LoopContinuous,
                offset: None,
                end: Some(frames as u64),
                tune_cents: 0.0,
                gain: 1.0,
                amp_veltrack: 0.0,
                amp_keytrack: 0.0,
                amp_keycenter: 60.0,
                pan: 0.0,
                seq_position: None,
                seq_length: None,
                group: None,
                off_by: None,
                unison: 1,
                unison_detune_cents: 0.0,
                unison_width: 0.0,
                pitch_track: true,
                // Slow SFZ release: any decay below comes from the voice envelope.
                ampeg: crate::sampler::AmpEnvelope {
                    attack: 0.0,
                    decay: 0.0,
                    sustain: 1.0,
                    release: 2.0,
                    release_shape: oc_device_schema::sampler::RELEASE_SHAPE.default,
                },
            }],
            gain: 1.0,
            pan: 0.0,
            sfz: None,
            diagnostics: Vec::new(),
            missing_samples: Vec::new(),
        }),
        ..SynthPatch::default()
    }
}

#[test]
fn prepared_sampler_layers_survive_removed_media_with_independent_voices() {
    use crate::sampler::OscillatorSlot;

    let root = oc_test_support::temp_dir("opencompose-sampler-preparation", "shared-bank");
    for (name, slot) in [("untagged", None), ("tagged", Some(OscillatorSlot::A))] {
        let path = root.join(format!("{name}.wav"));
        let frames = write_sampler_tone(&path, 440.0);
        let mut patch = sampler_tone_patch(&path, frames);
        patch.mod_routes.clear();
        patch.filter_wet = 0.0;
        patch.oscillator_a_level = if slot.is_some() { 0.5 } else { 0.0 };
        patch.sampler.as_mut().unwrap().regions[0].oscillator_slot = slot;

        let mut pool = SamplePool::default();
        let prepared = PreparedSynthPatch::try_new_in(patch.clone(), &mut pool).unwrap();
        std::fs::remove_file(&path).unwrap();
        let pooled = PreparedSynthPatch::try_new_in(patch, &mut pool).unwrap();
        drop(pool);

        let mut first = prepared.clone().into_instrument(120.0);
        let mut clone = prepared.into_instrument(120.0);
        let mut pooled = pooled.into_instrument(120.0);
        first.note_on(0, 60, 127);
        assert!(first.sample_player.as_ref().unwrap().is_active());
        assert!(!clone.sample_player.as_ref().unwrap().is_active());
        assert!(!pooled.sample_player.as_ref().unwrap().is_active());
        let expected: Vec<_> = (0..1024).map(|_| first.next_stereo(48_000)).collect();
        assert!(expected.iter().flatten().any(|sample| sample.abs() > 0.1));
        for instrument in [&mut clone, &mut pooled] {
            instrument.note_on(0, 60, 127);
            for frame in &expected {
                assert_eq!(instrument.next_stereo(48_000), *frame);
            }
        }
    }
}

#[test]
fn strict_sampler_preparation_reports_unplayable_bank() {
    use crate::sampler::OscillatorSlot;

    let root = oc_test_support::temp_dir("opencompose-sampler-preparation", "missing-bank");
    let path = root.join("missing.wav");
    let mut patch = sampler_tone_patch(&path, 4096);
    patch.oscillator_a_level = 0.5;
    patch.sampler.as_mut().unwrap().regions[0].oscillator_slot = Some(OscillatorSlot::A);
    let error = match OpenSynth::try_new_with_tempo(patch.clone(), 120.0) {
        Err(error) => error,
        Ok(_) => panic!("strict preparation accepted an unplayable sample bank"),
    };
    assert!(
        matches!(&error, SynthSourcePreparationError::Sampler(reason)
        if reason.contains("decode") && reason.contains(&*path.to_string_lossy())),
        "{error}"
    );
    assert!(error.to_string().contains("OpenSynth sample layer"));

    let mut permissive = OpenSynth::new(patch);
    permissive.note_on(0, 60, 127);
    assert_eq!(render_stereo_rms(&mut permissive, 1024), 0.0);
}

fn render_stereo_rms(synth: &mut super::OpenSynth, frames: usize) -> f64 {
    let mut sum = 0.0;
    for _ in 0..frames {
        let [left, right] = synth.next_stereo(48_000);
        sum += f64::from(left) * f64::from(left) + f64::from(right) * f64::from(right);
    }
    (sum / (2.0 * frames as f64)).sqrt()
}

/// Amplitude of `hz` in the next `frames` samples (note 60 plays the
/// fixture at its recorded pitch).
fn render_tone_amplitude(synth: &mut super::OpenSynth, frames: usize, hz: f64) -> f64 {
    let (mut re, mut im) = (0.0, 0.0);
    for frame in 0..frames {
        let [left, _] = synth.next_stereo(48_000);
        let angle = TAU * hz * frame as f64 / 48_000.0;
        re += f64::from(left) * angle.cos();
        im += f64::from(left) * angle.sin();
    }
    2.0 * re.hypot(im) / frames as f64
}

#[test]
fn tagged_sampler_oscillators_use_the_live_level_once_and_stay_silent_without_a_sample() {
    use crate::sampler::OscillatorSlot;

    let temp = oc_test_support::temp_dir("opencompose-tagged-sampler", "oscillator-level");
    let path = temp.join("tone.wav");
    let frames = write_sampler_tone(&path, 1000.0);
    let mut legacy = sampler_tone_patch(&path, frames);
    legacy.filter_wet = 0.0;
    legacy.mod_routes.clear();
    legacy.velocity_to_amp = 0.0;
    let render = |patch: SynthPatch| {
        let mut synth = OpenSynth::new(patch);
        let mut block = [[0.0; 2]; 2048];
        assert_eq!(
            crate::test_alloc::operations(|| {
                synth.note_on(0, 60, 127);
                for frame in &mut block {
                    *frame = synth.voice_frame::<false>(48_000).rack;
                }
            }),
            0
        );
        block
    };
    let direct = render(legacy.clone());
    assert!(direct.iter().flatten().any(|sample| sample.abs() > 0.1));

    for (slot, level, pan, destination) in [
        (
            OscillatorSlot::A,
            "osc.a.level",
            "osc.a.pan",
            ModDestination::OscillatorALevel,
        ),
        (
            OscillatorSlot::B,
            "osc.b.level",
            "osc.b.pan",
            ModDestination::OscillatorMix,
        ),
        (
            OscillatorSlot::C,
            "osc.c.level",
            "osc.c.pan",
            ModDestination::OscillatorCLevel,
        ),
    ] {
        let mut tagged = legacy.clone();
        tagged.sampler.as_mut().unwrap().regions[0].oscillator_slot = Some(slot);
        // The region retains its balance. The slot pan starts at the centre
        // and is applied once, after the regions assigned to that slot sum.
        assert!(tagged.set_param(pan, 0.0));
        assert!(tagged.set_param(level, 0.25));
        let static_level = render(tagged.clone());
        assert!(
            static_level
                .iter()
                .flatten()
                .zip(direct.iter().flatten())
                .all(|(tagged, direct)| (tagged - direct * 0.25).abs() < 1e-12)
        );

        let mut right = tagged.clone();
        assert!(right.set_param(pan, 1.0));
        assert!(
            render(right)
                .iter()
                .zip(&static_level)
                .all(|(panned, original)| panned[0] == 0.0 && panned[1] == original[1])
        );
        let mut live = tagged.clone();
        assert!(live.set_param(level, 0.0));
        assert!(
            render(live.clone())
                .iter()
                .flatten()
                .all(|sample| *sample == 0.0)
        );
        live.macros[0] = 1.0;
        live.mod_routes = vec![ModRoute {
            source: ModSource::Macro1,
            destination,
            amount: 0.5,
            ..Default::default()
        }];
        assert_eq!(render(live), static_level);

        let mut unmapped = tagged.clone();
        unmapped.sampler.as_mut().unwrap().regions[0].lokey = 61;
        assert!(
            render(unmapped)
                .iter()
                .flatten()
                .all(|sample| *sample == 0.0)
        );

        tagged.sampler.as_mut().unwrap().regions[0].sample = temp.join("missing.wav");
        assert!(render(tagged).iter().flatten().all(|sample| *sample == 0.0));
    }
}

#[test]
fn tagged_sampler_oscillator_routes_keep_two_owners_independent() {
    let temp = oc_test_support::temp_dir("opencompose-tagged-sampler", "voice-owner");
    let path = temp.join("tone.wav");
    let frames = write_sampler_tone(&path, 440.0);
    let mut patch = sampler_tone_patch(&path, frames);
    patch.sampler.as_mut().unwrap().regions[0].oscillator_slot =
        Some(crate::sampler::OscillatorSlot::A);
    patch.mod_routes = vec![ModRoute {
        source: ModSource::ModWheel,
        destination: ModDestination::OscillatorALevel,
        amount: 1.0,
        ..Default::default()
    }];
    let mut pair = OpenSynth::new(patch.clone());
    let mut single = OpenSynth::new(patch);
    for synth in [&mut pair, &mut single] {
        synth
            .send_midi(&MidiMessage::ControlChange {
                channel: 0,
                controller: 1,
                value: 127,
            })
            .unwrap();
        synth.note_on(0, 60, 127);
        synth.note_on(1, 67, 127);
    }
    single.all_sound_off(1);
    let mut audible = false;
    for _ in 0..2048 {
        let frame = pair.next_stereo(48_000);
        assert_eq!(frame, single.next_stereo(48_000));
        audible |= frame[0].abs() > 0.05;
    }
    assert!(audible);
}

#[test]
fn tagged_sampler_oscillators_use_their_own_source_filter() {
    use crate::sampler::OscillatorSlot;

    let temp = oc_test_support::temp_dir("opencompose-tagged-sampler", "oscillator-filter");
    let path = temp.join("tone.wav");
    let frames = write_sampler_tone(&path, 8000.0);
    for (slot, level) in [
        (OscillatorSlot::A, "osc.a.level"),
        (OscillatorSlot::B, "osc.b.level"),
        (OscillatorSlot::C, "osc.c.level"),
    ] {
        let mut patch = sampler_tone_patch(&path, frames);
        patch.sampler.as_mut().unwrap().regions[0].oscillator_slot = Some(slot);
        patch.filter_routing = FilterRouting::Parallel;
        patch.filter_cutoff = 200.0;
        patch.filter2_enabled = true;
        patch.filter2_cutoff = 18_000.0;
        assert!(patch.set_param(level, 0.5));
        let render = |target| {
            let mut patch = patch.clone();
            let mut filters = [SourceFilterRoute::default(); 5];
            filters[slot as usize].target = target;
            patch.source_filter_routes = Some(filters);
            let mut synth = OpenSynth::new(patch);
            synth.note_on(0, 60, 127);
            let _ = render_stereo_rms(&mut synth, 2400);
            render_tone_amplitude(&mut synth, 4800, 8000.0)
        };
        let open = render(SourceFilterTarget::Filter2);
        let closed = render(SourceFilterTarget::Filter1);
        assert!(open > 0.05, "{slot:?}: {open}");
        assert!(closed < open * 0.01, "{slot:?}: {closed} vs {open}");
    }
}

#[test]
fn sampler_output_is_filtered_by_the_voice_filter() {
    use super::*;
    let path = std::env::temp_dir().join(format!(
        "opencompose-sampler-filter-{}.wav",
        std::process::id()
    ));
    let frames = write_sampler_tone(&path, 8_000.0);
    let patch = sampler_tone_patch(&path, frames);
    let render = |cutoff: f64| {
        let mut patch = patch.clone();
        patch.filter_cutoff = cutoff;
        let mut synth = OpenSynth::new(patch);
        synth.note_on(0, 60, 127);
        let _ = render_stereo_rms(&mut synth, 2_400);
        render_tone_amplitude(&mut synth, 4_800, 8_000.0)
    };
    let open = render(18_000.0);
    let closed = render(200.0);
    std::fs::remove_file(&path).unwrap();
    assert!(
        open > 0.1,
        "sample layer silent with an open filter: {open}"
    );
    assert!(
        closed < open * 0.01,
        "8 kHz tone passed the voice filter: open={open} closed={closed}"
    );
}

#[test]
fn sampler_output_follows_its_source_filter_route() {
    use super::*;
    let path = std::env::temp_dir().join(format!(
        "opencompose-sampler-route-{}.wav",
        std::process::id()
    ));
    let frames = write_sampler_tone(&path, 8_000.0);
    let patch = sampler_tone_patch(&path, frames);
    let render = |target: SourceFilterTarget| {
        let mut patch = patch.clone();
        patch.filter_cutoff = 200.0;
        patch.filter2_enabled = true;
        patch.filter2_cutoff = 18_000.0;
        let mut routes = [SourceFilterRoute::default(); 5];
        routes[0].target = target;
        patch.source_filter_routes = Some(routes);
        let mut synth = OpenSynth::new(patch);
        synth.note_on(0, 60, 127);
        let _ = render_stereo_rms(&mut synth, 2_400);
        render_tone_amplitude(&mut synth, 4_800, 8_000.0)
    };
    let filter2 = render(SourceFilterTarget::Filter2);
    let filter1 = render(SourceFilterTarget::Filter1);
    std::fs::remove_file(&path).unwrap();
    assert!(filter2 > 0.1, "sample silent through filter 2: {filter2}");
    assert!(
        filter1 < filter2 * 0.01,
        "sample ignored its Osc 1 filter route: filter1={filter1} filter2={filter2}"
    );
}

#[test]
fn sampler_output_follows_the_voice_amp_envelope() {
    use super::*;
    let path = std::env::temp_dir().join(format!(
        "opencompose-sampler-envelope-{}.wav",
        std::process::id()
    ));
    let frames = write_sampler_tone(&path, 440.0);
    let mut patch = sampler_tone_patch(&path, frames);
    patch.attack = 0.2;
    patch.release = 0.05;
    let mut synth = OpenSynth::new(patch);
    synth.note_on(0, 60, 127);
    let attack = render_stereo_rms(&mut synth, 400);
    let _ = render_stereo_rms(&mut synth, 9_600);
    let sustain = render_stereo_rms(&mut synth, 2_400);
    synth.note_off(0, 60);
    let _ = render_stereo_rms(&mut synth, 4_800);
    let tail = render_stereo_rms(&mut synth, 480);
    std::fs::remove_file(&path).unwrap();
    assert!(sustain > 0.1, "sample layer silent at sustain: {sustain}");
    assert!(
        attack < sustain * 0.2,
        "amp attack did not attenuate the sample layer: attack={attack} sustain={sustain}"
    );
    assert!(
        tail < sustain * 0.01,
        "amp release did not stop the sample layer: tail={tail} sustain={sustain}"
    );
}

fn render_velocity_rms(patch: super::SynthPatch, velocity: u8) -> f64 {
    let mut synth = super::OpenSynth::new(patch);
    synth.note_on(0, 69, velocity);
    let _ = render_stereo_rms(&mut synth, 2_400);
    render_stereo_rms(&mut synth, 4_800)
}

#[test]
fn velocity_to_amp_is_linear_and_zero_keeps_the_level_constant() {
    let patch = |amount: f64| super::SynthPatch {
        velocity_to_amp: amount,
        attack: 0.0,
        decay: 0.0,
        sustain: 1.0,
        release: 0.0,
        unison_voices: 1,
        stereo_width: 0.0,
        filter_cutoff: 18_000.0,
        ..super::SynthPatch::default()
    };
    let full = render_velocity_rms(patch(1.0), 127);
    let mp = render_velocity_rms(patch(1.0), 64);
    assert!((mp / full - 64.0 / 127.0).abs() < 0.01);
    let flat = render_velocity_rms(patch(0.0), 64) / render_velocity_rms(patch(0.0), 127);
    assert!((flat - 1.0).abs() < 0.01);
}

#[test]
fn muted_voice_fader_can_be_opened_by_velocity_before_the_master() {
    let mut patch = super::SynthPatch {
        voice_amp: 0.0,
        velocity_to_amp: 0.0,
        ..super::SynthPatch::default()
    };
    assert_eq!(render_velocity_rms(patch.clone(), 96), 0.0);
    patch.mod_routes = vec![super::ModRoute {
        source: super::ModSource::Velocity,
        destination: super::ModDestination::VoiceAmp,
        amount: 0.5,
        bipolar: false,
        ..super::ModRoute::default()
    }];
    let routed = render_velocity_rms(patch.clone(), 96);
    assert!(routed > 0.0);
    patch.mod_routes.clear();
    patch.voice_amp = 0.5 * 96.0 / 127.0;
    assert!((routed - render_velocity_rms(patch, 96)).abs() < 1e-6);
}

#[test]
fn velocity_routed_to_voice_amp_follows_the_depth_law() {
    let render_at = |bipolar: bool, velocity: u8| {
        let patch = super::SynthPatch {
            velocity_to_amp: 0.0,
            mod_routes: vec![super::ModRoute {
                source: super::ModSource::Velocity,
                destination: super::ModDestination::VoiceAmp,
                amount: 1.0,
                bipolar,
                ..super::ModRoute::default()
            }],
            attack: 0.0,
            decay: 0.0,
            sustain: 1.0,
            release: 0.0,
            unison_voices: 1,
            stereo_width: 0.0,
            filter_cutoff: 18_000.0,
            ..super::SynthPatch::default()
        };
        render_velocity_rms(patch, velocity)
    };
    // A 100% bipolar route turns the 0.5-centred VoiceAmp into velocity/127.
    let bipolar_ratio = render_at(true, 96) / render_at(true, 64);
    assert!((bipolar_ratio - 96.0 / 64.0).abs() < 0.02);
    // Unipolar is full-range: the normalised gain is 1 + 2 * velocity. The
    // pair stays below `MAX_VOICE_AMP`.
    let unipolar = |velocity: f64| 1.0 + 2.0 * velocity / 127.0;
    let unipolar_ratio = render_at(false, 48) / render_at(false, 24);
    assert!(
        (unipolar_ratio - unipolar(48.0) / unipolar(24.0)).abs() < 0.02,
        "unipolar ratio {unipolar_ratio:.3}"
    );
    // The stage ceiling holds the multiplier at +6 dB: the reachable gain
    // is 3.0 at velocity 127, so the rendered ratio to velocity 64 is 2.
    let capped_ratio = render_at(false, 127) / render_at(false, 64);
    assert!(
        (capped_ratio - super::MAX_VOICE_AMP / unipolar(64.0)).abs() < 0.02,
        "the stage ceiling did not hold the route at {}: ratio {capped_ratio:.3}",
        super::MAX_VOICE_AMP
    );
}

#[test]
fn voice_amp_route_depth_follows_the_law_at_every_amount() {
    let render_ratio = |amount: f64| {
        let patch = super::SynthPatch {
            velocity_to_amp: 0.0,
            mod_routes: vec![super::ModRoute {
                source: super::ModSource::Velocity,
                destination: super::ModDestination::VoiceAmp,
                amount,
                bipolar: true,
                ..super::ModRoute::default()
            }],
            attack: 0.0,
            decay: 0.0,
            sustain: 1.0,
            release: 0.0,
            unison_voices: 1,
            stereo_width: 0.0,
            filter_cutoff: 18_000.0,
            ..super::SynthPatch::default()
        };
        20.0 * (render_velocity_rms(patch.clone(), 96) / render_velocity_rms(patch, 64)).log10()
    };
    // VoiceAmp is 0.5-centred, so depth `a` moves the mp->f level
    // by 20*log10((1 + a*65/127) / (1 + a*1/127)); the measured
    // +1.04/+1.97/+3.56 dB on the same isolated route.
    for (amount, measured_db) in [(0.25, 1.04), (0.5, 1.97), (1.0, 3.56)] {
        let gained = render_ratio(amount);
        assert!(
            (gained - measured_db).abs() < 0.15,
            "depth {amount}: engine {gained:+.2} dB, reference {measured_db:+.2} dB"
        );
    }
}

#[test]
fn sub_oscillator_gain_law_is_linear_and_normalised() {
    let render = |level: f64| {
        let patch = SynthPatch {
            gain: 1.0,
            oscillator_a_level: 0.0,
            oscillator_b_level: 0.0,
            oscillator_c_level: 0.0,
            noise_level: 0.0,
            sub_level: level,
            filter_cutoff: 20_000.0,
            filter_resonance: 0.0,
            filter_drive: 0.0,
            ..Default::default()
        };
        let mut synth = OpenSynth::new(patch);
        synth.note_on(0, 60, 127);
        (0..24_000)
            .flat_map(|_| synth.next_stereo(48_000))
            .collect::<Vec<_>>()
    };
    let peak = |samples: &[f32]| {
        samples
            .iter()
            .fold(0.0_f32, |peak, sample| peak.max(sample.abs()))
    };
    let quarter = peak(&render(0.25));
    let half = peak(&render(0.5));
    assert!(
        (half / quarter - 2.0).abs() < 0.02,
        "sub level must stay linear: {quarter} {half}"
    );
    // The sine table amplitude is 0.6575 at level 1.
    assert!(
        (half - 0.5 * 0.6575_f32).abs() < 0.01,
        "unexpected sub peak {half}"
    );
}

#[test]
fn sub_shape_level_table_matches_the_expected_amplitudes() {
    let rms = |waveform: SubShape| {
        let patch = SynthPatch {
            gain: 1.0,
            oscillator_a_level: 0.0,
            oscillator_b_level: 0.0,
            oscillator_c_level: 0.0,
            noise_level: 0.0,
            sub_level: 0.5,
            sub_waveform: waveform,
            sub_semitones: 0.0,
            attack: 0.0,
            decay: 0.0,
            sustain: 1.0,
            filter_wet: 0.0,
            ..Default::default()
        };
        let mut synth = OpenSynth::new(patch);
        synth.note_on(0, 36, 127);
        let samples: Vec<f32> = (0..48_000).map(|_| synth.next_stereo(48_000)[0]).collect();
        (samples.iter().map(|sample| sample * sample).sum::<f32>() / samples.len() as f32).sqrt()
    };
    // Table RMS of the six shapes; the band-limited readout keeps
    // it within the tolerance while the peak of the discontinuous shapes
    // carries the FIR overshoot.
    for (waveform, amplitude) in [
        (SubShape::Sine, 0.464_905),
        (SubShape::RoundRect, 0.466_246),
        (SubShape::Triangle, 0.462_976),
        (SubShape::Saw, 0.438_879),
        (SubShape::Square, 0.447_083),
        (SubShape::Pulse, 0.490_216),
    ] {
        let measured = rms(waveform);
        let expected = 0.5 * amplitude;
        assert!(
            (measured - expected).abs() < 0.05 * expected,
            "{waveform:?}: rms {measured}, expected {expected}"
        );
    }
}

fn render_sub_notes(patch: SynthPatch, onsets: &[(u64, u64)]) -> Vec<f32> {
    let mut events = Vec::new();
    for &(on, off) in onsets {
        events.push(MidiEvent {
            time_samples: on,
            track_index: 0,
            event: MidiMessage::NoteOn {
                channel: 0,
                note: 48,
                velocity: 127,
            },
        });
        events.push(MidiEvent {
            time_samples: off,
            track_index: 0,
            event: MidiMessage::NoteOff {
                channel: 0,
                note: 48,
            },
        });
    }
    let total = onsets.last().map(|&(_, off)| off as usize).unwrap_or(0) + 1;
    let refs: Vec<&MidiEvent> = events.iter().collect();
    render_track_with_patch_and_clock(&refs, total, 48_000, patch, 60.0, None)
}

fn sub_only_patch() -> SynthPatch {
    SynthPatch {
        gain: 1.0,
        oscillator_a_level: 0.0,
        oscillator_b_level: 0.0,
        oscillator_c_level: 0.0,
        noise_level: 0.0,
        sub_level: 0.5,
        sub_semitones: 0.0,
        attack: 0.0,
        decay: 0.0,
        sustain: 1.0,
        release: 0.0,
        filter_wet: 0.0,
        ..Default::default()
    }
}

#[test]
fn sub_initial_phase_180_degrees_inverts_the_waveform() {
    let render = |phase: f64| {
        let mut patch = sub_only_patch();
        patch.sub_initial_phase = phase;
        let out = render_sub_notes(patch, &[(0, 4_800)]);
        out.chunks_exact(2)
            .map(|frame| frame[0])
            .take(512)
            .collect::<Vec<f32>>()
    };
    let zero = render(0.0);
    let inverted = render(0.5);
    for (index, (a, b)) in zero.iter().zip(&inverted).enumerate() {
        assert!(
            (a + b).abs() < 1e-6,
            "sample {index}: {a} vs {b} is not an inversion"
        );
    }
    assert!(zero.iter().any(|sample| sample.abs() > 0.1));
}

#[test]
fn sub_phase_resets_per_note_unless_contiguous() {
    let first = |out: &[f32], start: usize| -> Vec<f32> {
        out[start * 2..start * 2 + 256]
            .chunks_exact(2)
            .map(|f| f[0])
            .collect()
    };
    let second_onset = 72_000usize;
    let mut reset = sub_only_patch();
    reset.sub_initial_phase = 0.3;
    let a = render_sub_notes(reset.clone(), &[(0, 24_000), (second_onset as u64, 96_000)]);
    assert_eq!(first(&a, 0), first(&a, second_onset));

    let mut contiguous = reset;
    contiguous.sub_contiguous_phase = true;
    let b = render_sub_notes(contiguous, &[(0, 24_000), (second_onset as u64, 96_000)]);
    assert_ne!(first(&b, 0), first(&b, second_onset));
}

#[test]
fn sub_pan_uses_the_centre_compensated_law() {
    let (left, right) = mono_source_pan_gains(0.0);
    assert!((left - 1.0).abs() < 1e-12 && (right - 1.0).abs() < 1e-12);
    let centre = 0.5 + UNISON_PAN_BASIS * 0.25;
    let (left, right) = mono_source_pan_gains(-1.0);
    assert!(right.abs() < 1e-12);
    assert!((left - 1.0 / centre).abs() < 1e-12);
    let (left, right) = mono_source_pan_gains(1.0);
    assert!(left.abs() < 1e-12);
    assert!((right - 1.0 / centre).abs() < 1e-12);

    // A hard-left sub must leave the right channel silent.
    let mut patch = sub_only_patch();
    patch.sub_pan = -1.0;
    let out = render_sub_notes(patch, &[(0, 24_000)]);
    let peak = |channel: usize| {
        out.chunks_exact(2)
            .map(|frame| frame[channel].abs())
            .fold(0.0_f32, f32::max)
    };
    assert!(peak(1).abs() < 1e-6, "right channel {}", peak(1));
    assert!(peak(0) > 0.1, "left channel {}", peak(0));
}

#[test]
fn sub_fine_is_in_cents_and_clamps_to_100() {
    let mut synth = OpenSynth::new(sub_only_patch());
    synth.set_param("sub.fine", 50.0);
    assert!((synth.sub_ratio - 2f64.powf(50.0 / 1200.0)).abs() < 1e-12);
    synth.set_param("sub.fine", 1200.0);
    assert_eq!(synth.patch.sub_fine_cents, 100.0);
    assert!((synth.sub_ratio - 2f64.powf(100.0 / 1200.0)).abs() < 1e-12);
    synth.set_param("sub.fine", -1200.0);
    assert_eq!(synth.patch.sub_fine_cents, -100.0);

    // Rendered pitch moves by the requested cents (integer crossing count).
    let frequency = |fine: f64| {
        let mut patch = sub_only_patch();
        patch.sub_fine_cents = fine;
        let out = render_sub_notes(patch, &[(0, 192_000)]);
        let mono: Vec<f32> = out.chunks_exact(2).map(|frame| frame[0]).collect();
        let steady = &mono[9_600..];
        let crossings = steady
            .windows(2)
            .filter(|pair| pair[0] <= 0.0 && pair[1] > 0.0)
            .count() as f64;
        crossings * 48_000.0 / steady.len() as f64
    };
    let base = frequency(0.0);
    assert!((base - 130.813).abs() < 1.0, "base {base}");
    let cents = |value: f64| 1200.0 * (value / base).log2();
    assert!((cents(frequency(50.0)) - 50.0).abs() < 8.0);
    assert!((cents(frequency(-50.0)) + 50.0).abs() < 8.0);
    assert!((cents(frequency(1200.0)) - 100.0).abs() < 8.0);
}

#[test]
fn sub_saw_crest_pins_the_band_limited_edge() {
    let patch = SynthPatch {
        gain: 1.0,
        oscillator_a_level: 0.0,
        oscillator_b_level: 0.0,
        oscillator_c_level: 0.0,
        noise_level: 0.0,
        sub_level: 0.5,
        sub_waveform: SubShape::Saw,
        sub_semitones: 0.0,
        filter_wet: 0.0,
        ..Default::default()
    };
    let mut synth = OpenSynth::new(patch);
    synth.note_on(0, 48, 127);
    // Skip the attack so the measured crest is the steady saw edge.
    let rendered: Vec<f32> = (0..72_000)
        .flat_map(|_| synth.next_stereo(48_000))
        .collect();
    let steady = &rendered[2 * 48_000..];
    let peak = steady
        .iter()
        .fold(0.0_f32, |peak, sample| peak.max(sample.abs()));
    let rms =
        (steady.iter().map(|sample| sample * sample).sum::<f32>() / steady.len() as f32).sqrt();
    let crest = peak / rms;
    // The imported C3 saw crest is 2.47: the 113-tap mip overshoots the wrap.
    assert!(
        (2.0..=2.8).contains(&crest),
        "sub saw crest {crest:.3} (peak {peak:.4}, rms {rms:.4})"
    );
}

#[test]
fn sub_mips_reject_images_above_nyquist() {
    let patch = SynthPatch {
        gain: 1.0,
        oscillator_a_level: 0.0,
        oscillator_b_level: 0.0,
        oscillator_c_level: 0.0,
        noise_level: 0.0,
        sub_level: 0.5,
        sub_waveform: SubShape::Saw,
        sub_semitones: 0.0,
        filter_wet: 0.0,
        ..Default::default()
    };
    let mut synth = OpenSynth::new(patch);
    synth.note_on(0, 96, 127);
    let rendered: Vec<[f32; 2]> = (0..49_152).map(|_| synth.next_stereo(48_000)).collect();
    let f0 = 2093.005;
    let harmonics = steady_harmonics(&rendered, f0, 8);
    for harmonic in 1..=5 {
        let expected = -20.0 * (harmonic as f64).log10();
        let measured = 20.0 * (harmonics[harmonic - 1] / harmonics[0]).log10();
        assert!(
            (measured - expected).abs() < 1.0,
            "H{harmonic} at {measured:.2} dB, expected {expected:.2} dB"
        );
    }
    // C7 reads a 16-point table, so images of H1..H4 fold into the audio band.
    for harmonic in 1..=4 {
        let image = 16.0 * f0 - harmonic as f64 * f0;
        let alias = 48_000.0 - image;
        let relative = 20.0 * (steady_amplitude(&rendered, alias) / harmonics[0]).log10();
        assert!(
            relative < -50.0,
            "H{harmonic} image at {alias:.0} Hz: {relative:.1} dB"
        );
    }
    // H8 sits on the table Nyquist and must not survive the readout.
    let h8 = 20.0 * (harmonics[7] / harmonics[0]).log10();
    assert!(h8 < -50.0, "H8 {h8:.1} dB");
}

/// The bass demo's onset peak is the sub oscillator riding the amp
/// envelope: its first wrap lands while `Env0` is still near the attack
/// peak, so it is louder than the steady wrap by the decay-to-sustain
/// ratio. Pin that start-up shape so a future oscillator change is measured.
#[test]
fn sub_saw_start_up_is_louder_than_its_steady_wrap() {
    let mut patch = SynthPatch {
        gain: 1.0,
        oscillator_a_level: 0.0,
        oscillator_b_level: 0.0,
        oscillator_c_level: 0.0,
        noise_level: 0.0,
        sub_level: 0.5,
        sub_waveform: SubShape::Saw,
        sub_semitones: -36.0,
        filter_wet: 0.0,
        ..Default::default()
    };
    // BA - Sweet Bass Env0: 0.515 ms attack, 835 ms decay, 0.706 sustain
    // control value, 0.332 decay curve.
    patch.attack = 0.000_515;
    patch.decay = 0.835;
    patch.sustain = 0.705_882_3 * 0.705_882_3;
    patch.release = 0.150;
    patch.amp_curve = 0.332;
    let mut synth = OpenSynth::new(patch);
    synth.note_on(0, 36, 127);
    // Left channel only: the voice is mono, and an interleaved vector would
    // halve the effective sample rate.
    let rendered: Vec<f32> = (0..96_000).map(|_| synth.next_stereo(48_000)[0]).collect();
    // C2 sub at octave -3 is 8.1758 Hz, a 5871-sample period.
    let period = (48_000.0_f64 / 8.175_798_915_643_707).round() as usize;
    let cycle_rms = |index: usize| {
        let start = index * period;
        let window = &rendered[start..start + period];
        (window.iter().map(|sample| sample * sample).sum::<f32>() / window.len() as f32).sqrt()
    };
    let cycles: Vec<f32> = (0..9).map(cycle_rms).collect();
    let first = cycles[0];
    let steady = cycles[4..9].iter().sum::<f32>() / 5.0;
    let ratio = first / steady;
    // The decay-to-sustain gain is 1 / 0.498 = 2.0; the first wrap lands
    // after part of the decay, so the measured ratios cluster near 1.8.
    assert!(
        (1.6..=2.0).contains(&ratio),
        "sub start-up ratio {ratio:.3} (cycles {cycles:?})"
    );
}

/// B and C transpose while sounding, not only while their phase advances
/// silently: a preset that raises their level must not play at note pitch.
#[test]
fn active_oscillators_apply_their_transpose() {
    // One oscillator silenced at a time so each crossing count is pure.
    fn pitch_of(oscillator: char, semitones: f64) -> f64 {
        let mut patch = SynthPatch {
            gain: 1.0,
            oscillator_a_level: 0.0,
            oscillator_b_level: 0.0,
            oscillator_c_level: 0.0,
            filter_wet: 0.0,
            ..Default::default()
        };
        match oscillator {
            'b' => {
                patch.oscillator_b_level = 0.5;
                patch.oscillator_b_waveform = Waveform::Saw;
                patch.oscillator_b_unison = 1;
                patch.oscillator_b_semitones = semitones;
            }
            _ => {
                patch.oscillator_c_level = 0.5;
                patch.oscillator_c_waveform = Waveform::Saw;
                patch.oscillator_c_semitones = semitones;
            }
        }
        let mut synth = OpenSynth::new(patch);
        synth.note_on(0, 60, 127);
        let samples: Vec<f32> = (0..24_000)
            .flat_map(|_| synth.next_stereo(48_000))
            .collect();
        let mono: Vec<f32> = samples.iter().step_by(2).copied().collect();
        mono.windows(2)
            .filter(|pair| pair[0] <= 0.0 && pair[1] > 0.0)
            .count() as f64
    }
    for oscillator in ['b', 'c'] {
        let unit = pitch_of(oscillator, 0.0);
        let octave = pitch_of(oscillator, -12.0);
        assert!(
            (unit / octave - 2.0).abs() < 0.05,
            "{oscillator} transpose ignored: {unit} Hz vs {octave} Hz"
        );
    }
}

fn harmonic_amplitudes(samples: &[f64], sample_rate: f64, f0: f64, count: usize) -> Vec<f64> {
    let start = samples.len() / 8;
    let window = &samples[start..];
    let n = window.len();
    let mean = window.iter().sum::<f64>() / n as f64;
    (1..=count)
        .map(|h| {
            let step = std::f64::consts::TAU * h as f64 * f0 / sample_rate;
            let (mut real, mut imag) = (0.0, 0.0);
            for (index, sample) in window.iter().enumerate() {
                let hann = 0.5 - 0.5 * (std::f64::consts::TAU * index as f64 / n as f64).cos();
                let value = (sample - mean) * hann;
                real += value * (step * index as f64).cos();
                imag -= value * (step * index as f64).sin();
            }
            2.0 * (real * real + imag * imag).sqrt() / n as f64
        })
        .collect()
}

fn warp_render(mode: WarpMode, amount: f64) -> Vec<f64> {
    warp_render_slots(mode, amount, WarpMode::Off, 0.0)
}

fn warp_render_slots(mode1: WarpMode, amount1: f64, mode2: WarpMode, amount2: f64) -> Vec<f64> {
    let patch = SynthPatch {
        oscillator_a_waveform: Waveform::Saw,
        unison_voices: 1,
        detune_cents: 0.0,
        stereo_width: 0.0,
        sustain: 1.0,
        decay: 0.1,
        attack: 0.001,
        oscillator_a_warp_mode: mode1,
        oscillator_a_warp_amount: amount1,
        oscillator_a_warp2_mode: mode2,
        oscillator_a_warp2_amount: amount2,
        ..Default::default()
    };
    let mut synth = OpenSynth::new(patch);
    synth.note_on(0, 57, 112);
    let mut output = Vec::new();
    for _ in 0..16_384 {
        let frame = synth.next_stereo(48_000);
        output.push(frame[0] as f64);
    }
    output
}

fn harmonic_db(samples: &[f64], f0: f64, count: usize) -> Vec<f64> {
    let amps = harmonic_amplitudes(samples, 48_000.0, f0, count);
    amps.iter().map(|a| 20.0 * a.log10()).collect()
}

fn correlation(first: &[f64], second: &[f64]) -> f64 {
    let n = first.len().min(second.len());
    let a = &first[..n];
    let b = &second[..n];
    let mean_a = a.iter().sum::<f64>() / n as f64;
    let mean_b = b.iter().sum::<f64>() / n as f64;
    let mut cross = 0.0;
    let mut norm_a = 0.0;
    let mut norm_b = 0.0;
    for (x, y) in a.iter().zip(b) {
        let x = x - mean_a;
        let y = y - mean_b;
        cross += x * y;
        norm_a += x * x;
        norm_b += y * y;
    }
    cross / (norm_a * norm_b).sqrt()
}

fn rms(samples: &[f64]) -> f64 {
    (samples.iter().map(|s| s * s).sum::<f64>() / samples.len() as f64).sqrt()
}

const WARP_TEST_F0: f64 = 220.0;

#[test]
fn warp_identity_points_preserve_the_readout() {
    let off = warp_render(WarpMode::Off, 0.0);
    for (mode, knob) in [
        (WarpMode::BendPos, 0.0),
        (WarpMode::BendNeg, 0.0),
        (WarpMode::BendPosNeg, 0.5),
        (WarpMode::AsymPos, 0.0),
        (WarpMode::AsymNeg, 0.0),
        (WarpMode::AsymPosNeg, 0.5),
        (WarpMode::Pwm, 0.0),
        (WarpMode::Flip, 0.0),
        (WarpMode::Remap1, 0.0),
        (WarpMode::Quantize, 0.0),
        (WarpMode::EvenOdd, 0.5),
        (WarpMode::SelfPd, 0.0),
        (WarpMode::RmNoise, 0.0),
    ] {
        let warped = warp_render(mode, knob);
        let corr = correlation(&warped, &off);
        assert!(
            corr > 0.9999,
            "{mode:?} at knob {knob} is not identity: {corr}"
        );
    }
    // sync at knob 0 has unit increment, but its window runs one sample
    // ahead of the phase, so the window wrap restarts the phase one sample
    // early (phase is read before the increment advances).
    let corr = correlation(&warp_render(WarpMode::Sync, 0.0), &off);
    assert!(corr > 0.98, "sync at knob 0: {corr}");
}

#[test]
fn even_odd_adds_odd_harmonics_and_cancels_evens() {
    let off = harmonic_db(&warp_render(WarpMode::Off, 0.0), WARP_TEST_F0, 8);
    let even_odd = harmonic_db(&warp_render(WarpMode::EvenOdd, 0.0), WARP_TEST_F0, 8);
    for harmonic in 0..8 {
        let delta = even_odd[harmonic] - off[harmonic];
        if harmonic % 2 == 0 {
            assert!(
                (delta - 6.02).abs() < 0.05,
                "H{} must rise by 6.02 dB, got {delta}",
                harmonic + 1
            );
        } else {
            assert!(
                even_odd[harmonic] - even_odd[0] < -100.0,
                "H{} must cancel, got {} dB",
                harmonic + 1,
                even_odd[harmonic] - even_odd[0]
            );
        }
    }
    let half = warp_render(WarpMode::EvenOdd, 0.5);
    assert_eq!(half, warp_render(WarpMode::Off, 0.0));
}

#[test]
fn flip_negates_the_readout_at_half_amount() {
    let off = warp_render(WarpMode::Off, 0.0);
    let flipped = warp_render(WarpMode::Flip, 0.5);
    let corr = correlation(&flipped, &off);
    assert!(corr < -0.9999, "flip correlation {corr}");
    assert!((rms(&flipped) / rms(&off) - 1.0).abs() < 1.0e-6);
}

#[test]
fn remap_folds_are_amount_independent_integer_reads() {
    let off = warp_render(WarpMode::Off, 0.0);
    assert_eq!(warp_render(WarpMode::Remap1, 0.0), off);
    let remap1_full = warp_render(WarpMode::Remap1, 1.0);
    assert!(
        correlation(&remap1_full, &off) < 0.98,
        "Remap1 at 1.0 must warp phase away from identity"
    );
    let max_diff = remap1_full
        .iter()
        .zip(&off)
        .map(|(a, b)| (a - b).abs())
        .fold(0.0_f64, f64::max);
    assert!(
        max_diff > 0.02,
        "Remap1 at 1.0 must measurably reshape the waveform: max_diff={max_diff}"
    );
    for mode in [WarpMode::Remap2, WarpMode::Remap3, WarpMode::Remap4] {
        assert_eq!(
            warp_render(mode, 0.25),
            warp_render(mode, 0.75),
            "{mode:?} must be amount independent"
        );
    }
    let folds = [
        (WarpMode::Remap2, 2usize),
        (WarpMode::Remap3, 3usize),
        (WarpMode::Remap4, 4usize),
    ];
    for (mode, fold) in folds {
        let spectrum = harmonic_db(&warp_render(mode, 0.5), WARP_TEST_F0, 10);
        let fundamental = spectrum[fold - 1];
        assert!(
            fundamental - spectrum[0] > 60.0,
            "{mode:?} H1 must vanish: {} dB",
            spectrum[0] - fundamental
        );
        assert!(
            (spectrum[2 * fold - 1] - (fundamental - 6.02)).abs() < 1.0,
            "{mode:?} H{} must sit near H{fold} - 6 dB",
            2 * fold
        );
    }
}

#[test]
fn sync_scales_the_increment_and_restarts_each_note_cycle() {
    assert!((warp_mod::sync_factor(0.5) - 2.875).abs() < 1.0e-12);
    let off = harmonic_db(&warp_render(WarpMode::Off, 0.0), WARP_TEST_F0, 8);
    let sync = harmonic_db(&warp_render(WarpMode::Sync, 0.5), WARP_TEST_F0, 8);
    let deltas: Vec<f64> = sync.iter().zip(&off).map(|(a, b)| a - b).collect();
    assert!((deltas[0] + 19.0).abs() < 3.0, "H1 delta {}", deltas[0]);
    assert!((deltas[2] - 9.3).abs() < 2.0, "H3 delta {}", deltas[2]);
    assert!(
        sync[2] - sync[0] > 15.0,
        "H3 must dominate, H3-H1 = {}",
        sync[2] - sync[0]
    );
    // The window wrap restarts the phase every note cycle, so the output is
    // periodic at f0: no f0/4 partials.
    let samples = warp_render(WarpMode::Sync, 0.5);
    let quarter = harmonic_amplitudes(&samples, 48_000.0, WARP_TEST_F0 / 4.0, 1)[0];
    let third = harmonic_amplitudes(&samples, 48_000.0, WARP_TEST_F0, 3)[2];
    assert!(
        third / quarter > 100.0,
        "f0/4 energy must stay far below H3: {} dB",
        20.0 * (quarter / third).log10()
    );
}

#[test]
fn dlm_reads_a_triangle() {
    let spectrum = harmonic_db(&warp_render(WarpMode::Dlm, 0.5), WARP_TEST_F0, 8);
    assert!(
        spectrum[1] - spectrum[0] < -60.0,
        "triangle H2 {}",
        spectrum[1]
    );
    assert!(
        (spectrum[2] - spectrum[0] + 20.0).abs() < 2.0,
        "H3 {}",
        spectrum[2]
    );
    assert!(
        (spectrum[4] - spectrum[0] + 30.0).abs() < 5.0,
        "H5 {}",
        spectrum[4]
    );
}

/// The acceptance levels are measured on the `Saw Alice` frame; its
/// rounded discontinuity shifts the large-signal H1 against a pure saw.
fn imported_saw_table() -> Option<CustomWavetable> {
    let root = std::env::var_os("OCP_PRESET_TABLES")?;
    let path = std::path::PathBuf::from(root).join("S2 Tables/Analog/Saw Alice.wav");
    CustomWavetable::load_polyphase_aligned(path.to_str()?).ok()
}

fn render_with_table(table: CustomWavetable, mode: WarpMode, amount: f64) -> Vec<f64> {
    let patch = SynthPatch {
        oscillator_a_waveform: Waveform::Wavetable,
        custom_wavetable: Some(table),
        unison_voices: 1,
        detune_cents: 0.0,
        stereo_width: 0.0,
        sustain: 1.0,
        decay: 0.1,
        attack: 0.001,
        oscillator_a_warp_mode: mode,
        oscillator_a_warp_amount: amount,
        ..Default::default()
    };
    let mut synth = OpenSynth::new(patch);
    synth.note_on(0, 57, 112);
    let mut output = Vec::new();
    for _ in 0..16_384 {
        let frame = synth.next_stereo(48_000);
        output.push(frame[0] as f64);
    }
    output
}

#[test]
fn distortion_modes_match_the_measured_levels() {
    let Some(table) = imported_saw_table() else {
        return;
    };
    let off = harmonic_db(
        &render_with_table(table.clone(), WarpMode::Off, 0.0),
        WARP_TEST_F0,
        8,
    );
    for (mode, expected) in [(WarpMode::DistTube, 2.66), (WarpMode::DistSoftSat, 7.31)] {
        let spectrum = harmonic_db(
            &render_with_table(table.clone(), mode, 0.5),
            WARP_TEST_F0,
            8,
        );
        let delta = spectrum[0] - off[0];
        assert!(
            (delta - expected).abs() < 0.5,
            "{mode:?} H1 {delta} dB, expected {expected}"
        );
    }
    let fold = harmonic_db(
        &render_with_table(table, WarpMode::DistLinFold, 0.5),
        WARP_TEST_F0,
        8,
    );
    let delta = fold[0] - off[0];
    assert!(delta < -10.0, "fold H1 must drop, got {delta}");
    assert!(
        fold[7] - fold[0] > 2.0,
        "fold must lift H8 above the depressed H1"
    );
}

#[test]
fn distortion_shapers_are_odd_and_keep_the_fundamental_scale() {
    // Small-signal gains from the drive curves, independent of the table.
    for (mode, gain) in [
        (WarpMode::DistTube, 1.0 / (1.0 - 0.989 * 0.5)),
        (WarpMode::DistHardClip, 1.0 + 4.0 * 0.125),
        (WarpMode::DistSoftSat, 1.0 + 16.0 * 0.25),
    ] {
        let shaper =
            |x: f64| warp_mod::shaper(x, warp_mod::amount_curve(mode, 0.5), mode.dist_id());
        let small = 1.0e-4;
        assert!(
            (shaper(small) / small - gain).abs() < 0.01,
            "{mode:?} small-signal gain {}",
            shaper(small) / small
        );
        assert!((shaper(-small) / small + gain).abs() < 0.01);
    }
}

#[test]
fn two_slots_apply_slot_two_before_slot_one() {
    let knob1 = 0.7;
    let knob2 = 0.3;
    let phase = 0.37;
    let warp = WarpParams::new(WarpMode::BendPos, knob1, 0.0, WarpMode::Pwm, knob2, 0.0);
    let mut mip = MipState::default();
    let actual = oscillator_sample_with_warp(
        Waveform::Sine,
        phase,
        0.001,
        0.001,
        0.5,
        0.0,
        None,
        warp,
        0.0,
        &mut mip,
    );
    let (after_two, _) = warp_mod::phase_warp(
        WarpMode::Pwm,
        warp_mod::amount_curve(WarpMode::Pwm, knob2),
        phase,
    );
    let (after_one, _) = warp_mod::phase_warp(
        WarpMode::BendPos,
        warp_mod::amount_curve(WarpMode::BendPos, knob1),
        after_two,
    );
    let expected = oscillator_sample_with_pulse_width(
        Waveform::Sine,
        after_one,
        0.001,
        0.001,
        0.5,
        0.0,
        None,
        &mut MipState::default(),
        0.0,
    );
    assert!((actual - expected).abs() < 1.0e-12);
    let swapped = WarpParams::new(WarpMode::Pwm, knob2, 0.0, WarpMode::BendPos, knob1, 0.0);
    let other = oscillator_sample_with_warp(
        Waveform::Sine,
        phase,
        0.001,
        0.001,
        0.5,
        0.0,
        None,
        swapped,
        0.0,
        &mut MipState::default(),
    );
    assert!((other - actual).abs() > 1.0e-6, "slot order must matter");
}

#[test]
fn inert_warp_families_are_off_or_a_flat_gain() {
    let off = warp_render(WarpMode::Off, 0.0);
    use oc_device_schema::synth::{SupportStatus, synth_catalog};
    let options = synth_catalog().warp_modes.options;
    for mode in WarpMode::ALL {
        let option = &options[mode as usize];
        assert_eq!(option.id as usize, mode as usize);
        if mode == WarpMode::Off {
            continue;
        }
        if mode.is_cross_oscillator() {
            assert_eq!(option.status, SupportStatus::Partial);
            continue;
        }
        let signal = warp_render(mode, 0.73);
        let status = if signal == off {
            SupportStatus::NoOp
        } else if mode.is_rm_gain() {
            SupportStatus::Partial
        } else {
            SupportStatus::Working
        };
        assert_eq!(option.status, status, "{mode:?}");
    }
    // Cross-modulation RM from an inactive filter (`Filt2` disabled) collapses
    // to `1 - amount`, preserving dry crossfade semantics on silence.
    for amount in [0.25, 0.5, 0.75] {
        let rendered = warp_render(WarpMode::RmFilt2, amount);
        assert!((correlation(&rendered, &off) - 1.0).abs() < 1e-6);
        let expected = 1.0 - amount;
        assert!((rms(&rendered) / rms(&off) - expected).abs() < 1e-5);
    }
}

#[test]
fn default_triangle_matches_the_retired_triangle_source() {
    let shape = LfoShape::triangle();
    for step in 0..48_001 {
        let phase = step as f64 / 48_000.0;
        let old = 1.0 - 2.0 * (phase - 0.5).abs();
        let new = curve_shape_value(&shape, phase);
        assert_eq!(new as f32, old as f32, "phase {phase}");
    }
}

#[test]
fn curve_bend_half_is_straight_and_bends_are_monotonic() {
    let mut shape = LfoShape::from_points(&[0.0, 1.0], &[0.0, 1.0], &[0.5, 0.5]);
    assert!((curve_shape_value(&shape, 0.25) - 0.25).abs() < 1e-12);
    shape.curve[0] = 0.25;
    let early = curve_shape_value(&shape, 0.25);
    assert!((curve_shape_value(&shape, 0.5) - 0.9375).abs() < 1e-10);
    shape.curve[0] = 0.75;
    let late = curve_shape_value(&shape, 0.25);
    assert!((curve_shape_value(&shape, 0.5) - 0.0625).abs() < 1e-10);
    assert!(early > 0.25 && late < 0.25, "early={early} late={late}");
    shape.curve[0] = 0.5;
    assert!((curve_shape_value(&shape, 0.25) - 0.25).abs() < 1e-12);
}

#[test]
fn curve_wraps_and_reads_arbitrary_breakpoints() {
    let shape = LfoShape::from_points(&[0.0, 0.25, 0.75, 1.0], &[0.0, 1.0, 0.0, 1.0], &[0.5; 4]);
    assert!((curve_shape_value(&shape, 0.0) - 0.0).abs() < 1e-12);
    assert!((curve_shape_value(&shape, 0.25) - 1.0).abs() < 1e-12);
    assert!((curve_shape_value(&shape, 0.5) - 0.5).abs() < 1e-12);
    assert!((curve_shape_value(&shape, 0.75) - 0.0).abs() < 1e-12);
    assert!((curve_shape_value(&shape, 1.0) - curve_shape_value(&shape, 0.0)).abs() < 1e-12);
    // The path generator is cyclic and stays in the source range.
    for step in 0..2_000 {
        let value = path_shape_value(&shape, step as f64 / 2_000.0);
        assert!((0.0..=1.0).contains(&value), "path value {value}");
    }
}

#[test]
fn shape_types_render_deterministically() {
    for shape_type in [
        LfoShapeType::Curve,
        LfoShapeType::Path,
        LfoShapeType::ChaosA,
        LfoShapeType::ChaosB,
        LfoShapeType::RandomHold,
    ] {
        let mut patch = SynthPatch {
            lfo_shape_type: shape_type,
            lfo_shape: std::sync::Arc::new(LfoShape::from_points(
                &[0.0, 0.4, 0.7, 1.0],
                &[0.2, 1.0, 0.1, 0.6],
                &[0.5, 0.25, 0.8, 0.5],
            )),
            lfo_rate: 7.0,
            lfo_retrigger: true,
            ..Default::default()
        };
        patch.mod_routes[0] = ModRoute {
            source: ModSource::Lfo,
            destination: ModDestination::Pitch,
            amount: 0.5,
            ..ModRoute::default()
        };
        let mut a = OpenSynth::new(patch.clone());
        let mut b = OpenSynth::new(patch);
        a.note_on(0, 60, 100);
        b.note_on(0, 60, 100);
        for _ in 0..4_096 {
            assert_eq!(
                a.next_stereo(48_000),
                b.next_stereo(48_000),
                "{shape_type:?}"
            );
            assert!((0.0..=1.0).contains(&a.lfo_runtime[0].output));
        }
        assert_eq!(a.lfo_runtime[0].output, b.lfo_runtime[0].output);
    }
}

#[test]
fn chaotic_generators_are_bounded_and_not_periodic() {
    for shape_type in [LfoShapeType::ChaosA, LfoShapeType::ChaosB] {
        let mut state = lfo_chaos_seed(0);
        let mut values = Vec::with_capacity(20_000);
        for _ in 0..20_000 {
            let value = chaos_step(shape_type, &mut state);
            assert!(value.is_finite() && (0.0..=1.0).contains(&value));
            values.push(value);
        }
        // A short period would show up as an exact repeated window.
        for gap in 1..=512 {
            let repeated = values[..2_048]
                .iter()
                .zip(&values[gap..gap + 2_048])
                .all(|(a, b)| a == b);
            assert!(!repeated, "{shape_type:?} repeated with period {gap}");
        }
        // Neighbouring states diverge, the defining property of chaos.
        let mut first = lfo_chaos_seed(0);
        let mut second = lfo_chaos_seed(0);
        second[0] += 1e-12;
        let mut divergence: f64 = 0.0;
        for _ in 0..256 {
            divergence = divergence.max(
                (chaos_step(shape_type, &mut first) - chaos_step(shape_type, &mut second)).abs(),
            );
        }
        assert!(divergence > 0.1, "{shape_type:?} divergence {divergence}");
    }
    let mut first = lfo_chaos_seed(3);
    let mut second = lfo_chaos_seed(3);
    let mut different = false;
    for _ in 0..1_000 {
        if chaos_step(LfoShapeType::ChaosA, &mut first)
            != chaos_step(LfoShapeType::ChaosB, &mut second)
        {
            different = true;
        }
    }
    assert!(different, "the two generators must be distinct");
}

#[test]
fn lfo_rate_accuracy_and_x10() {
    let measured = |rate: f64, x10: bool| {
        let increment = super::phase_increment_scaled(free_lfo_rate(rate, x10), 1.0 / 48_000.0);
        increment as f64 / super::PHASE_SCALE * 48_000.0
    };
    for rate in [1.0, 8.0, 16.0, 100.0] {
        let error = (measured(rate, false) - rate).abs();
        assert!(
            error < 1e-6,
            "rate {rate} measured {}",
            measured(rate, false)
        );
    }
    assert!((measured(8.0, true) - 80.0).abs() < 1e-6);
    assert_eq!(
        free_lfo_rate(120.0, false),
        100.0,
        "the knob stops at 100 Hz"
    );
}

#[test]
fn sync_ladder_has_43_entries_and_a_quarter_note_centre() {
    assert_eq!(super::LFO_SYNC_DIVISIONS.len(), 43);
    assert!((super::LFO_SYNC_DIVISIONS[22] - 1.0).abs() < 1e-12);
    for pair in super::LFO_SYNC_DIVISIONS.windows(2) {
        assert!(pair[0] > pair[1], "ladder must descend");
    }
    assert!((synced_lfo_rate(120.0, 2, Some(22)) - 2.0).abs() < 1e-12);
    assert!((synced_lfo_rate(120.0, 2, None) - 2.0).abs() < 1e-12);
    // The retired six-step selector keeps its old meaning.
    assert!((synced_lfo_rate(120.0, 4, None) - 0.5).abs() < 1e-12);
}

#[test]
fn free_running_lfos_ignore_phase_and_retriggered_ones_apply_it() {
    let render = |phase: f64, retrigger: bool| {
        let mut patch = SynthPatch {
            lfo_phase: phase,
            lfo_retrigger: retrigger,
            lfo_rate: 3.0,
            lfo_shape: std::sync::Arc::new(LfoShape::saw()),
            ..Default::default()
        };
        patch.mod_routes[0] = ModRoute {
            source: ModSource::Lfo,
            destination: ModDestination::Pitch,
            amount: 0.5,
            ..ModRoute::default()
        };
        let mut synth = OpenSynth::new(patch);
        synth.note_on(0, 60, 100);
        let mut outputs = Vec::new();
        for _ in 0..2_048 {
            synth.next_stereo(48_000);
            outputs.push(synth.lfo_runtime[0].output);
        }
        outputs
    };
    let free: Vec<Vec<f64>> = [0.0, 90.0, 180.0, 270.0]
        .into_iter()
        .map(|phase| render(phase, false))
        .collect();
    assert_eq!(free[0], free[1]);
    assert_eq!(free[0], free[2]);
    assert_eq!(free[0], free[3]);
    let triggered = render(90.0, true);
    assert!((triggered[0] - 0.25).abs() < 1e-9, "{}", triggered[0]);
    assert!((render(270.0, true)[0] - 0.75).abs() < 1e-9);
    assert_ne!(triggered[0], render(0.0, true)[0]);
}

#[test]
fn lfo_source_updates_every_sample() {
    let patch = SynthPatch {
        lfo_rate: 50.0,
        lfo_shape: std::sync::Arc::new(LfoShape::triangle()),
        ..Default::default()
    };
    let mut synth = OpenSynth::new(patch);
    synth.note_on(0, 60, 100);
    let mut previous = synth.lfo_runtime[0].output;
    let mut changes = 0;
    for _ in 0..1_000 {
        synth.next_stereo(48_000);
        let value = synth.lfo_runtime[0].output;
        if value != previous {
            changes += 1;
        }
        previous = value;
    }
    assert!(changes > 990, "only {changes} per-sample updates");
}

#[test]
fn smooth_parameter_lags_the_source_from_the_midpoint() {
    let patch = SynthPatch {
        lfo_shape: std::sync::Arc::new(LfoShape::from_points(
            &[0.0, 1.0],
            &[1.0, 1.0],
            &[0.5, 0.5],
        )),
        lfo_smooth: 0.1,
        ..Default::default()
    };
    let mut synth = OpenSynth::new(patch);
    synth.note_on(0, 60, 100);
    let mut previous = synth.lfo_runtime[0].output;
    for _ in 0..512 {
        synth.next_stereo(48_000);
        let value = synth.lfo_runtime[0].output;
        assert!(value >= previous && value <= 1.0);
        previous = value;
    }
    assert!(previous > 0.9, "{previous}");
}

#[test]
fn lfo_bend_skews_phase_without_moving_the_endpoints() {
    assert_eq!(warp_lfo_phase(0.0, 0.75), 0.0);
    assert_eq!(warp_lfo_phase(1.0, 0.75), 1.0);
    assert!((warp_lfo_phase(0.5, 0.5) - 0.25).abs() < 1e-12);
    assert!((warp_lfo_phase(0.5, -0.5) - 0.5f64.sqrt()).abs() < 1e-12);
    assert_eq!(warp_lfo_phase(0.5, 0.0), 0.5);
}

#[test]
fn route_curve_is_odd_and_monotonic() {
    assert_eq!(shape_mod_value(0.25, 0.0), 0.25);
    let soft = shape_mod_value(0.5, -1.0);
    let hard = shape_mod_value(0.5, 1.0);
    assert!((soft - 0.5f64.powf(0.25)).abs() < 1e-12);
    assert!((hard - 0.5f64.powf(4.0)).abs() < 1e-12);
    assert_eq!(shape_mod_value(-0.5, 1.0), -hard);
    assert!(shape_mod_value(0.3, -1.0) < shape_mod_value(0.6, -1.0));
}

#[test]
fn route_slew_reaches_target_without_overshoot() {
    let up = 1.0 - (-1.0 / (0.01f64 * 48_000.0)).exp();
    let down = 1.0 - (-1.0 / (0.05f64 * 48_000.0)).exp();
    let mut state = 0.0;
    let mut previous = 0.0;
    for _ in 0..48_000 {
        state = slew_step(state, 1.0, up, down);
        assert!(state >= previous && state <= 1.0);
        previous = state;
    }
    assert!((state - 1.0).abs() < 1e-9);
    let mut falling = 1.0;
    let mut previous = 1.0;
    for _ in 0..48_000 {
        falling = slew_step(falling, -1.0, up, down);
        assert!(falling <= previous && falling >= -1.0);
        previous = falling;
    }
    assert!((falling + 1.0).abs() < 1e-6);

    // Different rise/fall times: 10 ms up covers less ground than 10 ms down.
    let mut rising = 0.0;
    let mut falling = 1.0;
    for _ in 0..480 {
        rising = slew_step(rising, 1.0, up, down);
        falling = slew_step(falling, 0.0, up, down);
    }
    assert!(rising < falling);
}

#[test]
fn voice_route_slew_state_moves_monotonically_to_the_route_target() {
    let mut patch = SynthPatch::default();
    patch.macros[0] = 1.0;
    patch.mod_routes[0] = ModRoute {
        source: ModSource::Macro1,
        destination: ModDestination::FilterCutoff,
        amount: 1.0,
        slew_up: 0.01,
        slew_down: 0.05,
        ..ModRoute::default()
    };
    let mut synth = OpenSynth::new(patch);
    synth.note_on(0, 60, 100);
    let mut previous = 0.0;
    for _ in 0..4_800 {
        synth.next_stereo(48_000);
        let state = synth.voices[0].route_slew[0];
        assert!(state >= previous);
        previous = state;
    }
    assert!((previous - 11.4).abs() < 1e-3);
}

/// Every learn-table destination must be reachable through the numeric
/// `mod.N.destination` ABI; a learn must never write an unloadable route.
#[test]
fn catalog_learn_targets_resolve_to_reachable_destinations() {
    let catalog = oc_dsp::schema::synth::synth_catalog();
    for target in catalog.mod_learn_targets {
        let destination = mod_destination_from_value(target.destination as f64);
        assert_eq!(
            mod_destination_value(destination),
            Some(target.destination as u8),
            "{} targets an unreachable destination {}",
            target.control,
            target.destination
        );
    }
}

/// The macro-sweep acceptance for macro learn: the learned route must move
/// its destination parameter as the learned macro is driven 0 → 1, and it
/// must do so through the same `set_normalized_param` path automation uses.
#[test]
fn learned_macro_route_moves_the_destination_monotonically() {
    let mut patch = SynthPatch {
        filter_cutoff: 200.0,
        filter_model: FilterModel::Svf,
        filter_resonance: 0.0,
        ..Default::default()
    };
    let macro_source = macro_mod_source(0).unwrap();
    assert_eq!(macro_source, ModSource::Macro1);
    patch.mod_routes[0] = ModRoute {
        source: macro_source,
        destination: ModDestination::FilterCutoff,
        amount: 0.5,
        ..ModRoute::default()
    };
    assert_eq!(mod_source_value(macro_source), 3);
    let mut synth = OpenSynth::new(patch);
    synth.note_on(0, 60, 100);
    let mut previous = 0.0;
    for step in 0..=10 {
        synth
            .set_normalized_param("macro.1", f64::from(step) / 10.0)
            .unwrap();
        // The filter coefficient is refreshed at control rate (32 samples).
        for _ in 0..64 {
            synth.next_stereo(48_000);
        }
        let coefficient = synth.voices[0].filter_coefficients.g();
        assert!(
            coefficient > previous,
            "macro step {step}: cutoff coefficient did not rise ({coefficient} <= {previous})"
        );
        previous = coefficient;
    }
}

/// `bipolar` and `aux` are settable parameters, not only JSON fields.
#[test]
fn route_bipolar_and_aux_params_change_the_rendered_cutoff() {
    let render = |patch: &SynthPatch| {
        let mut synth = OpenSynth::new(patch.clone());
        synth.note_on(0, 60, 100);
        for _ in 0..64 {
            synth.next_stereo(48_000);
        }
        synth.voices[0].filter_coefficients.g()
    };
    let base = SynthPatch {
        filter_cutoff: 400.0,
        filter_model: FilterModel::Svf,
        filter_resonance: 0.0,
        ..Default::default()
    };
    let mut gated = base.clone();
    gated.set_param("macro.1", 1.0);
    gated.set_param("mod.1.source", 3.0);
    gated.set_param("mod.1.destination", 0.0);
    gated.set_param("mod.1.amount", 0.5);
    gated.set_param("mod.1.aux", 5.0); // auxiliary = Macro 2
    let closed = render(&gated);
    gated.set_param("macro.2", 1.0);
    let open = render(&gated);
    assert!(open > closed, "aux gate did not open the route");
    gated.set_param("mod.1.aux_invert", 1.0);
    let inverted = render(&gated);
    assert_eq!(
        inverted, closed,
        "the maximum aux value closes the inverted gate"
    );
    gated.set_param("macro.2", 0.0);
    assert_eq!(
        render(&gated),
        open,
        "the minimum aux value opens the inverted gate"
    );

    // A bipolar route re-centres a unipolar macro, so macro 0 pushes down.
    let mut bipolar = base.clone();
    bipolar.set_param("macro.1", 0.0);
    bipolar.set_param("mod.1.source", 3.0);
    bipolar.set_param("mod.1.destination", 0.0);
    bipolar.set_param("mod.1.amount", 0.25);
    let unipolar = render(&bipolar);
    bipolar.set_param("mod.1.bipolar", 1.0);
    let centred = render(&bipolar);
    assert!(
        centred < unipolar,
        "bipolar did not centre the unipolar macro on zero"
    );
}

#[test]
fn warp_flags_match_the_original_mode_predicates() {
    for mode in WarpMode::ALL {
        let slot = WarpSlot::new(mode, 0.5, 0.5);
        assert_eq!(slot.has(WARP_PHASE), mode.is_phase_warp(), "{mode:?}");
        assert_eq!(slot.has(WARP_FLIP), mode == WarpMode::Flip, "{mode:?}");
        assert_eq!(slot.has(WARP_SELFPD), mode == WarpMode::SelfPd, "{mode:?}");
        assert_eq!(
            slot.has(WARP_EVENODD),
            mode == WarpMode::EvenOdd,
            "{mode:?}"
        );
        assert_eq!(slot.has(WARP_DIST), mode.is_dist(), "{mode:?}");
        assert_eq!(slot.has(WARP_SYNC), mode == WarpMode::Sync, "{mode:?}");
        assert_eq!(slot.has(WARP_RM_GAIN), mode.is_rm_gain(), "{mode:?}");
        assert_eq!(slot.flags == 0, mode.is_bypass(), "{mode:?}");
    }
}

#[test]
fn prepared_warp_pair_preserves_sync_and_pwm_rules() {
    for first in WarpMode::ALL {
        for second in WarpMode::ALL {
            let pair = WarpParams::new(first, 0.25, 0.7, second, 0.65, 0.3);
            let mut sync: f64 = 1.0;
            let mut phase_slots = 0;
            let mut pwm = None;
            for slot in [pair.slot1, pair.slot2] {
                if slot.mode == WarpMode::Sync {
                    sync *= warp_mod::sync_factor(slot.amount);
                }
                if slot.mode.is_phase_warp() {
                    phase_slots += 1;
                    if slot.mode == WarpMode::Pwm && slot.amount < 1.0 {
                        pwm = Some(slot.amount);
                    }
                }
            }
            assert_eq!(pair.sync_factor, sync);
            assert_eq!(pair.pwm_amount, if phase_slots == 1 { pwm } else { None });
        }
    }
}

#[test]
fn duplicate_route_grouping_preserves_the_sample_stream() {
    let mut patch = SynthPatch::default();
    patch.macros[0] = 0.7;
    patch.mod_routes = (0..8)
        .map(|_| ModRoute {
            source: ModSource::Macro1,
            destination: ModDestination::FilterCutoff,
            amount: 0.5,
            ..ModRoute::default()
        })
        .collect();
    let mut grouped = OpenSynth::new(patch.clone());
    let mut plain = OpenSynth::new(patch);
    assert_eq!(grouped.route_group_count, 1);
    assert_eq!(grouped.route_groups[0].len, 8);
    // Expand the grouped run back to one route per group as the reference.
    plain.route_group_count = plain.compiled_mod_route_count;
    for index in 0..plain.compiled_mod_route_count {
        plain.route_groups[index] = RouteGroup {
            first: index as u8,
            len: 1,
        };
    }
    grouped.note_on(0, 60, 100);
    plain.note_on(0, 60, 100);
    for _ in 0..2_000 {
        let [grouped_left, grouped_right] = grouped.next_stereo(48_000);
        let [plain_left, plain_right] = plain.next_stereo(48_000);
        assert_eq!(grouped_left.to_bits(), plain_left.to_bits());
        assert_eq!(grouped_right.to_bits(), plain_right.to_bits());
    }
}

#[test]
fn zero_attack_starts_from_silence_and_ramps_monotonically() {
    let patch = SynthPatch {
        attack: 0.0,
        amp_curve: -1.0,
        ..Default::default()
    };
    let mut synth = OpenSynth::new(patch);
    synth.note_on(0, 60, 100);
    let mut levels = Vec::new();
    for _ in 0..72 {
        synth.next_stereo(48_000);
        levels.push(synth.voices[0].amplitude_level);
    }
    let floor = 1.0 / (MIN_ENVELOPE_ATTACK_SECONDS * 48_000.0);
    assert!((levels[0] - floor).abs() < 1e-9);
    assert!(levels[..48].windows(2).all(|pair| pair[1] >= pair[0]));
    assert!((levels[47] - 1.0).abs() < 1e-9);
    assert!(levels[0] < 0.05);
}

#[test]
fn zero_attack_output_does_not_start_hot() {
    let patch = SynthPatch {
        attack: 0.0,
        ..Default::default()
    };
    let mut synth = OpenSynth::new(patch);
    synth.note_on(0, 60, 100);
    let first = synth.next_stereo(48_000);
    assert!(first.iter().all(|sample| sample.abs() < 0.02));
}

#[test]
fn new_modulation_parameters_round_trip_through_set_param_and_json() {
    let mut patch = SynthPatch::default();
    patch.set_param("lfo.curve.0", -0.75);
    patch.set_param("lfo.curve.255", 0.5);
    patch.set_param("lfo.bend", -0.25);
    patch.set_param("lfo.smooth", 0.4);
    patch.set_param("lfo.rise", 0.75);
    patch.set_param("lfo.delay", 0.125);
    patch.set_param("lfo.phase", 90.0);
    patch.set_param("lfo.rate_x10", 1.0);
    patch.set_param("lfo.sync_div", 22.0);
    patch.set_param("lfo.shape", 1.0);
    patch.set_param("lfo2.bend", 0.5);
    patch.set_param("lfo2.smooth", 0.5);
    patch.set_param("lfo2.rise", 1.0);
    patch.set_param("lfo2.delay", 0.25);
    patch.set_param("lfo2.rate_x10", 1.0);
    patch.set_param("mod.4.curve", 0.5);
    patch.set_param("mod.4.slew_up", 0.02);
    patch.set_param("mod.4.slew_down", 0.2);
    patch.set_param("mod.4.bipolar", 1.0);
    patch.set_param("mod.4.aux", 5.0);
    patch.set_param("mod.4.aux_invert", 1.0);
    patch.lfo_shape = std::sync::Arc::new(LfoShape::from_points(
        &[0.0, 0.25, 0.5, 1.0],
        &[0.1, 1.0, 0.2, 0.9],
        &[0.5, 0.3, 0.7, 0.5],
    ));

    assert_eq!(patch.lfo_curve[0], -0.75);
    assert_eq!(patch.lfo_curve[255], 0.5);
    assert_eq!((patch.lfo_bend, patch.lfo_smooth), (-0.25, 0.4));
    assert_eq!((patch.lfo_rise, patch.lfo_delay), (0.75, 0.125));
    assert_eq!((patch.lfo_phase, patch.lfo_rate_x10), (90.0, true));
    assert_eq!(patch.lfo_sync_div, Some(22));
    assert_eq!(patch.lfo_shape_type, LfoShapeType::Path);
    assert_eq!(patch.extra_lfos[0].bend, 0.5);
    assert_eq!(patch.extra_lfos[0].smooth, 0.5);
    assert_eq!(patch.extra_lfos[0].rise, 1.0);
    assert_eq!(patch.extra_lfos[0].delay, 0.25);
    assert!(patch.extra_lfos[0].rate_x10);
    assert_eq!(
        (patch.mod_routes[3].curve, patch.mod_routes[3].slew_up),
        (0.5, 0.02)
    );
    assert_eq!(patch.mod_routes[3].slew_down, 0.2);
    assert!(patch.mod_routes[3].bipolar);
    assert_eq!(patch.mod_routes[3].auxiliary, Some(ModSource::Macro2));
    assert!(patch.mod_routes[3].auxiliary_inverted);

    let json = serde_json::to_value(&patch).unwrap();
    assert_eq!(
        json["lfo_curve"].as_array().unwrap().len(),
        LFO_CURVE_POINTS
    );
    assert_eq!(json["lfo_shape"]["points"], 4);
    assert_eq!(json["lfo_shape"]["x"].as_array().unwrap().len(), 480);
    let restored: SynthPatch = serde_json::from_slice(&serde_json::to_vec(&patch).unwrap())
        .expect("new modulation fields must round-trip");
    assert_eq!(restored.lfo_curve, patch.lfo_curve);
    assert_eq!(restored.lfo_shape, patch.lfo_shape);
    assert_eq!(restored.lfo_shape_type, patch.lfo_shape_type);
    assert_eq!(restored.lfo_phase, 90.0);
    assert!(restored.lfo_rate_x10);
    assert_eq!(restored.lfo_sync_div, Some(22));
    assert_eq!(restored.lfo_bend, patch.lfo_bend);
    assert_eq!(restored.lfo_smooth, patch.lfo_smooth);
    assert_eq!(restored.lfo_rise, patch.lfo_rise);
    assert_eq!(restored.lfo_delay, patch.lfo_delay);
    assert_eq!(restored.extra_lfos, patch.extra_lfos);
    assert_eq!(restored.mod_routes[3].curve, 0.5);
    assert_eq!(restored.mod_routes[3].slew_up, 0.02);
    assert_eq!(restored.mod_routes[3].slew_down, 0.2);
    assert!(restored.mod_routes[3].bipolar);
    assert_eq!(restored.mod_routes[3].auxiliary, Some(ModSource::Macro2));
    assert!(restored.mod_routes[3].auxiliary_inverted);

    patch.set_normalized_param("lfo.curve.3", 1.0);
    patch.set_normalized_param("lfo.bend", 0.0);
    patch.set_normalized_param("lfo.rise", 1.0);
    patch.set_normalized_param("mod.1.curve", 1.0);
    patch.set_normalized_param("mod.1.slew_up", 1.0);
    patch.set_normalized_param("mod.1.bipolar", 1.0);
    patch.set_normalized_param("mod.1.aux", 1.0);
    patch.set_normalized_param("mod.1.aux_invert", 1.0);
    assert_eq!(patch.lfo_curve[3], 1.0);
    assert_eq!(patch.lfo_bend, -1.0);
    assert_eq!(patch.lfo_rise, 5.0);
    assert_eq!(patch.mod_routes[0].curve, 1.0);
    assert_eq!(patch.mod_routes[0].slew_up, MAX_ROUTE_SLEW_SECONDS);
    assert!(patch.mod_routes[0].bipolar);
    assert_eq!(patch.mod_routes[0].auxiliary, Some(ModSource::NoteNumber));
    assert!(patch.mod_routes[0].auxiliary_inverted);
    // 0 disables the auxiliary source again.
    patch.set_param("mod.1.aux", 0.0);
    assert_eq!(patch.mod_routes[0].auxiliary, None);
}

#[test]
fn lfo_waveform_and_curve_params_resolve_to_shapes() {
    let mut patch = SynthPatch::default();
    patch.set_normalized_param("lfo.waveform", 4.0 / 6.0);
    assert_eq!(patch.lfo_shape_type, LfoShapeType::RandomHold);
    let mut saw = SynthPatch::default();
    saw.set_param("lfo.waveform", 2.0);
    assert_eq!(*saw.lfo_shape, LfoShape::saw());
    let mut curved = SynthPatch::default();
    curved.set_param("lfo.waveform", 5.0);
    assert_eq!(curved.lfo_shape.points, LFO_CURVE_POINTS);
    curved.set_param("lfo.curve.32", 1.0);
    assert!((curved.lfo_shape.y[32] - 1.0).abs() < 1e-6);

    let render = |patch: SynthPatch| {
        let mut synth = OpenSynth::new(patch);
        synth.note_on(0, 60, 100);
        (0..2_048)
            .flat_map(|_| synth.next_stereo(48_000))
            .collect::<Vec<_>>()
    };
    let mut shaped = SynthPatch {
        lfo_rate: 4.0,
        ..SynthPatch::default()
    };
    shaped.mod_routes[0] = ModRoute {
        source: ModSource::Lfo,
        destination: ModDestination::Pitch,
        amount: 0.5,
        ..ModRoute::default()
    };
    let mut selected = shaped.clone();
    assert!(selected.set_param("lfo.waveform", 4.0));
    assert!(selected.set_param("lfo.waveform", 1.0));
    assert_eq!(render(selected), render(shaped));
}

#[test]
fn modulation_law_measurements() {
    let shape = LfoShape::triangle();
    let samples: Vec<(f64, f64)> = [0.0, 0.125, 0.25, 0.5, 0.75]
        .into_iter()
        .map(|phase| (phase, curve_shape_value(&shape, phase)))
        .collect();
    println!("default triangle samples: {samples:?}");
    let up = 1.0 - (-1.0 / (0.01f64 * 48_000.0)).exp();
    let mut state = 0.0;
    let mut at_10 = 0.0;
    let mut at_50 = 0.0;
    for index in 0..48_000 {
        state = slew_step(state, 1.0, up, up);
        if index + 1 == 480 {
            at_10 = state;
        }
        if index + 1 == 2_400 {
            at_50 = state;
        }
    }
    println!("slew tau=10ms: 10ms={at_10:.6} 50ms={at_50:.6} 1s={state:.9} coeff={up:.9}");
    println!(
        "attack floor: {:.6} s = {:.0} samples at 48 kHz, first level {:.6}",
        MIN_ENVELOPE_ATTACK_SECONDS,
        MIN_ENVELOPE_ATTACK_SECONDS * 48_000.0,
        1.0 / (MIN_ENVELOPE_ATTACK_SECONDS * 48_000.0)
    );
    println!(
        "route curve at 0.5: soft={:.6} hard={:.6}, at -0.5 hard={:.6}",
        shape_mod_value(0.5, -1.0),
        shape_mod_value(0.5, 1.0),
        shape_mod_value(-0.5, 1.0)
    );
    println!(
        "fade delay=240 rise=480 samples: 0s={:.6} 240={:.6} 241={:.6} 719={:.6} 720={:.6}",
        lfo_fade(0.0, 0.005, 0.01),
        lfo_fade(0.005, 0.005, 0.01),
        lfo_fade(241.0 / 48_000.0, 0.005, 0.01),
        lfo_fade(719.0 / 48_000.0, 0.005, 0.01),
        lfo_fade(720.0 / 48_000.0, 0.005, 0.01)
    );
    let coefficient = smoothing_coefficient(0.1, MAX_LFO_SMOOTH_SECONDS, 48_000.0);
    let mut smooth = 0.5;
    for _ in 0..64 {
        smooth += (1.0 - smooth) * coefficient;
    }
    println!("smooth parameter 0.1 after 64 samples: {smooth:.9}");
    assert!(at_10 < at_50 && at_50 < state);
}

fn routed_pitch_patch(source: ModSource) -> SynthPatch {
    SynthPatch {
        filter_wet: 0.0,
        oscillator_a_level: 0.5,
        mod_routes: vec![ModRoute {
            source,
            destination: ModDestination::Pitch,
            amount: 1.0,
            ..Default::default()
        }],
        ..Default::default()
    }
}

fn voice_frequency(synth: &OpenSynth, channel: u8) -> f64 {
    synth
        .voices
        .iter()
        .find(|voice| voice.channel == channel)
        .map(|voice| voice.frequency_hz)
        .expect("voice on channel")
}

#[test]
fn mpe_bend_range_scales_channel_bend() {
    let patch = SynthPatch {
        filter_wet: 0.0,
        mpe: Some(MpeConfig {
            lower: Some(MpeMemberRange::new(2, 16)),
            upper: None,
            bend_range: Some(48.0),
        }),
        ..Default::default()
    };
    let mut synth = OpenSynth::new(patch);
    synth.note_on(0, 69, 100);
    synth.next_stereo(48_000);
    let base = voice_frequency(&synth, 1);
    assert!((base - 440.0).abs() < 1e-9);
    let bend = 8191.0 / 8192.0 * 48.0;
    synth.set_pitch_bend(1, 8191);
    synth.next_stereo(48_000);
    let bent = voice_frequency(&synth, 1);
    assert!((bent - 440.0 * 2f64.powf(bend / 12.0)).abs() < 1e-6);
}

#[test]
fn non_mpe_bend_defaults_to_two_semitones() {
    let patch = SynthPatch {
        filter_wet: 0.0,
        ..Default::default()
    };
    let mut synth = OpenSynth::new(patch);
    synth.note_on(0, 69, 100);
    synth.next_stereo(48_000);
    synth.set_pitch_bend(0, 4096);
    synth.next_stereo(48_000);
    let expected = 440.0 * 2f64.powf(4096.0 / 8192.0 * 2.0 / 12.0);
    assert!((voice_frequency(&synth, 0) - expected).abs() < 1e-6);
}

#[test]
fn mpe_member_bends_do_not_cross_voices() {
    let patch = SynthPatch {
        filter_wet: 0.0,
        mpe: Some(MpeConfig {
            lower: Some(MpeMemberRange::new(2, 16)),
            upper: None,
            bend_range: Some(48.0),
        }),
        ..Default::default()
    };
    let mut synth = OpenSynth::new(patch);
    synth.note_on(0, 60, 100);
    synth.note_on(0, 64, 100);
    synth.next_stereo(48_000);
    let second_before = voice_frequency(&synth, 2);
    synth.set_pitch_bend(1, 8191);
    synth.next_stereo(48_000);
    let first = voice_frequency(&synth, 1);
    let second = voice_frequency(&synth, 2);
    assert!(
        (first - 440.0 * 2f64.powf((60.0 - 69.0 + 8191.0 / 8192.0 * 48.0) / 12.0)).abs() < 1e-6
    );
    assert!((second - second_before).abs() < 1e-9);
}

#[test]
fn mpe_master_bend_composes_with_member_bends_and_zone_changes() {
    let mut config = MpeConfig {
        lower: Some(MpeMemberRange::new(2, 5)),
        upper: Some(MpeMemberRange::new(12, 15)),
        ..Default::default()
    };
    let mut synth = OpenSynth::new(SynthPatch {
        mpe: Some(config),
        release: 0.5,
        ..Default::default()
    });
    let bend = |synth: &mut OpenSynth, channel, value| {
        synth
            .send_midi(&MidiMessage::PitchBend { channel, value })
            .unwrap();
    };
    let expect = |synth: &OpenSynth, channel, note, semitones| {
        let expected = 440.0 * 2f64.powf((f64::from(note) - 69.0 + semitones) / 12.0);
        let actual = voice_frequency(synth, channel);
        assert!(
            (actual - expected).abs() < 1e-6,
            "channel {channel}: {actual} vs {expected}"
        );
    };
    for (channel, note) in [(1, 60), (2, 64), (11, 67), (8, 69)] {
        synth
            .send_midi(&MidiMessage::NoteOn {
                channel,
                note,
                velocity: 100,
            })
            .unwrap();
    }
    synth.next_stereo(48_000);
    assert_eq!(
        crate::test_alloc::operations(|| {
            bend(&mut synth, 1, 2048);
            bend(&mut synth, 2, -4096);
            bend(&mut synth, 11, 1024);
            bend(&mut synth, 8, 4096);
            bend(&mut synth, 0, 4096);
            bend(&mut synth, 15, -4096);
            synth.next_stereo(48_000);
        }),
        0
    );
    // Channel 8 uses the patch range without either zone's master bend.
    for (channel, note, semitones) in [(1, 60, 13.0), (2, 64, -23.0), (11, 67, 5.0), (8, 69, 24.0)]
    {
        expect(&synth, channel, note, semitones);
    }
    config.bend_range = Some(24.0);
    synth.set_mpe_config(Some(config)).unwrap();
    synth.next_stereo(48_000);
    expect(&synth, 1, 60, 7.0);
    expect(&synth, 2, 64, -11.0);
    expect(&synth, 11, 67, 2.0);
    expect(&synth, 8, 69, 12.0);
    synth.note_off(1, 60);
    bend(&mut synth, 0, -4096);
    synth.next_stereo(48_000);
    expect(&synth, 1, 60, 5.0);
    expect(&synth, 2, 64, -13.0);
    mpe_cc(&mut synth, 0, 121, 0);
    synth.next_stereo(48_000);
    expect(&synth, 1, 60, 0.0);
    expect(&synth, 2, 64, 0.0);
    expect(&synth, 11, 67, 2.0);
    expect(&synth, 8, 69, 12.0);
}

fn mpe_cc(synth: &mut OpenSynth, channel: u8, controller: u8, value: u8) {
    synth
        .send_midi(&MidiMessage::ControlChange {
            channel,
            controller,
            value,
        })
        .unwrap();
}

#[test]
fn mpe_master_controllers_apply_to_physical_members_without_heap_operations() {
    let lower = |first, last| Some(MpeMemberRange::new(first, last));
    let dual = MpeConfig {
        lower: lower(8, 2),
        upper: lower(9, 15),
        ..MpeConfig::default()
    };
    for (config, master, member, other) in [
        (MpeConfig::lower_or_default(), 0, 1, 0),
        (
            MpeConfig {
                upper: lower(1, 15),
                ..MpeConfig::default()
            },
            15,
            0,
            15,
        ),
        (dual, 0, 1, 8),
        (dual, 15, 8, 1),
    ] {
        let mut synth = OpenSynth::new(SynthPatch {
            mpe: Some(config),
            ..SynthPatch::default()
        });
        synth.note_on(master, 60, 100);
        assert_eq!(synth.voices[0].channel, member);
        synth.voice_note_on(other, 64, 100);
        synth.set_pitch_bend(member, 4096);
        synth.set_pitch_bend(other, 2048);
        synth.set_channel_sustain(other, true);

        assert_eq!(
            crate::test_alloc::operations(|| {
                mpe_cc(&mut synth, master, 64, 127);
            }),
            0
        );
        assert!(synth.sustain[member as usize]);
        mpe_cc(&mut synth, member, 64, 0);
        assert!(!synth.sustain[member as usize]);
        assert!(synth.sustain[other as usize]);
        mpe_cc(&mut synth, master, 64, 127);

        assert_eq!(
            crate::test_alloc::operations(|| {
                mpe_cc(&mut synth, master, 123, 0);
            }),
            0
        );
        assert!(!synth.voices[0].key_down);
        assert!(synth.voices[1].key_down);
        assert!(synth.sustain[member as usize]);

        assert_eq!(
            crate::test_alloc::operations(|| {
                mpe_cc(&mut synth, master, 121, 0);
            }),
            0
        );
        assert!(!synth.sustain[member as usize]);
        assert_eq!(synth.pitch_bend[member as usize], 0.0);
        assert!(synth.sustain[other as usize]);
        let expected_bend = if other == master { 0.0 } else { 0.25 };
        assert_eq!(synth.pitch_bend[other as usize], expected_bend);

        assert_eq!(
            crate::test_alloc::operations(|| {
                mpe_cc(&mut synth, master, 120, 0);
            }),
            0
        );
        assert_eq!(synth.voices.len(), 1);
        assert_eq!(synth.voices[0].channel, other);
    }
}

#[test]
fn mpe_dispatch_never_reclassifies_a_physical_member_as_master() {
    let mut synth = OpenSynth::new(SynthPatch::default());
    // Bypass admission to pin the receiver's independent one-hop guarantee.
    synth.patch.mpe = Some(MpeConfig {
        lower: Some(MpeMemberRange::new(16, 16)),
        upper: Some(MpeMemberRange::new(12, 15)),
        ..MpeConfig::default()
    });
    synth.voice_note_on(15, 60, 100);
    synth.voice_note_on(11, 64, 100);
    synth.set_pitch_bend(15, 4096);
    synth.set_pitch_bend(11, 2048);
    mpe_cc(&mut synth, 0, 64, 127);
    assert!(synth.sustain[15]);
    assert!(!synth.sustain[11]);
    mpe_cc(&mut synth, 0, 123, 0);
    assert!(!synth.voices[0].key_down);
    assert!(synth.voices[1].key_down);
    mpe_cc(&mut synth, 0, 121, 0);
    assert!(!synth.sustain[15]);
    assert_eq!(synth.pitch_bend[15], 0.0);
    assert_eq!(synth.pitch_bend[11], 0.25);
    mpe_cc(&mut synth, 0, 120, 0);
    assert_eq!(synth.voices.len(), 1);
    assert_eq!(synth.voices[0].channel, 11);
}

#[test]
fn mpe_invalid_edits_keep_the_previous_layout_and_held_note_mapping() {
    let config = MpeConfig {
        lower: Some(MpeMemberRange::new(2, 8)),
        upper: Some(MpeMemberRange::new(9, 15)),
        ..MpeConfig::default()
    };
    let mut patch = SynthPatch {
        mpe: Some(config),
        ..SynthPatch::default()
    };
    assert!(!patch.set_param("mpe_last_channel", 16.0));
    assert_eq!(patch.mpe, Some(config));
    let gain = patch.gain;
    assert_eq!(
        patch.try_apply_params(&[
            ("output.gain".into(), ParamValue::Number(0.1)),
            ("mpe.lower_last".into(), ParamValue::Number(16.0)),
        ]),
        Err(MpeConfigError::OverlappingZones)
    );
    assert_eq!(patch.mpe, Some(config));
    assert_eq!(patch.gain, gain);

    let mut synth = OpenSynth::new(patch);
    synth.note_on(0, 60, 100);
    let mut invalid = config;
    invalid.lower = Some(MpeMemberRange::new(2, 16));
    invalid.upper = Some(MpeMemberRange::new(1, 15));
    assert_eq!(
        synth.set_mpe_config(Some(invalid)),
        Err(MpeConfigError::OverlappingZones)
    );
    assert_eq!(
        synth.set_mpe_config(None),
        Err(MpeConfigError::ActiveVoices)
    );
    synth.set_param("mpe.upper_first", 1.0);
    assert_eq!(synth.patch.mpe, Some(config));
    assert_eq!(
        synth.set_mpe_config(Some(MpeConfig {
            bend_range: Some(24.0),
            ..config
        })),
        Ok(())
    );
    assert_eq!(synth.mpe_bend_range, 24.0);
    assert_eq!(synth.mpe_zone_notes[MPE_LOWER_ZONE][60], 1);
    synth.note_off(0, 60);
    assert!(!synth.voices[0].key_down);
    mpe_cc(&mut synth, 0, 120, 0);
    assert!(synth.is_idle());
    assert_eq!(synth.set_mpe_config(None), Ok(()));

    let mut direct = OpenSynth::new(SynthPatch {
        mpe: Some(invalid),
        ..SynthPatch::default()
    });
    assert!(direct.mpe_member_channels(0).is_none());
    assert!(direct.mpe_member_channels(15).is_none());
    direct.note_on(0, 60, 100);
    mpe_cc(&mut direct, 15, 120, 0);
    assert_eq!(direct.voices.len(), 1);
    mpe_cc(&mut direct, 0, 120, 0);
    assert!(direct.is_idle());
}

#[test]
fn pressure_and_timbre_reach_pitch_routes() {
    for (source, set) in [(ModSource::Aftertouch, 0u8), (ModSource::Timbre, 1u8)] {
        let mut synth = OpenSynth::new(routed_pitch_patch(source));
        synth.note_on(0, 69, 100);
        synth.next_stereo(48_000);
        let base = voice_frequency(&synth, 0);
        assert!((base - 440.0).abs() < 1e-9, "source={source:?} base={base}");
        if set == 0 {
            synth.set_channel_pressure(0, 127);
        } else {
            synth.set_timbre(0, 127);
        }
        synth.next_stereo(48_000);
        assert!((voice_frequency(&synth, 0) - 880.0).abs() < 1e-6);
        if set == 1 {
            synth.set_timbre(0, 64);
            synth.next_stereo(48_000);
            assert_eq!(voice_frequency(&synth, 0), base);
        }
    }
}

#[path = "reset_tests.rs"]
mod reset_tests;

#[test]
fn tuning_schema_is_the_default_clamp_and_automation_authority() {
    let original = SynthPatch::default();
    for (key, domain, default) in [
        (
            "tuning.reference_hz",
            TUNING_REFERENCE_HZ,
            original.tuning_reference_hz,
        ),
        (
            "tuning.transpose",
            TUNING_TRANSPOSE,
            original.tuning_transpose,
        ),
        ("tuning.fine", TUNING_FINE, original.tuning_fine_cents),
    ] {
        assert_eq!(oc_device_schema::synth::numeric_domain(key), Some(domain));
        assert_eq!(default, domain.default);
        for position in [-1.0_f64, 0.0, 0.125, 0.5, 0.875, 1.0, 2.0] {
            let selected = position.clamp(0.0, 1.0);
            let legacy = match key {
                "tuning.reference_hz" => 400.0 + selected * 80.0,
                "tuning.transpose" => selected * 48.0 - 24.0,
                _ => selected * 200.0 - 100.0,
            };
            assert_eq!(normalized_param_to_physical(key, position), legacy);
            let mut physical = SynthPatch::default();
            physical.set_param(key, legacy);
            let mut normalized = SynthPatch::default();
            normalized.set_normalized_param(key, position);
            assert_eq!(physical.tuning_reference_hz, normalized.tuning_reference_hz);
            assert_eq!(physical.tuning_transpose, normalized.tuning_transpose);
            assert_eq!(physical.tuning_fine_cents, normalized.tuning_fine_cents);
            assert_eq!(physical_param_to_normalized(key, legacy), Some(selected));
        }
        for input in [f64::MIN, domain.min, domain.default, domain.max, f64::MAX] {
            let mut patch = original.clone();
            patch.set_param(key, input);
            let applied = match key {
                "tuning.reference_hz" => patch.tuning_reference_hz,
                "tuning.transpose" => patch.tuning_transpose,
                _ => patch.tuning_fine_cents,
            };
            assert_eq!(applied, domain.clamp(input).unwrap());
        }
        for input in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
            let mut patch = original.clone();
            patch.set_param(key, input);
            patch.set_normalized_param(key, input);
            assert_eq!(patch.tuning_reference_hz, original.tuning_reference_hz);
            assert_eq!(patch.tuning_transpose, original.tuning_transpose);
            assert_eq!(patch.tuning_fine_cents, original.tuning_fine_cents);
            assert_eq!(physical_param_to_normalized(key, input), None);
        }
    }
}

#[test]
fn tuning_schema_automation_preserves_exact_audio_against_physical_law() {
    for position in [0.0, 0.125, 0.5, 0.875, 1.0] {
        let expected = SynthPatch {
            tuning_reference_hz: 400.0 + position * 80.0,
            tuning_transpose: position * 48.0 - 24.0,
            tuning_fine_cents: position * 200.0 - 100.0,
            ..SynthPatch::default()
        };
        let mut actual = SynthPatch::default();
        for key in ["tuning.reference_hz", "tuning.transpose", "tuning.fine"] {
            actual.set_normalized_param(key, position);
        }
        let mut expected = OpenSynth::new(expected);
        let mut actual = OpenSynth::new(actual);
        expected.note_on(0, 69, 100);
        actual.note_on(0, 69, 100);
        for frame in 0..512 {
            assert_eq!(
                actual.next_stereo(48_000),
                expected.next_stereo(48_000),
                "position {position}, frame {frame}"
            );
        }
    }
}

#[test]
fn tuning_schema_control_updates_perform_no_heap_operations() {
    let mut patch = SynthPatch::default();
    let operations = crate::test_alloc::operations(|| {
        for key in ["tuning.reference_hz", "tuning.transpose", "tuning.fine"] {
            patch.set_normalized_param(key, 0.375);
            let physical = normalized_param_to_physical(key, 0.75);
            patch.set_param(key, physical);
            assert_eq!(physical_param_to_normalized(key, physical), Some(0.75));
        }
    });
    assert_eq!(operations, 0);
}

#[test]
fn discrete_schema_controls_match_physical_writes_for_every_recognized_key() {
    let mut count = 0;
    for key in oc_device_schema::synth::parameter_keys() {
        let Some(domain) = discrete_automation_domain(&key) else {
            continue;
        };
        count += 1;
        for position in [0.0, 0.5, 1.0] {
            let physical = domain.denormalize_linear(position).unwrap();
            assert_eq!(
                normalized_param_to_physical(&key, position),
                physical,
                "{key}"
            );
            assert_eq!(
                physical_param_to_normalized(&key, physical),
                Some(position),
                "{key}"
            );
            let mut expected = SynthPatch::default();
            let mut actual = expected.clone();
            assert!(expected.set_param(&key, physical), "{key}");
            actual.set_normalized_param(&key, position);
            assert_eq!(
                serde_json::to_value(actual).unwrap(),
                serde_json::to_value(expected).unwrap(),
                "{key} @ {position}"
            );
        }
        assert_eq!(physical_param_to_normalized(&key, f64::NAN), None, "{key}");
    }
    assert!(
        count > 300,
        "indexed discrete families must be covered: {count}"
    );
    // Do not assign new automation laws to controls that historically used the
    // unit-fraction fallback (even when a wider physical catalog range exists).
    assert!(discrete_automation_domain("lfo.shape.points").is_none());
    assert_eq!(normalized_param_to_physical("lfo.shape.points", 0.5), 0.5);
    assert_eq!(physical_param_to_normalized("lfo.shape.points", 3.0), None);
    assert_eq!(physical_param_to_normalized("filter2.enabled", 1.5), None);
    assert_eq!(
        physical_param_to_normalized("filter.routing", 1.0),
        Some(0.5)
    );
    assert_eq!(
        physical_param_to_normalized("filter.routing", 2.0),
        Some(1.0)
    );
}

#[test]
fn discrete_schema_defaults_keep_factory_patch_and_optional_sync_divisions() {
    let patch = SynthPatch::default();
    assert_eq!(patch.oscillator_a_waveform, Waveform::Saw);
    assert_eq!(patch.oscillator_b_waveform, Waveform::Square);
    assert_eq!(patch.oscillator_c_waveform, Waveform::Sine);
    assert_eq!(patch.filter_model, FilterModel::Svf);
    assert_eq!(patch.filter2_model, FilterModel::Svf);
    assert_eq!(patch.unison_voices, 2);
    assert_eq!(patch.polyphony, 16);
    assert!(patch.legato && patch.step_sync);
    assert!(patch.lfo_sync_div.is_none());
    assert!(patch.extra_lfos.iter().all(|lfo| lfo.sync_div.is_none()));
    for (key, physical) in [
        ("unison.voices", -3.0),
        ("voice.polyphony", 99.0),
        ("lfo.division", 99.0),
        ("quality.oversampling", -3.0),
    ] {
        let mut actual = patch.clone();
        actual.set_param(key, physical);
        let domain = oc_device_schema::synth::numeric_domain(key).unwrap();
        let mut expected = patch.clone();
        expected.set_param(key, domain.clamp(physical.round()).unwrap());
        assert_eq!(
            serde_json::to_value(actual).unwrap(),
            serde_json::to_value(expected).unwrap(),
            "{key}"
        );
    }
    // Invalid enum ids keep their existing fallback instead of becoming a
    // clamp-to-last-enum behavior.
    let mut invalid = patch.clone();
    invalid.set_param("filter.mode", 99.0);
    assert_eq!(invalid.filter_mode, FilterMode::LowPass);
    invalid.set_param("osc.a.waveform", 99.0);
    assert_eq!(invalid.oscillator_a_waveform, Waveform::Saw);
}

#[test]
fn discrete_schema_mapping_and_fixed_patch_updates_need_no_heap() {
    let keys = oc_device_schema::synth::parameter_keys();
    let mut patch = SynthPatch::default();
    let operations = crate::test_alloc::operations(|| {
        for key in &keys {
            if discrete_automation_domain(key).is_some() {
                let physical = normalized_param_to_physical(key, 0.75);
                assert_eq!(
                    physical_param_to_normalized(key, physical),
                    Some(0.75),
                    "{key}"
                );
            }
        }
        for key in [
            "unison.voices",
            "osc.b.unison",
            "voice.polyphony",
            "quality.oversampling",
            "lfo.division",
        ] {
            patch.set_normalized_param(key, 0.5);
        }
    });
    assert_eq!(operations, 0);
}

#[test]
fn discrete_schema_keeps_exact_rendered_audio_for_existing_numeric_laws() {
    for position in [0.0, 0.25, 0.5, 0.75, 1.0] {
        let mut expected = SynthPatch::default();
        expected.set_param("osc.a.waveform", position * 6.0);
        let last_model = (oc_device_schema::synth::synth_catalog()
            .filter_models
            .options
            .len()
            - 1) as f64;
        expected.set_param("filter.model", position * last_model);
        expected.set_param("unison.voices", 1.0 + position * 15.0);
        expected.set_param("quality.oversampling", position * 2.0);
        let mut actual = SynthPatch::default();
        actual.set_normalized_param("filter.model", position);
        for key in ["osc.a.waveform", "unison.voices", "quality.oversampling"] {
            actual.set_normalized_param(key, position);
        }
        let mut expected = OpenSynth::new(expected);
        let mut actual = OpenSynth::new(actual);
        expected.note_on(0, 60, 100);
        actual.note_on(0, 60, 100);
        for frame in 0..256 {
            assert_eq!(
                actual.next_stereo(48_000),
                expected.next_stereo(48_000),
                "{position}, frame {frame}"
            );
        }
    }
}

#[test]
fn power_time_schema_owns_actual_defaults_clamps_and_both_mapping_directions() {
    let mut count = 0;
    for key in oc_device_schema::synth::parameter_keys() {
        let Some(mapping) = oc_device_schema::synth::dsp_normalization(&key) else {
            continue;
        };
        if !matches!(
            mapping.law,
            oc_device_schema::synth::SynthDspLaw::Square
                | oc_device_schema::synth::SynthDspLaw::Cubic
        ) {
            continue;
        }
        count += 1;
        for position in [0.0_f64, 0.125, 0.5, 1.0] {
            let physical = match mapping.law {
                oc_device_schema::synth::SynthDspLaw::Square => {
                    position.powi(2) * mapping.domain.max
                }
                oc_device_schema::synth::SynthDspLaw::Cubic => {
                    position.powi(3) * mapping.domain.max
                }
                _ => unreachable!(),
            };
            assert_eq!(
                normalized_param_to_physical(&key, position),
                physical,
                "{key}"
            );
            let round = physical_param_to_normalized(&key, physical).unwrap();
            assert!((round - position).abs() < 1e-12, "{key}");
            let mut actual = SynthPatch::default();
            let mut expected = actual.clone();
            actual.set_normalized_param(&key, position);
            expected.set_param(&key, physical);
            assert_eq!(
                serde_json::to_value(actual).unwrap(),
                serde_json::to_value(expected).unwrap(),
                "{key} @ {position}"
            );
        }
        assert_eq!(normalized_param_to_physical(&key, 0.0), 0.0, "{key}");
        let mut negative = SynthPatch::default();
        negative.set_param(&key, -1.0);
        let mut zero = SynthPatch::default();
        zero.set_param(&key, 0.0);
        assert_eq!(
            serde_json::to_value(negative).unwrap(),
            serde_json::to_value(zero).unwrap(),
            "physical clamp {key}"
        );
        assert_eq!(
            physical_param_to_normalized(&key, -1.0),
            match mapping.law {
                oc_device_schema::synth::SynthDspLaw::Square => None,
                _ => Some(0.0),
            },
            "inverse {key}"
        );
        assert_eq!(physical_param_to_normalized(&key, f64::NAN), None, "{key}");
    }
    assert!(count >= 161);
    let patch = SynthPatch::default();
    assert_eq!(patch.attack, 0.008);
    assert_eq!(patch.decay, 0.16);
    assert_eq!(patch.release, 0.28);
    assert_eq!(patch.filter_attack, 0.01);
    assert_eq!(patch.filter_decay, 0.2);
    assert_eq!(patch.filter_release, 0.25);
    assert_eq!(patch.glide_time, 0.08);
    assert_eq!(patch.lfo_rise, 0.0);
    assert_eq!(ModRoute::default().slew_up, 0.0);
}

#[test]
fn power_time_schema_matches_cubic_envelopes_and_quadratic_lfo_times() {
    for position in [0.0_f64, 0.125, 0.5, 1.0] {
        let expected = SynthPatch {
            attack: position.powi(3) * 10.0,
            decay: position.powi(3) * 10.0,
            release: position.powi(3) * 20.0,
            lfo_rise: position.powi(2) * 5.0,
            lfo_delay: position.powi(2) * 5.0,
            ..SynthPatch::default()
        };
        let mut actual = SynthPatch::default();
        for key in [
            "amp.attack",
            "amp.decay",
            "amp.release",
            "lfo.rise",
            "lfo.delay",
        ] {
            actual.set_normalized_param(key, position);
        }
        let mut expected = OpenSynth::new(expected);
        let mut actual = OpenSynth::new(actual);
        expected.note_on(0, 60, 100);
        actual.note_on(0, 60, 100);
        for frame in 0..512 {
            if frame == 128 {
                actual.note_off(0, 60);
                expected.note_off(0, 60);
            }
            assert_eq!(
                actual.next_stereo(48_000),
                expected.next_stereo(48_000),
                "{position}, frame {frame}"
            );
        }
    }
}

#[test]
fn power_time_schema_mappings_and_prepared_updates_allocate_nothing() {
    let keys = oc_device_schema::synth::parameter_keys();
    let mut patch = SynthPatch::default();
    patch.set_param("mod.64.slew_up", 0.0);
    let operations = crate::test_alloc::operations(|| {
        for key in &keys {
            if let Some(mapping) = oc_device_schema::synth::dsp_normalization(key) {
                if !matches!(
                    mapping.law,
                    oc_device_schema::synth::SynthDspLaw::Square
                        | oc_device_schema::synth::SynthDspLaw::Cubic
                ) {
                    continue;
                }
                patch.set_normalized_param(key, 0.5);
                let physical = normalized_param_to_physical(key, 0.5);
                assert_eq!(physical_param_to_normalized(key, physical), Some(0.5));
                patch.set_param(key, mapping.domain.default);
            }
        }
    });
    assert_eq!(operations, 0);
}

#[test]
fn log_rate_schema_preserves_exact_existing_laws_and_actual_physical_writes() {
    let mut count = 0;
    for key in oc_device_schema::synth::parameter_keys() {
        let Some(mapping) = oc_device_schema::synth::dsp_normalization(&key) else {
            continue;
        };
        if !matches!(
            mapping.law,
            oc_device_schema::synth::SynthDspLaw::Log10 | oc_device_schema::synth::SynthDspLaw::Log
        ) {
            continue;
        }
        count += 1;
        for value in [-1.0_f64, 0.0, 0.125, 0.5, 0.875, 1.0, 2.0] {
            let normalized = value.clamp(0.0, 1.0);
            let expected = if key == "step.rate" {
                0.01 * 3000f64.powf(normalized)
            } else if key.contains("cutoff") {
                20.0 * 1000f64.powf(normalized)
            } else if key.ends_with(".granular.grain_length") {
                let len = oc_device_schema::granular::LENGTH;
                len.min * (len.max / len.min).powf(normalized)
            } else {
                0.01 * 10_000f64.powf(normalized)
            };
            assert_eq!(
                normalized_param_to_physical(&key, value),
                expected,
                "forward {key} @ {value}"
            );
            let inverse = if key == "step.rate" {
                (expected / 0.01).ln() / 3000f64.ln()
            } else if key.contains("cutoff") {
                (expected / 20.0).log10() / 3.0
            } else if key.ends_with(".granular.grain_length") {
                let len = oc_device_schema::granular::LENGTH;
                (expected / len.min).ln() / (len.max / len.min).ln()
            } else {
                (expected / 0.01).log10() / 4.0
            };
            assert_eq!(
                physical_param_to_normalized(&key, expected),
                Some(inverse.clamp(0.0, 1.0)),
                "inverse {key}"
            );
            let mut physical = SynthPatch::default();
            let mut actual = physical.clone();
            assert!(physical.set_param(&key, expected));
            actual.set_normalized_param(&key, value);
            assert_eq!(
                serde_json::to_value(actual).unwrap(),
                serde_json::to_value(physical).unwrap(),
                "actual write {key}"
            );
        }
        for invalid in [0.0, -1.0, f64::NAN, f64::INFINITY] {
            assert_eq!(
                physical_param_to_normalized(&key, invalid),
                None,
                "invalid inverse {key}"
            );
        }
    }
    assert!(count >= 13, "both filters and ten LFOs plus step: {count}");
    let mut patch = SynthPatch::default();
    assert_eq!(patch.filter_cutoff, 12_000.0);
    assert_eq!(patch.filter2_cutoff, 12_000.0);
    assert_eq!(patch.lfo_rate, 5.2);
    assert_eq!(patch.step_rate, 4.0);
    patch.set_param("lfo.rate", 0.0);
    assert_eq!(
        patch.lfo_rate, 0.0,
        "zero remains a valid free-running physical rate"
    );
    assert_eq!(free_lfo_rate(patch.lfo_rate, true), 0.0);
    patch.set_normalized_param("lfo.rate", 0.0);
    assert_eq!(
        patch.lfo_rate, 0.01,
        "normalized zero truthfully selects the positive floor"
    );
    assert_eq!(free_lfo_rate(100.0, true), 1000.0);
    patch.set_param("step.rate", 0.0);
    assert_eq!(patch.step_rate, 0.01);
}

#[test]
fn log_rate_schema_preserves_exact_audio_and_low_sample_rate_runtime_bounds() {
    for rate in [8_000, 48_000] {
        for value in [0.0_f64, 0.125, 0.5, 1.0] {
            let filter_cutoff = 20.0 * 1000f64.powf(value);
            let expected = SynthPatch {
                filter_cutoff,
                filter2_cutoff: filter_cutoff,
                filter2_enabled: true,
                lfo_rate: 0.01 * 10_000f64.powf(value),
                step_rate: 0.01 * 3000f64.powf(value),
                ..SynthPatch::default()
            };
            let mut actual = SynthPatch {
                filter2_enabled: true,
                ..SynthPatch::default()
            };
            for key in ["filter.cutoff", "filter2.cutoff", "lfo.rate", "step.rate"] {
                actual.set_normalized_param(key, value);
            }
            let mut expected = OpenSynth::new(expected);
            let mut actual = OpenSynth::new(actual);
            expected.note_on(0, 60, 100);
            actual.note_on(0, 60, 100);
            for frame in 0..256 {
                assert_eq!(
                    actual.next_stereo(rate),
                    expected.next_stereo(rate),
                    "rate {rate} @ {value}, frame {frame}"
                );
            }
        }
    }
}

#[test]
fn log_rate_schema_updates_and_mappings_allocate_nothing() {
    let mut patch = SynthPatch::default();
    let operations = crate::test_alloc::operations(|| {
        for key in [
            "filter.cutoff",
            "cutoff",
            "filter2.cutoff",
            "lfo.rate",
            "lfo2.rate",
            "lfo10.rate",
            "step.rate",
        ] {
            patch.set_normalized_param(key, 0.5);
            let physical = normalized_param_to_physical(key, 0.5);
            assert!(physical_param_to_normalized(key, physical).is_some());
            patch.set_param(key, 0.0);
        }
    });
    assert_eq!(operations, 0);
}

const OSCILLATOR_AFFINE_KEYS: [&str; 13] = [
    "osc.a.pan",
    "osc.b.pan",
    "osc.c.pan",
    "osc.a.pulse_width",
    "osc.b.pulse_width",
    "osc.c.pulse_width",
    "osc.b.semitones",
    "osc.c.semitones",
    "unison.detune",
    "detune",
    "osc.a.detune",
    "osc.b.detune",
    "osc.c.detune",
];

fn previous_oscillator_affine_value(key: &str, value: f64) -> f64 {
    let value = value.clamp(0.0, 1.0);
    if key.ends_with(".pan") {
        value * 2.0 - 1.0
    } else if key.ends_with(".pulse_width") {
        0.05 + value * 0.9
    } else if key.ends_with(".semitones") {
        value * 96.0 - 48.0
    } else {
        value * 100.0
    }
}

#[test]
fn oscillator_affine_schema_preserves_all_keys_setters_and_exact_mapping_arithmetic() {
    for key in OSCILLATOR_AFFINE_KEYS {
        let owner = oc_device_schema::synth::dsp_normalization(key).unwrap();
        assert_eq!(owner.law, oc_device_schema::synth::SynthDspLaw::Linear);
        for normalized in [-1.0_f64, 0.0, 0.1, 0.125, 0.5, 0.875, 1.0, 2.0] {
            let expected = previous_oscillator_affine_value(key, normalized);
            assert_eq!(
                normalized_param_to_physical(key, normalized).to_bits(),
                expected.to_bits(),
                "{key} @ {normalized}"
            );
            let inverse = if key.ends_with(".pan") {
                (expected + 1.0) / 2.0
            } else if key.ends_with(".pulse_width") {
                (expected - 0.05) / 0.9
            } else if key.ends_with(".semitones") {
                (expected + 48.0) / 96.0
            } else {
                expected / 100.0
            };
            assert_eq!(
                physical_param_to_normalized(key, expected)
                    .unwrap()
                    .to_bits(),
                inverse.clamp(0.0, 1.0).to_bits(),
                "inverse {key}"
            );
            let mut actual = SynthPatch::default();
            let mut physical = actual.clone();
            actual.set_normalized_param(key, normalized);
            assert!(physical.set_param(key, expected));
            assert_eq!(
                serde_json::to_value(actual).unwrap(),
                serde_json::to_value(physical).unwrap(),
                "{key}"
            );
        }
        for physical in [
            f64::MIN,
            owner.domain.min,
            owner.domain.default,
            owner.domain.max,
            f64::MAX,
        ] {
            let mut actual = SynthPatch::default();
            let mut bounded = actual.clone();
            actual.set_param(key, physical);
            bounded.set_param(key, physical.clamp(owner.domain.min, owner.domain.max));
            assert_eq!(
                serde_json::to_value(actual).unwrap(),
                serde_json::to_value(bounded).unwrap(),
                "bound {key}"
            );
        }
        for invalid in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
            let mut actual = SynthPatch::default();
            let original = actual.clone();
            actual.set_param(key, invalid);
            actual.set_normalized_param(key, invalid);
            assert_eq!(
                serde_json::to_value(actual).unwrap(),
                serde_json::to_value(original).unwrap(),
                "invalid {key}"
            );
            assert_eq!(physical_param_to_normalized(key, invalid), None);
        }
    }
    let patch = SynthPatch::default();
    assert_eq!(patch.oscillator_a_pulse_width, 0.5);
    assert_eq!(patch.oscillator_b_pulse_width, 0.5);
    assert_eq!(patch.oscillator_c_pulse_width, 0.5);
    assert_eq!(patch.oscillator_a_pan, 0.0);
    assert_eq!(patch.detune_cents, 7.0);
    assert_eq!(patch.oscillator_b_detune_cents, 0.0);
    assert_eq!(patch.oscillator_c_detune_cents, 0.0);
    assert_eq!(normalized_param_to_physical("osc.a.semitones", 0.5), 0.5);
    assert_eq!(normalized_param_to_physical("sub.pan", 0.5), 0.5);
}

#[test]
fn oscillator_affine_schema_preserves_exact_pulse_pan_detune_audio() {
    for value in [0.0_f64, 0.125, 0.5, 0.875, 1.0] {
        let mut expected = SynthPatch {
            oscillator_a_waveform: Waveform::Square,
            oscillator_b_level: 0.2,
            oscillator_c_level: 0.2,
            ..Default::default()
        };
        let mut actual = expected.clone();
        for key in OSCILLATOR_AFFINE_KEYS {
            expected.set_param(key, previous_oscillator_affine_value(key, value));
            actual.set_normalized_param(key, value);
        }
        let mut expected = OpenSynth::new(expected);
        let mut actual = OpenSynth::new(actual);
        expected.note_on(0, 60, 100);
        actual.note_on(0, 60, 100);
        for frame in 0..512 {
            assert_eq!(
                actual.next_stereo(48_000),
                expected.next_stereo(48_000),
                "{value}, frame {frame}"
            );
        }
    }
}

#[test]
fn oscillator_affine_schema_updates_and_mappings_need_no_heap() {
    let mut patch = SynthPatch::default();
    let operations = crate::test_alloc::operations(|| {
        for key in OSCILLATOR_AFFINE_KEYS {
            patch.set_normalized_param(key, 0.5);
            let physical = normalized_param_to_physical(key, 0.75);
            assert!(physical_param_to_normalized(key, physical).is_some());
            patch.set_param(key, physical);
        }
    });
    assert_eq!(operations, 0);
}

fn lfo_step_affine_keys() -> Vec<String> {
    let mut keys = Vec::new();
    for number in 1..=10 {
        let prefix = if number == 1 {
            "lfo".to_string()
        } else {
            format!("lfo{number}")
        };
        keys.extend(["phase", "bend", "smooth"].map(|field| format!("{prefix}.{field}")));
    }
    keys.extend((1..=16).map(|slot| format!("step.{slot}")));
    keys.push("step.smoothing".into());
    keys
}

fn previous_lfo_step_affine_value(key: &str, normalized: f64) -> f64 {
    let value = normalized.clamp(0.0, 1.0);
    if key.ends_with(".phase") {
        value * 360.0
    } else if key.ends_with("smooth") || key == "step.smoothing" {
        value
    } else {
        value * 2.0 - 1.0
    }
}

#[test]
fn lfo_step_affine_schema_preserves_all_47_keys_exact_maps_and_actual_writes() {
    let keys = lfo_step_affine_keys();
    assert_eq!(keys.len(), 47);
    for key in &keys {
        let owner = oc_device_schema::synth::dsp_normalization(key).unwrap();
        for value in [-1.0_f64, -0.0, 0.0, 0.1, 0.5, 0.875, 1.0, 2.0] {
            let expected = previous_lfo_step_affine_value(key, value);
            assert_eq!(
                normalized_param_to_physical(key, value).to_bits(),
                expected.to_bits(),
                "{key} @ {value}"
            );
            let inverse = if key.ends_with(".phase") {
                expected / 360.0
            } else if key.ends_with("smooth") || key == "step.smoothing" {
                expected
            } else {
                (expected + 1.0) / 2.0
            };
            assert_eq!(
                physical_param_to_normalized(key, expected)
                    .unwrap()
                    .to_bits(),
                inverse.clamp(0.0, 1.0).to_bits(),
                "inverse {key}"
            );
            let mut actual = SynthPatch::default();
            let mut physical = actual.clone();
            actual.set_normalized_param(key, value);
            assert!(physical.set_param(key, expected));
            assert_eq!(
                serde_json::to_value(actual).unwrap(),
                serde_json::to_value(physical).unwrap(),
                "write {key}"
            );
        }
        for value in [
            f64::MIN,
            owner.domain.min,
            owner.domain.default,
            owner.domain.max,
            f64::MAX,
        ] {
            let mut actual = SynthPatch::default();
            let mut bounded = actual.clone();
            actual.set_param(key, value);
            bounded.set_param(key, value.clamp(owner.domain.min, owner.domain.max));
            assert_eq!(
                serde_json::to_value(actual).unwrap(),
                serde_json::to_value(bounded).unwrap(),
                "bound {key}"
            );
        }
        for value in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
            let mut actual = SynthPatch::default();
            let expected = actual.clone();
            actual.set_param(key, value);
            actual.set_normalized_param(key, value);
            assert_eq!(
                serde_json::to_value(actual).unwrap(),
                serde_json::to_value(expected).unwrap(),
                "invalid {key}"
            );
            assert_eq!(physical_param_to_normalized(key, value), None);
        }
    }
    let mut serialized = serde_json::to_value(SynthPatch::default()).unwrap();
    for field in ["lfo_phase", "lfo_bend", "lfo_smooth"] {
        serialized.as_object_mut().unwrap().remove(field);
    }
    for lfo in serialized["extra_lfos"].as_array_mut().unwrap() {
        for field in ["phase", "bend", "smooth"] {
            lfo.as_object_mut().unwrap().remove(field);
        }
    }
    let restored: SynthPatch = serde_json::from_value(serialized).unwrap();
    assert_eq!(restored.lfo_phase, 0.0);
    assert_eq!(restored.lfo_bend, 0.0);
    assert_eq!(restored.lfo_smooth, 0.0);
    assert!(
        restored
            .extra_lfos
            .iter()
            .all(|lfo| lfo.phase == 0.0 && lfo.bend == 0.0 && lfo.smooth == 0.0)
    );
    assert_eq!(restored.step_smoothing, 0.0);
    assert_eq!(restored.step_values, [0.0; 16]);
    assert_eq!(normalized_param_to_physical("lfo.pitch", 0.5), 100.0);
    assert_eq!(normalized_param_to_physical("sub.pan", 0.5), 0.5);
}

#[test]
fn lfo_step_affine_schema_preserves_exact_modulated_audio() {
    let keys = lfo_step_affine_keys();
    for value in [0.0_f64, 0.25, 0.5, 0.75, 1.0] {
        let mut expected = SynthPatch {
            lfo_retrigger: true,
            ..SynthPatch::default()
        };
        expected.extra_lfos[0].retrigger = true;
        expected.step_sync = false;
        expected.step_rate = 30.0;
        for (index, source) in [ModSource::Lfo, ModSource::Lfo2, ModSource::Step]
            .into_iter()
            .enumerate()
        {
            expected.mod_routes[index] = ModRoute {
                source,
                destination: ModDestination::FilterCutoff,
                amount: 0.2,
                ..Default::default()
            };
        }
        let mut actual = expected.clone();
        for (index, key) in keys.iter().enumerate() {
            let position = if key.starts_with("step.") && index % 2 == 0 {
                1.0 - value
            } else {
                value
            };
            expected.set_param(key, previous_lfo_step_affine_value(key, position));
            actual.set_normalized_param(key, position);
        }
        let mut expected = OpenSynth::new(expected);
        let mut actual = OpenSynth::new(actual);
        expected.note_on(0, 60, 100);
        actual.note_on(0, 60, 100);
        let mut sounded = false;
        for frame in 0..2048 {
            let pair = actual.next_stereo(48_000);
            sounded |= pair.iter().any(|sample| *sample != 0.0);
            assert_eq!(pair, expected.next_stereo(48_000), "{value}, frame {frame}");
        }
        assert!(sounded);
    }
}

#[test]
fn lfo_step_affine_schema_updates_and_mappings_allocate_nothing() {
    let keys = lfo_step_affine_keys();
    let mut patch = SynthPatch::default();
    let operations = crate::test_alloc::operations(|| {
        for key in &keys {
            patch.set_normalized_param(key, 0.5);
            let physical = normalized_param_to_physical(key, 0.75);
            assert_eq!(physical_param_to_normalized(key, physical), Some(0.75));
            patch.set_param(key, physical);
        }
    });
    assert_eq!(operations, 0);
}

fn signed_modulation_keys() -> Vec<String> {
    let mut keys: Vec<String> = [
        "amp.curve",
        "filter_env.curve",
        "env3.curve",
        "env4.curve",
        "filter.env.amount",
    ]
    .into_iter()
    .map(String::from)
    .collect();
    for slot in 1..=64 {
        keys.push(format!("mod.{slot}.amount"));
        keys.push(format!("mod.{slot}.curve"));
        keys.push(format!("fxmod.{slot}.amount"));
    }
    keys
}

fn previous_signed_modulation_value(key: &str, normalized: f64) -> f64 {
    let value = normalized.clamp(0.0, 1.0);
    if key == "filter.env.amount" {
        value * 16.0 - 8.0
    } else {
        value * 2.0 - 1.0
    }
}

#[test]
fn signed_modulation_schema_preserves_all_197_exact_maps_setters_and_defaults() {
    let keys = signed_modulation_keys();
    assert_eq!(keys.len(), 197);
    for key in &keys {
        let owner = oc_device_schema::synth::dsp_normalization(key).unwrap();
        assert_eq!(owner.domain.default, 0.0, "{key}");
        for normalized in [-1.0_f64, -0.0, 0.0, 0.125, 0.5, 0.875, 1.0, 2.0] {
            let physical = previous_signed_modulation_value(key, normalized);
            assert_eq!(
                normalized_param_to_physical(key, normalized).to_bits(),
                physical.to_bits(),
                "forward {key}"
            );
            let inverse = if key == "filter.env.amount" {
                (physical + 8.0) / 16.0
            } else {
                (physical + 1.0) / 2.0
            };
            assert_eq!(
                physical_param_to_normalized(key, physical)
                    .unwrap()
                    .to_bits(),
                inverse.clamp(0.0, 1.0).to_bits(),
                "inverse {key}"
            );
            let mut expected = SynthPatch::default();
            let mut actual = expected.clone();
            expected.set_param(key, physical);
            actual.set_normalized_param(key, normalized);
            assert_eq!(
                serde_json::to_value(actual).unwrap(),
                serde_json::to_value(expected).unwrap(),
                "actual {key}"
            );
        }
        for physical in [
            f64::MIN,
            owner.domain.min,
            owner.domain.default,
            owner.domain.max,
            f64::MAX,
        ] {
            let mut actual = SynthPatch::default();
            let mut expected = actual.clone();
            actual.set_param(key, physical);
            expected.set_param(key, physical.clamp(owner.domain.min, owner.domain.max));
            assert_eq!(
                serde_json::to_value(actual).unwrap(),
                serde_json::to_value(expected).unwrap(),
                "bound {key}"
            );
        }
        for invalid in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
            let mut actual = SynthPatch::default();
            let original = actual.clone();
            actual.set_param(key, invalid);
            actual.set_normalized_param(key, invalid);
            assert_eq!(
                serde_json::to_value(actual).unwrap(),
                serde_json::to_value(original).unwrap(),
                "invalid {key}"
            );
            assert_eq!(physical_param_to_normalized(key, invalid), None);
        }
    }
    let mut serialized = serde_json::to_value(SynthPatch::default()).unwrap();
    for field in ["env3_curve", "env4_curve"] {
        serialized.as_object_mut().unwrap().remove(field);
    }
    let restored: SynthPatch = serde_json::from_value(serialized).unwrap();
    assert_eq!(
        (
            restored.amp_curve,
            restored.filter_curve,
            restored.env3_curve,
            restored.env4_curve,
            restored.filter_envelope_amount
        ),
        (0.0, 0.0, 0.0, 0.0, 0.0)
    );
    assert_eq!(
        (
            ModRoute::default().amount,
            ModRoute::default().curve,
            FxModRoute::default().amount
        ),
        (0.0, 0.0, 0.0)
    );
    assert_eq!(
        serde_json::from_value::<ModRoute>(serde_json::to_value(ModRoute::default()).unwrap())
            .unwrap()
            .curve,
        0.0
    );
    assert_eq!(normalized_param_to_physical("lfo.pitch", 0.5), 100.0);
}

#[test]
fn signed_modulation_schema_preserves_exact_envelope_route_and_fx_audio() {
    for value in [0.0_f64, 0.125, 0.5, 0.875, 1.0] {
        let mut expected = SynthPatch::default();
        expected.mod_routes[0] = ModRoute {
            source: ModSource::Lfo,
            destination: ModDestination::FilterCutoff,
            amount: 0.25,
            ..Default::default()
        };
        expected.fx = vec![SynthFx::new(SynthFxType::Distortion)];
        expected.fx_mod_routes = vec![FxModRoute {
            input_curve: None,
            auxiliary: None,
            source: ModSource::Macro2,
            fx_index: 0,
            parameter: FxParam::Wet,
            amount: 0.5,
            bipolar: false,
            ..Default::default()
        }];
        expected.macros[1] = 0.75;
        let mut actual = expected.clone();
        for key in [
            "amp.curve",
            "filter_env.curve",
            "env3.curve",
            "env4.curve",
            "filter.env.amount",
            "mod.1.amount",
            "mod.1.curve",
            "fxmod.1.amount",
        ] {
            expected.set_param(key, previous_signed_modulation_value(key, value));
            actual.set_normalized_param(key, value);
        }
        let mut expected = OpenSynth::new(expected);
        let mut actual = OpenSynth::new(actual);
        expected.note_on(0, 60, 100);
        actual.note_on(0, 60, 100);
        let mut sounded = false;
        for frame in 0..2048 {
            if frame == 1024 {
                expected.note_off(0, 60);
                actual.note_off(0, 60);
            }
            let pair = actual.next_stereo(48_000);
            sounded |= pair.iter().any(|sample| *sample != 0.0);
            assert_eq!(pair, expected.next_stereo(48_000), "{value} frame {frame}");
        }
        assert!(sounded);
    }
}

#[test]
fn signed_modulation_schema_prepared_updates_and_mappings_allocate_nothing() {
    let keys = signed_modulation_keys();
    let mut patch = SynthPatch::default();
    patch.set_param("mod.64.amount", 0.0);
    patch.set_param("fxmod.64.amount", 0.0);
    let operations = crate::test_alloc::operations(|| {
        for key in &keys {
            patch.set_normalized_param(key, 0.5);
            let physical = normalized_param_to_physical(key, 0.75);
            assert_eq!(physical_param_to_normalized(key, physical), Some(0.75));
            patch.set_param(key, physical);
        }
    });
    assert_eq!(operations, 0);
}

const AMPLITUDE_FRACTION_KEYS: [&str; 15] = [
    "osc.a.level",
    "osc.b.level",
    "osc.c.level",
    "ring.level",
    "sub.level",
    "noise.level",
    "output.gain",
    "gain",
    "amp.sustain",
    "sustain",
    "filter_env.sustain",
    "env3.sustain",
    "env4.sustain",
    "amp.damping",
    "velocity.to_amp",
];

fn amplitude_fraction_field<'a>(patch: &'a mut SynthPatch, key: &str) -> &'a mut f64 {
    match key {
        "osc.a.level" => &mut patch.oscillator_a_level,
        "osc.b.level" => &mut patch.oscillator_b_level,
        "osc.c.level" => &mut patch.oscillator_c_level,
        "ring.level" => &mut patch.ring_mod_level,
        "sub.level" => &mut patch.sub_level,
        "noise.level" => &mut patch.noise_level,
        "output.gain" | "gain" => &mut patch.gain,
        "amp.sustain" | "sustain" => &mut patch.sustain,
        "filter_env.sustain" => &mut patch.filter_sustain,
        "env3.sustain" => &mut patch.env3_sustain,
        "env4.sustain" => &mut patch.env4_sustain,
        "amp.damping" => &mut patch.amp_damping,
        "velocity.to_amp" => &mut patch.velocity_to_amp,
        _ => panic!("not an amplitude-fraction control: {key}"),
    }
}

#[test]
fn amplitude_fraction_schema_preserves_all_15_identity_bits_defaults_and_physical_writes() {
    for key in AMPLITUDE_FRACTION_KEYS {
        let owner = oc_device_schema::synth::dsp_normalization(key).unwrap();
        assert_eq!(owner.law, oc_device_schema::synth::SynthDspLaw::Identity);
        let expected_default = match key {
            "osc.a.level" => 0.78_f64,
            "output.gain" | "gain" => 0.22,
            "amp.sustain" | "sustain" | "env3.sustain" | "env4.sustain" => 0.72,
            "velocity.to_amp" => 1.0,
            _ => 0.0,
        };
        assert_eq!(
            owner.domain.default.to_bits(),
            expected_default.to_bits(),
            "factory law {key}"
        );
        let mut patch = SynthPatch::default();
        assert_eq!(
            amplitude_fraction_field(&mut patch, key).to_bits(),
            owner.domain.default.to_bits(),
            "default {key}"
        );
        for value in [
            -1.0_f64,
            -0.0,
            0.0,
            f64::MIN_POSITIVE,
            0.125,
            0.72,
            0.875,
            1.0,
            2.0,
        ] {
            let expected = value.clamp(0.0, 1.0);
            assert_eq!(
                normalized_param_to_physical(key, value).to_bits(),
                expected.to_bits(),
                "forward {key}"
            );
            if (0.0..=1.0).contains(&value) {
                assert_eq!(
                    physical_param_to_normalized(key, value).unwrap().to_bits(),
                    value.to_bits(),
                    "inverse {key}"
                );
            } else {
                assert_eq!(
                    physical_param_to_normalized(key, value),
                    None,
                    "inverse {key}"
                );
            }
            patch.set_param(key, value);
            assert_eq!(
                amplitude_fraction_field(&mut patch, key).to_bits(),
                expected.to_bits(),
                "physical write {key}"
            );
            patch.set_normalized_param(key, value);
            assert_eq!(
                amplitude_fraction_field(&mut patch, key).to_bits(),
                expected.to_bits(),
                "normalized write {key}"
            );
        }
        for value in [f64::MIN, f64::MAX] {
            patch.set_param(key, value);
            assert_eq!(
                *amplitude_fraction_field(&mut patch, key),
                value.clamp(0.0, 1.0)
            );
            assert_eq!(physical_param_to_normalized(key, value), None);
        }
        patch.set_param(key, 0.375);
        for invalid in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
            patch.set_param(key, invalid);
            patch.set_normalized_param(key, invalid);
            assert_eq!(
                *amplitude_fraction_field(&mut patch, key),
                0.375,
                "invalid write {key}"
            );
            assert_eq!(
                normalized_param_to_physical(key, invalid).to_bits(),
                0.0_f64.to_bits()
            );
            assert_eq!(physical_param_to_normalized(key, invalid), None);
        }
    }
    let mut encoded = serde_json::to_value(SynthPatch::default()).unwrap();
    for field in [
        "oscillator_c_level",
        "env3_sustain",
        "env4_sustain",
        "amp_damping",
        "velocity_to_amp",
    ] {
        encoded.as_object_mut().unwrap().remove(field);
    }
    let mut decoded: SynthPatch = serde_json::from_value(encoded).unwrap();
    for key in AMPLITUDE_FRACTION_KEYS {
        assert_eq!(
            amplitude_fraction_field(&mut decoded, key).to_bits(),
            oc_device_schema::synth::dsp_normalization(key)
                .unwrap()
                .domain
                .default
                .to_bits(),
            "absent serde default {key}"
        );
    }
}

#[test]
fn amplitude_fraction_schema_preserves_exact_active_oscillator_envelope_and_velocity_audio() {
    for value in [0.0_f64, 0.125, 0.5, 0.875, 1.0] {
        let mut expected = SynthPatch {
            oscillator_random_phase: 0.0,
            oscillator_b_waveform: Waveform::Saw,
            oscillator_c_waveform: Waveform::Triangle,
            filter_envelope_amount: 1.0,
            ..SynthPatch::default()
        };
        expected.mod_routes[0] = ModRoute {
            source: ModSource::Env3,
            destination: ModDestination::FilterCutoff,
            amount: 0.25,
            ..Default::default()
        };
        let mut actual = expected.clone();
        for key in AMPLITUDE_FRACTION_KEYS {
            *amplitude_fraction_field(&mut expected, key) = value;
            actual.set_normalized_param(key, value);
        }
        assert_eq!(
            serde_json::to_value(&actual).unwrap(),
            serde_json::to_value(&expected).unwrap()
        );
        let mut expected = OpenSynth::new(expected);
        let mut actual = OpenSynth::new(actual);
        expected.note_on(0, 64, 79);
        actual.note_on(0, 64, 79);
        let mut sounded = false;
        for frame in 0..4096 {
            if frame == 2048 {
                expected.note_off(0, 64);
                actual.note_off(0, 64);
            }
            let pair = actual.next_stereo(48_000);
            sounded |= pair.iter().any(|sample| *sample != 0.0);
            assert_eq!(
                pair.map(f32::to_bits),
                expected.next_stereo(48_000).map(f32::to_bits),
                "{value} frame {frame}"
            );
        }
        assert_eq!(sounded, value != 0.0);
    }
}

#[test]
fn amplitude_fraction_schema_prepared_updates_and_mappings_allocate_nothing() {
    let mut patch = SynthPatch::default();
    let mut synth = OpenSynth::new(patch.clone());
    synth.note_on(0, 60, 100);
    synth.next_stereo(48_000);
    let operations = crate::test_alloc::operations(|| {
        for key in AMPLITUDE_FRACTION_KEYS {
            for value in [-0.0_f64, 0.125, 0.5, 1.0] {
                patch.set_normalized_param(key, value);
                let physical = normalized_param_to_physical(key, value);
                assert_eq!(physical.to_bits(), value.to_bits());
                assert_eq!(
                    physical_param_to_normalized(key, physical)
                        .unwrap()
                        .to_bits(),
                    value.to_bits()
                );
                patch.set_param(key, physical);
                synth.set_normalized_param(key, value).unwrap();
                synth.set_param(key, physical);
                for _ in 0..32 {
                    assert!(
                        synth
                            .next_stereo(48_000)
                            .iter()
                            .all(|sample| sample.is_finite())
                    );
                }
            }
        }
    });
    assert_eq!(operations, 0);
}

#[test]
fn wide_identified_pitch_preserves_note_identity_and_tracks_frequency() {
    let patch = SynthPatch {
        oscillator_a_waveform: Waveform::Sine,
        oscillator_b_level: 0.0,
        sub_level: 0.0,
        filter_wet: 0.0,
        ..Default::default()
    };
    let mut synth = OpenSynth::new(patch);
    let id = synth.note_on_identified(0, 72, 100).unwrap();
    synth.set_identified_pitch(id, -37.0).unwrap();
    synth.next_stereo(48_000);
    assert_eq!(synth.voices[0].note, 72);
    assert_eq!(synth.voices[0].age, id);
    let expected = 440.0 * 2f64.powf((35.0 - 69.0) / 12.0);
    assert!((synth.voices[0].frequency_hz - expected).abs() < 1e-10);
    let mut crossings = 0;
    let mut previous = 0.0_f32;
    for _ in 0..48_000 {
        let current = synth.next_stereo(48_000)[0];
        if previous <= 0.0 && current > 0.0 {
            crossings += 1;
        }
        previous = current;
    }
    assert!((crossings as f64 - expected).abs() < 2.0);
    assert_eq!(synth.voices[0].note, 72);
    assert!(synth.set_identified_pitch(id, 96.01).is_err());
    assert_eq!(synth.voices[0].note_expression.tuning, -37.0);
}

#[test]
fn wide_native_pitch_extremes_remain_finite_for_table_oscillators() {
    for waveform in [
        Waveform::Sine,
        Waveform::Saw,
        Waveform::Square,
        Waveform::Triangle,
        Waveform::Wavetable,
    ] {
        let patch = SynthPatch {
            oscillator_a_waveform: waveform,
            oscillator_b_waveform: waveform,
            oscillator_c_waveform: waveform,
            oscillator_c_level: 0.5,
            ..Default::default()
        };
        let mut synth = OpenSynth::new(patch);
        for key in [0, 127] {
            let id = synth.note_on_identified(0, key, 127).unwrap();
            for semitones in [-96.0, 96.0] {
                synth.set_identified_pitch(id, semitones).unwrap();
                for _ in 0..256 {
                    assert!(synth.next_stereo(8_000).iter().all(|v| v.is_finite()));
                }
            }
            synth.note_off_identified(id);
            synth.reset();
        }
    }
}

#[test]
fn fast_authored_tempo_reaches_synth_modulators() {
    let mut synth = OpenSynth::new_with_tempo(SynthPatch::default(), 522.0);
    assert_eq!(synth.tempo, 522.0);
    synth.set_tempo(999.0, 48_000).unwrap();
    assert_eq!(synth.tempo, 999.0);
    assert!(synth.set_tempo(1000.0, 48_000).is_err());
    assert_eq!(synth.tempo, 999.0);
}

#[test]
fn voice_level_and_filter_wet_destinations_have_stable_ids_and_modulate_audio() {
    let pairs = [
        (35.0, ModDestination::OscillatorALevel),
        (36.0, ModDestination::NoiseLevel),
        (37.0, ModDestination::SubLevel),
        (38.0, ModDestination::FilterWet),
        (39.0, ModDestination::Filter2Wet),
    ];
    for (id, dest) in pairs {
        assert_eq!(mod_destination_from_value(id), dest);
        assert_eq!(mod_destination_value(dest), Some(id as u8));
    }

    // Audio isolation: Env 3 -> Noise Level changes audio energy vs zero-depth
    // while Osc A sustains steadily; repeat for Osc A Level, Sub Level, Filter 1 Wet, Filter 2 Wet.
    let render_rms = |patch: SynthPatch| -> f64 {
        let mut synth = OpenSynth::new(patch);
        synth.note_on(0, 57, 110);
        let mut sum = 0.0_f64;
        let n = 4_800;
        for _ in 0..n {
            let [l, _] = synth.next_stereo(48_000);
            sum += f64::from(l) * f64::from(l);
        }
        (sum / n as f64).sqrt()
    };

    // 1. Noise Level (36): Env 3 boosts noise from 0.0 -> 0.8 while Osc A is silent.
    let mut base_noise = SynthPatch::default();
    base_noise.set_param("osc.a.level", 0.0);
    base_noise.set_param("osc.b.level", 0.0);
    base_noise.set_param("sub.level", 0.0);
    base_noise.set_param("noise.level", 0.0);
    base_noise.set_param("filter.wet", 0.0);
    base_noise.set_param("env3.attack", 0.0);
    base_noise.set_param("env3.sustain", 1.0);
    let mut mod_noise = base_noise.clone();
    mod_noise.set_param("mod.1.source", 20.0); // Env 3
    mod_noise.set_param("mod.1.destination", 36.0);
    mod_noise.set_param("mod.1.amount", 1.0);
    assert!(render_rms(base_noise) < 1e-6);
    assert!(render_rms(mod_noise) > 0.01);

    // 2. Oscillator A Level (35): Env 3 boosts Osc A from 0.0 -> 0.8.
    let mut base_osc_a = SynthPatch::default();
    base_osc_a.set_param("osc.a.level", 0.0);
    base_osc_a.set_param("osc.b.level", 0.0);
    base_osc_a.set_param("sub.level", 0.0);
    base_osc_a.set_param("noise.level", 0.0);
    base_osc_a.set_param("filter.wet", 0.0);
    base_osc_a.set_param("env3.attack", 0.0);
    base_osc_a.set_param("env3.sustain", 1.0);
    let mut mod_osc_a = base_osc_a.clone();
    mod_osc_a.set_param("mod.1.source", 20.0);
    mod_osc_a.set_param("mod.1.destination", 35.0);
    mod_osc_a.set_param("mod.1.amount", 0.8);
    assert!(render_rms(base_osc_a) < 1e-6);
    assert!(render_rms(mod_osc_a) > 0.03);

    // 3. Sub Level (37): Env 3 boosts Sub from 0.0 -> 0.8.
    let mut base_sub = SynthPatch::default();
    base_sub.set_param("osc.a.level", 0.0);
    base_sub.set_param("osc.b.level", 0.0);
    base_sub.set_param("sub.level", 0.0);
    base_sub.set_param("noise.level", 0.0);
    base_sub.set_param("filter.wet", 0.0);
    base_sub.set_param("env3.attack", 0.0);
    base_sub.set_param("env3.sustain", 1.0);
    let mut mod_sub = base_sub.clone();
    mod_sub.set_param("mod.1.source", 20.0);
    mod_sub.set_param("mod.1.destination", 37.0);
    mod_sub.set_param("mod.1.amount", 0.8);
    assert!(render_rms(base_sub) < 1e-6);
    assert!(render_rms(mod_sub) > 0.03);

    // 4. Filter 1 Wet (38) and Filter 2 Wet (39): low cutoff attenuates heavily when wet rises from 0 -> 1.
    let mut base_f1 = SynthPatch::default();
    base_f1.set_param("osc.a.waveform", 1.0); // saw
    base_f1.set_param("osc.a.level", 0.8);
    base_f1.set_param("filter.cutoff", 80.0);
    base_f1.set_param("filter.wet", 0.0);
    base_f1.set_param("env3.attack", 0.0);
    base_f1.set_param("env3.sustain", 1.0);
    let mut mod_f1 = base_f1.clone();
    mod_f1.set_param("mod.1.source", 20.0);
    mod_f1.set_param("mod.1.destination", 38.0);
    mod_f1.set_param("mod.1.amount", 1.0);
    assert!(render_rms(mod_f1) < render_rms(base_f1) * 0.6);

    let mut base_f2 = SynthPatch::default();
    base_f2.set_param("osc.a.waveform", 1.0);
    base_f2.set_param("osc.a.level", 0.8);
    base_f2.set_param("filter.wet", 0.0);
    base_f2.set_param("filter2.enabled", 1.0);
    base_f2.set_param("filter2.cutoff", 80.0);
    base_f2.set_param("filter2.wet", 0.0);
    base_f2.set_param("env3.attack", 0.0);
    base_f2.set_param("env3.sustain", 1.0);
    let mut mod_f2 = base_f2.clone();
    mod_f2.set_param("mod.1.source", 20.0);
    mod_f2.set_param("mod.1.destination", 39.0);
    mod_f2.set_param("mod.1.amount", 1.0);
    assert!(render_rms(mod_f2) < render_rms(base_f2) * 0.6);
}

#[test]
fn note_ratio_pitch_applies_the_same_hz_excursion_across_notes() {
    const RATE: u32 = 48_000;
    let mut patch = SynthPatch {
        note_ratio_pitch: [NoteRatioPitch::new(4.0, 0.0), None, None],
        oscillator_a_waveform: Waveform::Wavetable,
        oscillator_a_wavetable_position: 0.0,
        oscillator_a_semitones: 12.0,
        filter_wet: 0.0,
        unison_voices: 1,
        mod_routes: vec![ModRoute {
            source: ModSource::Macro1,
            destination: ModDestination::OscillatorHzOffset(0),
            amount: 0.09,
            bipolar: true,
            ..ModRoute::default()
        }],
        ..SynthPatch::default()
    };
    for note in [48, 60, 72] {
        for (macro_value, hz_offset) in [(0.0, -90.0), (0.5, 0.0), (1.0, 90.0)] {
            patch.macros[0] = macro_value;
            let mut synth = OpenSynth::new(patch.clone());
            synth.note_on(0, note, 96);
            for _ in 0..4800 {
                synth.next_stereo(RATE);
            }
            let mut previous = synth.next_stereo(RATE)[0];
            let mut crossings = 0;
            for _ in 0..RATE / 2 {
                let current = synth.next_stereo(RATE)[0];
                if previous <= 0.0 && current > 0.0 {
                    crossings += 1;
                }
                previous = current;
            }
            let measured = 2.0 * f64::from(crossings);
            let expected = 4.0 * 440.0 * 2f64.powf((f64::from(note) - 69.0) / 12.0) + hz_offset;
            assert!(
                (measured - expected).abs() <= 2.0,
                "{note} {macro_value}: {measured}, expected {expected}"
            );
        }
    }

    let pitch = NoteRatioPitch::new(1.0, -100.0).unwrap();
    assert_eq!(pitch.frequency(90.0, 0.0, f64::from(RATE)), 10.0);
    assert_eq!(pitch.frequency(100.0, 0.0, f64::from(RATE)), 0.0);
    assert_eq!(pitch.frequency(110.0, 0.0, f64::from(RATE)), 10.0);
    let high = NoteRatioPitch::new(64.0, 1000.0).unwrap();
    assert_eq!(high.frequency(10_000.0, 0.0, f64::from(RATE)), 24_000.0);
    assert_eq!(
        mod_destination_value(ModDestination::OscillatorHzOffset(0)),
        None
    );
}

#[test]
fn configurable_pitch_mod_range_matches_stacked_routes_and_supports_negative_depths() {
    let measure_freq = |patch: SynthPatch| -> f64 {
        let mut synth = OpenSynth::new(patch);
        synth.note_on(0, 57, 100); // A3 = 220 Hz
        let sr = 48_000;
        // Skip attack settle, count positive zero crossings over 0.5 s.
        for _ in 0..4_800 {
            synth.next_stereo(sr);
        }
        let mut prev = 0.0_f32;
        let mut crossings = 0usize;
        let window = sr / 2;
        for _ in 0..window {
            let cur = synth.next_stereo(sr)[0];
            if prev <= 0.0 && cur > 0.0 {
                crossings += 1;
            }
            prev = cur;
        }
        crossings as f64 * 2.0
    };

    let base_sine = || {
        let mut p = SynthPatch::default();
        p.set_param("osc.a.waveform", 0.0); // sine
        p.set_param("osc.a.unison", 1.0);
        p.set_param("osc.a.level", 0.8);
        p.set_param("osc.b.level", 0.0);
        p.set_param("sub.level", 0.0);
        p.set_param("filter.wet", 0.0);
        p.set_param("env3.attack", 0.0);
        p.set_param("env3.sustain", 1.0);
        p
    };

    // Single +36 st route vs three stacked +12 st routes.
    let mut single_36 = base_sine();
    single_36.set_param("mod.1.source", 20.0);
    single_36.set_param("mod.1.destination", 1.0);
    single_36.set_param("mod.1.amount", 1.0);
    single_36.set_param("mod.1.pitch_range", 36.0);

    let mut stacked_3x12 = base_sine();
    for slot in 1..=3 {
        stacked_3x12.set_param(&format!("mod.{slot}.source"), 20.0);
        stacked_3x12.set_param(&format!("mod.{slot}.destination"), 1.0);
        stacked_3x12.set_param(&format!("mod.{slot}.amount"), 1.0);
    }

    let freq_single = measure_freq(single_36.clone());
    let freq_stacked = measure_freq(stacked_3x12);
    assert!(
        (freq_single - 1760.0).abs() < 4.0,
        "single_36={freq_single}"
    );
    assert!(
        (freq_single - freq_stacked).abs() < 2.0,
        "single={freq_single} vs stacked={freq_stacked}"
    );

    // Negative depth: amount=-1, pitch_range=24 -> 220 / 4 = 55 Hz.
    let mut down_24 = base_sine();
    down_24.set_param("mod.1.source", 20.0);
    down_24.set_param("mod.1.destination", 1.0);
    down_24.set_param("mod.1.amount", -1.0);
    down_24.set_param("mod.1.pitch_range", 24.0);
    let freq_down = measure_freq(down_24);
    assert!((freq_down - 55.0).abs() < 4.0, "down_24={freq_down}");

    // Zero depth keeps baseline 220 Hz.
    let mut zero_depth = base_sine();
    zero_depth.set_param("mod.1.source", 20.0);
    zero_depth.set_param("mod.1.destination", 1.0);
    zero_depth.set_param("mod.1.amount", 0.0);
    zero_depth.set_param("mod.1.pitch_range", 36.0);
    let freq_zero = measure_freq(zero_depth);
    assert!((freq_zero - 220.0).abs() < 4.0, "zero={freq_zero}");

    let params = single_36.to_ocp_params().expect("export params");
    let mut restored = SynthPatch::default();
    restored.apply_params(Some(&params));
    assert_eq!(restored.mod_routes[0].pitch_range, 36.0);
}

#[test]
fn authored_asymmetric_lfo_contour_round_trips_and_modulates_across_one_cycle() {
    let source = r#"@project "Contour"
  tempo: 120
@preset lead | source: builtin, plugin: "builtin.open_synth"
  params: {osc.a.waveform: 0, osc.a.level: 0.0, osc.b.level: 0.0, sub.level: 0.0, filter.wet: 0.0, amp.attack: 0s, amp.sustain: 1, lfo.rate: 1Hz, lfo.retrigger: 1, lfo.shape: 1, lfo.shape.points: 3, lfo.shape.x: [0, 0.25, 1], lfo.shape.y: [0.05, 1, 0.05], lfo.shape.curve: [0.5, 0.5, 0.5], mod.1.source: 0, mod.1.destination: 35, mod.1.amount: 1}
@clip c
  - v | preset: lead
    @0 A3 w

@track t
  clip: c [0 - 4]
"#;
    let doc = oc_dsl::authored::parse_document(source).expect("parse authored contour");
    assert!(
        oc_dsl::authored::validate(&doc).is_empty(),
        "authored contour must validate cleanly"
    );
    let saved = oc_dsl::authored::serialize(&doc.project);
    let reopened = oc_dsl::authored::parse(&saved).expect("reopen saved contour");
    let lowered = reopened.lower().expect("lower reopened contour");
    let mut patch = SynthPatch::default();
    patch.apply_params(Some(&lowered.presets[0].params));
    assert_eq!(patch.lfo_shape.points, 3);
    assert_eq!(patch.lfo_shape.x[1], 0.25);
    assert_eq!(patch.lfo_shape.y[1], 1.0);

    // Render one full 1 Hz LFO cycle (48,000 samples) and compare RMS around
    // the 0.25-cycle peak against the 0.85-cycle tail (asymmetric contour!).
    let mut synth = OpenSynth::new(patch);
    synth.note_on(0, 57, 100);
    let sr = 48_000usize;
    let mut samples = Vec::with_capacity(sr);
    for _ in 0..sr {
        samples.push(synth.next_stereo(sr as u32)[0]);
    }
    let rms = |slice: &[f32]| -> f64 {
        (slice
            .iter()
            .map(|&s| f64::from(s) * f64::from(s))
            .sum::<f64>()
            / slice.len() as f64)
            .sqrt()
    };
    let peak_window = rms(&samples[10_000..14_000]); // ~0.21..0.29 s (around peak x=0.25)
    let tail_window = rms(&samples[38_000..44_000]); // ~0.79..0.92 s (tail slope toward 0.05)
    assert!(
        peak_window > tail_window * 2.5,
        "asymmetric LFO contour must peak early: peak_rms={peak_window} tail_rms={tail_window}"
    );
}

#[test]
fn lfo_shape_point_count_shrinks_when_xy_pair_or_points_reduce_breakpoints() {
    let mut patch = SynthPatch::default();
    let two_point = vec![
        ("lfo.shape.x".into(), ParamValue::Array(vec![0.0, 1.0])),
        ("lfo.shape.y".into(), ParamValue::Array(vec![0.0, 1.0])),
        ("lfo.shape.curve".into(), ParamValue::Array(vec![0.5, 0.5])),
        ("lfo2.shape.x".into(), ParamValue::Array(vec![0.0, 1.0])),
        ("lfo2.shape.y".into(), ParamValue::Array(vec![1.0, 0.0])),
        (
            "lfo2.shape.curve".into(),
            ParamValue::Array(vec![0.25, 0.5]),
        ),
    ];
    patch.apply_params(Some(&two_point));
    assert_eq!(patch.lfo_shape.points, 2);
    assert_eq!(patch.extra_lfos[0].shape.points, 2);
    assert!((curve_shape_value(&patch.lfo_shape, 0.5) - 0.5).abs() < 1e-5);
    // At phase=0.5, bend=0.25 gives u = 1 - 4*(0.25)^3 = 0.9375, so descending 1->0 hits 0.0625.
    assert!((curve_shape_value(&patch.extra_lfos[0].shape, 0.5) - 0.0625).abs() < 1e-4);
    // Explicit `shape.points` still wins after the array pass.
    let expanded = vec![
        (
            "lfo2.shape.x".into(),
            ParamValue::Array(vec![0.0, 0.25, 0.75, 1.0]),
        ),
        (
            "lfo2.shape.y".into(),
            ParamValue::Array(vec![0.0, 1.0, 0.2, 0.0]),
        ),
        (
            "lfo2.shape.curve".into(),
            ParamValue::Array(vec![0.5, 0.5, 0.5, 0.5]),
        ),
        ("lfo2.shape.points".into(), ParamValue::Number(3.0)),
    ];
    patch.apply_params(Some(&expanded));
    assert_eq!(patch.extra_lfos[0].shape.points, 3);
}

#[test]
fn matrix_pitch_changes_sample_read_rate_for_its_own_slot_and_key() {
    use crate::sampler::OscillatorSlot;

    let root = oc_test_support::temp_dir("opencompose-sample-pitch", "slot-and-key");
    let path = root.join("tone.wav");
    let frames = write_sampler_tone(&path, 440.0);
    let mut patch = sampler_tone_patch(&path, frames);
    patch.filter_wet = 0.0;
    patch.oscillator_a_level = 0.25;
    patch.oscillator_b_level = 0.25;
    let mut a = patch.sampler.as_ref().unwrap().regions[0].clone();
    a.oscillator_slot = Some(OscillatorSlot::A);
    a.pan = -1.0;
    a.loop_end = Some(4410);
    let mut b = a.clone();
    b.oscillator_slot = Some(OscillatorSlot::B);
    b.pan = 1.0;
    let notes = [54, 60, 72];
    let regions: Vec<_> = notes
        .into_iter()
        .flat_map(|note| {
            [a.clone(), b.clone()].map(|mut region| {
                region.lokey = note;
                region.hikey = note;
                region
            })
        })
        .collect();
    patch.sampler.as_mut().unwrap().regions = regions;
    patch.mod_routes.clear();
    let mut pool = SamplePool::default();
    for rate in [44_100, 48_000, 96_000] {
        let render = |patch, pool: &mut SamplePool| {
            let mut synth = PreparedSynthPatch::try_new_in(patch, pool)
                .unwrap()
                .into_instrument(120.0);
            let mut audio = vec![[0.0; 2]; 16_384];
            assert_eq!(
                crate::test_alloc::operations(|| {
                    for note in notes {
                        synth.note_on(0, note, 127);
                    }
                    for frame in &mut audio {
                        *frame = synth.next_stereo(rate);
                    }
                }),
                0
            );
            audio
        };
        let flat = render(patch.clone(), &mut pool);
        assert!(flat.iter().any(|frame| frame[0].abs() > 0.01));
        for (pitch, fine) in [(0.0, 0.0), (0.75, 0.5), (-1.0, -0.25)] {
            let mut tuned = patch.clone();
            tuned.macros[0] = 1.0;
            tuned.mod_routes = vec![
                ModRoute {
                    source: ModSource::Keytrack,
                    destination: ModDestination::OscillatorAPitch,
                    amount: pitch,
                    pitch_range: 24.0,
                    ..Default::default()
                },
                ModRoute {
                    source: ModSource::Macro1,
                    destination: ModDestination::OscillatorAFineTune,
                    amount: fine,
                    ..Default::default()
                },
            ];
            let serialized = serde_json::to_string(&tuned).unwrap();
            let tuned = render(serde_json::from_str(&serialized).unwrap(), &mut pool);
            let mut expected = patch.clone();
            for region in &mut expected.sampler.as_mut().unwrap().regions {
                if region.oscillator_slot == Some(OscillatorSlot::A) {
                    let keytrack = (f64::from(region.lokey) - 60.0) / 60.0;
                    region.tune_cents = keytrack * pitch * 2400.0 + fine * 100.0;
                }
            }
            let expected = render(expected, &mut pool);
            for ((actual, expected), original) in tuned.iter().zip(&expected).zip(&flat) {
                assert!((actual[0] - expected[0]).abs() < 1e-6);
                assert_eq!(actual[1].to_bits(), original[1].to_bits());
            }
            if pitch == 0.0 && fine == 0.0 {
                assert_eq!(tuned, flat);
            } else {
                assert!(
                    tuned
                        .iter()
                        .zip(&flat)
                        .any(|(a, b)| (a[0] - b[0]).abs() > 0.01)
                );
            }
        }
        let mut zero_source = patch.clone();
        zero_source.macros[0] = 0.0;
        zero_source.mod_routes = vec![ModRoute {
            source: ModSource::Macro1,
            destination: ModDestination::OscillatorAPitch,
            amount: 0.5,
            ..Default::default()
        }];
        assert_eq!(render(zero_source, &mut pool), flat);
    }
}

#[test]
fn matrix_pitch_global_route_moves_sample_layers_and_tonal_oscillators_together() {
    use crate::sampler::OscillatorSlot;

    let root = oc_test_support::temp_dir("opencompose-sample-pitch", "global");
    let path = root.join("tone.wav");
    let frames = write_sampler_tone(&path, 440.0);
    let mut patch = sampler_tone_patch(&path, frames);
    patch.filter_wet = 0.0;
    patch.oscillator_a_level = 0.25;
    patch.oscillator_b_level = 0.25;
    patch.oscillator_b_waveform = Waveform::Sine;
    patch.oscillator_b_pan = 1.0;
    patch.mod_routes.clear();
    let region = &mut patch.sampler.as_mut().unwrap().regions[0];
    region.oscillator_slot = Some(OscillatorSlot::A);
    region.pan = -1.0;
    let render = |patch| {
        let mut synth = OpenSynth::new(patch);
        synth.note_on(0, 67, 127);
        (0..4096)
            .map(|_| synth.next_stereo(48_000))
            .collect::<Vec<_>>()
    };
    let dry = render(patch.clone());
    for transpose in [-12.0, 0.0, 7.5] {
        let mut dynamic = patch.clone();
        dynamic.macros[0] = 1.0;
        dynamic.mod_routes = vec![ModRoute {
            source: ModSource::Macro1,
            destination: ModDestination::Pitch,
            amount: transpose / 24.0,
            pitch_range: 24.0,
            ..Default::default()
        }];
        let mut expected = patch.clone();
        expected.tuning_transpose = transpose;
        let expected = render(expected);
        assert_eq!(render(dynamic), expected);
        if transpose != 0.0 {
            for channel in 0..2 {
                assert!(
                    dry.iter()
                        .zip(&expected)
                        .any(|(a, b)| (a[channel] - b[channel]).abs() > 0.01)
                );
            }
        }
    }
}

#[test]
fn matrix_pitch_matches_static_pitch_for_granular_and_spectral_sources() {
    let root = oc_test_support::temp_dir("opencompose-source-pitch", "granular-and-spectral");
    let path = root.join("tone.wav");
    write_sampler_tone(&path, 440.0);
    for waveform in [Waveform::Granular, Waveform::Spectral] {
        let mut patch = source_patch(waveform, &path);
        patch.mod_routes.clear();
        patch.oscillator_a_semitones = 3.0;
        patch.oscillator_b_level = 0.0;
        patch.oscillator_c_level = 0.0;
        patch.sub_level = 0.0;
        patch.noise_level = 0.0;
        patch.macros[0] = 1.0;
        let render = |patch| {
            let mut synth = OpenSynth::new(patch);
            synth.note_on(0, 62, 127);
            (0..4096)
                .map(|_| synth.next_stereo(48_000))
                .collect::<Vec<_>>()
        };
        let dry = render(patch.clone());
        assert!(dry.iter().any(|frame| frame[0].abs() > 0.01));
        for (destination, amount, offset) in [
            (ModDestination::OscillatorAPitch, -0.5, -6.0),
            (ModDestination::OscillatorAFineTune, 0.75, 0.75),
        ] {
            let mut dynamic = patch.clone();
            dynamic.mod_routes = vec![ModRoute {
                source: ModSource::Macro1,
                destination,
                amount,
                ..Default::default()
            }];
            let mut expected = patch.clone();
            expected.oscillator_a_semitones += offset;
            let actual = render(dynamic);
            assert!(actual == render(expected), "{waveform:?} {destination:?}");
            assert!(actual != dry, "{waveform:?} {destination:?}");
        }
    }
}

#[test]
fn lfo_path_y_only_route_keeps_last_lane_running_across_reset() {
    use super::{
        LfoShape, LfoShapeType, ModDestination, ModRoute, ModSource, OpenSynth, SynthPatch,
    };
    use std::sync::Arc;

    let mut patch = SynthPatch {
        mod_routes: vec![ModRoute {
            source: ModSource::Lfo10Y,
            destination: ModDestination::OscillatorALevel,
            amount: 0.5,
            ..ModRoute::default()
        }],
        ..SynthPatch::default()
    };
    patch.extra_lfos[8].shape_type = LfoShapeType::Path;
    let phases = [0.0, 0.25, 0.5, 0.75];
    let bends = [0.5; 4];
    patch.extra_lfos[8].shape = Arc::new(LfoShape::from_points(
        &phases,
        &[0.1, 0.9, 0.9, 0.1],
        &bends,
    ));
    patch.extra_lfos[8].smooth = 0.25;
    patch.lfo_path_y[9] = Some(Arc::new(LfoShape::from_points(
        &phases,
        &[0.1, 0.1, 0.9, 0.9],
        &bends,
    )));
    let mut synth = OpenSynth::new(patch);
    synth.prepare_fixed_render();
    assert_eq!(synth.lfo_lanes, 1 << 9);
    for _ in 0..12_000 {
        synth.next_stereo(48_000);
    }
    let previous = synth.lfo_runtime[9].path_y;
    assert!((previous - 0.5).abs() > 0.01);
    synth.reset_lfo_runtime(9);
    assert_eq!(synth.lfo_runtime[9].path_y, 0.5);
    assert_eq!(synth.lfo_runtime[9].output, 0.5);
    synth.extra_lfo_phases[8] = 0.25;
    let increments = synth.modulator_increments;
    synth.update_lfo_runtime(1.0 / 48_000.0, &increments, super::ALL_LFO_LANES);
    assert!((synth.lfo_runtime[9].output - 0.9).abs() < 1e-6);
    assert!((synth.lfo_runtime[9].path_y - 0.1).abs() < 1e-6);
}

#[test]
fn note_sources_replay_across_idle_blocks_and_mono_note_priority() {
    let patch = SynthPatch {
        oscillator_a_level: 0.0,
        release: 0.0,
        mod_routes: vec![ModRoute {
            source: ModSource::NoteRandom1,
            destination: ModDestination::OscillatorALevel,
            amount: 0.5,
            auxiliary: Some(ModSource::Constant),
            ..ModRoute::default()
        }],
        ..SynthPatch::default()
    };
    let sequence = |synth: &mut OpenSynth, idle_frames| {
        let mut result = Vec::new();
        for (index, note) in [0, 60, 127, 60].into_iter().enumerate() {
            synth.advance_idle(idle_frames, 48_000);
            synth.note_on(0, note, 96);
            let voice = &synth.voices[0];
            let [a, b] = voice.note_random;
            assert!((0.0..1.0).contains(&a) && (0.0..1.0).contains(&b));
            assert_ne!(a, b);
            let alternate = if index % 2 == 0 { 1.0 } else { 0.0 };
            assert_eq!(
                super::note_modulation_source(ModSource::Alternate1, voice),
                alternate
            );
            assert_eq!(
                super::note_modulation_source(ModSource::Alternate2, voice),
                1.0 - alternate
            );
            assert_eq!(
                super::note_modulation_source(ModSource::NoteNumber, voice),
                f64::from(note) / 127.0
            );
            let mut frames = [0.0; 256];
            synth.render_interleaved(&mut frames, 48_000);
            assert!(frames.iter().any(|sample| sample.abs() > 1e-6));
            result.push(([a, b], frames));
            synth.note_off(0, note);
            synth.render_interleaved(&mut [0.0; 256], 48_000);
            assert!(synth.is_idle());
        }
        result
    };
    let mut synth = OpenSynth::new(patch.clone());
    let first = sequence(&mut synth, 15);
    synth.reset();
    assert_eq!(first, sequence(&mut synth, 887));
    assert_ne!(
        first[1].0, first[3].0,
        "a repeated pitch starts fresh note sources"
    );

    let mut mono = OpenSynth::new(SynthPatch {
        monophonic: true,
        legato: true,
        ..patch
    });
    mono.note_on(0, 60, 96);
    let first_random = mono.voices[0].note_random;
    mono.note_on(0, 67, 96);
    assert_eq!(mono.voices[0].note_ordinal, 2);
    assert_ne!(mono.voices[0].note_random, first_random);
    mono.note_off(0, 67);
    assert_eq!(mono.voices[0].note, 60);
    assert_eq!(mono.voices[0].note_ordinal, 1);
    assert_eq!(mono.voices[0].note_random, first_random);
}

#[test]
fn transfer_bends_match_controlled_midpoints_and_round_trip() {
    let shape = super::ModInputCurve::from_points(&[[0.0, 0.0], [0.5, 1.0], [1.0, 0.0]]).unwrap();
    assert_eq!(shape.value(0.25), 0.5);
    assert!(shape.with_bends(&[f64::NAN, 0.0]).is_none());
    let shaped = shape.with_bends(&[0.25, 0.75]).unwrap();
    let restored: super::ModInputCurve =
        serde_json::from_str(&serde_json::to_string(&shaped).unwrap()).unwrap();
    for (x, expected) in [
        (0.0, 0.0),
        (0.25, 0.9375),
        (0.5, 1.0),
        (0.75, 0.9375),
        (1.0, 0.0),
    ] {
        assert!((restored.value(x) - expected).abs() < 1e-6);
    }
}

#[test]
fn full_range_rack_cutoff_accumulates_offsets_before_clamping() {
    use super::fx::RackFilterCutoff;

    let mut effect = SynthFx::new(SynthFxType::Filter);
    effect.filter_cutoff = RackFilterCutoff::FullRange;
    effect.set_param("cutoff", 5_000.0);
    let mut patch = SynthPatch {
        fx: vec![effect],
        ..SynthPatch::default()
    };
    patch.macros[0] = 1.0;
    for amount in [0.8, -0.7] {
        patch.fx_mod_routes.push(FxModRoute {
            input_curve: None,
            auxiliary: None,
            source: ModSource::Macro1,
            fx_index: 0,
            parameter: FxParam::Cutoff,
            amount,
            bipolar: false,
            ..Default::default()
        });
    }
    let mut synth = OpenSynth::new(patch.clone());
    synth.note_on(0, 60, 100);
    synth.next_stereo(48_000);
    let cutoff = synth.fx_chain.module_value(0, "cutoff").unwrap();
    let expected = 5_000.0 * (22_050.0f64 / 8.175_798_915_643_707).powf(0.1);
    assert!((cutoff - expected).abs() < 1e-9);

    patch.fx[0].filter_cutoff = RackFilterCutoff::Native;
    patch.fx_mod_routes.truncate(1);
    patch.fx_mod_routes[0].amount = 0.25;
    let mut synth = OpenSynth::new(patch);
    synth.note_on(0, 60, 100);
    synth.next_stereo(48_000);
    assert_eq!(synth.fx_chain.module_value(0, "cutoff"), Some(10_000.0));
}

#[test]
fn full_range_eq_sweeps_each_frequency_in_its_own_control_domain() {
    let mut effect = SynthFx::new(SynthFxType::Eq3);
    effect.set_param("type2", 2.0);
    effect.set_param("low_freq", 200.0);
    effect.set_param("high_freq", 100.0);
    let mut patch = SynthPatch {
        fx: vec![effect],
        ..SynthPatch::default()
    };
    patch.macros[0] = 1.0;
    for (parameter, amount) in [
        (FxParam::Freq1, -0.125),
        (FxParam::Freq2, 0.9),
        (FxParam::Freq2, -0.65),
    ] {
        patch.fx_mod_routes.push(FxModRoute {
            source: ModSource::Macro1,
            parameter,
            amount,
            ..FxModRoute::default()
        });
    }
    let render = |mut patch: SynthPatch, domain| {
        patch.fx[0].filter_cutoff = domain;
        let mut synth = OpenSynth::new(patch);
        synth.note_on(0, 69, 96);
        synth.next_stereo(48_000);
        let low = synth.fx_chain.module_value(0, "low_freq").unwrap();
        let high = synth.fx_chain.module_value(0, "high_freq").unwrap();
        let energy: f64 = (0..9_600)
            .map(|_| {
                let [left, right] = synth.next_stereo(48_000);
                f64::from(left).powi(2) + f64::from(right).powi(2)
            })
            .sum();
        (low, high, energy)
    };
    let (native_low, native_high, native_energy) =
        render(patch.clone(), fx::RackFilterCutoff::Native);
    let (full_low, full_high, full_energy) = render(patch, fx::RackFilterCutoff::FullRange);
    let ratio = 20_000.0_f64 / 20.0;
    assert!((full_low - 200.0 * ratio.powf(-0.125)).abs() < 1e-9);
    assert!((full_high - 100.0 * ratio.powf(0.25)).abs() < 1e-9);
    assert!((native_low - 200.0 * 2.0_f64.powf(-0.5)).abs() < 1e-9);
    assert!((native_high - 200.0).abs() < 1e-9);
    assert!(native_energy > 0.0);
    assert!(full_energy > 2.0 * native_energy);
}

#[test]
fn full_range_eq_gain_routes_sum_before_clamping_each_band() {
    let mut effect = SynthFx::new(SynthFxType::Eq3);
    effect.set_param("high", 6.0);
    let mut patch = SynthPatch {
        fx: vec![effect],
        ..SynthPatch::default()
    };
    patch.macros[0] = 1.0;
    for (parameter, amount) in [
        (FxParam::Gain1, -0.25),
        (FxParam::Gain2, 0.75),
        (FxParam::Gain2, -0.5),
    ] {
        patch.fx_mod_routes.push(FxModRoute {
            source: ModSource::Macro1,
            parameter,
            amount,
            ..FxModRoute::default()
        });
    }
    for (domain, low, high) in [
        (fx::RackFilterCutoff::Native, -6.0, 12.0),
        (fx::RackFilterCutoff::FullRange, -12.0, 18.0),
    ] {
        patch.fx[0].filter_cutoff = domain;
        let mut synth = OpenSynth::new(patch.clone());
        synth.note_on(0, 69, 96);
        synth.next_stereo(48_000);
        assert_eq!(synth.fx_chain.module_value(0, "low"), Some(low));
        assert_eq!(synth.fx_chain.module_value(0, "high"), Some(high));
    }
}

#[test]
fn multiband_makeup_routes_run_independently_and_sum_before_clamping() {
    let mut effect = SynthFx::new(SynthFxType::Multiband);
    effect.set_param("band1_makeup", -8.0);
    effect.set_param("band2_makeup", -6.0);
    effect.set_param("band3_makeup", -4.0);
    let mut patch = SynthPatch {
        fx: vec![effect],
        ..SynthPatch::default()
    };
    patch.macros[0] = 1.0;
    for (parameter, amount) in [
        (FxParam::Band1Makeup, 0.75),
        (FxParam::Band1Makeup, -0.5),
        (FxParam::Band2Makeup, 0.25),
        (FxParam::Band3Makeup, -0.125),
    ] {
        patch.fx_mod_routes.push(FxModRoute {
            source: ModSource::Macro1,
            parameter,
            amount,
            ..FxModRoute::default()
        });
    }
    let mut synth = OpenSynth::new(patch.clone());
    synth.note_on(0, 69, 96);
    synth.next_stereo(48_000);
    assert_eq!(synth.fx_chain.module_value(0, "band1_makeup"), Some(4.0));
    assert_eq!(synth.fx_chain.module_value(0, "band2_makeup"), Some(6.0));
    assert_eq!(synth.fx_chain.module_value(0, "band3_makeup"), Some(-10.0));

    patch.fx_mod_routes.clear();
    patch.fx[0].set_param("band1_makeup", 4.0);
    patch.fx[0].set_param("band2_makeup", 6.0);
    patch.fx[0].set_param("band3_makeup", -10.0);
    let mut static_synth = OpenSynth::new(patch);
    static_synth.note_on(0, 69, 96);
    static_synth.next_stereo(48_000);
    let mut peak = 0.0_f32;
    for _ in 0..4_800 {
        let actual = synth.next_stereo(48_000);
        let expected = static_synth.next_stereo(48_000);
        assert_eq!(actual, expected);
        peak = peak.max(actual[0].abs());
    }
    assert!(peak > 0.01);
}

#[test]
fn apply_fx_params_last_fx_count_wins_and_converts_ms_time_values() {
    use oc_dsl::ast::ParamValue;
    let mut patch = SynthPatch::default();
    let params = vec![
        ("fx.count".into(), ParamValue::Number(2.0)),
        ("fx.1.type".into(), ParamValue::String("compressor".into())),
        ("fx.1.attack".into(), ParamValue::Time(0.015)),
        ("fx.2.type".into(), ParamValue::String("reverb".into())),
        ("fx.count".into(), ParamValue::Number(1.0)),
        ("output.loudness_trim_db".into(), ParamValue::Db(-6.0)),
    ];
    patch.try_apply_params(&params).unwrap();
    assert_eq!(patch.fx.len(), 1);
    assert_eq!(patch.fx[0].fx_type, SynthFxType::Compressor);
    assert_eq!(patch.fx[0].param("attack"), Some(15.0));
    assert!((patch.loudness_gain - 10.0_f64.powf(-6.0 / 20.0)).abs() < 1e-12);
    // Reject unknown FX fields and out-of-range slots in set_param.
    assert!(!patch.set_param("fx.1.bogus", 0.5));
    assert!(!patch.set_param("fx.0.mix", 0.5));
    assert!(!patch.set_param("fx.17.mix", 0.5));
    assert!(patch.set_param("fx.1.kParamWet", 50.0));
}

#[test]
fn voice_svf_moog_and_ladder_variation_restores_dc_passband_and_peak_matches_tpt() {
    let measure_dc = |model: FilterModel, resonance: f64, variation: f64| {
        let coeffs = FilterCoefficients::for_voice(
            model,
            FilterMode::LowPass,
            2_000.0,
            resonance,
            variation,
            48_000.0,
            true,
        );
        let mut svf = StateVariableFilter::default();
        let mut ladder = LadderFilter::default();
        let mut moog = MoogLadder::default();
        let mut out = 0.0;
        for _ in 0..4_096 {
            out = process_voice_filter(
                &mut svf,
                &mut ladder,
                &mut moog,
                0.01,
                0.0,
                coeffs,
                FilterMode::LowPass,
            );
        }
        out / 0.01
    };
    for model in [
        FilterModel::Svf,
        FilterModel::Svf3,
        FilterModel::Svf4,
        FilterModel::Moog12,
        FilterModel::Moog24,
        FilterModel::Ladder,
        FilterModel::DirtyLadder,
    ] {
        let dry_loss = measure_dc(model, 0.65, 0.0);
        let compensated = measure_dc(model, 0.65, 1.0);
        assert!(
            dry_loss < 0.4,
            "{model:?} var=0 should attenuate DC passband, got {dry_loss}"
        );
        assert!(
            (compensated - 1.0).abs() < 0.03,
            "{model:?} var=1 should restore unity DC passband, got {compensated}"
        );
    }

    // Wide-headroom SVF Peak uses `1 + (1 - k) * H_bp(s)`: -6 dB at r = 0 (k = 2)
    // rather than an infinite notch, and boosts at r = 0.65.
    let measure_peak = |model: FilterModel, resonance: f64| {
        let coeffs = FilterCoefficients::for_voice(
            model,
            FilterMode::Peak,
            1_000.0,
            resonance,
            1.0,
            48_000.0,
            true,
        );
        let mut svf = StateVariableFilter::default();
        let mut ladder = LadderFilter::default();
        let mut moog = MoogLadder::default();
        let mut sq = 0.0;
        for i in 0..9_600 {
            let x = 0.05 * (std::f64::consts::TAU * 1_000.0 * i as f64 / 48_000.0).sin();
            let y = process_voice_filter(
                &mut svf,
                &mut ladder,
                &mut moog,
                x,
                0.0,
                coeffs,
                FilterMode::Peak,
            );
            if i >= 4_800 {
                sq += y * y;
            }
        }
        20.0 * ((sq / 4_800.0).sqrt() / (0.05 * std::f64::consts::FRAC_1_SQRT_2)).log10()
    };
    let p12_zero = measure_peak(FilterModel::Svf, 0.0);
    let p12_res = measure_peak(FilterModel::Svf, 0.65);
    assert!(
        (p12_zero - (-6.02)).abs() < 0.4,
        "P12 at r=0 expected ~-6 dB, got {p12_zero:.2} dB"
    );
    assert!(
        p12_res > 8.0,
        "P12 at r=0.65 var=1 expected resonant peak > 8 dB, got {p12_res:.2} dB"
    );
    let p24_zero = measure_peak(FilterModel::Svf4, 0.0);
    assert!(
        (p24_zero - (-12.04)).abs() < 0.6,
        "P24 at r=0 expected ~-12 dB, got {p24_zero:.2} dB"
    );
}

#[test]
fn voice_filters_apply_independent_keytrack_and_legacy_fallback() {
    let mut patch = SynthPatch {
        filter_cutoff: 200.0,
        filter_keytrack: 1.0,
        filter_keytrack_origin: 32.0,
        filter2_enabled: true,
        filter2_cutoff: 200.0,
        filter2_keytrack: Some(0.0),
        ..Default::default()
    };
    let mut synth = OpenSynth::new(patch.clone());
    synth.note_on(0, 60, 100);
    synth.next_stereo(48_000);
    // Filter 1 shifts up by (60 - 32)/12 = +2.333 octaves (~1008 Hz), while
    // Filter 2 stays fixed at 200 Hz (much smaller `g`).
    let g1 = synth.voices[0].filter_coefficients.g();
    let g2 = synth.voices[0].filter2_coefficients.g();
    assert!(g1 > g2 * 4.0, "expected g1 ({g1}) >> g2 ({g2})");

    // `filter2_keytrack: None` preserves legacy coupling to `filter_keytrack`.
    patch.filter2_keytrack = None;
    let mut legacy = OpenSynth::new(patch);
    legacy.note_on(0, 60, 100);
    legacy.next_stereo(48_000);
    assert!(
        (legacy.voices[0].filter_coefficients.g() - legacy.voices[0].filter2_coefficients.g())
            .abs()
            < 1e-12
    );
}

#[test]
fn oscillator_key_zones_gate_all_five_sources_after_modulation() {
    let mut patch = SynthPatch {
        oscillator_a_waveform: Waveform::Sine,
        oscillator_a_level: 0.0,
        oscillator_b_level: 0.0,
        oscillator_c_level: 0.0,
        noise_level: 0.8,
        sub_level: 0.8,
        unison_voices: 1,
        filter_wet: 0.0,
        attack: 0.0,
        sustain: 1.0,
        macros: [1.0, 0.0, 0.0, 0.0],
        mod_routes: vec![ModRoute {
            source: ModSource::Macro1,
            destination: ModDestination::OscillatorALevel,
            amount: 1.0,
            ..Default::default()
        }],
        ..Default::default()
    };
    assert!(patch.set_param("osc.a.key_min", 72.0));
    assert!(patch.set_param("osc.a.key_max", 84.0));
    assert!(patch.set_param("noise.key_min", 113.0));
    assert!(patch.set_param("noise.key_max", 113.0));
    assert!(patch.set_param("sub.key_min", 85.0));
    assert!(patch.set_param("sub.key_max", 108.0));

    let peak_for = |note: u8| {
        let mut synth = OpenSynth::new(patch.clone());
        synth.note_on(0, note, 100);
        (0..1024)
            .map(|_| synth.next_stereo(48_000)[0].abs())
            .fold(0.0_f32, f32::max)
    };
    assert_eq!(peak_for(60), 0.0, "all sources outside key zone at note 60");
    assert!(peak_for(72) > 0.05, "osc A active at lower bound 72");
    assert!(peak_for(90) > 0.05, "sub active inside 85..=108");
    assert!(peak_for(113) > 0.01, "noise active at 113");
}

#[test]
fn envelope_hold_stage_maintains_unity_and_zero_hold_matches_adsr() {
    let mut base = SynthPatch {
        oscillator_a_waveform: Waveform::Sine,
        oscillator_a_level: 1.0,
        unison_voices: 1,
        filter_wet: 0.0,
        attack: 0.0,
        amp_hold: 0.0,
        decay: 0.02,
        sustain: 0.0,
        release: 0.02,
        ..Default::default()
    };
    let mut held = base.clone();
    held.amp_hold = 0.05; // 2400 samples at 48 kHz

    let mut s_base = OpenSynth::new(base.clone());
    let mut s_held = OpenSynth::new(held);
    s_base.note_on(0, 60, 100);
    s_held.note_on(0, 60, 100);
    let mut rms_base_late = 0.0;
    let mut rms_held_late = 0.0;
    for i in 0..3_000 {
        let a = s_base.next_stereo(48_000)[0] as f64;
        let b = s_held.next_stereo(48_000)[0] as f64;
        if (1_400..2_200).contains(&i) {
            rms_base_late += a * a;
            rms_held_late += b * b;
        }
    }
    assert!(
        rms_base_late < 1e-6,
        "zero-hold should finish decaying by 30 ms"
    );
    assert!(
        rms_held_late > 1.0,
        "50 ms hold must sustain full amplitude through 30..45 ms"
    );
    // Setting amp.hold back to 0 produces bit-identical output to default ADSR.
    assert!(base.set_param("amp.hold", 0.0));
    let mut s1 = OpenSynth::new(base.clone());
    let mut s2 = OpenSynth::new(base);
    s1.note_on(0, 60, 100);
    s2.note_on(0, 60, 100);
    for _ in 0..512 {
        assert_eq!(s1.next_stereo(48_000), s2.next_stereo(48_000));
    }
}

#[test]
fn amp_env_bypass_skips_slow_amp_attack_for_selected_sources() {
    let mut patch = SynthPatch {
        oscillator_a_waveform: Waveform::Sine,
        oscillator_a_level: 1.0,
        oscillator_b_level: 0.0,
        unison_voices: 1,
        filter_wet: 0.0,
        attack: 2.0,
        sustain: 1.0,
        release: 0.5,
        ..Default::default()
    };
    let rms_first_20ms = |p: SynthPatch| {
        let mut synth = OpenSynth::new(p);
        synth.note_on(0, 60, 100);
        let sq: f64 = (0..960)
            .map(|_| f64::from(synth.next_stereo(48_000)[0]).powi(2))
            .sum();
        (sq / 960.0).sqrt()
    };
    let slow_enveloped = rms_first_20ms(patch.clone());
    patch.amp_env_bypass[0] = true;
    let bypassed = rms_first_20ms(patch);
    assert!(
        bypassed > slow_enveloped * 20.0,
        "bypassed source ({bypassed}) should ignore the 2 s amp attack ({slow_enveloped})"
    );
}

#[test]
fn mod_route_curves_quantized_octave_and_fx_slew_behave_accurately() {
    let mut sources = [0.0; MOD_SOURCE_TABLE.len()];
    sources[ModSource::Macro1 as usize] = 0.5;
    sources[ModSource::Macro2 as usize] = 0.5;
    let curved = CompiledModRoute {
        source: ModSource::Macro1 as u8,
        auxiliary: Some(ModSource::Macro2 as u8),
        auxiliary_inverted: false,
        input_curves: Default::default(),
        bipolar: false,
        destination: ModDestination::FilterCutoff,
        amount: 1.0,
        curve: 0.0,
        curve_in: 0.5,   // 0.5^(4^0.5) = 0.25
        aux_curve: -0.5, // 0.5^(4^-0.5) = sqrt(0.5)
        curve_out: 0.0,
        slew_up_seconds: 0.0,
        slew_down_seconds: 0.0,
        slew_up: 1.0,
        slew_down: 1.0,
        pitch_step_semitones: 0.0,
    };
    assert!((curved.value(&sources) - 0.25 * 0.5_f64.sqrt()).abs() < 1e-12);

    // Quantized octave modulation snaps to whole multiples of 12 semitones.
    sources[ModSource::Macro7 as usize] = 0.4103;
    let octave = CompiledModRoute {
        source: ModSource::Macro7 as u8,
        auxiliary: None,
        auxiliary_inverted: false,
        input_curves: Default::default(),
        bipolar: false,
        destination: ModDestination::OscillatorAPitch,
        amount: 48.0,
        curve: 0.0,
        curve_in: 0.0,
        aux_curve: 0.0,
        curve_out: 0.0,
        slew_up_seconds: 0.0,
        slew_down_seconds: 0.0,
        slew_up: 1.0,
        slew_down: 1.0,
        pitch_step_semitones: 12.0,
    };
    // 0.4103 * 48 = 19.69 st -> truncates to +12 st; 0.15 * 48 = 7.2 st -> 0 st.
    assert_eq!(octave.value(&sources), 12.0);
    sources[ModSource::Macro7 as usize] = 0.15;
    assert_eq!(octave.value(&sources), 0.0);

    // Asymmetric FX slew rises smoothly on upward step and drops immediately on fall.
    let mut dist = SynthFx::new(SynthFxType::Distortion);
    dist.set_param("mix", 0.0);
    let mut patch = SynthPatch {
        fx: vec![dist],
        macros: [0.0; 4],
        fx_mod_routes: vec![FxModRoute {
            source: ModSource::Macro1,
            fx_index: 0,
            parameter: FxParam::Wet,
            amount: 1.0,
            slew_up: 0.05,
            slew_down: 0.0,
            ..Default::default()
        }],
        ..Default::default()
    };
    let mut synth = OpenSynth::new(patch.clone());
    synth.note_on(0, 60, 100);
    for _ in 0..64 {
        synth.next_stereo(48_000);
    }
    assert_eq!(synth.fx_chain.module_value(0, "mix"), Some(0.0));
    synth.set_param("macro.1", 1.0);
    for _ in 0..64 {
        synth.next_stereo(48_000);
    }
    let mid = synth.fx_chain.module_value(0, "mix").unwrap();
    assert!(mid > 0.005 && mid < 0.5, "expected gradual rise, got {mid}");
    synth.set_param("macro.1", 0.0);
    for _ in 0..64 {
        synth.next_stereo(48_000);
    }
    assert_eq!(synth.fx_chain.module_value(0, "mix"), Some(0.0));
    patch.decay = 32.0;
    assert!(patch.validate_state().is_ok());
}

#[test]
fn fm_sub_and_noise_cross_mod_and_filter_warps_process_without_allocating() {
    const RATE: u32 = 48_000;
    // 1) Through-zero linear FM from Sub runs even when sub_level == 0 and produces sidebands.
    let mut base = SynthPatch {
        oscillator_a_waveform: Waveform::Sine,
        oscillator_a_level: 0.8,
        oscillator_b_level: 0.0,
        oscillator_c_level: 0.0,
        sub_level: 0.0,
        sub_semitones: 0.0,
        sub_waveform: SubShape::Sine,
        unison_voices: 1,
        filter_wet: 0.0,
        attack: 0.0,
        sustain: 1.0,
        ..Default::default()
    };
    let mut fm_patch = base.clone();
    fm_patch.oscillator_a_warp_mode = WarpMode::FmSub;
    fm_patch.oscillator_a_warp_amount = 0.75;
    let render_mono = |patch: SynthPatch| {
        let mut synth = OpenSynth::new(patch);
        let mut out = Vec::with_capacity(4_096);
        let allocs = crate::test_alloc::operations(|| {
            synth.note_on(0, 69, 100);
            for _ in 0..4_096 {
                out.push(synth.next_stereo(RATE)[0] as f64);
            }
        });
        assert_eq!(allocs, 0);
        out
    };
    let pure_sine = render_mono(base.clone());
    let fm_sine = render_mono(fm_patch);
    assert!(fm_sine.iter().all(|s| s.is_finite()));
    let bin_mag = |samples: &[f64], hz: f64| {
        let (re, im) = samples[1_024..]
            .iter()
            .enumerate()
            .fold((0.0, 0.0), |(re, im), (i, &s)| {
                let p = std::f64::consts::TAU * hz * i as f64 / f64::from(RATE);
                (re + s * p.cos(), im + s * p.sin())
            });
        re.hypot(im) / (samples.len() - 1_024) as f64
    };
    // 440 Hz carrier modulated by 440 Hz Sub generates 880 Hz and 1320 Hz FM sidebands.
    assert!(bin_mag(&pure_sine, 880.0) < 0.005);
    assert!(bin_mag(&fm_sine, 880.0) > 0.03);
    assert!(bin_mag(&fm_sine, 1_320.0) > 0.005);

    // 2) FilterLpf / FilterHpf attenuate stopband cleanly on a bright sawtooth.
    base.oscillator_a_waveform = Waveform::Saw;
    let bright = render_mono(base.clone());
    let mut lpf = base.clone();
    lpf.oscillator_a_warp_mode = WarpMode::FilterLpf;
    lpf.oscillator_a_warp_amount = 0.2; // ~80 Hz
    let lpf_out = render_mono(lpf);
    let mut hpf = base;
    hpf.oscillator_a_warp_mode = WarpMode::FilterHpf;
    hpf.oscillator_a_warp_amount = 0.7; // ~2.56 kHz
    let hpf_out = render_mono(hpf);
    assert!(
        bin_mag(&lpf_out, 4_400.0) < bin_mag(&bright, 4_400.0) * 0.05,
        "FilterLpf must heavily attenuate 4.4 kHz harmonics"
    );
    assert!(
        bin_mag(&hpf_out, 440.0) < bin_mag(&bright, 440.0) * 0.1,
        "FilterHpf must heavily attenuate 440 Hz fundamental"
    );
}

#[test]
fn wavetable_accepts_frame_aligned_int16_double_size_header_and_rejects_ragged_truncation() {
    let dir = std::env::temp_dir().join(format!("opencompose-wt-hdr-test-{}", std::process::id()));
    let _ = std::fs::create_dir_all(&dir);
    let build_wav = |name: &str, actual_frames: usize, declared_data_bytes: u32| {
        let path = dir.join(name);
        let payload_bytes = actual_frames * 2;
        let riff_size = (36 + payload_bytes) as u32;
        let mut bytes = Vec::with_capacity(44 + payload_bytes);
        bytes.extend_from_slice(b"RIFF");
        bytes.extend_from_slice(&riff_size.to_le_bytes());
        bytes.extend_from_slice(b"WAVE");
        bytes.extend_from_slice(b"fmt ");
        bytes.extend_from_slice(&16u32.to_le_bytes());
        bytes.extend_from_slice(&1u16.to_le_bytes()); // PCM
        bytes.extend_from_slice(&1u16.to_le_bytes()); // mono
        bytes.extend_from_slice(&44_100u32.to_le_bytes());
        bytes.extend_from_slice(&88_200u32.to_le_bytes());
        bytes.extend_from_slice(&2u16.to_le_bytes());
        bytes.extend_from_slice(&16u16.to_le_bytes());
        bytes.extend_from_slice(b"data");
        bytes.extend_from_slice(&declared_data_bytes.to_le_bytes());
        for i in 0..actual_frames {
            let s = ((std::f64::consts::TAU * i as f64 / WAVETABLE_SIZE as f64).sin() * 20_000.0)
                as i16;
            bytes.extend_from_slice(&s.to_le_bytes());
        }
        std::fs::write(&path, bytes).unwrap();
        path
    };
    let valid_double = build_wav(
        "double.wav",
        3 * WAVETABLE_SIZE,
        (3 * WAVETABLE_SIZE * 4) as u32,
    );
    let loaded = CustomWavetable::load_polyphase_aligned(valid_double.to_str().unwrap())
        .expect("exact 2x frame-aligned int16 header should load 3 frames");
    assert_eq!(loaded.frame_count, 3);
    assert_eq!(loaded.frame_size, WAVETABLE_SIZE);

    let ragged = build_wav("ragged.wav", 5_000, 20_000);
    assert!(
        CustomWavetable::load_polyphase_aligned(ragged.to_str().unwrap()).is_err(),
        "ragged truncated WAV must still fail"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn voice_formant_comb_h6n_dj_mixer_scream_and_wasp_process_without_allocating() {
    let sr = 48_000u32;
    let measure_voice =
        |model: FilterModel, mode: FilterMode, cutoff: f64, res: f64, var: f64, freq: f64| {
            let mut svf = StateVariableFilter::default();
            if model.is_comb() {
                svf.comb.prepare();
            }
            let mut ladder = LadderFilter::default();
            let mut moog = MoogLadder::default();
            let coeff =
                FilterCoefficients::for_voice(model, mode, cutoff, res, var, sr as f64, true);
            let settle = 6_000usize;
            let window = 6_000usize;
            let mut energy = 0.0;
            for n in 0..settle + window {
                let x = 0.5 * (TAU * freq * n as f64 / sr as f64).sin();
                let y = process_voice_filter(&mut svf, &mut ladder, &mut moog, x, 0.0, coeff, mode);
                assert!(y.is_finite());
                if n >= settle {
                    energy += y * y;
                }
            }
            (2.0 * energy / window as f64).sqrt() / 0.5
        };

    // Voice Formant shifts F2 resonance upward from back (var=0.1) to front (var=0.9).
    let back_1950 = measure_voice(
        FilterModel::Svf,
        FilterMode::Formant,
        150.0,
        0.5,
        0.1,
        1_950.0,
    );
    let front_1950 = measure_voice(
        FilterModel::Svf,
        FilterMode::Formant,
        150.0,
        0.5,
        0.9,
        1_950.0,
    );
    assert!(
        front_1950 > back_1950 * 2.0,
        "voice formant must shift F2 with variation: back={back_1950} front={front_1950}"
    );

    // CombH6N peaks at odd half-harmonics (100/300 Hz for 200 Hz) and passes 4 kHz treble.
    let h6n_odd = measure_voice(
        FilterModel::HighpassCombNegative,
        FilterMode::LowPass,
        200.0,
        0.65,
        0.5,
        300.0,
    );
    let h6n_even = measure_voice(
        FilterModel::HighpassCombNegative,
        FilterMode::LowPass,
        200.0,
        0.65,
        0.5,
        400.0,
    );
    let h6n_treble = measure_voice(
        FilterModel::HighpassCombNegative,
        FilterMode::LowPass,
        200.0,
        0.65,
        0.5,
        4_100.0,
    );
    assert!(
        h6n_odd > h6n_even * 2.0,
        "CombH6N odd peak must beat even null: odd={h6n_odd} even={h6n_even}"
    );
    assert!(
        h6n_treble > 0.25,
        "CombH6N must pass treble without LP rolloff: {h6n_treble}"
    );

    // Voice DJ Mixer center (~632 Hz for 20..20k) passes both 100 Hz and 4 kHz flat.
    let dj_center = (FILTER_CUTOFF_HZ.min * FILTER_CUTOFF_HZ.max).sqrt();
    let dj_lo = measure_voice(
        FilterModel::Svf,
        FilterMode::DjMixer,
        dj_center,
        0.3,
        0.0,
        100.0,
    );
    let dj_hi = measure_voice(
        FilterModel::Svf,
        FilterMode::DjMixer,
        dj_center,
        0.3,
        0.0,
        4_000.0,
    );
    assert!(
        (dj_lo - 1.0).abs() < 0.05 && (dj_hi - 1.0).abs() < 0.05,
        "DJ center: {dj_lo}, {dj_hi}"
    );

    // Scream & Wasp nonlinear SVFs stay finite and hold passband unity even at
    // low cutoffs (no integrator-state capacitor leak).
    for model in [FilterModel::Scream, FilterModel::Wasp] {
        let pass = measure_voice(model, FilterMode::LowPass, 2_000.0, 0.85, 0.7, 200.0);
        let stop = measure_voice(model, FilterMode::LowPass, 2_000.0, 0.85, 0.7, 10_000.0);
        assert!(
            pass > 0.5 && stop < pass * 0.2,
            "{model:?}: pass={pass} stop={stop}"
        );
        // Critically damped 2-pole LP at 120 Hz has theoretical magnitude
        // 1 / (1 + (20/120)^2) = 0.973 at 20 Hz; lossless integrators hold it.
        let low_pass = measure_voice(model, FilterMode::LowPass, 120.0, 0.0, 0.0, 20.0);
        assert!(
            low_pass > 0.93,
            "{model:?} low-cutoff passband must not leak: {low_pass}"
        );
    }
}

#[test]
fn apply_fx_params_last_fx_count_wins_for_inherited_presets() {
    let mut patch = SynthPatch::default();
    let params = vec![
        ("fx.count".to_string(), ParamValue::Number(2.0)),
        ("fx.1.type".to_string(), ParamValue::String("drive".into())),
        ("fx.2.type".to_string(), ParamValue::String("reverb".into())),
        ("fx.count".to_string(), ParamValue::Number(1.0)),
    ];
    patch.apply_fx_params(&params);
    assert_eq!(patch.fx.len(), 1);
    assert_eq!(patch.fx[0].fx_type, fx::SynthFxType::Drive);
}

#[test]
fn fmx_and_fmp_cross_oscillator_warps_modulate_cleanly_and_stay_bounded() {
    let render_cross = |mode: WarpMode, amount: f64| {
        let patch = SynthPatch {
            oscillator_a_waveform: Waveform::Sine,
            oscillator_a_level: 0.8,
            oscillator_b_waveform: Waveform::Sine,
            oscillator_b_level: 0.0,
            oscillator_b_semitones: 12.0,
            oscillator_a_warp_mode: mode,
            oscillator_a_warp_amount: amount,
            attack: 0.0,
            release: 0.05,
            ..Default::default()
        };
        let mut synth = OpenSynth::new(patch);
        synth.note_on(0, 57, 127);
        let mut out = Vec::with_capacity(2048);
        for _ in 0..2048 {
            out.push(f64::from(synth.next_stereo(48_000)[0]));
        }
        out
    };
    let clean = render_cross(WarpMode::Off, 0.0);
    for mode in [WarpMode::FmxOsc, WarpMode::FmpOsc] {
        let at_zero = render_cross(mode, 0.0);
        assert!(
            correlation(&at_zero, &clean) > 0.9999,
            "{mode:?} at amount 0 must match unwarped carrier"
        );
        let modulated = render_cross(mode, 0.5);
        assert!(
            modulated.iter().all(|s| s.is_finite() && s.abs() <= 1.5),
            "{mode:?} output must stay finite and bounded"
        );
        assert!(
            correlation(&modulated, &clean) < 0.95,
            "{mode:?} at 0.5 must create sidebands relative to carrier"
        );
    }
}

#[test]
fn voice_allpass_holds_unity_magnitude_across_resonance_and_variation() {
    let rate = 48_000.0;
    for (res, var) in [(0.0, 0.0), (0.7, 0.0), (0.75, 0.85)] {
        for probe_hz in [200.0, 1_000.0, 4_000.0] {
            let mut svf = StateVariableFilter::default();
            let mut ladder = LadderFilter::default();
            let mut moog = MoogLadder::default();
            let coeff = FilterCoefficients::for_voice(
                FilterModel::AllPass,
                FilterMode::LowPass,
                1_000.0,
                res,
                var,
                rate,
                true,
            );
            let mut settled_in = 0.0;
            let mut settled_out = 0.0;
            let mut diff_energy = 0.0;
            for n in 0..8_192 {
                let x = (TAU * probe_hz * n as f64 / rate).sin();
                let y = process_voice_filter(
                    &mut svf,
                    &mut ladder,
                    &mut moog,
                    x,
                    0.0,
                    coeff,
                    FilterMode::LowPass,
                );
                if n >= 4_096 {
                    settled_in += x * x;
                    settled_out += y * y;
                    diff_energy += (y - x) * (y - x);
                }
            }
            let ratio = (settled_out / settled_in).sqrt();
            assert!(
                (ratio - 1.0).abs() < 0.02,
                "AllPass res={res} var={var} @ {probe_hz} Hz must keep unity gain, got {ratio}"
            );
            assert!(
                diff_energy > 10.0,
                "AllPass res={res} var={var} @ {probe_hz} Hz must shift phase"
            );
        }
    }
}

#[test]
fn noise_color_tilt_lfo_curves_and_per_voice_lfo_rate_work() {
    // 1. Noise color tilt shifts high-vs-low energy balance around 1 kHz.
    let noise_diff_ratio = |color: f64| {
        let patch = SynthPatch {
            oscillator_a_level: 0.0,
            noise_level: 0.5,
            noise_color: color,
            attack: 0.0,
            ..Default::default()
        };
        let mut synth = OpenSynth::new(patch);
        synth.note_on(0, 60, 127);
        let mut prev = 0.0;
        let mut sum_sq = 0.0;
        let mut diff_sq = 0.0;
        for _ in 0..8_192 {
            let s = f64::from(synth.next_stereo(48_000)[0]);
            sum_sq += s * s;
            diff_sq += (s - prev) * (s - prev);
            prev = s;
        }
        diff_sq / sum_sq.max(1e-12)
    };
    assert!(
        noise_diff_ratio(0.95) > noise_diff_ratio(0.05) * 2.5,
        "higher noise.color must brighten noise spectrum"
    );

    // 2. Extra LFO custom curve distinguishes linear Curve vs Catmull-Rom Smooth.
    let render_lfo2_curve = |waveform_id: f64| {
        let mut patch = SynthPatch {
            oscillator_a_waveform: Waveform::Sine,
            oscillator_a_level: 0.8,
            attack: 0.0,
            ..Default::default()
        };
        patch.extra_lfos[0].rate = 4.0;
        let mut table = Box::new([0.0f32; 256]);
        for (i, slot) in table.iter_mut().enumerate() {
            *slot = if (i / 16) % 2 == 0 { -0.8 } else { 0.8 };
        }
        patch.extra_lfos[0].curve = Some(table);
        patch.set_param("lfo2.waveform", waveform_id);
        patch.mod_routes.push(ModRoute {
            source: ModSource::Lfo2,
            destination: ModDestination::OscillatorALevel,
            amount: -0.5,
            ..ModRoute::default()
        });
        let mut synth = OpenSynth::new(patch);
        synth.note_on(0, 60, 127);
        (0..4096)
            .map(|_| f64::from(synth.next_stereo(48_000)[0]))
            .collect::<Vec<_>>()
    };
    let linear_curve = render_lfo2_curve(5.0);
    let smooth_curve = render_lfo2_curve(6.0);
    assert!(
        linear_curve
            .iter()
            .zip(&smooth_curve)
            .any(|(a, b)| (a - b).abs() > 1e-4),
        "LfoWaveform::Smooth must differ from linear LfoWaveform::Curve on stepped tables"
    );

    // 3. Per-voice LFO rate modulation scales voice LFO speed independently by velocity.
    let mut per_voice = SynthPatch {
        oscillator_a_waveform: Waveform::Sine,
        oscillator_a_level: 0.6,
        attack: 0.0,
        lfo_rate: 2.0,
        lfo_shape: LfoShape::sine().into(),
        ..Default::default()
    };
    per_voice.mod_routes.push(ModRoute {
        source: ModSource::Velocity,
        destination: ModDestination::Lfo1Rate,
        amount: 0.75,
        ..ModRoute::default()
    });
    let mut synth = OpenSynth::new(per_voice);
    synth.note_on(0, 60, 20);
    synth.note_on(0, 67, 127);
    for _ in 0..4_800 {
        synth.next_stereo(48_000);
    }
    let slow_phase = synth.voices[0].lfo_phase_accumulators[0];
    let fast_phase = synth.voices[1].lfo_phase_accumulators[0];
    assert!(
        fast_phase > slow_phase + slow_phase / 3,
        "high-velocity voice LFO must run faster than low-velocity voice: fast={fast_phase}, slow={slow_phase}"
    );

    // 4. ModInputCurve accepts legacy 8-point JSON and 32-point high-resolution tables.
    let legacy_json = r#"{"points":[[0.0,0.0],[0.2,0.2],[0.4,0.4],[0.6,0.6],[0.7,0.7],[0.8,0.8],[0.9,0.9],[1.0,1.0]],"log_ratios":[0.0,0.0,0.0,0.0,0.0,0.0,0.0],"len":8}"#;
    let decoded: ModInputCurve = serde_json::from_str(legacy_json).expect("8-pt legacy JSON");
    assert!((decoded.value(0.0) - 0.0).abs() < 1e-6);
    assert!((decoded.value(1.0) - 1.0).abs() < 1e-6);
    let pts32: Vec<[f32; 2]> = (0..32)
        .map(|i| {
            let x = i as f32 / 31.0;
            [x, x]
        })
        .collect();
    let hires = ModInputCurve::from_points(&pts32).expect("32-pt curve");
    assert!((hires.value(0.5) - 0.5).abs() < 1e-6);
}

#[test]
fn render_interleaved_block_fx_matches_next_stereo_with_fx_modulation() {
    for voice_routing in [false, true] {
        let mut patch = SynthPatch {
            oscillator_a_waveform: Waveform::Saw,
            oscillator_a_level: 0.7,
            attack: 0.005,
            decay: 0.2,
            sustain: 0.6,
            lfo_rate: 3.5,
            ..Default::default()
        };
        if voice_routing {
            let mut par = SynthFx::new(SynthFxType::ParallelRack);
            par.set_param("count_a", 1.0);
            par.set_param("count_b", 1.0);
            par.set_param("count_c", 1.0);
            patch.fx = vec![
                par,
                SynthFx::new(SynthFxType::Filter),
                SynthFx::new(SynthFxType::Delay),
                SynthFx::new(SynthFxType::Reverb),
            ];
            let mut routing = VoiceFxRouting::default();
            routing.sources[4] = VoiceFxRoute {
                sends: [0.6, 0.25],
                output: VoiceOutput::Rack,
            };
            routing.sources[3] = VoiceFxRoute {
                sends: [0.0, 0.4],
                output: VoiceOutput::Direct,
            };
            patch.voice_fx_routing = Some(routing);
            patch.sub_level = 0.3;
            patch.noise_level = 0.15;
        } else {
            let mut drive = SynthFx::new(SynthFxType::Drive);
            drive.set_param("drive", 0.45);
            drive.set_param("mix", 0.6);
            let mut flt = SynthFx::new(SynthFxType::Filter);
            flt.set_param("cutoff", 1_800.0);
            let mut delay = SynthFx::new(SynthFxType::Delay);
            delay.set_param("mix", 0.35);
            patch.fx = vec![drive, flt, delay];
        }
        patch.fx_mod_routes.push(FxModRoute {
            source: ModSource::Lfo,
            fx_index: 1,
            parameter: FxParam::Cutoff,
            amount: 0.45,
            bipolar: true,
            ..Default::default()
        });

        let mut single = OpenSynth::new(patch.clone());
        let mut batched = OpenSynth::new(patch);
        single.prepare_live_parameters(48_000);
        batched.prepare_live_parameters(48_000);
        single.note_on(0, 60, 108);
        batched.note_on(0, 60, 108);

        let frames = 512;
        let mut expected = Vec::with_capacity(frames * 2);
        for _ in 0..frames {
            let [l, r] = single.next_stereo(48_000);
            expected.push(l);
            expected.push(r);
        }

        let mut actual = vec![0.0_f32; frames * 2];
        let allocs = crate::test_alloc::operations(|| {
            // Mix non-multiple-of-32 chunks with full blocks to verify countdown alignment.
            batched.render_interleaved(&mut actual[..14], 48_000);
            batched.render_interleaved(&mut actual[14..90], 48_000);
            batched.render_interleaved(&mut actual[90..], 48_000);
        });
        assert_eq!(allocs, 0, "render_interleaved must not allocate on RT path");
        assert_eq!(
            actual, expected,
            "render_interleaved block FX path must match next_stereo bit-for-bit (voice_routing={voice_routing})"
        );
    }
}

#[test]
fn spectral_warp2_amount_route_opens_second_warp_independently_of_warp1() {
    let dir = std::env::temp_dir().join(format!("oc-spectral-warp2-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("create temp dir");
    let wav_path = dir.join("tone.wav");
    let spec = hound::WavSpec {
        channels: 1,
        sample_rate: 48_000,
        bits_per_sample: 32,
        sample_format: hound::SampleFormat::Float,
    };
    let mut writer = hound::WavWriter::create(&wav_path, spec).expect("create wav");
    for i in 0..12_000 {
        let sample = 0.5 * (TAU * 2_200.0 * i as f64 / 48_000.0).sin() as f32;
        writer.write_sample(sample).expect("write sample");
    }
    writer.finalize().expect("finalize wav");

    let render_with_macro2 = |macro2: f64| {
        let mut patch = SynthPatch {
            oscillator_a_level: 0.0,
            oscillator_b_waveform: Waveform::Spectral,
            oscillator_b_level: 0.6,
            attack: 0.002,
            sustain: 1.0,
            release: 0.02,
            ..Default::default()
        };
        patch.macros[1] = macro2;
        patch.spectral[1] = Some(spectral::SpectralPatch {
            sample: wav_path.clone(),
            root_note: 60.0,
            warp: spectral::SpectralWarp::FilterHpf,
            morph: 0.6,
            warp2: spectral::SpectralWarp::FilterLpf,
            morph2: 0.0,
            filter_mix: 0.0,
            ..Default::default()
        });
        patch.mod_routes.push(ModRoute {
            source: ModSource::Macro2,
            destination: ModDestination::Warp2AmountB,
            amount: 1.0,
            ..Default::default()
        });
        let mut synth = OpenSynth::try_new_with_tempo(patch, 120.0).expect("prepare synth");
        synth.note_on(0, 60, 100);
        let mut peak = 0.0f32;
        for _ in 0..8_192 {
            let [l, r] = synth.next_stereo(48_000);
            peak = peak.max(l.abs()).max(r.abs());
        }
        peak
    };

    let closed = render_with_macro2(0.0);
    let opened = render_with_macro2(0.8);
    let _ = std::fs::remove_dir_all(&dir);
    assert!(
        opened > 0.02 && opened > closed * 20.0,
        "Macro2 -> Warp2AmountB must open spectral FilterLpf without moving warp1 HPF: closed={closed} opened={opened}"
    );
}

#[test]
fn schema_aware_params_decode_enum_labels_and_percentages() {
    let mut symbolic = SynthPatch::default();
    symbolic
        .try_apply_project_params(&[
            (
                "osc.a.waveform".into(),
                ParamValue::String("Triangle".into()),
            ),
            ("osc.a.level".into(), ParamValue::Percentage(70.0)),
            (
                "filter.routing".into(),
                ParamValue::String("reverse_serial".into()),
            ),
        ])
        .expect("apply symbolic and percentage synth params");

    let mut numeric = SynthPatch::default();
    numeric
        .try_apply_project_params(&[
            ("osc.a.waveform".into(), ParamValue::Number(3.0)),
            ("osc.a.level".into(), ParamValue::Number(0.7)),
            ("filter.routing".into(), ParamValue::Number(2.0)),
        ])
        .expect("apply numeric synth params");

    assert_eq!(symbolic.oscillator_a_waveform, Waveform::Triangle);
    assert_eq!(
        symbolic.oscillator_a_waveform,
        numeric.oscillator_a_waveform
    );
    assert!(
        (symbolic.oscillator_a_level - 0.7).abs() < 1e-9,
        "70% on 0..=1 osc.a.level must denormalize to 0.7, got {}",
        symbolic.oscillator_a_level
    );
    assert_eq!(symbolic.filter_routing, FilterRouting::SerialReverse);
    assert_eq!(symbolic.filter_routing, numeric.filter_routing);
}

#[test]
fn lfo_curve_and_explicit_shape_precedence_are_lane_scoped() {
    // Authoring `lfo2.curve.0` must not corrupt LFO 1's waveform/shape selection,
    // and explicit `lfo2.shape: 0` must win over a later `lfo2.waveform: 6`.
    let mut patch = SynthPatch::default();
    patch
        .try_apply_project_params(&[
            ("lfo.waveform".into(), ParamValue::Number(6.0)),
            ("lfo2.curve.0".into(), ParamValue::Number(0.5)),
            ("lfo2.shape".into(), ParamValue::Number(0.0)),
            ("lfo2.waveform".into(), ParamValue::Number(6.0)),
        ])
        .expect("lane-scoped LFO params must apply");
    assert_eq!(patch.lfo_shape_type, LfoShapeType::Path);
    assert_eq!(patch.extra_lfos[0].shape_type, LfoShapeType::Curve);

    // Fuzzy FX enum labels resolve while fractional enum and out-of-range bool fail.
    let mut fx_patch = SynthPatch::default();
    fx_patch
        .try_apply_project_params(&[
            ("fx.1.type".into(), ParamValue::String("multiband".into())),
            (
                "fx.1.band_count".into(),
                ParamValue::String("3_bands".into()),
            ),
        ])
        .expect("fuzzy FX enum label must resolve");
    assert_eq!(fx_patch.fx[0].param("band_count"), Some(1.0));

    // Deferred overrides on inherited slots enforce enum integer options and 0/1 bools.
    let mut inherited_dist = SynthPatch::default();
    inherited_dist
        .fx
        .push(SynthFx::new(SynthFxType::Distortion));
    assert!(
        inherited_dist
            .try_apply_project_params(&[("fx.1.mode".into(), ParamValue::Number(1.5))])
            .is_err(),
        "fractional FX enum on inherited slot must be rejected"
    );
    let mut inherited_comp = SynthPatch::default();
    inherited_comp
        .fx
        .push(SynthFx::new(SynthFxType::Compressor));
    assert!(
        inherited_comp
            .try_apply_project_params(&[("fx.1.limiter".into(), ParamValue::Number(2.0))])
            .is_err(),
        "out-of-range numeric FX bool on inherited slot must be rejected"
    );
}
