#[test]
fn stem_publication_success_reuses_mix_bytes_and_preserves_unrelated_files() {
    let project = builtin_project(220);
    let export = super::StemsExport {
        mix: vec![0.1; 256],
        stems: Vec::new(),
        sample_rate: 8000,
        loudness: None,
    };
    let root = tempfile::tempdir().unwrap();
    let dir = root.path().join("stems");
    std::fs::create_dir(&dir).unwrap();
    std::fs::write(dir.join("unrelated"), b"keep").unwrap();
    let standalone = root.path().join("opening.wav");
    std::fs::write(&standalone, b"previous").unwrap();
    let receipt = super::write_stems_export_batch(
        &project,
        &dir,
        "small",
        &export,
        default_spec(8000),
        super::StemPublicationOptions {
            manifest: super::StemManifestOptions {
                analyze_levels: false,
            },
            mix_output: Some(&standalone),
        },
    )
    .unwrap();
    assert_eq!(
        std::fs::read(&standalone).unwrap(),
        std::fs::read(dir.join("small-mix.wav")).unwrap()
    );
    assert_eq!(std::fs::read(dir.join("unrelated")).unwrap(), b"keep");
    assert!(receipt.manifest.is_file());
    assert!(receipt.mix_report.pre_clamp_peak_dbfs < 0.0);
    assert_eq!(std::fs::read_dir(root.path()).unwrap().count(), 2);
    assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 3);
    let internal_mix = dir.join("small-mix.wav");
    let previous_mix = std::fs::read(&internal_mix).unwrap();
    super::write_stems_export_batch(
        &project,
        &dir,
        "small",
        &export,
        default_spec(8000),
        super::StemPublicationOptions {
            manifest: super::StemManifestOptions {
                analyze_levels: false,
            },
            mix_output: Some(&internal_mix),
        },
    )
    .unwrap();
    assert_eq!(std::fs::read(internal_mix).unwrap(), previous_mix);
    assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 3);
}

#[test]
fn stem_publication_late_headroom_failure_preserves_all_previous_outputs() {
    let project = builtin_project(220);
    let export = super::StemsExport {
        mix: vec![0.1; 256],
        stems: [("good", 0.2), ("bad", 3.0)]
            .into_iter()
            .map(|(name, value)| super::StemExportBuffer {
                name: name.into(),
                role: super::StemRole::Bus,
                samples: vec![value; 256],
                output: Some("master".into()),
                mix_sum_member: true,
            })
            .collect(),
        sample_rate: 8000,
        loudness: None,
    };
    let root = tempfile::tempdir().unwrap();
    let dir = root.path().join("stems");
    std::fs::create_dir(&dir).unwrap();
    let previous = [
        ("small-mix.wav", b"old mix".as_slice()),
        ("small-bus-good.wav", b"old stem"),
        ("stems.json", b"old manifest"),
        ("unrelated.txt", b"keep"),
    ];
    for (name, bytes) in previous {
        std::fs::write(dir.join(name), bytes).unwrap();
    }
    let standalone = root.path().join("opening.wav");
    std::fs::write(&standalone, b"old standalone").unwrap();
    for target in [&dir, &root.path().join("new-stems")] {
        let result = super::write_stems_export_batch(
            &project,
            target,
            "small",
            &export,
            default_spec(8000),
            super::StemPublicationOptions {
                manifest: super::StemManifestOptions {
                    analyze_levels: false,
                },
                mix_output: Some(&standalone),
            },
        );
        assert!(result.err().unwrap().contains("export refused"));
        assert_eq!(std::fs::read(&standalone).unwrap(), b"old standalone");
        for (name, bytes) in previous {
            assert_eq!(std::fs::read(dir.join(name)).unwrap(), bytes);
        }
        assert!(!root.path().join("new-stems").exists());
        assert_eq!(std::fs::read_dir(root.path()).unwrap().count(), 2);
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), previous.len());
    }
}

#[test]
fn selective_stems_reject_unknown_bus_before_host_or_asset_preparation() {
    let mut project = builtin_project(220);
    project.presets[0].source = Some("vst2".into());
    project.presets[0].plugin = Some("definitely-unavailable-native-device".into());
    let result = super::render_with_selected_stems_with_options(
        &project,
        Path::new("missing.sf2"),
        &mut HashMap::new(),
        super::RenderOptions::new(8000, Default::default()),
        crate::graph::StemCaptureSelection {
            tracks: false,
            buses: Some(vec!["missing".into()]),
            pre_master: false,
        },
    );
    assert_eq!(
        result.unwrap_err().to_string(),
        "stem bus 'missing' does not exist"
    );
}

#[test]
fn selective_stems_render_only_requested_taps_and_optional_manifest_analysis() {
    let mut project = builtin_project(220);
    project.tracks[0].mix.output = Some("first".into());
    project.buses = serde_json::from_value(serde_json::json!([
        {"name":"first", "routes":["second"], "effects":[]},
        {"name":"second", "routes":["master"], "effects":[]},
    ]))
    .unwrap();
    let options = || super::RenderOptions::new(8000, Default::default());
    let full = super::render_with_stems_with_options(
        &project,
        Path::new("unused.sf2"),
        &mut HashMap::new(),
        options(),
    )
    .unwrap();
    let selected = super::render_with_selected_stems_with_options(
        &project,
        Path::new("unused.sf2"),
        &mut HashMap::new(),
        options(),
        crate::graph::StemCaptureSelection {
            tracks: false,
            buses: Some(vec!["second".into(), "second".into()]),
            pre_master: true,
        },
    )
    .unwrap();
    assert_eq!(selected.mix, full.mix);
    assert_eq!(selected.stems.len(), 2);
    let bus = selected
        .stems
        .iter()
        .find(|stem| stem.role == super::StemRole::Bus)
        .unwrap();
    assert_eq!(
        bus.samples,
        full.stems
            .iter()
            .find(|stem| stem.name == "second")
            .unwrap()
            .samples
    );
    assert!(bus.mix_sum_member);
    let pre_master = selected
        .stems
        .iter()
        .find(|stem| stem.role == super::StemRole::PreMaster)
        .unwrap();
    assert_eq!(pre_master.samples, selected.mix);
    assert!(!pre_master.mix_sum_member);
    let dir = tempfile::tempdir().unwrap();
    let path = super::write_stems_export_with_options(
        &project,
        dir.path(),
        "small",
        &selected,
        default_spec(8000),
        super::StemManifestOptions {
            analyze_levels: false,
        },
    )
    .unwrap();
    let manifest: serde_json::Value =
        serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
    assert_eq!(manifest["stems"].as_array().unwrap().len(), 2);
    assert!(manifest["mix"]["integrated_lufs"].is_null());
    assert!(manifest["mix"]["peak_dbfs"].is_null());
    assert!(manifest["stems"][0]["rms_dbfs"].is_null());
    assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 4);
}

#[test]
fn dormant_detector_stems_preserve_distinct_output_ports() {
    let project = oc_dsl::authored::parse(
        r#"@project
  tempo: 120
@preset tone | source: builtin, plugin: "builtin.test_tone"
  params: {frequency: 200, amplitude: 0.25}
@preset target | source: vst3, plugin: "unused"
  effects:
    out(2):
      - compression: ratio=2:1
    out(3):
      - compression: ratio=2:1
@clip drum
  - i | preset: target
    @0 C4 q
  - i.out2
  - i.out3
@bus key | routes: [clip(drum).i.out(out2).fx1.sidechain1, clip(drum).i.out(out3).fx1.sidechain1]
@clip source
  - i | preset: tone, routes: [key]
    @0 C4 q

@track row
  clip: source [0q - 1q]
"#,
    )
    .unwrap();
    let (score, groups) = super::StemGroups::lower(&project, &Default::default()).unwrap();
    let export = super::render_with_stem_groups(
        &score,
        Path::new("unused.sf2"),
        &mut HashMap::new(),
        super::RenderOptions::new(8000, Default::default()),
        Default::default(),
        Some(&groups),
    )
    .unwrap();
    let key = export.stems.iter().find(|stem| stem.name == "key").unwrap();
    assert!(key.samples.iter().any(|sample| sample.abs() > 0.01));
    let taps: Vec<_> = key.output.as_deref().unwrap().split(',').collect();
    assert_eq!(taps.len(), 2);
    assert_ne!(taps[0], taps[1]);
    for name in taps {
        let detector = export.stems.iter().find(|stem| stem.name == name).unwrap();
        assert_eq!(detector.samples, key.samples);
        assert!(!detector.mix_sum_member);
    }
    assert!(export.mix.iter().all(|sample| *sample == 0.0));
}

#[test]
fn offline_pcm_budget_rejects_non_spillable_fanout_and_keeps_short_auditions() {
    use std::fmt::Write;

    let mut document = String::from(
        r#"@project
  tempo: 120
@preset tone | source: builtin, plugin: "builtin.test_tone"
  params: {frequency: 200, amplitude: 0.25}
  effects:
    - distortion: drive=25%, mix=0%
@clip c
  - i | preset: tone
    @0 C4 q
@track row
"#,
    );
    for start in (0..16).map(|placement| placement * 300) {
        writeln!(document, "  clip: c [{start}q - {}q]", start + 1).unwrap();
    }
    let project = oc_dsl::authored::parse(&document).unwrap();
    let (mut score, groups) = super::StemGroups::lower(&project, &Default::default()).unwrap();
    // Authored output inserts lower to mixer buses, which can run in blocks.
    // Exercise a real track insert that requires the resident source pass.
    let distortion = score
        .buses
        .iter()
        .flat_map(|bus| &bus.effects)
        .find(|fx| fx.effect_type == oc_dsl::ast::EffectType::Distortion)
        .unwrap()
        .clone();
    score.tracks[0].effects.push(distortion);
    let unused = Path::new("unused.sf2");
    let sample_rate = 8000;
    let mut cache = crate::render_cache::RenderCache::new();
    let mut plugins = HashMap::new();
    for error in [
        cache
            .render_full(&score, unused, sample_rate, &mut plugins)
            .map(|_| ())
            .unwrap_err(),
        super::render_to_buffer_per_track(&score, unused, sample_rate)
            .map(|_| ())
            .unwrap_err(),
        super::render_with_stem_groups(
            &score,
            unused,
            &mut plugins,
            super::RenderOptions::new(sample_rate, Default::default()),
            Default::default(),
            Some(&groups),
        )
        .map(|_| ())
        .unwrap_err()
        .to_string(),
    ] {
        assert!(error.contains("PCM buffer budget"), "{error}");
    }
    assert!(cache.master_buffer().is_none());
    let range = cache
        .render_solo_window(
            &score,
            unused,
            sample_rate,
            &mut plugins,
            crate::render_cache::RangeRenderRequest {
                start_sample: 0,
                end_sample: 800,
                tracks: Some(vec![0]),
                stems: false,
            },
        )
        .unwrap();
    assert_eq!(range.audio.len(), 1600);
    assert!(range.audio.iter().any(|sample| sample.abs() > 0.01));
}

#[test]
fn offline_pcm_budget_counts_selected_physical_stem_taps() {
    use crate::render_memory::PcmBudget;

    let project = builtin_project(220);
    let graph =
        super::AudioGraph::try_from_project_with_source_latencies(&project, 8000, &[]).unwrap();
    let frames = 64 * 1024 * 1024;
    let mut capture = crate::graph::StemCapture {
        capture_master_inputs: false,
        ..Default::default()
    };
    let admit = |capture: &crate::graph::StemCapture| {
        let mut memory = PcmBudget::default();
        memory.stereo(frames, 1)?;
        graph.admit_offline_pcm(&mut memory, frames, Some(capture))
    };
    assert!(admit(&capture).is_err());
    capture.selection.tracks = false;
    admit(&capture).unwrap();
}

#[test]
fn bus_scratch_counts_shared_destinations_once_and_skips_master_returns() {
    use crate::graph::{BusNode, EffectChain};
    use crate::render_memory::PcmBudget;
    let mut graph =
        super::AudioGraph::try_from_project_with_source_latencies(&builtin_project(220), 8000, &[])
            .unwrap();
    for name in ["a", "b", "sum"] {
        graph.bus_chains.insert(
            name.into(),
            BusNode {
                chain: EffectChain::new(),
                buffer: vec![],
                routes: vec![],
                gain: 1.0,
                audible: true,
            },
        );
    }
    let admit = |graph: &super::AudioGraph, spans: usize| {
        graph.admit_offline_pcm(&mut PcmBudget::with_limit(spans * 8), 1, None)
    };
    // Three bus buffers plus master, route source and routed audio.
    admit(&graph, 6).unwrap();
    for name in ["a", "b"] {
        graph
            .bus_chains
            .get_mut(name)
            .unwrap()
            .routes
            .push("sum".into());
        assert!(admit(&graph, 6).is_err());
        admit(&graph, 7).unwrap();
    }
}

#[test]
fn offline_prepared_blocks_match_the_whole_graph_across_a_short_final_block() {
    use oc_dsl::ast::{Effect, EffectType, ParamValue};
    let mut project = builtin_project(220);
    project.tracks[0].effects.push(Effect {
        label: None,
        effect_type: EffectType::StereoWidth,
        params: vec![("amount".into(), ParamValue::Percentage(0.0))],
        bypass: false,
        sidechain_source: None,
    });
    let graph =
        || super::AudioGraph::try_from_project_with_source_latencies(&project, 8000, &[]).unwrap();
    let size = crate::render_memory::BLOCK_FRAMES;
    let frames = size * 2 + 17;
    let transport = crate::render_cache::project_transport(&project, 0, 8000);
    let mut sources = vec![(0..frames * 2).map(|i| (i % 19) as f32 / 32.0).collect()];
    let expected = graph().mix_with_transport(&mut sources.clone(), Some(transport.clone()));
    let mut prepared = graph();
    prepared.prepare(size).unwrap();
    let actual =
        super::mix_offline_blocks(&mut prepared, &mut sources, frames * 2, Some(&transport))
            .unwrap();
    assert_eq!(expected, actual);
}

#[test]
fn two_compressors_share_one_published_key_but_need_two_alignment_buffers() {
    use crate::render_memory::PcmBudget;
    use oc_dsl::ast::{Effect, EffectType};
    let mut project = builtin_project(220);
    let mut keyed = project.tracks[0].clone();
    keyed.name = "keyed".into();
    keyed.effects = vec![
        Effect {
            label: None,
            effect_type: EffectType::Compression,
            params: vec![],
            bypass: false,
            sidechain_source: Some(project.tracks[0].name.clone())
        };
        2
    ];
    project.tracks.push(keyed);
    let graph =
        super::AudioGraph::try_from_project_with_source_latencies(&project, 8000, &[]).unwrap();
    // A stereo frame for the master, one tap, and two insert buffers.
    assert!(
        graph
            .admit_offline_pcm(&mut PcmBudget::with_limit(31), 1, None)
            .is_err()
    );
    graph
        .admit_offline_pcm(&mut PcmBudget::with_limit(32), 1, None)
        .unwrap();
}
