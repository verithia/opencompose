//! Short, independent examples pin the canonical spelling as well as the value.
use oc_dsl::authored::{Project, parse, parse_document, serialize};

fn golden(source: &str, expected: &str) {
    let document = parse_document(source).unwrap_or_else(|e| panic!("{source}: {e:?}"));
    assert_eq!(document.source.text, source);
    let project = document.project;
    let saved = serde_json::to_string(&project).unwrap();
    let loaded: Project = serde_json::from_str(&saved).unwrap();
    assert_eq!(loaded, project);
    let text = serialize(&loaded);
    let reopened = parse(&text).unwrap_or_else(|e| panic!("{text}: {e:?}"));
    assert_eq!(reopened, project, "{source}");
    assert_eq!(text, format!("{expected}\n"), "{source}");
    assert_eq!(serialize(&reopened), text);
}

fn block(source: &str, expected: &str) {
    golden(source, &format!("@project\n\n{expected}"));
}

#[test]
fn version_clock_maps_section_and_marker() {
    golden(
        r#"@ocp "0.1.0"
@project "Evening"
  tempo: 96
    @3:1 108
  time_signature: 6/8
    @4:1 4/4
  key: D minor
    @5:1 F major
@section verse [1:1 - 3:1]
  label: "Solo"
@marker "New key" @5:1"#,
        r#"@ocp "0.1.0"

@project "Evening"
  tempo: 96
    @3:1 108
  time_signature: 6/8
    @4:1 4/4
  key: D minor
    @5:1 F major

@section verse [1:1 - 3:1] | label: "Solo"

@marker "New key" @5:1"#,
    );
}

#[test]
fn quoted_identity_and_comment_delimiter() {
    let source = "@track \"🎹 // A\" // first row";
    let document = parse_document(source).unwrap();
    assert_eq!(
        document.source.comments[0].text(source),
        Some("// first row")
    );
    block(source, "@track \"🎹 // A\"");
}

#[test]
fn follow_and_fixed_steps() {
    block(
        "@clip line | step: follow\n  - a | preset: p\n    C4 h\n    rest\n    D4 8th",
        "@clip line\n  - a | preset: p\n    C4 2q\n    rest\n    D4 1/2q",
    );
    block(
        "@clip line | step: q\n  - a | preset: p\n    C4 h\n    D4 q",
        "@clip line | step: 1q\n  - a | preset: p\n    C4 2q\n    D4 1q",
    );
}

#[test]
fn channel_aliases_and_entry_properties() {
    for channel in ["channel", "ch"] {
        block(
            &format!(
                "@clip song\n  - lead | preset: voice\n    {channel}: 16\n    transpose: -2st+15ct\n    [D4 A4] 1/4 mf ch=1"
            ),
            "@clip song\n  - lead | preset: voice, ch: 16, transpose: -2st+15ct\n    [D4 A4] 1q mf ch=1",
        );
    }
}

#[test]
fn event_only_fractions_ties_tuplets_and_ordinals() {
    for (duration, canonical) in [
        ("3/8", "3/2q"),
        ("q.", "3/2q"),
        ("q..", "7/4q"),
        ("q~8th", "3/2q"),
        ("q3:2", "2/3q"),
        ("32th", "1/8q"),
        ("2th", "2q"),
        ("21th", "4/21q"),
    ] {
        block(
            &format!("@clip time\n  - a | preset: keys\n    C4 {duration}"),
            &format!("@clip time\n  - a | preset: keys\n    C4 {canonical}"),
        );
    }
}

#[test]
fn local_positions_are_exact() {
    for (position, canonical) in [
        ("5", "5"),
        ("5q", "5q"),
        ("5q+3*8th", "5q+3*8th"),
        ("16/3q", "16/3q"),
        ("w/3", "w/3"),
        ("3/8th", "3/16q"),
        ("487/997q", "487/997q"),
    ] {
        block(
            &format!("@clip beat\n  - a | preset: p\n    @{position} D4"),
            &format!("@clip beat\n  - a | preset: p\n    @{canonical} D4"),
        );
    }
}

#[test]
fn explicit_and_implicit_main_routes() {
    for mix in ["", ", vol: 0dB", ", routes: []", ", routes: [master]"] {
        let clip = format!("@clip c\n  - a | preset: p{mix}\n    C4");
        block(&clip, &clip);
    }
    let main = "@clip c\n  - a | preset: p\n    C4\n  - a.main | routes: []";
    assert_eq!(
        parse(main).unwrap_err().kind,
        oc_dsl::authored::DiagnosticKind::MainEntry
    );
}

#[test]
fn paired_kit_pads_and_output_selectors() {
    block(
        r#"@kit drum
  max_voices: 6
  pad kick | note: C2, gain: -2dB, decay: 100ms
  layer kick | low: 1, high: 127, sample: "kick.wav"
@clip beat
  - kit | preset: drum
    @0 kick f
  - kit.kick | vol: -1dB
  - kit.out2 | routes: []"#,
        r#"@kit drum | max_voices: 6
  pad kick | note: C2, gain: -2dB, decay: 0.1s
  layer kick | low: 1, high: 127, sample: "kick.wav"

@clip beat
  - kit | preset: drum
    @0 kick f
  - kit.kick | vol: -1dB
  - kit.out2 | routes: []"#,
    );
}

#[test]
fn controller_values_and_event_order() {
    let clip = "@clip take\n  - a | preset: p\n    @0 cc64 127\n    @0 C4 1q v=94\n    @1 cc1 50%\n    @1 pressure 80%\n    @2 poly C4 40%\n    @2 bend -2st\n    @3 bend 50ct\n    @4 bend raw=-2048";
    block(
        clip,
        "@clip take\n  - a | preset: p\n    @0 cc64 127\n    @0 C4 1q v=94\n    @1 cc1 64\n    @1 pressure 102\n    @2 poly C4 51\n    @2 bend -2st\n    @3 bend 0.5st\n    @4 bend raw=-2048",
    );
}

#[test]
fn loop_count_normalizes_to_total_length() {
    for flag in ["x2", "loop: x2", "loop: 8", "loop: 8q"] {
        block(
            &format!("@track a\n  clip: motif [1:1 - 2:1], {flag}"),
            "@track \"a\"\n  clip: motif [1:1 - 2:1], loop: 8q",
        );
    }
    block(
        "@track a\n  clip: motif [1:1 - 2:1]",
        "@track \"a\"\n  clip: motif [1:1 - 2:1]",
    );
}

#[test]
fn named_group_inline_and_shared_placements_keep_offset_domains() {
    block(
        r##"@track a | mute, color: "#123456"
  clip: riff [1:1 - 2:1], offset: 1, name: one
  @clip hit [2:1 - 3:1], mute, offset: 1s, name: two | sample: "hit.wav"
@group pair | members: [one, two]"##,
        r##"@track "a" | color: "#123456", mute
  clip: riff [1:1 - 2:1], name: one, offset: 1q
  @clip hit [2:1 - 3:1], name: two, offset: 1s, mute | sample: "hit.wav"

@group pair | members: [one, two], link: [move, duplicate]"##,
    );
}

#[test]
fn sample_envelope_tune_and_harmony_use_source_time() {
    block(
        r#"@clip voice | sample: "voice.wav"
  gain_envelope:
    @0s -2dB
    @200ms 0dB
  tune: | scale: inherit
    @500ms A3 amount=80%
  harmony: | interval: 2, level: -5dB"#,
        r#"@clip voice | sample: "voice.wav"
  gain_envelope:
    @0s -2dB
    @0.2s 0dB
  tune: | scale: inherit
    @0.5s A3 amount=80%
  harmony: | interval: 2, vol: -5dB"#,
    );
}

#[test]
fn create_from_and_pinned_state_are_independent() {
    let preset = r##"@preset lead | source: clap, plugin: "synth"
  create_from: native("Soft")
  state: "assets/lead.ocstate"
  params: {"Cutoff"#41: 0.25}
  effects:
    - duck | compression: ratio=2:1
    - plugin("tape"): drive=0.3"##;
    block(preset, preset);
}

#[test]
fn bus_and_master_levels_and_labelled_effects() {
    block(
        "@bus air | mute, volume: -2dB\n  effects:\n    - tone | eq: high_shelf=2dB@4kHz\n@master | loudness: -14LUFS, vol: -1dB\n  effects:\n    - limiter: ceiling=-1dBTP",
        "@bus air | vol: -2dB, mute\n  effects:\n    - tone | eq: high_shelf=2dB@4kHz\n\n@master | vol: -1dB, loudness: -14LUFS\n  effects:\n    - limiter: ceiling=-1dBTP",
    );
}

#[test]
fn taps_and_named_parallel_routes() {
    let source = "@bus a | routes: [master, bus(b): 20%, bus(b): {level: -6dB, tap: pre_fx, pan: 0.1, name: dry}]";
    block(
        source,
        "@bus a | routes: [master, b: 20%, b: {level: -6dB, tap: pre_fx, pan: 0.1, name: dry}]",
    );
}

#[test]
fn control_tap_and_link_targets() {
    block(
        "@control_source env | from: clip(beat).kit.out(kick), attack: 10ms\n@control_link duck | from: env\n  -> target: bus(room).vol, formula: inverse, amount: 60%",
        "@control_source env | from: clip(beat).kit.out(kick), attack: 0.01s\n\n@control_link duck | from: env\n  -> target: bus(room).vol, formula: inverse, amount: 60%",
    );
}

#[test]
fn addressed_automation_ordinary_and_held() {
    for target in [
        "preset(p).filter.cutoff",
        "preset(p).out(main).fx1.mix",
        "clip(c).a.filter.cutoff",
        "clip(c).a.mix.vol",
        "clip(c).a.mix.to(hall)",
        "clip(c).a.out(kick).mix.pan",
        "clip(c).a.out(kick).fx(duck).ratio",
        "clip(c).mix.vol",
        "bus(room).vol",
        "bus(room).fx1.mix",
        "master.vol",
        "master.fx(limit).ceiling",
        r##"preset(p)."Cutoff"#41"##,
    ] {
        for flag in ["", ", hold"] {
            let clip =
                format!("@clip fade | automation: {target}{flag}\n  @0 10%\n  @4 80% curve=smooth");
            block(&clip, &clip);
        }
    }
}

#[test]
fn lfo_speed_phase_and_restart_policies() {
    for (speed, canonical) in [("period: q", "period: 1q"), ("rate: 2Hz", "rate: 2Hz")] {
        for policy in [
            "",
            ", random: fixed, seed: 9",
            ", random: occurrence, seed: 9",
        ] {
            block(
                &format!(
                    "@clip motion | automation: bus(room).vol, mode: lfo, {speed}, phase: 0.25cycles, clock: free, retrigger: transport{policy}\n  @0 0%\n  @1 90%"
                ),
                &format!(
                    "@clip motion | automation: bus(room).vol, mode: lfo, {canonical}, phase: 90deg, clock: free, retrigger: transport{policy}\n  @0 0%\n  @1 90%"
                ),
            );
        }
    }
}
