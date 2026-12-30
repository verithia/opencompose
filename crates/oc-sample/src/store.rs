//! The local half: download one item into a directory, verify it, and leave a
//! sidecar and a receipt behind.
//!
//! The verification order is fixed and happens before anything is written: the
//! licence rule first, then the declared size, then the declared checksum. A
//! refusal preserves existing media and receipts. A successful pull stages the
//! audio, `<stem>.json` credit sidecar and index together, publishes new files
//! without replacing existing paths, then atomically commits `index.json`.
//! Identical pulls reuse a verified pair. Changed pulls preserve earlier paths.
//!
//! The sidecar is the portable half: it sits next to the audio, so copying the
//! project folder copies the licence with it. The index is the local half: it
//! is what a later tool reads instead of walking the folder.

use std::fs;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

use oc_audio::bounded_file::{BoundedRegularFile, FileAccess, FileStamp, ReadError};
use same_file::Handle;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::license::License;
use crate::model::{Quality, SampleError, SampleItem, SampleKind};
use crate::provider::SampleFetch;

mod history;
pub use history::{HistoryPage, MAX_HISTORY_PAGE};

/// Registry written into `<dir>/index.json`. Unknown versions are refused.
pub const INDEX_SCHEMA: &str = "opencompose.samples.v1";
/// Schema written into every sidecar.
pub const SIDECAR_SCHEMA: &str = "opencompose.sample.v1";
/// Name of the receipt index inside a sample directory.
pub const INDEX_FILE: &str = "index.json";
pub const MAX_INDEX_BYTES: usize = 16 * 1024 * 1024;
const MAX_VERSION_ATTEMPTS: u64 = 4_096;
/// Maximum encoded provenance per portable sample.
pub const MAX_SIDECAR_BYTES: usize = 64 * 1024;
/// Lock file beside the index; hidden, so it never reads as a sample.
const INDEX_LOCK_FILE: &str = ".index.lock";
/// Serialises index updates inside this process. The file lock covers the
/// other processes, this one covers the threads that would otherwise all hold
/// the same file lock through different descriptors.
static INDEX_LOCK: Mutex<()> = Mutex::new(());
/// One sample may not be larger than this. A DAW pulls samples, not sample
/// libraries; the bound turns a wrong URL into a refusal instead of a full disk.
pub const MAX_SAMPLE_BYTES: usize = 96 * 1024 * 1024;
/// Longest slug taken from a sample name.
const MAX_SLUG: usize = 48;
/// Audio suffixes occupy a namespace distinct from JSON sidecars and the index.
const AUDIO_EXTENSIONS: [&str; 9] = [
    "wav", "wave", "flac", "aiff", "aif", "mp3", "ogg", "oga", "m4a",
];

/// What one pull wrote, and everything a project has to carry with it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SampleReceipt {
    pub id: String,
    pub provider: String,
    pub name: String,
    pub kind: SampleKind,
    pub duration_seconds: Option<f64>,
    pub channels: Option<u16>,
    pub sample_rate: Option<u32>,
    pub license: License,
    /// The one-line credit a project repeats wherever the sample is used.
    pub attribution: String,
    pub source_url: String,
    pub quality: Quality,
    /// File name inside the store directory.
    pub file: String,
    /// Absolute path of the audio file.
    pub path: String,
    pub bytes: u64,
    pub sha256: String,
    pub fetched_at: u64,
    /// True when the user accepted a licence that is not free-to-reuse
    /// (non-commercial, no-derivatives, GFDL or unknown).
    #[serde(default)]
    pub licence_accepted: bool,
    /// True in a pull response when the existing audio and sidecar were reused.
    #[serde(skip_deserializing, skip_serializing_if = "std::ops::Not::not")]
    pub reused: bool,
}

#[derive(Debug, Serialize, Deserialize)]
struct Index {
    schema: String,
    #[serde(default)]
    samples: Vec<SampleReceipt>,
}

#[derive(Debug, Serialize, Deserialize)]
struct Sidecar {
    schema: String,
    #[serde(flatten)]
    sample: SampleReceipt,
}

/// One sample folder: the project's `media/samples`, or a directory the CLI is
/// pointed at.
pub struct SampleStore {
    dir: PathBuf,
}

impl SampleStore {
    /// Open the store rooted at `dir` without creating it yet.
    pub fn new(dir: impl Into<PathBuf>) -> Self {
        Self { dir: dir.into() }
    }

    /// The directory this store owns.
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// Path of the receipt index in this directory.
    pub fn index_path(&self) -> PathBuf {
        self.dir.join(INDEX_FILE)
    }

    /// Receipts already recorded. A missing index is an empty store; an index
    /// that does not parse is an error, never silently replaced. Atomic index
    /// replacement exposes either complete generation; both retain their files.
    pub fn receipts(&self) -> Result<Vec<SampleReceipt>, SampleError> {
        let path = self.index_path();
        let file = match BoundedRegularFile::try_open_no_follow(&path, MAX_INDEX_BYTES) {
            Ok(file) => file,
            Err(ReadError::Io(FileAccess::Missing, _)) => return Ok(Vec::new()),
            Err(ReadError::Invalid(_)) => return Err(index_too_large()),
            Err(ReadError::Io(_, message)) => return Err(SampleError::failed(message)),
        };
        let bytes = file.read().map_err(SampleError::failed)?;
        Self::decode_receipts(&path, &bytes)
    }

    /// Decode an index already read from a pinned project directory.
    pub fn decode_receipts(path: &Path, bytes: &[u8]) -> Result<Vec<SampleReceipt>, SampleError> {
        if bytes.len() > MAX_INDEX_BYTES {
            return Err(index_too_large());
        }
        let index: Index = serde_json::from_slice(bytes).map_err(|error| {
            SampleError::failed(format!(
                "invalid sample index '{}': {error}",
                path.display()
            ))
        })?;
        if index.schema != INDEX_SCHEMA {
            return Err(SampleError::failed(format!(
                "unsupported sample index schema '{}' in '{}'",
                index.schema,
                path.display()
            )));
        }
        Ok(index.samples)
    }

    /// Download, verify, rename, record. The URL always comes from the item the
    /// provider resolved; a caller never supplies one.
    pub fn pull(
        &self,
        item: &SampleItem,
        fetch: &dyn SampleFetch,
        accept_licence: bool,
    ) -> Result<SampleReceipt, SampleError> {
        self.pull_with_headers(item, fetch, accept_licence, &[])
    }

    /// The same pull with extra request headers, for a source that serves its
    /// original file only to an authenticated client.
    pub fn pull_with_headers(
        &self,
        item: &SampleItem,
        fetch: &dyn SampleFetch,
        accept_licence: bool,
        extra: &[(&str, &str)],
    ) -> Result<SampleReceipt, SampleError> {
        self.pull_with_headers_checked(item, fetch, accept_licence, extra, || Ok(()))
    }

    /// Check the caller's destination authority after downloading, before
    /// creating the destination and again before publishing the staged files.
    pub fn pull_with_headers_checked(
        &self,
        item: &SampleItem,
        fetch: &dyn SampleFetch,
        accept_licence: bool,
        extra: &[(&str, &str)],
        check_destination: impl Fn() -> Result<(), SampleError>,
    ) -> Result<SampleReceipt, SampleError> {
        if item.license.needs_notice() && !accept_licence {
            return Err(SampleError::refused(
                "licence_notice",
                item.license.notice(),
            ));
        }
        if item.download_url.trim().is_empty() {
            return Err(SampleError::refused(
                "no_download",
                format!(
                    "'{}' has no downloadable file at the source; pick another result.",
                    item.name
                ),
            ));
        }
        // Some hosts check where the file is requested from; the provider
        // spec names the referer rather than the store guessing one.
        let referer = crate::registry::spec(&item.provider).and_then(|spec| spec.download_referer);
        let mut headers: Vec<(&str, &str)> = referer
            .map(|referer| vec![("Referer", referer)])
            .unwrap_or_default();
        headers.extend_from_slice(extra);
        let response = fetch
            .get_with(&item.download_url, MAX_SAMPLE_BYTES, &headers)
            .map_err(|error| SampleError::from_fetch(&item.provider, error))?;
        if !(200..300).contains(&response.status) || response.body.len() > MAX_SAMPLE_BYTES {
            return Err(SampleError::refused(
                "invalid_download",
                "The sample response failed its status or size limit.",
            ));
        }
        let bytes = response.body;
        let sha256 = hex(&Sha256::digest(&bytes));
        verify_declared(item, bytes.len() as u64, &sha256)?;
        let detected = crate::store_format::audio_extension(&bytes).ok_or_else(|| {
            SampleError::refused(
                "invalid_audio",
                "The download is not a supported audio container or its header is incomplete.",
            )
        })?;

        check_destination()?;
        fs::create_dir_all(&self.dir).map_err(|error| {
            SampleError::failed(format!(
                "failed to create '{}': {error}",
                self.dir.display()
            ))
        })?;
        let dir = fs::canonicalize(&self.dir).map_err(|error| {
            SampleError::failed(format!(
                "failed to resolve '{}': {error}",
                self.dir.display()
            ))
        })?;
        let directory = directory_handle(&dir).map_err(store_io)?;
        let check_store = || {
            check_destination()?;
            if fs::canonicalize(&self.dir).ok().as_deref() == Some(dir.as_path())
                && directory_handle(&dir).is_ok_and(|current| current == directory)
            {
                Ok(())
            } else {
                Err(store_io(io::Error::other(
                    "the sample store directory changed",
                )))
            }
        };
        // Keep naming, publication and the receipt update in one critical section.
        let _guard = INDEX_LOCK
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        check_store()?;
        let store = Self::new(&dir);
        let _lock = store.lock_index()?;
        let mut samples = store.receipts()?;
        let mut receipt = SampleReceipt {
            id: item.id.clone(),
            provider: item.provider.clone(),
            name: item.name.clone(),
            kind: item.kind,
            duration_seconds: item.duration_seconds,
            channels: item.channels,
            sample_rate: item.sample_rate,
            license: item.license.clone(),
            attribution: item.attribution.clone(),
            source_url: item.source_url.clone(),
            quality: item.quality,
            file: String::new(),
            path: String::new(),
            bytes: bytes.len() as u64,
            sha256: sha256.clone(),
            fetched_at: now_seconds(),
            licence_accepted: item.license.needs_notice() && accept_licence,
            reused: false,
        };
        if let Some(prior) = samples
            .iter()
            .find(|prior| prior.provider == item.provider && prior.id == item.id)
            && let Some(reused) = store.verify_reuse(prior, &receipt, &bytes)
        {
            check_store()?;
            return Ok(reused);
        }
        let suggested = self.file_name(item);
        let suggested_extension = extension(&suggested).unwrap();
        let compatible = match detected {
            "wav" => matches!(suggested_extension.as_str(), "wav" | "wave"),
            "aiff" => matches!(suggested_extension.as_str(), "aiff" | "aif"),
            "ogg" => matches!(suggested_extension.as_str(), "ogg" | "oga"),
            _ => suggested_extension == detected,
        };
        let base = stem(&suggested);
        let suffix = if compatible {
            &suggested_extension
        } else {
            detected
        };
        let mut file = format!("{base}.{suffix}");
        let mut version = 0u64;
        while dir.join(&file).symlink_metadata().is_ok()
            || sidecar_path(&dir, &file).symlink_metadata().is_ok()
        {
            if version == MAX_VERSION_ATTEMPTS {
                return Err(SampleError::refused(
                    "sample_versions_full",
                    "The sample folder has no free version name for this item.",
                ));
            }
            version += 1;
            file = format!("{base}-{}-{version}.{suffix}", &sha256[..12]);
        }
        let target = dir.join(&file);
        receipt.file = file;
        receipt.path = target.display().to_string();
        samples.retain(|row| row.id != receipt.id || row.provider != receipt.provider);
        samples.push(receipt.clone());
        samples.sort_by(|left, right| {
            left.id
                .cmp(&right.id)
                .then(left.provider.cmp(&right.provider))
        });
        let index = Index {
            schema: INDEX_SCHEMA.to_string(),
            samples,
        };
        let sidecar = Sidecar {
            schema: SIDECAR_SCHEMA.to_string(),
            sample: receipt.clone(),
        };
        let index_bytes = json_document(&index)?;
        if index_bytes.len() > MAX_INDEX_BYTES {
            return Err(index_too_large());
        }
        let sidecar_bytes = json_document(&sidecar)?;
        if sidecar_bytes.len() > MAX_SIDECAR_BYTES {
            return Err(SampleError::refused(
                "sample_receipt_too_large",
                "The sample receipt exceeds 64 KiB.",
            ));
        }
        check_store()?;
        let mut stage = StagedPull::new(&dir).map_err(store_io)?;
        stage.write("audio", &bytes).map_err(store_io)?;
        stage.write("sidecar", &sidecar_bytes).map_err(store_io)?;
        stage.write("index", &index_bytes).map_err(store_io)?;
        check_store()?;
        stage.publish(
            &target,
            &sidecar_path(&dir, &receipt.file),
            &store.index_path(),
        )?;
        Ok(receipt)
    }

    fn verify_reuse(
        &self,
        prior: &SampleReceipt,
        current: &SampleReceipt,
        downloaded: &[u8],
    ) -> Option<SampleReceipt> {
        // An index points to a candidate; the portable receipt and bytes must
        // independently match the fresh pull. Never use a stored absolute path.
        if !prior
            .file
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.'))
            || !extension(&prior.file)
                .is_some_and(|suffix| AUDIO_EXTENSIONS.contains(&suffix.as_str()))
        {
            return None;
        }
        let audio = self.dir.join(&prior.file);
        let mut expected = current.clone();
        expected.file = prior.file.clone();
        expected.path = audio.display().to_string();
        expected.fetched_at = prior.fetched_at;
        let mut indexed = prior.clone();
        indexed.path.clone_from(&expected.path);
        if indexed != expected {
            return None;
        }

        let sidecar_path = sample_sidecar_path(&audio);
        let sidecar =
            BoundedRegularFile::try_open_no_follow(&sidecar_path, MAX_SIDECAR_BYTES).ok()?;
        let sidecar_stamp = FileStamp::read(sidecar.handle()).ok()?;
        let (serialized, sidecar_file) = sidecar.read_with_handle().ok()?;
        let mut saved = decode_sidecar(&serialized)?;
        saved.path.clone_from(&expected.path);
        if saved != expected {
            return None;
        }

        let file = BoundedRegularFile::try_open_no_follow(&audio, downloaded.len()).ok()?;
        if file.metadata().len() != expected.bytes {
            return None;
        }
        let audio_stamp = FileStamp::read(file.handle()).ok()?;
        let mut input = file.handle();
        let mut buffer = [0; 32 * 1024];
        for chunk in downloaded.chunks(buffer.len()) {
            let observed = &mut buffer[..chunk.len()];
            input.read_exact(observed).ok()?;
            if observed != chunk {
                return None;
            }
        }
        if input.read(&mut buffer[..1]).ok()? != 0
            || !still_names_stamp(&audio, &audio_stamp)
            || !still_names_stamp(&sidecar_path, &sidecar_stamp)
            || FileStamp::read(file.handle()).ok()? != audio_stamp
            || FileStamp::read(&sidecar_file).ok()? != sidecar_stamp
        {
            return None;
        }
        expected.reused = true;
        Some(expected)
    }

    /// The preferred `<provider>-<slug>-<id hash>.<ext>` path for a new item.
    /// Only audio suffixes from a URL or name are used. Pull verifies the
    /// container and may correct the suffix or choose a versioned path to
    /// preserve an existing file. Callers must use the returned receipt path.
    pub fn file_name(&self, item: &SampleItem) -> String {
        let provider = slug(&item.provider);
        let name = slug(&item.name);
        let name = if name.is_empty() {
            "sample".to_string()
        } else {
            name
        };
        let mut hash = hex(&Sha256::digest(item.id.as_bytes()));
        hash.truncate(8);
        let audio_suffix = |value: &str| {
            extension(value).filter(|suffix| AUDIO_EXTENSIONS.contains(&suffix.as_str()))
        };
        let extension = audio_suffix(&item.download_url)
            .or_else(|| audio_suffix(&item.name))
            .unwrap_or_else(|| "bin".to_string());
        format!("{provider}-{name}-{hash}.{extension}")
    }

    /// Take the advisory lock on the store's lock file. The returned handle
    /// holds it; dropping the handle releases it.
    fn lock_index(&self) -> Result<fs::File, SampleError> {
        let path = self.dir.join(INDEX_LOCK_FILE);
        let open = || -> io::Result<fs::File> {
            let mut options = fs::OpenOptions::new();
            options.read(true).write(true);
            match options.clone().create_new(true).open(&path) {
                Ok(file) => Ok(file),
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
                    if !path.symlink_metadata()?.file_type().is_file() {
                        return Err(io::Error::other(
                            "the sample index lock is not a regular file",
                        ));
                    }
                    options.open(&path)
                }
                Err(error) => Err(error),
            }
        };
        let file = open().map_err(store_io)?;
        let identity = Handle::from_file(file.try_clone().map_err(store_io)?).map_err(store_io)?;
        if !file.metadata().map_err(store_io)?.is_file() || !still_names_file(&path, &identity) {
            return Err(store_io(io::Error::other("the sample index lock changed")));
        }
        file.lock().map_err(|error| {
            SampleError::failed(format!("failed to lock '{}': {error}", path.display()))
        })?;
        if !still_names_file(&path, &identity) {
            return Err(store_io(io::Error::other("the sample index lock changed")));
        }
        Ok(file)
    }
}

/// The declared size and checksum, checked in that order. Both are optional;
/// a source that offers neither still gets its sha256 recorded in the receipt.
fn verify_declared(
    item: &SampleItem,
    actual_bytes: u64,
    actual_sha256: &str,
) -> Result<(), SampleError> {
    if let Some(expected) = item.bytes
        && actual_bytes != expected
    {
        return Err(SampleError::refused(
            "size_mismatch",
            format!(
                "'{}' downloaded {actual_bytes} bytes but the source declares {expected}; nothing was written.",
                item.name
            ),
        ));
    }
    if let Some(expected) = &item.sha256
        && !expected.eq_ignore_ascii_case(actual_sha256)
    {
        return Err(SampleError::refused(
            "checksum_mismatch",
            format!(
                "'{}' failed sha256 verification (expected {expected}, got {actual_sha256}); nothing was written.",
                item.name
            ),
        ));
    }
    Ok(())
}

fn index_too_large() -> SampleError {
    SampleError::refused(
        "sample_index_too_large",
        "The sample receipt index exceeds 16 MiB.",
    )
}

fn store_io(error: io::Error) -> SampleError {
    SampleError::failed(format!("sample publication failed: {error}"))
}

fn json_document(value: &impl Serialize) -> Result<Vec<u8>, SampleError> {
    let mut bytes = serde_json::to_vec_pretty(value).map_err(|error| {
        SampleError::failed(format!("failed to serialize sample metadata: {error}"))
    })?;
    bytes.push(b'\n');
    Ok(bytes)
}

/// The portable receipt stored beside the sample audio.
pub fn sample_sidecar_path(audio: &Path) -> PathBuf {
    audio.with_extension("json")
}

/// Whether the file name has an extension used by managed sample audio.
pub fn is_sample_audio_path(path: &Path) -> bool {
    path.extension()
        .and_then(|suffix| suffix.to_str())
        .is_some_and(|suffix| {
            AUDIO_EXTENSIONS
                .iter()
                .any(|ext| suffix.eq_ignore_ascii_case(ext))
        })
}

fn sidecar_path(dir: &Path, file: &str) -> PathBuf {
    sample_sidecar_path(&dir.join(file))
}

fn decode_sidecar(bytes: &[u8]) -> Option<SampleReceipt> {
    if bytes.len() > MAX_SIDECAR_BYTES {
        return None;
    }
    let sidecar: Sidecar = serde_json::from_slice(bytes).ok()?;
    let sample = sidecar.sample;
    let file = Path::new(&sample.file);
    (sidecar.schema == SIDECAR_SCHEMA
        && file
            .file_name()
            .is_some_and(|name| name == file.as_os_str())
        && is_sample_audio_path(file)
        && sample.bytes > 0
        && sample.bytes <= MAX_SAMPLE_BYTES as u64
        && sample.sha256.len() == 64
        && sample.sha256.bytes().all(|b| b.is_ascii_hexdigit()))
    .then_some(sample)
}

/// A receipt qualifies for relocation only when it describes these audio bytes.
pub fn sidecar_matches_audio(bytes: &[u8], file: &Path, audio: &[u8]) -> bool {
    decode_sidecar(bytes).is_some_and(|sample| {
        describes_audio(&sample, file, audio.len() as u64)
            && sample
                .sha256
                .eq_ignore_ascii_case(&hex(&Sha256::digest(audio)))
    })
}

/// Preflight the bounded audio read. The checksum must still be verified after reading.
pub fn sidecar_describes_audio_size(bytes: &[u8], file: &Path, size: u64) -> bool {
    decode_sidecar(bytes).is_some_and(|sample| describes_audio(&sample, file, size))
}

fn describes_audio(sample: &SampleReceipt, file: &Path, size: u64) -> bool {
    sample.bytes == size
        && file
            .file_name()
            .is_some_and(|name| name == sample.file.as_str())
}

/// Staging is private to this pull. Hard links publish complete files while
/// refusing an occupied destination on every platform. The index rename is
/// the commit point; rollback removes only the two paths this pull created.
struct StagedPull {
    dir: PathBuf,
    directory: Handle,
    files: Vec<(&'static str, Handle)>,
}

fn directory_handle(path: &Path) -> io::Result<Handle> {
    if !fs::symlink_metadata(path)?.file_type().is_dir() {
        return Err(io::Error::other("the sample directory is not a directory"));
    }
    Handle::from_path(path)
}

impl StagedPull {
    fn new(parent: &Path) -> io::Result<Self> {
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        loop {
            let sequence = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            let nanos = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos();
            let dir = parent.join(format!(
                ".sample-{}-{nanos}-{sequence}.part",
                std::process::id()
            ));
            match fs::create_dir(&dir) {
                Ok(()) => {
                    return Ok(Self {
                        directory: directory_handle(&dir)?,
                        dir,
                        files: Vec::new(),
                    });
                }
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(error) => return Err(error),
            }
        }
    }

    fn write(&mut self, name: &'static str, bytes: &[u8]) -> io::Result<()> {
        self.check_directory()?;
        let mut file = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(self.dir.join(name))?;
        let identity = Handle::from_file(file.try_clone()?)?;
        self.files.push((name, identity));
        file.write_all(bytes)?;
        file.sync_all()
    }

    fn check_directory(&self) -> io::Result<()> {
        if directory_handle(&self.dir)? != self.directory {
            return Err(io::Error::other("the staged sample directory changed"));
        }
        Ok(())
    }

    fn rollback_file(&self, name: &str, path: &Path) {
        if self.check_directory().is_ok()
            && self
                .files
                .iter()
                .any(|(part, identity)| *part == name && still_names_file(path, identity))
        {
            let _ = fs::remove_file(path);
        }
    }

    fn publish(&self, audio: &Path, sidecar: &Path, index: &Path) -> Result<(), SampleError> {
        self.check_directory().map_err(store_io)?;
        if self
            .files
            .iter()
            .any(|(part, identity)| !still_names_file(&self.dir.join(part), identity))
        {
            return Err(store_io(io::Error::other("a staged sample file changed")));
        }
        fs::hard_link(self.dir.join("audio"), audio).map_err(|error| {
            SampleError::failed(format!(
                "failed to publish sample audio without replacing '{}': {error}",
                audio.display()
            ))
        })?;
        if let Err(error) = fs::hard_link(self.dir.join("sidecar"), sidecar) {
            self.rollback_file("audio", audio);
            return Err(SampleError::failed(format!(
                "failed to publish sample credit without replacing '{}': {error}",
                sidecar.display()
            )));
        }
        if let Err(error) = fs::rename(self.dir.join("index"), index) {
            self.rollback_file("sidecar", sidecar);
            self.rollback_file("audio", audio);
            return Err(store_io(error));
        }
        Ok(())
    }
}

impl Drop for StagedPull {
    fn drop(&mut self) {
        if self.check_directory().is_ok() {
            for (part, identity) in &self.files {
                let path = self.dir.join(part);
                if still_names_file(&path, identity) {
                    let _ = fs::remove_file(path);
                }
            }
            let _ = fs::remove_dir(&self.dir);
        }
    }
}

fn still_names_file(path: &Path, identity: &Handle) -> bool {
    path.symlink_metadata()
        .is_ok_and(|metadata| metadata.file_type().is_file())
        && Handle::from_path(path).is_ok_and(|current| current == *identity)
}

fn still_names_stamp(path: &Path, stamp: &FileStamp) -> bool {
    oc_audio::bounded_file::open_regular_no_follow(path)
        .and_then(|current| FileStamp::read(&current))
        .is_ok_and(|current| current == *stamp)
}

/// File stem without the audio extension, so the sidecar sorts beside the file.
fn stem(file: &str) -> &str {
    match file.rfind('.') {
        Some(dot) if dot > 0 => &file[..dot],
        _ => file,
    }
}

fn extension(url: &str) -> Option<String> {
    let path = url.split(['?', '#']).next().unwrap_or(url);
    let name = path.rsplit('/').next()?;
    let extension = name.rsplit_once('.')?.1.to_ascii_lowercase();
    if extension.is_empty()
        || extension.len() > 5
        || !extension
            .chars()
            .all(|character| character.is_ascii_alphanumeric())
    {
        return None;
    }
    Some(extension)
}

fn slug(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    let mut last_dash = true;
    for character in value.chars() {
        if character.is_ascii_alphanumeric() {
            out.push(character.to_ascii_lowercase());
            last_dash = false;
        } else if !last_dash {
            out.push('-');
            last_dash = true;
        }
    }
    while out.ends_with('-') {
        out.pop();
    }
    out.truncate(MAX_SLUG);
    while out.ends_with('-') {
        out.pop();
    }
    out
}

fn hex(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        out.push_str(&format!("{byte:02x}"));
    }
    out
}

fn now_seconds() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs())
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::provider::FetchResponse;
    use std::sync::Mutex;

    struct FixtureFetch {
        body: Vec<u8>,
        urls: Mutex<Vec<String>>,
    }

    impl SampleFetch for FixtureFetch {
        fn get(
            &self,
            url: &str,
            _max_bytes: usize,
        ) -> Result<FetchResponse, crate::provider::FetchError> {
            self.urls.lock().unwrap().push(url.to_string());
            Ok(FetchResponse {
                status: 200,
                body: self.body.clone(),
            })
        }
    }

    fn fetch(body: &[u8]) -> FixtureFetch {
        FixtureFetch {
            body: body.to_vec(),
            urls: Mutex::new(Vec::new()),
        }
    }

    /// Records the request headers, so a pull can be shown to carry the
    /// caller's `Authorization` header.
    struct HeaderFetch {
        body: Vec<u8>,
        headers: Mutex<Vec<(String, String)>>,
    }

    impl SampleFetch for HeaderFetch {
        fn get(
            &self,
            url: &str,
            max_bytes: usize,
        ) -> Result<FetchResponse, crate::provider::FetchError> {
            self.get_with(url, max_bytes, &[])
        }

        fn get_with(
            &self,
            _url: &str,
            _max_bytes: usize,
            headers: &[(&str, &str)],
        ) -> Result<FetchResponse, crate::provider::FetchError> {
            *self.headers.lock().unwrap() = headers
                .iter()
                .map(|(name, value)| (name.to_string(), value.to_string()))
                .collect();
            Ok(FetchResponse {
                status: 200,
                body: self.body.clone(),
            })
        }
    }

    struct TempDir {
        path: PathBuf,
    }

    impl TempDir {
        fn path(&self) -> &Path {
            &self.path
        }

        fn new(label: &str) -> Self {
            static COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
            let unique = COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            let path = std::env::temp_dir()
                .join(format!("oc-sample-{label}-{}-{unique}", std::process::id()));
            let _ = fs::remove_dir_all(&path);
            fs::create_dir_all(&path).unwrap();
            Self { path }
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.path);
        }
    }

    fn item(license: License) -> SampleItem {
        SampleItem {
            id: "commons:File:Snare drum unmuffled.ogg".into(),
            provider: "wikimedia-commons".into(),
            name: "Snare drum unmuffled".into(),
            kind: SampleKind::DrumOneShot,
            duration_seconds: Some(4.82),
            channels: Some(2),
            sample_rate: Some(44_100),
            license,
            attribution: "Fixture User — CC BY-SA 3.0 — https://example.org/file".into(),
            source_url: "https://commons.wikimedia.org/wiki/File:Snare_drum_unmuffled.ogg".into(),
            preview_url: None,
            download_url: "https://upload.wikimedia.org/wikipedia/commons/b/b2/Snare.ogg".into(),
            sha256: None,
            bytes: None,
            quality: Quality::Original,
            tags: vec!["Snare drums".into()],
        }
    }

    fn wave(samples: &[i16]) -> Vec<u8> {
        let mut bytes = Vec::new();
        let length = (samples.len() * 2) as u32;
        bytes.extend_from_slice(b"RIFF");
        bytes.extend_from_slice(&(36 + length).to_le_bytes());
        bytes.extend_from_slice(b"WAVEfmt ");
        bytes.extend_from_slice(&16u32.to_le_bytes());
        bytes.extend_from_slice(&1u16.to_le_bytes());
        bytes.extend_from_slice(&1u16.to_le_bytes());
        bytes.extend_from_slice(&44_100u32.to_le_bytes());
        bytes.extend_from_slice(&88_200u32.to_le_bytes());
        bytes.extend_from_slice(&2u16.to_le_bytes());
        bytes.extend_from_slice(&16u16.to_le_bytes());
        bytes.extend_from_slice(b"data");
        bytes.extend_from_slice(&length.to_le_bytes());
        for sample in samples {
            bytes.extend_from_slice(&sample.to_le_bytes());
        }
        bytes
    }

    #[cfg(unix)]
    #[test]
    fn sample_index_lock_refuses_nonregular_entries() {
        let folder = TempDir::new("index-lock");
        let store = SampleStore::new(folder.path());
        let target = folder.path().join("unrelated");
        let lock = folder.path().join(INDEX_LOCK_FILE);
        fs::write(&target, b"keep").unwrap();
        std::os::unix::fs::symlink(&target, &lock).unwrap();
        assert!(store.lock_index().is_err());
        assert_eq!(fs::read(&target).unwrap(), b"keep");
        fs::remove_file(&lock).unwrap();
        assert!(store.lock_index().is_ok());
        assert!(store.lock_index().is_ok());
    }

    #[cfg(unix)]
    #[test]
    fn a_refused_publication_keeps_an_unrelated_replacement_staging_directory() {
        let temp = TempDir::new("replace-staged-sample");
        let dir = temp.path().join("samples");
        let store = SampleStore::new(&dir);
        let replacement = std::cell::OnceCell::new();
        let result = store.pull_with_headers_checked(
            &item(License::public_domain()),
            &fetch(&wave(&[0, 1000, -1000])),
            false,
            &[],
            || {
                let stage = fs::read_dir(&dir)
                    .ok()
                    .into_iter()
                    .flatten()
                    .map(Result::unwrap)
                    .find(|entry| entry.file_name().to_string_lossy().ends_with(".part"));
                if let Some(stage) = stage {
                    let name = stage.file_name();
                    fs::rename(&dir, temp.path().join("original")).unwrap();
                    let stage = dir.join(name);
                    fs::create_dir_all(&stage).unwrap();
                    let sentinel = stage.join("unrelated");
                    fs::write(&sentinel, b"sentinel").unwrap();
                    replacement.set(sentinel).unwrap();
                    return Err(SampleError::refused(
                        "destination_changed",
                        "Folder replaced.",
                    ));
                }
                Ok(())
            },
        );
        assert_eq!(result.unwrap_err().code(), Some("destination_changed"));
        assert_eq!(
            fs::read(replacement.into_inner().unwrap()).unwrap(),
            b"sentinel"
        );
        assert!(!store.index_path().exists());
        assert!(!temp.path().join("original").join(INDEX_FILE).exists());
    }

    #[test]
    fn dropping_staged_media_leaves_unrelated_entries_in_the_same_directory() {
        let temp = TempDir::new("foreign-staged-entry");
        let mut stage = StagedPull::new(temp.path()).unwrap();
        stage.write("audio", &wave(&[0, 1])).unwrap();
        stage.write("sidecar", b"{}").unwrap();
        let detached = temp.path().join("detached");
        fs::rename(stage.dir.join("sidecar"), &detached).unwrap();
        let replacement = stage.dir.join("sidecar");
        fs::write(&replacement, b"replacement").unwrap();
        let sentinel = stage.dir.join("unrelated");
        fs::write(&sentinel, b"sentinel").unwrap();
        let audio = stage.dir.join("audio");

        drop(stage);

        assert!(!audio.exists());
        assert_eq!(fs::read(replacement).unwrap(), b"replacement");
        assert_eq!(fs::read(sentinel).unwrap(), b"sentinel");
    }

    #[test]
    fn a_pull_writes_the_audio_the_sidecar_and_the_receipt() {
        let temp = TempDir::new("pull");
        let store = SampleStore::new(temp.path().join("media/samples"));
        let bytes = wave(&[0, 1000, -1000]);
        let fetch = fetch(&bytes);
        let license = License::public_domain();
        let receipt = store.pull(&item(license), &fetch, false).unwrap();

        assert_eq!(receipt.bytes, bytes.len() as u64);
        assert_eq!(receipt.sha256, hex(&Sha256::digest(&bytes)));
        assert_eq!(
            receipt.file,
            "wikimedia-commons-snare-drum-unmuffled-72a91f6b.wav"
        );
        assert_eq!(receipt.kind, SampleKind::DrumOneShot);
        assert_eq!(receipt.license.id, "public-domain");
        assert_eq!(fs::read(&receipt.path).unwrap(), bytes);
        assert!(Path::new(&receipt.path).is_absolute(), "{}", receipt.path);

        let sidecar_path = store.dir().join(format!("{}.json", stem(&receipt.file)));
        let sidecar: serde_json::Value =
            serde_json::from_slice(&fs::read(&sidecar_path).unwrap()).unwrap();
        assert_eq!(sidecar["schema"], SIDECAR_SCHEMA);
        assert_eq!(sidecar["id"], "commons:File:Snare drum unmuffled.ogg");
        assert_eq!(sidecar["license"]["id"], "public-domain");
        assert!(
            sidecar["attribution"]
                .as_str()
                .unwrap()
                .contains("CC BY-SA")
        );

        let index: serde_json::Value =
            serde_json::from_slice(&fs::read(store.index_path()).unwrap()).unwrap();
        assert_eq!(index["schema"], INDEX_SCHEMA);
        assert_eq!(index["samples"][0]["sha256"], receipt.sha256);
        assert_eq!(store.receipts().unwrap().len(), 1);
        // The part file is gone; only the audio and the two documents remain.
        let names: Vec<String> = fs::read_dir(store.dir())
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().to_string())
            .collect();
        assert!(
            names.iter().all(|name| !name.ends_with(".part")),
            "{names:?}"
        );
        assert!(names.contains(&format!("{}.json", stem(&receipt.file))));
    }

    #[test]
    fn a_pull_forwards_the_authorization_header() {
        let temp = TempDir::new("auth-header");
        let store = SampleStore::new(temp.path().join("media/samples"));
        let bytes = wave(&[0, 1000, -1000]);
        let fetch = HeaderFetch {
            body: bytes.to_vec(),
            headers: Mutex::new(Vec::new()),
        };
        let receipt = store
            .pull_with_headers(
                &item(License::cc0()),
                &fetch,
                false,
                &[("Authorization", "Bearer fixture-token")],
            )
            .unwrap();

        assert_eq!(receipt.quality, Quality::Original);
        assert_eq!(receipt.bytes, bytes.len() as u64);
        assert_eq!(
            fetch.headers.lock().unwrap().as_slice(),
            &[(
                "Authorization".to_string(),
                "Bearer fixture-token".to_string()
            )]
        );
    }

    #[test]
    fn a_size_mismatch_is_refused_before_anything_is_written() {
        let temp = TempDir::new("size");
        let store = SampleStore::new(temp.path());
        let mut item = item(License::cc0());
        item.bytes = Some(999_999);
        let error = store.pull(&item, &fetch(b"short body"), false).unwrap_err();
        assert_eq!(error.code(), Some("size_mismatch"));
        assert!(error.to_string().contains("declares 999999"), "{error}");
        assert!(
            fs::read_dir(store.dir()).unwrap().next().is_none(),
            "the directory stays empty"
        );
        assert!(!store.index_path().exists());
    }

    #[test]
    fn a_checksum_mismatch_is_refused_before_anything_is_written() {
        let temp = TempDir::new("checksum");
        let store = SampleStore::new(temp.path());
        let mut item = item(License::cc0());
        item.bytes = Some(4);
        item.sha256 = Some("00".repeat(32));
        let error = store.pull(&item, &fetch(b"body"), false).unwrap_err();
        assert_eq!(error.code(), Some("checksum_mismatch"));
        assert!(error.to_string().contains("failed sha256"), "{error}");
        assert!(fs::read_dir(store.dir()).unwrap().next().is_none());
    }

    #[test]
    fn a_declared_checksum_that_matches_is_accepted() {
        let temp = TempDir::new("checksum-ok");
        let store = SampleStore::new(temp.path());
        let body = wave(&[0, 1000]);
        let mut item = item(License::cc0());
        item.bytes = Some(body.len() as u64);
        item.sha256 = Some(hex(&Sha256::digest(&body)));
        assert!(store.pull(&item, &fetch(&body), false).is_ok());
    }

    #[test]
    fn a_non_free_licence_asks_for_acceptance_and_writes_nothing() {
        let temp = TempDir::new("licence");
        let store = SampleStore::new(temp.path());
        let license = License::from_freesound("Attribution NonCommercial");
        let error = store
            .pull(&item(license), &fetch(b"body"), false)
            .unwrap_err();
        assert_eq!(error.code(), Some("licence_notice"));
        assert!(error.to_string().contains("non-commercial"), "{error}");
        assert!(
            error.to_string().contains("accept_licence: true"),
            "{error}"
        );
        assert!(
            fs::read_dir(temp.path()).unwrap().next().is_none(),
            "not even the store directory is created"
        );
    }

    #[test]
    fn accepting_the_notice_downloads_the_file_and_records_the_acceptance() {
        let temp = TempDir::new("licence-accepted");
        let store = SampleStore::new(temp.path());
        let license = License::from_freesound("Attribution NonCommercial");
        let receipt = store
            .pull(&item(license), &fetch(&wave(&[0, 1000])), true)
            .unwrap();
        assert!(receipt.licence_accepted);
        assert!(receipt.license.non_commercial);
        assert!(std::path::Path::new(&receipt.path).is_file());
        assert_eq!(receipt.license.name, "Attribution NonCommercial");
    }

    #[test]
    fn an_item_without_a_download_url_is_refused() {
        let temp = TempDir::new("no-url");
        let store = SampleStore::new(temp.path());
        let mut item = item(License::cc0());
        item.download_url = String::new();
        let error = store.pull(&item, &fetch(b"body"), false).unwrap_err();
        assert_eq!(error.code(), Some("no_download"));
    }

    #[test]
    fn a_second_pull_of_the_same_id_replaces_its_receipt() {
        let temp = TempDir::new("again");
        let store = SampleStore::new(temp.path());
        let item = item(License::cc0());
        let first = store.pull(&item, &fetch(&wave(&[0, 1])), false).unwrap();
        let original = fs::read(&first.path).unwrap();
        let second_body = wave(&[0, 2, 3]);
        store.pull(&item, &fetch(&second_body), false).unwrap();
        let receipts = store.receipts().unwrap();
        assert_eq!(receipts.len(), 1, "one id has one receipt");
        assert_eq!(receipts[0].bytes, second_body.len() as u64);
        assert_eq!(fs::read(&receipts[0].path).unwrap(), second_body);
        assert_eq!(fs::read(first.path).unwrap(), original);
    }

    #[test]
    fn concurrent_pulls_keep_every_receipt_and_audio_file() {
        const THREADS: usize = 8;
        let temp = TempDir::new("concurrent");
        let store = SampleStore::new(temp.path());
        let barrier = std::sync::Barrier::new(THREADS);
        std::thread::scope(|scope| {
            for index in 0..THREADS {
                let barrier = &barrier;
                let store = &store;
                scope.spawn(move || {
                    let mut item = item(License::cc0());
                    item.id = format!("fixture:{index}");
                    barrier.wait();
                    store
                        .pull(&item, &fetch(&wave(&[index as i16, 1])), false)
                        .unwrap();
                });
            }
        });
        let receipts = store.receipts().unwrap();
        assert_eq!(receipts.len(), THREADS);
        for receipt in receipts {
            assert_eq!(fs::read(&receipt.path).unwrap().len() as u64, receipt.bytes);
            assert!(sidecar_path(store.dir(), &receipt.file).is_file());
        }
    }

    #[test]
    fn identical_current_downloads_reuse_one_verified_pair_without_rewriting_it() {
        let temp = TempDir::new("reuse");
        let store = SampleStore::new(temp.path());
        let item = item(License::cc0());
        let fetch = fetch(&wave(&[0, 1]));
        let first = store.pull(&item, &fetch, false).unwrap();
        let sidecar = sidecar_path(store.dir(), &first.file);
        let index_before = fs::read(store.index_path()).unwrap();
        let sidecar_before = fs::read(&sidecar).unwrap();
        let again = store.pull(&item, &fetch, false).unwrap();
        assert_eq!(fetch.urls.lock().unwrap().len(), 2);
        assert!(!first.reused);
        assert!(again.reused);
        assert_eq!(again.path, first.path);
        assert_eq!(again.fetched_at, first.fetched_at);
        assert_eq!(serde_json::to_value(&again).unwrap()["reused"], true);
        assert_eq!(fs::read(store.index_path()).unwrap(), index_before);
        assert_eq!(fs::read(sidecar).unwrap(), sidecar_before);
        assert_eq!(store.receipts().unwrap(), vec![first]);
    }

    #[test]
    fn quality_license_credit_and_content_changes_create_new_versions() {
        let temp = TempDir::new("reuse-versions");
        let store = SampleStore::new(temp.path());
        let mut item = item(License::cc0());
        item.quality = Quality::PreviewMp3;
        let bytes = wave(&[0, 1]);
        let preview = store.pull(&item, &fetch(&bytes), false).unwrap();

        item.quality = Quality::Original;
        let original = store.pull(&item, &fetch(&bytes), false).unwrap();
        assert!(!original.reused);
        assert_ne!(original.path, preview.path);
        item.license = License::unknown("Fixture terms");
        assert_eq!(
            store.pull(&item, &fetch(&bytes), false).unwrap_err().code(),
            Some("licence_notice")
        );
        let licensed = store.pull(&item, &fetch(&bytes), true).unwrap();
        assert!(!licensed.reused);
        assert_ne!(licensed.path, original.path);
        assert!(licensed.licence_accepted);
        assert_eq!(
            store.pull(&item, &fetch(&bytes), false).unwrap_err().code(),
            Some("licence_notice")
        );

        item.attribution = "Updated fixture credit".into();
        let credited = store.pull(&item, &fetch(&bytes), true).unwrap();
        assert!(!credited.reused);
        assert_ne!(credited.path, licensed.path);
        let changed = store.pull(&item, &fetch(&wave(&[1, 1])), true).unwrap();
        assert!(!changed.reused);
        assert_ne!(changed.path, credited.path);
        for receipt in [preview, original, licensed, credited] {
            assert_eq!(fs::read(&receipt.path).unwrap(), bytes);
            assert!(sidecar_path(store.dir(), &receipt.file).is_file());
        }
    }

    #[cfg(unix)]
    #[test]
    fn reuse_refuses_symlinks_forged_metadata_and_damaged_audio_without_overwriting_them() {
        for problem in [
            "audio alias",
            "sidecar alias",
            "credit",
            "damaged audio",
            "path",
        ] {
            let temp = TempDir::new("reuse-untrusted");
            let store = SampleStore::new(temp.path());
            let item = item(License::cc0());
            let fetch = fetch(&wave(&[0, 1]));
            let first = store.pull(&item, &fetch, false).unwrap();
            let original = Path::new(&first.path);
            let sidecar = sidecar_path(store.dir(), &first.file);
            match problem {
                "audio alias" | "sidecar alias" => {
                    let public = if problem == "audio alias" {
                        original
                    } else {
                        &sidecar
                    };
                    let other = temp.path().join("other");
                    fs::rename(public, &other).unwrap();
                    std::os::unix::fs::symlink(other, public).unwrap();
                }
                "credit" => {
                    let mut invalid = first.clone();
                    invalid.attribution = "Different credit".into();
                    fs::write(
                        &sidecar,
                        json_document(&Sidecar {
                            schema: SIDECAR_SCHEMA.into(),
                            sample: invalid,
                        })
                        .unwrap(),
                    )
                    .unwrap();
                }
                "damaged audio" => fs::write(original, wave(&[0, 2])).unwrap(),
                "path" => {
                    let mut invalid = first.clone();
                    invalid.file = "../foreign.wav".into();
                    fs::write(
                        store.index_path(),
                        json_document(&Index {
                            schema: INDEX_SCHEMA.into(),
                            samples: vec![invalid],
                        })
                        .unwrap(),
                    )
                    .unwrap();
                }
                _ => unreachable!(),
            }
            let audio_before = fs::read(original).unwrap();
            let sidecar_before = fs::read(&sidecar).unwrap();
            let again = store.pull(&item, &fetch, false).unwrap();
            assert!(!again.reused, "{problem}");
            assert_ne!(again.path, first.path, "{problem}");
            assert_eq!(fs::read(original).unwrap(), audio_before);
            assert_eq!(fs::read(&sidecar).unwrap(), sidecar_before);
        }
    }

    #[test]
    fn concurrent_identical_pulls_publish_one_pair() {
        let folder = TempDir::new("reuse-concurrent");
        let store = SampleStore::new(folder.path());
        let item = item(License::cc0());
        let fetch = fetch(&wave(&[0, 1]));
        let ready = std::sync::Barrier::new(2);
        let pull = || {
            ready.wait();
            store.pull(&item, &fetch, false).unwrap()
        };
        let (first, second) = std::thread::scope(|scope| {
            let first = scope.spawn(pull);
            let second = pull();
            (first.join().unwrap(), second)
        });
        assert_ne!(first.reused, second.reused);
        assert_eq!(first.path, second.path);
        assert_eq!(store.receipts().unwrap().len(), 1);
        assert_eq!(fs::read_dir(folder.path()).unwrap().count(), 4);
    }

    #[test]
    fn history_recovers_verified_versions_without_changing_the_index() {
        let temp = TempDir::new("history");
        let store = SampleStore::new(temp.path());
        let sample = item(License::cc0());
        let first = store.pull(&sample, &fetch(&wave(&[0, 2])), false).unwrap();
        let mut second = store.pull(&sample, &fetch(&wave(&[1, 2])), false).unwrap();
        assert_ne!(first.file, second.file);
        assert_eq!(store.receipts().unwrap(), vec![second.clone()]);

        fs::write(store.index_path(), b"invalid index").unwrap();
        let page = store.history_page(0, 1, |_| true, || Ok(())).unwrap();
        assert_eq!(page.receipts.len(), 1);
        let remainder = store
            .history_page(page.next_offset.unwrap(), 1, |_| true, || Ok(()))
            .unwrap();
        assert_eq!(remainder.receipts.len(), 1);
        assert_ne!(page.receipts[0].file, remainder.receipts[0].file);
        assert_eq!(fs::read(store.index_path()).unwrap(), b"invalid index");

        fs::remove_file(&first.path).unwrap();
        let second_sidecar = sidecar_path(store.dir(), &second.file);
        second.path = "../foreign.wav".into();
        let portable = json_document(&Sidecar {
            schema: SIDECAR_SCHEMA.into(),
            sample: second.clone(),
        })
        .unwrap();
        fs::write(&second_sidecar, &portable).unwrap();
        let page = store.history_page(0, 8, |_| true, || Ok(())).unwrap();
        assert_eq!(page.receipts.len(), 1);
        assert_eq!(
            page.receipts[0].path,
            store.dir().join(&second.file).display().to_string()
        );

        second.file = "../foreign.wav".into();
        let invalid = json_document(&Sidecar {
            schema: SIDECAR_SCHEMA.into(),
            sample: second,
        })
        .unwrap();
        fs::write(second_sidecar, invalid).unwrap();
        assert!(
            store
                .history_page(0, 8, |_| true, || Ok(()))
                .unwrap()
                .receipts
                .is_empty()
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_sample_index_never_follows_a_symlink() {
        let temp = TempDir::new("index-alias");
        let store = SampleStore::new(temp.path().join("project"));
        fs::create_dir(store.dir()).unwrap();
        let external = temp.path().join("external.json");
        fs::write(&external, b"secret").unwrap();
        std::os::unix::fs::symlink(&external, store.index_path()).unwrap();
        assert!(store.receipts().is_err());
        assert_eq!(fs::read(external).unwrap(), b"secret");
    }

    #[test]
    fn equal_ids_from_different_providers_keep_both_credits() {
        let temp = TempDir::new("provider-id");
        let store = SampleStore::new(temp.path());
        let mut source = item(License::cc0());
        let fetch = fetch(&wave(&[0, 1]));
        let first = store.pull(&source, &fetch, false).unwrap();
        source.provider = "openverse".into();
        let second = store.pull(&source, &fetch, false).unwrap();
        let receipts = store.receipts().unwrap();
        assert_eq!(receipts.len(), 2);
        assert!(receipts.contains(&first));
        assert!(receipts.contains(&second));
    }

    #[test]
    fn an_oversized_index_is_refused_without_republishing_it() {
        let temp = TempDir::new("oversized-index");
        let store = SampleStore::new(temp.path());
        let original_size = MAX_INDEX_BYTES as u64 + 1;
        fs::File::create(store.index_path())
            .unwrap()
            .set_len(original_size)
            .unwrap();
        let error = store
            .pull(&item(License::cc0()), &fetch(&wave(&[0, 1])), false)
            .unwrap_err();
        assert_eq!(error.code(), Some("sample_index_too_large"));
        assert_eq!(
            fs::metadata(store.index_path()).unwrap().len(),
            original_size
        );
        assert!(
            !store
                .dir()
                .join(store.file_name(&item(License::cc0())))
                .exists()
        );
    }

    #[test]
    fn a_missing_index_is_an_empty_store() {
        let temp = TempDir::new("empty");
        let store = SampleStore::new(temp.path());
        assert!(store.receipts().unwrap().is_empty());
    }

    #[test]
    fn a_corrupt_index_is_reported_not_replaced() {
        let temp = TempDir::new("corrupt");
        let store = SampleStore::new(temp.path());
        fs::write(store.index_path(), b"{ not json").unwrap();
        let error = store
            .pull(&item(License::cc0()), &fetch(&wave(&[0, 1])), false)
            .unwrap_err();
        assert!(
            error.to_string().contains("invalid sample index"),
            "{error}"
        );
        assert_eq!(fs::read(store.index_path()).unwrap(), b"{ not json");
    }

    #[test]
    fn content_selects_an_audio_suffix_for_json_query_and_extensionless_urls() {
        for (index, url) in [
            "https://example.org/download.json",
            "https://example.org/download.JSON",
            "https://example.org/download.json?format=.mp3#file.wav",
            "https://example.org/download",
            "https://example.org/download.WAV?token=fixture",
            "https://example.org/download.wav",
        ]
        .iter()
        .enumerate()
        {
            let temp = TempDir::new(&format!("format-{index}"));
            let store = SampleStore::new(temp.path());
            let mut item = item(License::cc0());
            item.download_url = (*url).into();
            let body = wave(&[0, 2, -2]);
            let receipt = store.pull(&item, &fetch(&body), false).unwrap();
            assert!(receipt.file.ends_with(".wav"), "{}", receipt.file);
            assert_eq!(fs::read(&receipt.path).unwrap(), body);
            let sidecar = sidecar_path(store.dir(), &receipt.file);
            assert_ne!(Path::new(&receipt.path), sidecar);
            let saved: Sidecar = serde_json::from_slice(&fs::read(sidecar).unwrap()).unwrap();
            assert_eq!(saved.sample, receipt);
            assert_eq!(store.receipts().unwrap(), vec![receipt]);
        }
    }

    #[test]
    fn audio_suffix_aliases_keep_the_documented_pair_paths() {
        let temp = TempDir::new("wave-alias");
        let store = SampleStore::new(temp.path());
        let mut item = item(License::cc0());
        item.name = "voice.wave".into();
        item.download_url = "https://example.org/metadata.JSON?download=true".into();
        let expected = store.file_name(&item);
        assert!(expected.ends_with(".wave"));
        let receipt = store.pull(&item, &fetch(&wave(&[0, 1])), false).unwrap();
        assert_eq!(receipt.file, expected);
        assert!(sidecar_path(store.dir(), &receipt.file).is_file());
    }

    #[test]
    fn recognized_compressed_containers_keep_audio_and_credit_separate() {
        // These container headers exercise identification, not codec decoding.
        let mut ogg = vec![0u8; 27];
        ogg[..4].copy_from_slice(b"OggS");
        ogg[26] = 1;
        ogg.push(19);
        ogg.extend_from_slice(b"OpusHead\x01\x01\0\0\x80\xbb\0\0\0\0\0");
        let mut flac = b"fLaC\x80\0\0\x22".to_vec();
        flac.extend_from_slice(&[0; 34]);
        flac.extend_from_slice(&[0xff, 0xf8, 0]);
        let mp3 = [0xff, 0xfb, 0x90, 0, 0, 0].to_vec();
        let m4a = b"\0\0\0\x10ftypM4A \0\0\0\0".to_vec();
        for (suffix, bytes) in [("ogg", ogg), ("flac", flac), ("mp3", mp3), ("m4a", m4a)] {
            let temp = TempDir::new(suffix);
            let store = SampleStore::new(temp.path());
            let mut item = item(License::cc0());
            item.download_url = format!("https://example.org/sample.{suffix}");
            let receipt = store.pull(&item, &fetch(&bytes), false).unwrap();
            assert!(receipt.file.ends_with(&format!(".{suffix}")));
            assert_eq!(fs::read(&receipt.path).unwrap(), bytes);
            assert!(sidecar_path(store.dir(), &receipt.file).is_file());
        }
    }

    #[test]
    fn malformed_media_and_error_pages_leave_an_existing_store_untouched() {
        let temp = TempDir::new("bad-media");
        let store = SampleStore::new(temp.path());
        let original = store
            .pull(&item(License::cc0()), &fetch(&wave(&[0, 1])), false)
            .unwrap();
        let before: Vec<_> = fs::read_dir(store.dir())
            .unwrap()
            .map(|entry| {
                let path = entry.unwrap().path();
                (path.clone(), fs::read(path).unwrap())
            })
            .collect();
        let mut truncated = wave(&[0, 1]);
        truncated.pop();
        let mut item = item(License::cc0());
        item.download_url = "https://example.org/download.json".into();
        for bytes in [
            b"".as_slice(),
            b"{\"error\":\"access denied\"}",
            b"<html>not an audio file</html>",
            b"RIFF original audio body",
            b"OggS fake audio body",
            b"ID3",
            truncated.as_slice(),
        ] {
            let error = store.pull(&item, &fetch(bytes), false).unwrap_err();
            assert_eq!(error.code(), Some("invalid_audio"), "{error}");
            for (path, bytes) in &before {
                assert_eq!(&fs::read(path).unwrap(), bytes);
            }
            assert_eq!(fs::read_dir(store.dir()).unwrap().count(), before.len());
        }
        assert_eq!(store.receipts().unwrap(), vec![original]);
    }

    #[test]
    fn preexisting_media_sidecar_and_partial_paths_are_preserved() {
        let temp = TempDir::new("occupied");
        let store = SampleStore::new(temp.path());
        let mut item = item(License::cc0());
        item.download_url = "https://example.org/audio.wav".into();
        let file = store.file_name(&item);
        let audio = store.dir().join(&file);
        let sidecar = sidecar_path(store.dir(), &file);
        let stale_part = store.dir().join(format!(".{file}.part"));
        fs::write(&audio, b"existing project media").unwrap();
        fs::write(&sidecar, b"existing project credit").unwrap();
        fs::write(&stale_part, b"another pull owns this").unwrap();
        let body = wave(&[0, 3]);
        let receipt = store.pull(&item, &fetch(&body), false).unwrap();
        assert_ne!(receipt.file, file);
        assert_eq!(fs::read(&audio).unwrap(), b"existing project media");
        assert_eq!(fs::read(&sidecar).unwrap(), b"existing project credit");
        assert_eq!(fs::read(&stale_part).unwrap(), b"another pull owns this");
        assert_eq!(fs::read(&receipt.path).unwrap(), body);
        assert!(sidecar_path(store.dir(), &receipt.file).is_file());
    }

    #[test]
    fn an_occupied_sidecar_alone_chooses_a_new_pair() {
        let temp = TempDir::new("occupied-sidecar");
        let store = SampleStore::new(temp.path());
        let mut item = item(License::cc0());
        item.download_url = "https://example.org/audio.wav".into();
        let file = store.file_name(&item);
        let sidecar = sidecar_path(store.dir(), &file);
        fs::create_dir(&sidecar).unwrap();
        let receipt = store.pull(&item, &fetch(&wave(&[0, 1])), false).unwrap();
        assert_ne!(receipt.file, file);
        assert!(sidecar.is_dir());
        assert!(!store.dir().join(file).exists());
    }

    #[test]
    fn a_failed_repull_keeps_the_previous_download_and_receipt_sidecar() {
        let temp = TempDir::new("failed-repull");
        let store = SampleStore::new(temp.path());
        let item = item(License::cc0());
        let first = store.pull(&item, &fetch(&wave(&[0, 1])), false).unwrap();
        let audio = fs::read(&first.path).unwrap();
        let sidecar_path = sidecar_path(store.dir(), &first.file);
        let sidecar = fs::read(&sidecar_path).unwrap();
        fs::write(store.index_path(), b"corrupt index").unwrap();
        let error = store
            .pull(&item, &fetch(&wave(&[0, 9])), false)
            .unwrap_err();
        assert!(error.to_string().contains("invalid sample index"));
        assert_eq!(fs::read(&first.path).unwrap(), audio);
        assert_eq!(fs::read(sidecar_path).unwrap(), sidecar);
        assert_eq!(fs::read(store.index_path()).unwrap(), b"corrupt index");
    }

    #[test]
    fn staged_publication_cleans_new_files_when_index_commit_fails() {
        let temp = TempDir::new("publish-failure");
        let index = temp.path().join("index.json");
        fs::create_dir(&index).unwrap();
        let audio = temp.path().join("new.wav");
        let sidecar = temp.path().join("new.json");
        let existing = temp.path().join("existing.wav");
        fs::write(&existing, b"previous audio").unwrap();
        {
            let mut stage = StagedPull::new(temp.path()).unwrap();
            stage.write("audio", &wave(&[0, 1])).unwrap();
            stage.write("sidecar", b"{}").unwrap();
            stage.write("index", b"{}").unwrap();
            assert!(stage.publish(&audio, &sidecar, &index).is_err());
        }
        assert!(!audio.exists());
        assert!(!sidecar.exists());
        assert!(index.is_dir());
        assert_eq!(fs::read(existing).unwrap(), b"previous audio");
        assert_eq!(fs::read_dir(temp.path()).unwrap().count(), 2);
    }

    #[test]
    fn staged_publication_does_not_replace_a_racing_sidecar() {
        let temp = TempDir::new("publish-collision");
        let audio = temp.path().join("new.wav");
        let sidecar = temp.path().join("new.json");
        let index = temp.path().join("index.json");
        fs::write(&sidecar, b"prior credit").unwrap();
        fs::write(&index, b"prior index").unwrap();
        {
            let mut stage = StagedPull::new(temp.path()).unwrap();
            stage.write("audio", &wave(&[0, 1])).unwrap();
            stage.write("sidecar", b"{}").unwrap();
            stage.write("index", b"{}").unwrap();
            assert!(stage.publish(&audio, &sidecar, &index).is_err());
        }
        assert!(!audio.exists());
        assert_eq!(fs::read(&sidecar).unwrap(), b"prior credit");
        assert_eq!(fs::read(&index).unwrap(), b"prior index");
    }

    #[test]
    fn a_file_name_is_stable_readable_and_bounded() {
        let store = SampleStore::new("unused");
        let mut item = item(License::cc0());
        assert_eq!(
            store.file_name(&item),
            "wikimedia-commons-snare-drum-unmuffled-72a91f6b.ogg"
        );
        // A second call cannot produce a different name for the same id.
        assert_eq!(store.file_name(&item), store.file_name(&item));

        item.name = "Snare / Drum: 01 !!".into();
        item.id = "commons:other".into();
        let name = store.file_name(&item);
        assert!(
            name.starts_with("wikimedia-commons-snare-drum-01-"),
            "{name}"
        );
        assert!(!name.contains('/') && !name.contains(':'), "{name}");

        item.name = "x".repeat(200);
        assert!(store.file_name(&item).len() <= 100);

        item.download_url = "https://example.org/file".into();
        assert!(store.file_name(&item).ends_with(".bin"));
    }

    #[test]
    fn an_extension_comes_from_the_url_path_only() {
        assert_eq!(extension("https://a/b/c.OGG?x=1").as_deref(), Some("ogg"));
        assert_eq!(extension("https://a/b/c").as_deref(), None);
        assert_eq!(extension("https://a/b/c.toolongext").as_deref(), None);
    }

    #[test]
    fn a_name_supplies_the_extension_when_the_url_has_none() {
        let store = SampleStore::new("unused");
        let mut item = item(License::cc0());
        item.id = "freesound:14854".into();
        item.provider = "freesound".into();
        item.name = "snare_01.wav".into();
        item.download_url = "https://freesound.org/apiv2/sounds/14854/download/".into();
        let name = store.file_name(&item);
        assert!(name.ends_with(".wav"), "{name}");

        // A name that is not an audio file keeps the neutral fallback.
        item.name = "take.01".into();
        assert!(store.file_name(&item).ends_with(".bin"));
    }
}
