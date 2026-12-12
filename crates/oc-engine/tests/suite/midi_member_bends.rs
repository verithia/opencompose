//! MPE playback, including automatically assigned members and direct channels.
use super::*;

fn member_project(zone: &str, notes: &str, lane: &str) -> Project {
    let project = parsed_project(&format!(
        r#"@project
  tempo: 120
  mpe: {{{zone}}}
@preset tone | source: builtin, plugin: "builtin.open_synth", bend_range: 12
  params: {{osc.a.waveform: 0, osc.a.unison: 1, osc.a.detune: 0, osc.a.level: 1, osc.b.level: 0, osc.c.level: 0, amp.attack: 0.005s, amp.sustain: 1, amp.release: 0.005s, filter.cutoff: 6000Hz, output.loudness_trim_db: 0}}
@track t | preset: tone, instrument: synth/lead
  @phrase p [1:1 - 2:1]
    {notes}
  automation: pitch_bend {{{lane}}}
"#
    ));
    parsed_project(&oc_dsl::serialize(&project))
}

fn play(project: &Project) -> Result<Vec<oc_engine::interpret::MidiEvent>, String> {
    try_interpret(
        project,
        &InterpretSettings {
            sample_rate: 48_000,
            ..Default::default()
        },
    )
}

fn wheel_points(project: &Project) -> Vec<(u64, u8, i16)> {
    play(project)
        .unwrap()
        .into_iter()
        .filter_map(|e| match e.event {
            Interpreted::PitchBend { channel, value } => Some((e.time_samples, channel, value)),
            _ => None,
        })
        .collect()
}

fn duet(zone: &str) -> Project {
    member_project(
        zone,
        "@0 A4 w\n    @1 E5 h bend=50ct\n    @0 G3 w ch=7",
        "1:1=6st, 1:3=3st",
    )
}

#[test]
fn held_and_moving_bends_follow_auto_members_without_touching_overrides() {
    for (zone, first, range) in [
        ("lower: 2-16, bend_range: 48", 1, 48.0),
        ("upper: 15-10, bend_range: 24", 9, 24.0),
    ] {
        let project = duet(zone);
        let mut attacks = Vec::new();
        let mut releases = Vec::new();
        for event in play(&project).unwrap() {
            match event.event {
                Interpreted::NoteOn { channel, note, .. } => attacks.push((note, channel)),
                Interpreted::NoteOff { channel, note } => releases.push((note, channel)),
                Interpreted::ProgramChange { channel, .. }
                | Interpreted::ControlChange { channel, .. } => assert_eq!(channel, 0),
                _ => {}
            }
        }
        attacks.sort();
        releases.sort();
        assert_eq!(attacks, [(55, 6), (69, first), (76, first + 1)]);
        assert_eq!(attacks, releases);
        let expected = [
            (0, first, 6.0),
            (24_000, first + 1, 6.5),
            (48_000, first, 3.0),
            (48_000, first + 1, 3.5),
            (72_000, first + 1, 3.0),
        ];
        let wheels = wheel_points(&project);
        assert_eq!(wheels.len(), expected.len());
        for ((time, channel, wheel), (sample, member, amount)) in wheels.into_iter().zip(expected) {
            assert_eq!((time, channel), (sample, member));
            assert_pitch(wheel, range, amount);
        }
    }
}

#[test]
fn vibrato_combines_with_static_bend_without_disturbing_pressure_and_timbre() {
    let project = member_project(
        "lower: 2-16, bend_range: 48",
        "@0 C4 h bend=50ct vibrato={rate:5Hz,depth:20ct,delay:0.2s} expression={pressure:20%->90%,timbre:10%->80%}",
        "1:1=6st, 1:2=3st",
    );
    let wheels = wheel_points(&project);
    assert_eq!(wheels[0].0, 0);
    assert_pitch(wheels[0].2, 48.0, 6.5);
    assert_eq!(wheels[1].0, 9600);
    for &(sample, channel, value) in &wheels[1..wheels.len() - 1] {
        assert_eq!(channel, 1);
        let lane = if sample < 24_000 { 6.0 } else { 3.0 };
        let measured = f64::from(value) * 48.0 / 8192.0;
        assert!(((measured - lane - 0.5).abs() - 0.2).abs() <= 48.0 / 8192.0);
    }
    assert_eq!(wheels.last(), Some(&(48_000, 1, 512)));
    let events = play(&project).unwrap();
    assert!(
        events
            .iter()
            .any(|e| matches!(e.event, Interpreted::ChannelPressure { channel: 1, .. }))
    );
    assert!(events.iter().any(|e| matches!(
        e.event,
        Interpreted::ControlChange {
            channel: 1,
            controller: 74,
            ..
        }
    )));
}

#[test]
fn native_pitch_curve_keeps_its_identity_and_raw_commands_stay_direct() {
    use oc_synth::synth::NativeVoiceEvent;
    let project = member_project(
        "lower: 2-16",
        "@0 A4 h pitch_curve=\"0:0,1:50,2:0\" pitch_curve_mode=step\n    @0 bend raw=-2048 ch=8",
        "1:1=6st",
    );
    let raw = &project.tracks[0].phrases[0].controllers[0];
    assert_eq!(raw.resolved_channel(None), 8);
    assert_eq!(
        raw.to_channel_command(48.0).unwrap(),
        oc_dsl::performance::ChannelCommand::PitchBend { value: -2048 }
    );
    let events = play(&project).unwrap();
    let native: Vec<_> = events
        .iter()
        .filter_map(|e| match e.event {
            Interpreted::NativeVoice(NativeVoiceEvent::Pitch { token, semitones }) => {
                Some((token, semitones))
            }
            _ => None,
        })
        .collect();
    assert_eq!(native, [(1, 0.0), (1, 0.5), (1, 0.0)]);
    assert_eq!(wheel_points(&project), [(0, 1, 1024)]);
}

#[test]
fn member_collision_and_unrepresentable_sum_are_refused() {
    for (zone, notes) in [
        ("lower: 2-2", "@0 C4 h bend=50ct\n    @0 E4 h"),
        ("lower: 2-8", "@0 C4 h\n    @0 E4 h ch=2"),
        ("lower: 2-8, bend_range: 6", "@0 C4 h bend=50ct"),
    ] {
        assert!(play(&member_project(zone, notes, "1:1=6st")).is_err());
    }
}

#[test]
fn explicit_reuse_of_a_released_member_cannot_inherit_its_wheel() {
    let project = member_project(
        "lower: 2-16",
        "@0 C4 q\n    @1 D4 q ch=2\n    @2 E4 q ch=4 bend=50ct",
        "1:1=6st, 1:2=4st",
    );
    let wheels = wheel_points(&project);
    assert_eq!(wheels.len(), 4);
    assert_eq!(&wheels[..2], &[(0, 1, 1024), (24000, 1, 0)]);
    assert_eq!((wheels[2].0, wheels[2].1), (48000, 3));
    assert_pitch(wheels[2].2, 48.0, 0.5);
    assert_eq!(wheels[3], (72000, 3, 0));
}

#[cfg(feature = "plugin-host")]
fn assert_intervals(dry: Project, bent: Project, checks: &[(usize, &[(f64, f64)])]) {
    use rustfft::{FftPlanner, num_complex::Complex};
    fn render(project: Project) -> Vec<f32> {
        oc_engine::render_cache::RenderCache::new()
            .render_full(
                &project,
                Path::new("unused.sf2"),
                48_000,
                &mut Default::default(),
            )
            .unwrap()
    }

    // Compare each fundamental against the unbent voice in a matching
    // window away from attacks and releases.
    let dry = render(dry);
    let bent = render(bent);
    let size = 65_536;
    let fft = FftPlanner::new().plan_fft_forward(size);
    let spectrum = |audio: &[f32], beat: usize| {
        let mut bins = vec![Complex::default(); size];
        for (i, bin) in bins.iter_mut().take(16_384).enumerate() {
            let sample = f64::from(audio[2 * (24_000 * beat + 4800 + i)]);
            let phase = std::f64::consts::TAU * i as f64 / 16_384.0;
            bin.re = sample * (1.0 - phase.cos());
        }
        fft.process(&mut bins);
        bins.into_iter().map(|z| z.norm()).collect::<Vec<_>>()
    };
    let peak = |bins: &[f64], expected_hz: f64| {
        let bin = expected_hz * size as f64 / 48_000.0;
        let center = bin.round() as usize;
        let best = (center - 20..=center + 20)
            .max_by(|&a, &b| bins[a].total_cmp(&bins[b]))
            .unwrap();
        assert!(bins[best] > 1.0, "missing fundamental near {expected_hz}Hz");
        let [a, b, c] = [best - 1, best, best + 1].map(|i| bins[i].ln());
        (best as f64 + (a - c) / (2.0 * (a - 2.0 * b + c))) * 48_000.0 / size as f64
    };
    for &(beat, notes) in checks {
        let reference = spectrum(&dry, beat);
        let sounding = spectrum(&bent, beat);
        for &(nominal, expected) in notes {
            let center = peak(&reference, nominal);
            let hz = peak(&sounding, center * 2.0_f64.powf(expected / 1200.0));
            let cents = 1200.0 * (hz / center).log2();
            assert!(
                (cents - expected).abs() < 1.0,
                "beat {beat} {nominal}Hz measured {cents}ct, expected {expected}ct"
            );
        }
    }
}

#[cfg(feature = "plugin-host")]
#[test]
fn rendered_duet_tracks_held_interval_motion_and_release_independently() {
    let zone = "lower: 2-16, bend_range: 48";
    let dry = member_project(zone, "@0 A4 w\n    @1 E5 h\n    @0 G3 w ch=7", "1:1=0ct");
    assert_intervals(
        dry,
        duet(zone),
        &[
            (0, &[(440.0, 600.0), (196.0, 0.0)]),
            (1, &[(440.0, 600.0), (196.0, 0.0), (659.25, 650.0)]),
            (2, &[(440.0, 300.0), (196.0, 0.0), (659.25, 350.0)]),
            (3, &[(440.0, 300.0), (196.0, 0.0)]),
        ],
    );
}

#[cfg(feature = "plugin-host")]
#[test]
fn rendered_explicit_zone_master_cannot_inherit_an_idle_members_wheel() {
    for (zone, master) in [("lower: 2-16", 1), ("upper: 15-10", 16)] {
        let notes = format!("@0 A4 q\n    @0 E5 w\n    @1 G3 h ch={master}");
        let dry = member_project(zone, &notes, "1:1=0ct");
        let bent = member_project(zone, &notes, "1:1=6st, 1:3=3st");
        let events = play(&bent).unwrap();
        assert!(events.iter().any(
            |e| matches!(e.event,Interpreted::NoteOn{channel,note:55,..} if channel+1==master)
        ));
        assert!(
            events.iter().any(
                |e| matches!(e.event,Interpreted::NoteOff{channel,note:55} if channel+1==master)
            )
        );
        assert_intervals(
            dry,
            bent,
            &[
                (0, &[(440.0, 600.0), (659.25, 600.0)]),
                (1, &[(196.0, 0.0), (659.25, 600.0)]),
                (2, &[(196.0, 0.0), (659.25, 300.0)]),
            ],
        );
    }
}

#[cfg(feature = "plugin-host")]
#[test]
fn rendered_sustained_member_keeps_note_bend_and_tracks_lane_until_pedal_up() {
    for pedal in [
        "    @0 pedal down\n    @3 pedal up",
        "  automation: sustain {1:1=100%, 1:4=0%}",
    ] {
        let project = |expression: &str, lane: &str| {
            member_project(
                "lower: 2-16",
                &format!("@0 A4 q{expression}\n    @0 E5 w\n{pedal}"),
                lane,
            )
        };
        let dry = project("", "1:1=0ct");
        let bent = project(" bend=50ct", "1:1=6st, 1:3=-3st, 1:4=1st");
        let events = play(&bent).unwrap();
        let pedal: Vec<_> = events
            .iter()
            .filter_map(|e| match e.event {
                Interpreted::ControlChange {
                    channel,
                    controller: 64,
                    value,
                } => Some((e.time_samples, channel, value)),
                _ => None,
            })
            .collect();
        assert_eq!(pedal, [(0, 0, 127), (72_000, 0, 0)]);
        let wheels = wheel_points(&bent);
        assert_intervals(
            dry,
            bent,
            &[
                (0, &[(440.0, 650.0), (659.25, 600.0)]),
                (1, &[(440.0, 650.0), (659.25, 600.0)]),
                (2, &[(440.0, -250.0), (659.25, -300.0)]),
                (3, &[(659.25, 100.0)]),
            ],
        );
        assert!(
            !wheels
                .iter()
                .any(|&(time, ch, _)| ch == 1 && (time == 24_000 || time > 72_000))
        );
    }
}

#[test]
fn lane_changes_in_a_gap_reach_only_the_next_allocated_note() {
    let project = member_project(
        "lower: 2-5",
        "@0 C4 q\n    @2 E4 q",
        "1:1=6st, 1:2=4st, 1:4=3st",
    );
    let wheels = wheel_points(&project);
    assert_eq!(wheels.len(), 2);
    assert_eq!(wheels[0], (0, 1, 1024));
    assert_eq!((wheels[1].0, wheels[1].1), (48_000, 2));
    assert_pitch(wheels[1].2, 48.0, 4.0);
}

#[test]
fn pattern_repeats_use_profile_members_and_the_actual_trimmed_gate() {
    let project = parsed_project(
        r#"@project
  tempo: 120
@preset p
  source: clap
  plugin: "example.synth"
  bend_range: 12
  params: {mpe_enabled: true, mpe_first_channel: 2, mpe_last_channel: 3}
@pattern looped | instrument: synth/lead
  events:
    @0.5 C4 q bend=50ct
@track lead | instrument: synth/lead, preset: p
  clip: looped [1:1 - 1:2+3*16th], loop: 1q
  automation: pitch_bend {1:1=6st, 1:2=3st, 1:3=1st}
"#,
    );
    let wheels = wheel_points(&project);
    let expected = [(12_000, 6.5), (24_000, 3.5), (36_000, 3.5), (42_000, 3.0)];
    assert_eq!(wheels.len(), expected.len());
    for ((time, channel, wheel), (sample, amount)) in wheels.into_iter().zip(expected) {
        assert_eq!((time, channel), (sample, 2));
        assert_pitch(wheel, 12.0, amount);
    }
}

#[test]
fn pedal_holds_static_interval_past_the_finite_vibrato() {
    let project = member_project(
        "lower: 2-8",
        "@0 A4 q bend=50ct vibrato={rate:5Hz,depth:20ct,delay:0s}\n    @0 pedal down\n    @3 pedal up",
        "1:1=6st, 1:3=-3st, 1:4=2st",
    );
    let wheels = wheel_points(&project);
    assert!(wheels.iter().any(|&(time, _, _)| time < 24_000));
    let tail: Vec<_> = wheels
        .into_iter()
        .filter(|&(time, _, _)| time >= 24_000)
        .collect();
    assert_eq!(tail.len(), 3);
    for ((time, member, value), (sample, amount)) in
        tail.into_iter()
            .zip([(24_000, 6.5), (48_000, -2.5), (72_000, -3.0)])
    {
        assert_eq!((time, member), (sample, 1));
        assert_pitch(value, 48.0, amount);
    }
}

#[test]
fn pedal_time_and_destination_come_from_emitted_controls() {
    for (channel, down, expected) in [
        (2, "1:1", vec![1]),
        (1, "1:1", vec![1, 2]),
        // A pedal-down emitted after the release on the same frame cannot
        // pick up a voice that has already left the key.
        (1, "1:2", vec![]),
    ] {
        let plain = member_project(
            "lower: 2-8",
            &format!("@0 A4 q\n    @0 E5 q\n  automation: sustain {{{down}=100%}}"),
            "1:1=6st, 1:3=3st",
        );
        let mut project = plain;
        project.tracks[0].channel = Some(channel);
        let wheels = wheel_points(&project);
        assert!(wheels.iter().all(|&(time, _, _)| time <= 48_000));
        assert_eq!(
            wheels
                .iter()
                .filter_map(|&(time, ch, _)| (time == 48_000).then_some(ch))
                .collect::<Vec<_>>(),
            expected
        );
    }
}

#[test]
fn master_entry_cannot_reuse_a_sustained_bent_member() {
    let held = "@0 A4 q\n    @1 G3 h ch=1\n    @0 pedal down\n    @3 pedal up";
    assert!(play(&member_project("lower: 2-16", held, "1:1=6st")).is_err());
    // There is no independent pitch state to lose when everything stays at center.
    assert!(play(&member_project("lower: 2-16", held, "1:1=0ct")).is_ok());
}

#[test]
fn master_entry_refuses_exhaustion_with_independent_bends() {
    for (zone, notes) in [
        ("lower: 2-2", "@0 A4 h\n    @1 G3 h ch=1"),
        ("lower: 2-3", "@0 A4 h\n    @0 E5 h\n    @1 G3 h ch=1"),
        ("upper: 15-15", "@0 A4 h\n    @1 G3 h ch=16"),
    ] {
        assert!(play(&member_project(zone, notes, "1:1=6st")).is_err());
    }
}

#[test]
fn master_entry_after_pedal_up_or_with_free_members_stays_direct() {
    for (zone, notes) in [
        (
            "lower: 2-2",
            "@0 A4 q\n    @2 G3 h ch=1\n    @0 pedal down\n    @1.5 pedal up",
        ),
        ("lower: 2-3", "@0 A4 h\n    @1 G3 h ch=1"),
        ("lower: 2-2", "@0 A4 q\n    @1 G3 h ch=1"),
    ] {
        let project = member_project(zone, notes, "1:1=6st");
        let events = play(&project).unwrap();
        assert!(events.iter().any(|e| matches!(
            e.event,
            Interpreted::NoteOn {
                note: 55,
                channel: 0,
                ..
            }
        )));
        assert!(events.iter().any(|e| matches!(
            e.event,
            Interpreted::NoteOff {
                note: 55,
                channel: 0
            }
        )));
    }
}

#[test]
fn master_note_cannot_be_bent_by_a_later_automatic_member() {
    for (zone, master) in [("lower: 2-3", 1), ("upper: 15-14", 16)] {
        let notes = format!("@0 G3 w ch={master}\n    @0.5 A4 q\n    @2 E5 h");
        // The last note wraps to a member the synth may have given G3.
        for lane in ["1:1=6st", "1:1=0ct, 1:3=6st"] {
            assert!(play(&member_project(zone, &notes, lane)).is_err());
        }
        assert!(play(&member_project(zone, &notes, "1:1=0ct")).is_ok());
        let with_expression = format!("{notes} bend=50ct");
        assert!(play(&member_project(zone, &with_expression, "1:1=0ct")).is_err());
    }
}

#[test]
fn master_reservation_lasts_until_pedal_up_and_follows_dispatch_order() {
    let zone = "lower: 2-3";
    let notes = "@0 G3 q ch=1\n    @0.5 A4 q\n    @2 E5 h\n    @0 pedal down\n    @3 pedal up";
    assert!(play(&member_project(zone, notes, "1:1=0ct, 1:3=6st")).is_err());
    // A centered member can enter under the held note and move after release.
    assert!(play(&member_project(zone, notes, "1:1=0ct, 1:4=6st")).is_ok());

    let together = "@0 G3 h ch=1\n    @0 D3 h ch=7\n    @0 A4 h";
    assert!(play(&member_project(zone, together, "1:1=6st")).is_err());
    let member_first = "@0 A4 h\n    @0 G3 h ch=1";
    assert!(play(&member_project(zone, member_first, "1:1=6st")).is_ok());
}

#[test]
fn released_and_unrelated_masters_leave_automatic_bends_available() {
    for (zone, master, notes) in [
        ("lower: 2-3", 0, "@0 G3 q ch=1\n    @1 A4 q\n    @2 E5 h"),
        ("lower: 2-3", 0, "@0 A4 q\n    @0.5 G3 h ch=1\n    @2 E5 h"),
        (
            "lower: 2-3, upper: 15-14",
            15,
            "@0 G3 w ch=16\n    @0.5 A4 q\n    @2 E5 h",
        ),
    ] {
        let project = member_project(zone, notes, "1:1=6st");
        let events = play(&project).unwrap();
        assert!(events.iter().any(|e| matches!(
            e.event,
            Interpreted::NoteOn { note: 55, channel, .. } if channel == master
        )));
        assert!(wheel_points(&project).contains(&(48_000, 1, 1024)));
    }
}

#[test]
fn master_reservations_follow_each_candidate_members_pedal() {
    for (zone, master, first, second) in [("lower: 2-3", 1, 2, 3), ("upper: 15-14", 16, 14, 15)] {
        let project = |channel, middle: &str, pedal: &str| {
            let notes = format!(
                "@0 G3 q ch={master}\n    @0.5 A4 q{middle}\n    @2 E5 h\n  automation: sustain {{{pedal}}}"
            );
            let mut score = member_project(zone, &notes, "1:1=0ct, 1:3=6st");
            score.tracks[0].channel = Some(channel);
            score
        };
        let held = "1:1=100%, 1:4=0%";
        // The master can hold G3 on the first member until after E5 enters.
        assert!(play(&project(first, "", held)).is_err());
        // A4 itself stays under the second member's pedal. The synth could
        // have assigned G3 there too, so its later bend is also ambiguous.
        assert!(play(&project(second, "", held)).is_err());

        for score in [
            project(first, "", "1:1=100%, 1:2=0%"),
            project(first, "", "1:2=100%, 1:4=0%"),
            project(7, "", held),
            // The second member's pedal cannot hold the first. Keep A4 direct
            // here so only the first member needs the instrument bend.
            project(second, " ch=7", held),
        ] {
            assert!(wheel_points(&score).contains(&(48_000, first - 1, 1024)));
        }
    }
}
#[cfg(feature = "plugin-host")]
#[test]
fn clip_mpe_restores_held_interval_on_member_entry_and_keeps_direct_notes() {
    let project = |bend: &str, interval: i32| {
        let body = format!(
            r#"@preset p | source: builtin, plugin: "builtin.open_synth", bend_range: 12
  params: {{osc.a.waveform: 0, osc.a.unison: 1, osc.a.detune: 0, osc.a.level: 1, osc.b.level: 0, osc.c.level: 0, amp.attack: 0.005s, amp.sustain: 1, amp.release: 0.005s, filter.cutoff: 6000Hz, output.loudness_trim_db: 0}}
@clip duet
  - voice | preset: p
    @0 A4 w
    @1 E5 h {bend}
    @1 G3 h ch=7
@clip pitch | automation: clip(duet).voice.pitch_bend, hold
  @0 {interval}st curve=stairs
  @2 {}st
@track controls
  clip: pitch [0 - 2]
@track notes
  clip: duet [0 - 4]
"#,
            interval / 2
        );
        let doc = oc_dsl::authored::parse(&body).unwrap();
        doc.lower_with_mpe(Some(oc_dsl::ast::MpeConfig {
            lower: Some(oc_dsl::ast::MpeMemberRange { first: 2, last: 16 }),
            upper: None,
            bend_range: Some(48.0),
        }))
        .unwrap()
    };
    let bent = project("bend=50ct", 6);
    let expected = [
        (0, 1, 6.0),
        (24000, 2, 6.5),
        (48000, 1, 3.0),
        (48000, 2, 3.5),
        (72000, 2, 3.0),
    ];
    let wheels = wheel_points(&bent);
    assert_eq!(wheels.len(), expected.len());
    for ((t, c, wheel), (time, channel, value)) in wheels.into_iter().zip(expected) {
        assert_eq!((t, c), (time, channel));
        assert_pitch(wheel, 48.0, value)
    }
    assert_intervals(
        project("", 0),
        bent,
        &[
            (0, &[(440.0, 600.0)]),
            (1, &[(440.0, 600.0), (659.25, 650.0), (196.0, 0.0)]),
            (2, &[(440.0, 300.0), (659.25, 350.0), (196.0, 0.0)]),
            (3, &[(440.0, 300.0)]),
        ],
    );
}
