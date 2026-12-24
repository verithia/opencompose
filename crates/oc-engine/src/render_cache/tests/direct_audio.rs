use super::super::*;

fn window_sample(root: &Path, frames: usize, gain: f32, mono_frames: usize) {
    let mut wav = hound::WavWriter::create(
        root.join("voice.wav"),
        hound::WavSpec {
            channels: 2,
            sample_rate: 8000,
            bits_per_sample: 32,
            sample_format: hound::SampleFormat::Float,
        },
    )
    .unwrap();
    for i in 0..frames {
        let wave = gain * (i as f32 * 0.02).sin();
        wav.write_sample(wave).unwrap();
        wav.write_sample(if i < mono_frames { wave } else { wave * 0.7 })
            .unwrap();
    }
    wav.finalize().unwrap();
}

fn direct_clip_project(early: bool) -> Project {
    // The first 18,000 frames have identical channels. Only the long
    // placement determines whether the shorter one needs stereo balance.
    let (first, last) = if early { (8, 24) } else { (4, 28) };
    let mut project = oc_dsl::authored::parse(&format!(
        r#"@project "Direct clips"
  tempo: 120
@clip voice | sample: "voice.wav"
@track tape
  clip: voice [0q - {first}q]
  clip: voice [12q - 16q]
  clip: voice [20q - {last}q]
@master | vol: -3dB"#
    ))
    .unwrap()
    .lower()
    .unwrap();
    project.tracks[0].mix.pan = 0.35;
    project
}

#[test]
fn direct_clip_windows_keep_early_stereo_proof_and_mix_only_the_suffix() {
    let root = tempfile::tempdir().unwrap();
    window_sample(root.path(), 32_000, 0.25, 18_000);
    let mut project = direct_clip_project(true);
    let mut reference = RenderCache::new();
    reference.set_resource_root(Some(root.path().into()));
    let full = reference
        .render_full(&project, Path::new("unused.sf2"), 8000, &mut HashMap::new())
        .unwrap();
    let mut cache = RenderCache::new();
    cache.set_resource_root(Some(root.path().into()));
    for (start, end) in [(50_123, 53_456), (50_123, 53_456), (1_000, 11_100)] {
        let before = cache.render_counters();
        let result = sample_window(&mut cache, &project, start, end).unwrap();
        let after = cache.render_counters();
        assert!(result.audio.iter().any(|s| s.abs() > 0.01));
        assert_eq!(result.audio, full[start as usize * 2..end as usize * 2]);
        assert_eq!(after.full_render_calls, 0);
        assert_eq!(
            after.direct_clip_mix_frames - before.direct_clip_mix_frames,
            (end - start) as usize + 8_000
        );
        assert!(!cache.has_bounded_range());
    }
    // The earlier clip is part of the width proof even though none of its
    // frames reach this window.
    project.tracks[0].audio_clips_mut().next().unwrap().file = "missing.wav".into();
    assert!(sample_window(&mut cache, &project, 50_123, 53_456).is_err());
}

#[test]
fn direct_clip_terminal_windows_keep_width_gain_and_full_horizon() {
    for mono_frames in [18_000, usize::MAX] {
        let root = tempfile::tempdir().unwrap();
        window_sample(root.path(), 32_000, 0.25, mono_frames);
        let mut project = direct_clip_project(true);
        project.tracks[0].mix.volume_db = -6.0;
        let mut reference = RenderCache::new();
        reference.set_resource_root(Some(root.path().into()));
        let full = reference
            .render_full(&project, Path::new("unused.sf2"), 8000, &mut HashMap::new())
            .unwrap();
        // The final 4q clip ends at 12 s. The normal horizon includes 2 s
        // of silence. Only the first placement can prove stereo balance.
        assert_eq!(full.len(), 112_000 * 2);
        assert!(full[95_999 * 2].abs() > 0.001);
        let mut cache = RenderCache::new();
        cache.set_resource_root(Some(root.path().into()));
        for end in [96_000, 96_017, 112_057] {
            let before = cache.render_counters();
            let output = sample_window(&mut cache, &project, 95_873, end).unwrap();
            let mut expected = full[95_873 * 2..].to_vec();
            expected.resize((end as usize - 95_873) * 2, 0.0);
            assert_eq!(output.audio, expected);
            let after = cache.render_counters();
            assert_eq!(
                after.direct_clip_mix_frames - before.direct_clip_mix_frames,
                127 + 8_000
            );
            assert_eq!(after.source_renders - before.source_renders, 1);
            assert_eq!(after.full_render_calls, 0);
            assert!(cache.master_buffer().is_none() && !cache.has_bounded_range());
        }
        // A terminal slice is not a complete master cache.
        assert_eq!(
            cache
                .render_full(&project, Path::new("unused.sf2"), 8000, &mut HashMap::new())
                .unwrap(),
            full
        );
    }
}

#[test]
fn direct_clip_terminal_padding_never_sizes_the_mix_from_the_offset() {
    let root = tempfile::tempdir().unwrap();
    window_sample(root.path(), 32_000, 0.25, 18_000);
    let mut project = direct_clip_project(true);
    let last = project.tracks[0].audio_clips_mut().nth(2).unwrap();
    last.muted = true;
    last.file = "muted.wav".into();
    let mut cache = RenderCache::new();
    cache.set_resource_root(Some(root.path().into()));
    let output = sample_window(&mut cache, &project, u64::MAX - 3, u64::MAX).unwrap();
    assert_eq!(output.audio, [0.0; 6]);
    assert_eq!(cache.render_counters().direct_clip_mix_frames, 8_000);
    assert_eq!(cache.render_counters().full_render_calls, 0);
    // Even a wholly padded request must report unavailable earlier media.
    project.tracks[0].audio_clips_mut().next().unwrap().file = "missing.wav".into();
    assert!(sample_window(&mut cache, &project, 96_000, 96_001).is_err());
}

#[test]
fn direct_clip_terminal_impossible_output_fails_before_rendering() {
    let project = direct_clip_project(true);
    let mut cache = RenderCache::new();
    assert!(
        matches!(sample_window(&mut cache, &project, 0, u64::MAX), Err(error) if error.contains("range length exceeds platform size"))
    );
    assert_eq!(cache.render_counters().source_renders, 0);
}

#[test]
fn direct_clip_terminal_master_tail_stays_on_the_full_graph() {
    let root = tempfile::tempdir().unwrap();
    window_sample(root.path(), 32_000, 0.25, 18_000);
    let mut project = direct_clip_project(true);
    project.master.as_mut().unwrap().effects = oc_dsl::parse(
        r#"@ocp "0.1.0"
@project "window"
  tempo: 120
@master
  effects:
    - reverb: decay=0.6s, predelay=5ms, damping=0.5, mix=40%
"#,
    )
    .unwrap()
    .master
    .unwrap()
    .effects;
    let mut reference = RenderCache::new();
    reference.set_resource_root(Some(root.path().into()));
    let full = reference
        .render_full(&project, Path::new("unused.sf2"), 8000, &mut HashMap::new())
        .unwrap();
    let mut cache = RenderCache::new();
    cache.set_resource_root(Some(root.path().into()));
    let output = sample_window(&mut cache, &project, 96_000, 98_000).unwrap();
    assert!(output.audio.iter().any(|s| s.abs() > 1e-5));
    assert_eq!(output.audio, full[96_000 * 2..98_000 * 2]);
    assert_eq!(cache.render_counters().full_render_calls, 1);
    assert_eq!(cache.render_counters().direct_clip_mix_frames, 0);
}

#[test]
fn direct_clip_windows_keep_late_stereo_witness_and_latency_fallback() {
    let root = tempfile::tempdir().unwrap();
    window_sample(root.path(), 32_000, 0.25, 18_000);
    for (early, latency) in [(false, 0), (true, 64)] {
        let mut project = direct_clip_project(early);
        project.tracks[0].mix.latency_offset = latency;
        let mut reference = RenderCache::new();
        reference.set_resource_root(Some(root.path().into()));
        let full = reference
            .render_full(&project, Path::new("unused.sf2"), 8000, &mut HashMap::new())
            .unwrap();
        let mut cache = RenderCache::new();
        cache.set_resource_root(Some(root.path().into()));
        let result = sample_window(&mut cache, &project, 50_123, 53_456).unwrap();
        assert_eq!(result.audio, full[50_123 * 2..53_456 * 2]);
        assert_eq!(
            cache.render_counters().direct_clip_mix_frames,
            if latency == 0 { 11_333 } else { 0 }
        );
    }
}

#[test]
fn direct_clip_initial_mono_window_uses_a_future_stereo_asset() {
    let root = tempfile::tempdir().unwrap();
    window_sample(root.path(), 32_000, 0.25, usize::MAX);
    std::fs::rename(root.path().join("voice.wav"), root.path().join("mono.wav")).unwrap();
    window_sample(root.path(), 32_000, 0.25, 0);
    let mut project = direct_clip_project(false);
    for clip in project.tracks[0].audio_clips_mut().take(2) {
        clip.file = "mono.wav".into();
    }

    let mut reference = RenderCache::new();
    reference.set_resource_root(Some(root.path().into()));
    let full = reference
        .render_full(&project, Path::new("unused.sf2"), 8000, &mut HashMap::new())
        .unwrap();
    let mut cache = RenderCache::new();
    cache.set_resource_root(Some(root.path().into()));
    let result = sample_window(&mut cache, &project, 0, 1000).unwrap();
    assert_eq!(result.audio, full[..2000]);
    assert!(result.audio.iter().any(|&sample| sample != 0.0));
    assert_eq!(cache.render_counters().direct_clip_mix_frames, 9000);
    assert_eq!(cache.render_counters().full_render_calls, 0);

    project.tracks[0].audio_clips_mut().nth(2).unwrap().muted = true;
    let mono = sample_window(&mut cache, &project, 0, 1000).unwrap();
    assert_ne!(mono.audio, result.audio);
}

fn sample_window(
    cache: &mut RenderCache,
    project: &Project,
    start: u64,
    end: u64,
) -> Result<RangeRenderOutput, String> {
    cache.render_range(
        project,
        Path::new("unused.sf2"),
        8000,
        &mut HashMap::new(),
        RangeRenderRequest {
            start_sample: start,
            end_sample: end,
            tracks: None,
            stems: false,
        },
    )
}

#[test]
fn direct_clip_silent_seek_validates_earlier_processing_even_without_a_width_probe() {
    let root = tempfile::tempdir().unwrap();
    window_sample(root.path(), 32_000, 0.25, 18_000);
    let mut project = direct_clip_project(true);
    let mut cache = RenderCache::new();
    cache.set_resource_root(Some(root.path().into()));
    let result = sample_window(&mut cache, &project, 33_000, 34_000).unwrap();
    assert!(result.audio.iter().all(|&v| v == 0.0));
    let first = project.tracks[0].audio_clips_mut().next().unwrap();
    first.stretch = 100.0;
    let err = sample_window(&mut cache, &project, 33_000, 34_000)
        .err()
        .unwrap();
    assert!(err.contains("stretch ratio"), "{err}");
    let first = project.tracks[0].audio_clips_mut().next().unwrap();
    first.stretch = 1.0;
    first.file = "broken.wav".into();
    std::fs::write(root.path().join("broken.wav"), b"not a wave file").unwrap();
    assert!(sample_window(&mut cache, &project, 33_000, 34_000).is_err());
}

#[test]
fn direct_clip_first_window_uses_the_same_preparation_as_a_seek() {
    let root = tempfile::tempdir().unwrap();
    window_sample(root.path(), 32_000, 0.25, 18_000);
    let project = direct_clip_project(true);
    let mut reference = RenderCache::new();
    reference.set_resource_root(Some(root.path().into()));
    let full = reference
        .render_full(&project, Path::new("unused.sf2"), 8000, &mut HashMap::new())
        .unwrap();
    let mut cache = RenderCache::new();
    cache.set_resource_root(Some(root.path().into()));
    let result = sample_window(&mut cache, &project, 0, 23_456).unwrap();
    assert_eq!(result.audio, full[..46_912]);
    assert_eq!(cache.render_counters().direct_clip_mix_frames, 31_456);
    let complete = sample_window(&mut cache, &project, 0, 96_000).unwrap();
    assert_eq!(complete.audio, full[..192_000]);
    assert_eq!(cache.render_counters().full_render_calls, 1);
    assert_eq!(cache.master_buffer().unwrap().len(), full.len());
}

#[test]
fn direct_clip_width_witness_survives_a_second_prefix_block() {
    let root = tempfile::tempdir().unwrap();
    window_sample(root.path(), 32_000, 0.25, 18_000);
    let mut project = oc_dsl::authored::parse(
        r#"@project
  tempo: 120
@clip voice | sample: "voice.wav"
@track tape
  clip: voice [0q - 4q]
  clip: voice [264q - 272q]
  clip: voice [280q - 284q]
  clip: voice [292q - 296q]"#,
    )
    .unwrap()
    .lower()
    .unwrap();
    project.tracks[0].mix.pan = 0.35;
    let mut cache = RenderCache::new();
    cache.set_resource_root(Some(root.path().into()));
    let result = sample_window(&mut cache, &project, 1120010, 1122010).unwrap();
    assert_eq!(cache.render_counters().direct_clip_mix_frames, 10000);
    let mut reference = RenderCache::new();
    reference.set_resource_root(Some(root.path().into()));
    let full = reference
        .render_full(&project, Path::new("unused.sf2"), 8000, &mut HashMap::new())
        .unwrap();
    assert_eq!(result.audio, full[2240020..2244020]);
}

#[test]
fn direct_clip_opposite_polarities_cancel_before_width_classification() {
    let root = tempfile::tempdir().unwrap();
    window_sample(root.path(), 32_000, 0.25, 18_000);
    let mut project = direct_clip_project(false);
    let mut opposite = project.audio_clip(2).unwrap().clone();
    opposite.name = "opposite".into();
    opposite.invert = true;
    project.add_audio_clip(opposite).unwrap();
    let mut reference = RenderCache::new();
    reference.set_resource_root(Some(root.path().into()));
    let full = reference
        .render_full(&project, Path::new("unused.sf2"), 8000, &mut HashMap::new())
        .unwrap();
    assert!(full[80_000 * 2..].iter().all(|&s| s == 0.0));
    let mut cache = RenderCache::new();
    cache.set_resource_root(Some(root.path().into()));
    let result = sample_window(&mut cache, &project, 50_123, 53_456).unwrap();
    assert_eq!(result.audio, full[50_123 * 2..53_456 * 2]);
    assert_eq!(cache.render_counters().direct_clip_mix_frames, 11_333);
}

#[test]
fn direct_clip_cancel_leaves_no_output_and_allows_a_fresh_seek() {
    use crate::render_cancel::{CANCELLED_MESSAGE, CancelToken};
    let root = tempfile::tempdir().unwrap();
    window_sample(root.path(), 32_000, 0.25, 18_000);
    let project = direct_clip_project(true);
    let mut cache = RenderCache::new();
    cache.set_resource_root(Some(root.path().into()));
    let stop = CancelToken::new();
    cache.set_cancel_token(stop.clone());
    stop.cancel();
    assert_eq!(
        sample_window(&mut cache, &project, 50_123, 53_456).unwrap_err(),
        CANCELLED_MESSAGE
    );
    assert!(cache.master_buffer().is_none() && !cache.has_bounded_range());
    cache.set_cancel_token(CancelToken::new());
    let result = sample_window(&mut cache, &project, 50_123, 53_456).unwrap();
    assert!(result.audio.iter().any(|s| s.abs() > 0.01));
    assert_eq!(cache.render_counters().direct_clip_mix_frames, 11_333);
}

#[test]
fn direct_clip_reversed_loop_keeps_fades_and_channel_delay_across_mix_blocks() {
    let root = tempfile::tempdir().unwrap();
    window_sample(root.path(), 32_000, 0.25, 18_000);
    let mut project = direct_clip_project(true);
    let first = project.audio_clip_mut(0).unwrap();
    first.loop_seconds = 0.375;
    first.offset_seconds = 0.077;
    first.stereo_offset_seconds = -0.001;
    first.fade_in_seconds = 1.5;
    first.fade_out_seconds = 1.5;
    first.reverse = true;
    let mut cache = RenderCache::new();
    cache.set_resource_root(Some(root.path().into()));
    let seek = sample_window(&mut cache, &project, 111, 31_977).unwrap();
    assert_eq!(cache.render_counters().direct_clip_mix_frames, 39_866);
    let mut reference = RenderCache::new();
    reference.set_resource_root(Some(root.path().into()));
    let full = reference
        .render_full(&project, Path::new("unused.sf2"), 8000, &mut HashMap::new())
        .unwrap();
    assert!(seek.audio.iter().any(|s| s.abs() > 0.01));
    assert_eq!(seek.audio, full[222..63_954]);
}

#[test]
fn direct_width_is_reused_only_for_the_same_source_and_balance() {
    let root = tempfile::tempdir().unwrap();
    window_sample(root.path(), 32_000, 0.25, 18_000);
    let mut project = direct_clip_project(true);
    let mut cache = RenderCache::new();
    cache.set_resource_root(Some(root.path().into()));
    let first = sample_window(&mut cache, &project, 1_000, 3_000).unwrap();
    let scanned = cache.render_counters().width_probe_frames;
    assert!(scanned > 0);
    let second = sample_window(&mut cache, &project, 2_000, 4_000).unwrap();
    assert_eq!(&first.audio[2_000..], &second.audio[..2_000]);
    assert_eq!(cache.render_counters().width_probe_frames, scanned);

    let media = root.path().join("voice.wav");
    let modified = media.metadata().unwrap().modified().unwrap();
    let replacement = tempfile::tempdir_in(root.path()).unwrap();
    window_sample(replacement.path(), 32_000, 0.25, 32_000);
    let file = replacement.path().join("voice.wav");
    std::fs::File::options()
        .write(true)
        .open(&file)
        .unwrap()
        .set_modified(modified)
        .unwrap();
    std::fs::rename(file, &media).unwrap();
    let changed = sample_window(&mut cache, &project, 1_000, 3_000).unwrap();
    assert_ne!(first.audio, changed.audio);
    assert!(cache.render_counters().width_probe_frames > scanned);
    project.tracks[0].mix.stereo_balance = true;
    let balanced = sample_window(&mut cache, &project, 1_000, 3_000).unwrap();
    assert_eq!(first.audio, balanced.audio);
}

#[test]
fn source_change_between_lookup_and_direct_read_refuses_stale_width() {
    let root = tempfile::tempdir().unwrap();
    window_sample(root.path(), 32_000, 0.25, 32_000);
    let project = direct_clip_project(true);
    let mut cache = RenderCache::new();
    cache.set_resource_root(Some(root.path().into()));
    sample_window(&mut cache, &project, 1_000, 3_000).unwrap();
    assert!(cache.direct_widths[0].is_some());
    let clips = clips_by_track(&project);
    let fingerprint = track_clip_fingerprint(&project, &project.tracks[0], 8000, Some(root.path()));
    let pass = direct_audio::Pass {
        prior: &cache.direct_widths,
        fingerprints: &[fingerprint],
        project: &project,
        clips: &clips,
        start: 1_000,
        frames: 2_000,
        skip: 0,
        sample_rate: 8000,
        root: Some(root.path()),
        cancel: None,
    };
    // The local samples are unchanged. Only the later region becomes stereo.
    window_sample(root.path(), 32_000, 0.25, 18_000);
    assert!(pass.render(1).err().unwrap().contains("source changed"));
}
