use super::*;

#[test]
fn synchronized_insert_stages_capture_actual_prefixes_on_the_project_clock() {
    let project = oc_dsl::parse(
        r#"@project
  tempo: 120
@preset tone | source: builtin, plugin: "builtin.test_tone"
  params: {frequency: 220, amplitude: 0.2}
@track Lead | preset: tone, instrument: synth/lead_square
  mix: | output: room
  @phrase held [1:1 - 2:1]
    C4 w mf
@bus room
  routes: [return]
  effects:
    - limiter: lookahead=10ms
    - gain: factor=0.5
@bus return
  routes: [master]
  effects:
    - limiter: lookahead=20ms
    - gain: factor=0.5
"#,
    )
    .unwrap();
    let mut cache = RenderCache::new();
    let mut plugins = HashMap::new();
    let font = Path::new("unused.sf2");
    let request = RangeRenderRequest {
        start_sample: 1300,
        end_sample: 3000,
        tracks: None,
        stems: true,
    };
    let buses = ["room".into(), "return".into()];
    let stage = |name: &str, effects| StageTap::Bus {
        name: name.into(),
        effects,
    };
    let stages = [
        StageTap::TrackPreFader(0),
        stage("room", 0),
        stage("room", 1),
        stage("return", 0),
        stage("return", 1),
    ];
    let baseline = RenderCache::new()
        .render_synchronized_range_with_buses(
            &project,
            font,
            8_000,
            &mut plugins,
            request.clone(),
            &buses,
        )
        .unwrap();
    let (capture, dependencies, stages) = cache
        .render_synchronized_range_with_stages(
            &project,
            font,
            8_000,
            &mut plugins,
            request.clone(),
            &buses,
            &stages,
        )
        .unwrap();
    assert_eq!(capture.0.audio, baseline.0.audio);
    assert_eq!(capture.0.stems, baseline.0.stems);
    assert_eq!(capture.1, baseline.1);
    assert_eq!(capture.2, baseline.2);
    assert_eq!(capture.3, baseline.3);
    assert!(
        dependencies.stages.iter().all(|tap| tap.deterministic),
        "{:?}",
        dependencies.stages
    );
    let [source, first_input, first, second_input, second] = stages.as_slice() else {
        panic!("missing requested stages");
    };
    assert_eq!(source.trim_frames, Some(0));
    assert_eq!(first.trim_frames, second_input.trim_frames);
    assert!(first.trim_frames.unwrap() >= 80);
    assert!(second.trim_frames.unwrap() >= first.trim_frames.unwrap() + 160);
    assert_eq!(first_input.samples, capture.0.stems[0].2);
    assert_eq!(second_input.samples, capture.3[0].1);
    assert!(source.samples.iter().any(|sample| sample.abs() > 0.05));
    for (((dry, bus_input), limited), bus) in source
        .samples
        .iter()
        .zip(&first_input.samples)
        .zip(&first.samples)
        .zip(&second_input.samples)
    {
        assert!((dry * std::f32::consts::FRAC_1_SQRT_2 - bus_input).abs() < 1e-6);
        assert!((bus_input - limited).abs() < 1e-6);
        assert!((limited * 0.5 - bus).abs() < 1e-6);
    }

    for taps in [
        vec![stage("room", 3)],
        vec![stage("room", 1), stage("room", 1)],
    ] {
        assert!(
            cache
                .render_synchronized_range_with_stages(
                    &project,
                    font,
                    8_000,
                    &mut plugins,
                    request.clone(),
                    &buses,
                    &taps,
                )
                .is_err()
        );
        assert!(cache.stems().is_none());
    }

    // The graph has no post-insert signal for a muted, non-key track.
    let mut muted = project.clone();
    muted.tracks[0].mix.mute = true;
    let error = cache
        .render_synchronized_range_with_stages(
            &muted,
            font,
            8_000,
            &mut plugins,
            request,
            &[],
            &[StageTap::TrackPreFader(0)],
        )
        .err()
        .unwrap();
    assert!(
        error.contains("does not process the requested synchronized stage"),
        "{error}"
    );
    assert!(cache.stems().is_none());
}
