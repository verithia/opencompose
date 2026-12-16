//! The workspace commands through their inner functions: which directory a view
//! names, what it says about a folder that is gone, how many project files it
//! found, and the two ways a workspace can be chosen.

use std::path::{Path, PathBuf};

use crate::ai::sessions;
use crate::commands::workspace::{
    LaunchScope, MAX_PROJECTS, current_for, detached_for, open_folder_for, open_folder_with,
    open_for, scoped_workspace,
};
use crate::commands::{list_for, new_for, open_session_from};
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

fn restore_selected(inner: &mut crate::state::AppStateInner) {
    let path = inner.file_path.clone().unwrap();
    LaunchScope::prepare(&path, None, inner.workspace_forget_epoch)
        .install(inner, |_| Ok::<_, ()>(()))
        .unwrap();
}

#[test]
fn launched_nested_project_recovers_only_the_selected_workspace_and_its_conversations() {
    let fixture = fixture("launch-nested");
    let root = folder(&fixture.dir, "work").canonicalize().unwrap();
    let sub = folder(&root, "new");
    let path = project(&sub, "Song.ocp");
    project(&sub, "NotListed.ocp");
    let registry = Registry::config();
    let state = AppState::new();
    open_project(&state, &path);
    let chosen = open_folder_for(&state, &root).unwrap();
    assert_eq!(chosen.total_projects, 1);
    assert_eq!(
        chosen.projects[0].name,
        Path::new("new")
            .join("Song.ocp")
            .to_string_lossy()
            .into_owned()
    );
    assert_eq!(chosen.projects[0].path, canonical(&path));
    let saved = new_for(&state, None, Some("Nested song"), None).unwrap();
    let before = registry.list().unwrap();
    drop(state);

    let next = AppState::new();
    assert_eq!(current_for(&next).path, None);
    open_project(&next, &path);
    assert!(!current_for(&next).chosen);
    restore_selected(&mut next.lock_inner());
    assert_eq!(current_for(&next), chosen);
    let scoped = crate::commands::workspace::scope_snapshot(&next.lock_inner());
    assert_eq!(
        serde_json::to_value(scoped).unwrap(),
        serde_json::json!({
            "path": chosen.path,
            "selection_epoch": chosen.selection_epoch,
            "chosen": true,
            "detached": false,
        })
    );
    assert_eq!(list_for(&next, None, false).unwrap()[0].id, saved.id);
    assert_eq!(registry.list().unwrap(), before);
    assert_eq!(scoped_workspace(&next.lock_inner(), Some(&path)), Some(sub));
}

#[test]
fn a_picked_descendant_adopts_its_own_directory_after_file_installation() {
    let fixture = fixture("picker");
    let root = folder(&fixture.dir, "songs").canonicalize().unwrap();
    let direct = project(&root, "First.ocp");
    let sub = folder(&root, "versions");
    let nested = project(&sub, "Second.ocp");
    let registry = Registry::config();
    for explicit in [false, true] {
        let state = AppState::new();
        if explicit {
            open_folder_for(&state, &root).unwrap();
        }
        open_project(&state, &direct);
        open_for(&state, direct.to_str().unwrap()).unwrap();
        assert_eq!(registry.selected(), explicit.then(|| root.clone()));
        // The chooser has already installed the new picker result when
        // workspace_open runs. Being the current file does not prove a re-click.
        open_project(&state, &nested);
        let view = open_for(&state, nested.to_str().unwrap()).unwrap();
        assert_eq!(view.path.as_deref(), sub.to_str());
        assert_eq!(registry.selected(), None);
        assert_eq!(
            scoped_workspace(&state.lock_inner(), None),
            Some(sub.clone())
        );
    }
}

#[test]
fn a_warm_launch_compares_the_outgoing_and_final_conversation_scopes_only_on_success() {
    let fixture = fixture("warm-launch");
    let root = folder(&fixture.dir, "songs").canonicalize().unwrap();
    let top = project(&root, "Song.ocp");
    let nested = project(&folder(&root, "versions"), "Other.ocp");
    let outside = project(&folder(&fixture.dir, "outside"), "First.ocp")
        .canonicalize()
        .unwrap();
    open_folder_for(&AppState::new(), &root).unwrap();
    for (from, to, keep) in [
        (&outside, &top, false),
        (&top, &nested, true),
        (&top, &outside, false),
    ] {
        let state = AppState::new();
        open_project(&state, from);
        let session = new_for(&state, None, Some("Previous"), None).unwrap();
        open_session_from(&state, &sessions::Store::config(), &session.id, None).unwrap();
        let held = || {
            state
                .lock_inner()
                .session_lock
                .as_ref()
                .map(|lock| lock._guard.generation())
        };
        let generation = held().unwrap();
        let scope = || LaunchScope::prepare(to, Some(from.to_path_buf()), 0);
        let refused = scope().install(&mut state.lock_inner(), |_| Err::<(), _>("refused"));
        assert!(refused.is_err());
        assert_eq!(held(), Some(generation));
        assert_eq!(state.lock_inner().file_path.as_ref(), Some(from));
        assert!(state.lock_inner().workspace.is_none());
        scope()
            .install(&mut state.lock_inner(), |inner| {
                inner.file_path = Some(to.to_path_buf());
                Ok::<_, ()>(())
            })
            .unwrap();
        assert_eq!(held(), keep.then_some(generation));
        let expected = if to == &outside {
            outside.parent().unwrap()
        } else {
            &root
        };
        assert_eq!(
            scoped_workspace(&state.lock_inner(), None).as_deref(),
            Some(expected)
        );
    }
}

#[test]
fn forget_between_worker_lookup_and_project_install_prevents_restoration() {
    let fixture = fixture("launch-forget");
    let root = folder(&fixture.dir, "work").canonicalize().unwrap();
    let song = project(&folder(&root, "sub"), "Song.ocp");
    open_folder_for(&AppState::new(), &root).unwrap();
    let state = AppState::new();
    let scope = LaunchScope::prepare(&song, None, state.lock_inner().workspace_forget_epoch);
    crate::commands::workspace::forget_for(&state, &root).unwrap();
    scope
        .install(&mut state.lock_inner(), |inner| {
            inner.file_path = Some(song.clone());
            Ok::<_, ()>(())
        })
        .unwrap();
    let view = current_for(&state);
    assert!(!view.chosen);
    assert_eq!(view.path.as_deref(), song.parent().unwrap().to_str());
}

#[test]
fn a_replaced_workspace_root_cannot_restore_after_launch_preflight() {
    let fixture = fixture("launch-replaced-root");
    let root = folder(&fixture.dir, "work").canonicalize().unwrap();
    let song = project(&folder(&root, "sub"), "Song.ocp");
    open_folder_for(&AppState::new(), &root).unwrap();
    let state = AppState::new();
    let scope = LaunchScope::prepare(&song, None, state.lock_inner().workspace_forget_epoch);
    std::fs::rename(&root, root.with_extension("old")).unwrap();
    std::fs::create_dir(&root).unwrap();
    let replacement = project(&folder(&root, "sub"), "Song.ocp");
    assert_eq!(song, replacement);

    let mut inner = state.lock_inner();
    scope
        .install(&mut inner, |inner| {
            inner.file_path = Some(song.clone());
            Ok::<_, ()>(())
        })
        .unwrap();
    let scoped = crate::commands::workspace::scope_snapshot(&inner);
    assert!(!scoped.chosen);
    assert_eq!(scoped.path.as_deref(), song.parent().unwrap().to_str());
}

#[test]
fn launched_project_never_uses_mru_siblings_or_a_forgotten_or_detached_choice() {
    let fixture = fixture("launch-boundary");
    let root = folder(&fixture.dir, "work").canonicalize().unwrap();
    let song = project(&folder(&root, "sub"), "Song.ocp");
    let sibling = folder(&fixture.dir, "work-archive").canonicalize().unwrap();
    let other = project(&sibling, "Other.ocp");
    let registry = Registry::config();
    let launch = |path: &Path| {
        let state = AppState::new();
        open_project(&state, path);
        restore_selected(&mut state.lock_inner());
        current_for(&state)
    };
    registry.remember(&root, "before-selection").unwrap();
    assert!(!launch(&song).chosen);
    let explicit_file = project(&root, "Other.ocp");
    open_for(&AppState::new(), explicit_file.to_str().unwrap()).unwrap();
    assert!(!launch(&song).chosen);
    let state = AppState::new();
    open_folder_for(&state, &root).unwrap();
    assert!(!launch(&other).chosen);
    let detached = AppState::new();
    detached_for(&detached);
    open_project(&detached, &song);
    restore_selected(&mut detached.lock_inner());
    assert!(current_for(&detached).detached);
    assert!(!current_for(&detached).chosen);
    registry.clear_selection().unwrap();
    assert!(!launch(&song).chosen);
    assert_eq!(registry.list().unwrap().len(), 1);
    open_folder_for(&state, &root).unwrap();
    registry.forget(&root).unwrap();
    assert!(!launch(&song).chosen);
    open_folder_for(&state, &root).unwrap();
    let live = AppState::new();
    open_folder_for(&live, &sibling).unwrap();
    open_folder_for(&state, &root).unwrap();
    open_project(&live, &song);
    restore_selected(&mut live.lock_inner());
    assert_eq!(current_for(&live).path.as_deref(), sibling.to_str());
}

#[test]
fn active_nested_project_keeps_the_view_bounded_and_disambiguates_names() {
    let fixture = fixture("launch-cap");
    let root = folder(&fixture.dir, "work").canonicalize().unwrap();
    for index in 0..MAX_PROJECTS {
        project(&root, &format!("{index:03}.ocp"));
    }
    let song = project(&folder(&root, "z"), "000.ocp");
    let state = AppState::new();
    open_project(&state, &song);
    let view = open_folder_for(&state, &root).unwrap();
    assert_eq!(view.projects.len(), MAX_PROJECTS);
    assert_eq!(view.total_projects, MAX_PROJECTS + 1);
    assert_eq!(view.projects[0].path, canonical(&song));
    assert_eq!(view.projects[1].name, "000.ocp");
    open_project(&state, &root.join("000.ocp"));
    assert_eq!(current_for(&state).total_projects, MAX_PROJECTS);
    std::fs::remove_file(&song).unwrap();
    open_project(&state, &song);
    assert_eq!(current_for(&state).total_projects, MAX_PROJECTS);
}

#[cfg(unix)]
#[test]
fn launched_nested_scope_refuses_symlink_escapes_and_a_retargeted_root() {
    use std::os::unix::fs::symlink;
    let fixture = fixture("launch-symlink");
    let root = folder(&fixture.dir, "work").canonicalize().unwrap();
    let outside = folder(&fixture.dir, "outside").canonicalize().unwrap();
    let other = project(&folder(&outside, "sub"), "Other.ocp");
    let sub = folder(&root, "sub");
    let selected = AppState::new();
    open_folder_for(&selected, &root).unwrap();
    symlink(&other, sub.join("escape.ocp")).unwrap();
    symlink(&outside, root.join("alias")).unwrap();
    let check = |path: &Path| {
        let state = AppState::new();
        open_project(&state, path);
        restore_selected(&mut state.lock_inner());
        assert!(!current_for(&state).chosen);
        open_project(&selected, path);
        assert!(current_for(&selected).projects.is_empty());
    };
    check(&sub.join("escape.ocp"));
    check(&root.join("alias/sub/Other.ocp"));
    std::fs::rename(&root, root.with_extension("old")).unwrap();
    symlink(&outside, &root).unwrap();
    check(&root.join("sub/Other.ocp"));
    assert!(!current_for(&selected).exists);
}
