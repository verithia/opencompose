//! Tracks, patterns, phrases, placements and groups: header comma lists,
//! flags last, `ch:` canonical spelling, mix sub-blocks, `clip:` comma lists
//! and the `@group` header form.

use oc_dsl::ast::{MixState, Project};
use oc_dsl::error::ParseError;
use oc_dsl::{parse, serialize};

fn semantic_round_trip(source: &str) -> (Project, String) {
    let project = parse(source).expect("fixture parses");
    let first = serialize(&project);
    let reopened = parse(&first)
        .unwrap_or_else(|error| panic!("serialized fixture re-parses: {error}\n{first}"));
    assert_eq!(
        reopened, project,
        "semantic AST differs after round trip:\n{first}"
    );
    let second = serialize(&reopened);
    assert_eq!(second, first, "formatting is byte-stable");
    (project, first)
}

fn syntax_error(source: &str) -> (usize, usize, String) {
    match parse(source).expect_err("source must be refused") {
        ParseError::Syntax { line, col, message } => (line, col, message),
        other => panic!("expected a located syntax error, got {other}"),
    }
}

#[test]
fn track_header_normalizes_channel_color_port_pair_and_flags() {
    let canonical = r##"@project "Trax"
@track lead | instrument: synth/lead, ch: 3, port: 1, pair: 2, color: "#7aa2f7", mute
"##;
    let scrambled = r##"@project "Trax"
@track lead | mute, color: "#7aa2f7", channel: 3, pair: 2, port: 1, instrument: synth/lead
"##;
    let (from_canonical, canonical_text) = semantic_round_trip(canonical);
    let (from_scrambled, scrambled_text) = semantic_round_trip(scrambled);
    assert_eq!(from_scrambled, from_canonical);
    assert_eq!(scrambled_text, canonical_text);
    let track = &from_canonical.tracks[0];
    assert_eq!(track.channel, Some(3));
    assert_eq!(track.output_port, Some(1));
    assert_eq!(track.output_pair, Some(2));
    assert!(track.mix.mute);
    assert_eq!(track.mix.overrides.color.as_deref(), Some("#7aa2f7"));
    assert!(
        canonical_text.lines().any(|line| line
            == r##"@track lead | instrument: synth/lead, ch: 3, port: 1, pair: 2, color: "#7aa2f7", mute"##),
        "{canonical_text}"
    );
    assert!(!canonical_text.contains("channel:"), "{canonical_text}");
    assert!(!canonical_text.contains("color="), "{canonical_text}");
}

#[test]
fn track_properties_accept_indented_equivalents() {
    let header_form = r##"@project "Trax"
@track lead | instrument: synth/lead, ch: 3, color: "#7aa2f7"
"##;
    let indented_form = r##"@project "Trax"
@track lead
  instrument: synth/lead
  channel: 3
  color: "#7aa2f7"
"##;
    let (from_header, header_text) = semantic_round_trip(header_form);
    let (from_indented, indented_text) = semantic_round_trip(indented_form);
    assert_eq!(from_indented, from_header);
    assert_eq!(indented_text, header_text);
    assert!(!indented_text.contains("channel:"), "{indented_text}");
    assert!(
        indented_text.lines().any(
            |line| line == r##"@track lead | instrument: synth/lead, ch: 3, color: "#7aa2f7""##
        ),
        "{indented_text}"
    );
}

#[test]
fn track_body_color_and_mute_have_one_track_home_and_mix_refuses_them() {
    let body_form = r##"@project "Trax"
@track lead | instrument: synth/lead
  color: "#ff0000"
  mute
"##;
    let (migrated, text) = semantic_round_trip(body_form);
    assert_eq!(
        migrated.tracks[0].mix.overrides.color.as_deref(),
        Some("#ff0000")
    );
    assert!(migrated.tracks[0].mix.mute);
    assert!(
        text.lines().any(|line| line
            == r##"@track lead | instrument: synth/lead, color: "#ff0000", mute"##),
        "{text}"
    );
    assert!(!text.contains("mix:"), "{text}");

    for source in [
        "@project\n@track lead | instrument: synth/lead\n  mix: | color: \"#ff0000\"\n",
        "@project\n@track lead | instrument: synth/lead\n  mix: | mute\n",
    ] {
        let (line, col, message) = syntax_error(source);
        assert_eq!((line, col), (3, 10), "{source}: {message}");
    }
}

#[test]
fn track_engine_property_stays_unsupported() {
    let error = parse("@project\n@track t | instrument: synth/lead, engine: surge\n")
        .expect_err("track engine override is refused");
    match error {
        ParseError::Syntax { line, col, message } => {
            assert_eq!((line, col), (2, 36));
            assert!(message.contains("engine"), "{message}");
            assert!(message.contains("not supported"), "{message}");
        }
        other => panic!("expected a located syntax error, got {other}"),
    }
}

#[test]
fn track_mix_subblock_uses_colon_properties_and_does_not_swallow_neighbors() {
    let inline = "@project \"Mix\"\n@track lead | instrument: synth/lead\n  mix: | vol: -3dB, pan: 0.1, output: main_bus, send(space: {level: 25%, tap: pre, pan: 0.5})\n  effects:\n    - eq: low_shelf=-3dB\n  engine_params: {filter.cutoff: 1400Hz}\n";
    let (project, text) = semantic_round_trip(inline);
    let track = &project.tracks[0];
    assert_eq!(track.mix.volume_db, -3.0);
    assert_eq!(track.mix.pan, 0.1);
    assert_eq!(track.mix.output.as_deref(), Some("main_bus"));
    assert_eq!(track.mix.sends.len(), 1);
    assert_eq!(track.mix.sends[0].target, "space");
    assert!((track.mix.sends[0].amount - 0.25).abs() < 1e-12);
    assert!(track.mix.sends[0].pre_fader);
    assert_eq!(track.mix.sends[0].pan, 0.5);
    assert_eq!(track.effects.len(), 1);
    assert_eq!(
        track.engine_params.as_ref().map(|params| params.len()),
        Some(1)
    );
    assert!(text.contains("vol: -3dB"), "{text}");
    assert!(text.contains("pan: 0.1"), "{text}");
    assert!(text.contains("output: main_bus"), "{text}");
    assert!(
        text.contains("send(space: {level: 25%, tap: pre, pan: 0.5})"),
        "{text}"
    );
    assert!(!text.contains("vol="), "{text}");
    assert!(!text.contains("pan="), "{text}");
    assert!(!text.contains("output="), "{text}");
    assert!(!text.contains("mute="), "{text}");
    assert!(!text.contains("solo="), "{text}");
    assert!(text.contains("- eq: low_shelf=-3dB"), "{text}");
    assert!(
        text.contains("engine_params: {filter.cutoff: 1400Hz}"),
        "{text}"
    );

    let inline_small = "@project \"Mix\"\n@track lead | instrument: synth/lead\n  mix: | vol: -3dB, pan: 0.1, output: main_bus\n  effects:\n    - eq: low_shelf=-3dB\n  engine_params: {filter.cutoff: 1400Hz}\n";
    let (from_inline, inline_text) = semantic_round_trip(inline_small);
    assert_eq!(from_inline.tracks[0].mix.pan, 0.1);
    assert!(inline_text.contains("mix: | vol: -3dB, pan: 0.1, output: main_bus"));

    for (source, expected_col) in [
        (
            "@project\n@track lead | instrument: synth/lead\n  mix:\n    vol: -3dB\n",
            3,
        ),
        (
            "@project\n@track lead | instrument: synth/lead\n  mix: | vol: -3dB pan: 0.1\n",
            20,
        ),
        (
            "@project\n@track lead | instrument: synth/lead\n  mix: | vol: -3dB mute\n",
            20,
        ),
    ] {
        let (line, col, message) = syntax_error(source);
        assert_eq!((line, col), (3, expected_col), "{source}: {message}");
    }
}

#[test]
fn track_mix_equals_shorthand_is_refused_and_default_mix_is_omitted() {
    let (line, col, message) =
        syntax_error("@project\n@track t | instrument: synth/lead\n  mix: vol=-6dB\n");
    assert_eq!((line, col), (3, 3), "{message}");

    let (plain, plain_text) =
        semantic_round_trip("@project\n@track lead | instrument: synth/lead\n");
    assert_eq!(plain.tracks[0].mix, MixState::default());
    assert!(!plain_text.contains("mix:"), "{plain_text}");
    assert!(!plain_text.contains("mute"), "{plain_text}");
}

#[test]
fn track_solo_is_never_serialized() {
    let mut project = parse("@project\n@track lead | instrument: synth/lead\n").unwrap();
    project.tracks[0].mix.solo = true;
    let text = serialize(&project);
    assert!(!text.contains("solo"), "{text}");
    let reopened = parse(&text).expect("solo-less text re-parses");
    assert!(!reopened.tracks[0].mix.solo);
}

#[test]
fn phrase_header_rewrites_channel_and_keeps_comma_list() {
    let source = "@project \"Phrases\"\n@track lead | instrument: piano/acoustic_grand\n  @phrase verse [1:1 - 9:1] | channel: 3, playlist_lane: 2\n    C4 q mf\n";
    let (project, text) = semantic_round_trip(source);
    let phrase = &project.tracks[0].phrases[0];
    assert_eq!(phrase.channel, Some(3));
    assert_eq!(phrase.playlist_lane.map(|lane| lane.get()), Some(2));
    assert!(
        text.lines()
            .any(|line| line == "  @phrase verse [1:1 - 9:1] | ch: 3, playlist_lane: 2"),
        "{text}"
    );
    assert!(!text.contains("channel:"), "{text}");

    let canonical = "@project \"Phrases\"\n@track lead | instrument: piano/acoustic_grand\n  @phrase verse [1:1 - 9:1] | ch: 3, playlist_lane: 2\n    C4 q mf\n";
    let (from_canonical, _) = semantic_round_trip(canonical);
    assert_eq!(from_canonical, project);
}

#[test]
fn pattern_header_properties_and_transpose_units() {
    let source = r##"@project "Patterns"
  tempo: 120
@pattern riff | preset: felt_piano, instrument: piano/acoustic_grand, color: "#7aa2f7", transpose: -12st, swing: 54%, bars: 2
  events:
    C4 q mf
"##;
    let (project, text) = semantic_round_trip(source);
    let pattern = &project.patterns[0];
    assert_eq!(pattern.preset.as_deref(), Some("felt_piano"));
    assert_eq!(pattern.color.as_deref(), Some("#7aa2f7"));
    assert_eq!(pattern.transpose, Some(-12));
    assert_eq!(pattern.swing, Some(54.0));
    assert_eq!(pattern.bars, Some(2.0));
    assert!(
        text.lines().any(|line| line
            == r##"@pattern riff | preset: felt_piano, instrument: piano/acoustic_grand, color: "#7aa2f7", transpose: -12st, swing: 54%, bars: 2"##),
        "{text}"
    );

    let positive = "@project\n@pattern up | instrument: piano/acoustic_grand, transpose: +2st\n";
    let (positive_project, positive_text) = semantic_round_trip(positive);
    assert_eq!(positive_project.patterns[0].transpose, Some(2));
    assert!(positive_text.contains("transpose:"), "{positive_text}");
    assert!(positive_text.contains("st"), "{positive_text}");
    assert_eq!(
        parse(&positive_text).unwrap().patterns[0].transpose,
        Some(2)
    );

    let (line, col, message) = syntax_error(
        "@project\n@pattern riff | instrument: piano/acoustic_grand, transpose: -12\n",
    );
    assert_eq!((line, col), (2, 62));
    assert!(message.contains("-12st"), "{message}");
}

#[test]
fn drum_pattern_repeat_uses_a_list_item_and_old_trailing_form_is_refused() {
    let source = "@project \"Drums\"\n  tempo: 120\n@track drums | instrument: drums/acoustic_kit\n  @pattern beat [1:1 - 1:4], x4\n    kick 1:0 ff\n    snare 2:0 f\n";
    let (project, text) = semantic_round_trip(source);
    let pattern = &project.tracks[0].patterns[0];
    assert_eq!(pattern.repeat, 4);
    assert_eq!(pattern.hits.len(), 2);
    assert!(
        text.lines()
            .any(|line| line.trim() == "@pattern beat [1:1 - 1:4], x4"),
        "{text}"
    );

    let (line, col, message) = syntax_error(
        "@project\n@track drums | instrument: drums/acoustic_kit\n  @pattern beat [1:1 - 1:4] x4\n    kick 1:0 ff\n",
    );
    assert_eq!((line, col), (4, 5), "{message}");
}

#[test]
fn clip_placements_use_comma_separated_properties() {
    let source = "@project \"Placements\"\n  tempo: 120\n@pattern riff | instrument: piano/acoustic_grand\n  events:\n    C4 q mf\n@track keys | instrument: piano/acoustic_grand\n  clip: riff [2:1 - 6:1], offset: 1.5q, loop: 1q, id: x\n  clip: riff [6:1 - 10:1]\n";
    let (project, text) = semantic_round_trip(source);
    let track = &project.tracks[0];
    let named = track.pattern_clip(0).expect("first placement");
    let anonymous = track.pattern_clip(1).expect("second placement");
    assert_eq!(named.pattern, "riff");
    assert_eq!(named.offset_quarters, 1.5);
    assert_eq!(named.loop_quarters, 1.0);
    assert_eq!(named.id.as_deref(), Some("x"));
    assert_eq!(anonymous.offset_quarters, 0.0);
    assert_eq!(anonymous.loop_quarters, 0.0);
    assert_eq!(anonymous.id, None);
    assert_ne!(named.id, anonymous.id);
    assert!(
        text.lines()
            .any(|line| line == "  clip: riff [2:1 - 6:1], offset: 1.5q, loop: 1q, id: x"),
        "{text}"
    );
    assert!(
        text.lines().any(|line| line == "  clip: riff [6:1 - 10:1]"),
        "{text}"
    );

    for (placement, expected_col) in [
        ("clip: riff [2:1 - 6:1] offset: 1.5q", 26),
        ("clip: riff [2:1 - 6:1], offset=1.5q", 27),
    ] {
        let source = format!(
            "@project\n  tempo: 120\n@pattern riff | instrument: piano/acoustic_grand\n  events:\n    C4 q mf\n@track keys | instrument: piano/acoustic_grand\n  {placement}\n"
        );
        let (line, col, message) = syntax_error(&source);
        assert_eq!((line, col), (7, expected_col), "{placement}: {message}");
    }
}

#[test]
fn groups_use_the_header_members_list_and_old_brace_form_is_refused() {
    let source = "@project \"Groups\"\n  tempo: 120\n  time_signature: 4/4\n\n@group verse_a | members: [c1, c2]\n";
    let (project, text) = semantic_round_trip(source);
    assert_eq!(project.groups.len(), 1);
    assert_eq!(project.groups[0].id, "verse_a");
    assert_eq!(project.groups[0].members, vec!["c1", "c2"]);
    assert!(
        text.lines()
            .any(|line| line == "@group verse_a | members: [c1, c2]"),
        "{text}"
    );

    let (line, col, _) = syntax_error("@project\n@group g { members: c1, c2 }\n");
    assert_eq!((line, col), (2, 8));
}

#[test]
fn named_and_anonymous_placements_stay_distinct_and_group_membership_is_explicit() {
    let source = "@project\n@pattern riff | instrument: piano/acoustic_grand\n  events:\n    C4 q mf\n@group g | members: [c1]\n@track keys | instrument: piano/acoustic_grand\n  clip: riff [2:1 - 6:1], id: c1\n  clip: riff [6:1 - 10:1]\n";
    let (project, text) = semantic_round_trip(source);
    assert_eq!(project.groups[0].members, vec!["c1"]);
    let track = &project.tracks[0];
    assert_eq!(
        track.pattern_clip(0).and_then(|clip| clip.id.as_deref()),
        Some("c1")
    );
    assert_eq!(
        track.pattern_clip(1).and_then(|clip| clip.id.as_deref()),
        None
    );
    assert!(
        text.lines().any(|line| line == "@group g | members: [c1]"),
        "{text}"
    );
}

#[test]
fn top_level_phrase_is_refused_as_track_content() {
    // A top-level @phrase is not a block form; it is refused before the
    // header comma rule below the track case can run.
    let (line, col, _) = syntax_error("@project\n@phrase p [1:1 - 2:1] | ch: 1 playlist_lane: 2\n");
    assert_eq!((line, col), (2, 9));
}

#[test]
fn same_line_header_properties_and_duplicate_track_keys_are_refused() {
    for (source, expected_line, expected_col) in [
        (
            "@project\n@track lead | instrument: synth/lead color: \"#fff\"\n",
            2,
            38,
        ),
        (
            "@project\n@track lead | instrument: synth/lead, channel: 3, ch: 4\n",
            2,
            51,
        ),
        (
            "@project\n@track lead | instrument: synth/lead\n  instrument: synth/bass\n",
            3,
            3,
        ),
        (
            "@project\n@track lead | instrument: synth/lead\n  @phrase p [1:1 - 2:1] | ch: 1 playlist_lane: 2\n",
            3,
            33,
        ),
    ] {
        let (line, col, message) = syntax_error(source);
        assert_eq!(
            (line, col),
            (expected_line, expected_col),
            "{source} -> {line}:{col} {message}"
        );
    }
}
