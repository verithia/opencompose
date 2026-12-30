//! Project/file lifecycle, project properties, tracks, and undo history.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use serde::Serialize;
use tauri::{Manager, State};

use oc_device_schema::SCORE_TEMPO_EDIT_MIN_BPM;
use oc_dsl::ast::{self, *};
use oc_dsl::timing::{PROJECT_TEMPO_BPM, valid_tempo};

use crate::process_lock::{LockError, ProcessLock};
use crate::project_ownership::{ProjectLease, project_source_limit};
use crate::project_persist::PreparedHeader;
use crate::state::clip_document::CollectedClip;
use crate::state::{AppState, AppStateInner};
use crate::state::{UndoEdit, UndoScope};
use oc_audio::bounded_file::ReadError;

use super::patch::clone_track_preset;
use super::shared::{
    DocumentBase, ProjectSnapshot, project_root, resync_with_undo, run_blocking, snapshot,
};
use super::{clip_operation::ClipOperation, clip_reply::EditReply};

mod source_edit;
use source_edit::SourcePatch;

fn has_active_take(inner: &AppStateInner) -> bool {
    inner.audio.recorder.recording() || inner.audio.midi_recorder.recording()
}

/// Refuse a project replacement while a batch or a take holds the document.
fn refuse_project_change(inner: &mut AppStateInner) -> Result<(), String> {
    inner.refuse_in_transaction()?;
    if inner.history_move.is_some() {
        return Err("Wait for the project history to finish moving.".into());
    }
    if has_active_take(inner) {
        return Err("Stop recording before changing projects.".into());
    }
    // New may claim a missing filename before installing the document.
    inner.pending_flush.retire()
}

fn starter_template(template: Option<&str>) -> Result<bool, String> {
    match template {
        None => Ok(false),
        Some("starter") => Ok(true),
        Some(other) => Err(format!("Unknown project template: {other}")),
    }
}

/// Why a project operation was refused. The tag is a stable wire name.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ProjectError {
    /// Another process holds this project's lock.
    ProjectInUse { message: String },
    /// The project changed before the requested save could write.
    SaveChanged { message: String },
    /// Any other refusal or failure.
    Project { message: String },
}

impl ProjectError {
    pub(crate) fn in_use() -> Self {
        Self::ProjectInUse {
            message: "Another OpenCompose process has this project open.".into(),
        }
    }

    fn save_changed() -> Self {
        Self::SaveChanged {
            message: "The project changed before it could be saved. Try saving again.".into(),
        }
    }

    pub(crate) fn other(message: impl Into<String>) -> Self {
        Self::Project {
            message: message.into(),
        }
    }

    fn from_lock(error: LockError) -> Self {
        if error.is_in_use() {
            Self::in_use()
        } else {
            Self::other(format!("Cannot lock the project: {error}"))
        }
    }

    pub(crate) fn message(&self) -> &str {
        match self {
            Self::ProjectInUse { message }
            | Self::SaveChanged { message }
            | Self::Project { message } => message,
        }
    }
}

impl std::fmt::Display for ProjectError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(self.message())
    }
}

impl std::error::Error for ProjectError {}

impl From<ProjectError> for String {
    fn from(error: ProjectError) -> Self {
        error.message().to_owned()
    }
}

/// Take the lock a project file is opened under.
fn acquire_project_lock(path: &Path) -> Result<ProcessLock, ProjectError> {
    ProcessLock::project(path).map_err(ProjectError::from_lock)
}

/// File ▸ New at a chosen path: one command creates the document, names it after
/// the file and writes it, so the workspace's New is not New + rename + save.
///
/// The name and the directory are part of the document before the first save,
/// and the graph warms behind the response.
#[tauri::command]
pub async fn new_project_at(
    path: String,
    template: Option<String>,
    base: Option<super::shared::DocumentBase>,
    app: tauri::AppHandle,
) -> Result<ProjectSnapshot, ProjectError> {
    let starter = starter_template(template.as_deref()).map_err(ProjectError::other)?;
    create_project(app, PathBuf::from(path), starter, base).await
}

async fn create_project(
    app: tauri::AppHandle,
    path: PathBuf,
    starter: bool,
    base: Option<super::shared::DocumentBase>,
) -> Result<ProjectSnapshot, ProjectError> {
    let state = app.state::<AppState>();
    state.ensure_writable().map_err(ProjectError::other)?;
    state.refuse_in_transaction().map_err(ProjectError::other)?;
    let admitted =
        super::shared::DocumentBase::admit_open(&state, base, base.map(|base| base.revision))?;
    let load_epoch = begin_project_load(&state);
    let snapshot =
        create_project_on_main_thread(app.clone(), path, load_epoch, starter, admitted).await?;
    crate::agent_api::session::conversation_changed(&app);
    // The document is on screen; the graph and the device open behind it.
    warm_preload_later(&app, snapshot.revision);
    Ok(snapshot)
}

/// The document File ▸ New installs, named before it is first saved.
pub(crate) fn new_project_document(name: String) -> Project {
    Project {
        name: Some(name),
        ocp_version: Some(oc_dsl::DSL_VERSION.to_string()),
        properties: ProjectProperties::default(),
        tracks: vec![],
        patterns: vec![],
        presets: vec![],
        buses: vec![],
        master: None,
        sections: vec![],
        markers: Vec::new(),
        groups: Vec::new(),
    }
}

/// The New document in one command: name, directory and file.
///
/// The name comes from the file, and the file is written under the same load
/// token that installs the document, so a directory listing taken after the
/// response names the project the panel already shows. The graph stays cold
/// for the caller's warm-up.
#[cfg(test)]
pub(crate) fn create_project_in(
    inner: &mut AppStateInner,
    path: Option<PathBuf>,
) -> Result<ProjectSnapshot, ProjectError> {
    let name = path
        .as_deref()
        .and_then(Path::file_stem)
        .map(|stem| stem.to_string_lossy().into_owned())
        .unwrap_or_else(|| "Untitled".to_string());
    let mut lease = path
        .as_deref()
        .map(ProjectLease::acquire)
        .transpose()
        .map_err(ProjectError::from_lock)?;
    refuse_project_change(inner).map_err(ProjectError::other)?;
    let mut project = new_project_document(name);
    let text = if let Some(lease) = &mut lease {
        oc_dsl::instruments::apply_defaults(&mut project);
        let source = oc_dsl::serialize(&project);
        create_project_file(lease, &source)?;
        Some(ProjectText {
            source: source.into(),
            parsed: project.clone(),
            authored: None,
            score_map: None,
        })
    } else {
        None
    };
    let snapshot = replace_project_unchecked_with_lease(
        inner,
        project,
        path.clone(),
        false,
        text,
        path.is_some(),
        lease,
    )?;
    if let Some(path) = path.as_deref() {
        finish_new_project_file(inner, path);
    }
    Ok(snapshot)
}

fn create_project_file(lease: &mut ProjectLease, source: &str) -> Result<(), ProjectError> {
    lease.create(source.as_bytes()).map_err(|error| {
        if error.kind() == std::io::ErrorKind::AlreadyExists {
            ProjectError::other(format!("{} already exists", lease.path().display()))
        } else {
            ProjectError::other(format!("Cannot create {}: {error}", lease.path().display()))
        }
    })
}

/// Create the complete sample-free starter before replacing the current project.
/// Exclusive creation protects existing files, even if a picker reply is stale.
pub(crate) fn create_starter_project_in(
    inner: &mut AppStateInner,
    path: PathBuf,
) -> Result<ProjectSnapshot, ProjectError> {
    let raw = include_str!("starter.ocp");
    let mut project = oc_dsl::authored::parse(raw)
        .map_err(|error| ProjectError::other(format!("Invalid bundled starter: {error}")))?;
    project.version = Some(oc_dsl::DSL_VERSION.into());
    project.name = path
        .file_stem()
        .map(|name| name.to_string_lossy().into_owned());
    let formatted = oc_dsl::authored::serialize(&project);
    let header = raw
        .lines()
        .take_while(|line| line.trim_start().starts_with("//"))
        .collect::<Vec<_>>()
        .join("\n");
    let source = if header.is_empty() {
        formatted
    } else {
        format!("{header}\n{formatted}")
    };
    let lease = ProjectLease::acquire(&path).map_err(ProjectError::from_lock)?;
    let candidate = crate::state::clip_document::Candidate::parse(source).map_err(|error| {
        ProjectError::other(format!("Invalid bundled starter: {}", error.message))
    })?;
    install_clip_project_leased(inner, path, candidate, true, lease)
}

impl super::shared::DocumentBase {
    /// Callers without a panel snapshot start at command admission. Never
    /// refresh a panel's base after asynchronous file or plugin preparation.
    pub(crate) fn admit_open(
        state: &AppState,
        base: Option<Self>,
        revision: Option<u64>,
    ) -> Result<Self, ProjectError> {
        let inner = state.lock_inner();
        inner
            .check_revision(revision)
            .map_err(ProjectError::other)?;
        let current = Self::capture(&inner);
        if base.is_some_and(|expected| !expected.matches(&inner)) {
            return Err(stale_open());
        }
        Ok(current)
    }

    pub(crate) fn check_open(self, inner: &AppStateInner) -> Result<(), ProjectError> {
        if !self.matches(inner) {
            return Err(stale_open());
        }
        Ok(())
    }
}

fn stale_open() -> ProjectError {
    ProjectError::other("The project changed while it was being opened. Try opening it again.")
}

/// Clip projects always enter through the authored reader, even when
/// the document is empty or has no currently playable placements.
#[tauri::command]
pub async fn clip_project(
    path: String,
    create: bool,
    expected_revision: u64,
    base: Option<super::shared::DocumentBase>,
    restore_workspace: Option<bool>,
    app: tauri::AppHandle,
) -> Result<ProjectSnapshot, ProjectError> {
    let state = app.state::<AppState>();
    state.ensure_writable().map_err(ProjectError::other)?;
    state.refuse_in_transaction().map_err(ProjectError::other)?;
    let admitted = super::shared::DocumentBase::admit_open(&state, base, Some(expected_revision))?;
    let load_epoch = begin_project_load(&state);
    let path = PathBuf::from(path);
    let input = path.clone();
    let restore_workspace = restore_workspace == Some(true) && !create;
    let launch = restore_workspace.then(|| {
        let inner = state.lock_inner();
        (inner.file_path.clone(), inner.workspace_forget_epoch)
    });
    let (candidate, lease, scope) = run_open(move || {
        use crate::state::clip_document::Candidate;
        let mut lease = ProjectLease::acquire(&input).map_err(ProjectError::from_lock)?;
        let candidate = if create {
            let name = input
                .file_stem()
                .map(|name| name.to_string_lossy().into_owned());
            Candidate::from_project(oc_dsl::authored::Project {
                name,
                version: Some(oc_dsl::DSL_VERSION.into()),
                ..Default::default()
            })
            .map_err(|error| ProjectError::other(error.message))?
        } else {
            let source = read_project_source(&mut lease)?;
            Candidate::parse(source).map_err(|error| ProjectError::other(error.message))?
        };
        let scope = launch.map(|(previous, epoch)| {
            super::workspace::LaunchScope::prepare(&input, previous, epoch)
        });
        Ok((candidate, lease, scope))
    })
    .await?;
    save_before_replacement(&app);
    let result = dispatch_replacement(app.clone(), load_epoch, restore_workspace, move |inner| {
        let install = |inner: &mut AppStateInner| {
            install_requested_clip_leased(inner, path, candidate, create, admitted, lease)
        };
        if let Some(scope) = scope {
            scope.install(inner, install)?;
        } else {
            install(inner)?;
        }
        Ok(())
    })
    .await?;
    crate::agent_api::session::conversation_changed(&app);
    warm_preload_later(&app, result.revision);
    Ok(result)
}

#[cfg(test)]
pub(crate) fn install_requested_clip(
    inner: &mut AppStateInner,
    path: PathBuf,
    candidate: crate::state::clip_document::Candidate,
    create: bool,
    expected_revision: u64,
) -> Result<ProjectSnapshot, ProjectError> {
    let mut lease = ProjectLease::acquire(&path).map_err(ProjectError::from_lock)?;
    if !create {
        read_project_source(&mut lease)?;
    }
    let mut admitted = super::shared::DocumentBase::capture(inner);
    admitted.revision = expected_revision;
    install_requested_clip_leased(inner, path, candidate, create, admitted, lease)
}

pub(crate) fn install_requested_clip_leased(
    inner: &mut AppStateInner,
    path: PathBuf,
    candidate: crate::state::clip_document::Candidate,
    create: bool,
    admitted: super::shared::DocumentBase,
    lease: ProjectLease,
) -> Result<ProjectSnapshot, ProjectError> {
    admitted.check_open(inner)?;
    install_clip_project_leased(inner, path, candidate, create, lease)
}

#[cfg(test)]
pub(crate) fn install_clip_project(
    inner: &mut AppStateInner,
    path: PathBuf,
    candidate: crate::state::clip_document::Candidate,
    create: bool,
) -> Result<ProjectSnapshot, ProjectError> {
    let lease = ProjectLease::acquire(&path).map_err(ProjectError::from_lock)?;
    install_clip_project_leased(inner, path, candidate, create, lease)
}

pub(crate) fn install_clip_project_leased(
    inner: &mut AppStateInner,
    path: PathBuf,
    candidate: crate::state::clip_document::Candidate,
    create: bool,
    mut lease: ProjectLease,
) -> Result<ProjectSnapshot, ProjectError> {
    inner.refuse_in_preview().map_err(ProjectError::other)?;
    refuse_project_change(inner).map_err(ProjectError::other)?;
    let prepared = candidate.into_prepared().map_err(ProjectError::other)?;
    if create {
        create_project_file(&mut lease, &prepared.source)?;
    }
    let text = ProjectText {
        source: prepared.source,
        parsed: prepared.score.clone(),
        authored: Some(prepared.document),
        score_map: None,
    };
    let result = replace_project_unchecked_with_lease(
        inner,
        prepared.score,
        Some(path.clone()),
        false,
        Some(text),
        create,
        Some(lease),
    );
    if create && result.is_ok() {
        finish_new_project_file(inner, &path);
    }
    result
}

#[tauri::command]
pub async fn update_clip_source(
    source: Option<String>,
    source_patch: Option<SourcePatch>,
    expected_revision: u64,
    state: State<'_, AppState>,
) -> Result<EditReply, String> {
    apply_clip_source(source, source_patch, expected_revision, &state).await
}

async fn apply_clip_source(
    source: Option<String>,
    source_patch: Option<SourcePatch>,
    expected_revision: u64,
    state: &AppState,
) -> Result<EditReply, String> {
    let (base, previous, input) = {
        let inner = state.lock_inner();
        inner.refuse_in_transaction()?;
        if inner.revision != expected_revision {
            return Err(source_edit::STALE.into());
        }
        let previous = inner
            .authored
            .as_ref()
            .ok_or("Open a clip project first.")?;
        let input = source_edit::ClipInput::capture(&inner, source, source_patch)?;
        (DocumentBase::capture(&inner), previous.clone(), input)
    };
    let next = run_blocking(move || input.prepare(&previous)).await?;
    let mut inner = state.lock_inner();
    if !base.matches(&inner) {
        return Err(source_edit::STALE.into());
    }
    let Some(next) = next else {
        inner.refuse_in_transaction()?;
        inner.refuse_in_preview()?;
        return Ok(EditReply::published(base, None, &inner));
    };
    let previous = inner.commit_clip(
        next,
        UndoEdit::new("Clip source", UndoScope::Project),
        expected_revision,
        None,
    )?;
    Ok(EditReply::published(base, previous.as_ref(), &inner))
}

#[tauri::command]
pub async fn clip_operation(
    request: ClipOperation,
    state: State<'_, AppState>,
) -> Result<super::clip_reply::EditReply, String> {
    apply_clip_operation(&state, request).await
}

pub(crate) async fn apply_clip_operation(
    state: &AppState,
    request: ClipOperation,
) -> Result<super::clip_reply::EditReply, String> {
    let revision = request.expected_revision.0;
    let ((project, source), session, epoch) = {
        let inner = state.lock_inner();
        inner.refuse_in_transaction()?;
        (
            request.capture(&inner).map_err(|error| error.message)?,
            inner.authored.as_ref().and_then(|doc| doc.session.clone()),
            inner.content_epoch,
        )
    };
    let next = run_blocking(move || {
        let operation = request
            .placement_operation(&project, session.as_ref())
            .map_err(|error| error.message)?;
        operation
            .stage(project, session.as_ref(), &source)
            .map_err(|error| error.message)
    })
    .await?;
    use crate::state::clip_document::placement::PlacementEdit;
    let mut inner = state.lock_inner();
    match next {
        PlacementEdit::Prepared(next) => publish_clip_operation(&mut inner, *next, revision, epoch),
        PlacementEdit::Unchanged(_) => {
            inner.refuse_in_transaction()?;
            inner.refuse_in_preview()?;
            if inner.revision != revision || inner.content_epoch != epoch {
                return Err(source_edit::STALE.into());
            }
            Ok(EditReply::published(
                DocumentBase::capture(&inner),
                None,
                &inner,
            ))
        }
    }
}

pub(crate) fn publish_clip_operation(
    inner: &mut AppStateInner,
    next: crate::state::clip_document::Candidate,
    revision: u64,
    epoch: u64,
) -> Result<EditReply, String> {
    if epoch != inner.content_epoch {
        return Err("The document changed. Reload before applying.".into());
    }
    let base = DocumentBase::capture(inner);
    let previous = inner
        .commit_playable_clip(
            next,
            UndoEdit::new("Placement edit", UndoScope::Project),
            revision,
            None,
            PartialEq::eq,
        )
        .map_err(|issue| issue.message)?;
    Ok(EditReply::published(base, previous.as_ref(), inner))
}

/// Open a project file.
#[tauri::command]
pub async fn open_file(
    path: String,
    expected_revision: u64,
    base: Option<super::shared::DocumentBase>,
    app: tauri::AppHandle,
) -> Result<ProjectSnapshot, ProjectError> {
    app.state::<AppState>()
        .ensure_writable()
        .map_err(ProjectError::other)?;
    app.state::<AppState>()
        .refuse_in_transaction()
        .map_err(ProjectError::other)?;
    let admitted = super::shared::DocumentBase::admit_open(
        &app.state::<AppState>(),
        base,
        Some(expected_revision),
    )?;
    let load_epoch = begin_project_load(&app.state::<AppState>());
    let started = std::time::Instant::now();
    // Read and parse off the main thread. Commit the document in one step.
    let read_path = PathBuf::from(&path);
    let (project, text, lease) = run_open(move || read_score_project(&read_path)).await?;
    let parsed = started.elapsed();
    save_before_replacement(&app);
    let snapshot = dispatch_replacement(app.clone(), load_epoch, false, move |inner| {
        install_requested_score_leased(inner, path.into(), project, text, admitted, lease)?;
        Ok(())
    })
    .await?;
    log::info!(
        "gui: open_file parse={parsed:?} commit={:?} total={:?}",
        started.elapsed() - parsed,
        started.elapsed()
    );
    crate::agent_api::session::conversation_changed(&app);
    // Warm eligible playback resources after publishing the document.
    warm_preload_later(&app, snapshot.revision);
    Ok(snapshot)
}

/// Preserve the typed lock refusal across the blocking task boundary.
async fn run_open<T: std::marker::Send + 'static>(
    work: impl FnOnce() -> Result<T, ProjectError> + std::marker::Send + 'static,
) -> Result<T, ProjectError> {
    tauri::async_runtime::spawn_blocking(work)
        .await
        .map_err(|error| ProjectError::other(format!("Project open task failed: {error}")))?
}

fn read_project_source(lease: &mut ProjectLease) -> Result<String, ProjectError> {
    let bytes = lease
        .read(project_source_limit())
        .map_err(|error| match error {
            ReadError::Io(_, message) | ReadError::Invalid(message) => {
                ProjectError::other(format!("Failed to read project file: {message}"))
            }
        })?;
    String::from_utf8(bytes)
        .map_err(|error| ProjectError::other(format!("Invalid project encoding: {error}")))
}

pub(super) fn read_score_project(
    path: &Path,
) -> Result<(Project, ProjectText, ProjectLease), ProjectError> {
    let mut lease = ProjectLease::acquire(path).map_err(ProjectError::from_lock)?;
    let source = read_project_source(&mut lease)?;
    let (project, text) = parse_project_source(source).map_err(ProjectError::other)?;
    Ok((project, text, lease))
}

#[cfg(test)]
pub(crate) fn install_requested_score(
    inner: &mut AppStateInner,
    path: PathBuf,
    project: Project,
    text: ProjectText,
    expected_revision: u64,
) -> Result<ProjectSnapshot, ProjectError> {
    let mut lease = ProjectLease::acquire(&path).map_err(ProjectError::from_lock)?;
    read_project_source(&mut lease)?;
    let mut admitted = super::shared::DocumentBase::capture(inner);
    admitted.revision = expected_revision;
    install_requested_score_leased(inner, path, project, text, admitted, lease)
}

pub(crate) fn install_requested_score_leased(
    inner: &mut AppStateInner,
    path: PathBuf,
    project: Project,
    text: ProjectText,
    admitted: super::shared::DocumentBase,
    lease: ProjectLease,
) -> Result<ProjectSnapshot, ProjectError> {
    admitted.check_open(inner)?;
    replace_project_with_lease(inner, project, Some(path), false, Some(text), false, lease)
}

/// A project file's text and the project it parses to.
///
/// The text travels beside its parse so the installer can tell whether the
/// document it installs still describes the file.
pub(crate) struct ProjectText {
    pub(crate) source: oc_dsl::authored::Shared<String>,
    pub(crate) parsed: Project,
    pub(crate) authored: Option<crate::state::clip_document::ClipDocument>,
    pub(crate) score_map: Option<oc_dsl::source_map::SourceMap>,
}

/// Admit the score and keep its written header and source for the editor.
pub(crate) fn parse_project_source(source: String) -> Result<(Project, ProjectText), String> {
    let document = oc_dsl::parser::parse_document(&source, Default::default())
        .map_err(|error| format!("Parse error: {error}"))?;
    let score_map = document.source_map().clone();
    let parsed = document.into_project();
    oc_dsl::version::resolve(parsed.ocp_version.as_deref()).map_err(|error| error.to_string())?;
    Ok((
        parsed.clone(),
        ProjectText {
            source: source.into(),
            parsed,
            authored: None,
            score_map: Some(score_map),
        },
    ))
}

/// The document a project text installs as: the parse with the added version
/// and the injected defaults the loader applies. The history compares its
/// recorded document through the same steps, so a file that reopens unchanged
/// never reads as an edit made outside the app.
pub(crate) fn installed_project(source: &str) -> Result<Project, String> {
    let mut project = oc_dsl::parse(source).map_err(|error| error.to_string())?;
    oc_dsl::version::resolve(project.ocp_version.as_deref()).map_err(|error| error.to_string())?;
    oc_dsl::instruments::apply_defaults(&mut project);
    Ok(project)
}

pub(crate) fn begin_project_load(state: &AppState) -> u64 {
    let mut epoch = state
        .project_load_epoch
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    *epoch = epoch.wrapping_add(1);
    state.eager.cancel();
    *epoch
}

/// Hold request acceptance through the commit: a newer accepted request must
/// never be overwritten by an older parse or queued main-thread callback.
fn commit_project_load<T>(
    gate: &std::sync::Mutex<u64>,
    expected: u64,
    apply: impl FnOnce() -> Result<T, ProjectError>,
) -> Result<T, ProjectError> {
    let current = gate.lock().unwrap_or_else(|e| e.into_inner());
    if *current != expected {
        return Err(ProjectError::other(
            "Project load superseded by a newer request",
        ));
    }
    apply()
}

pub(crate) async fn restore_project_on_main_thread(
    app: tauri::AppHandle,
    project: Project,
    text: ProjectText,
    path: Option<PathBuf>,
    load_epoch: u64,
    admitted: super::shared::DocumentBase,
) -> Result<ProjectSnapshot, ProjectError> {
    save_before_replacement(&app);
    dispatch_replacement(app, load_epoch, false, move |inner| {
        admitted.check_open(inner)?;
        oc_dsl::version::check_edit(
            inner.project.ocp_version.as_deref(),
            project.ocp_version.as_deref(),
        )
        .map_err(|error| ProjectError::other(error.to_string()))?;
        replace_project_with(inner, project, path, false, Some(text), false)?;
        inner.dirty = true;
        inner.autosave_at = None;
        inner.autosave_digest = 0;
        Ok(())
    })
    .await
}

async fn create_project_on_main_thread(
    app: tauri::AppHandle,
    path: PathBuf,
    load_epoch: u64,
    starter: bool,
    admitted: super::shared::DocumentBase,
) -> Result<ProjectSnapshot, ProjectError> {
    save_before_replacement(&app);
    dispatch_replacement(app, load_epoch, false, move |inner| {
        create_requested_project(inner, path, starter, admitted)?;
        Ok(())
    })
    .await
}

pub(super) fn create_requested_project(
    inner: &mut AppStateInner,
    path: PathBuf,
    starter: bool,
    admitted: super::shared::DocumentBase,
) -> Result<ProjectSnapshot, ProjectError> {
    admitted.check_open(inner)?;
    inner.refuse_in_preview().map_err(ProjectError::other)?;
    if starter {
        create_starter_project_in(inner, path)
    } else {
        create_empty_clip_project_in(inner, path)
    }
}

pub(crate) fn create_empty_clip_project_in(
    inner: &mut AppStateInner,
    path: PathBuf,
) -> Result<ProjectSnapshot, ProjectError> {
    let name = path
        .file_stem()
        .map(|name| name.to_string_lossy().into_owned());
    let lease = ProjectLease::acquire(&path).map_err(ProjectError::from_lock)?;
    let candidate =
        crate::state::clip_document::Candidate::from_project(oc_dsl::authored::Project {
            name,
            version: Some(oc_dsl::DSL_VERSION.into()),
            ..Default::default()
        })
        .map_err(|error| ProjectError::other(error.message))?;
    install_clip_project_leased(inner, path, candidate, true, lease)
}

/// Keep a recovery copy of unsaved work before a replacement destroys it.
fn save_before_replacement(app: &tauri::AppHandle) {
    if let Some(state) = app.try_state::<AppState>()
        && let Err(error) = crate::autosave::save_now(&state)
    {
        log::warn!("autosave before project replacement: {error}");
    }
}

/// Apply a replacement on the main thread, under the load gate and the state
/// lock, and answer with the snapshot the replacement produced.
async fn dispatch_replacement(
    app: tauri::AppHandle,
    load_epoch: u64,
    restore_workspace: bool,
    apply: impl FnOnce(&mut AppStateInner) -> Result<(), ProjectError> + std::marker::Send + 'static,
) -> Result<ProjectSnapshot, ProjectError> {
    let handle = app.clone();
    let (tx, rx) = tokio::sync::oneshot::channel();
    app.run_on_main_thread(move || {
        let state = handle.state::<AppState>();
        let result = commit_project_load(&state.project_load_epoch, load_epoch, || {
            let mut inner = state.lock_inner();
            apply(&mut inner)?;
            let mut result = snapshot(&inner);
            result.assumed_version =
                oc_dsl::version::resolve(result.project.ocp_version.as_deref())
                    .ok()
                    .filter(|version| version.assumed())
                    .map(|version| version.number().to_owned());
            if restore_workspace {
                result.workspace_scope = Some(super::workspace::scope_snapshot(&inner));
            }
            drop(inner);
            state.discard_range_cache_hold();
            state.audition.invalidate();
            Ok(result)
        });
        let _ = tx.send(result);
    })
    .map_err(|e| ProjectError::other(format!("Failed to dispatch project replacement: {e}")))?;
    rx.await
        .map_err(|e| ProjectError::other(format!("Project replacement channel error: {e}")))?
}

/// Warm eligible playback resources behind the open response.
///
/// Paying this before the snapshot reaches the panel would cost eight hundred
/// milliseconds for a file that parses in seventy. The document is on screen
/// first and the warm runs here, where a newer document wins because the
/// revision is re-checked before any work starts.
pub(crate) fn warm_preload_later(app: &tauri::AppHandle, revision: u64) {
    let handle = app.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let state = handle.state::<AppState>();
        warm_preload_if_current(&state, revision);
    });
}

/// Warm eligible playback resources unless a newer document landed.
///
/// The revision is re-checked under the same lock the warm-up holds, so a
/// second New or Open, or an edit, is never overwritten by work queued for an
/// older document. Returns whether the warm-up ran.
pub(crate) fn warm_preload_if_current(state: &AppState, revision: u64) -> bool {
    let mut inner = state.lock_inner();
    // Play may already have queued the current graph.
    if inner.require_playback().is_err()
        || inner.revision != revision
        || !inner.audio.render_dirty
        || !inner.audio.automatic_preload_allowed()
    {
        return false;
    }
    let started = std::time::Instant::now();
    let inner = &mut *inner;
    inner.audio.preload_opened_project(&inner.project);
    log::info!(
        "gui: preload_project (behind the open) {:?}",
        started.elapsed()
    );
    true
}

/// Main-thread only: editors must be detached before their plugin is destroyed.
#[cfg(test)]
pub(crate) fn replace_project(
    inner: &mut crate::state::AppStateInner,
    project: Project,
    path: Option<PathBuf>,
) -> Result<ProjectSnapshot, String> {
    replace_project_with(inner, project, path, true, None, false).map_err(String::from)
}

/// Keep file access failures separate from lock, format and installation errors.
pub(crate) enum TerminalOpenError {
    Access(oc_audio::bounded_file::FileAccess),
    Project(ProjectError),
}

impl From<ProjectError> for TerminalOpenError {
    fn from(error: ProjectError) -> Self {
        Self::Project(error)
    }
}

/// Open a bounded file on the windowless host's startup thread. Hold the
/// project lock across the initial read, installation and history attachment.
pub(crate) fn open_terminal_project(
    inner: &mut AppStateInner,
    path: &Path,
    clips: bool,
    read: impl FnOnce(&mut ProjectLease, usize) -> Result<Vec<u8>, ReadError>,
) -> Result<String, TerminalOpenError> {
    let mut lease = ProjectLease::acquire(path).map_err(ProjectError::from_lock)?;
    let bytes = read(&mut lease, project_source_limit()).map_err(|error| match error {
        ReadError::Io(access, _) => TerminalOpenError::Access(access),
        ReadError::Invalid(message) => TerminalOpenError::Project(ProjectError::other(message)),
    })?;
    let digest = lease
        .observed()
        .map(crate::project_ownership::FileFingerprint::hex_digest)
        .ok_or_else(|| ProjectError::other("Cannot fingerprint this project"))?;
    let source =
        String::from_utf8(bytes).map_err(|_| ProjectError::other("Invalid project encoding"))?;
    if clips {
        let candidate = crate::state::clip_document::Candidate::parse(source)
            .map_err(|issue| ProjectError::other(issue.message))?;
        install_clip_project_leased(inner, path.to_owned(), candidate, false, lease)?;
    } else {
        let (project, text) = parse_project_source(source).map_err(ProjectError::other)?;
        replace_project_with_lease(
            inner,
            project,
            Some(path.to_owned()),
            false,
            Some(text),
            false,
            lease,
        )?;
    }
    Ok(digest)
}

/// Install a project file through the open path, without the app handle.
///
/// The command reads and parses off the main thread and dispatches the install;
/// this runs the same steps inline for tests.
#[cfg(test)]
pub(crate) fn open_project(
    inner: &mut crate::state::AppStateInner,
    source: &str,
    path: Option<PathBuf>,
) -> Result<ProjectSnapshot, String> {
    let (project, text) = parse_project_source(source.to_string()).map_err(ProjectError::other)?;
    replace_project_with(inner, project, path, false, Some(text), false).map_err(String::from)
}

/// The replacement, with the audio warm-up under the caller's control.
///
/// A project opened from a file pays the warm-up behind the open instead: the
/// snapshot is returned first and [`warm_preload_later`] builds the graph while
/// the panel paints. Every other replacement keeps it inline.
fn replace_project_with(
    inner: &mut crate::state::AppStateInner,
    project: Project,
    path: Option<PathBuf>,
    preload: bool,
    text: Option<ProjectText>,
    fresh_history: bool,
) -> Result<ProjectSnapshot, ProjectError> {
    // A batch's edits exist only in memory until it commits; replacing the
    // document would drop them and leave the agent committing into nothing.
    refuse_project_change(inner).map_err(ProjectError::other)?;
    replace_project_unchecked(inner, project, path, preload, text, fresh_history)
}

fn replace_project_with_lease(
    inner: &mut crate::state::AppStateInner,
    project: Project,
    path: Option<PathBuf>,
    preload: bool,
    text: Option<ProjectText>,
    fresh_history: bool,
    lease: ProjectLease,
) -> Result<ProjectSnapshot, ProjectError> {
    refuse_project_change(inner).map_err(ProjectError::other)?;
    replace_project_unchecked_with_lease(
        inner,
        project,
        path,
        preload,
        text,
        fresh_history,
        Some(lease),
    )
}

/// The replacement after its refusals, for a caller that already made them.
fn replace_project_unchecked(
    inner: &mut crate::state::AppStateInner,
    project: Project,
    path: Option<PathBuf>,
    preload: bool,
    text: Option<ProjectText>,
    fresh_history: bool,
) -> Result<ProjectSnapshot, ProjectError> {
    replace_project_unchecked_with_lease(inner, project, path, preload, text, fresh_history, None)
}

fn replace_project_unchecked_with_lease(
    inner: &mut crate::state::AppStateInner,
    mut project: Project,
    path: Option<PathBuf>,
    preload: bool,
    text: Option<ProjectText>,
    fresh_history: bool,
    mut lease: Option<ProjectLease>,
) -> Result<ProjectSnapshot, ProjectError> {
    let version = oc_dsl::version::resolve(project.ocp_version.as_deref())
        .map_err(|error| ProjectError::other(error.to_string()))?;
    oc_dsl::timing::ProjectClock::new(&project.properties).map_err(ProjectError::other)?;
    // The target's lock is taken before the outgoing document is touched and
    // kept in a local guard until the switch commits, so a refusal elsewhere
    // leaves both documents and their histories as they were. An open request
    // already owns that exact lease; it verifies the bytes it read and passes
    // the guard on without taking a second lock.
    let fallback_lock = match (path.as_deref(), lease.as_ref()) {
        (Some(path), Some(lease)) if lease.path() == path => {
            verify_project_lease(lease)?;
            None
        }
        (Some(path), None) => Some(acquire_project_lock(path)?),
        (None, None) => None,
        _ => {
            return Err(ProjectError::other(
                "The project lease belongs to a different file",
            ));
        }
    };
    inner.close_editor_helpers();
    #[cfg(target_os = "macos")]
    for instance in inner.vst3_plugin_instances.values() {
        if let Some(gui) = crate::state::lock_vst3_preview(instance)
            .try_gui_handle()
            .map_err(ProjectError::other)?
        {
            gui.close().map_err(ProjectError::other)?;
        }
    }
    if let Some(lease) = &lease {
        verify_project_lease(lease)?;
    }
    inner.open_clap_editors.clear();
    let retired_clap = std::mem::take(&mut inner.plugin_instances);
    for (_, instance) in retired_clap {
        instance.retire_deferred();
    }
    inner.retire_authored_audition();
    inner.audio.reset_project();
    // A graph reset can also happen within a document. Only a replacement
    // retires the solo, even if the incoming track and take names match.
    inner.audio.take_solo = None;
    inner.audio.clip_track_solo = None;
    inner.audio.recorder.armed = None;
    crate::record::say(inner, None);
    inner.vst3_plugin_instances.clear();
    inner.vst2_plugin_instances.clear();
    inner.lv2_plugin_instances.clear();
    #[cfg(target_os = "macos")]
    inner.au_plugin_instances.clear();
    inner.vst3_editor_keepalives.clear();
    inner.plugin_automation_gestures.clear();
    inner.plugin_param_cache.clear();
    oc_host::param_edit::clear_param_edit_buses();
    // The journal head pairs the outgoing text with its typed document.
    // Write it before adopting any part of the incoming document.
    inner.sync_history();
    inner.authored = text.as_ref().and_then(|t| t.authored.clone());
    if inner.authored.is_none() {
        oc_dsl::instruments::apply_defaults(&mut project);
    }
    // Keep the file's text when it still describes the installed document, so
    // comments and hand formatting survive a save. Injected defaults can
    // change the score and must remain visible in the source.
    let (dsl_source, score_map) = match text {
        Some(text) if text.authored.is_some() || text.parsed == project => {
            (text.source, text.score_map)
        }
        _ => (oc_dsl::serialize(&project).into(), None),
    };
    // Restoring a recovery copy supplies document text, not new evidence
    // about the file on disk. Preserve the observed base for that path.
    if let Some(lease) = &lease {
        inner.project_file = lease.observed().cloned();
    } else if inner.file_path != path || path.is_none() {
        inner.project_file = None;
    }
    if let Some(lease) = &lease {
        inner.project_origin = Some(lease.origin.clone());
    } else if inner.file_path != path || path.is_none() || inner.project_origin.is_none() {
        inner.project_origin = path
            .as_deref()
            .map(crate::project_ownership::ProjectOrigin::capture);
    }
    inner.file_path = path;
    inner.audio.project_media = Some(super::shared::ProjectMedia::capture(inner));
    inner.dirty = false;
    // A replacement is a different document: an earlier Don't Save answer, and
    // the exit write it armed, belong to the one it replaced.
    inner.discard_pending = false;
    inner.exit_ready = false;
    inner.autosave_at = None;
    inner.autosave_digest = 0;
    inner.undo.clear();
    inner.history_move = None;
    inner.transaction = None;
    // A replacement is a new document; a preview of the old one cannot survive.
    inner.preview = None;
    // New replaces the target's history only after the outgoing document's
    // history is on disk, so its entries never land in the fresh folder.
    if fresh_history && let Some(path) = inner.file_path.clone() {
        inner.start_history(&path);
    }
    // The new document becomes the locked one here; the outgoing lock drops
    // with the value it is replacing.
    inner.project_lock = lease
        .as_mut()
        .map(ProjectLease::commit_lock)
        .or(fallback_lock);
    let preload = if preload {
        DocumentPreload::Opened
    } else {
        DocumentPreload::Deferred
    };
    install_document_with(inner, project, dsl_source, preload);
    super::shared::ScoreAutomationSource::bind_map(inner, score_map);
    inner.document_start = inner.revision;
    inner.placement_clipboard = None;
    inner.attach_history(lease.as_ref());
    if let Some(notice) = version.notice() {
        log::warn!("project: {notice}");
    }
    Ok(snapshot(inner))
}

fn verify_project_lease(lease: &ProjectLease) -> Result<(), ProjectError> {
    lease.verify_observed().map_err(|_| {
        ProjectError::other(
            "The project file changed while it was being opened. Try opening it again.",
        )
    })
}

/// Publish `project` as the live document and rebuild what depends on it.
///
/// The timeline and the editor read the snapshot, and the audio graph is
/// rebuilt off the UI thread. History, path and the dirty flag belong to the
/// caller: a project replacement resets them, and a preview side swap keeps
/// them so the comparison costs neither an undo entry nor a parse.
pub(crate) fn install_document(
    inner: &mut crate::state::AppStateInner,
    project: Project,
    dsl_source: String,
) {
    install_document_with(inner, project, dsl_source.into(), DocumentPreload::Ordinary);
}

#[derive(Clone, Copy)]
enum DocumentPreload {
    Ordinary,
    Opened,
    Deferred,
}

/// Install a document, optionally leaving the warm-up to the caller.
///
/// The warm-up opens the output device and builds the graph. Opening a project
/// returns its snapshot first and warms afterwards; an edit warms inline,
/// because the next press must find the graph ready.
fn install_document_with(
    inner: &mut crate::state::AppStateInner,
    project: Project,
    dsl_source: oc_dsl::authored::Shared<String>,
    preload: DocumentPreload,
) {
    inner.audio.retire_idle_trims();
    inner.audio.retire_owned_effect_touches();
    inner.project = project;
    inner.dsl_source = dsl_source;
    if matches!(preload, DocumentPreload::Ordinary) {
        inner.bump_revision();
    } else {
        inner.bump_replacement_revision();
    }
    inner.audio.resource_root = inner
        .file_path
        .as_deref()
        .and_then(std::path::Path::parent)
        .map(std::path::Path::to_path_buf);
    if matches!(preload, DocumentPreload::Deferred) || inner.require_playback().is_err() {
        return;
    }
    // Build the graph and pre-render the opening lookahead off the UI thread,
    // so the first space press only starts the consumer.
    let started = std::time::Instant::now();
    if matches!(preload, DocumentPreload::Opened) {
        inner.audio.preload_opened_project(&inner.project);
    } else {
        inner.audio.preload_project(&inner.project);
    }
    log::info!("gui: preload_project {:?}", started.elapsed());
}

/// Repeated saves can keep both path and revision. The publication epoch
/// pins a queued save to the exact source its caller observed.
#[derive(Clone)]
pub(crate) struct SaveSource {
    pub(crate) save_epoch: u64,
    pub(crate) revision: u64,
    pub(crate) path: Option<PathBuf>,
}

/// Save the document: capture it under the lock, write without the lock, then
/// publish the result.
///
/// The write is the slow half — Save As reads and copies up to 256 MiB of
/// resources — so it runs off the webview thread and does not hold the
/// document lock that every other command needs.
#[tauri::command]
pub async fn save_file(
    path: Option<String>,
    expected_revision: u64,
    expected_path: Option<PathBuf>,
    expected_save_epoch: u64,
    app: tauri::AppHandle,
) -> Result<SavedFile, ProjectError> {
    let handle = app.clone();
    let saved = tauri::async_runtime::spawn_blocking(move || {
        let state = handle.state::<AppState>();
        save_document(
            path,
            &state,
            Some(SaveSource {
                revision: expected_revision,
                path: expected_path,
                save_epoch: expected_save_epoch,
            }),
        )
    })
    .await
    .map_err(|error| ProjectError::other(format!("Background task failed: {error}")))??;
    // Save As moved the resources: point playback at the copy behind the
    // response, exactly as opening a project warms its graph.
    if saved.repointed {
        crate::agent_api::session::conversation_changed(&app);
        warm_preload_later(&app, saved.revision);
    }
    Ok(saved)
}

/// The save body without a Tauri app handle, for the tests that drive the
/// command layer directly. The command itself is [`save_file`].
#[cfg(test)]
pub fn save_file_inner(path: Option<String>, state: &AppState) -> Result<String, String> {
    save_document(path, state, None)
        .map(|saved| saved.path)
        .map_err(String::from)
}

/// A save captured under the document lock, written without it.
pub(crate) struct SaveRequest {
    media: Option<crate::state::MediaHistory>,
    document: SaveDocument,
    source_change: Option<SavedSource>,
    pub(crate) dsl_source: oc_dsl::authored::Shared<String>,
    /// The path the document had when it was captured; `None` for an untitled
    /// project, whose recovery copies are keyed by absence of a path.
    pub(crate) old_path: Option<PathBuf>,
    origin: Option<crate::project_ownership::ProjectOrigin>,
    destination_origin: Option<crate::project_ownership::ProjectOrigin>,
    pub(crate) save_path: PathBuf,
    written_revision: Arc<AtomicU64>,
    save_epoch: u64,
    discard_epoch: u64,
    pub(crate) revision: u64,
    content_epoch: u64,
    /// How the project's stores follow the file when the save gives it a new
    /// path. Save As copies; Move Project moves.
    relocation: crate::project_data::Relocation,
    /// Cross-folder moves keep the full admission base through staging.
    move_base: Option<super::shared::DocumentBase>,
    /// The relocation captured here, to run after the document lock drops.
    pending: Option<crate::project_data::PendingRelocation>,
    /// SHA-256 of the bytes the save wrote, recorded in the history marker.
    file_sha: Option<String>,
    /// The destination's lock, taken before the write and installed when the
    /// document moves to that path.
    target_lock: Option<ProcessLock>,
    /// The exact destination the save is allowed to replace. Same-file saves
    /// take the open document's base; Save As captures its chosen path under
    /// the target lock. `None` is resolved once, outside the document guard,
    /// for legacy/test callers without a recorded base.
    expected_target: Option<crate::project_ownership::FileExpectation>,
    /// The fingerprint installed by this save, recorded as the document base.
    published_fingerprint: Option<crate::project_ownership::FileFingerprint>,
}

enum SavedSource {
    Header(Box<PreparedHeader>),
    Collected(Box<CollectedClip>),
}

enum SaveDocument {
    Clips(Box<oc_dsl::authored::Project>),
    Score {
        project: Box<Project>,
        relocated: bool,
    },
}

impl SaveRequest {
    fn is_authored(&self) -> bool {
        matches!(self.document, SaveDocument::Clips(_))
    }

    fn relocated_score(&self) -> Option<&Project> {
        match &self.document {
            SaveDocument::Score {
                project,
                relocated: true,
            } => Some(project),
            _ => None,
        }
    }

    /// Whether the save gives the project another file.
    fn changes_path(&self) -> bool {
        self.old_path.as_deref() != Some(self.save_path.as_path())
    }

    /// A stale copy must be distinct on disk, regardless of the spelling
    /// returned by the file picker or used by the newly opened project.
    fn targets(&self, path: Option<&Path>) -> bool {
        let Some(path) = path else { return false };
        same_project_file(&self.save_path, path)
    }
}

fn same_project_file(target: &Path, path: &Path) -> bool {
    if target == path
        || crate::project_data::canonical_path(target) == crate::project_data::canonical_path(path)
    {
        return true;
    }
    #[cfg(unix)]
    if let (Ok(target), Ok(other)) = (target.metadata(), path.metadata()) {
        use std::os::unix::fs::MetadataExt;
        return (target.dev(), target.ino()) == (other.dev(), other.ino());
    }
    false
}

/// A written revision. Only a published save gives the open document its path.
#[derive(Serialize)]
pub struct SavedFile {
    pub(crate) path: String,
    pub(crate) published: bool,
    pub(crate) save_epoch: u64,
    /// The destination directory moved, so the graph needs re-pointing.
    #[serde(skip)]
    pub(crate) repointed: bool,
    pub(crate) revision: u64,
    snapshot: Option<EditReply>,
}

/// Take everything a save needs from the document in one lock scope.
#[cfg(test)]
pub(crate) fn snapshot_for_save(
    path: Option<String>,
    state: &AppState,
) -> Result<SaveRequest, ProjectError> {
    snapshot_for_save_at(path, state, None)
}

fn snapshot_for_save_at(
    path: Option<String>,
    state: &AppState,
    source: Option<SaveSource>,
) -> Result<SaveRequest, ProjectError> {
    let mut inner = state.lock_inner();
    if inner.discard_pending || inner.history_move.is_some() {
        return Err(ProjectError::save_changed());
    }
    if source.is_some_and(|source| {
        source.revision != inner.revision
            || source.path != inner.file_path
            || source.save_epoch != inner.save_epoch
    }) {
        return Err(ProjectError::save_changed());
    }
    // A preview is not the document: never write either side to disk.
    inner.refuse_in_preview().map_err(ProjectError::other)?;
    // Never persist a half-applied agent batch.
    if inner.transaction.is_some() {
        return Err(ProjectError::other(
            "commit or roll back the active transaction before saving",
        ));
    }
    let save_path = match path {
        Some(p) => PathBuf::from(p),
        None => inner
            .file_path
            .clone()
            .ok_or_else(|| ProjectError::other("No file path specified"))?,
    };
    if has_active_take(&inner)
        && inner.file_path.as_deref().and_then(Path::parent) != save_path.parent()
    {
        return Err(ProjectError::other(
            "Stop recording before saving the project in another folder.",
        ));
    }
    capture_save(&mut inner, save_path)
}

fn capture_save(
    inner: &mut AppStateInner,
    save_path: PathBuf,
) -> Result<SaveRequest, ProjectError> {
    let same_file = inner
        .file_path
        .as_deref()
        .is_some_and(|path| same_project_file(&save_path, path));
    // Save As reserves its destination before it writes, so a path another
    // process holds leaves both files and this document unchanged.
    // A hard link names the same bytes but owns a distinct path lock.
    // Atomic publication splits the links and must leave the new name locked.
    let same_lock = inner.file_path.as_deref().is_some_and(|path| {
        crate::project_data::path_key(path) == crate::project_data::path_key(&save_path)
    });
    let target_lock = if !same_lock {
        Some(acquire_project_lock(&save_path)?)
    } else {
        None
    };
    let expected_target = if same_file {
        inner
            .project_file
            .clone()
            .map(crate::project_ownership::FileExpectation::At)
    } else {
        None
    };
    // A Save As copies the history from disk, so the disk must be current.
    let copy_media = inner.authored.is_some()
        && inner
            .file_path
            .as_deref()
            .is_some_and(|old| old.parent() != save_path.parent());
    let media = if copy_media {
        Some(inner.capture_save_media().map_err(ProjectError::other)?)
    } else {
        inner.sync_history();
        inner
            .authored
            .as_ref()
            .map(|_| crate::state::MediaHistory::default())
    };
    Ok(SaveRequest {
        media,
        document: match &inner.authored {
            Some(document) => SaveDocument::Clips(Box::new(document.project.clone())),
            None => SaveDocument::Score {
                project: Box::new(inner.project.clone()),
                relocated: false,
            },
        },
        source_change: None,
        dsl_source: inner.dsl_source.clone(),
        old_path: inner.file_path.clone(),
        origin: inner.project_origin.clone(),
        destination_origin: None,
        save_epoch: inner.save_epoch,
        discard_epoch: inner.discard_epoch,
        written_revision: inner.track_save_target(&save_path),
        save_path,
        revision: inner.revision,
        content_epoch: inner.content_epoch,
        relocation: crate::project_data::Relocation::Copy,
        move_base: None,
        pending: None,
        file_sha: None,
        target_lock,
        expected_target,
        published_fingerprint: None,
    })
}

/// Resolve the destination expectation once, outside the document guard.
fn ensure_expected_target(
    request: &mut SaveRequest,
) -> Result<crate::project_ownership::FileExpectation, String> {
    if let Some(expected) = &request.expected_target {
        return Ok(expected.clone());
    }
    let expected = crate::project_ownership::capture_expectation(&request.save_path)
        .map_err(|error| format!("Cannot inspect the save destination: {error}"))?;
    request.expected_target = Some(expected.clone());
    Ok(expected)
}

/// Write the captured document. Runs without the document lock.
#[cfg(test)]
pub(crate) fn write_save(request: &mut SaveRequest) -> Result<(), String> {
    write_save_with_library(request, super::patch::preset_library().dir())
}

#[cfg(test)]
pub(crate) fn write_save_with_library(
    request: &mut SaveRequest,
    library: &Path,
) -> Result<(), String> {
    let file = stage_save(request, library)?;
    request.published_fingerprint = Some(file.publish()?);
    Ok(())
}

fn stage_save(
    request: &mut SaveRequest,
    library: &Path,
) -> Result<crate::project_resources::StagedFile, String> {
    let expected = ensure_expected_target(request)?;
    let file = match &mut request.document {
        SaveDocument::Clips(document) => {
            let written = document.version.as_deref();
            let source = oc_dsl::version::source_for_save(&request.dsl_source, written)
                .map_err(|e| e.to_string())?;
            let prepared = crate::project_resources::stage_clips_with_expectation(
                document,
                &source,
                request.old_path.as_deref(),
                &request.save_path,
                Some(library),
                expected,
                crate::project_resources::ClipSource {
                    origin: request.origin.as_ref(),
                    media: request
                        .media
                        .take()
                        .ok_or("Capture a new save request before retrying.")?,
                },
            )?;
            if let Some((next, text)) = prepared.rewritten {
                let collection =
                    CollectedClip::prepare((document, &request.dsl_source), next, text)?;
                request.dsl_source = collection.source().clone();
                request.source_change = Some(SavedSource::Collected(Box::new(collection)));
            } else if let std::borrow::Cow::Owned(stamped) = source {
                let header = PreparedHeader::from_stamped(stamped, written, Some(document))?;
                request.dsl_source = header.source.clone();
                request.source_change = Some(SavedSource::Header(Box::new(header)));
            }
            prepared.file
        }
        SaveDocument::Score { project, relocated } => {
            if let Some(header) =
                PreparedHeader::new(&request.dsl_source, project.ocp_version.as_deref(), None)?
            {
                request.dsl_source = header.source.clone();
                project.ocp_version = Some(header.version.to_owned());
                request.source_change = Some(SavedSource::Header(Box::new(header)));
            }
            let prepared = crate::project_resources::stage_score_with_expectation(
                project,
                &request.dsl_source,
                request.old_path.as_deref(),
                &request.save_path,
                Some(library),
                expected,
                request.origin.as_ref(),
            )?;
            if let Some((rewritten, source)) = prepared.rewritten {
                **project = rewritten;
                request.dsl_source = source.into();
                *relocated = true;
            }
            prepared.file
        }
    };
    request.file_sha = crate::project_data::content_sha256_bytes(request.dsl_source.as_bytes());
    request.destination_origin = Some(file.destination_origin.clone());
    Ok(file)
}

/// Publish a written save onto the live document.
///
/// Returns `None` when the document moved on during the write — an edit, a
/// project load, or an agent batch — because the file on disk then holds the
/// older revision and the newer document must stay dirty. Otherwise returns
/// whether the destination moved playback's resource root.
#[cfg(test)]
pub(crate) fn publish_save(state: &AppState, request: &mut SaveRequest) -> Option<bool> {
    let mut inner = state.lock_inner();
    // A cross-directory move has written a separate file. Do not let a
    // delayed flush recreate the original after the move removes it.
    if !can_publish(&inner, request) || inner.pending_flush.retire().is_err() {
        return None;
    }
    let result = publish_locked(&mut inner, request).map(|(repointed, _)| repointed);
    drop(inner);
    finish_relocation(request, state, || {});
    result
}

fn can_publish(inner: &AppStateInner, request: &SaveRequest) -> bool {
    inner.history_move.is_none()
        && request.move_base.is_none_or(|base| base.matches(inner))
        && inner.revision == request.revision
        && inner.content_epoch == request.content_epoch
        && inner.file_path == request.old_path
        && inner.save_epoch == request.save_epoch
        && inner.discard_epoch == request.discard_epoch
        && inner.transaction.is_none()
        && !inner.previewing()
        && (!has_active_take(inner)
            || inner.file_path.as_deref().and_then(Path::parent) == request.save_path.parent())
}

fn publish_locked(
    inner: &mut AppStateInner,
    request: &mut SaveRequest,
) -> Option<(bool, Option<EditReply>)> {
    if !can_publish(inner, request) {
        return None;
    }
    let base = DocumentBase::capture(inner);
    inner.save_epoch = inner.save_epoch.saturating_add(1);
    let collected = matches!(
        request.source_change.as_ref(),
        Some(SavedSource::Collected(_))
    );
    let mut saved_from = None;
    if let SaveDocument::Score {
        project,
        relocated: true,
    } = &mut request.document
    {
        // The staged save now owns the displaced publication. Keep the last
        // published mixer state as the diff base, never a pending touch.
        std::mem::swap(&mut inner.project, project.as_mut());
        std::mem::swap(&mut inner.dsl_source, &mut request.dsl_source);
        if let Some(touch) = inner.mixer_touch.take() {
            **project = touch.old_project;
        }
        inner.bump_revision();
    } else if let Some(change) = request.source_change.take() {
        let previous = (
            super::shared::published_score(inner, &inner.project).clone(),
            inner.authored.clone(),
            inner.dsl_source.clone(),
        );
        match change {
            SavedSource::Collected(collection) => collection.install(inner),
            SavedSource::Header(header) => header.install(inner),
        }
        saved_from = Some(previous);
    }
    if request.changes_path() || inner.project_origin.is_none() {
        inner.project_origin = request.destination_origin.take();
    }
    inner.file_path = Some(request.save_path.clone());
    inner.audio.project_media = Some(super::shared::ProjectMedia::capture(inner));
    if request.changes_path() || collected {
        inner.eager.resources_changed();
    }
    inner.project_file = request.published_fingerprint.clone();
    if request.is_authored() {
        inner.saved_clip.record(
            request
                .file_sha
                .clone()
                .map(|hash| (request.save_path.clone(), hash)),
            inner.authored.as_ref().and_then(|doc| doc.source_key()),
        );
    }
    if let Some(lock) = request.target_lock.take() {
        inner.project_lock = Some(lock);
    }
    inner.dirty = false;
    inner.autosave_at = None;
    inner.autosave_digest = 0;
    if request.changes_path() {
        if let Some(from) = request.old_path.clone() {
            let pending = crate::project_data::PendingRelocation {
                from,
                to: request.save_path.clone(),
                source_key: request
                    .origin
                    .as_ref()
                    .map(|origin| origin.storage_key.clone()),
                how: request.relocation,
            };
            inner.begin_history_move(pending.clone());
            request.pending = Some(pending);
        } else {
            inner.rehome_history(crate::state::JournalHome::Fresh, request.file_sha.clone());
        }
    } else {
        let path = request.save_path.clone();
        inner.record_written(&path, request.file_sha.clone());
    }
    let root = request.save_path.parent().map(Path::to_path_buf);
    let relocated = request.relocated_score();
    let repointed = collected
        || relocated.is_some()
        || needs_repoint(inner.audio.resource_root.as_deref(), root.as_deref());
    if repointed {
        inner.audio.resource_root = root;
        // Play can win the lock before the deferred warm-up. Its load must
        // already target the copied media, even with a graph ready to resume.
        inner.audio.mark_dirty();
    }
    // Capture the exact publication before unlocking for history retirement.
    // A later edit must never be described as part of this move.
    let receipt = if let Some(score) = relocated {
        Some(EditReply::relocated_score(
            base,
            score,
            &request.dsl_source,
            inner,
        ))
    } else if let Some((score, clip, source)) = &saved_from {
        Some(EditReply::saved_source(
            base,
            score,
            clip.as_ref(),
            source,
            inner,
        ))
    } else {
        request
            .move_base
            .map(|_| EditReply::published(base, None, inner))
    };
    Some((repointed, receipt))
}

/// Whether playback has to follow a save into another resource directory.
///
/// A plain save writes next to the file it already has, so the graph keeps
/// playing and the save is inaudible.
pub(crate) fn needs_repoint(old_root: Option<&Path>, new_root: Option<&Path>) -> bool {
    old_root != new_root
}

pub(crate) fn save_document(
    path: Option<String>,
    state: &AppState,
    source: Option<SaveSource>,
) -> Result<SavedFile, ProjectError> {
    let _timer = oc_diag::perf_counter("cmd.save_file.ms").map(oc_diag::Timer::start);
    save_captured(snapshot_for_save_at(path, state, source)?, state)
}

pub(crate) fn save_captured(
    request: SaveRequest,
    state: &AppState,
) -> Result<SavedFile, ProjectError> {
    save_with_retirement(request, state, super::patch::preset_library().dir(), || {})
}

fn finish_relocation(request: &mut SaveRequest, state: &AppState, finish_move: impl FnOnce()) {
    if let Some(pending) = request.pending.take() {
        let report = pending.run();
        // Until retirement finishes the old name must not be opened again.
        finish_move();
        state
            .lock_inner()
            .finish_history_move(report, request.file_sha.clone());
    }
}

pub(super) fn save_with_retirement(
    mut request: SaveRequest,
    state: &AppState,
    library: &Path,
    finish_move: impl FnOnce(),
) -> Result<SavedFile, ProjectError> {
    let (published, save_epoch, revision) = {
        // Prepare and sync the project and its media off-lock. Only the
        // atomic replacement shares the publication check with the live
        // document.
        let staged = stage_save(&mut request, library).map_err(ProjectError::other)?;
        let mut inner = state.lock_inner();
        // Even a distinct stale copy must respect a later Don't Save.
        if inner.history_move.is_some()
            || inner.discard_epoch != request.discard_epoch
            || request.written_revision.load(Ordering::Relaxed) > request.revision
        {
            return Err(ProjectError::save_changed());
        }
        // A distinct destination can keep a copy. Authored saves still refuse
        // a snapshot whose document moved on; their staging must not publish
        // an obsolete copy. After another publication, an existing target
        // might hold a newer save even if it is no longer open.
        let current = can_publish(&inner, &request);
        if !current
            && (request.is_authored()
                || matches!(request.relocation, crate::project_data::Relocation::Move)
                || request.targets(request.old_path.as_deref())
                || request.targets(inner.file_path.as_deref())
                || (inner.save_epoch != request.save_epoch
                    && request.save_path.try_exists().unwrap_or(true)))
        {
            return Err(ProjectError::save_changed());
        }
        let publish = || {
            request.published_fingerprint = Some(staged.publish()?);
            Ok(())
        };
        if current {
            inner.pending_flush.supersede(publish)
        } else {
            publish()
        }
        .map_err(ProjectError::other)?;
        inner.record_target_write(&request.written_revision, request.revision, |path| {
            request.targets(Some(path))
        });
        let published = publish_locked(&mut inner, &mut request);
        if published.is_some()
            && let Err(error) = crate::autosave::clear_saved(
                &crate::autosave::app_root(),
                &request.save_path,
                request.old_path.is_none(),
                &inner.session_id,
            )
        {
            log::warn!("autosave: {error}");
        }
        let epoch = if published.is_some() {
            inner.save_epoch
        } else {
            request.save_epoch
        };
        let revision = if published.is_some() {
            inner.revision
        } else {
            request.revision
        };
        (published, epoch, revision)
    };
    finish_relocation(&mut request, state, finish_move);
    let accepted = published.is_some();
    let (repointed, saved_snapshot) = published.unwrap_or_default();
    // The file is on disk either way; an edit that landed meanwhile only keeps
    // its own dirty flag, never a lower revision marked clean.
    Ok(SavedFile {
        path: request.save_path.display().to_string(),
        published: accepted,
        save_epoch,
        repointed,
        revision,
        snapshot: saved_snapshot,
    })
}

/// Finish the bookkeeping of a New whose file was written before the document
/// changed. The replacement already set the path, revision and history.
fn finish_new_project_file(inner: &mut AppStateInner, path: &Path) {
    if let Err(error) =
        crate::autosave::clear_saved(&crate::autosave::app_root(), path, false, &inner.session_id)
    {
        log::warn!("autosave: {error}");
    }
    inner.autosave_at = None;
    inner.autosave_digest = 0;
    inner.audio.resource_root = inner
        .file_path
        .as_deref()
        .and_then(Path::parent)
        .map(Path::to_path_buf);
    inner.audio.mark_dirty();
    inner.dirty = false;
}

/// Move the selected document and history to a vacant name. Across
/// folders, Save As collects the media first. Retire only unchanged
/// originals after publication and preserve competing backups.
#[tauri::command]
pub async fn move_project(
    to: String,
    base: super::shared::DocumentBase,
    app: tauri::AppHandle,
) -> Result<EditReply, ProjectError> {
    let handle = app.clone();
    let (snapshot, repointed) = tauri::async_runtime::spawn_blocking(move || {
        let state = handle.state::<AppState>();
        move_project_at(&state, PathBuf::from(to), base)
    })
    .await
    .map_err(|error| ProjectError::other(format!("Background task failed: {error}")))??;
    crate::agent_api::session::conversation_changed(&app);
    if repointed {
        warm_preload_later(&app, snapshot.revision());
    }
    Ok(snapshot)
}

/// The move without the app handle; returns the edit and whether
/// playback has to follow the media to another folder.
#[cfg(test)]
pub(crate) fn move_project_inner(
    state: &AppState,
    to: PathBuf,
) -> Result<(EditReply, bool), ProjectError> {
    let base = super::shared::DocumentBase::capture(&state.lock_inner());
    move_project_at(state, to, base)
}

pub(crate) fn move_project_at(
    state: &AppState,
    to: PathBuf,
    base: super::shared::DocumentBase,
) -> Result<(EditReply, bool), ProjectError> {
    use crate::project_ownership::{FileExpectation, capture_expectation, withdraw_owned_file};
    let check_source = |inner: &AppStateInner| {
        if !base.matches(inner) || inner.discard_pending || inner.history_move.is_some() {
            return Err(ProjectError::save_changed());
        }
        Ok(())
    };
    let (from, origin) = {
        let inner = state.lock_inner();
        check_source(&inner)?;
        inner.refuse_in_preview().map_err(ProjectError::other)?;
        if inner.transaction.is_some() {
            return Err(ProjectError::other(
                "commit or roll back the active transaction before moving the project",
            ));
        }
        if has_active_take(&inner) {
            return Err(ProjectError::other(
                "Stop recording before moving the project.",
            ));
        }
        let path = inner
            .file_path
            .clone()
            .ok_or_else(|| ProjectError::other("Save the project before moving it."))?;
        if to == path {
            return Ok((EditReply::published(base, None, &inner), false));
        }
        (path, inner.project_origin.clone())
    };
    if !crate::project_data::is_gone(&to) {
        return Err(ProjectError::other(format!(
            "{} already exists; choose a name that is free.",
            to.display()
        )));
    }
    let backup = crate::project_persist::backup_path(&from);
    // Retain both names while history moves. Only retire the exact entries
    // seen here, even if an external editor replaces them after publication.
    let _source_lock = acquire_project_lock(&from)?;
    let inspect = |path: &Path| {
        capture_expectation(path).map_err(|error| ProjectError::other(error.to_string()))
    };
    let FileExpectation::Observed(source) = inspect(&from)? else {
        return Err(ProjectError::save_changed());
    };
    // A rename must not adopt another editor's bytes as our next save base.
    let check_move = |inner: &AppStateInner| {
        check_source(inner)?;
        if inner.file_path.as_ref() != Some(&from)
            || origin
                .as_ref()
                .is_some_and(|origin| !origin.recover_resource_directory(&from))
            || inner
                .project_file
                .as_ref()
                .is_some_and(|saved| *saved != source.fingerprint)
        {
            return Err(ProjectError::save_changed());
        }
        Ok(())
    };
    let original_backup = inspect(&backup)?;
    let file_sha = Some(source.fingerprint.hex_digest());
    let retire = |path: &Path, evidence: &crate::project_ownership::FileEvidence| {
        if let Err(error) = withdraw_owned_file(path, &evidence.fingerprint) {
            log::warn!("move: leaving the original at {}: {error}", path.display());
        }
    };
    let new_backup = crate::project_persist::backup_path(&to);
    let moving_backup = match &original_backup {
        FileExpectation::Observed(saved) if crate::project_data::is_gone(&new_backup) => {
            Some(saved)
        }
        _ => None,
    };
    let move_backup = || {
        if let Some(saved) = moving_backup {
            if let Err(error) = crate::project_ownership::copy_backup(&backup, &new_backup, saved) {
                log::warn!("move: keeping the original backup: {error}");
            } else {
                retire(&backup, saved);
            }
        }
    };
    if from.parent() == to.parent() {
        // The destination's lock is taken before the rename; a path another
        // process holds leaves the project where it is.
        let next_lock = acquire_project_lock(&to)?;
        let next_origin = crate::project_ownership::ProjectOrigin::capture(&to);
        let (pending, receipt) = {
            let mut inner = state.lock_inner();
            check_move(&inner)?;
            // A rename moves the saved bytes only. Retiring a dirty Exit
            // writer here would leave its last edit at neither path.
            if inner.dirty && crate::project_persist::exit_write_allowed(&inner) {
                return Err(ProjectError::other(
                    "Cannot rename a project while quitting with unsaved changes.",
                ));
            }
            inner.sync_history();
            inner
                .pending_flush
                .supersede(|| {
                    source.verify(&from).map_err(|e| e.to_string())?;
                    crate::project_ownership::publish_new_name(&from, &to)
                        .map_err(|error| format!("Cannot move the project: {error}"))
                })
                .map_err(ProjectError::other)?;
            inner.saved_clip.renamed(&from, &to, file_sha.as_deref());
            inner.project_origin = Some(next_origin);
            inner.file_path = Some(to.clone());
            inner.audio.project_media = Some(super::shared::ProjectMedia::capture(&inner));
            inner.project_file = Some(source.fingerprint.clone());
            inner.save_epoch = inner.save_epoch.saturating_add(1);
            inner.project_lock = Some(next_lock);
            let pending = crate::project_data::PendingRelocation {
                from: from.clone(),
                to: to.clone(),
                source_key: origin.as_ref().map(|origin| origin.storage_key.clone()),
                how: crate::project_data::Relocation::Move,
            };
            inner.begin_history_move(pending.clone());
            (pending, EditReply::published(base, None, &inner))
        };
        let report = pending.run();
        move_backup();
        state.lock_inner().finish_history_move(report, file_sha);
        return Ok((receipt, false));
    }
    let mut request = {
        let mut inner = state.lock_inner();
        check_move(&inner)?;
        let base = super::shared::DocumentBase::capture(&inner);
        let mut request = capture_save(&mut inner, to.clone())?;
        request.move_base = Some(base);
        request
    };
    // Save As leaves recovery copies with the original. Only a cross-folder
    // move carries them and the previous version into a different media root.
    if let Some(media) = &mut request.media {
        crate::autosave::visit_move_copies(&crate::autosave::app_root(), &from, |bytes| {
            media.include_recovery(bytes);
        })
        .map_err(ProjectError::other)?;
        if let Some(saved) = moving_backup {
            let (bytes, observed) =
                crate::project_ownership::read_project_file(&backup).map_err(|_| {
                    ProjectError::other(
                        "Cannot verify the previous version before moving the project.",
                    )
                })?;
            if observed.fingerprint != saved.fingerprint {
                return Err(ProjectError::save_changed());
            }
            media.include_recovery(&bytes);
        }
    }
    request.relocation = crate::project_data::Relocation::Move;
    request.expected_target = Some(crate::project_ownership::FileExpectation::Absent);
    let saved = save_with_retirement(request, state, super::patch::preset_library().dir(), || {
        retire(&from, &source);
        move_backup();
    })?;
    let reply = saved.snapshot.ok_or_else(ProjectError::save_changed)?;
    Ok((reply, saved.repointed))
}

#[tauri::command]
pub fn get_project(
    state: State<AppState>,
    if_changed_since: Option<DocumentBase>,
) -> Option<ProjectSnapshot> {
    project_if_changed(&state.lock_inner(), if_changed_since)
}

/// A reattached view may already have applied every publication. Compare the
/// entire stamp before cloning either tree. A read never consumes a pending
/// command's patch, even when recovering a missed publication.
fn project_if_changed(
    inner: &AppStateInner,
    base: Option<DocumentBase>,
) -> Option<ProjectSnapshot> {
    if inner.transaction.is_none() && base == Some(DocumentBase::capture(inner)) {
        return None;
    }
    Some(super::shared::snapshot_for_publication(inner))
}

#[tauri::command]
pub fn get_dsl_source(state: State<AppState>) -> Result<String, String> {
    let inner = state.lock_inner();
    Ok(inner.dsl_source.to_string())
}

#[tauri::command]
pub fn parse_dsl(source: String) -> Result<ast::Project, String> {
    oc_dsl::parse(&source).map_err(|e| format!("{}", e))
}

#[tauri::command]
pub fn update_dsl(
    source: Option<String>,
    source_patch: Option<SourcePatch>,
    state: State<AppState>,
) -> Result<EditReply, String> {
    let mut inner = state.lock_inner();
    let source = source_edit::resolve(&inner, source, source_patch)?;
    update_dsl_inner(source, &mut inner).map(|(after, _)| after.into())
}

/// Replaces the whole document with saved DSL as one labelled undo entry,
/// keeping the saved text exactly. Tests use it to build an entry that a
/// restored snapshot leaves behind. Nothing is written to disk: the caller
/// publishes with [`publish_restored`] once the rest of its step has
/// succeeded, so a step that fails leaves the files as they were.
#[cfg(test)]
pub(crate) fn restore_dsl_with_undo(
    inner: &mut AppStateInner,
    source: String,
    label: &str,
    cause: crate::edit_history::EditCause,
) -> Result<ProjectSnapshot, String> {
    inner.refuse_in_preview()?;
    let mut project = oc_dsl::parse(&source).map_err(|e| format!("{}", e))?;
    oc_dsl::instruments::apply_defaults(&mut project);
    let old_project = std::mem::replace(&mut inner.project, project);
    if let Err(error) = super::shared::resync_restored_with_undo(
        inner,
        old_project.clone(),
        UndoEdit::new(label, UndoScope::Project).cause(cause),
    ) {
        inner.project = old_project;
        return Err(error);
    }
    inner.dsl_source = source.into();
    Ok(snapshot(&*inner))
}

/// Writes a restored document to autosave and the project file. The restore
/// itself stands either way; the error says the file still holds the old text.
pub(crate) fn publish_restored(inner: &mut AppStateInner) -> Result<(), String> {
    crate::autosave::flush_dirty(inner);
    crate::project_persist::flush(inner)
        .map(|_| ())
        .map_err(|reason| format!("The restored project was not written to its file: {reason}"))
}

/// The command body: parse, apply defaults and keep the caller's exact text.
///
/// Returns the snapshot and the resource root to warm after the lock is gone.
pub(crate) fn update_dsl_inner(
    source: String,
    inner: &mut AppStateInner,
) -> Result<(ProjectSnapshot, Option<PathBuf>), String> {
    inner.refuse_in_preview()?;
    inner.require_score()?;
    let mut new_project = oc_dsl::parse(&source).map_err(|e| e.to_string())?;
    oc_dsl::version::check_edit(
        inner.project.ocp_version.as_deref(),
        new_project.ocp_version.as_deref(),
    )
    .map_err(|error| error.to_string())?;
    oc_dsl::instruments::apply_defaults(&mut new_project);
    // Keep the user's exact input (preserves
    // formatting), unless parsing injected a default instrument preset: that
    // choice must stay visible in the DSL the user and the model read back.
    let injected = new_project.presets.iter().any(|preset| {
        !source.contains(&format!("@preset {}", preset.name))
            && !source.contains(&format!("@kit {}", preset.name))
    });
    let old_project = std::mem::replace(&mut inner.project, new_project);
    super::shared::resync_score_source_with_undo(
        inner,
        old_project,
        (!injected).then_some(source),
        UndoEdit::new("DSL edit", UndoScope::Project),
    )?;
    let root = inner
        .file_path
        .as_deref()
        .and_then(std::path::Path::parent)
        .map(std::path::Path::to_path_buf);
    let snapshot = snapshot(&*inner);
    Ok((snapshot, root))
}
crate::commands::score_ipc::score_command! {[]
pub fn add_track(
    name: String,
    instrument_category: String,
    instrument_name: String,
    preset: Option<String>,
    state: State<AppState>,
) -> Result<ProjectSnapshot, String> {
    let name = name.trim().to_string();
    if name.is_empty() {
        return Err("Track name must not be empty".into());
    }
    let mut inner = state.lock_inner();
    let old_project = inner.project.clone();
    // A preset named here saves the caller a second edit, and the graph rebuild
    // that a second edit costs.
    let mut track = new_track(&name, &instrument_category, &instrument_name);
    track.preset = preset.filter(|name| !name.trim().is_empty());
    inner.project.tracks.push(track);
    resync_with_undo(
        &mut inner,
        old_project,
        UndoEdit::new("add track", UndoScope::Project),
    )?;
    Ok(snapshot(&inner))
}
}

crate::commands::score_ipc::score_command! {[]
/// Add a plugin preset and the track that plays it as one document edit.
///
/// Saving the preset, adding the track and assigning the preset as separate
/// edits would rebuild the whole audio graph once per step. One rebuild is
/// enough and one undo entry describes the change.
///
/// The arguments mirror the panel's request fields; grouping them would change
/// the IPC payload.
#[allow(clippy::too_many_arguments)]
pub fn add_instrument_track(
    preset_name: String,
    source: String,
    plugin: Option<String>,
    program: Option<u8>,
    track_name: String,
    instrument_category: String,
    instrument_name: String,
    state: State<AppState>,
) -> Result<ProjectSnapshot, String> {
    add_instrument_track_inner(
        &mut state.lock_inner(),
        preset_name,
        source,
        plugin,
        program,
        track_name,
        instrument_category,
        instrument_name,
    )
}
}

/// The command body without the Tauri wrapper. Shared with tests; the
/// arguments mirror the command payload.
#[allow(clippy::too_many_arguments)]
pub(crate) fn add_instrument_track_inner(
    inner: &mut AppStateInner,
    preset_name: String,
    source: String,
    plugin: Option<String>,
    program: Option<u8>,
    track_name: String,
    instrument_category: String,
    instrument_name: String,
) -> Result<ProjectSnapshot, String> {
    let track_name = track_name.trim().to_string();
    if track_name.is_empty() {
        return Err("Track name must not be empty".into());
    }
    if inner.project.presets.iter().any(|p| p.name == preset_name) {
        return Err(format!("Preset '{preset_name}' already exists"));
    }
    let old_project = inner.project.clone();
    inner.project.presets.push(ast::PresetDef {
        create_from: None,
        state: None,
        name: preset_name.clone(),
        source: Some(source),
        plugin,
        program,
        patch: None,
        file: None,
        root_note: None,
        params: vec![],
        effects: vec![],
        extends: None,
        bend_range: None,
    });
    let mut track = new_track(&track_name, &instrument_category, &instrument_name);
    track.preset = Some(preset_name);
    inner.project.tracks.push(track);
    resync_with_undo(
        inner,
        old_project,
        UndoEdit::new("add instrument track", UndoScope::Project),
    )?;
    Ok(snapshot(&*inner))
}

fn new_track(name: &str, instrument_category: &str, instrument_name: &str) -> Track {
    Track {
        name: name.to_string(),
        instrument: InstrumentPath::new(instrument_category, instrument_name),
        engine: None,
        preset: None,
        mix: MixState::default(),
        effects: vec![],
        phrases: vec![],
        patterns: vec![],
        inline_patterns: vec![],
        clips: oc_dsl::ast::ClipPool::new(),
        gain_automation: Vec::new(),
        engine_params: None,
        performance: None,
        channel: None,
        output_port: None,
        output_pair: None,
        input_routes: vec![],
    }
}

/// Refuse a candidate that names media which is not on disk, or whose new
/// track has no renderable instrument. Shared by both tool-only create paths.
/// A bare instrument family gets its built-in default before the checks, so the
/// committed project carries the same visible preset the parser would assign.
fn check_candidate(
    inner: &AppStateInner,
    candidate: &mut Project,
    track_index: usize,
) -> Result<(), String> {
    oc_dsl::instruments::apply_defaults(candidate);
    if let Some(root) = project_root(inner) {
        let missing = oc_dsl::media::missing(candidate, &root);
        if !missing.is_empty() {
            return Err(missing.join("\n"));
        }
    }
    if let Some(reason) = oc_engine::playability::unplayable_reason(
        candidate,
        track_index,
        inner.audio.soundfont_path.as_deref(),
    ) {
        return Err(reason);
    }
    Ok(())
}

/// Tool path for `tracks_add`: the track is committed only when it can render.
pub fn add_track_checked(
    inner: &mut AppStateInner,
    name: &str,
    instrument_category: &str,
    instrument_name: &str,
    preset: Option<&str>,
) -> Result<ProjectSnapshot, String> {
    let name = name.trim();
    if name.is_empty() {
        return Err("Track name must not be empty".into());
    }
    let mut candidate = inner.project.clone();
    candidate
        .tracks
        .push(new_track(name, instrument_category, instrument_name));
    let index = candidate.tracks.len() - 1;
    candidate.tracks[index].preset = preset.map(str::to_string);
    check_candidate(inner, &mut candidate, index)?;

    let old_project = inner.project.clone();
    inner.project = candidate;
    resync_with_undo(
        inner,
        old_project,
        UndoEdit::new("add track", UndoScope::Project),
    )?;
    Ok(snapshot(inner))
}

/// Tool path for `tracks_create`: applies the `@track` block and the optional
/// preset, then commits only when the resulting track can render.
pub fn create_track_checked(
    inner: &mut AppStateInner,
    name: &str,
    instrument_category: &str,
    instrument_name: &str,
    preset: Option<&str>,
    dsl: &str,
) -> Result<ProjectSnapshot, String> {
    let name = name.trim();
    if name.is_empty() {
        return Err("Track name must not be empty".into());
    }
    let mut candidate = inner.project.clone();
    candidate
        .tracks
        .push(new_track(name, instrument_category, instrument_name));
    let index = candidate.tracks.len() - 1;
    let edit = oc_dsl::ai::AiEdit {
        new_dsl: dsl.to_string(),
        target_path: format!("track:{index}"),
        explanation: None,
    };
    let root = project_root(inner);
    let validation = oc_dsl::ai::validate_edit_in(&edit, &candidate, root.as_deref());
    if !validation.valid {
        return Err(validation.errors.join("\n"));
    }
    oc_dsl::ai::apply_edit_in(&mut candidate, &edit, root.as_deref())?;
    if let Some(preset) = preset {
        candidate.tracks[index].preset = Some(preset.to_string());
    }
    check_candidate(inner, &mut candidate, index)?;

    let old_project = inner.project.clone();
    inner.project = candidate;
    resync_with_undo(
        inner,
        old_project,
        UndoEdit::new("create track", UndoScope::Project),
    )?;
    Ok(snapshot(inner))
}

crate::commands::score_ipc::score_command! {[]
/// Duplicate a track; the copy gets its own preset so later edits stay local.
pub fn duplicate_track(
    track_index: usize,
    name: String,
    state: State<AppState>,
) -> Result<ProjectSnapshot, String> {
    duplicate_track_inner(&mut state.lock_inner(), track_index, &name)
}
}

/// The track and its preset copy land in one undo entry.
pub(crate) fn duplicate_track_inner(
    inner: &mut crate::state::AppStateInner,
    track_index: usize,
    name: &str,
) -> Result<ProjectSnapshot, String> {
    let old_project = inner.project.clone();
    duplicate_track_in_project(&mut inner.project, track_index, name)?;
    resync_with_undo(
        inner,
        old_project,
        UndoEdit::new("duplicate track", UndoScope::Project).with_scope(UndoScope::Preset),
    )?;
    Ok(snapshot(inner))
}

/// The copy shares the source's instrument and engine override, and owns an
/// independent preset; mix, clips, and automation are not copied.
pub(crate) fn duplicate_track_in_project(
    project: &mut ast::Project,
    track_index: usize,
    name: &str,
) -> Result<usize, String> {
    let name = name.trim();
    if name.is_empty() {
        return Err("Track name must not be empty".into());
    }
    let source = project
        .tracks
        .get(track_index)
        .cloned()
        .ok_or_else(|| format!("Track {track_index} out of range"))?;
    let preset = clone_track_preset(project, track_index)?;
    project.tracks.push(Track {
        name: name.to_string(),
        instrument: source.instrument,
        engine: source.engine,
        preset,
        mix: MixState::default(),
        effects: vec![],
        phrases: vec![],
        patterns: vec![],
        inline_patterns: vec![],
        clips: oc_dsl::ast::ClipPool::new(),
        gain_automation: Vec::new(),
        engine_params: None,
        performance: None,
        channel: source.channel,
        output_port: source.output_port,
        output_pair: source.output_pair,
        // Effects are not copied, so control routes into them must not be either.
        input_routes: vec![],
    });
    Ok(project.tracks.len() - 1)
}

crate::commands::score_ipc::score_command! {[]
pub fn remove_track(track_index: usize, state: State<AppState>) -> Result<ProjectSnapshot, String> {
    let mut inner = state.lock_inner();
    let old_project = inner.project.clone();
    if track_index >= inner.project.tracks.len() {
        return Err(format!("Track {} out of range", track_index));
    }
    inner.project.tracks.remove(track_index);
    resync_with_undo(
        &mut inner,
        old_project,
        UndoEdit::new("remove track", UndoScope::Project),
    )?;
    Ok(snapshot(&inner))
}
}
crate::commands::score_ipc::score_command! {[]
pub fn set_tempo(tempo: f64, state: State<AppState>) -> Result<ProjectSnapshot, String> {
    let mut inner = state.lock_inner();
    set_tempo_inner(&mut inner, tempo)?;
    Ok(snapshot(&inner))
}
}

pub(crate) fn set_tempo_inner(inner: &mut AppStateInner, tempo: f64) -> Result<(), String> {
    if tempo < SCORE_TEMPO_EDIT_MIN_BPM || !valid_tempo(tempo) {
        return Err(format!(
            "Tempo must be {SCORE_TEMPO_EDIT_MIN_BPM}-{} BPM",
            PROJECT_TEMPO_BPM.end()
        ));
    }
    let old_project = inner.project.clone();
    inner.project.properties.tempo = tempo;
    resync_with_undo(
        inner,
        old_project,
        UndoEdit::new("tempo", UndoScope::Transport),
    )
}

fn validate_export_settings(settings: &ExportSettings) -> Result<(), String> {
    oc_engine::encode::WavOptions {
        depth: settings.wav.depth,
        dither: settings.wav.dither,
        dither_seed: 0,
    }
    .validate()?;
    if settings.container == oc_dsl::ast::ExportContainer::Flac {
        oc_engine::encode::FlacOptions {
            depth: settings.flac.depth,
            level: settings.flac.level,
        }
        .validate()?;
    }
    if let Some(rate) = settings.sample_rate {
        oc_engine::encode::validate_sample_rate(rate)?;
    }
    if let Some(step) = settings.resample
        && step > 7
    {
        return Err(format!("resampling step {step} is outside 0-7"));
    }
    Ok(())
}

/// Edit the export field on the same revision the dialog is about to render.
#[tauri::command]
pub async fn clip_set_export_settings(
    base: DocumentBase,
    settings: ExportSettings,
    state: State<'_, AppState>,
) -> Result<EditReply, crate::state::clip_document::Issue> {
    clip_set_export_settings_inner(&state, base, settings).await
}

async fn clip_set_export_settings_inner(
    state: &AppState,
    base: DocumentBase,
    settings: ExportSettings,
) -> Result<EditReply, crate::state::clip_document::Issue> {
    use crate::state::clip_document::{Candidate, Issue, SourcePatch};
    use oc_dsl::authored::OwnedEditSession;
    validate_export_settings(&settings)
        .map_err(|message| Issue::refusal("clip.export", message))?;
    let (document, source) = {
        let mut inner = state.lock_inner();
        base.check(&inner)?;
        let document = inner
            .authored
            .as_ref()
            .ok_or_else(super::clip_scoped::target)?;
        if document.project.export == Some(settings) {
            return base.publish(&mut inner, None, "export settings");
        }
        (document.clone(), inner.dsl_source.clone())
    };
    let next = run_blocking(move || {
        let opened;
        let reader = match document.session.as_ref().and_then(|s| s.readback(&source)) {
            Some(reader) => reader,
            None => {
                opened = OwnedEditSession::open_shared(source.clone(), Default::default())
                    .map_err(|e| e.to_string())?;
                &opened
            }
        };
        let change = reader
            .export_settings_edit(&settings)
            .map_err(|e| e.to_string())?;
        let patch =
            SourcePatch::new(&source, vec![change]).ok_or("Invalid export settings edit")?;
        Ok(Candidate::parse_edit_in_session(
            patch,
            &document,
            &source,
            |_, _| None,
            |_| Ok(None),
        ))
    })
    .await
    .map_err(super::clip_scoped::publication)??;
    base.publish(&mut state.lock_inner(), Some(next), "export settings")
}

crate::commands::score_ipc::score_command! {[]
/// Replace the project's export choices as one undoable edit, so the `export:`
/// block shows the format the dialog last wrote and a reload keeps it.
pub fn set_export_settings(
    settings: ExportSettings,
    state: State<AppState>,
) -> Result<ProjectSnapshot, String> {
    validate_export_settings(&settings)?;
    let mut inner = state.lock_inner();
    let old_project = inner.project.clone();
    inner.project.properties.export = Some(settings);
    resync_with_undo(
        &mut inner,
        old_project,
        UndoEdit::new("export settings", UndoScope::Project),
    )?;
    Ok(snapshot(&inner))
}
}

crate::commands::score_ipc::score_command! {[]
/// Replace the whole tempo map as one undoable edit. An empty map returns to
/// the project BPM.
pub fn set_tempo_map(
    points: Vec<TempoPoint>,
    state: State<AppState>,
) -> Result<ProjectSnapshot, String> {
    set_tempo_map_inner(&mut state.lock_inner(), points)
}
}

pub(crate) fn set_tempo_map_inner(
    inner: &mut crate::state::AppStateInner,
    points: Vec<TempoPoint>,
) -> Result<ProjectSnapshot, String> {
    let old_project = inner.project.clone();
    let mut project = inner.project.clone();
    apply_tempo_map(&mut project, points)?;
    inner.project = project;
    resync_with_undo(
        inner,
        old_project,
        UndoEdit::new("tempo map", UndoScope::Transport),
    )?;
    Ok(snapshot(inner))
}

pub(crate) fn apply_tempo_map(
    project: &mut ast::Project,
    points: Vec<TempoPoint>,
) -> Result<(), String> {
    let mut candidate = project.properties.clone();
    candidate.tempo_map = points.clone();
    oc_dsl::timing::ProjectClock::new(&candidate)
        .map_err(|error| format!("Invalid tempo map: {error}"))?;
    project.properties.tempo_map = points;
    Ok(())
}

crate::commands::score_ipc::score_command! {[]
/// Replace the whole meter map as one undoable edit. Arranged content keeps
/// its absolute musical time, as it does for a base-meter change.
pub fn set_time_sig_map(
    points: Vec<TimeSigPoint>,
    state: State<AppState>,
) -> Result<ProjectSnapshot, String> {
    set_time_sig_map_inner(&mut state.lock_inner(), points)
}
}

pub(crate) fn set_time_sig_map_inner(
    inner: &mut crate::state::AppStateInner,
    points: Vec<TimeSigPoint>,
) -> Result<ProjectSnapshot, String> {
    let old_project = inner.project.clone();
    let mut project = inner.project.clone();
    apply_time_sig_map(&mut project, points)?;
    remap_content_positions(&mut project, &old_project.properties)?;
    inner.project = project;
    resync_with_undo(
        inner,
        old_project,
        UndoEdit::new("time signature map", UndoScope::Transport),
    )?;
    Ok(snapshot(inner))
}

pub(crate) fn apply_time_sig_map(
    project: &mut ast::Project,
    points: Vec<TimeSigPoint>,
) -> Result<(), String> {
    let mut candidate = project.properties.clone();
    candidate.time_sig_map = points.clone();
    oc_dsl::timing::ProjectClock::new(&candidate)
        .map_err(|error| format!("Invalid time signature map: {error}"))?;
    project.properties.time_sig_map = points;
    Ok(())
}

crate::commands::score_ipc::score_command! {[]
pub fn set_time_signature(
    numerator: u8,
    denominator: u8,
    state: State<AppState>,
) -> Result<ProjectSnapshot, String> {
    let mut inner = state.lock_inner();
    let old_project = inner.project.clone();
    let mut project = inner.project.clone();
    set_project_time_signature(&mut project, numerator, denominator)?;
    remap_content_positions(&mut project, &old_project.properties)?;
    inner.project = project;
    resync_with_undo(
        &mut inner,
        old_project,
        UndoEdit::new("time signature", UndoScope::Transport),
    )?;
    Ok(snapshot(&inner))
}
}

/// Set the project's base meter. A bar-1 meter-map point shadows the base meter,
/// so keep it in sync; later map points remain DSL-editable.
pub(crate) fn set_project_time_signature(
    project: &mut ast::Project,
    numerator: u8,
    denominator: u8,
) -> Result<(), String> {
    if numerator == 0 || numerator > 32 {
        return Err("Time signature numerator must be 1-32".into());
    }
    if !matches!(denominator, 1 | 2 | 4 | 8 | 16 | 32 | 64) {
        return Err("Time signature denominator must be 1, 2, 4, 8, 16, 32, or 64".into());
    }
    if let Some(point) = project
        .properties
        .time_sig_map
        .iter_mut()
        .find(|point| point.position.bar == 1)
    {
        point.numerator = numerator;
        point.denominator = denominator;
    }
    project.properties.time_signature = TimeSignature {
        numerator,
        denominator,
    };
    Ok(())
}

/// Keep arranged content at the same absolute musical time when the bar grid
/// changes. Meter/tempo/key map markers stay bar-anchored; only content moves.
pub(crate) fn remap_content_positions(
    project: &mut ast::Project,
    old_properties: &ast::ProjectProperties,
) -> Result<(), String> {
    if project.properties.time_signature == old_properties.time_signature
        && project.properties.time_sig_map == old_properties.time_sig_map
    {
        return Ok(());
    }
    let old_clock = oc_dsl::timing::ProjectClock::new(old_properties)?;
    let new_clock = oc_dsl::timing::ProjectClock::new(&project.properties)?;
    for track in &mut project.tracks {
        for phrase in &mut track.phrases {
            if let Some(range) = &mut phrase.time_range {
                remap_time_range(range, &old_clock, &new_clock)?;
            }
        }
        for pattern in &mut track.patterns {
            if let Some(range) = &mut pattern.time_range {
                remap_time_range(range, &old_clock, &new_clock)?;
            }
        }
        for clip in track.pattern_clips_mut() {
            remap_time_range(&mut clip.time_range, &old_clock, &new_clock)?;
        }
        for lane in track.automation_mut() {
            for point in &mut lane.points {
                remap_bar_beat(&mut point.position, &old_clock, &new_clock)?;
            }
        }
    }
    for section in &mut project.sections {
        remap_time_range(&mut section.time_range, &old_clock, &new_clock)?;
    }
    for bus in &mut project.buses {
        for clip in &mut bus.gain_automation {
            remap_gain_automation(clip, &old_clock, &new_clock)?;
        }
        for lane in &mut bus.automation {
            for point in &mut lane.points {
                remap_bar_beat(&mut point.position, &old_clock, &new_clock)?;
            }
        }
    }
    if let Some(master) = &mut project.master {
        for clip in &mut master.gain_automation {
            remap_gain_automation(clip, &old_clock, &new_clock)?;
        }
        for lane in &mut master.automation {
            for point in &mut lane.points {
                remap_bar_beat(&mut point.position, &old_clock, &new_clock)?;
            }
        }
    }
    Ok(())
}

fn remap_time_range(
    range: &mut ast::TimeRange,
    old: &oc_dsl::timing::ProjectClock,
    new: &oc_dsl::timing::ProjectClock,
) -> Result<(), String> {
    remap_bar_beat(&mut range.start, old, new)?;
    remap_bar_beat(&mut range.end, old, new)
}

fn remap_bar_beat(
    position: &mut ast::BarBeat,
    old: &oc_dsl::timing::ProjectClock,
    new: &oc_dsl::timing::ProjectClock,
) -> Result<(), String> {
    let label = format!(
        "{}:{}:{}",
        position.bar, position.beat, position.subdivision
    );
    let quarter = old
        .quarter_notes_at(position)
        .map_err(|error| format!("Invalid position {label}: {error}"))?;
    *position = new
        .bar_beat_at_quarter(quarter)
        .map_err(|error| format!("Cannot remap position {label}: {error}"))?;
    Ok(())
}

fn remap_gain_automation(
    clip: &mut ast::GainAutomation,
    old: &oc_dsl::timing::ProjectClock,
    new: &oc_dsl::timing::ProjectClock,
) -> Result<(), String> {
    // Custom-PPQ gain points stay bar-anchored; the default PPQ-4 grid is remapped.
    if clip.ppq != 4 {
        return Ok(());
    }
    remap_time_range(&mut clip.time_range, old, new)?;
    for point in &mut clip.points {
        remap_bar_beat(&mut point.position, old, new)?;
    }
    Ok(())
}

crate::commands::score_ipc::score_command! {[]
pub fn set_project_name(name: String, state: State<AppState>) -> Result<ProjectSnapshot, String> {
    let mut inner = state.lock_inner();
    set_project_name_inner(&mut inner, name)?;
    Ok(snapshot(&inner))
}
}

pub(crate) fn set_project_name_inner(
    inner: &mut AppStateInner,
    name: String,
) -> Result<(), String> {
    let old_project = inner.project.clone();
    inner.project.name = Some(name);
    resync_with_undo(
        inner,
        old_project,
        UndoEdit::new("project name", UndoScope::Project),
    )
}
/// Undo state sent to frontend for display.
#[derive(Debug, Clone, Serialize)]
pub struct UndoState {
    pub can_undo: bool,
    pub can_redo: bool,
}

/// An agent can step back inside its own batch.
pub(crate) fn step_agent_history(inner: &mut AppStateInner, undo: bool) -> Result<(), String> {
    inner.check_tool_history(undo, &crate::edit_history::acting())?;
    if undo {
        let label = inner.undo_step()?;
        log::info!("Undo: {label}");
    } else {
        let label = inner.redo_step()?;
        log::info!("Redo: {label}");
    }
    inner.sync_history();
    Ok(())
}

/// Why a history step from the GUI did not run.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum HistoryRefusal {
    /// An agent turn is running or holds a batch on this project.
    AgentEditing,
    NothingToUndo,
    NothingToRedo,
}

/// The answer to an undo, a redo or a jump from the GUI.
#[derive(Debug, Clone, Serialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum HistoryStep {
    Applied {
        snapshot: Box<EditReply>,
        /// The entry the step undid or redid; absent for a jump.
        #[serde(skip_serializing_if = "Option::is_none")]
        brief: Option<crate::edit_history::Brief>,
    },
    Refused {
        reason: HistoryRefusal,
    },
}

/// The person's history steps wait while an agent edits the project: a turn
/// that is running, or a batch that is open, owns the project's history.
fn agent_editing(inner: &AppStateInner, requests: &crate::ai_service::Requests) -> bool {
    inner.transaction.is_some() || requests.active().ok().flatten().is_some()
}

#[derive(Clone, Copy)]
enum StepKind {
    Undo,
    Redo,
    Jump { level: usize, total: usize },
}

// The revision guards edits and document replacement. Pruning renumbers
// existing levels without editing the project, and strictly reduces total.
// Undo and redo deliberately preserve the numbering of queued jumps.
fn check_history_page(inner: &AppStateInner, total: usize) -> Result<(), String> {
    if inner.history_move.is_some() || inner.undo.total_levels() != total {
        return Err("The history changed. Refresh the History panel.".into());
    }
    Ok(())
}

fn history_step(
    state: &AppState,
    requests: &crate::ai_service::Requests,
    kind: StepKind,
    expected_revision: u64,
) -> Result<HistoryStep, String> {
    let mut inner = state.lock_inner();
    if agent_editing(&inner, requests) {
        return Ok(HistoryStep::Refused {
            reason: HistoryRefusal::AgentEditing,
        });
    }
    // A queued shortcut must still target the revision the person saw.
    // The mutation and this check share the same document lock.
    inner.check_revision(Some(expected_revision))?;
    let refusal = match kind {
        StepKind::Undo if !inner.undo.can_undo() => Some(HistoryRefusal::NothingToUndo),
        StepKind::Redo if !inner.undo.can_redo() => Some(HistoryRefusal::NothingToRedo),
        _ => None,
    };
    if let Some(reason) = refusal {
        return Ok(HistoryStep::Refused { reason });
    }
    if let StepKind::Jump { total, .. } = kind {
        check_history_page(&inner, total)?;
    }
    let level = match kind {
        StepKind::Jump { level, .. } => level,
        StepKind::Redo => inner.undo.applied_level() + 1,
        StepKind::Undo => 0,
    };
    inner = state.verify_forward_history(inner, level)?;
    if agent_editing(&inner, requests) {
        return Ok(HistoryStep::Refused {
            reason: HistoryRefusal::AgentEditing,
        });
    }
    let base = DocumentBase::capture(&inner);
    let (previous, brief) = match kind {
        StepKind::Jump { level, .. } => (inner.restore_with_previous(level)?, None),
        StepKind::Undo => {
            let (_, previous) = inner.undo_with_previous()?;
            (
                Some(previous),
                inner.undo.undone_brief(&inner.project.properties),
            )
        }
        StepKind::Redo => {
            let (_, previous) = inner.redo_with_previous()?;
            (
                Some(previous),
                inner.undo.redone_brief(&inner.project.properties),
            )
        }
    };
    inner.sync_history();
    let reply = EditReply::published(base, previous.as_ref(), &inner);
    drop(inner);
    Ok(HistoryStep::Applied {
        snapshot: Box::new(reply),
        brief,
    })
}

async fn run_history_step<R: tauri::Runtime>(
    app: tauri::AppHandle<R>,
    kind: StepKind,
    expected_revision: u64,
) -> Result<HistoryStep, String> {
    // A history step can materialize checkpoints and wait for the journal.
    run_blocking(move || {
        history_step(
            app.state::<AppState>().inner(),
            app.state::<crate::ai_service::Requests>().inner(),
            kind,
            expected_revision,
        )
    })
    .await
}

/// Ctrl/Cmd+Z from the GUI.
#[tauri::command]
pub async fn history_undo<R: tauri::Runtime>(
    expected_revision: u64,
    app: tauri::AppHandle<R>,
) -> Result<HistoryStep, String> {
    run_history_step(app, StepKind::Undo, expected_revision).await
}

/// Ctrl/Cmd+Shift+Z from the GUI.
#[tauri::command]
pub async fn history_redo<R: tauri::Runtime>(
    expected_revision: u64,
    app: tauri::AppHandle<R>,
) -> Result<HistoryStep, String> {
    run_history_step(app, StepKind::Redo, expected_revision).await
}

/// A click on a History entry: move the cursor so `level` entries are applied.
#[tauri::command]
pub async fn history_jump<R: tauri::Runtime>(
    level: usize,
    expected_total: usize,
    expected_revision: u64,
    app: tauri::AppHandle<R>,
) -> Result<HistoryStep, String> {
    run_history_step(
        app,
        StepKind::Jump {
            level,
            total: expected_total,
        },
        expected_revision,
    )
    .await
}

/// One page of the history, newest first: up to `limit` (at most 64) entries
/// below level `before`, or the newest ones.
#[tauri::command]
pub async fn history_page(
    expected_revision: u64,
    before: Option<usize>,
    limit: Option<usize>,
    app: tauri::AppHandle,
) -> Result<crate::state::HistoryPage, String> {
    let limit = limit.unwrap_or(crate::state::HISTORY_PAGE);
    read_history(app, expected_revision, move |inner| {
        let read = inner
            .undo
            .capture_history_page(before, limit, &inner.project.properties)?;
        Ok((read, ()))
    })
    .await
    .map(|(page, ())| page)
}

/// The levels of the history a History view holds are not current: `known`
/// lists the entry ids it holds from level `from` upward. The reply keeps the
/// view's first `kept` levels and carries every newer one, newest first, so an
/// edit, merge, undo or redo sends only what changed.
#[tauri::command]
pub async fn history_since(
    expected_revision: u64,
    from: usize,
    known: Vec<u64>,
    app: tauri::AppHandle,
) -> Result<HistoryUpdate, String> {
    read_history(app, expected_revision, move |inner| {
        inner
            .undo
            .capture_history_since(from, &known, &inner.project.properties)
    })
    .await
    .map(|(page, kept)| HistoryUpdate { page, kept })
}

/// The newest levels of the history above those a view keeps.
#[derive(Debug, Clone, Serialize)]
pub struct HistoryUpdate {
    #[serde(flatten)]
    pub page: crate::state::HistoryPage,
    /// Levels `1..=kept` the view holds are unchanged.
    pub kept: usize,
}

/// Capture under the lock, read the journal without it, then check that the
/// history the capture saw is still the current one.
async fn read_history<T: std::marker::Send + 'static>(
    app: tauri::AppHandle,
    expected_revision: u64,
    capture: impl FnOnce(
        &AppStateInner,
    ) -> Result<(crate::state::HistoryPageRead, T), crate::state::HistoryError>
    + std::marker::Send
    + 'static,
) -> Result<(crate::state::HistoryPage, T), String> {
    let queued = std::time::Instant::now();
    run_blocking(move || {
        let started = std::time::Instant::now();
        let state = app.state::<AppState>();
        let (read, extra) = {
            let inner = state.lock_inner();
            inner.refuse_in_transaction()?;
            inner.check_revision(Some(expected_revision))?;
            check_history_page(&inner, inner.undo.total_levels())?;
            capture(&inner)?
        };
        let captured = std::time::Instant::now();
        let page = read.read()?;
        log::debug!(
            "gui: history page entries={} queue={:?} capture={:?} read={:?}",
            page.entries.len(),
            started - queued,
            captured - started,
            captured.elapsed()
        );
        let inner = state.lock_inner();
        inner.refuse_in_transaction()?;
        inner.check_revision(Some(expected_revision))?;
        check_history_page(&inner, page.total)?;
        Ok((page, extra))
    })
    .await
}

/// Where the history is kept and the space it occupies. The size is the
/// journal's own count of the bytes it wrote, so this never walks the
/// history directory and stays cheap on every revision.
#[tauri::command]
pub async fn history_info(
    expected_revision: u64,
    app: tauri::AppHandle,
) -> Result<crate::state::HistoryInfo, String> {
    run_blocking(move || {
        let state = app.state::<AppState>();
        let inner = state.lock_inner();
        inner.check_revision(Some(expected_revision))?;
        // A relocation in flight has no settled home to report yet.
        check_history_page(&inner, inner.undo.total_levels())?;
        Ok(inner.undo.history_info())
    })
    .await
}

/// Drop all but the newest `keep` entries (never one that is undone).
#[tauri::command]
pub async fn history_clear_older<R: tauri::Runtime>(
    keep: usize,
    expected_revision: u64,
    expected_total: usize,
    expected_applied: usize,
    app: tauri::AppHandle<R>,
) -> Result<HistoryClearOutcome, String> {
    run_blocking(move || {
        let state = app.state::<AppState>();
        let requests = app.state::<crate::ai_service::Requests>();
        let mut inner = state.lock_inner();
        if agent_editing(&inner, &requests) {
            return Ok(HistoryClearOutcome::Refused {
                reason: HistoryRefusal::AgentEditing,
            });
        }
        clear_confirmed_history(
            &mut inner,
            keep,
            expected_revision,
            expected_total,
            expected_applied,
        )
    })
    .await
}

fn clear_confirmed_history(
    inner: &mut AppStateInner,
    keep: usize,
    revision: u64,
    total: usize,
    applied: usize,
) -> Result<HistoryClearOutcome, String> {
    inner.refuse_in_preview()?;
    inner.refuse_in_transaction()?;
    inner.check_revision(Some(revision))?;
    check_history_page(inner, total)?;
    if applied != inner.undo.applied_level() {
        return Err("The history cursor changed. Confirm again.".into());
    }
    clear_older_history(inner, keep)
}

/// Drop older entries after making the journal current. A failed sync is
/// returned as its real error, so the panel can say why clearing did not run.
pub(crate) fn clear_older_history(
    inner: &mut AppStateInner,
    keep: usize,
) -> Result<HistoryClearOutcome, String> {
    if let Err(error) = inner.try_sync_history() {
        return Ok(HistoryClearOutcome::failed(&error));
    }
    let before = inner.undo.history_info().bytes;
    let dropped = match inner.undo.clear_older(keep) {
        Ok(dropped) => dropped,
        Err(error) => return Ok(HistoryClearOutcome::failed(&error)),
    };
    let info = inner.undo.history_info();
    Ok(HistoryClearOutcome::Cleared {
        dropped,
        freed: before.saturating_sub(info.bytes),
        info,
    })
}

#[derive(Debug, Clone, Serialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum HistoryClearOutcome {
    Cleared {
        dropped: usize,
        freed: u64,
        info: crate::state::HistoryInfo,
    },
    Refused {
        reason: HistoryRefusal,
    },
    /// The history could not be rewritten. `detail` is the operating system's
    /// text for an I/O failure, for display only.
    Failed {
        reason: crate::state::HistoryFailure,
        #[serde(skip_serializing_if = "Option::is_none")]
        detail: Option<String>,
    },
}

impl HistoryClearOutcome {
    fn failed(error: &crate::state::HistoryError) -> Self {
        Self::Failed {
            reason: error.failure(),
            detail: error.detail(),
        }
    }
}

// Off the main thread: see `crate::status_polls`.
#[tauri::command(async)]
pub fn get_undo_state(state: State<AppState>) -> UndoState {
    let inner = state.lock_inner();
    UndoState {
        can_undo: inner.undo.can_undo(),
        can_redo: inner.undo.can_redo(),
    }
}

/// Open a gesture: every edit until `end_undo_gesture` merges into one entry.
#[tauri::command]
pub fn begin_undo_gesture(scope: UndoScope, state: State<AppState>) {
    let mut inner = state.lock_inner();
    inner.undo.begin_gesture(scope);
}

/// Close one legacy nesting level without consuming owned tokens.
#[tauri::command]
pub fn end_undo_gesture(state: State<AppState>) {
    let mut inner = state.lock_inner();
    inner.undo.end_gesture();
}

/// Join the shared undo gesture with a close token scoped to this stack/document.
#[tauri::command]
pub fn begin_owned_undo_gesture(
    scope: UndoScope,
    state: State<AppState>,
) -> Result<crate::state::UndoGestureToken, String> {
    state
        .lock_inner()
        .undo
        .begin_owned_gesture(scope)
        .map_err(|error| error.to_string())
}

/// Admit a parameter interaction only against the topology it actually observed.
#[tauri::command]
pub fn begin_parameter_gesture(
    scope: UndoScope,
    expected_stamp: crate::state::ParameterTargetStamp,
    state: State<AppState>,
) -> Result<crate::state::UndoGestureToken, String> {
    let mut inner = state.lock_inner();
    super::shared::require_parameter_admission(&inner, &expected_stamp)?;
    inner
        .undo
        .begin_owned_gesture(scope)
        .map_err(|error| error.to_string())
}

/// A stale or repeated close is a harmless false; it never closes another owner.
#[tauri::command]
pub fn end_owned_undo_gesture(
    token: crate::state::UndoGestureToken,
    state: State<AppState>,
) -> bool {
    state.lock_inner().undo.end_owned_gesture(&token)
}

#[cfg(test)]
mod save_capture_tests {
    use super::*;

    #[test]
    fn clip_export_settings_preserve_source_and_reject_a_stale_dialog() {
        let source =
            "@project \"Example\" // title\n  tempo: 94 // keep\n@clip unplaced | length: 1q\n";
        let temporary = tempfile::tempdir().unwrap();
        let state = AppState::new();
        let base = {
            let mut inner = state.lock_inner();
            inner.audio.set_automatic_preload(false);
            install_clip_project(
                &mut inner,
                temporary.path().join("Source.ocp"),
                crate::state::clip_document::Candidate::parse(source.into()).unwrap(),
                true,
            )
            .unwrap();
            DocumentBase::capture(&inner)
        };
        let settings = ExportSettings {
            container: oc_dsl::ast::ExportContainer::Mp3,
            sample_rate: Some(48_000),
            ..Default::default()
        };
        let publish = |at| {
            tauri::async_runtime::block_on(clip_set_export_settings_inner(&state, at, settings))
        };
        publish(base).unwrap();
        let next = {
            let inner = state.lock_inner();
            assert_eq!(
                inner.authored.as_ref().unwrap().project.export,
                Some(settings)
            );
            assert_eq!(inner.project.properties.export, Some(settings));
            assert!(
                inner
                    .dsl_source
                    .ends_with(source.split_once("// title").unwrap().1)
            );
            assert!(inner.dsl_source.contains("// title"));
            assert!(inner.dirty);
            DocumentBase::capture(&inner)
        };
        assert!(publish(base).is_err());
        publish(next).unwrap();
        assert_eq!(state.lock_inner().revision, next.revision);
    }

    #[test]
    fn clip_save_stamps_authored_data_and_preserves_history() {
        use crate::state::clip_document::Candidate;

        let source = "// Song\r\n@project \"Example\"\r\n@clip unplaced | length: 1q\r\n";
        let temporary = tempfile::tempdir().unwrap();
        let original = temporary.path().join("Source.ocp");
        std::fs::write(&original, source).unwrap();
        let state = AppState::new();
        let edited = source.replace("Example", "Edited");
        {
            let mut inner = state.lock_inner();
            inner.audio.set_automatic_preload(false);
            install_clip_project(
                &mut inner,
                original.clone(),
                Candidate::parse(source.into()).unwrap(),
                false,
            )
            .unwrap();
            let next =
                Candidate::parse_edit(edited.clone(), &inner.authored.as_ref().unwrap().project)
                    .unwrap();
            let revision = inner.revision;
            inner
                .commit_clip(
                    next,
                    UndoEdit::new("Name", UndoScope::Project),
                    revision,
                    None,
                )
                .unwrap();
        }
        let target = temporary.path().join("Copy.ocp");
        let request = snapshot_for_save(Some(target.display().to_string()), &state).unwrap();
        let SaveDocument::Clips(document) = &request.document else {
            panic!("a clip save must capture its authored document");
        };
        assert_eq!(document.clips[0].name, "unplaced");
        let published = save_captured(request, &state).unwrap();
        assert!(published.published);
        assert!(published.snapshot.is_some());
        let header = format!("@ocp \"{}\"\r\n@project", oc_dsl::DSL_VERSION);
        let stamped = edited.replacen("@project", &header, 1);
        assert_eq!(std::fs::read_to_string(&target).unwrap(), stamped);
        assert_eq!(std::fs::read_to_string(&original).unwrap(), source);
        {
            let mut inner = state.lock_inner();
            assert_eq!(inner.dsl_source, stamped);
            assert_eq!(inner.undo.applied_level(), 1);
            assert!(!inner.dirty);
            inner.undo_step().unwrap();
            assert_eq!(inner.dsl_source, source.replacen("@project", &header, 1));
            inner.redo_step().unwrap();
            assert_eq!(inner.dsl_source, stamped);
            inner.sync_history();
        }
        drop(state);
        let reopened = AppState::new();
        let mut inner = reopened.lock_inner();
        inner.audio.set_automatic_preload(false);
        install_clip_project(
            &mut inner,
            target,
            Candidate::parse(stamped.clone()).unwrap(),
            false,
        )
        .unwrap();
        assert_eq!(inner.dsl_source, stamped);
        assert_eq!(inner.undo.applied_level(), 1);
        inner.undo_step().unwrap();
        assert_eq!(inner.dsl_source, source.replacen("@project", &header, 1));
        inner.redo_step().unwrap();
        assert_eq!(inner.dsl_source, stamped);
    }

    #[test]
    fn a_stale_headerless_clip_save_leaves_the_newer_edit_and_file_intact() {
        use crate::state::clip_document::Candidate;

        let temporary = tempfile::tempdir().unwrap();
        let path = temporary.path().join("Song.ocp");
        let source = "@project \"Before\"\n@clip unplaced | length: 1q\n";
        std::fs::write(&path, source).unwrap();
        let state = AppState::new();
        {
            let mut inner = state.lock_inner();
            inner.audio.set_automatic_preload(false);
            install_clip_project(
                &mut inner,
                path.clone(),
                Candidate::parse(source.into()).unwrap(),
                false,
            )
            .unwrap();
        }

        let request = snapshot_for_save(None, &state).unwrap();
        let edited = source.replace("Before", "After");
        {
            let mut inner = state.lock_inner();
            let next =
                Candidate::parse_edit(edited.clone(), &inner.authored.as_ref().unwrap().project)
                    .unwrap();
            let revision = inner.revision;
            inner
                .commit_clip(
                    next,
                    UndoEdit::new("Name", UndoScope::Project),
                    revision,
                    None,
                )
                .unwrap();
        }
        assert!(matches!(
            save_captured(request, &state),
            Err(ProjectError::SaveChanged { .. })
        ));
        let inner = state.lock_inner();
        assert_eq!(inner.dsl_source, edited);
        assert!(inner.project.ocp_version.is_none());
        assert_eq!(inner.undo.applied_level(), 1);
        assert!(inner.dirty);
        assert_eq!(std::fs::read_to_string(path).unwrap(), source);
    }
}

#[cfg(test)]
mod history_step_tests {
    use super::*;

    fn edited() -> AppState {
        let state = AppState::new();
        {
            let mut inner = state.lock_inner();
            let old = inner.project.clone();
            inner.project.properties.tempo = 133.0;
            resync_with_undo(
                &mut inner,
                old,
                UndoEdit::new("tempo", UndoScope::Transport),
            )
            .unwrap();
        }
        state
    }

    fn refused(step: HistoryStep) -> Option<HistoryRefusal> {
        match step {
            HistoryStep::Refused { reason } => Some(reason),
            HistoryStep::Applied { .. } => None,
        }
    }

    fn current_step(
        state: &AppState,
        requests: &crate::ai_service::Requests,
        kind: StepKind,
    ) -> Result<HistoryStep, String> {
        let revision = state.lock_inner().revision;
        history_step(state, requests, kind, revision)
    }

    #[test]
    fn background_read_skips_only_the_exact_desktop_publication() {
        let state = AppState::new();
        let mut inner = state.lock_inner();
        let base = DocumentBase::capture(&inner);
        assert!(project_if_changed(&inner, None).is_some());
        assert!(project_if_changed(&inner, Some(base)).is_none());
        inner.workspace_epoch += 1;
        assert!(project_if_changed(&inner, Some(base)).is_some());
        let saved = DocumentBase::capture(&inner);
        inner.save_epoch += 1;
        assert!(project_if_changed(&inner, Some(saved)).is_some());
        let inverse = DocumentBase::capture(&inner);
        inner.content_epoch += 1;
        let recovery = project_if_changed(&inner, Some(inverse)).unwrap();
        assert_eq!(recovery.revision, inverse.revision);
        assert_eq!(recovery.content_epoch, inner.content_epoch);
        assert!(recovery.edit_patch.is_none());
    }

    #[test]
    fn clip_source_and_history_send_sparse_publications_with_the_previous_base() {
        let source = r#"// 🎛 Opening
@clip a | length: 1q
@clip b | length: 1q
@track row
  clip: a [0 - 1]
  clip: b [1 - 2]
"#;
        let edited = source.replace("Opening", "Closing");
        let temporary = tempfile::tempdir().unwrap();
        let app = tauri::test::mock_builder()
            .manage(AppState::new())
            .manage(crate::ai_service::Requests::default())
            .build(tauri::test::mock_context(tauri::test::noop_assets()))
            .unwrap();
        let state = app.state::<AppState>();
        {
            let mut inner = state.lock_inner();
            inner.audio.set_automatic_preload(false);
            install_clip_project(
                &mut inner,
                temporary.path().join("History.ocp"),
                crate::state::clip_document::Candidate::parse(source.into()).unwrap(),
                true,
            )
            .unwrap();
        }
        let base = DocumentBase::capture(&state.lock_inner());
        let patch = serde_json::from_value(serde_json::json!({
            "base": base,
            "source_units": source.encode_utf16().count(),
            "edits": [["// 🎛 ".encode_utf16().count(), 4, "Clos"]],
        }))
        .unwrap();
        let publication = tauri::async_runtime::block_on(apply_clip_source(
            None,
            Some(patch),
            base.revision,
            &state,
        ))
        .unwrap();
        let wire = serde_json::to_value(publication).unwrap();
        assert_eq!(
            wire["edit_patch"]["base"],
            serde_json::to_value(base).unwrap()
        );
        assert_eq!(wire["authored"]["project"]["clips"], serde_json::json!([]));
        assert_eq!(wire["authored"]["project"]["tracks"], serde_json::json!([]));
        assert_eq!(wire["edit_patch"]["prefix"], "// 🎛 ".encode_utf16().count());
        assert_eq!(wire["dsl_source"], "Clos");
        for (kind, expected) in [
            (StepKind::Undo, source),
            (StepKind::Redo, edited.as_str()),
            (StepKind::Jump { level: 0, total: 1 }, source),
        ] {
            let base = DocumentBase::capture(&state.lock_inner());
            let handle = app.handle().clone();
            let reply = tauri::async_runtime::block_on(async {
                match kind {
                    StepKind::Undo => history_undo(base.revision, handle).await,
                    StepKind::Redo => history_redo(base.revision, handle).await,
                    StepKind::Jump { level, total } => {
                        history_jump(level, total, base.revision, handle).await
                    }
                }
            })
            .unwrap();
            let wire = serde_json::to_value(reply).unwrap();
            assert_eq!(wire["status"], "applied");
            let after = &wire["snapshot"];
            assert_eq!(
                after["edit_patch"]["base"],
                serde_json::to_value(base).unwrap()
            );
            assert_eq!(after["authored"]["project"]["clips"], serde_json::json!([]));
            assert_eq!(
                after["authored"]["project"]["tracks"],
                serde_json::json!([])
            );
            assert_eq!(state.lock_inner().dsl_source, expected);
        }
    }

    #[test]
    fn score_source_and_history_omit_the_unchanged_score_columns() {
        let state = AppState::new();
        let source = r#"@ocp "0.1.0"
@project "Tempo"
  tempo: 131
@preset keys
  source: soundfont
  program: 0
@track keys | preset: keys, instrument: piano/acoustic_grand
"#;
        let mut inner = state.lock_inner();
        inner.audio.set_automatic_preload(false);
        update_dsl_inner(source.into(), &mut inner).unwrap();
        let before = DocumentBase::capture(&inner);
        let edited = source.replace("131", "132");
        let (after, _) = update_dsl_inner(edited.clone(), &mut inner).unwrap();
        assert_eq!(inner.dsl_source, edited);
        let wire = serde_json::to_value(EditReply::from(after)).unwrap();
        assert!(wire.get("authored").is_none());
        assert_eq!(
            wire["edit_patch"]["base"],
            serde_json::to_value(before).unwrap()
        );
        let check_tempo = |wire: &serde_json::Value, tempo: f64| {
            let headers = wire["edit_patch"]["score"]["headers"].as_array().unwrap();
            let field = headers.iter().find(|pair| pair[0] == "properties").unwrap();
            assert_eq!(
                field[1]["Fields"]["put"],
                serde_json::json!([["tempo", {"Set": tempo}]])
            );
        };
        check_tempo(&wire, 132.0);
        assert_eq!(wire["edit_patch"]["score"]["tracks"]["length"], 1);
        assert_eq!(wire["project"]["tracks"], serde_json::json!([]));
        assert_eq!(wire["project"]["presets"], serde_json::json!([]));
        assert_eq!(wire["dsl_source"], "2");
        let before = DocumentBase::capture(&inner);
        drop(inner);
        let answer = history_step(
            &state,
            &crate::ai_service::Requests::default(),
            StepKind::Undo,
            before.revision,
        )
        .unwrap();
        let wire = serde_json::to_value(answer).unwrap();
        assert_eq!(
            wire["snapshot"]["edit_patch"]["base"],
            serde_json::to_value(before).unwrap()
        );
        check_tempo(&wire["snapshot"], 131.0);
    }

    #[test]
    fn history_uses_the_published_score_during_a_mixer_touch() {
        let state = edited();
        let mut inner = state.lock_inner();
        inner.audio.set_automatic_preload(false);
        let old_project = inner.project.clone();
        inner.project.properties.tempo = 141.0;
        inner.mixer_touch = Some(crate::state::MixerTouch {
            target: "channel".into(),
            old_project,
        });
        let published = snapshot(&inner);
        drop(inner);
        let step = current_step(
            &state,
            &crate::ai_service::Requests::default(),
            StepKind::Undo,
        )
        .unwrap();
        let expected = EditReply::between(
            DocumentBase::from_snapshot(&published),
            &published,
            snapshot(&state.lock_inner()),
        );
        assert_eq!(
            serde_json::to_value(step).unwrap()["snapshot"],
            serde_json::to_value(expected).unwrap()
        );
    }

    #[test]
    fn a_stale_gui_step_never_moves_the_current_history_cursor() {
        let state = edited();
        let requests = crate::ai_service::Requests::default();
        let revision = state.lock_inner().revision;
        history_step(&state, &requests, StepKind::Undo, revision).unwrap();
        for kind in [StepKind::Redo, StepKind::Jump { level: 1, total: 1 }] {
            assert!(history_step(&state, &requests, kind, revision).is_err());
            let inner = state.lock_inner();
            assert_eq!(inner.project.properties.tempo, 120.0);
            assert_eq!(inner.undo.applied_level(), 0);
            assert_eq!(inner.revision, revision + 1);
        }
        history_step(
            &state,
            &requests,
            StepKind::Jump { level: 1, total: 1 },
            revision + 1,
        )
        .unwrap();
        assert!(history_step(&state, &requests, StepKind::Undo, revision + 1).is_err());
        let inner = state.lock_inner();
        assert_eq!(inner.project.properties.tempo, 133.0);
        assert_eq!(inner.undo.applied_level(), 1);
        assert_eq!(inner.revision, revision + 2);
    }

    #[test]
    fn confirmed_clear_requires_the_same_document_and_history_cursor() {
        let app = tauri::test::mock_builder()
            .manage(edited())
            .manage(crate::ai_service::Requests::default())
            .build(tauri::test::mock_context(tauri::test::noop_assets()))
            .unwrap();
        let state = app.state::<AppState>();
        let (revision, current) = {
            let mut inner = state.lock_inner();
            let revision = inner.revision;
            // An external replacement can have the same number of entries.
            inner.bump_revision();
            (revision, inner.revision)
        };
        let clear = |revision, applied| {
            tauri::async_runtime::block_on(history_clear_older(
                0,
                revision,
                1,
                applied,
                app.handle().clone(),
            ))
        };
        let status = || get_undo_state(app.state::<AppState>());
        assert!(clear(revision, 1).is_err());
        assert!(clear(current, 0).is_err());
        {
            let inner = state.lock_inner();
            assert_eq!(inner.undo.total_levels(), 1);
            assert_eq!(inner.undo.applied_level(), 1);
        }
        assert!(status().can_undo);
        assert!(matches!(
            clear(current, 1).unwrap(),
            HistoryClearOutcome::Cleared { dropped: 1, .. }
        ));
        let final_status = status();
        assert!(!final_status.can_undo);
        assert!(!final_status.can_redo);
    }

    #[test]
    fn pruning_invalidates_numbered_jumps_and_pending_confirmations_without_an_edit() {
        let state = edited();
        let requests = crate::ai_service::Requests::default();
        let revision = {
            let mut inner = state.lock_inner();
            let old = inner.project.clone();
            inner.project.properties.tempo = 144.0;
            resync_with_undo(
                &mut inner,
                old,
                UndoEdit::new("another tempo", UndoScope::Transport),
            )
            .unwrap();
            let revision = inner.revision;
            assert!(matches!(
                clear_confirmed_history(&mut inner, 1, revision, 2, 2).unwrap(),
                HistoryClearOutcome::Cleared { dropped: 1, .. }
            ));
            assert_eq!(inner.revision, revision);
            assert!(clear_confirmed_history(&mut inner, 0, revision, 2, 2).is_err());
            revision
        };
        // Level zero now names the second edit's base, rather than the first.
        let jump = |total| {
            history_step(
                &state,
                &requests,
                StepKind::Jump { level: 0, total },
                revision,
            )
        };
        assert!(jump(2).is_err());
        assert_eq!(state.lock_inner().undo.applied_level(), 1);
        assert_eq!(state.lock_inner().project.properties.tempo, 144.0);
        assert!(matches!(jump(1).unwrap(), HistoryStep::Applied { .. }));
        assert_eq!(state.lock_inner().project.properties.tempo, 133.0);
    }

    #[test]
    fn the_persons_undo_waits_while_an_agent_batch_is_open() {
        let state = edited();
        let requests = crate::ai_service::Requests::default();
        state
            .begin_transaction("turn".into(), crate::state::panel_batch_owner(Some("s")))
            .unwrap();
        for kind in [
            StepKind::Undo,
            StepKind::Redo,
            StepKind::Jump { level: 0, total: 1 },
        ] {
            let step = current_step(&state, &requests, kind).unwrap();
            assert_eq!(refused(step), Some(HistoryRefusal::AgentEditing));
        }
        assert_eq!(state.lock_inner().project.properties.tempo, 133.0);
        state.rollback_transaction().unwrap();
        let step = current_step(&state, &requests, StepKind::Undo).unwrap();
        let HistoryStep::Applied { brief, .. } = step else {
            panic!("the undo runs once the batch is gone");
        };
        assert_eq!(state.lock_inner().project.properties.tempo, 120.0);
        let brief = brief.unwrap();
        assert_eq!(
            brief.changes.changes,
            vec![oc_dsl::change::Change::Tempo {
                from: 120.0,
                to: 133.0
            }]
        );
        assert_eq!(brief.cause, crate::edit_history::EditCause::Edit);
        assert_eq!(brief.author, crate::edit_history::Author::Person);
    }

    #[test]
    fn undo_and_redo_briefs_carry_the_same_typed_changes() {
        let state = edited();
        let requests = crate::ai_service::Requests::default();
        let HistoryStep::Applied { brief, .. } =
            current_step(&state, &requests, StepKind::Undo).unwrap()
        else {
            panic!("the undo runs");
        };
        let undo = brief.unwrap();
        assert_eq!(
            undo.changes.changes,
            vec![oc_dsl::change::Change::Tempo {
                from: 120.0,
                to: 133.0
            }]
        );
        let HistoryStep::Applied { brief, .. } =
            current_step(&state, &requests, StepKind::Redo).unwrap()
        else {
            panic!("the redo runs");
        };
        let redo = brief.unwrap();
        assert_eq!(redo.changes, undo.changes);
    }

    #[test]
    fn the_persons_undo_waits_while_a_turn_runs_without_a_batch() {
        let state = edited();
        let requests = crate::ai_service::Requests::default();
        let _claim = requests.claim_for("turn-1", None).unwrap().unwrap();
        let step = current_step(&state, &requests, StepKind::Undo).unwrap();
        assert_eq!(refused(step), Some(HistoryRefusal::AgentEditing));
        assert_eq!(state.lock_inner().project.properties.tempo, 133.0);
    }

    #[test]
    fn an_empty_history_answers_with_a_typed_refusal() {
        let state = AppState::new();
        let requests = crate::ai_service::Requests::default();
        let undo = current_step(&state, &requests, StepKind::Undo).unwrap();
        assert_eq!(refused(undo), Some(HistoryRefusal::NothingToUndo));
        let redo = current_step(&state, &requests, StepKind::Redo).unwrap();
        assert_eq!(refused(redo), Some(HistoryRefusal::NothingToRedo));
    }
}

#[cfg(test)]
mod project_load_order_tests {
    use super::*;
    use std::sync::{Arc, Mutex};

    #[test]
    fn document_replacement_clears_the_record_arm_and_reports_but_keeps_midi_settings() {
        use crate::midi_record::Quantise;

        let state = AppState::new();
        let mut inner = state.lock_inner();
        let replacement = inner.project.clone();
        inner.audio.recorder.armed = Some("vox".into());
        inner.audio.recorder.report = Some("Audio take".into());
        inner.audio.midi_recorder.report = Some("MIDI take".into());
        inner.audio.midi_recorder.settings.quantise = Quantise::Eighth;
        inner.audio.midi_recorder.settings.overdub = true;

        inner
            .begin_transaction("edit".into(), "owner".into())
            .unwrap();
        assert!(
            replace_project_with(&mut inner, replacement.clone(), None, false, None, false)
                .is_err()
        );
        assert_eq!(inner.audio.recorder.armed.as_deref(), Some("vox"));
        assert_eq!(
            crate::record::report_line(&inner).as_deref(),
            Some("MIDI take")
        );
        inner.commit_transaction().unwrap();

        replace_project_with(&mut inner, replacement, None, false, None, false).unwrap();
        assert!(inner.audio.recorder.armed.is_none());
        assert!(crate::record::report_line(&inner).is_none());
        let midi = crate::midi_record::view(&inner);
        assert_eq!(midi.quantise, Quantise::Eighth);
        assert!(midi.overdub);
    }

    #[test]
    fn owned_undo_late_close_cannot_close_a_replacement_documents_gesture() {
        let state = AppState::new();
        let mut inner = state.lock_inner();
        let stale = inner.undo.begin_owned_gesture(UndoScope::Project).unwrap();
        let replacement = oc_dsl::parse("@project \"Replacement\"\n").unwrap();
        replace_project_with(&mut inner, replacement, None, false, None, false).unwrap();
        assert_eq!(inner.project.name.as_deref(), Some("Replacement"));
        assert!(!inner.undo.is_in_gesture());
        let current = inner.undo.begin_owned_gesture(UndoScope::Preset).unwrap();
        assert_ne!(stale, current);
        assert!(!inner.undo.end_owned_gesture(&stale));
        assert!(inner.undo.is_in_gesture());
        assert!(inner.undo.end_owned_gesture(&current));
        assert!(!inner.undo.is_in_gesture());
    }

    #[test]
    fn project_load_order_rejects_late_open_new_and_recovery_commits() {
        for old_kind in ["open", "new", "recovery"] {
            let gate = Mutex::new(2);
            let mut project = "newest";
            let mut dirty = false;
            let result = commit_project_load(&gate, 1, || {
                project = old_kind;
                dirty = old_kind == "recovery";
                Ok::<(), ProjectError>(())
            });
            let error = result.unwrap_err();
            assert!(
                matches!(&error, ProjectError::Project { message } if message.contains("superseded")),
                "a superseded load is a plain refusal, not a lock conflict: {error:?}"
            );
            assert_eq!(project, "newest");
            assert!(
                !dirty,
                "stale recovery must not mark the newer project dirty"
            );
            commit_project_load(&gate, 2, || {
                project = "accepted";
                Ok::<(), ProjectError>(())
            })
            .unwrap();
            assert_eq!(project, "accepted");
        }
    }

    #[test]
    fn project_load_order_serializes_acceptance_with_commit() {
        let gate = Arc::new(Mutex::new(1));
        let other = gate.clone();
        let (ready_tx, ready_rx) = std::sync::mpsc::channel();
        let (done_tx, done_rx) = std::sync::mpsc::channel();
        let worker = commit_project_load(&gate, 1, || {
            let worker = std::thread::spawn(move || {
                ready_tx.send(()).unwrap();
                *other.lock().unwrap() = 2;
                done_tx.send(()).unwrap();
            });
            ready_rx.recv().unwrap();
            assert!(done_rx.try_recv().is_err());
            Ok::<_, ProjectError>(worker)
        })
        .unwrap();
        worker.join().unwrap();
        done_rx.recv().unwrap();
        assert!(commit_project_load(&gate, 1, || Ok::<(), ProjectError>(())).is_err());
        assert!(commit_project_load(&gate, 2, || Ok::<(), ProjectError>(())).is_ok());
    }
}
