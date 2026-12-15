use super::*;

fn pattern_project() -> Project {
    oc_dsl::parse(
        r#"@project
@pattern riff | instrument: synth/lead
  events:
    @0 C4 q mf
@track lead | instrument: synth/lead
  clip: riff [1:1 - 2:1]
"#,
    )
    .unwrap()
}

#[test]
fn source_lane_planning_does_not_add_an_empty_base_beside_pattern_clips() {
    let project = pattern_project();
    let (lanes, targets) = split_source_lanes(&project).unwrap();
    assert_eq!(targets, vec![0]);
    assert_eq!(lanes.tracks.len(), 1);
    assert_eq!(lanes.tracks[0].pattern_clip_count(), 1);
}

#[test]
fn source_lane_planning_preserves_track_notes_alongside_a_pattern() {
    let mut project = pattern_project();
    let notes = oc_dsl::parse("@project\n@track notes | instrument: synth/lead\n  @phrase held [1:1 - 2:1]\n    E4 w mf\n").unwrap();
    project.tracks[0].phrases = notes.tracks[0].phrases.clone();
    let (lanes, targets) = split_source_lanes(&project).unwrap();
    assert_eq!(targets, vec![0, 0]);
    assert_eq!(
        lanes
            .tracks
            .iter()
            .map(|track| track.phrases.len())
            .sum::<usize>(),
        1
    );
    assert_eq!(
        lanes
            .tracks
            .iter()
            .map(|track| track.pattern_clip_count())
            .sum::<usize>(),
        1
    );
}

#[test]
fn source_lane_planning_keeps_inline_patterns_and_empty_live_input_sources() {
    let mut project = pattern_project();
    let pattern = project.patterns[0].clone();
    project.tracks[0]
        .clips
        .set_pattern_clips(std::iter::empty());
    project.tracks[0].inline_patterns.push(pattern);
    let (lanes, targets) = split_source_lanes(&project).unwrap();
    assert_eq!(targets, vec![0]);
    assert_eq!(lanes.tracks[0].inline_patterns.len(), 1);
    project.tracks[0].inline_patterns.clear();
    let (lanes, targets) = split_source_lanes(&project).unwrap();
    assert_eq!(targets, vec![0]);
    assert_eq!(lanes.tracks.len(), 1);
}

#[test]
fn streaming_and_offline_share_the_exact_source_plan() {
    let mut project = pattern_project();
    let second = project.tracks[0].pattern_clip(0).unwrap().clone();
    project.tracks[0].push_pattern_clip(second);
    project.patterns[0].preset = Some("oc_default_pad".into());
    project.patterns[0].instrument = oc_dsl::ast::InstrumentPath::new("unknown", "unknown");
    let inline = project.patterns[0].clone();
    project.tracks[0].inline_patterns.push(inline);
    let inserts = oc_dsl::parse(
        "@project\n@track fx | instrument: synth/lead\n  effects:\n    - gain: factor=0.5\n",
    )
    .unwrap()
    .tracks
    .remove(0)
    .effects;
    project.patterns[0].effects = inserts.clone();
    project.tracks[0].effects = inserts;
    let expected = oc_engine::source_lanes::plan(&project).unwrap();
    let (actual, targets) = split_source_lanes(&project).unwrap();
    assert_eq!(actual, *expected.tracks());
    assert_eq!(targets, expected.targets);
    assert_eq!(actual.tracks.len(), 3);
    assert_eq!(actual.tracks[0].instrument, project.tracks[0].instrument);
    assert_eq!(actual.tracks[0].preset, project.tracks[0].preset);
}

#[test]
fn shared_output_planning_coalesces_compatible_placements_and_rejects_conflicting_inserts() {
    let mut project = pattern_project();
    project.tracks[0].output_pair = Some(0);
    let clip = project.tracks[0].pattern_clip(0).unwrap().clone();
    project.tracks[0].push_pattern_clip(clip);
    let (actual, targets) = split_source_lanes(&project).unwrap();
    let expected = oc_engine::source_lanes::plan(&project).unwrap();
    assert_eq!(actual, *expected.tracks());
    assert_eq!(targets, vec![0]);
    assert_eq!(actual.tracks[0].pattern_clip_count(), 2);
    let mut different = project.patterns[0].clone();
    different.name = "different".into();
    different.effects = oc_dsl::parse(
        "@project\n@track fx | instrument: synth/lead\n  effects:\n    - gain: factor=0.5\n",
    )
    .unwrap()
    .tracks
    .remove(0)
    .effects;
    project.patterns.push(different);
    project.tracks[0].pattern_clip_mut(1).unwrap().pattern = "different".into();
    let live = split_source_lanes(&project).unwrap_err();
    let offline = oc_engine::source_lanes::plan(&project).unwrap_err();
    assert_eq!(live, offline);
    assert!(live.contains("Unsupported source chain") && live.contains("separate presets"));
}

#[test]
fn streamed_instrument_tail_extends_only_from_its_own_last_event() {
    use oc_host::vst3_instance::{PreparedVst3Instance, test_support::fake_instance_with_buses};

    let rate = 8_000;
    let project = oc_dsl::parse(
        r#"@project
  tempo: 120
@preset tone
  source: builtin
  plugin: "builtin.test_tone"
@track release | preset: tone, instrument: synth/lead
  @phrase p [1:1 - 2:1]
    C4 q mf
@track later | preset: tone, instrument: synth/lead
  @phrase p [2:1 - 3:1]
    E4 q mf
"#,
    )
    .unwrap();
    let mut state = RenderState::new(rate);
    state.load_project(&project, PathBuf::new()).unwrap();
    let previous_end = state.total_frames;
    let event_end = state.events[*state.events_by_track[0].last().unwrap()].time_samples;
    let (processor, control) = fake_instance_with_buses(1, 0, CHUNK_FRAMES as u32);
    control.tail_samples.store(6 * rate, Ordering::Relaxed);
    state.renderers[0] = SmartSource::new(
        BlockSource::Vst3(PreparedVst3Instance::from_fixture(processor)),
        rate,
        false,
    );
    state.extend_instrument_horizon().unwrap();

    let expected_end = event_end + u64::from(6 * rate);
    assert!(expected_end > previous_end);
    assert_eq!(state.total_frames, expected_end);
    assert_eq!(state.playback_end(), expected_end);
    state.play_end_frame = Some(previous_end);
    assert_eq!(state.playback_end(), previous_end);
}

const PREPARED_PATTERNS: &str = r#"@project
  tempo: 120
@preset tone
  source: builtin
  plugin: "builtin.test_tone"
  params: {frequency: 220, amplitude: 0.4}
@preset high
  source: builtin
  plugin: "builtin.test_tone"
  params: {frequency: 440, amplitude: 0.4}
@pattern riff | preset: tone, instrument: synth/lead
  events:
    @0 C4 q mf
@track lead | instrument: synth/lead
  clip: riff [1:1 - 1:2]
"#;

#[test]
fn prepared_split_lanes_match_staged_pcm_without_allocating() {
    let score = format!("{PREPARED_PATTERNS}  @phrase base [1:1 - 2:1]\n    C3 w mf\n");
    let mut project = oc_dsl::parse(&score).unwrap();
    project.tracks[0].preset = Some("high".into());
    project.properties.tempo_map = oc_dsl::parse("@project\n  tempo: 120\n    @1:2 90\n")
        .unwrap()
        .properties
        .tempo_map;
    let mut scheduled = RenderState::new(8_000);
    scheduled.block_workers =
        Some(oc_engine::block_workers::BlockWorkers::new(2, "ocp-test-split", || {}).unwrap());
    scheduled.load_project(&project, PathBuf::new()).unwrap();
    assert_eq!(scheduled.source_tracks, [0, 0]);
    let mut staged = RenderState::new(8_000);
    staged.load_project(&project, PathBuf::new()).unwrap();

    let mut actual = Vec::with_capacity(CHUNK_FRAMES * 2);
    for frames in [31, CHUNK_FRAMES, 123, 127, CHUNK_FRAMES] {
        let expected = staged.render_chunk(frames);
        let operations = crate::test_alloc::operations(|| {
            scheduled.render_chunk_into(frames, &mut actual);
        });
        assert_eq!(operations, 0);
        assert_eq!(actual, expected);
    }
    assert!(actual.iter().any(|sample| sample.abs() > 1e-5));
}

#[test]
fn hot_added_split_sources_keep_the_single_track_score() {
    let score = format!("{PREPARED_PATTERNS}  clip: riff [1:2 - 1:3]\n");
    let project = oc_dsl::parse(&score).unwrap();
    let sample_rate = 8_000;
    let added = build_lanes(
        &project,
        &[0],
        PathBuf::new().as_path(),
        sample_rate,
        &AtomicU64::new(0),
        None,
        Default::default(),
    )
    .unwrap();
    let (planned, targets) = split_source_lanes(&project).unwrap();
    assert_eq!(added.len(), 2);
    for ((actual, mut track), target) in added.into_iter().zip(planned.tracks.clone()).zip(targets)
    {
        let mut expected = planned.clone();
        track.mix.volume_db = 0.0;
        track.mix.pan = 0.0;
        track.mix.mute = false;
        track.mix.solo = false;
        expected.tracks = vec![track];
        let settings = InterpretSettings {
            sample_rate,
            ..Default::default()
        };
        let events = interpret::try_interpret(&expected, &settings).unwrap();
        assert_eq!(actual.target, target);
        assert_eq!(actual.events, events);
    }
}

#[test]
fn resolved_source_reuse_keeps_split_lanes_and_restarts_their_audio() {
    let score = format!("{PREPARED_PATTERNS}  clip: riff [1:2 - 1:3]\n");
    let mut edited = oc_dsl::parse(&score).unwrap();
    let mut state = RenderState::new(8_000);
    state.load_project(&edited, PathBuf::new()).unwrap();
    assert_eq!(state.source_tracks, [0, 0]);
    let handles: Vec<_> = state
        .renderers
        .iter()
        .map(SmartSource::instance_id)
        .collect();
    let before = state.render_chunk(256);
    assert!(before.iter().any(|sample| sample.abs() > 0.05));

    edited.patterns[0].events[0].start_beat = 0.125;
    state.load_project(&edited, PathBuf::new()).unwrap();
    assert_eq!(
        state
            .renderers
            .iter()
            .map(SmartSource::instance_id)
            .collect::<Vec<_>>(),
        handles
    );
    assert_eq!(state.instrument_instantiations.load(Ordering::Acquire), 2);
    let mut fresh = RenderState::new(8_000);
    fresh.load_project(&edited, PathBuf::new()).unwrap();
    assert_eq!(state.render_chunk(256), fresh.render_chunk(256));
    let after = state.render_chunk(512);
    assert!(after.iter().any(|sample| sample.abs() > 0.05));
    assert_eq!(after, fresh.render_chunk(512));
}

#[test]
fn resolved_source_reuse_replaces_a_different_pattern_preset_even_with_equal_counts() {
    let mut edited = oc_dsl::parse(PREPARED_PATTERNS).unwrap();
    let mut state = RenderState::new(8_000);
    state.load_project(&edited, PathBuf::new()).unwrap();
    let first = state.renderers[0].instance_id();
    edited.patterns[0].preset = Some("high".into());
    state.load_project(&edited, PathBuf::new()).unwrap();
    assert_ne!(state.renderers[0].instance_id(), first);
    assert_eq!(state.source_specs[0].preset.as_ref().unwrap().name, "high");
    let mut fresh = RenderState::new(8_000);
    fresh.load_project(&edited, PathBuf::new()).unwrap();
    let pcm = state.render_chunk(256);
    assert!(pcm.iter().any(|sample| sample.abs() > 0.05));
    assert_eq!(pcm, fresh.render_chunk(256));
}

#[test]
fn resolved_source_reuse_preserves_the_old_audio_after_a_failed_edit() {
    let original = oc_dsl::parse(PREPARED_PATTERNS).unwrap();
    let mut state = RenderState::new(8_000);
    state.load_project(&original, PathBuf::new()).unwrap();
    let mut reference = RenderState::new(8_000);
    reference.load_project(&original, PathBuf::new()).unwrap();
    assert_eq!(state.render_chunk(256), reference.render_chunk(256));
    let handles: Vec<_> = state
        .renderers
        .iter()
        .map(SmartSource::instance_id)
        .collect();
    let bad = oc_dsl::parse(&format!("{PREPARED_PATTERNS}\n@audio_clip missing [1:1 - 1:2] | track: lead\n  file: \"unavailable.wav\"\n")).unwrap();
    let mut bad = bad;
    let scratch = tempfile::tempdir().unwrap();
    bad.audio_clip_mut(0).unwrap().file = scratch
        .path()
        .join("unavailable.wav")
        .to_str()
        .unwrap()
        .into();
    assert!(state.load_project(&bad, PathBuf::new()).is_err());
    assert_eq!(
        state
            .renderers
            .iter()
            .map(SmartSource::instance_id)
            .collect::<Vec<_>>(),
        handles
    );
    assert_eq!(state.instrument_instantiations.load(Ordering::Acquire), 1);
    assert_eq!(state.render_chunk(256), reference.render_chunk(256));
}
