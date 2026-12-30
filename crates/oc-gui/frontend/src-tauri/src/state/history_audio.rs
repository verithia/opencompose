//! Forward history can reintroduce a derived WAV after an arbitrary time.
//! Verify its journaled identity without the document mutex or a PCM copy.

use super::{AppState, AppStateInner, HistoryCursor};
use crate::{
    commands::{DocumentBase, shared::ProjectMedia},
    edit_history::{AudioPrint, Author},
    project_ownership::{FileFingerprint, FileStamp},
    project_resources::{MAX_FILES, MAX_TOTAL_BYTES},
};
use oc_audio::bounded_file::BoundedRegularFile;
use std::sync::MutexGuard;

impl AppStateInner {
    /// The operator can traverse the whole history. Tools can step only
    /// through their own changes, including provisional edits in their batch.
    pub(crate) fn check_tool_history(&mut self, undo: bool, author: &Author) -> Result<(), String> {
        self.refuse_in_preview()?;
        if let Some(batch) = &self.transaction {
            if Author::from_caller(&batch.owner) != *author {
                return Err("Another editor owns the active transaction.".into());
            }
            if !undo {
                return Err("commit or roll back the active transaction before redo".into());
            }
            if self.authored.is_some() && !batch.clip_steps.is_empty() {
                return Ok(());
            }
        }
        self.ensure_history_window(undo)?;
        let entry = if undo {
            let skipped = self.transaction.as_ref().map_or(0, |t| t.clip_undos);
            self.undo.undo.iter().rev().nth(skipped)
        } else {
            self.undo.redo.last()
        };
        if entry.is_some_and(|e| &e.author != author) {
            return Err("The next history step belongs to another editor. Read the current project and rebase the edit.".into());
        }
        Ok(())
    }
}

impl AppState {
    pub(crate) fn verify_forward_history<'a>(
        &'a self,
        inner: MutexGuard<'a, AppStateInner>,
        level: usize,
    ) -> Result<MutexGuard<'a, AppStateInner>, String> {
        let applied = inner.undo.applied_level();
        if inner.authored.is_none() || level <= applied || !inner.undo.can_redo() {
            return Ok(inner);
        }
        inner.refuse_in_preview()?;
        inner.refuse_in_transaction()?;
        let (live, cold) = inner.undo.forward_prints(level)?;
        if live.is_empty() && cold.is_none() {
            return Ok(inner);
        }
        let base = DocumentBase::capture(&inner);
        let cursor = HistoryCursor::current(&inner.undo);
        let media = ProjectMedia::capture(&inner);
        drop(inner);
        let mut prints = live;
        if let Some(range) = cold {
            if range.byte_len() > MAX_TOTAL_BYTES as u64 {
                return Err("Choose a shorter history jump to verify generated audio.".into());
            }
            for row in range.media() {
                let (more, _) = row.map_err(|e| e.to_string())?;
                if prints.len().saturating_add(more.len()) > MAX_FILES {
                    return Err("Too many generated files in this history jump.".into());
                }
                prints.extend(more);
            }
        }
        let verified = verify_prints(&media, &prints)?;
        let inner = self.lock_inner();
        if base != DocumentBase::capture(&inner)
            || cursor != HistoryCursor::current(&inner.undo)
            || inner.history_move.is_some()
        {
            return Err("History changed during audio verification. Refresh and retry.".into());
        }
        inner.refuse_in_transaction()?;
        inner.refuse_in_preview()?;
        if !verified.is_empty() {
            let root = media
                .clip_resource_root()
                .ok_or("The project folder changed.")?;
            for (print, stamp) in prints.iter().zip(verified) {
                let file = open_print(root.path, root.directory, print)?;
                if FileStamp::read(file.handle()).ok() != Some(stamp) {
                    return Err("Generated audio changed during verification.".into());
                }
            }
        }
        Ok(inner)
    }
}

fn open_print(
    root: &std::path::Path,
    directory: &std::fs::File,
    print: &AudioPrint,
) -> Result<BoundedRegularFile, String> {
    let path = print.relative();
    BoundedRegularFile::open_beneath_directory(
        root,
        directory,
        &path,
        (AudioPrint::MAX_PCM_BYTES + 1024) as usize,
    )
    .map_err(|_| {
        format!(
            "Restore the original generated audio '{}' before redoing the edit.",
            path.display()
        )
    })
}

fn verify_prints(media: &ProjectMedia, prints: &[AudioPrint]) -> Result<Vec<FileStamp>, String> {
    if prints.is_empty() {
        return Ok(Vec::new());
    }
    let mut remaining = MAX_TOTAL_BYTES as u64;
    if prints.len() > MAX_FILES
        || prints.iter().any(|p| {
            if !p.matches_size(p.bytes) || p.bytes > remaining {
                return true;
            }
            remaining -= p.bytes;
            false
        })
    {
        return Err("Invalid or excessive generated audio in history. Try a shorter jump.".into());
    }
    media.destination_root()?;
    let root = media
        .clip_resource_root()
        .ok_or("Cannot verify the project folder.")?;
    let mut stamps = Vec::with_capacity(prints.len());
    for print in prints {
        let file = open_print(root.path, root.directory, print)?;
        let mut handle = file.handle().try_clone().map_err(|e| e.to_string())?;
        let stamp = FileStamp::read(&handle).map_err(|e| e.to_string())?;
        let matches = stamp.length == print.bytes
            && FileFingerprint::of_handle(&mut handle, print.bytes)
                .is_ok_and(|fp| fp.sha256 == print.sha256);
        if !matches {
            return Err(format!(
                "Generated audio '{}' changed since it was printed. Restore the original file before redoing the edit.",
                print.relative().display()
            ));
        }
        stamps.push(stamp);
    }
    Ok(stamps)
}
