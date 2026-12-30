//! The project's edit history: who made each undoable edit, and the journal
//! that keeps the history in the app's data folder so it outlives the process.
//!
//! The in-memory [`crate::state::UndoStack`] holds a window of entries around
//! the cursor; [`journal::Journal`] holds all of them. The stack writes its
//! changes to the journal at settle points (a committed edit, an undo, a tick)
//! and reloads its window from it when the cursor leaves the window.

use std::cell::RefCell;

use serde::{Deserialize, Serialize};

pub mod journal;
mod samples;
#[cfg(test)]
pub(crate) use samples::MAX_SAMPLE_PATHS;
pub(crate) use samples::{SamplePaths, SampleRefs, managed_folders};
#[cfg(test)]
mod tests;

/// Who made an edit. Persisted in the journal, so variants and their fields
/// are wire names.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Author {
    /// The person at the GUI.
    #[default]
    Person,
    /// The agent of a conversation; `session` is absent for a panel turn that
    /// has no saved conversation yet.
    Agent {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        session: Option<String>,
    },
    /// An external `/call` or `/mcp` client not bound to a conversation.
    Client { owner: String },
    /// The file changed while OpenCompose was not looking at it; the entry
    /// bridges the history's last document to the file's.
    Outside,
}

impl Author {
    /// The author a caller identity (a batch owner) stands for.
    pub fn from_caller(caller: &str) -> Self {
        if crate::state::terminal_caller(caller) {
            return Self::Client {
                owner: caller.to_owned(),
            };
        }
        if let Some(session) = crate::state::caller_conversation(caller) {
            return Author::Agent {
                session: Some(session.to_owned()),
            };
        }
        if crate::state::loop_batch_owner(caller) {
            return Author::Agent { session: None };
        }
        if crate::state::is_external_caller(caller) {
            return Author::Client {
                owner: caller.to_owned(),
            };
        }
        Author::Person
    }
}

thread_local! {
    static ACTING: RefCell<Option<Author>> = const { RefCell::new(None) };
}

/// The author edits on this thread are recorded for; the person by default.
pub fn acting() -> Author {
    ACTING.with(|acting| acting.borrow().clone().unwrap_or_default())
}

/// Restores the previous acting author when dropped.
pub struct Acting(Option<Author>);

impl Drop for Acting {
    fn drop(&mut self) {
        let previous = self.0.take();
        ACTING.with(|acting| *acting.borrow_mut() = previous);
    }
}

/// Record edits made on this thread, until the guard drops, as `author`'s.
/// A tool call runs its edit on the calling thread; work it moves to another
/// thread is recorded as the person's.
pub fn act_as(author: Author) -> Acting {
    Acting(ACTING.with(|acting| acting.borrow_mut().replace(author)))
}

/// What a patch cannot say about why an entry exists. Ordinary edits are the
/// only cause the app records; older journals may name causes this build no
/// longer produces, and those load as an ordinary edit.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum EditCause {
    /// An ordinary document edit.
    #[default]
    Edit,
}

impl<'de> serde::Deserialize<'de> for EditCause {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        // The journal is untrusted input; a cause this build does not know is
        // an ordinary edit rather than a reason to lose the whole entry.
        let _ = String::deserialize(deserializer)?;
        Ok(Self::Edit)
    }
}

impl EditCause {
    /// Whether this is the default cause, which a stored entry omits.
    pub fn is_edit(&self) -> bool {
        matches!(self, Self::Edit)
    }
}

/// Provenance for one generated WAV, kept with the edit that owns it.
/// Journal data can only name the fixed generated file, never an arbitrary path.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct AudioPrint {
    /// Only an original file with a recorded identity can be reclaimed.
    /// Redo and Save As still accept a verified byte-for-byte copy.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub original: Option<crate::project_ownership::FileIdentity>,
    pub writer: u32,
    pub serial: u64,
    pub bytes: u64,
    pub sha256: [u8; 32],
    pub sample_rate: u32,
    pub frames: u64,
    pub bounce: bool,
    pub placements: Vec<oc_dsl::authored::PlacementId>,
}

impl AudioPrint {
    pub const MAX_PCM_BYTES: u64 = 128 * 1024 * 1024;

    /// Only a generated stereo float WAV gets the print budget. Allow bounded
    /// container overhead in addition to the samples counted by the renderer.
    pub fn matches_size(&self, size: u64) -> bool {
        self.frames > 0
            && self.frames <= Self::MAX_PCM_BYTES / 8
            && self.bytes == size
            && size
                .checked_sub(self.frames * 8)
                .is_some_and(|header| (44..=1024).contains(&header))
    }

    pub fn directory(writer: u32, serial: u64) -> String {
        format!("handoff-{writer}-{serial}")
    }

    pub fn relative(&self) -> std::path::PathBuf {
        std::path::Path::new("media")
            .join(Self::directory(self.writer, self.serial))
            .join("print.wav")
    }
}

/// Turn identity supplements the existing session author. A rewind entry
/// carries the original entries it reversed while it stays applied.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct TurnHistory {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) request: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(crate) reversed: Vec<u64>,
}

impl TurnHistory {
    fn is_empty(&self) -> bool {
        self.request.is_none() && self.reversed.is_empty()
    }
}

/// What the footer and the History tab show for one entry.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Brief {
    pub changes: oc_dsl::change::ChangeSet,
    pub cause: EditCause,
    pub author: Author,
}

/// Entries one outside-changes notice describes.
pub const MAX_OUTSIDE_ENTRIES: usize = 8;

/// Largest count an outside-changes notice may report.
pub const MAX_OUTSIDE_COUNT: usize = 1_000_000;

/// Longest author identity an outside-changes notice may carry.
pub const MAX_OUTSIDE_AUTHOR_CHARS: usize = 512;

/// A cursor position in a project's edit history. `at` is the entry the cursor
/// rests on after its newest applied edit; `max_id` is the largest id the
/// history holds, so a reader can tell a rewritten history from an extended one.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct HistoryMark {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub at: Option<u64>,
    pub max_id: u64,
}

/// One edit another author made while a conversation was away.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct OutsideEntry {
    pub author: Author,
    pub cause: EditCause,
    pub changes: oc_dsl::change::ChangeSet,
}

/// What changed in a project outside one conversation, and how far undo moved
/// the cursor back.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct OutsideChanges {
    /// Newest first, bounded by [`MAX_OUTSIDE_ENTRIES`].
    pub entries: Vec<OutsideEntry>,
    /// Listed edits beyond the described ones.
    pub more: usize,
    /// Steps undo took back past the conversation's mark.
    pub undone: usize,
    /// This conversation's own edits since the mark that a person undid or
    /// replaced, so the model does not assume they are still applied.
    pub own_undone: usize,
    /// Whether the entry at the mark is gone, so earlier entries may differ.
    pub rewritten: bool,
    /// Whether history cleanup dropped the entry at the mark. The earlier
    /// entries are simply no longer kept; they were not replaced.
    pub pruned: bool,
}
