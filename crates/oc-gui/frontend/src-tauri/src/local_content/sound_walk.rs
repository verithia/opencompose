//! The sound-folder walk: instrument files and samples under one folder.
//!
//! Directories are listed through a [`DirectoryReader`], so a folder the
//! operating system holds (a consent prompt, a provider fetch) costs that
//! folder and the walk says it is waiting while it waits. A folder the user
//! refused is counted apart from one that did not answer, because only the
//! user can lift a refusal.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use super::{MAX_WALK_DEPTH, MAX_WALK_ENTRIES, SAMPLE_EXTENSIONS, extension_of};
use crate::directory_reader::{DIRECTORY_BUDGET, DirectoryReader, WAIT_NOTICE, Wait};
use crate::folder_access::{self, GuardedArea};
use crate::soundfont_store;

/// What one sound folder holds.
#[derive(Debug, Default)]
pub(super) struct WalkResult {
    pub instruments: Vec<(PathBuf, &'static str)>,
    pub samples: Vec<PathBuf>,
    /// Directories the walk gave up on because listing them did not return.
    pub unreadable: usize,
    /// Directories the operating system refused to list.
    pub refused: usize,
    /// Where the first refused directory lies, when the system guards it.
    pub refused_area: Option<GuardedArea>,
    /// The folder itself is gone. Read by its listing, never by a separate
    /// check, because a check on a guarded folder waits like a listing does.
    pub missing: bool,
}

/// What the walk tells its caller about each directory.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum WalkEvent<'a> {
    /// The directory is about to be listed.
    Reading(&'a Path),
    /// Listing it has not answered for [`WAIT_NOTICE`].
    Waiting(&'a Path),
}

/// How a directory listing ended.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(super) enum Listing {
    #[default]
    Read,
    Missing,
    Refused,
    /// Any other failure: the directory contributes nothing.
    Failed,
}

/// One directory's entries, sorted by what the walk keeps.
#[derive(Debug, Default)]
pub(super) struct ListedDirectory {
    pub outcome: Listing,
    /// Entries looked at, whatever their kind, for the walk's entry budget.
    pub visited: usize,
    pub directories: Vec<PathBuf>,
    pub instruments: Vec<(PathBuf, &'static str)>,
    pub samples: Vec<PathBuf>,
}

/// The walk's bounds.
pub(super) struct WalkLimits {
    pub max_entries: usize,
    pub budget: Duration,
    pub notice_after: Duration,
}

impl Default for WalkLimits {
    fn default() -> Self {
        Self {
            max_entries: MAX_WALK_ENTRIES,
            budget: DIRECTORY_BUDGET,
            notice_after: WAIT_NOTICE,
        }
    }
}

/// Read one directory's entries. Hidden folders are not descended into.
pub(super) fn list_directory(directory: &Path, limit: usize) -> ListedDirectory {
    let mut listed = ListedDirectory::default();
    let entries = match std::fs::read_dir(directory) {
        Ok(entries) => entries,
        Err(error) => {
            listed.outcome = if folder_access::is_refusal(&error) {
                Listing::Refused
            } else if error.kind() == std::io::ErrorKind::NotFound {
                Listing::Missing
            } else {
                Listing::Failed
            };
            return listed;
        }
    };
    for entry in entries.flatten() {
        if listed.visited == limit {
            break;
        }
        listed.visited += 1;
        let Ok(kind) = entry.file_type() else {
            continue;
        };
        let path = entry.path();
        if kind.is_dir() {
            let hidden = entry.file_name().to_string_lossy().starts_with('.');
            if !hidden {
                listed.directories.push(path);
            }
            continue;
        }
        if !kind.is_file() {
            continue;
        }
        let Some(extension) = extension_of(&path) else {
            continue;
        };
        match extension.as_str() {
            "sf2" | "sf3" if soundfont_store::has_soundfont_header(&path) => {
                let format = if extension == "sf2" { "sf2" } else { "sf3" };
                listed.instruments.push((path, format));
            }
            "sfz" => listed.instruments.push((path, "sfz")),
            other if SAMPLE_EXTENSIONS.contains(&other) => listed.samples.push(path),
            _ => {}
        }
    }
    listed
}

/// A reader that lists the way the sound walk does.
pub(super) fn sound_reader() -> DirectoryReader<ListedDirectory> {
    DirectoryReader::new("sound-walk", Arc::new(list_directory))
}

/// Walk one folder for instrument files and samples. Symlinks and hidden
/// folders are skipped, and the walk stops after [`MAX_WALK_ENTRIES`] entries
/// and after [`DIRECTORY_BUDGET`] per directory, so neither a huge library nor
/// a folder the system holds can stall the scan.
pub(super) fn walk_sounds(root: &Path, observe: &dyn Fn(WalkEvent<'_>)) -> WalkResult {
    walk_with(&mut sound_reader(), root, &WalkLimits::default(), observe)
}

pub(super) fn walk_with(
    reader: &mut DirectoryReader<ListedDirectory>,
    root: &Path,
    limits: &WalkLimits,
    observe: &dyn Fn(WalkEvent<'_>),
) -> WalkResult {
    let mut result = WalkResult::default();
    let mut remaining = limits.max_entries;
    let mut pending = vec![(root.to_path_buf(), 0usize)];
    while let Some((directory, depth)) = pending.pop() {
        observe(WalkEvent::Reading(&directory));
        let wait = Wait {
            budget: limits.budget,
            notice_after: limits.notice_after,
            notice: &|| observe(WalkEvent::Waiting(&directory)),
        };
        let Some(listed) = reader.list(&directory, remaining, &wait) else {
            // What it holds is unknown; the rest of the library still counts.
            result.unreadable += 1;
            continue;
        };
        match listed.outcome {
            Listing::Read => {}
            Listing::Missing => {
                result.missing |= depth == 0;
                continue;
            }
            Listing::Refused => {
                result.refused += 1;
                if result.refused_area.is_none() {
                    result.refused_area = folder_access::guarded_area(&directory);
                }
                continue;
            }
            Listing::Failed => continue,
        }
        remaining = remaining.saturating_sub(listed.visited);
        for directory in listed.directories {
            if depth + 1 < MAX_WALK_DEPTH {
                pending.push((directory, depth + 1));
            }
        }
        result.instruments.extend(listed.instruments);
        result.samples.extend(listed.samples);
        if remaining == 0 {
            return result;
        }
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    struct Scratch(PathBuf);

    impl Scratch {
        fn new(tag: &str) -> Self {
            let root = crate::private_fs::config_dir()
                .join(format!("sound-walk-{tag}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&root);
            std::fs::create_dir_all(&root).unwrap();
            Self(root.canonicalize().unwrap())
        }

        fn dir(&self, relative: &str) -> PathBuf {
            let path = self.0.join(relative);
            std::fs::create_dir_all(&path).unwrap();
            path
        }

        fn file(&self, relative: &str, bytes: &[u8]) -> PathBuf {
            let path = self.0.join(relative);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(&path, bytes).unwrap();
            path
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    const BANK: &[u8] = b"RIFF\0\0\0\0sfbkrest";

    fn limits(budget: Duration, notice_after: Duration) -> WalkLimits {
        WalkLimits {
            max_entries: MAX_WALK_ENTRIES,
            budget,
            notice_after,
        }
    }

    fn reader_with(
        read: impl Fn(&Path, usize) -> ListedDirectory + Send + Sync + 'static,
    ) -> DirectoryReader<ListedDirectory> {
        DirectoryReader::new("sound-walk-test", Arc::new(read))
    }

    #[test]
    fn a_huge_sound_folder_costs_a_bounded_walk() {
        let scratch = Scratch::new("bounded");
        let root = scratch.dir("Big");
        for index in 0..40 {
            scratch.file(&format!("Big/{index}.wav"), b"");
        }
        let bounded = WalkLimits {
            max_entries: 25,
            ..WalkLimits::default()
        };
        let walked = walk_with(&mut sound_reader(), &root, &bounded, &|_| {});
        assert_eq!(walked.samples.len(), 25);
    }

    #[test]
    fn a_walk_names_each_directory_before_reading_it() {
        let scratch = Scratch::new("announce");
        let root = scratch.dir("Library");
        scratch.file("Library/Strings/Piano.wav", b"");
        let announced = Mutex::new(Vec::new());
        let walked = walk_sounds(&root, &|event| {
            if let WalkEvent::Reading(directory) = event {
                announced.lock().unwrap().push(directory.to_path_buf());
            }
        });
        let announced = announced.into_inner().unwrap();
        assert_eq!(walked.samples.len(), 1);
        // The root first, then the folder under it, so a scan waiting on either
        // names the one it waits on.
        assert_eq!(announced.first(), Some(&root));
        assert!(announced.contains(&root.join("Strings")), "{announced:?}");
    }

    #[test]
    fn a_directory_that_never_answers_costs_only_itself() {
        let scratch = Scratch::new("stalled");
        let root = scratch.dir("Library");
        scratch.file("Library/First/Piano.wav", b"");
        scratch.file("Library/Second/Taken.sf2", BANK);
        let stuck = root.join("First");
        // One folder's listing call does not return; the other still counts.
        let mut reader = reader_with(move |directory, limit| {
            if directory == stuck {
                std::thread::sleep(Duration::from_secs(30));
            }
            list_directory(directory, limit)
        });
        let budget = Duration::from_millis(50);
        let walked = walk_with(&mut reader, &root, &limits(budget, budget), &|_| {});
        assert_eq!(walked.unreadable, 1);
        let names: Vec<_> = walked
            .instruments
            .iter()
            .map(|(path, _)| path.file_name().unwrap().to_string_lossy().to_string())
            .collect();
        assert_eq!(names, vec!["Taken.sf2"]);
        assert!(walked.samples.is_empty());
    }

    #[test]
    fn a_held_directory_is_reported_waiting_and_counts_once_it_answers() {
        let scratch = Scratch::new("prompted");
        let root = scratch.dir("Library");
        scratch.file("Library/Held/Piano.wav", b"");
        let held = root.join("Held");
        // Every read is held, the way a consent prompt holds each folder it is
        // asked about. A notice is decided by a wall clock, and a busy machine
        // can only make a read answer later than the fixture asked, never
        // earlier, so holding both reads past the notice announces both folders
        // every time. Holding one of them would leave the other's notice to the
        // scheduler: an unheld read of a two-entry folder occasionally misses a
        // 20 ms notice on a loaded runner and reports a wait that never happened.
        let mut reader = reader_with(|directory, limit| {
            std::thread::sleep(Duration::from_millis(150));
            list_directory(directory, limit)
        });
        let events = Mutex::new(Vec::new());
        let walked = walk_with(
            &mut reader,
            &root,
            &limits(Duration::from_secs(10), Duration::from_millis(20)),
            &|event| {
                if let WalkEvent::Waiting(directory) = event {
                    events.lock().unwrap().push(directory.to_path_buf());
                }
            },
        );
        assert_eq!(events.into_inner().unwrap(), vec![root.clone(), held]);
        assert_eq!(walked.samples.len(), 1);
        assert_eq!(walked.unreadable, 0);
    }

    #[test]
    fn a_refused_directory_is_counted_apart_from_one_that_did_not_answer() {
        let scratch = Scratch::new("refused");
        let root = scratch.dir("Library");
        scratch.file("Library/Open/Piano.wav", b"");
        scratch.dir("Library/Guarded");
        let guarded = root.join("Guarded");
        let mut reader = reader_with(move |directory, limit| {
            if directory == guarded {
                return ListedDirectory {
                    outcome: Listing::Refused,
                    ..ListedDirectory::default()
                };
            }
            list_directory(directory, limit)
        });
        let walked = walk_with(&mut reader, &root, &WalkLimits::default(), &|_| {});
        assert_eq!(walked.refused, 1);
        assert_eq!(walked.unreadable, 0);
        assert_eq!(walked.samples.len(), 1);
        assert!(!walked.missing);
    }

    #[cfg(unix)]
    #[test]
    fn a_directory_without_read_permission_is_a_refusal() {
        use std::os::unix::fs::PermissionsExt;
        let scratch = Scratch::new("mode");
        let locked = scratch.dir("Locked");
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o000)).unwrap();
        let listed = list_directory(&locked, 10);
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o755)).unwrap();
        // A process that may read anything (root in a container) is not refused.
        if listed.outcome != Listing::Read {
            assert_eq!(listed.outcome, Listing::Refused);
        }
    }

    #[test]
    fn a_missing_folder_is_known_from_its_listing() {
        let scratch = Scratch::new("missing");
        let walked = walk_sounds(&scratch.0.join("Gone"), &|_| {});
        assert!(walked.missing);
        assert_eq!(walked.refused, 0);
    }
}
