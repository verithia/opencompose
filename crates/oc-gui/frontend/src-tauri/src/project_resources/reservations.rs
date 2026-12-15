//! One reservation namespace for provisional sample placement and Save As.
//! Readers declare their direct dependencies without opening the media.
use super::{Collection, MAX_FILES};
use crate::private_fs::{LockMode, LockWait};
use crate::process_lock::{LockError, ProcessLock};
use std::collections::BTreeSet;
use std::io;
use std::path::{Component, Path, PathBuf};

// Reading references in a plain save must not incur the file-copy limit.
const EXACT_REFERENCE_LIMIT: usize = 32;
const MAX_PARENT_PROBES: usize = 8;

// A collecting writer takes shared intent on each group it touches. Grouping
// a short prefix keeps nearby directories together.
fn intent_group(path: &Path) -> char {
    let prefix: PathBuf = path.components().take(6).collect();
    let key = crate::project_data::canonical_key(&prefix);
    char::from(key.as_bytes()[0])
}

#[derive(Debug, Default)]
pub(super) struct References {
    parents: BTreeSet<PathBuf>,
    broad: bool,
}

impl References {
    pub(super) fn insert(&mut self, root: &Path, parent: &Path) {
        if !self.broad {
            self.parents.insert(root.join(parent));
            if self.parents.len() > EXACT_REFERENCE_LIMIT {
                self.parents.clear();
                self.broad = true;
            }
        }
    }

    fn exact_keys(&self) -> Option<BTreeSet<String>> {
        if self.broad {
            return None;
        }
        self.parents
            .iter()
            .map(|parent| {
                let path = resolve_parent(parent)?;
                Some(crate::project_data::canonical_key(&path))
            })
            .collect()
    }
}

// Preserve missing media without opening it. Resolve directory aliases and
// `..` with the filesystem before using the spelling of any missing children.
fn resolve_parent(path: &Path) -> Option<PathBuf> {
    for ancestor in path.ancestors().take(MAX_PARENT_PROBES) {
        match ancestor.canonicalize() {
            Ok(resolved) => {
                let suffix = path.strip_prefix(ancestor).ok()?;
                if suffix.as_os_str().is_empty() {
                    return Some(resolved);
                }
                return suffix
                    .components()
                    .all(|part| matches!(part, Component::Normal(_)))
                    .then(|| resolved.join(suffix));
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(_) => return None,
        }
    }
    None
}

#[derive(Debug)]
pub(crate) struct ResourceLocks {
    pub(super) files: Vec<std::fs::File>,
    pub(super) intents: Vec<std::fs::File>,
}

#[cfg(unix)]
impl Drop for ResourceLocks {
    fn drop(&mut self) {
        for file in self.files.iter().chain(&self.intents) {
            if let Err(error) = crate::private_fs::unlock(file) {
                log::warn!("Could not release the staged media lock: {error}");
            }
        }
    }
}

impl ResourceLocks {
    fn path(locks: &Path, key: &str) -> PathBuf {
        locks.join(format!("resources-{key}.lock"))
    }

    /// Writers reserve the canonical directory before exposing the first
    /// file. Ordinary library searches must not create locks in every folder.
    pub(crate) fn read_sample_directory(directory: &Path) -> Result<Option<Self>, LockError> {
        let account = ProcessLock::account_data()?;
        let key = crate::project_data::canonical_key(directory);
        let locks = ProcessLock::shared_directory(&account);
        match Self::path(&locks, &key).symlink_metadata() {
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(LockError::Io(error)),
            Ok(_) => {}
        }
        Self::acquire(
            &account,
            BTreeSet::from([key]),
            LockMode::Shared,
            BTreeSet::new(),
            LockMode::Shared,
        )
        .map(Some)
    }

    // Project locks are reentrant within one process. A separate description
    // excludes overlapping operations even when they belong to the same app.
    fn acquire(
        account: &Path,
        directories: BTreeSet<String>,
        mode: LockMode,
        intents: BTreeSet<char>,
        intent_mode: LockMode,
    ) -> Result<Self, LockError> {
        let locks = ProcessLock::shared_directory(account);
        if locks.symlink_metadata().is_ok_and(|entry| !entry.is_dir()) {
            return Err(LockError::Io(io::ErrorKind::PermissionDenied.into()));
        }
        crate::private_fs::ensure_dir(&locks).map_err(LockError::Io)?;
        let acquire = |key: &str, mode| {
            crate::private_fs::lock(&Self::path(&locks, key), mode, LockWait::NoWait).map_err(
                |error| match error.kind() {
                    io::ErrorKind::WouldBlock => LockError::InUse,
                    _ => LockError::Io(error),
                },
            )
        };
        let mut guards = Self {
            files: Vec::with_capacity(directories.len()),
            intents: Vec::with_capacity(intents.len()),
        };
        for group in intents {
            guards
                .intents
                .push(acquire(&format!("intent-{group}"), intent_mode)?);
        }
        for key in directories {
            guards.files.push(acquire(&key, mode)?);
        }
        Ok(guards)
    }

    pub(crate) fn reserve_sample_directory(directory: &Path) -> Result<Self, LockError> {
        Self::sample_in(&ProcessLock::account_data()?, directory)
    }

    pub(super) fn sample_in(account: &Path, directory: &Path) -> Result<Self, LockError> {
        Self::acquire(
            account,
            BTreeSet::from([crate::project_data::canonical_key(directory)]),
            LockMode::Exclusive,
            BTreeSet::from([intent_group(directory)]),
            LockMode::Shared,
        )
    }

    pub(super) fn for_save(
        account: &Path,
        destination: &Path,
        collection: &Collection,
    ) -> Result<Self, String> {
        // A collector can overlap a nested project at any intermediate
        // directory. An in-place save can also refer down into a collector.
        let mut directories = BTreeSet::from([crate::project_data::canonical_key(destination)]);
        let mut intents = BTreeSet::new();
        let intent_mode = if let Some(exact) = collection.references.exact_keys() {
            directories.extend(exact);
            LockMode::Shared
        } else {
            // Unknown aliases may lead to any writer's canonical directory.
            // Take every bounded bucket without probing more dependencies.
            intents.extend('0'..='9');
            intents.extend('a'..='f');
            LockMode::Exclusive
        };
        if !collection.files.is_empty() {
            intents.insert(intent_group(destination));
        }
        let mut receiving = BTreeSet::new();
        for path in collection.files.keys() {
            for parent in path.ancestors().skip(1) {
                if parent.as_os_str().is_empty() || !receiving.insert(parent) {
                    break;
                }
                if receiving.len() > MAX_FILES {
                    return Err("Too many resource directories to reserve".into());
                }
            }
        }
        for parent in receiving {
            let path = destination.join(parent);
            if path
                .symlink_metadata()
                .is_ok_and(|entry| entry.file_type().is_symlink())
            {
                return Err("Save destination contains a symlink".into());
            }
            directories.insert(crate::project_data::path_key(&path));
            intents.insert(intent_group(&path));
        }
        let mode = if collection.files.is_empty() {
            LockMode::Shared
        } else {
            LockMode::Exclusive
        };

        Self::acquire(account, directories, mode, intents, intent_mode)
            .map_err(|error| error.to_string())
    }
}
