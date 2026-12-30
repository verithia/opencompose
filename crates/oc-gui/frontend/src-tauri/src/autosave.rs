//! Recovery copies of the open project, written under `~/.opencompose/recovery`.
//!
//! A copy is a whole project document, so restoring one goes through the normal
//! project-load path. Copies never touch the user's file or its directory:
//! every path below the recovery root belongs to this module.
//!
//! A project's copies live under its path key, the key every per-project store
//! uses (see [`crate::project_data`]). The owner marker beside the directory
//! records the path and the content SHA-256 of the file, so copies follow a
//! file renamed or moved outside the app.
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::Serialize;
use tauri::{Manager, State};

use crate::private_fs;
use crate::state::AppState;

/// Dirty time between recovery copies.
pub const INTERVAL: Duration = Duration::from_secs(60);
/// Copies kept per project; the oldest is removed beyond this bound.
pub const MAX_COPIES: usize = 10;
/// A recovery directory is swept once its newest copy is this old.
pub const ORPHAN_AGE: Duration = Duration::from_secs(30 * 24 * 60 * 60);
/// Display name of a copy of a never-saved document.
const UNTITLED_NAME: &str = "untitled";
/// Directory the pre-identity build used for every unsaved document.
const LEGACY_UNTITLED_KEY: &str = "untitled";
/// Marker beside a recovery directory naming the project it belongs to.
const OWNER_SUFFIX: &str = ".owner";
/// A copy older than the saved file cannot be restored.
pub const OLDER_THAN_FILE: &str = "The saved project is newer than this copy.";
/// A copy whose bytes do not parse cannot be restored.
pub const UNREADABLE: &str = "This copy cannot be read.";
/// A copy written for another project is refused by name.
const WRONG_PROJECT: &str = "This copy belongs to a different project; it was not restored.";
/// Why a previous-version file whose bytes do not parse cannot be restored.
const BACKUP_UNREADABLE: &str = "The previous version cannot be read";

/// Tests use the scratch profile even when they inherit a recovery override.
pub fn app_root() -> PathBuf {
    if cfg!(test) || oc_audio::private_fs::running_under_test() {
        return private_fs::config_dir().join("recovery");
    }
    std::env::var_os("OPENCOMPOSE_RECOVERY_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| private_fs::config_dir().join("recovery"))
}

#[derive(Debug, Clone, Copy, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
/// Kind of recovery copy.
pub enum RecoveryKind {
    /// A copy written by the autosave timer.
    Recovery,
    /// The content the last durable write replaced, kept beside the project.
    Backup,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
/// One recovery or backup copy.
pub struct RecoveryEntry {
    pub kind: RecoveryKind,
    pub path: String,
    pub project_name: String,
    /// Copy stamp in Unix milliseconds. It is monotonic per directory, so a
    /// backwards clock step cannot reorder copies.
    pub saved_at_ms: u64,
    pub size: u64,
    pub newer_than_disk: bool,
    /// Why Restore is disabled, or `None` when the copy can be restored.
    pub restore_disabled_reason: Option<String>,
}

/// A token identifying one running app session. Copies of a never-saved
/// document are keyed by it, so two open windows never share a directory.
pub fn new_session_id() -> String {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_nanos())
        .unwrap_or_default();
    format!(
        "{}-{}-{nanos}",
        std::process::id(),
        COUNTER.fetch_add(1, Ordering::Relaxed)
    )
}

fn fnv1a(bytes: &[u8]) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in bytes {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash
}

/// The canonical path, or an absolute path when the file is gone.
fn resolved(path: &Path) -> PathBuf {
    std::fs::canonicalize(path).unwrap_or_else(|_| {
        if path.is_absolute() {
            path.to_path_buf()
        } else {
            std::env::current_dir()
                .map(|dir| dir.join(path))
                .unwrap_or_else(|_| path.to_path_buf())
        }
    })
}

/// The key a pre-identity build used: FNV-1a of the canonical path.
fn legacy_key(path: &Path) -> String {
    legacy_key_resolved(&resolved(path))
}

fn legacy_key_resolved(path: &Path) -> String {
    format!("{:016x}", fnv1a(path.to_string_lossy().as_bytes()))
}

fn session_key(session: &str) -> String {
    format!("session-{:016x}", fnv1a(session.as_bytes()))
}

/// The identity key this platform offers, or `None` when it cannot be read.
fn file_identity(path: &Path) -> Option<String> {
    let meta = std::fs::metadata(resolved(path)).ok()?;
    identity_of(&meta)
}

#[cfg(unix)]
fn identity_of(meta: &std::fs::Metadata) -> Option<String> {
    use std::os::unix::fs::MetadataExt;
    Some(format!("id-{:016x}-{:016x}", meta.dev(), meta.ino()))
}

#[cfg(windows)]
fn identity_of(meta: &std::fs::Metadata) -> Option<String> {
    use std::os::windows::fs::MetadataExt;
    // The standard library exposes no file id on Windows. Creation time and
    // size survive a rename and change when a save replaces the file, which is
    // what the key needs.
    Some(format!(
        "id-{:016x}-{:016x}",
        meta.creation_time(),
        meta.file_size()
    ))
}

#[cfg(not(any(unix, windows)))]
fn identity_of(_meta: &std::fs::Metadata) -> Option<String> {
    None
}

/// Directory name for the document: the path key every per-project store
/// uses (see [`crate::project_data`]), and the session for an unsaved document.
fn copy_key(project_path: Option<&Path>, session: &str) -> String {
    match project_path {
        Some(path) => crate::project_data::path_key(path),
        None => session_key(session),
    }
}

/// Directories that may hold this document's copies: its path key, then the
/// keys earlier builds wrote, the file identity and the FNV-1a path hash, so
/// copies written by those builds are still found and cleared. An unsaved
/// document also reads the shared legacy `untitled` directory, whose copies no
/// session can claim.
fn candidate_keys(project_path: Option<&Path>, session: &str) -> Vec<String> {
    let Some(path) = project_path else {
        return vec![session_key(session), LEGACY_UNTITLED_KEY.to_string()];
    };
    let mut keys = vec![copy_key(Some(path), session)];
    keys.extend(file_identity(path));
    keys.push(legacy_key(path));
    let mut seen = std::collections::HashSet::new();
    keys.retain(|key| seen.insert(key.clone()));
    keys
}

fn file_name(saved_at_ms: u64, key: &str) -> String {
    format!("{saved_at_ms:013}-{key}.ocp")
}

/// `(saved_at_ms, key)` from a copy's file name.
fn parse_file_name(name: &str) -> Option<(u64, &str)> {
    let stem = name.strip_suffix(".ocp")?;
    let (stamp, key) = stem.split_once('-')?;
    Some((stamp.parse().ok()?, key))
}

fn copy_stamp(name: &std::ffi::OsStr, key: &str) -> Option<u64> {
    let (stamp, owner) = parse_file_name(name.to_str()?)?;
    (owner == key).then_some(stamp)
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_millis() as u64)
        .unwrap_or_default()
}

/// Timestamp of the saved project, when it exists.
fn file_stamp(project_path: Option<&Path>) -> Option<u64> {
    let meta = std::fs::metadata(project_path?).ok()?;
    let modified = meta.modified().ok()?;
    Some(modified.duration_since(UNIX_EPOCH).ok()?.as_millis() as u64)
}

fn digest(source: &str) -> u64 {
    fnv1a(source.as_bytes())
}

fn owner_path(root: &Path, key: &str) -> PathBuf {
    root.join(format!("{key}{OWNER_SUFFIX}"))
}

/// The owner marker: the project path and the content SHA-256 of its file
/// when the marker was written, so copies follow a file renamed outside the
/// app. An earlier build wrote the bare path as text; that form still reads.
#[derive(serde::Serialize, serde::Deserialize)]
struct Owner {
    path: PathBuf,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    sha256: Option<String>,
}

fn read_owner_marker(root: &Path, key: &str) -> Option<Owner> {
    let marker = owner_path(root, key);
    if !marker.symlink_metadata().ok()?.is_file() {
        return None;
    }
    let text = std::fs::read_to_string(marker).ok()?;
    if let Ok(owner) = serde_json::from_str::<Owner>(&text) {
        return Some(owner);
    }
    let text = text.trim();
    (!text.is_empty()).then(|| Owner {
        path: PathBuf::from(text),
        sha256: None,
    })
}

fn read_owner(root: &Path, key: &str) -> Option<PathBuf> {
    read_owner_marker(root, key).map(|owner| owner.path)
}

fn write_owner(root: &Path, key: &str, project_path: &Path) {
    let owner = Owner {
        path: resolved(project_path),
        sha256: crate::project_data::content_sha256(project_path),
    };
    if let Ok(bytes) = serde_json::to_vec(&owner) {
        let _ = private_fs::write_atomic(&owner_path(root, key), &bytes);
    }
}

/// Move the copies under `from_key` to `to_path`'s key, renaming each copy so
/// its name carries the new key. Each copy moves on its own, so a failure
/// leaves the unmoved ones under their source key.
fn rekey(root: &Path, from_key: &str, to_path: &Path) -> std::io::Result<()> {
    let to_key = copy_key(Some(to_path), "");
    if from_key == to_key {
        return Ok(());
    }
    let from = root.join(from_key);
    let to = root.join(&to_key);
    // A directory under the destination key whose owner names another file
    // describes copies this project must not list.
    if read_owner(root, &to_key).is_some_and(|owner| owner != resolved(to_path)) {
        std::fs::remove_dir_all(&to)?;
        let _ = std::fs::remove_file(owner_path(root, &to_key));
    }
    private_fs::ensure_dir(&to)?;
    // Several candidate keys can hold copies of one file. Their copies merge
    // into the destination instead of each key replacing the one before.
    let mut unknown = false;
    for entry in std::fs::read_dir(&from)?.filter_map(Result::ok) {
        let name = entry.file_name();
        let Some(stamp) = copy_stamp(&name, from_key)
            .filter(|_| entry.file_type().is_ok_and(|kind| kind.is_file()))
        else {
            unknown = true;
            continue;
        };
        let target = to.join(file_name(stamp, &to_key));
        if target.exists() {
            // The same stamp names the same copy; keep the one already moved.
            let _ = std::fs::remove_file(entry.path());
        } else {
            std::fs::rename(entry.path(), &target)?;
        }
    }
    // Keep a source directory that still holds something this module did not
    // write; removing it would delete a file it cannot name.
    if !unknown && std::fs::remove_dir(&from).is_ok() {
        let _ = std::fs::remove_file(owner_path(root, from_key));
    }
    write_owner(root, &to_key, to_path);
    Ok(())
}

/// Read only the eligible recovery folders for this move. Listing the UI's
/// recovery entries would also refresh owner markers and sweep other projects.
/// The project lock is held, but no document lock is held while reading.
pub(crate) fn visit_move_copies(
    root: &Path,
    from: &Path,
    mut visit: impl FnMut(&[u8]),
) -> Result<(), String> {
    use crate::project_ownership::{open_directory_handle, project_source_limit};
    use oc_audio::bounded_file::BoundedRegularFile;

    let failure = |error: std::io::Error| format!("Cannot inspect recovery copies: {error}");
    for key in candidate_keys(Some(from), "") {
        let directory = root.join(&key);
        match directory.symlink_metadata() {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(e) => return Err(failure(e)),
            Ok(meta) if !meta.is_dir() => return Err("Invalid recovery directory.".into()),
            Ok(_) => (),
        }
        if read_owner(root, &key)
            .is_some_and(|owner| owner != crate::project_data::canonical_path(from))
        {
            return Err(WRONG_PROJECT.into());
        }
        let pin = open_directory_handle(&directory).ok_or("Cannot open recovery directory.")?;
        let mut remaining = MAX_COPIES;
        for entry in std::fs::read_dir(&directory).map_err(failure)? {
            let entry = entry.map_err(failure)?;
            let name = entry.file_name();
            if copy_stamp(&name, &key).is_none() {
                continue;
            }
            remaining = remaining
                .checked_sub(1)
                .ok_or("Recovery copy limit exceeded.")?;
            let file = BoundedRegularFile::open_beneath_directory(
                &directory,
                &pin,
                Path::new(&name),
                project_source_limit(),
            )
            .map_err(|_| "Cannot safely open a recovery copy before moving the project.")?;
            visit(&file.read()?);
        }
    }
    Ok(())
}

/// Give a project's copies to its new path, for Move Project.
pub(crate) fn relocate_copies(root: &Path, from: &Path, to: &Path) {
    for key in candidate_keys(Some(from), "") {
        if root
            .join(&key)
            .symlink_metadata()
            .is_ok_and(|meta| meta.is_dir())
            && read_owner(root, &key)
                .is_none_or(|owner| owner == crate::project_data::canonical_path(from))
            && let Err(error) = rekey(root, &key, to)
        {
            log::warn!("[recovery] the copies of {} stay: {error}", from.display());
        }
    }
}

/// Keys whose owner marker names `project_path`. A save clears these too: an
/// earlier build keyed copies by file identity, which an atomic replace
/// changes.
fn owned_keys(root: &Path, project_path: &Path) -> Vec<String> {
    let wanted = resolved(project_path);
    let Ok(read_dir) = std::fs::read_dir(root) else {
        return Vec::new();
    };
    read_dir
        .filter_map(Result::ok)
        .filter_map(|entry| entry.file_name().to_str().map(str::to_owned))
        .filter_map(|name| name.strip_suffix(OWNER_SUFFIX).map(str::to_owned))
        .filter(|key| read_owner(root, key).is_some_and(|owner| owner == wanted))
        .collect()
}

/// The next copy stamp: above every existing stamp and above the wall clock,
/// so a backwards step cannot make a new copy older than an existing one.
fn next_stamp(directory: &Path, key: &str, wall_ms: u64) -> u64 {
    let newest = std::fs::read_dir(directory)
        .ok()
        .into_iter()
        .flatten()
        .filter_map(Result::ok)
        .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_file()))
        .filter_map(|entry| {
            let name = entry.file_name();
            let (stamp, name_key) = parse_file_name(name.to_str()?)?;
            (name_key == key).then_some(stamp)
        })
        .max()
        .unwrap_or(0);
    newest.saturating_add(1).max(wall_ms)
}

/// Keep the newest `MAX_COPIES` copies for `key`, removing the rest.
fn prune(directory: &Path, key: &str) {
    let Ok(read_dir) = std::fs::read_dir(directory) else {
        return;
    };
    let mut copies: Vec<(u64, PathBuf)> = read_dir
        .filter_map(Result::ok)
        .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_file()))
        .filter_map(|entry| {
            let name = entry.file_name();
            let (stamp, name_key) = parse_file_name(name.to_str()?)?;
            (name_key == key).then_some((stamp, entry.path()))
        })
        .collect();
    copies.sort_by_key(|(stamp, _)| *stamp);
    let remove = copies.len().saturating_sub(MAX_COPIES);
    for (_, path) in copies.into_iter().take(remove) {
        let _ = std::fs::remove_file(path);
    }
}

/// Write one recovery copy and enforce the retention bound. The write is
/// atomic: a failure leaves no partial copy and keeps earlier copies intact.
pub fn write_copy(
    root: &Path,
    project_path: Option<&Path>,
    project_name: Option<&str>,
    session: &str,
    source: &str,
    saved_at_ms: u64,
) -> Result<RecoveryEntry, String> {
    let key = copy_key(project_path, session);
    let directory = root.join(&key);
    if let Some(path) = project_path {
        write_owner(root, &key, path);
    }
    let saved_at_ms = next_stamp(&directory, &key, saved_at_ms);
    let path = directory.join(file_name(saved_at_ms, &key));
    private_fs::write_atomic(&path, source.as_bytes())
        .map_err(|error| format!("Could not write the recovery copy: {error}"))?;
    prune(&directory, &key);
    Ok(RecoveryEntry {
        kind: RecoveryKind::Recovery,
        path: path.display().to_string(),
        project_name: project_name.unwrap_or(UNTITLED_NAME).to_string(),
        saved_at_ms,
        size: source.len() as u64,
        newer_than_disk: true,
        restore_disabled_reason: None,
    })
}

/// Every recovery copy of `project_path`, newest first. A missing directory is
/// an empty list, not an error.
#[cfg(test)]
pub fn list_copies(
    root: &Path,
    project_path: Option<&Path>,
    session: &str,
) -> Result<Vec<RecoveryEntry>, String> {
    copies_for(root, project_path, session, false)
}

fn recovery_title(source: &str, clips: bool) -> Result<Option<String>, String> {
    if clips {
        return crate::state::clip_document::Candidate::parse(source.into())
            .map(|candidate| candidate.document.project.name)
            .map_err(|e| e.message);
    }
    oc_dsl::parse(source)
        .map(|p| p.name)
        .map_err(|e| e.to_string())
}

fn recovery_source(path: &Path) -> Result<String, String> {
    let limit = oc_dsl::source_map::SourceLimits::default()
        .document
        .max_encoded_bytes;
    String::from_utf8(oc_audio::bounded_file::read_regular_state_file(
        path, limit,
    )?)
    .map_err(|e| e.to_string())
}
fn copies_for(
    root: &Path,
    project_path: Option<&Path>,
    session: &str,
    clips: bool,
) -> Result<Vec<RecoveryEntry>, String> {
    let keys = candidate_keys(project_path, session);
    if let Some(path) = project_path {
        // Refresh the markers so the sweep does not later mistake a live
        // project for an orphan.
        for key in &keys {
            if root.join(key).is_dir() {
                write_owner(root, key, path);
            }
        }
    }
    sweep_except(
        root,
        SystemTime::now(),
        &keys,
        Sweep::listing(crate::project_data::OwnerAccess::BACKGROUND),
    );
    let stamp = file_stamp(project_path);
    let mut entries = Vec::new();
    for key in &keys {
        let directory = root.join(key);
        let read_dir = match std::fs::read_dir(&directory) {
            Ok(read_dir) => read_dir,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(error) => return Err(format!("Could not list recovery copies: {error}")),
        };
        for entry in read_dir.filter_map(Result::ok) {
            if !entry.file_type().is_ok_and(|kind| kind.is_file()) {
                continue;
            }
            let name = entry.file_name();
            let Some(saved_at_ms) = copy_stamp(&name, key) else {
                continue;
            };
            let path = entry.path();
            let size = entry.metadata().map(|meta| meta.len()).unwrap_or(0);
            let source = recovery_source(&path).ok();
            let parsed = source
                .as_deref()
                .and_then(|text| recovery_title(text, clips).ok());
            let newer_than_disk = stamp.is_none_or(|stamp| saved_at_ms > stamp);
            let project_name = parsed
                .as_ref()
                .cloned()
                .flatten()
                .unwrap_or_else(|| name.to_string_lossy().into_owned());
            let restore_disabled_reason = if source.is_none() || parsed.is_none() {
                Some(UNREADABLE.to_string())
            } else if !newer_than_disk {
                Some(OLDER_THAN_FILE.to_string())
            } else {
                None
            };
            entries.push(RecoveryEntry {
                kind: RecoveryKind::Recovery,
                path: path.display().to_string(),
                project_name,
                saved_at_ms,
                size,
                newer_than_disk,
                restore_disabled_reason,
            });
        }
    }
    entries.sort_by_key(|entry| std::cmp::Reverse(entry.saved_at_ms));
    Ok(entries)
}

/// The content the last durable write replaced, as a recovery entry. `None`
/// when the project has no path or keeps no previous version.
fn backup_entry(project_path: Option<&Path>, clips: bool) -> Option<RecoveryEntry> {
    let project_path = project_path?;
    let path = crate::project_persist::backup_path(project_path);
    let meta = std::fs::metadata(&path).ok()?;
    if !meta.is_file() {
        return None;
    }
    let saved_at_ms = meta
        .modified()
        .ok()
        .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
        .map(|duration| duration.as_millis() as u64)
        .unwrap_or_default();
    let source = recovery_source(&path).ok();
    let parsed = source
        .as_deref()
        .and_then(|text| recovery_title(text, clips).ok());
    let project_name = parsed
        .as_ref()
        .cloned()
        .flatten()
        .or_else(|| {
            project_path
                .file_stem()
                .map(|stem| stem.to_string_lossy().into_owned())
        })
        .unwrap_or_else(|| UNTITLED_NAME.to_string());
    let restore_disabled_reason = match source {
        // A backup that cannot be read is still listed: ignoring it would hide
        // the only copy of the previous version.
        None => Some(format!("{BACKUP_UNREADABLE}: the file could not be read.")),
        Some(text) => recovery_title(&text, clips)
            .err()
            .map(|error| format!("{BACKUP_UNREADABLE}: {error}")),
    };
    Some(RecoveryEntry {
        kind: RecoveryKind::Backup,
        path: path.display().to_string(),
        project_name,
        saved_at_ms,
        size: meta.len(),
        newer_than_disk: false,
        restore_disabled_reason,
    })
}

/// Every copy of `project_path` plus its previous version, newest first.
#[cfg(test)]
pub fn list_entries(
    root: &Path,
    project_path: Option<&Path>,
    session: &str,
) -> Result<Vec<RecoveryEntry>, String> {
    entries_for(root, project_path, session, false)
}
fn entries_for(
    root: &Path,
    project_path: Option<&Path>,
    session: &str,
    clips: bool,
) -> Result<Vec<RecoveryEntry>, String> {
    let mut entries = copies_for(root, project_path, session, clips)?;
    entries.extend(backup_entry(project_path, clips));
    entries.sort_by_key(|entry| std::cmp::Reverse(entry.saved_at_ms));
    Ok(entries)
}

/// The override can point at a directory shared with unrelated files.
/// Include both current keys and the legacy path, identity and untitled keys.
fn recovery_key(key: &str) -> bool {
    use crate::project_data::is_path_key;
    key == LEGACY_UNTITLED_KEY
        || is_path_key(key)
        || key.strip_prefix("session-").is_some_and(is_path_key)
        || key
            .strip_prefix("id-")
            .and_then(|id| id.split_once('-'))
            .is_some_and(|(first, second)| is_path_key(first) && is_path_key(second))
}

/// A directory is safe to sweep only if every entry is a recognized copy.
fn newest_copy(directory: &Path) -> Option<SystemTime> {
    let key = directory.file_name()?.to_str()?;
    let meta = directory.symlink_metadata().ok()?;
    if !meta.is_dir() || !recovery_key(key) {
        return None;
    }
    let mut newest = meta.modified().ok()?;
    let mut found = false;
    for entry in std::fs::read_dir(directory).ok()? {
        let entry = entry.ok()?;
        if !entry.file_type().ok()?.is_file()
            || parse_file_name(entry.file_name().to_str()?)?.1 != key
        {
            return None;
        }
        found = true;
        newest = newest.max(entry.metadata().ok()?.modified().ok()?);
    }
    found.then_some(newest)
}

enum Sweep {
    Listing,
    UnmarkedOnly,
}

impl Sweep {
    fn listing(access: crate::project_data::OwnerAccess) -> Self {
        // A request to list this document does not authorize probing other
        // owners. Skip them before even deriving their canonical lock key.
        access
            .inspect(|| Self::Listing)
            .unwrap_or(Self::UnmarkedOnly)
    }
}

/// Startup checks marked copies under the same lock as the owner's history.
/// Its second pass must never remove a recovery skipped by that check.
pub fn sweep_unmarked(root: &Path, now: SystemTime, open: Option<&Path>) {
    let keep = open
        .map(|path| candidate_keys(Some(path), ""))
        .unwrap_or_default();
    sweep_except(root, now, &keep, Sweep::UnmarkedOnly);
}

/// One directory of recovery copies, for the Storage page.
#[derive(Debug, Clone)]
pub struct StoredCopies {
    pub key: String,
    /// The project the owner marker names; absent for an untitled document
    /// and for a directory an earlier build left without a marker.
    pub path: Option<PathBuf>,
    pub files: usize,
    pub bytes: u64,
    pub touched: Option<SystemTime>,
}

/// Every directory of recovery copies under `root`.
pub fn stored(root: &Path) -> Vec<StoredCopies> {
    let Ok(read_dir) = std::fs::read_dir(root) else {
        return Vec::new();
    };
    read_dir
        .filter_map(Result::ok)
        .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_dir()))
        .filter_map(|entry| {
            let key = entry.file_name().to_str()?.to_owned();
            if !recovery_key(&key) {
                return None;
            }
            let files = std::fs::read_dir(entry.path())
                .map(|read| read.filter_map(Result::ok).count())
                .unwrap_or(0);
            Some(StoredCopies {
                path: read_owner(root, &key),
                files,
                bytes: crate::project_data::dir_bytes(&entry.path()),
                touched: newest_copy(&entry.path()),
                key,
            })
        })
        .collect()
}

/// Remove one directory of recovery copies and its owner marker.
pub fn remove_stored(
    root: &Path,
    key: &str,
    owner: &Path,
    sweep_time: Option<SystemTime>,
) -> Result<(), String> {
    if !recovery_key(key) {
        return Err("not a recovery directory".into());
    }
    if read_owner(root, key).as_deref() != Some(owner) {
        return Err("Cannot confirm the owner of these recovery copies.".into());
    }
    if !eligible(&root.join(key), sweep_time) {
        return Err("The recovery copies changed during cleanup.".into());
    }
    match std::fs::remove_dir_all(root.join(key)) {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(format!("Could not remove recovery copies: {error}")),
    }
    let _ = std::fs::remove_file(owner_path(root, key));
    Ok(())
}

/// A legacy identity can expire after a save. Compare it only against a
/// confirmed regular file at the recorded location, using one metadata read.
fn orphaned(owner: &Path, key: &str) -> bool {
    let meta = match owner.symlink_metadata() {
        Ok(meta) => meta,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return crate::project_data::is_gone(owner);
        }
        Err(_) => return false,
    };
    if !meta.is_file() || owner.canonicalize().as_deref().ok() != Some(owner) {
        return false;
    }
    if key.starts_with("id-") {
        return identity_of(&meta).is_some_and(|id| id != key);
    }
    key != crate::project_data::canonical_key(owner) && key != legacy_key_resolved(owner)
}

fn eligible(directory: &Path, sweep_time: Option<SystemTime>) -> bool {
    newest_copy(directory).is_some_and(|newest| {
        sweep_time.is_none_or(|now| now.duration_since(newest).unwrap_or_default() >= ORPHAN_AGE)
    })
}

fn sweep_except(root: &Path, now: SystemTime, keep: &[String], mode: Sweep) -> Vec<PathBuf> {
    let Ok(read_dir) = std::fs::read_dir(root) else {
        return Vec::new();
    };
    let mut removed = Vec::new();
    for entry in read_dir.filter_map(Result::ok) {
        if !entry.file_type().is_ok_and(|kind| kind.is_dir()) {
            continue;
        }
        let Some(key) = entry.file_name().to_str().map(str::to_owned) else {
            continue;
        };
        if keep.contains(&key) {
            continue;
        }
        if !eligible(&entry.path(), Some(now)) {
            continue;
        }
        let _guard = match read_owner(root, &key) {
            Some(_) if matches!(mode, Sweep::UnmarkedOnly) => continue,
            Some(owner) => {
                let Ok(lock) = crate::process_lock::CleanupLock::for_key(
                    &crate::project_data::path_key(&owner),
                ) else {
                    continue;
                };
                if read_owner(root, &key).as_ref() != Some(&owner) || !orphaned(&owner, &key) {
                    continue;
                }
                Some(lock)
            }
            None => {
                // A saved project can have copies but no readable marker.
                let lock = if crate::project_data::is_path_key(&key) {
                    let Ok(lock) = crate::process_lock::CleanupLock::for_key(&key) else {
                        continue;
                    };
                    Some(lock)
                } else {
                    None
                };
                if !crate::project_data::is_gone(&owner_path(root, &key)) {
                    continue;
                }
                lock
            }
        };
        if eligible(&entry.path(), Some(now)) && std::fs::remove_dir_all(entry.path()).is_ok() {
            let _ = std::fs::remove_file(owner_path(root, &key));
            removed.push(entry.path());
        }
    }
    removed
}

fn check_copy<'a>(
    root: &Path,
    project_path: Option<&Path>,
    session: &str,
    path: &'a Path,
) -> Result<&'a Path, String> {
    let keys = candidate_keys(project_path, session);
    let name = path
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or(WRONG_PROJECT)?;
    let matches = keys.iter().any(|key| {
        let directory = root.join(key);
        path.parent() == Some(directory.as_path())
            && parse_file_name(name).is_some_and(|(_, name_key)| name_key == key)
    });
    if !matches {
        return Err(WRONG_PROJECT.to_string());
    }
    Ok(path)
}

/// Parse one copy without touching the open project. The copy is kept.
#[cfg(test)]
pub fn load_copy(
    root: &Path,
    project_path: Option<&Path>,
    session: &str,
    path: &Path,
) -> Result<oc_dsl::ast::Project, String> {
    let path = check_copy(root, project_path, session, path)?;
    let name = path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("copy");
    let source = std::fs::read_to_string(path)
        .map_err(|error| format!("Could not restore {name}: {error}. The backup is kept."))?;
    oc_dsl::parse(&source)
        .map_err(|error| format!("Could not restore {name}: {error}. The backup is kept."))
}

/// What a restore reads from the live document, captured under the lock.
///
/// The slow half later writes the safety copy and parses the copy from these
/// fields, so it needs neither the document lock nor the runtime thread.
struct RestoreRequest {
    root: PathBuf,
    /// The project file the open document belongs to; `None` when untitled.
    project_path: Option<PathBuf>,
    project_name: Option<String>,
    session: String,
    /// The document the safety copy keeps before a previous version replaces it.
    dsl_source: oc_dsl::authored::Shared<String>,
    written_version: Option<String>,
    base: crate::commands::DocumentBase,
    /// The copy to load.
    path: PathBuf,
    /// True when the copy is the project's previous version, which needs a
    /// safety copy of the current document first.
    previous: bool,
}

/// Capture what a restore needs without touching the filesystem.
fn restore_request(
    inner: &crate::state::AppStateInner,
    root: &Path,
    path: &Path,
) -> Result<RestoreRequest, String> {
    // A backup restore writes a safety copy before parsing. Neither side of a
    // preview nor a provisional batch belongs in the recovery store.
    inner.refuse_in_preview()?;
    inner.refuse_in_transaction()?;
    let project_path = inner.file_path.clone();
    let previous = project_path
        .as_deref()
        .is_some_and(|project| crate::project_persist::backup_path(project) == path);
    if !previous {
        // Refuse a path outside this project's recovery copies before reading it.
        check_copy(root, project_path.as_deref(), &inner.session_id, path)?;
    }
    Ok(RestoreRequest {
        root: root.to_path_buf(),
        project_path,
        project_name: inner.project.name.clone(),
        session: inner.session_id.clone(),
        dsl_source: inner.dsl_source.clone(),
        written_version: inner.project.ocp_version.clone(),
        base: crate::commands::DocumentBase::capture(inner),
        path: path.to_path_buf(),
        previous,
    })
}

/// Load the copy a request names and keep the current document first.
///
/// This is the slow half: a safety copy with fsync, then a read and a parse. It
/// runs without the document lock, so a restore does not stall the editor,
/// the meters or the transport. The caller re-checks the revision before it
/// replaces the document.
fn restore_source(request: &RestoreRequest) -> Result<String, String> {
    let name = request
        .path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("copy");
    if request.previous {
        let project_path = request
            .project_path
            .as_deref()
            .ok_or_else(|| "the previous version has no project file".to_string())?;
        write_copy(
            &request.root,
            Some(project_path),
            request.project_name.as_deref(),
            &request.session,
            &request.dsl_source,
            now_ms(),
        )
        .map_err(|error| {
            let reason =
                format!("Could not keep the current project before restoring {name}: {error}");
            log::error!("autosave: {reason}");
            reason
        })?;
    }
    recovery_source(&request.path)
        .map_err(|error| format!("Could not restore {name}: {error}. The backup is kept."))
}

fn load_restore(
    request: &RestoreRequest,
) -> Result<(oc_dsl::ast::Project, crate::commands::ProjectText), String> {
    let (mut project, mut text) = crate::commands::parse_project_source(restore_source(request)?)
        .map_err(|error| {
        format!(
            "Could not restore {}: {error}. The backup is kept.",
            request.path.display()
        )
    })?;
    if project.ocp_version.is_none()
        && let Some(written) = request.written_version.as_deref()
        && oc_dsl::version::resolve(None)
            .ok()
            .map(|version| version.number())
            == Some(written)
        && let Some(header) = crate::project_persist::PreparedHeader::new(&text.source, None, None)?
    {
        project.ocp_version = Some(header.version.to_owned());
        text.parsed.ocp_version.clone_from(&project.ocp_version);
        text.source = header.source;
        text.score_map = header.score_map;
    }
    oc_dsl::version::check_edit(
        request.written_version.as_deref(),
        project.ocp_version.as_deref(),
    )
    .map_err(|error| error.to_string())?;
    Ok((project, text))
}

/// Delete one copy; the caller confirms with the user first.
pub fn discard_copy(
    root: &Path,
    project_path: Option<&Path>,
    session: &str,
    path: &Path,
) -> Result<(), String> {
    let path = check_copy(root, project_path, session, path)?;
    std::fs::remove_file(path)
        .map_err(|error| format!("Could not discard {}: {error}", path.display()))
}

/// Remove every copy of a project. A clean save makes them obsolete, so the
/// save path calls this after it publishes the project file. A save replaces
/// the file by rename, so the directories the old identities left behind are
/// cleared through their owner markers too.
pub fn clear_project(
    root: &Path,
    project_path: Option<&Path>,
    session: &str,
) -> Result<(), String> {
    let mut keys = candidate_keys(project_path, session);
    if let Some(path) = project_path {
        keys.extend(owned_keys(root, path));
    }
    keys.sort();
    keys.dedup();
    for key in keys {
        let directory = root.join(&key);
        match std::fs::remove_dir_all(&directory) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(format!("Could not clear recovery copies: {error}")),
        }
        let _ = std::fs::remove_file(owner_path(root, &key));
    }
    Ok(())
}

/// A clean save also clears copies made while the project was untitled: this
/// session's directory and the shared directory the pre-identity build used.
pub fn clear_saved(
    root: &Path,
    saved_path: &Path,
    was_untitled: bool,
    session: &str,
) -> Result<(), String> {
    clear_project(root, Some(saved_path), session)?;
    if was_untitled {
        clear_project(root, None, session)?;
    }
    Ok(())
}

/// Write a copy of the open dirty project now. The caller owns the project
/// lock; this never changes the dirty flag, the undo stack or the audio graph.
fn write_current(
    inner: &mut crate::state::AppStateInner,
    root: &Path,
    saved_at_ms: u64,
) -> Result<PathBuf, String> {
    let entry = write_copy(
        root,
        inner.file_path.as_deref(),
        inner.project.name.as_deref(),
        &inner.session_id,
        &inner.dsl_source,
        saved_at_ms,
    )?;
    inner.autosave_digest = digest(&inner.dsl_source);
    Ok(PathBuf::from(entry.path))
}

/// One timer tick. The first dirty tick starts the interval; later ticks write
/// when it has elapsed. Returns `None` when nothing was written.
pub fn tick(
    inner: &mut crate::state::AppStateInner,
    root: &Path,
    now: Instant,
    saved_at_ms: u64,
) -> Result<Option<PathBuf>, String> {
    // The timer releases the lock between its due check and this write.
    if !inner.dirty || inner.transaction.is_some() || inner.previewing() {
        return Ok(None);
    }
    let Some(started) = inner.autosave_at else {
        inner.autosave_at = Some(now);
        return Ok(None);
    };
    if now.saturating_duration_since(started) < INTERVAL {
        return Ok(None);
    }
    inner.autosave_at = Some(now);
    if inner.autosave_digest == digest(&inner.dsl_source) {
        // Unchanged bytes: the newest copy already holds this state.
        return Ok(None);
    }
    write_current(inner, root, saved_at_ms).map(Some)
}

/// Write a recovery copy for the current document, ignoring errors. Used after
/// an agent edit, where a killed process would otherwise lose the turn's work
/// between two timer ticks.
pub(crate) fn flush_dirty(inner: &mut crate::state::AppStateInner) -> Option<PathBuf> {
    if cfg!(test) && std::env::var_os("OPENCOMPOSE_RECOVERY_DIR").is_none() {
        return None;
    }
    if !inner.dirty || inner.transaction.is_some() || inner.previewing() {
        return None;
    }
    if inner.autosave_digest == digest(&inner.dsl_source) {
        return None;
    }
    let saved_at = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_millis() as u64)
        .unwrap_or(0);
    write_current(inner, &app_root(), saved_at).ok()
}

/// Write a copy now, regardless of the interval. Used before a render or a
/// project replacement, where losing the current state would hurt most.
pub fn save_now(state: &AppState) -> Result<Option<PathBuf>, String> {
    if cfg!(test) && std::env::var_os("OPENCOMPOSE_RECOVERY_DIR").is_none() {
        // A command test must not write into the operator's home directory.
        return Ok(None);
    }
    let mut inner = state.lock_inner();
    // A preview holds a proposal, not the document; never write it as recovery.
    if !inner.dirty || inner.transaction.is_some() || inner.previewing() {
        return Ok(None);
    }
    inner.autosave_at = Some(Instant::now());
    if inner.autosave_digest == digest(&inner.dsl_source) {
        return Ok(None);
    }
    write_current(&mut inner, &app_root(), now_ms()).map(Some)
}

/// Start the background writer. It wakes once a second and does nothing until
/// the project has been dirty for the interval.
pub fn spawn(app: tauri::AppHandle) {
    let spawned = std::thread::Builder::new()
        .name("autosave".into())
        .spawn(move || {
            loop {
                std::thread::sleep(Duration::from_secs(1));
                let Some(state) = app.try_state::<AppState>() else {
                    continue;
                };
                let due = {
                    let inner = state.lock_inner();
                    inner.dirty && inner.transaction.is_none() && !inner.previewing()
                };
                if due {
                    let mut inner = state.lock_inner();
                    if let Err(error) = tick(&mut inner, &app_root(), Instant::now(), now_ms()) {
                        log::warn!("autosave: {error}");
                    }
                }
                // The edit history on disk catches up once a second.
                let history_due = state.lock_inner().history_due();
                if history_due {
                    state.lock_inner().sync_history();
                }
            }
        });
    if let Err(error) = spawned {
        log::warn!("autosave thread not started: {error}");
    }
}

#[tauri::command]
pub fn list_recoveries(state: State<'_, AppState>) -> Result<Vec<RecoveryEntry>, String> {
    let inner = state.lock_inner();
    entries_for(
        &app_root(),
        inner.file_path.as_deref(),
        &inner.session_id,
        inner.authored.is_some(),
    )
}

#[tauri::command]
pub fn discard_recovery(path: String, state: State<'_, AppState>) -> Result<(), String> {
    let inner = state.lock_inner();
    discard_copy(
        &app_root(),
        inner.file_path.as_deref(),
        &inner.session_id,
        Path::new(&path),
    )
}

/// A newer accepted load supersedes this recovery even before it publishes
/// a new revision. Keep the gate through installation, in the same order as
/// project replacement. Save As can also change the path without an edit.
fn commit_clip_recovery(
    state: &AppState,
    load_epoch: u64,
    request: &RestoreRequest,
    next: crate::state::clip_document::Candidate,
) -> Result<crate::commands::ProjectSnapshot, String> {
    let current = state
        .project_load_epoch
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    if *current != load_epoch {
        return Err("Project load superseded by a newer request".into());
    }
    let mut inner = state.lock_inner();
    if inner.file_path != request.project_path {
        return Err(WRONG_PROJECT.into());
    }
    request.base.check_open(&inner)?;
    inner.commit_clip(
        next,
        crate::state::UndoEdit::new("Restore clip document", crate::state::UndoScope::Project),
        request.base.revision,
        None,
    )?;
    let mut snapshot = crate::commands::snapshot(&inner);
    snapshot.restored_from = Some(request.path.display().to_string());
    Ok(snapshot)
}

/// Restore a clip document as one undoable edit. Score projects use the
/// replacement path. Only a save retires the recovery copy.
#[tauri::command]
pub async fn restore_recovery(
    path: String,
    base: Option<crate::commands::DocumentBase>,
    app: tauri::AppHandle,
    state: State<'_, AppState>,
) -> Result<crate::commands::ProjectSnapshot, String> {
    let admitted =
        crate::commands::DocumentBase::admit_open(&state, base, base.map(|base| base.revision))?;
    let load_epoch = crate::commands::begin_project_load(&state);
    let (request, clips) = {
        let inner = state.lock_inner();
        admitted.check_open(&inner)?;
        (
            restore_request(&inner, &app_root(), Path::new(&path))?,
            inner
                .authored
                .as_ref()
                .map(|document| inner.undo.clip_predecessor(document, &inner.dsl_source)),
        )
    };
    if let Some(predecessor) = clips {
        let (request, next) = crate::commands::shared::run_blocking(move || {
            let next = crate::state::clip_document::Candidate::recover(
                restore_source(&request)?,
                predecessor.as_deref(),
            )
            .map_err(|e| e.message)?
            .retain_saved_header(request.written_version.as_deref())?;
            Ok((request, next))
        })
        .await?;
        return commit_clip_recovery(&state, load_epoch, &request, next);
    }
    // The safety copy and the parse run on the blocking pool without the
    // document lock; only the capture above and the check below take it.
    let (project, text, request) = crate::commands::shared::run_blocking(move || {
        let (project, text) = load_restore(&request)?;
        Ok::<_, String>((project, text, request))
    })
    .await?;
    // An edit that landed while the copy loaded belongs to the current
    // document; replacing it would drop the edit without publishing it.
    {
        let mut inner = state.lock_inner();
        request.base.check_open(&inner)?;
        if request.previous {
            // The safety copy holds this document, so neither the timer nor the
            // replacement's own pre-load copy has anything newer to add.
            inner.autosave_digest = digest(&request.dsl_source);
        }
    }
    let project_path = request.project_path.clone();
    // Recovery's dirty flag is committed under the same load token, never in
    // an unguarded post-await write to whichever project is now current.
    let mut snapshot = crate::commands::restore_project_on_main_thread(
        app.clone(),
        project,
        text,
        project_path,
        load_epoch,
        request.base,
    )
    .await?;
    snapshot.restored_from = Some(path);
    // A recovered document is on screen; warm the graph behind the response.
    crate::commands::warm_preload_later(&app, snapshot.revision);
    Ok(snapshot)
}

#[cfg(test)]
mod tests {
    use super::*;
    use oc_dsl::ast::Project;
    use std::sync::atomic::{AtomicU64, Ordering};

    static FIXTURE_ID: AtomicU64 = AtomicU64::new(0);

    fn sweep(root: &Path, now: SystemTime) -> Vec<PathBuf> {
        sweep_except(root, now, &[], Sweep::Listing)
    }

    struct Fixture(PathBuf);

    impl Fixture {
        fn new() -> Self {
            let root = std::env::temp_dir().join(format!(
                "ocp-recovery-{}-{}-{}",
                std::process::id(),
                FIXTURE_ID.fetch_add(1, Ordering::Relaxed),
                now_ms()
            ));
            std::fs::create_dir_all(&root).unwrap();
            Self(root)
        }

        /// A saved project file with a known mtime.
        fn project(&self, name: &str) -> (PathBuf, Project, String) {
            let path = self.0.join(format!("{name}.ocp"));
            let project = oc_dsl::parse(&format!(
                "@project \"{name}\"\n  tempo: 120\n  time_signature: 4/4\n"
            ))
            .unwrap();
            let source = oc_dsl::serialize(&project);
            std::fs::write(&path, &source).unwrap();
            (path, project, source)
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn inner_for(project: &Project, source: &str, path: &Path) -> crate::state::AppStateInner {
        let state = AppState::new();
        let mut inner = state.into_test_inner();
        inner.project = project.clone();
        inner.dsl_source = source.to_string().into();
        inner.file_path = Some(path.to_path_buf());
        inner.dirty = true;
        inner
    }

    /// The synchronous restore the command splits into capture and load.
    fn restore_document(
        inner: &mut crate::state::AppStateInner,
        root: &Path,
        path: &Path,
    ) -> Result<(Project, String), String> {
        let request = restore_request(inner, root, path)?;
        let (project, _) = load_restore(&request)?;
        if request.previous {
            inner.autosave_digest = digest(&request.dsl_source);
        }
        Ok((project, path.display().to_string()))
    }

    #[test]
    fn move_reads_only_owned_recovery_rows_and_limits_their_count() {
        let fixture = Fixture::new();
        let (from, _, _) = fixture.project("source");
        let (other, _, _) = fixture.project("other");
        let key = copy_key(Some(&from), "");
        let dir = fixture.0.join(&key);
        std::fs::create_dir(&dir).unwrap();
        std::fs::write(dir.join(file_name(42, "foreign")), b"unrelated").unwrap();
        for stamp in 0..MAX_COPIES {
            std::fs::write(dir.join(file_name(stamp as u64, &key)), b"valid").unwrap();
        }
        let read = || {
            let mut count = 0;
            visit_move_copies(&fixture.0, &from, |bytes| {
                assert_eq!(bytes, b"valid");
                count += 1;
            })?;
            Ok::<_, String>(count)
        };
        assert_eq!(read().unwrap(), MAX_COPIES);
        write_owner(&fixture.0, &key, &other);
        assert_eq!(read().unwrap_err(), WRONG_PROJECT);
        write_owner(&fixture.0, &key, &from);
        let extra = dir.join(file_name(MAX_COPIES as u64, &key));
        std::fs::write(&extra, b"valid").unwrap();
        assert!(read().unwrap_err().contains("limit"));
        std::fs::remove_file(&extra).unwrap();
        #[cfg(unix)]
        {
            let path = dir.join(file_name(0, &key));
            std::fs::remove_file(&path).unwrap();
            std::os::unix::fs::symlink(&other, &path).unwrap();
            assert!(read().is_err());
            std::fs::remove_file(path).unwrap();
        }
        let dest = fixture.0.join("moved.ocp");
        relocate_copies(&fixture.0, &from, &dest);
        assert!(dir.join(file_name(42, "foreign")).is_file());
    }

    #[test]
    fn moving_a_clip_project_keeps_samples_exclusive_to_restore_points() {
        use crate::state::clip_document::Candidate;
        use std::fs;

        let fixture = Fixture::new();
        let from = fixture.0.join("from");
        let to = fixture.0.join("to");
        fs::create_dir(&from).unwrap();
        fs::create_dir(&to).unwrap();
        let old = from.join("session.ocp");
        let new = to.join("moved.ocp");
        let document = |file: &str| {
            format!(
                "@ocp \"0.1.0\"\n@project \"Session\"\n@clip vocal | sample: \"{file}\"\n@track vox\n  clip: vocal [0 - 1]\n{}",
                match file {
                    "recovery.wav" =>
                        "@kit drums\n  pad kick | note: C2\n  layer kick | low: 1, high: 127, sample: \"kick.wav\"\n",
                    "backup.wav" =>
                        "@preset keys | source: builtin, plugin: \"builtin.sampler\", params: {sampler.sample_file: \"keys.wav\"}\n",
                    _ => "",
                }
            )
        };
        let files = [
            "current.wav",
            "recovery.wav",
            "backup.wav",
            "kick.wav",
            "keys.wav",
        ];
        for (i, file) in files.iter().enumerate() {
            fs::write(
                from.join(file),
                oc_engine::wav::mono_wav_bytes(&vec![0.1 * (i + 1) as f32; 24000], 48000).unwrap(),
            )
            .unwrap();
        }
        fs::write(&old, document(files[0])).unwrap();
        fs::write(
            crate::project_persist::backup_path(&old),
            document(files[2]),
        )
        .unwrap();
        let state = AppState::new();
        let root = app_root();
        {
            let mut inner = state.lock_inner();
            inner.audio.set_automatic_preload(false);
            crate::commands::install_clip_project(
                &mut inner,
                old.clone(),
                Candidate::parse(document(files[0])).unwrap(),
                false,
            )
            .unwrap();
        }
        let stamp = now_ms() + 60_000;
        write_copy(&root, Some(&old), None, "", &document(files[1]), stamp).unwrap();
        let copy = fixture.0.join("copy");
        fs::create_dir(&copy).unwrap();
        let mut independent = crate::commands::snapshot_for_save(
            Some(copy.join("song.ocp").display().to_string()),
            &state,
        )
        .unwrap();
        crate::commands::write_save_with_library(&mut independent, &fixture.0).unwrap();
        drop(independent);
        assert!(copy.join(files[0]).is_file());
        assert!(!copy.join(files[1]).exists());
        assert!(!copy.join(files[2]).exists());

        for missing in &files[1..] {
            let asset = from.join(missing);
            let held = fixture.0.join("held");
            fs::rename(&asset, &held).unwrap();
            let error = crate::commands::move_project_inner(&state, new.clone())
                .expect_err("an incomplete move must be refused");
            assert!(String::from(error).contains(*missing));
            assert_eq!(state.lock_inner().file_path.as_ref(), Some(&old));
            assert_eq!(fs::read_to_string(&old).unwrap(), document(files[0]));
            assert!(fs::read_dir(&to).unwrap().next().is_none());
            fs::rename(held, asset).unwrap();
        }
        crate::commands::move_project_inner(&state, new.clone()).unwrap();
        let key = copy_key(Some(&new), "");
        let moved_copy = root.join(&key).join(file_name(stamp, &key));
        let moved_backup = crate::project_persist::backup_path(&new);
        assert_eq!(fs::read_to_string(&moved_copy).unwrap(), document(files[1]));
        assert_eq!(
            fs::read_to_string(&moved_backup).unwrap(),
            document(files[2])
        );
        let hidden = fixture.0.join("unreachable");
        fs::rename(&from, &hidden).unwrap();
        for file in files {
            assert_eq!(
                fs::read(to.join(file)).unwrap(),
                fs::read(hidden.join(file)).unwrap()
            );
        }
        for (path, name) in [(moved_copy, files[1]), (moved_backup, files[2])] {
            let request = restore_request(&state.lock_inner(), &root, &path).unwrap();
            let next = Candidate::parse(restore_source(&request).unwrap()).unwrap();
            let epoch = crate::commands::begin_project_load(&state);
            let result = commit_clip_recovery(&state, epoch, &request, next).unwrap();
            assert_eq!(result.dsl_source, document(name));
            assert!(
                to.join(name).is_file(),
                "missing sample after restoring {name}"
            );
            let mut inner = state.lock_inner();
            inner.undo_step().unwrap();
            assert_eq!(inner.dsl_source, document(files[0]));
        }
    }

    #[test]
    fn clip_recovery_checks_load_order_path_and_revision_before_one_undoable_edit() {
        use crate::state::clip_document::Candidate;

        let fixture = Fixture::new();
        let state = AppState::new();
        let path = fixture.0.join("song.ocp");
        let source = "@project \"Song\"\n@clip take | sample: \"take.wav\"\n";
        let recovered = source.replace("take.wav", "another.wav");
        std::fs::write(&path, source).unwrap();
        let request = {
            let mut inner = state.lock_inner();
            inner.audio.set_automatic_preload(false);
            crate::commands::install_clip_project(
                &mut inner,
                path.clone(),
                Candidate::parse(source.into()).unwrap(),
                false,
            )
            .unwrap();
            let entry = write_copy(
                &fixture.0,
                Some(&path),
                None,
                &inner.session_id,
                &recovered,
                above_file(&path),
            )
            .unwrap();
            restore_request(&inner, &fixture.0, Path::new(&entry.path)).unwrap()
        };
        let load = || Candidate::parse(restore_source(&request).unwrap()).unwrap();
        let first = crate::commands::begin_project_load(&state);
        let next = load();
        let current = crate::commands::begin_project_load(&state);
        assert!(commit_clip_recovery(&state, first, &request, next).is_err());

        // Save As repoints the project without advancing the document revision.
        state.lock_inner().file_path = Some(fixture.0.join("elsewhere.ocp"));
        assert!(commit_clip_recovery(&state, current, &request, load()).is_err());
        {
            let mut inner = state.lock_inner();
            inner.file_path = Some(path.clone());
            assert_eq!(inner.revision, request.base.revision);
            assert_eq!(inner.dsl_source, source);
            assert!(!inner.dirty);
            assert_eq!(inner.undo.total_levels(), 0);
        }
        let result = commit_clip_recovery(&state, current, &request, load()).unwrap();
        assert_eq!(result.dsl_source, recovered);
        assert!(result.dirty);
        assert_eq!(result.restored_from.as_deref(), request.path.to_str());
        let mut inner = state.lock_inner();
        assert_eq!(inner.undo.applied_level(), 1);
        inner.undo_step().unwrap();
        assert_eq!(inner.dsl_source, source);
        assert!(!inner.dirty);
        assert!(request.path.exists());
        drop(inner);

        // Undo restores the original bytes under a distinct revision.
        assert!(commit_clip_recovery(&state, current, &request, load()).is_err());
        let mut inner = state.lock_inner();
        assert_eq!(inner.undo.applied_level(), 0);
        inner.redo_step().unwrap();
        assert_eq!(inner.dsl_source, recovered);
        assert!(inner.dirty);
        assert!(request.path.exists());
        assert_eq!(std::fs::read_to_string(path).unwrap(), source);
    }

    #[test]
    fn due_tick_and_backup_restore_exclude_preview_and_batch_content() {
        let fixture = Fixture::new();
        let (path, project, source) = fixture.project("preview");
        let backup = crate::project_persist::backup_path(&path);
        let mut inner = inner_for(&project, &source, &path);
        let start = Instant::now();
        inner.autosave_at = Some(start);
        let check = |inner: &mut crate::state::AppStateInner| {
            assert!(restore_request(inner, &fixture.0, &backup).is_err());
            assert!(
                tick(inner, &fixture.0, start + INTERVAL, 1)
                    .unwrap()
                    .is_none()
            );
            assert_eq!(inner.autosave_at, Some(start));
            assert!(
                list_copies(&fixture.0, Some(&path), &inner.session_id)
                    .unwrap()
                    .is_empty()
            );
        };
        inner.preview = Some(crate::preview::PreviewSession {
            base_project: project.clone(),
            base_dsl: source.clone(),
            proposal_project: project,
            proposal_dsl: source,
            subtree_dsl: String::new(),
            side: crate::preview::PreviewSide::Proposal,
            target_path: "project".into(),
            highlight: crate::preview::PreviewHighlight::default(),
            base_dirty: true,
        });
        check(&mut inner);
        inner.preview = None;
        inner
            .begin_transaction("Edit".into(), "agent".into())
            .unwrap();
        check(&mut inner);
    }

    #[test]
    fn dirty_project_writes_one_copy_after_the_interval_and_clean_does_not() {
        let fixture = Fixture::new();
        let (path, project, source) = fixture.project("dirty");
        let mut inner = inner_for(&project, &source, &path);
        let session = inner.session_id.clone();
        let start = Instant::now();

        assert!(
            tick(&mut inner, &fixture.0, start, 1_000)
                .unwrap()
                .is_none(),
            "first tick only starts the interval"
        );
        assert!(
            tick(
                &mut inner,
                &fixture.0,
                start + Duration::from_secs(59),
                1_059
            )
            .unwrap()
            .is_none()
        );
        let written = tick(&mut inner, &fixture.0, start + INTERVAL, 1_060)
            .unwrap()
            .expect("copy at the interval");
        let loaded = oc_dsl::parse(&std::fs::read_to_string(&written).unwrap()).unwrap();
        assert_eq!(loaded, project, "the copy loads back to an equal project");
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            source,
            "the user's file is untouched"
        );
        assert!(
            written.starts_with(fixture.0.join(copy_key(Some(&path), &session))),
            "copy lives in the recovery store"
        );

        // A clean project writes nothing, however long the timer runs.
        inner.dirty = false;
        assert!(
            tick(
                &mut inner,
                &fixture.0,
                start + Duration::from_secs(3_600),
                3_600_000
            )
            .unwrap()
            .is_none()
        );
        assert_eq!(
            list_copies(&fixture.0, Some(&path), &session)
                .unwrap()
                .len(),
            1
        );
    }

    #[test]
    fn an_unchanged_dirty_project_does_not_duplicate_its_copy() {
        let fixture = Fixture::new();
        let (path, project, source) = fixture.project("same");
        let mut inner = inner_for(&project, &source, &path);
        let session = inner.session_id.clone();
        let start = Instant::now();
        tick(&mut inner, &fixture.0, start, 0).unwrap();
        tick(&mut inner, &fixture.0, start + INTERVAL, 60_000)
            .unwrap()
            .unwrap();
        assert!(
            tick(&mut inner, &fixture.0, start + INTERVAL * 2, 120_000)
                .unwrap()
                .is_none()
        );
        assert_eq!(
            list_copies(&fixture.0, Some(&path), &session)
                .unwrap()
                .len(),
            1
        );
    }

    #[test]
    fn a_failed_copy_leaves_no_partial_file_and_keeps_earlier_copies() {
        let fixture = Fixture::new();
        let (path, project, source) = fixture.project("failure");
        let first = write_copy(
            &fixture.0,
            Some(&path),
            project.name.as_deref(),
            "session",
            &source,
            1_000,
        )
        .unwrap();
        let key = copy_key(Some(&path), "session");
        // A directory at the next copy's name makes the atomic rename fail.
        let blocked = fixture.0.join(&key).join(file_name(2_000, &key));
        std::fs::create_dir(&blocked).unwrap();

        let error = write_copy(
            &fixture.0,
            Some(&path),
            project.name.as_deref(),
            "session",
            &source,
            2_000,
        )
        .unwrap_err();
        assert!(error.contains("Could not write"), "{error}");
        assert!(
            blocked.is_dir(),
            "the blocked name still holds the directory"
        );
        assert_eq!(std::fs::read_to_string(&first.path).unwrap(), source);
        let leftovers: Vec<_> = std::fs::read_dir(fixture.0.join(&key))
            .unwrap()
            .filter_map(Result::ok)
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .filter(|name| name.ends_with(".tmp"))
            .collect();
        assert!(
            leftovers.is_empty(),
            "no temporary file survives: {leftovers:?}"
        );
    }

    #[test]
    fn retention_keeps_the_newest_copies_and_drops_the_oldest() {
        let fixture = Fixture::new();
        let (path, project, source) = fixture.project("retain");
        for index in 0..(MAX_COPIES as u64 + 3) {
            write_copy(
                &fixture.0,
                Some(&path),
                project.name.as_deref(),
                "session",
                &source,
                1_000 + index,
            )
            .unwrap();
        }
        let copies = list_copies(&fixture.0, Some(&path), "session").unwrap();
        assert_eq!(copies.len(), MAX_COPIES);
        assert_eq!(
            copies.first().unwrap().saved_at_ms,
            1_000 + MAX_COPIES as u64 + 2
        );
        assert!(
            !copies.iter().any(|copy| copy.saved_at_ms == 1_000),
            "the oldest copy is gone"
        );
    }

    #[test]
    fn discovery_marks_a_newer_copy_and_refuses_an_older_one_with_a_reason() {
        let fixture = Fixture::new();
        let (path, project, source) = fixture.project("discover");
        let stamp = file_stamp(Some(&path)).unwrap();
        // The older copy exists first: a new write is always stamped above it.
        write_copy(
            &fixture.0,
            Some(&path),
            project.name.as_deref(),
            "session",
            &source,
            stamp - 5_000,
        )
        .unwrap();
        write_copy(
            &fixture.0,
            Some(&path),
            project.name.as_deref(),
            "session",
            &source,
            stamp + 5_000,
        )
        .unwrap();

        let copies = list_copies(&fixture.0, Some(&path), "session").unwrap();
        assert_eq!(copies.len(), 2);
        assert_eq!(copies[0].saved_at_ms, stamp + 5_000, "newest first");
        assert!(copies[0].newer_than_disk);
        assert_eq!(copies[0].restore_disabled_reason, None);
        assert!(!copies[1].newer_than_disk);
        assert_eq!(
            copies[1].restore_disabled_reason.as_deref(),
            Some(OLDER_THAN_FILE)
        );
        assert_eq!(copies[0].project_name, "discover");
        assert!(copies[0].size > 0);
    }

    #[test]
    fn a_missing_recovery_directory_lists_nothing() {
        let fixture = Fixture::new();
        let (path, _, _) = fixture.project("empty");
        assert!(
            list_copies(&fixture.0, Some(&path), "session")
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn restore_loads_the_copy_keeps_it_and_a_save_clears_it() {
        let fixture = Fixture::new();
        let (path, project, source) = fixture.project("restore");
        let entry = write_copy(
            &fixture.0,
            Some(&path),
            project.name.as_deref(),
            "session",
            &source,
            now_ms(),
        )
        .unwrap();
        let copy = Path::new(&entry.path);

        let loaded = load_copy(&fixture.0, Some(&path), "session", copy).unwrap();
        assert_eq!(loaded, project);
        assert!(copy.is_file(), "a restore keeps the backup");

        clear_saved(&fixture.0, &path, false, "session").unwrap();
        assert!(!copy.exists(), "a clean save retires the copies");
    }

    #[test]
    fn a_previous_version_is_listed_with_the_recovery_copies_with_its_stamp() {
        let fixture = Fixture::new();
        let (path, project, source) = fixture.project("previous");
        let old =
            oc_dsl::parse("@project \"older\"\n  tempo: 90\n  time_signature: 4/4\n").unwrap();
        let old_source = oc_dsl::serialize(&old);
        let backup = crate::project_persist::backup_path(&path);
        std::fs::write(&backup, &old_source).unwrap();
        let stamp = std::fs::metadata(&backup)
            .unwrap()
            .modified()
            .unwrap()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_millis() as u64;
        write_copy(
            &fixture.0,
            Some(&path),
            project.name.as_deref(),
            "session",
            &source,
            above_file(&path),
        )
        .unwrap();

        let entries = list_entries(&fixture.0, Some(&path), "session").unwrap();
        assert_eq!(
            entries.len(),
            2,
            "one recovery copy and one previous version"
        );
        let previous = entries
            .iter()
            .find(|entry| entry.kind == RecoveryKind::Backup)
            .expect("the previous version is listed");
        assert_eq!(previous.path, backup.display().to_string());
        assert_eq!(previous.saved_at_ms, stamp);
        assert_eq!(previous.size, old_source.len() as u64);
        assert_eq!(previous.project_name, "older");
        assert!(!previous.newer_than_disk);
        assert_eq!(previous.restore_disabled_reason, None);
        assert!(
            entries
                .iter()
                .any(|entry| entry.kind == RecoveryKind::Recovery),
            "the autosave copy is still listed"
        );
        assert_eq!(
            list_copies(&fixture.0, Some(&path), "session")
                .unwrap()
                .len(),
            1,
            "list_copies remains recovery-only"
        );
    }

    #[test]
    fn a_project_without_a_previous_version_adds_no_recovery_row() {
        let fixture = Fixture::new();
        let (path, project, source) = fixture.project("no-previous");
        write_copy(
            &fixture.0,
            Some(&path),
            project.name.as_deref(),
            "session",
            &source,
            above_file(&path),
        )
        .unwrap();

        let entries = list_entries(&fixture.0, Some(&path), "session").unwrap();
        assert_eq!(entries.len(), 1);
        assert!(
            entries
                .iter()
                .all(|entry| entry.kind == RecoveryKind::Recovery)
        );
    }

    #[test]
    fn restoring_the_previous_version_writes_the_recovery_copy_first() {
        let fixture = Fixture::new();
        let (path, current, current_source) = fixture.project("current");
        let old =
            oc_dsl::parse("@project \"older\"\n  tempo: 90\n  time_signature: 4/4\n").unwrap();
        let backup = crate::project_persist::backup_path(&path);
        std::fs::write(&backup, oc_dsl::serialize(&old)).unwrap();
        let mut inner = inner_for(&current, &current_source, &path);

        let (restored, restored_from) = restore_document(&mut inner, &fixture.0, &backup).unwrap();

        assert_eq!(restored, old, "the previous document is loaded");
        assert_eq!(restored_from, backup.display().to_string());
        assert!(backup.is_file(), "the previous version is kept");
        let safety = list_copies(&fixture.0, Some(&path), &inner.session_id).unwrap();
        assert_eq!(safety.len(), 1, "one safety copy of the current document");
        assert_eq!(
            std::fs::read_to_string(&safety[0].path).unwrap(),
            current_source,
            "the safety copy holds what the restore replaced"
        );
        assert_eq!(inner.autosave_digest, digest(&current_source));
    }

    #[test]
    fn a_previous_version_that_does_not_parse_is_listed_as_an_unrestorable_recovery_row() {
        let fixture = Fixture::new();
        let (path, _, _) = fixture.project("corrupt-previous");
        let backup = crate::project_persist::backup_path(&path);
        let broken = "this is not a project";
        std::fs::write(&backup, broken).unwrap();
        let parse_error = oc_dsl::parse(broken).unwrap_err().to_string();

        let entries = list_entries(&fixture.0, Some(&path), "session").unwrap();
        assert_eq!(entries.len(), 1);
        let previous = &entries[0];
        assert_eq!(previous.kind, RecoveryKind::Backup);
        let reason = previous
            .restore_disabled_reason
            .as_deref()
            .expect("a broken previous version cannot be restored");
        assert!(reason.starts_with(BACKUP_UNREADABLE), "{reason}");
        assert!(
            reason.contains(&parse_error),
            "names the parse error: {reason}"
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_read_only_recovery_root_refuses_the_previous_version_restore() {
        use std::os::unix::fs::PermissionsExt;

        let fixture = Fixture::new();
        let (path, current, current_source) = fixture.project("read-only");
        let old =
            oc_dsl::parse("@project \"older\"\n  tempo: 90\n  time_signature: 4/4\n").unwrap();
        let backup = crate::project_persist::backup_path(&path);
        std::fs::write(&backup, oc_dsl::serialize(&old)).unwrap();
        let mut inner = inner_for(&current, &current_source, &path);
        let blocked = fixture.0.join("blocked");
        std::fs::create_dir(&blocked).unwrap();
        std::fs::set_permissions(&blocked, std::fs::Permissions::from_mode(0o555)).unwrap();
        // The recovery root does not exist and cannot be created below a
        // read-only parent, so no safety copy can be written.
        let root = blocked.join("recovery");

        let error = restore_document(&mut inner, &root, &backup).unwrap_err();

        std::fs::set_permissions(&blocked, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert!(
            error.contains("Could not keep the current project"),
            "{error}"
        );
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            current_source,
            "the project file is untouched"
        );
        assert_eq!(
            inner.dsl_source, current_source,
            "the document is untouched"
        );
        assert_eq!(inner.project, current, "the document is untouched");
    }

    #[test]
    fn a_copy_of_a_different_project_is_refused_with_a_sentence() {
        let fixture = Fixture::new();
        let (first_path, first, first_source) = fixture.project("first");
        let (second_path, second, second_source) = fixture.project("second");
        let foreign = write_copy(
            &fixture.0,
            Some(&second_path),
            second.name.as_deref(),
            "session",
            &second_source,
            5_000,
        )
        .unwrap();

        let error = load_copy(
            &fixture.0,
            Some(&first_path),
            "session",
            Path::new(&foreign.path),
        )
        .unwrap_err();
        assert!(error.contains("different project"), "{error}");

        // A copy of the right project moved into the wrong directory is refused too.
        let entry = write_copy(
            &fixture.0,
            Some(&first_path),
            first.name.as_deref(),
            "session",
            &first_source,
            6_000,
        )
        .unwrap();
        let moved = fixture
            .0
            .join(copy_key(Some(&second_path), "session"))
            .join(Path::new(&entry.path).file_name().unwrap());
        assert!(load_copy(&fixture.0, Some(&first_path), "session", &moved).is_err());
    }

    /// A stamp that is certainly newer than the saved file's modification time.
    fn above_file(path: &Path) -> u64 {
        file_stamp(Some(path)).unwrap() + 5_000
    }

    #[test]
    fn two_unsaved_sessions_never_share_a_recovery_key() {
        let fixture = Fixture::new();
        let (_, _, source) = fixture.project("seed");
        let first = write_copy(
            &fixture.0,
            None,
            Some("Untitled"),
            "session-one",
            &source,
            1_000,
        )
        .unwrap();
        let second = write_copy(
            &fixture.0,
            None,
            Some("Untitled"),
            "session-two",
            &source,
            1_000,
        )
        .unwrap();
        assert_ne!(
            Path::new(&first.path).parent(),
            Path::new(&second.path).parent(),
            "each session owns its own directory"
        );

        let listed = list_copies(&fixture.0, None, "session-one").unwrap();
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].path, first.path);
        let error =
            load_copy(&fixture.0, None, "session-one", Path::new(&second.path)).unwrap_err();
        assert!(error.contains("different project"), "{error}");
        assert!(discard_copy(&fixture.0, None, "session-one", Path::new(&second.path)).is_err());
        assert!(Path::new(&second.path).exists());
    }

    #[test]
    fn a_renamed_project_keeps_its_copies_and_a_new_file_does_not() {
        let fixture = Fixture::new();
        let (old_path, project, source) = fixture.project("before");
        let entry = write_copy(
            &fixture.0,
            Some(&old_path),
            project.name.as_deref(),
            "session",
            &source,
            above_file(&old_path),
        )
        .unwrap();
        let new_path = fixture.0.join("after.ocp");
        std::fs::rename(&old_path, &new_path).unwrap();
        // The relocation that follows a file the app recognises takes the
        // copies with it; listing a path never searches other keys by content.
        crate::autosave::relocate_copies(&fixture.0, &old_path, &new_path);

        let copies = list_copies(&fixture.0, Some(&new_path), "session").unwrap();
        assert_eq!(copies.len(), 1, "the copies follow the file's move");
        assert_eq!(copies[0].saved_at_ms, entry.saved_at_ms);
        assert!(!Path::new(&entry.path).exists(), "moved under the new key");
        assert_eq!(copies[0].restore_disabled_reason, None);

        // A new file at the old path does not get the copies back.
        std::fs::write(&old_path, &source).unwrap();
        assert!(
            list_copies(&fixture.0, Some(&old_path), "session")
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn a_project_is_keyed_by_the_shared_path_key_and_copies_under_earlier_keys_are_read() {
        let fixture = Fixture::new();
        let (path, _, source) = fixture.project("identity");
        let key = copy_key(Some(&path), "session");
        assert_eq!(key, crate::project_data::path_key(&path));
        std::fs::remove_file(&path).unwrap();
        assert_eq!(
            copy_key(Some(&path), "session"),
            key,
            "a gone file keeps its key"
        );
        std::fs::write(&path, &source).unwrap();

        // Copies an earlier build wrote under the file identity and the FNV-1a
        // path hash are listed, then cleared by a save.
        let mut earlier = vec![legacy_key(&path)];
        earlier.extend(file_identity(&path));
        for (offset, old) in earlier.iter().enumerate() {
            let dir = fixture.0.join(old);
            std::fs::create_dir_all(&dir).unwrap();
            let stamp = above_file(&path) + offset as u64;
            std::fs::write(dir.join(file_name(stamp, old)), &source).unwrap();
        }
        let listed = list_copies(&fixture.0, Some(&path), "session").unwrap();
        assert_eq!(listed.len(), earlier.len());
        clear_saved(&fixture.0, &path, false, "session").unwrap();
        assert!(earlier.iter().all(|old| !fixture.0.join(old).exists()));
    }

    #[test]
    fn a_backwards_clock_cannot_make_a_new_copy_older() {
        let fixture = Fixture::new();
        let (path, project, source) = fixture.project("clock");
        let file = file_stamp(Some(&path)).unwrap();
        let future = file + 3_600_000;
        write_copy(
            &fixture.0,
            Some(&path),
            project.name.as_deref(),
            "session",
            &source,
            future,
        )
        .unwrap();
        let earlier = write_copy(
            &fixture.0,
            Some(&path),
            project.name.as_deref(),
            "session",
            &source,
            file - 3_600_000,
        )
        .unwrap();
        assert!(earlier.saved_at_ms > future);

        let copies = list_copies(&fixture.0, Some(&path), "session").unwrap();
        assert_eq!(copies[0].path, earlier.path, "the new copy sorts first");
        assert!(copies[0].newer_than_disk);
        assert_eq!(copies[0].restore_disabled_reason, None);
    }

    #[test]
    fn two_copies_in_one_millisecond_get_distinct_names() {
        let fixture = Fixture::new();
        let (path, project, source) = fixture.project("same-ms");
        let at = above_file(&path);
        let first = write_copy(
            &fixture.0,
            Some(&path),
            project.name.as_deref(),
            "session",
            &source,
            at,
        )
        .unwrap();
        let second = write_copy(
            &fixture.0,
            Some(&path),
            project.name.as_deref(),
            "session",
            &source,
            at,
        )
        .unwrap();
        assert_ne!(first.path, second.path);
        assert!(second.saved_at_ms > first.saved_at_ms);
        assert_eq!(
            list_copies(&fixture.0, Some(&path), "session")
                .unwrap()
                .len(),
            2
        );
    }

    #[test]
    fn a_copy_written_by_the_old_build_still_lists_and_restores() {
        let fixture = Fixture::new();
        let (path, project, source) = fixture.project("legacy");
        let key = legacy_key(&path);
        let directory = fixture.0.join(&key);
        std::fs::create_dir_all(&directory).unwrap();
        let stamp = above_file(&path);
        std::fs::write(directory.join(file_name(stamp, &key)), &source).unwrap();

        let copies = list_copies(&fixture.0, Some(&path), "session").unwrap();
        assert_eq!(copies.len(), 1, "the legacy directory is still read");
        assert_eq!(copies[0].saved_at_ms, stamp);
        assert_eq!(copies[0].restore_disabled_reason, None);
        let loaded = load_copy(
            &fixture.0,
            Some(&path),
            "session",
            Path::new(&copies[0].path),
        )
        .unwrap();
        assert_eq!(loaded, project);

        // The project still exists, so its legacy directory outlives the bound.
        let later = SystemTime::now() + ORPHAN_AGE + Duration::from_secs(60);
        assert!(sweep(&fixture.0, later).is_empty());
        assert!(directory.exists());
    }

    #[test]
    fn moving_a_project_gives_its_copies_the_new_key() {
        let fixture = Fixture::new();
        let (from, project, source) = fixture.project("moving");
        let entry = write_copy(
            &fixture.0,
            Some(&from),
            project.name.as_deref(),
            "session",
            &source,
            above_file(&from),
        )
        .unwrap();
        // The old file stays, so only the move itself can give the copies away.
        let to = fixture.0.join("moved.ocp");
        std::fs::copy(&from, &to).unwrap();
        relocate_copies(&fixture.0, &from, &to);
        assert!(!fixture.0.join(copy_key(Some(&from), "")).exists());
        let listed = list_copies(&fixture.0, Some(&to), "session").unwrap();
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].saved_at_ms, entry.saved_at_ms);
        assert_eq!(
            read_owner(&fixture.0, &copy_key(Some(&to), "")),
            Some(resolved(&to))
        );
    }

    #[test]
    fn moving_a_project_merges_its_current_and_legacy_copies() {
        let fixture = Fixture::new();
        let (from, project, source) = fixture.project("merge");
        let current = write_copy(
            &fixture.0,
            Some(&from),
            project.name.as_deref(),
            "session",
            &source,
            above_file(&from),
        )
        .unwrap();
        let legacy = legacy_key(&from);
        let directory = fixture.0.join(&legacy);
        std::fs::create_dir_all(&directory).unwrap();
        let stamp = above_file(&from) + 1;
        std::fs::write(directory.join(file_name(stamp, &legacy)), &source).unwrap();

        let to = fixture.0.join("merged.ocp");
        std::fs::copy(&from, &to).unwrap();
        relocate_copies(&fixture.0, &from, &to);

        let listed = list_copies(&fixture.0, Some(&to), "session").unwrap();
        assert_eq!(listed.len(), 2, "both keys' copies survived");
        let stamps: Vec<u64> = listed.iter().map(|entry| entry.saved_at_ms).collect();
        assert!(stamps.contains(&current.saved_at_ms));
        assert!(stamps.contains(&stamp));
        assert!(!fixture.0.join(&legacy).exists());
    }

    #[test]
    fn moving_a_project_keeps_files_it_cannot_name() {
        let fixture = Fixture::new();
        let (from, _project, source) = fixture.project("unknown");
        let legacy = legacy_key(&from);
        let directory = fixture.0.join(&legacy);
        std::fs::create_dir_all(&directory).unwrap();
        std::fs::write(
            directory.join(file_name(above_file(&from), &legacy)),
            &source,
        )
        .unwrap();
        std::fs::write(directory.join("notes.txt"), "keep me").unwrap();

        let to = fixture.0.join("moved.ocp");
        std::fs::copy(&from, &to).unwrap();
        relocate_copies(&fixture.0, &from, &to);

        assert_eq!(
            list_copies(&fixture.0, Some(&to), "session").unwrap().len(),
            1
        );
        assert_eq!(
            std::fs::read_to_string(directory.join("notes.txt")).unwrap(),
            "keep me",
            "an unnamed file kept its directory"
        );
    }

    #[test]
    fn moving_a_project_replaces_another_files_copies_at_the_destination() {
        let fixture = Fixture::new();
        let (from, project, source) = fixture.project("source");
        write_copy(
            &fixture.0,
            Some(&from),
            project.name.as_deref(),
            "session",
            &source,
            above_file(&from),
        )
        .unwrap();
        let to = fixture.0.join("taken.ocp");
        std::fs::copy(&from, &to).unwrap();
        let (other, _other_project, other_source) = fixture.project("other");
        let to_key = copy_key(Some(&to), "");
        let dest = fixture.0.join(&to_key);
        std::fs::create_dir_all(&dest).unwrap();
        std::fs::write(
            dest.join(file_name(above_file(&from) + 1, &to_key)),
            &other_source,
        )
        .unwrap();
        write_owner(&fixture.0, &to_key, &other);

        relocate_copies(&fixture.0, &from, &to);

        assert_eq!(
            list_copies(&fixture.0, Some(&to), "session").unwrap().len(),
            1,
            "the destination listed only this project's copy"
        );
    }

    #[test]
    fn a_merge_writes_a_private_destination_directory() {
        let fixture = Fixture::new();
        let (from, _project, source) = fixture.project("private");
        let legacy = legacy_key(&from);
        let directory = fixture.0.join(&legacy);
        std::fs::create_dir_all(&directory).unwrap();
        std::fs::write(
            directory.join(file_name(above_file(&from), &legacy)),
            &source,
        )
        .unwrap();
        let to = fixture.0.join("private-moved.ocp");
        std::fs::copy(&from, &to).unwrap();
        relocate_copies(&fixture.0, &from, &to);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(fixture.0.join(copy_key(Some(&to), "")))
                .unwrap()
                .permissions()
                .mode()
                & 0o777;
            assert_eq!(mode & 0o077, 0, "the destination is private");
        }
        assert_eq!(
            list_copies(&fixture.0, Some(&to), "session").unwrap().len(),
            1
        );
    }

    #[test]
    fn a_save_that_replaces_the_file_keeps_the_key() {
        let fixture = Fixture::new();
        let (path, project, source) = fixture.project("replace");
        let entry = write_copy(
            &fixture.0,
            Some(&path),
            project.name.as_deref(),
            "session",
            &source,
            above_file(&path),
        )
        .unwrap();
        let old_key = copy_key(Some(&path), "session");
        // A save replaces the file by rename; the path, and so the key, stay.
        let replacement = fixture.0.join("replacement.tmp");
        std::fs::write(&replacement, &source).unwrap();
        std::fs::rename(&replacement, &path).unwrap();
        assert_eq!(copy_key(Some(&path), "session"), old_key);
        clear_saved(&fixture.0, &path, false, "session").unwrap();
        assert!(!Path::new(&entry.path).exists());
    }

    #[test]
    fn passive_recovery_listing_skips_marked_owners_before_deriving_locks() {
        use crate::project_data::OwnerAccess;
        let fixture = Fixture::new();
        let (path, _, source) = fixture.project("old");
        let copy = write_copy(&fixture.0, Some(&path), None, "", &source, 1).unwrap();
        let lock = crate::project_data::project_lock_path(&path);
        std::fs::remove_file(path).unwrap();
        let later = SystemTime::now() + ORPHAN_AGE + Duration::from_secs(60);
        assert!(!lock.exists());
        let mode = Sweep::listing(OwnerAccess::StoredOnly);
        assert!(sweep_except(&fixture.0, later, &[], mode).is_empty());
        assert!(!lock.exists());
        assert_eq!(std::fs::read_to_string(&copy.path).unwrap(), source);
        let mode = Sweep::listing(OwnerAccess::Inspect);
        assert_eq!(sweep_except(&fixture.0, later, &[], mode).len(), 1);
        assert!(!Path::new(&copy.path).exists());
    }

    #[test]
    fn a_recovery_directory_whose_project_is_gone_is_swept_after_the_bound() {
        let fixture = Fixture::new();
        let (path, project, source) = fixture.project("gone");
        let entry = write_copy(
            &fixture.0,
            Some(&path),
            project.name.as_deref(),
            "session",
            &source,
            above_file(&path),
        )
        .unwrap();
        let directory = Path::new(&entry.path).parent().unwrap().to_path_buf();
        std::fs::remove_file(&path).unwrap();

        assert!(
            sweep(&fixture.0, SystemTime::now()).is_empty(),
            "a fresh directory stays"
        );
        let later = SystemTime::now() + ORPHAN_AGE + Duration::from_secs(60);
        assert_eq!(sweep(&fixture.0, later), vec![directory.clone()]);
        assert!(!directory.exists());
        assert!(!directory.with_extension("owner").exists());
    }

    #[test]
    fn a_recovery_directory_of_a_live_project_survives_the_bound() {
        let fixture = Fixture::new();
        let (path, project, source) = fixture.project("live");
        let entry = write_copy(
            &fixture.0,
            Some(&path),
            project.name.as_deref(),
            "session",
            &source,
            above_file(&path),
        )
        .unwrap();
        let later = SystemTime::now() + ORPHAN_AGE + Duration::from_secs(60);
        assert!(sweep(&fixture.0, later).is_empty());
        assert!(Path::new(&entry.path).exists());
    }

    #[test]
    fn an_open_project_protects_even_copies_without_a_marker() {
        let fixture = Fixture::new();
        let (path, _, source) = fixture.project("held");
        let copy = write_copy(&fixture.0, Some(&path), None, "", &source, 1).unwrap();
        let key = copy_key(Some(&path), "");
        std::fs::remove_file(owner_path(&fixture.0, &key)).unwrap();
        let guard = crate::process_lock::ProcessLock::project(&path).unwrap();
        let later = SystemTime::now() + ORPHAN_AGE + Duration::from_secs(60);
        sweep_unmarked(&fixture.0, later, None);
        assert_eq!(std::fs::read_to_string(&copy.path).unwrap(), source);
        drop(guard);
        sweep_unmarked(&fixture.0, later, None);
        assert!(!Path::new(&copy.path).exists());
    }

    #[test]
    fn listing_keeps_recovery_copies_while_the_owner_is_locked() {
        let fixture = Fixture::new();
        let (path, _, source) = fixture.project("held");
        let copy = write_copy(&fixture.0, Some(&path), None, "", &source, 1).unwrap();
        let lock = crate::project_data::project_lock_path(&path);
        std::fs::create_dir_all(lock.parent().unwrap()).unwrap();
        let foreign = private_fs::lock(
            &lock,
            private_fs::LockMode::Exclusive,
            private_fs::LockWait::NoWait,
        )
        .unwrap();
        std::fs::remove_file(&path).unwrap();
        let later = SystemTime::now() + ORPHAN_AGE + Duration::from_secs(60);
        assert!(sweep(&fixture.0, later).is_empty());
        assert_eq!(std::fs::read_to_string(&copy.path).unwrap(), source);
        drop(foreign);
        assert_eq!(sweep(&fixture.0, later).len(), 1);
        assert!(!Path::new(&copy.path).exists());
    }

    #[cfg(unix)]
    #[test]
    fn a_link_replacing_the_owner_keeps_the_original_copies() {
        let fixture = Fixture::new();
        let (path, _, source) = fixture.project("before");
        let (other, _, _) = fixture.project("after");
        let copy = write_copy(&fixture.0, Some(&path), None, "", &source, 1).unwrap();
        std::fs::remove_file(&path).unwrap();
        std::os::unix::fs::symlink(other, &path).unwrap();
        let later = SystemTime::now() + ORPHAN_AGE + Duration::from_secs(60);
        assert!(sweep(&fixture.0, later).is_empty());
        assert_eq!(std::fs::read_to_string(&copy.path).unwrap(), source);
    }

    #[test]
    fn an_unreadable_owner_marker_keeps_old_recovery_copies() {
        let fixture = Fixture::new();
        let (path, _, source) = fixture.project("marker");
        let key = copy_key(Some(&path), "");
        let directory = fixture.0.join(&key);
        std::fs::create_dir_all(&directory).unwrap();
        let copy = directory.join(file_name(1_000, &key));
        std::fs::write(&copy, &source).unwrap();
        let marker = owner_path(&fixture.0, &key);
        std::fs::write(&marker, [0xff]).unwrap();
        let later = SystemTime::now() + ORPHAN_AGE + Duration::from_secs(60);
        assert!(sweep(&fixture.0, later).is_empty());
        assert_eq!(std::fs::read_to_string(&copy).unwrap(), source);
        assert_eq!(std::fs::read(&marker).unwrap(), [0xff]);
    }

    #[test]
    fn cleanup_only_removes_directories_containing_its_own_copies() {
        let fixture = Fixture::new();
        let root = &fixture.0;
        let later = SystemTime::now() + ORPHAN_AGE + Duration::from_secs(60);
        let (path, _, source) = fixture.project("mixed");
        let copy = write_copy(root, Some(&path), None, "", &source, 1).unwrap();
        let key = copy_key(Some(&path), "");
        std::fs::remove_file(path).unwrap();
        let foreign = root.join("recordings");
        std::fs::create_dir(&foreign).unwrap();
        std::fs::write(foreign.join(file_name(1, "recordings")), "session").unwrap();
        let nested = root.join(session_key("draft"));
        std::fs::create_dir_all(nested.join("audio")).unwrap();
        std::fs::write(nested.join(file_name(1, &session_key("draft"))), "draft").unwrap();
        std::fs::write(nested.join("audio/live.wav"), "take").unwrap();
        let extra = root.join(&key).join("notes.txt");
        std::fs::write(&extra, "arrangement").unwrap();
        let owner = read_owner(root, &key).unwrap();
        assert!(remove_stored(root, &key, &owner, Some(later)).is_err());
        sweep_unmarked(root, later, None);
        assert!(sweep(root, later).is_empty());
        assert_eq!(std::fs::read_to_string(&extra).unwrap(), "arrangement");
        assert_eq!(std::fs::read_to_string(&copy.path).unwrap(), source);
        assert_eq!(
            std::fs::read_to_string(nested.join("audio/live.wav")).unwrap(),
            "take"
        );
        assert!(foreign.join(file_name(1, "recordings")).exists());
        std::fs::remove_file(&extra).unwrap();
        assert_eq!(sweep(root, later), vec![root.join(key)]);
    }

    #[test]
    fn an_ownerless_directory_is_swept_only_after_the_bound() {
        let fixture = Fixture::new();
        let (path, _, source) = fixture.project("legacy-sweep");
        let key = legacy_key(&path);
        let directory = fixture.0.join(&key);
        std::fs::create_dir_all(&directory).unwrap();
        std::fs::write(directory.join(file_name(1_000, &key)), &source).unwrap();

        assert!(sweep(&fixture.0, SystemTime::now()).is_empty());
        let later = SystemTime::now() + ORPHAN_AGE + Duration::from_secs(60);
        assert_eq!(sweep(&fixture.0, later), vec![directory.clone()]);
        assert!(!directory.exists());
    }

    #[test]
    fn saving_an_untitled_project_clears_the_untitled_copies_too() {
        let fixture = Fixture::new();
        let (path, project, source) = fixture.project("untitled-save");
        let session = "untitled-session";
        let untitled =
            write_copy(&fixture.0, None, Some("Untitled"), session, &source, 1_000).unwrap();
        // A copy the pre-identity build left in the shared untitled directory.
        let legacy = fixture.0.join(LEGACY_UNTITLED_KEY);
        std::fs::create_dir_all(&legacy).unwrap();
        let legacy_copy = legacy.join("1000-untitled.ocp");
        std::fs::write(&legacy_copy, &source).unwrap();

        let listed = list_copies(&fixture.0, None, session).unwrap();
        assert_eq!(listed.len(), 2, "a legacy untitled copy still lists");
        assert!(
            listed
                .iter()
                .any(|copy| copy.path == legacy_copy.display().to_string())
        );

        clear_saved(&fixture.0, &path, true, session).unwrap();
        assert!(!Path::new(&untitled.path).exists());
        assert!(!fixture.0.join(session_key(session)).exists());
        assert!(!legacy.exists());
        let _ = project;
    }
}
