//! Explicit operator review. There is no automatic sweep or tool grant.
//! Candidate names come from private print receipts or verified sample pairs.
//! Each confirmation reruns discovery and binds to the reviewed file identities.
use super::super::shared::{DocumentBase, ProjectMedia, run_blocking};
use crate::{
    edit_history::{AudioPrint, journal::DetachedRows},
    project_ownership::{FileStamp, open_directory_handle, still_names_directory, withdraw_if},
    project_resources::{MAX_FILES, MAX_TOTAL_BYTES, ResourceLocks},
    state::{AppState, HistoryCursor},
};
use oc_audio::bounded_file::{BoundedRegularFile, open_regular_no_follow};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::{Path, PathBuf},
};
use tauri::Manager;

mod references;
use references::References;
#[cfg(test)]
mod tests;

const CHANGED: &str = "The project or its media changed. Review unused files again.";
const LIMIT: &str = "Media review exceeds the inspection budget. No files were removed.";

#[derive(Copy, Clone, Serialize, Deserialize, PartialEq, Eq, Debug)]
#[serde(rename_all = "snake_case")]
pub enum CleanupKind {
    Prints,
    Samples,
}

#[derive(Serialize, Debug)]
pub struct CleanupPreview {
    files: usize,
    bytes: u64,
    review: String,
}

#[derive(Serialize)]
struct Candidate {
    stamp: FileStamp,
    digest: [u8; 32],
}
#[derive(Default)]
struct Files {
    entries: BTreeMap<PathBuf, Candidate>,
    bytes: u64,
}

impl Files {
    fn insert(
        &mut self,
        relative: PathBuf,
        stamp: FileStamp,
        digest: [u8; 32],
    ) -> Result<(), String> {
        if self.entries.contains_key(&relative) {
            return Ok(());
        }
        self.bytes = self.bytes.checked_add(stamp.length).ok_or(LIMIT)?;
        if self.entries.len() >= MAX_FILES || self.bytes > MAX_TOTAL_BYTES as u64 {
            return Err(LIMIT.into());
        }
        self.entries.insert(relative, Candidate { stamp, digest });
        Ok(())
    }
}

struct Review {
    base: DocumentBase,
    cursor: HistoryCursor,
    media: ProjectMedia,
    kind: CleanupKind,
    files: Files,
    saved: Option<crate::project_ownership::FileEvidence>,
}

impl Review {
    fn preview(&self) -> Result<CleanupPreview, String> {
        let mut digest = Sha256::new();
        serde_json::to_writer(
            &mut digest,
            &(
                &self.base,
                &self.cursor,
                &self.media.path,
                self.kind,
                &self.files.entries,
            ),
        )
        .map_err(|e| e.to_string())?;
        Ok(CleanupPreview {
            files: self.files.entries.len(),
            bytes: self.files.bytes,
            review: format!("{:x}", digest.finalize()),
        })
    }

    fn scan(
        state: &AppState,
        kind: CleanupKind,
        recovery: &Path,
        sessions: &Path,
    ) -> Result<Self, String> {
        let (mut review, history, detached, source, saved) = {
            let mut inner = state.lock_inner();
            inner.refuse_in_transaction()?;
            inner.refuse_in_preview()?;
            if inner.authored.is_none() || inner.history_move.is_some() || inner.file_path.is_none()
            {
                return Err("Open a saved Clip project to review its media.".into());
            }
            let history = inner.capture_save_media()?;
            let cursor =
                HistoryCursor::captured(&inner.undo).ok_or("Project history is unavailable.")?;
            let detached = if kind == CleanupKind::Prints {
                inner.undo.abandoned_print_rows()?
            } else {
                None
            };
            (
                Self {
                    base: DocumentBase::capture(&inner),
                    cursor,
                    media: ProjectMedia::capture(&inner),
                    kind,
                    files: Files::default(),
                    saved: None,
                },
                history,
                detached,
                inner.dsl_source.clone(),
                inner.project_file.clone(),
            )
        };
        let project = review.media.path.as_deref().ok_or(CHANGED)?;
        review.media.destination_root()?;
        let root = review.media.clip_resource_root().ok_or(CHANGED)?;
        let (bytes, evidence) =
            crate::project_ownership::read_project_file(project).map_err(|_| CHANGED)?;
        if Some(&evidence.fingerprint) != saved.as_ref() {
            return Err(CHANGED.into());
        }
        let prints = detached
            .map(DetachedRows::prints)
            .transpose()
            .map_err(|e| e.to_string())?
            .unwrap_or_default();
        if kind == CleanupKind::Prints && prints.is_empty() {
            return Ok(review);
        }
        let refs = References::inspect(
            project,
            source.as_bytes(),
            &bytes,
            history,
            recovery,
            sessions,
        )?;
        match kind {
            CleanupKind::Prints => review.files.prints(&root, prints, &refs)?,
            CleanupKind::Samples => {
                if !refs.samples {
                    review.files.samples(&root)?
                }
            }
        }
        evidence.verify(project).map_err(|_| CHANGED)?;
        review.check(&state.lock_inner())?;
        review.saved = Some(evidence);
        Ok(review)
    }

    fn check(&self, inner: &crate::state::AppStateInner) -> Result<(), String> {
        inner.refuse_in_transaction()?;
        inner.refuse_in_preview()?;
        if !self.base.matches(inner)
            || inner.history_move.is_some()
            || inner.file_path != self.media.path
            || HistoryCursor::captured(&inner.undo).as_ref() != Some(&self.cursor)
            || inner.undo.is_dirty()
            || self.media.clip_resource_root().is_none()
        {
            return Err(CHANGED.into());
        }
        Ok(())
    }

    fn remove(self, state: &AppState, confirmation: &str) -> Result<CleanupPreview, String> {
        let preview = self.preview()?;
        if preview.files == 0 || preview.review != confirmation {
            return Err(CHANGED.into());
        }
        let root = self.media.clip_resource_root().ok_or(CHANGED)?;
        // Never hold the document lock while hashing a WAV or waiting for a reservation.
        let mut folders = BTreeMap::new();
        for (relative, file) in &self.files.entries {
            let path = root.path.join(relative);
            let folder = path.parent().ok_or(CHANGED)?;
            if let std::collections::btree_map::Entry::Vacant(entry) =
                folders.entry(folder.to_owned())
            {
                let pin = open_directory_handle(folder).ok_or(CHANGED)?;
                let lock = ResourceLocks::reserve_sample_directory(folder)
                    .map_err(|_| "Project media is busy.")?;
                entry.insert((pin, lock));
            }
            let current = BoundedRegularFile::open_beneath_directory(
                root.path,
                root.directory,
                relative,
                MAX_TOTAL_BYTES,
            )
            .map_err(|_| CHANGED)?;
            if FileStamp::read(current.handle()).ok() != Some(file.stamp) {
                return Err(CHANGED.into());
            }
        }
        self.saved
            .as_ref()
            .ok_or(CHANGED)?
            .verify(self.media.path.as_deref().ok_or(CHANGED)?)
            .map_err(|_| CHANGED)?;
        // Preserve the provider's manifest until all the reviewed payloads are gone.
        let index = Path::new(crate::samples::SAMPLES_SUBDIR).join(oc_sample::store::INDEX_FILE);
        let payloads = self
            .files
            .entries
            .iter()
            .filter(|(name, _)| **name != index);
        for (relative, file) in payloads.chain(self.files.entries.get_key_value(&index)) {
            let path = root.path.join(relative);
            let parent = path.parent().ok_or(CHANGED)?;
            let (pin, _) = folders.get(parent).ok_or(CHANGED)?;
            let inner = state.lock_inner();
            self.check(&inner)?;
            // Parking the file changes ctime. Require its full stamp before the
            // rename and the same identity, length and mtime on the parked name.
            withdraw_if(&path, |name| {
                self.media.clip_resource_root().is_some()
                    && still_names_directory(parent, pin)
                    && open_regular_no_follow(name)
                        .and_then(|f| FileStamp::read(&f))
                        .is_ok_and(|s| {
                            if name == path {
                                s == file.stamp
                            } else {
                                s.identity == file.stamp.identity
                                    && s.length == file.stamp.length
                                    && s.modified == file.stamp.modified
                            }
                        })
            })
            .map_err(|e| e.to_string())?;
            if !matches!(path.symlink_metadata(),Err(e) if e.kind()==std::io::ErrorKind::NotFound) {
                return Err(CHANGED.into());
            }
        }
        Ok(preview)
    }
}

impl Files {
    fn prints(
        &mut self,
        root: &oc_engine::eager::ClipResourceRoot<'_>,
        prints: Vec<AudioPrint>,
        refs: &References,
    ) -> Result<(), String> {
        let mut remaining = MAX_TOTAL_BYTES as u64;
        for p in prints {
            let relative = p.relative();
            if p.original.is_none()
                || !p.matches_size(p.bytes)
                || refs.protects(&p)
                || self.entries.contains_key(&relative)
            {
                continue;
            }
            let Ok(file) = BoundedRegularFile::open_beneath_directory(
                root.path,
                root.directory,
                &relative,
                p.bytes as usize,
            ) else {
                continue;
            };
            let stamp = FileStamp::read(file.handle()).map_err(|_| CHANGED)?;
            if Some(stamp.identity) != p.original || stamp.length != p.bytes {
                continue;
            }
            remaining = remaining.checked_sub(p.bytes).ok_or(LIMIT)?;
            let mut handle = file.handle().try_clone().map_err(|_| CHANGED)?;
            let fp = crate::project_ownership::FileFingerprint::of_handle(&mut handle, p.bytes)
                .map_err(|_| CHANGED)?;
            if fp.sha256 == p.sha256 && FileStamp::read(&handle).ok() == Some(stamp) {
                self.insert(relative, stamp, fp.sha256)?;
            }
        }
        Ok(())
    }
}

#[tauri::command]
pub async fn review_project_media<R: tauri::Runtime>(
    app: tauri::AppHandle<R>,
    kind: CleanupKind,
    confirmation: Option<String>,
) -> Result<CleanupPreview, String> {
    run_blocking(move || {
        let state = app.state::<AppState>();
        let _flush = state
            .project_flush
            .try_lock()
            .map_err(|_| "Project save in progress.")?;
        let review = Review::scan(
            &state,
            kind,
            &crate::autosave::app_root(),
            crate::ai::sessions::Store::config().root(),
        )?;
        match confirmation {
            None => review.preview(),
            Some(key) => review.remove(&state, &key),
        }
    })
    .await
}

impl Files {
    /// Only pairs with provider receipts qualify. Never recurse into a sample
    /// folder or remove an unknown file, local recording or hand-edited WAV.
    fn samples(&mut self, root: &oc_engine::eager::ClipResourceRoot<'_>) -> Result<(), String> {
        use oc_sample::store::{
            INDEX_FILE, MAX_SAMPLE_BYTES, MAX_SIDECAR_BYTES, SampleStore, is_sample_audio_path,
            sample_sidecar_path, sidecar_matches_audio,
        };
        let relative = Path::new(crate::samples::SAMPLES_SUBDIR);
        let dir = root.path.join(relative);
        let open = |path: &Path, limit| {
            BoundedRegularFile::open_beneath_directory(root.path, root.directory, path, limit)
                .map_err(|_| CHANGED)
        };
        let index = relative.join(INDEX_FILE);
        if matches!(dir.join(INDEX_FILE).symlink_metadata(),Err(e) if e.kind()==std::io::ErrorKind::NotFound)
        {
            return Ok(());
        }
        let file = open(&index, oc_sample::store::MAX_INDEX_BYTES)?;
        let stamp = FileStamp::read(file.handle()).map_err(|_| CHANGED)?;
        let bytes = file.read()?;
        let receipts = SampleStore::decode_receipts(&index, &bytes).map_err(|e| e.to_string())?;
        if receipts.is_empty() {
            return Ok(());
        }
        if receipts.len() > MAX_FILES / 2 {
            return Err(LIMIT.into());
        }
        self.insert(index, stamp, Sha256::digest(bytes).into())?;
        for receipt in receipts {
            let name = Path::new(&receipt.file);
            if name.file_name() != Some(name.as_os_str()) || !is_sample_audio_path(name) {
                return Err(CHANGED.into());
            }
            let audio = relative.join(name);
            let credit = sample_sidecar_path(&audio);
            if self.entries.contains_key(&audio) || self.entries.contains_key(&credit) {
                return Err(CHANGED.into());
            }
            let data = open(&audio, MAX_SAMPLE_BYTES)?;
            let sidecar = open(&credit, MAX_SIDECAR_BYTES)?;
            let audio_stamp = FileStamp::read(data.handle()).map_err(|_| CHANGED)?;
            let credit_stamp = FileStamp::read(sidecar.handle()).map_err(|_| CHANGED)?;
            if self.bytes.saturating_add(audio_stamp.length) > MAX_TOTAL_BYTES as u64 {
                return Err(LIMIT.into());
            }
            let bytes = data.read()?;
            let info = sidecar.read()?;
            let digest = Sha256::digest(&bytes);
            if !sidecar_matches_audio(&info, name, &bytes)
                || receipt.bytes != bytes.len() as u64
                || !receipt.sha256.eq_ignore_ascii_case(&format!("{digest:x}"))
            {
                return Err(
                    "A downloaded sample or its credit has changed. No files were removed.".into(),
                );
            }
            self.insert(audio, audio_stamp, digest.into())?;
            self.insert(credit, credit_stamp, Sha256::digest(info).into())?;
        }
        Ok(())
    }
}
