//! An exclusive lock a resource keeps for as long as one process uses it.
//!
//! The lock is an advisory whole-file lock held on a file under the app's data
//! folder. `flock` conflicts per open file description, so a process that
//! already holds a key keeps one shared description and reference count; the
//! same process may acquire the key again until every guard is dropped.

use std::collections::HashMap;
use std::fs::File;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

use crate::private_fs::{LockMode, LockWait};

/// Why a resource lock was not acquired.
#[derive(Debug)]
pub enum LockError {
    /// Another open file description holds the lock.
    InUse,
    /// The lock file could not be opened or locked.
    Io(io::Error),
}

impl LockError {
    pub fn is_in_use(&self) -> bool {
        matches!(self, Self::InUse)
    }
}

impl std::fmt::Display for LockError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::InUse => formatter.write_str("another process is using this resource"),
            Self::Io(error) => error.fmt(formatter),
        }
    }
}

impl std::error::Error for LockError {}

struct Held {
    _file: File,
    holders: usize,
}

fn held() -> &'static Mutex<HashMap<PathBuf, Held>> {
    static HELD: OnceLock<Mutex<HashMap<PathBuf, Held>>> = OnceLock::new();
    HELD.get_or_init(|| Mutex::new(HashMap::new()))
}

/// One process's hold on a lock file. The last guard to drop releases it.
pub struct ProcessLock {
    path: PathBuf,
    generation: u64,
    // A project also participates in the machine's profile-independent lock.
    _shared: Option<Box<ProcessLock>>,
}

impl ProcessLock {
    /// Open and exclusively lock `path`, without waiting.
    ///
    /// The open file description stays in the process registry until every
    /// guard for this path drops. A second guard for a path this process
    /// already holds therefore succeeds even though a separate open of the
    /// same file would conflict, which is how the panel and its own turn share
    /// a conversation.
    pub fn acquire(path: impl AsRef<Path>) -> Result<Self, LockError> {
        Self::acquire_in(path.as_ref(), true)
    }

    /// A profile isolates conversations, but two profiles must still agree on
    /// the writer of the same canonical project. Keep the lock off the project
    /// inode because atomic saves replace that inode. The lock in the system
    /// temporary directory carries no project data or credentials.
    pub(crate) fn project(project: &Path) -> Result<Self, LockError> {
        let local = crate::project_data::project_lock_path(project);
        let shared = Self::shared_project_path(project);
        let guard = Self::acquire_in(&shared, false)?;
        let mut lock = Self::acquire(local)?;
        lock._shared = Some(Box::new(guard));
        Ok(lock)
    }

    fn shared_project_path(project: &Path) -> PathBuf {
        std::env::temp_dir().join(format!(
            "opencompose-project-{}.lock",
            crate::project_data::path_key(project)
        ))
    }

    /// Distinguish closing and reopening the same project or conversation.
    pub(crate) fn generation(&self) -> u64 {
        self.generation
    }

    fn acquire_in(path: &Path, private: bool) -> Result<Self, LockError> {
        use std::sync::atomic::{AtomicU64, Ordering};
        static NEXT: AtomicU64 = AtomicU64::new(1);
        let generation = NEXT.fetch_add(1, Ordering::Relaxed);
        let path = path.to_path_buf();
        let mut held = held().lock().unwrap_or_else(|error| error.into_inner());
        if let Some(entry) = held.get_mut(&path) {
            entry.holders += 1;
            return Ok(Self {
                path,
                generation,
                _shared: None,
            });
        }
        if private && let Some(parent) = path.parent() {
            crate::private_fs::ensure_dir(parent).map_err(LockError::Io)?;
        }
        let file = crate::private_fs::lock(&path, LockMode::Exclusive, LockWait::NoWait).map_err(
            |error| match error.kind() {
                io::ErrorKind::WouldBlock => LockError::InUse,
                _ => LockError::Io(error),
            },
        )?;
        held.insert(
            path.clone(),
            Held {
                _file: file,
                holders: 1,
            },
        );
        Ok(Self {
            path,
            generation,
            _shared: None,
        })
    }
}

impl Drop for ProcessLock {
    fn drop(&mut self) {
        let mut held = held().lock().unwrap_or_else(|error| error.into_inner());
        if let Some(entry) = held.get_mut(&self.path) {
            entry.holders = entry.holders.saturating_sub(1);
            if entry.holders == 0 {
                // Dropping the last description releases the lock.
                held.remove(&self.path);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn other_process(path: &Path) -> File {
        // A separate open is a separate file description, which is what a
        // second process presents to the lock; the same process can hold the
        // key again through the registry while this description stays locked.
        crate::private_fs::lock(path, LockMode::Exclusive, LockWait::NoWait).unwrap()
    }

    #[test]
    fn a_foreign_profile_excludes_the_same_project() {
        let dir = tempfile::tempdir().unwrap();
        let project = dir.path().join("a song.ocp");
        let path = ProcessLock::shared_project_path(&project);
        let first = ProcessLock::project(&project).unwrap();
        assert!(crate::private_fs::lock(&path, LockMode::Exclusive, LockWait::NoWait).is_err());
        drop(first);
        let other = other_process(&path);
        assert!(matches!(
            ProcessLock::project(&project),
            Err(LockError::InUse)
        ));
        drop(other);
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn a_second_holder_is_refused_until_the_first_drops() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("locks/project.test.lock");
        let guard = ProcessLock::acquire(&path).unwrap();
        {
            let again = ProcessLock::acquire(&path).unwrap();
            assert!(again.path == path, "same process re-acquires");
        }
        drop(guard);
        let foreign = other_process(&path);
        assert!(matches!(ProcessLock::acquire(&path), Err(LockError::InUse)));
        drop(foreign);
        assert!(ProcessLock::acquire(&path).is_ok());
    }
}

#[cfg(all(test, unix))]
#[test]
fn project_lock_never_follows_a_redirected_shared_path() {
    let dir = tempfile::tempdir().unwrap();
    let project = dir.path().join("Unique.ocp");
    std::fs::write(&project, b"fixture").unwrap();
    let shared = ProcessLock::shared_project_path(&project);
    std::os::unix::fs::symlink(&project, &shared).unwrap();
    let result = ProcessLock::project(&project);
    std::fs::remove_file(shared).unwrap();
    assert!(matches!(result, Err(LockError::Io(_))));
}
