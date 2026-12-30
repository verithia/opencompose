//! Staging for a bounded package of flat, generated preset resources.
use super::*;
use std::io::{self, Write};

impl HandoffMedia {
    pub(in crate::commands) fn preset_directory() -> Result<String, String> {
        use ring::rand::{SecureRandom, SystemRandom};
        let mut random = [0; 16];
        SystemRandom::new()
            .fill(&mut random)
            .map_err(|_| "Cannot reserve a preset media directory.")?;
        Ok(format!("preset-copy-{:032x}", u128::from_le_bytes(random)))
    }

    pub(in crate::commands) fn preset_destination(
        media: &ProjectMedia,
        workspace: &Path,
    ) -> Result<PathBuf, String> {
        let root = media
            .canonical_destination_root()?
            .filter(|root| root.starts_with(workspace))
            .ok_or("Save the destination project in the current workspace.")?;
        if media.destination_root()? != Some(root.as_path()) {
            return Err("The project folder must be inside the workspace.".into());
        }
        match fs::symlink_metadata(root.join("media")) {
            Ok(metadata) if metadata.is_dir() => Ok(root),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(root),
            _ => Err("The project media folder is unavailable or redirected.".into()),
        }
    }

    pub(in crate::commands) fn stage_preset(
        media: &ProjectMedia,
        workspace: &Path,
        workspace_pin: File,
        name: &str,
        files: impl IntoIterator<Item = (String, Vec<u8>)>,
    ) -> Result<Self, String> {
        let name = component(name)?;
        let root = Self::preset_destination(media, workspace)?;
        let relative = root
            .strip_prefix(workspace)
            .map_err(|_| "Invalid preset destination.")?;
        let root_pins = directory_chain(workspace, &workspace_pin, relative)?;
        let root_handle = root_pins
            .last()
            .ok_or("Cannot verify the project folder.")?;
        media.destination_root()?;
        let media_path = root.join("media");
        let created_media = match create_dir(root_handle, &root, "media") {
            Ok(()) => true,
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => false,
            Err(_) => return Err("Cannot create the project media folder.".into()),
        };
        let media_guard = child_directory(root_handle, &root, "media")
            .ok_or("Cannot verify the project media folder.")?;
        let package = media_path.join(name);
        let result = create_dir(&media_guard, &media_path, name).map_err(|_| {
            "Cannot reserve the preset media directory. Retry the preset copy.".to_owned()
        });
        if let Err(error) = result {
            let owns_media = still_names_directory(&media_path, &media_guard);
            drop(media_guard);
            if created_media && owns_media {
                let _ = fs::remove_dir(&media_path);
            }
            return Err(error);
        }
        let package_guard = child_directory(&media_guard, &media_path, name)
            .ok_or("Cannot verify the preset media directory.")?;
        let handle = checked_directory(&package, &package_guard)?;
        let media_handle = checked_directory(&media_path, &media_guard)?;
        let mut staged = Self {
            serial: 0,
            print_record: None,
            directory: package,
            handle,
            media_handle,
            versioned_root: media.clone(),
            stems: Vec::new(),
            sources: Vec::new(),
            keep: false,
            created_media,
            workspace: Some((workspace.to_path_buf(), workspace_pin)),
        };
        let result = files.into_iter().try_for_each(|(name, bytes)| {
            let path = staged.directory.join(component(&name)?);
            staged.stage_file(
                path,
                |path| create_file(&package_guard, path),
                |file| {
                    file.write_all(&bytes)
                        .and_then(|()| file.sync_all())
                        .map_err(|_| "Cannot write a staged preset resource.")?;
                    Ok(bytes.len() as u64)
                },
            )
        });
        // Windows keeps directory names fixed while writing. Release those
        // locks before the rollback guard tries to remove empty directories.
        drop(package_guard);
        drop(media_guard);
        result?;
        Ok(staged)
    }
}

fn component(name: &str) -> Result<&str, String> {
    let mut components = Path::new(name).components();
    if !name.contains([':', '/', '\\'])
        && matches!(components.next(), Some(Component::Normal(_)))
        && components.next().is_none()
    {
        Ok(name)
    } else {
        Err("Invalid preset media filename.".into())
    }
}

fn directory_chain(
    workspace: &Path,
    original: &File,
    relative: &Path,
) -> Result<Vec<File>, String> {
    let root = directory(workspace)
        .filter(|current| same_directory(current, original))
        .ok_or("The workspace changed during the copy.")?;
    let mut pinned = vec![root];
    let mut cursor = workspace.to_path_buf();
    for part in relative.components() {
        let name = part.as_os_str().to_str().ok_or("Invalid project folder.")?;
        let child = child_directory(pinned.last().unwrap(), &cursor, component(name)?)
            .ok_or("A project folder is unavailable or redirected.")?;
        pinned.push(child);
        cursor.push(part);
    }
    Ok(pinned)
}

fn checked_directory(path: &Path, original: &File) -> Result<File, String> {
    open_directory_handle(path)
        .filter(|current| same_directory(current, original))
        .ok_or_else(|| "A preset media folder changed during the copy.".into())
}

fn same_directory(current: &File, original: &File) -> bool {
    identity_of(original)
        .ok()
        .flatten()
        .is_some_and(|identity| identity_of(current).ok().flatten() == Some(identity))
}

#[cfg(unix)]
fn directory(path: &Path) -> Option<File> {
    open_directory_handle(path)
}

#[cfg(unix)]
fn child_directory(parent: &File, _: &Path, name: &str) -> Option<File> {
    use std::{
        ffi::CString,
        os::fd::{AsRawFd, FromRawFd},
    };
    let name = CString::new(name).ok()?;
    let flags = libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC;
    // SAFETY: The live parent is a checked directory and the name is one component.
    let descriptor = unsafe { libc::openat(parent.as_raw_fd(), name.as_ptr(), flags) };
    if descriptor < 0 {
        return None;
    }
    // SAFETY: A successful openat returns a newly owned directory descriptor.
    Some(unsafe { File::from_raw_fd(descriptor) })
}

#[cfg(not(unix))]
fn child_directory(parent: &File, path: &Path, name: &str) -> Option<File> {
    if still_names_directory(path, parent) {
        directory(&path.join(name))
    } else {
        None
    }
}

#[cfg(windows)]
fn directory(path: &Path) -> Option<File> {
    use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT,
        FILE_READ_ATTRIBUTES, FILE_SHARE_READ, FILE_SHARE_WRITE,
    };
    let handle = fs::OpenOptions::new()
        .access_mode(FILE_READ_ATTRIBUTES)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
        .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
        .open(path)
        .ok()?;
    let metadata = handle.metadata().ok()?;
    (metadata.is_dir() && metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT == 0)
        .then_some(handle)
}

#[cfg(not(any(unix, windows)))]
fn directory(_: &Path) -> Option<File> {
    None
}

#[cfg(unix)]
fn create_dir(parent: &File, _: &Path, name: &str) -> io::Result<()> {
    use std::{ffi::CString, os::fd::AsRawFd};
    let name = CString::new(name)?;
    // SAFETY: The live parent is a checked directory and the name is a generated component.
    if unsafe { libc::mkdirat(parent.as_raw_fd(), name.as_ptr(), 0o777) } == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

#[cfg(not(unix))]
fn create_dir(parent: &File, path: &Path, name: &str) -> io::Result<()> {
    if still_names_directory(path, parent) {
        fs::create_dir(path.join(name))
    } else {
        Err(io::Error::other("Project directory changed"))
    }
}

#[cfg(unix)]
fn create_file(parent: &File, path: &Path) -> io::Result<File> {
    use std::{
        ffi::CString,
        os::{
            fd::{AsRawFd, FromRawFd},
            unix::ffi::OsStrExt,
        },
    };
    let name = CString::new(
        path.file_name()
            .ok_or_else(io::Error::last_os_error)?
            .as_bytes(),
    )?;
    let flags = libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL | libc::O_CLOEXEC | libc::O_NOFOLLOW;
    // SAFETY: The parent and NUL-terminated generated filename remain live for the open.
    let descriptor = unsafe { libc::openat(parent.as_raw_fd(), name.as_ptr(), flags, 0o666) };
    if descriptor < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: A successful openat returns a newly owned file descriptor.
    Ok(unsafe { File::from_raw_fd(descriptor) })
}

#[cfg(not(unix))]
fn create_file(parent: &File, path: &Path) -> io::Result<File> {
    if path
        .parent()
        .is_some_and(|path| still_names_directory(path, parent))
    {
        File::create_new(path)
    } else {
        Err(io::Error::other("Project directory changed"))
    }
}
