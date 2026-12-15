//! File and revision identity for an already-open regular file.
//! Used by both project publication and the media cache.

use serde::{Deserialize, Serialize};
use std::{fs::File, io};

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq, Hash, Serialize)]
pub enum FileIdentity {
    Unix { dev: u64, ino: u64 },
    Windows { volume: u64, id: [u8; 16] },
    WindowsLegacy { volume: u32, id: [u8; 16] },
}

pub fn identity_of(file: &File) -> io::Result<Option<FileIdentity>> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let meta = file.metadata()?;
        if meta.ino() == 0 {
            return Ok(None);
        }
        Ok(Some(FileIdentity::Unix {
            dev: meta.dev(),
            ino: meta.ino(),
        }))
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

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq, Hash, Serialize)]
pub struct FileStamp {
    pub identity: FileIdentity,
    pub length: u64,
    pub modified: std::time::SystemTime,
    pub changed: (i64, i64),
}

impl FileStamp {
    pub fn read(file: &File) -> io::Result<Self> {
        let identity = identity_of(file)?
            .ok_or_else(|| io::Error::other("cannot verify the file identity"))?;
        let metadata = file.metadata()?;
        #[cfg(unix)]
        let changed = {
            use std::os::unix::fs::MetadataExt;
            (metadata.ctime(), metadata.ctime_nsec())
        };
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
