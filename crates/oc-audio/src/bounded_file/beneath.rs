use std::{fs::File, io, path::Path};

#[cfg(unix)]
pub(super) fn open(root: &Path, pinned: &File, relative: &Path) -> io::Result<File> {
    use std::ffi::CString;
    use std::fs::OpenOptions;
    use std::os::fd::{AsRawFd, FromRawFd};
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::fs::OpenOptionsExt;

    let flags = libc::O_DIRECTORY | libc::O_NOFOLLOW;
    #[cfg(target_os = "linux")]
    let flags = flags | libc::O_PATH;
    let current = OpenOptions::new()
        .read(true)
        .custom_flags(flags)
        .open(root)?;
    verify_directory(pinned, &current)?;
    let mut directory = pinned.try_clone()?;
    let mut parts = relative.components().peekable();
    while let Some(part) = parts.next() {
        let name = CString::new(part.as_os_str().as_bytes())?;
        let final_component = parts.peek().is_none();
        let mut flags = libc::O_RDONLY | libc::O_CLOEXEC | libc::O_NOFOLLOW | libc::O_NONBLOCK;
        if !final_component {
            flags |= libc::O_DIRECTORY;
        }
        // SAFETY: The directory descriptor and NUL-terminated path stay live
        // through this read-only open.
        let fd = unsafe { libc::openat(directory.as_raw_fd(), name.as_ptr(), flags) };
        if fd < 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: A successful openat transfers ownership of a new descriptor.
        let opened = unsafe { File::from_raw_fd(fd) };
        if final_component {
            return if opened.metadata()?.is_file() {
                Ok(opened)
            } else {
                Err(super::not_regular())
            };
        }
        directory = opened;
    }
    Err(super::not_regular())
}

#[cfg(windows)]
pub(super) fn open(root: &Path, pinned: &File, relative: &Path) -> io::Result<File> {
    use std::ffi::OsString;
    use std::os::windows::ffi::{OsStrExt, OsStringExt};
    use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
    use std::os::windows::io::AsRawHandle;
    use std::path::{Component, Prefix};
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT,
        FILE_READ_ATTRIBUTES, FILE_SHARE_READ, FILE_SHARE_WRITE, GetFinalPathNameByHandleW,
    };

    let local_disk = matches!(
        root.components().next(),
        Some(Component::Prefix(prefix)) if matches!(prefix.kind(), Prefix::Disk(_) | Prefix::VerbatimDisk(_))
    );
    if !local_disk {
        return Err(super::not_regular());
    }
    let open_directory = |path: &Path| {
        let directory = std::fs::OpenOptions::new()
            .access_mode(FILE_READ_ATTRIBUTES)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
            // Keep a directory from being replaced while opening its child.
            .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
            .open(path)?;
        let metadata = directory.metadata()?;
        if !metadata.is_dir() || metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return Err(super::not_regular());
        }
        Ok(directory)
    };
    let current = open_directory(root)?;
    verify_directory(pinned, &current)?;
    let mut directories = vec![current];
    let mut path = root.to_path_buf();
    let mut parts = relative.components().peekable();
    while let Some(part) = parts.next() {
        if part
            .as_os_str()
            .encode_wide()
            .any(|unit| unit == u16::from(b':'))
        {
            return Err(super::not_regular());
        }
        path.push(part.as_os_str());
        if parts.peek().is_some() {
            directories.push(open_directory(&path)?);
        }
    }
    let file = super::open_regular_no_follow(&path)?;
    let mut buffer = vec![0_u16; 32_768];
    // SAFETY: The handle and the writable UTF-16 buffer remain live through
    // the query. The buffer length is expressed in UTF-16 units.
    let length = unsafe {
        GetFinalPathNameByHandleW(
            file.as_raw_handle().cast(),
            buffer.as_mut_ptr(),
            buffer.len() as u32,
            0,
        )
    } as usize;
    if length == 0
        || length >= buffer.len()
        || Path::new(&OsString::from_wide(&buffer[..length])) != path
    {
        return Err(super::not_regular());
    }
    Ok(file)
}

#[cfg(any(unix, windows))]
fn verify_directory(pinned: &File, current: &File) -> io::Result<()> {
    let original = super::identity_of(pinned)?;
    if !pinned.metadata()?.is_dir()
        || !current.metadata()?.is_dir()
        || original.is_none()
        || original != super::identity_of(current)?
    {
        return Err(io::Error::other("local media directory changed"));
    }
    Ok(())
}

#[cfg(not(any(unix, windows)))]
pub(super) fn open(_root: &Path, _pinned: &File, _relative: &Path) -> io::Result<File> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "cannot verify the local media path",
    ))
}
