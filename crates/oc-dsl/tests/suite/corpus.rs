//! Short, independent examples pin the canonical spelling as well as the value.
use oc_dsl::authored::{Project, parse, parse_document, serialize};

fn golden(source: &str, expected: &str) {
    crate::authored_edits::check_blocks(source);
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
fn explicit_onsets_allow_gaps_and_overlaps() {
    block(
        "@clip line\n  - a | preset: p\n    @0 C4 h\n    @2 rest\n    @3 D4 8th",
        "@clip line\n  - a | preset: p\n    @0 C4 2q\n    @2 rest\n    @3 D4 1/2q",
    );
    block(
        "@clip line\n  - a | preset: p\n    @0 C4 h\n    @1 D4 q",
        "@clip line\n  - a | preset: p\n    @0 C4 2q\n    @1 D4 1q",
    );
}

#[test]
fn channel_aliases_and_entry_properties() {
    for channel in ["channel", "ch"] {
        block(
            &format!(
                "@clip song\n  - lead | preset: voice\n    {channel}: 16\n    transpose: -2st+15ct\n    @0 [D4 A4] 1/4 mf ch=1"
            ),
            "@clip song\n  - lead | preset: voice, ch: 16, transpose: -2st+15ct\n    @0 [D4 A4] 1q mf ch=1",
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
            &format!("@clip time\n  - a | preset: keys\n    @0 C4 {duration}"),
            &format!("@clip time\n  - a | preset: keys\n    @0 C4 {canonical}"),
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
        let clip = format!("@clip c\n  - a | preset: p{mix}\n    @0 C4");
        block(&clip, &clip);
    }
    let main = "@clip c\n  - a | preset: p\n    @0 C4\n  - a.main | routes: []";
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
        r##"@clip hit | sample: "hit.wav"

@track a | mute, color: "#123456"
  clip: riff [1:1 - 2:1], offset: 1, name: one
  clip: hit [2:1 - 3:1], mute, offset: 1s, name: two
@group pair | members: [one, two]"##,
        r##"@clip hit | sample: "hit.wav"

@track "a" | color: "#123456", mute
  clip: riff [1:1 - 2:1], name: one, offset: 1q
  clip: hit [2:1 - 3:1], name: two, offset: 1s, mute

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
        "@bus air | mute, volume: -2dB\n  effects:\n    - tone | dynamic_eq: band4_freq=4kHz, band4_gain=2dB, band4_q=0.707, band4_type=high_shelf, band4_enabled=true\n@master | loudness: -14LUFS, vol: -1dB\n  effects:\n    - limiter: ceiling=-1dBTP",
        "@bus air | vol: -2dB, mute\n  effects:\n    - tone | dynamic_eq: band4_freq=4kHz, band4_gain=2dB, band4_q=0.707, band4_type=high_shelf, band4_enabled=true\n\n@master | vol: -1dB, loudness: -14LUFS\n  effects:\n    - limiter: ceiling=-1dBTP",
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

/// A valid authoring feature must survive editing even if it would be
/// misleading for playback to ignore it.
fn playback_gap(source: &str, expected: oc_dsl::error::PlaybackGap) {
    use oc_dsl::authored::{lowering::LowerError, validation::Severity};
    let project = parse(source).unwrap();
    let diagnostics = project.validate();
    assert!(
        diagnostics.iter().all(|f| f.severity() != Severity::Error),
        "{source}: {diagnostics:?}"
    );
    let error = project.lower().unwrap_err();
    assert!(
        matches!(&error, LowerError::NotYetPlayable { form, .. } if *form == expected),
        "{source}: {error:?}"
    );
}

#[test]
fn per_note_dynamics_survive_editing_but_refuse_playback() {
    // Keep the original attacks and contour endpoints together. They can
    // differ, so rewriting the attack cannot stand in for a dynamics ramp.
    for note in [
        // demo_ballad.ocp
        "E4 2q mf expression={dynamics: mp->mf}",
        "A3 2q p expression={dynamics: p->pp}",
        "F4 3q mf expression={dynamics: mf->mp}",
        "C4 2q p expression={dynamics: mp->p}",
        "A2 4q pp expression={dynamics: pp->ppp}",
        "C3 4q p expression={dynamics: mp->p}",
        "E4 4q pp expression={dynamics: pp->p}",
        // demo_electronic.ocp
        "C5 3/2q ff expression={dynamics: ff->mf}",
        "Ab4 4q f expression={dynamics: mf->f}",
        "Bb3 4q mf expression={dynamics: mp->mf}",
        "Ab3 4q mp expression={dynamics: mf->mp}",
        // demo_full_featured.ocp
        "Db4 4q mp expression={dynamics: mp->mf}",
        "Eb4 4q mf expression={dynamics: f->mf}",
        "Db4 4q mp expression={dynamics: mf->mp}",
        "Eb4 4q f expression={dynamics: mf->f}",
        "F4 4q mf expression={dynamics: f->mf}",
        "Eb5 1q f articulation=legato expression={dynamics: mp->f}",
        "Eb5 3q f expression={dynamics: f->mf}",
        "F5 4q ff expression={dynamics: f->ff}",
        "Bb4 2q mf expression={dynamics: f->mf}",
        "Db5 3q f articulation=sustained expression={dynamics: mf->f}",
        "Gb4 2q mf expression={dynamics: mf->mp}",
        "Eb4 4q mp expression={dynamics: mp->pp}",
        "F4 2q mf expression={dynamics: mp->mf}",
        "Eb4 4q mp expression={dynamics: mf->mp}",
        "Db4 3q p expression={dynamics: mp->p}",
        // demo_orchestral.ocp
        "G5 1q p expression={dynamics: pp->p}",
        "F#5 3q mp articulation=legato expression={dynamics: p->mp}",
        "G5 1q mf expression={dynamics: mp->mf}",
        "E5 3q mf expression={dynamics: f->mf}",
        "A5 3q ff articulation=sustained expression={dynamics: ff->f}",
        "C#4 3q p expression={dynamics: pp->p}",
        "C#4 3q mf expression={dynamics: mp->mf}",
        "D3 3q p expression={dynamics: pp->p}",
        "A3 3q mf expression={dynamics: mf->f}",
        "E6 3q mf expression={dynamics: f->mf}",
        "G4 3q mp expression={dynamics: mf->mp}",
        "D4 3q f expression={dynamics: ff->f}",
        // demo_presets.ocp
        "G3 4q p expression={dynamics: pp->p}",
    ] {
        let line = format!("@clip melody\n  - piano | preset: keys\n    @0 {note}");
        block(&line, &line);
        playback_gap(
            &format!(
                "@preset keys | source: soundfont, program: 0\n{line}\n@track Piano\n  clip: melody [0 - 4]"
            ),
            oc_dsl::error::PlaybackGap::ClipExpression,
        );
    }
}

#[test]
fn note_vibrato_is_distinct_from_sample_tuning() {
    // These performance directions vary by note. A preset-wide pitch LFO
    // would also change the neighboring notes and the attacks.
    for (event, settings) in [
        // demo_ballad.ocp
        ("A4 q. f", "rate: 4.5Hz, depth: 15ct, delay: 0.2s"),
        ("D2 w mp articulation=tremolo", "rate: 5Hz, depth: 20ct"),
        ("D3 w mf", "rate: 5.5Hz, depth: 25ct, delay: 0.3s"),
        // demo_electronic.ocp
        (
            "Bb4 q ff articulation=accent",
            "rate: 6Hz, depth: 30ct, delay: 0.1s",
        ),
        ("Eb4 h mf", "rate: 5Hz, depth: 25ct"),
        ("Ab4 w f", "rate: 5.5Hz, depth: 35ct, delay: 0.2s"),
        // demo_full_featured.ocp
        (
            "Eb5 h ff articulation=sustained",
            "rate: 5Hz, depth: 20ct, delay: 0.3s",
        ),
        (
            "Eb4 w mf articulation=sustained",
            "rate: 4Hz, depth: 15ct, delay: 0.5s",
        ),
        ("Gb5 8th f articulation=accent", "rate: 6Hz, depth: 25ct"),
        (
            "Bb5 q. ff articulation=accent",
            "rate: 5.5Hz, depth: 30ct, delay: 0.15s",
        ),
        ("Bb4 h mf", "rate: 5Hz, depth: 20ct"),
        ("F5 w ff", "rate: 6Hz, depth: 35ct, delay: 0.2s"),
        ("C5 q~h mf", "rate: 5Hz, depth: 25ct"),
        ("Eb5 q5:4 f", "rate: 5.5Hz, depth: 30ct"),
        // demo_orchestral.ocp
        ("A5 h. p", "rate: 5Hz, depth: 20ct, delay: 0.4s"),
        ("D5 h. mp", "rate: 5.5Hz, depth: 25ct"),
        ("B5 h. ff", "rate: 6Hz, depth: 30ct"),
        ("F#5 h. f", "rate: 5.5Hz, depth: 25ct, delay: 0.2s"),
        ("F#3 h. mp articulation=legato", "rate: 4.5Hz, depth: 15ct"),
        ("B5 h. f", "rate: 5Hz, depth: 15ct, delay: 0.3s"),
        ("G6 h. ff", "rate: 5.5Hz, depth: 20ct"),
        ("A4 h. f", "rate: 5Hz, depth: 20ct"),
        // session-20tracks.ocp
        ("C5 h f", "rate: 5Hz, depth: 18ct, delay: 0.2s"),
        ("C5 h. f", "rate: 5.5Hz, depth: 22ct, delay: 0.15s"),
        ("@0 C5 h. mf", "rate: 4.8Hz, depth: 16ct, delay: 0.25s"),
        ("@4 Ab4 h. mf", "rate: 5Hz, depth: 18ct, delay: 0.2s"),
        ("@8 Bb4 h. mf", "rate: 5.2Hz, depth: 17ct, delay: 0.22s"),
        ("@12 D5 h. f", "rate: 5.1Hz, depth: 20ct, delay: 0.18s"),
        ("@16 C5 h. mf", "rate: 4.9Hz, depth: 18ct, delay: 0.24s"),
        ("@20 Db5 h. f", "rate: 5.3Hz, depth: 20ct, delay: 0.18s"),
        ("@24 G4 h. mf", "rate: 5Hz, depth: 16ct, delay: 0.22s"),
        ("@28 C5 w f", "rate: 5.4Hz, depth: 22ct, delay: 0.15s"),
    ] {
        let onset = if event.starts_with('@') { "" } else { "@0 " };
        let clip = format!("@clip melody\n  - voice | preset: keys\n    {onset}{event}");
        parse(&clip).unwrap_or_else(|e| panic!("{clip}: {e:?}"));
        let unsupported = format!("{clip} vibrato={{{settings}}}");
        assert_eq!(
            parse(&unsupported).unwrap_err().kind,
            oc_dsl::authored::DiagnosticKind::Unknown("vibrato".into()),
            "{unsupported}"
        );
    }
}

fn unsupported_lane(device: &str, parameter: &str, points: &str) {
    let lane = format!("@clip movement | automation: clip(part).voice.{parameter}\n{points}");
    block(&lane, &lane);
    let source = format!(
        "@preset keys | source: {device}\n@clip part\n  - voice | preset: keys, vol: 0dB\n    @0 E4 4q mf\n{lane}\n@track Keys\n  clip: part [0 - 128]\n  clip: movement [0 - 128]"
    );
    playback_gap(&source, oc_dsl::error::PlaybackGap::TypedAutomationLane);
}

#[test]
fn soundfont_timbre_and_filter_curves_keep_their_written_times() {
    unsupported_lane(
        "soundfont, program: 89",
        "brightness",
        "  @0 20%\n  @12 50%\n  @28 30%\n  @44 60%\n  @60 40%",
    );
    unsupported_lane(
        "soundfont, program: 81",
        "filter_cutoff",
        "  @16 30%\n  @20 60%\n  @24 80%\n  @28 50%\n  @64 40%\n  @76 90%\n  @92 60%",
    );
}

#[test]
fn brightness_and_pan_preserve_their_independent_clocks() {
    const SYNTH: &str = "builtin, plugin: \"builtin.open_synth\"";
    // Neon Drive's pad uses CC74. A filter cutoff lane would change the patch.
    unsupported_lane(
        "soundfont, program: 89",
        "brightness",
        "  @0 30%\n  @4 40%\n  @8 70%\n  @12 45%",
    );
    // Reference session in track order. Retain each curve separately from the
    // fixed pan in the runnable score, including the early final pan point.
    let programs = [0, 4, 24, 32, 40, 48, 61, 73];
    for (index, (part, brightness, pan)) in [
        (
            "synth_pad",
            [35, 48, 62, 40, 55, 72, 46, 60],
            [-0.12, 0.18, -0.2, 0.1, -0.05],
        ),
        (
            "synth_lead",
            [45, 62, 78, 50, 68, 84, 55, 74],
            [0.14, -0.16, 0.22, -0.1, 0.08],
        ),
        (
            "synth_bass",
            [28, 42, 55, 32, 48, 60, 36, 52],
            [0.0, -0.04, 0.04, 0.0, -0.02],
        ),
        (
            "synth_pluck",
            [40, 58, 70, 45, 64, 76, 50, 66],
            [-0.28, 0.1, -0.32, 0.06, -0.18],
        ),
        (
            "synth_keys",
            [38, 52, 66, 44, 58, 70, 48, 62],
            [0.26, -0.08, 0.3, -0.04, 0.16],
        ),
        (
            "synth_arp",
            [50, 66, 82, 56, 72, 88, 60, 78],
            [-0.18, 0.12, -0.24, 0.08, -0.1],
        ),
        (
            "synth_brass",
            [42, 60, 74, 48, 66, 80, 52, 70],
            [0.2, -0.12, 0.24, -0.08, 0.12],
        ),
        (
            "synth_texture",
            [30, 46, 60, 36, 52, 68, 42, 58],
            [0.32, -0.2, 0.36, -0.14, 0.22],
        ),
        (
            "piano",
            [40, 56, 70, 46, 62, 76, 50, 66],
            [0.08, -0.1, 0.12, -0.06, 0.04],
        ),
        (
            "electric_piano",
            [36, 52, 68, 42, 58, 74, 46, 62],
            [-0.22, 0.14, -0.26, 0.1, -0.12],
        ),
        (
            "nylon_guitar",
            [34, 50, 64, 40, 56, 70, 44, 60],
            [0.3, -0.16, 0.34, -0.1, 0.2],
        ),
        (
            "acoustic_bass",
            [26, 40, 54, 30, 46, 58, 34, 50],
            [-0.04, 0.06, -0.08, 0.02, -0.02],
        ),
        (
            "violin",
            [38, 54, 68, 44, 60, 74, 48, 64],
            [0.18, -0.14, 0.22, -0.08, 0.1],
        ),
        (
            "strings",
            [32, 48, 62, 38, 54, 68, 42, 58],
            [-0.3, 0.12, -0.34, 0.06, -0.18],
        ),
        (
            "brass",
            [44, 60, 74, 50, 66, 80, 54, 70],
            [0.24, -0.1, 0.28, -0.06, 0.14],
        ),
        (
            "flute",
            [40, 56, 70, 46, 62, 76, 50, 66],
            [-0.26, 0.1, -0.3, 0.04, -0.14],
        ),
    ]
    .into_iter()
    .enumerate()
    {
        let device = if part.starts_with("synth_") {
            SYNTH.to_owned()
        } else {
            format!("soundfont, program: {}", programs[index - 8])
        };
        let cc74 = brightness
            .into_iter()
            .enumerate()
            .map(|(i, v)| format!("  @{} {v}%", i * 16))
            .collect::<Vec<_>>()
            .join("\n");
        let balance = [0, 32, 64, 96, 112]
            .into_iter()
            .zip(pan)
            .map(|(i, v)| format!("  @{i} {v}"))
            .collect::<Vec<_>>()
            .join("\n");
        unsupported_lane(&device, "brightness", &cc74);
        unsupported_lane(&device, "mix.pan", &balance);
    }
}

#[test]
fn hosted_controls_require_a_playable_parameter_binding() {
    // This test device owns the synthetic ID. It does not describe an installed plugin.
    let lane = r##"@clip movement | automation: clip(part).voice."Cutoff"#41
  @0 30%
  @4 65%
  @8 45%
  @12 80%"##;
    block(lane, lane);
    let source = format!(
        r#"@preset keys | source: clap, plugin: "test.device"
@clip part
  - voice | preset: keys, vol: 0dB
    @0 E4 4q mf
{lane}
@track Keys
  clip: part [0 - 128]
  clip: movement [0 - 128]"#
    );
    playback_gap(&source, oc_dsl::error::PlaybackGap::AutomationWindow);
    let held = source.replace("#41\n", "#41, hold\n");
    parse(&held).unwrap().lower().unwrap();
    let preset =
        "@preset keys | source: clap, plugin: \"test.device\"\n  params: {\"Cutoff\"#41: 0.42}";
    block(preset, preset);
    playback_gap(
        &format!(
            "{preset}\n@clip part\n  - voice | preset: keys\n    @0 E4 q mf\n\n@track Keys\n  clip: part [0 - 4]"
        ),
        oc_dsl::error::PlaybackGap::ParameterValue,
    );
}
