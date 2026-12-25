//! Bounded regular-file I/O for projects, media and processor state. Resource paths
//! and format decoding belong to callers; this owner validates the opened handle.

/// Maximum encoded state resource accepted by application/editor readers.
pub const MAX_PLUGIN_STATE_BYTES: usize = 64 * 1024 * 1024;

use std::fs::{File, Metadata, OpenOptions};
use std::io::{ErrorKind, Read};
use std::path::Path;

mod identity;
pub use identity::{FileIdentity, FileStamp, identity_of};

/// A path-free classification of the operation that actually failed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FileAccess {
    Missing,
    Denied,
    TimedOut,
    Unavailable,
}

impl From<ErrorKind> for FileAccess {
    fn from(kind: ErrorKind) -> Self {
        match kind {
            ErrorKind::NotFound => Self::Missing,
            ErrorKind::PermissionDenied => Self::Denied,
            ErrorKind::TimedOut => Self::TimedOut,
            _ => Self::Unavailable,
        }
    }
}

/// Keep policy failures (size, type or changing file) distinct from I/O.
/// The message is for local diagnostics only.
#[derive(Debug)]
pub enum ReadError {
    Io(FileAccess, String),
    Invalid(String),
}

impl From<std::io::Error> for ReadError {
    fn from(error: std::io::Error) -> Self {
        Self::Io(error.kind().into(), error.to_string())
    }
}

impl From<String> for ReadError {
    fn from(message: String) -> Self {
        Self::Invalid(message)
    }
}

impl ReadError {
    fn message(self) -> String {
        match self {
            Self::Io(_, message) | Self::Invalid(message) => message,
        }
    }
}

/// A validated file and its captured metadata; cache lookups and reads therefore
/// refer to one opened resource even if its path is replaced afterwards.
pub struct BoundedRegularFile {
    file: File,
    metadata: Metadata,
    limit: usize,
}

impl BoundedRegularFile {
    /// Open a regular file, rejecting special files, and bind it to `limit`.
    pub fn open(path: &Path, limit: usize) -> Result<Self, String> {
        Self::try_open(path, limit).map_err(ReadError::message)
    }

    fn try_open(path: &Path, limit: usize) -> Result<Self, ReadError> {
        let file = open_regular_file(path, true).map_err(|error| {
            if error.kind() == ErrorKind::InvalidInput {
                ReadError::Invalid("input must be a regular file".into())
            } else {
                error.into()
            }
        })?;
        Self::check(file, limit)
    }

    /// Open and bound a regular file without following a final symlink.
    pub fn try_open_no_follow(path: &Path, limit: usize) -> Result<Self, ReadError> {
        Self::check(open_regular_no_follow(path)?, limit)
    }

    /// Open under a directory authority already pinned by the caller. Only
    /// normal relative path components are allowed.
    pub fn open_beneath_directory(
        root: &Path,
        directory: &File,
        relative: &Path,
        limit: usize,
    ) -> Result<Self, ReadError> {
        if !root.is_absolute()
            || relative.as_os_str().is_empty()
            || relative.components().count() > 32
            || !relative
                .components()
                .all(|part| matches!(part, std::path::Component::Normal(_)))
        {
            return Err(ReadError::Invalid("invalid local media path".into()));
        }
        Self::check(beneath::open(root, directory, relative)?, limit)
    }

    fn check(file: File, limit: usize) -> Result<Self, ReadError> {
        let metadata = file.metadata()?;
        if metadata.len() >= checked_read_limit(limit)? {
            return Err(ReadError::Invalid(limit_error(limit)));
        }
        Ok(Self {
            file,
            metadata,
            limit,
        })
    }

    /// Metadata captured when the file was opened.
    pub fn metadata(&self) -> &Metadata {
        &self.metadata
    }

    /// Borrow the checked handle so a caller can record file identity before reading.
    pub fn handle(&self) -> &File {
        &self.file
    }

    /// Read the bound bytes, refusing a file that changed while reading.
    pub fn read(self) -> Result<Vec<u8>, String> {
        self.try_read().map_err(ReadError::message)
    }

    fn try_read(self) -> Result<Vec<u8>, ReadError> {
        self.read_with_handle().map(|(bytes, _)| bytes)
    }

    /// Keep the file alive so a caller can qualify the returned bytes by file identity.
    pub fn read_with_handle(mut self) -> Result<(Vec<u8>, File), ReadError> {
        let bytes = try_read_bytes(&mut self.file, self.limit)?;
        let after = self.file.metadata()?;
        if u64::try_from(bytes.len()).ok() != Some(self.metadata.len())
            || after.len() != self.metadata.len()
            || after.modified().ok() != self.metadata.modified().ok()
        {
            return Err(ReadError::Invalid(
                "input file changed while reading".into(),
            ));
        }
        Ok((bytes, self.file))
    }
}

mod beneath;

/// Open a regular file without following a final symlink. Unix checks the
/// opened handle after a nonblocking open, so a special file cannot stall it.
pub fn open_regular_no_follow(path: &Path) -> std::io::Result<File> {
    open_regular_file(path, false)
}

fn open_regular_file(path: &Path, follow_symlinks: bool) -> std::io::Result<File> {
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        let mut flags = libc::O_NONBLOCK;
        if !follow_symlinks {
            flags |= libc::O_NOFOLLOW;
        }
        options.custom_flags(flags);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        if !follow_symlinks {
            const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x00200000;
            options.custom_flags(FILE_FLAG_OPEN_REPARSE_POINT);
        }
    }
    let file = options.open(path)?;
    #[cfg(windows)]
    {
        use std::os::windows::io::AsRawHandle;
        #[link(name = "kernel32")]
        unsafe extern "system" {
            #[link_name = "GetFileType"]
            fn get_file_type(handle: *mut std::ffi::c_void) -> u32;
        }
        const FILE_TYPE_DISK: u32 = 1;
        // SAFETY: File owns the live handle throughout this query.
        if unsafe { get_file_type(file.as_raw_handle()) } != FILE_TYPE_DISK {
            return Err(not_regular());
        }
    }
    let metadata = file.metadata()?;
    if !metadata.is_file() || (!follow_symlinks && metadata.file_type().is_symlink()) {
        return Err(not_regular());
    }
    Ok(file)
}

fn not_regular() -> std::io::Error {
    std::io::Error::new(ErrorKind::InvalidInput, "input must be a regular file")
}

/// Open and read a bounded regular state file.
pub fn read_regular_state_file(path: &Path, limit: usize) -> Result<Vec<u8>, String> {
    read_regular_file(path, limit).map_err(ReadError::message)
}

/// Read with the same handle and growth checks while preserving access failures.
pub fn read_regular_file(path: &Path, limit: usize) -> Result<Vec<u8>, ReadError> {
    BoundedRegularFile::try_open(path, limit)?.try_read()
}

fn checked_read_limit(limit: usize) -> Result<u64, String> {
    u64::try_from(limit)
        .ok()
        .and_then(|limit| limit.checked_add(1))
        .ok_or_else(|| "input limit is out of range".into())
}
fn limit_error(limit: usize) -> String {
    format!("input exceeds the {limit}-byte limit")
}

/// Read at most limit+1, rejecting growth before extending the output. Empty
/// chunks are valid here; editor/application policy decides whether to accept them.
pub fn read_state_bytes(reader: impl Read, limit: usize) -> Result<Vec<u8>, String> {
    try_read_bytes(reader, limit).map_err(ReadError::message)
}

fn try_read_bytes(reader: impl Read, limit: usize) -> Result<Vec<u8>, ReadError> {
    let mut reader = reader.take(checked_read_limit(limit)?);
    let mut output = Vec::new();
    let mut chunk = [0_u8; 8192];
    loop {
        let count = match reader.read(&mut chunk) {
            Ok(0) => return Ok(output),
            Ok(count) => count,
            Err(error) if error.kind() == ErrorKind::Interrupted => continue,
            Err(error) => {
                return Err(ReadError::Io(
                    error.kind().into(),
                    format!("could not read state data: {error}"),
                ));
            }
        };
        let wanted = output
            .len()
            .checked_add(count)
            .filter(|length| *length <= limit)
            .ok_or_else(|| limit_error(limit))?;
        if wanted > output.capacity() {
            let capacity = output
                .capacity()
                .max(8192)
                .saturating_mul(2)
                .min(limit)
                .max(wanted);
            output
                .try_reserve_exact(capacity - output.len())
                .map_err(|error| format!("could not allocate bounded input: {error}"))?;
        }
        output.extend_from_slice(&chunk[..count]);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn project_access_preserves_io_failures_through_bounded_reads() {
        struct Fails(ErrorKind);
        impl Read for Fails {
            fn read(&mut self, _: &mut [u8]) -> std::io::Result<usize> {
                Err(self.0.into())
            }
        }
        for (kind, expected) in [
            (ErrorKind::NotFound, FileAccess::Missing),
            (ErrorKind::PermissionDenied, FileAccess::Denied),
            (ErrorKind::TimedOut, FileAccess::TimedOut),
            (ErrorKind::Other, FileAccess::Unavailable),
        ] {
            assert!(matches!(try_read_bytes(Fails(kind), 12),
                Err(ReadError::Io(actual, _)) if actual == expected));
        }
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("song.ocp");
        assert!(matches!(
            read_regular_file(&file, 2),
            Err(ReadError::Io(FileAccess::Missing, _))
        ));
        std::fs::write(&file, b"abc").unwrap();
        assert!(matches!(
            read_regular_file(&file, 2),
            Err(ReadError::Invalid(message)) if message == "input exceeds the 2-byte limit"
        ));
        assert_eq!(read_regular_file(&file, 3).unwrap(), b"abc");
    }

    #[test]
    fn bounded_regular_file_checks_actual_size_and_detects_growth_after_open() {
        use std::io::Write;
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("state.bin");
        std::fs::write(&path, b"1234").unwrap();
        assert_eq!(read_regular_state_file(&path, 4).unwrap(), b"1234");
        assert!(BoundedRegularFile::open(&path, 3).is_err());
        assert!(BoundedRegularFile::open(root.path(), 4).is_err());
        let checked = BoundedRegularFile::open(&path, 4).unwrap();
        assert_eq!(checked.metadata().len(), 4);
        OpenOptions::new()
            .append(true)
            .open(&path)
            .unwrap()
            .write_all(b"5")
            .unwrap();
        assert!(checked.read().unwrap_err().contains("4-byte limit"));
    }

    #[test]
    fn bounded_regular_file_refuses_in_budget_length_changes_after_validation() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("state.bin");
        std::fs::write(&path, b"12").unwrap();
        let grows = BoundedRegularFile::open(&path, 8).unwrap();
        std::fs::write(&path, b"123").unwrap();
        assert!(grows.read().unwrap_err().contains("changed while reading"));
        let shrinks = BoundedRegularFile::open(&path, 8).unwrap();
        std::fs::write(&path, b"1").unwrap();
        assert!(
            shrinks
                .read()
                .unwrap_err()
                .contains("changed while reading")
        );
    }

    #[cfg(unix)]
    #[test]
    fn bounded_regular_file_allows_regular_symlinks_and_keeps_opened_resource_identity() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("state.bin");
        let link = root.path().join("state.link");
        std::fs::write(&path, b"old").unwrap();
        std::os::unix::fs::symlink(&path, &link).unwrap();
        assert_eq!(read_regular_state_file(&link, 4).unwrap(), b"old");
        let checked = BoundedRegularFile::open(&path, 4).unwrap();
        std::fs::rename(&path, root.path().join("retired.bin")).unwrap();
        std::fs::write(&path, b"new").unwrap();
        assert_eq!(checked.read().unwrap(), b"old");
        assert_eq!(read_regular_state_file(&path, 4).unwrap(), b"new");
    }

    #[test]
    fn bounded_state_reader_accepts_exact_empty_and_refuses_growth() {
        assert_eq!(read_state_bytes(&b"1234"[..], 4).unwrap(), b"1234");
        assert!(read_state_bytes(&b""[..], 4).unwrap().is_empty());
        assert!(
            read_state_bytes(std::io::repeat(1), 4)
                .unwrap_err()
                .contains("4-byte limit")
        );
        assert!(read_state_bytes(&b"1"[..], 0).is_err());
    }
    #[test]
    fn bounded_state_reader_preserves_original_read_failure() {
        struct Fails;
        impl Read for Fails {
            fn read(&mut self, _: &mut [u8]) -> std::io::Result<usize> {
                Err(std::io::Error::other("fixture read fault"))
            }
        }
        assert!(
            read_state_bytes(Fails, 4)
                .unwrap_err()
                .contains("fixture read fault")
        );
        #[cfg(target_pointer_width = "64")]
        assert!(read_state_bytes(&b""[..], usize::MAX).is_err());
    }
}
