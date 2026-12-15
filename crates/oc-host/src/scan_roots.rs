//! One directory walk for every plugin format.
//!
//! The walk is a capability the caller supplies, so the GUI can reuse its
//! budgeted directory reader and the CLI/tests can use the direct reader.
//! Failures are returned as observations; they are never reduced to an empty
//! bundle list.

use std::path::{Path, PathBuf};

use crate::{
    BundleOutcome, PluginFolder, PluginFormat, RootAccess, RootFailure, RootFailureKind,
    RootObservation, ScannedBundle,
};

pub(crate) const MAX_BUNDLE_DEPTH: usize = 3;
const MAX_ENTRIES_PER_DIRECTORY: usize = 20_000;
const MAX_ENTRIES_PER_ROOT: usize = 100_000;
const MAX_DIRECTORIES_PER_ROOT: usize = 4_096;

/// How one directory list ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DirectoryOutcome {
    Read,
    Missing,
    Refused,
    TimedOut,
    Prompting,
    Failed,
    Limit,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DirectoryEntry {
    pub path: PathBuf,
    pub is_dir: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DirectoryListing {
    pub outcome: DirectoryOutcome,
    pub entries: Vec<DirectoryEntry>,
}

impl DirectoryListing {
    pub fn failed(outcome: DirectoryOutcome) -> Self {
        Self {
            outcome,
            entries: Vec::new(),
        }
    }
}

/// The only filesystem capability a plugin walk needs.
pub trait DirectoryAccess {
    fn list(&mut self, directory: &Path) -> DirectoryListing;
}

/// The CLI/engine/test default: list directly and map error kinds.
#[derive(Debug, Default, Clone, Copy)]
pub struct DirectDirectoryAccess;

impl DirectoryAccess for DirectDirectoryAccess {
    fn list(&mut self, directory: &Path) -> DirectoryListing {
        let entries = match std::fs::read_dir(directory) {
            Ok(entries) => entries,
            Err(error) => {
                let outcome = error_outcome(&error);
                return DirectoryListing::failed(outcome);
            }
        };
        let mut listed = Vec::new();
        let mut outcome = DirectoryOutcome::Read;
        for (index, entry) in entries.enumerate() {
            if index == MAX_ENTRIES_PER_DIRECTORY {
                outcome = DirectoryOutcome::Limit;
                break;
            }
            let entry = match entry {
                Ok(entry) => entry,
                Err(error) => {
                    outcome = error_outcome(&error);
                    continue;
                }
            };
            let path = entry.path();
            let is_dir = match entry.file_type() {
                Ok(kind) if kind.is_symlink() => match std::fs::metadata(&path) {
                    Ok(target) => target.is_dir(),
                    Err(error) => {
                        if error.kind() != std::io::ErrorKind::NotFound {
                            outcome = error_outcome(&error);
                        }
                        false
                    }
                },
                Ok(kind) => kind.is_dir(),
                Err(error) => {
                    outcome = error_outcome(&error);
                    false
                }
            };
            listed.push(DirectoryEntry { path, is_dir });
        }
        DirectoryListing {
            // Only a failed read_dir can prove that the root does not exist.
            outcome: if outcome == DirectoryOutcome::Missing {
                DirectoryOutcome::Failed
            } else {
                outcome
            },
            entries: listed,
        }
    }
}

fn error_outcome(error: &std::io::Error) -> DirectoryOutcome {
    match error.kind() {
        std::io::ErrorKind::PermissionDenied => DirectoryOutcome::Refused,
        std::io::ErrorKind::NotFound => DirectoryOutcome::Missing,
        std::io::ErrorKind::TimedOut => DirectoryOutcome::TimedOut,
        _ => DirectoryOutcome::Failed,
    }
}

fn failure(directory: &Path, kind: RootFailureKind) -> RootFailure {
    RootFailure {
        path: directory.display().to_string(),
        kind,
    }
}

fn failure_kind(outcome: DirectoryOutcome) -> RootFailureKind {
    match outcome {
        DirectoryOutcome::Refused => RootFailureKind::PermissionDenied,
        DirectoryOutcome::TimedOut => RootFailureKind::TimedOut,
        DirectoryOutcome::Prompting => RootFailureKind::Prompting,
        DirectoryOutcome::Missing => RootFailureKind::Missing,
        DirectoryOutcome::Read | DirectoryOutcome::Failed => RootFailureKind::Unreadable,
        DirectoryOutcome::Limit => RootFailureKind::Limit,
    }
}

fn plugin_format(path: &Path) -> Option<PluginFormat> {
    let extension = path
        .extension()
        .and_then(|value| value.to_str())
        .unwrap_or_default();
    match extension.to_ascii_lowercase().as_str() {
        "vst3" => Some(PluginFormat::Vst3),
        "clap" => Some(PluginFormat::Clap),
        "component" if cfg!(target_os = "macos") => Some(PluginFormat::Au),
        "lv2" => Some(PluginFormat::Lv2),
        _ if crate::vst2::scan::is_plugin_path(path) => Some(PluginFormat::Vst2),
        _ => None,
    }
}

/// Walk every root and return one observation per configured folder.
///
/// A bundle reachable through several roots appears in each root's observation;
/// the snapshot merge deduplicates the published entries.
pub fn walk_plugin_roots(
    roots: &[PluginFolder],
    access: &mut dyn DirectoryAccess,
) -> Vec<RootObservation> {
    roots
        .iter()
        .map(|root| walk_plugin_root(Path::new(&root.path), root.origin, access))
        .collect()
}

pub(crate) fn walk_plugin_root(
    root_path: &Path,
    origin: crate::FolderOrigin,
    access: &mut dyn DirectoryAccess,
) -> RootObservation {
    let mut pending = vec![(root_path.to_path_buf(), 0usize)];
    let mut failures = Vec::new();
    let mut bundles = Vec::new();
    let mut access_state = RootAccess::Complete;

    let mut remaining_entries = MAX_ENTRIES_PER_ROOT;
    let mut remaining_directories = MAX_DIRECTORIES_PER_ROOT;
    while let Some((directory, depth)) = pending.pop() {
        if remaining_directories == 0 || remaining_entries == 0 {
            access_state = RootAccess::Incomplete;
            failures.push(failure(&directory, RootFailureKind::Limit));
            break;
        }
        remaining_directories -= 1;
        let listing = access.list(&directory);
        match listing.outcome {
            DirectoryOutcome::Read => {}
            DirectoryOutcome::Missing if depth == 0 => {
                access_state = RootAccess::Removed;
                continue;
            }
            DirectoryOutcome::Prompting => {
                if access_state == RootAccess::Complete {
                    access_state = RootAccess::Prompting;
                }
                failures.push(failure(&directory, RootFailureKind::Prompting));
                continue;
            }
            other => {
                access_state = RootAccess::Incomplete;
                failures.push(failure(&directory, failure_kind(other)));
            }
        }

        let admitted = listing.entries.len().min(remaining_entries);
        if admitted < listing.entries.len() {
            access_state = RootAccess::Incomplete;
            failures.push(failure(&directory, RootFailureKind::Limit));
        }
        remaining_entries -= admitted;
        let has_manifest = listing.entries.iter().take(admitted).any(|entry| {
            entry
                .path
                .file_name()
                .is_some_and(|file| file == "manifest.ttl")
        });
        // LV2 also permits the search root itself to be an unpacked bundle.
        if has_manifest {
            bundles.push(ScannedBundle {
                path: crate::display_path(&directory),
                format: PluginFormat::Lv2,
                outcome: BundleOutcome::NotInspected,
                native_path: Some(directory),
            });
            continue;
        }
        for entry in listing.entries.into_iter().take(admitted) {
            if let Some(format) = plugin_format(&entry.path) {
                bundles.push(ScannedBundle {
                    path: crate::display_path(&entry.path),
                    format,
                    outcome: BundleOutcome::NotInspected,
                    native_path: Some(entry.path),
                });
            } else if entry.is_dir && depth < MAX_BUNDLE_DEPTH {
                pending.push((entry.path, depth + 1));
            }
        }
    }

    bundles.sort_by(|left, right| left.path.cmp(&right.path));
    RootObservation {
        path: crate::display_path(root_path),
        origin,
        access: access_state,
        failures,
        bundles,
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use super::*;
    use crate::FolderOrigin;

    struct Scripted {
        listings: HashMap<PathBuf, DirectoryListing>,
    }

    impl DirectoryAccess for Scripted {
        fn list(&mut self, directory: &Path) -> DirectoryListing {
            self.listings
                .get(directory)
                .cloned()
                .unwrap_or_else(|| DirectoryListing::failed(DirectoryOutcome::Missing))
        }
    }

    fn read(_path: &str, entries: &[(&str, bool)]) -> DirectoryListing {
        DirectoryListing {
            outcome: DirectoryOutcome::Read,
            entries: entries
                .iter()
                .map(|(entry, is_dir)| DirectoryEntry {
                    path: PathBuf::from(entry),
                    is_dir: *is_dir,
                })
                .collect(),
        }
    }

    fn folder(path: &str) -> PluginFolder {
        PluginFolder {
            path: path.into(),
            origin: FolderOrigin::User,
        }
    }

    #[test]
    fn a_refused_root_and_a_readable_root_are_different_observations() {
        let mut access = Scripted {
            listings: HashMap::from([
                (
                    PathBuf::from("/readable"),
                    read("/readable", &[("/readable/Keys.vst3", true)]),
                ),
                (
                    PathBuf::from("/denied"),
                    DirectoryListing::failed(DirectoryOutcome::Refused),
                ),
            ]),
        };
        let roots = [folder("/readable"), folder("/denied")];
        let observations = walk_plugin_roots(&roots, &mut access);
        assert_eq!(observations[0].access, RootAccess::Complete);
        assert_eq!(observations[0].bundles.len(), 1);
        assert_eq!(observations[1].access, RootAccess::Incomplete);
        assert_eq!(
            observations[1].failures[0].kind,
            RootFailureKind::PermissionDenied
        );
        assert!(observations[1].bundles.is_empty());
    }

    #[test]
    fn a_missing_configured_root_is_removed_not_incomplete() {
        let mut access = Scripted {
            listings: HashMap::from([(
                PathBuf::from("/gone"),
                DirectoryListing::failed(DirectoryOutcome::Missing),
            )]),
        };
        let observations = walk_plugin_roots(&[folder("/gone")], &mut access);
        assert_eq!(observations[0].access, RootAccess::Removed);
        assert!(observations[0].failures.is_empty());
    }

    #[test]
    fn a_denied_subdirectory_marks_the_root_incomplete() {
        let mut access = Scripted {
            listings: HashMap::from([
                (
                    PathBuf::from("/root"),
                    read("/root", &[("/root/vendor", true)]),
                ),
                (
                    PathBuf::from("/root/vendor"),
                    DirectoryListing::failed(DirectoryOutcome::Refused),
                ),
            ]),
        };
        let observations = walk_plugin_roots(&[folder("/root")], &mut access);
        assert_eq!(observations[0].access, RootAccess::Incomplete);
        assert_eq!(observations[0].failures[0].path, "/root/vendor");
    }

    #[test]
    fn a_prompting_root_is_named_as_waiting() {
        let mut access = Scripted {
            listings: HashMap::from([(
                PathBuf::from("/documents"),
                DirectoryListing::failed(DirectoryOutcome::Prompting),
            )]),
        };
        let observations = walk_plugin_roots(&[folder("/documents")], &mut access);
        assert_eq!(observations[0].access, RootAccess::Prompting);
        assert_eq!(observations[0].failures[0].kind, RootFailureKind::Prompting);
    }
}
