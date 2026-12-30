//! Bounded local configuration reads with a last-valid snapshot.
use std::{
    fs::{self, Metadata, OpenOptions},
    io::{self, Read},
    path::{Path, PathBuf},
    time::SystemTime,
};

pub(super) const MAX_BYTES: u64 = 2 * 1024 * 1024;

#[derive(Debug, PartialEq, Eq)]
enum Stamp {
    Missing,
    Error(io::ErrorKind),
    File {
        modified: Option<SystemTime>,
        bytes: u64,
        #[cfg(unix)]
        identity: (u64, u64, i64, i64),
    },
}

impl Stamp {
    fn of(meta: &Metadata) -> Self {
        #[cfg(unix)]
        use std::os::unix::fs::MetadataExt;
        Self::File {
            modified: meta.modified().ok(),
            bytes: meta.len(),
            #[cfg(unix)]
            identity: (meta.dev(), meta.ino(), meta.ctime(), meta.ctime_nsec()),
        }
    }

    fn at(path: &Path) -> Self {
        match fs::metadata(path) {
            Ok(meta) if meta.is_file() => Self::of(&meta),
            Ok(_) => Self::Error(io::ErrorKind::InvalidInput),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Self::Missing,
            Err(error) => Self::Error(error.kind()),
        }
    }
}

pub(super) fn read(path: &Path) -> io::Result<String> {
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NONBLOCK);
    }
    let file = options.open(path)?;
    let metadata = file.metadata()?;
    if !metadata.is_file() {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    let mut text = String::new();
    file.take(MAX_BYTES + 1).read_to_string(&mut text)?;
    if text.len() as u64 > MAX_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "configuration exceeds 2 MiB",
        ));
    }
    Ok(text)
}

#[derive(Debug, Default)]
pub(in crate::ai) struct LiveFile<T> {
    path: Option<PathBuf>,
    observed: Option<Stamp>,
    value: T,
    warning: Option<String>,
}

impl<T: Default> LiveFile<T> {
    pub(in crate::ai) fn refresh(
        &mut self,
        path: &Path,
        parse: impl FnOnce(&str) -> Result<T, String>,
    ) -> &T {
        if self.path.as_deref() != Some(path) {
            *self = Self {
                path: Some(path.to_owned()),
                ..Self::default()
            };
        }
        let stamp = Stamp::at(path);
        if self.observed.as_ref() == Some(&stamp) {
            return &self.value;
        }
        let next = match stamp {
            Stamp::Missing => Ok(T::default()),
            Stamp::Error(kind) => Err(io::Error::from(kind).to_string()),
            Stamp::File { .. } => read(path)
                .map_err(|error| error.to_string())
                .and_then(|text| parse(&text)),
        };
        self.observed = Some(stamp);
        self.warning = match next {
            Ok(next) => {
                self.value = next;
                None
            }
            Err(error) => {
                let message = format!("{}: {error}; retaining last valid settings", path.display());
                log::warn!("[ai] {message}");
                Some(message)
            }
        };
        &self.value
    }

    pub(super) fn warning(&self) -> Option<&str> {
        self.warning.as_deref()
    }

    pub(super) fn install(&mut self, path: &Path, value: T) {
        self.path = Some(path.to_owned());
        self.observed = None;
        self.value = value;
        self.warning = None;
    }
}
