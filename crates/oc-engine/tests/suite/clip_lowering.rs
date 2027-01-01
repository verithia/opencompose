//! Exercise the same lowering and source planning used for offline playback.
use oc_dsl::{ast::Project, authored};
use oc_engine::interpret::{InterpretSettings, MidiMessage, try_interpret};

const SOURCE: &str = r#"@preset p | source: builtin, plugin: "builtin.open_synth"
  params: {osc.a.waveform: 0, osc.a.unison: 1, osc.a.detune: 0, osc.a.level: 1, osc.b.level: 0, osc.c.level: 0, amp.attack: 0.005s, amp.sustain: 1, amp.release: 0.005s, filter.cutoff: 6000Hz, output.loudness_trim_db: 0}
"#;

fn normalized_model(id: f64) -> f64 {
    let catalog = oc_engine::dsp::schema::synth::synth_catalog();
    id / (catalog.filter_models.options.len() - 1) as f64
}

fn lower(body: &str) -> Project {
    authored::parse(&format!("{SOURCE}{body}"))
        .unwrap()
        .lower()
        .unwrap()
}

#[test]
fn nonadjacent_uses_keep_independent_sources_across_rows() {
    let doc = authored::parse(&format!(
        "{SOURCE}@clip a\n  - voice | preset: p\n    @0 C4 q\n@clip b\n  - voice | preset: p\n    @0 G4 q\n@track one\n  clip: a [0 - 1]\n  clip: b [1 - 2]\n@track two\n  clip: a [2 - 3]"
    ))
    .unwrap();
    let score = doc.lower().unwrap();
    let plan = oc_engine::source_lanes::plan(&score).unwrap();
    assert_eq!(plan.targets, [0, 1, 2]);
    let tracks = &plan.tracks().tracks;
    assert_eq!(tracks.len(), 3);
    let expected = [
        (
            oc_dsl::authored::lowering::performance_key(
                "a",
                "voice",
                doc.tracks[0].placements[0].id,
            ),
            vec![0.0],
        ),
        (
            oc_dsl::authored::lowering::performance_key(
                "b",
                "voice",
                doc.tracks[0].placements[1].id,
            ),
            vec![1.0],
        ),
        (
            oc_dsl::authored::lowering::performance_key(
                "a",
                "voice",
                doc.tracks[1].placements[0].id,
            ),
            vec![2.0],
        ),
    ];
    for (key, starts) in expected {
        let track = tracks
            .iter()
            .find(|track| track.name == key)
            .unwrap_or_else(|| panic!("missing performance track {key}"));
        assert_eq!(track.preset.as_deref(), Some(key.as_str()));
        assert_eq!(
            track.phrases[0]
                .events
                .iter()
                .map(|note| note.start_beat)
                .collect::<Vec<_>>(),
            starts
        );
    }
}

#[test]
fn moving_between_rows_keeps_note_ownership_and_channel_setup() {
    let mut doc=authored::parse(&format!("{SOURCE}@clip a\n  - x | preset: p\n    @0 C4 q\n    @1 D4 q ch=2\n    @2 E4 q\n@track one\n  clip: a [0 - 3], x2\n@track two")).unwrap();
    let events = |p: &authored::Project| {
        try_interpret(&p.lower().unwrap(), &InterpretSettings::default()).unwrap()
    };
    let first = events(&doc);
    let p = doc.tracks[0].make_mut().placements.remove(0);
    doc.tracks[1].make_mut().placements.push(p);
    assert_eq!(events(&doc), first);
    let mut notes = Vec::new();
    for e in first {
        match e.event {
            MidiMessage::ProgramChange { channel, .. }
            | MidiMessage::ControlChange {
                channel,
                controller: 7 | 10,
                ..
            } => assert_eq!(channel, 0),
            MidiMessage::NoteOn { channel, note, .. } => notes.push((true, channel, note)),
            MidiMessage::NoteOff { channel, note } => notes.push((false, channel, note)),
            _ => {}
        }
    }
    assert_eq!(
        notes,
        [
            (true, 0, 60),
            (false, 0, 60),
            (true, 1, 62),
            (false, 1, 62),
            (true, 0, 64),
            (false, 0, 64)
        ]
        .repeat(2)
    );
}

#[cfg(feature = "plugin-host")]
fn render(project: &Project) -> Vec<f32> {
    oc_engine::render_cache::RenderCache::new()
        .render_full(
            project,
            std::path::Path::new("unused.sf2"),
            48000,
            &mut Default::default(),
        )
        .unwrap()
}

#[cfg(feature = "plugin-host")]
#[test]
fn overlapping_placements_match_separate_instrument_instances() {
    // One clip used twice must sound like two clips of the same instrument.
    // A shared mutable instance would refuse the same-key overlap or produce a
    // different release and tail shape.
    let shared = lower(
        "@clip a\n  - x | preset: p\n    @0 A4 h\n@track row\n  clip: a [0 - 2]\n  clip: a [1 - 3]",
    );
    let separate = lower(
        "@clip a\n  - x | preset: p\n    @0 A4 h\n@clip b\n  - x | preset: p\n    @0 A4 h\n@track row\n  clip: a [0 - 2]\n  clip: b [1 - 3]",
    );
    let shared = render(&shared);
    let separate = render(&separate);
    assert!(shared.iter().any(|sample| sample.abs() > 0.001));
    assert_eq!(shared.len(), separate.len());
    assert_eq!(
        shared
            .iter()
            .zip(separate)
            .position(|(a, b)| a.to_bits() != b.to_bits()),
        None
    );
}

#[cfg(feature = "plugin-host")]
#[test]
fn overlapping_pedals_keep_the_other_placement_audible_after_release() {
    let clip = "@preset p | source: builtin, plugin: \"builtin.open_synth\"\n@clip a\n  - x | preset: p\n    @0 cc64 127\n    @0 A4 q";
    let render_rows = |rows| {
        let document = authored::parse(&format!("{clip}\n@track row\n{rows}")).unwrap();
        render(&document.lower().unwrap())
    };
    let together = render_rows("  clip: a [0 - 2]\n  clip: a [1 - 3]");
    let second = render_rows("  clip: a [1 - 3]");
    // The note has already ended in both performances. The second pedal
    // retains its note after the first placement releases and its tail clears.
    let surviving = 126_000..138_000;
    assert!(
        together[surviving.clone()]
            .iter()
            .any(|value| value.abs() > 0.001)
    );
    assert_eq!(together[surviving.clone()], second[surviving]);
    // Following the last pedal release, the surviving placement has its own tail.
    assert!(
        together[144_000..144_128]
            .iter()
            .any(|value| value.abs() > 0.001)
    );
}

#[cfg(feature = "plugin-host")]
#[test]
fn slipped_partial_loop_matches_score_audio_bit_for_bit() {
    let score = lower(
        "@clip a\n  - x | preset: p\n    @2 A4 w\n@track row\n  clip: a [0 - 4], offset: 4q, loop: 5q",
    );
    let reference=oc_dsl::parse(&format!("@project\n{SOURCE}@track voice | preset: p, instrument: synth/lead, ch: 1\n  @phrase notes [1:1 - 2:2]\n    @0 A4 h\n    @4 A4 q\n")).unwrap();
    let actual = render(&score);
    let expected = render(&reference);
    assert!(actual.iter().any(|x| x.abs() > 0.01));
    assert_eq!(actual.len(), expected.len());
    assert_eq!(
        actual
            .iter()
            .zip(expected)
            .position(|(a, b)| a.to_bits() != b.to_bits()),
        None
    );
}
#[cfg(feature = "plugin-host")]
fn energy(pcm: &[f32], channel: usize) -> f64 {
    pcm.iter()
        .skip(channel)
        .step_by(2)
        .map(|v| f64::from(*v).powi(2))
        .sum::<f64>()
}

#[cfg(feature = "plugin-host")]
#[test]
fn source_and_bus_routes_tap_the_right_processing_stage() {
    for source_fx in [false, true] {
        let probe = |tap: &str| {
            let route = format!("vol: -6dB, routes: [master: {{tap: {tap}, level: 50%, pan: 1}}]");
            let effects = "  effects:\n    - gain: factor=0.25";
            let (preset, mix, bus) = if source_fx {
                (effects, route, String::new())
            } else {
                (
                    "",
                    "routes: [sum]".to_owned(),
                    format!("@bus sum | {route}\n{effects}\n"),
                )
            };
            let pcm = render(&lower(&format!(
                "{preset}\n{bus}@clip a\n  - voice | preset: p, {mix}\n    @0 A4 q\n@track row\n  clip: a [0 - 1]"
            )));
            assert_eq!(energy(&pcm, 0), 0.0);
            energy(&pcm, 1)
        };
        let dry = render(&lower(
            "@clip a\n  - voice | preset: p\n    @0 A4 q\n@track row\n  clip: a [0 - 1]",
        ));
        let reference = energy(&dry, 1);
        assert!(reference > 0.001);
        for (tap, gain) in [
            ("pre_fx", 0.5),
            ("pre", 0.125),
            ("post", 0.125 * 10.0f64.powf(-6.0 / 20.0)),
        ] {
            let ratio = (probe(tap) / reference).sqrt();
            assert!((ratio - gain).abs() < 0.00001, "{source_fx} {tap} {ratio}");
        }
    }
}

#[cfg(feature = "plugin-host")]
#[test]
fn external_key_controls_only_the_detector() {
    let run = |owner: &str, send: &str, target: &str, note: &str, level: &str| {
        let score = lower(&format!(
            "{owner}\n  effects:\n    - duck | compression: threshold=-40dB, ratio=10:1, attack=0.1ms, release=100ms, knee=0dB, makeup=0dB, mix=100%\n@clip a\n  - key | preset: p, routes: [{target}.fx(duck).sidechain1: {level}]\n    @0 D3 q\n  - program | preset: p, routes: [{send}]\n    @0 {note} q\n@track row\n  clip: a [0 - 1]"
        ));
        energy(&render(&score), 0)
    };
    for (owner, send, target) in [
        ("@bus sum", "sum", "bus(sum)"),
        ("@master", "master", "master"),
    ] {
        assert_eq!(run(owner, send, target, "rest", "100%"), 0.0, "{owner}");
        let dry = run(owner, send, target, "A4", "0%");
        let ducked = run(owner, send, target, "A4", "100%");
        assert!(
            dry > 0.001 && ducked > 0.0 && ducked < dry * 0.5,
            "{owner}: {dry} {ducked}"
        );
    }
}
#[test]
fn crossing_legato_releases_before_reentry_without_shortening_interior_legato() {
    let score = lower(
        "@clip a\n  - x | preset: p\n    @0 C4 q articulation=legato\n    @1 D4 h articulation=legato\n@track row\n  clip: a [0 - 2], x2",
    );
    let events = try_interpret(
        &score,
        &InterpretSettings {
            sample_rate: 48000,
            ..Default::default()
        },
    )
    .unwrap();
    let keys = events
        .into_iter()
        .filter_map(|e| match e.event {
            MidiMessage::NoteOn { note, .. } => Some((e.time_samples, note, true)),
            MidiMessage::NoteOff { note, .. } => Some((e.time_samples, note, false)),
            _ => None,
        })
        .collect::<Vec<_>>();
    assert_eq!(
        keys,
        [
            (0, 60, true),
            (24000, 62, true),
            (25200, 60, false),
            (48000, 62, false),
            (48000, 60, true),
            (72000, 62, true),
            (73200, 60, false),
            (96000, 62, false)
        ]
    );
}
#[cfg(feature = "plugin-host")]
#[test]
fn cross_row_bus_effect_holds_until_the_next_lane_then_restores_base() {
    let dry = render(&lower(
        "@clip tone\n  - voice | preset: p\n    @0 A4 w\n@track row\n  clip: tone [0 - 4]",
    ));
    let actual = render(&lower(
        r#"@bus mix
  effects:
    - shape | gain: factor=1
@clip tone
  - voice | preset: p, routes: [mix]
    @0 A4 w
@clip a | automation: bus(mix).fx(shape).factor, hold
  @0 0.5
  @1 0.5
@clip b | automation: bus(mix).fx1.factor
  @0 0.25
  @1 0.25
@track controls
  clip: b [2 - 3]
  clip: a [0 - 1]
@track row
  clip: tone [0 - 4]"#,
    ));
    for (beat, factor) in [0.5, 0.5, 0.25, 1.0].into_iter().enumerate() {
        let start = beat * 48000 + 1000;
        let r = start..start + 24000;
        let measured = (energy(&actual[r.clone()], 0) / energy(&dry[r], 0)).sqrt();
        assert!((measured - factor).abs() < 0.0001, "{beat}: {measured}");
    }
}
#[test]
fn pitch_lanes_enter_at_their_placement_and_release_once_after_takeover() {
    let score = lower(
        r#"@clip a
  - voice | preset: p
    @0 A4 w
@clip up | automation: clip(a).voice.pitch_bend
  @0 1st curve=stairs
  @1 2st
@clip down | automation: clip(a).voice.pitch_bend
  @0 -1st
  @1 -1st
@track row
  clip: a [0 - 4]
  clip: up [1 - 2]
  clip: down [2 - 3]"#,
    );
    let events = try_interpret(
        &score,
        &InterpretSettings {
            sample_rate: 48000,
            ..Default::default()
        },
    )
    .unwrap();
    let wheels = events
        .into_iter()
        .filter_map(|e| match e.event {
            MidiMessage::PitchBend { channel, value } => Some((e.time_samples, channel, value)),
            _ => None,
        })
        .collect::<Vec<_>>();
    assert_eq!(wheels, [(24000, 0, 4096), (48000, 0, -4096), (72000, 0, 0)]);
}

#[cfg(feature = "plugin-host")]
#[test]
fn a_pre_fader_branch_bypasses_automated_gain() {
    let dry = render(&lower(
        "@clip tone\n  - voice | preset: p\n    @0 A4 q\n@track row\n  clip: tone [0 - 1]",
    ));
    let actual = render(&lower(
        r#"@bus mix | routes: [master: {tap: pre, pan: -1}, out: {tap: post, pan: 1}]
@bus out
@clip tone
  - voice | preset: p, routes: [mix]
    @0 A4 q
@clip a | automation: bus(mix).vol
  @0 25%
  @1 25%
@track controls
  clip: a [0 - 1]
@track row
  clip: tone [0 - 1]"#,
    ));
    for (channel, factor) in [1.0, 0.25].into_iter().enumerate() {
        let r = 1000..24000;
        let measured = (energy(&actual[r.clone()], channel) / energy(&dry[r], channel)).sqrt();
        assert!((measured - factor).abs() < 0.0001, "{channel}: {measured}");
    }
}

#[test]
fn legato_extension_alone_cannot_cross_a_pass_boundary() {
    let score = lower(
        "@clip a\n  - x | preset: p\n    @0 C4 q articulation=legato\n@track row\n  clip: a [0 - 1.03125q], x2",
    );
    let notes = try_interpret(
        &score,
        &InterpretSettings {
            sample_rate: 48000,
            ..Default::default()
        },
    )
    .unwrap()
    .into_iter()
    .filter_map(|e| match e.event {
        MidiMessage::NoteOn { .. } => Some((e.time_samples, true)),
        MidiMessage::NoteOff { .. } => Some((e.time_samples, false)),
        _ => None,
    })
    .collect::<Vec<_>>();
    assert_eq!(
        notes,
        [(0, true), (24750, false), (24750, true), (49500, false)]
    );
}

#[test]
fn stepped_patch_slip_chases_previous_value_only_up_to_the_next_anchor() {
    for (offset, end, expected) in [
        ("q", 4, vec![(48000, 1.), (72000, 2.)]),
        ("q", 3, vec![(48000, 1.)]),
        ("2q", 4, vec![(48000, 2.)]),
        ("3q", 3, vec![(48000, 2.)]),
    ] {
        let score = lower(&format!(
            r#"@clip a
  - x | preset: p
    @0 A4 w
@clip lane | automation: clip(a).x.filter.model
  @0 1 curve=stairs
  @2 2
@track t
  clip: a [0 - {end}]
  clip: lane [2 - {end}], offset: {offset}"#
        ));
        let msg = try_interpret(
            &score,
            &InterpretSettings {
                sample_rate: 48000,
                ..Default::default()
            },
        )
        .unwrap();
        let got = msg
            .into_iter()
            .filter_map(|e| match e.event {
                MidiMessage::PluginParam { name, value } if name == "filter.model" => {
                    Some((e.time_samples, value))
                }
                _ => None,
            })
            .collect::<Vec<_>>();
        assert_eq!(got.len(), expected.len(), "{got:?}");
        for ((sample, value), (at, model)) in got.into_iter().zip(expected) {
            assert_eq!(sample, at);
            assert!((value - normalized_model(model)).abs() < 1e-10, "{value}");
        }
    }
}

#[test]
fn adjacent_occurrences_reuse_one_key_after_a_real_release() {
    let score = lower(
        "@clip a\n  - x | preset: p\n    @0 A4 h\n@track t\n  clip: a [0 - 2]\n  clip: a [2 - 4]",
    );
    let events = try_interpret(
        &score,
        &InterpretSettings {
            sample_rate: 48000,
            ..Default::default()
        },
    )
    .unwrap();
    let seam = events
        .into_iter()
        .filter(|e| e.time_samples == 48000)
        .filter_map(|e| match e.event {
            MidiMessage::NoteOn { .. } => Some(true),
            MidiMessage::NoteOff { .. } => Some(false),
            _ => None,
        })
        .collect::<Vec<_>>();
    assert_eq!(seam, [false, true]);
}

#[cfg(feature = "plugin-host")]
#[test]
fn inactive_detector_has_no_audible_key_even_with_a_same_named_bus() {
    let score = lower(
        "  effects:\n    - duck | compression: ratio=4:1\n@bus \"clip.idle.x\"\n  effects:\n    - duck | compression: ratio=4:1\n@clip idle\n  - x | preset: p\n    @0 C4 q\n@clip other\n  - x | preset: p\n    @0 D4 q\n@bus keys | routes: [clip(idle).x.out(main).fx(duck).sidechain1, clip(other).x.out(main).fx(duck).sidechain1]\n@clip src\n  - key | preset: p, routes: [keys]\n    @0 A4 q\n@track t\n  clip: src [0 - 1]",
    );
    let bus = score
        .buses
        .iter()
        .find(|b| b.name == "clip.idle.x")
        .unwrap();
    assert!(bus.effects[0].sidechain_source.is_none());
    let audio = render(&score);
    assert_eq!(energy(&audio, 0) + energy(&audio, 1), 0.);
}

#[cfg(feature = "plugin-host")]
#[test]
fn separate_channels_keep_overlapping_unisons_alive_after_the_first_release() {
    let score = lower(
        "@clip a\n  - x | preset: p\n    @0 A4 h ch=2\n    @1 A4 h ch=3\n@track t\n  clip: a [0 - 3]",
    );
    assert_eq!(score.tracks.len(), 1);
    let pcm = render(&score);
    let early = energy(&pcm[24000..36000], 0);
    let late = energy(&pcm[120000..132000], 0);
    assert!(early > 0.01 && late > early * 0.1, "{early} {late}");
}

#[test]
fn native_patch_values_percentages_and_resets_reach_the_receiver() {
    let doc = authored::parse(
        r#"@preset p | source: builtin, plugin: "builtin.open_synth"
  params: {filter.model: 1, amp.attack: 0.125, filter.env.amount: 25%}
@clip a
  - x | preset: p
    @0 A4 w
@clip model | automation: clip(a).x.filter.model
  @0 1 curve=stairs
  @1 2 curve=stairs
  @2 100%
@clip time | automation: clip(a).x.amp.attack
  @0 0.5 curve=stairs
  @1 50% curve=stairs
  @2 1
@track t
  clip: a [0 - 4]
  clip: model [0 - 3]
  clip: time [0 - 3]
"#,
    )
    .unwrap();
    let before = authored::serialize(&doc);
    let score = doc.lower().unwrap();
    assert_eq!(authored::serialize(&doc), before);
    let events = try_interpret(
        &score,
        &InterpretSettings {
            sample_rate: 48000,
            ..Default::default()
        },
    )
    .unwrap();
    let value_at = |key: &str, beat: u64| {
        events
            .iter()
            .find_map(|e| match &e.event {
                MidiMessage::PluginParam { name, value }
                    if name == key && e.time_samples == beat * 24000 =>
                {
                    Some(*value)
                }
                _ => None,
            })
            .unwrap()
    };
    for (i, expected) in [
        normalized_model(1.),
        normalized_model(2.),
        1.,
        normalized_model(1.),
    ]
    .into_iter()
    .enumerate()
    {
        let value = value_at("filter.model", i as u64);
        assert!((expected - value).abs() < 1e-10, "{i} {value}");
    }
    // Attack has a 0..10 second native range and a cubic DSP law.
    for (i, seconds) in [0.5f64, 5., 1., 0.125].into_iter().enumerate() {
        let value = value_at("amp.attack", i as u64);
        assert!((seconds / 10. - value.powi(3)).abs() < 1e-10, "{i} {value}");
    }
    assert!(
        score.presets[0]
            .params
            .iter()
            .any(|(k, v)| k == "filter.env.amount" && v.as_f64() == Some(-4.))
    );
}

#[test]
fn a_held_enum_writes_its_terminal_value_unless_another_lane_takes_over() {
    for (next, model) in [("", 2.), ("\n  clip: next [2 - 4]", 3.)] {
        let score = lower(&format!(
            r#"@clip a
  - x | preset: p
    @0 A4 w
@clip held | automation: clip(a).x.filter.model, hold
  @0 1 curve=stairs
  @2 2
@clip next | automation: clip(a).x.filter.model
  @0 3
  @1 3
@track t
  clip: a [0 - 4]
  clip: held [0 - 2]{next}"#
        ));
        let events = try_interpret(
            &score,
            &InterpretSettings {
                sample_rate: 48000,
                ..Default::default()
            },
        )
        .unwrap();
        let writes = events
            .into_iter()
            .filter_map(|e| match e.event {
                MidiMessage::PluginParam { name, value }
                    if name == "filter.model" && e.time_samples <= 48000 =>
                {
                    Some((e.time_samples, value))
                }
                _ => None,
            })
            .collect::<Vec<_>>();
        assert_eq!(writes.len(), 2, "{writes:?}");
        assert_eq!((writes[0].0, writes[1].0), (0, 48000));
        assert!((writes[0].1 - normalized_model(1.)).abs() < 1e-10);
        assert!((writes[1].1 - normalized_model(model)).abs() < 1e-10);
    }
}

#[cfg(feature = "plugin-host")]
#[test]
fn opensynth_remaps_the_zone_master_before_releasing_keys() {
    use oc_dsl::{
        ast::{MpeConfig, MpeMemberRange},
        authored::lowering::LowerError,
        error::PlaybackGap,
    };
    let doc=authored::parse(&format!("{SOURCE}@clip a\n  - x | preset: p\n    @0 A4 h ch=1\n    @1 A4 h ch=2\n@track t\n  clip: a [0 - 3]")).unwrap();
    let zone = MpeConfig {
        lower: Some(MpeMemberRange { first: 2, last: 2 }),
        ..Default::default()
    };
    // Bypass the adapter to demonstrate what this receiver does to a
    // member's still-held note at the first master release.
    let mut raw = doc.lower().unwrap();
    let late = |score: &Project| energy(&render(score)[120000..132000], 0);
    let dry = late(&raw);
    raw.properties.mpe = Some(zone);
    let reassigned = late(&raw);
    assert!(dry > 0.01 && reassigned < dry * 0.01, "{dry} {reassigned}");
    assert!(
        matches!(
            doc.lower_with_mpe(Some(zone)),
            Err(LowerError::NotYetPlayable {
                form: PlaybackGap::OverlappingKey,
                ..
            })
        ),
        "{dry} {reassigned}"
    );
}

#[test]
fn pitch_parameter_units_survive_static_patch_automation_and_reset() {
    let doc = authored::parse(
        r#"@preset p | source: builtin, plugin: "builtin.open_synth"
  params: {osc.b.semitones: 0.1st, osc.a.detune: 0.1st}
@clip a
  - x | preset: p
    @0 A4 w
@clip pitch | automation: clip(a).x.osc.b.semitones
  @0 0.3st curve=stairs
  @1 20ct
@clip detune | automation: clip(a).x.osc.a.detune
  @0 0.3st curve=stairs
  @1 20ct
@track t
  clip: a [0 - 4]
  clip: pitch [0 - 2]
  clip: detune [0 - 2]
"#,
    )
    .unwrap();
    let before = authored::serialize(&doc);
    let score = doc.lower().unwrap();
    assert_eq!(authored::serialize(&doc), before);
    let events = try_interpret(
        &score,
        &InterpretSettings {
            sample_rate: 48000,
            ..Default::default()
        },
    )
    .unwrap();
    for (key, min, span, base) in [
        ("osc.b.semitones", -24., 48., 0.1),
        ("osc.a.detune", 0., 100., 10.),
    ] {
        let preset = &score.presets[0].params;
        assert!(
            preset
                .iter()
                .any(|(name, v)| name == key && v.as_f64() == Some(base)),
            "{preset:?}"
        );
        for (beat, scale) in [3., 2., 1.].into_iter().enumerate() {
            let value = events
                .iter()
                .find_map(|e| match &e.event {
                    MidiMessage::PluginParam { name, value }
                        if name == key && e.time_samples == beat as u64 * 24000 =>
                    {
                        Some(*value)
                    }
                    _ => None,
                })
                .unwrap();
            assert!(
                (min + value * span - base * scale).abs() < 1e-10,
                "{key} {beat} {value}"
            );
        }
    }
}

#[test]
fn channel_controls_precede_attacks_and_keep_the_wire_channel() {
    let score = lower(
        "@clip a\n  - voice | preset: p, ch: 3\n    @0 cc1 96\n    @0 cc74 12 ch=16\n    @0 pressure 33\n    @0 A3 q\n@track row\n  clip: a [0 - 1]",
    );
    let events = try_interpret(&score, &InterpretSettings::default()).unwrap();
    let controls: Vec<_> = events
        .iter()
        .filter_map(|item| match item.event {
            MidiMessage::ControlChange {
                controller: cc @ (1 | 74),
                value,
                channel,
            } => Some((channel, cc, value)),
            MidiMessage::ChannelPressure { channel, pressure } => Some((channel, 0, pressure)),
            MidiMessage::NoteOn { channel, note, .. } => Some((channel, 255, note)),
            _ => None,
        })
        .collect();
    assert_eq!(
        controls,
        [(2, 1, 96), (15, 74, 12), (2, 0, 33), (2, 255, 57)]
    );
}

#[cfg(feature = "plugin-host")]
#[test]
fn synth_chased_controller_steps_match_explicit_audio_and_do_not_bleed_channels() {
    for (source, control, center) in [(9, "cc1", 0), (8, "pressure", 0), (28, "cc74", 64)] {
        let patch=SOURCE.replace("output.loudness_trim_db: 0",&format!("mod.1.source: {source}, mod.1.destination: 1, mod.1.amount: 1, output.loudness_trim_db: 0"));
        let play = |events: &str, placement: &str| {
            let doc=authored::parse(&format!("{patch}@clip a\n  - voice | preset: p, ch: 3\n    {events}\n@track row\n  clip: a {placement}")).unwrap();
            render(&doc.lower().unwrap())
        };
        let original = play(
            &format!("@0 {control} 127\n    @1 A3 h\n    @2 {control} {center}"),
            "[0 - 2], offset: 1q, x2",
        );
        let explicit = play(
            &format!(
                "@0 {control} 127\n    @0 A3 h\n    @1 {control} {center}\n    @2 {control} 127\n    @2 A3 h\n    @3 {control} {center}"
            ),
            "[0 - 4]",
        );
        assert!(
            original == explicit,
            "{control} entry or repeat differs from explicit writes"
        );
        // Resetting to the patch default on repeat must match a fresh
        // voice exactly. Coarse zero-crossing counts miss a detuned CC74.
        assert!(
            original[12000..36000] == original[108000..132000],
            "{control} detuned on repeat"
        );
        let other = play(&format!("@0 {control} 127 ch=4\n    @0 A3 h"), "[0 - 2]");
        let base = play("@0 A3 h", "[0 - 2]");
        assert!(other == base, "{control} changed a different channel");
        let hz = |data: &[f32], start: usize| {
            let span = &data[2 * start..2 * (start + 12000)];
            (2..span.len())
                .step_by(2)
                .filter(|&i| span[i - 2] <= 0.0 && span[i] > 0.0)
                .count() as i32
                * 4
        };
        for start in [6000, 54000] {
            assert!(
                (hz(&original, start) - 440).abs() <= 8,
                "{control} high {}",
                hz(&original, start)
            );
            assert!(
                (hz(&original, start + 24000) - 220).abs() <= 8,
                "{control} normal {}",
                hz(&original, start + 24000)
            );
        }
    }
}

#[cfg(feature = "plugin-host")]
#[test]
fn nested_and_crossing_same_key_notes_release_only_their_own_voice() {
    use oc_synth::synth::NativeVoiceEvent;
    for (first, second, release_order) in [("3q", "q", [2, 1]), ("h", "h", [1, 2])] {
        let score = lower(&format!(
            "@clip a\n  - x | preset: p\n    @0 A4 {first}\n    @1 A4 {second}\n    @3 E4 q\n@track row\n  clip: a [0 - 4]"
        ));
        let events = try_interpret(&score, &InterpretSettings::default()).unwrap();
        let releases: Vec<_> = events
            .iter()
            .filter_map(|e| match e.event {
                MidiMessage::NativeVoice(NativeVoiceEvent::Off { token }) => Some(token),
                _ => None,
            })
            .collect();
        assert_eq!(releases, release_order);
        assert!(
            events
                .iter()
                .any(|e| matches!(e.event, MidiMessage::NoteOn { note: 64, .. }))
        );
        let pcm = render(&score);
        // At 120 BPM the first release is at 1 s. A4 must still sound
        // well after the 5 ms release, before the unrelated E4 starts.
        assert!(energy(&pcm[120000..132000], 0) > 0.01);
        let slice = oc_engine::render_cache::RenderCache::new()
            .render_range(
                &score,
                std::path::Path::new("unused.sf2"),
                48000,
                &mut Default::default(),
                oc_engine::render_cache::RangeRenderRequest {
                    start_sample: 60000,
                    end_sample: 66000,
                    tracks: None,
                    stems: false,
                },
            )
            .unwrap();
        assert_eq!(slice.audio.len(), 12000);
        let max_error = slice
            .audio
            .iter()
            .zip(&pcm[120000..132000])
            .map(|(a, b)| (a - b).abs())
            .fold(0.0, f32::max);
        assert!(max_error < 1e-5, "max seek delta {max_error}");
    }
}

#[test]
fn a_later_overlap_keeps_the_earlier_same_key_retrigger_plain() {
    let score = lower(
        "@clip a\n  - x | preset: p\n    @0 A4 q\n    @1 A4 q\n    @2 A4 h\n    @3 A4 q\n@track row\n  clip: a [0 - 4]",
    );
    let events = try_interpret(&score, &InterpretSettings::default()).unwrap();
    let plain: Vec<_> = events
        .iter()
        .filter(|e| matches!(e.event, MidiMessage::NoteOn { note: 69, .. }))
        .map(|e| e.time_samples)
        .collect();
    assert_eq!(
        plain,
        [0, u64::from(InterpretSettings::default().sample_rate) / 2]
    );
}
