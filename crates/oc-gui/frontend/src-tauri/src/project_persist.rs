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

/// What one publication did.
enum Published {
    /// The file already held these bytes; nothing was written.
    Current,
    /// Bytes written to the project file.
    Bytes(usize),
}

/// The document one publication writes, captured under the document lock.
struct Publication {
    project: Project,
    source: String,
    path: PathBuf,
}

/// What a publication left on disk, for the caller that records the marker.
struct PublishResult {
    bytes: Option<usize>,
    path: PathBuf,
    sha256: Option<String>,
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
    if publication.is_some() && inner.pending_flush.0.is_some() {
        return Err(BUSY.into());
    }
    let Some(published) = publish_captured(publication, expected, None)? else {
        return Ok(None);
    };
    inner.record_written(&published.path, published.sha256.clone());
    if inner.authored.is_some() {
        inner
            .saved_clip
            .replace(published.sha256.map(|hash| (published.path, hash)));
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
    flush_worker(state, inner, &writer, None)
}

fn flush_worker(
    state: &AppState,
    mut inner: MutexGuard<'_, AppStateInner>,
    _writer: &MutexGuard<'_, ()>,
    exit: Option<ExitTarget>,
) -> Result<Option<usize>, String> {
    let Some(publication) = snapshot_for_publish(&inner)? else {
        return Ok(None);
    };
    let permit = Arc::new(Mutex::new(true));
    inner.pending_flush.0 = Some(permit.clone());
    inner.saved_clip.start_write();
    drop(inner);

    let result = publish_captured(Some(publication), None, Some(&permit));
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
    inner.record_written(&file.path, file.sha256.clone());
    let saved = file
        .sha256
        .filter(|_| inner.authored.is_some())
        .map(|hash| (file.path, hash));
    inner.saved_clip.finish_write(saved);
    Ok(file.bytes)
}

/// Decide whether the document may be published and capture what the write
/// needs. Runs under the document lock and does no filesystem work.
fn snapshot_for_publish(inner: &AppStateInner) -> Result<Option<Publication>, String> {
    if !inner.dirty || inner.discard_pending || inner.previewing() || inner.transaction.is_some() {
        return Ok(None);
    }
    let Some(path) = inner.file_path.clone() else {
        report_refusal(None, NO_PATH);
        return Err(NO_PATH.into());
    };
    Ok(Some(Publication {
        project: inner.project.clone(),
        source: inner.dsl_source.clone(),
        path,
    }))
}

/// Publish a captured document. Runs without the document lock.
fn publish_captured(
    publication: Option<Publication>,
    expected: Option<&str>,
    permit: Option<&Permit>,
) -> Result<Option<PublishResult>, String> {
    let Some(Publication {
        project,
        source,
        path,
    }) = publication
    else {
        return Ok(None);
    };
    let sha256 = crate::project_data::content_sha256_bytes(source.as_bytes());
    let _publishing = PUBLISH_LOCK
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    // Captures may have been superseded before acquiring PUBLISH_LOCK.
    drop(admit(permit)?);
    match publish(&project, &source, &path, expected, permit) {
        Ok(Published::Current) => Ok(Some(PublishResult {
            bytes: None,
            path,
            sha256,
        })),
        Ok(Published::Bytes(bytes)) => {
            report_write(&path, bytes);
            Ok(Some(PublishResult {
                bytes: Some(bytes),
                path,
                sha256,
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
        let Err(reason) = flush_worker(state, inner, &writer, Some(target)) else {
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
    project: &Project,
    source: &str,
    path: &Path,
    expected: Option<&str>,
    permit: Option<&Permit>,
) -> Result<Published, String> {
    // The save path refuses a symlinked project; refuse it before the backup
    // step so a refused write leaves the directory alone.
    if std::fs::symlink_metadata(path).is_ok_and(|meta| meta.file_type().is_symlink()) {
        return Err("refusing to write through a project symlink".into());
    }
    // Bytes already on disk are the durable record: a second exit event, or an
    // edit that changed nothing, must not rewrite the file.
    let previous = match std::fs::read(path) {
        Ok(bytes) => bytes,
        Err(error) if expected.is_none() && error.kind() == std::io::ErrorKind::NotFound => {
            let staged =
                crate::project_resources::stage_score(project, source, Some(path), path, None)
                    .map_err(|error| format!("could not write the project file: {error}"))?;
            let _commit = admit(permit)?;
            staged
                .file
                .publish()
                .map_err(|error| format!("could not write the project file: {error}"))?;
            return Ok(Published::Bytes(source.len()));
        }
        Err(error) => return Err(format!("could not read the previous project: {error}")),
    };
    if expected.is_some()
        && crate::project_data::content_sha256_bytes(&previous).as_deref() != expected
    {
        return Err("The project file changed before saving.".into());
    }
    if previous == source.as_bytes() {
        return Ok(Published::Current);
    }
    let staged = crate::project_resources::stage_score(project, source, Some(path), path, None)
        .map_err(|error| format!("could not stage the project file: {error}"))?;
    with_backup(&backup_path(path), &previous, permit, || {
        // A standalone host owns the original bytes only. Rechecking after
        // both syncs narrows the race with external editors but cannot exclude them.
        if expected.is_some()
            && (!path.symlink_metadata().is_ok_and(|meta| meta.is_file())
                || crate::project_data::content_sha256(path).as_deref() != expected)
        {
            return Err("The project file changed before saving.".into());
        }
        staged.file.publish()
    })?;
    Ok(Published::Bytes(source.len()))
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

#[cfg(unix)]
fn backup_identity(file: &std::fs::File) -> Option<(u64, u64)> {
    use std::os::unix::fs::MetadataExt;
    let meta = file.metadata().ok()?;
    (meta.ino() != 0).then_some((meta.dev(), meta.ino()))
}

#[cfg(windows)]
fn backup_identity(file: &std::fs::File) -> Option<(u64, [u8; 16])> {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_ID_INFO, FileIdInfo, GetFileInformationByHandleEx,
    };

    let mut info = FILE_ID_INFO::default();
    // SAFETY: The borrowed file keeps its handle live for this synchronous
    // call. FileIdInfo writes to an aligned FILE_ID_INFO of the supplied size.
    let ok = unsafe {
        GetFileInformationByHandleEx(
            file.as_raw_handle().cast(),
            FileIdInfo,
            (&raw mut info).cast(),
            std::mem::size_of::<FILE_ID_INFO>() as u32,
        )
    };
    (ok != 0 && info.VolumeSerialNumber != 0 && info.FileId.Identifier != [0; 16])
        .then_some((info.VolumeSerialNumber, info.FileId.Identifier))
}

#[cfg(not(any(unix, windows)))]
fn backup_identity(_: &std::fs::File) -> Option<()> {
    None
}

fn withdraw_backup(path: &Path, installed: &std::fs::File, bytes: &[u8]) -> Result<(), String> {
    use std::io::Read;
    let identity = backup_identity(installed).ok_or("could not identify the installed backup")?;
    let mut options = std::fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        options.custom_flags(windows_sys::Win32::Storage::FileSystem::FILE_FLAG_OPEN_REPARSE_POINT);
    }
    let ours = |candidate: &Path| {
        let Ok(file) = options.open(candidate) else {
            return false;
        };
        if backup_identity(&file) != Some(identity)
            || !file
                .metadata()
                .is_ok_and(|meta| meta.is_file() && meta.len() == bytes.len() as u64)
        {
            return false;
        }
        let mut current = Vec::with_capacity(bytes.len());
        file.take(bytes.len() as u64 + 1)
            .read_to_end(&mut current)
            .is_ok()
            && current == bytes
    };
    // Recheck the entry after moving it aside. A replacement between the
    // first check and the rename belongs to its writer and must survive.
    if ours(path)
        && let Some(parked) = park_backup(path).map_err(|error| error.to_string())?
        && !ours(&parked)
    {
        restore_backup(parked, path)?;
    }
    Ok(())
}

/// Two filenames cannot be committed in one rename. Finish both staged
/// writes before rotating the backup, and undo that rotation on refusal.
fn with_backup(
    path: &Path,
    bytes: &[u8],
    permit: Option<&Permit>,
    publish: impl FnOnce() -> Result<(), String>,
) -> Result<(), String> {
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
            let Err(mut reason) = publish() else {
                return Ok(());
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
        (dir, path, state, expected)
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
                    inner.dsl_source = second.clone();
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
                            inner.dsl_source.push_str("// not captured\n");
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
            inner.dsl_source.push_str("\n// unsaved edit\n");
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
            let result = super::with_backup(&path, b"Original", None, || {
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
