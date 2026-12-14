//! File identities for sampler prefixes. A region keeps a compact index, so
//! many lanes can resolve the same long search path without retaining copies.

use std::collections::HashMap;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use std::hash::{BuildHasher, Hasher, RandomState};

#[derive(PartialEq, Eq)]
struct Stamp {
    len: u64,
    modified: SystemTime,
    content: u64,
}

impl Stamp {
    fn read(
        path: &Path,
        budget: &mut u64,
        hash: &RandomState,
        stopped: &dyn Fn() -> bool,
    ) -> Option<Self> {
        let meta = path.metadata().ok()?;
        if !meta.is_file() || stopped() {
            return None;
        }
        let len = meta.len();
        let modified = meta.modified().ok()?;
        // Reserve the entire file before opening it. This cap is shared by
        // all distinct files in all lanes, including undecoded SFZ regions.
        *budget = budget.checked_sub(len)?;
        let content = content_stamp(path, len, hash, stopped)?;
        Some(Self {
            len,
            modified,
            content,
        })
    }
}

// Even fractional Unix change times can be shared by consecutive writes.
// Recheck the actual bytes with a process-local, keyed cache fingerprint.
// Read exact chunks so short reads never change the hasher's input framing.
fn content_stamp(
    path: &Path,
    len: u64,
    hash: &RandomState,
    stopped: &dyn Fn() -> bool,
) -> Option<u64> {
    let mut file = std::fs::File::open(path).ok()?;
    let mut hash = hash.build_hasher();
    let mut bytes = [0; 32 * 1024];
    let mut left = len as usize;
    while left > 0 {
        if stopped() {
            return None;
        }
        let count = bytes.len().min(left);
        file.read_exact(&mut bytes[..count]).ok()?;
        hash.write(&bytes[..count]);
        left -= count;
    }
    (file.read(&mut bytes[..1]).ok()? == 0).then(|| hash.finish())
}

struct Entry {
    index: u32,
    stamp: Stamp,
}

#[derive(Default)]
pub(super) struct Media {
    entries: HashMap<PathBuf, Entry>,
    fingerprint: RandomState,
    file_bytes: u64,
}

impl Media {
    /// On failure the caller discards the entire prefix including this table.
    pub(super) fn register<'a>(
        &mut self,
        paths: impl ExactSizeIterator<Item = &'a Path>,
        remaining: &mut usize,
        stopped: &dyn Fn() -> bool,
    ) -> Option<Box<[u32]>> {
        *remaining = remaining.checked_sub(paths.len().checked_mul(size_of::<u32>())?)?;
        let mut indices = Vec::with_capacity(paths.len());
        for path in paths {
            if stopped() {
                return None;
            }
            if let Some(entry) = self.entries.get(path) {
                indices.push(entry.index);
                continue;
            }
            // Account for both the identity and decoded pool path keys once.
            let key = size_of::<PathBuf>().checked_add(path.as_os_str().len())?;
            let bytes = key.checked_mul(2)?.checked_add(size_of::<Entry>())?;
            *remaining = remaining.checked_sub(bytes)?;
            let index = u32::try_from(self.entries.len()).ok()?;
            let mut budget = (super::MAX_ASSET_BYTES as u64).checked_sub(self.file_bytes)?;
            let stamp = Stamp::read(path, &mut budget, &self.fingerprint, stopped)?;
            self.file_bytes += stamp.len;
            self.entries.insert(path.to_owned(), Entry { index, stamp });
            indices.push(index);
        }
        Some(indices.into_boxed_slice())
    }

    pub(super) fn current(&self, stopped: &dyn Fn() -> bool) -> bool {
        let mut budget = self.file_bytes;
        self.entries.iter().all(|(path, entry)| {
            !stopped()
                && Stamp::read(path, &mut budget, &self.fingerprint, stopped).as_ref()
                    == Some(&entry.stamp)
        })
    }

    pub(super) fn index(&self, path: &Path) -> Option<u32> {
        self.entries.get(path).map(|entry| entry.index)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sampler_windows_budget_shared_paths_once_and_charge_each_zone_index() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("sample".repeat(18));
        std::fs::write(&path, b"pcm").unwrap();
        let mut media = Media::default();
        let mut remaining = 32 * 1024;
        let zones = || std::iter::repeat_n(path.as_path(), 4096);
        let first = media.register(zones(), &mut remaining, &|| false).unwrap();
        assert_eq!(&*first, &[0u32; 4096]);
        assert!(remaining < 16 * 1024 - 2 * path.as_os_str().len());
        assert!(media.register(zones(), &mut remaining, &|| false).is_none());
        let mut just_indices = 16 * 1024;
        let second = media
            .register(zones(), &mut just_indices, &|| false)
            .unwrap();
        assert_eq!(first, second);
        assert_eq!(just_indices, 0);
        assert_eq!(media.entries.len(), 1);
    }

    #[test]
    fn sampler_windows_refuse_aggregate_fingerprint_overflow_before_second_read() {
        let dir = tempfile::tempdir().unwrap();
        let one = dir.path().join("one");
        let other = dir.path().join("other");
        std::fs::write(&one, b"123").unwrap();
        std::fs::write(&other, b"456").unwrap();
        let mut media = Media {
            file_bytes: super::super::MAX_ASSET_BYTES as u64 - 5,
            ..Media::default()
        };
        let mut room = 8192;
        media
            .register([one.as_path(); 2].into_iter(), &mut room, &|| false)
            .unwrap();
        assert_eq!(media.file_bytes, super::super::MAX_ASSET_BYTES as u64 - 2);
        assert!(
            media
                .register([other.as_path()].into_iter(), &mut room, &|| false)
                .is_none()
        );
        assert!(media.index(&other).is_none());
    }

    #[test]
    fn sampler_windows_content_stamp_checks_cancel_and_file_length() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("sample");
        std::fs::write(&path, b"pcm").unwrap();
        let hash = RandomState::new();
        let first = content_stamp(&path, 3, &hash, &|| false).unwrap();
        assert!(content_stamp(&path, 3, &hash, &|| true).is_none());
        assert!(content_stamp(&path, 2, &hash, &|| false).is_none());
        assert!(content_stamp(&path, 4, &hash, &|| false).is_none());
        std::fs::write(&path, b"new").unwrap();
        assert_ne!(first, content_stamp(&path, 3, &hash, &|| false).unwrap());
    }
}
