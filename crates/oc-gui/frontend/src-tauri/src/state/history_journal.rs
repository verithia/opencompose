//! The undo stack's window over the project's journal in the app data folder.
//!
//! Every in-memory change is written at a settle point by [`UndoStack::sync_journal`],
//! which compares the window with the journal entry by entry, so a squash, a
//! rollback, a merge or a put-back needs no journal code of its own.

use std::path::Path;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::Serialize;

use oc_dsl::ast::{Project, ProjectProperties};
use oc_dsl::diff::{self, compressed};

use super::{
    AppStateInner, HISTORY_PAGE, MAX_UNDO, NEXT_ENTRY_ID, UndoEdit, UndoEntry, UndoHistoryEntry,
    UndoScope, UndoStack, entry_changes,
};
use crate::edit_history::journal::{self, Journal, JournalRange, StoredEntry};
use crate::edit_history::{
    Author, Brief, EditCause, HistoryMark, MAX_OUTSIDE_COUNT, MAX_OUTSIDE_ENTRIES, OutsideChanges,
    OutsideEntry,
};
use crate::project_data::{OwnerAccess, Relocation, RelocationReport};
use crate::project_ownership::ProjectLease;

/// Entries a window reload keeps below the cursor; the rest stay on disk.
const WINDOW_BELOW: usize = 2 * HISTORY_PAGE;
const WINDOW_BYTES_PER_SIDE: u64 = 32 * 1024 * 1024;

/// Why a history operation was refused.
#[derive(Debug)]
pub enum HistoryError {
    /// The in-memory window holds entries the journal has not received yet.
    NotSynced,
    /// A batch holds provisional entries, so the window may not move.
    InBatch,
    /// The document has no journal.
    NotJournaled,
    /// Reading or writing the journal failed.
    Io(std::io::Error),
}

impl std::fmt::Display for HistoryError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NotSynced => formatter.write_str("the edit history is not saved yet; try again"),
            Self::InBatch => {
                formatter.write_str("older history becomes available once the agent's batch ends")
            }
            Self::NotJournaled => formatter.write_str("the edit history is not kept on disk"),
            Self::Io(error) => {
                write!(
                    formatter,
                    "the project's edit history could not be used: {error}"
                )
            }
        }
    }
}

impl std::error::Error for HistoryError {}

/// The stable wire name for why a history operation failed. The UI localizes it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum HistoryFailure {
    NotSynced,
    InBatch,
    NotJournaled,
    Io,
}

impl HistoryError {
    /// The typed reason, without the display text.
    pub fn failure(&self) -> HistoryFailure {
        match self {
            Self::NotSynced => HistoryFailure::NotSynced,
            Self::InBatch => HistoryFailure::InBatch,
            Self::NotJournaled => HistoryFailure::NotJournaled,
            Self::Io(_) => HistoryFailure::Io,
        }
    }

    /// The operating system's text for an I/O failure, shown as is and never parsed.
    pub fn detail(&self) -> Option<String> {
        match self {
            Self::Io(error) => Some(error.to_string()),
            Self::NotSynced | Self::InBatch | Self::NotJournaled => None,
        }
    }
}

impl From<std::io::Error> for HistoryError {
    fn from(error: std::io::Error) -> Self {
        Self::Io(error)
    }
}

impl From<HistoryError> for String {
    fn from(error: HistoryError) -> Self {
        error.to_string()
    }
}

/// Whether an adopted journal already holds the window (`Copy`) or is empty
/// (`Fresh`). The window keeps its base and redo depth only for a copy.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum JournalHome {
    Fresh,
    Copy,
}

impl RelocationReport {
    /// The history home a relocation left for the open document.
    pub(crate) fn history_home(&self) -> JournalHome {
        match self.history {
            crate::project_data::StoreOutcome::Copied
            | crate::project_data::StoreOutcome::Moved => JournalHome::Copy,
            _ => JournalHome::Fresh,
        }
    }
}

/// One page of the history, newest first, for the History tab.
#[derive(Debug, Clone, Serialize)]
pub struct HistoryPage {
    pub entries: Vec<UndoHistoryEntry>,
    /// Entries in the whole history, applied or not.
    pub total: usize,
    /// How many of them, from the oldest, are applied.
    pub applied: usize,
    /// Whether the history is kept on disk for the project file.
    pub journaled: bool,
}

/// A cross-folder save pins only the cold row offsets and the live references.
/// The save worker reads the projection off-lock, never replaying undo patches.
#[derive(Default)]
pub(crate) struct MediaHistory {
    live: Vec<crate::edit_history::AudioPrint>,
    samples: crate::edit_history::SamplePaths,
    cold: [Option<JournalRange>; 2],
}

impl MediaHistory {
    /// A retained recovery document can name takes no longer reachable
    /// from either side of the undo cursor. Read one bounded document at a
    /// time, without lowering or opening any of its devices.
    pub(crate) fn include_recovery(&mut self, bytes: &[u8]) {
        let Ok(document) = oc_dsl::authored::parse_bytes(bytes, Default::default()) else {
            // Unreadable copies remain on disk but cannot authorize file reads.
            return;
        };
        Self::visit_sources(&document.project, |path| self.samples.record(path));
    }

    pub(crate) fn visit_sources(project: &oc_dsl::authored::Project, mut visit: impl FnMut(&str)) {
        for preset in &project.presets {
            oc_dsl::media::visit_preset_samples(preset, &mut visit);
        }
        for clip in project.definitions() {
            if let oc_dsl::authored::ClipContent::Sample(sample) = &clip.content {
                visit(&sample.sample);
            }
        }
    }

    /// Verify generated prints first. A sample declaration can refer to the
    /// same file and must never bypass the stronger print size/digest check.
    pub(crate) fn visit(
        self,
        mut collect: impl FnMut(crate::edit_history::AudioPrint) -> Result<(), String>,
    ) -> Result<Vec<String>, String> {
        let mut samples = self.samples;
        for print in self.live {
            collect(print)?;
        }
        for range in self.cold.into_iter().flatten() {
            for row in range.media() {
                let (prints, refs) =
                    row.map_err(|e| format!("Cannot read media references from history: {e}"))?;
                samples.extend_refs(&refs)?;
                for print in prints {
                    collect(print)?;
                }
            }
        }
        samples.finish()
    }
}

/// A bounded view of the live window and any older or newer journal rows it
/// does not hold. Resolving it does not need the project lock.
pub(crate) struct HistoryPageRead {
    page: HistoryPage,
    start: usize,
    below: Option<JournalRange>,
    window: Vec<StoredEntry>,
    above: Option<JournalRange>,
    properties: ProjectProperties,
}

impl HistoryPageRead {
    pub(crate) fn read(self) -> Result<HistoryPage, HistoryError> {
        let mut page = self.page;
        page.entries = self
            .below
            .into_iter()
            .flat_map(JournalRange::entries)
            .chain(self.window.into_iter().map(Ok))
            .chain(self.above.into_iter().flat_map(JournalRange::entries))
            .enumerate()
            .map(|(offset, entry)| {
                entry.map(|entry| {
                    page_entry(self.start + offset, page.applied, entry, &self.properties)
                })
            })
            .collect::<Result<_, _>>()?;
        page.entries.reverse();
        Ok(page)
    }
}

/// Where the history lives and what it occupies.
#[derive(Debug, Clone, Serialize)]
pub struct HistoryInfo {
    pub total: usize,
    pub applied: usize,
    pub journaled: bool,
    pub bytes: u64,
    /// The periodic journal writer still has changes to commit.
    pub pending: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
}

fn millis(time: SystemTime) -> u64 {
    time.duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_millis() as u64)
        .unwrap_or(0)
}

/// The stored form: patches in their forward orientation, whichever side of
/// the cursor the entry is on.
fn stored(entry: &UndoEntry, redo_side: bool) -> StoredEntry<&[u8]> {
    let (forward, inverse) = if redo_side {
        (entry.inverse.as_slice(), entry.forward.as_slice())
    } else {
        (entry.forward.as_slice(), entry.inverse.as_slice())
    };
    StoredEntry {
        id: entry.id,
        at_ms: millis(entry.timestamp),
        cause: entry.cause,
        author: entry.author.clone(),
        turn: entry.turn.clone(),
        prints: entry.prints.clone(),
        samples: entry.samples.clone(),
        scopes: entry.scopes,
        forward,
        inverse,
    }
}

fn from_stored(mut entry: StoredEntry, redo_side: bool) -> std::io::Result<UndoEntry> {
    super::clip_document::check_row_framing(&entry.forward, &entry.inverse)?;
    entry.forward = super::clip_document::window_patch(entry.forward);
    let (forward, inverse) = if redo_side {
        (entry.inverse, entry.forward)
    } else {
        (entry.forward, entry.inverse)
    };
    Ok(UndoEntry {
        id: entry.id,
        author: entry.author,
        turn: entry.turn,
        prints: entry.prints,
        samples: entry.samples,
        cause: entry.cause,
        forward,
        inverse,
        // A stored entry carries no display text; the tag only feeds logs.
        tag: "history entry".into(),
        scopes: entry.scopes,
        timestamp: UNIX_EPOCH + Duration::from_millis(entry.at_ms),
    })
}

/// The live clip window retains reversible patches. Checkpoint sidecars are
/// on-disk recovery data and have a separate bound when the window is loaded.
fn live_clip_window_len(entries: &[UndoEntry], bytes: u64) -> usize {
    let mut total = 0u64;
    entries
        .iter()
        .rev()
        .take(MAX_UNDO)
        .enumerate()
        .take_while(|(index, entry)| {
            let author_bytes = match &entry.author {
                Author::Agent { session: Some(id) } | Author::Client { owner: id } => id.capacity(),
                _ => 0,
            };
            for size in [
                std::mem::size_of::<UndoEntry>(),
                entry.forward.capacity(),
                entry.inverse.capacity(),
                entry.tag.capacity(),
                entry.samples.heap_bytes(),
                entry.prints.capacity() * std::mem::size_of::<crate::edit_history::AudioPrint>(),
                entry
                    .prints
                    .iter()
                    .map(|print| {
                        print.placements.capacity()
                            * std::mem::size_of::<oc_dsl::authored::PlacementId>()
                    })
                    .sum(),
                author_bytes,
            ] {
                total = total.saturating_add(size as u64);
            }
            *index == 0 || total <= bytes
        })
        .count()
}

fn page_entry(
    position: usize,
    applied: usize,
    entry: StoredEntry,
    properties: &ProjectProperties,
) -> UndoHistoryEntry {
    UndoHistoryEntry {
        index: position + 1,
        id: entry.id,
        changes: entry_changes(&entry.forward, &entry.inverse, properties),
        cause: entry.cause,
        author: entry.author,
        scopes: entry.scopes,
        timestamp: entry.at_ms,
        applied: position < applied,
    }
}

fn io_text(error: std::io::Error) -> HistoryError {
    HistoryError::Io(error)
}

fn restore_text(reason: String) -> HistoryError {
    HistoryError::Io(std::io::Error::other(reason))
}

/// Where one zero-based history position lives.
enum Slot {
    /// An entry older than the window, read from the journal.
    Below(usize),
    /// An applied entry in the window.
    Undo(usize),
    /// An undone entry in the window, newest first.
    Redo(usize),
    /// An entry newer than the window, read from the journal.
    Above(usize),
}

impl UndoStack {
    /// Without a journal the stack is the whole history and keeps a cap; with
    /// one, entries beyond the window move to disk at the next sync instead.
    pub(super) fn cap_unjournaled(&mut self) {
        if self.journal.is_none() && self.undo.len() > MAX_UNDO {
            self.undo.remove(0);
            self.dirty = true;
        }
    }

    /// A new edit after an undo discards the redo branch, on disk too. The
    /// discarded authors are kept only long enough for a conversation to learn
    /// its own edits are gone.
    pub(super) fn drop_redo(&mut self) {
        for entry in &self.redo {
            self.discarded.push((entry.id, entry.author.clone()));
        }
        if self.discarded.len() > super::MAX_UNDO {
            let excess = self.discarded.len() - super::MAX_UNDO;
            self.discarded.drain(..excess);
        }
        self.redo.clear();
        self.above = 0;
        self.dirty = true;
    }

    /// Applied entries in the whole history.
    pub fn applied_level(&self) -> usize {
        self.below + self.undo.len()
    }

    /// Entries in the whole history, applied or not.
    pub fn total_levels(&self) -> usize {
        self.below + self.undo.len() + self.redo.len() + self.above
    }

    /// The level entry `id` rests at, searching newest first so a mark near
    /// the cursor is cheap. This reads positions only, never an entry.
    pub fn level_of(&self, id: u64) -> Option<usize> {
        (1..=self.total_levels())
            .rev()
            .find(|&level| self.id_at_level(level - 1) == Some(id))
    }

    /// Visit applied authors oldest first without decoding their edit patches.
    pub(crate) fn for_each_applied_author(
        &self,
        from_level: usize,
        to_level: usize,
        mut visit: impl FnMut(&Author),
    ) -> Result<(), String> {
        let applied = self.applied_level();
        if from_level > to_level || to_level > applied {
            return Err("The requested history levels are not applied".into());
        }
        let disk_end = to_level.min(self.below);
        if from_level < disk_end {
            let journal = self
                .journal
                .as_ref()
                .ok_or("The history journal is missing")?;
            for start in (from_level..disk_end).step_by(HISTORY_PAGE) {
                let end = (start + HISTORY_PAGE).min(disk_end);
                let range = journal
                    .capture_range(start..end)
                    .map_err(|err| err.to_string())?;
                for author in range.authors() {
                    visit(&author.map_err(|err| err.to_string())?);
                }
            }
        }
        for position in from_level.max(self.below)..to_level {
            visit(&self.undo[position - self.below].author);
        }
        Ok(())
    }

    /// Select only applied entries from the saved turn, newest first. Read
    /// attribution before allocating any inverse patch on the disk branch.
    pub(super) fn turn_inverses(
        &self,
        after: u64,
        session: &str,
        request: &str,
    ) -> Result<Vec<(u64, Vec<u8>)>, String> {
        const MAX_SCAN: usize = 4096;
        const MAX_ENTRIES: usize = 256;
        const MAX_BYTES: usize = 32 * 1024 * 1024;
        fn limit() -> String {
            "The turn rewind exceeds the history work limit".into()
        }

        let applied = self.applied_level();
        let mut start = applied;
        while start > 0 && self.id_at_level(start - 1).is_some_and(|id| id > after) {
            start -= 1;
            if applied - start > MAX_SCAN {
                return Err(limit());
            }
        }
        let mut reversed = std::collections::HashSet::new();
        let mut positions = Vec::new();
        let mut consider =
            |position, id, author: &Author, turn: &crate::edit_history::TurnHistory| {
                reversed.extend(turn.reversed.iter().copied());
                if !reversed.contains(&id)
                    && turn.request.as_deref() == Some(request)
                    && matches!(author, Author::Agent { session: Some(owner) } if owner == session)
                {
                    if positions.len() >= MAX_ENTRIES {
                        return Err(limit());
                    }
                    positions.push((position, id));
                }
                Ok::<_, String>(())
            };
        for position in (start.max(self.below)..applied).rev() {
            let entry = &self.undo[position - self.below];
            consider(position, entry.id, &entry.author, &entry.turn)?;
        }
        let disk_end = applied.min(self.below);
        if start < disk_end {
            let journal = self
                .journal
                .as_ref()
                .ok_or("The history journal is missing")?;
            let range = journal
                .capture_range(start..disk_end)
                .map_err(|error| error.to_string())?;
            if range.byte_len() > MAX_BYTES as u64 {
                return Err(limit());
            }
            for (position, entry) in (start..disk_end).rev().zip(range.attributions().rev()) {
                let entry = entry.map_err(|error| error.to_string())?;
                consider(position, entry.id, &entry.author, &entry.turn)?;
            }
        }
        let mut bytes = 0usize;
        let mut inverse = Vec::with_capacity(positions.len());
        for (position, id) in positions {
            let patch = if position >= self.below {
                let entry = &self.undo[position - self.below];
                let patch = super::clip_document::reverse_patch(&entry.forward, &entry.inverse);
                bytes = bytes
                    .checked_add(patch.len())
                    .filter(|&size| size <= MAX_BYTES)
                    .ok_or_else(limit)?;
                patch.to_vec()
            } else {
                let journal = self
                    .journal
                    .as_ref()
                    .ok_or("The history journal is missing")?;
                let mut entries = journal
                    .read_range(position..position + 1)
                    .map_err(|error| error.to_string())?;
                let entry = entries.pop().ok_or("The history entry is missing")?;
                let patch = super::clip_document::reverse_patch(&entry.forward, &entry.inverse);
                bytes = bytes
                    .checked_add(patch.len())
                    .filter(|&size| size <= MAX_BYTES)
                    .ok_or_else(limit)?;
                patch.to_vec()
            };
            inverse.push((id, patch));
        }
        Ok(inverse)
    }

    /// Where a zero-based position in the whole history lives.
    fn slot(&self, position: usize) -> Option<Slot> {
        if position < self.below {
            return Some(Slot::Below(position));
        }
        let applied = self.below + self.undo.len();
        if position < applied {
            return Some(Slot::Undo(position - self.below));
        }
        let after = applied + self.redo.len();
        if position < after {
            return Some(Slot::Redo(self.redo.len() - 1 - (position - applied)));
        }
        // Journal positions are absolute on both sides of the memory window.
        // A cursor at the history tip has no following entry.
        (position - after < self.above).then_some(Slot::Above(position))
    }

    /// The id at a zero-based position in the whole history, from the window
    /// where it holds the entry and from the journal elsewhere.
    fn id_at_level(&self, position: usize) -> Option<u64> {
        match self.slot(position)? {
            Slot::Below(position) | Slot::Above(position) => self.journal.as_ref()?.id_at(position),
            Slot::Undo(index) => self.undo.get(index).map(|entry| entry.id),
            Slot::Redo(index) => self.redo.get(index).map(|entry| entry.id),
        }
    }

    /// The cursor and the largest id the history holds, for a conversation to
    /// compare against on its next turn.
    pub fn mark(&self) -> HistoryMark {
        let applied = self.applied_level();
        let at = if applied == 0 {
            None
        } else {
            self.id_at_level(applied - 1)
        };
        let mut max_id = self.journal.as_ref().map(Journal::max_id).unwrap_or(0);
        for entry in self.undo.iter().chain(self.redo.iter()) {
            max_id = max_id.max(entry.id);
        }
        HistoryMark { at, max_id }
    }

    /// What changed since `mark` by anyone but `session_id`: the applied
    /// entries after its position, the steps undo took back, or the applied
    /// entries newer than a mark whose entry is gone.
    #[cfg(test)]
    pub fn since(
        &self,
        mark: &HistoryMark,
        session_id: &str,
        properties: &ProjectProperties,
    ) -> Option<OutsideChanges> {
        self.since_excluding(mark, session_id, properties, &[])
    }

    /// What changed since `mark` by anyone but `session_id`, skipping exact
    /// history entry IDs already archived in this conversation (such as an
    /// attached terminal edit) without hiding unseen human edits that preceded
    /// or followed them.
    pub fn since_excluding(
        &self,
        mark: &HistoryMark,
        session_id: &str,
        properties: &ProjectProperties,
        acknowledged: &[u64],
    ) -> Option<OutsideChanges> {
        let applied = self.applied_level();
        let found = match mark.at {
            None => Some(0),
            Some(id) => self.level_of(id),
        };
        let mut positions = Vec::new();
        let mut undone = 0;
        let mut rewritten = false;
        let mut pruned = false;
        match found {
            Some(position) if applied >= position => {
                // `position` counts entries up to the mark, so the new entries
                // start at that zero-based index. Newest first describes the
                // edits a reader needs.
                positions.extend((position..applied).rev());
            }
            Some(position) => {
                undone = position - applied;
            }
            None => {
                // Ids rise along the linear history. A mark below the oldest
                // entry it still holds was dropped by history cleanup; a mark
                // that is missing inside that range was replaced by an undo
                // branch. A history rewritten and later pruned past the mark
                // reads as pruned, because the whole range it named is gone.
                let oldest = self.id_at_level(0);
                let dropped = mark
                    .at
                    .is_some_and(|id| oldest.is_none_or(|oldest| id < oldest));
                if dropped {
                    pruned = true;
                    let at = mark.at.unwrap_or_default();
                    for position in (0..applied).rev() {
                        match self.id_at_level(position) {
                            Some(id) if id > at => positions.push(position),
                            _ => break,
                        }
                    }
                } else {
                    rewritten = true;
                    // Scanning back to the mark's largest id finds the entries
                    // it never saw.
                    for position in (0..applied).rev() {
                        match self.id_at_level(position) {
                            Some(id) if id > mark.max_id => positions.push(position),
                            _ => break,
                        }
                    }
                }
            }
        }
        let own = |author: &Author| matches!(author, Author::Agent { session: Some(session) } if session == session_id);
        // Own edits the person undid are invisible to the applied scan. Count
        // the ones the redo branch still holds and the ones a new edit
        // discarded, so the model never assumes its work still stands.
        let mut own_undone = 0usize;
        for (id, author) in &self.discarded {
            if *id > mark.max_id && own(author) {
                own_undone = own_undone.saturating_add(1).min(MAX_OUTSIDE_COUNT);
            }
        }
        for position in (applied..self.total_levels()).rev() {
            match self.id_at_level(position) {
                Some(id) if id > mark.max_id => {
                    if self.author_at(position).is_some_and(|author| own(&author)) {
                        own_undone = own_undone.saturating_add(1).min(MAX_OUTSIDE_COUNT);
                    }
                }
                _ => break,
            }
        }
        let mut listed = Vec::new();
        let mut read = 0;
        let mut remaining = positions.len();
        for &position in &positions {
            if listed.len() == MAX_OUTSIDE_ENTRIES {
                break;
            }
            read += 1;
            if let Some(id) = self.id_at_level(position)
                && acknowledged.contains(&id)
            {
                remaining = remaining.saturating_sub(1);
                continue;
            }
            let Some((author, cause, forward, inverse)) = self.applied_entry_at(position) else {
                log::warn!("[history] cannot read an entry for the outside-changes notice");
                return None;
            };
            if !own(&author) {
                listed.push((author, cause, forward, inverse));
            }
        }
        // Entries past the listed ones are counted, not read: a long run of
        // edits outside the conversation costs index lookups only, while the
        // state lock is held. The count may include the conversation's own
        // edits from calls outside a turn.
        let more = remaining.saturating_sub(read.min(remaining));
        let entries: Vec<OutsideEntry> = listed
            .into_iter()
            .map(|(author, cause, forward, inverse)| OutsideEntry {
                author,
                cause,
                changes: entry_changes(&forward, &inverse, properties),
            })
            .collect();
        if entries.is_empty() && undone == 0 && own_undone == 0 && !rewritten && !pruned {
            return None;
        }
        Some(OutsideChanges {
            entries,
            more,
            undone,
            own_undone,
            rewritten,
            pruned,
        })
    }

    /// One applied entry as its author, cause and forward-oriented patches.
    /// Applied positions live in the window or below it, never on the redo side.
    fn applied_entry_at(&self, position: usize) -> Option<(Author, EditCause, Vec<u8>, Vec<u8>)> {
        match self.slot(position)? {
            Slot::Below(position) => {
                let entry = self
                    .journal
                    .as_ref()?
                    .read_range(position..position + 1)
                    .ok()?
                    .pop()?;
                Some((entry.author, entry.cause, entry.forward, entry.inverse))
            }
            Slot::Undo(index) => {
                let entry = self.undo.get(index)?;
                Some((
                    entry.author.clone(),
                    entry.cause,
                    entry.forward.clone(),
                    entry.inverse.clone(),
                ))
            }
            Slot::Redo(_) | Slot::Above(_) => None,
        }
    }

    /// The author at any history level, from the window or the journal.
    fn author_at(&self, position: usize) -> Option<Author> {
        match self.slot(position)? {
            Slot::Below(position) | Slot::Above(position) => self
                .journal
                .as_ref()?
                .read_range(position..position + 1)
                .ok()?
                .pop()
                .map(|entry| entry.author),
            Slot::Undo(index) => self.undo.get(index).map(|entry| entry.author.clone()),
            Slot::Redo(index) => self.redo.get(index).map(|entry| entry.author.clone()),
        }
    }

    pub fn journaled(&self) -> bool {
        self.journal.is_some()
    }

    /// Whether the next undo (or redo) needs entries the window does not hold.
    pub(crate) fn needs_window(&self, undo: bool) -> bool {
        if undo {
            self.undo.is_empty() && self.below > 0
        } else {
            self.redo.is_empty() && self.above > 0
        }
    }

    /// The entry the last undo took back, as the footer describes it.
    pub fn undone_brief(&self, properties: &ProjectProperties) -> Option<Brief> {
        self.redo.last().map(|entry| Brief {
            changes: entry_changes(&entry.inverse, &entry.forward, properties),
            cause: entry.cause,
            author: entry.author.clone(),
        })
    }

    /// The entry the last redo applied again.
    pub fn redone_brief(&self, properties: &ProjectProperties) -> Option<Brief> {
        self.undo.last().map(|entry| Brief {
            changes: entry_changes(&entry.forward, &entry.inverse, properties),
            cause: entry.cause,
            author: entry.author.clone(),
        })
    }

    /// Use `journal` as the history and load the window around its cursor.
    /// The window it replaces is dropped: the journal is the history.
    pub(crate) fn attach_journal(&mut self, journal: Journal) -> Result<(), HistoryError> {
        NEXT_ENTRY_ID.fetch_max(
            journal.max_id().saturating_add(1),
            std::sync::atomic::Ordering::Relaxed,
        );
        let applied = journal.applied();
        let previous = self.journal.replace(journal);
        if let Err(error) = self.reload_window(applied) {
            self.journal = previous;
            return Err(error);
        }
        self.dirty = false;
        self.discarded.clear();
        Ok(())
    }

    /// Keep the window and write it into `journal` at the next sync. Used when
    /// the project gets a path (or a new one) and its history moves with it.
    pub(crate) fn adopt_journal(&mut self, journal: Journal, home: JournalHome) {
        NEXT_ENTRY_ID.fetch_max(
            journal.max_id().saturating_add(1),
            std::sync::atomic::Ordering::Relaxed,
        );
        if home == JournalHome::Fresh {
            // A fresh journal holds nothing beyond the window.
            self.below = 0;
            self.above = 0;
        }
        self.discarded.clear();
        self.journal = Some(journal);
        self.dirty = true;
    }

    /// Only entries after this prefix may receive new checkpoint bytes.
    /// Appending and checkpoint preparation must agree even after a partial write.
    fn journal_prefix(&self) -> usize {
        let Some(journal) = &self.journal else {
            return 0;
        };
        let base = self.below.min(journal.len());
        self.undo
            .iter()
            .chain(self.redo.iter().rev())
            .enumerate()
            .take_while(|(offset, entry)| journal.id_at(base + offset) == Some(entry.id))
            .count()
    }

    /// Write the window's changes and the cursor to the journal, then move
    /// entries beyond the window out of memory. `head` is the document text at
    /// the cursor. Nothing leaves memory unless its write succeeded.
    pub(crate) fn sync_journal(&mut self, head: &str) -> Result<(), HistoryError> {
        self.sync_document(head, None)
    }

    fn sync_document(
        &mut self,
        source: &str,
        clip: Option<&super::clip_document::ClipDocument>,
    ) -> Result<(), HistoryError> {
        let common = self.journal_prefix();
        let Some(journal) = self.journal.as_mut() else {
            return Ok(());
        };
        if self.below > journal.len() {
            // The journal lost entries the window counted on; the window's
            // own entries are rewritten from its new base.
            self.below = journal.len();
        }
        let base = self.below;
        let undo = &self.undo;
        let redo = &self.redo;
        let window = undo.len() + redo.len();
        let mut checkpoints = clip
            .map(|doc| {
                super::clip_document::Checkpoints::new(
                    doc, source, undo, redo, journal, base, common,
                )
            })
            .transpose()
            .map_err(restore_text)?;
        let at = |offset: usize| -> (&UndoEntry, bool) {
            if offset < undo.len() {
                (&undo[offset], false)
            } else {
                (&redo[redo.len() - 1 - (offset - undo.len())], true)
            }
        };
        let mut head = None;
        if common == window {
            head = checkpoints
                .take()
                .map(|writer| writer.head())
                .transpose()
                .map_err(restore_text)?;
        }
        if !(common == window && journal.len() == base + common + self.above) {
            let pending = (common..window).map(|offset| {
                let (entry, redo_side) = at(offset);
                let row = stored(entry, redo_side);
                let forward = match &mut checkpoints {
                    Some(writer) => writer
                        .forward(base + offset + 1, row.id, row.forward, row.inverse)
                        .map_err(std::io::Error::other)?,
                    None => std::borrow::Cow::Borrowed(row.forward),
                };
                // Finish the cursor while a failure can still leave the entire
                // previous index intact, including its redo entries.
                if offset + 1 == window {
                    head = checkpoints
                        .take()
                        .map(|writer| writer.head())
                        .transpose()
                        .map_err(std::io::Error::other)?;
                }
                Ok(StoredEntry {
                    forward,
                    inverse: std::borrow::Cow::Borrowed(row.inverse),
                    id: row.id,
                    at_ms: row.at_ms,
                    cause: row.cause,
                    author: row.author,
                    turn: row.turn,
                    prints: row.prints,
                    samples: row.samples,
                    scopes: row.scopes,
                })
            });
            journal
                .append_after(pending, |journal| {
                    super::clip_document::protect_clip_branch(journal, base + common)
                        .map_err(std::io::Error::other)?;
                    journal.truncate(base + common)?;
                    self.above = 0;
                    Ok(())
                })
                .map_err(io_text)?;
        }
        let applied = base + undo.len();
        journal
            .write_state(applied, head.as_deref().unwrap_or(source))
            .map_err(io_text)?;
        let kept = if clip.is_some() {
            applied - live_clip_window_len(undo, WINDOW_BYTES_PER_SIDE)
                ..applied + live_clip_window_len(redo, WINDOW_BYTES_PER_SIDE)
        } else {
            journal.cursor_window(
                applied,
                undo.len().min(MAX_UNDO),
                redo.len().min(MAX_UNDO),
                WINDOW_BYTES_PER_SIDE,
            )
        };
        let excess = kept.start - base;
        if excess > 0 {
            self.undo.drain(..excess);
            self.below += excess;
        }
        let excess = self.redo.len() - (kept.end - applied);
        if excess > 0 {
            self.redo.drain(..excess);
            self.above += excess;
        }
        self.dirty = false;
        Ok(())
    }

    /// Replace the window with the journal's entries around `applied`. The
    /// window must already be synced; a read failure changes nothing.
    pub(super) fn reload_window(&mut self, applied: usize) -> Result<(), HistoryError> {
        let journal = self.journal.as_ref().ok_or(HistoryError::NotJournaled)?;
        let len = journal.len();
        let applied = applied.min(len);
        let kept =
            journal.cursor_window(applied, WINDOW_BELOW, HISTORY_PAGE, WINDOW_BYTES_PER_SIDE);
        let low = kept.start;
        let high = kept.end;
        let older = journal.capture_range(low..applied).map_err(io_text)?;
        let newer = journal.capture_range(applied..high).map_err(io_text)?;
        let undo = older
            .entries()
            .map(|entry| entry.and_then(|entry| from_stored(entry, false)))
            .collect::<std::io::Result<Vec<_>>>()
            .map_err(io_text)?;
        let redo = newer
            .entries()
            .rev()
            .map(|entry| entry.and_then(|entry| from_stored(entry, true)))
            .collect::<std::io::Result<Vec<_>>>()
            .map_err(io_text)?;
        self.undo = undo;
        self.redo = redo;
        self.below = low;
        self.above = len - high;
        self.merge_base = None;
        self.invalidate_gestures();
        Ok(())
    }

    /// Jump to a level outside the window by streaming patches from the
    /// journal, a page at a time, onto a copy of the project. The window must
    /// be synced. A failure leaves the project and the stack unchanged.
    pub(super) fn restore_from_journal(
        &mut self,
        level: usize,
        project: &Project,
    ) -> Result<(Option<String>, Project), HistoryError> {
        if self.is_dirty() {
            return Err(HistoryError::NotSynced);
        }
        let journal = self.journal.as_ref().ok_or(HistoryError::NotJournaled)?;
        let current = self.below + self.undo.len();
        if current.max(level) > journal.len() {
            return Err(restore_text("History position out of range".into()));
        }
        let mut candidate = project.clone();
        let decode = |bytes: &[u8]| {
            compressed::decode_patch(bytes).map_err(|reason| {
                restore_text(format!(
                    "could not restore history at \"history entry\": {reason}"
                ))
            })
        };
        if level < current {
            let mut end = current;
            while end > level {
                let range = journal.cursor_window(
                    end,
                    (end - level).min(HISTORY_PAGE),
                    0,
                    WINDOW_BYTES_PER_SIDE,
                );
                let start = range.start;
                let entries = journal.capture_range(range).map_err(io_text)?;
                let patches = entries
                    .entries()
                    .rev()
                    .map(|entry| decode(&entry.map_err(io_text)?.inverse))
                    .collect::<Result<Vec<_>, _>>()?;
                candidate = diff::apply_owned_patches(candidate, &patches).map_err(|reason| {
                    restore_text(format!("could not restore history: {reason}"))
                })?;
                end = start;
            }
        } else {
            let mut start = current;
            while start < level {
                let range = journal.cursor_window(
                    start,
                    0,
                    (level - start).min(HISTORY_PAGE),
                    WINDOW_BYTES_PER_SIDE,
                );
                let end = range.end;
                let entries = journal.capture_range(range).map_err(io_text)?;
                let patches = entries
                    .entries()
                    .map(|entry| decode(&entry.map_err(io_text)?.forward))
                    .collect::<Result<Vec<_>, _>>()?;
                candidate = diff::apply_owned_patches(candidate, &patches).map_err(|reason| {
                    restore_text(format!("could not restore history: {reason}"))
                })?;
                start = end;
            }
        }
        self.reload_window(level)?;
        self.dirty = true;
        Ok((self.undo.last().map(|entry| entry.tag.clone()), candidate))
    }

    /// Capture up to one page. New and merged entries come from the live
    /// window even if the periodic writer has yet to commit them.
    pub(crate) fn capture_history_page(
        &self,
        before: Option<usize>,
        limit: usize,
        properties: &ProjectProperties,
    ) -> Result<HistoryPageRead, HistoryError> {
        let total = self.total_levels();
        let end = before.unwrap_or(total).min(total);
        let start = end.saturating_sub(limit.clamp(1, HISTORY_PAGE));
        self.capture_history_levels(start..end, properties)
    }

    /// Capture the entries a History view no longer has: every level above
    /// the ones it holds unchanged. `known` lists the ids the view holds from
    /// level `from` upward. An entry never keeps its id when its content
    /// changes (a merge takes a fresh one), so an equal id is an equal entry.
    /// More than one page of changes captures the newest page and keeps none.
    pub(crate) fn capture_history_since(
        &self,
        from: usize,
        known: &[u64],
        properties: &ProjectProperties,
    ) -> Result<(HistoryPageRead, usize), HistoryError> {
        let total = self.total_levels();
        let base = from.saturating_sub(1).min(total);
        let matched = known
            .iter()
            .take(total - base)
            .enumerate()
            .take_while(|&(offset, &id)| self.id_at_level(base + offset) == Some(id))
            .count();
        let kept = if from == 0 { 0 } else { base + matched };
        if total - kept > HISTORY_PAGE {
            let read = self.capture_history_levels(total - HISTORY_PAGE..total, properties)?;
            return Ok((read, 0));
        }
        Ok((self.capture_history_levels(kept..total, properties)?, kept))
    }

    fn journal_range(&self, from: usize, to: usize) -> Result<Option<JournalRange>, HistoryError> {
        (from < to)
            .then(|| {
                self.journal
                    .as_ref()
                    .ok_or(HistoryError::NotJournaled)?
                    .capture_range(from..to)
                    .map_err(io_text)
            })
            .transpose()
    }

    /// Forward replay needs only the print declarations it crosses. The
    /// in-memory redo side is ordered newest first. Cold entries are read by
    /// the worker from the pinned journal, never from the live document.
    pub(super) fn forward_prints(
        &self,
        level: usize,
    ) -> Result<(Vec<crate::edit_history::AudioPrint>, Option<JournalRange>), String> {
        let applied = self.applied_level();
        if level > self.total_levels() {
            return Err("No such history step".into());
        }
        let count = level.saturating_sub(applied);
        let start = applied + self.redo.len();
        if level.saturating_sub(start) > 4096 {
            return Err("Choose a shorter history jump to verify generated audio.".into());
        }
        let cold = self.journal_range(start, level)?;
        let live = self
            .redo
            .iter()
            .rev()
            .take(count)
            .flat_map(|entry| &entry.prints)
            .take(crate::project_resources::MAX_FILES + 1)
            .cloned()
            .collect();
        Ok((live, cold))
    }

    pub(crate) fn abandoned_print_rows(&self) -> Result<Option<journal::DetachedRows>, String> {
        if self.is_dirty() {
            return Err("Wait for history to finish saving.".into());
        }
        self.journal
            .as_ref()
            .ok_or("No saved history for this project.")?
            .detached_rows()
            .map_err(|e| e.to_string())
    }

    pub(crate) fn capture_media_history(&self) -> Result<MediaHistory, String> {
        // Bound the offset table. The worker streams one bounded row at a time,
        // so unrelated large patches cannot block a cross-folder save by size.
        if self.below.saturating_add(self.above) > 1_000_000 {
            return Err("Too many journal entries to verify media for Save As.".into());
        }
        let total = self.total_levels();
        let cold = [
            self.journal_range(0, self.below)
                .map_err(|e| e.to_string())?,
            self.journal_range(total - self.above, total)
                .map_err(|e| e.to_string())?,
        ];
        let mut samples = crate::edit_history::SamplePaths::default();
        let mut live = Vec::new();
        for entry in self.undo.iter().chain(&self.redo) {
            samples.extend_refs(&entry.samples)?;
            live.extend(entry.prints.iter().cloned());
        }
        Ok(MediaHistory {
            live,
            samples,
            cold,
        })
    }

    /// Capture the zero-based positions `start..end`, newest first once read.
    fn capture_history_levels(
        &self,
        std::ops::Range { start, end }: std::ops::Range<usize>,
        properties: &ProjectProperties,
    ) -> Result<HistoryPageRead, HistoryError> {
        let total = self.total_levels();
        let applied = self.applied_level();
        let window_end = applied + self.redo.len();
        let window = (start.max(self.below)..end.min(window_end))
            .map(|position| {
                if position < applied {
                    stored(&self.undo[position - self.below], false).into_owned()
                } else {
                    stored(&self.redo[window_end - 1 - position], true).into_owned()
                }
            })
            .collect();
        Ok(HistoryPageRead {
            start,
            below: self.journal_range(start, end.min(self.below))?,
            window,
            above: self.journal_range(start.max(window_end), end)?,
            properties: properties.clone(),
            page: HistoryPage {
                entries: Vec::new(),
                total,
                applied,
                journaled: self.journal.is_some(),
            },
        })
    }

    #[cfg(test)]
    pub fn history_page(
        &self,
        before: Option<usize>,
        limit: usize,
        properties: &ProjectProperties,
    ) -> Result<HistoryPage, HistoryError> {
        self.capture_history_page(before, limit, properties)?.read()
    }

    pub(crate) fn history_storage_path(&self) -> Option<&Path> {
        self.journal.as_ref().map(Journal::dir)
    }

    pub fn history_info(&self) -> HistoryInfo {
        HistoryInfo {
            total: self.total_levels(),
            applied: self.applied_level(),
            journaled: self.journal.is_some(),
            bytes: self.journal.as_ref().map(Journal::bytes).unwrap_or(0),
            pending: self.journaled() && self.is_dirty(),
            path: self
                .history_storage_path()
                .map(|path| path.display().to_string()),
        }
    }

    /// Keep the newest `keep` entries; entries above the cursor always stay.
    /// The window must be synced. Returns how many entries were dropped.
    pub(crate) fn clear_older(&mut self, keep: usize) -> Result<usize, HistoryError> {
        if self.journal.is_none() {
            let drop = self
                .total_levels()
                .saturating_sub(keep)
                .min(self.undo.len());
            self.undo.drain(..drop);
            self.dirty = true;
            return Ok(drop);
        }
        if self.is_dirty() {
            return Err(HistoryError::NotSynced);
        }
        let journal = self.journal.as_mut().expect("the journal was checked");
        let applied = journal.applied();
        if journal.len().saturating_sub(keep).min(applied) > 0
            && let Some(head) = super::clip_document::recoverable_branch_head(journal, applied)
                .map_err(restore_text)?
        {
            journal.write_state(applied, &head).map_err(io_text)?;
        }
        let dropped = journal.clear_older(keep).map_err(io_text)?;
        self.reload_window(applied - dropped)?;
        self.dirty = false;
        Ok(dropped)
    }

    /// Whether the in-memory window has changes the journal does not hold yet.
    /// A window the journal never received must not be replaced from it, or
    /// undo would apply an inverse to the wrong document.
    pub(crate) fn is_dirty(&self) -> bool {
        self.dirty
    }
}

/// Adjacent stable entry identities identify a committed history cursor.
#[derive(Debug, Clone, PartialEq, Eq, serde::Deserialize, serde::Serialize)]
pub(crate) struct HistoryCursor {
    applied: usize,
    total: usize,
    before: Option<u64>,
    after: Option<u64>,
}

impl HistoryCursor {
    pub(crate) fn captured(undo: &UndoStack) -> Option<Self> {
        undo.journaled().then(|| Self::current(undo))
    }

    pub(super) fn current(undo: &UndoStack) -> Self {
        let applied = undo.applied_level();
        Self {
            applied,
            total: undo.total_levels(),
            before: applied
                .checked_sub(1)
                .and_then(|index| undo.id_at_level(index)),
            after: undo.id_at_level(applied),
        }
    }

    pub(crate) fn entry_id(&self) -> Option<u64> {
        self.before
    }

    /// Match the journal state validated on open. A journal repaired against
    /// different project contents has a new cursor or new entry identity.
    pub(crate) fn matches(&self, undo: &UndoStack) -> bool {
        undo.journal.as_ref().is_some_and(|journal| {
            journal.head().is_some()
                && journal.applied() == self.applied
                && journal.len() == self.total
                && self
                    .applied
                    .checked_sub(1)
                    .and_then(|index| journal.id_at(index))
                    == self.before
                && journal.id_at(self.applied) == self.after
        })
    }
}

fn attachment_sha256(
    path: &Path,
    lease: Option<&ProjectLease>,
    read: impl FnOnce(&Path) -> Option<String>,
) -> std::io::Result<Option<String>> {
    // The earlier installation check does not cover changes while settling the
    // outgoing history. Recheck the stamp here before using the admitted hash.
    if let Some(lease) = lease.filter(|lease| lease.path() == path)
        && let Some(observed) = lease.observed()
    {
        lease.verify_observed()?;
        return Ok(Some(observed.hex_digest()));
    }
    Ok(read(path))
}

impl AppStateInner {
    /// A terminal edit owns its commit marker and the subsequent journal sync.
    pub(crate) fn capture_save_media(&mut self) -> Result<MediaHistory, String> {
        if self.terminal_writer.is_some() {
            return Err("Wait for the active edit to finish before copying the project.".into());
        }
        self.try_sync_history().map_err(|error| error.to_string())?;
        self.undo.capture_media_history()
    }

    /// Write the history's changes to disk. Skipped while a batch
    /// is open (its entries are provisional until it commits) and while a
    /// preview holds the document (neither side is at a history cursor).
    pub(crate) fn sync_history(&mut self) {
        // The terminal records its commit marker before the checked sync.
        if self.terminal_writer.is_none()
            && let Err(error) = self.try_sync_history()
        {
            log::warn!("[history] {error}");
        }
    }

    /// Write the history's changes to disk, reporting whether the journal now
    /// holds the window and the cursor. A caller that reloads the window from
    /// the journal must refuse when this fails.
    pub(crate) fn try_sync_history(&mut self) -> Result<(), HistoryError> {
        if self.transaction.is_some()
            || self.preview.is_some()
            || !self.undo.journaled()
            || self.history_move.is_some()
        {
            return Ok(());
        }
        if let Some(doc) = &self.authored {
            if !self.undo.is_dirty() && self.undo.journal.as_ref().and_then(Journal::head).is_some()
            {
                return Ok(());
            }
            self.undo.sync_document(&self.dsl_source, Some(doc))?;
        } else {
            self.undo.sync_journal(&self.dsl_source)?;
        }
        Ok(())
    }

    /// Whether the history has changes the journal does not hold yet.
    pub(crate) fn history_due(&self) -> bool {
        self.undo.journaled()
            && self.transaction.is_none()
            && self.preview.is_none()
            && self.history_move.is_none()
            && self.undo.is_dirty()
    }

    /// Load the window the next undo (or redo) needs from disk. Inside a batch
    /// the window cannot move, because the batch's marks index into it.
    pub(crate) fn ensure_history_window(&mut self, undo: bool) -> Result<(), HistoryError> {
        if !self.undo.needs_window(undo) {
            return Ok(());
        }
        if self.transaction.is_some() {
            return Err(HistoryError::InBatch);
        }
        self.try_sync_history()?;
        if self.undo.is_dirty() {
            return Err(HistoryError::NotSynced);
        }
        let applied = self.undo.applied_level();
        self.undo.reload_window(applied)?;
        self.undo.dirty = false;
        Ok(())
    }

    /// Open (or start) the project's history, after the document was
    /// installed. The history is found by the file's path; a file the app has
    /// none for gets the one whose recorded fingerprint matches its bytes, so
    /// a project moved or copied outside the app keeps its history. When the
    /// file differs from the document the history last recorded, one entry
    /// bridges the two, so every older entry still undoes onto the document
    /// it was recorded against.
    pub(crate) fn attach_history(&mut self, lease: Option<&ProjectLease>) {
        self.saved_clip.replace(None);
        let Some(path) = self.file_path.clone() else {
            return;
        };
        let file_sha = match attachment_sha256(&path, lease, crate::project_data::content_sha256) {
            Ok(sha) => sha,
            Err(error) => {
                if self.undo.journaled() {
                    self.undo.clear();
                }
                log::warn!("[history] skipping attachment: {}", io_text(error));
                return;
            }
        };
        // The source may have been read before an overlapping save. Only
        // trust the installed text when the file fingerprint still agrees.
        if self.authored.is_some()
            && file_sha.is_some()
            && file_sha == crate::project_data::content_sha256_bytes(self.dsl_source.as_bytes())
        {
            self.saved_clip.record(
                file_sha.clone().map(|hash| (path.clone(), hash)),
                self.authored.as_ref().and_then(|doc| doc.source_key()),
            );
        }
        let dir = journal::dir_for(&path);
        let has_history = match journal::recover_owner(&dir) {
            Ok(present) => present,
            Err(error) => {
                log::warn!("[history] {}", io_text(error));
                return;
            }
        };
        if !has_history
            && let Some(sha) = file_sha.as_deref()
            && let Some(found) = journal::find_by_fingerprint(sha, &dir, OwnerAccess::BACKGROUND)
        {
            let failed = match OwnerAccess::BACKGROUND {
                OwnerAccess::StoredOnly => found.copy_matching_history(&path).is_err(),
                OwnerAccess::Inspect => {
                    let how = if crate::project_data::is_gone(&found.marker.path) {
                        Relocation::Move
                    } else {
                        Relocation::Copy
                    };
                    crate::project_data::relocate(&found.marker.path, &path, how)
                        .history
                        .is_failure()
                }
            };
            if failed {
                log::warn!(
                    "[history] the history of {} stays where it was",
                    found.marker.path.display()
                );
            } else {
                log::info!(
                    "[history] found the history of {} by its content",
                    found.marker.path.display()
                );
            }
        }
        self.record_written(&path, file_sha);
        let mut journal = match Journal::open(&path) {
            Ok(journal) => journal,
            Err(error) => {
                log::warn!("[history] {}", io_text(error));
                return;
            }
        };
        let typed = journal
            .head()
            .filter(|head| super::clip_document::typed_head(head));
        if typed.is_some() && self.authored.is_none() {
            log::warn!("[history] opening a score leaves the clip journal untouched");
            return;
        }
        if self.authored.is_some() {
            let saved = typed.map(|head| super::clip_document::journal_head(&journal, head));
            if let Err(error) = self.undo.attach_journal(journal) {
                log::warn!("[history] {error}");
                self.undo.clear();
                return;
            }
            let saved = saved
                .map_or_else(|| self.undo.clip_head(), |result| result.map(Some))
                .and_then(|head| {
                    head.map(|head| head.retain_saved_header(self.project.ocp_version.as_deref()))
                        .transpose()
                });
            match saved {
                Ok(Some(head)) if head.source == self.dsl_source => {
                    let head = match head.into_prepared() {
                        Ok(head) => head,
                        Err(reason) => {
                            log::warn!("[history] {reason}");
                            return;
                        }
                    };
                    self.dsl_source = head.source;
                    self.authored = Some(head.document);
                    if let Some(doc) = &mut self.authored {
                        doc.project.revision = self.revision;
                    }
                    self.project = head.score;
                }
                Ok(Some(head)) => {
                    let edit =
                        UndoEdit::new("external change", UndoScope::Project).by(Author::Outside);
                    let entry = self.undo.clip_entry(
                        (&head.document, &head.source),
                        (self.authored.as_ref().unwrap(), &self.dsl_source),
                        edit,
                    );
                    match entry {
                        Ok(entry) => self.undo.push_clip_entry(entry),
                        Err(reason) => {
                            log::warn!("[history] {reason}");
                            self.undo.clear();
                            return;
                        }
                    }
                }
                Ok(None) => {}
                Err(reason) => {
                    log::warn!("[history] {reason}");
                    self.undo.clear();
                    return;
                }
            }
            self.sync_history();
            return;
        }
        let head = journal
            .head()
            .and_then(|head| crate::commands::installed_project(head).ok());
        if head.is_none() && journal.len() > 0 {
            // Patches without the document they apply to cannot be undone.
            log::warn!("[history] the history has no usable document; starting a new one");
            if let Err(error) = journal.truncate(0) {
                log::warn!("[history] {}", io_text(error));
                return;
            }
        }
        if let Err(error) = self.undo.attach_journal(journal) {
            log::warn!("[history] {error}");
            self.undo.clear();
            return;
        }
        if let Some(mut head) = head {
            if head.ocp_version.is_none()
                && oc_dsl::version::resolve(None)
                    .ok()
                    .map(|version| version.number())
                    == self.project.ocp_version.as_deref()
            {
                head.ocp_version.clone_from(&self.project.ocp_version);
            }
            if head != self.project {
                let bridge =
                    UndoEdit::new("external change", UndoScope::Project).by(Author::Outside);
                if let Err(error) = self.undo.push(head, &self.project, bridge) {
                    log::warn!("[history] {error}");
                }
            }
        }
        self.sync_history();
    }

    /// Start an empty history for a new document at `path`, so an open never
    /// adopts another project's history by content.
    pub(crate) fn start_history(&mut self, path: &std::path::Path) {
        if let Err(error) = journal::reset(path) {
            log::warn!("[history] {}", io_text(error));
        }
    }

    /// Record the content SHA-256 of the file the app just wrote, so its
    /// history is found if the file moves outside the app. The caller holds the
    /// document lock, so the marker write cannot race a history rewrite.
    pub(crate) fn record_written(&mut self, path: &std::path::Path, sha256: Option<String>) {
        let dir = journal::dir_for(path);
        let marker = journal::Marker::new(path, sha256);
        // The open journal keeps its own byte count, so it writes its marker.
        let written = match self.undo.journal.as_mut() {
            Some(journal) if journal.dir() == dir => journal.write_marker(&marker),
            _ => marker.write(&dir).map(drop),
        };
        if let Err(error) = written {
            log::warn!("[history] cannot record {}: {error}", path.display());
        }
    }

    /// Give the history its home at the document's new path. Relocation has
    /// already put the files there; this opens the journal and adopts the
    /// window, then writes any entries the move held back.
    pub(crate) fn rehome_history(&mut self, home: JournalHome, sha256: Option<String>) {
        let Some(path) = self.file_path.clone() else {
            return;
        };
        self.record_written(&path, sha256);
        match Journal::open(&path) {
            Ok(journal) => self.undo.adopt_journal(journal, home),
            Err(error) => log::warn!("[history] {}", io_text(error)),
        }
        self.history_move = None;
        self.sync_history();
    }

    /// Finish a relocation that ran after the document lock was released.
    pub(crate) fn finish_history_move(
        &mut self,
        report: crate::project_data::RelocationReport,
        sha256: Option<String>,
    ) {
        self.rehome_history(report.history_home(), sha256);
    }

    /// Keep the history unreadable and unsynced until its relocation finishes,
    /// so a concurrent undo cannot apply a patch from the folder being moved.
    pub(crate) fn begin_history_move(&mut self, pending: crate::project_data::PendingRelocation) {
        self.history_move = Some(pending);
        self.undo.dirty = true;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::project_data::{content_sha256, content_sha256_bytes};

    #[test]
    fn forward_prints_stop_at_the_requested_level_across_a_cold_boundary() {
        let root = tempfile::tempdir().unwrap();
        let _history = journal::test_root(root.path().join("history"));
        let mut journal = Journal::open(&root.path().join("project.ocp")).unwrap();
        let mut entries = (1..=5)
            .map(|id| UndoEntry {
                id,
                author: Author::Person,
                turn: Default::default(),
                prints: vec![crate::edit_history::AudioPrint {
                    original: None,
                    writer: 1,
                    serial: id,
                    bytes: 52,
                    sha256: [0; 32],
                    sample_rate: 48000,
                    frames: 1,
                    bounce: true,
                    placements: vec![],
                }],
                samples: Default::default(),
                cause: EditCause::Edit,
                forward: vec![1],
                inverse: vec![2],
                tag: String::new(),
                scopes: Default::default(),
                timestamp: UNIX_EPOCH,
            })
            .collect::<Vec<_>>();
        let durable = entries
            .iter()
            .map(|entry| stored(entry, false).into_owned())
            .collect::<Vec<_>>();
        journal.append(&durable).unwrap();
        let mut stack = UndoStack::new();
        stack.journal = Some(journal);
        stack.above = 2;
        stack.redo = entries.drain(1..3).rev().collect();
        stack.undo.push(entries.remove(0));
        for level in 1..=5 {
            let (live, cold) = stack.forward_prints(level).unwrap();
            assert_eq!(cold.is_some(), level > 3);
            let mut serials = live.iter().map(|p| p.serial).collect::<Vec<_>>();
            for row in cold.into_iter().flat_map(JournalRange::media) {
                serials.extend(row.unwrap().0.into_iter().map(|p| p.serial));
            }
            assert_eq!(serials, (2..=level as u64).collect::<Vec<_>>());
        }
        assert!(stack.forward_prints(6).is_err());
    }

    #[test]
    fn live_clip_window_does_not_charge_checkpoint_sidecars() {
        let root = tempfile::tempdir().unwrap();
        let _history = journal::test_root(root.path().join("history"));
        let mut journal = Journal::open(&root.path().join("project.ocp")).unwrap();
        let entries = (1..=3)
            .map(|id| UndoEntry {
                id,
                author: Author::Person,
                turn: Default::default(),
                prints: Vec::new(),
                samples: Default::default(),
                cause: EditCause::Edit,
                forward: vec![1; 64],
                inverse: vec![2; 64],
                tag: String::new(),
                scopes: Default::default(),
                timestamp: UNIX_EPOCH,
            })
            .collect::<Vec<_>>();
        let bytes = (3 * (std::mem::size_of::<UndoEntry>() + 128)) as u64;
        let mut durable = entries
            .iter()
            .map(|entry| stored(entry, false).into_owned())
            .collect::<Vec<_>>();
        durable[1].forward.resize(bytes as usize * 2, 0);
        journal.append(&durable).unwrap();
        assert_eq!(journal.cursor_window(3, 3, 0, bytes), 2..3);
        assert_eq!(live_clip_window_len(&entries, bytes), 3);
        assert_eq!(live_clip_window_len(&entries, 1), 1);
    }

    #[test]
    fn history_attachment_reuses_verified_bytes_without_hashing_the_file_again() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("project.ocp");
        std::fs::write(&path, b"original").unwrap();
        let mut lease = ProjectLease::acquire(&path).unwrap();
        assert_eq!(lease.read(64).unwrap(), b"original");
        let _lock = lease.commit_lock();

        assert_eq!(
            attachment_sha256(&path, Some(&lease), |_| panic!("rehashed verified file")).unwrap(),
            content_sha256_bytes(b"original")
        );
    }

    #[test]
    fn history_attachment_falls_back_when_file_evidence_is_absent() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("project.ocp");
        std::fs::write(&path, b"original").unwrap();
        let lease = ProjectLease::acquire(&path).unwrap();
        assert_eq!(
            attachment_sha256(&path, Some(&lease), content_sha256).unwrap(),
            content_sha256_bytes(b"original")
        );
        assert_eq!(
            attachment_sha256(&path, None, content_sha256).unwrap(),
            content_sha256_bytes(b"original")
        );
    }

    #[test]
    fn stale_leased_history_attachment_does_not_adopt_or_write_a_journal() {
        let root = tempfile::tempdir().unwrap();
        let _history = journal::test_root(root.path().join("history"));
        let path = root.path().join("project.ocp");
        std::fs::write(&path, b"original").unwrap();
        let mut lease = ProjectLease::acquire(&path).unwrap();
        assert_eq!(lease.read(64).unwrap(), b"original");
        let _lock = lease.commit_lock();

        let replacement = root.path().join("replacement.ocp");
        std::fs::write(&replacement, b"modified").unwrap();
        std::fs::rename(replacement, &path).unwrap();

        assert!(
            attachment_sha256(&path, Some(&lease), |_| panic!("hashed a replaced file")).is_err()
        );

        let state = crate::state::AppState::new();
        let mut inner = state.lock_inner();
        let previous = root.path().join("previous.ocp");
        inner
            .undo
            .attach_journal(Journal::open(&previous).unwrap())
            .unwrap();
        inner.file_path = Some(path.clone());
        let target_history = journal::dir_for(&path);
        assert!(!target_history.exists());

        inner.attach_history(Some(&lease));

        assert!(!inner.undo.journaled());
        assert!(!target_history.exists());
    }
}
