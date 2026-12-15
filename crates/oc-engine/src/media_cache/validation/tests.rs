use super::*;
use crate::media_cache::media_key;
use oc_dsl::{authored::SourceRange, units::ExactDecimal};
use std::{cell::Cell, fs, sync::atomic::AtomicBool};

fn wave(path: &Path, channels: u16, bits: u16, float: bool, rate: u32, frames: usize) {
    let spec = hound::WavSpec {
        channels,
        sample_rate: rate,
        bits_per_sample: bits,
        sample_format: if float {
            hound::SampleFormat::Float
        } else {
            hound::SampleFormat::Int
        },
    };
    let mut writer = hound::WavWriter::create(path, spec).unwrap();
    for i in 0..frames * channels as usize {
        let n = (i % 3257) as i32 - 1628;
        if float {
            writer.write_sample(n as f32 / 4096.).unwrap();
        } else {
            writer.write_sample(n).unwrap();
        }
    }
    writer.finalize().unwrap();
}

fn crop(end: i128) -> AudioSourceSlice {
    AudioSourceSlice {
        range: Some(SourceRange {
            start: ExactDecimal::new(1, 3).unwrap(),
            end: ExactDecimal::new(end, 3).unwrap(),
        }),
        reverse: true,
    }
}

#[test]
fn earlier_pcm_uses_complete_packets_and_rechecks_each_placement_crop() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("input.wav");
    for channels in [1, 2] {
        for bits in [16, 24, 32] {
            wave(&path, channels, bits, bits == 32, 44_100, 34_567);
            let cache = MediaCache::new(None, 1 << 20, 0);
            let read = |slice| cache.earlier_frames(&path, 44_100, slice, Default::default());
            assert_eq!(read(None).unwrap(), 34_567);
            assert_eq!(read(Some(crop(701))).unwrap(), 30_915 - 45);
            assert!(
                read(Some(crop(800)))
                    .unwrap_err()
                    .to_string()
                    .contains("source_range")
            );
            let frames = cache
                .earlier_frames(&path, 48_000, Some(crop(234)), Default::default())
                .unwrap();
            assert_eq!(cache.stats().decodes, 0);
            assert_eq!(cache.lock_inner().validated.len(), 1);
            let full = audio_clip::decode(&path).unwrap();
            let active = cache
                .playback_source(&path, 48_000, Some(crop(234)), Default::default())
                .unwrap();
            assert_eq!(active.frames, frames);
            assert_eq!(cache.stats().decodes, 1);
            assert_eq!(
                active.entry.read_window(0..full.frames()).unwrap(),
                *full.samples
            );
            assert!(cache.lock_inner().validated.is_empty());
            assert_eq!(read(None).unwrap(), full.frames());
            assert_eq!(cache.stats().decodes, 1);
        }
    }
}

#[test]
fn earlier_pcm_rejects_or_counts_truncated_and_excessive_input_like_the_decoder() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("input.wav");
    let cache = MediaCache::new(None, 1 << 20, 0);
    let compare = || {
        let actual = cache
            .earlier_frames(&path, 44_100, None, Default::default())
            .map_err(String::from);
        let expected = audio_clip::decode(&path).map(|d| d.frames());
        assert_eq!(actual, expected);
    };
    wave(&path, 2, 32, true, 44_100, 34_567);
    fs::File::options()
        .write(true)
        .open(&path)
        .unwrap()
        .set_len(83_777)
        .unwrap();
    compare();
    fs::write(&path, b"broken").unwrap();
    compare();
    wave(&path, 2, 16, false, 1, 1_801);
    let actual = cache
        .earlier_frames(&path, 1, None, Default::default())
        .unwrap_err();
    assert_eq!(
        String::from(actual),
        audio_clip::decode(&path).err().unwrap()
    );
}

#[test]
fn earlier_pcm_preserves_disk_hits_and_ordinary_fallbacks() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("input.wav");
    let root = dir.path().join("cache");
    wave(&path, 2, 32, true, 48_000, 27_001);
    let cache = MediaCache::new(Some(root.clone()), 1 << 20, 4 << 20);
    let read = |cache: &MediaCache| {
        cache
            .earlier_frames(&path, 48_000, None, Default::default())
            .unwrap()
    };
    assert_eq!(read(&cache), 27_001);
    assert_eq!(cache.stats().disk_writes, 0);
    assert!(!root.join(media_key(&path).unwrap().file_name()).exists());
    cache.decoded(&path).unwrap();
    assert_eq!(cache.stats().disk_writes, 1);
    let other = MediaCache::new(Some(root), 1 << 20, 4 << 20);
    assert_eq!(read(&other), 27_001);
    assert_eq!(other.stats().disk_hits, 0);
    assert_eq!(other.stats().decoded_frames, 0);
    assert!(other.lock_inner().validated.is_empty());
    let tiny = MediaCache::new(None, 1, 0);
    assert_eq!(read(&tiny), 27_001);
    assert_eq!(tiny.stats().decodes, 1);
    // Integer 32-bit PCM is deliberately not a validation shortcut.
    wave(&path, 2, 32, false, 48_000, 9_777);
    assert_eq!(read(&cache), 9_777);
    assert_eq!(cache.stats().decodes, 2);
}

#[test]
fn earlier_pcm_checks_cancellation_generation_and_bounds() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("input.wav");
    wave(&path, 2, 32, true, 48_000, 12_345);
    let cache = MediaCache::new(None, 256 << 10, 0);
    let stop = AtomicBool::new(false);
    let polls = Cell::new(0);
    let observe = || {
        polls.set(polls.get() + 1);
        polls.get() == 5
    };
    let result = cache.earlier_frames(&path, 48_000, None, ClipCancellation::new(&stop, &observe));
    assert!(result.unwrap_err().to_string().contains("cancelled"));
    assert!(cache.lock_inner().validated.is_empty());
    polls.set(0);
    let clear = || {
        if observe() {
            cache.clear();
        }
        false
    };
    assert_eq!(
        cache
            .earlier_frames(&path, 48_000, None, ClipCancellation::new(&stop, &clear))
            .unwrap(),
        12_345
    );
    assert!(cache.lock_inner().validated.is_empty());
    for name in ["input.wav", "another.wav", "third.wav"] {
        let test = dir.path().join(name);
        if test != path {
            fs::copy(&path, &test).unwrap();
        }
        assert_eq!(
            cache
                .earlier_frames(&test, 48_000, None, Default::default())
                .unwrap(),
            12_345
        );
        assert_eq!(cache.lock_inner().validated.len(), 1);
    }
    cache.clear();
    assert!(cache.lock_inner().validated.is_empty());
}

#[cfg(unix)]
#[test]
fn earlier_pcm_reuses_aliases_and_not_replacements_with_identical_size_and_mtime() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("input.wav");
    let alias = dir.path().join("alias.wav");
    let other = dir.path().join("replacement.wav");
    wave(&path, 2, 16, false, 48_000, 12_345);
    std::os::unix::fs::symlink(&path, &alias).unwrap();
    let cache = MediaCache::new(None, 1 << 20, 0);
    let read = |path: &Path| cache.earlier_frames(path, 48_000, None, Default::default());
    let old = media_key(&path).unwrap();
    assert_eq!(read(&path).unwrap(), 12_345);
    let stop = AtomicBool::new(false);
    let calls = Cell::new(0);
    let check = || {
        calls.set(calls.get() + 1);
        false
    };
    assert_eq!(
        cache
            .earlier_frames(&alias, 48_000, None, ClipCancellation::new(&stop, &check))
            .unwrap(),
        12_345
    );
    assert_eq!(calls.get(), 1);
    let time = fs::metadata(&path).unwrap().modified().unwrap();
    wave(&other, 2, 16, false, 24_000, 12_345);
    fs::File::options()
        .write(true)
        .open(&other)
        .unwrap()
        .set_modified(time)
        .unwrap();
    fs::rename(&other, &path).unwrap();
    assert_ne!(old, media_key(&alias).unwrap());
    assert_eq!(read(&alias).unwrap(), 24_690);
    fs::remove_file(&path).unwrap();
    assert!(read(&alias).is_err());
}

#[test]
fn earlier_pcm_fallback_cannot_repopulate_a_cleared_cache() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("input.wav");
    // Integer S32 needs the full decoder after the validation probe.
    wave(&path, 2, 32, false, 48_000, 12_345);
    let cache = MediaCache::new(Some(dir.path().join("cache")), 1 << 20, 4 << 20);
    let stop = AtomicBool::new(false);
    let polls = Cell::new(0);
    let clear_at_gate = || {
        polls.set(polls.get() + 1);
        if polls.get() == 2 {
            cache.clear();
        }
        false
    };
    let cancel = ClipCancellation::new(&stop, &clear_at_gate);
    assert_eq!(
        cache.earlier_frames(&path, 48_000, None, cancel).unwrap(),
        12_345
    );
    assert!(polls.get() >= 2);
    assert!(cache.lock_inner().entries.is_empty());
    assert_eq!(cache.disk_usage().cached_bytes, 0);
    assert_eq!(cache.stats().decodes, 0);
    assert_eq!(cache.decoded(&path).unwrap().frames(), 12_345);
    assert_eq!(cache.stats().decodes, 1);
}

#[test]
fn earlier_pcm_waiter_rechecks_the_path_after_another_reader_finishes() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("input.wav");
    wave(&path, 2, 16, false, 48_000, 12_345);
    let cache = MediaCache::new(None, 1 << 20, 0);
    let stop = AtomicBool::new(false);
    let polls = Cell::new(0);
    // The second poll is just before locking the per-key gate. Run the
    // other reader to completion there, then unlink before resuming.
    let before_lock = || {
        polls.set(polls.get() + 1);
        if polls.get() == 2 {
            let read = cache.earlier_frames(&path, 48_000, None, Default::default());
            assert_eq!(read.unwrap(), 12_345);
            assert_eq!(cache.lock_inner().validated.len(), 1);
            fs::remove_file(&path).unwrap();
        }
        false
    };
    let cancel = ClipCancellation::new(&stop, &before_lock);
    let result = cache.earlier_frames(&path, 48_000, None, cancel);
    assert!(!path.exists());
    assert!(result.unwrap_err().to_string().contains("file not found"));
}

#[test]
fn earlier_mp3_validates_packets_without_writing_a_spool_or_peaks() {
    // Unpadded 128 kbit/s MPEG-1 Layer III stereo frames with silent granules.
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("audio.mp3");
    let mut frame = [0_u8; 417];
    frame[..4].copy_from_slice(&[0xff, 0xfb, 0x90, 0x00]);
    fs::write(&path, frame.repeat(32)).unwrap();
    let normal = audio_clip::decode(&path).unwrap();
    assert_eq!(normal.frames(), 32 * 1152);
    let cache = MediaCache::new(Some(dir.path().join("cache")), 1 << 20, 1 << 20);
    let stop = AtomicBool::new(false);
    let polls = Cell::new(0);
    let observe = || {
        polls.set(polls.get() + 1);
        polls.get() == 10
    };
    let cancelled = ClipCancellation::new(&stop, &observe);
    assert!(
        cache
            .earlier_frames(&path, 44_100, None, cancelled)
            .is_err()
    );
    assert!(cache.lock_inner().validated.is_empty());
    assert_eq!(
        cache
            .earlier_frames(&path, 44_100, None, Default::default())
            .unwrap(),
        normal.frames()
    );
    assert_eq!(cache.stats().decodes, 0);
    assert_eq!(cache.disk_usage().cached_bytes, 0);
    assert_eq!(cache.lock_inner().validated.len(), 1);
    let active = cache.decoded(&path).unwrap();
    assert_eq!(
        active.read_window(0..normal.frames()).unwrap(),
        *normal.samples
    );
    assert_eq!(cache.stats().decodes, 1);
    assert!(cache.lock_inner().validated.is_empty());
}

#[test]
fn earlier_pcm_reads_only_the_cached_header_and_falls_back_on_a_bad_header() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("input.wav");
    let root = dir.path().join("cache");
    wave(&path, 2, 32, true, 48_000, 27_001);
    let writer = MediaCache::new(Some(root.clone()), 1 << 20, 4 << 20);
    writer.decoded(&path).unwrap();
    assert_eq!(writer.stats().decoded_frames, 27_001);
    let read = |cache: &MediaCache| {
        cache
            .earlier_frames(&path, 48_000, None, Default::default())
            .unwrap()
    };
    let reader = MediaCache::new(Some(root.clone()), 1 << 20, 4 << 20);
    assert_eq!(read(&reader), 27_001);
    assert_eq!(reader.stats().decodes, 0);
    assert_eq!(reader.stats().disk_hits, 0);
    assert_eq!(reader.stats().decoded_frames, 0);

    // A truncated cache header cannot certify the placement. Validation then
    // takes the regular decode path and still reports the media shape.
    let cache_file = root.join(media_key(&path).unwrap().file_name());
    fs::File::options()
        .write(true)
        .open(&cache_file)
        .unwrap()
        .set_len(20)
        .unwrap();
    let fallback = MediaCache::new(Some(root), 1 << 20, 4 << 20);
    assert_eq!(read(&fallback), 27_001);
    assert_eq!(fallback.stats().decodes, 1);
    assert_eq!(fallback.stats().decoded_frames, 27_001);
}
