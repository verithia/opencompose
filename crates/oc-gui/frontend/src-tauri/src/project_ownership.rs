//! Project leases and evidence from the regular-file handle they protect.
//!
//! A project lock orders cooperating OpenCompose writers. This module adds the
//! evidence that an uncooperative writer did not change the target between a
//! read and its installation.
use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};

use oc_audio::bounded_file::{BoundedRegularFile, ReadError, open_regular_no_follow};
use sha2::{Digest, Sha256};

use crate::process_lock::ProcessLock;

pub(crate) use oc_audio::bounded_file::{FileIdentity, FileStamp, identity_of};

pub(crate) fn open_directory_handle(path: &Path) -> Option<File> {
    let mut options = std::fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        let flags = libc::O_DIRECTORY | libc::O_NOFOLLOW;
        #[cfg(target_os = "linux")]
        let flags = flags | libc::O_PATH;
        options.custom_flags(flags);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
        use windows_sys::Win32::Storage::FileSystem::{
            FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT,
        };
        options
            .access_mode(windows_sys::Win32::Storage::FileSystem::FILE_READ_ATTRIBUTES)
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT | FILE_FLAG_BACKUP_SEMANTICS);
        let file = options.open(path).ok()?;
        let metadata = file.metadata().ok()?;
        (metadata.is_dir() && metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT == 0)
            .then_some(file)
    }
    #[cfg(not(windows))]
    {
        let file = options.open(path).ok()?;
        file.metadata().ok()?.is_dir().then_some(file)
    }
}

pub(crate) fn still_names_directory(root: &Path, original: &File) -> bool {
    let Some(identity) = identity_of(original).ok().flatten() else {
        return false;
    };
    open_directory_handle(root).and_then(|current| identity_of(&current).ok().flatten())
        == Some(identity)
}

/// Check the directory and its regular file entry against retained ownership.
pub(crate) fn still_names_media_file(path: &Path, parent: &File, identity: FileIdentity) -> bool {
    path.parent()
        .is_some_and(|directory| still_names_directory(directory, parent))
        && open_regular_no_follow(path)
            .ok()
            .and_then(|current| identity_of(&current).ok().flatten())
            == Some(identity)
}

/// The resource directory and storage key observed when the document adopts its path.
#[derive(Clone, Debug)]
pub(crate) struct ProjectOrigin {
    directory: Arc<OnceLock<File>>,
    directory_identity: Option<FileIdentity>,
    file_only: Option<Arc<FileEvidence>>,
    pub(crate) storage_key: String,
}

impl ProjectOrigin {
    pub(crate) fn capture(path: &Path) -> Self {
        Self::from_canonical(&crate::project_data::canonical_path(path))
    }

    pub(crate) fn from_canonical(path: &Path) -> Self {
        let root = parent_directory(path);
        let directory = open_directory_handle(root);
        let directory_identity = directory
            .as_ref()
            .and_then(|file| identity_of(file).ok().flatten());
        #[cfg(unix)]
        let directory_identity = directory_identity.or_else(|| {
            use std::os::unix::fs::MetadataExt;
            // A file-only grant can leave directory metadata visible
            // even when opening a directory handle is denied.
            std::fs::symlink_metadata(root)
                .ok()
                .filter(|metadata| metadata.is_dir() && metadata.ino() != 0)
                .map(|metadata| FileIdentity::Unix {
                    dev: metadata.dev(),
                    ino: metadata.ino(),
                })
        });
        Self {
            directory_identity,
            directory: Arc::new(directory.map_or_else(OnceLock::new, OnceLock::from)),
            file_only: None,
            storage_key: crate::project_data::canonical_key(path),
        }
    }

    pub(crate) fn pinned_resource_directory(&self, path: &Path) -> Option<&File> {
        let original = self.directory.get()?;
        let root = parent_directory(path).canonicalize().ok()?;
        still_names_directory(&root, original).then_some(original)
    }

    pub(crate) fn names_resource_directory(&self, path: &Path) -> bool {
        self.pinned_resource_directory(path).is_some()
    }

    /// Pin the parent granted after opening a file-only project. Each clone
    /// shares the pin, so subsequent calls enforce the same directory.
    pub(crate) fn recover_resource_directory(&self, path: &Path) -> bool {
        if self.directory.get().is_some() {
            return self.names_resource_directory(path);
        }
        // An unchanged file may be a hard link in a replacement folder.
        let (Some(original), Some(identity)) = (&self.file_only, self.directory_identity) else {
            return false;
        };
        let Ok(root) = parent_directory(path).canonicalize() else {
            return false;
        };
        let Some(name) = path.file_name() else {
            return false;
        };
        let Some(directory) = open_directory_handle(&root) else {
            return false;
        };
        if identity_of(&directory).ok().flatten() != Some(identity)
            || crate::project_data::canonical_key(&root.join(name)) != self.storage_key
            || original.verify(path).is_err()
            || !still_names_directory(&root, &directory)
        {
            return false;
        }
        // A concurrent caller may have pinned the directory first.
        let _ = self.directory.set(directory);
        self.names_resource_directory(path)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct FileFingerprint {
    pub(crate) identity: Option<FileIdentity>,
    pub(crate) length: u64,
    pub(crate) sha256: [u8; 32],
}

impl FileFingerprint {
    /// Fingerprint one complete handle within the length admitted by the caller.
    pub(crate) fn of_handle(file: &mut File, limit: u64) -> io::Result<Self> {
        let before = file.metadata()?;
        let read_limit = before
            .len()
            .checked_add(1)
            .filter(|_| before.len() <= limit)
            .ok_or_else(|| io::Error::other("file exceeds the read limit"))?;
        let identity = identity_of(file)?;
        let position = file.stream_position()?;
        file.seek(SeekFrom::Start(0))?;
        let mut hash = Sha256::new();
        let read = io::copy(&mut Read::by_ref(file).take(read_limit), &mut hash);
        file.seek(SeekFrom::Start(position))?;
        let length = read?;
        let after = file.metadata()?;
        if length != before.len()
            || after.len() != before.len()
            || after.modified()? != before.modified()?
        {
            return Err(io::Error::other("file changed while it was read"));
        }
        Ok(Self {
            identity,
            length,
            sha256: hash.finalize().into(),
        })
    }

    pub(crate) fn hex_digest(&self) -> String {
        format!("{:x}", sha2::digest::Output::<Sha256>::from(self.sha256))
    }

    pub(crate) fn of_bytes(identity: Option<FileIdentity>, bytes: &[u8]) -> Self {
        Self {
            identity,
            length: bytes.len() as u64,
            sha256: Sha256::digest(bytes).into(),
        }
    }
}

#[derive(Debug)]
pub(crate) struct FileEvidence {
    stamp: FileStamp,
    pub(crate) fingerprint: FileFingerprint,
    file: File,
}

mod publication;
pub(crate) use publication::{
    FileExpectation, PreparedTarget, capture_expectation, publish_new_name, replace_staged,
};

pub(crate) fn read_project_file(path: &Path) -> Result<(Vec<u8>, FileEvidence), ReadError> {
    FileEvidence::open(path, project_source_limit())
}

pub(crate) fn project_source_limit() -> usize {
    let limits = oc_dsl::source_map::SourceLimits::default().document;
    limits.max_encoded_bytes.min(limits.max_decoded_bytes)
}

/// A target lock plus the fingerprint observed while reading under it.
pub(crate) struct ProjectLease {
    path: PathBuf,
    lock: Option<ProcessLock>,
    pub(crate) origin: ProjectOrigin,
    observed: Option<Arc<FileEvidence>>,
    created: Option<FileFingerprint>,
}

impl ProjectLease {
    pub(crate) fn acquire(path: &Path) -> Result<Self, crate::process_lock::LockError> {
        Ok(Self {
            path: path.to_path_buf(),
            lock: Some(ProcessLock::project(path)?),
            origin: ProjectOrigin::capture(path),
            observed: None,
            created: None,
        })
    }

    pub(crate) fn path(&self) -> &Path {
        &self.path
    }

    pub(crate) fn read(&mut self, limit: usize) -> Result<Vec<u8>, ReadError> {
        let (bytes, observed) = FileEvidence::open(&self.path, limit)?;
        self.remember(observed);
        Ok(bytes)
    }

    pub(crate) fn verify_observed(&self) -> io::Result<()> {
        if let Some(observed) = &self.observed {
            // A file picker can grant access to just the document. Keep
            // checking that handle even when its parent was never readable.
            // Collection and in-place publication still require the directory.
            if self.origin.directory.get().is_some()
                && !self.origin.names_resource_directory(&self.path)
            {
                return Err(io::Error::other("the project folder changed while opening"));
            }
            observed.verify(&self.path)?;
        }
        Ok(())
    }

    pub(crate) fn observed(&self) -> Option<&FileFingerprint> {
        self.observed.as_ref().map(|observed| &observed.fingerprint)
    }

    /// Stage the complete new document before claiming its public name.
    pub(crate) fn create(&mut self, written: &[u8]) -> io::Result<()> {
        let directory = parent_directory(&self.path);
        let mut staged = tempfile::Builder::new()
            .prefix(".ocp-new-")
            .tempfile_in(directory)?;
        staged.write_all(written)?;
        staged.as_file().sync_all()?;
        let identity = identity_of(staged.as_file())?
            .ok_or_else(|| io::Error::other("cannot verify the new project file identity"))?;
        let fingerprint = FileFingerprint::of_bytes(Some(identity), written);
        let mut file = staged
            .persist_noclobber(&self.path)
            .map_err(|error| error.error)?;
        self.created = Some(fingerprint.clone());
        let stamp = FileStamp::read(&file)?;
        if FileFingerprint::of_handle(&mut file, fingerprint.length)? != fingerprint {
            return Err(io::Error::other("the new project file has changed"));
        }
        let observed = FileEvidence {
            stamp,
            fingerprint,
            file,
        };
        observed.verify(&self.path)?;
        self.remember(observed);
        Ok(())
    }

    fn remember(&mut self, observed: FileEvidence) {
        let observed = Arc::new(observed);
        if self.origin.directory.get().is_none() {
            self.origin.file_only = Some(Arc::clone(&observed));
        }
        self.observed = Some(observed);
    }

    #[cfg(test)]
    pub(crate) fn lock_generation(&self) -> u64 {
        self.lock
            .as_ref()
            .expect("active project lease")
            .generation()
    }

    /// Commit the file and transfer its lock while retaining the read evidence.
    pub(crate) fn commit_lock(&mut self) -> ProcessLock {
        self.created = None;
        self.lock.take().expect("active project lease")
    }
}

impl Drop for ProjectLease {
    fn drop(&mut self) {
        if let Some(created) = &self.created
            && let Err(error) = withdraw_owned_file(&self.path, created)
        {
            log::warn!("Could not withdraw the uninstalled project: {error}");
        }
    }
}

fn parent_directory(path: &Path) -> &Path {
    path.parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or(Path::new("."))
}

fn park_file(path: &Path) -> io::Result<tempfile::TempPath> {
    let parked = tempfile::Builder::new()
        .prefix(".ocp-park-")
        .tempfile_in(parent_directory(path))?
        .into_temp_path();
    std::fs::rename(path, &parked)?;
    Ok(parked)
}

/// Restore a parked file only if its public name is free. Retain the
/// parked file when a different writer owns the name.
fn restore_parked_file(parked: tempfile::TempPath, path: &Path) -> io::Result<()> {
    if let Err(error) = parked.persist_noclobber(path) {
        let reason = error.error;
        let retained = error.path.keep()?;
        return Err(io::Error::other(format!(
            "{reason}; the parked project remains at {}",
            retained.display()
        )));
    }
    Ok(())
}

/// Move can cross volumes. Publish a verified copy without replacing any
/// backup that already belongs to the destination.
pub(crate) fn copy_backup(from: &Path, to: &Path, saved: &FileEvidence) -> io::Result<()> {
    saved.verify(from)?;
    let mut output = tempfile::NamedTempFile::new_in(parent_directory(to))?;
    let mut input = open_regular_no_follow(from)?.take(saved.fingerprint.length + 1);
    io::copy(&mut input, &mut output)?;
    output.as_file().sync_all()?;
    let copy = FileFingerprint::of_handle(output.as_file_mut(), saved.fingerprint.length)?;
    if copy.sha256 != saved.fingerprint.sha256 {
        return Err(io::Error::other("backup changed during move"));
    }
    saved.verify(from)?;
    output.persist_noclobber(to).map_err(|e| e.error)?;
    Ok(())
}

pub(crate) fn withdraw_owned_file(path: &Path, expected: &FileFingerprint) -> io::Result<()> {
    if expected.identity.is_none() {
        return Err(io::Error::other("cannot verify file ownership for cleanup"));
    }
    withdraw_checked(path, |current| {
        let mut file = open_regular_no_follow(current)?;
        Ok(identity_of(&file)? == expected.identity
            && file.metadata()?.len() == expected.length
            && FileFingerprint::of_handle(&mut file, expected.length)? == *expected)
    })
}

pub(crate) fn withdraw_if(path: &Path, ours: impl Fn(&Path) -> bool) -> io::Result<()> {
    withdraw_checked(path, |current| Ok(ours(current)))
}

fn withdraw_checked(path: &Path, ours: impl Fn(&Path) -> io::Result<bool>) -> io::Result<()> {
    match ours(path) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error),
        Ok(false) => return Ok(()),
        Ok(true) => {}
    }
    // The entry may have changed between the first check and the rename.
    // On any verification error restore it, even when we cannot identify it.
    let parked = park_file(path)?;
    if !matches!(ours(&parked), Ok(true)) {
        restore_parked_file(parked, path)?;
    }
    Ok(())
}

impl FileEvidence {
    /// Qualify bytes that the caller wrote and synced through this handle.
    pub(crate) fn written(file: File, bytes: &[u8]) -> io::Result<Self> {
        let stamp = FileStamp::read(&file)?;
        let fingerprint = FileFingerprint::of_bytes(Some(stamp.identity), bytes);
        if stamp.length != fingerprint.length {
            return Err(io::Error::other("the staged project file changed length"));
        }
        Ok(Self {
            stamp,
            fingerprint,
            file,
        })
    }

    pub(crate) fn inspect(mut file: File, limit: u64) -> io::Result<Self> {
        let stamp = FileStamp::read(&file)?;
        let fingerprint = FileFingerprint::of_handle(&mut file, limit)?;
        if FileStamp::read(&file)? != stamp {
            return Err(io::Error::other("the file changed while it was being read"));
        }
        Ok(Self {
            stamp,
            fingerprint,
            file,
        })
    }

    fn open(path: &Path, limit: usize) -> Result<(Vec<u8>, Self), ReadError> {
        let input = BoundedRegularFile::try_open_no_follow(path, limit)?;
        let stamp = FileStamp::read(input.handle())?;
        let (bytes, file) = input.read_with_handle()?;
        let fingerprint = FileFingerprint::of_bytes(Some(stamp.identity), &bytes);
        let observed = FileEvidence {
            stamp,
            fingerprint,
            file,
        };
        observed.verify(path)?;
        Ok((bytes, observed))
    }
    /// Recheck both the held inode and the current path. The initial hash
    /// describes bytes read under the same change stamp, so publication only
    /// requires a metadata check.
    pub(crate) fn verify(&self, path: &Path) -> io::Result<()> {
        let current = open_regular_no_follow(path)?;
        if FileStamp::read(&current)? != self.stamp || FileStamp::read(&self.file)? != self.stamp {
            return Err(io::Error::other(
                "project file changed while it was being opened",
            ));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn file_only_lease(target: &Path) -> ProjectLease {
        let mut lease = ProjectLease::acquire(target).unwrap();
        let observed_parent = lease.origin.directory.get().unwrap();
        assert_eq!(
            lease.origin.directory_identity.unwrap(),
            identity_of(observed_parent).unwrap().unwrap()
        );
        // Model a file-only grant with observable parent identity but no
        // retained handle, independent of platform permission semantics.
        lease.origin.directory = Arc::new(OnceLock::new());
        lease.read(128).unwrap();
        lease
    }

    #[test]
    fn reading_one_file_does_not_require_a_grant_for_its_directory() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("only.ocp");
        std::fs::write(&target, b"original").unwrap();
        let mut lease = file_only_lease(&target);
        lease.origin.directory_identity = None;
        lease.verify_observed().unwrap();
        assert!(!lease.origin.names_resource_directory(&target));
        assert!(!lease.origin.recover_resource_directory(&target));
        std::fs::write(&target, b"changed").unwrap();
        assert!(lease.verify_observed().is_err());
    }

    #[test]
    fn a_file_only_origin_pins_the_restored_parent_for_all_clones() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("project");
        std::fs::create_dir(&root).unwrap();
        let target = root.join("only.ocp");
        std::fs::write(&target, b"original").unwrap();
        let lease = file_only_lease(&target);
        let origin = lease.origin.clone();
        assert!(!origin.names_resource_directory(&target));
        let state = crate::state::AppState::new();
        let expected = {
            let mut inner = state.lock_inner();
            inner.file_path = Some(target.clone());
            inner.project_file = lease.observed().cloned();
            inner.project_origin = Some(origin.clone());
            inner.dirty = true;
            inner.dsl_source.clone()
        };
        assert_eq!(
            crate::project_persist::flush_state(&state).unwrap(),
            Some(expected.len())
        );
        assert_eq!(std::fs::read_to_string(&target).unwrap(), expected);
        assert_eq!(
            std::fs::read(crate::project_persist::backup_path(&target)).unwrap(),
            b"original"
        );
        assert!(lease.origin.names_resource_directory(&target));

        let parked = dir.path().join("parked");
        std::fs::rename(&root, &parked).unwrap();
        std::fs::create_dir(&root).unwrap();
        std::fs::write(&target, b"original").unwrap();
        assert!(!origin.recover_resource_directory(&target));
        assert!(!lease.origin.names_resource_directory(&target));
    }

    #[test]
    fn a_file_only_origin_refuses_changed_or_replaced_projects() {
        for replace in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            let target = dir.path().join("only.ocp");
            std::fs::write(&target, b"original").unwrap();
            let lease = file_only_lease(&target);
            if replace {
                std::fs::rename(&target, dir.path().join("parked.ocp")).unwrap();
                std::fs::write(&target, b"original").unwrap();
            } else {
                std::fs::write(&target, b"modified").unwrap();
            }
            assert!(!lease.origin.recover_resource_directory(&target));
            assert!(!lease.origin.names_resource_directory(&target));
        }
    }

    #[test]
    fn a_file_only_origin_refuses_a_replaced_parent_with_a_preexisting_hard_link() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("project");
        let replacement = dir.path().join("replacement");
        let parked = dir.path().join("parked");
        std::fs::create_dir(&root).unwrap();
        std::fs::create_dir(&replacement).unwrap();
        let target = root.join("only.ocp");
        std::fs::write(&target, b"original").unwrap();
        std::fs::hard_link(&target, replacement.join("only.ocp")).unwrap();
        let lease = file_only_lease(&target);
        let mut unknown_parent = lease.origin.clone();
        unknown_parent.directory_identity = None;

        std::fs::rename(&root, &parked).unwrap();
        std::fs::rename(&replacement, &root).unwrap();
        // Both path names still reach the file and stamp the lease saw.
        lease.verify_observed().unwrap();
        assert!(!lease.origin.recover_resource_directory(&target));
        assert!(!unknown_parent.recover_resource_directory(&target));
        assert!(!lease.origin.names_resource_directory(&target));
    }

    #[test]
    fn aborting_a_new_project_removes_only_the_verified_created_file() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("song.ocp");
        let mut lease = ProjectLease::acquire(&target).unwrap();
        lease.create(b"our project").unwrap();
        drop(lease);
        assert!(!target.exists());

        for replace in [false, true] {
            let mut lease = ProjectLease::acquire(&target).unwrap();
            lease.create(b"our project").unwrap();
            if replace {
                let external = dir.path().join("external.ocp");
                std::fs::write(&external, b"other file!").unwrap();
                std::fs::rename(external, &target).unwrap();
            } else {
                std::fs::write(&target, b"other file!").unwrap();
            }
            assert!(lease.verify_observed().is_err());
            drop(lease);
            assert_eq!(std::fs::read(&target).unwrap(), b"other file!");
            std::fs::remove_file(&target).unwrap();
        }
    }

    #[test]
    fn lease_reads_at_a_limit_and_rejects_growth_before_publication() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("song.ocp");
        std::fs::write(&target, b"exact").unwrap();
        let mut lease = ProjectLease::acquire(&target).unwrap();
        assert!(matches!(lease.read(4), Err(ReadError::Invalid(_))));
        assert!(lease.observed().is_none());
        assert_eq!(lease.read(5).unwrap(), b"exact");
        std::fs::write(&target, b"larger").unwrap();
        assert!(lease.verify_observed().is_err());
    }

    #[test]
    fn lease_reads_under_ownership_and_refuses_a_later_replacement() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("song.ocp");
        std::fs::write(&target, b"original").unwrap();
        let mut lease = ProjectLease::acquire(&target).unwrap();
        let read = lease.read(1024).unwrap();
        assert_eq!(read, b"original");
        assert_eq!(lease.observed().map(|value| value.length), Some(8));
        std::fs::write(&target, b"replaced").unwrap();
        assert!(lease.verify_observed().is_err());
    }
}
