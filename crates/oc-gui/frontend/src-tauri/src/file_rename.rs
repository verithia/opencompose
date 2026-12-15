//! Same-volume publication with an explicit policy for the destination name.

use std::{io, path::Path};

pub(crate) enum Destination {
    Replace,
    Vacant,
}

#[cfg(windows)]
pub(crate) fn rename(from: &Path, to: &Path, destination: Destination) -> io::Result<()> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::{
        MOVEFILE_REPLACE_EXISTING, MOVEFILE_WRITE_THROUGH, MoveFileExW,
    };

    let encode = |path: &Path| {
        let mut wide: Vec<_> = path.as_os_str().encode_wide().collect();
        if wide.contains(&0) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "file path contains a NUL",
            ));
        }
        wide.push(0);
        Ok(wide)
    };
    let from = encode(from)?;
    let to = encode(to)?;
    let flags = match destination {
        Destination::Replace => MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH,
        Destination::Vacant => 0,
    };
    // SAFETY: Both buffers have one terminating NUL and stay live throughout the call.
    if unsafe { MoveFileExW(from.as_ptr(), to.as_ptr(), flags) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

#[cfg(not(windows))]
pub(crate) fn rename(from: &Path, to: &Path, destination: Destination) -> io::Result<()> {
    match destination {
        Destination::Replace => std::fs::rename(from, to),
        Destination::Vacant => {
            let mut source = tempfile::TempPath::try_from_path(from)?;
            // A refused move leaves the source alone, even if it is the open project.
            source.disable_cleanup(true);
            source.persist_noclobber(to).map_err(|error| error.error)
        }
    }
}

/// Replace a name and wait for the containing directory where supported.
/// Windows uses the replacement's write-through flag.
pub(crate) fn replace_durable(from: &Path, to: &Path) -> io::Result<()> {
    rename(from, to, Destination::Replace)?;
    sync_parent(to)
}

/// Make publication of a name in an established directory durable on Unix.
pub(crate) fn sync_parent(path: &Path) -> io::Result<()> {
    #[cfg(unix)]
    {
        let parent = path.parent().ok_or(io::ErrorKind::InvalidInput)?;
        std::fs::File::open(parent)?.sync_all()?;
    }
    #[cfg(not(unix))]
    let _ = path;
    Ok(())
}
