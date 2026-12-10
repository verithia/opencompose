//! The app's side of guarded folders: the setting that lifts a refusal, the
//! event that reports an answer, and the plugin folders still waiting for one.
//!
//! Which folders are guarded, and whether each may be read now, is owned by
//! `oc_host::folder_access`; this module adapts it for the panels. The
//! purpose strings the system prompt shows live in the bundle's `Info.plist`.

use std::path::Path;
use std::sync::Arc;

use serde::Serialize;
use tauri::Emitter;

pub use oc_host::folder_access::{Access, GuardedArea, guarded_area, is_refusal};

/// Emitted when the user answers for a guarded folder.
pub const ACCESS_EVENT: &str = "folder_access_changed";

/// Ask about guarded plugin folders in the background instead of reading them
/// on whichever thread needs them first, report every answer to the panels,
/// and let an allowed plugin folder join the inventory. Called before
/// anything reads a plugin folder, so the first answer is heard.
pub fn watch(app: tauri::AppHandle) {
    let gate = oc_host::folder_access::gate();
    gate.set_listener(Arc::new(move |folder: &Path, access| {
        log::info!("folder access: {} is {access:?}", folder.display());
        if access == Access::Open {
            crate::plugin_inventory::folders_changed();
        }
        let _ = app.emit(ACCESS_EVENT, ());
    }));
    gate.ask_in_background();
}

/// A plugin folder that is skipped until the user allows it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct BlockedFolder {
    pub path: String,
    pub access: Access,
}

/// The plugin folders a guarded location keeps out of the inventory now.
#[tauri::command(async)]
pub fn blocked_plugin_folders() -> Vec<BlockedFolder> {
    blocked(&oc_host::plugin_search_folders(), &|folder| {
        oc_host::folder_access::gate().access(folder)
    })
}

fn blocked(
    folders: &[oc_host::PluginFolder],
    access: &dyn Fn(&Path) -> Access,
) -> Vec<BlockedFolder> {
    folders
        .iter()
        .filter_map(|folder| match access(Path::new(&folder.path)) {
            Access::Open => None,
            access => Some(BlockedFolder {
                path: folder.path.clone(),
                access,
            }),
        })
        .collect()
}

/// The pane of the system settings that lists each app's folder access.
#[cfg(target_os = "macos")]
const PRIVACY_PANE: &str =
    "x-apple.systempreferences:com.apple.preference.security?Privacy_FilesAndFolders";

/// Open the settings pane where folder access is granted. Only macOS asks for
/// folder access, so other platforms refuse.
#[tauri::command]
pub fn open_folder_privacy_settings() -> Result<(), String> {
    #[cfg(target_os = "macos")]
    {
        std::process::Command::new("open")
            .arg(PRIVACY_PANE)
            .spawn()
            .map(|_| ())
            .map_err(|error| format!("could not open the privacy settings: {error}"))
    }
    #[cfg(not(target_os = "macos"))]
    {
        Err("folder access is not a system setting on this platform".into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The prompt shows these sentences; without them it cannot say why.
    #[test]
    fn the_bundle_explains_every_guarded_folder_it_reads() {
        let plist = include_str!("../Info.plist");
        for key in [
            "NSDocumentsFolderUsageDescription",
            "NSDesktopFolderUsageDescription",
            "NSDownloadsFolderUsageDescription",
            "NSRemovableVolumesUsageDescription",
            "NSNetworkVolumesUsageDescription",
        ] {
            assert!(plist.contains(&format!("<key>{key}</key>")), "{key}");
        }
    }

    #[test]
    fn only_plugin_folders_without_access_are_reported() {
        let folders: Vec<oc_host::PluginFolder> = [
            "/Library/Audio/Plug-Ins/VST3",
            "/qa/Documents/VST3",
            "/qa/Desktop/CLAP",
        ]
        .map(|path| oc_host::PluginFolder {
            path: path.into(),
            origin: oc_host::FolderOrigin::User,
        })
        .to_vec();
        let reported = blocked(&folders, &|folder| {
            if folder.starts_with("/qa/Documents") {
                Access::Asking(GuardedArea::Documents)
            } else if folder.starts_with("/qa/Desktop") {
                Access::Refused(GuardedArea::Desktop)
            } else {
                Access::Open
            }
        });
        assert_eq!(
            reported,
            vec![
                BlockedFolder {
                    path: "/qa/Documents/VST3".into(),
                    access: Access::Asking(GuardedArea::Documents),
                },
                BlockedFolder {
                    path: "/qa/Desktop/CLAP".into(),
                    access: Access::Refused(GuardedArea::Desktop),
                },
            ]
        );
        assert_eq!(
            serde_json::to_value(&reported[0]).unwrap(),
            serde_json::json!({
                "path": "/qa/Documents/VST3",
                "access": { "state": "asking", "area": "documents" }
            })
        );
    }
}
