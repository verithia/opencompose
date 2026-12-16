//! The workspace commands: which directory the operator works in, the project
//! files it holds, and the recent directories the start surface lists.
//!
//! The current workspace lives on [`AppStateInner`], not in the panel: closing
//! the sidebar or switching tabs unmounts the panel, and the scope must survive
//! that. Conversations are scoped by [`scoped_workspace`], which is the one
//! place that decides between the chosen directory, the open project's
//! directory, and `detached`.
use crate::commands::{sessions, shared::run_blocking};
use crate::project_ownership::identity_of;
use crate::state::{AppState, AppStateInner, WorkspaceChoice};
use crate::workspaces::{self, Registry, WorkspaceEntry};
use serde::{Deserialize, Serialize};
use std::fs::File;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use tauri::Manager;

/// How many `.ocp` files one directory lists. A folder past this reports the
/// total it found, and the extra files stay reachable by path.
pub const MAX_PROJECTS: usize = 200;

// Registry changes and the corresponding live choices must stay ordered when
// the command bodies run on separate blocking workers.
static WORKSPACE_MUTATION: Mutex<()> = Mutex::new(());

/// The workspace, as the commands answer: the directory conversations are
/// scoped to, whether the operator chose to work without one, and the project
/// files to open. A view with no path and `detached: false` is the start
/// surface's state: nothing chosen yet.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct WorkspaceView {
    pub path: Option<String>,
    pub selection_epoch: u64,
    pub name: Option<String>,
    pub detached: bool,
    /// True when a directory was chosen, not merely adopted from the open file.
    pub chosen: bool,
    /// False when there is no directory or its contents cannot be listed.
    pub exists: bool,
    pub projects: Vec<WorkspaceProject>,
    /// The `.ocp` files the directory holds before [`MAX_PROJECTS`] cut the list.
    pub total_projects: usize,
}

/// Committed conversation scope, independent of directory enumeration.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WorkspaceScope {
    pub path: Option<String>,
    pub selection_epoch: u64,
    pub chosen: bool,
    pub detached: bool,
}

pub(super) fn scope_snapshot(inner: &AppStateInner) -> WorkspaceScope {
    WorkspaceScope {
        path: scoped_workspace(inner, None).map(|path| path.to_string_lossy().into_owned()),
        selection_epoch: inner.workspace_epoch,
        chosen: matches!(inner.workspace, Some(WorkspaceChoice::Folder(_))),
        detached: matches!(inner.workspace, Some(WorkspaceChoice::Detached)),
    }
}

/// One `.ocp` file in the workspace.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct WorkspaceProject {
    pub name: String,
    pub path: String,
}

/// Recent workspaces, newest first.
#[tauri::command]
pub fn workspaces_list() -> Result<Vec<WorkspaceEntry>, String> {
    Registry::config().list()
}

/// Current workspace for the active project.
#[tauri::command]
pub async fn workspace_current(app: tauri::AppHandle) -> Result<WorkspaceView, String> {
    run_blocking(move || Ok(current_for(&app.state::<AppState>()))).await
}

/// Adopts a directory, or the directory of a project file, as the workspace and
/// remembers it. The caller lists the answer's `projects` to open one.
#[tauri::command]
pub async fn workspace_open(
    app: tauri::AppHandle,
    path: String,
    folder_only: Option<bool>,
) -> Result<WorkspaceView, String> {
    let handle = app.clone();
    let view = run_blocking(move || {
        let _mutation = WORKSPACE_MUTATION
            .lock()
            .map_err(|error| error.to_string())?;
        let state = handle.state::<AppState>();
        if folder_only == Some(true) {
            open_folder_for(&state, Path::new(&path))
        } else {
            open_for(&state, &path)
        }
    })
    .await?;
    crate::agent_api::session::conversation_changed(&app);
    Ok(view)
}

/// Continues without a workspace: conversations live under `detached` until a
/// project is opened, which scopes them to its directory as before.
#[tauri::command]
pub async fn workspace_detached(app: tauri::AppHandle) -> Result<WorkspaceView, String> {
    let handle = app.clone();
    let view = run_blocking(move || {
        let _mutation = WORKSPACE_MUTATION
            .lock()
            .map_err(|error| error.to_string())?;
        if let Err(error) = Registry::config().clear_selection() {
            log::warn!("[workspace] could not forget the active directory: {error}");
        }
        Ok(detached_for(&handle.state::<AppState>()))
    })
    .await?;
    crate::agent_api::session::conversation_changed(&app);
    Ok(view)
}

/// Drops one directory from the recents and answers with the new list.
#[tauri::command]
pub async fn workspace_forget(
    app: tauri::AppHandle,
    path: String,
) -> Result<Vec<WorkspaceEntry>, String> {
    run_blocking(move || {
        let _mutation = WORKSPACE_MUTATION
            .lock()
            .map_err(|error| error.to_string())?;
        forget_for(&app.state::<AppState>(), Path::new(&path))
    })
    .await
}

pub(super) fn forget_for(state: &AppState, path: &Path) -> Result<Vec<WorkspaceEntry>, String> {
    let registry = Registry::config();
    {
        let mut inner = state.lock_inner();
        registry.forget(path)?;
        inner.workspace_forget_epoch = inner.workspace_forget_epoch.wrapping_add(1);
    }
    registry.list()
}

/// The directory conversations are scoped to.
///
/// `requested` is a project a caller named explicitly: it names its own
/// workspace, because a request about one file is about that file's directory.
/// Without one, the chosen directory wins; without that, the open project's
/// directory; with neither there is no workspace, and conversations live under
/// `detached`.
pub fn scoped_workspace(inner: &AppStateInner, requested: Option<&Path>) -> Option<PathBuf> {
    if let Some(project) = requested {
        return sessions::workspace_of(Some(project));
    }
    match &inner.workspace {
        Some(WorkspaceChoice::Folder(dir)) => Some(dir.clone()),
        Some(WorkspaceChoice::Detached) | None => {
            sessions::workspace_of(inner.file_path.as_deref())
        }
    }
}

/// Current workspace for a project.
pub fn current_for(state: &AppState) -> WorkspaceView {
    let (choice, file, epoch) = {
        let inner = state.lock_inner();
        (
            inner.workspace.clone(),
            inner.file_path.clone(),
            inner.workspace_epoch,
        )
    };
    view(choice, file, epoch, None)
}

/// Open a workspace for a project.
pub fn open_for(state: &AppState, path: &str) -> Result<WorkspaceView, String> {
    let dir = adopt(path)?;
    // An ordinary file picker adopts the file's directory even when it
    // happens to be below the current one. Only an unchanged directory
    // keeps the existing explicit selection in the registry.
    let unchanged = {
        let inner = state.lock_inner();
        inner.file_path.as_deref() == Some(Path::new(path))
            && matches!(&inner.workspace, Some(WorkspaceChoice::Folder(root)) if root == &dir)
    };
    if unchanged && included(&dir, Path::new(path)).is_some() {
        return Ok(current_for(state));
    }
    open_directory(state, &dir, list_projects, false)
}

/// A folder selected from recents must not adopt its parent if a file now
/// occupies the stored path.
pub(super) fn open_folder_for(state: &AppState, path: &Path) -> Result<WorkspaceView, String> {
    open_folder_with(state, path, list_projects)
}

pub(super) fn open_folder_with(
    state: &AppState,
    path: &Path,
    list: impl FnOnce(&Path) -> std::io::Result<Projects>,
) -> Result<WorkspaceView, String> {
    open_directory(state, path, list, true)
}

fn open_directory(
    state: &AppState,
    path: &Path,
    list: impl FnOnce(&Path) -> std::io::Result<Projects>,
    explicit: bool,
) -> Result<WorkspaceView, String> {
    let dir = workspaces::canonical_dir(path)?;
    // A directory may allow metadata but deny listing. Check the contents
    // before changing either the conversation scope or the recent order.
    let projects = list(&dir).map_err(|error| format!("workspace {}: {error}", dir.display()))?;
    // The recents are a convenience: a registry that cannot be written must not
    // stop the operator from working in the directory.
    let registry = Registry::config();
    let now = crate::ai::sessions::now();
    let remembered = if explicit {
        registry.remember_as(&dir, &now, true)
    } else {
        registry.remember(&dir, &now)
    };
    if let Err(error) = remembered {
        log::warn!("[workspace] recents not updated: {error}");
    }
    Ok(select_workspace(
        state,
        WorkspaceChoice::Folder(dir),
        Some(projects),
    ))
}

/// Detached workspace for a project.
pub fn detached_for(state: &AppState) -> WorkspaceView {
    select_workspace(state, WorkspaceChoice::Detached, None)
}

fn effective_workspace(inner: &AppStateInner) -> Option<PathBuf> {
    scoped_workspace(inner, None).map(|path| workspaces::canonical_dir(&path).unwrap_or(path))
}

type Projects = (Vec<WorkspaceProject>, usize);

fn select_workspace(
    state: &AppState,
    choice: WorkspaceChoice,
    projects: Option<Projects>,
) -> WorkspaceView {
    let mut inner = state.lock_inner();
    let previous = effective_workspace(&inner);
    set_choice(&mut inner, choice);
    // Leaving a scope closes its conversation even when the next workspace
    // has no sessions. Returning to it must acquire a fresh lock.
    if effective_workspace(&inner) != previous {
        inner.session_lock = None;
    }
    let (choice, file, epoch) = (
        inner.workspace.clone(),
        inner.file_path.clone(),
        inner.workspace_epoch,
    );
    drop(inner);
    view(choice, file, epoch, projects)
}

pub(crate) fn set_choice(inner: &mut AppStateInner, choice: WorkspaceChoice) {
    if inner.workspace.as_ref() != Some(&choice) {
        inner.workspace_epoch += 1;
        inner.workspace = Some(choice);
    }
}

/// The directory a workspace request names: the path itself, or the directory of
/// a project file. It must exist.
fn adopt(path: &str) -> Result<PathBuf, String> {
    let named = Path::new(path);
    let metadata = std::fs::metadata(named)
        .map_err(|error| format!("workspace {}: {error}", named.display()))?;
    let dir = if metadata.is_dir() {
        named.to_path_buf()
    } else {
        named
            .parent()
            .filter(|parent| !parent.as_os_str().is_empty())
            .map(Path::to_path_buf)
            .ok_or_else(|| format!("workspace {}: has no directory", named.display()))?
    };
    Ok(dir)
}

/// CLI and Finder normalize file paths on entry. A changed file, a symlink
/// alias or an unrelated remembered root must never broaden this scope.
fn included<'a>(root: &Path, file: &'a Path) -> Option<&'a Path> {
    let relative = file.strip_prefix(root).ok()?;
    if !root.is_absolute()
        || !relative.extension()?.eq_ignore_ascii_case("ocp")
        || !relative
            .components()
            .all(|part| matches!(part, std::path::Component::Normal(_)))
        || !root.symlink_metadata().ok()?.is_dir()
        || root.canonicalize().ok()? != root
    {
        return None;
    }
    let mut cursor = root.to_owned();
    for part in relative.parent()?.components() {
        cursor.push(part);
        if !cursor.symlink_metadata().ok()?.is_dir() {
            return None;
        }
    }
    if !file.symlink_metadata().ok()?.is_file() || file.canonicalize().ok()? != file {
        return None;
    }
    Some(relative)
}

/// Resolve alongside file parsing, before the document installation takes
/// the application lock. Only the explicit choice can expand the scope.
fn selected_for(project: &Path) -> Option<(PathBuf, File)> {
    let root = Registry::config().selected()?;
    let directory = open_directory_handle(&root)?;
    included(&root, project)?;
    std::fs::read_dir(&root).ok()?;
    Some((root, directory))
}

fn open_directory_handle(path: &Path) -> Option<File> {
    let mut options = std::fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
        use windows_sys::Win32::Storage::FileSystem::{
            FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT,
        };
        options.custom_flags(FILE_FLAG_OPEN_REPARSE_POINT | FILE_FLAG_BACKUP_SEMANTICS);
        let file = options.open(path).ok()?;
        let metadata = file.metadata().ok()?;
        return (metadata.is_dir()
            && metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT == 0)
            .then_some(file);
    }
    #[cfg(not(windows))]
    {
        let file = options.open(path).ok()?;
        file.metadata().ok()?.is_dir().then_some(file)
    }
}

fn still_names_directory(root: &Path, original: &File) -> bool {
    let Some(identity) = identity_of(original).ok().flatten() else {
        return false;
    };
    open_directory_handle(root).and_then(|current| identity_of(&current).ok().flatten())
        == Some(identity)
}

/// The outgoing file can be a picker alias. Resolve its directory off the
/// main thread, and only use that identity if the file still matches at commit.
pub(super) struct LaunchScope {
    forget_epoch: u64,
    selected: Option<(PathBuf, File)>,
    previous: Option<(PathBuf, PathBuf)>,
}

impl LaunchScope {
    pub(super) fn prepare(project: &Path, previous: Option<PathBuf>, forget_epoch: u64) -> Self {
        Self {
            forget_epoch,
            selected: selected_for(project),
            previous: previous.and_then(|file| {
                let dir = workspaces::canonical_dir(file.parent()?).ok()?;
                Some((file, dir))
            }),
        }
    }

    pub(super) fn install<T, E>(
        self,
        inner: &mut AppStateInner,
        install: impl FnOnce(&mut AppStateInner) -> Result<T, E>,
    ) -> Result<T, E> {
        let outgoing = inner.file_path.clone();
        let result = install(inner)?;
        // An explicit folder in this window scopes both documents. Detached
        // follows the file but excludes restoration of a persisted choice.
        if matches!(inner.workspace, Some(WorkspaceChoice::Folder(_))) {
            return Ok(result);
        }
        let previous = match self.previous {
            Some((file, dir)) if Some(&file) == outgoing.as_ref() => Some(dir),
            _ => outgoing
                .as_deref()
                .and_then(Path::parent)
                .map(Path::to_owned),
        };
        if inner.workspace.is_none()
            && self.forget_epoch == inner.workspace_forget_epoch
            && let Some((root, original)) = self.selected
            && inner.file_path.as_ref().is_some_and(|file| {
                file.starts_with(&root)
                    && file.canonicalize().is_ok_and(|resolved| resolved == *file)
            })
            && still_names_directory(&root, &original)
        {
            set_choice(inner, WorkspaceChoice::Folder(root));
        }
        // CLI and Finder provide a canonical file for the fallback scope.
        let next = match &inner.workspace {
            Some(WorkspaceChoice::Folder(root)) => Some(root.as_path()),
            _ => inner.file_path.as_deref().and_then(Path::parent),
        };
        if previous.as_deref() != next {
            inner.session_lock = None;
        }
        Ok(result)
    }
}

fn view(
    choice: Option<WorkspaceChoice>,
    file: Option<PathBuf>,
    epoch: u64,
    projects: Option<Projects>,
) -> WorkspaceView {
    let path = match &choice {
        Some(WorkspaceChoice::Folder(root)) => Some(root.clone()),
        _ => sessions::workspace_of(file.as_deref())
            .map(|path| workspaces::canonical_dir(&path).unwrap_or(path)),
    };
    let name = path.as_deref().map(workspaces::display_name);
    let listing = match &choice {
        Some(WorkspaceChoice::Folder(root))
            if !root.symlink_metadata().is_ok_and(|entry| entry.is_dir())
                || !root.canonicalize().is_ok_and(|dir| dir == *root) =>
        {
            None
        }
        _ => projects.or_else(|| path.as_deref().and_then(|dir| list_projects(dir).ok())),
    };
    let exists = listing.is_some();
    let (mut projects, mut total_projects) = listing.unwrap_or_default();
    // The directory scan stays shallow. Include only the open descendant,
    // disambiguating it from a top-level file with the same basename.
    if exists
        && let Some(WorkspaceChoice::Folder(root)) = &choice
        && path.as_ref() == Some(root)
        && let Some(file) = file.as_deref()
        && file.parent() != Some(root.as_path())
        && let Some(relative) = included(root, file)
        && let (Some(name), Some(location)) = (relative.to_str(), file.to_str())
    {
        projects.insert(
            0,
            WorkspaceProject {
                name: name.to_owned(),
                path: location.to_owned(),
            },
        );
        projects.truncate(MAX_PROJECTS);
        total_projects += 1;
    }
    WorkspaceView {
        selection_epoch: epoch,
        exists,
        path: path.map(|path| path.to_string_lossy().to_string()),
        name,
        detached: matches!(choice, Some(WorkspaceChoice::Detached)),
        chosen: matches!(choice, Some(WorkspaceChoice::Folder(_))),
        projects,
        total_projects,
    }
}

/// The `.ocp` files in `dir`, by name, plus how many there were.
fn list_projects(dir: &Path) -> std::io::Result<Projects> {
    let mut projects = Vec::new();
    for entry in std::fs::read_dir(dir)? {
        let entry = entry?;
        let path = entry.path();
        if path
            .extension()
            .is_some_and(|extension| extension.eq_ignore_ascii_case("ocp"))
            && path.is_file()
        {
            projects.push(WorkspaceProject {
                name: entry.file_name().to_string_lossy().to_string(),
                path: path.to_string_lossy().to_string(),
            });
        }
    }
    projects.sort_by(|left, right| {
        left.name
            .to_lowercase()
            .cmp(&right.name.to_lowercase())
            .then_with(|| left.name.cmp(&right.name))
    });
    let total = projects.len();
    projects.truncate(MAX_PROJECTS);
    Ok((projects, total))
}
