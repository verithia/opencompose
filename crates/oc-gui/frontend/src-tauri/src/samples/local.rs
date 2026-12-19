//! Samples already on this machine: the first section of the sample panel.
//!
//! A search walks the sound folders [`crate::local_content`] counts, matches
//! every query word against the file's path below its folder, and reads a
//! duration from the file header only when a duration bound asks for one.
//! Preview and add accept a path only when it is an audio file inside one of
//! those folders, so the webview cannot name an arbitrary file.

use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::io::{self, ErrorKind, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use crate::project_ownership::{
    FileFingerprint, FileStamp, identity_of, open_directory_handle, still_names_directory,
    still_names_media_file, withdraw_if, withdraw_owned_file,
};
use crate::project_resources::{CreatedResource, ResourceEvidence, ResourceLocks};
use oc_audio::bounded_file::open_regular_no_follow;
use oc_sample::model::{MAX_QUERY_CHARS, SampleKind, classify};
use serde::{Deserialize, Serialize};

/// Results one search returns when the caller names no limit.
pub const DEFAULT_LIMIT: usize = 50;
/// Most results one search returns.
pub const MAX_LIMIT: usize = 200;
/// Query words a search matches; more words only narrow an empty list.
const MAX_WORDS: usize = 8;
/// Bound disk work after ranking, including busy folders and duration probes.
const MAX_SEARCH_PROBES: usize = 400;
const MAX_RECENT_PATHS: usize = 64;
const MAX_RECENT_PATH_BYTES: usize = 16 * 1024;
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
    pub browse: bool,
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
    browse: bool,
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
            browse: args.browse && text.trim().is_empty(),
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
    by_path: Vec<usize>,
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
        // Browsing reads a bounded prefix in stable name order without ranking every file.
        entries.sort_unstable_by(|a, b| {
            a.name_words
                .cmp(&b.name_words)
                .then_with(|| a.path.cmp(&b.path))
        });
        let mut by_path: Vec<_> = (0..entries.len()).collect();
        by_path.sort_unstable_by(|&a, &b| entries[a].path.cmp(&entries[b].path));
        Self {
            roots: canonical_roots,
            entries,
            by_path,
        }
    }

    /// Files whose path holds every query word. A file whose name holds them
    /// all ranks before one that matches only through its folders; shorter
    /// names rank first within each group, then the path breaks ties.
    pub fn search(&self, query: &LocalQuery) -> LocalSearchResult {
        self.search_with_recents(query, &[])
    }

    /// Browse a bounded page with eligible recent catalogue entries first.
    /// The supplied paths only rank files already known to this catalogue.
    pub fn search_with_recents(&self, query: &LocalQuery, recent: &[PathBuf]) -> LocalSearchResult {
        let eligible = |entry: &&Entry| {
            query
                .words
                .iter()
                .all(|word| entry.haystack.contains(word.as_str()))
                && query
                    .kind
                    .is_none_or(|kind| classify(&entry.relative, &[]) == kind)
        };
        let matching = self.entries.iter().filter(eligible);
        if query.words.is_empty() {
            if !query.browse {
                return self.visible(query, std::iter::empty());
            }
            let mut promoted = HashSet::new();
            let front: Vec<_> = recent
                .iter()
                .take(MAX_RECENT_PATHS)
                .filter(|path| path.as_os_str().len() <= MAX_RECENT_PATH_BYTES)
                .filter_map(|path| {
                    let found = self
                        .by_path
                        .binary_search_by(|&i| self.entries[i].path.cmp(path))
                        .ok()?;
                    self.entries.get(self.by_path[found])
                })
                .filter(eligible)
                .filter(|entry| promoted.insert(&entry.path))
                .collect();
            return self.visible(
                query,
                front
                    .into_iter()
                    .chain(matching.filter(|entry| !promoted.contains(&entry.path))),
            );
        }
        let mut matches: Vec<(bool, &Entry)> = matching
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

        self.visible(query, matches.into_iter().map(|(_, entry)| entry))
    }

    fn visible<'a>(
        &self,
        query: &LocalQuery,
        candidates: impl Iterator<Item = &'a Entry>,
    ) -> LocalSearchResult {
        let mut items = Vec::new();
        let mut truncated = false;
        // Cache visibility for this query only. A walk can include provisional
        // files, and the same walk must observe both acceptance and rollback.
        // Inspect a reservation once per directory, never once per entry.
        let mut directories = HashMap::new();
        for (index, entry) in candidates.enumerate() {
            if items.len() == query.limit || index == MAX_SEARCH_PROBES {
                truncated = true;
                break;
            }
            let Some(directory) = entry.path.parent() else {
                continue;
            };
            let visibility = directories
                .entry(directory)
                .or_insert_with(|| ResourceLocks::read_sample_directory(directory));
            match visibility {
                Err(_) => continue,
                Ok(Some(_)) if !entry.path.is_file() => continue,
                Ok(_) => {}
            }
            let duration_seconds = if query.bounds_duration() {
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
    let _reading = read_source_directory(&file)?;
    if !file.metadata().map_err(LocalSampleError::source)?.is_file() {
        return Err(LocalSampleError::refused(
            LocalSampleRefusal::NotFound,
            "The sample is not a regular file.",
        ));
    }
    Ok(file)
}

fn read_source_directory(path: &Path) -> Result<Option<ResourceLocks>, LocalSampleError> {
    let directory = path
        .parent()
        .ok_or_else(|| LocalSampleError::source(ErrorKind::InvalidInput.into()))?;
    ResourceLocks::read_sample_directory(directory).map_err(|error| match error {
        crate::process_lock::LockError::Io(error) => LocalSampleError::source(error),
        crate::process_lock::LockError::InUse => {
            LocalSampleError::source(ErrorKind::WouldBlock.into())
        }
    })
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

/// A copy of a local sample inside a project folder. Dropping it before
/// [`ProjectCopy::keep`] removes a file the copy created, so a refused
/// placement leaves the media folder as it was.
#[derive(Debug)]
pub struct ProjectCopy {
    pub path: PathBuf,
    created: bool,
    evidence: ResourceEvidence,
    credit: Option<ProjectCredit>,
    kept: bool,
    project_directory: File,
    directory: File,
    // The directory stays reserved through acceptance or rollback.
    _directory: ResourceLocks,
}

#[derive(Debug)]
enum ProjectCredit {
    Created(CreatedResource),
    Reused(ResourceEvidence),
}

impl ProjectCredit {
    fn verify(&self) -> io::Result<()> {
        match self {
            Self::Created(credit) => credit.verify(),
            Self::Reused(credit) => credit.verify(),
        }
    }
}

pub(crate) struct AcceptedMedia<'a>(&'a ProjectCopy);

impl AcceptedMedia<'_> {
    pub(crate) fn path(&self) -> &Path {
        &self.0.path
    }
}

impl ProjectCopy {
    pub(crate) fn duration(&self) -> Result<f64, String> {
        let file = self.evidence.open_verified().map_err(|e| e.to_string())?;
        oc_engine::audio_clip::file_duration(&self.path, file)
    }

    /// Match the prepared copy while the placement still owns the directory.
    pub(crate) fn accept(&self) -> Result<AcceptedMedia<'_>, LocalSampleError> {
        if self
            .path
            .parent()
            .and_then(|parent| parent.canonicalize().ok())
            .as_deref()
            != self.evidence.path().parent()
        {
            return Err(Self::changed());
        }
        self.check_before_publish()?;
        Ok(AcceptedMedia(self))
    }

    pub(crate) fn check_before_publish(&self) -> Result<(), LocalSampleError> {
        if !self.owns_directory() {
            return Err(Self::changed());
        }
        self.evidence.verify().map_err(|_| Self::changed())?;
        if let Some(credit) = &self.credit {
            credit.verify().map_err(|_| Self::changed())?;
        }
        Ok(())
    }

    fn changed() -> LocalSampleError {
        LocalSampleError::failed("The project sample changed before it could be placed.")
    }

    pub(crate) fn fingerprint(&self) -> &FileFingerprint {
        &self.evidence.fingerprint
    }

    pub fn keep(mut self) {
        self.kept = true;
    }

    fn owns_directory(&self) -> bool {
        self.evidence.path().parent().is_some_and(|directory| {
            still_names_directory(directory, &self.directory)
                && directory
                    .parent()
                    .and_then(Path::parent)
                    .is_some_and(|root| still_names_directory(root, &self.project_directory))
        })
    }
}

impl Drop for ProjectCopy {
    fn drop(&mut self) {
        if self.kept || !self.owns_directory() {
            return;
        }
        if let Some(ProjectCredit::Created(credit)) = &self.credit {
            credit.rollback();
        }
        if self.created
            && self
                .evidence
                .path()
                .parent()
                .is_some_and(crate::project_resources::safe_resource_directory)
            && let Err(error) =
                withdraw_owned_file(self.evidence.path(), &self.evidence.fingerprint)
        {
            log::warn!("Could not withdraw the unaccepted sample copy: {error}");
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

/// Check each parent before creating its child, so a redirected media folder
/// cannot receive a directory from an import into a different project.
pub(super) fn media_directory(root: &Path, subdirectory: &Path) -> io::Result<PathBuf> {
    let root = root.canonicalize()?;
    let mut directory = root.clone();
    for part in subdirectory {
        let child = directory.join(part);
        match child.symlink_metadata() {
            Ok(_) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                if let Err(error) = std::fs::create_dir(&child)
                    && error.kind() != io::ErrorKind::AlreadyExists
                {
                    return Err(error);
                }
            }
            Err(error) => return Err(error),
        }
        if !child.symlink_metadata()?.is_dir() {
            return Err(io::Error::other(
                "the media folder is outside the project folder",
            ));
        }
        directory = child;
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
#[cfg(test)]
pub fn copy_into_project(
    source: &Path,
    project_root: &Path,
) -> Result<ProjectCopy, LocalSampleError> {
    copy_with_credit_checked(source, project_root, None, || Ok(()))
}

struct SampleStage<'a> {
    file: Option<tempfile::NamedTempFile>,
    directory: &'a File,
}

impl SampleStage<'_> {
    fn names_file(&self, path: &Path) -> bool {
        let Some(file) = &self.file else { return false };
        let Some(identity) = identity_of(file.as_file()).ok().flatten() else {
            return false;
        };
        still_names_media_file(path, self.directory, identity)
    }

    fn persist(&mut self, target: &Path) -> io::Result<File> {
        let file = self.file.as_ref().expect("unpublished sample stage");
        if !self.names_file(file.path()) {
            return Err(io::Error::other(
                "The staged sample changed before installation",
            ));
        }
        match self
            .file
            .take()
            .expect("unpublished sample stage")
            .persist_noclobber(target)
        {
            Ok(file) => Ok(file),
            Err(error) => {
                self.file = Some(error.file);
                Err(error.error)
            }
        }
    }
}

impl Drop for SampleStage<'_> {
    fn drop(&mut self) {
        if let Some(file) = &self.file
            && let Err(error) = withdraw_if(file.path(), |path| self.names_file(path))
        {
            log::warn!("Could not withdraw the staged sample: {error}");
        }
    }
}

pub(crate) fn copy_with_credit_checked(
    source: &Path,
    project_root: &Path,
    credit: Option<&[u8]>,
    check_destination: impl Fn() -> Result<(), LocalSampleError>,
) -> Result<ProjectCopy, LocalSampleError> {
    let credit_evidence = credit.map(|bytes| FileFingerprint::of_bytes(None, bytes));
    let source_error = LocalSampleError::source;
    let target_error = LocalSampleError::destination;
    let mut input = open_regular_no_follow(source).map_err(source_error)?;
    let reading = read_source_directory(&source.canonicalize().map_err(source_error)?)?;
    let initial = FileStamp::read(&input).map_err(source_error)?;
    let bytes = input.metadata().map_err(source_error)?.len();
    if bytes > MAX_COPY_BYTES {
        return Err(LocalSampleError::refused(
            LocalSampleRefusal::TooLarge,
            format!(
                "'{}' is larger than {} MiB.",
                source.display(),
                MAX_COPY_BYTES / (1024 * 1024)
            ),
        ));
    }
    let directory = project_root.join(PROJECT_DIR);
    check_destination()?;
    let changed = || LocalSampleError::failed("The project media folder changed while copying.");
    let canonical_root = project_root.canonicalize().map_err(target_error)?;
    let project_directory = open_directory_handle(&canonical_root).ok_or_else(changed)?;
    check_destination()?;
    let canonical_directory =
        media_directory(project_root, Path::new(PROJECT_DIR)).map_err(target_error)?;
    check_destination()?;
    let directory_handle = open_directory_handle(&canonical_directory).ok_or_else(changed)?;
    let check_directory = || {
        check_destination()?;
        if !still_names_directory(&canonical_root, &project_directory)
            || !still_names_directory(&canonical_directory, &directory_handle)
        {
            return Err(changed());
        }
        Ok(())
    };
    let stem = safe_stem(source);
    let extension = source
        .extension()
        .map(|extension| extension.to_string_lossy().to_ascii_lowercase())
        .unwrap_or_else(|| "wav".to_string());
    check_directory()?;
    let stage_handle = directory_handle.try_clone().map_err(target_error)?;
    let file = tempfile::Builder::new()
        .prefix(".local-sample-")
        .disable_cleanup(true)
        .tempfile_in(&canonical_directory)
        .map_err(target_error)?;
    let mut staged = SampleStage {
        file: Some(file),
        directory: &stage_handle,
    };
    let file = staged.file.as_mut().expect("unpublished sample stage");
    stage_bytes(Read::by_ref(&mut input).take(bytes + 1), file.as_file_mut())?;
    if file.as_file().metadata().map_err(target_error)?.len() != bytes {
        return Err(LocalSampleError::source(ErrorKind::InvalidData.into()));
    }
    file.as_file().sync_all().map_err(target_error)?;
    let fingerprint =
        FileFingerprint::of_handle(file.as_file_mut(), bytes).map_err(target_error)?;
    if fingerprint.identity.is_none() {
        return Err(target_error(io::Error::other(
            "Cannot identify the staged sample",
        )));
    }
    // An accepted sample can be added to its own project. Release the
    // shared reader before taking the exclusive writer and recheck both
    // source handles below, including when the two directories coincide.
    drop(reading);
    check_directory()?;
    let guard =
        ResourceLocks::reserve_sample_directory(&canonical_directory).map_err(
            |error| match error {
                crate::process_lock::LockError::Io(error) => target_error(error),
                crate::process_lock::LockError::InUse => {
                    LocalSampleError::failed("The project media folder is busy.")
                }
            },
        )?;
    check_directory()?;
    let current = open_regular_no_follow(source).map_err(source_error)?;
    if FileStamp::read(&input).map_err(source_error)? != initial
        || FileStamp::read(&current).map_err(source_error)? != initial
    {
        return Err(LocalSampleError::failed(
            "The source sample changed while it was copied.",
        ));
    }
    let mut comparison_budget = MAX_COPY_BYTES;
    for index in 1..=1_000 {
        let name = if index == 1 {
            format!("{stem}.{extension}")
        } else {
            format!("{stem}-{index}.{extension}")
        };
        let target = canonical_directory.join(&name);
        let companion = super::credit::companion_path(&target);
        match target.symlink_metadata() {
            Ok(metadata) if metadata.is_file() && metadata.len() == bytes => {
                comparison_budget = comparison_budget.checked_sub(bytes).ok_or_else(|| {
                    LocalSampleError::failed("Too many same-size sample copies share this name.")
                })?;
                let evidence =
                    ResourceEvidence::capture(target.clone(), bytes).map_err(target_error)?;
                if evidence.fingerprint.length == fingerprint.length
                    && evidence.fingerprint.sha256 == fingerprint.sha256
                {
                    let reused_credit = if let Some(expected) = &credit_evidence {
                        comparison_budget = comparison_budget
                            .checked_sub(expected.length)
                            .ok_or_else(|| {
                                LocalSampleError::failed("Too many sample credits share this name.")
                            })?;
                        let Ok(found) = ResourceEvidence::capture(companion, expected.length)
                        else {
                            continue;
                        };
                        if found.fingerprint.length != expected.length
                            || found.fingerprint.sha256 != expected.sha256
                        {
                            continue;
                        }
                        Some(ProjectCredit::Reused(found))
                    } else {
                        None
                    };
                    check_directory()?;
                    return Ok(ProjectCopy {
                        path: directory.join(&name),
                        created: false,
                        kept: false,
                        credit: reused_credit,
                        evidence,
                        project_directory,
                        directory: directory_handle,
                        _directory: guard,
                    });
                }
                continue;
            }
            Ok(_) => continue,
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(target_error(error)),
        }
        if credit.is_some() {
            match companion.symlink_metadata() {
                Ok(_) => continue,
                Err(error) if error.kind() == ErrorKind::NotFound => {}
                Err(error) => return Err(target_error(error)),
            }
        }
        check_directory()?;
        match staged.persist(&target) {
            Ok(_installed) => {
                let verified =
                    ResourceEvidence::capture(target.clone(), bytes).and_then(|evidence| {
                        if evidence.fingerprint != fingerprint {
                            return Err(io::Error::other(
                                "the staged sample changed before installation",
                            ));
                        }
                        Ok(evidence)
                    });
                let evidence = match verified {
                    Ok(evidence) => evidence,
                    Err(error) => {
                        if let Err(cleanup) = withdraw_owned_file(&target, &fingerprint) {
                            log::warn!("Could not withdraw the unaccepted sample copy: {cleanup}");
                        }
                        return Err(target_error(error));
                    }
                };
                let mut copy = ProjectCopy {
                    path: directory.join(&name),
                    created: true,
                    kept: false,
                    credit: None,
                    evidence,
                    project_directory,
                    directory: directory_handle,
                    _directory: guard,
                };
                if let Some(credit) = credit {
                    check_destination()?;
                    if !copy.owns_directory() {
                        return Err(changed());
                    }
                    copy.credit = Some(ProjectCredit::Created(
                        CreatedResource::install(companion, credit, false).map_err(target_error)?,
                    ));
                }
                return Ok(copy);
            }
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(error) => {
                return Err(target_error(error));
            }
        }
    }
    Err(LocalSampleError::failed(format!(
        "Every name for '{stem}' is taken in the project media folder."
    )))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sample_staging_keeps_the_foreign_temporary_file_after_a_directory_swap() {
        let temp = tempfile::tempdir().unwrap();
        let project = temp.path().join("project");
        let source = temp.path().join("hit.wav");
        let media = project.join(PROJECT_DIR);
        let moved = temp.path().join("moved");
        std::fs::create_dir(&project).unwrap();
        std::fs::write(&source, b"sample bytes").unwrap();
        let foreign = std::cell::OnceCell::new();
        let result = copy_with_credit_checked(&source, &project, None, || {
            let Some(name) = std::fs::read_dir(&media)
                .ok()
                .into_iter()
                .flatten()
                .filter_map(Result::ok)
                .map(|entry| entry.file_name())
                .find(|name| name.to_string_lossy().starts_with(".local-sample-"))
            else {
                return Ok(());
            };
            std::fs::rename(&project, &moved).unwrap();
            std::fs::create_dir_all(&media).unwrap();
            let file = media.join(name);
            std::fs::write(&file, b"foreign bytes").unwrap();
            foreign.set(file).unwrap();
            Err(LocalSampleError::failed("project folder replaced"))
        });
        assert!(result.is_err());
        assert_eq!(
            std::fs::read(foreign.get().unwrap()).unwrap(),
            b"foreign bytes"
        );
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

    #[cfg(unix)]
    #[test]
    fn a_redirected_media_parent_cannot_create_subdirectories_outside_the_project() {
        let library = tempfile::tempdir().unwrap();
        let project = tempfile::tempdir().unwrap();
        let external = tempfile::tempdir().unwrap();
        let source = library.path().join("Kick.wav");
        wav(&source, 0.1);
        std::os::unix::fs::symlink(external.path(), project.path().join("media")).unwrap();

        assert!(copy_into_project(&source, project.path()).is_err());
        assert_eq!(std::fs::read_dir(external.path()).unwrap().count(), 0);
    }

    #[test]
    fn a_provisional_sample_cannot_be_reused_and_a_changed_copy_is_preserved() {
        let library = tempfile::tempdir().unwrap();
        let project = tempfile::tempdir().unwrap();
        let source = library.path().join("Kick.wav");
        wav(&source, 0.1);
        for replace in [false, true] {
            let copy = copy_into_project(&source, project.path()).unwrap();
            let accepted = copy.accept().unwrap();
            assert_eq!(accepted.path(), copy.path);
            assert!(copy_into_project(&source, project.path()).is_err());

            let mut changed = std::fs::read(&copy.path).unwrap();
            let middle = changed.len() / 2;
            changed[middle] ^= 1;
            if replace {
                let external = project.path().join("new.wav");
                std::fs::write(&external, &changed).unwrap();
                std::fs::rename(external, &copy.path).unwrap();
            } else {
                std::fs::write(&copy.path, &changed).unwrap();
            }
            assert!(copy.accept().is_err());
            let destination = copy.path.clone();
            drop(copy);
            assert_eq!(std::fs::read(&destination).unwrap(), changed);
            std::fs::remove_file(destination).unwrap();
        }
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
    fn pending_media_is_hidden_until_accepted_and_disappears_on_rollback() {
        let library = tempfile::tempdir().unwrap();
        let project = tempfile::tempdir().unwrap();
        let other = tempfile::tempdir().unwrap();
        let source = library.path().join("Kick.wav");
        wav(&source, 0.1);
        let roots = [project.path().to_path_buf()];
        let copy = copy_into_project(&source, project.path()).unwrap();
        let provisional = copy.path.canonicalize().unwrap();
        let catalogue = Catalogue::build(&roots, &walk);
        let search = || catalogue.search(&query("kick"));
        let resolve = || resolve_in(&roots, provisional.to_str().unwrap());
        assert!(search().items.is_empty());
        assert!(resolve().is_err());
        assert!(copy_into_project(&provisional, other.path()).is_err());
        drop(copy);
        assert!(search().items.is_empty());
        assert!(resolve().is_err());

        let accepted = copy_into_project(&source, project.path()).unwrap();
        accepted.accept().unwrap();
        accepted.keep();
        assert_eq!(search().items.len(), 1);
        assert_eq!(resolve().unwrap(), provisional);
        let reused = copy_into_project(&provisional, project.path()).unwrap();
        assert!(!reused.created);
        drop(reused);
        assert!(copy_into_project(&provisional, other.path()).is_ok());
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
    fn browsing_an_empty_search_returns_a_bounded_name_ordered_page() {
        let root = tempfile::tempdir().unwrap();
        for file in ["snare.wav", "kick.wav", "hat.wav"] {
            wav(&root.path().join(file), 0.1);
        }
        let catalogue = Catalogue::build(&[root.path().to_path_buf()], &walk);
        let browse = LocalSearchArgs {
            query: " ".into(),
            browse: true,
            limit: Some(2),
            ..Default::default()
        };
        let page = catalogue.search(&LocalQuery::from_args(&browse).unwrap());
        assert_eq!(names(&page), ["hat.wav", "kick.wav"]);
        assert!(page.truncated);
        assert_eq!(page.folders, 1);
        let recent = root.path().canonicalize().unwrap().join("snare.wav");
        let recent_paths = [recent.clone(), recent, root.path().join("missing.wav")];
        let page =
            catalogue.search_with_recents(&LocalQuery::from_args(&browse).unwrap(), &recent_paths);
        assert_eq!(names(&page), ["snare.wav", "hat.wav"]);
        assert!(page.truncated);
        let search = LocalSearchArgs {
            query: "snare".into(),
            ..browse
        };
        let page = catalogue.search(&LocalQuery::from_args(&search).unwrap());
        assert_eq!(names(&page), ["snare.wav"]);
        assert!(!page.truncated);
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
    fn a_copy_reuses_identical_bytes_numbers_a_clash_and_drops_an_unkept_file() {
        let library = tempfile::tempdir().unwrap();
        let project = tempfile::tempdir().unwrap();
        let first = library.path().join("one/Snare (Tight).wav");
        let second = library.path().join("two/Snare (Tight).wav");
        wav(&first, 0.1);
        let mut other_bytes = std::fs::read(&first).unwrap();
        *other_bytes.last_mut().unwrap() ^= 1;
        std::fs::create_dir_all(second.parent().unwrap()).unwrap();
        std::fs::write(&second, &other_bytes).unwrap();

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
