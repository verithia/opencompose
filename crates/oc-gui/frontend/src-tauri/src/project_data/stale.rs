//! Data the app keeps for projects and workspace folders that are gone.
//!
//! An item is **gone** when the file or folder it belongs to does not exist
//! on a reachable volume ([`super::is_gone`]); a file on a volume that is not
//! mounted is kept. A gone item is **due** once nothing touched it for
//! [`STALE_AFTER`]: the wait leaves time for a file moved outside the app to be
//! opened again and recognised by its content. The startup sweep removes what
//! is due; the Storage page lists every gone item and removes one on request.

use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use super::OwnerAccess;
use crate::ai::{project_instructions, sessions};
use crate::edit_history::journal;

/// How long a gone item waits before the sweep removes it.
pub const STALE_AFTER: Duration = Duration::from_secs(30 * 24 * 60 * 60);
/// How long after startup the sweep runs, so it never competes with opening
/// the first project.
const SWEEP_DELAY: Duration = Duration::from_secs(60);

/// What one item of project data is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DataKind {
    /// A project's edit history.
    History,
    /// A project's AI note.
    Note,
    /// A project's recovery copies.
    Recovery,
    /// The conversations of a workspace folder.
    Conversations,
}

/// One item of project data on disk.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct DataItem {
    pub kind: DataKind,
    /// The store's key for the item: the path key, or a recovery directory.
    pub key: String,
    /// The project file, or for conversations the workspace folder; absent
    /// when the store does not record it.
    pub path: Option<String>,
    pub bytes: u64,
    /// Entries of a history, copies of a recovery directory, conversations of
    /// a workspace; 1 for a note.
    pub count: usize,
    /// When the item last changed, in ms since the epoch.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub touched_ms: Option<u64>,
    /// The file or folder it belongs to is gone.
    pub gone: bool,
    /// Gone and untouched for [`STALE_AFTER`]: the sweep removes it.
    pub due: bool,
}

fn ms(time: Option<SystemTime>) -> Option<u64> {
    time.and_then(|time| time.duration_since(UNIX_EPOCH).ok())
        .map(|duration| duration.as_millis() as u64)
}

fn past_retention(now: SystemTime, touched: Option<SystemTime>) -> bool {
    touched
        .and_then(|time| now.duration_since(time).ok())
        .is_some_and(|age| age >= STALE_AFTER)
}

struct Found {
    kind: DataKind,
    key: String,
    path: Option<PathBuf>,
    bytes: u64,
    count: usize,
    touched: Option<SystemTime>,
}

fn item(found: Found, now: SystemTime, access: OwnerAccess) -> DataItem {
    let Found {
        kind,
        key,
        path,
        bytes,
        count,
        touched,
    } = found;
    let gone = path.as_deref().is_some_and(|path| access.is_gone(path));
    DataItem {
        kind,
        key,
        path: path.map(|path| path.display().to_string()),
        bytes,
        count,
        touched_ms: ms(touched),
        gone,
        due: gone && past_retention(now, touched),
    }
}

/// Why a stored item could not be removed.
#[derive(Debug)]
pub enum DataRemoveError {
    /// No item of that kind and key is on disk.
    NotFound,
    /// The item's project or folder still exists.
    NotGone,
    /// The open project owns the item.
    Open,
    /// Another process holds the item's project.
    InUse,
    /// The item's store failed to remove it.
    Store(String),
}

impl std::fmt::Display for DataRemoveError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NotFound => formatter.write_str("That project data is not on disk."),
            Self::NotGone => formatter
                .write_str("Only data whose project or folder is gone can be removed here."),
            Self::Open => formatter.write_str("This is the open project's data."),
            Self::InUse => {
                formatter.write_str("Another OpenCompose process is using this project's data.")
            }
            Self::Store(message) => formatter.write_str(message),
        }
    }
}

impl std::error::Error for DataRemoveError {}

impl From<DataRemoveError> for String {
    fn from(error: DataRemoveError) -> Self {
        error.to_string()
    }
}

/// Every item of project data the app keeps, gone or not.
pub(crate) fn inventory(now: SystemTime, access: OwnerAccess) -> Vec<DataItem> {
    inventory_in(now, &crate::autosave::app_root(), access)
}

fn inventory_in(now: SystemTime, recovery: &Path, access: OwnerAccess) -> Vec<DataItem> {
    let mut items = Vec::new();
    for stored in journal::list() {
        let key = stored
            .dir
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default();
        items.push(item(
            Found {
                kind: DataKind::History,
                key,
                path: Some(stored.marker.path.clone()),
                bytes: stored.bytes(),
                count: stored.entry_count(),
                touched: stored.touched(),
            },
            now,
            access,
        ));
    }
    for note in project_instructions::Store::config().notes() {
        items.push(item(
            Found {
                kind: DataKind::Note,
                key: note.key,
                path: note.path,
                bytes: note.bytes,
                count: 1,
                touched: note.modified,
            },
            now,
            access,
        ));
    }
    for copies in crate::autosave::stored(recovery) {
        items.push(item(
            Found {
                kind: DataKind::Recovery,
                key: copies.key,
                path: copies.path,
                bytes: copies.bytes,
                count: copies.files,
                touched: copies.touched,
            },
            now,
            access,
        ));
    }
    for workspace in sessions::Store::config().workspaces_on_disk() {
        items.push(item(
            Found {
                kind: DataKind::Conversations,
                key: workspace.key,
                path: workspace.path,
                bytes: workspace.bytes,
                count: workspace.sessions,
                touched: workspace.touched,
            },
            now,
            access,
        ));
    }
    items
}

/// Remove one item. Only a gone item may go this way, and never the open
/// project's: its data is in use.
pub fn remove(
    kind: DataKind,
    key: &str,
    open: Option<&Path>,
    busy: &dyn Fn(&str) -> bool,
) -> Result<u64, DataRemoveError> {
    // Removing one item authorizes checking only the selected owner.
    let found = inventory(SystemTime::now(), OwnerAccess::StoredOnly)
        .into_iter()
        .find(|item| item.kind == kind && item.key == key)
        .ok_or(DataRemoveError::NotFound)?;
    let owner = found
        .path
        .as_deref()
        .map(Path::new)
        .ok_or(DataRemoveError::NotGone)?;
    if !super::is_gone(owner) {
        return Err(DataRemoveError::NotGone);
    }
    if let Some(open) = open
        && super::canonical_path(open) == super::canonical_path(owner)
    {
        return Err(DataRemoveError::Open);
    }
    remove_item(&found, busy, &crate::autosave::app_root(), None)?;
    Ok(found.bytes)
}

/// Take the lock of the project an item belongs to, so a sweep never deletes
/// data another process is using. Data without a project path is guarded by
/// its own store.
fn project_guard(
    item: &DataItem,
) -> Result<Option<crate::process_lock::CleanupLock>, DataRemoveError> {
    let path = match item.kind {
        DataKind::History | DataKind::Note | DataKind::Recovery => item.path.as_deref(),
        DataKind::Conversations => None,
    };
    let Some(path) = path else {
        return Ok(None);
    };
    match crate::process_lock::CleanupLock::for_key(&super::path_key(Path::new(path))) {
        Ok(lock) => Ok(Some(lock)),
        Err(error) if error.is_in_use() => Err(DataRemoveError::InUse),
        Err(error) => Err(DataRemoveError::Store(format!(
            "Cannot lock the project's data: {error}"
        ))),
    }
}

fn remove_item(
    item: &DataItem,
    busy: &dyn Fn(&str) -> bool,
    recovery: &Path,
    sweep_time: Option<SystemTime>,
) -> Result<(), DataRemoveError> {
    let _lock = project_guard(item)?;
    // The owner can reappear or become inaccessible while inventory runs.
    let owner = item
        .path
        .as_deref()
        .map(Path::new)
        .ok_or(DataRemoveError::NotGone)?;
    if !super::is_gone(owner) {
        return Err(DataRemoveError::NotGone);
    }
    // Another writer can finish and release its lock between inventory and
    // cleanup. Inspect its current marker and age while holding the store lock.
    let still_eligible = |path: Option<&Path>, touched| {
        path == Some(owner)
            && sweep_time.is_none_or(|now| past_retention(now, touched))
            && super::is_gone(owner)
    };
    match item.kind {
        DataKind::History => {
            if !super::is_path_key(&item.key) {
                return Err(DataRemoveError::Store("not a history".into()));
            }
            let stored = journal::list()
                .into_iter()
                .find(|stored| {
                    stored
                        .dir
                        .file_name()
                        .is_some_and(|name| name == item.key.as_str())
                })
                .ok_or(DataRemoveError::NotFound)?;
            if !still_eligible(Some(&stored.marker.path), stored.touched()) {
                return Err(DataRemoveError::NotGone);
            }
            stored.remove().map_err(|error| {
                DataRemoveError::Store(format!("cannot remove the history: {error}"))
            })
        }
        DataKind::Note => {
            let store = project_instructions::Store::config();
            let note = store
                .notes()
                .into_iter()
                .find(|note| note.key == item.key)
                .ok_or(DataRemoveError::NotFound)?;
            if !still_eligible(note.path.as_deref(), note.modified) {
                return Err(DataRemoveError::NotGone);
            }
            store.remove_key(&item.key).map_err(DataRemoveError::Store)
        }
        DataKind::Recovery => {
            crate::autosave::remove_stored(recovery, &item.key, owner, sweep_time)
                .map_err(DataRemoveError::Store)
        }
        DataKind::Conversations => sessions::Store::config()
            .remove_workspace_guarded(
                &item.key,
                &|id| {
                    if busy(id) {
                        Err(sessions::SessionError::new(
                            sessions::SessionErrorKind::Busy,
                            "A turn is running in one of these conversations.",
                        ))
                    } else {
                        Ok(())
                    }
                },
                &|workspace| still_eligible(workspace.path.as_deref(), workspace.touched),
            )
            .map(|_| ())
            .map_err(|error| DataRemoveError::Store(error.message)),
    }
}

/// Remove every due item except the open project's. Answers what went.
pub fn sweep(now: SystemTime, open: Option<&Path>, busy: &dyn Fn(&str) -> bool) -> Vec<DataItem> {
    sweep_with(
        now,
        open,
        busy,
        &crate::autosave::app_root(),
        OwnerAccess::BACKGROUND,
    )
}

fn sweep_with(
    now: SystemTime,
    open: Option<&Path>,
    busy: &dyn Fn(&str) -> bool,
    recovery: &Path,
    access: OwnerAccess,
) -> Vec<DataItem> {
    if let Some(removed) = access.inspect(|| sweep_in(now, open, busy, recovery)) {
        return removed;
    }
    // An open owner's legacy recovery keys need canonicalization and file
    // identity. If we cannot establish the keep set, defer that pass too.
    if open.is_none() {
        crate::autosave::sweep_unmarked(recovery, now, None);
    }
    Vec::new()
}

fn sweep_in(
    now: SystemTime,
    open: Option<&Path>,
    busy: &dyn Fn(&str) -> bool,
    recovery: &Path,
) -> Vec<DataItem> {
    let open = open.map(super::canonical_path);
    let mut removed = Vec::new();
    for item in inventory_in(now, recovery, OwnerAccess::Inspect) {
        if !item.due {
            continue;
        }
        if let (Some(open), Some(path)) = (open.as_deref(), item.path.as_deref())
            && open == super::canonical_path(Path::new(path))
        {
            continue;
        }
        match remove_item(&item, busy, recovery, Some(now)) {
            Ok(()) => removed.push(item),
            Err(error) => log::warn!("[project data] stale {:?} {}: {error}", item.kind, item.key),
        }
    }
    // Recovery directories without a marker go on age alone.
    crate::autosave::sweep_unmarked(recovery, now, open.as_deref());
    removed
}

/// Run the sweep once, a minute after startup, off the UI and audio threads.
pub fn spawn(app: tauri::AppHandle) {
    use tauri::Manager;
    let spawned = std::thread::Builder::new()
        .name("stale-sweep".into())
        .spawn(move || {
            std::thread::sleep(SWEEP_DELAY);
            let open = app
                .try_state::<crate::state::AppState>()
                .and_then(|state| state.lock_inner().file_path.clone());
            let requests = app.try_state::<crate::ai_service::Requests>();
            let busy = |id: &str| {
                requests
                    .as_ref()
                    .and_then(|requests| requests.session_busy(id).ok())
                    .unwrap_or(true)
            };
            let removed = sweep(SystemTime::now(), open.as_deref(), &busy);
            if !removed.is_empty() {
                let bytes: u64 = removed.iter().map(|item| item.bytes).sum();
                log::info!(
                    "[project data] removed {} stale item(s), {bytes} bytes",
                    removed.len()
                );
            }
        });
    if let Err(error) = spawned {
        log::warn!("stale sweep not started: {error}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const DAY: Duration = Duration::from_secs(24 * 60 * 60);

    struct Roots {
        dir: tempfile::TempDir,
        _sessions: sessions::TestRootGuard,
        _notes: project_instructions::TestRootGuard,
        folder: PathBuf,
    }

    fn roots() -> Roots {
        let dir = tempfile::tempdir().unwrap();
        let sessions = sessions::test_root(dir.path().join("sessions"));
        let notes = project_instructions::test_root(&dir.path().join("notes"));
        let folder = dir.path().join("songs");
        std::fs::create_dir(&folder).unwrap();
        Roots {
            dir,
            _sessions: sessions,
            _notes: notes,
            folder,
        }
    }

    // A simulated month must not expire copies in the process-wide test profile.
    impl Roots {
        fn inventory(&self, now: SystemTime) -> Vec<DataItem> {
            inventory_in(now, &self.dir.path().join("recovery"), OwnerAccess::Inspect)
        }

        fn checked_sweep(&self, now: SystemTime, open: Option<&Path>) -> Vec<DataItem> {
            sweep_with(
                now,
                open,
                &|_| false,
                &self.dir.path().join("recovery"),
                OwnerAccess::Inspect,
            )
        }
    }

    fn history_for(project: &Path) {
        journal::Marker::new(project, None)
            .write(&journal::dir_for(project))
            .unwrap();
    }

    fn kinds_of(items: &[DataItem], path: &Path) -> Vec<DataKind> {
        let text = path.display().to_string();
        let mut kinds: Vec<DataKind> = items
            .iter()
            .filter(|item| {
                item.path
                    .as_deref()
                    .is_some_and(|p| p.ends_with(&text) || text.ends_with(p))
            })
            .map(|item| item.kind)
            .collect();
        kinds.sort_by_key(|kind| *kind as u8);
        kinds
    }

    #[test]
    fn data_of_a_gone_project_waits_then_goes_and_a_live_one_stays() {
        let roots = roots();
        let live = roots.folder.join("live.ocp");
        std::fs::write(&live, "x").unwrap();
        let gone = roots.folder.join("gone.ocp");
        std::fs::write(&gone, "x").unwrap();
        for project in [&live, &gone] {
            history_for(project);
            project_instructions::Store::config()
                .save(project, "note")
                .unwrap();
        }
        std::fs::remove_file(&gone).unwrap();

        let now = SystemTime::now();
        let items = roots.inventory(now);
        let gone_items: Vec<&DataItem> = items.iter().filter(|item| item.gone).collect();
        assert_eq!(gone_items.len(), 2, "{items:?}");
        assert!(
            gone_items.iter().all(|item| !item.due),
            "the wait has not passed"
        );
        assert!(roots.checked_sweep(now, None).is_empty());

        let removed = roots.checked_sweep(now + STALE_AFTER + DAY, None);
        assert_eq!(removed.len(), 2, "{removed:?}");
        let left = roots.inventory(now);
        assert!(left.iter().all(|item| !item.gone));
        assert_eq!(kinds_of(&left, &live), [DataKind::History, DataKind::Note]);
    }

    #[test]
    fn an_unreachable_owner_and_the_open_project_are_kept() {
        let roots = roots();
        // An inaccessible ancestor makes ownership uncertain without touching
        // a real mount. The mount-point cases use injected metadata.
        let unavailable = roots.folder.join("offline");
        std::fs::write(&unavailable, "not a directory").unwrap();
        let unmounted = unavailable.join("song.ocp");
        history_for(&unmounted);
        let open = roots.folder.join("open.ocp");
        history_for(&open);
        let later = SystemTime::now() + STALE_AFTER + DAY;
        assert!(roots.checked_sweep(later, Some(&open)).is_empty());
        assert!(journal::dir_for(&unmounted).exists());
        assert!(journal::dir_for(&open).exists());
        assert!(
            roots.checked_sweep(later, None).len() == 1,
            "the open project only waits while open"
        );
    }

    #[test]
    fn conversations_of_a_gone_folder_go_with_it() {
        let roots = roots();
        let project = roots.folder.join("song.ocp");
        std::fs::write(&project, "x").unwrap();
        let store = sessions::Store::config();
        let meta = store
            .create(Some(&roots.folder), Some(&project), Some("Bass"), None)
            .unwrap();
        let later = SystemTime::now() + STALE_AFTER + DAY;
        assert!(
            roots.checked_sweep(later, None).is_empty(),
            "the folder is there"
        );
        std::fs::remove_dir_all(&roots.folder).unwrap();
        let removed = roots.checked_sweep(later, None);
        assert_eq!(removed.len(), 1);
        assert_eq!(removed[0].kind, DataKind::Conversations);
        assert!(store.find(&meta.id).is_err());
    }

    #[test]
    fn removing_by_hand_needs_a_gone_project() {
        let roots = roots();
        let project = roots.folder.join("song.ocp");
        std::fs::write(&project, "x").unwrap();
        history_for(&project);
        let key = super::super::path_key(&project);
        assert!(remove(DataKind::History, &key, None, &|_| false).is_err());
        std::fs::remove_file(&project).unwrap();
        assert!(
            remove(DataKind::History, &key, Some(&project), &|_| false).is_err(),
            "it is open"
        );
        assert!(remove(DataKind::History, &key, None, &|_| false).is_ok());
        assert!(!journal::dir_for(&project).exists());
    }

    #[test]
    fn passive_inventory_and_startup_preserve_every_marked_store() {
        let roots = roots();
        let recovery = roots.dir.path().join("recovery");
        let folder = roots.folder.join("Documents");
        std::fs::create_dir(&folder).unwrap();
        let project = folder.join("song.ocp");
        std::fs::write(&project, "saved").unwrap();
        history_for(&project);
        project_instructions::Store::config()
            .save(&project, "note")
            .unwrap();
        let session = sessions::Store::config()
            .create(Some(&folder), Some(&project), Some("Demo"), None)
            .unwrap();
        let copy =
            crate::autosave::write_copy(&recovery, Some(&project), None, "", "unsaved", 1).unwrap();
        std::fs::remove_dir_all(&folder).unwrap();
        let later = SystemTime::now() + STALE_AFTER + DAY;
        let access = OwnerAccess::StoredOnly;
        let before = inventory_in(later, &recovery, access);
        assert_eq!(before.len(), 4, "{before:?}");
        assert!(before.iter().all(|item| !item.gone && !item.due));
        for open in [Some(project.as_path()), None] {
            let removed = sweep_with(
                later,
                open,
                &|_| panic!("unexpected cleanup"),
                &recovery,
                access,
            );
            assert!(removed.is_empty());
        }
        assert_eq!(std::fs::read_to_string(copy.path).unwrap(), "unsaved");
        assert!(sessions::Store::config().find(&session.id).is_ok());
        let checked = inventory_in(later, &recovery, OwnerAccess::Inspect);
        assert_eq!(checked.len(), 4);
        assert!(checked.iter().all(|item| item.gone && item.due));
    }

    #[test]
    fn passive_startup_defers_unknown_keep_keys_but_still_retires_unmarked_copies_when_closed() {
        let roots = roots();
        let recovery = roots.folder.join("recovery");
        let project = roots.folder.join("draft.ocp");
        let copy =
            crate::autosave::write_copy(&recovery, Some(&project), None, "", "draft", 1).unwrap();
        let key = super::super::path_key(&project);
        std::fs::remove_file(recovery.join(format!("{key}.owner"))).unwrap();
        let later = SystemTime::now() + STALE_AFTER + DAY;
        let access = OwnerAccess::StoredOnly;
        sweep_with(later, Some(&project), &|_| false, &recovery, access);
        assert_eq!(std::fs::read_to_string(&copy.path).unwrap(), "draft");
        sweep_with(later, None, &|_| false, &recovery, access);
        assert!(!Path::new(&copy.path).exists());
    }

    #[test]
    fn a_project_restored_after_inventory_keeps_its_history() {
        let roots = roots();
        let project = roots.folder.join("restored.ocp");
        history_for(&project);
        let key = super::super::path_key(&project);
        let item = roots
            .inventory(SystemTime::now() + STALE_AFTER + DAY)
            .into_iter()
            .find(|item| item.kind == DataKind::History && item.key == key)
            .unwrap();
        assert!(item.due);
        std::fs::write(&project, "restored").unwrap();
        assert!(matches!(
            remove_item(&item, &|_| false, &roots.folder, None),
            Err(DataRemoveError::NotGone)
        ));
        assert!(journal::dir_for(&project).exists());
    }

    #[test]
    fn history_cleanup_rechecks_the_marker_and_timestamps_under_lock() {
        let roots = roots();
        let project = roots.folder.join("lost.ocp");
        history_for(&project);
        let dir = journal::dir_for(&project);
        let later = SystemTime::now() + STALE_AFTER + DAY;
        let item = inventory_in(later, &roots.folder, OwnerAccess::Inspect)
            .into_iter()
            .find(|item| item.kind == DataKind::History && item.due)
            .unwrap();
        let clean = || remove_item(&item, &|_| false, &roots.folder, Some(later));
        let state = dir.join("state.json");
        std::fs::create_dir(&state).unwrap();
        assert!(clean().is_err());
        std::fs::remove_dir(&state).unwrap();
        std::fs::write(dir.join("project.json"), [0xff]).unwrap();
        assert!(clean().is_err());
        assert!(dir.exists());
        history_for(&project);
        clean().unwrap();
        assert!(!dir.exists());
    }

    #[test]
    fn data_updated_after_inventory_survives_automatic_cleanup() {
        let roots = roots();
        let project = roots.folder.join("score.ocp");
        std::fs::write(&project, "saved").unwrap();
        history_for(&project);
        let marker = std::fs::read_dir(journal::dir_for(&project))
            .unwrap()
            .next()
            .unwrap()
            .unwrap()
            .path();
        let notes = project_instructions::Store::config();
        notes.save(&project, "new idea").unwrap();
        let note = notes
            .root()
            .join(format!("{}.md", super::super::path_key(&project)));
        let sessions = sessions::Store::config();
        let session = sessions
            .create(Some(&roots.folder), Some(&project), None, None)
            .unwrap();
        let session_dir = sessions.find(&session.id).unwrap().0;
        let meta = session_dir.join(sessions::META_FILE);
        std::fs::write(session_dir.join(sessions::MESSAGES_FILE), "").unwrap();
        std::fs::remove_dir_all(&roots.folder).unwrap();
        let recovery = roots.dir.path().join("recovery");
        let later = SystemTime::now() + STALE_AFTER + DAY;
        let pending = inventory_in(later, &recovery, OwnerAccess::Inspect);
        assert_eq!(pending.len(), 3);
        assert!(pending.iter().all(|item| item.due));
        for file in [&marker, &note, &meta] {
            std::fs::File::options()
                .write(true)
                .open(file)
                .unwrap()
                .set_modified(later - DAY)
                .unwrap();
        }
        for item in pending {
            assert!(remove_item(&item, &|_| false, &recovery, Some(later)).is_err());
        }
        assert!(marker.exists() && note.exists() && meta.exists());
        assert!(
            inventory_in(later, &recovery, OwnerAccess::Inspect)
                .iter()
                .all(|item| !item.due)
        );
    }

    #[test]
    fn both_startup_passes_keep_open_or_locked_recovery_copies() {
        let roots = roots();
        let recovery = roots.folder.join("recovery");
        let project = roots.folder.join("held.ocp");
        std::fs::write(&project, "saved").unwrap();
        let copy =
            crate::autosave::write_copy(&recovery, Some(&project), None, "", "edits", 1).unwrap();
        let later = SystemTime::now() + STALE_AFTER + DAY;
        let lock = super::super::project_lock_path(&project);
        std::fs::create_dir_all(lock.parent().unwrap()).unwrap();
        std::fs::remove_file(&project).unwrap();

        assert!(sweep_in(later, Some(&project), &|_| false, &recovery).is_empty());
        assert_eq!(std::fs::read_to_string(&copy.path).unwrap(), "edits");
        let foreign = crate::private_fs::lock(
            &lock,
            crate::private_fs::LockMode::Exclusive,
            crate::private_fs::LockWait::NoWait,
        )
        .unwrap();
        assert!(sweep_in(later, None, &|_| false, &recovery).is_empty());
        assert_eq!(std::fs::read_to_string(&copy.path).unwrap(), "edits");
        drop(foreign);

        let removed = sweep_in(later, None, &|_| false, &recovery);
        assert_eq!(removed.len(), 1);
        assert_eq!(removed[0].kind, DataKind::Recovery);
        assert!(!Path::new(&copy.path).exists());
    }

    #[test]
    fn a_fresh_copy_after_inventory_survives_automatic_cleanup() {
        let roots = roots();
        let recovery = roots.folder.join("recovery");
        let project = roots.folder.join("lost.ocp");
        std::fs::write(&project, "saved").unwrap();
        let copy =
            crate::autosave::write_copy(&recovery, Some(&project), None, "", "edits", 1).unwrap();
        std::fs::remove_file(&project).unwrap();
        let later = SystemTime::now() + STALE_AFTER + DAY;
        let item = inventory_in(later, &recovery, OwnerAccess::Inspect)
            .into_iter()
            .find(|item| item.kind == DataKind::Recovery)
            .unwrap();
        assert!(item.due);
        std::fs::File::options()
            .write(true)
            .open(&copy.path)
            .unwrap()
            .set_modified(later - DAY)
            .unwrap();
        assert!(remove_item(&item, &|_| false, &recovery, Some(later)).is_err());
        assert_eq!(std::fs::read_to_string(&copy.path).unwrap(), "edits");
    }

    #[test]
    fn an_unreadable_marker_after_inventory_keeps_the_recovery() {
        let roots = roots();
        let recovery = roots.folder.join("recovery");
        let project = roots.folder.join("lost.ocp");
        std::fs::write(&project, "saved").unwrap();
        let copy =
            crate::autosave::write_copy(&recovery, Some(&project), None, "", "edits", 1).unwrap();
        std::fs::remove_file(&project).unwrap();
        let later = SystemTime::now() + STALE_AFTER + DAY;
        let item = inventory_in(later, &recovery, OwnerAccess::Inspect)
            .into_iter()
            .find(|item| item.kind == DataKind::Recovery)
            .unwrap();
        assert!(item.due);
        let marker = recovery.join(format!("{}.owner", item.key));
        std::fs::write(marker, [0xff]).unwrap();
        assert!(remove_item(&item, &|_| false, &recovery, Some(later)).is_err());
        assert!(sweep_in(later, None, &|_| false, &recovery).is_empty());
        assert_eq!(std::fs::read_to_string(&copy.path).unwrap(), "edits");
    }

    #[test]
    fn data_another_process_holds_is_skipped_by_the_sweep() {
        let roots = roots();
        let gone = roots.folder.join("held.ocp");
        std::fs::write(&gone, "x").unwrap();
        history_for(&gone);
        std::fs::remove_file(&gone).unwrap();
        let lock_path = crate::project_data::project_lock_path(&gone);
        std::fs::create_dir_all(lock_path.parent().unwrap()).unwrap();
        let foreign = crate::private_fs::lock(
            &lock_path,
            crate::private_fs::LockMode::Exclusive,
            crate::private_fs::LockWait::NoWait,
        )
        .unwrap();

        let later = SystemTime::now() + STALE_AFTER + DAY;
        assert!(roots.checked_sweep(later, None).is_empty());
        assert!(journal::dir_for(&gone).exists());

        drop(foreign);
        assert_eq!(roots.checked_sweep(later, None).len(), 1);
        assert!(!journal::dir_for(&gone).exists());
    }
}
