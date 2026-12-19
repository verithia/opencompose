use super::*;
use oc_dsl::ast::{AudioSourceSlice, AudioWarpMarker, GainEnvelopePoint};
use oc_dsl::{authored::SourceRange, units::ExactDecimal};
use std::cell::Cell;

thread_local! {
    pub(super) static READS: Cell<usize> = const { Cell::new(0) };
    pub(super) static BLOCK_READS: Cell<usize> = const { Cell::new(0) };
}

const RATE: u32 = 8000;

fn sample(root: &Path, rate: u32) {
    sample_with_gain(root, rate, 0.27);
}

fn sample_with_gain(root: &Path, rate: u32, gain: f32) {
    let mut wav = hound::WavWriter::create(
        root.join("tape.wav"),
        hound::WavSpec {
            channels: 2,
            sample_rate: rate,
            bits_per_sample: 32,
            sample_format: hound::SampleFormat::Float,
        },
    )
    .unwrap();
    for i in 0..8 * rate {
        let value = (i as f32 * 0.09).sin() * gain;
        wav.write_sample(value).unwrap();
        wav.write_sample(-value * 0.3).unwrap();
    }
    wav.finalize().unwrap();
}

fn project() -> Project {
    oc_dsl::parse(
        r#"@project "Tape"
  tempo: 120
@audio_clip tape [1:2 - 5:1] | track: deck
  file: "tape.wav"
@track deck | instrument: audio/clip
"#,
    )
    .unwrap()
}

fn tape(project: &Project) -> AudioClip {
    let mut clip = project.audio_clip(0).unwrap().clone();
    clip.stretch_mode = StretchMode::Varispeed;
    clip.stretch = 0.63711;
    clip.preserve_formants = false;
    clip.source_slice = Some(AudioSourceSlice {
        range: Some(SourceRange {
            start: ExactDecimal::new(193, 4).unwrap(),
            end: ExactDecimal::new(70031, 4).unwrap(),
        }),
        reverse: true,
    });
    clip
}

fn integer_wave(path: &Path, rate: u32, channels: u16, bits: u16, frames: usize) {
    let mut writer = hound::WavWriter::create(
        path,
        hound::WavSpec {
            channels,
            sample_rate: rate,
            bits_per_sample: bits,
            sample_format: hound::SampleFormat::Int,
        },
    )
    .unwrap();
    let magnitude = 1 << (bits - 1);
    for index in 0..frames * usize::from(channels) {
        let value = ((index as i32).wrapping_mul(15037) & (magnitude * 2 - 1)) - magnitude;
        writer.write_sample(value).unwrap();
    }
    writer.finalize().unwrap();
}

#[test]
fn cold_integer_wav_seeks_decode_only_native_windows_and_match_the_full_mix() {
    use crate::clip_pcm::RANGED_WAV_READS;

    let project = project();
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("tape.wav");
    for (native_rate, channels, bits) in [(RATE, 1, 16), (11025, 2, 24)] {
        let frames = 16 * native_rate as usize;
        integer_wave(&path, native_rate, channels, bits, frames);
        for linked in [false, true] {
            let mut clip = tape(&project);
            clip.offset_seconds = 0.11;
            clip.loop_seconds = 1.17;
            clip.reverse = true;
            clip.stereo_offset_seconds = 0.015;
            clip.source_slice = Some(AudioSourceSlice {
                range: Some(SourceRange {
                    start: ExactDecimal::new(4, 0).unwrap(),
                    end: ExactDecimal::new(15, 0).unwrap(),
                }),
                reverse: true,
            });
            if !linked {
                clip.bypass_processing = true;
            }
            let media = MediaCache::new(None, 8 << 20, 0);
            let reader = Reader {
                windows: Default::default(),
                shared: &Shared::new(1, 0),
                media: &media,
                derived: &DerivedCache::new(None, 8 << 20, 0),
                project: &project,
                rate: RATE,
                root: Some(root.path()),
                cancel: Default::default(),
            };
            let mut full = vec![0.037; 60_000 * 2];
            audio_clip::mix_into_track_with_caches(
                &MediaCache::new(None, 8 << 20, 0),
                &DerivedCache::new(None, 8 << 20, 0),
                &mut full,
                &project,
                &clip,
                RATE,
                Some(root.path()),
            )
            .unwrap();
            let start = 44_101;
            let mut actual = vec![0.037; 514 * 2];
            RANGED_WAV_READS.with(|reads| reads.set(0));
            reader.mix(&mut actual, start as u64, &clip).unwrap();
            assert_eq!(actual, full[start * 2..start * 2 + 1028]);
            assert!(actual.iter().any(|&sample| sample != 0.037));
            let read = RANGED_WAV_READS.with(Cell::get);
            assert!(
                (1..4096).contains(&read),
                "read {read} of {frames} native frames"
            );
            assert_eq!(media.stats().decoded_frames, 0);
        }
    }
}

#[test]
fn future_plain_media_validates_without_materializing_playback_pcm() {
    use crate::clip_pcm::RANGED_WAV_READS;

    let project = project();
    let clip = project.audio_clip(0).unwrap();
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("tape.wav");
    let media = MediaCache::new(None, 8 << 20, 0);
    let reader = Reader {
        windows: Default::default(),
        shared: &Shared::new(1, 0),
        media: &media,
        derived: &DerivedCache::new(None, 8 << 20, 0),
        project: &project,
        rate: RATE,
        root: Some(root.path()),
        cancel: Default::default(),
    };

    assert!(reader.try_skip_future(clip).is_err());
    integer_wave(&path, RATE, 2, 16, 8000);
    RANGED_WAV_READS.with(|reads| reads.set(0));
    assert!(reader.try_skip_future(clip).unwrap());
    assert_eq!(RANGED_WAV_READS.with(Cell::get), 0);
    assert_eq!(media.stats().decoded_frames, 0);
    let file = std::fs::OpenOptions::new().write(true).open(&path).unwrap();
    file.set_len(file.metadata().unwrap().len() - 4).unwrap();
    assert!(reader.try_skip_future(clip).is_err());

    // Float PCM uses packet validation instead of the ranged WAV header.
    // Neither path decodes the source into a playback cache entry.
    sample(root.path(), RATE);
    assert!(reader.try_skip_future(clip).unwrap());
    assert_eq!(media.stats().decoded_frames, 0);
    let mut invalid_crop = clip.clone();
    invalid_crop.source_slice = Some(AudioSourceSlice {
        range: Some(SourceRange {
            start: ExactDecimal::new(9, 0).unwrap(),
            end: ExactDecimal::new(10, 0).unwrap(),
        }),
        reverse: false,
    });
    assert!(
        reader
            .try_skip_future(&invalid_crop)
            .unwrap_err()
            .contains("source_range")
    );
    let (start, _) = audio_clip::range_frames(&project, clip, RATE).unwrap();
    let mut output = [0.0; 128];
    reader.mix(&mut output, start, clip).unwrap();
    assert!(output.iter().any(|&value| value != 0.0));
    assert!(media.stats().decoded_frames > 0);
}

#[test]
fn direct_integer_wav_defers_stale_metadata_lengths_to_the_decoder() {
    let project = project();
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("tape.wav");
    integer_wave(&path, RATE, 2, 16, 8000);
    let mut bytes = std::fs::read(&path).unwrap();
    bytes.extend_from_slice(b"LIST\x04\0\0\0INFO");
    // The last chunk ends exactly at EOF, but the RIFF length overcounts by four.
    let reported = bytes.len() as u32 - 4;
    bytes[4..8].copy_from_slice(&reported.to_le_bytes());
    std::fs::write(&path, bytes).unwrap();
    let media = MediaCache::new(None, 8 << 20, 0);
    let reader = Reader {
        windows: Default::default(),
        shared: &Shared::new(1, 0),
        media: &media,
        derived: &DerivedCache::new(None, 8 << 20, 0),
        project: &project,
        rate: RATE,
        root: Some(root.path()),
        cancel: Default::default(),
    };
    let mut output = [0.0; 32];
    reader
        .mix(&mut output, 4100, project.audio_clip(0).unwrap())
        .unwrap();
    assert!(output.iter().any(|sample| *sample != 0.0));
}

#[test]
fn direct_integer_wav_defers_an_inconsistent_byte_rate_to_the_decoder() {
    let project = project();
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("tape.wav");
    integer_wave(&path, RATE, 2, 16, 8000);
    let mut bytes = std::fs::read(&path).unwrap();
    bytes[28..32].copy_from_slice(&0_u32.to_le_bytes());
    std::fs::write(&path, bytes).unwrap();
    let media = MediaCache::new(None, 8 << 20, 0);
    let derived = DerivedCache::new(None, 8 << 20, 0);
    let clip = project.audio_clip(0).unwrap();
    let mut full = vec![0.0; 4500 * 2];
    audio_clip::mix_into_track_with_caches(
        &MediaCache::new(None, 8 << 20, 0),
        &derived,
        &mut full,
        &project,
        clip,
        RATE,
        Some(root.path()),
    )
    .unwrap();
    let reader = Reader {
        windows: Default::default(),
        shared: &Shared::new(1, 0),
        media: &media,
        derived: &derived,
        project: &project,
        rate: RATE,
        root: Some(root.path()),
        cancel: Default::default(),
    };
    let start = 4100;
    let mut output = [0.0; 32];
    reader.mix(&mut output, start as u64, clip).unwrap();
    assert!(output.iter().any(|sample| *sample != 0.0));
    assert_eq!(output, full[start * 2..start * 2 + output.len()]);
    assert_eq!(media.stats().decoded_frames, 8000);
}

#[test]
fn direct_integer_wav_rejects_a_truncation_outside_the_requested_window() {
    let project = project();
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("tape.wav");
    integer_wave(&path, RATE, 2, 16, 8000);
    let original = std::fs::metadata(&path).unwrap().len();
    std::fs::OpenOptions::new()
        .write(true)
        .open(&path)
        .unwrap()
        .set_len(original - 8)
        .unwrap();
    let media = MediaCache::new(None, 8 << 20, 0);
    let reader = Reader {
        windows: Default::default(),
        shared: &Shared::new(1, 0),
        media: &media,
        derived: &DerivedCache::new(None, 8 << 20, 0),
        project: &project,
        rate: RATE,
        root: Some(root.path()),
        cancel: Default::default(),
    };
    let seek = || {
        let mut output = [0.0; 32];
        let error = reader
            .mix(&mut output, 4100, project.audio_clip(0).unwrap())
            .unwrap_err();
        assert!(error.contains("Truncated WAV data"), "{error}");
        assert_eq!(output, [0.0; 32]);
    };
    seek();
    assert_eq!(media.stats().decoded_frames, 0);
    // A packet-based decode may retain a complete prefix. Subsequent direct
    // reads and discarded-placement checks still validate the raw extent.
    let _ = media.decoded(&path);
    seek();
    assert!(
        media
            .earlier_frames(&path, RATE, None, Default::default())
            .is_err()
    );
}

#[test]
fn direct_clip_tape_windows_match_full_bakes_from_resident_and_spooled_crops() {
    let project = project();
    for (rate, disk) in [(RATE, false), (11025, true)] {
        let root = tempfile::tempdir().unwrap();
        sample(root.path(), rate);
        let media = if disk {
            MediaCache::new(Some(root.path().join("cache")), 1024, 8 << 20)
        } else {
            MediaCache::new(None, 8 << 20, 0)
        };
        // No space for a full bake here. Use separate caches for the reference.
        let derived = DerivedCache::new(None, 0, 0);
        let reader = Reader {
            windows: Default::default(),
            shared: &Shared::new(1, 0),
            media: &media,
            derived: &derived,
            project: &project,
            rate: RATE,
            root: Some(root.path()),
            cancel: Default::default(),
        };
        for (ratio, reverse, delay, loop_seconds) in [
            (0.63711, false, 0.0, 0.0),
            (1.317, true, -0.007, 0.0),
            (1.317, true, 0.002, 0.173),
        ] {
            let mut clip = tape(&project);
            clip.stretch = ratio;
            clip.reverse = reverse;
            clip.stereo_offset_seconds = delay;
            clip.offset_seconds = 0.073;
            clip.loop_seconds = loop_seconds;
            clip.invert = true;
            clip.gain_db = 2.0;
            clip.fade_in_seconds = 0.17;
            clip.fade_out_seconds = 0.13;
            clip.crossfade_seconds = 0.027;
            clip.gain_envelope = vec![
                GainEnvelopePoint {
                    position: 0.0,
                    gain_db: -4.0,
                    authored_position: None,
                },
                GainEnvelopePoint {
                    position: 5.0,
                    gain_db: 0.0,
                    authored_position: None,
                },
            ];
            assert!(eligible(&clip));
            let source = media
                .playback_source(
                    &root.path().join("tape.wav"),
                    RATE,
                    clip.source_slice,
                    Default::default(),
                )
                .unwrap();
            assert_eq!(source.native_view().0.is_resident(), !disk);
            let mut full = vec![0.03; 66_000 * 2];
            audio_clip::mix_into_track_with_caches(
                &MediaCache::new(None, 8 << 20, 0),
                &DerivedCache::new(None, 8 << 20, 0),
                &mut full,
                &project,
                &clip,
                RATE,
                Some(root.path()),
            )
            .unwrap();
            for (first, end) in [(3963, 4537), (12869, 33745), (38261, 39800), (63617, 64210)] {
                READS.with(|reads| reads.set(0));
                let mut actual = vec![0.03; (end - first) * 2];
                assert!(reader.try_mix(&clip, first as u64, &mut actual).unwrap());
                if first == 12869 {
                    assert!(actual.iter().any(|&value| value != 0.03));
                    let read = READS.with(Cell::get);
                    assert!(read > 0);
                    if loop_seconds > 0.0 {
                        assert!(
                            read < 6000,
                            "short loops should reuse their spans, read {read}"
                        );
                    }
                }
                for (i, (a, b)) in actual.iter().zip(&full[first * 2..end * 2]).enumerate() {
                    assert_eq!(
                        a.to_bits(),
                        b.to_bits(),
                        "rate={rate}, reverse={reverse}, loop={loop_seconds}, start={first}, sample={i}"
                    );
                }
            }
        }
        assert_eq!(media.stats().resamples, 0);
        assert_eq!(derived.stats().bakes, 0);
    }
}

#[test]
fn direct_clip_tape_reads_only_the_overlap_and_reuses_a_complete_bake() {
    let project = project();
    let root = tempfile::tempdir().unwrap();
    sample(root.path(), RATE);
    let media = MediaCache::new(None, 8 << 20, 0);
    let derived = DerivedCache::new(None, 8 << 20, 0);
    let reader = Reader {
        windows: Default::default(),
        shared: &Shared::new(1, 0),
        media: &media,
        derived: &derived,
        project: &project,
        rate: RATE,
        root: Some(root.path()),
        cancel: Default::default(),
    };
    let mut clip = tape(&project);
    clip.tempo_follow = true;
    let mut actual = [0.0; 34];
    READS.with(|reads| reads.set(0));
    assert!(reader.try_mix(&clip, 21671, &mut actual).unwrap());
    assert_eq!(READS.with(Cell::get), 17);
    assert_eq!(derived.stats().bakes, 0);
    let mut full = vec![0.0; 66_000 * 2];
    audio_clip::mix_into_track_with_caches(
        &media,
        &derived,
        &mut full,
        &project,
        &clip,
        RATE,
        Some(root.path()),
    )
    .unwrap();
    assert_eq!(derived.stats().bakes, 1);
    assert_eq!(actual[..], full[21671 * 2..21688 * 2]);
    let mut cached = [0.0; 34];
    assert!(reader.try_mix(&clip, 21671, &mut cached).unwrap());
    assert_eq!(actual, cached);
    assert_eq!(READS.with(Cell::get), 17);
    assert!(derived.stats().memory_hits > 0);
}

#[test]
fn direct_clip_tape_preserves_fallbacks_errors_and_mid_read_cancellation() {
    let project = project();
    let root = tempfile::tempdir().unwrap();
    sample(root.path(), RATE);
    let media = MediaCache::new(None, 8 << 20, 0);
    let derived = DerivedCache::new(None, 8 << 20, 0);
    let mut reader = Reader {
        windows: Default::default(),
        shared: &Shared::new(1, 0),
        media: &media,
        derived: &derived,
        project: &project,
        rate: RATE,
        root: Some(root.path()),
        cancel: Default::default(),
    };
    let mut clip = tape(&project);
    clip.pitch = 0.1;
    assert!(!eligible(&clip));
    clip.pitch = 0.0;
    clip.preserve_formants = true;
    assert!(!eligible(&clip));
    clip.preserve_formants = false;
    clip.formant = 0.5;
    assert!(!eligible(&clip));
    clip.formant = 0.0;
    clip.warp_markers.push(AudioWarpMarker {
        source_seconds: 0.1,
        target_seconds: 0.15,
    });
    assert!(!eligible(&clip));
    clip.warp_markers.clear();
    clip.stretch = 0.25;
    let mut output = vec![0.0; 40_000];
    assert!(!reader.try_mix(&clip, 4000, &mut output).unwrap());
    clip.stretch = 10.0;
    assert!(
        reader
            .try_mix(&clip, 4000, &mut output)
            .unwrap_err()
            .contains("stretch ratio")
    );
    clip.stretch = 0.63711;
    assert!(output.iter().all(|&sample| sample == 0.0));
    let flag = std::sync::atomic::AtomicBool::new(false);
    READS.with(|reads| reads.set(0));
    let stop = || READS.with(Cell::get) > 0;
    reader.cancel = ClipCancellation::new(&flag, &stop);
    assert!(
        reader
            .try_mix(&clip, 4000, &mut output)
            .unwrap_err()
            .contains("cancelled")
    );
    assert_eq!(derived.stats().bakes, 0);
}

#[test]
fn direct_clip_tape_authored_seek_reads_the_guarded_window_only() {
    use crate::render_cache::{RangeRenderRequest, RenderCache};
    let root = tempfile::tempdir().unwrap();
    sample(root.path(), 11025);
    let project=oc_dsl::authored::parse(r#"@project
  tempo: 120
@clip take | sample: "tape.wav", source_range: [125ms - 7125ms], reverse: true, speed: 2, keep_pitch: false, gain: -3dB
@track deck
  clip: take [1q - 8q], offset: 125ms, trim: -6dB"#).unwrap().lower().unwrap();
    let mut cache = RenderCache::new();
    cache.set_resource_root(Some(root.path().into()));
    // A single source runs on this thread. The only extra audio needed
    // is the range guard. Unequal channels prove stereo in the suffix.
    READS.with(|reads| reads.set(0));
    let result = cache
        .render_range(
            &project,
            Path::new("unused.sf2"),
            RATE,
            &mut Default::default(),
            RangeRenderRequest {
                start_sample: 11000,
                end_sample: 11017,
                tracks: None,
                stems: false,
            },
        )
        .unwrap();
    assert_eq!(READS.with(Cell::get), 8017);
    assert!(result.audio.iter().any(|&sample| sample != 0.0));
    let mut reference = RenderCache::new();
    reference.set_resource_root(Some(root.path().into()));
    let full = reference
        .render_full(
            &project,
            Path::new("unused.sf2"),
            RATE,
            &mut Default::default(),
        )
        .unwrap();
    assert_eq!(result.audio, full[22000..22034]);
    assert_eq!(READS.with(Cell::get), 8017);
}

#[test]
fn authored_direct_integer_wav_seek_is_cold_and_matches_the_render() {
    use crate::clip_pcm::RANGED_WAV_READS;
    use crate::render_cache::{RangeRenderRequest, RenderCache};

    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("tape.wav");
    let native_rate = 11025;
    let frames = 16 * native_rate as usize;
    integer_wave(&path, native_rate, 2, 24, frames);
    let project = oc_dsl::authored::parse(r#"@project
  tempo: 120
@clip take | sample: "tape.wav", source_range: [125ms - 15125ms], reverse: true, speed: 1.4, keep_pitch: false
@track deck
  clip: take [1q - 20q], offset: 125ms"#).unwrap().lower().unwrap();
    let mut cache = RenderCache::new();
    cache.set_resource_root(Some(root.path().into()));
    RANGED_WAV_READS.with(|reads| reads.set(0));
    let start = 51071;
    let end = start + 217;
    let result = cache
        .render_range(
            &project,
            Path::new("unused.sf2"),
            RATE,
            &mut Default::default(),
            RangeRenderRequest {
                start_sample: start,
                end_sample: end,
                tracks: None,
                stems: false,
            },
        )
        .unwrap();
    let read = RANGED_WAV_READS.with(Cell::get);
    assert!(
        (1..32_000).contains(&read),
        "read {read} of {frames} native frames"
    );
    assert_eq!(crate::media_cache::shared().decodes_for(&path), 0);
    let mut reference = RenderCache::new();
    reference.set_resource_root(Some(root.path().into()));
    let full = reference
        .render_full(
            &project,
            Path::new("unused.sf2"),
            RATE,
            &mut Default::default(),
        )
        .unwrap();
    assert!(result.audio.iter().any(|&sample| sample != 0.0));
    assert_eq!(result.audio, full[start as usize * 2..end as usize * 2]);
}

#[test]
fn direct_clip_tape_reuses_intersections_before_placement_processing() {
    use crate::render_cache::{RangeRenderRequest, RenderCache};
    let root = tempfile::tempdir().unwrap();
    sample(root.path(), 11025);
    let project = oc_dsl::authored::parse(
        r#"@project
  tempo: 120
@clip take | sample: "tape.wav", speed: 1.7, keep_pitch: false
@track deck
  clip: take [1q - 2q], offset: 250ms
  clip: take [2q - 3q], trim: -6dB
  clip: take [3q - 4q], offset: 125ms
  clip: take [10q - 11q]"#,
    )
    .unwrap()
    .lower()
    .unwrap();
    let mut cache = RenderCache::new();
    cache.set_resource_root(Some(root.path().into()));
    READS.with(|reads| reads.set(0));
    let result = cache
        .render_range(
            &project,
            Path::new("unused.sf2"),
            RATE,
            &mut Default::default(),
            RangeRenderRequest {
                start_sample: 4000,
                end_sample: 24000,
                tracks: None,
                stems: false,
            },
        )
        .unwrap();
    // Three placements share the union 0..6000 before their separate trims.
    assert_eq!(READS.with(Cell::get), 6000);
    let mut reference = RenderCache::new();
    reference.set_resource_root(Some(root.path().into()));
    let full = reference
        .render_full(
            &project,
            Path::new("unused.sf2"),
            RATE,
            &mut Default::default(),
        )
        .unwrap();
    assert_eq!(result.audio, full[8000..48000]);
}

#[test]
fn direct_clip_tape_shared_duplicate_tracks_use_one_read_per_pass() {
    use crate::render_cache::{RangeRenderRequest, RenderCache};
    let root = tempfile::tempdir().unwrap();
    sample(root.path(), 11025);
    let project = oc_dsl::authored::parse(
        r#"@project
  tempo: 120
@clip take | sample: "tape.wav", speed: 1.7, keep_pitch: false
@track a
  clip: take [1q - 8q]
@track b
  clip: take [1q - 8q], trim: -6dB"#,
    )
    .unwrap()
    .lower()
    .unwrap();
    let mut cache = RenderCache::new();
    cache.set_resource_root(Some(root.path().into()));
    cache.set_worker_options(crate::render_parallel::RenderWorkerOptions::new(
        1usize.try_into().unwrap(),
    ));
    let render = |cache: &mut RenderCache| {
        READS.with(|r| r.set(0));
        let result = cache
            .render_range(
                &project,
                Path::new("unused.sf2"),
                RATE,
                &mut Default::default(),
                RangeRenderRequest {
                    start_sample: 4000,
                    end_sample: 4017,
                    tracks: None,
                    stems: false,
                },
            )
            .unwrap();
        (READS.with(Cell::get), result.audio)
    };
    let (count, mixed) = render(&mut cache);
    assert!(count >= 17);
    assert_eq!(count, cache.render_counters().direct_clip_mix_frames);
    assert_eq!(render(&mut cache), (count, mixed.clone()));
    let mut reference = RenderCache::new();
    reference.set_resource_root(Some(root.path().into()));
    let full = reference
        .render_full(
            &project,
            Path::new("unused.sf2"),
            RATE,
            &mut Default::default(),
        )
        .unwrap();
    assert_eq!(mixed, full[8000..8034]);
}

#[test]
fn direct_clip_tape_shared_misses_for_changed_transform_and_evicted_owner() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("tape.wav");
    sample(root.path(), RATE);
    let project = project();
    let clip = tape(&project);
    let media = MediaCache::new(None, 8 << 20, 0);
    let derived = DerivedCache::new(None, 0, 0);
    let shared = Shared::new(2, usize::MAX);
    assert_eq!(shared.capacity, 64);
    let read = |clip: &AudioClip, shared: &Shared, start| {
        let reader = Reader {
            windows: Default::default(),
            shared,
            media: &media,
            derived: &derived,
            project: &project,
            rate: RATE,
            root: Some(root.path()),
            cancel: Default::default(),
        };
        READS.with(|r| r.set(0));
        let mut output = [0.0; 34];
        assert!(reader.try_mix(clip, start, &mut output).unwrap());
        (READS.with(Cell::get), output)
    };
    let (frames, first) = read(&clip, &shared, 21671);
    assert_eq!(frames, 17);
    assert_eq!(read(&clip, &shared, 21671), (0, first));
    let mut other = clip.clone();
    other.source_slice.as_mut().unwrap().reverse = false;
    assert_eq!(read(&other, &shared, 21671).0, 17);
    other = clip.clone();
    other.stretch = 1.317;
    assert_eq!(read(&other, &shared, 21671).0, 17);
    assert_eq!(read(&clip, &shared, 21672).0, 17);
    // A replacement can preserve the modification time and length.
    let key = crate::media_cache::media_key(&path).unwrap();
    let modified = path.metadata().unwrap().modified().unwrap();
    let owner = Arc::downgrade(&media.decoded(&path).unwrap());
    media.clear();
    assert!(owner.upgrade().is_none());
    sample_with_gain(root.path(), RATE, -0.27);
    std::fs::File::options()
        .write(true)
        .open(&path)
        .unwrap()
        .set_modified(modified)
        .unwrap();
    assert_eq!(
        crate::media_cache::media_key(&path).unwrap().mtime,
        key.mtime
    );
    let (frames, replacement) = read(&clip, &shared, 21671);
    assert_eq!(frames, 17);
    assert_ne!(replacement, first);
    assert_eq!(read(&clip, &Shared::new(2, 0), 21671), (17, replacement));
    let limited = Shared::new(2, BLOCK * 8 * 16);
    assert_eq!(limited.capacity, 1);
    for start in [21671, 21672, 21671] {
        assert_eq!(read(&clip, &limited, start).0, 17);
    }
}

#[test]
fn direct_clip_tape_shared_cancelled_read_retries_and_parallel_workers_share() {
    let root = tempfile::tempdir().unwrap();
    sample(root.path(), 11025);
    let project = project();
    let clip = tape(&project);
    let media = MediaCache::new(None, 8 << 20, 0);
    let derived = DerivedCache::new(None, 0, 0);
    let shared = Shared::new(2, usize::MAX);
    let read = |cancel| {
        let reader = Reader {
            windows: Default::default(),
            shared: &shared,
            media: &media,
            derived: &derived,
            project: &project,
            rate: RATE,
            root: Some(root.path()),
            cancel,
        };
        let mut output = vec![0.0; 1024];
        reader.try_mix(&clip, 21671, &mut output).map(|mixed| {
            assert!(mixed);
            output
        })
    };
    let flag = std::sync::atomic::AtomicBool::new(false);
    let stop = || READS.with(Cell::get) > 0;
    READS.with(|r| r.set(0));
    assert!(
        read(ClipCancellation::new(&flag, &stop))
            .unwrap_err()
            .contains("cancelled")
    );
    let barrier = std::sync::Barrier::new(2);
    let run = || {
        READS.with(|r| r.set(0));
        barrier.wait();
        let result = read(Default::default()).unwrap();
        (READS.with(Cell::get), result)
    };
    std::thread::scope(|s| {
        let worker = s.spawn(run);
        let (a, first) = run();
        let (b, second) = worker.join().unwrap();
        assert_eq!(a + b, 512);
        assert_eq!(first, second);
    });
}

// Every call starts a new pass with no local spans and no shared scratch.
// Compare sample bits, including the sign of zero.
fn separate_pass(
    reader: &Reader<'_>,
    clip: &AudioClip,
    start: u64,
    frames: usize,
) -> Result<(usize, Vec<u32>), String> {
    let fresh = Reader {
        windows: Default::default(),
        shared: &Shared::new(1, 0),
        ..*reader
    };
    READS.with(|reads| reads.set(0));
    let mut output = vec![0.03; frames * 2];
    assert!(fresh.try_mix(clip, start, &mut output)?);
    Ok((
        READS.with(Cell::get),
        output.into_iter().map(f32::to_bits).collect(),
    ))
}

#[test]
fn direct_clip_tape_history_reads_only_holes_across_passes() {
    let root = tempfile::tempdir().unwrap();
    sample(root.path(), 11025);
    let project = project();
    let mut clip = tape(&project);
    let media = MediaCache::new(None, 8 << 20, 0);
    let derived = DerivedCache::new(None, 8 << 20, 0);
    let reader = Reader {
        media: &media,
        derived: &derived,
        windows: Default::default(),
        shared: &Shared::new(1, 0),
        project: &project,
        rate: RATE,
        root: Some(root.path()),
        cancel: Default::default(),
    };
    let cold = Reader {
        derived: &DerivedCache::new(None, 0, 0),
        windows: Default::default(),
        ..reader
    };
    assert_eq!(separate_pass(&reader, &clip, 10000, 9000).unwrap().0, 9000);
    clip.invert = true;
    clip.gain_db = -3.7;
    // Entirely inside, across both boundaries, and starting inside.
    for (start, count, missing) in [(13121, 223, 0), (8987, 11344, 2344), (12345, 12876, 6221)] {
        let (reads, samples) = separate_pass(&reader, &clip, start, count).unwrap();
        assert_eq!(reads, missing);
        assert_eq!(
            samples,
            separate_pass(&cold, &clip, start, count).unwrap().1
        );
    }
    assert_eq!(derived.stats().bakes, 0);
    assert_eq!(cold.derived.memory_bytes(), 0);
    // Source orientation and actual conversion must still match.
    let mut other = clip.clone();
    other.source_slice.as_mut().unwrap().reverse = false;
    assert_eq!(separate_pass(&reader, &other, 10000, 17).unwrap().0, 17);
    other = clip.clone();
    other.stretch = 0.63712;
    assert_eq!(separate_pass(&reader, &other, 10000, 17).unwrap().0, 17);
    // Even a complete hit requires live media validation.
    std::fs::remove_file(root.path().join("tape.wav")).unwrap();
    assert!(separate_pass(&reader, &clip, 10000, 17).is_err());
}

#[test]
fn direct_clip_tape_history_requires_current_decode_and_skips_spools() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("tape.wav");
    sample(root.path(), RATE);
    let project = project();
    let clip = tape(&project);
    let media = MediaCache::new(None, 8 << 20, 0);
    let derived = DerivedCache::new(None, 8 << 20, 0);
    let reader = Reader {
        media: &media,
        derived: &derived,
        windows: Default::default(),
        shared: &Shared::new(1, 0),
        project: &project,
        rate: RATE,
        root: Some(root.path()),
        cancel: Default::default(),
    };
    let read = || separate_pass(&reader, &clip, 10000, 9000).unwrap();
    let (frames, first) = read();
    assert_eq!(frames, 9000);
    assert_eq!(read(), (0, first.clone()));
    let modified = path.metadata().unwrap().modified().unwrap();
    let key = crate::media_cache::media_key(&path).unwrap();
    let owner = Arc::downgrade(&media.decoded(&path).unwrap());
    media.clear();
    assert!(owner.upgrade().is_none());
    sample_with_gain(root.path(), RATE, -0.27);
    std::fs::File::options()
        .write(true)
        .open(&path)
        .unwrap()
        .set_modified(modified)
        .unwrap();
    assert_eq!(
        crate::media_cache::media_key(&path).unwrap().mtime,
        key.mtime
    );
    let (frames, replacement) = read();
    assert_eq!(frames, 9000);
    assert_ne!(replacement, first);
    assert_eq!(read(), (0, replacement.clone()));
    derived.clear();
    assert_eq!(derived.memory_bytes(), 0);
    assert_eq!(read(), (9000, replacement.clone()));

    let spool = MediaCache::new(Some(root.path().join("store")), 1024, 8 << 20);
    let disk = Reader {
        media: &spool,
        ..reader
    };
    derived.clear();
    for _ in 0..2 {
        assert_eq!(
            separate_pass(&disk, &clip, 10000, 9000).unwrap(),
            (9000, replacement.clone())
        );
        assert_eq!(derived.memory_bytes(), 0);
    }
}

#[test]
fn direct_clip_tape_history_obeys_clear_and_yields_budget_to_whole_bakes() {
    let root = tempfile::tempdir().unwrap();
    sample(root.path(), RATE);
    let media = MediaCache::new(None, 8 << 20, 0);
    let owner = media.decoded(&root.path().join("tape.wav")).unwrap();
    let limit = BLOCK * 8 * 8;
    let derived = DerivedCache::new(None, limit, 0);
    let key = Arc::new(Selection {
        generation: derived.tape_generation(),
        key: StretchKey::new(owner.key.clone(), RATE, 1.31, StretchMode::Varispeed, 1),
        owner: Arc::downgrade(&owner),
    });
    let read = |range: Range<usize>| Ok(Arc::new(vec![0.0; range.len() * 2]));
    assert!(
        derived
            .read_tape(&key, 0..BLOCK, |_| Err("cancelled".into()))
            .is_err()
    );
    assert_eq!(derived.memory_bytes(), 0);
    for start in [0, BLOCK, 0] {
        let missed = Cell::new(false);
        derived
            .read_tape(&key, start..start + BLOCK, |range| {
                missed.set(true);
                read(range)
            })
            .unwrap();
        assert!(missed.get());
        assert_eq!(derived.memory_bytes(), limit / 8);
    }
    let mut whole = key.key.clone();
    whole.target_rate *= 2;
    derived
        .get_or_bake(whole, limit, || Ok(vec![0.0; limit / 4]))
        .unwrap();
    assert_eq!(derived.memory_bytes(), limit);
    assert_eq!(derived.stats().evictions, 0);
    derived.clear();
    derived.read_tape(&key, 0..BLOCK, read).unwrap();
    assert_eq!(derived.memory_bytes(), 0);
}

fn stretch_project() -> Project {
    oc_dsl::parse(
        r#"@project "Block seek"
  tempo: 120
@audio_clip take [1:2 - 7:1] | track: deck
  file: "tape.wav"
@track deck | instrument: audio/clip
"#,
    )
    .unwrap()
}

#[test]
fn direct_clip_stretch_partial_bake_matches_spool_edges_crop_and_pitch() {
    use crate::stretch::{BLOCK_FRAMES as B, OVERLAP_FRAMES as O};
    for (rate, pitch, mode, disk) in [
        (48_000, 0.0, StretchMode::Musical, false),
        (44_100, 0.5, StretchMode::Percussive, true),
    ] {
        let root = tempfile::tempdir().unwrap();
        sample(root.path(), 48_000);
        let project = stretch_project();
        let mut clip = project.audio_clip(0).unwrap().clone();
        clip.stretch_mode = mode;
        clip.pitch = pitch;
        clip.offset_seconds = 1.0;
        clip.preserve_formants = false;
        clip.stereo_offset_seconds = 0.001;
        clip.fade_out_seconds = 0.17;
        if disk {
            clip.source_slice = tape(&project).source_slice;
        }
        let media = MediaCache::new(
            Some(root.path().join("media")),
            if disk { 1024 } else { 8 << 20 },
            32 << 20,
        );
        let derived = DerivedCache::new(Some(root.path().join("seek")), 1024, 32 << 20);
        let source = media
            .playback_source(
                &root.path().join("tape.wav"),
                rate,
                clip.source_slice,
                Default::default(),
            )
            .unwrap();
        clip.stretch = (2 * B + 507) as f64 / source.frames as f64;
        let plan = crate::stretch::resolve(&project, &clip, rate, source.frames).unwrap();
        let total = plan.output_frames(source.frames, rate);
        assert!(total > 2 * B && total < 2 * B + O);
        let reader = Reader {
            windows: Default::default(),
            shared: &Shared::new(1, 0),
            media: &media,
            derived: &derived,
            project: &project,
            rate,
            root: Some(root.path()),
            cancel: Default::default(),
        };
        let (start, length) = audio_clip::range_frames(&project, &clip, rate).unwrap();
        let at = start as usize;
        assert!(length as usize > total);
        let timeline = |position: usize| at + position - rate as usize;
        let mut full = vec![0.03; 2 * (timeline(total) + 32)];
        let reference = DerivedCache::new(Some(root.path().join("reference")), 1024, 32 << 20);
        audio_clip::mix_into_track_with_caches(
            &media,
            &reference,
            &mut full,
            &project,
            &clip,
            rate,
            Some(root.path()),
        )
        .unwrap();
        for (position, len) in [
            (B + O + 256, 200),
            (B + 103, 379),
            (B - 7, O + 25),
            (2 * B + 57, 100),
            (2 * B - 4, total - 2 * B + 31),
        ] {
            let first = timeline(position);
            let mut actual = vec![0.03; len * 2];
            assert!(reader.try_mix(&clip, first as u64, &mut actual).unwrap());
            for (i, (a, b)) in actual.iter().zip(&full[first * 2..]).enumerate() {
                assert_eq!(
                    a.to_bits(),
                    b.to_bits(),
                    "{mode:?} at {position} sample {i}"
                );
            }
            if position == 2 * B + 57 {
                // Make sure the short final head includes signal, even with
                // pitch conversion, trim, channel delay and fade-out.
                assert!(actual.iter().any(|&sample| sample != 0.03));
            }
            if position == 2 * B - 4 {
                let stop = (total - position) * 2;
                assert!(actual[..stop].iter().any(|&sample| sample != 0.03));
                assert!(actual[stop..].iter().all(|&sample| sample == 0.03));
            }
            let windows = reader.windows.borrow();
            assert!(windows.spans.len() <= 2);
            if position == B + O + 256 {
                assert_eq!(windows.spans.len(), 1);
                assert_eq!(windows.spans[0].range.start, B);
                assert!(actual.iter().any(|&sample| sample != 0.03));
            }
        }
        assert_eq!(derived.stats().bakes, 0);
        // A complete spool still owns the normal cache lookup and validation.
        let hit = Reader {
            derived: &reference,
            ..reader
        };
        assert!(
            !hit.try_mix(&clip, timeline(B) as u64, &mut [0.0; 24])
                .unwrap()
        );
    }
}

#[test]
fn direct_clip_stretch_partial_bake_requires_block_mode_and_current_decode() {
    let root = tempfile::tempdir().unwrap();
    sample(root.path(), 48_000);
    let project = stretch_project();
    let mut clip = project.audio_clip(0).unwrap().clone();
    clip.stretch_mode = StretchMode::Musical;
    clip.preserve_formants = false;
    clip.stretch = 0.8;
    clip.pitch = 24.0;
    let media = MediaCache::new(None, 8 << 20, 0);
    let derived = DerivedCache::new(Some(root.path().join("cache")), 1024, 32 << 20);
    let resident = DerivedCache::new(Some(root.path().join("resident")), 8 << 20, 32 << 20);
    let flag = std::sync::atomic::AtomicBool::new(false);
    let calls = Cell::new(0);
    let stop = || {
        calls.set(calls.get() + 1);
        calls.get() >= 12
    };
    let mut reader = Reader {
        windows: Default::default(),
        shared: &Shared::new(1, 0),
        media: &media,
        derived: &resident,
        project: &project,
        rate: 48_000,
        root: Some(root.path()),
        cancel: Default::default(),
    };
    let mut first = [0.0; 64];
    assert!(!reader.try_mix(&clip, 32_768, &mut first).unwrap());
    reader.derived = &derived;
    reader.cancel = ClipCancellation::new(&flag, &stop);
    assert!(
        reader
            .try_mix(&clip, 32_768, &mut first)
            .unwrap_err()
            .contains("cancelled")
    );
    assert!(reader.windows.borrow().spans.is_empty());
    reader.cancel = Default::default();
    assert!(reader.try_mix(&clip, 32_768, &mut first).unwrap());
    assert!(first.iter().any(|&sample| sample != 0.0));

    let path = root.path().join("tape.wav");
    let modified = path.metadata().unwrap().modified().unwrap();
    let key = crate::media_cache::media_key(&path).unwrap();
    let owner = Arc::downgrade(&media.decoded(&path).unwrap());
    media.clear();
    assert!(owner.upgrade().is_none());
    sample_with_gain(root.path(), 48_000, -0.27);
    std::fs::File::options()
        .write(true)
        .open(&path)
        .unwrap()
        .set_modified(modified)
        .unwrap();
    assert_eq!(
        crate::media_cache::media_key(&path).unwrap().mtime,
        key.mtime
    );
    let mut next = [0.0; 64];
    assert!(reader.try_mix(&clip, 32_768, &mut next).unwrap());
    assert_ne!(first, next);
    clip.warp_markers.push(AudioWarpMarker {
        source_seconds: 0.2,
        target_seconds: 0.1,
    });
    assert!(!blocks::eligible(&clip));
}

#[test]
fn direct_clip_stretch_continuous_subwindows_match_full_and_preserve_cache_ownership() {
    let root = tempfile::tempdir().unwrap();
    sample(root.path(), 48_000);
    let project = stretch_project();
    let mut clip = project.audio_clip(0).unwrap().clone();
    clip.stretch_mode = StretchMode::Musical;
    clip.preserve_formants = false;
    clip.stretch = 0.8;
    clip.offset_seconds = 0.42;
    clip.fade_in_seconds = 0.18;
    let media = MediaCache::new(None, 16 << 20, 0);
    let derived = DerivedCache::new(None, 16 << 20, 0);
    let dir = root.path().join("complete");
    let reference = DerivedCache::new(Some(dir.clone()), 16 << 20, 32 << 20);
    let flag = std::sync::atomic::AtomicBool::new(false);
    let calls = Cell::new(0);
    let stop = || {
        calls.set(calls.get() + 1);
        calls.get() >= 40
    };
    let mut reader = Reader {
        windows: Default::default(),
        shared: &Shared::new(1, 0),
        media: &media,
        derived: &derived,
        project: &project,
        rate: 44_100,
        root: Some(root.path()),
        cancel: Default::default(),
    };
    let mut full = vec![0.0; 2 * 8 * reader.rate as usize];
    audio_clip::mix_into_track_with_caches(
        &media,
        &reference,
        &mut full,
        &project,
        &clip,
        reader.rate,
        reader.root,
    )
    .unwrap();

    let mut buf = vec![0.0; 2 * 12_000];
    reader.cancel = ClipCancellation::new(&flag, &stop);
    assert!(
        reader
            .try_mix(&clip, 51_023, &mut buf)
            .unwrap_err()
            .contains("cancelled")
    );
    assert_eq!(derived.memory_bytes(), 0);
    reader.cancel = Default::default();
    for (start, frames) in [
        (51_023, 12_000),
        (51_023, 12_000),
        (19_999, 70_001),
        (277_777, 31_001),
    ] {
        let mut samples = vec![0.0; frames * 2];
        assert!(reader.try_mix(&clip, start as u64, &mut samples).unwrap());
        assert!(samples.iter().any(|&v| v != 0.0));
        assert_eq!(&samples, &full[start * 2..(start + frames) * 2]);
    }
    assert_eq!(derived.stats().bakes, 0);
    assert!((1..=derived.memory_cap() / 8).contains(&derived.memory_bytes()));

    reader.derived = &reference;
    assert!(!reader.try_mix(&clip, 51_023, &mut buf).unwrap());
    #[cfg(target_endian = "little")]
    {
        let disk = DerivedCache::new(Some(dir), 16 << 20, 32 << 20);
        let disk_reader = Reader {
            windows: Default::default(),
            derived: &disk,
            ..reader
        };
        assert!(!disk_reader.try_mix(&clip, 51_023, &mut buf).unwrap());
    }
    reader.derived = &derived;

    // Clearing a decode releases the source, even with a live derived span.
    let path = root.path().join("tape.wav");
    let modified = path.metadata().unwrap().modified().unwrap();
    let owner = Arc::downgrade(&media.decoded(&path).unwrap());
    media.clear();
    assert!(owner.upgrade().is_none());
    sample_with_gain(root.path(), 48_000, -0.27);
    std::fs::File::options()
        .write(true)
        .open(&path)
        .unwrap()
        .set_modified(modified)
        .unwrap();
    assert!(reader.try_mix(&clip, 51_023, &mut buf).unwrap());
    assert_ne!(&buf, &full[2 * 51_023..2 * 63_023]);
}

#[test]
fn direct_clip_stretch_tiny_musical_tail_survives_a_fresh_pass() {
    let root = tempfile::tempdir().unwrap();
    let rate = 32_000;
    sample(root.path(), rate);
    let project = stretch_project();
    let mut clip = project.audio_clip(0).unwrap().clone();
    clip.stretch_mode = StretchMode::Musical;
    clip.stretch = 0.8;
    clip.preserve_formants = false;
    let media = MediaCache::new(None, 8 << 20, 0);
    let derived = DerivedCache::new(None, 8 << 20, 0);
    let reader = Reader {
        windows: Default::default(),
        shared: &Shared::new(1, 0),
        media: &media,
        derived: &derived,
        project: &project,
        rate,
        root: Some(root.path()),
        cancel: Default::default(),
    };

    // Eight seconds times 0.8 gives 204,800 frames. The placement begins
    // half a second in. The guard intersects only the final 1,000 frames.
    let start = 16_000 + 204_800 - 1_000;
    let frames = 1_000 + rate as usize;
    let mut full = vec![0.03; (start + frames) * 2];
    audio_clip::mix_into_track_with_caches(
        &media,
        &DerivedCache::new(None, 8 << 20, 0),
        &mut full,
        &project,
        &clip,
        rate,
        reader.root,
    )
    .unwrap();
    let expected: Vec<_> = full[start * 2..].iter().map(|v| v.to_bits()).collect();
    assert!(expected[..2_000].iter().any(|&x| x != 0.03_f32.to_bits()));
    assert_eq!(
        separate_pass(&reader, &clip, start as u64, frames)
            .unwrap()
            .1,
        expected
    );

    // Use the real owner and plan. A cache miss here would repeat phase
    // analysis even though a fresh pass returns the same sample bits.
    let owner = media.decoded(&root.path().join("tape.wav")).unwrap();
    let plan = crate::stretch::resolve(&project, &clip, rate, 8 * rate as usize).unwrap();
    let selection = Arc::new(Selection {
        generation: derived.tape_generation(),
        key: StretchKey::for_clip(
            &owner.key,
            rate,
            &plan,
            resample::render_quality(&project),
            &clip,
        ),
        owner: Arc::downgrade(&owner),
    });
    let span = derived
        .read_tape(&selection, 203_800..204_800, |_| {
            Err("the musical tail would be analyzed again".into())
        })
        .unwrap();
    assert_eq!(span.range, 203_800..204_800);
    assert_eq!(
        separate_pass(&reader, &clip, start as u64, frames)
            .unwrap()
            .1,
        expected
    );
    assert_eq!(derived.stats().bakes, 0);

    // Same source, ratio and overlap. Linked tape must still read small
    // edges locally and must never borrow another algorithm's samples.
    clip.stretch_mode = StretchMode::Varispeed;
    for _ in 0..2 {
        assert_eq!(
            separate_pass(&reader, &clip, start as u64, frames)
                .unwrap()
                .0,
            1_000
        );
    }
}

#[test]
fn direct_clip_musical_blocks_share_processed_spans_across_readers() {
    let root = tempfile::tempdir().unwrap();
    sample(root.path(), RATE);
    let project = stretch_project();
    let mut clip = project.audio_clip(0).unwrap().clone();
    clip.stretch_mode = StretchMode::Musical;
    clip.stretch = 4.0;
    clip.pitch = 0.0;
    clip.preserve_formants = false;
    let media = MediaCache::new(None, 8 << 20, 0);
    let derived = DerivedCache::new(Some(root.path().join("spool")), 0, 32 << 20);
    let shared = Shared::new(2, 128 << 20);
    let mut first = vec![0.0; 3 * BLOCK * 2];
    let mut second = first.clone();
    BLOCK_READS.with(|reads| reads.set(0));
    let first_reader = Reader {
        windows: Default::default(),
        shared: &shared,
        media: &media,
        derived: &derived,
        project: &project,
        rate: RATE,
        root: Some(root.path()),
        cancel: Default::default(),
    };
    assert!(first_reader.try_mix(&clip, 0, &mut first).unwrap());
    let produced = BLOCK_READS.with(Cell::get);
    assert!(
        produced > 0,
        "the first reader must produce a processed block"
    );
    let second_reader = Reader {
        windows: Default::default(),
        shared: &shared,
        media: &media,
        derived: &derived,
        project: &project,
        rate: RATE,
        root: Some(root.path()),
        cancel: Default::default(),
    };
    assert!(second_reader.try_mix(&clip, 0, &mut second).unwrap());
    assert_eq!(BLOCK_READS.with(Cell::get), produced);
    assert_eq!(first, second);
}
