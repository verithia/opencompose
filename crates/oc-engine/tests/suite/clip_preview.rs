use oc_dsl::authored::{
    parse,
    preview::{Node, PreviewError},
};
use oc_engine::{
    clip_preview::{Error, MAX_FRAMES, Window, check_devices, prepare, render},
    render_cache::RenderCache,
    render_cancel::CancelToken,
};
use std::path::Path;

const SYNTH: &str = r#"@project
  tempo: 120
@preset p | source: builtin, plugin: "builtin.open_synth"
  params: {osc.a.waveform: 0, osc.a.unison: 1, osc.a.detune: 0, osc.a.level: 1, osc.b.level: 0, osc.c.level: 0, amp.attack: 0.005s, amp.sustain: 1, amp.release: 0.005s, filter.cutoff: 6000Hz, output.loudness_trim_db: 0}
"#;
const RATE: u32 = 48000;
const QUARTER: usize = RATE as usize / 2;

fn window() -> Window<'static> {
    Window {
        start_sample: 0,
        frames: QUARTER,
        sample_rate: RATE,
        resource_root: None,
        cancel: None,
    }
}

fn energy(pcm: &[f32]) -> f64 {
    pcm.iter().map(|x| f64::from(*x).powi(2)).sum()
}

#[test]
fn a_later_shared_placement_keeps_repeats_and_absolute_time() {
    let source = format!(
        "{SYNTH}@clip riff
  - x | preset: p
    @0 C4 q
@track first
  clip: riff [0 - 1]
  clip: riff [1 - 2]
@track second
  clip: riff [1 - 2], x2"
    );
    let doc = parse(&source).unwrap();
    let original = doc.clone();
    let wanted = &doc.tracks[1];
    let actual = render(
        &doc,
        &[],
        &[wanted.placements[0].id],
        Window {
            frames: 3 * QUARTER,
            ..window()
        },
    )
    .unwrap()
    .unwrap();
    assert_eq!(doc, original);
    assert_eq!(
        doc.schedule()
            .unwrap()
            .instances
            .values()
            .map(|instance| instance.events.len())
            .sum::<usize>(),
        4
    );
    assert_eq!(energy(&actual.audio[..2 * QUARTER]), 0.0);
    assert!(energy(&actual.audio[2 * QUARTER..4 * QUARTER]) > 0.01);
    assert!(energy(&actual.audio[4 * QUARTER..]) > 0.01);

    let reference = parse(&source.replace("  clip: riff [0 - 1]\n  clip: riff [1 - 2]\n", ""))
        .unwrap()
        .lower()
        .unwrap();
    let expected = RenderCache::new()
        .render_full(&reference, Path::new(""), RATE, &mut Default::default())
        .unwrap();
    assert_eq!(actual.audio.len(), 6 * QUARTER);
    assert!(expected.len() >= actual.audio.len());
    assert_eq!(
        actual
            .audio
            .iter()
            .zip(&expected)
            .position(|(a, b)| a.to_bits() != b.to_bits()),
        None
    );
    let slice = render(
        &doc,
        &[wanted.id],
        &[],
        Window {
            start_sample: QUARTER as u64 + 600,
            ..window()
        },
    )
    .unwrap()
    .unwrap();
    assert!(slice.audio == actual.audio[2 * QUARTER + 1200..4 * QUARTER + 1200]);
}

fn sample_root() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    let mut file = hound::WavWriter::create(
        dir.path().join("take.wav"),
        hound::WavSpec {
            sample_rate: RATE,
            channels: 1,
            bits_per_sample: 16,
            sample_format: hound::SampleFormat::Int,
        },
    )
    .unwrap();
    for i in 0..QUARTER {
        file.write_sample(if i % 48 < 24 { 4096_i16 } else { -4096_i16 })
            .unwrap();
    }
    file.finalize().unwrap();
    dir
}

#[test]
fn a_kit_auditions_its_own_relative_pad_on_track_and_placement() {
    let dir = sample_root();
    let doc = parse(
        r#"@project
  tempo: 120
@kit sounds
  pad kick | note: C2, one_shot: true
  layer kick | low: 1, high: 127, sample: "take.wav"
@clip beat
  - hits | preset: sounds, ch: 10
    @0 kick 16th v=116

@track drums
  clip: beat [0 - 1]
"#,
    )
    .unwrap();
    let row = &doc.tracks[0];
    assert!(matches!(
        prepare(&doc, &[row.id], &[], None, None),
        Err(Error::ResourceRoot)
    ));
    let rooted = || Window {
        resource_root: Some(dir.path()),
        ..window()
    };
    let track = render(&doc, &[row.id], &[], rooted()).unwrap().unwrap();
    let placement = render(&doc, &[], &[row.placements[0].id], rooted())
        .unwrap()
        .unwrap();
    assert!(energy(&track.audio) > 0.1);
    assert_eq!(track.audio, placement.audio);
}

#[test]
fn sample_selection_preserves_the_active_bus_envelope_and_omits_other_audio() {
    let dir = sample_root();
    let doc = parse(
        r#"@project
  tempo: 120
@bus aux
@clip hit | sample: "take.wav", routes: [aux]
@clip level | automation: bus(aux).vol
  @0 50% curve=stairs
  @1 100%
  @2 100%
@clip other | sample: "unselected.wav"

@track audio
  clip: hit [0 - 1]
  clip: hit [1 - 2], x2
@track unwanted
  clip: other [0 - 3]
@track envelope
  clip: level [1 - 3]"#,
    )
    .unwrap();
    let selected = doc.tracks[0].placements[1].id;
    assert!(matches!(
        render(&doc, &[], &[selected], window()),
        Err(Error::ResourceRoot)
    ));
    let automation_only = render(&doc, &[doc.tracks[2].id], &[], window())
        .unwrap()
        .unwrap();
    assert!(automation_only.plan.roots.is_empty());
    assert_eq!(energy(&automation_only.audio), 0.0);
    let preview = render(
        &doc,
        &[],
        &[selected],
        Window {
            frames: QUARTER * 3,
            resource_root: Some(dir.path()),
            ..window()
        },
    )
    .unwrap()
    .unwrap();
    assert_eq!(energy(&preview.audio[..QUARTER * 2]), 0.0);
    let quiet = energy(&preview.audio[QUARTER * 2 + 1000..QUARTER * 4 - 1000]);
    let loud = energy(&preview.audio[QUARTER * 4 + 1000..QUARTER * 6 - 1000]);
    assert!(
        loud > 0.01 && (quiet / loud - 0.25).abs() < 0.0001,
        "{quiet} {loud}"
    );
}

#[test]
fn key_only_clip_drives_the_exact_detector_without_dry_or_sibling_leakage() {
    let play = |note: &str, amount: &str| {
        let doc = parse(&format!("{SYNTH}@bus sum
  effects:
    - duck | compression: threshold=-40dB, ratio=10:1, attack=0.1ms, release=100ms, knee=0dB, makeup=0dB, mix=100%
@clip lead
  - x | preset: p, routes: [sum]
    @0 {note} q
@clip key
  - kick | preset: p, routes: [master, bus(sum).fx(duck).sidechain1: {amount}]
    @0 D3 q
  - extra | preset: p
    @0 G4 q
@track selected
  clip: lead [0 - 1]
@track control
  clip: key [0 - 1]")).unwrap();
        let preview = render(&doc, &[doc.tracks[0].id], &[], window())
            .unwrap()
            .unwrap();
        let key = Node::Placement(doc.tracks[1].placements[0].id);
        let role = preview
            .plan
            .nodes
            .iter()
            .find(|n| n.node == key)
            .unwrap()
            .role;
        assert!(role.key && !role.main);
        energy(&preview.audio)
    };
    assert_eq!(play("rest", "100%"), 0.0);
    let dry = play("A4", "0%");
    let ducked = play("A4", "100%");
    assert!(
        dry > 0.01 && ducked > 0.0 && ducked < dry * 0.5,
        "{dry} {ducked}"
    );
}

#[test]
fn incompatible_bus_input_sets_refuse_before_loading_media() {
    let doc = parse(
        r#"@bus glue
  effects:
    - compression: ratio=4:1
@bus keys | routes: [master, glue.fx1.sidechain1]
@clip lead | sample: "a.wav", routes: [glue]

@clip selected | sample: "b.wav", routes: [keys]

@clip extra | sample: "c.wav", routes: [keys]

@track row
  clip: lead [0 - 1]
  clip: selected [0 - 1]
  clip: extra [0 - 1]"#,
    )
    .unwrap();
    let uses = &doc.tracks[0].placements;
    assert!(
        matches!(render(&doc, &[], &[uses[0].id, uses[1].id], window()),
            Err(Error::SplitBus(id)) if id == doc.buses[1].id)
    );
}

#[test]
fn shared_sample_preview_matches_independent_key_without_dry_leakage() {
    let dir = sample_root();
    let source = r#"@project
  tempo: 120
@bus glue
  effects:
    - compression: ratio=4:1, threshold=-36dB
@clip hit | sample: "take.wav", routes: [master, glue.fx1.sidechain1]
@clip lead | sample: "take.wav", routes: [glue]
@track row
  clip: lead [0 - 1], x2
  clip: hit [0 - 1]
  clip: hit [1 - 2]"#;
    let audition = |text: &str| {
        let doc = parse(text).unwrap();
        let uses = &doc.tracks[0].placements;
        render(
            &doc,
            &[],
            &[uses[0].id, uses[1].id],
            Window {
                resource_root: Some(dir.path()),
                frames: 2 * QUARTER,
                ..window()
            },
        )
        .unwrap()
        .unwrap()
        .audio
    };
    let independent = source
        .replace(
            "@track row",
            "@clip key | sample: \"take.wav\", routes: [glue.fx1.sidechain1]\n@track row",
        )
        .replace("clip: hit [1 - 2]", "clip: key [1 - 2]");
    let actual = audition(source);
    assert!(actual == audition(&independent));
    let (first, second) = actual.split_at(2 * QUARTER);
    assert!(energy(first) > energy(second) && energy(second) > 0.0);
    let unkeyed = audition(source.replace("  clip: hit [1 - 2]", "").trim());
    assert!(energy(second) < energy(&unkeyed[2 * QUARTER..]));
}

#[test]
fn clear_silence_cancel_and_invalid_requests_never_return_an_ordinary_mix() {
    let doc = parse(
        r#"@clip live | sample: "unrelated.wav"

@clip off | sample: "muted.wav"

@clip disconnected | sample: "absent.wav", routes: []

@track row
  clip: live [0 - 1]
  clip: off [0 - 1], mute
  clip: disconnected [0 - 1]"#,
    )
    .unwrap();
    assert!(render(&doc, &[], &[], window()).unwrap().is_none());
    assert!(prepare(&doc, &[], &[], None, None).unwrap().is_none());
    let uses = &doc.tracks[0].placements;
    assert!(matches!(
        prepare(&doc, &[], &[uses[0].id], Some(Path::new("relative")), None),
        Err(Error::ResourceRoot)
    ));
    for p in &uses[1..] {
        let silent = prepare(&doc, &[], &[p.id], None, None).unwrap().unwrap();
        assert!(silent.plan.placements.contains(&p.id));
        assert!(silent.score.is_none());
        let preview = render(&doc, &[], &[p.id], window()).unwrap().unwrap();
        assert_eq!(preview.audio.len(), QUARTER * 2);
        assert_eq!(energy(&preview.audio), 0.0);
    }
    let token = CancelToken::new();
    token.cancel();
    let selected = [uses[0].id];
    assert!(matches!(
        render(
            &doc,
            &[],
            &selected,
            Window {
                cancel: Some(token),
                ..window()
            }
        ),
        Err(Error::Cancelled)
    ));
    for bad in [
        Window {
            frames: 0,
            ..window()
        },
        Window {
            frames: MAX_FRAMES + 1,
            ..window()
        },
        Window {
            start_sample: u64::MAX,
            ..window()
        },
        Window {
            sample_rate: 0,
            ..window()
        },
    ] {
        assert!(matches!(
            render(&doc, &[], &selected, bad),
            Err(Error::Window)
        ));
    }
    assert!(matches!(
        render(&doc, &[], &[oc_dsl::authored::PlacementId(99999)], window()),
        Err(Error::Selection(PreviewError::Placement(_)))
    ));
}

#[test]
fn unsupported_sample_transform_fails_instead_of_using_a_different_mix() {
    let doc = parse(
        r#"@clip original | sample: "take.wav"

@clip follow | sample: "take.wav", tempo_follow: true

@track row
  clip: original [0 - 1]
  clip: follow [0 - 1]"#,
    )
    .unwrap();
    let id = doc.tracks[0].placements[1].id;
    assert!(matches!(
        render(&doc, &[], &[id], window()),
        Err(Error::Lower(_))
    ));
}

#[test]
fn external_patch_parameters_are_refused_only_for_retained_sources() {
    let root = tempfile::tempdir().unwrap();
    for key in oc_synth::synth::PROJECT_ASSET_KEYS {
        let doc = parse(&format!(
            r#"{SYNTH}@preset external | source: builtin, plugin: "builtin.open_synth"
  params: {{{key}: "absent.bin"}}
@clip tone
  - x | preset: p
    @0 C4 q

@clip dependent
  - y | preset: external
    @0 E4 q

@track clean
  clip: tone [0 - 1]
@track other
  clip: dependent [0 - 1]"#
        ))
        .unwrap();
        for resource_root in [None, Some(root.path())] {
            let selected = [doc.tracks[1].id];
            assert!(
                matches!(
                    prepare(&doc, &selected, &[], resource_root, None),
                    Err(Error::Device)
                ),
                "accepted an external patch parameter: {key}"
            );
        }
        let accepted = prepare(&doc, &[doc.tracks[0].id], &[], None, None)
            .unwrap()
            .unwrap();
        let mut score = accepted.score.unwrap();
        assert_eq!(score.presets.len(), 1);
        check_devices(&score).unwrap();
        score.tracks[0].engine_params = Some(vec![(
            key.into(),
            oc_dsl::ast::ParamValue::String("override.bin".into()),
        )]);
        assert!(matches!(check_devices(&score), Err(Error::Device)));
    }
}

#[test]
fn external_insert_assets_and_hosted_effects_do_not_reach_a_worker() {
    use oc_dsl::ast::{Effect, EffectType, ParamValue};
    let doc = parse(&format!(
        "{SYNTH}@clip lead\n  - x | preset: p\n    @0 C4 q\n@track row\n  clip: lead [0 - 1]"
    ))
    .unwrap();
    let mut score = doc.lower().unwrap();
    score.tracks[0].effects.push(Effect {
        label: None,
        effect_type: EffectType::TransferShaper,
        params: vec![(
            "curve".into(),
            ParamValue::String(r#"{"version":1,"domain":"odd","samples":[0,1]}"#.into()),
        )],
        bypass: false,
        sidechain_source: None,
    });
    check_devices(&score).unwrap();
    score.tracks[0].effects[0].params =
        vec![("curve_file".into(), ParamValue::String("curve.json".into()))];
    assert!(matches!(check_devices(&score), Err(Error::Device)));
    score.tracks[0].effects[0].params.clear();
    score.tracks[0].effects[0].effect_type = EffectType::Plugin("external".into());
    assert!(matches!(check_devices(&score), Err(Error::Device)));
}

#[test]
fn preview_prunes_an_unrelated_instrument_inside_a_detector_clip() {
    let doc = parse(&format!(
        r#"{SYNTH}@preset external | source: builtin, plugin: "builtin.open_synth"
  params: {{wavetable.file: "absent.wav"}}
@bus sum
  effects:
    - duck | compression: ratio=4:1
@clip lead
  - x | preset: p, routes: [sum]
    @0 A4 q

@clip key
  - kick | preset: p, routes: [master, bus(sum).fx(duck).sidechain1]
    @0 D3 q
  - extra | preset: external
    @0 G4 q

@track selected
  clip: lead [0 - 1]
@track control
  clip: key [0 - 1]"#
    ))
    .unwrap();
    let original = doc.clone();
    let score = prepare(&doc, &[doc.tracks[0].id], &[], None, None)
        .unwrap()
        .unwrap()
        .score
        .unwrap();
    assert_eq!(score.presets.len(), 2);
    assert!(
        score
            .tracks
            .iter()
            .any(|t| t.name.starts_with("clip.key.kick@"))
    );
    assert!(
        !score
            .tracks
            .iter()
            .any(|t| t.name.starts_with("clip.key.extra@"))
    );
    assert!(matches!(
        prepare(&doc, &[doc.tracks[1].id], &[], None, None),
        Err(Error::Device)
    ));
    assert_eq!(doc, original);
}

#[test]
fn preview_prunes_unused_bus_assets_and_preserves_the_selected_envelope() {
    let doc = parse(&format!(
        r#"{SYNTH}@bus clean
@bus other
  effects:
    - transfer_shaper: curve_file="absent.json"
@clip level | automation: bus(clean).vol
  @0 50% curve=stairs
  @1 100%
@clip lead
  - x | preset: p, routes: [clean]
    @0 A4 q

@clip sibling
  - x | preset: p, routes: [other]
    @0 G4 q

@track selected
  clip: lead [0 - 1]
@track excluded
  clip: sibling [0 - 1]
@track automation
  clip: level [0 - 1]"#
    ))
    .unwrap();
    let score = prepare(&doc, &[doc.tracks[0].id], &[], None, None)
        .unwrap()
        .unwrap()
        .score
        .unwrap();
    let clean = score.buses.iter().find(|b| b.name == "clean").unwrap();
    assert!(!clean.gain_automation.is_empty());
    assert!(oc_dsl::media::declarations(&score).is_empty());
    assert!(matches!(
        prepare(&doc, &[doc.tracks[1].id], &[], None, None),
        Err(Error::Device)
    ));
}

#[test]
fn preview_keeps_the_original_effect_reset_through_the_release() {
    let doc = parse(&format!(
        r#"{SYNTH}@bus clean
  effects:
    - amp | gain: factor=1
@clip fade | automation: bus(clean).fx(amp).factor
  @0 0.2
  @1 0.5
@clip other
  - x | preset: p
    @0 G4 q
@clip lead
  - x | preset: p, routes: [clean]
    @0 A4 q

@track selected
  clip: lead [0 - 1]
@track automation
  clip: fade [0 - 1]
@track excluded
  clip: other [2 - 3], x2
  clip: other [8 - 9], mute
@track off | mute
  clip: other [10 - 11]"#
    ))
    .unwrap();
    let full = doc.lower().unwrap();
    let expected = &full
        .buses
        .iter()
        .find(|b| b.name == "clean")
        .unwrap()
        .automation;
    assert_eq!(expected.len(), 2);
    let score = prepare(&doc, &[doc.tracks[0].id], &[], None, None)
        .unwrap()
        .unwrap()
        .score
        .unwrap();
    assert_eq!(score.tracks.len(), 1);
    let actual = &score
        .buses
        .iter()
        .find(|b| b.name == "clean")
        .unwrap()
        .automation;
    assert_eq!(actual, expected);
}

#[test]
fn preview_checks_dormant_receivers_against_the_original_routes() {
    let doc = parse(&format!(
        r#"{SYNTH}@bus spare
@clip other
  - x | preset: p
    @0 G4 q
@clip unplaced | automation: bus(spare).to(master)
  @0 50%
  @1 80%
@clip fade | automation: clip(other).x.mix.vol
  @0 20%
  @1 70%
@clip lead
  - y | preset: p
    @0 A4 q

@track selected
  clip: lead [0 - 1]
@track excluded
  clip: other [0 - 1]
@track automation
  clip: fade [0 - 1]"#
    ))
    .unwrap();
    let score = prepare(&doc, &[doc.tracks[0].id], &[], None, None)
        .unwrap()
        .unwrap()
        .score
        .unwrap();
    assert_eq!(score.tracks.len(), 1);
    assert!(score.tracks[0].name.starts_with("clip.lead.y@"));
    assert!(score.tracks[0].gain_automation.is_empty());
}

#[test]
fn preview_omits_unsupported_disconnected_bus_inserts_and_lanes() {
    for (bus, lane) in [
        (
            r##"@bus other
  effects:
    - plugin("hosted"): "Gain"#7=0.5"##,
            "bus(other).vol",
        ),
        ("@bus other", "bus(other).pan"),
        (
            "@bus other\n  effects:\n    - amp | gain: factor=1",
            "bus(other).fx(amp).factor",
        ),
    ] {
        let points = if lane.ends_with(".vol") {
            "@0 50%\n  @1 100%"
        } else {
            "@0 0\n  @1 1"
        };
        let doc = parse(&format!(
            "{SYNTH}{bus}
@bus clean
  effects:
    - amp | gain: factor=1
@clip fade | automation: bus(clean).fx(amp).factor
  @0 0.25
  @1 0.5
@clip remote | automation: {lane}
  {points}
@clip lead
  - x | preset: p, routes: [clean]
    @0 A4 q
@clip other_voice
  - x | preset: p, routes: [other]
    @0 D4 q
@track selected
  clip: lead [0 - 1]
@track excluded
  clip: other_voice [0 - 1]
@track automation
  clip: fade [0 - 1]
  clip: remote [2 - 3], x2"
        ))
        .unwrap();
        let original = doc.clone();
        let score = prepare(&doc, &[doc.tracks[0].id], &[], None, None)
            .unwrap()
            .unwrap()
            .score
            .unwrap();
        let active = score.buses.iter().find(|b| b.name == "clean").unwrap();
        // The last omitted writer still extends the original reset interval.
        assert_eq!(active.automation.len(), 2);
        let omitted = score.buses.iter().find(|b| b.name == "other").unwrap();
        assert!(omitted.mute && omitted.effects.is_empty());
        assert!(omitted.automation.is_empty() && omitted.gain_automation.is_empty());
        let selected = prepare(&doc, &[doc.tracks[1].id], &[], None, None);
        if lane.ends_with(".factor") {
            let score = selected.unwrap().unwrap().score.unwrap();
            let other = score.buses.iter().find(|b| b.name == "other").unwrap();
            assert_eq!(other.effects.len(), 1);
            assert!(!other.automation.is_empty());
        } else {
            assert!(matches!(selected, Err(Error::Lower(_))), "{lane}");
        }
        assert_eq!(doc, original);
    }
}

#[test]
fn preview_rejects_invalid_targets_even_on_an_excluded_bus() {
    let doc = parse(&format!(
        r#"{SYNTH}@bus other
@clip lead
  - x | preset: p
    @0 A4 q

@clip invalid | automation: bus(other).fx1.factor
  @0 0.5
  @1 1

@track selected
  clip: lead [0 - 1]
@track automation
  clip: invalid [0 - 1]"#
    ))
    .unwrap();
    assert!(matches!(
        prepare(&doc, &[doc.tracks[0].id], &[], None, None),
        Err(Error::Selection(PreviewError::Invalid))
    ));
}

#[test]
fn preview_lowering_requires_positive_placement_membership_even_on_implicit_master() {
    use oc_dsl::authored::lowering::ResolvedPreview;
    let doc = parse(&format!(
        r#"{SYNTH}@clip shared
  - lead | preset: p
    @0 A4 q
@clip omitted | sample: "unused.wav"

@clip off | sample: "muted.wav"

@track row
  clip: shared [0 - 1]
  clip: shared [1 - 2]
  clip: omitted [0 - 1]
  clip: off [0 - 1], mute"#
    ))
    .unwrap();
    let uses = &doc.tracks[0].placements;
    assert!(ResolvedPreview::resolve(&doc, &[], &[]).unwrap().is_none());
    let silent = ResolvedPreview::resolve(&doc, &[], &[uses[3].id])
        .unwrap()
        .unwrap();
    assert!(silent.lower().unwrap().1.is_none());

    let only_second = ResolvedPreview::resolve(&doc, &[], &[uses[1].id])
        .unwrap()
        .unwrap();
    let (plan, score) = only_second.lower().unwrap();
    assert_eq!(plan.roots.into_iter().collect::<Vec<_>>(), [uses[1].id]);
    let score = score.unwrap();
    assert_eq!(score.tracks.len(), 1);
    assert_eq!(
        score.tracks[0].name,
        oc_dsl::authored::lowering::performance_key("shared", "lead", uses[1].id)
    );
    assert_eq!(score.tracks[0].phrases[0].events.len(), 1);
    assert!(oc_dsl::media::declarations(&score).is_empty());
}

#[test]
fn preview_omits_unrelated_controls_without_changing_pcm_or_the_document() {
    let source = format!(
        r#"{SYNTH}@bus unrelated
@clip melody
  - lead | preset: p
    @0 A4 q

@clip other
  - bass | preset: p, routes: [unrelated]
    @0 C3 q

@track wanted
  clip: melody [0 - 1]
@track omitted
  clip: other [0 - 1]
"#
    );
    let reference = parse(&source).unwrap();
    let expected = render(&reference, &[reference.tracks[0].id], &[], window())
        .unwrap()
        .unwrap();
    assert!(energy(&expected.audio) > 0.01);
    let project = parse(&format!(
        "{source}@control_source envelope | from: clip(melody).lead.out(main)
@control_link volume | from: envelope
  -> target: bus(unrelated).vol, formula: linear"
    ))
    .unwrap();
    let original = project.clone();
    let actual = render(&project, &[project.tracks[0].id], &[], window())
        .unwrap()
        .unwrap();
    assert!(actual.audio == expected.audio);
    assert_eq!(project, original);
    assert!(project.lower().is_err());
    assert!(project.lower_with_contributions().is_err());
}

#[test]
fn preview_refuses_controls_on_selected_master_detector_and_shared_preset_receivers() {
    let source = format!(
        r#"{SYNTH}@bus sum
  effects:
    - duck | compression: ratio=4:1
@clip melody
  - lead | preset: p, routes: [sum]
    @0 A4 q

@clip key
  - kick | preset: p, routes: [bus(sum).fx(duck).sidechain1]
    @0 D3 q

@clip unused
  - bass | preset: p
    @0 C3 q

@track selected
  clip: melody [0 - 1]
@track detector
  clip: key [0 - 1]
@track other
  clip: unused [0 - 1]
"#
    );
    let reference = parse(&source).unwrap();
    assert!(prepare(&reference, &[reference.tracks[0].id], &[], None, None).is_ok());
    for target in [
        "clip(melody).lead.mix.vol",
        "bus(sum).vol",
        "master.vol",
        "clip(key).kick.mix.vol",
        "preset(p).filter.cutoff",
    ] {
        let project = parse(&format!(
            "{source}@control_link volume | from: cc(74)
  -> target: {target}, formula: linear"
        ))
        .unwrap();
        assert!(
            matches!(
                prepare(&project, &[project.tracks[0].id], &[], None, None),
                Err(Error::Selection(PreviewError::Control))
            ),
            "{target}"
        );
    }
    let unknown = parse(&format!(
        "{source}@control_link volume | from: cc(74)
  -> target: bus(missing).vol, formula: linear"
    ))
    .unwrap();
    assert!(matches!(
        prepare(&unknown, &[unknown.tracks[0].id], &[], None, None),
        Err(Error::Selection(PreviewError::Invalid))
    ));
}

#[test]
fn preview_refuses_a_preset_control_without_a_resolved_receiver() {
    let project = parse(&format!(
        r#"{SYNTH}@preset dormant | source: builtin, plugin: "builtin.open_synth"
@clip melody
  - lead | preset: p
    @0 A4 q

@track row
  clip: melody [0 - 1]
@control_link volume | from: cc(74)
  -> target: preset(dormant).filter.cutoff, formula: linear"#
    ))
    .unwrap();
    assert!(matches!(
        prepare(&project, &[project.tracks[0].id], &[], None, None),
        Err(Error::Selection(PreviewError::Control))
    ));
}
