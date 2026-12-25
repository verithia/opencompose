//! File and revision identity for an already-open regular file.
//! Used by both project publication and the media cache.

use serde::{Deserialize, Serialize};
use std::{fs::File, io, path::Path};

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq, Hash, Serialize)]
pub enum FileIdentity {
    Unix { dev: u64, ino: u64 },
    Windows { volume: u64, id: [u8; 16] },
    WindowsLegacy { volume: u32, id: [u8; 16] },
}

pub fn identity_of(file: &File) -> io::Result<Option<FileIdentity>> {
    #[cfg(unix)]
    {
        let meta = file.metadata()?;
        Ok(unix_identity(&meta))
    }
    #[cfg(windows)]
    {
        use std::os::windows::io::AsRawHandle;
        use windows_sys::Win32::Storage::FileSystem::{
            BY_HANDLE_FILE_INFORMATION, FILE_ID_INFO, FileIdInfo, GetFileInformationByHandle,
            GetFileInformationByHandleEx,
        };
        let mut info = FILE_ID_INFO::default();
        // SAFETY: the borrowed file keeps its handle live for this call;
        // FileIdInfo writes the aligned informational structure and its size.
        let ok = unsafe {
            GetFileInformationByHandleEx(
                file.as_raw_handle().cast(),
                FileIdInfo,
                (&raw mut info).cast(),
                std::mem::size_of::<FILE_ID_INFO>() as u32,
            )
        };
        if ok != 0 && info.FileId.Identifier != [0; 16] {
            return Ok(Some(FileIdentity::Windows {
                volume: info.VolumeSerialNumber,
                id: info.FileId.Identifier,
            }));
        }
        // Some volumes provide the legacy 64-bit file index only.
        let mut legacy = BY_HANDLE_FILE_INFORMATION::default();
        // SAFETY: the file handle is live and the argument points to writable handle metadata.
        let ok = unsafe { GetFileInformationByHandle(file.as_raw_handle().cast(), &mut legacy) };
        let index = (u64::from(legacy.nFileIndexHigh) << 32) | u64::from(legacy.nFileIndexLow);
        let mut id = [0; 16];
        id[..8].copy_from_slice(&index.to_le_bytes());
        Ok(
            (ok != 0 && index != 0).then_some(FileIdentity::WindowsLegacy {
                volume: legacy.dwVolumeSerialNumber,
                id,
            }),
        )
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = file;
        Ok(None)
    }
}

#[cfg(unix)]
fn unix_identity(metadata: &std::fs::Metadata) -> Option<FileIdentity> {
    use std::os::unix::fs::MetadataExt;
    (metadata.ino() != 0).then(|| FileIdentity::Unix {
        dev: metadata.dev(),
        ino: metadata.ino(),
    })
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq, Hash, Serialize)]
pub struct FileStamp {
    pub identity: FileIdentity,
    pub length: u64,
    pub modified: std::time::SystemTime,
    pub changed: (i64, i64),
}

impl FileStamp {
    /// Revalidate the identity of an already admitted path without reading its
    /// contents or opening it for data access.
    pub fn read_path_metadata(path: &Path) -> io::Result<Self> {
        let metadata = std::fs::metadata(path)?;
        if !metadata.is_file() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "input must be a regular file",
            ));
        }
        #[cfg(unix)]
        {
            Self::from_unix_metadata(&metadata)
        }
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt;
            use windows_sys::Win32::Storage::FileSystem::FILE_READ_ATTRIBUTES;
            // The file ID and change clock require a handle on Windows.
            let file = std::fs::OpenOptions::new()
                .access_mode(FILE_READ_ATTRIBUTES)
                .open(path)?;
            if !file.metadata()?.is_file() {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "input must be a regular file",
                ));
            }
            Self::read(&file)
        }
        #[cfg(not(any(unix, windows)))]
        {
            Err(io::Error::other("cannot verify the file identity"))
        }
    }

    #[cfg(unix)]
    fn from_unix_metadata(metadata: &std::fs::Metadata) -> io::Result<Self> {
        use std::os::unix::fs::MetadataExt;
        let identity = unix_identity(metadata)
            .ok_or_else(|| io::Error::other("cannot verify the file identity"))?;
        Ok(Self {
            identity,
            length: metadata.len(),
            modified: metadata.modified()?,
            changed: (metadata.ctime(), metadata.ctime_nsec()),
        })
    }

    #[cfg(unix)]
    pub fn read(file: &File) -> io::Result<Self> {
        Self::from_unix_metadata(&file.metadata()?)
    }

    #[cfg(not(unix))]
    pub fn read(file: &File) -> io::Result<Self> {
        let identity = identity_of(file)?
            .ok_or_else(|| io::Error::other("cannot verify the file identity"))?;
        let metadata = file.metadata()?;
        #[cfg(windows)]
        let changed = {
            use std::os::windows::io::AsRawHandle;
            use windows_sys::Win32::Storage::FileSystem::{
                FILE_BASIC_INFO, FileBasicInfo, GetFileInformationByHandleEx,
            };
            let mut info = FILE_BASIC_INFO::default();
            // SAFETY: the handle remains live and the structure is writable for this query.
            let ok = unsafe {
                GetFileInformationByHandleEx(
                    file.as_raw_handle().cast(),
                    FileBasicInfo,
                    (&raw mut info).cast(),
                    std::mem::size_of::<FILE_BASIC_INFO>() as u32,
                )
            };
            if ok == 0 {
                return Err(io::Error::last_os_error());
            }
            if info.ChangeTime == 0 {
                return Err(io::Error::other("cannot verify the file change time"));
            }
            (info.ChangeTime, 0)
        };
        #[cfg(not(any(unix, windows)))]
        let changed = (0, 0);
        Ok(Self {
            identity,
            length: metadata.len(),
            modified: metadata.modified()?,
            changed,
        })
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[test]
    fn metadata_stamp_matches_the_observed_file_until_replacement() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("media");
        std::fs::write(&path, b"first").unwrap();
        let source = File::open(&path).unwrap();
        let admitted = FileStamp::read(&source).unwrap();
        assert_eq!(FileStamp::read_path_metadata(&path).unwrap(), admitted);

        let replacement = dir.path().join("replacement");
        std::fs::write(&replacement, b"other").unwrap();
        std::fs::rename(&replacement, &path).unwrap();
        assert_ne!(FileStamp::read_path_metadata(&path).unwrap(), admitted);
        assert!(FileStamp::read_path_metadata(dir.path()).is_err());
    }
}
