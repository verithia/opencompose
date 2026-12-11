//! §4.7 round-trip distinctions that the existing AST can represent.
//!
//! Distinctions owned by later PRs are not invented here: no output
//! configuration versus explicit main/aux entries (pr05 clip model), `follow`
//! versus a fixed `step` (pr05 clip model), `xN`/`loop: xN` placement aliases
//! normalizing to one total length (pr05 placements), inline definition plus
//! placement versus shared reference (pr05 clip model), ordinary automation
//! end versus `hold` (pr05 automation model), instrument declarations with or
//! without mix fields versus separate main output entries (pr05 clip model),
//! and `fxN` versus `fx(label)` address selector resolution (pr03 addresses).

use oc_dsl::ast::Project;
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

#[test]
fn omitted_routes_and_explicit_empty_routes_stay_distinct() {
    let source = "@project\n@bus omitted\n@bus disconnected | routes: []\n";
    let (project, text) = semantic_round_trip(source);
    assert!(project.buses[0].routes().is_empty());
    assert!(!project.buses[0].routes_explicit);
    assert!(project.buses[1].routes().is_empty());
    assert!(project.buses[1].routes_explicit);
    assert_ne!(project.buses[0], project.buses[1]);
    assert!(text.lines().any(|line| line == "@bus omitted"));
    assert!(
        text.lines()
            .any(|line| line == "@bus disconnected | routes: []")
    );
}

#[test]
fn quarter_offsets_and_elapsed_time_offsets_keep_their_domains() {
    let source = "@project \"Offsets\"\n  tempo: 120\n@track lead | instrument: piano/acoustic_grand\n  @phrase p [1:1 - 5:1]\n    @0.5q D4 q\n    @250ms E4 q\n";
    let (project, text) = semantic_round_trip(source);
    let events = &project.tracks[0].phrases[0].events;
    let musical = events[0]
        .position
        .as_deref()
        .and_then(|position| position.exact())
        .expect("musical exact position");
    let elapsed = events[1]
        .position
        .as_deref()
        .and_then(|position| position.exact())
        .expect("time exact position");
    assert!(musical.has_musical);
    assert!(!musical.has_time);
    assert!(elapsed.has_time);
    assert!(!elapsed.has_musical);
    assert!(text.contains("@0.5q D4"), "{text}");
    assert!(text.contains("@250ms E4"), "{text}");
}

#[test]
fn omitted_loop_and_explicit_loop_length_stay_distinct() {
    let source = "@project\n@pattern riff | instrument: piano/acoustic_grand\n  events:\n    C4 q mf\n@track keys | instrument: piano/acoustic_grand\n  clip: riff [2:1 - 6:1]\n  clip: riff [6:1 - 14:1], loop: 4q\n";
    let (project, text) = semantic_round_trip(source);
    let single = project.tracks[0].pattern_clip(0).expect("single pass");
    let looped = project.tracks[0].pattern_clip(1).expect("looped pass");
    assert_eq!(single.loop_quarters, 0.0);
    assert_eq!(looped.loop_quarters, 4.0);
    assert!(
        text.lines()
            .any(|line| line.trim() == "clip: riff [6:1 - 14:1], loop: 4q")
    );
    assert!(
        text.lines()
            .any(|line| line.trim() == "clip: riff [2:1 - 6:1]")
    );
}

#[test]
fn muted_and_unmuted_objects_stay_distinct_and_solo_is_not_serialized() {
    let muted_source = "@project\n@track lead | instrument: synth/lead, mute\n";
    let plain_source = "@project\n@track lead | instrument: synth/lead\n";
    let (muted, muted_text) = semantic_round_trip(muted_source);
    let (plain, plain_text) = semantic_round_trip(plain_source);
    assert!(muted.tracks[0].mix.mute);
    assert!(!plain.tracks[0].mix.mute);
    assert_ne!(muted.tracks[0].mix, plain.tracks[0].mix);
    assert!(
        muted_text
            .lines()
            .any(|line| line == "@track lead | instrument: synth/lead, mute"),
        "{muted_text}"
    );
    assert!(!plain_text.contains(", mute"), "{plain_text}");
    let mut soloed = plain.clone();
    soloed.tracks[0].mix.solo = true;
    soloed.buses.clear();
    let solo_text = serialize(&soloed);
    assert!(!solo_text.contains("solo"), "{solo_text}");
    assert!(
        !parse(&solo_text).expect("solo-less text parses").tracks[0]
            .mix
            .solo
    );
}

#[test]
fn bare_quarter_count_and_unit_bearing_term_keep_authored_spellings() {
    let source = "@project\n@track t | instrument: piano/acoustic_grand\n  @phrase p [1:1 - 9:1]\n    @5 D4 q\n    @5q E4 q\n";
    let (project, text) = semantic_round_trip(source);
    let events = &project.tracks[0].phrases[0].events;
    let authored = |index: usize| {
        events[index]
            .position
            .as_deref()
            .and_then(|position| position.authored_text())
    };
    assert_eq!(events[0].position, events[1].position);
    assert_eq!(authored(0), Some("5"));
    assert_eq!(authored(1), Some("5q"));
    assert!(text.contains("@5 D4"), "{text}");
    assert!(text.contains("@5q E4"), "{text}");
}

#[test]
fn channel_and_ch_share_one_value_and_format_as_ch() {
    let channel_source = "@project\n@track lead | instrument: synth/lead, channel: 3\n  @phrase p [1:1 - 2:1] | channel: 4\n    C4 q\n";
    let ch_source = "@project\n@track lead | instrument: synth/lead, ch: 3\n  @phrase p [1:1 - 2:1] | ch: 4\n    C4 q\n";
    let (from_channel, channel_text) = semantic_round_trip(channel_source);
    let (from_ch, ch_text) = semantic_round_trip(ch_source);
    assert_eq!(from_channel, from_ch);
    assert_eq!(channel_text, ch_text);
    assert_eq!(from_channel.tracks[0].channel, Some(3));
    assert_eq!(from_channel.tracks[0].phrases[0].channel, Some(4));
    assert!(!channel_text.contains("channel:"), "{channel_text}");
    assert!(channel_text.contains("ch: 3"), "{channel_text}");
    assert!(channel_text.contains("ch: 4"), "{channel_text}");
}

#[test]
fn create_from_and_state_are_independent_authored_keys() {
    let source = "@project\n@preset soft_pluck | source: vst3, plugin: \"vst3.Example Synth\"\n  create_from: native(\"Factory/Plucks/Soft Pluck\")\n  state: \"resources/presets/soft_pluck.ocstate\"\n";
    let (project, text) = semantic_round_trip(source);
    assert!(project.presets[0].create_from.is_some());
    assert_eq!(
        project.presets[0].state.as_deref(),
        Some("resources/presets/soft_pluck.ocstate")
    );
    assert!(text.contains("create_from: native("));
    assert!(text.contains("state: \"resources/presets/soft_pluck.ocstate\""));
}

#[test]
fn labelled_effects_stay_distinct_from_unlabelled_effects() {
    let source = "@project\n@track lead | instrument: synth/lead\n  effects:\n    - eq: low_shelf=-3dB\n    - duck | eq: low_shelf=-3dB\n";
    let (project, text) = semantic_round_trip(source);
    assert_eq!(project.tracks[0].effects[0].label, None);
    assert_eq!(project.tracks[0].effects[1].label.as_deref(), Some("duck"));
    assert!(
        text.lines()
            .any(|line| line.trim() == "- eq: low_shelf=-3dB")
    );
    assert!(
        text.lines()
            .any(|line| line.trim() == "- duck | eq: low_shelf=-3dB")
    );
}

#[test]
fn named_and_anonymous_placements_stay_distinct_without_inferred_groups() {
    let source = "@project\n@pattern riff | instrument: piano/acoustic_grand\n  events:\n    C4 q mf\n@track keys | instrument: piano/acoustic_grand\n  clip: riff [2:1 - 6:1], id: lead_a\n  clip: riff [6:1 - 10:1]\n";
    let (project, text) = semantic_round_trip(source);
    let named = project.tracks[0].pattern_clip(0).expect("named clip");
    let anonymous = project.tracks[0].pattern_clip(1).expect("anonymous clip");
    assert_eq!(named.id.as_deref(), Some("lead_a"));
    assert_eq!(anonymous.id, None);
    assert!(project.groups.is_empty());
    assert!(
        text.lines()
            .any(|line| line.trim() == "clip: riff [2:1 - 6:1], id: lead_a")
    );
    assert!(
        text.lines()
            .any(|line| line.trim() == "clip: riff [6:1 - 10:1]")
    );
}
