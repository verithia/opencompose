//! Folders the operating system guards behind the user's consent.
//!
//! On macOS, Documents, Desktop, Downloads and other volumes are readable only
//! after the user answers a system prompt. The first read of such a folder
//! waits inside the system call until the prompt is answered, and a refusal
//! makes every later read fail with a permission error. The scans name these
//! folders so the panel can say a wait is the user's prompt, not a slow disk,
//! and can point a refusal at the setting that lifts it.
//!
//! The purpose strings the prompt shows live in the application bundle's
//! `Info.plist`.

use std::path::Path;

use serde::{Deserialize, Serialize};

/// A location whose first read asks the user.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GuardedArea {
    Documents,
    Desktop,
    Downloads,
    /// An external or network drive.
    Volume,
}

/// The guarded location `path` lies in, if any.
pub fn guarded_area(path: &Path) -> Option<GuardedArea> {
    let home = std::env::var_os("HOME").map(std::path::PathBuf::from);
    guarded_area_under(path, home.as_deref())
}

pub(super) fn guarded_area_under(path: &Path, home: Option<&Path>) -> Option<GuardedArea> {
    if !cfg!(target_os = "macos") {
        return None;
    }
    if let Some(home) = home
        && let Ok(relative) = path.strip_prefix(home)
    {
        let first = relative.components().next()?.as_os_str();
        return match first.to_str()? {
            "Documents" => Some(GuardedArea::Documents),
            "Desktop" => Some(GuardedArea::Desktop),
            "Downloads" => Some(GuardedArea::Downloads),
            _ => None,
        };
    }
    // `/Volumes/<name>` and below; the volume list itself is not guarded.
    let mut components = path.strip_prefix("/Volumes").ok()?.components();
    components.next().map(|_| GuardedArea::Volume)
}

/// Whether a failed directory read was a refusal rather than a missing or
/// broken folder.
pub fn is_refusal(error: &std::io::Error) -> bool {
    error.kind() == std::io::ErrorKind::PermissionDenied
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    #[cfg(target_os = "macos")]
    #[test]
    fn guarded_folders_are_named_by_where_they_lie() {
        let home = PathBuf::from("/Users/qa");
        let area = |path: &str| guarded_area_under(Path::new(path), Some(&home));
        assert_eq!(
            area("/Users/qa/Documents/MuseScore4/SoundFonts"),
            Some(GuardedArea::Documents)
        );
        assert_eq!(area("/Users/qa/Documents"), Some(GuardedArea::Documents));
        assert_eq!(area("/Users/qa/Desktop/kits"), Some(GuardedArea::Desktop));
        assert_eq!(area("/Users/qa/Downloads"), Some(GuardedArea::Downloads));
        assert_eq!(area("/Volumes/Studio/Fonts"), Some(GuardedArea::Volume));
        assert_eq!(area("/Users/qa/Music/SoundFonts"), None);
        assert_eq!(area("/Users/qa/DocumentsOld"), None);
        assert_eq!(area("/Users/qa"), None);
        assert_eq!(area("/Volumes"), None);
        assert_eq!(area("/Library/Audio/Plug-Ins/VST3"), None);
    }

    #[cfg(not(target_os = "macos"))]
    #[test]
    fn only_macos_guards_folders() {
        let home = PathBuf::from("/home/qa");
        assert_eq!(
            guarded_area_under(Path::new("/home/qa/Documents"), Some(&home)),
            None
        );
    }

    #[test]
    fn a_permission_error_is_a_refusal_and_a_missing_folder_is_not() {
        assert!(is_refusal(&std::io::Error::from(
            std::io::ErrorKind::PermissionDenied
        )));
        assert!(!is_refusal(&std::io::Error::from(
            std::io::ErrorKind::NotFound
        )));
    }
}
