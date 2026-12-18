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
    scratch: Option<(usize, Snapshot)>,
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
        // An anchor in redo covers subsequent rows, but cannot describe
        // the applied cursor. Do not seed each flush into the same redo span.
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
            Some((common, journal_document(journal, head, prefix)?))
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
            scratch,
        })
    }

    fn snapshot_at(&mut self, level: usize) -> Result<(&authored::Project, &str), String> {
        let cursor = self.undo.len();
        let local = level - self.base;
        if local == cursor {
            return Ok((&self.doc.project, self.source));
        }
        // The writer requests checkpoints in increasing order. Start from
        // the cursor again when it is nearer than the last reconstructed level.
        if self
            .scratch
            .as_ref()
            .is_none_or(|(at, _)| at.abs_diff(local) > cursor.abs_diff(local))
        {
            self.scratch = Some((cursor, (self.doc.project.clone(), self.source.to_owned())));
        }
        let (at, (project, text)) = self.scratch.as_mut().expect("initialized above");
        while *at > local {
            *at -= 1;
            apply_history(&self.undo[*at].inverse, project, text)?;
        }
        while *at < local {
            let bytes = if *at < cursor {
                &self.undo[*at].forward
            } else {
                // In-memory redo entries have swapped directions.
                &self.redo[self.redo.len() - 1 - (*at - cursor)].inverse
            };
            apply_history(bytes, project, text)?;
            *at += 1;
        }
        Ok((project, text))
    }

    pub(in crate::state) fn forward<'b>(
        &mut self,
        level: usize,
        id: u64,
        patch: &'b [u8],
    ) -> Result<Cow<'b, [u8]>, String> {
        let mut bytes = Cow::Borrowed(patch);
        if level >= self.due && patch.starts_with(delta::HEADER) {
            let (project, source) = self.snapshot_at(level)?;
            if let Some(entry) = with_checkpoint(patch, project, source) {
                bytes = Cow::Owned(entry);
            }
        }
        // A large edit may leave insufficient room for its snapshot. Keep
        // the next row eligible until a restart point actually reaches disk.
        if entry_snapshot(&bytes)?.is_some() {
            self.due = (level + 1).next_multiple_of(CHECKPOINT_DISTANCE);
            if level <= self.base + self.undo.len() {
                self.anchor = Some((level, id));
            }
        }
        Ok(bytes)
    }

    pub(in crate::state) fn head(self) -> Result<String, String> {
        if let Some((level, id)) = self.anchor
            && self.base + self.undo.len() - level < CHECKPOINT_DISTANCE
        {
            return Ok(checkpoint_reference(
                id,
                self.doc.project.identity_high_water,
            ));
        }
        encode_head(self.doc, self.source)
    }
}
