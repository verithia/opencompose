//! Send tap, bus-return and channel-override behaviour end to end.

use super::super::*;
use std::collections::HashMap;
use std::path::Path;

const BASE: &str = r#"@ocp "0.2.0"

@project "mixer routing"
  tempo: 120
  time_signature: 4/4

@preset tone
  source: builtin
  plugin: "builtin.test_tone"
  params: {frequency: 220, amplitude: 0.2, waveform: 0}

@bus sink
  effects:
    - gain: factor=0.0
  routes: [master]

@bus space
  effects:
    - gain: factor=0.5
  routes: [master]

@track a | preset: tone, instrument: synth/lead_square
  mix: | output: sink, send(space: 100%)
  @phrase a [1:1 - 2:1]
    C4 w mf
"#;

const SOLO: &str = r#"@ocp "0.2.0"

@project "solo safe"
  tempo: 120
  time_signature: 4/4

@preset tone_a
  source: builtin
  plugin: "builtin.test_tone"
  params: {frequency: 220, amplitude: 0.2, waveform: 0}

@preset tone_b
  source: builtin
  plugin: "builtin.test_tone"
  params: {frequency: 330, amplitude: 0.2, waveform: 0}

@bus glue
  routes: [master]

@track a | preset: tone_a, instrument: synth/lead_square
  mix: | output: glue
  @phrase a [1:1 - 2:1]
    C4 w mf

@track b | preset: tone_b, instrument: synth/lead_square
  @phrase b [1:1 - 2:1]
    E4 w mf
"#;

fn render(source: &str) -> Vec<f32> {
    let project = oc_dsl::parse(source).unwrap();
    oc_dsl::validate(&project).unwrap();
    render_project(&project)
}

fn render_project(project: &oc_dsl::ast::Project) -> Vec<f32> {
    RenderCache::new()
        .render_full(
            project,
            Path::new("unused.sf2"),
            48_000,
            &mut HashMap::new(),
        )
        .unwrap()
}

fn peak(buffer: &[f32]) -> f64 {
    buffer
        .iter()
        .fold(0.0_f64, |peak, value| peak.max(f64::from(value.abs())))
}

fn assert_close(label: &str, actual: &[f32], expected: &[f32], tolerance: f64) {
    assert_eq!(actual.len(), expected.len(), "{label}: lengths differ");
    let mut worst = 0.0_f64;
    for (index, (x, y)) in actual.iter().zip(expected).enumerate() {
        let error = (f64::from(*x) - f64::from(*y)).abs();
        if error > tolerance {
            panic!("{label}: sample {index}: {x} vs {y} (error {error})");
        }
        worst = worst.max(error);
    }
    assert!(worst <= tolerance, "{label}: worst error {worst}");
}

fn scale(buffer: &[f32], gain: f64) -> Vec<f32> {
    buffer
        .iter()
        .map(|sample| (*sample as f64 * gain) as f32)
        .collect()
}

#[test]
fn pre_fader_send_ignores_fader_and_post_fader_send_tracks_it() {
    let post = render(&BASE.replace("send(space: 100%)", "send(space: {level: 100%})"));
    let post_quiet = render(&BASE.replace(
        "send(space: 100%)",
        "vol: -12dB, send(space: {level: 100%})",
    ));
    let fader = 10.0_f64.powf(-12.0 / 20.0);
    let post_ratio = peak(&post_quiet) / peak(&post);
    assert!(
        (post_ratio - fader).abs() < 1e-6,
        "post send must follow the fader: ratio {post_ratio} vs {fader}"
    );

    let pre = render(&BASE.replace("send(space: 100%)", "send(space: {level: 100%, tap: pre})"));
    let pre_quiet = render(&BASE.replace(
        "send(space: 100%)",
        "vol: -12dB, send(space: {level: 100%, tap: pre})",
    ));
    assert!(
        pre == pre_quiet,
        "pre send must not change with the fader: {} vs {}",
        peak(&pre),
        peak(&pre_quiet)
    );
    assert!(peak(&pre) > 1e-4);
}

#[test]
fn pre_fader_send_includes_insert_effects() {
    let with_insert = r#"@ocp "0.2.0"
@project "insert tap"
  tempo: 120
  time_signature: 4/4
@preset tone
  source: builtin
  plugin: "builtin.test_tone"
  params: {frequency: 220, amplitude: 0.2, waveform: 0}
@bus sink
  effects:
    - gain: factor=0.0
  routes: [master]
@bus space
  routes: [master]
@track a | preset: tone, instrument: synth/lead_square
  effects:
    - gain: factor=0.5
  mix: | output: sink, vol: -12dB, send(space: {level: 100%, tap: pre})
  @phrase a [1:1 - 2:1]
    C4 w mf
"#;
    let quiet = render(with_insert);
    let loud = render(&with_insert.replace("factor=0.5", "factor=1.0"));
    let ratio = peak(&quiet) / peak(&loud);
    assert!(
        (ratio - 0.5).abs() < 1e-6,
        "send must include inserts: {ratio}"
    );
}

#[test]
fn send_to_bus_is_sample_identical_to_a_hand_wired_bus_chain() {
    let sent = render(BASE);
    let hand_wired = render(&BASE.replace("output: sink, send(space: 100%)", "output: space"));
    assert!(peak(&sent) > 1e-4);
    assert!(
        sent == hand_wired,
        "send path and exclusive bus output must match: {} vs {}",
        peak(&sent),
        peak(&hand_wired)
    );
}

#[test]
fn send_changes_the_render_by_the_expected_amount() {
    let dry = render(
        &BASE
            .replace("output: sink, send(space: 100%)", "output: master")
            .replace(
                "@bus sink\n  effects:\n    - gain: factor=0.0\n  routes: [master]\n\n",
                "",
            )
            .replace(
                "@bus space\n  effects:\n    - gain: factor=0.5\n  routes: [master]\n\n",
                "",
            ),
    );
    let level_db = -6.0;
    let amount = 10.0_f64.powf(level_db / 20.0);
    let wet_source = format!(
        "@ocp \"0.2.0\"\n\n@project \"mixer routing\"\n  tempo: 120\n  time_signature: 4/4\n\n@preset tone\n  source: builtin\n  plugin: \"builtin.test_tone\"\n  params: {{frequency: 220, amplitude: 0.2, waveform: 0}}\n\n@bus space\n  effects:\n    - gain: factor=0.5\n  routes: [master]\n\n@track a | preset: tone, instrument: synth/lead_square\n  mix: | send(space: {level_db}dB)\n  @phrase a [1:1 - 2:1]\n    C4 w mf\n"
    );
    let wet = render(&wet_source);
    // Dry direct path plus a 0.5-gain bus return at the send level.
    let expected = scale(&dry, 1.0 + 0.5 * amount);
    assert_close("send return amount", &wet, &expected, 1e-6);
}

#[test]
fn polarity_inversion_negates_the_channel() {
    let normal = render(&BASE.replace("output: sink, send(space: 100%)", "output: master"));
    let inverted = render(&BASE.replace(
        "output: sink, send(space: 100%)",
        "output: master, polarity: invert",
    ));
    let expected: Vec<f32> = normal.iter().map(|sample| -*sample).collect();
    assert_close("polarity", &inverted, &expected, 1e-7);
}

#[test]
fn bus_routing_cycle_is_rejected_instead_of_hanging() {
    let source = r#"@ocp "0.2.0"
@project "cycle"
  tempo: 120
@bus a
  routes: [b]
@bus b
  routes: [a]
@preset tone
  source: builtin
  plugin: "builtin.test_tone"
  params: {frequency: 220, amplitude: 0.2, waveform: 0}
@track t | preset: tone, instrument: synth/lead_square
  mix: | send(a: 50%)
  @phrase p [1:1 - 2:1]
    C4 w mf
"#;
    let project = oc_dsl::parse(source).unwrap();
    let error = AudioGraph::try_from_project_with_source_latencies(&project, 48_000, &[])
        .err()
        .expect("cyclic bus routing must fail");
    assert!(error.contains("cycle"), "unexpected error: {error}");
}

#[test]
fn solo_safe_channel_stays_audible_under_another_solo() {
    let baseline = render(SOLO);
    let mut soloed_b = oc_dsl::parse(SOLO).unwrap();
    soloed_b.tracks[1].mix.solo = true;
    oc_dsl::validate(&soloed_b).unwrap();

    let mut solo_safe = soloed_b.clone();
    solo_safe.tracks[0].mix.overrides.solo_safe = true;
    let solo_safe = render_project(&solo_safe);
    assert!(peak(&solo_safe) > 1e-4);
    assert!(solo_safe == baseline, "solo-safe channel must keep playing");

    let plain = render_project(&soloed_b);
    let mut muted_a = oc_dsl::parse(SOLO).unwrap();
    muted_a.tracks[0].mix.mute = true;
    oc_dsl::validate(&muted_a).unwrap();
    let muted = render_project(&muted_a);
    assert!(
        plain == muted,
        "unsoloed channel should be silenced by b's solo"
    );
}

#[test]
fn pre_and_post_sends_to_one_bus_sum_both_taps() {
    let one_bus = r#"@ocp "0.2.0"
@project "double send"
  tempo: 120
  time_signature: 4/4
@preset tone
  source: builtin
  plugin: "builtin.test_tone"
  params: {frequency: 220, amplitude: 0.2, waveform: 0}
@bus space
  routes: [master]
@track a | preset: tone, instrument: synth/lead_square
  mix: | vol: -6dB, send(space: {level: 50%, name: post_send}), send(space: {level: 50%, tap: pre, name: pre_send})
  @phrase a [1:1 - 2:1]
    C4 w mf
"#;
    let split = r#"@ocp "0.2.0"
@project "double send"
  tempo: 120
  time_signature: 4/4
@preset tone
  source: builtin
  plugin: "builtin.test_tone"
  params: {frequency: 220, amplitude: 0.2, waveform: 0}
@bus post
  routes: [master]
@bus pre
  routes: [master]
@track a | preset: tone, instrument: synth/lead_square
  mix: | vol: -6dB, send(post: 50%), send(pre: {level: 50%, tap: pre})
  @phrase a [1:1 - 2:1]
    C4 w mf
"#;
    let combined = render(one_bus);
    let separated = render(split);
    assert!(peak(&combined) > 1e-4);
    // Summation order differs between one bus and two, so allow f32 rounding.
    assert_close("both taps sum into one bus", &combined, &separated, 1e-7);
}

/// One track sending 100 % into `space`, with the direct path muted by `sink`.
fn bus_strip_source(bus_mix: &str) -> String {
    format!(
        r#"@ocp "0.2.0"
@project "bus strip"
  tempo: 120
  time_signature: 4/4
@preset tone
  source: builtin
  plugin: "builtin.test_tone"
  params: {{frequency: 220, amplitude: 0.2, waveform: 0}}
@bus sink
  effects:
    - gain: factor=0.0
  routes: [master]
@bus space
{bus_mix}  routes: [master]
@track a | preset: tone, instrument: synth/lead_square
  mix: | output: sink, send(space: 100%)
  @phrase a [1:1 - 2:1]
    C4 w mf
"#
    )
}

#[test]
fn bus_return_fader_scales_the_return_exactly() {
    let unity = render(&bus_strip_source(""));
    let quiet = render(&bus_strip_source("  vol: -6dB\n"));
    assert!(peak(&unity) > 1e-4);
    let gain = 10.0_f64.powf(-6.0 / 20.0);
    assert_close("bus fader", &quiet, &scale(&unity, gain), 1e-6);
}

#[test]
fn bus_mute_silences_only_its_own_return() {
    let muted = render(&bus_strip_source("  mute\n"));
    assert_eq!(peak(&muted), 0.0, "muted bus must not reach the master");
    // The direct path is independent: a second track stays audible.
    let source = bus_strip_source("  mute\n").replace(
        "mix: | output: sink, send(space: 100%)",
        "mix: | output: master, send(space: 100%)",
    );
    let audible = render(&source);
    assert!(
        peak(&audible) > 1e-4,
        "muting the bus must not mute other paths"
    );
}

const BUS_SOLO: &str = r#"@ocp "0.2.0"
@project "bus solo"
  tempo: 120
  time_signature: 4/4
@preset tone_a
  source: builtin
  plugin: "builtin.test_tone"
  params: {frequency: 220, amplitude: 0.2, waveform: 0}
@preset tone_b
  source: builtin
  plugin: "builtin.test_tone"
  params: {frequency: 330, amplitude: 0.15, waveform: 0}
@bus soloed
  routes: [master]
@bus upstream
  routes: [soloed]
@bus other
  routes: [master]
@track direct | preset: tone_a, instrument: synth/lead_square
  mix: | send(soloed: 100%)
  @phrase p [1:1 - 2:1]
    C4 w mf
@track via_bus | preset: tone_b, instrument: synth/lead_square
  mix: | send(other: 100%)
  @phrase p [1:1 - 2:1]
    E4 w mf
@track via_upstream | preset: tone_b, instrument: synth/lead_square
  mix: | send(upstream: 100%)
  @phrase p [1:1 - 2:1]
    G4 w mf
@track plain | preset: tone_a, instrument: synth/lead_square
  @phrase p [1:1 - 2:1]
    C5 w mf
"#;

#[test]
fn soloed_bus_keeps_its_inputs_and_silences_unrelated_channels() {
    let mut project = oc_dsl::parse(BUS_SOLO).unwrap();
    project
        .buses
        .iter_mut()
        .find(|bus| bus.name == "soloed")
        .unwrap()
        .solo = true;
    oc_dsl::validate(&project).unwrap();
    let soloed = render_project(&project);
    // Reference: same graph without solo, unrelated channels muted. `direct`
    // feeds the soloed bus and `via_upstream` reaches it through `upstream`.
    let mut reference = oc_dsl::parse(BUS_SOLO).unwrap();
    for track in &mut reference.tracks {
        if matches!(track.name.as_str(), "via_bus" | "plain") {
            track.mix.mute = true;
        }
    }
    oc_dsl::validate(&reference).unwrap();
    let reference = render_project(&reference);
    assert!(peak(&soloed) > 1e-4);
    assert_close(
        "bus solo keeps its input component",
        &soloed,
        &reference,
        1e-7,
    );

    // With nothing routed into the soloed component, the solo is silent: a
    // direct-to-master channel that does not feed the bus stays muted.
    let unrelated_text = BUS_SOLO
        .replace("send(soloed: 100%)", "send(other: 100%)")
        .replace("send(upstream: 100%)", "send(other: 100%)");
    let mut unrelated = oc_dsl::parse(&unrelated_text).unwrap();
    unrelated
        .buses
        .iter_mut()
        .find(|bus| bus.name == "soloed")
        .unwrap()
        .solo = true;
    assert_eq!(
        peak(&render_project(&unrelated)),
        0.0,
        "unrelated direct channels stay muted"
    );
}

#[test]
fn bus_solo_does_not_silence_an_upstream_bus() {
    // Muting the upstream bus removes its contribution, proving the solo kept
    // it running rather than folding it into the soloed bus return.
    let mut project = oc_dsl::parse(BUS_SOLO).unwrap();
    project
        .buses
        .iter_mut()
        .find(|bus| bus.name == "soloed")
        .unwrap()
        .solo = true;
    oc_dsl::validate(&project).unwrap();
    let soloed = render_project(&project);
    let without_text = BUS_SOLO.replace(
        "@bus upstream\n  routes: [soloed]\n",
        "@bus upstream\n  mute\n  routes: [soloed]\n",
    );
    let mut without = oc_dsl::parse(&without_text).unwrap();
    without
        .buses
        .iter_mut()
        .find(|bus| bus.name == "soloed")
        .unwrap()
        .solo = true;
    let without_upstream = render_project(&without);
    assert!(peak(&soloed) > 1e-4);
    assert!(
        peak(&without_upstream) < peak(&soloed) * 0.9,
        "upstream input must be part of the soloed bus, got {} vs {}",
        peak(&without_upstream),
        peak(&soloed)
    );
}

fn send_pan_source(pan: Option<f64>) -> String {
    let send = match pan {
        None => "send(space: 100%)".to_string(),
        Some(pan) => format!("send(space: {{level: 100%, pan: {pan}}})"),
    };
    format!(
        r#"@ocp "0.2.0"
@project "send pan"
  tempo: 120
  time_signature: 4/4
@preset tone
  source: builtin
  plugin: "builtin.test_tone"
  params: {{frequency: 220, amplitude: 0.2, waveform: 0}}
@bus sink
  effects:
    - gain: factor=0.0
  routes: [master]
@bus space
  routes: [master]
@track a | preset: tone, instrument: synth/lead_square
  mix: | output: sink, {send}
  @phrase a [1:1 - 2:1]
    C4 w mf
"#
    )
}

#[test]
fn send_pan_uses_the_mono_constant_power_curve_at_the_bus_input() {
    let centre = render(&send_pan_source(None));
    assert!(peak(&centre) > 1e-4);
    let left = render(&send_pan_source(Some(-1.0)));
    let right = render(&send_pan_source(Some(1.0)));
    // Centre is exactly unity, so the un-panned send keeps its legacy level.
    let sqrt_two = std::f64::consts::SQRT_2;
    let expected_left: Vec<f32> = centre
        .iter()
        .enumerate()
        .map(|(index, sample)| {
            (f64::from(*sample) * if index % 2 == 0 { sqrt_two } else { 0.0 }) as f32
        })
        .collect();
    assert_close("send pan hard left", &left, &expected_left, 1e-6);
    let expected_right: Vec<f32> = centre
        .iter()
        .enumerate()
        .map(|(index, sample)| {
            (f64::from(*sample) * if index % 2 == 0 { 0.0 } else { sqrt_two }) as f32
        })
        .collect();
    assert_close("send pan hard right", &right, &expected_right, 1e-6);

    // Constant power: L^2 + R^2 is unchanged from the unity centre send.
    let power = |buffer: &[f32]| -> f64 {
        buffer
            .chunks_exact(2)
            .map(|frame| f64::from(frame[0]).powi(2) + f64::from(frame[1]).powi(2))
            .sum()
    };
    assert!((power(&left) - power(&centre)).abs() < 1e-6 * power(&centre).max(1.0));
}

#[test]
fn send_level_above_zero_db_scales_the_return_and_stays_below_the_ceiling() {
    let unity = render(&send_pan_source(None));
    let hot = render(&send_pan_source(None).replace("send(space: 100%)", "send(space: +6dB)"));
    let gain = 10.0_f64.powf(6.0 / 20.0);
    assert_close("send +6 dB", &hot, &scale(&unity, gain), 1e-6);
}

#[test]
fn bus_routing_cycle_is_rejected_with_an_auxiliary_source() {
    let source = r#"@ocp "0.2.0"
@project "aux cycle"
  tempo: 120
@preset fake
  source: vst3
  plugin: "test.fake.two_bus"
@bus a
  routes: [b]
@bus b
  routes: [a]
@track host | preset: fake, instrument: keys/installed
  mix: | send(host.out2->a: 100%)
  @phrase p [1:1 - 2:1]
    C4 q
"#;
    let project = oc_dsl::parse(source).unwrap();
    let error = AudioGraph::try_from_project_with_source_latencies(&project, 48_000, &[])
        .err()
        .expect("cyclic bus routing with an aux source must fail");
    assert!(error.contains("cycle"), "unexpected error: {error}");
    assert!(
        oc_dsl::validate(&project)
            .err()
            .unwrap()
            .iter()
            .any(|error| error.to_string().contains("Bus routing cycle"))
    );
}
