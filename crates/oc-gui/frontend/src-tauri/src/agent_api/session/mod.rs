//! A capability-scoped adapter on the existing listener. A terminal operation
//! never starts a provider turn or adopts a transaction it found open.
use super::{
    AppHandle, AppState, DesktopProjectNotification, Emitter, Manager, VERSION, Value, json,
    make_token,
};
use crate::project_ownership::ProjectLease;
use crate::{
    ai::sessions::{BoundProject, SessionMeta, Store},
    ai_service::Requests,
    commands,
    state::{AppStateInner, OpenSessionLock, WorkspaceChoice},
};
use oc_audio::bounded_file::{FileAccess, ReadError};
use serde::{Deserialize, Serialize};
use std::{
    io::Read,
    path::PathBuf,
    sync::{Arc, Mutex, MutexGuard},
    time::{Duration, Instant},
};

mod execution;
mod outcome;
mod panel;
mod permit;
mod policy;
mod receipt;
#[cfg(test)]
mod tests;

pub(super) use execution::{bounded_args_preview, bounded_result_preview, sanitize_error_message};
pub(crate) use panel::{DesktopSelection, desktop_requested, start_conversation};

pub(crate) const MAX_RESULT_BYTES: usize = 12 * 1024 * 1024;

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
enum Error {
    Arguments,
    Binding,
    SelectConversation,
    Stale,
    Busy,
    Unavailable,
    ApprovalRequired,
    InvalidArgs,
    InvalidDescription,
    RevisionRequired,
    NotOwner,
    NotAttached,
    WrongHost,
    SessionStore,
    NotFound,
    RequestConflict,
    ResultExpired,
    Indeterminate,
    Cancelled,
    TooLate,
    ToolFailed,
    TooLarge,
    PendingDraft,
    UiUnresponsive,
    ProjectInUse,
    SessionInUse,
    Project,
    ProjectNotFound,
    ProjectAccessDenied,
    ProjectAccessTimeout,
    ProjectUnavailable,
    SaveFailed,
    History,
    Archive,
}

impl Error {
    fn access(access: FileAccess) -> Self {
        match access {
            FileAccess::Missing => Self::ProjectNotFound,
            FileAccess::Denied => Self::ProjectAccessDenied,
            FileAccess::TimedOut => Self::ProjectAccessTimeout,
            FileAccess::Unavailable => Self::ProjectUnavailable,
        }
    }

    // Only the exit status crosses the startup boundary to ocp session start.
    fn startup_exit(self) -> i32 {
        match self {
            Self::Busy => 3,
            Self::Binding | Self::SelectConversation => 4,
            Self::Project => 5,
            Self::ProjectNotFound => 6,
            Self::ProjectAccessDenied => 7,
            Self::ProjectAccessTimeout => 8,
            Self::ProjectUnavailable => 9,
            Self::ProjectInUse => 10,
            Self::SessionInUse => 11,
            _ => 2,
        }
    }

    fn message(self) -> Option<&'static str> {
        Some(match self {
            Self::Arguments => {
                "Check the request shape, request ID, and batch size against the session contract."
            }
            Self::InvalidDescription => crate::ai::activity_description::INVALID_MESSAGE,
            Self::Archive => {
                "Use a retained audio reference from this conversation. It may have expired."
            }
            Self::ApprovalRequired => {
                "The saved conversation requires approval for this operation."
            }
            Self::Stale => "The project changed. Refresh its revision and targets before retrying.",
            Self::Unavailable => {
                "Check the session tools and schema for the available operation and fields."
            }
            _ => return None,
        })
    }

    fn reply(self) -> Value {
        if self == Self::SelectConversation {
            return json!({"ok":false,"code":Self::Binding,"hint":self});
        }
        let mut reply = json!({"ok":false,"code":self});
        if let Some(message) = self.message() {
            reply["message"] = json!(message);
        }
        reply
    }
}

type Result<T> = std::result::Result<T, Error>;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Launch {
    workspace: PathBuf,
    project: PathBuf,
    title: Option<String>,
    session: Option<String>,
    clips: bool,
    allow_edits: bool,
    proof: String,
}

pub(crate) fn launch() -> Option<Launch> {
    if std::env::args_os().nth(1).as_deref() != Some(std::ffi::OsStr::new("--session-host")) {
        return None;
    }
    let mut input = Vec::new();
    if std::io::stdin()
        .take(32769)
        .read_to_end(&mut input)
        .is_err()
        || input.len() > 32768
    {
        oc_host::exit_process(2);
    }
    Some(serde_json::from_slice(&input).unwrap_or_else(|_| oc_host::exit_process(2)))
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct Binding {
    host: String,
    workspace: PathBuf,
    project: PathBuf,
    session: String,
}

impl Binding {
    // A remembered conversation is a panel preference. Discovery can explain
    // the missing selection without opening the store or probing the filesystem.
    fn needs_selection(inner: &AppStateInner) -> bool {
        let Some(project) = inner.file_path.as_deref() else {
            return false;
        };
        inner.project_lock.is_some()
            && inner.session_lock.is_none()
            && !matches!(&inner.workspace, Some(WorkspaceChoice::Folder(root)) if !project.starts_with(root))
    }

    fn installed(host: &str, inner: &AppStateInner) -> Result<Self> {
        use sha2::{Digest, Sha256};
        let lock = inner.session_lock.as_ref().ok_or(Error::Binding)?;
        let project_lock = inner.project_lock.as_ref().ok_or(Error::Binding)?;
        let host = Sha256::new()
            .chain_update(host)
            .chain_update(lock._guard.generation().to_le_bytes())
            .chain_update(project_lock.generation().to_le_bytes())
            .finalize();
        let session = lock.id.clone();
        let project = inner.file_path.clone().ok_or(Error::Binding)?;
        let workspace = match &inner.workspace {
            Some(WorkspaceChoice::Folder(root)) => root.clone(),
            _ => project.parent().ok_or(Error::Binding)?.to_owned(),
        };
        Ok(Self {
            host: format!("{host:x}"),
            session,
            project,
            workspace,
        })
    }

    fn current(host: &str, inner: &AppStateInner) -> Result<Self> {
        Self::installed(host, inner)?.canonical()
    }

    fn canonical(mut self) -> Result<Self> {
        self.workspace = self.workspace.canonicalize().map_err(|_| Error::Binding)?;
        self.project = self.project.canonicalize().map_err(|_| Error::Binding)?;
        if !self.project.is_file() || !self.project.starts_with(&self.workspace) {
            return Err(Error::Binding);
        }
        Ok(self)
    }

    fn check(&self, host: &str, inner: &AppStateInner, store: &Store) -> Result<SessionMeta> {
        self.verify(Self::current(host, inner)?, store)
    }

    fn verify(&self, current: Self, store: &Store) -> Result<SessionMeta> {
        if self.host != current.host {
            return Err(Error::WrongHost);
        }
        if current != *self {
            return Err(Error::Binding);
        }
        let (_, meta) = store.find(&self.session).map_err(|_| Error::Binding)?;
        if meta.id != self.session
            || !store.matches_workspace(&meta, &self.workspace)
            || meta.project_path != Some(BoundProject::of(&self.project))
        {
            return Err(Error::Binding);
        }
        Ok(meta)
    }
}

#[derive(Default)]
struct Control {
    // A fresh attachment can have the same wire binding as its predecessor.
    attached: Option<Arc<Binding>>,
    workspace_pin: Option<Arc<std::fs::File>>,
    running: Option<execution::Job>,
    stopping: bool,
}

pub(super) struct Host {
    id: String,
    proof: Option<String>,
    edits: bool,
    store: Store,
    control: Mutex<Control>,
    desktop: permit::Slot,
    saved_digest: Mutex<Option<String>>,
}

impl Host {
    pub(super) fn install(app: &AppHandle, launch: Option<Launch>) {
        let host = Self::open(&app.state::<AppState>(), Store::config(), launch)
            .unwrap_or_else(|error| oc_host::exit_process(error.startup_exit()));
        app.manage(host);
    }

    fn open(state: &AppState, store: Store, launch: Option<Launch>) -> Result<Self> {
        Self::open_with(state, store, launch, ProjectLease::read)
    }

    fn open_with(
        state: &AppState,
        store: Store,
        launch: Option<Launch>,
        read: impl FnOnce(&mut ProjectLease, usize) -> std::result::Result<Vec<u8>, ReadError>,
    ) -> Result<Self> {
        let mut host = Self {
            id: make_token().map_err(|_| Error::Unavailable)?,
            proof: None,
            edits: true,
            store,
            control: Mutex::default(),
            desktop: permit::Slot::default(),
            saved_digest: Mutex::default(),
        };
        if let Some(Launch {
            workspace,
            project,
            title,
            session,
            clips,
            allow_edits,
            proof,
        }) = launch
        {
            if !clips
                || !crate::project_data::is_sha256(&proof)
                || !workspace.is_absolute()
                || !project.starts_with(&workspace)
                || !project
                    .extension()
                    .is_some_and(|ext| ext.eq_ignore_ascii_case("ocp"))
                || title.is_some() == session.is_some()
                || title
                    .as_ref()
                    .is_some_and(|s| s.trim().is_empty() || s.len() > 200)
            {
                return Err(Error::Arguments);
            }
            let access = |error: std::io::Error| Error::access(error.kind().into());
            if workspace.canonicalize().map_err(access)? != workspace
                || !workspace.metadata().map_err(access)?.is_dir()
                || project.canonicalize().map_err(access)? != project
                || !project.metadata().map_err(access)?.is_file()
            {
                return Err(Error::Arguments);
            }
            let workspace_pin = crate::project_ownership::open_directory_handle(&workspace)
                .ok_or(Error::Binding)?;
            let mut inner = state.lock_inner();
            inner.audio.set_automatic_preload(false);
            use commands::TerminalOpenError;
            let digest = commands::open_terminal_project(&mut inner, &project, clips, read)
                .map_err(|error| match error {
                    TerminalOpenError::Access(access) => Error::access(access),
                    TerminalOpenError::Project(commands::ProjectError::ProjectInUse { .. }) => {
                        Error::ProjectInUse
                    }
                    TerminalOpenError::Project(_) => Error::Project,
                })?;
            inner.workspace = Some(WorkspaceChoice::Folder(workspace));
            let session = match session {
                Some(id) => id,
                None => {
                    host.store
                        .create(
                            commands::scoped_workspace(&inner, None).as_deref(),
                            Some(&project),
                            title.as_deref(),
                            None,
                        )
                        .map_err(|_| Error::SessionStore)?
                        .id
                }
            };
            let guard = host
                .store
                .acquire_lock(&session)
                .map_err(|_| Error::SessionInUse)?;
            inner.session_lock = Some(OpenSessionLock {
                id: session,
                _guard: guard,
            });
            let binding = Binding::current(&host.id, &inner)?;
            binding.check(&host.id, &inner, &host.store)?;
            if !crate::project_ownership::still_names_directory(&binding.workspace, &workspace_pin)
            {
                return Err(Error::Binding);
            }
            let control = host.control.get_mut().map_err(|_| Error::Busy)?;
            control.workspace_pin = Some(Arc::new(workspace_pin));
            control.attached = Some(Arc::new(binding));
            host.saved_digest = Mutex::new(Some(digest));
            host.edits = allow_edits;
            host.proof = Some(proof);
        }
        Ok(host)
    }

    pub(super) fn publish_owner(&self, root: &std::path::Path) -> std::io::Result<()> {
        let Some(proof) = &self.proof else {
            return Ok(());
        };
        let binding = self
            .control
            .lock()
            .map_err(|_| std::io::ErrorKind::Other)?
            .attached
            .clone()
            .ok_or(std::io::ErrorKind::InvalidData)?;
        let owner = json!({"host":binding.host,"pid":std::process::id(),"proof":proof});
        crate::private_fs::write_atomic(
            &root.join("session-owner.json"),
            owner.to_string().as_bytes(),
        )?;
        super::record_session_owner_host(binding.host.clone());
        Ok(())
    }

    fn clear_stale_attachment(&self, state: &AppState) -> bool {
        self.clear_if_changed(|| {
            let installed = Binding::installed(&self.id, &state.lock_inner()).ok()?;
            installed.canonical().ok()
        })
    }

    fn clear_if_changed(&self, current: impl FnOnce() -> Option<Binding>) -> bool {
        // A document read can wait for a terminal writer. That writer needs
        // control at each checkpoint before it can publish or roll back.
        let Some((observed, pin)) =
            self.control.lock().ok().and_then(|control| {
                Some((control.attached.clone()?, control.workspace_pin.clone()?))
            })
        else {
            return false;
        };
        if current().as_ref() == Some(observed.as_ref())
            && crate::project_ownership::still_names_directory(&observed.workspace, &pin)
        {
            return false;
        }
        // Only the attachment inspected above can be revoked by this check.
        self.control.lock().is_ok_and(|mut control| {
            if control
                .attached
                .take_if(|live| Arc::ptr_eq(live, &observed))
                .is_none()
            {
                return false;
            }
            control.workspace_pin = None;
            true
        })
    }

    // A terminal can attach again between a switch and its notification.
    // Serialize the indicator with the current selection, including late replies.
    fn publish_attachment(&self, app: &AppHandle) {
        if let Ok(control) = self.control.lock() {
            let _ = app.emit("terminal_attachment", control.attached.is_some());
        }
    }

    #[cfg(test)]
    pub(super) fn stopping(&self) -> bool {
        self.control.lock().is_ok_and(|control| control.stopping)
    }
    pub(super) fn standalone(&self) -> bool {
        self.proof.is_some()
    }

    fn workflow(&self, inner: &AppStateInner, meta: &SessionMeta) -> Value {
        use crate::tool_registry::ToolId;
        let clips = inner.authored.is_some();
        let can = |id| policy::access(id, meta, clips, self.edits).is_ok();
        let mut guide = vec![
            if self.standalone() {
                "Standalone is already attached. Successful writes persist to disk. Only the owner should shut down the server."
            } else {
                "Desktop: attach before using tools. Work on the live document including unsaved changes. Leave saving to the user. Detach when finished."
            },
            include_str!("workflow.md"),
        ];
        if can(ToolId::ListSkills) && can(ToolId::ReadSkill) {
            guide.push("Use list_skills and read_skill for guides to the available workflow.");
        }
        if clips && can(ToolId::ProjectGet) {
            guide.push(r#"Call project_get with {"view":"summary"}, then {"view":"targets","expected_revision":R,"expected_content_epoch":E}. Page with next_offset or narrow by owner. Use the returned IDs. Changes to a shared clip affect all its placements."#);
        }
        if can(ToolId::ClipQuery) {
            guide.push("Use schema query --op events for a read example. Inspect live controls with effective_automation and inputs with incoming_routes. Use query with op overview for all intersecting placements, placements for selected intervals or events for local DSL. Find unreferenced definitions with unused_clips on project. Read the project header, sections and markers with form on project. Use declaration for one owner and its edit guards. Use preset_library to inspect a workspace project. To continue a page, echo next_cursor as cursor with next_offset as offset and the original read guards. Use range(start,end) for attacks and range(start,end,overlap) for crossing material. Put the range last. Only clips and placements accept .instrument(name).");
        }
        if can(ToolId::ClipEdit) {
            guide.push("Use schema edit --op move_range or schema edit --op transform_points.insert for a focused dry-run example. Use edit with the same selector, document_start, expected_revision and expected_content_epoch from query. To preserve unrelated edits, guard each local operation with event_base or declaration_base. For insert after an owner, pass its insert_base as declaration_base. Replace one instrument onset range with event rows in clip-local time. A clip targets all uses. To change one repeat use placement(id).pass(n), and authorize isolation with make_unique: true. For exact slices use move_range or duplicate_range. Only insert_bars and delete_bars may carry clock changes. Use make_preset_unique to isolate a sound or copy_preset to reuse one from a workspace project. To verify a placement edit, query events using transform.readback_selector from its receipt.");
        }
        if can(ToolId::TrialPrepare) && can(ToolId::TrialCompare) && can(ToolId::TrialDiscard) {
            guide.push("Use trial_prepare to stage two alternatives on one base, trial_compare to hear them at the same tap, and trial_discard to release them without a write.");
            if can(ToolId::TrialAdopt) {
                guide.push("After listening, use trial_adopt to apply one candidate as a single undoable change.");
            }
        }
        if can(ToolId::ClipOperation) {
            guide.push("For placement changes use clip_operation with placement_id, expected_revision and expected_content_epoch. Use make_unique before changing one use of a shared clip.");
        }
        if can(ToolId::ProjectExtract) {
            guide.push("Read the smallest owner with project_extract to get its source text and edit base.");
            if clips && can(ToolId::DevicesCatalog) {
                guide.push(r#"To tune an OpenSynth patch, call devices_catalog with {"preset":"bass","intent":"glide"} or an exact key. Check activity and requires, then pass its returned path to project_extract."#);
            }
        }
        if can(ToolId::ProjectValidate) {
            guide.push("Check the candidate source with project_validate at the same path.");
        }
        if can(ToolId::ProjectEdit) {
            guide.push("Use project_edit to replace a subtree. Check the resulting revision and playback_gap, then refresh the target.");
            if clips && can(ToolId::ProjectExtract) {
                guide.push(r#"Call project_edit with {"path":PATH,"dsl":REPLACEMENT,"expected_revision":R,"base":BASE}. Copy BASE from the extraction result."#);
            } else if can(ToolId::ProjectDsl) {
                guide.push("For optimistic source matching, copy the current project_dsl text into expected_dsl and supply expected_revision.");
            }
        }
        if can(ToolId::ProjectInsert) {
            guide.push(
                "Use project_insert to add top-level definitions without replacing the root.",
            );
        }
        if can(ToolId::AuditionRange) {
            guide.push("Use audition_range to hear a window. Retrieve the clip with artifact REQUEST_ID. If truncated is true, continue at next_start_s.");
        }
        if can(ToolId::RenderRange) {
            guide.push("Use render_range for untruncated workspace exports. The output parent directory must already exist. Set retain_audio to keep the mix for conversation analysis, subject to archive limits.");
        }
        if can(ToolId::AudioReferenceAttach) {
            guide.push("Use audio_reference_attach to retain a workspace reference track for this conversation.");
        }
        if can(ToolId::AudioAnalyze) {
            guide.push(
                "Pass native_reference when available or a retained source_render to audio_analyze for levels, spectrum or attacks. Check measurement_validity before using a score or band. For stereo direction, request stereo_evidence on up to four seconds. For a frequency interval, request band_window with low_hz, high_hz and duration up to 30 seconds on the original reference.",
            );
        }
        if can(ToolId::AudioCompare) {
            guide.push(
                "Pass two native_reference or retained source_render references to audio_compare.",
            );
            guide.push("Use audio_compare with blind to hear anonymous gain-matched excerpts from verified retained audio. Judge the pair to reveal its sources and gain.");
            if clips && can(ToolId::RenderRange) {
                guide.push("For timing, use one full-graph render_range with stems, float_wav and retain_audio all true. Use capture_buses for named bus outputs, capture_detectors for summed sidechain inputs, capture_stages for supported source or insert taps and retain_tracks for priority rows. Together these can request 16 sources. Compare native_reference values from retained_sources with alignment=project_clock. Check the measured lag separately from the applied shift. For two committed versions of one tap, pass revision_pair with both capture IDs in order.");
            }
        }
        let directory =
            crate::tool_registry::directory(ToolId::ALL.iter().copied().filter(|id| can(*id)));
        if !directory.is_empty() {
            let summary = format!(
                "Available operations by family. Use session schema NAME for the exact fields and limits before calling a new operation.\n{directory}"
            );
            guide.push(&summary);
            return json!(guide);
        }
        json!(guide)
    }

    fn status(&self, binding: &Binding, inner: &AppStateInner, meta: &SessionMeta) -> Value {
        let mut status = json!(binding);
        let mode = if self.standalone() {
            "standalone"
        } else {
            "desktop"
        };
        status.as_object_mut().unwrap().extend(json!({"ok":true,"version":VERSION,"protocol":1,
            "mode":mode,"revision":inner.revision,"content_epoch":inner.content_epoch,"dirty":inner.dirty,
            "clips":inner.authored.is_some(),"permission":meta.permission,"allow_edits":self.edits})
            .as_object().unwrap().clone());
        status
    }
}

#[derive(Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
enum Action {
    Discover,
    Ready {
        proof: String,
    },
    Attach {
        binding: Binding,
    },
    Detach {
        binding: Binding,
    },
    Status {
        binding: Binding,
    },
    Tools {
        binding: Binding,
    },
    Schema {
        binding: Binding,
        tool: String,
        op: Option<String>,
    },
    Invoke {
        binding: Binding,
        id: String,
        calls: Vec<policy::Call>,
        #[serde(default)]
        batch: bool,
    },
    Recent {
        binding: Binding,
    },
    Progress {
        binding: Binding,
        id: String,
    },
    Cancel {
        binding: Binding,
        id: String,
    },
    Artifact {
        binding: Binding,
        id: String,
    },
    NativeAudio {
        binding: Binding,
        id: String,
        reference: String,
        start_frame: u64,
        frame_count: usize,
    },
    PinNativeAudio {
        binding: Binding,
        references: Vec<String>,
    },
    ReleaseNativeAudio {
        binding: Binding,
        references: Vec<String>,
    },
    Shutdown {
        binding: Binding,
        proof: String,
    },
}

fn same_authority(before: &SessionMeta, after: &SessionMeta) -> bool {
    before.created == after.created
        && before.permission == after.permission
        && before.tool_surface == after.tool_surface
}

#[cfg(test)]
type FlushHook = Box<dyn FnOnce() -> Result<()>>;

#[cfg(test)]
thread_local! {
    static BEFORE_FLUSH: std::cell::Cell<Option<FlushHook>> = const { std::cell::Cell::new(None) };
}

#[derive(Debug)]
enum DispatchFailure {
    Protocol(Error),
    Tool {
        stage: &'static str,
        code: Option<String>,
        message: String,
    },
}

impl DispatchFailure {
    fn tool(stage: &'static str, code: Option<String>, message: impl Into<String>) -> Self {
        Self::Tool {
            stage,
            code,
            message: message.into(),
        }
    }
}

enum ReadyFn<'a> {
    Outcome(&'a dyn Fn(permit::Preflight) -> permit::AskOutcome),
    #[cfg(test)]
    Bool(&'a dyn Fn(permit::Preflight) -> bool),
}

impl ReadyFn<'_> {
    pub(super) fn call(&self, check: permit::Preflight) -> permit::AskOutcome {
        match self {
            Self::Outcome(f) => f(check),
            #[cfg(test)]
            Self::Bool(f) => {
                if f(check) {
                    permit::AskOutcome::Admitted
                } else {
                    permit::AskOutcome::Refused
                }
            }
        }
    }
}

struct Client<'a> {
    host: &'a Host,
    state: &'a AppState,
    requests: &'a Requests,
    dispatch: &'a dyn Fn(
        crate::tool_registry::ToolId,
        &Value,
        &str,
    )
        -> std::result::Result<crate::ai::agent_loop::Dispatched, DispatchFailure>,
    ready: ReadyFn<'a>,
    notify: &'a dyn Fn(&DesktopProjectNotification) -> bool,
    release_ui: &'a dyn Fn(),
    emit_activity: &'a dyn Fn(Value),
}

/// Explicit session route outcome so only the request that completed a clean
/// shutdown can terminate the standalone host process.
pub(super) struct RouteOutcome {
    pub(super) reply: Value,
    pub(super) should_exit: bool,
}

impl Client<'_> {
    fn check_workspace(&self, binding: &Binding) -> Result<()> {
        let pin = self
            .host
            .control
            .lock()
            .map_err(|_| Error::Busy)?
            .workspace_pin
            .clone()
            .ok_or(Error::Binding)?;
        crate::project_ownership::still_names_directory(&binding.workspace, &pin)
            .then_some(())
            .ok_or(Error::Binding)
    }

    fn validate_binding(&self, binding: &Binding) -> Result<(Binding, SessionMeta)> {
        self.check_workspace(binding)?;
        let selected = Binding::installed(&self.host.id, &self.state.lock_inner())?;
        let meta = binding.verify(selected.clone().canonical()?, &self.host.store)?;
        Ok((selected, meta))
    }

    fn check_selection(&self, selected: &Binding, inner: &AppStateInner) -> Result<()> {
        if &Binding::installed(&self.host.id, inner)? != selected {
            return Err(Error::Binding);
        }
        Ok(())
    }

    fn checked_destination(
        &self,
        binding: &Binding,
    ) -> Result<std::sync::MutexGuard<'_, Option<String>>> {
        let saved = self
            .host
            .saved_digest
            .lock()
            .map_err(|_| Error::SaveFailed)?;
        if saved.is_none() || *saved != crate::project_data::content_sha256(&binding.project) {
            return Err(Error::SaveFailed);
        }
        Ok(saved)
    }

    /// Retry a failed save only at the original, unchanged destination.
    /// A completed standalone publication is already durable and must not
    /// be repeated on exit after a file was removed or externally replaced.
    fn flush_standalone(&self, binding: &Binding) -> Result<()> {
        #[cfg(test)]
        if let Some(hook) = BEFORE_FLUSH.take() {
            hook()?;
        }
        if !self.host.standalone() || !self.state.lock_inner().dirty {
            return Ok(());
        }
        let mut saved = self.checked_destination(binding)?;
        let inner = self.state.lock_inner();
        let expected = saved.as_deref().ok_or(Error::SaveFailed)?;
        crate::project_persist::flush_terminal(self.state, inner, expected)
            .map_err(|_| Error::SaveFailed)?;
        let mut inner = self.state.lock_inner();
        *saved = Some(
            inner
                .project_file
                .as_ref()
                .ok_or(Error::SaveFailed)?
                .hex_digest(),
        );
        inner.dirty = false;
        Ok(())
    }

    #[cfg(test)]
    fn handle(&self, body: &[u8]) -> Value {
        self.handle_outcome(body).reply
    }

    fn handle_outcome(&self, body: &[u8]) -> RouteOutcome {
        let reply = if body.len() > 4 * 1024 * 1024 + 65536 {
            Err(Error::TooLarge)
        } else {
            serde_json::from_slice(body)
                .map_err(|_| Error::Arguments)
                .and_then(|action| self.route(action))
        };
        reply.unwrap_or_else(|error| RouteOutcome {
            reply: error.reply(),
            should_exit: false,
        })
    }

    fn route(&self, action: Action) -> Result<RouteOutcome> {
        if let Action::Invoke { calls, .. } = &action {
            policy::check_envelope(calls)?;
        }
        let attached = {
            let mut control = self.host.control.lock().map_err(|_| Error::Busy)?;
            if control.stopping {
                return Err(Error::Busy);
            }
            if let Some(job) = &mut control.running {
                let result = job.poll(&action);
                if result.is_ok() && matches!(action, Action::Cancel { .. }) {
                    self.host.desktop.cancel_pending();
                }
                return result.map(|reply| RouteOutcome {
                    reply,
                    should_exit: false,
                });
            }
            control.attached.clone()
        };
        let selected = {
            let inner = self.state.lock_inner();
            if matches!(action, Action::Discover)
                && !self.host.standalone()
                && Binding::needs_selection(&inner)
            {
                return Err(Error::SelectConversation);
            }
            Binding::installed(&self.host.id, &inner)?
        };
        if let Action::Shutdown { binding, proof } = &action {
            let reply = self.shutdown(binding, proof, &selected, attached.as_ref())?;
            return Ok(RouteOutcome {
                reply,
                should_exit: true,
            });
        }
        self.route_non_shutdown(action, selected, attached)
            .map(|reply| RouteOutcome {
                reply,
                should_exit: false,
            })
    }

    fn route_non_shutdown(
        &self,
        action: Action,
        selected: Binding,
        attached: Option<Arc<Binding>>,
    ) -> Result<Value> {
        // Recovery can describe the installed standalone session without
        // granting any tool access to a moved or redirected project.
        let resolved = selected.clone().canonical().and_then(|canonical| {
            if attached.as_deref() == Some(&canonical) && !matches!(action, Action::Attach { .. }) {
                self.check_workspace(&canonical)?;
            }
            Ok(canonical)
        });
        let unavailable = self.host.standalone()
            && matches!(action, Action::Discover)
            && attached.as_deref() == Some(&selected)
            && resolved.as_ref().ok() != Some(&selected);
        let current = if unavailable {
            selected.clone()
        } else {
            resolved?
        };
        let binding = match &action {
            Action::Ready { proof } if Some(proof) != self.host.proof.as_ref() => {
                return Err(Error::NotOwner);
            }
            Action::Discover | Action::Ready { .. } => current.clone(),
            Action::Attach { binding }
            | Action::Detach { binding }
            | Action::Status { binding }
            | Action::Tools { binding }
            | Action::Schema { binding, .. }
            | Action::Invoke { binding, .. }
            | Action::Recent { binding }
            | Action::Progress { binding, .. }
            | Action::Cancel { binding, .. }
            | Action::Artifact { binding, .. }
            | Action::NativeAudio { binding, .. }
            | Action::PinNativeAudio { binding, .. }
            | Action::ReleaseNativeAudio { binding, .. } => binding.clone(),
            Action::Shutdown { .. } => unreachable!(),
        };
        let meta = if unavailable {
            let (_, meta) = self
                .host
                .store
                .find(&binding.session)
                .map_err(|_| Error::Binding)?;
            if meta.id != binding.session {
                return Err(Error::Binding);
            }
            meta
        } else {
            binding.verify(current, &self.host.store)?
        };
        let attach_pin = if matches!(action, Action::Attach { .. }) && !self.host.standalone() {
            Some(Arc::new(
                crate::project_ownership::open_directory_handle(&binding.workspace)
                    .ok_or(Error::Binding)?,
            ))
        } else {
            None
        };
        let (mut control, inner) = self.recheck_document(attached.as_ref())?;
        self.check_selection(&selected, &inner)?;
        if !matches!(
            action,
            Action::Discover | Action::Ready { .. } | Action::Attach { .. }
        ) && control.attached.as_deref() != Some(&binding)
        {
            return Err(Error::NotAttached);
        }
        match action {
            Action::Discover | Action::Status { .. } | Action::Ready { .. } => {
                let mut status = self.host.status(&binding, &inner, &meta);
                status["attached"] = json!(control.attached.as_deref() == Some(&binding));
                status["project_available"] = json!(!unavailable);
                if !matches!(action, Action::Status { .. }) {
                    status["workflow"] = self.host.workflow(&inner, &meta);
                }
                Ok(status)
            }
            Action::Attach { .. } => {
                if self.host.standalone() {
                    return Err(Error::Unavailable);
                }
                control.workspace_pin = attach_pin;
                control.attached = Some(Arc::new(binding.clone()));
                let mut status = self.host.status(&binding, &inner, &meta);
                status["attached"] = json!(true);
                status["workflow"] = self.host.workflow(&inner, &meta);
                Ok(status)
            }
            Action::Detach { .. } => {
                if self.host.standalone() {
                    return Err(Error::Unavailable);
                }
                control.attached = None;
                control.workspace_pin = None;
                Ok(json!({"ok":true,"detached":true}))
            }
            Action::Shutdown { .. } => unreachable!(),
            Action::Tools { .. } | Action::Schema { .. } => {
                let (name, op) = if let Action::Schema { tool, op, .. } = action {
                    (Some(tool.replace('.', "_")), op)
                } else {
                    (None, None)
                };
                let clips = inner.authored.is_some();
                drop(inner);
                drop(control);
                policy::catalog(
                    &meta,
                    clips,
                    self.host.edits,
                    name.as_deref(),
                    op.as_deref(),
                )
            }
            Action::Recent { .. } | Action::Progress { .. } | Action::Artifact { .. } => {
                let clips = inner.authored.is_some();
                drop(inner);
                drop(control);
                let authorize = |tool| policy::access(tool, &meta, clips, self.host.edits);
                let reply = match &action {
                    Action::Recent { .. } => {
                        receipt::recent(&self.host.store, &binding, authorize)?
                    }
                    Action::Progress { id, .. } | Action::Artifact { id, .. } => {
                        let receipt = receipt::read(&self.host.store, &binding, id, authorize)?;
                        if matches!(action, Action::Artifact { .. }) {
                            self.host
                                .store
                                .terminal_artifact(&binding.session, &receipt["result"])
                                .map_err(|_| Error::Archive)?
                        } else {
                            receipt
                        }
                    }
                    _ => unreachable!(),
                };
                let (current, live_meta) = self.validate_binding(&binding)?;
                if current != selected || !same_authority(&meta, &live_meta) {
                    return Err(Error::Binding);
                }
                let (_control, inner) = self.recheck_document(attached.as_ref())?;
                self.check_selection(&selected, &inner)?;
                Ok(reply)
            }
            Action::NativeAudio {
                id,
                reference,
                start_frame,
                frame_count,
                ..
            } => {
                use std::sync::atomic::Ordering;
                if !crate::ai::agent_loop::host::valid_request_id(&id) {
                    return Err(Error::Arguments);
                }
                let clips = inner.authored.is_some();
                drop(inner);
                drop(control);
                let _claim = self.claim(&binding)?;
                let tool = self
                    .host
                    .store
                    .native_audio_tool(&binding.session, &reference)
                    .map_err(|_| Error::Archive)?;
                policy::access(tool, &meta, clips, self.host.edits)?;
                let (mut control, inner) = self.recheck_document(attached.as_ref())?;
                self.check_selection(&selected, &inner)?;
                let job = execution::Job::new(&binding, &id, 1);
                let cancel = job.cancellation();
                control.running = Some(job);
                drop(inner);
                drop(control);
                let running = NativeReadSlot(self.host);
                let result = self
                    .host
                    .store
                    .terminal_native_audio(
                        &binding.session,
                        &reference,
                        start_frame,
                        frame_count,
                        &cancel,
                    )
                    .and_then(crate::ai::sessions::native_audio::NativeAudioPage::into_artifact);
                drop(running);
                if cancel.load(Ordering::Acquire) {
                    return Err(Error::Cancelled);
                }
                let reply = result.map_err(|_| Error::Archive)?;
                let (current, live_meta) = self.validate_binding(&binding)?;
                if current != selected || !same_authority(&meta, &live_meta) {
                    return Err(Error::Binding);
                }
                policy::access(tool, &live_meta, clips, self.host.edits)?;
                let (_control, inner) = self.recheck_document(attached.as_ref())?;
                self.check_selection(&selected, &inner)?;
                Ok(reply)
            }
            Action::PinNativeAudio { ref references, .. }
            | Action::ReleaseNativeAudio { ref references, .. } => {
                if !(1..=2).contains(&references.len()) {
                    return Err(Error::Arguments);
                }
                let clips = inner.authored.is_some();
                drop(inner);
                drop(control);
                let _claim = self.claim(&binding)?;
                let (current, live_meta) = self.validate_binding(&binding)?;
                if current != selected || !same_authority(&meta, &live_meta) {
                    return Err(Error::Binding);
                }
                let (_control, inner) = self.recheck_document(attached.as_ref())?;
                self.check_selection(&selected, &inner)?;
                drop(inner);
                if matches!(action, Action::PinNativeAudio { .. }) {
                    for reference in references {
                        let tool = self
                            .host
                            .store
                            .native_audio_tool(&binding.session, reference)
                            .map_err(|_| Error::Archive)?;
                        policy::access(tool, &live_meta, clips, self.host.edits)?;
                    }
                    self.host
                        .store
                        .pin_native_audio(&binding.session, references)
                        .map_err(|_| Error::Archive)?;
                    Ok(json!({"ok":true,"pinned":references}))
                } else {
                    self.host
                        .store
                        .release_native_audio(&binding.session, references)
                        .map_err(|_| Error::Archive)?;
                    Ok(json!({"ok":true,"released":references}))
                }
            }
            Action::Cancel { .. } => Err(Error::TooLate),
            Action::Invoke {
                id, calls, batch, ..
            } => {
                let batch = batch || calls.len() > 1;
                execution::idle(&inner)?;
                let version = execution::Version::of(&inner);
                let clips = inner.authored.is_some();
                drop(inner);
                drop(control);
                let _claim = self.claim(&binding)?;
                let _session = self
                    .host
                    .store
                    .acquire_lock(&binding.session)
                    .map_err(|_| Error::Busy)?;
                // Read permission after claiming it, then check the same
                // attachment and document again after reserving the receipt.
                let (current, meta) = self.validate_binding(&binding)?;
                if current != selected {
                    return Err(Error::Binding);
                }
                let receipt = receipt::Receipt::reserve(
                    &self.host.store,
                    &binding,
                    &id,
                    &calls,
                    batch,
                    |tool| policy::access(tool, &meta, clips, self.host.edits),
                )?;
                let (mut control, inner) = self.recheck_document(attached.as_ref())?;
                self.check_selection(&selected, &inner)?;
                execution::idle(&inner)?;
                if version != execution::Version::of(&inner) {
                    return Err(Error::Stale);
                }
                drop(inner);
                if let Some(value) = receipt.completed {
                    return Ok(value);
                }
                control.running = Some(execution::Job::new(&binding, &id, calls.len()));
                drop(control);
                self.execute_and_record(
                    &binding,
                    version,
                    clips,
                    meta,
                    execution::Invocation { calls, batch },
                    receipt,
                )
            }
        }
    }

    fn shutdown(
        &self,
        binding: &Binding,
        proof: &str,
        selected: &Binding,
        attached: Option<&Arc<Binding>>,
    ) -> Result<Value> {
        if self.host.proof.as_deref() != Some(proof) {
            return Err(Error::NotOwner);
        }
        // A clean stop owns the launch binding, even when its names now
        // resolve to another file. The lock generations remain part of it.
        if binding != selected || attached.map(Arc::as_ref) != Some(binding) {
            return Err(Error::Binding);
        }
        let (mut control, inner) = self.recheck_document(attached)?;
        self.check_selection(selected, &inner)?;
        execution::idle(&inner)?;
        control.stopping = true;
        drop(inner);
        drop(control);

        let stopped = (|| {
            let _claim = self.claim(binding)?;
            let _writing = self.state.terminal_edit();
            let mut inner = self.state.lock_inner();
            self.check_selection(selected, &inner)?;
            execution::idle(&inner)?;
            if inner.dirty {
                // Inspect the destination without holding the document lock.
                drop(inner);
                self.check_workspace(binding)
                    .map_err(|_| Error::SaveFailed)?;
                let current = selected
                    .clone()
                    .canonical()
                    .map_err(|_| Error::SaveFailed)?;
                binding
                    .verify(current, &self.host.store)
                    .map_err(|_| Error::SaveFailed)?;
                inner = self.state.lock_inner();
                self.check_selection(selected, &inner)?;
                execution::idle(&inner)?;
            }
            inner.try_sync_history().map_err(|_| Error::History)?;
            drop(inner);
            self.flush_standalone(binding)
        })();
        if stopped.is_err() {
            self.host.control.lock().map_err(|_| Error::Busy)?.stopping = false;
        }
        stopped?;
        Ok(json!({"ok":true,"shutdown":true}))
    }

    fn recheck_document(
        &self,
        attached: Option<&Arc<Binding>>,
    ) -> Result<(MutexGuard<'_, Control>, MutexGuard<'_, AppStateInner>)> {
        let deadline = Instant::now() + Duration::from_millis(20);
        self.recheck_document_with(attached, || {
            if Instant::now() >= deadline {
                return false;
            }
            std::thread::sleep(Duration::from_millis(1));
            Instant::now() < deadline
        })
    }

    fn recheck_document_with(
        &self,
        attached: Option<&Arc<Binding>>,
        mut wait: impl FnMut() -> bool,
    ) -> Result<(MutexGuard<'_, Control>, MutexGuard<'_, AppStateInner>)> {
        loop {
            let control = self.recheck_attachment(attached)?;
            if let Some(inner) = self.state.try_lock_inner() {
                return Ok((control, inner));
            }
            // The standalone's maintenance threads briefly take the document
            // mutex. A terminal writer must still reach its control checkpoints.
            drop(control);
            if !self.host.standalone() || !wait() {
                return Err(Error::Busy);
            }
        }
    }

    fn recheck_attachment(
        &self,
        attached: Option<&Arc<Binding>>,
    ) -> Result<MutexGuard<'_, Control>> {
        let control = self.host.control.lock().map_err(|_| Error::Busy)?;
        if control.stopping || control.running.is_some() {
            return Err(Error::Busy);
        }
        match (&control.attached, attached) {
            (Some(live), Some(captured)) if Arc::ptr_eq(live, captured) => {}
            (None, None) => {}
            _ => return Err(Error::NotAttached),
        }
        Ok(control)
    }

    fn claim(&self, binding: &Binding) -> Result<crate::ai::agent_loop::host::Release<'_>> {
        let claim = self
            .requests
            .claim_terminal(&binding.session)
            .map_err(|_| Error::Busy)?
            .ok_or(Error::Busy)?;
        Ok(crate::ai::agent_loop::host::scopeguard(
            self.requests,
            "terminal",
            &claim.identity,
        ))
    }
}

struct NativeReadSlot<'a>(&'a Host);

impl Drop for NativeReadSlot<'_> {
    fn drop(&mut self) {
        self.0
            .control
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .running = None;
    }
}

/// A project or conversation switch invalidates the previous attachment.
/// Repainting the selected conversation preserves its lock and indicator.
pub(crate) fn conversation_changed(app: &AppHandle) {
    if let Some(host) = app.try_state::<Host>()
        && !host.standalone()
        && host.clear_stale_attachment(&app.state::<AppState>())
    {
        host.publish_attachment(app);
    }
}

/// Only the document window can reserve the editing surface. An accepted
/// command waits asynchronously, without taking the document or service lock.
#[tauri::command]
pub(crate) async fn terminal_edit_answer(
    window: tauri::WebviewWindow,
    reply: String,
    accept: bool,
) -> Option<execution::Version> {
    if window.label() != "main" {
        return None;
    }
    let mut released = window.try_state::<Host>()?.desktop.answer(&reply, accept)?;
    released.wait().await
}

pub(super) fn route(app: &AppHandle, body: &[u8]) -> RouteOutcome {
    let Some(host) = app.try_state::<Host>() else {
        return RouteOutcome {
            reply: Error::Unavailable.reply(),
            should_exit: false,
        };
    };
    let state = app.state::<AppState>();
    let permit = permit::Scope::new(&host.desktop, &state);
    let client = Client {
        host: &host,
        state: &state,
        requests: &app.state::<Requests>(),
        dispatch: &|id, args, owner| {
            super::dispatch_tool(
                app,
                super::DispatchRoute::from_tool(id),
                args,
                owner,
                &super::DispatchOptions {
                    toolsets: None,
                    install_policy: super::InstallPolicy::Panel,
                    cancel: None,
                    attach_changes: false,
                },
                crate::state::TransactionBaseMode::Close,
            )
            .map(|routed| routed.dispatched)
            .map_err(|error| {
                DispatchFailure::tool("dispatch", error.kind.map(str::to_owned), error.message)
            })
        },
        ready: ReadyFn::Outcome(&|check| {
            if host.standalone() {
                permit::AskOutcome::Admitted
            } else {
                permit.ask_outcome(check, std::time::Duration::from_secs(3), |check| {
                    app.emit_to("main", "terminal_edit_check", check).is_ok()
                })
            }
        }),
        notify: &|payload| host.standalone() || app.emit("agent_project_changed", payload).is_ok(),
        release_ui: &|| permit.release_now(),
        emit_activity: &|payload| {
            if !host.standalone() {
                let _ = app.emit(crate::commands::AUTO_SESSION_EVENT, payload);
            }
        },
    };
    let outcome = client.handle_outcome(body);
    drop(permit);
    if !host.standalone()
        && (outcome.reply["attached"] == true || outcome.reply["detached"] == true)
    {
        host.publish_attachment(app);
    }
    outcome
}
