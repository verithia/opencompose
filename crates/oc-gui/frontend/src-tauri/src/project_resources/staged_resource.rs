//! Withdraw only the staged media still owned by this save.
use crate::project_persist::{installed_file, try_installed_file, withdraw_if};
use sha2::{Digest, Sha256};
use std::fs::File;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};

#[derive(Debug)]
pub(super) struct Created {
    target: PathBuf,
    pin: Pin,
    length: u64,
    digest: [u8; 32],
}

#[derive(Debug)]
enum Pin {
    Handle(File),
    // Keeping one descriptor per sample can exhaust the process limit.
    // Retain a second name for the inode on filesystems supporting links.
    #[cfg(unix)]
    Link {
        path: tempfile::TempPath,
        identity: (u64, u64),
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
            use std::os::unix::fs::MetadataExt;
            if _prefer_link
                && let Ok(metadata) = file.as_file().metadata()
                && metadata.ino() != 0
            {
                match std::fs::hard_link(file.path(), target) {
                    Ok(()) => {
                        let path = file.into_temp_path();
                        return Ok(Self::Link {
                            path,
                            identity: (metadata.dev(), metadata.ino()),
                        });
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
                use std::os::unix::fs::MetadataExt;
                if let Some(file) = crate::project_persist::open_regular(path)
                    && let Ok(meta) = file.metadata()
                    && *identity == (meta.dev(), meta.ino())
                {
                    check(&file);
                }
            }
        }
    }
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
    let ours = installed_file(file.path(), file.as_file()).is_some();
    if ours {
        file.disable_cleanup(false);
    }
}

impl Created {
    pub(super) fn install(target: PathBuf, bytes: &[u8], prefer_link: bool) -> io::Result<Self> {
        Self::install_checked(target, bytes, prefer_link, try_installed_file)
    }

    fn install_checked(
        target: PathBuf,
        bytes: &[u8],
        prefer_link: bool,
        check: impl Fn(&Path, &File) -> io::Result<File>,
    ) -> io::Result<Self> {
        let mut builder = tempfile::Builder::new();
        builder.prefix(".ocp-media-").suffix(".tmp");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            builder.permissions(std::fs::Permissions::from_mode(0o666));
        }
        let directory = target.parent().expect("project-relative media");
        if !safe_directory(directory) {
            return Err(io::Error::other("Cannot verify the media directory"));
        }
        let mut file = builder.disable_cleanup(true).tempfile_in(directory)?;
        // Qualify the empty file first. A volume without stable IDs or a
        // process out of handles must not strand a copy of the payload.
        let prepare = (|| -> io::Result<()> {
            drop(check(file.path(), file.as_file())?);
            file.write_all(bytes)?;
            file.as_file().sync_all()?;
            if !safe_directory(directory) {
                return Err(io::Error::other("The media directory changed"));
            }
            drop(check(file.path(), file.as_file())?);
            Ok(())
        })();
        if let Err(error) = prepare {
            discard_if_owned(file);
            return Err(error);
        }
        let pin = Pin::install(file, &target, prefer_link)?;
        Ok(Self {
            target,
            pin,
            length: bytes.len() as u64,
            digest: Sha256::digest(bytes).into(),
        })
    }

    fn unchanged(&self, file: File) -> bool {
        if !file.metadata().is_ok_and(|meta| meta.len() == self.length) {
            return false;
        }
        let mut hash = Sha256::new();
        io::copy(&mut file.take(self.length + 1), &mut hash).ok() == Some(self.length)
            && <[u8; 32]>::from(hash.finalize()) == self.digest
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
                let Some(file) = installed_file(candidate, original) else {
                    return false;
                };
                // Releasing the hidden link cannot remove the contents if
                // the same inode is still published under its public name.
                (helper && installed_file(&self.target, original).is_some()) || self.unchanged(file)
            });
            if let Err(error) = result {
                log::warn!("Could not withdraw staged media: {error}");
            }
        });
    }

    pub(super) fn rollback(&self) {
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

fn safe_directory(directory: &Path) -> bool {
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
                let ours = installed_file(candidate, original).is_some();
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
