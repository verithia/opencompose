//! Explicit desktop conversation selection. Simply displaying the panel or
//! reopening a transcript never creates a session.
use super::{
    AppHandle, AppState, Deserialize, Host, Manager, OpenSessionLock, PathBuf, Requests,
    SessionMeta, commands, execution,
};
use crate::ai::sessions::{SessionError, SessionErrorKind};

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct DesktopSelection {
    pub(super) project: Option<PathBuf>,
    pub(super) workspace: Option<PathBuf>,
    pub(super) revision: u64,
    pub(super) previous: Option<String>,
    pub(super) restoring: Option<String>,
    pub(super) turn_active: bool,
}

pub(crate) fn desktop_requested(app: &AppHandle) -> bool {
    app.state::<crate::startup::RunMode>().is_desktop()
        && std::env::var_os("OPENCOMPOSE_SESSION_ATTACH").as_deref()
            == Some(std::ffi::OsStr::new("1"))
}

pub(crate) fn start_conversation(
    app: &AppHandle,
    selection: DesktopSelection,
) -> Result<Option<SessionMeta>, SessionError> {
    if !desktop_requested(app) {
        return Ok(None);
    }
    let host = app.try_state::<Host>().ok_or_else(|| {
        SessionError::new(
            SessionErrorKind::SessionStore,
            "Terminal access is unavailable in this profile.",
        )
    })?;
    let meta = host.start_panel(
        &app.state::<AppState>(),
        &app.state::<Requests>(),
        selection,
    )?;
    host.publish_attachment(app);
    Ok(meta)
}

impl Host {
    pub(super) fn start_panel(
        &self,
        state: &AppState,
        requests: &Requests,
        selection: DesktopSelection,
    ) -> Result<Option<SessionMeta>, SessionError> {
        let busy = || {
            SessionError::new(
                SessionErrorKind::Busy,
                "Wait for the current operation before starting a new conversation.",
            )
        };
        let conflict = || {
            SessionError::new(
                SessionErrorKind::Conflict,
                "The project or conversation changed. Check the open project and try again.",
            )
        };
        if self.standalone() || selection.turn_active {
            return Err(busy());
        }
        let mut control = self.control.lock().map_err(|_| busy())?;
        if control.running.is_some() || control.stopping {
            return Err(busy());
        }
        let slot = "panel-new-conversation";
        let claim = requests.claim_internal(slot)?.ok_or_else(busy)?;
        let _claim = crate::ai::agent_loop::host::scopeguard(requests, slot, &claim.identity);
        let mut inner = state.lock_inner();
        execution::idle(&inner).map_err(|_| busy())?;
        // An automatic restore can acquire its lock before its reply reaches
        // the panel. A blank view alone grants no right to replace another id.
        let selected = inner.session_lock.as_ref().map(|lock| &lock.id);
        let restored = selection
            .restoring
            .as_ref()
            .is_some_and(|id| selected == Some(id));
        if inner.file_path != selection.project
            || inner.revision != selection.revision
            || (selected != selection.previous.as_ref() && !restored)
        {
            return Err(conflict());
        }
        // An untitled document cannot be a terminal binding. A successful
        // switch still releases the previous conversation on this desktop.
        let Some(project) = &inner.file_path else {
            inner.session_lock = None;
            control.attached = None;
            return Ok(None);
        };
        let project = project.canonicalize().map_err(|_| conflict())?;
        let workspace = commands::scoped_workspace(&inner, None)
            .and_then(|path| path.canonicalize().ok())
            .ok_or_else(conflict)?;
        if inner.project_lock.is_none()
            || !project.is_file()
            || !project.starts_with(&workspace)
            || selection
                .workspace
                .is_some_and(|path| path.canonicalize().ok().as_ref() != Some(&workspace))
        {
            return Err(SessionError::new(
                SessionErrorKind::Conflict,
                "Choose the workspace that contains the saved project before starting a terminal conversation.",
            ));
        }
        // Keep the previous selection until both creation and locking succeed.
        // The new record has no parent, provider, message or model turn.
        let meta = self
            .store
            .create(Some(&workspace), Some(&project), None, None)?;
        let guard = self.store.acquire_lock(&meta.id)?;
        inner.session_lock = Some(OpenSessionLock {
            id: meta.id.clone(),
            _guard: guard,
        });
        control.attached = None;
        Ok(Some(meta))
    }
}
