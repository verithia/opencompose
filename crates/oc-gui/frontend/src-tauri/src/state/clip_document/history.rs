//! Authored journal checkpoints, bounded replay, and legacy snapshot decoding.
use super::{Candidate, ClipDocument, VerifiedSource, changes, delta};
use crate::{
    edit_history::journal::{Journal, StoredEntry},
    state::{SourceEdit, UndoEdit, UndoEntry, UndoStack, fresh_entry_id},
};
pub(in crate::state) use delta::Direction;
use delta::ScopedHint;
use oc_dsl::{authored, source_map::SourceLimits};
use std::{
    io::{Read, Write},
    time::SystemTime,
};

pub(super) mod checkpoints;

const HEADER: &[u8] = b"OC-CLIP\x01";

pub(super) struct ClipTransition<'a> {
    pub(super) before: (&'a ClipDocument, &'a str),
    pub(super) after: (&'a ClipDocument, &'a str),
    pub(super) ranges: &'a [SourceEdit],
    pub(super) owner: Option<authored::EditOwner>,
}

/// A reversible Clip row uses the forward slot on disk. Other history
/// formats retain their own distinct inverse in the existing journal frame.
pub(in crate::state) fn reverse_patch<'a>(forward: &'a [u8], inverse: &'a [u8]) -> &'a [u8] {
    if entry_parts(forward).is_ok_and(|(patch, _)| delta::is_reversible(patch)) {
        if inverse.is_empty() { forward } else { &[] }
    } else {
        inverse
    }
}

pub(in crate::state) fn check_row_framing(forward: &[u8], inverse: &[u8]) -> std::io::Result<()> {
    if entry_parts(forward).is_ok_and(|(patch, _)| delta::is_reversible(patch))
        && !inverse.is_empty()
    {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "Unexpected inverse for a reversible clip history row",
        ));
    }
    Ok(())
}

pub(super) fn encode(project: &authored::Project, source: &str) -> Result<Vec<u8>, String> {
    snapshot_into(
        Vec::new(),
        project,
        source,
        SourceLimits::default().document,
    )
}

/// Limit both the serialized stream and its compressed container, including
/// any edit bytes already in the destination.
struct Budget<W>(W, usize);

impl<W: Write> Write for Budget<W> {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        if bytes.len() > self.1 {
            return Err(std::io::Error::other(
                "Clip history entry exceeds the document limit",
            ));
        }
        let written = self.0.write(bytes)?;
        self.1 -= written;
        Ok(written)
    }

    fn flush(&mut self) -> std::io::Result<()> {
        self.0.flush()
    }
}

fn snapshot_into(
    mut bytes: Vec<u8>,
    project: &authored::Project,
    source: &str,
    limits: oc_dsl::diff::compressed::CodecLimits,
) -> Result<Vec<u8>, String> {
    #[cfg(test)]
    SNAPSHOT_ENCODINGS.set(SNAPSHOT_ENCODINGS.get() + 1);
    let remaining = limits.max_encoded_bytes.saturating_sub(bytes.len());
    let mut sink = Budget(&mut bytes, remaining);
    sink.write_all(HEADER).map_err(|e| e.to_string())?;
    let mut encoder = flate2::write::ZlibEncoder::new(sink, flate2::Compression::fast());
    {
        let mut json = Budget(
            std::io::BufWriter::new(&mut encoder),
            limits.max_decoded_bytes,
        );
        serde_json::to_writer(&mut json, &(project, source)).map_err(|e| e.to_string())?;
        json.0.into_inner().map_err(|e| e.to_string())?;
    }
    encoder.finish().map_err(|e| e.to_string())?;
    Ok(bytes)
}

/// Only the on-disk row needs a recovery snapshot. Keep legacy snapshots
/// and invalid frames intact so the normal decoder can handle them.
pub(in crate::state) fn window_patch(bytes: Vec<u8>) -> Vec<u8> {
    if let Ok((patch, Some(_))) = entry_parts(&bytes) {
        return patch.to_vec();
    }
    bytes
}

const HEAD_PREFIX: &str = "oc-clip-history-v1:";
const INLINE_CHECKPOINT_PREFIX: &str = "oc-clip-history-v2:";
const CHECKPOINT_PREFIX: &str = "oc-clip-history-v3:";
const CHECKPOINT_ENTRY: &[u8] = b"OC-CLIP\x03";
pub(super) const CHECKPOINT_DISTANCE: usize = 32;
const MAX_REPLAY: usize = super::super::MAX_UNDO + CHECKPOINT_DISTANCE * 2;
type Snapshot = (authored::Project, String);

struct Replay {
    project: authored::Project,
    source: String,
    proof: Option<delta::Proof>,
}

impl Replay {
    fn from_snapshot((project, source): Snapshot) -> Self {
        Self {
            project,
            source,
            proof: None,
        }
    }

    fn live(document: &ClipDocument, source: &str) -> Self {
        Self {
            project: document.project.clone(),
            source: replay_copy(source),
            proof: document.integrity().cloned(),
        }
    }

    fn apply(&mut self, bytes: &[u8], direction: Direction) -> Result<Option<ScopedHint>, String> {
        match apply_cached(
            bytes,
            direction,
            &mut self.project,
            &mut self.source,
            &mut self.proof,
        ) {
            Err(delta::ReplayError::BaseChanged) => {
                let (project, source) = alternate_header(&self.project, &self.source)
                    .ok_or_else(|| delta::ReplayError::BaseChanged.to_string())?;
                let mut alternate = Self::from_snapshot((project, source));
                apply_cached(
                    bytes,
                    direction,
                    &mut alternate.project,
                    &mut alternate.source,
                    &mut alternate.proof,
                )
                .map_err(|error| error.to_string())?;
                *self = alternate;
                // Prior source ranges refer to a different header layout.
                Ok(None)
            }
            result => result.map_err(|error| error.to_string()),
        }
    }

    fn retain_written_header(&mut self, written: Option<&str>) -> Result<(), String> {
        if let Some(written) = written
            && self.project.version.is_none()
        {
            let resolved = oc_dsl::version::resolve(None).map_err(|error| error.to_string())?;
            if resolved.number() == written
                && let Some((project, source)) = alternate_header(&self.project, &self.source)
            {
                self.project = project;
                self.source = source;
                self.proof = None;
            }
        }
        Ok(())
    }

    fn hint_from(
        &self,
        current: &ClipDocument,
        text: &str,
        owner: authored::EditOwner,
    ) -> Option<ScopedHint> {
        let before = current.integrity()?;
        let after = self.proof.as_ref()?;
        let ranges = super::local::ranges_between(before, after, owner, text, &self.source)?;
        Some(ScopedHint {
            owner,
            ranges,
            placement_slot: None,
        })
    }

    fn into_snapshot(self) -> Snapshot {
        (self.project, self.source)
    }
}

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
    if !delta::is_delta(patch) || !snapshot.starts_with(HEADER) {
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

fn read_entry_checkpoint(bytes: &[u8]) -> Result<Replay, String> {
    if bytes.starts_with(HEADER) {
        return decode_snapshot(bytes).map(Replay::from_snapshot);
    }
    let (patch, snapshot) = entry_parts(bytes)?;
    let snapshot = snapshot.ok_or("Clip history entry has no checkpoint")?;
    let (project, source) = decode_snapshot(snapshot)?;
    match delta::verify_result_cached(patch, &project, &source) {
        Ok(proof) => Ok(Replay {
            project,
            source,
            proof,
        }),
        Err(delta::ReplayError::BaseChanged) => {
            let (project, source) = alternate_header(&project, &source)
                .ok_or("Clip history checkpoint disagrees with its edit")?;
            let proof = delta::verify_result_cached(patch, &project, &source)
                .map_err(|_| "Clip history checkpoint disagrees with its edit")?;
            Ok(Replay {
                project,
                source,
                proof,
            })
        }
        Err(error) => Err(error.to_string()),
    }
}

pub(super) fn encode_head(doc: &ClipDocument, source: &str) -> Result<String, String> {
    encode_head_document(&doc.project, source)
}

fn encode_head_document(project: &authored::Project, source: &str) -> Result<String, String> {
    let mut head = String::new();
    append_snapshot(&mut head, &encode(project, source)?);
    Ok(head)
}

fn append_snapshot(head: &mut String, data: &[u8]) {
    use base64::Engine;
    head.push_str(HEAD_PREFIX);
    base64::engine::general_purpose::STANDARD.encode_string(data, head);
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
    journal_replay(journal, head, level).map(Replay::into_snapshot)
}

fn journal_replay(journal: &Journal, head: &str, level: usize) -> Result<Replay, String> {
    let applied = journal.applied();
    let (anchor, watermark, snapshot) = if head.starts_with(HEAD_PREFIX) {
        let snapshot = decode_head(head)?;
        (
            applied,
            snapshot.0.identity_high_water,
            Replay::from_snapshot(snapshot),
        )
    } else if let Some((id, watermark, saved)) = inline_checkpoint(head) {
        let anchor = checkpoint_level(applied, journal.len(), id, |at| journal.id_at(at))
            .ok_or("Missing clip history checkpoint entry")?;
        (
            anchor,
            watermark,
            Replay::from_snapshot(decode_head(saved)?),
        )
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
    let (anchor, mut replay) = seek_replay_anchor(journal, anchor, level, || snapshot)?;
    replay_journal(journal, anchor, level, &mut replay)?;
    replay.project.identity_high_water = watermark.max(replay.project.identity_high_water);
    Ok(replay)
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
                    let mut replay = read_entry_checkpoint(&entry.forward)?;
                    replay_journal(journal, anchor, level, &mut replay)?;
                    let (mut previous, text) = replay.into_snapshot();
                    // Moving the cursor can publish the same document with a new revision.
                    previous.revision = project.revision;
                    // Undo keeps IDs allocated on the discarded branch reserved.
                    previous.identity_high_water = previous
                        .identity_high_water
                        .max(project.identity_high_water);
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

/// Change only the spelling introduced by a bookkeeping save. History still
/// checks the exact base and result of the original edit in either spelling.
fn alternate_header(
    project: &authored::Project,
    source: &str,
) -> Option<(authored::Project, String)> {
    let mut alternate = project.clone();
    let source = if let Some(written) = project.version.as_deref() {
        alternate.version = None;
        oc_dsl::version::source_before_stamp(source, Some(written))?
    } else {
        let version = oc_dsl::version::resolve(None).ok()?;
        alternate.version = Some(version.number().to_owned());
        oc_dsl::version::source_for_save(source, None)
            .ok()?
            .into_owned()
    };
    Some((alternate, source))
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
        return local.map_err(|issue| issue.message);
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

pub(super) enum ReplayText {
    Complete(String),
    Local(delta::LocalSource),
}

impl ReplayText {
    pub(super) fn get(&self, range: std::ops::Range<usize>) -> Option<&str> {
        match self {
            Self::Complete(text) => text.get(range),
            Self::Local(parts) => parts.get(range),
        }
    }

    pub(super) fn into_complete(self, original: &str) -> String {
        match self {
            Self::Complete(text) => text,
            Self::Local(parts) => {
                let mut text = replay_copy(original);
                parts.apply(&mut text);
                text
            }
        }
    }
}

#[cfg(test)]
thread_local! {
    static REPLAY_BYTES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    static SNAPSHOT_ENCODINGS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[cfg(test)]
pub(super) fn take_replay_bytes() -> usize {
    REPLAY_BYTES.replace(0)
}

#[cfg(test)]
pub(super) fn take_snapshot_encodings() -> usize {
    SNAPSHOT_ENCODINGS.replace(0)
}

fn replay_copy(text: &str) -> String {
    #[cfg(test)]
    REPLAY_BYTES.set(REPLAY_BYTES.get() + text.len());
    text.to_owned()
}

pub(super) fn apply_step(
    bytes: &[u8],
    direction: Direction,
    current: &ClipDocument,
    text: &str,
) -> Result<(Candidate, Option<authored::EditOwner>), String> {
    let mut project = current.project.clone();
    let mut proof = current.integrity().cloned();
    let (payload, _) = entry_parts(bytes)?;
    match delta::apply_local(payload, direction, &mut project, text, &mut proof) {
        Ok(Some((hint, parts))) => {
            let owner = hint.owner;
            let next = Candidate::replay_scoped(
                current,
                text,
                project,
                ReplayText::Local(parts),
                Some(hint),
            )?;
            return Ok((next, Some(owner)));
        }
        Ok(None) | Err(delta::ReplayError::BaseChanged) => {}
        Err(error) => return Err(error.to_string()),
    }
    let mut replay = Replay {
        project,
        source: replay_copy(text),
        proof,
    };
    replay.apply(bytes, direction)?;
    replay.retain_written_header(current.project.version.as_deref())?;
    Ok((
        prepare_step(current, text, replay.project, replay.source)?,
        None,
    ))
}

#[cfg(test)]
pub(super) fn apply_history(
    bytes: &[u8],
    direction: Direction,
    project: &mut authored::Project,
    source: &mut String,
) -> Result<(), String> {
    apply_cached(bytes, direction, project, source, &mut None)
        .map(|_| ())
        .map_err(|error| error.to_string())
}

fn apply_cached(
    bytes: &[u8],
    direction: Direction,
    project: &mut authored::Project,
    source: &mut String,
    proof: &mut Option<delta::Proof>,
) -> Result<Option<ScopedHint>, delta::ReplayError> {
    let (bytes, _) = entry_parts(bytes)?;
    if delta::is_delta(bytes) {
        delta::apply_cached(bytes, direction, project, source, proof)
    } else {
        (*project, *source) = decode_snapshot(bytes)?;
        *proof = None;
        Ok(None)
    }
}

fn replay_journal(
    journal: &Journal,
    from: usize,
    to: usize,
    replay: &mut Replay,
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
                check_row_framing(&entry.forward, &entry.inverse)
                    .map_err(|error| error.to_string())?;
                replay.apply(
                    reverse_patch(&entry.forward, &entry.inverse),
                    Direction::Reverse,
                )?;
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
                check_row_framing(&entry.forward, &entry.inverse)
                    .map_err(|error| error.to_string())?;
                replay.apply(&entry.forward, Direction::Forward)?;
            }
            start = end;
        }
    }
    Ok(())
}

#[cfg(test)]
pub(super) fn seek_anchor(
    journal: &Journal,
    current: usize,
    target: usize,
    live: impl FnOnce() -> Snapshot,
) -> Result<(usize, Snapshot), String> {
    let (level, replay) =
        seek_replay_anchor(journal, current, target, || Replay::from_snapshot(live()))?;
    Ok((level, replay.into_snapshot()))
}

fn seek_replay_anchor(
    journal: &Journal,
    current: usize,
    target: usize,
    live: impl FnOnce() -> Replay,
) -> Result<(usize, Replay), String> {
    if current.abs_diff(target) > CHECKPOINT_DISTANCE
        && let Some(checkpoint) = nearest_checkpoint(journal, target)?
    {
        return Ok(checkpoint);
    }
    Ok((current, live()))
}

fn nearest_checkpoint(journal: &Journal, target: usize) -> Result<Option<(usize, Replay)>, String> {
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
    if delta::is_delta(forward) {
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

// Checkpoints accelerate distant replay. The delta remains authoritative
// when a valid document is too large to store alongside the edit.
pub(super) fn with_checkpoint(
    forward: &[u8],
    project: &authored::Project,
    source: &str,
) -> Option<Vec<u8>> {
    let limits = SourceLimits::default().document;
    let prefix = CHECKPOINT_ENTRY.len() + 4 + forward.len();
    if prefix + HEADER.len() >= limits.max_encoded_bytes {
        return None;
    }
    let mut bytes = Vec::with_capacity(prefix);
    bytes.extend_from_slice(CHECKPOINT_ENTRY);
    bytes.extend_from_slice(&(forward.len() as u32).to_le_bytes());
    bytes.extend_from_slice(forward);
    snapshot_into(bytes, project, source, limits)
        .map_err(|error| {
            log::warn!("[history] clip checkpoint: {error}");
        })
        .ok()
}

impl UndoEntry {
    fn from_clip_edit(edit: UndoEdit, forward: Vec<u8>, inverse: Vec<u8>) -> Self {
        Self {
            id: fresh_entry_id(),
            author: edit.author.unwrap_or_else(crate::edit_history::acting),
            turn: edit.turn,
            prints: Vec::new(),
            samples: Default::default(),
            cause: edit.cause,
            forward,
            inverse,
            tag: edit.tag,
            scopes: edit.scopes,
            timestamp: SystemTime::now(),
        }
    }
}

/// A collection changes real preset parameters. Encode it before publication
/// so that replay can cross the path change without weakening its base check.
pub(crate) struct CollectedClip {
    next: super::PreparedClip,
    entry: UndoEntry,
}

impl CollectedClip {
    pub(crate) fn prepare(
        before: (&authored::Project, &str),
        project: authored::Project,
        source: String,
    ) -> Result<Self, String> {
        let version = oc_dsl::version::resolve(before.0.version.as_deref())
            .map_err(|error| error.to_string())?
            .number();
        let next = Candidate::with_saved_header(project, source, version)?.into_prepared()?;
        let after = (&next.document.project, next.source.as_str());
        let patch =
            delta::edit_with_ranges(before, after, &delta::source_edits(before.1, after.1), None)?;
        let edit = UndoEdit::new("Collect OpenSynth patches", crate::state::UndoScope::Preset);
        Ok(Self {
            next,
            entry: UndoEntry::from_clip_edit(edit, patch.bytes, Vec::new()),
        })
    }

    pub(crate) fn source(&self) -> &authored::Shared<String> {
        &self.next.source
    }

    pub(crate) fn install(self, inner: &mut crate::state::AppStateInner) {
        inner.project = self.next.score;
        inner.authored = Some(self.next.document);
        inner.dsl_source = self.next.source;
        inner.undo.push_clip_entry(self.entry);
        inner.bump_revision();
    }
}

impl UndoStack {
    /// Stage the live effects of a saved Clip turn without moving the cursor.
    /// Owner proofs protect any independent project state retained by replay.
    pub(crate) fn rewind_clip_turn(
        &self,
        current: &ClipDocument,
        source: &str,
        session: &str,
        turn: &str,
        after: u64,
    ) -> Result<Option<(Candidate, Vec<u64>)>, String> {
        let entries = self.turn_inverses(after, session, turn)?;
        if entries.is_empty() {
            return Ok(None);
        }
        let mut replay = Replay::live(current, source);
        let mut reversed = Vec::with_capacity(entries.len());
        for (entry, inverse) in entries {
            let (bytes, _) = entry_parts(&inverse)?;
            delta::rewind_cached(
                bytes,
                &mut replay.project,
                &mut replay.source,
                &mut replay.proof,
            )
            .map_err(|error| format!("Cannot rewind history entry {entry}: {error}"))?;
            reversed.push(entry);
        }
        replay.retain_written_header(current.project.version.as_deref())?;
        replay.project.revision = current.project.revision;
        replay.project.identity_high_water = replay
            .project
            .identity_high_water
            .max(current.project.identity_high_water);
        let next = Candidate::from_splice_reusing(
            replay.project,
            current.session.as_deref(),
            replay.source,
        )
        .map_err(|issue| issue.message)?;
        if let Some(gap) = &next.document.playback_gap
            && !current
                .playback_gap
                .as_ref()
                .is_some_and(|prior| gap.same_cause(prior))
        {
            return Err("The rewind would introduce a playback gap".into());
        }
        Ok(Some((next, reversed)))
    }

    pub(in crate::state) fn clip_entry(
        &self,
        before: (&ClipDocument, &str),
        after: (&ClipDocument, &str),
        edit: UndoEdit,
    ) -> Result<UndoEntry, String> {
        self.clip_entry_for_owner(before, after, edit, None)
    }

    pub(in crate::state) fn clip_entry_for_owner(
        &self,
        before: (&ClipDocument, &str),
        after: (&ClipDocument, &str),
        edit: UndoEdit,
        owner: Option<authored::EditOwner>,
    ) -> Result<UndoEntry, String> {
        let computed;
        let (owner, ranges) = if let Some((owner, ranges)) = after.0.local_edit_from(before.0) {
            (Some(owner), ranges)
        } else if let Some((_, ranges)) = after.0.isolation_edit_from(before.0) {
            (None, ranges)
        } else {
            computed = owner
                .and_then(|owner| {
                    after
                        .0
                        .local_ranges_since(before.0, before.1, after.1, owner)
                })
                .unwrap_or_else(|| delta::source_edits(before.1, after.1));
            (owner, computed.as_slice())
        };
        self.prepare_clip_entry(
            ClipTransition {
                before,
                after,
                ranges,
                owner,
            },
            edit,
        )
    }

    pub(super) fn prepare_clip_entry(
        &self,
        transition: ClipTransition<'_>,
        edit: UndoEdit,
    ) -> Result<UndoEntry, String> {
        #[cfg(test)]
        if self.fail_encode {
            return Err("History encoding failed".into());
        }
        let ClipTransition {
            before,
            after,
            ranges,
            owner,
        } = transition;
        let (old, new) = ((&before.0.project, before.1), (&after.0.project, after.1));
        let owner = owner.or_else(|| after.0.local_edit_from(before.0).map(|(owner, _)| owner));
        let local = owner.and_then(|owner| {
            let proofs = (before.0.integrity()?, after.0.integrity()?);
            delta::local_edit(old, new, ranges, owner, proofs)
        });
        let isolation = || {
            let (shape, _) = after.0.isolation_edit_from(before.0)?;
            let proofs = (before.0.integrity()?, after.0.integrity()?);
            delta::isolation_edit(old, new, ranges, shape, proofs)
        };
        let delta::EncodedEdit { bytes, samples } =
            local.or_else(isolation).unwrap_or_else(|| {
                let readers = before
                    .0
                    .integrity()
                    .and_then(delta::Proof::reader)
                    .zip(after.0.integrity().and_then(delta::Proof::reader));
                delta::edit_with_ranges(old, new, ranges, readers)
            })?;
        let mut entry = UndoEntry::from_clip_edit(edit, bytes, Vec::new());
        entry.samples = samples;
        Ok(entry)
    }

    pub(in crate::state) fn push_clip_entry(&mut self, entry: UndoEntry) {
        self.invalidate_gestures();
        self.merge_base = None;
        self.undo.push(entry);
        self.cap_unjournaled();
        self.drop_redo();
    }

    pub(crate) fn clip_predecessor(&self, current: &ClipDocument, text: &str) -> Option<Vec<u8>> {
        let entry = self.undo.last()?;
        let bytes = reverse_patch(&entry.forward, &entry.inverse);
        if bytes.starts_with(HEADER) {
            return Some(bytes.to_vec());
        }
        let mut replay = Replay::live(current, text);
        replay.apply(bytes, Direction::Reverse).ok()?;
        encode(&replay.project, &replay.source).ok()
    }

    pub(in crate::state) fn clip_head(&self) -> Result<Option<Candidate>, String> {
        let Some(journal) = &self.journal else {
            return Ok(None);
        };
        if journal.len() == 0 {
            return Ok(None);
        }
        let applied = journal.applied();
        let (anchor, mut replay) = nearest_checkpoint(journal, applied)?
            .ok_or("Missing a nearby clip history checkpoint")?;
        replay_journal(journal, anchor, applied, &mut replay)?;
        prepare_history(replay.project, replay.source).map(Some)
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
        let live = || Replay::live(current, text);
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
            let (anchor, mut replay) = seek_replay_anchor(journal, applied, level, live)?;
            replay_journal(journal, anchor, level, &mut replay)?;
            replay.retain_written_header(current.project.version.as_deref())?;
            let candidate = prepare_history(replay.project, replay.source)?;
            candidate.check_retained_score(current)?;
            self.reload_window(level).map_err(|e| e.to_string())?;
            self.dirty = true;
            return Ok(candidate);
        }
        if applied.abs_diff(level) > MAX_REPLAY {
            return Err("History is not synchronized".into());
        }
        let local = level - self.below;
        if applied.abs_diff(level) == 1 {
            let entry = if level < applied {
                self.undo.last()
            } else {
                self.redo.last()
            }
            .ok_or("No such history step")?;
            let (bytes, direction) = if level < applied {
                (
                    reverse_patch(&entry.forward, &entry.inverse),
                    Direction::Reverse,
                )
            } else {
                check_row_framing(&entry.inverse, &entry.forward)
                    .map_err(|error| error.to_string())?;
                (entry.inverse.as_slice(), Direction::Forward)
            };
            let (candidate, _) = apply_step(bytes, direction, current, text)?;
            candidate.check_retained_score(current)?;
            self.move_cursor(local);
            return Ok(candidate);
        }
        let mut replay = live();
        let mut hint = None;
        let mut first = true;
        let mut apply = |bytes: &[u8], direction| {
            let next = replay.apply(bytes, direction)?;
            hint = if first {
                next
            } else {
                hint.take()
                    .and_then(|previous| next.filter(|recent| previous.owner == recent.owner))
            };
            first = false;
            Ok::<_, String>(())
        };
        if level < applied {
            for entry in self.undo[local..].iter().rev() {
                apply(
                    reverse_patch(&entry.forward, &entry.inverse),
                    Direction::Reverse,
                )?;
            }
        } else {
            for entry in self.redo.iter().rev().take(level - applied) {
                check_row_framing(&entry.inverse, &entry.forward)
                    .map_err(|error| error.to_string())?;
                // The in-memory redo side stores the two directions swapped.
                apply(&entry.inverse, Direction::Forward)?;
            }
        }
        replay.retain_written_header(current.project.version.as_deref())?;
        hint = hint.and_then(|hint| replay.hint_from(current, text, hint.owner));
        let candidate = Candidate::replay_scoped(
            current,
            text,
            replay.project,
            ReplayText::Complete(replay.source),
            hint,
        )?;
        candidate.check_retained_score(current)?;
        self.move_cursor(local);
        Ok(candidate)
    }
}

#[test]
fn snapshot_writer_enforces_both_limits_including_the_row_prefix() {
    let source = "@track line";
    let project = authored::parse(source).unwrap();
    let prefix = vec![0; 17];
    let mut limits = SourceLimits::default().document;
    let bytes = snapshot_into(prefix.clone(), &project, source, limits).unwrap();
    limits.max_encoded_bytes = bytes.len();
    limits.max_decoded_bytes = serde_json::to_vec(&(&project, source)).unwrap().len();
    assert_eq!(
        snapshot_into(prefix.clone(), &project, source, limits).unwrap(),
        bytes
    );
    limits.max_encoded_bytes -= 1;
    assert!(snapshot_into(prefix.clone(), &project, source, limits).is_err());
    limits.max_encoded_bytes += 1;
    limits.max_decoded_bytes -= 1;
    assert!(snapshot_into(prefix, &project, source, limits).is_err());
}

#[test]
fn verified_scoped_checkpoint_reuses_pull_forward_proof() {
    let source = format!(
        "@track line\r\n  clip: seed [0 - 1]\r\n@clip seed | length: 1q\r\n// {}\r\n",
        "retained 🎼".repeat(1_000)
    );
    let reader = authored::OwnedEditSession::open(&source, Default::default()).unwrap();
    let proof = delta::Proof::new(reader.project(), &reader).unwrap();
    let owner = authored::EditOwner::Track(0);
    let start = source.find("[0 - 1]").unwrap();
    let step = |a: &authored::OwnedEditSession, proof: &delta::Proof, replacement: &str| {
        let replaced = start..start + replacement.len();
        let b = a.refresh_splice(replaced.clone(), replacement).unwrap();
        let next = proof.revise(b.project(), a, &b, owner).unwrap();
        let delta::EncodedEdit { bytes, .. } = delta::local_edit(
            (a.project(), a.text()),
            (b.project(), b.text()),
            &[(replaced.clone(), replaced)],
            owner,
            (proof, &next),
        )
        .unwrap()
        .unwrap();
        (b, next, bytes)
    };
    let (anchor, base, forward) = step(&reader, &proof, "[2 - 3]");
    let (tip, tip_proof, rest) = step(&anchor, &base, "[4 - 5]");
    let bytes = with_checkpoint(&forward, anchor.project(), anchor.text()).unwrap();
    assert_eq!(window_patch(bytes.clone()), forward);
    assert!(entry_changes(&bytes, &[]).is_some());
    let mut replay = read_entry_checkpoint(&bytes).unwrap();
    let invalid = with_checkpoint(&forward, reader.project(), reader.text()).unwrap();
    assert!(read_entry_checkpoint(&invalid).is_err());

    delta::take_proof_work();
    replay.apply(&rest, Direction::Forward).unwrap();
    assert_eq!(
        (&replay.project, replay.source.as_str()),
        (tip.project(), tip.text())
    );
    replay.apply(&rest, Direction::Reverse).unwrap();
    assert_eq!(
        (&replay.project, replay.source.as_str()),
        (anchor.project(), anchor.text())
    );
    assert_eq!(
        delta::take_proof_work(),
        (
            base.range(owner).unwrap().len() + tip_proof.range(owner).unwrap().len(),
            2
        )
    );
}
