//! A save captures file evidence while staging and checks its target at commit.
use super::{FileEvidence, FileFingerprint};
use oc_audio::bounded_file::open_regular_no_follow;
use std::io;
use std::path::Path;
use std::sync::Arc;

#[derive(Clone)]
pub(crate) enum FileExpectation {
    Absent,
    At(FileFingerprint),
    Observed(Arc<FileEvidence>),
}

pub(crate) fn capture_expectation(path: &Path) -> io::Result<FileExpectation> {
    inspect_target(path, super::project_source_limit() as u64).map(|observed| {
        observed.map_or(FileExpectation::Absent, |file| {
            FileExpectation::Observed(Arc::new(file))
        })
    })
}

fn inspect_target(path: &Path, limit: u64) -> io::Result<Option<FileEvidence>> {
    match open_regular_no_follow(path) {
        Ok(file) => FileEvidence::inspect(file, limit).map(Some),
        Err(error)
            if error.kind() == io::ErrorKind::NotFound && crate::project_data::is_gone(path) =>
        {
            Ok(None)
        }
        Err(error) => Err(error),
    }
}

pub(crate) struct PreparedTarget(Option<Arc<FileEvidence>>);

impl PreparedTarget {
    pub(crate) fn prepare(path: &Path, expected: FileExpectation) -> io::Result<Self> {
        match expected {
            FileExpectation::Absent => Ok(Self(None)),
            FileExpectation::Observed(file) => {
                file.verify(path)?;
                Ok(Self(Some(file)))
            }
            FileExpectation::At(fingerprint) => {
                let Some(observed) = inspect_target(path, fingerprint.length)? else {
                    return Ok(Self(None));
                };
                if observed.fingerprint != fingerprint {
                    return Err(io::Error::other("the project file changed before saving"));
                }
                Ok(Self(Some(Arc::new(observed))))
            }
        }
    }
}

/// A cooperating writer holds the project lock. The last metadata check
/// detects a changed target before the rename, but the OS can still schedule
/// an unrelated writer between the check and its atomic replacement.
pub(crate) fn replace_staged(
    staged: &Path,
    target: &Path,
    prepared: &PreparedTarget,
    new: &FileEvidence,
) -> io::Result<FileFingerprint> {
    new.verify(staged)?;
    if let Some(previous) = &prepared.0 {
        previous.verify(target)?;
        crate::file_rename::rename(staged, target, crate::file_rename::Destination::Replace)?;
    } else {
        // Exclusive creation protects a name claimed during staging.
        publish_new_name(staged, target)?;
    }
    Ok(new.fingerprint.clone())
}

/// Both names are in the same folder. Use the platform's no-replace
/// rename where available. A refused rename must leave the source intact,
/// even when it is the open document rather than a staged save.
pub(crate) fn publish_new_name(from: &Path, to: &Path) -> io::Result<()> {
    crate::file_rename::rename(from, to, crate::file_rename::Destination::Vacant)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(windows)]
    #[test]
    fn a_move_preserves_windows_attributes_on_refusal_and_success() {
        use std::io::Write;
        use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
        use windows_sys::Win32::Storage::FileSystem::{
            FILE_ATTRIBUTE_ARCHIVE, FILE_ATTRIBUTE_HIDDEN,
        };

        let dir = tempfile::tempdir().unwrap();
        let from = dir.path().join("project.ocp");
        let occupied = dir.path().join("occupied.ocp");
        let vacant = dir.path().join("vacant.ocp");
        std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .attributes(FILE_ATTRIBUTE_ARCHIVE | FILE_ATTRIBUTE_HIDDEN)
            .open(&from)
            .unwrap()
            .write_all(b"project")
            .unwrap();
        std::fs::write(&occupied, b"other").unwrap();
        let attributes = |path: &Path| path.metadata().unwrap().file_attributes();
        let original = attributes(&from);
        assert_ne!(original & FILE_ATTRIBUTE_HIDDEN, 0);
        assert!(publish_new_name(&from, &occupied).is_err());
        assert_eq!(attributes(&from), original);
        assert_eq!(std::fs::read(&from).unwrap(), b"project");
        assert_eq!(std::fs::read(&occupied).unwrap(), b"other");

        publish_new_name(&from, &vacant).unwrap();
        assert!(!from.exists());
        assert_eq!(attributes(&vacant), original);
        assert_eq!(std::fs::read(&vacant).unwrap(), b"project");
    }

    #[cfg(windows)]
    #[test]
    fn an_embedded_nul_does_not_redirect_a_rename() {
        let dir = tempfile::tempdir().unwrap();
        let from = dir.path().join("from.ocp");
        let to = dir.path().join("to.ocp");
        std::fs::write(&from, b"project").unwrap();
        let invalid_from = dir.path().join("from.ocp\0suffix");
        let invalid_to = dir.path().join("to.ocp\0suffix");
        for (source, target) in [(&invalid_from, &to), (&from, &invalid_to)] {
            assert_eq!(
                publish_new_name(source, target).unwrap_err().kind(),
                io::ErrorKind::InvalidInput,
            );
            assert_eq!(std::fs::read(&from).unwrap(), b"project");
            assert!(!to.exists());
        }
    }

    #[test]
    fn a_changed_in_place_base_or_a_new_claim_is_preserved_through_save() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("song.ocp");
        let staged = dir.path().join(".song.stage");
        std::fs::write(&staged, b"new").unwrap();
        let new = FileEvidence::written(open_regular_no_follow(&staged).unwrap(), b"new").unwrap();
        let vacant =
            PreparedTarget::prepare(&target, capture_expectation(&target).unwrap()).unwrap();
        std::fs::write(&target, b"original").unwrap();
        assert!(replace_staged(&staged, &target, &vacant, &new).is_err());
        assert_eq!(std::fs::read(&target).unwrap(), b"original");
        assert_eq!(std::fs::read(&staged).unwrap(), b"new");

        let existing =
            PreparedTarget::prepare(&target, capture_expectation(&target).unwrap()).unwrap();
        std::fs::write(&target, b"external").unwrap();
        assert!(replace_staged(&staged, &target, &existing, &new).is_err());
        assert_eq!(std::fs::read(&target).unwrap(), b"external");
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 2);
    }
}
