//! Withdraw only the staged media still owned by this save.
use crate::project_ownership::{
    FileEvidence, FileFingerprint, FileStamp, identity_of, withdraw_if, withdraw_owned_file,
};
use oc_audio::bounded_file::open_regular_no_follow;
use std::fs::File;
use std::io::{self, Write};
use std::path::{Path, PathBuf};

#[derive(Debug)]
pub(crate) struct Created {
    target: PathBuf,
    pin: Pin,
    evidence: ResourceEvidence,
}

/// Content evidence for a regular file in the project resource tree.
#[derive(Debug)]
pub(crate) struct ResourceEvidence {
    path: PathBuf,
    stamp: FileStamp,
    pub(crate) fingerprint: FileFingerprint,
}

impl ResourceEvidence {
    pub(crate) fn capture(path: PathBuf, limit: u64) -> io::Result<Self> {
        if !path.parent().is_some_and(safe_directory) {
            return Err(io::Error::other(
                "The resource directory is unavailable or redirected",
            ));
        }
        let mut file = open_regular_no_follow(&path)?;
        let stamp = FileStamp::read(&file)?;
        let fingerprint = FileFingerprint::of_handle(&mut file, limit)?;
        let evidence = Self {
            path,
            stamp,
            fingerprint,
        };
        if FileStamp::read(&file)? != evidence.stamp {
            return Err(io::Error::other("The resource changed while it was read"));
        }
        evidence.verify()?;
        Ok(evidence)
    }

    pub(crate) fn path(&self) -> &Path {
        &self.path
    }

    pub(crate) fn verify(&self) -> io::Result<()> {
        self.open_verified().map(drop)
    }

    /// Read from the qualified handle, even if the filename changes later.
    pub(crate) fn open_verified(&self) -> io::Result<File> {
        if !self.path.parent().is_some_and(safe_directory) {
            return Err(io::Error::other("The resource directory changed"));
        }
        let file = open_regular_no_follow(&self.path)?;
        if FileStamp::read(&file)? != self.stamp {
            return Err(io::Error::other(format!(
                "Project resource changed before publication: {}",
                self.path.display(),
            )));
        }
        Ok(file)
    }
}

#[derive(Debug)]
enum Pin {
    Handle(File),
    // Keeping one descriptor per sample can exhaust the process limit.
    // Retain a second name for the inode on filesystems supporting links.
    #[cfg(unix)]
    Link {
        path: tempfile::TempPath,
        identity: crate::project_ownership::FileIdentity,
    },
}

impl Pin {
    fn install(
        file: tempfile::NamedTempFile,
        target: &Path,
        _prefer_link: bool,
    ) -> io::Result<Self> {
        #[cfg(unix)]
        {
            if _prefer_link && let Ok(Some(identity)) = identity_of(file.as_file()) {
                match std::fs::hard_link(file.path(), target) {
                    Ok(()) => {
                        let path = file.into_temp_path();
                        return Ok(Self::Link { path, identity });
                    }
                    Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
                        discard_if_owned(file);
                        return Err(error);
                    }
                    Err(_) => {}
                }
            }
        }
        // Windows persistence also clears FILE_ATTRIBUTE_TEMPORARY.
        file.persist_noclobber(target)
            .map(Self::Handle)
            .map_err(|error| {
                discard_if_owned(error.file);
                error.error
            })
    }

    // Keep the handle alive across both identity checks and the rename.
    fn with_original(&self, check: impl FnOnce(&File)) {
        match self {
            Self::Handle(file) => check(file),
            #[cfg(unix)]
            Self::Link { path, identity } => {
                if let Ok(file) = open_regular_no_follow(path)
                    && identity_of(&file).ok().flatten() == Some(*identity)
                {
                    check(&file);
                }
            }
        }
    }
}

fn try_installed_file(path: &Path, original: &File) -> io::Result<File> {
    let current = open_regular_no_follow(path)?;
    if let Some(id) = identity_of(original)?
        && Some(id) == identity_of(&current)?
    {
        return Ok(current);
    }
    Err(io::Error::other(
        "The temporary file changed during preparation",
    ))
}

// A failed write or publication can race with a replacement of the
// temporary name too. Leave an unverifiable entry in place.
fn discard_if_owned(mut file: tempfile::NamedTempFile) {
    if !file.path().parent().is_some_and(safe_directory) {
        return;
    }
    // At the descriptor limit even a verification reopen can fail. The
    // held handle pins the Unix identity through the metadata comparison.
    #[cfg(unix)]
    let ours = {
        use std::os::unix::fs::MetadataExt;
        matches!((file.as_file().metadata(),file.path().symlink_metadata()),
            (Ok(held),Ok(current)) if current.is_file() && held.ino()!=0
                && (held.dev(),held.ino())==(current.dev(),current.ino()))
    };
    #[cfg(not(unix))]
    let ours = try_installed_file(file.path(), file.as_file()).is_ok();
    if ours {
        file.disable_cleanup(false);
    }
}

// Keep tempfile cleanup disabled until the current entry is identified.
// A failed write must not unlink a replacement left by another writer.
fn prepare(
    directory: &Path,
    prefix: &str,
    bytes: &[u8],
    check: impl Fn(&Path, &File) -> io::Result<File>,
) -> io::Result<tempfile::NamedTempFile> {
    let mut builder = tempfile::Builder::new();
    builder.prefix(prefix).suffix(".tmp");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        builder.permissions(std::fs::Permissions::from_mode(0o666));
    }
    if !safe_directory(directory) {
        return Err(io::Error::other("Cannot verify the destination directory"));
    }
    let mut file = builder.disable_cleanup(true).tempfile_in(directory)?;
    let result = (|| -> io::Result<()> {
        // A volume without stable IDs must not strand a copy of the payload.
        drop(check(file.path(), file.as_file())?);
        file.write_all(bytes)?;
        file.as_file().sync_all()?;
        if !safe_directory(directory) {
            return Err(io::Error::other("The destination directory changed"));
        }
        drop(check(file.path(), file.as_file())?);
        Ok(())
    })();
    if let Err(error) = result {
        discard_if_owned(file);
        return Err(error);
    }
    Ok(file)
}

pub(super) fn stage_document(
    directory: &Path,
    bytes: &[u8],
) -> io::Result<(PathBuf, FileEvidence)> {
    let file = prepare(directory, ".ocp-save-", bytes, try_installed_file)?;
    // Clear Windows' temporary attribute before taking the stamp used at commit.
    let (file, path) = file.keep().map_err(|error| {
        discard_if_owned(error.file);
        error.error
    })?;
    let evidence = file
        .try_clone()
        .and_then(|handle| FileEvidence::written(handle, bytes));
    match evidence {
        Ok(staged) => Ok((path, staged)),
        Err(error) => {
            if let Err(cleanup) = withdraw_if(&path, |candidate| {
                safe_directory(directory) && try_installed_file(candidate, &file).is_ok()
            }) {
                log::warn!("Could not remove the unpublished project: {cleanup}");
            }
            Err(error)
        }
    }
}

impl Created {
    pub(crate) fn install(target: PathBuf, bytes: &[u8], prefer_link: bool) -> io::Result<Self> {
        Self::install_checked(target, bytes, prefer_link, try_installed_file)
    }

    fn install_checked(
        target: PathBuf,
        bytes: &[u8],
        prefer_link: bool,
        check: impl Fn(&Path, &File) -> io::Result<File>,
    ) -> io::Result<Self> {
        let directory = target.parent().expect("project-relative media");
        let file = prepare(directory, ".ocp-media-", bytes, check)?;
        let identity = match identity_of(file.as_file()) {
            Ok(Some(identity)) => identity,
            result => {
                discard_if_owned(file);
                return Err(result
                    .err()
                    .unwrap_or_else(|| io::Error::other("Missing media file identity")));
            }
        };
        let fingerprint = FileFingerprint::of_bytes(Some(identity), bytes);
        let pin = Pin::install(file, &target, prefer_link)?;
        let evidence =
            ResourceEvidence::capture(target.clone(), fingerprint.length).and_then(|evidence| {
                if evidence.fingerprint != fingerprint {
                    return Err(io::Error::other("The resource changed before installation"));
                }
                Ok(evidence)
            });
        match evidence {
            Ok(evidence) => Ok(Self {
                target,
                pin,
                evidence,
            }),
            Err(error) => {
                if target.parent().is_some_and(safe_directory)
                    && let Err(cleanup) = withdraw_owned_file(&target, &fingerprint)
                {
                    log::warn!("Could not withdraw staged media: {cleanup}");
                }
                #[cfg(unix)]
                if let Pin::Link { path, .. } = &pin
                    && path.parent().is_some_and(safe_directory)
                    && let Err(cleanup) = withdraw_owned_file(path, &fingerprint)
                {
                    log::warn!("Could not withdraw the staged media link: {cleanup}");
                }
                Err(error)
            }
        }
    }

    pub(crate) fn verify(&self) -> io::Result<()> {
        self.evidence.verify()
    }

    fn unchanged(&self, mut file: File) -> bool {
        FileFingerprint::of_handle(&mut file, self.evidence.fingerprint.length)
            .is_ok_and(|actual| actual == self.evidence.fingerprint)
    }

    fn withdraw(&self, path: &Path, helper: bool) {
        // Both names are in the same directory. Do not traverse a
        // replacement symlink on the way to either file.
        let Some(directory) = path.parent() else {
            return;
        };
        if !safe_directory(directory) {
            return;
        }
        self.pin.with_original(|original| {
            let result = withdraw_if(path, |candidate| {
                if !safe_directory(directory) {
                    return false;
                }
                let Ok(file) = try_installed_file(candidate, original) else {
                    return false;
                };
                // Releasing the hidden link cannot remove the contents if
                // the same inode is still published under its public name.
                (helper && try_installed_file(&self.target, original).is_ok())
                    || self.unchanged(file)
            });
            if let Err(error) = result {
                log::warn!("Could not withdraw staged media: {error}");
            }
        });
    }

    pub(crate) fn rollback(&self) {
        self.withdraw(&self.target, false);
    }
}

#[cfg(unix)]
impl Drop for Created {
    fn drop(&mut self) {
        if let Pin::Link { path, .. } = &self.pin {
            self.withdraw(path, true);
        }
    }
}

pub(crate) fn safe_directory(directory: &Path) -> bool {
    let mut cursor = PathBuf::new();
    for part in directory.components() {
        cursor.push(part);
        if matches!(part, std::path::Component::Normal(_))
            && !cursor.symlink_metadata().is_ok_and(|entry| entry.is_dir())
        {
            return false;
        }
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn identity_failure_does_not_write_the_payload_or_hide_the_error() {
        for kind in [
            io::ErrorKind::Unsupported,
            io::ErrorKind::PermissionDenied,
            #[cfg(unix)]
            io::Error::from_raw_os_error(libc::EMFILE).kind(),
        ] {
            let temp = tempfile::tempdir().unwrap();
            let dir = temp.path().canonicalize().unwrap();
            let error =
                Created::install_checked(dir.join("kick.wav"), b"media", false, |_, file| {
                    assert_eq!(file.metadata().unwrap().len(), 0);
                    Err(io::Error::from(kind))
                })
                .unwrap_err();
            assert_eq!(error.kind(), kind);
            assert_eq!(std::fs::read_dir(dir).unwrap().count(), 0);
        }
    }

    #[test]
    fn failed_preparation_leaves_a_replacement_of_the_helper_alone() {
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path().canonicalize().unwrap();
        let public = dir.join("kick.wav");
        let error = Created::install_checked(public.clone(), b"audio", true, |path, file| {
            if file.metadata()?.len() != 0 {
                std::fs::rename(path, dir.join("moved"))?;
                std::fs::write(path, b"replacement")?;
            }
            try_installed_file(path, file)
        })
        .unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::Other);
        assert!(!public.exists());
        let helper = std::fs::read_dir(&dir)
            .unwrap()
            .filter_map(Result::ok)
            .find(|entry| {
                entry
                    .file_name()
                    .to_string_lossy()
                    .starts_with(".ocp-media-")
            })
            .unwrap();
        assert_eq!(std::fs::read(helper.path()).unwrap(), b"replacement");
        assert_eq!(std::fs::read(dir.join("moved")).unwrap(), b"audio");
    }

    #[test]
    fn released_media_pin_keeps_only_published_or_changed_resources() {
        for (rollback, change) in [(false, false), (true, false), (true, true)] {
            let dir = tempfile::tempdir().unwrap();
            let root = dir.path().canonicalize().unwrap();
            let path = root.join("kick.wav");
            let created = Created::install(path.clone(), b"audio", true).unwrap();
            if change {
                std::fs::write(&path, b"other").unwrap();
            }
            if rollback {
                created.rollback();
            }
            drop(created);
            if rollback && !change {
                assert!(!path.exists());
                assert_eq!(std::fs::read_dir(root).unwrap().count(), 0);
            } else {
                assert_eq!(std::fs::read_dir(root).unwrap().count(), 1);
                let expected = if change { b"other" } else { b"audio" };
                assert_eq!(std::fs::read(&path).unwrap().as_slice(), expected);
            }
        }
    }

    #[test]
    fn withdrawal_restores_a_replacement_installed_after_the_first_check() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().canonicalize().unwrap().join("kick.wav");
        let created = Created::install(path.clone(), b"audio", false).unwrap();
        created.pin.with_original(|original| {
            withdraw_if(&path, |candidate| {
                let ours = try_installed_file(candidate, original).is_ok();
                if candidate == path.as_path() {
                    std::fs::rename(&path, path.with_extension("old")).unwrap();
                    std::fs::write(&path, b"other").unwrap();
                }
                ours
            })
            .unwrap();
        });
        assert_eq!(std::fs::read(&path).unwrap(), b"other");
    }

    #[test]
    fn held_media_handle_protects_the_replacement_after_rename() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().canonicalize().unwrap().join("kick.wav");
        let created = Created::install(path.clone(), b"same", false).unwrap();
        assert!(matches!(&created.pin, Pin::Handle(_)));
        std::fs::rename(&path, path.with_extension("old")).unwrap();
        std::fs::write(&path, b"same").unwrap();
        created.rollback();
        drop(created);
        assert_eq!(std::fs::read(path).unwrap(), b"same");
    }

    #[cfg(unix)]
    #[test]
    fn a_replaced_helper_link_is_never_deleted_as_ours() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().canonicalize().unwrap().join("kick.wav");
        let created = Created::install(path.clone(), b"audio", true).unwrap();
        let Pin::Link { path: link, .. } = &created.pin else {
            // No hard links on this volume. The handle test covers this case.
            return;
        };
        let other = link.to_path_buf();
        std::fs::remove_file(&other).unwrap();
        std::fs::write(&other, b"retained").unwrap();
        created.rollback();
        drop(created);
        assert_eq!(std::fs::read(&other).unwrap(), b"retained");
        // The pin is lost. Fail closed instead of guessing about the public file.
        assert_eq!(std::fs::read(&path).unwrap(), b"audio");
    }
}
