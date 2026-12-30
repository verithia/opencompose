//! Add sparse restart points to journal rows as the writer consumes them.
//! The live undo stack keeps its original reversible deltas.
use super::*;
use std::borrow::Cow;

pub(in crate::state) struct Checkpoints<'a> {
    doc: &'a ClipDocument,
    source: &'a str,
    undo: &'a [UndoEntry],
    redo: &'a [UndoEntry],
    base: usize,
    due: usize,
    anchor: Option<(usize, u64)>,
    following: Option<String>,
    scratch: Option<(usize, Replay)>,
}

/// Prefer the last durable cursor reference. Looking up an old anchor on
/// disk is needed after crossing an interval or pruning the memory window.
pub(in crate::state::clip_document) fn retained(
    journal: &Journal,
    level: usize,
) -> Result<Option<(usize, u64)>, String> {
    if let Some((id, _)) = journal.head().and_then(checkpoint)
        && let Some(at) = checkpoint_level(level, level, id, |index| journal.id_at(index))
        && level - at < CHECKPOINT_DISTANCE
    {
        return Ok(Some((at, id)));
    }
    Ok(prior_checkpoint(journal, level)?.map(|(at, entry)| (at, entry.id)))
}

fn recent_ancestor(anchor: Option<(usize, u64)>, cursor: usize) -> Option<u64> {
    anchor
        .filter(|(level, _)| cursor - level < CHECKPOINT_DISTANCE)
        .map(|(_, id)| id)
}

fn snapshot_head(id: u64, watermark: u64, snapshot: &[u8]) -> String {
    let mut head = format!("{INLINE_CHECKPOINT_PREFIX}{id}:{watermark}:");
    append_snapshot(&mut head, snapshot);
    head
}

impl<'a> Checkpoints<'a> {
    pub(in crate::state) fn new(
        doc: &'a ClipDocument,
        source: &'a str,
        undo: &'a [UndoEntry],
        redo: &'a [UndoEntry],
        journal: &Journal,
        base: usize,
        common: usize,
    ) -> Result<Self, String> {
        let cursor = base + undo.len();
        let first = base + common + 1;
        let end = cursor + redo.len();
        let prefix = base + common;
        let boundary = first.next_multiple_of(CHECKPOINT_DISTANCE);
        // A checkpoint in redo covers subsequent rows. Only an ancestor can
        // supply a retained row reference for the applied cursor.
        let anchor = retained(journal, cursor.min(prefix))?;
        let covered = if first <= end && cursor < prefix {
            retained(journal, prefix)?.is_some()
        } else {
            anchor.is_some()
        };
        // Seed the first covered row so an undo within a burst still has
        // an ancestor. Reuse a nearby durable base for long forward runs.
        let due = if covered { boundary } else { first };
        let scratch = if due <= end
            && due < cursor
            && cursor - due > CHECKPOINT_DISTANCE
            && journal.applied() == prefix
            && let Some(head) = journal.head().filter(|head| typed_head(head))
        {
            Some((common, journal_replay(journal, head, prefix)?))
        } else {
            None
        };
        Ok(Self {
            doc,
            source,
            undo,
            redo,
            base,
            due,
            anchor,
            following: None,
            scratch,
        })
    }

    fn snapshot_at(
        &mut self,
        level: usize,
    ) -> Result<(&authored::Project, &str, Option<authored::EditOwner>), String> {
        let cursor = self.undo.len();
        let local = level - self.base;
        if local == cursor {
            return Ok((&self.doc.project, self.source, None));
        }
        // The writer requests checkpoints in increasing order. Start from
        // the cursor again when it is nearer than the last reconstructed level.
        if self
            .scratch
            .as_ref()
            .is_none_or(|(at, _)| at.abs_diff(local) > cursor.abs_diff(local))
        {
            self.scratch = Some((cursor, Replay::live(self.doc, self.source)));
        }
        let (at, replay) = self.scratch.as_mut().expect("initialized above");
        while *at > local {
            *at -= 1;
            let entry = &self.undo[*at];
            replay.apply(
                reverse_patch(&entry.forward, &entry.inverse),
                Direction::Reverse,
            )?;
        }
        let mut owner = None;
        while *at < local {
            let bytes = if *at < cursor {
                &self.undo[*at].forward
            } else {
                // In-memory redo entries have swapped directions.
                &self.redo[self.redo.len() - 1 - (*at - cursor)].inverse
            };
            owner = replay
                .apply(bytes, Direction::Forward)?
                .map(|hint| hint.owner);
            *at += 1;
        }
        Ok((&replay.project, &replay.source, owner))
    }

    pub(in crate::state) fn forward<'b>(
        &mut self,
        level: usize,
        id: u64,
        patch: &'b [u8],
        inverse: &[u8],
    ) -> Result<Cow<'b, [u8]>, String> {
        let mut bytes = Cow::Borrowed(patch);
        let mut scope = None;
        if level >= self.due && delta::is_delta(patch) {
            let (project, source, owner) = self.snapshot_at(level)?;
            if let Some(entry) = with_checkpoint(patch, project, source) {
                bytes = Cow::Owned(entry);
                scope = owner;
            }
        }
        // A large edit may leave insufficient room for its snapshot. Keep
        // the next row eligible until a restart point actually reaches disk.
        if let Some(snapshot) = entry_snapshot(&bytes)? {
            let cursor = self.base + self.undo.len();
            self.due = (level + 1).next_multiple_of(CHECKPOINT_DISTANCE);
            if level <= cursor {
                self.anchor = Some((level, id));
            } else if level - cursor == 1
                && recent_ancestor(self.anchor, cursor).is_none()
                && let Some(owner) = scope
                && let Some((_, replay)) = &self.scratch
                && let Some(from) = &replay.proof
                && let Some(to) = self.doc.integrity()
                && delta::verifies_local_reversal(
                    reverse_patch(patch, inverse),
                    owner,
                    (&replay.project, &replay.source, from),
                    (&self.doc.project, to),
                )
            {
                // The pending row is recoverable from its own snapshot and
                // verified inverse, even when a move re-emits a loaded row.
                self.following = Some(snapshot_head(
                    id,
                    self.doc.project.identity_high_water,
                    snapshot,
                ));
            }
        }
        Ok(bytes)
    }

    pub(in crate::state) fn head(self) -> Result<String, String> {
        if let Some(id) = recent_ancestor(self.anchor, self.base + self.undo.len()) {
            return Ok(checkpoint_reference(
                id,
                self.doc.project.identity_high_water,
            ));
        }
        if let Some(head) = self.following {
            return Ok(head);
        }
        encode_head(self.doc, self.source)
    }
}
