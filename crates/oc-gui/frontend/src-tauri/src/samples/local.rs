//! Samples already on this machine: the first section of the sample panel.
//!
//! A search walks the sound folders [`crate::local_content`] counts, matches
//! every query word against the file's path below its folder, and reads a
//! duration from the file header only when a duration bound asks for one.
//! Preview and add accept a path only when it is an audio file inside one of
//! those folders, so the webview cannot name an arbitrary file.

use crate::process_lock::{LockError, ProcessLock};
use crate::project_persist::{installed_file, try_open_regular, withdraw_if};
use std::collections::{BTreeSet, HashSet};
use std::fs::File;
use std::io::{self, ErrorKind, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use oc_sample::model::{MAX_QUERY_CHARS, SampleKind, classify};
use serde::{Deserialize, Serialize};

/// Results one search returns when the caller names no limit.
pub const DEFAULT_LIMIT: usize = 50;
/// Most results one search returns.
pub const MAX_LIMIT: usize = 200;
/// Query words a search matches; more words only narrow an empty list.
const MAX_WORDS: usize = 8;
/// File headers one search may open for a duration bound.
const MAX_DURATION_PROBES: usize = 400;
/// How long a walk of the sound folders answers repeated searches.
const CATALOGUE_TTL: Duration = Duration::from_secs(30);
/// Largest file an add copies into the project.
pub const MAX_COPY_BYTES: u64 = 512 * 1024 * 1024;
/// Where an added local sample is copied, relative to the project folder. The
/// sample-market cache under `media/samples` can be cleared; these files
/// cannot, because the user's original may move.
pub const PROJECT_DIR: &str = "media/local-samples";

/// Why a local sample command refused. `code` is the wire spelling.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LocalSampleRefusal {
    NotFound,
    SourceDenied,
    SourceUnavailable,
    SourceTimeout,
    DestinationDenied,
    DestinationUnavailable,
    DestinationTimeout,
    OutsideFolders,
    NotAudio,
    TooLarge,
    InvalidKind,
    ProjectUnsaved,
}

impl LocalSampleRefusal {
    pub fn code(self) -> &'static str {
        match self {
            Self::NotFound => "not_found",
            Self::SourceDenied => "sample_source_denied",
            Self::SourceUnavailable => "sample_source_unavailable",
            Self::SourceTimeout => "sample_source_timeout",
            Self::DestinationDenied => "project_media_denied",
            Self::DestinationUnavailable => "project_media_unavailable",
            Self::DestinationTimeout => "project_media_timeout",
            Self::OutsideFolders => "outside_folders",
            Self::NotAudio => "not_audio",
            Self::TooLarge => "too_large",
            Self::InvalidKind => "invalid_kind",
            Self::ProjectUnsaved => "project_unsaved",
        }
    }
}

/// A refusal with the sentence the panel shows when it has no translation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocalSampleError {
    pub refusal: Option<LocalSampleRefusal>,
    pub message: String,
}

impl LocalSampleError {
    pub fn refused(refusal: LocalSampleRefusal, message: impl Into<String>) -> Self {
        Self {
            refusal: Some(refusal),
            message: message.into(),
        }
    }

    pub fn failed(message: impl Into<String>) -> Self {
        Self {
            refusal: None,
            message: message.into(),
        }
    }

    // The same refusal reaches unattended callers. Keep OS details and
    // filesystem paths local to the operation.
    fn source(error: io::Error) -> Self {
        use LocalSampleRefusal::*;
        match error.kind() {
            ErrorKind::NotFound => Self::refused(NotFound, "The sample was not found."),
            ErrorKind::PermissionDenied => {
                Self::refused(SourceDenied, "Access to the source sample was denied.")
            }
            ErrorKind::TimedOut => {
                Self::refused(SourceTimeout, "Reading the source sample timed out.")
            }
            _ => Self::refused(SourceUnavailable, "Cannot read the source sample."),
        }
    }

    fn destination(error: io::Error) -> Self {
        use LocalSampleRefusal::*;
        match error.kind() {
            ErrorKind::PermissionDenied => Self::refused(
                DestinationDenied,
                "Access to the project media folder was denied.",
            ),
            ErrorKind::TimedOut => {
                Self::refused(DestinationTimeout, "The project media folder timed out.")
            }
            _ => Self::refused(
                DestinationUnavailable,
                "Cannot use the project media folder.",
            ),
        }
    }
}

/// The panel's search, as it arrives over IPC.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct LocalSearchArgs {
    pub query: String,
    #[serde(default)]
    pub kind: Option<String>,
    #[serde(default)]
    pub min_seconds: Option<f64>,
    #[serde(default)]
    pub max_seconds: Option<f64>,
    #[serde(default)]
    pub limit: Option<usize>,
}

/// One bounded search.
#[derive(Debug, Clone, PartialEq)]
pub struct LocalQuery {
    words: Vec<String>,
    kind: Option<SampleKind>,
    min_seconds: Option<f64>,
    max_seconds: Option<f64>,
    limit: usize,
}

impl LocalQuery {
    pub fn from_args(args: &LocalSearchArgs) -> Result<Self, LocalSampleError> {
        let kind = match args.kind.as_deref() {
            None => None,
            Some(text) => match SampleKind::parse(text) {
                Some(SampleKind::Unknown) => None,
                Some(kind) => Some(kind),
                None => {
                    return Err(LocalSampleError::refused(
                        LocalSampleRefusal::InvalidKind,
                        format!("'{text}' is not a sample kind."),
                    ));
                }
            },
        };
        let text: String = args.query.chars().take(MAX_QUERY_CHARS).collect();
        let mut words: Vec<String> = Vec::new();
        for word in searchable(&text).split_whitespace() {
            if words.len() == MAX_WORDS {
                break;
            }
            if !words.iter().any(|seen| seen == word) {
                words.push(word.to_string());
            }
        }
        let bound =
            |value: Option<f64>| value.filter(|seconds| seconds.is_finite() && *seconds >= 0.0);
        Ok(Self {
            words,
            kind,
            min_seconds: bound(args.min_seconds),
            max_seconds: bound(args.max_seconds),
            limit: args.limit.unwrap_or(DEFAULT_LIMIT).clamp(1, MAX_LIMIT),
        })
    }

    fn bounds_duration(&self) -> bool {
        self.min_seconds.is_some() || self.max_seconds.is_some()
    }

    fn accepts_duration(&self, seconds: f64) -> bool {
        self.min_seconds.is_none_or(|min| seconds >= min)
            && self.max_seconds.is_none_or(|max| seconds <= max)
    }
}

/// Lowercase text with path separators and word joiners turned into spaces,
/// so `Drums/Snare_Tight-01.wav` matches "snare tight".
fn searchable(text: &str) -> String {
    text.chars()
        .map(|character| match character {
            '/' | '\\' | '_' | '-' | '.' | '(' | ')' | '[' | ']' => ' ',
            other => other,
        })
        .flat_map(char::to_lowercase)
        .collect()
}

/// One local result.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct LocalSample {
    /// The absolute path preview and add pass back.
    pub path: String,
    /// The file name without its extension.
    pub name: String,
    /// The sound folder the file was found in.
    pub folder: String,
    /// The path below that folder, which is what the search matched.
    pub relative: String,
    pub format: String,
    pub kind: SampleKind,
    /// From the file header; `None` when no duration bound asked for it or the
    /// container does not state one.
    pub duration_seconds: Option<f64>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct LocalSearchResult {
    pub items: Vec<LocalSample>,
    /// More files match than `items` lists, or the duration reads stopped
    /// before every candidate was checked.
    pub truncated: bool,
    /// Sound folders that exist and were searched.
    pub folders: usize,
}

/// One audio file the walk found.
#[derive(Debug, Clone)]
struct Entry {
    path: PathBuf,
    root: usize,
    relative: String,
    name: String,
    format: String,
    /// `relative` in [`searchable`] form.
    haystack: String,
    /// `name` in [`searchable`] form.
    name_words: String,
}

/// Every audio file under the searched folders, each listed once.
#[derive(Debug, Clone, Default)]
pub struct Catalogue {
    roots: Vec<PathBuf>,
    entries: Vec<Entry>,
}

impl Catalogue {
    /// Walk `roots` with `files`, which lists the audio files under one root.
    /// Roots are canonical first, so a folder nested in another yields the
    /// same file path from both and is kept once.
    pub fn build(roots: &[PathBuf], files: &dyn Fn(&Path) -> Vec<PathBuf>) -> Self {
        let mut canonical_roots: Vec<PathBuf> = Vec::new();
        for root in roots {
            let Ok(root) = root.canonicalize() else {
                continue;
            };
            if root.is_dir() && !canonical_roots.contains(&root) {
                canonical_roots.push(root);
            }
        }
        let mut seen = HashSet::new();
        let mut entries = Vec::new();
        for (index, root) in canonical_roots.iter().enumerate() {
            for path in files(root) {
                if !seen.insert(path.clone()) {
                    continue;
                }
                let Ok(relative) = path.strip_prefix(root) else {
                    continue;
                };
                let relative = relative.to_string_lossy().replace('\\', "/");
                let name = path
                    .file_stem()
                    .map(|stem| stem.to_string_lossy().into_owned())
                    .unwrap_or_default();
                let format = path
                    .extension()
                    .map(|extension| extension.to_string_lossy().to_ascii_lowercase())
                    .unwrap_or_default();
                entries.push(Entry {
                    haystack: searchable(&relative),
                    name_words: searchable(&name),
                    path,
                    root: index,
                    relative,
                    name,
                    format,
                });
            }
        }
        Self {
            roots: canonical_roots,
            entries,
        }
    }

    /// Files whose path holds every query word. A file whose name holds them
    /// all ranks before one that matches only through its folders; shorter
    /// names rank first within each group, then the path breaks ties.
    pub fn search(&self, query: &LocalQuery) -> LocalSearchResult {
        let mut matches: Vec<(bool, &Entry)> = self
            .entries
            .iter()
            .filter(|entry| {
                !query.words.is_empty()
                    && query
                        .words
                        .iter()
                        .all(|word| entry.haystack.contains(word.as_str()))
            })
            .filter(|entry| {
                query
                    .kind
                    .is_none_or(|kind| classify(&entry.relative, &[]) == kind)
            })
            .map(|entry| {
                let in_name = query
                    .words
                    .iter()
                    .all(|word| entry.name_words.contains(word.as_str()));
                (in_name, entry)
            })
            .collect();
        matches.sort_by(|(left_named, left), (right_named, right)| {
            right_named
                .cmp(left_named)
                .then_with(|| left.name.chars().count().cmp(&right.name.chars().count()))
                .then_with(|| {
                    left.relative
                        .to_lowercase()
                        .cmp(&right.relative.to_lowercase())
                })
                .then_with(|| left.path.cmp(&right.path))
        });

        let mut items = Vec::new();
        let mut truncated = false;
        let mut probes = 0;
        for (_, entry) in matches {
            if items.len() == query.limit {
                truncated = true;
                break;
            }
            let duration_seconds = if query.bounds_duration() {
                if probes == MAX_DURATION_PROBES {
                    truncated = true;
                    break;
                }
                probes += 1;
                // A file without a stated length fails a bound rather than
                // passing on a guess, as a market result does.
                match oc_engine::audio_clip::probe_seconds(&entry.path) {
                    Some(seconds) if query.accepts_duration(seconds) => Some(seconds),
                    _ => continue,
                }
            } else {
                None
            };
            items.push(LocalSample {
                path: entry.path.display().to_string(),
                name: entry.name.clone(),
                folder: self.roots[entry.root].display().to_string(),
                relative: entry.relative.clone(),
                format: entry.format.clone(),
                kind: classify(&entry.relative, &[]),
                duration_seconds,
            });
        }
        LocalSearchResult {
            items,
            truncated,
            folders: self.roots.len(),
        }
    }
}

/// The canonical file `path` names, when it is an audio file inside one of
/// `roots`, which need not be canonical.
pub fn resolve_in(roots: &[PathBuf], path: &str) -> Result<PathBuf, LocalSampleError> {
    let requested = Path::new(path);
    let file = requested.canonicalize().map_err(LocalSampleError::source)?;
    if !file.metadata().map_err(LocalSampleError::source)?.is_file() {
        return Err(LocalSampleError::refused(
            LocalSampleRefusal::NotFound,
            "The sample is not a regular file.",
        ));
    }
    if !crate::local_content::is_sample_file(&file) {
        return Err(LocalSampleError::refused(
            LocalSampleRefusal::NotAudio,
            "The selected file is not a sample.",
        ));
    }
    let mut unavailable = None;
    let inside = roots.iter().any(|root| match root.canonicalize() {
        Ok(root) => file.starts_with(root),
        Err(error) => {
            // An unrelated inaccessible library says nothing about this file.
            if file.starts_with(root) || requested.starts_with(root) {
                unavailable = Some(error);
            }
            false
        }
    });
    if !inside {
        if let Some(error) = unavailable {
            return Err(LocalSampleError::source(error));
        }
        return Err(LocalSampleError::refused(
            LocalSampleRefusal::OutsideFolders,
            "The selected file is outside the searched sound folders.",
        ));
    }
    if pending_copy(&file) {
        return Err(LocalSampleError::failed(
            "This sample is still being added.",
        ));
    }
    Ok(file)
}

/// One walk of the sound folders and the folder list it walked.
#[derive(Default)]
struct CachedWalk {
    walk: Option<(Instant, Vec<PathBuf>, Arc<Catalogue>)>,
}

impl CachedWalk {
    /// The stored walk while it is younger than `ttl` and `roots` still lists
    /// the folders it walked; otherwise a new walk with `files`. A folder
    /// added or removed in Preferences changes `roots`, so the next search
    /// sees it without waiting for the walk to age out.
    fn get(
        &mut self,
        roots: Vec<PathBuf>,
        ttl: Duration,
        files: &dyn Fn(&Path) -> Vec<PathBuf>,
    ) -> Arc<Catalogue> {
        if let Some((built, walked, catalogue)) = &self.walk
            && built.elapsed() < ttl
            && *walked == roots
        {
            return Arc::clone(catalogue);
        }
        let catalogue = Arc::new(Catalogue::build(&roots, files));
        self.walk = Some((Instant::now(), roots, Arc::clone(&catalogue)));
        catalogue
    }
}

/// The walk of the app's sound folders, reused for [`CATALOGUE_TTL`] so
/// typing a few searches in a row walks the disk once. Listing the folders
/// reads the library catalogue but no folder contents.
pub fn catalogue() -> Arc<Catalogue> {
    static CACHE: Mutex<CachedWalk> = Mutex::new(CachedWalk { walk: None });
    let roots = crate::local_content::sample_search_roots();
    CACHE
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .get(roots, CATALOGUE_TTL, &crate::local_content::sample_files)
}

/// [`resolve_in`] against the folders a search walks. It lists no
/// directory, so a preview never waits for a walk.
pub fn resolve(path: &str) -> Result<PathBuf, LocalSampleError> {
    resolve_in(&crate::local_content::sample_search_roots(), path)
}

// A placement can fail after the file is published, e.g. when switching
// documents. Never reuse another in-flight placement's provisional bytes.
// Each entry covers one generated destination in its canonical directory.
// The mutex only protects set operations, never I/O or document publication.
static PENDING: Mutex<BTreeSet<PathBuf>> = Mutex::new(BTreeSet::new());

#[derive(Debug)]
struct Reservation {
    key: PathBuf,
    target: PathBuf,
}

impl Reservation {
    fn key(path: &Path) -> PathBuf {
        // Generated names can refer to the same target on case-insensitive
        // volumes. Keep the canonical directory and fold only the filename.
        path.with_file_name(
            path.file_name()
                .unwrap_or_default()
                .to_string_lossy()
                .to_lowercase(),
        )
    }

    fn acquire(target: PathBuf) -> Option<Self> {
        let key = Self::key(&target);
        let acquired = PENDING
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(key.clone());
        if acquired {
            Some(Self { key, target })
        } else {
            None
        }
    }
}

impl Drop for Reservation {
    fn drop(&mut self) {
        PENDING
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&self.key);
    }
}

/// A project-local source may itself be an uncommitted destination.
fn pending_copy(canonical: &Path) -> bool {
    let key = Reservation::key(canonical);
    PENDING
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .contains(&key)
}

/// A copy of a local sample inside a project folder. Dropping it before
/// [`ProjectCopy::keep`] removes a file the copy created, so a refused
/// placement leaves the media folder as it was. Once kept, the document
/// and its undo/redo history can reference the file for their full lifetime.
#[derive(Debug)]
pub struct ProjectCopy {
    pub path: PathBuf,
    reservation: Option<Reservation>,
    // Keep the handle returned by persist_noclobber (or used in the byte
    // comparison) until publication. A path alone cannot prove ownership.
    installed: File,
    stamp: Option<(u64, std::time::SystemTime)>,
    // Release only after Drop finishes withdrawing an unaccepted copy.
    _directory: ProcessLock,
}

fn reserve_directory(path: &Path) -> Result<ProcessLock, LocalSampleError> {
    crate::project_resources::reserve_sample_directory(path).map_err(|error| match error {
        LockError::InUse => LocalSampleError::refused(
            LocalSampleRefusal::DestinationUnavailable,
            "Another operation is publishing project media. Try again.",
        ),
        LockError::Io(error) => LocalSampleError::destination(error),
    })
}

fn stamp(file: &File) -> Option<(u64, std::time::SystemTime)> {
    try_stamp(file).ok()
}

fn try_stamp(file: &File) -> io::Result<(u64, std::time::SystemTime)> {
    let meta = file.metadata()?;
    Ok((meta.len(), meta.modified()?))
}

impl ProjectCopy {
    fn matches(&self, path: &Path) -> bool {
        self.stamp.is_some()
            && installed_file(path, &self.installed)
                .as_ref()
                .and_then(stamp)
                == self.stamp
    }

    pub fn keep(mut self) {
        self.reservation = None;
    }
}

impl Drop for ProjectCopy {
    fn drop(&mut self) {
        if let Some(owned) = &self.reservation {
            let _ = withdraw_if(&owned.target, |entry| self.matches(entry));
        }
    }
}

/// A file name that is safe in every file system and in an `.ocp` path.
fn safe_stem(source: &Path) -> String {
    let stem = source
        .file_stem()
        .map(|stem| stem.to_string_lossy().into_owned())
        .unwrap_or_default();
    let mut out = String::new();
    let mut gap = false;
    for character in stem.chars() {
        if character.is_alphanumeric() {
            if gap && !out.is_empty() {
                out.push('-');
            }
            out.push(character);
            gap = false;
        } else {
            gap = true;
        }
        if out.chars().count() >= 80 {
            break;
        }
    }
    if out.is_empty() {
        "sample".to_string()
    } else {
        out
    }
}

/// Whether two files hold the same bytes, read in chunks so a large sample is
/// never held in memory twice.
fn equal_copy(left: &Path, mut right: &File) -> io::Result<bool> {
    let mut left = try_open_regular(left)?;
    let mut remaining = left.metadata()?.len();
    if remaining > MAX_COPY_BYTES {
        return Err(ErrorKind::InvalidData.into());
    }
    if remaining != right.metadata()?.len() {
        return Ok(false);
    }
    let mut a = vec![0; 64 * 1024];
    let mut b = vec![0; a.len()];
    while remaining > 0 {
        let len = remaining.min(a.len() as u64) as usize;
        left.read_exact(&mut a[..len])?;
        right.read_exact(&mut b[..len])?;
        if a[..len] != b[..len] {
            return Ok(false);
        }
        remaining -= len as u64;
    }
    Ok(right.metadata()?.len() == left.metadata()?.len())
}

/// Require an existing project. Verify each parent before creating its next
/// child so a missing mount or a redirected media folder cannot receive it.
fn media_directory(root: &Path) -> io::Result<PathBuf> {
    let root = root.canonicalize()?;
    let mut directory = root.clone();
    for part in Path::new(PROJECT_DIR) {
        let child = directory.join(part);
        match child.symlink_metadata() {
            Ok(_) => {}
            Err(error) if error.kind() == ErrorKind::NotFound => {
                if let Err(error) = std::fs::create_dir(&child)
                    && error.kind() != ErrorKind::AlreadyExists
                {
                    return Err(error);
                }
            }
            Err(error) => return Err(error),
        }
        directory = child.canonicalize()?;
        if !directory.starts_with(&root) || !directory.metadata()?.is_dir() {
            return Err(ErrorKind::InvalidInput.into());
        }
    }
    Ok(directory)
}

/// A failed read and a failed destination write need different recovery.
fn stage_bytes(source: impl Read, destination: &mut impl Write) -> Result<(), LocalSampleError> {
    let mut source = source.take(MAX_COPY_BYTES + 1);
    let mut block = vec![0; 64 * 1024];
    loop {
        let count = match source.read(&mut block) {
            Ok(0) => return Ok(()),
            Ok(count) => count,
            Err(error) if error.kind() == ErrorKind::Interrupted => continue,
            Err(error) => return Err(LocalSampleError::source(error)),
        };
        if source.limit() == 0 {
            return Err(LocalSampleError::refused(
                LocalSampleRefusal::TooLarge,
                "The sample exceeds the project copy limit.",
            ));
        }
        destination
            .write_all(&block[..count])
            .map_err(LocalSampleError::destination)?;
    }
}

/// Copy `source` into [`PROJECT_DIR`] under `project_root`. The copy's path
/// starts with `project_root` as given, so a clip path can be made relative to
/// it. A file with the same name and bytes is reused, so adding one sample
/// twice keeps one copy; a different file with that name gets a number.
pub fn copy_into_project(
    source: &Path,
    project_root: &Path,
) -> Result<ProjectCopy, LocalSampleError> {
    copy_with(source, project_root, equal_copy)
}

fn copy_with(
    source: &Path,
    project_root: &Path,
    compare: impl Fn(&Path, &File) -> io::Result<bool>,
) -> Result<ProjectCopy, LocalSampleError> {
    let input = try_open_regular(source).map_err(LocalSampleError::source)?;
    if input.metadata().map_err(LocalSampleError::source)?.len() > MAX_COPY_BYTES {
        return Err(LocalSampleError::refused(
            LocalSampleRefusal::TooLarge,
            "The sample exceeds the project copy limit.",
        ));
    }
    let directory = project_root.join(PROJECT_DIR);
    let canonical_directory =
        media_directory(project_root).map_err(LocalSampleError::destination)?;
    let stem = safe_stem(source);
    let extension = source
        .extension()
        .map(|extension| extension.to_string_lossy().to_ascii_lowercase())
        .unwrap_or_else(|| "wav".to_string());
    let mut staged = tempfile::Builder::new()
        .prefix(".local-sample-")
        .tempfile_in(&canonical_directory)
        .map_err(LocalSampleError::destination)?;
    stage_bytes(input, staged.as_file_mut())?;
    // Only published names participate. A private temporary copy can be slow.
    let guard = reserve_directory(&canonical_directory)?;
    for index in 1..=1_000 {
        let name = if index == 1 {
            format!("{stem}.{extension}")
        } else {
            format!("{stem}-{index}.{extension}")
        };
        let Some(reservation) = Reservation::acquire(canonical_directory.join(&name)) else {
            continue;
        };
        let target = &reservation.target;
        match target.symlink_metadata() {
            Ok(metadata) if metadata.is_file() => {
                // Treat an unreadable existing copy as unknown, never as a
                // content mismatch that authorizes a second numbered copy.
                let installed = try_open_regular(target).map_err(LocalSampleError::destination)?;
                let before = try_stamp(&installed).map_err(LocalSampleError::destination)?;
                let matches =
                    compare(staged.path(), &installed).map_err(LocalSampleError::destination)?;
                if try_stamp(&installed).map_err(LocalSampleError::destination)? != before {
                    return Err(LocalSampleError::refused(
                        LocalSampleRefusal::DestinationUnavailable,
                        "The project sample changed during comparison.",
                    ));
                }
                if matches {
                    return Ok(ProjectCopy {
                        _directory: guard,
                        path: directory.join(&name),
                        reservation: None,
                        stamp: Some(before),
                        installed,
                    });
                }
                continue;
            }
            Ok(_) => continue,
            Err(error) if error.kind() == ErrorKind::NotFound => {}
            Err(error) => return Err(LocalSampleError::destination(error)),
        }
        match staged.persist_noclobber(target) {
            Ok(installed) => {
                return Ok(ProjectCopy {
                    _directory: guard,
                    path: directory.join(&name),
                    reservation: Some(reservation),
                    stamp: stamp(&installed),
                    installed,
                });
            }
            Err(error) if error.error.kind() == std::io::ErrorKind::AlreadyExists => {
                staged = error.file;
            }
            Err(error) => return Err(LocalSampleError::destination(error.error)),
        }
    }
    Err(LocalSampleError::refused(
        LocalSampleRefusal::DestinationUnavailable,
        "No available sample name remains in the project media folder.",
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn same_bytes(left: &Path, right: &Path) -> bool {
        try_open_regular(right).is_ok_and(|file| equal_copy(left, &file).unwrap())
    }

    fn wav(path: &Path, seconds: f64) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let rate = 8_000;
        let frames = (seconds * f64::from(rate)) as usize;
        std::fs::write(
            path,
            oc_engine::wav::pcm_wav_bytes(&vec![0.1; frames * 2], rate, 2).unwrap(),
        )
        .unwrap();
    }

    fn walk(root: &Path) -> Vec<PathBuf> {
        crate::local_content::sample_files(root)
    }

    fn query(text: &str) -> LocalQuery {
        LocalQuery::from_args(&LocalSearchArgs {
            query: text.into(),
            ..Default::default()
        })
        .unwrap()
    }

    fn names(result: &LocalSearchResult) -> Vec<&str> {
        result
            .items
            .iter()
            .map(|item| item.relative.as_str())
            .collect()
    }

    #[test]
    fn a_cached_walk_is_reused_until_the_folder_list_changes() {
        let first = tempfile::tempdir().unwrap();
        let added = tempfile::tempdir().unwrap();
        wav(&first.path().join("kick.wav"), 0.1);
        wav(&added.path().join("snare.wav"), 0.1);
        let walks = std::cell::Cell::new(0);
        let counted = |root: &Path| {
            walks.set(walks.get() + 1);
            walk(root)
        };
        let ttl = Duration::from_secs(3_600);
        let mut cache = CachedWalk::default();

        let one = vec![first.path().to_path_buf()];
        let before = cache.get(one.clone(), ttl, &counted);
        assert_eq!(names(&before.search(&query("snare"))), Vec::<&str>::new());
        cache.get(one.clone(), ttl, &counted);
        assert_eq!(walks.get(), 1, "an unchanged folder list reuses the walk");

        let two = vec![first.path().to_path_buf(), added.path().to_path_buf()];
        let after = cache.get(two, ttl, &counted);
        assert_eq!(names(&after.search(&query("snare"))), ["snare.wav"]);
        assert_eq!(walks.get(), 3, "an added folder walks every folder again");

        let removed = cache.get(one, ttl, &counted);
        assert_eq!(names(&removed.search(&query("snare"))), Vec::<&str>::new());
    }

    #[test]
    fn every_word_must_match_and_a_name_match_ranks_first() {
        let root = tempfile::tempdir().unwrap();
        wav(&root.path().join("Snares/Tight.wav"), 0.2);
        wav(&root.path().join("Kit/Snare_Tight_Long.wav"), 0.2);
        wav(&root.path().join("Kit/Snare_Tight.wav"), 0.2);
        wav(&root.path().join("Kit/Snare_Loose.wav"), 0.2);
        std::fs::write(root.path().join("Kit/snare tight notes.txt"), b"x").unwrap();
        let catalogue = Catalogue::build(&[root.path().to_path_buf()], &walk);

        let result = catalogue.search(&query("SNARE  tight"));
        assert_eq!(
            names(&result),
            [
                "Kit/Snare_Tight.wav",
                "Kit/Snare_Tight_Long.wav",
                "Snares/Tight.wav"
            ]
        );
        assert!(!result.truncated);
        assert_eq!(result.folders, 1);
        assert_eq!(result.items[0].name, "Snare_Tight");
        assert_eq!(result.items[0].format, "wav");
        assert_eq!(result.items[0].kind, SampleKind::DrumOneShot);
        assert_eq!(result.items[0].duration_seconds, None);

        assert!(catalogue.search(&query("")).items.is_empty());
        assert!(catalogue.search(&query("cowbell")).items.is_empty());
    }

    #[test]
    fn a_nested_folder_lists_each_file_once_and_a_limit_truncates() {
        let root = tempfile::tempdir().unwrap();
        for index in 0..4 {
            wav(&root.path().join(format!("Pack/kick {index}.wav")), 0.1);
        }
        let catalogue = Catalogue::build(
            &[
                root.path().to_path_buf(),
                root.path().join("Pack"),
                root.path().join("missing"),
            ],
            &walk,
        );
        assert_eq!(catalogue.search(&query("kick")).items.len(), 4);
        let limited = catalogue.search(
            &LocalQuery::from_args(&LocalSearchArgs {
                query: "kick".into(),
                limit: Some(3),
                ..Default::default()
            })
            .unwrap(),
        );
        assert_eq!(limited.items.len(), 3);
        assert!(limited.truncated);
        assert_eq!(limited.folders, 2);
    }

    #[test]
    fn kind_and_duration_filters_apply_to_local_files() {
        let root = tempfile::tempdir().unwrap();
        wav(&root.path().join("Drums/snare hit.wav"), 0.5);
        wav(&root.path().join("Loops/snare loop.wav"), 4.0);
        std::fs::write(root.path().join("Drums/snare broken.wav"), b"RIFF").unwrap();
        let catalogue = Catalogue::build(&[root.path().to_path_buf()], &walk);

        let loops = catalogue.search(
            &LocalQuery::from_args(&LocalSearchArgs {
                query: "snare".into(),
                kind: Some("loop".into()),
                ..Default::default()
            })
            .unwrap(),
        );
        assert_eq!(names(&loops), ["Loops/snare loop.wav"]);

        let short = catalogue.search(
            &LocalQuery::from_args(&LocalSearchArgs {
                query: "snare".into(),
                max_seconds: Some(2.0),
                ..Default::default()
            })
            .unwrap(),
        );
        // The unreadable file has no stated length and fails the bound.
        assert_eq!(names(&short), ["Drums/snare hit.wav"]);
        assert!((short.items[0].duration_seconds.unwrap() - 0.5).abs() < 1e-6);

        let refused = LocalQuery::from_args(&LocalSearchArgs {
            query: "snare".into(),
            kind: Some("banjo".into()),
            ..Default::default()
        })
        .unwrap_err();
        assert_eq!(refused.refusal, Some(LocalSampleRefusal::InvalidKind));
    }

    #[test]
    fn resolve_accepts_only_audio_inside_the_searched_folders() {
        let root = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let inside = root.path().join("a/clap.wav");
        wav(&inside, 0.1);
        wav(&outside.path().join("clap.wav"), 0.1);
        std::fs::write(root.path().join("a/readme.txt"), b"x").unwrap();
        let roots = [root.path().to_path_buf()];

        let resolved = resolve_in(&roots, &inside.display().to_string()).unwrap();
        assert_eq!(resolved, inside.canonicalize().unwrap());
        let code = |path: PathBuf| {
            resolve_in(&roots, &path.display().to_string())
                .unwrap_err()
                .refusal
        };
        assert_eq!(
            code(outside.path().join("clap.wav")),
            Some(LocalSampleRefusal::OutsideFolders)
        );
        assert_eq!(
            code(root.path().join("a/readme.txt")),
            Some(LocalSampleRefusal::NotAudio)
        );
        assert_eq!(
            code(root.path().join("a/gone.wav")),
            Some(LocalSampleRefusal::NotFound)
        );
        // A path that climbs out through `..` is judged by where it lands.
        assert_eq!(
            code(
                root.path()
                    .join("a/../../")
                    .join(outside.path().file_name().unwrap())
                    .join("clap.wav")
            ),
            Some(LocalSampleRefusal::OutsideFolders)
        );
    }

    #[test]
    fn same_bytes_compares_content_not_only_size() {
        let dir = tempfile::tempdir().unwrap();
        let [a, b, c, d] = ["a", "b", "c", "d"].map(|name| dir.path().join(name));
        let big = vec![7u8; 200 * 1024];
        let mut changed = big.clone();
        *changed.last_mut().unwrap() = 8;
        std::fs::write(&a, &big).unwrap();
        std::fs::write(&b, &big).unwrap();
        std::fs::write(&c, &changed).unwrap();
        std::fs::write(&d, &big[..10]).unwrap();
        assert!(same_bytes(&a, &b));
        assert!(!same_bytes(&a, &c));
        assert!(!same_bytes(&a, &d));
        assert!(!same_bytes(&a, &dir.path().join("missing")));
    }

    #[test]
    fn sample_access_reports_read_and_write_errors_without_echoing_paths() {
        struct Refuse(ErrorKind);
        impl Read for Refuse {
            fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
                Err(io::Error::new(self.0, "private source path"))
            }
        }
        impl Write for Refuse {
            fn write(&mut self, _: &[u8]) -> io::Result<usize> {
                Err(io::Error::new(self.0, "private destination path"))
            }
            fn flush(&mut self) -> io::Result<()> {
                Ok(())
            }
        }
        for (kind, source, destination) in [
            (
                ErrorKind::PermissionDenied,
                "sample_source_denied",
                "project_media_denied",
            ),
            (
                ErrorKind::NotFound,
                "not_found",
                "project_media_unavailable",
            ),
            (
                ErrorKind::TimedOut,
                "sample_source_timeout",
                "project_media_timeout",
            ),
            (
                ErrorKind::Other,
                "sample_source_unavailable",
                "project_media_unavailable",
            ),
        ] {
            let read = stage_bytes(Refuse(kind), &mut Vec::new()).unwrap_err();
            let write = stage_bytes(&b"sample"[..], &mut Refuse(kind)).unwrap_err();
            assert_eq!(read.refusal.unwrap().code(), source);
            assert_eq!(write.refusal.unwrap().code(), destination);
            assert!(!read.message.contains("private") && !write.message.contains("private"));
        }
    }

    #[test]
    fn sample_access_refuses_an_uncertain_comparison_and_reuses_on_retry() {
        let library = tempfile::tempdir().unwrap();
        let project = tempfile::tempdir().unwrap();
        let source = library.path().join("kick.wav");
        wav(&source, 0.1);
        let first = copy_into_project(&source, project.path()).unwrap();
        let saved = first.path.clone();
        first.keep();

        let denied = copy_with(&source, project.path(), |_, _| {
            Err(ErrorKind::PermissionDenied.into())
        })
        .unwrap_err();
        assert_eq!(denied.refusal, Some(LocalSampleRefusal::DestinationDenied));
        assert!(same_bytes(&source, &saved));
        assert_eq!(
            std::fs::read_dir(saved.parent().unwrap()).unwrap().count(),
            1
        );
        assert!(!pending_copy(&saved.canonicalize().unwrap()));
        let retry = copy_into_project(&source, project.path()).unwrap();
        assert_eq!(retry.path, saved);
        drop(retry);
        assert!(saved.is_file());
    }

    #[cfg(unix)]
    #[test]
    fn sample_access_checks_the_media_parent_before_creating_children() {
        let project = tempfile::tempdir().unwrap();
        let elsewhere = tempfile::tempdir().unwrap();
        let source = elsewhere.path().join("sample.wav");
        wav(&source, 0.1);
        std::os::unix::fs::symlink(elsewhere.path(), project.path().join("media")).unwrap();
        let error = copy_into_project(&source, project.path()).unwrap_err();
        assert_eq!(
            error.refusal,
            Some(LocalSampleRefusal::DestinationUnavailable)
        );
        assert!(!elsewhere.path().join("local-samples").exists());
    }

    #[test]
    fn rollback_preserves_an_in_place_edit() {
        let library = tempfile::tempdir().unwrap();
        let project = tempfile::tempdir().unwrap();
        let source = library.path().join("Kick.wav");
        wav(&source, 0.1);
        let copy = copy_into_project(&source, project.path()).unwrap();
        assert!(copy.matches(&copy.path));
        let target = copy.path.clone();
        std::fs::write(&target, b"edited").unwrap();
        assert!(!copy.matches(&copy.path));
        drop(copy);
        assert_eq!(std::fs::read(target).unwrap(), b"edited");
    }

    #[test]
    fn a_concurrent_consumer_never_inherits_an_uncommitted_copy() {
        let library = tempfile::tempdir().unwrap();
        let project = tempfile::tempdir().unwrap();
        let source = library.path().join("Kick.wav");
        wav(&source, 0.1);
        let first = copy_into_project(&source, project.path()).unwrap();
        let provisional = first.path.canonicalize().unwrap();
        assert!(pending_copy(&provisional));
        assert!(resolve_in(&[project.path().into()], provisional.to_str().unwrap()).is_err());
        let second = std::thread::scope(|scope| {
            scope
                .spawn(|| copy_into_project(&source, project.path()).unwrap())
                .join()
                .unwrap()
        });
        let retained = second.path.canonicalize().unwrap();
        assert_ne!(retained, provisional);
        assert!(pending_copy(&provisional));
        second.keep();
        drop(first);
        assert!(!provisional.exists());
        assert!(!pending_copy(&provisional));
        assert!(!pending_copy(&retained));
        assert!(same_bytes(&source, &retained));
    }

    #[test]
    fn a_copy_reuses_identical_bytes_numbers_a_clash_and_drops_an_unkept_file() {
        let library = tempfile::tempdir().unwrap();
        let project = tempfile::tempdir().unwrap();
        let first = library.path().join("one/Snare (Tight).wav");
        let second = library.path().join("two/Snare (Tight).wav");
        wav(&first, 0.1);
        wav(&second, 0.3);

        let copy = copy_into_project(&first, project.path()).unwrap();
        let expected = project.path().join(PROJECT_DIR).join("Snare-Tight.wav");
        assert_eq!(copy.path, expected);
        copy.keep();

        let again = copy_into_project(&first, project.path()).unwrap();
        assert_eq!(again.path, expected);
        drop(again);
        assert!(expected.exists(), "a reused copy is never removed");

        let clash = copy_into_project(&second, project.path()).unwrap();
        assert_eq!(clash.path.file_name().unwrap(), "Snare-Tight-2.wav");
        let clash_path = clash.path.clone();
        drop(clash);
        assert!(!clash_path.exists(), "an unkept new copy is removed");

        let leftovers: Vec<_> = std::fs::read_dir(project.path().join(PROJECT_DIR))
            .unwrap()
            .flatten()
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(leftovers, ["Snare-Tight.wav"]);
    }
}
