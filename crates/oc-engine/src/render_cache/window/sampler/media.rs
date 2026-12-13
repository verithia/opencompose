//! File identities for sampler prefixes. A region keeps a compact index, so
//! many lanes can resolve the same long search path without retaining copies.

use std::collections::HashMap;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use md5::{Digest, Md5};

#[derive(PartialEq, Eq)]
struct Stamp {
    len: u64,
    modified: SystemTime,
    version: Version,
}

#[derive(PartialEq, Eq)]
enum Version {
    #[cfg(unix)]
    File {
        device: u64,
        inode: u64,
        changed: i64,
        nanos: i64,
    },
    Content([u8; 16]),
}

impl Stamp {
    fn read(path: &Path, stopped: &dyn Fn() -> bool) -> Option<Self> {
        let meta = path.metadata().ok()?;
        if !meta.is_file() || stopped() {
            return None;
        }
        let len = meta.len();
        let modified = meta.modified().ok()?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            // A rename changes the inode, an in-place write changes ctime
            // even when an importer restores the original modification time.
            if meta.ctime_nsec() != 0 {
                return Some(Self {
                    len,
                    modified,
                    version: Version::File {
                        device: meta.dev(),
                        inode: meta.ino(),
                        changed: meta.ctime(),
                        nanos: meta.ctime_nsec(),
                    },
                });
            }
        }
        // Non-Unix targets and whole-second ctimes lack that evidence.
        // They pay one bounded streaming read per distinct sample per request.
        Some(Self {
            len,
            modified,
            version: Version::Content(content_stamp(path, len, stopped)?),
        })
    }
}

fn content_stamp(path: &Path, len: u64, stopped: &dyn Fn() -> bool) -> Option<[u8; 16]> {
    if len > super::MAX_ASSET_BYTES as u64 {
        return None;
    }
    let mut file = std::fs::File::open(path).ok()?;
    let mut hash = Md5::new();
    let mut bytes = [0; 32 * 1024];
    let mut left = len as usize;
    while left > 0 {
        if stopped() {
            return None;
        }
        let count = bytes.len().min(left);
        file.read_exact(&mut bytes[..count]).ok()?;
        hash.update(&bytes[..count]);
        left -= count;
    }
    (file.read(&mut bytes[..1]).ok()? == 0).then(|| hash.finalize().into())
}

struct Entry {
    index: u32,
    stamp: Stamp,
}

#[derive(Default)]
pub(super) struct Media {
    entries: HashMap<PathBuf, Entry>,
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
            let stamp = Stamp::read(path, stopped)?;
            self.entries.insert(path.to_owned(), Entry { index, stamp });
            indices.push(index);
        }
        Some(indices.into_boxed_slice())
    }

    pub(super) fn current(&self, stopped: &dyn Fn() -> bool) -> bool {
        self.entries.iter().all(|(path, entry)| {
            !stopped() && Stamp::read(path, stopped).as_ref() == Some(&entry.stamp)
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
    fn sampler_windows_content_stamp_checks_cancel_and_file_length() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("sample");
        std::fs::write(&path, b"pcm").unwrap();
        let first = content_stamp(&path, 3, &|| false).unwrap();
        assert!(content_stamp(&path, 3, &|| true).is_none());
        assert!(content_stamp(&path, 2, &|| false).is_none());
        assert!(content_stamp(&path, 4, &|| false).is_none());
        std::fs::write(&path, b"new").unwrap();
        assert_ne!(first, content_stamp(&path, 3, &|| false).unwrap());
    }
}
