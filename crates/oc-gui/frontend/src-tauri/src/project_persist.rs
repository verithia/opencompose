//! Durable writes of the open project to its own file.
//!
//! The recovery store stays the crash net, on its own schedule. A project that
//! has a path also has a file, and an edit the agent applied belongs there
//! before the process leaves, so every write below publishes the same document
//! the save path publishes: a temporary file, then a rename. The content a
//! write replaces stays in one `<project>.bak` beside it.
use std::path::{Path, PathBuf};
use std::sync::Mutex;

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
/// The document lock is always taken before this one: [`flush`] holds the
/// caller's guard and [`flush_state`] releases its guard before publishing.
/// Nothing acquires the document lock while holding this one.
static PUBLISH_LOCK: Mutex<()> = Mutex::new(());

/// `<project>.bak`, the content the last durable write replaced.
pub fn backup_path(path: &Path) -> PathBuf {
    let mut name = path.as_os_str().to_owned();
    name.push(format!(".{BACKUP_SUFFIX}"));
    PathBuf::from(name)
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
    let Some(published) = publish_captured(publication, expected)? else {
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

/// Publish a dirty project before the process leaves. The window-close path and
/// the application exit path both call this; a clean project is left alone.
///
/// The document lock is held only long enough to clone the document; the read,
/// the backup and the write run after it is released, so the 10 Hz meter and
/// the 20 Hz transport poll never wait for the disk.
pub fn flush_state(state: &AppState) -> Result<Option<usize>, String> {
    let publication = {
        let mut inner = state.lock_inner();
        let Some(publication) = snapshot_for_publish(&inner)? else {
            return Ok(None);
        };
        inner.saved_clip.start_write();
        publication
    };
    let result = publish_captured(Some(publication), None);
    let mut inner = state.lock_inner();
    let file = match result {
        Ok(Some(published)) => published,
        other => {
            inner.saved_clip.finish_write(None);
            return other.map(|_| None);
        }
    };
    // Use the captured fingerprint even if a newer edit arrived during the write.
    inner.record_written(&file.path, file.sha256.clone());
    let saved = file
        .sha256
        .filter(|_| inner.authored.is_some())
        .map(|hash| (file.path, hash));
    inner.saved_clip.finish_write(saved);
    Ok(file.bytes)
}

/// Publish the exact revision a tool committed. In particular a late save
/// must never pick up an unrelated dirty edit or a different open project.
pub(crate) fn flush_receipt(
    state: &AppState,
    receipt: &serde_json::Value,
) -> Result<Option<usize>, String> {
    if receipt["publish"] == false || receipt["provisional"] == true {
        return Ok(None);
    }
    let mut inner = state.lock_inner();
    if receipt["revision"]
        .as_u64()
        .is_some_and(|revision| revision != inner.revision)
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
    drop(inner);
    flush_state(state)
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
    match publish(&project, &source, &path, expected) {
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

/// The Tauri event hook behind [`flush_state`], over the state the event reads.
///
/// The lock is taken and released before the write, so a save holding it cannot
/// meet this one.
pub(crate) fn flush_on_exit_state(state: &AppState) {
    let allowed = {
        let inner = state.lock_inner();
        exit_write_allowed(&inner)
    };
    if !allowed {
        return;
    }
    flush_exit(state);
}

/// The Tauri event hook behind [`flush_state`].
pub fn flush_on_exit(app: &tauri::AppHandle) {
    let Some(state) = app.try_state::<AppState>() else {
        return;
    };
    flush_on_exit_state(&state);
}

/// Publish before the process leaves. The exit write is the last chance to keep
/// the turn's work, so a failure is an error rather than a warning and gets one
/// more attempt, because a transient lock or a slow disk can clear.
pub(crate) fn flush_exit(state: &AppState) {
    // The journal is durable beside the file, so the last second's edits keep
    // their undo entries even when the process leaves before the autosave tick.
    state.lock_inner().sync_history();
    if let Err(reason) = flush_state(state) {
        log::error!("project write failed on exit: {reason}");
        record(format!("error: project write failed on exit: {reason}"));
        if let Err(reason) = flush_state(state) {
            log::error!("project write failed on exit after one retry: {reason}");
            record(format!(
                "error: project write failed on exit after one retry: {reason}"
            ));
        }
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
            crate::project_resources::save(project, source, Some(path), path)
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
    with_backup(&backup_path(path), &previous, || {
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
fn restore_backup(mut parked: tempfile::TempPath, path: &Path) -> Result<(), String> {
    // This may be another writer's only copy. On Windows even keep() can
    // fail while setting attributes, leaving its error to unlink the file.
    parked.disable_cleanup(true);
    parked.persist_noclobber(path).map_err(|error| {
        format!(
            "could not restore the backup: {} (retained at {})",
            error.error,
            error.path.display()
        )
    })
}

#[cfg(unix)]
fn file_identity(file: &std::fs::File) -> Option<(u64, u64)> {
    use std::os::unix::fs::MetadataExt;
    let meta = file.metadata().ok()?;
    (meta.ino() != 0).then_some((meta.dev(), meta.ino()))
}

#[cfg(windows)]
fn file_identity(file: &std::fs::File) -> Option<(u64, [u8; 16])> {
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
fn file_identity(_: &std::fs::File) -> Option<()> {
    None
}

/// Open the current regular file without following a replacement symlink.
#[cfg(unix)]
pub(crate) fn open_regular(path: &Path) -> Option<std::fs::File> {
    try_open_regular(path).ok()
}

/// Preserve the failing operation's error when a caller reports access failures.
pub(crate) fn try_open_regular(path: &Path) -> std::io::Result<std::fs::File> {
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
    let file = options.open(path)?;
    if !file.metadata()?.is_file() {
        return Err(std::io::ErrorKind::InvalidInput.into());
    }
    Ok(file)
}

/// Keep the original handle alive so a replacement cannot reuse its file ID.
pub(crate) fn installed_file(path: &Path, installed: &std::fs::File) -> Option<std::fs::File> {
    try_installed_file(path, installed).ok()
}

pub(crate) fn try_installed_file(
    path: &Path,
    installed: &std::fs::File,
) -> std::io::Result<std::fs::File> {
    let expected = file_identity(installed).ok_or_else(|| {
        std::io::Error::new(
            std::io::ErrorKind::Unsupported,
            "Cannot identify the installed file",
        )
    })?;
    let current = try_open_regular(path)?;
    if file_identity(&current) != Some(expected) {
        return Err(std::io::Error::other("The installed file changed identity"));
    }
    Ok(current)
}

fn withdraw_backup(path: &Path, installed: &std::fs::File, bytes: &[u8]) -> Result<(), String> {
    use std::io::Read;
    file_identity(installed).ok_or("could not identify the installed backup")?;
    withdraw_if(path, |candidate| {
        let Some(file) = installed_file(candidate, installed) else {
            return false;
        };
        if !file
            .metadata()
            .is_ok_and(|meta| meta.len() == bytes.len() as u64)
        {
            return false;
        }
        let mut current = Vec::with_capacity(bytes.len());
        file.take(bytes.len() as u64 + 1)
            .read_to_end(&mut current)
            .is_ok()
            && current == bytes
    })
}

pub(crate) fn withdraw_if(path: &Path, ours: impl Fn(&Path) -> bool) -> Result<(), String> {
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
    publish: impl FnOnce() -> Result<(), String>,
) -> Result<(), String> {
    use std::io::Write;
    let prepare = || -> std::io::Result<_> {
        let mut staged = backup_temp(path)?;
        staged.write_all(bytes)?;
        staged.as_file().sync_all()?;
        let prior = park_backup(path)?;
        Ok((staged, prior))
    };
    let (staged, prior) =
        prepare().map_err(|e| format!("could not keep the previous content: {e}"))?;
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
    #[test]
    fn failed_recovery_disarms_cleanup_before_platform_persistence() {
        let root = tempfile::tempdir().unwrap();
        let public = root.path().join("kick.wav");
        std::fs::write(&public, b"replacement").unwrap();
        let parked = super::park_backup(&public).unwrap().unwrap();
        let retained = parked.to_path_buf();
        std::fs::write(&public, b"new writer").unwrap();
        let error = super::restore_backup(parked, &public).unwrap_err();
        assert!(error.contains(&retained.display().to_string()));
        assert_eq!(std::fs::read(retained).unwrap(), b"replacement");
        assert_eq!(std::fs::read(public).unwrap(), b"new writer");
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
            let result = super::with_backup(&path, b"Original", || {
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
