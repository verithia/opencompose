//! The workspace commands: which directory the operator works in, the project
//! files it holds, and the recent directories the start surface lists.
//!
//! The current workspace lives on [`AppStateInner`], not in the panel: closing
//! the sidebar or switching tabs unmounts the panel, and the scope must survive
//! that. Conversations are scoped by [`scoped_workspace`], which is the one
//! place that decides between the chosen directory, the open project's
//! directory, and `detached`.
use crate::commands::sessions;
use crate::state::{AppState, AppStateInner, WorkspaceChoice};
use crate::workspaces::{self, Registry, WorkspaceEntry};
use serde::Serialize;
use std::path::{Path, PathBuf};
use tauri::State;

/// How many `.ocp` files one directory lists. A folder past this reports the
/// total it found, and the extra files stay reachable by path.
pub const MAX_PROJECTS: usize = 200;

/// The workspace, as the commands answer: the directory conversations are
/// scoped to, whether the operator chose to work without one, and the project
/// files to open. A view with no path and `detached: false` is the start
/// surface's state: nothing chosen yet.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct WorkspaceView {
    pub path: Option<String>,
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
pub fn workspace_current(state: State<AppState>) -> WorkspaceView {
    current_for(&state)
}

/// Adopts a directory, or the directory of a project file, as the workspace and
/// remembers it. The caller lists the answer's `projects` to open one.
#[tauri::command]
pub fn workspace_open(
    app: tauri::AppHandle,
    path: String,
    folder_only: Option<bool>,
    state: State<AppState>,
) -> Result<WorkspaceView, String> {
    let view = if folder_only == Some(true) {
        open_folder_for(&state, Path::new(&path))?
    } else {
        open_for(&state, &path)?
    };
    crate::agent_api::session::conversation_changed(&app);
    Ok(view)
}

/// Continues without a workspace: conversations live under `detached` until a
/// project is opened, which scopes them to its directory as before.
#[tauri::command]
pub fn workspace_detached(app: tauri::AppHandle, state: State<AppState>) -> WorkspaceView {
    if let Err(error) = Registry::config().clear_selection() {
        log::warn!("[workspace] could not forget the active directory: {error}");
    }
    let view = detached_for(&state);
    crate::agent_api::session::conversation_changed(&app);
    view
}

/// Drops one directory from the recents and answers with the new list.
#[tauri::command]
pub fn workspace_forget(
    state: State<AppState>,
    path: String,
) -> Result<Vec<WorkspaceEntry>, String> {
    forget_for(&state, Path::new(&path))
}

pub(super) fn forget_for(state: &AppState, path: &Path) -> Result<Vec<WorkspaceEntry>, String> {
    let registry = Registry::config();
    registry.forget(path)?;
    {
        let mut inner = state.lock_inner();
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
    let (choice, file) = {
        let inner = state.lock_inner();
        (inner.workspace.clone(), inner.file_path.clone())
    };
    view(choice, file, None)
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
    inner.workspace = Some(choice);
    // Leaving a scope closes its conversation even when the next workspace
    // has no sessions. Returning to it must acquire a fresh lock.
    if effective_workspace(&inner) != previous {
        inner.session_lock = None;
    }
    let choice = inner.workspace.clone();
    let file = inner.file_path.clone();
    drop(inner);
    view(choice, file, projects)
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
pub(super) fn selected_for(project: &Path) -> Option<PathBuf> {
    let root = Registry::config().selected()?;
    included(&root, project)?;
    std::fs::read_dir(&root).ok()?;
    Some(root)
}

/// The outgoing file can be a picker alias. Resolve its directory off the
/// main thread, and only use that identity if the file still matches at commit.
pub(super) struct LaunchScope {
    forget_epoch: u64,
    selected: Option<PathBuf>,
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
            && let Some(root) = self.selected
            && inner
                .file_path
                .as_ref()
                .is_some_and(|file| file.starts_with(&root))
        {
            inner.workspace = Some(WorkspaceChoice::Folder(root));
        }
        // CLI and Finder provide a canonical file. No directory I/O here.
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
