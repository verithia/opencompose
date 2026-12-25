use super::*;

#[test]
fn offline_spill_matches_resident_hosted_vst2_sources_and_bus_tail() {
    oc_host::application_main::ApplicationMainExecutor::ensure_test_executor().unwrap();

    // The tone and gain fixtures both accept an OCF2 chunk with gain and
    // DC offset. These states set gains below their defaults, without a DC
    // offset that could produce audio independently of the notes.
    let source = r#"@project
  tempo: 120
@preset tone
  source: vst2
  plugin: "test.fixture.vst2.tone"
  params: {vst2_state_hex: "4f4346320000803e00000000"}
@track lead | preset: tone, instrument: keys/piano
  mix: | output: echo
  @phrase lead [1:1 - 2:1]
    C4 8th
@track reply | preset: tone, instrument: keys/piano
  mix: | output: echo
  @phrase reply [1:1 - 2:1]
    E4 8th
@bus echo
  routes: [master]
  effects:
    - plugin("vst2.test.fixture.vst2.gain"): vst2_state_hex="4f4346320000803e00000000"
    - delay: time_l=520ms, time_r=520ms, feedback=0%, mix=100%
"#;
    let project = oc_dsl::parse(source).unwrap();
    let soundfont = Path::new("unused.sf2");
    let rate = 48_000;
    let minimum_seconds = 4.0;
    let mut resident = RenderCache::new();
    resident.set_pattern_previews(false);
    resident.set_minimum_duration(minimum_seconds).unwrap();
    let expected = resident
        .render_full(&project, soundfont, rate, &mut HashMap::new())
        .unwrap();
    assert!(!resident.master_only());

    let block_samples = BLOCK_FRAMES * 2;
    assert!(
        expected[2 * block_samples..3 * block_samples]
            .iter()
            .all(|sample| sample.abs() < 1e-6)
    );
    assert!(
        expected[3 * block_samples..4 * block_samples]
            .iter()
            .any(|sample| sample.abs() > 0.01),
        "the hosted notes must reach the echo after the silent block"
    );

    let mut spilled = RenderCache::new();
    spilled.sample_rate = rate;
    spilled.track_source_latencies = vec![0; project.tracks.len()];
    spilled.track_source_tails = resident.track_source_tails.clone();
    assert!(spilled.can_spool_mix(&project));
    assert!(!eligible(&project));
    let actual = spilled
        .render_spilled_mix(
            &project,
            &project,
            soundfont,
            Plan {
                mix: None,
                program: program::Fixture::new(&project, rate).program(),
                frames: (minimum_seconds * f64::from(rate)) as u64,
                batches: vec![vec![0], vec![1]],
                plugins: &mut HashMap::new(),
                workers: Default::default(),
            },
        )
        .unwrap();
    assert_eq!(expected.len(), actual.len());
    if let Some((index, (expected, actual))) = expected
        .iter()
        .zip(&actual)
        .enumerate()
        .find(|(_, (expected, actual))| expected.to_bits() != actual.to_bits())
    {
        panic!("hosted spill differs at sample {index}: {expected} != {actual}");
    }
}

#[test]
fn mix_only_spill_preserves_a_hosted_bus_that_generates_from_silence() {
    #[cfg(target_os = "macos")]
    oc_host::application_main::ApplicationMainExecutor::ensure_test_executor().unwrap();
    let project = oc_dsl::parse(
        r#"@project
  tempo: 120
@preset tone
  source: builtin
  plugin: "builtin.test_tone"
@track lead | preset: tone, instrument: keys/piano
  @phrase lead [1:1 - 2:1]
    C4 8th
@bus unfed
  routes: [master]
  effects:
    - plugin("vst2.test.fixture.vst2.gain"): vst2_state_hex="4f4346320000003f0000403f"
"#,
    )
    .unwrap();
    let mut cache = RenderCache::new();
    cache.set_pattern_previews(false);
    cache.set_minimum_duration(5.0).unwrap();
    let render = |cache: &mut RenderCache| {
        cache
            .render_full(&project, Path::new("unused.sf2"), 8000, &mut HashMap::new())
            .unwrap()
    };
    let expected = render(&mut cache);
    assert_eq!(cache.cached_count(), 1);
    let tail = 3 * BLOCK_FRAMES * 2..4 * BLOCK_FRAMES * 2;
    assert!(
        expected[tail].iter().all(|sample| sample.abs() > 0.05),
        "the restored DC offset must reach the master with no bus input"
    );

    // Only the mixer budget is reduced. The ordinary source pass still fits.
    cache.mix_pcm_budget = PcmBudget::with_limit(1024 * 1024);
    let actual = render(&mut cache);
    assert!(cache.master_buffer().is_none());
    assert_eq!(cache.cached_count(), 0);
    assert!(
        actual
            .iter()
            .map(|sample| sample.to_bits())
            .eq(expected.iter().map(|sample| sample.to_bits()))
    );
}
