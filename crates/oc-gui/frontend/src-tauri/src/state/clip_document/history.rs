//! Authored journal checkpoints, bounded replay, and legacy snapshot decoding.
use super::{Candidate, ClipDocument, VerifiedSource, changes, delta};
use crate::{
    edit_history::journal::{Journal, StoredEntry},
    state::{UndoEdit, UndoEntry, UndoStack, fresh_entry_id},
};
use oc_dsl::{authored, source_map::SourceLimits};
use std::{
    io::{Read, Write},
    time::SystemTime,
};

const HEADER: &[u8] = b"OC-CLIP\x01";

pub(super) fn encode(project: &authored::Project, source: &str) -> Result<Vec<u8>, String> {
    let mut output = flate2::write::ZlibEncoder::new(HEADER.to_vec(), flate2::Compression::fast());
    let bytes = serde_json::to_vec(&(project, source)).map_err(|e| e.to_string())?;
    let limits = SourceLimits::default().document;
    if bytes.len() > limits.max_decoded_bytes {
        return Err("Clip history entry exceeds the document limit".into());
    }
    output.write_all(&bytes).map_err(|e| e.to_string())?;
    let result = output.finish().map_err(|e| e.to_string())?;
    if result.len() > limits.max_encoded_bytes {
        return Err("Compressed history entry exceeds the document limit".into());
    }
    Ok(result)
}

const HEAD_PREFIX: &str = "oc-clip-history-v1:";
const INLINE_CHECKPOINT_PREFIX: &str = "oc-clip-history-v2:";
const CHECKPOINT_PREFIX: &str = "oc-clip-history-v3:";
const CHECKPOINT_ENTRY: &[u8] = b"OC-CLIP\x03";
pub(super) const CHECKPOINT_DISTANCE: usize = 32;
const MAX_REPLAY: usize = super::super::MAX_UNDO + CHECKPOINT_DISTANCE * 2;
type Snapshot = (authored::Project, String);

pub(in crate::state) fn typed_head(head: &str) -> bool {
    [HEAD_PREFIX, INLINE_CHECKPOINT_PREFIX, CHECKPOINT_PREFIX]
        .iter()
        .any(|prefix| head.starts_with(prefix))
}

fn inline_checkpoint(head: &str) -> Option<(u64, u64, &str)> {
    let (id, saved) = head
        .strip_prefix(INLINE_CHECKPOINT_PREFIX)?
        .split_once(':')?;
    let (watermark, saved) = saved.split_once(':')?;
    Some((id.parse().ok()?, watermark.parse().ok()?, saved))
}

pub(super) fn checkpoint(head: &str) -> Option<(u64, u64)> {
    let (id, watermark) = head.strip_prefix(CHECKPOINT_PREFIX)?.split_once(':')?;
    Some((id.parse().ok()?, watermark.parse().ok()?))
}

fn checkpoint_reference(id: u64, watermark: u64) -> String {
    format!("{CHECKPOINT_PREFIX}{id}:{watermark}")
}

fn checkpoint_level(
    level: usize,
    total: usize,
    id: u64,
    at: impl Fn(usize) -> Option<u64>,
) -> Option<usize> {
    let low = level.saturating_sub(CHECKPOINT_DISTANCE).max(1);
    let high = level.saturating_add(CHECKPOINT_DISTANCE).min(total);
    (low..=high).find(|next| at(next - 1) == Some(id))
}

pub(super) fn ancestor_level(
    level: usize,
    id: u64,
    at: impl Fn(usize) -> Option<u64>,
) -> Option<usize> {
    let low = level.saturating_sub(MAX_REPLAY).max(1);
    (low..=level).rev().find(|next| at(next - 1) == Some(id))
}

fn entry_parts(bytes: &[u8]) -> Result<(&[u8], Option<&[u8]>), String> {
    let Some(rest) = bytes.strip_prefix(CHECKPOINT_ENTRY) else {
        return Ok((bytes, None));
    };
    if bytes.len() > SourceLimits::default().document.max_encoded_bytes {
        return Err("Clip history entry is too large".into());
    }
    let start = rest.get(..4).ok_or("Truncated clip history checkpoint")?;
    let size = u32::from_le_bytes(start.try_into().expect("four bytes")) as usize;
    let (patch, snapshot) = rest[4..]
        .split_at_checked(size)
        .ok_or("Invalid clip history checkpoint length")?;
    if !patch.starts_with(delta::HEADER) || !snapshot.starts_with(HEADER) {
        return Err("Invalid clip history checkpoint entry".into());
    }
    Ok((patch, Some(snapshot)))
}

fn entry_snapshot(bytes: &[u8]) -> Result<Option<&[u8]>, String> {
    if bytes.starts_with(HEADER) {
        return Ok(Some(bytes));
    }
    Ok(entry_parts(bytes)?.1)
}

fn read_entry_checkpoint(bytes: &[u8]) -> Result<Snapshot, String> {
    if bytes.starts_with(HEADER) {
        return decode_snapshot(bytes);
    }
    let (patch, snapshot) = entry_parts(bytes)?;
    let snapshot = snapshot.ok_or("Clip history entry has no checkpoint")?;
    let (project, source) = decode_snapshot(snapshot)?;
    delta::verify_result(patch, &project, &source)?;
    Ok((project, source))
}

fn encode_head(doc: &ClipDocument, source: &str) -> Result<String, String> {
    encode_head_document(&doc.project, source)
}

fn encode_head_document(project: &authored::Project, source: &str) -> Result<String, String> {
    use base64::Engine;
    let data = encode(project, source)?;
    Ok(format!(
        "{HEAD_PREFIX}{}",
        base64::engine::general_purpose::STANDARD.encode(data)
    ))
}

fn decode_head(head: &str) -> Result<Snapshot, String> {
    use base64::Engine;
    let raw = head
        .strip_prefix(HEAD_PREFIX)
        .ok_or("Incompatible history")?;
    if raw.len() > SourceLimits::default().document.max_encoded_bytes * 2 {
        return Err("Clip history exceeds size limit".into());
    }
    let data = base64::engine::general_purpose::STANDARD
        .decode(raw)
        .map_err(|error| error.to_string())?;
    decode_snapshot(&data)
}

pub(in crate::state) fn journal_head(journal: &Journal, head: &str) -> Result<Candidate, String> {
    let (project, source) = journal_document(journal, head, journal.applied())?;
    prepare_history(project, source)
}

fn journal_document(journal: &Journal, head: &str, level: usize) -> Result<Snapshot, String> {
    let applied = journal.applied();
    let (anchor, watermark, snapshot) = if head.starts_with(HEAD_PREFIX) {
        (applied, 0, decode_head(head)?)
    } else if let Some((id, watermark, saved)) = inline_checkpoint(head) {
        let anchor = checkpoint_level(applied, journal.len(), id, |at| journal.id_at(at))
            .ok_or("Missing clip history checkpoint entry")?;
        (anchor, watermark, decode_head(saved)?)
    } else {
        let (id, watermark) = checkpoint(head).ok_or("Invalid clip history checkpoint")?;
        let anchor = ancestor_level(applied, id, |at| journal.id_at(at))
            .ok_or("Missing clip history checkpoint entry")?;
        let entries = journal
            .capture_range(anchor - 1..anchor)
            .map_err(|error| error.to_string())?;
        let entry = entries
            .entries()
            .next()
            .ok_or("Missing clip history checkpoint entry")?
            .map_err(|error| error.to_string())?;
        (anchor, watermark, read_entry_checkpoint(&entry.forward)?)
    };
    delta::check_watermark(watermark)?;
    let (anchor, (mut project, mut source)) = seek_anchor(journal, anchor, level, || snapshot)?;
    replay_journal(journal, anchor, level, &mut project, &mut source)?;
    project.identity_high_water = watermark.max(project.identity_high_water);
    Ok((project, source))
}

pub(in crate::state) fn recoverable_branch_head(
    journal: &Journal,
    level: usize,
) -> Result<Option<String>, String> {
    let Some(head) = journal.head().filter(|head| typed_head(head)) else {
        return Ok(None);
    };
    let (project, source) = journal_document(journal, head, level)?;
    let (project, verified) = checked_history(project, source)?;
    let source = verified.source;
    encode_head_document(&project, &source).map(Some)
}

pub(in crate::state) fn protect_clip_branch(
    journal: &mut Journal,
    retained: usize,
) -> Result<(), String> {
    let applied = journal.applied();
    let may_reference_redo = journal
        .head()
        .is_some_and(|head| head.starts_with(INLINE_CHECKPOINT_PREFIX));
    if retained < journal.len() && (applied > retained || may_reference_redo) {
        let level = applied.min(retained);
        if let Some(head) = journal.head().filter(|head| typed_head(head)) {
            let (project, source) = journal_document(journal, head, level)?;
            let (project, verified) = checked_history(project, source)?;
            let source = verified.source;
            let head = match prior_checkpoint(journal, level)? {
                Some((anchor, entry)) => {
                    let (mut previous, mut text) = read_entry_checkpoint(&entry.forward)?;
                    replay_journal(journal, anchor, level, &mut previous, &mut text)?;
                    // Moving the cursor can publish the same document with a new revision.
                    previous.revision = project.revision;
                    if previous != project || text != source {
                        return Err("Clip history paths disagree before branching".into());
                    }
                    checkpoint_reference(entry.id, project.identity_high_water)
                }
                None => encode_head_document(&project, &source)?,
            };
            journal
                .write_state(level, &head)
                .map_err(|error| error.to_string())?;
        }
    }
    Ok(())
}

fn decode_payload<T: serde::de::DeserializeOwned>(bytes: &[u8]) -> Result<T, String> {
    let limits = SourceLimits::default().document;
    let data = bytes
        .strip_prefix(HEADER)
        .ok_or("Expected a clip history entry")?;
    if bytes.len() > limits.max_encoded_bytes {
        return Err("Clip history entry is too large".into());
    }
    let mut plain = vec![];
    let mut decoder = flate2::read::ZlibDecoder::new(data);
    decoder
        .by_ref()
        .take(limits.max_decoded_bytes as u64 + 1)
        .read_to_end(&mut plain)
        .map_err(|e| e.to_string())?;
    if plain.len() > limits.max_decoded_bytes {
        return Err("Clip history entry is too large".into());
    }
    if decoder.total_in() != data.len() as u64 {
        return Err("Unexpected bytes after clip history entry".into());
    }
    serde_json::from_slice(&plain).map_err(|e| e.to_string())
}

fn decode_snapshot(bytes: &[u8]) -> Result<Snapshot, String> {
    let (project, source): Snapshot = decode_payload(bytes)?;
    delta::check_watermark(project.identity_high_water)?;
    Ok((project, source))
}

pub(super) fn decode(bytes: &[u8]) -> Result<Candidate, String> {
    let (project, source) = decode_snapshot(bytes)?;
    prepare_history(project, source)
}

pub(super) fn prepare_history(
    project: authored::Project,
    source: String,
) -> Result<Candidate, String> {
    let (project, verified) = checked_history(project, source)?;
    Ok(verified.prepare(project, None))
}

/// Called after the existing history stamps verified both endpoints. Never
/// trust a local replay until its typed owner matches the refreshed source.
pub(super) fn prepare_step(
    current: &ClipDocument,
    text: &str,
    project: authored::Project,
    source: String,
) -> Result<Candidate, String> {
    if let Some(local) = Candidate::replay_local(current, text, &project, &source) {
        return Ok(local);
    }
    prepare_history(project, source)
}

fn checked_history(
    project: authored::Project,
    source: String,
) -> Result<(authored::Project, VerifiedSource), String> {
    delta::check_watermark(project.checked_last_id()?)?;
    let canonical = authored::serialize_checked(&project).map_err(|e| e.to_string())?;
    let verified = Candidate::verify_splice(source, &canonical).map_err(|issue| {
        if issue.code == "authored.roundtrip" {
            "Clip history source and document disagree".to_string()
        } else {
            issue.message
        }
    })?;
    Ok((project, verified))
}

pub(super) fn apply_history(
    bytes: &[u8],
    project: &mut authored::Project,
    source: &mut String,
) -> Result<(), String> {
    let (bytes, _) = entry_parts(bytes)?;
    if bytes.starts_with(delta::HEADER) {
        delta::apply(bytes, project, source)
    } else {
        (*project, *source) = decode_snapshot(bytes)?;
        Ok(())
    }
}

fn replay_journal(
    journal: &Journal,
    from: usize,
    to: usize,
    project: &mut authored::Project,
    source: &mut String,
) -> Result<(), String> {
    if from.abs_diff(to) > MAX_REPLAY {
        return Err("Missing a nearby clip history checkpoint".into());
    }
    if to < from {
        let mut end = from;
        while end > to {
            let start = end.saturating_sub(super::super::HISTORY_PAGE).max(to);
            let rows = journal
                .capture_range(start..end)
                .map_err(|error| error.to_string())?;
            for entry in rows.entries().rev() {
                let entry = entry.map_err(|error| error.to_string())?;
                apply_history(&entry.inverse, project, source)?;
            }
            end = start;
        }
    } else {
        let mut start = from;
        while start < to {
            let end = start.saturating_add(super::super::HISTORY_PAGE).min(to);
            let rows = journal
                .capture_range(start..end)
                .map_err(|error| error.to_string())?;
            for entry in rows.entries() {
                let entry = entry.map_err(|error| error.to_string())?;
                apply_history(&entry.forward, project, source)?;
            }
            start = end;
        }
    }
    Ok(())
}

pub(super) fn seek_anchor(
    journal: &Journal,
    current: usize,
    target: usize,
    live: impl FnOnce() -> Snapshot,
) -> Result<(usize, Snapshot), String> {
    if current.abs_diff(target) > CHECKPOINT_DISTANCE
        && let Some(checkpoint) = nearest_checkpoint(journal, target)?
    {
        return Ok(checkpoint);
    }
    Ok((current, live()))
}

fn nearest_checkpoint(
    journal: &Journal,
    target: usize,
) -> Result<Option<(usize, Snapshot)>, String> {
    if let Some((level, entry)) = prior_checkpoint(journal, target)? {
        return Ok(Some((level, read_entry_checkpoint(&entry.forward)?)));
    }
    let high = target
        .saturating_add(CHECKPOINT_DISTANCE)
        .min(journal.len());
    let following = journal
        .capture_range(target..high)
        .map_err(|error| error.to_string())?;
    for (index, entry) in following.entries().enumerate() {
        let entry = entry.map_err(|error| error.to_string())?;
        if entry_snapshot(&entry.forward)?.is_some() {
            return Ok(Some((
                target + index + 1,
                read_entry_checkpoint(&entry.forward)?,
            )));
        }
    }
    Ok(None)
}

fn prior_checkpoint(
    journal: &Journal,
    target: usize,
) -> Result<Option<(usize, StoredEntry)>, String> {
    let low = target.saturating_sub(CHECKPOINT_DISTANCE);
    let previous = journal
        .capture_range(low..target)
        .map_err(|error| error.to_string())?;
    for (index, entry) in previous.entries().rev().enumerate() {
        let entry = entry.map_err(|error| error.to_string())?;
        if entry_snapshot(&entry.forward)?.is_some() {
            return Ok(Some((target - index, entry)));
        }
    }
    Ok(None)
}

pub(in crate::state) fn entry_changes(
    forward: &[u8],
    inverse: &[u8],
) -> Option<oc_dsl::change::ChangeSet> {
    let (forward, _) = entry_parts(forward).ok()?;
    let (inverse, _) = entry_parts(inverse).ok()?;
    if forward.starts_with(delta::HEADER) {
        return delta::describe(forward);
    }
    if !forward.starts_with(HEADER) {
        return None;
    }
    // A description only reads the stored edit. Installing a history entry
    // still checks the parallel source and prepares the restored project.
    type Description = (authored::Project, serde::de::IgnoredAny);
    let (after, _): Description = decode_payload(forward).ok()?;
    let (before, _): Description = decode_payload(inverse).ok()?;
    Some(changes(&before, &after))
}

impl UndoStack {
    pub(in crate::state) fn clip_checkpoint(
        &self,
        doc: &ClipDocument,
        source: &str,
        entry_at: impl Fn(usize) -> Option<u64>,
    ) -> Result<String, String> {
        let applied = self.applied_level();
        let watermark = doc.project.identity_high_water;
        for entry in self.undo.iter().rev().take(CHECKPOINT_DISTANCE) {
            if entry_snapshot(&entry.forward)?.is_some() {
                return Ok(checkpoint_reference(entry.id, watermark));
            }
        }
        if let Some(journal) = self.journal.as_ref() {
            let low = applied.saturating_sub(CHECKPOINT_DISTANCE);
            let end = self.below.min(applied);
            if end > low {
                let older = journal
                    .capture_range(low..end)
                    .map_err(|error| error.to_string())?;
                for (index, entry) in older.entries().rev().enumerate() {
                    let entry = entry.map_err(|error| error.to_string())?;
                    if entry_at(end - index - 1) == Some(entry.id)
                        && entry_snapshot(&entry.forward)?.is_some()
                    {
                        return Ok(checkpoint_reference(entry.id, watermark));
                    }
                }
            }
        }
        encode_head(doc, source)
    }

    pub(in crate::state) fn clip_entry(
        &self,
        before: (&ClipDocument, &str),
        after: (&ClipDocument, &str),
        edit: UndoEdit,
    ) -> Result<UndoEntry, String> {
        self.clip_entry_with_ranges(before, after, edit, &delta::source_edits(before.1, after.1))
    }

    pub(in crate::state) fn clip_entry_with_ranges(
        &self,
        before: (&ClipDocument, &str),
        after: (&ClipDocument, &str),
        edit: UndoEdit,
        ranges: &[crate::state::SourceEdit],
    ) -> Result<UndoEntry, String> {
        #[cfg(test)]
        if self.fail_encode {
            return Err("History encoding failed".into());
        }
        let (forward, inverse) = delta::pair_with_ranges(
            (&before.0.project, before.1),
            (&after.0.project, after.1),
            ranges,
        )?;
        Ok(UndoEntry {
            id: fresh_entry_id(),
            author: edit.author.unwrap_or_else(crate::edit_history::acting),
            cause: edit.cause,
            forward,
            inverse,
            tag: edit.tag,
            scopes: edit.scopes,
            timestamp: SystemTime::now(),
        })
    }

    pub(in crate::state) fn push_clip_entry(
        &mut self,
        mut entry: UndoEntry,
        document: &ClipDocument,
        source: &str,
    ) {
        let level = self.applied_level() + 1;
        // A rolling in-memory cap can keep an untitled document at the same
        // numeric level. Count from the retained checkpoint too.
        let has_recent_checkpoint = self
            .undo
            .iter()
            .rev()
            .take(CHECKPOINT_DISTANCE - 1)
            .any(|entry| entry_snapshot(&entry.forward).is_ok_and(|stored| stored.is_some()));
        let needs_checkpoint = !has_recent_checkpoint || level.is_multiple_of(CHECKPOINT_DISTANCE);
        if needs_checkpoint && entry.forward.starts_with(delta::HEADER) {
            match encode(&document.project, source) {
                Ok(snapshot) => {
                    let total = CHECKPOINT_ENTRY.len() + 4 + entry.forward.len() + snapshot.len();
                    if total <= SourceLimits::default().document.max_encoded_bytes {
                        let mut bytes = Vec::with_capacity(total);
                        bytes.extend_from_slice(CHECKPOINT_ENTRY);
                        bytes.extend_from_slice(&(entry.forward.len() as u32).to_le_bytes());
                        bytes.extend_from_slice(&entry.forward);
                        bytes.extend(snapshot);
                        entry.forward = bytes;
                    }
                }
                Err(error) => log::warn!("[history] clip checkpoint: {error}"),
            }
        }
        self.invalidate_gestures();
        self.merge_base = None;
        self.undo.push(entry);
        self.cap_unjournaled();
        self.drop_redo();
    }

    pub(crate) fn clip_predecessor(&self, current: &ClipDocument, text: &str) -> Option<Vec<u8>> {
        let bytes = &self.undo.last()?.inverse;
        if bytes.starts_with(HEADER) {
            return Some(bytes.clone());
        }
        let mut project = current.project.clone();
        let mut source = text.to_owned();
        apply_history(bytes, &mut project, &mut source).ok()?;
        encode(&project, &source).ok()
    }

    pub(in crate::state) fn clip_head(&self) -> Result<Option<Candidate>, String> {
        let Some(journal) = &self.journal else {
            return Ok(None);
        };
        if journal.len() == 0 {
            return Ok(None);
        }
        let applied = journal.applied();
        let (anchor, (mut project, mut source)) = nearest_checkpoint(journal, applied)?
            .ok_or("Missing a nearby clip history checkpoint")?;
        replay_journal(journal, anchor, applied, &mut project, &mut source)?;
        prepare_history(project, source).map(Some)
    }

    pub(super) fn clip_level(
        &mut self,
        level: usize,
        current: &ClipDocument,
        text: &str,
    ) -> Result<Candidate, String> {
        let applied = self.applied_level();
        if level > self.total_levels() || level == applied {
            return Err("No such history step".into());
        }
        let live = || (current.project.clone(), text.to_owned());
        let end = self.below + self.undo.len() + self.redo.len();
        let outside = level < self.below || level > end;
        let distant = applied.abs_diff(level) > CHECKPOINT_DISTANCE
            && self.journal.is_some()
            && !self.is_dirty();
        if outside || distant {
            if self.is_dirty() {
                return Err("History is not synchronized".into());
            }
            let journal = self.journal.as_ref().ok_or("No history journal")?;
            let (anchor, (mut project, mut source)) = seek_anchor(journal, applied, level, live)?;
            replay_journal(journal, anchor, level, &mut project, &mut source)?;
            let candidate = prepare_history(project, source)?;
            self.reload_window(level).map_err(|e| e.to_string())?;
            self.dirty = true;
            return Ok(candidate);
        }
        if applied.abs_diff(level) > MAX_REPLAY {
            return Err("History is not synchronized".into());
        }
        let (mut project, mut source) = live();
        let mut apply = |bytes: &[u8]| apply_history(bytes, &mut project, &mut source);
        let local = level - self.below;
        if level < applied {
            for entry in self.undo[local..].iter().rev() {
                apply(&entry.inverse)?;
            }
        } else {
            for entry in self.redo.iter().rev().take(level - applied) {
                // The in-memory redo side stores the two directions swapped.
                apply(&entry.inverse)?;
            }
        }
        let candidate = prepare_step(current, text, project, source)?;
        self.move_cursor(local);
        Ok(candidate)
    }
}
