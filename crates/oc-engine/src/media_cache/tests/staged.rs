use super::*;

const FRAMES: usize = 34_567;

#[test]
fn a_native_spill_publishes_with_only_metadata_space_and_survives_a_peer_clear() {
    let dir = tempfile::tempdir().unwrap();
    let media = dir.path().join("source.wav");
    let folder = dir.path().join("cache");
    write_wav(&media, FRAMES);
    let reference = MediaCache::new(None, 1 << 20, 0).decoded(&media).unwrap();
    let peaks = reference.pyramid().to_bytes();
    let metadata = (CACHE_HEADER_BYTES + peaks.len()) as u64;
    let payload = FRAMES as u64 * 8;
    let cap = 512 << 10;
    let cache = MediaCache::new(Some(folder.clone()), 4096, cap);
    // A second PCM-sized reservation cannot succeed. The original native
    // spill must become the cache file with only header and peaks added.
    let occupied = cache.publishing.reserve(cap - metadata).unwrap();
    let entry = cache.decoded(&media).unwrap();
    assert_eq!(cache.stats().disk_writes, 1);
    drop(occupied);
    let usage = cache.disk_usage();
    assert_eq!(usage.temporary_bytes, 0);
    assert_eq!(usage.cached_bytes, metadata + payload);
    assert_eq!(usage.open_cached_bytes, usage.cached_bytes);
    let target = folder.join(entry.key.file_name());
    let bytes = fs::read(&target).unwrap();
    assert_eq!(bytes[4], PCM_FIRST);
    let end = CACHE_HEADER_BYTES + payload as usize;
    let expected = reference.read_window(0..FRAMES).unwrap();
    assert_eq!(
        &bytes[CACHE_HEADER_BYTES..end],
        bytemuck::cast_slice::<f32, u8>(&expected)
    );
    assert_eq!(&bytes[end..], peaks.as_slice());
    assert!(entry.pcm.window(FRAMES..FRAMES + 1).is_err());

    let peer = MediaCache::new(Some(folder), 1 << 20, cap);
    let hit = peer.decoded(&media).unwrap();
    assert_eq!(peer.stats().disk_hits, 1);
    assert!(hit.pcm.is_resident());
    assert_eq!(hit.read_window(0..FRAMES).unwrap(), expected);
    assert_eq!(hit.pyramid().to_bytes(), peaks);
    peer.clear();
    assert!(target.exists());
    assert_eq!(entry.read_window(0..FRAMES).unwrap(), expected);
    drop(entry);
    drop(cache);
    peer.clear();
    assert!(!target.exists());
}

#[test]
fn a_full_metadata_pool_still_allows_exactly_one_private_source_spill() {
    let dir = tempfile::tempdir().unwrap();
    let media = dir.path().join("source.wav");
    write_wav(&media, FRAMES);
    let cap = FRAMES as u64 * 8;
    let cache = MediaCache::new(Some(dir.path().join("cache")), 4096, cap);
    let occupied = cache.publishing.reserve(cap).unwrap();
    let entry = cache.decoded(&media).unwrap();
    drop(occupied);
    assert_eq!(cache.stats().disk_writes, 0);
    assert_eq!(cache.disk_usage().temporary_bytes, cap);
    let reference = MediaCache::new(None, 1 << 20, 0).decoded(&media).unwrap();
    assert_eq!(
        entry.read_window(0..FRAMES).unwrap(),
        reference.read_window(0..FRAMES).unwrap()
    );
    cache.clear();
    drop(entry);
    assert_eq!(cache.disk_usage().temporary_bytes, 0);
}

#[test]
fn cancellation_or_clear_during_peak_publication_leaves_no_partial_cache_file() {
    use std::cell::Cell;
    use std::sync::atomic::AtomicBool;

    for cancel in [true, false] {
        let dir = tempfile::tempdir().unwrap();
        let media = dir.path().join("source.wav");
        let folder = dir.path().join("cache");
        write_wav(&media, FRAMES);
        let cache = MediaCache::new(Some(folder.clone()), 4096, 512 << 10);
        let peer = MediaCache::new(Some(folder.clone()), 4096, 512 << 10);
        let triggered = Cell::new(false);
        let dropped = AtomicBool::new(false);
        let interrupt = || {
            if cache.publishing.used() > CACHE_HEADER_BYTES as u64
                && !triggered.replace(true)
                && !cancel
            {
                peer.clear();
            }
            triggered.get() && cancel
        };
        let result = cache.decode_at_generation(
            &media,
            cache.generation.current(),
            ClipCancellation::new(&dropped, &interrupt),
        );
        assert!(triggered.get());
        assert_eq!(result.is_err(), cancel);
        assert_eq!(cache.stats().disk_writes, 0);
        assert!(!folder.join(media_key(&media).unwrap().file_name()).exists());
        if let Ok(private) = result {
            let reference = MediaCache::new(None, 1 << 20, 0).decoded(&media).unwrap();
            assert_eq!(
                private.read_window(0..FRAMES).unwrap(),
                reference.read_window(0..FRAMES).unwrap()
            );
        }
        cache.clear();
        assert_eq!(peer.disk_usage().temporary_bytes, 0);
        assert_eq!(peer.decoded(&media).unwrap().frames(), FRAMES);
        assert_eq!(peer.stats().disk_writes, 1);
    }
}

#[test]
fn read_legacy_spilled_pcm_and_reject_a_corrupt_trailing_pyramid() {
    let dir = tempfile::tempdir().unwrap();
    let media = dir.path().join("source.wav");
    let folder = dir.path().join("cache");
    write_wav(&media, FRAMES);
    let target = folder.join(media_key(&media).unwrap().file_name());
    let resident = MediaCache::new(Some(folder.clone()), 1 << 20, 512 << 10);
    let reference = resident.decoded(&media).unwrap();
    assert_eq!(fs::read(&target).unwrap()[4], PEAKS_FIRST);
    let cache = MediaCache::new(Some(folder.clone()), 4096, 512 << 10);
    let hit = cache.decoded(&media).unwrap();
    assert_eq!(cache.stats().disk_hits, 1);
    assert!(!hit.pcm.is_resident());
    assert_eq!(
        hit.read_window(0..FRAMES).unwrap(),
        reference.read_window(0..FRAMES).unwrap()
    );
    drop(hit);
    cache.clear();
    drop(cache.decoded(&media).unwrap());
    drop(cache);
    let mut bytes = fs::read(&target).unwrap();
    assert_eq!(bytes[4], PCM_FIRST);
    bytes[CACHE_HEADER_BYTES + FRAMES * 8] ^= 1;
    fs::write(&target, bytes).unwrap();
    let clean = MediaCache::new(Some(folder), 4096, 512 << 10);
    let restored = clean.decoded(&media).unwrap();
    assert_eq!(clean.stats().disk_hits, 0);
    assert_eq!(clean.stats().decodes, 1);
    assert_eq!(
        restored.pyramid().to_bytes(),
        reference.pyramid().to_bytes()
    );
    assert_eq!(
        restored.read_window(0..FRAMES).unwrap(),
        reference.read_window(0..FRAMES).unwrap()
    );
}

#[test]
fn both_cache_layouts_rebuild_incomplete_peak_metadata_before_transient_analysis() {
    for (memory, version) in [(1 << 20, PEAKS_FIRST), (4096, PCM_FIRST)] {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("source.wav");
        let folder = root.path().join("cache");
        write_wav(&path, FRAMES);
        let cache = MediaCache::new(Some(folder.clone()), memory, 512 << 10);
        let original = cache.decoded(&path).unwrap();
        let expected = original.pyramid();
        let target = folder.join(original.key.file_name());
        drop(original);
        drop(cache);
        let bytes = fs::read(&target).unwrap();
        assert_eq!(bytes[4], version);
        let peaks = CACHE_HEADER_BYTES + if version == PCM_FIRST { FRAMES * 8 } else { 0 };
        let base = peaks + crate::audio_peaks::HEADER_BYTES;
        let second = base + 8 + expected.levels[0].buckets() * 12;
        // Preserve all outer lengths and source identity. Damage just the
        // inner body length or one level's time grid, including a coarse level.
        for (field, value) in [
            (base - 4, 0),
            (base, crate::audio_peaks::BASE_BUCKET_FRAMES * 2),
            (second, crate::audio_peaks::BASE_BUCKET_FRAMES),
        ] {
            let mut damaged = bytes.clone();
            damaged[field..field + 4].copy_from_slice(&value.to_le_bytes());
            fs::write(&target, damaged).unwrap();
            let fresh = MediaCache::new(Some(folder.clone()), memory, 512 << 10);
            let repaired = fresh.decoded(&path).unwrap();
            assert_eq!(fresh.stats().disk_hits, 0);
            assert_eq!(fresh.stats().decodes, 1);
            assert_eq!(repaired.pyramid(), expected);
            assert!(repaired.pyramid().source_transients(0.0, 0.25, 8).is_ok());
        }
    }
}

#[test]
fn a_final_buffer_write_error_prevents_publication() {
    struct RefuseWrite;
    impl Write for RefuseWrite {
        fn write(&mut self, _: &[u8]) -> std::io::Result<usize> {
            Err(std::io::Error::other("write refused"))
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    let dir = tempfile::tempdir().unwrap();
    let media = dir.path().join("short.wav");
    let path = dir.path().join("result.ocm");
    write_wav(&media, 64);
    let entry = MediaCache::new(None, 1 << 20, 0).decoded(&media).unwrap();
    let result = persist_cache_file(
        tempfile::NamedTempFile::new_in(dir.path()),
        &path,
        |_| write_peaks_first(RefuseWrite, &[], &[], &entry, ClipCancellation::default()),
        || Some(()),
    );
    assert!(!path.exists());
    assert_eq!(result.unwrap_err().to_string(), "write refused");
}

#[test]
fn header_only_budget_keeps_the_private_audio_without_publishing() {
    let dir = tempfile::tempdir().unwrap();
    let media = dir.path().join("short.wav");
    write_wav(&media, FRAMES);
    let cap = 512 << 10;
    let cache = MediaCache::new(Some(dir.path().join("cache")), 4096, cap);
    let occupied = cache
        .publishing
        .reserve(cap - CACHE_HEADER_BYTES as u64)
        .unwrap();
    let private = cache.decoded(&media).unwrap();
    drop(occupied);
    assert_eq!(cache.publishing.used(), CACHE_HEADER_BYTES as u64);
    assert_eq!(cache.stats().disk_writes, 0);
    let reference = MediaCache::new(None, 1 << 20, 0).decoded(&media).unwrap();
    assert_eq!(
        private.read_window(0..FRAMES).unwrap(),
        reference.read_window(0..FRAMES).unwrap()
    );
    cache.clear();
    drop(private);
    assert_eq!(cache.disk_usage().temporary_bytes, 0);
    assert_eq!(cache.publishing.used(), 0);
}

#[test]
fn cancellation_after_one_peak_block_releases_both_leases() {
    use std::cell::Cell;
    use std::sync::atomic::AtomicBool;

    let dir = tempfile::tempdir().unwrap();
    let media = dir.path().join("long.wav");
    let folder = dir.path().join("cache");
    let frames = 3_000_000;
    write_wav(&media, frames);
    let cache = MediaCache::new(Some(folder.clone()), 4096, 32 << 20);
    let dropped = AtomicBool::new(false);
    let blocks = Cell::new(0);
    let interrupt = || {
        if cache.publishing.used() > 256 * 1024 {
            blocks.set(blocks.get() + 1);
        }
        blocks.get() >= 2
    };
    let result = cache.decode_at_generation(
        &media,
        cache.generation.current(),
        ClipCancellation::new(&dropped, &interrupt),
    );
    assert!(result.is_err());
    assert!(blocks.get() >= 2);
    assert_eq!(cache.stats().disk_writes, 0);
    assert!(!folder.join(media_key(&media).unwrap().file_name()).exists());
    assert_eq!(cache.disk_usage().temporary_bytes, 0);
    assert_eq!(cache.publishing.used(), 0);
}
