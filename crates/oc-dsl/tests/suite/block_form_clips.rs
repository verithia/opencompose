//! Audio clips: canonical header properties, pitch `st` validation, gain
//! envelope point lines, interpolation sub-block boundaries and warp markers.

use oc_dsl::ast::{ClipGainInterpolation, Project, StretchMode};
use oc_dsl::error::ParseError;
use oc_dsl::{parse, serialize};

const CANONICAL: &str = r#"@project "Clips"
  tempo: 120
  time_signature: 4/4

@audio_clip vox [1:1 - 5:1] | track: tape, file: "media/vox.wav", playlist_lane: 2, offset: 0.25s, stereo_offset: 0.002s, loop: 2s, gain: -3dB, fade_in: 0.005s, fade_out: 1.5s, invert: true, reverse: true, crossfade: 0.01s, gain_envelope_interpolation: linear_amplitude, stretch: 1.25, mode: percussive, bypass_processing: true, tempo_follow: true, pitch: -2st, preserve_formants: true, take_group: "verse", take: 1
  gain_envelope:
    @0.25s -3dB
    @2.0s 0dB

@track tape | instrument: audio/clip
"#;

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
fn audio_clip_header_and_gain_envelope_round_trip_in_canonical_form() {
    let (project, text) = semantic_round_trip(CANONICAL);
    let clip = project.audio_clip(0).expect("audio clip exists");
    assert_eq!(clip.name, "vox");
    assert_eq!(clip.track, "tape");
    assert_eq!(clip.file, "media/vox.wav");
    assert_eq!(clip.playlist_lane.map(|lane| lane.get()), Some(2));
    assert_eq!(clip.offset_seconds, 0.25);
    assert_eq!(clip.stereo_offset_seconds, 0.002);
    assert_eq!(clip.loop_seconds, 2.0);
    assert_eq!(clip.gain_db, -3.0);
    assert_eq!(clip.fade_in_seconds, 0.005);
    assert_eq!(clip.fade_out_seconds, 1.5);
    assert!(clip.invert);
    assert!(clip.reverse);
    assert_eq!(clip.crossfade_seconds, 0.01);
    assert_eq!(
        clip.gain_envelope_interpolation,
        ClipGainInterpolation::LinearAmplitude
    );
    assert_eq!(clip.stretch, 1.25);
    assert_eq!(clip.stretch_mode, StretchMode::Percussive);
    assert!(clip.bypass_processing);
    assert!(clip.tempo_follow);
    assert_eq!(clip.pitch, -2.0);
    assert!(clip.preserve_formants);
    assert_eq!(clip.take_group.as_deref(), Some("verse"));
    assert_eq!(clip.take, Some(1));
    assert_eq!(clip.gain_envelope.len(), 2);
    assert_eq!(clip.gain_envelope[0].gain_db, -3.0);
    assert_eq!(clip.gain_envelope[1].gain_db, 0.0);

    let header = r#"@audio_clip vox [1:1 - 5:1] | track: tape, file: "media/vox.wav", playlist_lane: 2, offset: 0.25s, stereo_offset: 0.002s, loop: 2s, gain: -3dB, fade_in: 0.005s, fade_out: 1.5s, invert: true, reverse: true, crossfade: 0.01s, gain_envelope_interpolation: linear_amplitude, stretch: 1.25, mode: percussive, bypass_processing: true, tempo_follow: true, pitch: -2st, preserve_formants: true, take_group: "verse", take: 1"#;
    assert!(
        text.lines().any(|line| line == header),
        "missing canonical header:\n{text}"
    );
    assert!(
        text.lines().any(|line| line.trim() == "@0.25s -3dB"),
        "{text}"
    );
    assert!(
        text.lines().any(|line| line.trim() == "@2.0s 0dB"),
        "{text}"
    );
}

#[test]
fn gain_envelope_points_do_not_swallow_the_following_parent_property() {
    let source = "@project \"Clips\"\n@audio_clip vox [1:1 - 5:1] | track: tape, file: \"media/vox.wav\"\n  gain_envelope:\n    @0s -3dB\n    @2s 0dB\n  gain_envelope_interpolation: linear_amplitude\n@track tape | instrument: audio/clip\n";
    let (project, text) = semantic_round_trip(source);
    let clip = project.audio_clip(0).expect("audio clip exists");
    assert_eq!(clip.gain_envelope.len(), 2);
    assert_eq!(
        clip.gain_envelope_interpolation,
        ClipGainInterpolation::LinearAmplitude
    );
    assert!(
        text.contains("gain_envelope_interpolation: linear_amplitude"),
        "{text}"
    );
}

#[test]
fn audio_clip_pitch_accepts_semitone_and_cent_units() {
    let source = "@project \"Pitch\"\n@audio_clip a [1:1 - 2:1] | track: tape, file: \"a.wav\", pitch: -7.5st\n@audio_clip b [1:1 - 2:1] | track: tape, file: \"b.wav\", pitch: +5st\n@audio_clip c [1:1 - 2:1] | track: tape, file: \"c.wav\", pitch: -2st+15ct\n@track tape | instrument: audio/clip\n";
    let (project, text) = semantic_round_trip(source);
    assert_eq!(project.audio_clip(0).expect("a").pitch, -7.5);
    assert_eq!(project.audio_clip(1).expect("b").pitch, 5.0);
    let combined = project.audio_clip(2).expect("c").pitch;
    assert!((combined - (-1.85)).abs() < 1e-9, "{combined}");
    assert!(text.contains("pitch: -7.5st"), "{text}");
    assert!(text.contains("pitch: 5st"), "{text}");
    assert!(text.contains("pitch: -1.85st"), "{text}");
}

#[test]
fn audio_clip_pitch_requires_st_with_a_located_hint() {
    let (line, col, message) = syntax_error(
        "@project\n@audio_clip bad [1:1 - 2:1] | track: tape, file: \"a.wav\", pitch: -2\n",
    );
    assert_eq!((line, col), (2, 66));
    assert!(message.contains("st"), "{message}");
}

#[test]
fn gain_envelope_refuses_musical_positions_and_spaced_at_signs() {
    for (source, expected_col) in [
        (
            "@project\n@audio_clip vox [1:1 - 5:1] | track: tape, file: \"vox.wav\"\n  gain_envelope:\n    @1:2 0dB\n",
            7,
        ),
        (
            "@project\n@audio_clip vox [1:1 - 5:1] | track: tape, file: \"vox.wav\"\n  gain_envelope:\n    @ 0s 0dB\n",
            5,
        ),
    ] {
        let (line, col, message) = syntax_error(source);
        assert_eq!((line, col), (4, expected_col), "{message}");
    }
}

#[test]
fn removed_gain_envelope_comma_list_is_refused() {
    let (line, col, message) = syntax_error(
        "@project\n@audio_clip vox [1:1 - 5:1] | track: tape, file: \"vox.wav\"\n  gain_envelope: 0:-3dB, 0.5:-1dB\n",
    );
    assert_eq!((line, col), (3, 18), "{message}");
}

#[test]
fn warp_markers_stay_indented_colon_properties() {
    let source = "@project \"Warp\"\n@audio_clip warped [1:1 - 5:1] | track: tape, file: \"warp.wav\"\n  warp: 0.5s -> 1s\n  warp: 2s -> 2.5s\n@track tape | instrument: audio/clip\n";
    let (project, text) = semantic_round_trip(source);
    let clip = project.audio_clip(0).expect("audio clip exists");
    assert_eq!(clip.warp_markers.len(), 2);
    assert_eq!(clip.warp_markers[0].source_seconds, 0.5);
    assert_eq!(clip.warp_markers[0].target_seconds, 1.0);
    assert_eq!(clip.warp_markers[1].source_seconds, 2.0);
    assert_eq!(clip.warp_markers[1].target_seconds, 2.5);
    assert!(
        text.lines().any(|line| line.trim() == "warp: 0.5s -> 1s"),
        "{text}"
    );
    assert!(
        text.lines().any(|line| line.trim() == "warp: 2s -> 2.5s"),
        "{text}"
    );
}

#[test]
fn muted_audio_clip_state_round_trips_through_generated_text() {
    let mut project =
        parse("@project\n@audio_clip vox [1:1 - 2:1] | track: tape, file: \"a.wav\"\n@track tape | instrument: audio/clip\n")
            .expect("clip parses");
    assert!(!project.audio_clip(0).expect("clip").muted);
    project.audio_clip_mut(0).expect("clip").muted = true;
    let text = serialize(&project);
    let reopened = parse(&text).expect("serialized muted clip parses");
    assert!(reopened.audio_clip(0).expect("clip").muted);
    assert_eq!(serialize(&reopened), text);
}

#[test]
fn pitch_cent_hint_and_nonfinite_values_are_refused() {
    let (line, col, message) = syntax_error(
        "@project\n@audio_clip bad [1:1 - 2:1] | track: tape, file: \"a.wav\", pitch: 15ct\n",
    );
    assert_eq!((line, col), (2, 66));
    assert!(message.contains("0.15st"), "{message}");

    let (line, col, message) = syntax_error(
        "@project\n@audio_clip bad [1:1 - 2:1] | track: tape, file: \"a.wav\", pitch: infst\n",
    );
    assert_eq!((line, col), (2, 66));
    assert!(message.contains("finite"), "{message}");
}

#[test]
fn duplicate_audio_clip_properties_are_refused() {
    for (source, expected_line, expected_col) in [
        (
            "@project\n@audio_clip a [1:1 - 2:1] | track: tape, file: \"a.wav\"\n  file: \"b.wav\"\n",
            3,
            3,
        ),
        (
            "@project\n@audio_clip a [1:1 - 2:1] | track: tape, gain: -3dB, gain: -6dB\n",
            2,
            54,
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
