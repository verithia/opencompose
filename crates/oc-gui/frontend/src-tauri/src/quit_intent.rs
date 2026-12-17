//! What the operator answered on the unsaved-changes prompt.
//!
//! Closing the window asks the panel from the panel's own close handler. Quitting
//! the application is asked from here, because the platform reaches this process
//! before the document goes. Both answers land in [`AppStateInner`] as the two
//! flags the write path reads: a discarded document never reaches the file, and
//! only an answered quit arms the last-resort write.
//!
//! [`AppStateInner`]: crate::state::AppStateInner

use tauri::Manager;

use crate::commands::shared::{ProjectSnapshot, run_blocking, snapshot};
use crate::state::{AppState, AppStateInner};

/// Event that asks the panel to show the unsaved-changes prompt for a quit.
pub const QUIT_REQUESTED: &str = "quit_requested";

/// Id of the Quit menu item this process answers itself.
#[cfg(target_os = "macos")]
pub const QUIT_MENU_ID: &str = "opencompose-quit";

/// The operator answered Don't Save: drop the document without writing it.
///
/// The recovery copies stay. The answer is about the project file, and the crash
/// net is what still holds the work if the operator changes their mind.
pub(crate) fn discard(inner: &mut AppStateInner) -> ProjectSnapshot {
    inner.dirty = false;
    inner.discard_pending = true;
    inner.discard_epoch = inner.discard_epoch.wrapping_add(1);
    inner.exit_ready = false;
    inner.autosave_at = None;
    inner.autosave_digest = 0;
    snapshot(inner)
}

/// Drop the document the operator chose not to keep.
#[tauri::command]
pub async fn discard_unsaved(app: tauri::AppHandle) -> Result<ProjectSnapshot, String> {
    run_blocking(move || discard_document(app.state::<AppState>().inner())).await
}

pub(crate) fn discard_document(state: &AppState) -> Result<ProjectSnapshot, String> {
    let mut inner = state.lock_inner();
    if recording(&inner) {
        return Err("Stop recording before discarding project changes.".into());
    }
    inner.pending_flush.retire()?;
    Ok(discard(&mut inner))
}

fn recording(inner: &AppStateInner) -> bool {
    inner.audio.recorder.recording() || inner.audio.midi_recorder.recording()
}

#[derive(serde::Serialize)]
pub(crate) struct QuitPreparation {
    pub(crate) dirty: bool,
    pub(crate) recording: bool,
}

/// Read the close decision under the same lock as recording.
pub(crate) fn prepare(state: &AppState) -> QuitPreparation {
    let inner = state.lock_inner();
    QuitPreparation {
        dirty: inner.dirty && !inner.discard_pending,
        recording: recording(&inner),
    }
}

/// Prepare the app for quitting.
#[tauri::command]
pub async fn prepare_quit(app: tauri::AppHandle) -> Result<QuitPreparation, String> {
    run_blocking(move || Ok(prepare(app.state::<AppState>().inner()))).await
}

pub(crate) fn arm_exit(inner: &mut AppStateInner) -> Result<(), String> {
    if recording(inner) {
        return Err("Stop recording before quitting.".into());
    }
    inner.exit_ready = true;
    Ok(())
}

pub(crate) fn needs_decision(inner: &AppStateInner) -> bool {
    recording(inner) || (inner.dirty && !inner.discard_pending && !inner.exit_ready)
}

/// Leave the process after the prompt was answered. Only this command arms the
/// exit write, so a discarded document is never published on the way out.
#[tauri::command]
pub async fn quit_now(app: tauri::AppHandle) -> Result<(), String> {
    run_blocking(move || {
        arm_exit(&mut app.state::<AppState>().lock_inner())?;
        app.exit(0);
        Ok(())
    })
    .await
}

// Native events must return while a worker holds the document. Route the
// decision through the panel, whose command can wait on the blocking pool.
fn exit_needs_panel(state: &AppState, code: Option<i32>) -> bool {
    // A native request carries no code. Only quit_now requests an explicit
    // desktop exit after arming the document. If a worker took the lock in
    // between, that approved exit must not wait for a second panel decision.
    state
        .try_lock_inner()
        .map_or(code != Some(0), |inner| needs_decision(&inner))
}

/// Guard native window close even if the panel has not registered its handler.
pub fn intercept_window_close(window: &tauri::Window, api: &tauri::CloseRequestApi) {
    if window.label() != "main" {
        return;
    }
    let Some(state) = window.try_state::<AppState>() else {
        return;
    };
    if exit_needs_panel(&state, None) {
        api.prevent_close();
        ask(window.app_handle());
    }
}

/// Ask the operator before an exit that would drop a take or unsaved document.
///
/// The event also arrives after the last window is destroyed, where no prompt
/// can be shown; preventing the exit there would leave the process running with
/// nothing on screen, so such an exit goes ahead and writes nothing.
pub fn intercept_exit(app: &tauri::AppHandle, code: Option<i32>, api: &tauri::ExitRequestApi) {
    let Some(state) = app.try_state::<AppState>() else {
        return;
    };
    if app.get_webview_window("main").is_none() {
        return;
    }
    if exit_needs_panel(&state, code) {
        api.prevent_exit();
        ask(app);
    }
}

/// Pass the Quit menu through the same decision as the panel's close handler.
#[cfg(target_os = "macos")]
pub fn request(app: &tauri::AppHandle) {
    // A real close request also works before the webview has registered
    // its listeners. Once mounted, the panel checks pending text drafts.
    if let Some(window) = app.get_webview_window("main")
        && let Err(error) = window.close()
    {
        log::warn!("quit: could not request window close: {error}");
        ask(app);
    }
}

fn ask(app: &tauri::AppHandle) {
    use tauri::Emitter;
    if let Err(error) = app.emit(QUIT_REQUESTED, ()) {
        log::warn!("quit: the panel could not be asked: {error}");
    }
}

/// Replace the system Quit item, which runs the platform's own terminate and
/// never reaches this process, with one the panel answers.
///
/// Every step that fails leaves the system item in place: a quit that does not
/// ask is still a quit, and it does not write a discarded document.
#[cfg(target_os = "macos")]
pub fn install_quit_item(app: &tauri::App) {
    use tauri::menu::{MenuItem, MenuItemKind};

    let Some(MenuItemKind::Submenu(app_menu)) = app
        .menu()
        .and_then(|menu| menu.items().ok())
        .and_then(|items| items.into_iter().next())
    else {
        log::warn!("quit: no application menu; the system Quit item stays");
        return;
    };
    let system = app_menu.items().ok().and_then(|items| {
        items.into_iter().find_map(|item| match item {
            MenuItemKind::Predefined(item)
                if item.text().is_ok_and(|text| text.starts_with("Quit ")) =>
            {
                Some(item)
            }
            _ => None,
        })
    });
    let Some(system) = system else {
        log::warn!("quit: no system Quit item to replace");
        return;
    };
    let quit = match MenuItem::with_id(
        app,
        QUIT_MENU_ID,
        format!("Quit {}", app.package_info().name),
        true,
        Some("CmdOrCtrl+Q"),
    ) {
        Ok(item) => item,
        Err(error) => {
            log::warn!("quit: no Quit item: {error}");
            return;
        }
    };
    if let Err(error) = app_menu.remove(&system) {
        log::warn!("quit: the system Quit item stays: {error}");
        return;
    }
    if let Err(error) = app_menu.append(&quit) {
        log::warn!("quit: the Quit item was not added: {error}");
        // Leaving the menu without a Quit item would be a worse outcome than
        // the system behaviour, so put the item that was removed back.
        if app_menu.append(&system).is_err() {
            log::warn!("quit: the system Quit item could not be restored");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn native_close_and_quit_defer_a_busy_document_without_waiting() {
        let state = AppState::new();
        let mut inner = state.lock_inner();
        inner.dirty = true;
        std::thread::scope(|scope| {
            let (tx, rx) = std::sync::mpsc::channel();
            let state = &state;
            scope.spawn(move || {
                tx.send((
                    exit_needs_panel(state, None),
                    exit_needs_panel(state, Some(1)),
                    exit_needs_panel(state, Some(0)),
                ))
                .unwrap();
            });
            let result = rx.recv_timeout(std::time::Duration::from_secs(2));
            drop(inner);
            assert_eq!(result.unwrap(), (true, true, false));
        });

        assert!(exit_needs_panel(&state, Some(0)));
        assert!(exit_needs_panel(&state, None));
        assert!(prepare(&state).dirty);
        assert!(!state.lock_inner().exit_ready);
        arm_exit(&mut state.lock_inner()).unwrap();
        assert!(!exit_needs_panel(&state, None));
    }
}
