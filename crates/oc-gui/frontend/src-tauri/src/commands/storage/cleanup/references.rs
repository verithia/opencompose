//! A retained name can veto removal, never authorize it. Inspect only text
//! and journal metadata, without resolving external paths or loading devices.
use super::*;
use crate::{project_ownership::project_source_limit, state::MediaHistory};

#[derive(Default)]
pub(super) struct References {
    pub samples: bool,
    folders: BTreeSet<String>,
    inspected: usize,
    entries: usize,
}

impl References {
    pub(super) fn protects(&self, print: &AudioPrint) -> bool {
        self.folders
            .contains(&AudioPrint::directory(print.writer, print.serial))
    }

    fn record(&mut self, path: &str) {
        // Conservatively protect the whole folder, including alternate
        // separators, case variants and absolute references to the same file.
        for part in crate::edit_history::managed_folders(path) {
            if part.eq_ignore_ascii_case("samples") {
                self.samples = true;
            } else {
                self.folders.insert(part.to_ascii_lowercase());
            }
        }
    }

    fn document(&mut self, bytes: &[u8]) -> Result<(), String> {
        self.inspected = self.inspected.checked_add(bytes.len()).ok_or(LIMIT)?;
        if self.inspected > MAX_TOTAL_BYTES {
            return Err(LIMIT.into());
        }
        // Only candidate ownership matters. Skip unrelated snapshots without
        // parsing them. A Unicode escape can encode part of a managed name.
        let text = std::str::from_utf8(bytes).map_err(|_| CHANGED)?;
        let lower = text.to_ascii_lowercase();
        let relevant =
            lower.contains("\\u") || lower.contains("handoff") || lower.contains("samples");
        if !relevant {
            return Ok(());
        }
        let doc = oc_dsl::authored::parse_bytes(bytes, Default::default()).map_err(
            |_| "A retained project version could not be checked. No files were removed.",
        )?;
        crate::state::MediaHistory::visit_sources(&doc.project, |path| self.record(path));
        if self.folders.len() > MAX_FILES {
            return Err(LIMIT.into());
        }
        Ok(())
    }

    fn count_entry(&mut self) -> Result<(), String> {
        self.entries += 1;
        if self.entries > 16384 {
            return Err(LIMIT.into());
        }
        Ok(())
    }

    fn children(&mut self, dir: &Path) -> Result<Vec<PathBuf>, String> {
        match dir.symlink_metadata() {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(vec![]),
            Ok(m) if m.is_dir() && open_directory_handle(dir).is_some() => {}
            _ => return Err(CHANGED.into()),
        }
        let mut paths = Vec::new();
        for entry in fs::read_dir(dir).map_err(|_| CHANGED)? {
            self.count_entry()?;
            let entry = entry.map_err(|_| CHANGED)?;
            if entry.file_type().map_err(|_| CHANGED)?.is_symlink() {
                return Err(CHANGED.into());
            }
            paths.push(entry.path());
        }
        Ok(paths)
    }

    // Sibling Clip projects share the same relative media tree. Only read
    // immediate project files and their backups, never follow links.
    fn neighbours(&mut self, project: &Path) -> Result<(), String> {
        let dir = project.parent().ok_or(CHANGED)?;
        let pin = open_directory_handle(dir).ok_or(CHANGED)?;
        for entry in fs::read_dir(dir).map_err(|_| CHANGED)? {
            self.count_entry()?;
            let item = entry.map_err(|_| CHANGED)?;
            let path = item.path();
            if path == project {
                continue;
            }
            let owner = if path
                .extension()
                .is_some_and(|e| e.eq_ignore_ascii_case(crate::project_persist::BACKUP_SUFFIX))
            {
                path.with_extension("")
            } else {
                path
            };
            if owner
                .extension()
                .is_some_and(|e| e.eq_ignore_ascii_case("ocp"))
            {
                let file = BoundedRegularFile::open_beneath_directory(
                    dir,
                    &pin,
                    Path::new(&item.file_name()),
                    project_source_limit(),
                )
                .map_err(|_| CHANGED)?;
                self.document(&file.read()?)?;
            }
        }
        if !still_names_directory(dir, &pin) {
            return Err(CHANGED.into());
        }
        Ok(())
    }

    fn versions(&mut self, store: &Path) -> Result<(), String> {
        // A conversation can move between projects, so its current binding
        // alone cannot rule out an older version of this project.
        for workspace in self.children(store)? {
            if !workspace.is_dir()
                || matches!(
                    workspace.file_name().and_then(|s| s.to_str()),
                    Some("audition-media" | "audition-renders")
                )
            {
                continue;
            }
            for session in self.children(&workspace)? {
                if !session.is_dir() {
                    continue;
                }
                for version in self.children(&session.join("versions"))? {
                    if version.extension().is_none_or(|e| e != "ocp") {
                        continue;
                    }
                    let hash = version
                        .file_stem()
                        .and_then(|s| s.to_str())
                        .ok_or(CHANGED)?;
                    let text = crate::ai::sessions::versions::read(&session, hash)?;
                    self.document(text.as_bytes())?;
                }
            }
        }
        Ok(())
    }

    pub(super) fn inspect(
        project: &Path,
        current: &[u8],
        saved: &[u8],
        history: MediaHistory,
        recovery: &Path,
        sessions: &Path,
    ) -> Result<Self, String> {
        let mut refs = Self::default();
        for path in history.visit(|print| {
            refs.folders
                .insert(AudioPrint::directory(print.writer, print.serial));
            if refs.folders.len() > MAX_FILES {
                return Err(LIMIT.into());
            }
            Ok(())
        })? {
            refs.record(&path);
        }
        refs.document(current)?;
        if current != saved {
            refs.document(saved)?;
        }
        refs.neighbours(project)?;
        let mut check = Ok(());
        crate::autosave::visit_move_copies(recovery, project, |bytes| {
            if check.is_ok() {
                check = refs.document(bytes);
            }
        })?;
        check?;
        refs.versions(sessions)?;
        Ok(refs)
    }
}
