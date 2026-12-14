//! The workspace commands through their inner functions: which directory a view
//! names, what it says about a folder that is gone, how many project files it
//! found, and the two ways a workspace can be chosen.

use std::path::{Path, PathBuf};

use crate::ai::sessions;
use crate::commands::workspace::{
    MAX_PROJECTS, current_for, detached_for, open_folder_for, open_folder_with, open_for,
};
use crate::commands::{list_for, new_for};
use crate::state::AppState;
use crate::workspaces::{self, FILE_NAME, Registry};

struct Fixture {
    dir: PathBuf,
    _guard: sessions::TestRootGuard,
    _workspaces: workspaces::TestRootGuard,
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn fixture(label: &str) -> Fixture {
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!(
        "oc-command-workspace-{label}-{}-{stamp}",
        std::process::id()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let guard = sessions::test_root(dir.join("sessions"));
    let workspace_guard = workspaces::test_root(dir.join("state"));
    Fixture {
        dir,
        _guard: guard,
        _workspaces: workspace_guard,
    }
}

const PROJECT: &str = "@ocp \"0.2.0\"\n\n@project \"fixture\"\n  tempo: 128\n";

fn folder(root: &Path, name: &str) -> PathBuf {
    let dir = root.join(name);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn project(dir: &Path, name: &str) -> PathBuf {
    let path = dir.join(name);
    std::fs::write(&path, PROJECT).unwrap();
    path
}

fn canonical(path: &Path) -> String {
    path.canonicalize().unwrap().to_string_lossy().to_string()
}

fn open_project(state: &AppState, path: &Path) {
    let mut inner = state.lock_inner();
    inner.file_path = Some(path.to_path_buf());
}

#[test]
fn passive_recents_do_not_report_availability_and_forget_uses_the_stored_path() {
    let fixture = fixture("recents");
    let path = fixture.dir.join("state").join(FILE_NAME);
    let registry = Registry::new(&path);
    let songs = folder(&fixture.dir, "songs");
    let entry = registry
        .remember(&songs, "2026-10-30T08:00:00.000Z")
        .unwrap();
    let listed = registry.list().unwrap();
    assert_eq!(listed.as_slice(), std::slice::from_ref(&entry));
    assert!(!std::fs::read_to_string(&path).unwrap().contains("exists"));

    std::fs::remove_dir(&songs).unwrap();
    assert_eq!(registry.list().unwrap(), listed);
    let wire = serde_json::to_value(registry.list().unwrap()).unwrap();
    assert!(wire[0].get("exists").is_none());
    registry.forget(Path::new(&entry.path)).unwrap();
    assert!(registry.list().unwrap().is_empty());
}

#[test]
fn an_unavailable_recent_preserves_scope_and_order_until_retry() {
    let fixture = fixture("retry");
    let state = AppState::new();
    let registry = Registry::config();
    let songs = folder(&fixture.dir, "songs");
    open_folder_for(&state, &songs).unwrap();
    let other = folder(&fixture.dir, "other");
    let prior = open_folder_for(&state, &other).unwrap();
    let recents = registry.list().unwrap();

    std::fs::remove_dir(&songs).unwrap();
    assert!(open_folder_for(&state, &songs).is_err());
    assert_eq!(current_for(&state), prior);
    // A file at the same path is not a project selection.
    std::fs::write(&songs, PROJECT).unwrap();
    assert!(open_folder_for(&state, &songs).is_err());
    assert_eq!(current_for(&state), prior);

    std::fs::remove_file(&songs).unwrap();
    std::fs::create_dir(&songs).unwrap();
    project(&songs, "restored.ocp");
    let denied = open_folder_with(&state, &songs, |_| {
        Err(std::io::ErrorKind::PermissionDenied.into())
    });
    assert!(denied.is_err());
    assert_eq!(current_for(&state), prior);
    assert_eq!(registry.list().unwrap(), recents);

    let retry = open_folder_for(&state, &songs).unwrap();
    assert!(retry.exists);
    assert_eq!(retry.projects[0].name, "restored.ocp");
    assert_eq!(current_for(&state), retry);
}

#[cfg(unix)]
#[test]
fn forgetting_a_retargeted_recent_does_not_forget_the_target() {
    let fixture = fixture("retargeted");
    let registry = Registry::config();
    let songs = folder(&fixture.dir, "songs");
    let other = folder(&fixture.dir, "other");
    let first = registry.remember(&songs, "first").unwrap();
    let second = registry.remember(&other, "second").unwrap();
    std::fs::remove_dir(&songs).unwrap();
    std::os::unix::fs::symlink(&other, &songs).unwrap();
    registry.forget(Path::new(&first.path)).unwrap();
    assert_eq!(registry.list().unwrap(), [second]);
}

#[test]
fn a_chosen_workspace_is_not_the_open_projects_directory() {
    let fixture = fixture("chosen");
    let state = AppState::new();
    let a = folder(&fixture.dir, "a");
    let open_file = project(&a, "song.ocp");
    open_project(&state, &open_file);
    let b = folder(&fixture.dir, "b");
    project(&b, "other.ocp");

    // Choosing another directory answers with that directory, not with the one
    // the open file belongs to.
    let opened = open_for(&state, b.to_str().unwrap()).unwrap();
    assert_eq!(opened.path.as_deref(), Some(canonical(&b).as_str()));
    assert_eq!(opened.name.as_deref(), Some("b"));
    assert!(opened.chosen, "the answer names a chosen directory");
    assert!(!opened.detached);
    assert_eq!(
        opened
            .projects
            .iter()
            .map(|project| project.name.as_str())
            .collect::<Vec<_>>(),
        ["other.ocp"]
    );
    assert_eq!(opened.total_projects, 1);

    // Reading the current workspace must not fall back to the open file either.
    let current = current_for(&state);
    assert_eq!(current.path, opened.path);
    assert_eq!(current.name.as_deref(), Some("b"));

    // The conversation created now belongs to the chosen directory and records
    // the file the panel still has open.
    let session = new_for(&state, None, Some("in b"), None).unwrap();
    assert_eq!(
        session.workspace.as_deref(),
        Some(canonical(&b).as_str()),
        "the session is scoped to the chosen workspace"
    );
    assert_eq!(
        session
            .project_path
            .as_ref()
            .map(crate::ai::sessions::BoundProject::as_str),
        Some(canonical(&open_file).as_str())
    );
    let listed = list_for(&state, None, false).unwrap();
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].id, session.id);
}

#[test]
fn a_workspace_whose_folder_is_gone_says_so_and_lists_nothing() {
    let fixture = fixture("gone");
    let state = AppState::new();
    let dir = folder(&fixture.dir, "songs");
    project(&dir, "song.ocp");
    let opened = open_for(&state, dir.to_str().unwrap()).unwrap();
    assert!(opened.exists);
    let path = opened.path.clone().unwrap();

    std::fs::remove_dir_all(&dir).unwrap();

    // The answer still names the directory, so the chooser can show which
    // workspace was lost; it does not report project files it cannot read.
    let current = current_for(&state);
    assert_eq!(current.path.as_deref(), Some(path.as_str()));
    assert!(!current.exists);
    assert!(current.projects.is_empty());
    assert_eq!(current.total_projects, 0);
}

#[test]
fn a_workspace_past_the_list_cap_reports_the_total_it_cut() {
    let fixture = fixture("many");
    let state = AppState::new();
    let dir = folder(&fixture.dir, "many");
    for index in 0..MAX_PROJECTS + 5 {
        project(&dir, &format!("{index:03}.ocp"));
    }

    let opened = open_for(&state, dir.to_str().unwrap()).unwrap();
    assert_eq!(opened.projects.len(), MAX_PROJECTS);
    assert_eq!(opened.total_projects, MAX_PROJECTS + 5);
    // The list is the first names in order, so the count is the only thing that
    // tells the user files are missing.
    assert_eq!(opened.projects[0].name, "000.ocp");
    assert_eq!(
        opened.projects[MAX_PROJECTS - 1].name,
        format!("{:03}.ocp", MAX_PROJECTS - 1)
    );
}

#[test]
fn a_registry_that_cannot_be_written_still_opens_the_folder() {
    let fixture = fixture("registry");
    // A directory where the registry file belongs makes every write fail.
    std::fs::create_dir_all(fixture.dir.join("state").join(FILE_NAME)).unwrap();
    let registry = Registry::new(fixture.dir.join("state").join(FILE_NAME));
    assert!(registry.list().unwrap().is_empty());

    let state = AppState::new();
    let dir = folder(&fixture.dir, "songs");
    project(&dir, "song.ocp");

    let opened = open_for(&state, dir.to_str().unwrap()).unwrap();
    assert_eq!(opened.path.as_deref(), Some(canonical(&dir).as_str()));
    assert_eq!(opened.projects.len(), 1);
    // The recents are a convenience, so the failure stays a warning.
    assert!(registry.list().unwrap().is_empty());
}

#[test]
fn detached_still_follows_the_open_project() {
    let fixture = fixture("detached");
    let state = AppState::new();
    let a = folder(&fixture.dir, "a");
    let first = project(&a, "song.ocp");
    open_project(&state, &first);

    let detached = detached_for(&state);
    assert!(detached.detached);
    assert!(!detached.chosen, "no directory was chosen");
    assert_eq!(detached.path.as_deref(), Some(canonical(&a).as_str()));

    // Opening another project elsewhere moves the scope without another choice.
    let b = folder(&fixture.dir, "b");
    let second = project(&b, "other.ocp");
    open_project(&state, &second);
    assert_eq!(
        current_for(&state).path.as_deref(),
        Some(canonical(&b).as_str())
    );

    let session = new_for(&state, None, Some("no workspace"), None).unwrap();
    assert_ne!(session.workspace_key, sessions::DETACHED_KEY);
    assert_eq!(session.workspace.as_deref(), Some(canonical(&b).as_str()));
}
