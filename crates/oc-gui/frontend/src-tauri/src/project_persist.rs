//! Durable writes of the open project to its own file.
//!
//! The recovery store stays the crash net, on its own schedule. A project that
//! has a path also has a file, and an edit the agent applied belongs there
//! before the process leaves, so every write below publishes the same document
//! the save path publishes: a temporary file, then a rename. The content a
//! write replaces stays in one `<project>.bak` beside it.
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};

use oc_dsl::ast::Project;
use tauri::Manager;

use crate::state::{AppState, AppStateInner};

/// Extension of the single backup kept beside a project.
pub const BACKUP_SUFFIX: &str = "bak";

/// Why a write is refused. The operator log names the reason.
const NO_PATH: &str = "the project has no file path yet";

/// Serialises publications, so two writers cannot interleave their backup and
/// rename steps.
///
/// Locked publications enter under the document guard. Off-lock workers
/// release it before entering here and release this lock before settlement.
/// Nothing acquires the document lock while holding this one.
static PUBLISH_LOCK: Mutex<()> = Mutex::new(());

/// `<project>.bak`, the content the last durable write replaced.
pub fn backup_path(path: &Path) -> PathBuf {
    let mut name = path.as_os_str().to_owned();
    name.push(format!(".{BACKUP_SUFFIX}"));
    PathBuf::from(name)
}

const BUSY: &str = "The project file is being published. Try again.";
const SUPERSEDED: &str = "The project changed before the file could be published.";

/// A worker owns project_flush through settlement. The document owns
/// this one revocable permission to change durable names.
#[derive(Default)]
pub(crate) struct PendingFlush(Option<Permit>);
type Permit = Arc<Mutex<bool>>;

impl PendingFlush {
    /// Never wait for a worker under the document lock. Conversely a worker
    /// may wait for an explicit save to succeed or fail, so write must never
    /// acquire PUBLISH_LOCK or project_flush.
    pub(crate) fn supersede(
        &mut self,
        write: impl FnOnce() -> Result<(), String>,
    ) -> Result<(), String> {
        let Some(permit) = &self.0 else {
            return write();
        };
        {
            let mut live = permit.try_lock().map_err(|_| BUSY)?;
            write()?;
            *live = false;
        }
        self.0 = None;
        Ok(())
    }

    pub(crate) fn retire(&mut self) -> Result<(), String> {
        self.supersede(|| Ok(()))
    }
}

#[cfg(test)]
thread_local! {
    static BEFORE_ROTATE: std::cell::Cell<Option<Box<dyn FnOnce()>>> = const { std::cell::Cell::new(None) };
    pub(crate) static BEFORE_WAIT: std::cell::Cell<Option<Box<dyn FnOnce()>>> = const { std::cell::Cell::new(None) };
}

/// Only callers without the document lock can block here.
fn wait_for<T>(lock: &Mutex<T>) -> MutexGuard<'_, T> {
    #[cfg(test)]
    if matches!(lock.try_lock(), Err(std::sync::TryLockError::WouldBlock))
        && let Some(signal) = BEFORE_WAIT.take()
    {
        signal();
    }
    lock.lock().unwrap_or_else(|error| error.into_inner())
}

/// The final guard covers both the backup and the project, including
/// rollback. Reads, staging and sync run without it.
fn admit(permit: Option<&Permit>) -> Result<Option<MutexGuard<'_, bool>>, String> {
    let Some(permit) = permit else {
        return Ok(None);
    };
    let live = wait_for(permit);
    if !*live {
        return Err(SUPERSEDED.into());
    }
    Ok(Some(live))
}

use crate::project_ownership::{FileExpectation, FileFingerprint, read_project_file};

/// What one publication did.
enum Published {
    /// The file already held these bytes; nothing was written.
    Current(FileFingerprint),
    /// Bytes written to the project file.
    Bytes(usize, FileFingerprint),
}

/// A missing header is a source change, with its corresponding typed document
/// and reader prepared together before the file can be published.
pub(crate) struct PreparedHeader {
    pub(crate) source: oc_dsl::authored::Shared<String>,
    pub(crate) version: &'static str,
    pub(crate) clip: Option<crate::state::clip_document::ClipDocument>,
    pub(crate) score_map: Option<oc_dsl::source_map::SourceMap>,
}

impl PreparedHeader {
    pub(crate) fn new(
        source: &str,
        written: Option<&str>,
        clip: Option<&oc_dsl::authored::Project>,
    ) -> Result<Option<Self>, String> {
        let stamped =
            oc_dsl::version::source_for_save(source, written).map_err(|error| error.to_string())?;
        let std::borrow::Cow::Owned(stamped) = stamped else {
            return Ok(None);
        };
        Self::from_stamped(stamped, written, clip).map(Some)
    }

    pub(crate) fn from_stamped(
        stamped: String,
        written: Option<&str>,
        clip: Option<&oc_dsl::authored::Project>,
    ) -> Result<Self, String> {
        let version = oc_dsl::version::resolve(written)
            .map_err(|error| error.to_string())?
            .number();
        let (source, clip, score_map) = if let Some(clip) = clip {
            let candidate = crate::state::clip_document::Candidate::with_saved_header(
                clip.clone(),
                stamped,
                version,
            )?;
            (candidate.source, Some(candidate.document), None)
        } else {
            let parsed = oc_dsl::parser::parse_document(&stamped, Default::default())
                .map_err(|error| error.to_string())?;
            (stamped.into(), None, Some(parsed.source_map().clone()))
        };
        Ok(Self {
            source,
            version,
            clip,
            score_map,
        })
    }

    /// Install only the source and its version spelling. The project was
    /// already evaluated under these rules, so the audio graph stays current.
    pub(crate) fn install(self, inner: &mut AppStateInner) {
        inner.dsl_source = self.source;
        inner.project.ocp_version = Some(self.version.to_owned());
        if let Some(touch) = inner.mixer_touch.as_mut() {
            touch.old_project.ocp_version = inner.project.ocp_version.clone();
        }
        if let Some(mut doc) = self.clip {
            doc.project.revision = inner.revision;
            inner.authored = Some(doc);
        }
        inner.content_epoch = inner.content_epoch.wrapping_add(1);
        crate::commands::shared::ScoreAutomationSource::bind_map(inner, self.score_map);
    }
}

/// The document one publication writes, captured under the document lock.
struct Publication {
    project: Project,
    source: oc_dsl::authored::Shared<String>,
    unstamped_clip: Option<oc_dsl::authored::Project>,
    path: PathBuf,
    base: Option<FileFingerprint>,
    origin: Option<crate::project_ownership::ProjectOrigin>,
}

/// What a publication left on disk, for the caller that records the marker.
struct PublishResult {
    bytes: Option<usize>,
    path: PathBuf,
    sha256: Option<String>,
    fingerprint: FileFingerprint,
    header: Option<PreparedHeader>,
}

/// Publish the open document to its project file after an agent mutation.
///
/// Returns the byte count written. A clean document, a discarded one, an open
/// edit preview and an open transaction write nothing: the first has nothing to
/// publish, the second is a document the operator chose to drop, and the other
/// two hold a document the save path refuses. A refusal or a failed write is an
/// error, so the caller can tell the file is stale.
pub fn flush(inner: &mut AppStateInner) -> Result<Option<usize>, String> {
    flush_checked(inner, None)
}

pub(crate) fn flush_checked(
    inner: &mut AppStateInner,
    expected: Option<&str>,
) -> Result<Option<usize>, String> {
    let publication = snapshot_for_publish(inner)?;
    let Some(published) = publish_captured(publication, expected, None)? else {
        return Ok(None);
    };
    if let Some(header) = published.header {
        header.install(inner);
    }
    inner.project_file = Some(published.fingerprint);
    inner.record_written(&published.path, published.sha256.clone());
    if inner.authored.is_some() {
        inner.saved_clip.record(
            published.sha256.map(|hash| (published.path, hash)),
            inner.authored.as_ref().and_then(|doc| doc.source_key()),
        );
    }
    Ok(published.bytes)
}

#[cfg(test)]
pub fn flush_state(state: &AppState) -> Result<Option<usize>, String> {
    flush_ordinary(state, state.lock_inner())
}

/// Publish the exact revision a tool committed. Check and capture under
/// one document guard, even for a score written off-lock.
pub(crate) fn flush_receipt(
    state: &AppState,
    receipt: &serde_json::Value,
) -> Result<Option<usize>, String> {
    if receipt["publish"] == false || receipt["provisional"] == true {
        return Ok(None);
    }
    let mut inner = state.lock_inner();
    // Score project edits and plugin state changes can return a snapshot
    // alongside other data. Every reported revision must own the live file.
    if receipt
        .get("revision")
        .is_some_and(|revision| revision.as_u64() != Some(inner.revision))
        || receipt
            .get("snapshot")
            .is_some_and(|snapshot| snapshot["revision"].as_u64() != Some(inner.revision))
    {
        return Err("The project changed before the tool could save it.".into());
    }
    if inner.authored.is_some() {
        if !receipt["revision"].is_u64() {
            return Ok(None);
        }
        inner.sync_history();
        return flush(&mut inner);
    }
    flush_ordinary(state, inner)
}

fn flush_ordinary(
    state: &AppState,
    inner: MutexGuard<'_, AppStateInner>,
) -> Result<Option<usize>, String> {
    let writer = state.project_flush.try_lock().map_err(|_| BUSY)?;
    flush_worker(state, inner, &writer, None, None)
}

/// Standalone terminal publication uses the same file expectation and worker
/// as other saves. Its caller checks the terminal commit before capture.
pub(crate) fn flush_terminal(
    state: &AppState,
    inner: MutexGuard<'_, AppStateInner>,
    expected: &str,
) -> Result<Option<usize>, String> {
    let writer = state.project_flush.try_lock().map_err(|_| BUSY)?;
    flush_worker(state, inner, &writer, None, Some(expected))
}

fn flush_worker(
    state: &AppState,
    mut inner: MutexGuard<'_, AppStateInner>,
    _writer: &MutexGuard<'_, ()>,
    exit: Option<ExitTarget>,
    expected: Option<&str>,
) -> Result<Option<usize>, String> {
    let Some(publication) = snapshot_for_publish(&inner)? else {
        return Ok(None);
    };
    let permit = Arc::new(Mutex::new(true));
    inner.pending_flush.0 = Some(permit.clone());
    let mut key = inner.authored.as_ref().and_then(|doc| doc.source_key());
    let base = crate::commands::DocumentBase::capture(&inner);
    inner.saved_clip.start_write();
    drop(inner);

    let result = publish_captured(Some(publication), expected, Some(&permit));
    // Both disk guards are gone. No other worker can claim our slot until
    // settlement, but Save, discard or replacement could have revoked it.
    let mut inner = state.lock_inner();
    if inner.pending_flush.0.take().is_none() {
        inner.saved_clip.finish_write(None);
        if exit.is_some_and(|target| !target.matches(&inner) || !inner.dirty) {
            return Ok(None);
        }
        return Err(SUPERSEDED.into());
    }
    let file = match result {
        Ok(Some(published)) => published,
        other => {
            inner.saved_clip.finish_write(None);
            return other.map(|_| None);
        }
    };
    if let Some(header) = file.header {
        key = header.clip.as_ref().and_then(|doc| doc.source_key());
        if base == crate::commands::DocumentBase::capture(&inner) {
            header.install(&mut inner);
        }
    }
    inner.project_file = Some(file.fingerprint);
    inner.record_written(&file.path, file.sha256.clone());
    let saved = file
        .sha256
        .filter(|_| inner.authored.is_some())
        .map(|hash| (file.path, hash));
    inner.saved_clip.finish_snapshot(saved, key);
    Ok(file.bytes)
}

/// Decide whether the document may be published and capture what the write
/// needs. Runs under the document lock and does no filesystem work.
fn snapshot_for_publish(inner: &AppStateInner) -> Result<Option<Publication>, String> {
    if !inner.dirty || inner.discard_pending || inner.previewing() || inner.transaction.is_some() {
        return Ok(None);
    }
    // Relocation still owns the published fingerprint and the backup. A
    // second writer would leave history pointing at the older document.
    if inner.history_move.is_some() || inner.pending_flush.0.is_some() {
        return Err(BUSY.into());
    }
    let Some(path) = inner.file_path.clone() else {
        report_refusal(None, NO_PATH);
        return Err(NO_PATH.into());
    };
    Ok(Some(Publication {
        project: inner.project.clone(),
        source: inner.dsl_source.clone(),
        unstamped_clip: inner
            .authored
            .as_ref()
            .filter(|doc| doc.project.version.is_none())
            .map(|doc| doc.project.clone()),
        path,
        base: inner.project_file.clone(),
        origin: inner.project_origin.clone(),
    }))
}

/// Publish a captured document. Runs without the document lock.
fn publish_captured(
    publication: Option<Publication>,
    expected: Option<&str>,
    permit: Option<&Permit>,
) -> Result<Option<PublishResult>, String> {
    let Some(mut publication) = publication else {
        return Ok(None);
    };
    let header = PreparedHeader::new(
        &publication.source,
        publication.project.ocp_version.as_deref(),
        publication.unstamped_clip.as_ref(),
    )?;
    if let Some(header) = &header {
        publication.source = header.source.clone();
        publication.project.ocp_version = Some(header.version.to_owned());
    }
    let _publishing = PUBLISH_LOCK
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    // Captures may have been superseded before acquiring PUBLISH_LOCK.
    drop(admit(permit)?);
    let result = publish(&publication, expected, permit);
    let path = publication.path;
    match result {
        Ok(Published::Current(fingerprint)) => Ok(Some(PublishResult {
            bytes: None,
            path,
            sha256: Some(fingerprint.hex_digest()),
            fingerprint,
            header,
        })),
        Ok(Published::Bytes(bytes, fingerprint)) => {
            report_write(&path, bytes);
            Ok(Some(PublishResult {
                bytes: Some(bytes),
                path,
                sha256: Some(fingerprint.hex_digest()),
                fingerprint,
                header,
            }))
        }
        Err(reason) => {
            report_refusal(Some(&path), &reason);
            Err(reason)
        }
    }
}

/// The exit write may publish the open document only after the panel answered
/// the quit prompt. `quit_now` arms it; a discard and an unanswered prompt both
/// keep it disarmed, so nothing reaches the file behind the operator's answer.
pub(crate) fn exit_write_allowed(inner: &AppStateInner) -> bool {
    inner.exit_ready && !inner.discard_pending
}

#[derive(Clone, Copy)]
struct ExitTarget {
    document: u64,
    save: u64,
    content: u64,
    require_answer: bool,
}

impl ExitTarget {
    fn matches(self, inner: &AppStateInner) -> bool {
        self.document == inner.document_start
            && self.save == inner.save_epoch
            && self.content == inner.content_epoch
            && (!self.require_answer || exit_write_allowed(inner))
    }
}

pub(crate) fn flush_on_exit_state(state: &AppState) {
    flush_exit_if(state, true);
}

pub fn flush_on_exit(app: &tauri::AppHandle) {
    let Some(state) = app.try_state::<AppState>() else {
        return;
    };
    flush_on_exit_state(&state);
}

#[cfg(test)]
pub(crate) fn flush_exit(state: &AppState) {
    flush_exit_if(state, false);
}

fn flush_exit_if(state: &AppState, require_answer: bool) {
    let target = {
        let inner = state.lock_inner();
        if require_answer && !exit_write_allowed(&inner) {
            return;
        }
        ExitTarget {
            document: inner.document_start,
            save: inner.save_epoch,
            content: inner.content_epoch,
            require_answer,
        }
    };
    // Join any earlier publication outside the document lock. A later
    // score receipt cannot displace this write or its one retry.
    let writer = wait_for(&state.project_flush);
    for attempt in 0..2 {
        let mut inner = state.lock_inner();
        if !target.matches(&inner) {
            return;
        }
        if attempt == 0 {
            inner.sync_history();
        }
        let Err(reason) = flush_worker(state, inner, &writer, Some(target), None) else {
            return;
        };
        // An unsuccessful New may have retired our claim without changing
        // the document. Revalidate and retry it like a failed disk write.
        if attempt == 0 && reason == SUPERSEDED {
            continue;
        }
        let suffix = if attempt == 0 { "" } else { " after one retry" };
        log::error!("project write failed on exit{suffix}: {reason}");
        record(format!(
            "error: project write failed on exit{suffix}: {reason}"
        ));
    }
}

/// A tool call that published a new document leaves the project file stale.
///
/// History and a discarded batch restore older content, and an open batch is
/// published by its commit, so neither the tools below nor a write inside a
/// transaction reaches the file. A write this call could not make is added to
/// the tool result, so the model knows the file was not written.
pub fn after_tool(state: &AppState, tool: &str, result: &mut serde_json::Value) {
    if tool == "transaction_commit" && result["publish"] == false {
        return;
    }
    if result.get("ok").and_then(serde_json::Value::as_bool) == Some(false) {
        return;
    }
    let history = crate::tool_registry::is_mutation_tool(tool) || tool == "transaction_commit";
    let publishes = match tool {
        "undo" | "redo" | "transaction_begin" | "transaction_rollback" => false,
        _ => crate::tool_registry::is_mutation_tool(tool) || tool == "transaction_commit",
    };
    if publishes && let Err(reason) = flush_receipt(state, result) {
        mark_stale(result, &reason);
    }
    // A tool's entries join the journal before the next autosave tick; an open
    // batch keeps its provisional entries out of the journal until it commits.
    if history {
        state.lock_inner().sync_history();
    }
}

/// Adds the stale-file state to the result the model reads.
fn mark_stale(result: &mut serde_json::Value, reason: &str) {
    let error = format!("the project file was not written: {reason}");
    if let Some(object) = result.as_object_mut() {
        object.insert("project_file_saved".into(), serde_json::json!(false));
        object.insert("project_file_error".into(), serde_json::json!(error));
    } else {
        // A result that is not an object would hide the failure, so it is
        // replaced by one that carries both the value and the state.
        let previous = std::mem::take(result);
        *result = serde_json::json!({
            "result": previous,
            "project_file_saved": false,
            "project_file_error": error,
        });
    }
}

/// Write `source` to `path`, keeping the content it replaces in one backup.
fn publish(
    publication: &Publication,
    expected: Option<&str>,
    permit: Option<&Permit>,
) -> Result<Published, String> {
    use oc_audio::bounded_file::{FileAccess, ReadError};
    let Publication {
        project,
        source,
        path,
        base,
        origin,
        ..
    } = publication;
    if origin
        .as_ref()
        .is_some_and(|origin| !origin.recover_resource_directory(path))
    {
        return Err(
            "The original project folder changed. Choose another folder for Save As.".into(),
        );
    }
    let (previous, observed) = match read_project_file(path) {
        Ok(read) => read,
        Err(ReadError::Io(FileAccess::Missing, _))
            if expected.is_none() && crate::project_data::is_gone(path) =>
        {
            let staged = crate::project_resources::stage_score_with_expectation(
                project,
                source,
                Some(path),
                path,
                None,
                FileExpectation::Absent,
                origin.as_ref(),
            )
            .map_err(|error| format!("could not write the project file: {error}"))?;
            let _commit = admit(permit)?;
            let fingerprint = staged
                .file
                .publish()
                .map_err(|error| format!("could not write the project file: {error}"))?;
            return Ok(Published::Bytes(source.len(), fingerprint));
        }
        Err(ReadError::Io(_, message) | ReadError::Invalid(message)) => {
            return Err(format!("could not read the previous project: {message}"));
        }
    };
    if base
        .as_ref()
        .is_some_and(|base| &observed.fingerprint != base)
        || expected.is_some_and(|expected| observed.fingerprint.hex_digest() != expected)
    {
        return Err("The project file changed before saving.".into());
    }
    if previous == source.as_bytes() {
        return Ok(Published::Current(observed.fingerprint));
    }
    let staged = crate::project_resources::stage_score_with_expectation(
        project,
        source,
        Some(path),
        path,
        None,
        FileExpectation::Observed(Arc::new(observed)),
        origin.as_ref(),
    )
    .map_err(|error| format!("could not stage the project file: {error}"))?;
    let fingerprint = with_backup(&backup_path(path), &previous, permit, || {
        staged.file.publish()
    })?;
    Ok(Published::Bytes(source.len(), fingerprint))
}

fn backup_temp(path: &Path) -> std::io::Result<tempfile::NamedTempFile> {
    let parent = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    tempfile::Builder::new()
        .prefix(".ocp-bak-")
        .suffix(".tmp")
        .tempfile_in(parent)
}

/// Retain the actual directory entry until the project write succeeds.
fn park_backup(path: &Path) -> std::io::Result<Option<tempfile::TempPath>> {
    match path.symlink_metadata() {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
        Ok(entry) if !entry.is_file() => {
            return Err(std::io::Error::other("the backup is not a regular file"));
        }
        Ok(_) => {}
    }
    let parked = backup_temp(path)?.into_temp_path();
    std::fs::rename(path, &parked)?;
    Ok(Some(parked))
}

/// A competing writer can claim the path while a backup is parked. Keep
/// both files in that case and report where the recovery copy remains.
fn restore_backup(parked: tempfile::TempPath, path: &Path) -> Result<(), String> {
    if let Err(error) = parked.persist_noclobber(path) {
        let retained = error.path.keep().map_err(|e| e.to_string())?;
        return Err(format!(
            "could not restore the backup: {} (retained at {})",
            error.error,
            retained.display()
        ));
    }
    Ok(())
}

fn withdraw_backup(path: &Path, installed: &std::fs::File, bytes: &[u8]) -> Result<(), String> {
    use crate::project_ownership::{FileFingerprint, identity_of, withdraw_owned_file};
    let id = identity_of(installed)
        .map_err(|error| error.to_string())?
        .ok_or("could not identify the installed backup")?;
    withdraw_owned_file(path, &FileFingerprint::of_bytes(Some(id), bytes))
        .map_err(|error| error.to_string())
}

/// Two filenames cannot be committed in one rename. Finish both staged
/// writes before rotating the backup, and undo that rotation on refusal.
fn with_backup<T>(
    path: &Path,
    bytes: &[u8],
    permit: Option<&Permit>,
    publish: impl FnOnce() -> Result<T, String>,
) -> Result<T, String> {
    use std::io::Write;
    let prepare = || -> std::io::Result<_> {
        let mut staged = backup_temp(path)?;
        staged.write_all(bytes)?;
        staged.as_file().sync_all()?;
        Ok(staged)
    };
    let staged = prepare().map_err(|e| format!("could not keep the previous content: {e}"))?;
    let _commit = admit(permit)?;
    #[cfg(test)]
    if let Some(signal) = BEFORE_ROTATE.take() {
        signal();
    }
    let prior =
        park_backup(path).map_err(|e| format!("could not keep the previous content: {e}"))?;
    let mut reason = match staged.persist_noclobber(path) {
        Err(error) => format!("could not keep the previous content: {error}"),
        Ok(installed) => {
            let mut reason = match publish() {
                Ok(value) => return Ok(value),
                Err(error) => error,
            };
            if let Err(error) = withdraw_backup(path, &installed, bytes) {
                reason.push_str(&format!(". Backup rollback failed: {error}"));
            }
            reason
        }
    };
    if let Some(prior) = prior
        && let Err(error) = restore_backup(prior, path)
    {
        reason.push_str(&format!(". {error}"));
    }
    Err(reason)
}

fn report_write(path: &Path, bytes: usize) {
    let line = format!("project write: {} ({bytes} bytes)", path.display());
    log::info!("{line}");
    record(format!("info: {line}"));
}

fn report_refusal(path: Option<&Path>, reason: &str) {
    let line = match path {
        Some(path) => format!("project write refused: {}: {reason}", path.display()),
        None => format!("project write refused: {reason}"),
    };
    log::warn!("{line}");
    record(format!("warn: {line}"));
}

/// Lines reported through the operator log, so a test can assert what the next
/// person reads. Compiled out of a release build.
#[cfg(test)]
pub(crate) fn logged() -> Vec<String> {
    LOG.lock()
        .unwrap_or_else(|error| error.into_inner())
        .clone()
}

#[cfg(test)]
static LOG: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(Vec::new());

#[cfg(test)]
fn record(line: String) {
    LOG.lock()
        .unwrap_or_else(|error| error.into_inner())
        .push(line);
}

#[cfg(not(test))]
fn record(_line: String) {}

#[cfg(test)]
mod backup_tests {
    use super::*;
    use std::{fs, sync::mpsc, time::Duration};

    const LIMIT: Duration = Duration::from_secs(15);

    fn dirty_score() -> (tempfile::TempDir, PathBuf, AppState, String) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("song.ocp");
        fs::write(&path, "original").unwrap();
        let state = AppState::new();
        let expected = {
            let mut inner = state.lock_inner();
            inner.audio.set_automatic_preload(false);
            inner.file_path = Some(path.clone());
            inner.dirty = true;
            crate::quit_intent::arm_exit(&mut inner).unwrap();
            inner.dsl_source.clone()
        };
        (dir, path, state, expected.into_inner())
    }

    fn at_exit_stage(state: &AppState, intervene: impl FnOnce()) {
        let (ready, staged) = mpsc::channel();
        let (resume, proceed) = mpsc::channel();
        std::thread::scope(|scope| {
            let worker = scope.spawn(move || {
                crate::project_resources::AFTER_STAGE.set(Some(Box::new(move || {
                    ready.send(()).unwrap();
                    proceed.recv_timeout(LIMIT).unwrap();
                })));
                flush_on_exit_state(state);
            });
            staged.recv_timeout(LIMIT).unwrap();
            intervene();
            resume.send(()).unwrap();
            worker.join().unwrap();
        });
    }

    #[test]
    fn shutdown_cannot_delegate_its_last_write_to_an_uncommitted_capture() {
        let (_dir, path, state, expected) = dirty_score();
        at_exit_stage(&state, || {
            let revision = state.lock_inner().revision;
            let receipt = serde_json::json!({"revision":revision});
            assert_eq!(flush_receipt(&state, &receipt).unwrap_err(), BUSY);
            assert_eq!(flush(&mut state.lock_inner()).unwrap_err(), BUSY);
            assert_eq!(fs::read_to_string(&path).unwrap(), "original");
        });
        assert_eq!(fs::read_to_string(&path).unwrap(), expected);
        assert_eq!(fs::read_to_string(backup_path(&path)).unwrap(), "original");
    }

    #[test]
    fn shutdown_waits_for_a_rotating_writer_then_rechecks_its_target_and_quit_answer() {
        for intervening in ["none", "withdraw", "changed"] {
            let (_dir, path, state, first) = dirty_score();
            let (ready, rotating) = mpsc::channel();
            let (resume, proceed) = mpsc::channel();
            let (signal, waiting) = mpsc::channel();
            let second = format!("{first}\n// later edit\n");
            std::thread::scope(|scope| {
                let app = &state;
                let worker = scope.spawn(move || {
                    BEFORE_ROTATE.set(Some(Box::new(move || {
                        ready.send(()).unwrap();
                        proceed.recv_timeout(LIMIT).unwrap();
                    })));
                    flush_state(app).unwrap();
                });
                rotating.recv_timeout(LIMIT).unwrap();
                {
                    let mut inner = state.try_lock_inner().unwrap();
                    assert!(inner.pending_flush.retire().is_err());
                    inner.dsl_source = second.clone().into();
                    inner.content_epoch += 1;
                    inner.revision += 1;
                }
                let exit = scope.spawn(move || {
                    BEFORE_WAIT.set(Some(Box::new(move || {
                        signal.send(()).unwrap();
                    })));
                    flush_on_exit_state(app);
                });
                waiting.recv_timeout(LIMIT).unwrap();
                {
                    let mut inner = state
                        .try_lock_inner()
                        .expect("Exit waited under the document lock");
                    match intervening {
                        "withdraw" => inner.exit_ready = false,
                        "changed" => {
                            inner.dsl_source.make_mut().push_str("// not captured\n");
                            inner.content_epoch += 1;
                        }
                        _ => {}
                    }
                }
                resume.send(()).unwrap();
                exit.join().unwrap();
                worker.join().unwrap();
            });
            let expected = if intervening == "none" {
                &second
            } else {
                &first
            };
            assert_eq!(&fs::read_to_string(&path).unwrap(), expected);
            let backup = if intervening == "none" {
                first.as_str()
            } else {
                "original"
            };
            assert_eq!(fs::read_to_string(backup_path(&path)).unwrap(), backup);
        }
    }

    #[test]
    fn a_rename_cannot_displace_a_dirty_exit_write() {
        let (dir, path, state, expected) = dirty_score();
        let to = dir.path().join("renamed.ocp");
        let mut refusal = None;
        at_exit_stage(&state, || {
            refusal = crate::commands::move_project_inner(&state, to.clone()).err();
        });
        let error = refusal.expect("the rename displaced the exit write");
        assert!(error.message().contains("quitting"), "{error}");
        assert_eq!(state.lock_inner().file_path.as_ref(), Some(&path));
        assert_eq!(fs::read_to_string(&path).unwrap(), expected);
        assert_eq!(fs::read_to_string(backup_path(&path)).unwrap(), "original");
        assert!(!to.exists());
        assert!(!backup_path(&to).exists());
    }

    #[test]
    fn shutdown_retries_a_failed_new_but_obeys_discard_and_replacement() {
        for action in ["refused", "discard", "replace"] {
            let (dir, path, state, expected) = dirty_score();
            let other = dir.path().join("other.ocp");
            at_exit_stage(&state, || {
                if action == "discard" {
                    crate::quit_intent::discard_document(&state).unwrap();
                } else {
                    if action == "refused" {
                        fs::write(&other, "occupied").unwrap();
                    }
                    let result = crate::commands::create_project_in(
                        &mut state.lock_inner(),
                        Some(other.clone()),
                    );
                    assert_eq!(result.is_ok(), action == "replace");
                }
            });
            if action == "refused" {
                assert_eq!(fs::read_to_string(&path).unwrap(), expected);
                assert_eq!(fs::read_to_string(other).unwrap(), "occupied");
            } else {
                assert_eq!(fs::read_to_string(&path).unwrap(), "original");
                assert!(!backup_path(&path).exists());
                if action == "replace" {
                    assert_eq!(
                        fs::read_to_string(other).unwrap(),
                        state.lock_inner().dsl_source
                    );
                }
            }
        }
    }

    #[test]
    fn score_receipt_captures_only_the_checked_revision() {
        let (_dir, path, state, expected) = dirty_score();
        let revision = state.lock_inner().revision;
        let late = serde_json::json!({"revision":revision + 1});
        assert!(flush_receipt(&state, &late).is_err());
        assert_eq!(fs::read_to_string(&path).unwrap(), "original");
        let receipt = serde_json::json!({"revision":revision});
        flush_receipt(&state, &receipt).unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap(), expected);
    }

    #[test]
    fn a_delayed_nested_receipt_cannot_save_a_different_score() {
        let (dir, first, state, _) = dirty_score();
        let prior = crate::commands::snapshot(&state.lock_inner());
        let path = dir.path().join("other.ocp");
        let (source, current) = {
            let mut inner = state.lock_inner();
            crate::commands::create_project_in(&mut inner, Some(path.clone())).unwrap();
            inner.dsl_source.make_mut().push_str("\n// unsaved edit\n");
            inner.dirty = true;
            inner.bump_revision();
            (inner.dsl_source.clone(), crate::commands::snapshot(&inner))
        };
        let before = fs::read_to_string(&path).unwrap();
        assert_ne!(before, source);
        for mut late in [
            serde_json::json!({"snapshot": prior}),
            serde_json::json!({"snapshot": prior, "revision": current.revision}),
            serde_json::json!({"snapshot": {}}),
            serde_json::json!({"snapshot": current, "revision": null}),
        ] {
            after_tool(&state, "plugins_apply_state", &mut late);
            assert_eq!(late["project_file_saved"], false);
            assert_eq!(fs::read_to_string(&path).unwrap(), before);
            assert!(!backup_path(&path).exists());
        }
        let mut valid = serde_json::json!({"snapshot": current});
        after_tool(&state, "project_edit", &mut valid);
        assert!(valid.get("project_file_error").is_none(), "{valid}");
        assert_eq!(fs::read_to_string(&path).unwrap(), source);
        assert_eq!(fs::read_to_string(backup_path(&path)).unwrap(), before);
        assert_eq!(fs::read_to_string(first).unwrap(), "original");
    }

    #[test]
    fn backup_rollback_preserves_an_unrelated_writers_replacement() {
        for (replace, contents) in [
            (false, b"External"),
            (true, b"External"),
            (true, b"Original"),
        ] {
            let root = tempfile::tempdir().unwrap();
            let path = root.path().join("song.ocp.bak");
            let moved = root.path().join("moved.bak");
            std::fs::write(&path, b"Previous recovery point").unwrap();
            let result = super::with_backup::<()>(&path, b"Original", None, || {
                assert_eq!(std::fs::read(&path).unwrap(), b"Original");
                if replace {
                    std::fs::rename(&path, &moved).unwrap();
                }
                std::fs::write(&path, contents).unwrap();
                Err("failed project publication".into())
            });
            assert!(result.is_err());
            assert_eq!(std::fs::read(&path).unwrap(), contents);
            if replace {
                assert_eq!(std::fs::read(&moved).unwrap(), b"Original");
            }
            let other = std::fs::read_dir(root.path())
                .unwrap()
                .map(|entry| entry.unwrap().path())
                .find(|entry| *entry != path && *entry != moved)
                .unwrap();
            assert_eq!(std::fs::read(other).unwrap(), b"Previous recovery point");
        }
    }
}
