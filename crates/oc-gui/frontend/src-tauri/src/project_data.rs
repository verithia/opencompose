//! What the app keeps for a project outside the project's own folder, and the
//! one identity every store uses for it.
//!
//! - A project, and a workspace folder, is found by its **path key**: the
//!   first 8 bytes of the SHA-256 of its canonical path, in hex. The edit
//!   history, the AI note, the conversations of a workspace and the recovery
//!   copies all key by it, so one path names the same data everywhere.
//! - A project file is recognised after a move outside the app by its
//!   **content SHA-256**, which the history's marker records each time the app
//!   reads or writes the file.
//! - [`relocate`] moves or copies everything keyed by one path to another;
//!   Move Project, Save As and an open that recognised a moved file all call
//!   it. [`stale`] removes what belongs to files that are gone.

use std::io::Read;
use std::path::{Path, PathBuf};

use sha2::{Digest, Sha256};

pub mod relocate;
pub mod stale;

pub(crate) use relocate::PendingRelocation;
pub use relocate::{Relocation, RelocationReport, StoreOutcome, relocate};

/// The folder under the app's data folder that holds the resource locks.
pub const LOCKS_DIR: &str = "locks";

/// Largest file [`content_sha256`] reads; a larger file is not a project the
/// parser accepts.
pub const MAX_FINGERPRINT_BYTES: u64 = 256 * 1024 * 1024;

/// A stored owner is a hint, not permission to touch that file. On macOS
/// even canonicalizing a seemingly local path can follow an alias into a
/// protected folder or another volume. Keep passive work inside the stores.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum OwnerAccess {
    StoredOnly,
    Inspect,
}

impl OwnerAccess {
    pub(crate) const BACKGROUND: Self = if cfg!(target_os = "macos") {
        Self::StoredOnly
    } else {
        Self::Inspect
    };

    pub(crate) fn inspect<T>(self, probe: impl FnOnce() -> T) -> Option<T> {
        (self == Self::Inspect).then(probe)
    }

    pub(crate) fn is_gone(self, path: &Path) -> bool {
        self.inspect(|| is_gone(path)).unwrap_or(false)
    }
}

/// The canonical form of `path`. A file that does not exist (not yet saved,
/// or moved away) resolves through its folder, so its key is the same before
/// and after it exists.
pub fn canonical_path(path: &Path) -> PathBuf {
    if let Ok(resolved) = std::fs::canonicalize(path) {
        return resolved;
    }
    match (path.parent(), path.file_name()) {
        (Some(parent), Some(name)) => std::fs::canonicalize(parent)
            .map(|parent| parent.join(name))
            .unwrap_or_else(|_| path.to_path_buf()),
        _ => path.to_path_buf(),
    }
}

/// The path key of a project file or a workspace folder.
pub fn path_key(path: &Path) -> String {
    canonical_key(&canonical_path(path))
}

pub(crate) fn canonical_key(canonical: &Path) -> String {
    let digest = Sha256::digest(canonical.to_string_lossy().as_bytes());
    digest[..8]
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// The folder every resource lock lives under, outside the user's project
/// folders and outside the data a sweep removes.
pub fn locks_root() -> PathBuf {
    crate::private_fs::config_dir().join(LOCKS_DIR)
}

/// The lock file that keeps one project open in one process.
pub fn project_lock_path(project: &Path) -> PathBuf {
    project_lock_for_key(&path_key(project))
}

pub(crate) fn project_lock_for_key(key: &str) -> PathBuf {
    locks_root().join(format!("project-{key}.lock"))
}

/// Whether `name` has the shape of a path key.
pub fn is_path_key(name: &str) -> bool {
    name.len() == 16
        && name
            .bytes()
            .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
}

/// Whether `value` is a SHA-256 in lowercase or uppercase hex.
pub fn is_sha256(value: &str) -> bool {
    value.len() == 64 && value.bytes().all(|c| c.is_ascii_hexdigit())
}

/// The SHA-256 of the file at `path`, in hex; `None` when it cannot be read or
/// is larger than any project.
pub fn content_sha256(path: &Path) -> Option<String> {
    let file = std::fs::File::open(path).ok()?;
    if file.metadata().ok()?.len() > MAX_FINGERPRINT_BYTES {
        return None;
    }
    let mut hasher = Sha256::new();
    std::io::copy(&mut file.take(MAX_FINGERPRINT_BYTES), &mut hasher).ok()?;
    Some(format!("{:x}", hasher.finalize()))
}

/// The SHA-256 of `bytes`, in hex; `None` when they exceed any project.
pub fn content_sha256_bytes(bytes: &[u8]) -> Option<String> {
    if bytes.len() as u64 > MAX_FINGERPRINT_BYTES {
        return None;
    }
    Some(format!("{:x}", Sha256::digest(bytes)))
}

/// Only a chain of missing entries below a reachable directory establishes
/// deletion. A dangling link can point to a temporarily unavailable volume.
pub fn is_gone(path: &Path) -> bool {
    is_gone_with(path, Path::symlink_metadata)
}

fn is_gone_with(
    path: &Path,
    inspect: impl Fn(&Path) -> std::io::Result<std::fs::Metadata>,
) -> bool {
    for entry in path.ancestors() {
        match inspect(entry) {
            Ok(meta) => return entry != path && meta.is_dir() && !is_mount_parent(entry),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(_) => return false,
        }
    }
    false
}

fn is_mount_parent(dir: &Path) -> bool {
    if dir.parent().is_none() {
        return true;
    }
    // Linux desktop mounts can leave both the user and volume directories
    // behind. The runtime media directory itself can also disappear.
    dir == Path::new("/run")
        || [
            ("/Volumes", 1),
            ("/mnt", 1),
            ("/media", 2),
            ("/run/media", 2),
        ]
        .iter()
        .any(|(root, depth)| {
            dir.strip_prefix(root)
                .is_ok_and(|tail| tail.components().count() <= *depth)
        })
}

/// Total size of the files under `dir`, recursively; 0 when it is missing.
pub fn dir_bytes(dir: &Path) -> u64 {
    let Ok(read) = std::fs::read_dir(dir) else {
        return 0;
    };
    read.flatten()
        .map(|entry| match entry.metadata() {
            Ok(meta) if meta.is_dir() => dir_bytes(&entry.path()),
            Ok(meta) => meta.len(),
            Err(_) => 0,
        })
        .sum()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn passive_owner_checks_are_lazy_including_path_resolution() {
        let calls = std::cell::Cell::new(0);
        let resolve = || calls.set(calls.get() + 1);
        assert_eq!(OwnerAccess::StoredOnly.inspect(resolve), None);
        assert_eq!(calls.get(), 0);
        assert_eq!(OwnerAccess::Inspect.inspect(resolve), Some(()));
        assert_eq!(calls.get(), 1);
        assert_eq!(
            OwnerAccess::BACKGROUND == OwnerAccess::StoredOnly,
            cfg!(target_os = "macos")
        );
    }

    #[test]
    fn a_path_key_is_stable_before_and_after_the_file_exists() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("song.ocp");
        let before = path_key(&file);
        std::fs::write(&file, "x").unwrap();
        assert_eq!(path_key(&file), before);
        assert!(is_path_key(&before));
    }

    #[test]
    fn a_file_is_gone_only_when_its_volume_is_reachable() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("song.ocp");
        assert!(is_gone(&file));
        assert!(is_gone(&dir.path().join("deleted/folder/song.ocp")));
        std::fs::write(&file, "x").unwrap();
        assert!(!is_gone(&file));
        for mount in [
            Path::new("/Volumes"),
            Path::new("/mnt"),
            Path::new("/media/listener"),
            Path::new("/run/media/listener"),
        ] {
            let volume = mount.join("offline");
            let project = volume.join("song.ocp");
            // A mount point can remain as an empty directory after unmount.
            for nearest in volume.ancestors() {
                assert!(!is_gone_with(&project, |entry| {
                    if entry == nearest {
                        dir.path().metadata()
                    } else {
                        Err(std::io::ErrorKind::NotFound.into())
                    }
                }));
            }
            let library = volume.join("library");
            assert!(is_gone_with(&library.join("song.ocp"), |entry| {
                if entry == library {
                    dir.path().metadata()
                } else {
                    Err(std::io::ErrorKind::NotFound.into())
                }
            }));
        }
    }

    #[test]
    fn an_unreachable_project_or_ancestor_keeps_its_data() {
        use std::io::ErrorKind;

        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("library");
        let project = folder.join("song.ocp");
        for kind in [
            ErrorKind::PermissionDenied,
            ErrorKind::TimedOut,
            ErrorKind::Interrupted,
        ] {
            for blocked in [&project, &folder] {
                let gone = is_gone_with(&project, |entry| {
                    if entry == blocked {
                        Err(kind.into())
                    } else {
                        entry.symlink_metadata()
                    }
                });
                assert!(!gone, "{blocked:?} returned {kind:?}");
            }
        }
        assert!(is_gone(&project));
    }

    #[cfg(unix)]
    #[test]
    fn a_dangling_link_keeps_its_own_data_and_its_descendants() {
        let dir = tempfile::tempdir().unwrap();
        let link = dir.path().join("library");
        std::os::unix::fs::symlink(dir.path().join("offline"), &link).unwrap();
        assert!(!is_gone(&link));
        assert!(!is_gone(&link.join("song.ocp")));
    }

    #[test]
    fn the_content_hash_follows_the_bytes() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("song.ocp");
        std::fs::write(&file, "abc").unwrap();
        assert_eq!(
            content_sha256(&file).as_deref(),
            Some("ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad")
        );
        assert_eq!(content_sha256(&dir.path().join("missing.ocp")), None);
    }
}
