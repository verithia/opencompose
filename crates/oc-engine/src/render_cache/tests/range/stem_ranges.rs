//! Exact track windows on the offline block graph.

use super::*;

#[test]
fn stem_windows_match_full_taps_across_blocks_and_pad_the_tail() {
    let project = sustained_project();
    let font = Path::new("unused.sf2");
    let mut reference = RenderCache::new();
    reference.capture_export_stems();
    let full = reference
        .render_full(&project, font, 8000, &mut HashMap::new())
        .unwrap();
    let end = full.len() / 2;
    let taps = &reference.stems().unwrap().tracks;
    let mut cache = RenderCache::new();
    for start in [0, 7813, end - 92, end + 5] {
        let request = RangeRenderRequest {
            start_sample: start as u64,
            end_sample: start as u64 + 2051,
            tracks: None,
            stems: true,
        };
        let (range, timing, clocks) = cache
            .render_synchronized_range(&project, font, 8000, &mut HashMap::new(), request)
            .unwrap();
        assert_eq!(timing.program_end_frame + timing.tail_frames, end as u64);
        assert_eq!(clocks.len(), taps.len());
        assert_eq!(range.stems.len(), taps.len());
        let compare = |audio: &[f32], source: &[f32]| {
            assert_eq!(audio.len(), 4102);
            for (i, &sample) in audio.iter().enumerate() {
                assert_eq!(
                    sample,
                    source.get(start * 2 + i).copied().unwrap_or_default(),
                    "at {start} + {i}/2"
                );
            }
        };
        compare(&range.audio, &full);
        for (i, name, samples) in range.stems {
            assert_eq!(name, taps[i].0);
            compare(&samples, &taps[i].1);
        }
        assert!(!cache.has_master_audio());
    }
}

#[test]
fn stem_window_budget_charges_requested_frames_even_past_the_program() {
    let project = sustained_project();
    let mut cache = RenderCache::new();
    cache.mix_pcm_budget = crate::render_memory::PcmBudget::with_limit(2 * 1024 * 1024);
    let mut render = |start_sample, frames| {
        cache.render_range(
            &project,
            Path::new("unused.sf2"),
            8000,
            &mut HashMap::new(),
            RangeRenderRequest {
                start_sample,
                end_sample: start_sample + frames,
                stems: true,
                tracks: None,
            },
        )
    };
    assert!(
        render(100_000, 100_000)
            .unwrap_err()
            .contains("PCM buffer budget")
    );
    let window = render(8190, 2000).unwrap();
    assert_eq!(window.stems.len(), 2);
    assert!(window.audio.iter().any(|s| s.abs() > 0.001));
}

#[test]
fn synchronized_stem_window_keeps_sidechain_history_and_both_latency_origins() {
    let mut project = sustained_project();
    let routing = oc_dsl::parse(r#"@project
@bus ducked
  effects:
    - compression: threshold=-24dB, ratio=4:1, attack=2ms, release=80ms, lookahead=4ms, sidechain=high
@master
  effects:
    - limiter: lookahead=6ms
"#).unwrap();
    project.buses = routing.buses;
    project.master = routing.master;
    project.tracks[0].mix.output = Some("ducked".into());
    project.tracks[0].mix.latency_offset = 12;
    let mut reference = RenderCache::new();
    reference.capture_export_stems();
    let font = Path::new("unused.sf2");
    let full = reference
        .render_full(&project, font, 8000, &mut HashMap::new())
        .unwrap();
    // A bounded stem print with nonzero upstream latency must not be
    // reused at the authored origin, even for exactly the same interval.
    let mut cached = RenderCache::new();
    let mut request = RangeRenderRequest {
        start_sample: 200,
        end_sample: 600,
        tracks: None,
        stems: true,
    };
    cached
        .render_range(&project, font, 8000, &mut HashMap::new(), request.clone())
        .unwrap();
    assert!(cached.has_bounded_range());
    cached.set_range_origin(RangeOrigin::Project);
    request.stems = false;
    assert!(
        !cached
            .render_range(&project, font, 8000, &mut HashMap::new(), request)
            .unwrap()
            .cache_hit
    );
    // Process a full block before the first capture so the window crosses
    // from the parallel prefix schedule into the tap path.
    let start = crate::render_memory::BLOCK_FRAMES + 1;
    for origin in [RangeOrigin::OfflineFile, RangeOrigin::Project] {
        let mut cache = RenderCache::new();
        cache.set_range_origin(origin);
        cache.set_worker_options(crate::render_parallel::RenderWorkerOptions::new(
            2usize.try_into().unwrap(),
        ));
        let (output, timing, clocks) = cache
            .render_synchronized_range(
                &project,
                font,
                8000,
                &mut HashMap::new(),
                RangeRenderRequest {
                    start_sample: start as u64,
                    end_sample: start as u64 + 1920,
                    tracks: None,
                    stems: true,
                },
            )
            .unwrap();
        assert!(timing.master_insert_latency_frames > 0);
        assert!(timing.pre_master_alignment_frames > 0);
        let compare = |audio: &[f32], source: &[f32], trim: u32| {
            let start = 2 * (start + trim as usize);
            let peak = audio
                .iter()
                .zip(&source[start..start + 3840])
                .map(|(a, b)| (a - b).abs())
                .fold(0.0f32, f32::max);
            assert_eq!(audio.len(), 3840);
            assert!(peak <= 1e-6, "peak error {peak}");
        };
        compare(&output.audio, &full, timing.pre_master_alignment_frames);
        for (i, _, samples) in output.stems {
            compare(
                &samples,
                &reference.stems().unwrap().tracks[i].1,
                clocks[i].tap_trim_frames,
            );
        }
        assert!(!cache.has_master_audio());
    }
}

#[test]
fn a_late_stem_window_reuses_only_its_covered_mix_on_the_same_clock() {
    let project = sustained_project();
    let mut cache = RenderCache::new();
    let mut render = |start_sample, end_sample, stems| {
        cache
            .render_range(
                &project,
                Path::new("unused.sf2"),
                8000,
                &mut HashMap::new(),
                RangeRenderRequest {
                    start_sample,
                    end_sample,
                    stems,
                    tracks: None,
                },
            )
            .unwrap()
    };
    let capture = render(8205, 12401, true);
    let hit = render(8208, 8408, false);
    assert!(hit.cache_hit);
    assert_eq!(hit.audio, capture.audio[6..406]);
    assert!(!render(8204, 8408, false).cache_hit);
}

#[test]
fn track_window_collects_dependency_evidence_across_source_batches() {
    use std::fmt::Write;
    let root = tempfile::tempdir().unwrap();
    window_sample(root.path(), 8000, 0.2, 0);
    let mut source = String::from(
        r#"@project
  tempo: 120
@preset sampler | source: builtin, plugin: "builtin.sampler"
  params: {sampler.sample_file: "voice.wav"}
"#,
    );
    // The full track outputs alone exceed this budget. Each distinct
    // performance references the same media in two distant sections.
    for i in 0..12 {
        writeln!(
            source,
            "@clip line{i}
  - voice | preset: sampler
    @0 C4 1q
    @{} E4 1q
@track row{i}
  clip: line{i} [0 - 32q]",
            i + 16
        )
        .unwrap();
    }
    let mut cache = RenderCache::new();
    cache.set_resource_root(Some(root.path().into()));
    cache.mix_pcm_budget = crate::render_memory::PcmBudget::with_limit(4 * 1024 * 1024);
    let ((output, _, clocks, _), proof) = synchronized_sample_proof(&mut cache, &source, 2000);
    assert_eq!(
        (clocks.len(), output.stems.len(), proof.tracks.len()),
        (12, 12, 12)
    );
    assert!(proof.master.deterministic, "{:?}", proof.master.issues);
    assert_eq!(proof.master.media.len(), 1);
    for (i, _, samples) in output.stems {
        assert_eq!(samples.len(), 4000);
        assert!(samples.iter().any(|v| v.abs() > 0.001));
        assert_eq!(proof.tracks[i], proof.master);
    }
    assert!(!cache.has_master_audio());
}
