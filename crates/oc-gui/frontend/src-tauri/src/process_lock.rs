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

// A child created during the hold can share the description until exec.
// Release the reservation at our ownership boundary even in that interval.
struct Reservation {
    _file: File,
}

#[cfg(unix)]
impl Drop for Reservation {
    fn drop(&mut self) {
        if let Err(error) = crate::private_fs::unlock(&self._file) {
            log::warn!("Could not release the process lock: {error}");
        }
    }
}

struct Held {
    _reservation: Reservation,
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

/// Cleanup must never share a live project's lock, even in the same process.
/// Separate file descriptions also prevent an open while removal is underway.
pub(crate) struct CleanupLock {
    _shared: Reservation,
    _local: Reservation,
}

/// Exclusive nonblocking reservation for removing a saved conversation.
/// Unlike [`ProcessLock::acquire`], this conflicts with same-process owners as
/// well as other processes so pruning cannot delete an active conversation.
pub(crate) struct SessionCleanupLock {
    _reservation: Reservation,
}

impl SessionCleanupLock {
    pub(crate) fn for_path(path: &Path) -> Result<Self, LockError> {
        let held = held().lock().unwrap_or_else(|error| error.into_inner());
        if held.contains_key(path) {
            return Err(LockError::InUse);
        }
        // `lock_file` is nonblocking, so holding `held` across it prevents a
        // same-process `ProcessLock::acquire` from racing the file lock.
        let reservation = lock_file(path)?;
        Ok(Self {
            _reservation: reservation,
        })
    }
}

impl CleanupLock {
    pub(crate) fn for_key(key: &str) -> Result<Self, LockError> {
        if !crate::project_data::is_path_key(key) {
            return Err(LockError::Io(io::ErrorKind::InvalidInput.into()));
        }
        let shared = ProcessLock::checked_shared_path(key, &ProcessLock::account_data()?)?;
        Ok(Self {
            _shared: lock_file(&shared)?,
            _local: lock_file(&crate::project_data::project_lock_for_key(key))?,
        })
    }
}

fn lock_file(path: &Path) -> Result<Reservation, LockError> {
    if let Some(parent) = path.parent() {
        crate::private_fs::ensure_dir(parent).map_err(LockError::Io)?;
    }
    crate::private_fs::lock(path, LockMode::Exclusive, LockWait::NoWait)
        .map(|file| Reservation { _file: file })
        .map_err(|error| match error.kind() {
            io::ErrorKind::WouldBlock => LockError::InUse,
            _ => LockError::Io(error),
        })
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
        Self::acquire_in(path.as_ref())
    }

    /// A profile isolates conversations, but two profiles must still agree on
    /// the writer of the same canonical project. Keep the lock off the project
    /// inode because atomic saves replace that inode. Temporary folders and
    /// configuration profiles are per-launch choices, so coordinate in the
    /// account data directory even when those choices differ.
    pub(crate) fn project(project: &Path) -> Result<Self, LockError> {
        Self::project_in(project, &Self::account_data()?)
    }

    pub(crate) fn account_data() -> Result<PathBuf, LockError> {
        if cfg!(test) || oc_audio::private_fs::running_under_test() {
            return Ok(oc_audio::private_fs::test_root().join("account"));
        }
        #[cfg(windows)]
        let account = dirs::data_local_dir();
        #[cfg(not(windows))]
        let account = dirs::home_dir().map(|home| {
            #[cfg(target_os = "macos")]
            let relative = "Library/Application Support";
            #[cfg(not(target_os = "macos"))]
            let relative = ".local/share";
            home.join(relative)
        });
        account.filter(|path| path.is_absolute()).ok_or_else(|| {
            LockError::Io(io::Error::other(
                "Cannot resolve the account data directory for project locking",
            ))
        })
    }

    fn project_in(project: &Path, account: &Path) -> Result<Self, LockError> {
        let key = crate::project_data::path_key(project);
        let local = crate::project_data::project_lock_for_key(&key);
        let shared = Self::checked_shared_path(&key, account)?;
        let guard = Self::acquire(&shared)?;
        let mut lock = Self::acquire(local)?;
        lock._shared = Some(Box::new(guard));
        Ok(lock)
    }

    pub(crate) fn shared_directory(account: &Path) -> PathBuf {
        account.join("OpenCompose-project-locks")
    }

    fn checked_shared_path(key: &str, account: &Path) -> Result<PathBuf, LockError> {
        let parent = Self::shared_directory(account);
        if parent.symlink_metadata().is_ok_and(|entry| !entry.is_dir()) {
            return Err(LockError::Io(io::ErrorKind::PermissionDenied.into()));
        }
        Ok(parent.join(format!("{key}.lock")))
    }

    #[cfg(test)]
    fn shared_project_path(project: &Path, account: &Path) -> PathBuf {
        Self::checked_shared_path(&crate::project_data::path_key(project), account).unwrap()
    }

    /// Distinguish closing and reopening the same project or conversation.
    pub(crate) fn generation(&self) -> u64 {
        self.generation
    }

    fn acquire_in(path: &Path) -> Result<Self, LockError> {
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
        let reservation = lock_file(&path)?;
        held.insert(
            path.clone(),
            Held {
                _reservation: reservation,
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
                // Release once, after the last local owner leaves.
                held.remove(&self.path);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn other_process(path: &Path) -> Reservation {
        // A separate open is a separate file description, which is what a
        // second process presents to the lock; the same process can hold the
        // key again through the registry while this description stays locked.
        lock_file(path).unwrap()
    }

    #[test]
    fn a_foreign_profile_excludes_the_same_project() {
        let dir = tempfile::tempdir().unwrap();
        let project = dir.path().join("a song.ocp");
        let path =
            ProcessLock::shared_project_path(&project, &ProcessLock::account_data().unwrap());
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
    fn separate_profiles_and_temp_roots_contend_for_one_account_lock() {
        const CHILD: &str = "OC_TEST_LOCK_FIXTURE";
        if let Some(root) = std::env::var_os(CHILD) {
            let root = PathBuf::from(root);
            let project = root.join("music.ocp");
            let account = root.join("account");
            assert_ne!(ProcessLock::account_data().unwrap(), account);
            assert!(matches!(
                ProcessLock::project_in(&project, &account),
                Err(LockError::InUse)
            ));
            std::fs::write(root.join("refused"), b"").unwrap();
            return;
        }
        let root = oc_audio::private_fs::test_root();
        let account = ProcessLock::account_data().unwrap();
        assert_eq!(account, root.join("account"));
        let project = root.join("music.ocp");
        std::fs::write(&project, b"fixture").unwrap();
        let _guard = ProcessLock::project(&project).unwrap();
        let shared = ProcessLock::shared_project_path(&project, &account);
        assert!(oc_audio::private_fs::read_private(&shared, 0).is_ok());
        let other = tempfile::tempdir().unwrap();
        let status=std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact","process_lock::tests::separate_profiles_and_temp_roots_contend_for_one_account_lock"])
            .env(CHILD,&root)
            .env("TMPDIR",other.path())
            .env("TEMP",other.path())
            .env("TMP",other.path())
            .env("OPENCOMPOSE_CONFIG_DIR",other.path().join("config"))
            .status().unwrap();
        assert!(status.success());
        assert!(root.join("refused").is_file());
    }

    #[cfg(unix)]
    #[test]
    fn a_duplicate_description_cannot_extend_a_project_reservation() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("locks/song.lock");
        let first = ProcessLock::acquire(&path).unwrap();
        let last = ProcessLock::acquire(&path).unwrap();
        // A concurrent process launch can retain this description until exec.
        let inherited = held().lock().unwrap()[&path]
            ._reservation
            ._file
            .try_clone()
            .unwrap();
        drop(first);
        assert!(matches!(lock_file(&path), Err(LockError::InUse)));
        drop(last);
        let new_writer = lock_file(&path).unwrap();
        drop(inherited);
        assert!(matches!(ProcessLock::acquire(&path), Err(LockError::InUse)));
        drop(new_writer);
        ProcessLock::acquire(&path).unwrap();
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

    #[test]
    fn session_cleanup_lock_conflicts_with_same_process_and_foreign_owners() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("locks/session-active.lock");
        let same_process = ProcessLock::acquire(&path).unwrap();
        assert!(matches!(
            SessionCleanupLock::for_path(&path),
            Err(LockError::InUse)
        ));
        drop(same_process);

        let foreign = other_process(&path);
        assert!(matches!(
            SessionCleanupLock::for_path(&path),
            Err(LockError::InUse)
        ));
        drop(foreign);

        let cleanup = SessionCleanupLock::for_path(&path).unwrap();
        assert!(matches!(ProcessLock::acquire(&path), Err(LockError::InUse)));
        assert!(matches!(
            SessionCleanupLock::for_path(&path),
            Err(LockError::InUse)
        ));
        drop(cleanup);
        assert!(ProcessLock::acquire(&path).is_ok());
    }
}

#[cfg(all(test, unix))]
#[test]
fn project_lock_never_follows_a_redirected_shared_path() {
    let dir = tempfile::tempdir().unwrap();
    let project = dir.path().join("Unique.ocp");
    std::fs::write(&project, b"fixture").unwrap();
    let shared = ProcessLock::shared_project_path(&project, &ProcessLock::account_data().unwrap());
    crate::private_fs::ensure_dir(shared.parent().unwrap()).unwrap();
    std::os::unix::fs::symlink(&project, &shared).unwrap();
    let result = ProcessLock::project(&project);
    std::fs::remove_file(shared).unwrap();
    assert!(matches!(result, Err(LockError::Io(_))));
}
