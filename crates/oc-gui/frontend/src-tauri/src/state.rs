//! Application state — single source of truth for the entire DAW session.
//!
//! Lock order: the document mutex ([`AppState::lock_inner`]) is taken before a
//! project's [`crate::process_lock::ProcessLock`], a session-store lock or any
//! history file. A save or move captures a
//! [`crate::project_data::PendingRelocation`] under the document mutex, drops
//! the guard, runs the relocation, then takes the guard again to adopt the
//! history. While a relocation is pending the history stays unsynced, so no
//! writer can target the old folder. Opening a project is the exception: it
//! relocates by fingerprint before any other command can reach the new
//! document.

use std::borrow::Cow;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, Weak};
use std::time::{SystemTime, UNIX_EPOCH};

use std::collections::{HashMap, HashSet};

use serde::{Deserialize, Serialize};

use oc_dsl::ast::{self, Project};
use oc_dsl::diff::{self, compressed};
use oc_engine::preset::PresetRegistry;
use oc_engine::render_cache::RenderCache;
use oc_host::PluginInfo;
use oc_host::clap_instance::{ClapInstance, PluginParam};
use oc_host::lv2::Lv2Instance;
use oc_host::vst2::Vst2Instance;
use oc_host::vst3_instance::Vst3Instance;

#[cfg(target_os = "macos")]
use oc_host::au_instance::AuInstance;

use crate::audio::AudioState;
use crate::edit_history::Author;
use crate::edit_history::journal::Journal;
use crate::midi_live::MidiLive;

// ============================================================================
// Undo system — patch-based, scoped, gesture-driven
// ============================================================================

mod audio_export;
pub(crate) use audio_export::{AudioExport, ExportAdmission};
mod automation_history;
pub(crate) use automation_history::ScoreAutomationEdit;
pub(crate) mod clip_document;
pub(crate) mod eager_audition;
mod history_audio;
mod history_journal;
mod undo_gestures;
pub(crate) use history_journal::{HistoryCursor, JournalHome};
pub use history_journal::{HistoryError, HistoryFailure, HistoryInfo, HistoryPage};
pub(crate) use history_journal::{HistoryPageRead, MediaHistory};
use undo_gestures::GestureOwnership;
pub use undo_gestures::{
    ParameterTargetError, ParameterTargetStamp, UndoGestureError, UndoGestureToken,
};

pub(crate) const MAX_UNDO: usize = 256;
/// Entries a history page holds: the History tab and a window reload read at
/// most this many from the journal at once.
pub(crate) const HISTORY_PAGE: usize = 64;
static NEXT_TRANSACTION_ID: AtomicU64 = AtomicU64::new(0);
static NEXT_ENTRY_ID: AtomicU64 = AtomicU64::new(0);
/// Bits the wall clock leaves for the ids allocated in one millisecond. Eleven
/// bits keep ids below 2^53 until 2109.
const ENTRY_ID_TIME_SHIFT: u32 = 11;
/// Largest integer a JavaScript number represents exactly; ids reach the panel
/// and saved conversations as numbers.
pub(crate) const MAX_ENTRY_ID: u64 = (1 << 53) - 1;

/// A history entry id no entry in this process or an attached journal has.
///
/// The high bits carry the wall clock, so a fresh process or a history a New
/// replaced never reuses an id a conversation recorded for a recall. A clock
/// that moves backwards between runs could fall below an old maximum; attach
/// and adopt raise this counter above every id their journal still stores. A
/// history replaced while the process was closed stores no maximum, so the
/// scheme assumes the clock has not moved backwards across that replacement.
fn fresh_entry_id() -> u64 {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_millis() as u64)
        .unwrap_or(0);
    let base = (now << ENTRY_ID_TIME_SHIFT).min(MAX_ENTRY_ID);
    let mut last = NEXT_ENTRY_ID.load(Ordering::Relaxed);
    loop {
        let next = base.max(last.saturating_add(1)).min(MAX_ENTRY_ID);
        match NEXT_ENTRY_ID.compare_exchange_weak(last, next, Ordering::Relaxed, Ordering::Relaxed)
        {
            Ok(_) => return next,
            Err(actual) => last = actual,
        }
    }
}

/// Typed facts for one entry, both patches in their stored forward direction.
///
/// A patch that cannot be decoded yields an empty set, so a damaged entry still
/// lists and the caller reports the undo failure when it applies one.
pub(crate) fn entry_changes(
    forward: &[u8],
    inverse: &[u8],
    properties: &oc_dsl::ast::ProjectProperties,
) -> oc_dsl::change::ChangeSet {
    if let Some(changes) = clip_document::entry_changes(forward, inverse) {
        return changes;
    }
    match (
        compressed::decode_patch(forward),
        compressed::decode_patch(inverse),
    ) {
        (Ok(forward), Ok(inverse)) => oc_dsl::change::describe(&forward, &inverse, properties),
        _ => oc_dsl::change::ChangeSet {
            changes: Vec::new(),
            more: 0,
        },
    }
}

/// Owner prefix of a batch an AI panel turn opened. The suffix names the
/// conversation, so a window that reloaded can find and recover its own orphan.
pub const PANEL_BATCH_OWNER_PREFIX: &str = "panel:";

/// Owner of a batch an external `/call` or `/mcp` client opened.
pub const HTTP_BATCH_OWNER: &str = "http";

pub(crate) fn foreign_batch_error(open: &str, caller: &str) -> String {
    format!(
        "the open project transaction belongs to {open}; {caller} cannot edit or close it. \
         Wait for it to commit or roll back, then retry."
    )
}

/// Answer of a project replacement while a batch holds pre-commit edits.
pub const TRANSACTION_BLOCKS_REPLACEMENT: &str =
    "commit or roll back the active project transaction before opening another project";

/// Owner prefix of a batch an external client opened for a saved conversation.
/// It is distinct from the panel's prefix, so a panel turn and a headless client
/// bound to the same conversation never join, commit or recover each other's
/// batch.
pub const HTTP_SESSION_OWNER_PREFIX: &str = "http:";

/// Owner prefix of the batch a headless backend turn opens:
/// `turn:{request}:{conversation}`. Only the loop opens batches under it, so a
/// bound `/call` client (which runs as [`http_session_owner`]) can neither
/// join nor close a running turn's batch.
pub const TURN_BATCH_OWNER_PREFIX: &str = "turn:";

/// The owner a headless turn records on its batch. Request ids carry no `:`,
/// so the conversation is everything after the first one.
pub fn turn_batch_owner(request: &str, conversation: &str) -> String {
    format!("{TURN_BATCH_OWNER_PREFIX}{request}:{conversation}")
}

/// Whether only a backend turn opens batches under this owner. A turn holds
/// the request slot for as long as its batch is open, so such a batch found
/// while the slot is free belongs to a turn that is gone.
pub fn loop_batch_owner(owner: &str) -> bool {
    owner.starts_with(PANEL_BATCH_OWNER_PREFIX) || owner.starts_with(TURN_BATCH_OWNER_PREFIX)
}

/// The owner a panel turn records on its batch.
pub fn panel_batch_owner(conversation: Option<&str>) -> String {
    format!(
        "{PANEL_BATCH_OWNER_PREFIX}{}",
        conversation.unwrap_or("unsaved")
    )
}

/// The owner an external client's call bound to `conversation` runs as.
pub fn http_session_owner(conversation: &str) -> String {
    format!("{HTTP_SESSION_OWNER_PREFIX}{conversation}")
}

pub(crate) fn terminal_owner(session: &str) -> String {
    format!("terminal:{session}")
}

pub(crate) fn terminal_caller(caller: &str) -> bool {
    caller.starts_with("terminal:")
}

/// The saved conversation a caller acts for, on either surface. The panel's
/// placeholder for a turn that has no conversation yet names none.
pub fn caller_conversation(caller: &str) -> Option<&str> {
    caller
        .strip_prefix(PANEL_BATCH_OWNER_PREFIX)
        .filter(|id| *id != "unsaved")
        .or_else(|| caller.strip_prefix(HTTP_SESSION_OWNER_PREFIX))
        .or_else(|| caller.strip_prefix("terminal:"))
        .or_else(|| {
            caller
                .strip_prefix(TURN_BATCH_OWNER_PREFIX)
                .and_then(|rest| rest.split_once(':'))
                .map(|(_, conversation)| conversation)
        })
        .filter(|id| !id.is_empty())
}

/// A caller outside the panel, whose edits the panel learns about only through
/// a published project snapshot.
pub fn is_external_caller(caller: &str) -> bool {
    caller == HTTP_BATCH_OWNER
        || caller.starts_with(HTTP_SESSION_OWNER_PREFIX)
        || terminal_caller(caller)
}

/// One aspect of the project an edit can touch. Closed on purpose: a new
/// family needs a variant here so merging and the history stay exhaustive.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UndoScope {
    Project,
    MixerRouting,
    MixerLevels,
    Preset,
    Automation,
    PluginState,
    Transport,
}

impl UndoScope {
    /// Every undo scope.
    pub const ALL: [UndoScope; 7] = [
        UndoScope::Project,
        UndoScope::MixerRouting,
        UndoScope::MixerLevels,
        UndoScope::Preset,
        UndoScope::Automation,
        UndoScope::PluginState,
        UndoScope::Transport,
    ];

    fn bit(self) -> u8 {
        1 << self as u8
    }
}

/// A small set of scopes, stored as a bitset and serialized as name array.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct UndoScopes(u8);

impl UndoScopes {
    /// A set containing exactly one scope.
    pub fn one(scope: UndoScope) -> Self {
        Self(scope.bit())
    }

    /// A set from a list of scopes.
    pub fn of(scopes: &[UndoScope]) -> Self {
        scopes.iter().fold(Self::default(), |mut set, scope| {
            set.insert(*scope);
            set
        })
    }

    /// Add one scope.
    pub fn insert(&mut self, scope: UndoScope) {
        self.0 |= scope.bit();
    }

    /// Union another scope set.
    pub fn insert_all(&mut self, other: Self) {
        self.0 |= other.0;
    }

    /// Whether the sets share a scope.
    pub fn intersects(self, other: Self) -> bool {
        self.0 & other.0 != 0
    }

    /// Scopes in declaration order.
    pub fn iter(self) -> impl Iterator<Item = UndoScope> {
        UndoScope::ALL
            .into_iter()
            .filter(move |scope| self.0 & scope.bit() != 0)
    }
}

impl Serialize for UndoScopes {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_seq(self.iter())
    }
}

impl<'de> Deserialize<'de> for UndoScopes {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let scopes = Vec::<UndoScope>::deserialize(deserializer)?;
        Ok(Self::of(&scopes))
    }
}

/// What one edit touched and how the history records it.
#[derive(Debug, Clone)]
pub struct UndoEdit {
    /// A developer tag for logs; never shown, stored or sent.
    pub tag: String,
    /// Why the edit exists when the patches cannot say it.
    pub cause: crate::edit_history::EditCause,
    /// Who made it; `None` takes the thread's acting author.
    pub author: Option<Author>,
    pub(crate) turn: crate::edit_history::TurnHistory,
    pub scopes: UndoScopes,
    /// Append to the previous entry when the scopes intersect. Gestures merge
    /// unconditionally; outside one this is the only merge request.
    pub merge: bool,
}

impl UndoEdit {
    /// An edit in one scope with a developer tag for logs.
    pub fn new(tag: impl Into<String>, scope: UndoScope) -> Self {
        Self {
            tag: tag.into(),
            cause: crate::edit_history::EditCause::Edit,
            author: None,
            turn: Default::default(),
            scopes: UndoScopes::one(scope),
            merge: false,
        }
    }

    /// Record why the edit exists, beyond what its patches describe.
    #[cfg(test)]
    pub fn cause(mut self, cause: crate::edit_history::EditCause) -> Self {
        self.cause = cause;
        self
    }

    /// Record the edit as `author`'s, whatever the acting author is.
    pub fn by(mut self, author: Author) -> Self {
        self.author = Some(author);
        self
    }

    /// Add another scope to the edit.
    pub fn with_scope(mut self, scope: UndoScope) -> Self {
        self.scopes.insert(scope);
        self
    }

    /// Declare this edit as a continuation of the previous one.
    #[cfg(test)]
    pub fn merge(mut self) -> Self {
        self.merge = true;
        self
    }
}

/// A single entry in the undo stack — stores a compressed forward patch and its inverse.
#[derive(Clone)]
pub struct UndoEntry {
    pub(crate) prints: Vec<crate::edit_history::AudioPrint>,
    pub(crate) samples: crate::edit_history::SampleRefs,
    /// Identity in the journal; a merge into the entry gives it a new one.
    pub id: u64,
    pub author: Author,
    pub(crate) turn: crate::edit_history::TurnHistory,
    /// Why the entry exists when the patches cannot say it.
    pub cause: crate::edit_history::EditCause,
    /// Compressed forward patch (old → new). Stored for potential re-apply (redo).
    pub forward: Vec<u8>,
    /// Compressed inverse patch (new → old). Applied to undo.
    pub inverse: Vec<u8>,
    /// A developer tag for logs; never shown, stored or sent.
    pub tag: String,
    /// Scopes this entry touched.
    pub scopes: UndoScopes,
    /// When the gesture that produced this entry started.
    pub timestamp: SystemTime,
}

/// One level of the history as the UI and the agent panel see it.
#[derive(Debug, Clone, Serialize)]
pub struct UndoHistoryEntry {
    /// Undo level: 1 is the oldest kept edit; levels above `applied` are redo.
    pub index: usize,
    /// The entry's id. Changing an entry gives it a new one, so a view can
    /// tell which entries it already holds are still current.
    pub id: u64,
    /// The typed facts the entry's patches describe.
    pub changes: oc_dsl::change::ChangeSet,
    /// Why the entry exists when the patches cannot say it.
    pub cause: crate::edit_history::EditCause,
    pub author: Author,
    pub scopes: UndoScopes,
    /// Milliseconds since the Unix epoch.
    pub timestamp: u64,
    pub applied: bool,
}

/// Position in the undo/redo history, used by transaction rollback and squash.
#[derive(Debug, Clone, Copy)]
pub struct UndoMark {
    undo: usize,
    redo: usize,
}

/// An open gesture: every push after the first until the matching end merges.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct GestureState {
    scopes: UndoScopes,
    /// Synchronous legacy nesting; owned memberships are tracked separately.
    depth: u32,
    /// Whether a push already opened the entry that later pushes merge into.
    push_started: bool,
}

/// A copy of both stacks; see [`UndoStack::take_copy`].
pub struct UndoHistory {
    undo: Vec<UndoEntry>,
    redo: Vec<UndoEntry>,
    below: usize,
    above: usize,
}

/// The undo/redo stack, managed entirely on the backend.
///
/// With a journal attached the vectors are a window of the history: `below`
/// entries older than `undo` and `above` entries newer than `redo` live only
/// in the journal. Without one (a document with no file) the vectors are the
/// whole history, capped at [`MAX_UNDO`].
pub struct UndoStack {
    undo: Vec<UndoEntry>,
    redo: Vec<UndoEntry>,
    journal: Option<Journal>,
    below: usize,
    above: usize,
    /// Entries in the window or its base that the journal has not received.
    dirty: bool,
    /// Project before the newest edit; the base for a merged patch.
    merge_base: Option<Project>,
    /// Non-reusing identity for staged history publication; None fails closed.
    history_epoch: Option<u64>,
    /// Open gesture, if any.
    gesture: Option<GestureState>,
    gesture_ownership: GestureOwnership,
    /// Ids and authors of entries a redo branch discarded, so a conversation
    /// learns that its own edits are no longer applied. Kept across window
    /// reloads; only a clear or a new journal attachment empties it.
    discarded: Vec<(u64, Author)>,
    /// Test-only switch: fail patch encoding, which cannot fail otherwise.
    #[cfg(test)]
    fail_encode: bool,
}

impl UndoStack {
    pub fn new() -> Self {
        Self {
            undo: Vec::new(),
            redo: Vec::new(),
            journal: None,
            below: 0,
            above: 0,
            dirty: false,
            merge_base: None,
            history_epoch: Some(0),
            gesture: None,
            gesture_ownership: GestureOwnership::default(),
            discarded: Vec::new(),
            #[cfg(test)]
            fail_encode: false,
        }
    }

    /// The applied and undone entries the window currently holds.
    #[cfg(test)]
    pub(crate) fn undo_entries(&self) -> &[UndoEntry] {
        &self.undo
    }

    /// The undone entries the window currently holds, oldest first.
    #[cfg(test)]
    pub(crate) fn redo_entries(&self) -> &[UndoEntry] {
        &self.redo
    }

    fn join_gesture(&mut self, scope: UndoScope) {
        match &mut self.gesture {
            Some(gesture) => gesture.scopes.insert(scope),
            None => {
                self.gesture = Some(GestureState {
                    scopes: UndoScopes::one(scope),
                    depth: 0,
                    push_started: false,
                });
            }
        }
    }

    /// Synchronous legacy nesting joins the same merge entry as owned gestures.
    pub fn begin_gesture(&mut self, scope: UndoScope) {
        self.join_gesture(scope);
        if let Some(gesture) = &mut self.gesture {
            gesture.depth += 1;
        }
    }

    /// Close only a legacy nesting level; owned memberships are independent.
    pub fn end_gesture(&mut self) {
        if let Some(gesture) = &mut self.gesture {
            gesture.depth = gesture.depth.saturating_sub(1);
        }
        self.close_gesture_if_unowned();
    }

    /// Join the shared merge entry with an exact close owner. Concurrent owners
    /// still merge their edits until all memberships and legacy levels close.
    pub fn begin_owned_gesture(
        &mut self,
        scope: UndoScope,
    ) -> Result<UndoGestureToken, UndoGestureError> {
        let token = self.gesture_ownership.begin()?;
        self.join_gesture(scope);
        Ok(token)
    }

    /// Read-only capture; it never creates a membership or changes undo merging.
    pub fn parameter_target_stamp(&self) -> Option<&ParameterTargetStamp> {
        self.gesture_ownership.parameter_target_stamp()
    }

    pub fn require_parameter_target_stamp(
        &self,
        expected: &ParameterTargetStamp,
    ) -> Result<(), ParameterTargetError> {
        self.gesture_ownership
            .require_parameter_target_stamp(expected)
    }

    /// Mutation admission must check this under the same project mutex as its write.
    pub fn is_owned_gesture_active(&self, token: &UndoGestureToken) -> bool {
        self.gesture_ownership.contains(token)
    }

    /// Unknown, repeated and invalidated tokens leave every live owner intact.
    pub fn end_owned_gesture(&mut self, token: &UndoGestureToken) -> bool {
        if !self.gesture_ownership.close(token) {
            return false;
        }
        self.close_gesture_if_unowned();
        true
    }

    fn close_gesture_if_unowned(&mut self) {
        if self.gesture.is_some_and(|gesture| gesture.depth == 0)
            && !self.gesture_ownership.has_owned()
        {
            self.gesture = None;
        }
    }

    /// Structural edits expire asynchronous owners without consuming legacy nesting.
    pub(crate) fn invalidate_owned_gestures(&mut self) {
        self.advance_history_epoch();
        self.gesture_ownership.invalidate();
        self.close_gesture_if_unowned();
    }

    fn invalidate_gestures(&mut self) {
        self.advance_history_epoch();
        self.gesture = None;
        self.gesture_ownership.invalidate();
    }

    pub fn is_in_gesture(&self) -> bool {
        self.gesture.is_some()
    }

    /// Record an edit. Inside a gesture, the first push opens the entry and the
    /// ones that follow merge into it; outside one, only a caller that asked to
    /// merge and whose scopes intersect the newest entry appends to it.
    /// Takes `old` by value so it can be moved into `merge_base` without cloning.
    ///
    /// Returns an error when the patch cannot be encoded: the edit then has no
    /// history level, which the caller reports rather than hides.
    pub fn push(&mut self, old: Project, new: &Project, edit: UndoEdit) -> Result<(), String> {
        self.push_at(old, new, edit, SystemTime::now())
    }

    fn push_at(
        &mut self,
        old: Project,
        new: &Project,
        edit: UndoEdit,
        timestamp: SystemTime,
    ) -> Result<(), String> {
        if undo_gestures::target_topology_changed(&old, new) {
            // Structural publication expires ownership even if encoding fails.
            self.invalidate_owned_gestures();
        }
        let staged = self.stage_push_at(old, new, edit, timestamp)?;
        self.commit_staged_push(staged)
    }

    /// Encode a patch for storage; the test switch makes the error path reachable.
    fn encode(&self, patch: &diff::ProjectPatch) -> Result<Vec<u8>, String> {
        #[cfg(test)]
        if self.fail_encode {
            return Err("test build: patch encoding failed".to_string());
        }
        compressed::encode_patch(patch)
    }

    /// Undo: decode the inverse, apply it, then move the entry to the redo stack.
    ///
    /// A corrupt entry stays on the undo stack and the project is untouched, so
    /// the caller can report that nothing was undone.
    #[cfg(test)]
    pub fn undo(&mut self, project: &mut Project) -> Result<String, String> {
        let (tag, candidate) = self.undo_candidate(project)?;
        *project = candidate;
        Ok(tag)
    }

    fn undo_candidate(&mut self, project: &Project) -> Result<(String, Project), String> {
        let Some(entry) = self.undo.last() else {
            return Err("Nothing to undo".to_string());
        };
        let inverse = compressed::decode_patch(&entry.inverse).map_err(|reason| {
            log::error!(
                "[undo] cannot decode the inverse patch for \"{}\": {reason}",
                entry.tag
            );
            format!("could not undo \"{}\": {reason}", entry.tag)
        })?;
        let candidate = diff::apply_owned_patches(project.clone(), [&inverse])
            .map_err(|reason| format!("could not undo \"{}\": {reason}", entry.tag))?;
        let entry = self.undo.pop().expect("the entry was just read");
        let tag = entry.tag.clone();

        // Move to redo stack (swap forward/inverse for redo)
        self.redo.push(UndoEntry {
            forward: entry.inverse,
            inverse: entry.forward,
            ..entry
        });

        // A new edit after this starts a fresh entry, never a merged one.
        self.merge_base = None;
        self.invalidate_gestures();
        self.dirty = true;

        Ok((tag, candidate))
    }

    /// Redo: apply the forward patch (which is stored as inverse in redo entry).
    #[cfg(test)]
    pub fn redo(&mut self, project: &mut Project) -> Result<String, String> {
        let (tag, candidate) = self.redo_candidate(project)?;
        *project = candidate;
        Ok(tag)
    }

    fn redo_candidate(&mut self, project: &Project) -> Result<(String, Project), String> {
        let entry = self
            .redo
            .last()
            .ok_or_else(|| "Nothing to redo".to_string())?;
        let forward = compressed::decode_patch(&entry.inverse)
            .map_err(|reason| format!("could not redo \"{}\": {reason}", entry.tag))?;
        let candidate = diff::apply_owned_patches(project.clone(), [&forward])
            .map_err(|reason| format!("could not redo \"{}\": {reason}", entry.tag))?;
        let entry = self
            .redo
            .pop()
            .expect("the entry was decoded before removal");
        let tag = entry.tag.clone();

        // Move back to undo stack
        self.undo.push(UndoEntry {
            forward: entry.inverse,
            inverse: entry.forward,
            ..entry
        });

        self.merge_base = None;
        self.invalidate_gestures();
        self.dirty = true;

        Ok((tag, candidate))
    }

    /// Move the cursor to `level` applied edits (0 = state before the first
    /// entry), using the stored patches. Returns the name now on top.
    #[cfg(test)]
    pub fn restore_undo_level(
        &mut self,
        level: usize,
        project: &mut Project,
    ) -> Result<Option<String>, String> {
        let (tag, candidate) = self.restore_candidate(level, project)?;
        *project = candidate;
        Ok(tag)
    }

    fn restore_candidate(
        &mut self,
        level: usize,
        project: &Project,
    ) -> Result<(Option<String>, Project), String> {
        let total = self.total_levels();
        if level > total {
            return Err(format!(
                "undo level {level} is beyond the {total}-level history"
            ));
        }
        if level < self.below || level > self.below + self.undo.len() + self.redo.len() {
            return self
                .restore_from_journal(level, project)
                .map_err(String::from);
        }
        let level = level - self.below;
        // Decode and apply the entire jump before moving either stack: a later
        // malformed operation must not leave an earlier edit applied.
        let entries: Vec<_> = if self.undo.len() > level {
            self.undo
                .iter()
                .rev()
                .take(self.undo.len() - level)
                .collect()
        } else {
            self.redo
                .iter()
                .rev()
                .take(level - self.undo.len())
                .collect()
        };
        let patches = entries
            .into_iter()
            .map(|entry| {
                compressed::decode_patch(&entry.inverse).map_err(|reason| {
                    format!("could not restore history at \"{}\": {reason}", entry.tag)
                })
            })
            .collect::<Result<Vec<_>, _>>()?;
        let candidate = diff::apply_owned_patches(project.clone(), &patches)
            .map_err(|reason| format!("could not restore history: {reason}"))?;
        self.move_cursor(level);
        Ok((self.undo.last().map(|entry| entry.tag.clone()), candidate))
    }

    fn move_cursor(&mut self, level: usize) {
        while self.undo.len() > level {
            let entry = self.undo.pop().expect("history length was checked");
            self.redo.push(UndoEntry {
                forward: entry.inverse,
                inverse: entry.forward,
                ..entry
            });
        }
        while self.undo.len() < level {
            let entry = self.redo.pop().expect("history length was checked");
            self.undo.push(UndoEntry {
                forward: entry.inverse,
                inverse: entry.forward,
                ..entry
            });
        }
        self.merge_base = None;
        self.invalidate_gestures();
        self.dirty = true;
    }

    /// Ordered history of the in-memory window: applied entries oldest first,
    /// then the redo levels. Levels count from the oldest kept entry.
    pub fn history(&self, properties: &oc_dsl::ast::ProjectProperties) -> Vec<UndoHistoryEntry> {
        let applied = self.below + self.undo.len();
        self.undo
            .iter()
            .enumerate()
            .map(|(offset, entry)| {
                Self::history_entry(self.below + offset + 1, entry, true, properties)
            })
            .chain(self.redo.iter().rev().enumerate().map(|(offset, entry)| {
                Self::history_entry(applied + offset + 1, entry, false, properties)
            }))
            .collect()
    }

    fn history_entry(
        index: usize,
        entry: &UndoEntry,
        applied: bool,
        properties: &oc_dsl::ast::ProjectProperties,
    ) -> UndoHistoryEntry {
        // A redo entry stores its patches swapped, so normalize them to the
        // forward direction before describing either side.
        let changes = if applied {
            entry_changes(&entry.forward, &entry.inverse, properties)
        } else {
            entry_changes(&entry.inverse, &entry.forward, properties)
        };
        UndoHistoryEntry {
            index,
            id: entry.id,
            changes,
            cause: entry.cause,
            author: entry.author.clone(),
            scopes: entry.scopes,
            timestamp: entry
                .timestamp
                .duration_since(UNIX_EPOCH)
                .map(|elapsed| elapsed.as_millis() as u64)
                .unwrap_or(0),
            applied,
        }
    }

    pub fn can_undo(&self) -> bool {
        !self.undo.is_empty() || self.below > 0
    }

    pub fn can_redo(&self) -> bool {
        !self.redo.is_empty() || self.above > 0
    }

    pub fn rollback_mark(&self) -> UndoMark {
        UndoMark {
            undo: self.undo.len(),
            redo: self.redo.len(),
        }
    }

    /// Both stacks as they are, for an operation that must put them back
    /// exactly: a truncation to a mark cannot return redo entries that a new
    /// edit cleared, or an undo entry that the push evicted.
    pub fn take_copy(&self) -> UndoHistory {
        UndoHistory {
            undo: self.undo.clone(),
            redo: self.redo.clone(),
            below: self.below,
            above: self.above,
        }
    }

    /// Puts back what [`Self::take_copy`] took. The journal catches up at the
    /// next sync, which compares the window with it entry by entry.
    pub fn put_back(&mut self, history: UndoHistory) {
        self.undo = history.undo;
        self.redo = history.redo;
        self.below = history.below;
        self.above = history.above;
        self.merge_base = None;
        self.invalidate_gestures();
        self.dirty = true;
    }

    /// Drop edits recorded after `mark`, e.g. when a transaction rolls back.
    pub fn restore(&mut self, mark: UndoMark) {
        self.undo.truncate(mark.undo.min(self.undo.len()));
        self.redo.truncate(mark.redo.min(self.redo.len()));
        self.merge_base = None;
        self.invalidate_gestures();
        self.dirty = true;
    }

    /// Put back applied entries a batch undid from below its mark, oldest
    /// first, after [`Self::restore`] removed what the batch added.
    pub fn restore_base_entries(&mut self, entries: impl IntoIterator<Item = UndoEntry>) {
        self.undo.extend(entries);
        self.dirty = true;
    }

    /// Replace the edits recorded after `mark` with one entry for each maximal
    /// run of the batch owner's entries. A foreign author's entry keeps its own
    /// patches, cause, scopes and timestamp in place, so a person's edit inside
    /// a batch stays theirs and `since` reports it to the next turn.
    pub fn squash_since(
        &mut self,
        mark: UndoMark,
        old: Cow<'_, Project>,
        new: &Project,
        edit: UndoEdit,
    ) {
        let cut = mark.undo.min(self.undo.len());
        let owner = edit
            .author
            .clone()
            .unwrap_or_else(crate::edit_history::acting);
        let entries = self.undo[cut..].to_vec();
        let now = SystemTime::now();
        let rebuilt = self.rebuilt_batch(&old, &entries, new, &owner, &edit, now);
        let (replacement, merge_base) = match rebuilt {
            Some(rebuilt) => rebuilt,
            None => (
                self.combined_batch(&old, new, &entries, &edit, &owner, now)
                    .into_iter()
                    .collect(),
                Some(old.into_owned()),
            ),
        };
        self.undo.truncate(cut);
        self.drop_redo();
        self.undo.extend(replacement);
        self.cap_unjournaled();
        self.merge_base = merge_base;
        self.invalidate_gestures();
        self.dirty = true;
    }

    /// Rebuild the batch from its recorded forward patches. `None` means the
    /// chain no longer reaches `new` (an undo moved the cursor below the batch
    /// base), so the caller combines the whole batch instead.
    fn rebuilt_batch(
        &self,
        old: &Project,
        entries: &[UndoEntry],
        new: &Project,
        owner: &Author,
        edit: &UndoEdit,
        now: SystemTime,
    ) -> Option<(Vec<UndoEntry>, Option<Project>)> {
        let mut cursor = old.clone();
        let mut rebuilt = Vec::new();
        let mut merge_base = None;
        let mut run_start: Option<Project> = None;
        let mut run_scopes = UndoScopes::default();
        for entry in entries {
            let patch = match compressed::decode_patch(&entry.forward) {
                Ok(patch) => patch,
                Err(error) => {
                    log::error!("[undo] cannot decode a batch entry: {error}");
                    return None;
                }
            };
            if entry.author == *owner {
                if run_start.is_none() {
                    run_start = Some(cursor.clone());
                    run_scopes = UndoScopes::default();
                }
                run_scopes.insert_all(entry.scopes);
                if let Err(error) = diff::apply_patch(&mut cursor, &patch) {
                    log::error!("[undo] cannot reconstruct the transaction history: {error}");
                    return None;
                }
                continue;
            }
            if let Some(start) = run_start.take() {
                match self.combined_entry(&start, &cursor, &run_scopes, edit, owner, now) {
                    Ok(Some(entry)) => rebuilt.push(entry),
                    Ok(None) => {}
                    Err(()) => return None,
                }
            }
            merge_base = Some(cursor.clone());
            if let Err(error) = diff::apply_patch(&mut cursor, &patch) {
                log::error!("[undo] cannot reconstruct the transaction history: {error}");
                return None;
            }
            rebuilt.push(entry.clone());
        }
        if let Some(start) = run_start.take() {
            match self.combined_entry(&start, &cursor, &run_scopes, edit, owner, now) {
                Ok(Some(entry)) => {
                    merge_base = Some(start);
                    rebuilt.push(entry);
                }
                Ok(None) => {}
                Err(()) => return None,
            }
        }
        if cursor != *new {
            return None;
        }
        Some((rebuilt, merge_base.or_else(|| Some(old.clone()))))
    }

    /// One entry from `from` to `to` for the batch owner. `Err` means the
    /// patches could not be built; `Ok(None)` means the run changed nothing.
    fn combined_entry(
        &self,
        from: &Project,
        to: &Project,
        run_scopes: &UndoScopes,
        edit: &UndoEdit,
        owner: &Author,
        now: SystemTime,
    ) -> Result<Option<UndoEntry>, ()> {
        let patch = match diff::diff(from, to) {
            Ok(Some(patch)) => patch,
            Ok(None) => return Ok(None),
            Err(error) => {
                log::error!("[undo] cannot compare the transaction history: {error}");
                return Err(());
            }
        };
        let inverse = diff::invert_patch(from, to, &patch);
        let (Ok(forward), Ok(inverse)) = (self.encode(&patch), self.encode(&inverse)) else {
            log::error!("[undo] cannot encode the transaction history entry");
            return Err(());
        };
        let mut scopes = edit.scopes;
        scopes.insert_all(*run_scopes);
        Ok(Some(UndoEntry {
            id: fresh_entry_id(),
            author: owner.clone(),
            turn: edit.turn.clone(),
            prints: Vec::new(),
            samples: Default::default(),
            cause: edit.cause,
            forward,
            inverse,
            tag: edit.tag.clone(),
            scopes,
            timestamp: now,
        }))
    }

    /// The whole batch as one entry, for a batch whose recorded chain no longer
    /// reconstructs the document, as when undo moved the cursor below its base.
    fn combined_batch(
        &self,
        old: &Project,
        new: &Project,
        entries: &[UndoEntry],
        edit: &UndoEdit,
        owner: &Author,
        now: SystemTime,
    ) -> Option<UndoEntry> {
        let mut scopes = edit.scopes;
        for entry in entries {
            scopes.insert_all(entry.scopes);
        }
        self.combined_entry(old, new, &scopes, edit, owner, now)
            .ok()
            .flatten()
    }

    pub fn clear(&mut self) {
        self.advance_history_epoch();
        self.undo.clear();
        self.redo.clear();
        self.discarded.clear();
        self.journal = None;
        self.below = 0;
        self.above = 0;
        self.merge_base = None;
        self.gesture = None;
        self.gesture_ownership.replace_document();
        self.dirty = false;
    }
}

// ============================================================================
// App state
// ============================================================================

/// Orders whole-patch loads. A click that lands while another load is still
/// running supersedes it, so the newest patch is the one that is applied.
#[derive(Default)]
pub struct PatchLoadGate {
    issued: AtomicU64,
}

impl PatchLoadGate {
    /// Claim the newest request. The ticket identifies it for [`Self::superseded`].
    pub fn begin(&self) -> u64 {
        self.issued.fetch_add(1, Ordering::SeqCst) + 1
    }

    /// True when a later request has already claimed the load.
    pub fn superseded(&self, ticket: u64) -> bool {
        self.issued.load(Ordering::SeqCst) > ticket
    }
}

/// A VST3 instance that is not in the playback graph: the editor preview, its
/// parameter panel and its state capture share it.
///
/// The instance has its own lock so a keep-alive block or a parameter read
/// never holds the document mutex. The document lock is always taken first
/// when both are needed; nothing may take them the other way round.
pub type Vst3Preview = Arc<Mutex<Vst3Instance>>;

/// Lock a preview instance, recovering from a poisoned mutex.
pub fn lock_vst3_preview(preview: &Vst3Preview) -> MutexGuard<'_, Vst3Instance> {
    preview.lock().unwrap_or_else(|error| error.into_inner())
}

/// The controller-edit source of a single open VST3 preset editor.
pub(crate) enum Vst3EditorTouches {
    #[cfg(any(target_os = "macos", test))]
    Preview {
        bus: Option<Arc<oc_host::param_edit::ParamEditBus>>,
        opening_touch: Option<(u32, u32)>,
    },
    Helper(oc_host::param_edit::HelperTouchBus),
}

impl Vst3EditorTouches {
    #[cfg(any(target_os = "macos", test))]
    pub(crate) fn preview(bus: Option<Arc<oc_host::param_edit::ParamEditBus>>) -> Self {
        let opening_touch = bus.as_ref().and_then(|bus| bus.native_touch());
        Self::Preview { bus, opening_touch }
    }

    pub(crate) fn bus(&self, _preset: &str) -> Option<Arc<oc_host::param_edit::ParamEditBus>> {
        match self {
            #[cfg(any(target_os = "macos", test))]
            Self::Preview { bus, .. } => {
                let bus = bus.as_ref()?;
                let current = oc_host::param_edit::existing_bus(_preset)?;
                Arc::ptr_eq(&current, bus).then_some(current)
            }
            Self::Helper(bus) => bus.get().cloned(),
        }
    }

    pub(crate) fn after_open(&self, _receipt: (u32, u32)) -> bool {
        match self {
            #[cfg(any(target_os = "macos", test))]
            Self::Preview { opening_touch, .. } => *opening_touch != Some(_receipt),
            Self::Helper(_) => true,
        }
    }
}

/// An open window owns this token even when the preview instance is reused.
pub(crate) struct Vst3EditorSession {
    pub(crate) id: u64,
    preview: Weak<Mutex<Vst3Instance>>,
    pub(crate) touches: Vst3EditorTouches,
}

impl Vst3EditorSession {
    pub(crate) fn new(preview: &Vst3Preview, touches: Vst3EditorTouches) -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        Self {
            id: NEXT.fetch_add(1, Ordering::Relaxed),
            preview: Arc::downgrade(preview),
            touches,
        }
    }

    fn owns(&self, preview: &Vst3Preview) -> bool {
        std::ptr::eq(self.preview.as_ptr(), Arc::as_ptr(preview))
    }
}

/// Parameter inventory last handed to the UI, per preset.
///
/// Enumerating is the expensive part of a plugin poll — a documented
/// 737-parameter plugin costs a count plus an info record and a value per
/// parameter — so the list is kept until the plugin reports a change or the
/// caller refreshes it on purpose.
#[derive(Default)]
pub struct ParamCache {
    entries: HashMap<String, Vec<PluginParam>>,
}

impl ParamCache {
    /// The cached inventory, or `None` when it must be enumerated again.
    pub fn get(&self, preset: &str) -> Option<&[PluginParam]> {
        self.entries.get(preset).map(Vec::as_slice)
    }

    /// Keep an inventory for the next poll, replacing any older one.
    pub fn store(&mut self, preset: &str, params: Vec<PluginParam>) {
        self.entries.insert(preset.to_owned(), params);
    }

    /// Drop one preset's inventory; a reported change invalidates it.
    pub fn invalidate(&mut self, preset: &str) {
        self.entries.remove(preset);
    }

    pub fn clear(&mut self) {
        self.entries.clear();
    }
}

pub struct AppState {
    pub(crate) preview_focus: crate::preview_focus::PreviewFocus,
    /// Linearizes project-load request acceptance and final replacement.
    pub(crate) project_load_epoch: Mutex<u64>,
    pub(crate) sample_add: crate::commands::SampleAddSlot,
    /// Serializes off-lock writes through the history update. Only Exit
    /// can block here, and only after releasing the document.
    pub(crate) project_flush: Mutex<()>,
    pub(crate) transport_pause_intent: Arc<AtomicBool>,
    pub(crate) audition_pause_intent: Arc<AtomicBool>,
    pub inner: Arc<Mutex<AppStateInner>>,
    published: std::sync::Condvar,
    /// Coalesces rapid patch clicks so only the newest one mutates the project.
    pub patch_load: PatchLoadGate,
    /// Off-thread preset audition, its instance cache and readiness status.
    pub audition: Arc<crate::audition::AuditionController>,
    /// Level-matched A/B pair rendered from two candidate patches.
    pub ab: crate::ab_audition::AbController,
    /// Serialises agent range renders without blocking the editor or UI render.
    pub range_render_lock: Mutex<()>,
    pub(crate) trials: Mutex<crate::agent_tools::clips::trials::Trials>,
    pub(crate) eager: Arc<oc_engine::eager::EagerAuditions>,
    /// Serialises plugin instantiation so two loads do not race for the same module.
    pub plugin_load_lock: Mutex<()>,
    /// Full render reused by `render_range`; keyed by content epoch and rate.
    pub range_cache: Mutex<Option<RangeCacheEntry>>,
    /// Pre-transaction render kept while a batch is open; a rollback serves it.
    pub range_cache_hold: Mutex<Option<RangeCacheEntry>>,
    pub(crate) sampler_coverage: oc_engine::authored_routes::SamplerPreflightCache,
    /// Narrow agent windows per project revision; an agent-session property.
    pub window_guard: Mutex<crate::window_guard::WindowGuard>,
    audio_exports: Arc<Mutex<audio_export::AudioExports>>,
    /// Receipts remain owned by actual native workers, independently of awaiters.
    pub(crate) native_jobs: Arc<crate::native_jobs::NativeJobs>,
}

pub(crate) struct DocumentEdit<'a>(&'a AppState);

impl Drop for DocumentEdit<'_> {
    fn drop(&mut self) {
        self.0
            .inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .terminal_writer = None;
        self.0.published.notify_all();
    }
}

impl AppStateInner {
    fn foreign_writer(&self) -> bool {
        self.terminal_writer
            .is_some_and(|id| id != std::thread::current().id())
    }
}

/// The master and at most one row selection travel together across rollback.
/// They share a revision and rate but have different source and bus graphs.
pub struct RangeCacheEntry {
    base: crate::commands::DocumentBase,
    sample_rate: u32,
    master: Option<Box<RenderCache>>,
    selection: Option<(Vec<usize>, Box<RenderCache>)>,
}

impl RangeCacheEntry {
    fn same_source(&self, base: crate::commands::DocumentBase, sample_rate: u32) -> bool {
        self.sample_rate == sample_rate && self.base.same_document(base)
    }

    // Rollback advances the revision but restores its original content epoch.
    fn current(&self, base: crate::commands::DocumentBase, sample_rate: u32) -> bool {
        self.same_source(base, sample_rate) && self.base.content_epoch == base.content_epoch
    }
}

/// Facts captured under the same lock as the transaction transition.
pub(crate) struct TransactionSnapshot {
    pub revision: u64,
    pub content_epoch: u64,
    pub dirty: bool,
    pub track_count: usize,
}

#[derive(Clone, Copy)]
pub(crate) struct TransactionPublication {
    pub(crate) before: crate::commands::DocumentBase,
    pub(crate) after: crate::commands::DocumentBase,
    pub(crate) batch: u64,
}

pub(crate) struct ClosedTransaction {
    /// History identity captured before any other author can change the cursor.
    pub(crate) journal_entry: Option<u64>,
    pub(crate) label: String,
    pub(crate) snapshot: TransactionSnapshot,
    pub(crate) publish: bool,
    pub(crate) publication: TransactionPublication,
    pub(crate) base: Option<TransactionBase>,
}

#[derive(Clone, Copy)]
pub(crate) enum TransactionBaseMode {
    Close,
    RetainBase,
}

#[derive(Clone, Copy)]
pub(crate) enum TransactionAction {
    Commit,
    Rollback,
}

pub(crate) struct TransactionBase {
    pub(crate) stamp: crate::commands::DocumentBase,
    pub(crate) dirty: bool,
    pub(crate) authored: Option<clip_document::ClipDocument>,
    pub(crate) project: Project,
    pub(crate) source: oc_dsl::authored::Shared<String>,
}

impl AppStateInner {
    pub(crate) fn track_count(&self) -> usize {
        self.authored
            .as_ref()
            .map_or(self.project.tracks.len(), |d| d.project.tracks.len())
    }

    /// A desktop refresh can race a newly opened batch. Its provisional
    /// epoch can roll back, so only advertise the last published base.
    pub(crate) fn published_content_epoch(&self) -> u64 {
        self.transaction
            .as_ref()
            .map_or(self.content_epoch, |batch| batch.base_stamp.content_epoch)
    }

    fn transaction_snapshot(&self) -> TransactionSnapshot {
        TransactionSnapshot {
            revision: self.revision,
            content_epoch: self.content_epoch,
            dirty: self.dirty,
            track_count: self.track_count(),
        }
    }
}

impl AppState {
    #[cfg(test)]
    pub(crate) fn into_test_inner(self) -> AppStateInner {
        Arc::into_inner(self.inner)
            .expect("test owns the only application state handle")
            .into_inner()
            .unwrap()
    }

    /// Lock the inner state, recovering from mutex poisoning.
    pub fn lock_inner(&self) -> MutexGuard<'_, AppStateInner> {
        let inner = self.inner.lock().unwrap_or_else(|e| {
            log::warn!("Recovering from poisoned mutex (a previous command panicked)");
            e.into_inner()
        });
        self.published
            .wait_while(inner, |inner| inner.foreign_writer())
            .unwrap_or_else(|e| e.into_inner())
    }

    /// Reversible, synchronous edits use several existing command handlers.
    /// Keep their provisional changes invisible to the GUI and other clients
    /// between those handlers. Never hold this guard across queued work,
    /// rendering or a request to the webview.
    pub(crate) fn terminal_edit(&self) -> DocumentEdit<'_> {
        let mut inner = self.lock_inner();
        inner.terminal_writer = Some(std::thread::current().id());
        DocumentEdit(self)
    }

    /// Lock the inner state only if no command holds it.
    ///
    /// The editor keep-alive refreshes its clock through this: a preview block
    /// must never wait for the document, so a busy document means the block
    /// keeps the values it already has.
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    pub fn try_lock_inner(&self) -> Option<MutexGuard<'_, AppStateInner>> {
        self.inner
            .try_lock()
            .ok()
            .filter(|inner| !inner.foreign_writer())
    }

    #[cfg(test)]
    pub fn audio_simulated(&self) -> bool {
        self.lock_inner().audio.simulated_output()
    }

    /// Refuse a document mutation while an edit preview holds the document.
    pub fn ensure_writable(&self) -> Result<(), String> {
        self.lock_inner().refuse_in_preview()
    }

    /// Refuse a whole-document replacement while a batch holds pre-commit edits.
    pub fn refuse_in_transaction(&self) -> Result<(), String> {
        self.lock_inner().refuse_in_transaction()
    }

    pub fn lock_range_render(&self) -> MutexGuard<'_, ()> {
        self.range_render_lock
            .lock()
            .unwrap_or_else(|e| e.into_inner())
    }

    pub(crate) fn try_lock_plugin_load(&self) -> Option<MutexGuard<'_, ()>> {
        self.plugin_load_lock.try_lock().ok()
    }

    pub fn lock_plugin_load(&self) -> MutexGuard<'_, ()> {
        self.plugin_load_lock
            .lock()
            .unwrap_or_else(|e| e.into_inner())
    }

    /// The agent window counter; locked per admission, never over a render.
    pub fn window_guard(&self) -> MutexGuard<'_, crate::window_guard::WindowGuard> {
        self.window_guard.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn lock_range_cache(&self) -> MutexGuard<'_, Option<RangeCacheEntry>> {
        self.range_cache.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn lock_range_cache_hold(&self) -> MutexGuard<'_, Option<RangeCacheEntry>> {
        self.range_cache_hold
            .lock()
            .unwrap_or_else(|e| e.into_inner())
    }

    /// Check out a matching graph. A competing request replaces an existing
    /// graph only after it publishes and fits the cache budget.
    pub fn take_range_cache(
        &self,
        base: crate::commands::DocumentBase,
        sample_rate: u32,
        rows: Option<&[usize]>,
    ) -> RenderCache {
        let mut slot = self.lock_range_cache();
        let Some(entry) = slot.as_mut() else {
            return RenderCache::new();
        };
        if !entry.current(base, sample_rate) {
            let recheck = rows.is_none() && entry.same_source(base, sample_rate);
            let previous = slot.take();
            drop(slot);
            // A changed document can only borrow a candidate. The engine
            // must prove the requested master against the new score.
            return previous
                .filter(|_| recheck)
                .and_then(|entry| entry.master)
                .map(|cache| cache.into_recheckable_master())
                .unwrap_or_default();
        }
        let cached = match rows {
            None => entry.master.take(),
            Some(rows) if entry.selection.as_ref().is_some_and(|(key, _)| key == rows) => {
                entry.selection.take().map(|(_, cache)| cache)
            }
            Some(_) => None,
        };
        if entry.master.is_none() && entry.selection.is_none() {
            *slot = None;
        }
        cached.map(|cache| *cache).unwrap_or_default()
    }

    /// Store under a publish decision the caller already made with `inner` held.
    pub fn store_range_cache_locked(
        &self,
        base: crate::commands::DocumentBase,
        sample_rate: u32,
        rows: Option<Vec<usize>>,
        cache: RenderCache,
    ) {
        if rows.is_some() && !cache.fits_selection_cache() {
            return;
        }
        let mut slot = self.lock_range_cache();
        if slot
            .as_ref()
            .is_some_and(|entry| !entry.current(base, sample_rate))
        {
            *slot = None;
        }
        let entry = slot.get_or_insert(RangeCacheEntry {
            base,
            sample_rate,
            master: None,
            selection: None,
        });
        match rows {
            None => entry.master = Some(Box::new(cache)),
            Some(rows) => entry.selection = Some((rows, Box::new(cache))),
        }
    }

    /// Open a batch and keep its pre-transaction render aside for a rollback.
    #[cfg(test)]
    pub fn begin_transaction(&self, label: String, owner: String) -> Result<u64, String> {
        self.begin_owned_transaction(label, owner)
            .map(|snapshot| snapshot.revision)
    }

    pub(crate) fn begin_owned_transaction(
        &self,
        label: String,
        owner: String,
    ) -> Result<TransactionSnapshot, String> {
        let mut inner = self.lock_inner();
        inner.begin_transaction(label, owner)?;
        let current = self.lock_range_cache().take();
        *self.lock_range_cache_hold() = current;
        Ok(inner.transaction_snapshot())
    }

    /// The owner of the open batch, or `None` when no batch is open.
    pub fn batch_owner(&self) -> Option<String> {
        self.lock_inner()
            .transaction
            .as_ref()
            .map(|transaction| transaction.owner.clone())
    }

    /// Close a batch, publishing it; the pre-transaction render is now stale.
    #[cfg(test)]
    pub fn commit_transaction(&self) -> Result<(String, u64), String> {
        self.close_owned_transaction(None, TransactionAction::Commit, TransactionBaseMode::Close)
            .map(|closed| (closed.label, closed.snapshot.revision))
    }

    /// Restore the pre-transaction project and its render.
    #[cfg(test)]
    pub fn rollback_transaction(&self) -> Result<(String, u64), String> {
        self.close_owned_transaction(
            None,
            TransactionAction::Rollback,
            TransactionBaseMode::Close,
        )
        .map(|closed| (closed.label, closed.snapshot.revision))
    }

    pub(crate) fn close_owned_transaction(
        &self,
        owner: Option<&str>,
        action: TransactionAction,
        mode: TransactionBaseMode,
    ) -> Result<ClosedTransaction, String> {
        let (closed, provisional, discarded) = {
            let mut inner = self.lock_inner();
            let batch = inner.transaction.as_ref().ok_or("no active transaction")?;
            if let Some(caller) = owner
                && caller != batch.owner
            {
                return Err(foreign_batch_error(&batch.owner, caller));
            }
            let before = crate::commands::DocumentBase::capture(&inner);
            let batch_id = batch.id;
            let prior_max = (matches!(action, TransactionAction::Commit) && batch.changed)
                .then(|| inner.undo.mark().max_id);
            let (label, base, publish) = match action {
                TransactionAction::Commit => {
                    let publish = inner.authored.is_none() || batch.changed;
                    let (label, base) = inner.finish_transaction(mode)?;
                    inner.sync_history();
                    (label, base, publish)
                }
                TransactionAction::Rollback => {
                    // The restored score is installed by rollback. Keep the same
                    // batch's base for consumers that need a desktop reply.
                    let base = match mode {
                        TransactionBaseMode::Close => None,
                        TransactionBaseMode::RetainBase => Some(batch.capture_base()),
                    };
                    let (label, _) = inner.rollback_transaction()?;
                    (label, base, false)
                }
            };
            let closed = ClosedTransaction {
                journal_entry: prior_max
                    .and_then(|max| inner.undo.mark().at.filter(|id| *id > max)),
                label,
                snapshot: inner.transaction_snapshot(),
                publish,
                publication: TransactionPublication {
                    before,
                    after: crate::commands::DocumentBase::capture(&inner),
                    batch: batch_id,
                },
                base,
            };
            // Swap under the same lock as publication. A provisional render
            // must never survive commit or rollback. Only the pre-batch
            // master can become a candidate for a different content epoch.
            let mut held = self.lock_range_cache_hold().take();
            let restore = match action {
                TransactionAction::Rollback => true,
                TransactionAction::Commit => held.as_ref().is_some_and(|entry| {
                    entry.base.same_document(closed.publication.after)
                        && entry
                            .master
                            .as_ref()
                            .is_some_and(|cache| cache.has_recheckable_master())
                }),
            };
            let next = if restore { held.take() } else { None };
            let provisional = std::mem::replace(&mut *self.lock_range_cache(), next);
            (closed, provisional, held)
        };
        drop((provisional, discarded));
        Ok(closed)
    }

    /// Drop a held pre-transaction render, e.g. when another project replaces it.
    pub fn discard_range_cache_hold(&self) {
        *self.lock_range_cache_hold() = None;
    }
}

/// What the operator chose on the start surface. `None` means nothing is chosen
/// yet, so a project's directory is still the workspace.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WorkspaceChoice {
    /// A directory: it scopes the saved conversations, with or without an open
    /// project.
    Folder(PathBuf),
    /// Continue without a workspace. A project opened later scopes the
    /// conversations to its directory, as before.
    Detached,
}

pub struct AppStateInner {
    terminal_writer: Option<std::thread::ThreadId>,
    pub authored: Option<clip_document::ClipDocument>,
    pub(crate) route_facts: Option<Arc<clip_document::PreparedRouteFacts>>,
    pub(crate) saved_clip: clip_document::SavedClip,
    pub project: Project,
    pub dsl_source: oc_dsl::authored::Shared<String>,
    pub(crate) score_edit_reply:
        std::cell::RefCell<Option<crate::commands::shared::ScoreEditReceipt>>,
    pub(crate) score_automation_source: Option<crate::commands::shared::ScoreAutomationSource>,
    pub(crate) snapshot_clock: std::cell::RefCell<Option<crate::commands::shared::SnapshotClock>>,
    pub file_path: Option<PathBuf>,
    /// Installation revision, stable through saves and edits.
    pub(crate) document_start: u64,
    pub(crate) placement_clipboard: Option<(
        u64,
        std::sync::Arc<oc_dsl::authored::ops::PlacementClipboard>,
    )>,
    /// Successful saves and moves can leave both path and revision unchanged.
    pub(crate) save_epoch: u64,
    /// The exact on-disk content the open document came from, or last
    /// published to. `None` for an untitled document and until a fresh
    /// expectation is captured.
    pub(crate) project_file: Option<crate::project_ownership::FileFingerprint>,
    pub(crate) project_origin: Option<crate::project_ownership::ProjectOrigin>,
    /// Only overlapping captures need to remember a destination's last written revision.
    save_targets: HashMap<PathBuf, Weak<AtomicU64>>,
    pub(crate) pending_flush: crate::project_persist::PendingFlush,
    /// The lock held while this project is the open document.
    pub project_lock: Option<crate::process_lock::ProcessLock>,
    /// The lock held while a conversation is the panel's open one.
    pub session_lock: Option<OpenSessionLock>,
    /// Identifies this app session. Recovery copies of a never-saved document
    /// are keyed by it, so two open windows never share a directory.
    pub session_id: String,
    /// The workspace this run works in, once the operator has chosen one.
    pub workspace: Option<WorkspaceChoice>,
    pub(crate) workspace_epoch: u64,
    pub(crate) workspace_forget_epoch: u64,
    pub dirty: bool,
    /// The operator answered Don't Save: the document must never reach the file.
    /// An edit or a project load clears it, because both are about a document
    /// the answer no longer covers.
    pub discard_pending: bool,
    /// A later edit clears discard_pending but cannot revive an older Save As.
    pub(crate) discard_epoch: u64,
    /// `quit_now` ran: the exit flush may publish one last time.
    pub exit_ready: bool,
    /// When the recovery writer last started its interval or wrote a copy.
    pub autosave_at: Option<std::time::Instant>,
    /// Digest of the source last written to a recovery copy.
    pub autosave_digest: u64,
    /// Monotonic project version. Every committed mutation bumps it.
    pub revision: u64,
    /// Render-cache key of the project content. It also moves on an edit inside
    /// a transaction, and a rollback restores the pre-transaction value.
    pub content_epoch: u64,
    /// Newest offline render started by this session; older renders drop out.
    pub render_generation: u64,
    /// Snapshot captured by `transaction_begin`; `None` when no batch is open.
    pub transaction: Option<ProjectTransaction>,
    pub audio: AudioState,
    /// The transport reads the installed document's clock between publications.
    pub(crate) transport_clock: Option<oc_dsl::timing::ProjectClock>,
    pub presets: PresetRegistry,
    /// Live CLAP plugin instances, keyed by preset name.
    pub plugin_instances: HashMap<String, ClapInstance>,
    /// Whether an out-of-process probe found a plugin editor. A preset whose
    /// parameter table came from a probe has no live instance yet, so the
    /// panel's "Open editor" button still has to know the answer.
    pub plugin_gui_hints: HashMap<String, bool>,
    /// Live VST3 instances used by native editors and exact state capture.
    /// Each one carries its own lock; the document lock is never held across
    /// its DSP.
    pub vst3_plugin_instances: HashMap<String, Vst3Preview>,
    /// Live VST2 instances used by parameter editing and state capture.
    pub vst2_plugin_instances: HashMap<String, Vst2Instance>,
    /// Live LV2 instances used by the generated parameter panel and state capture.
    pub lv2_plugin_instances: HashMap<String, Lv2Instance>,
    /// Live AudioUnit instances used by the generated parameter panel.
    #[cfg(target_os = "macos")]
    pub au_plugin_instances: HashMap<String, AuInstance>,
    pub(crate) vst3_editor_sessions: HashMap<String, Vst3EditorSession>,
    /// Silent-block keep-alive threads for VST3 editors that are open.
    pub vst3_editor_keepalives: HashMap<String, crate::plugin_keepalive::EditorKeepAlive>,
    /// One undo transaction per live plugin-parameter drag/recording gesture.
    pub plugin_automation_gestures: HashMap<String, PluginAutomationGesture>,
    /// Parameter inventories already sent to the UI, per preset.
    pub plugin_param_cache: ParamCache,
    /// Recording memberships keyed by panel target, chain position and parameter;
    /// begin snapshots support final audio synchronization, not history replay.
    pub effect_write_gestures: HashMap<String, EffectWriteGesture>,
    /// The project as it stood when a mixer fader was grabbed. Live updates
    /// move the AST and the graph; the release commits against this snapshot.
    pub mixer_touch: Option<MixerTouch>,
    /// CLAP editors successfully created by this session; destroy exactly once.
    pub open_clap_editors: HashSet<String>,
    /// Out-of-process editor hosts, keyed by preset name.
    pub editor_helpers: HashMap<String, crate::editor_helper::EditorHelper>,
    pub(crate) insert_editor_serial: Option<u64>,
    pub(crate) insert_editor: Option<crate::commands::InsertEditorSession>,
    /// Cached scan results from startup (avoids re-scanning)
    pub scanned_plugins: Vec<PluginInfo>,
    /// Backend-managed undo/redo stack (patch-based)
    pub undo: UndoStack,
    /// A relocation captured while the document was locked and still to run.
    /// The history stays unsynced until it finishes.
    pub(crate) history_move: Option<crate::project_data::PendingRelocation>,
    /// The open edit preview: the base and the proposal, one of them live.
    /// While it is open the document is read-only.
    pub preview: Option<crate::preview::PreviewSession>,
    /// Live MIDI selection plus the polling thread (not part of audio config).
    pub midi_live: MidiLive,
    /// Shared with the audition cache; every revision bump invalidates it.
    audition: Arc<crate::audition::AuditionController>,
    pub(crate) eager: eager_audition::EagerDocument,
}

/// The conversation the panel has open, and the lock that keeps another
/// process from opening it.
pub struct OpenSessionLock {
    pub id: String,
    pub _guard: crate::process_lock::ProcessLock,
}

pub struct EffectWriteGesture {
    /// Internal close/checkpoint membership, including tokenless legacy IPC.
    pub history_owner: UndoGestureToken,
    pub owner: Option<UndoGestureToken>,
    pub old_project: Project,
}

pub struct PluginAutomationGesture {
    /// Internal close/checkpoint membership, including tokenless legacy IPC.
    pub history_owner: UndoGestureToken,
    /// None selects the tokenless legacy endpoint protocol.
    pub owner: Option<UndoGestureToken>,
    pub(crate) baseline: AutomationGestureBaseline,
    pub track_index: usize,
    pub lane_param: String,
}

pub(crate) enum AutomationGestureBaseline {
    Hosted(Box<Project>),
    Synth {
        track_name: String,
        preset_index: usize,
        content_epoch: u64,
        inherited_audition: Option<Box<crate::audio::InheritedSynthAudition>>,
    },
}

/// One open mixer fader drag: its target (`track:N` or `master`) and the
/// document the pointer grabbed.
pub struct MixerTouch {
    pub target: String,
    pub old_project: Project,
}

/// Matching byte ranges in the old and new source for one replacement.
pub(crate) type SourceEdit = (std::ops::Range<usize>, std::ops::Range<usize>);

/// The document displaced by a successful edit or history step. The desktop builds a
/// delta against these owned trees without cloning a publication baseline.
pub(crate) struct PreviousDocument {
    pub(crate) authored: Option<clip_document::ClipDocument>,
    /// None when the edit leaves the installed score in place.
    score: Option<Project>,
    pub(crate) source: oc_dsl::authored::Shared<String>,
    publication: Option<ClipPublication>,
}

struct ClipPublication {
    before: crate::commands::DocumentBase,
    after: crate::commands::DocumentBase,
    ranges: Option<Vec<SourceEdit>>,
    duration_seconds: Option<f64>,
}

impl PreviousDocument {
    fn publication_for(
        &self,
        before: crate::commands::DocumentBase,
        current: &AppStateInner,
    ) -> Option<&ClipPublication> {
        self.publication.as_ref().filter(|publication| {
            publication.before == before
                && publication.after == crate::commands::DocumentBase::capture(current)
        })
    }

    pub(crate) fn displaced_score(&self) -> Option<&Project> {
        self.score.as_ref()
    }

    /// Borrow a retained score only while this edit still names the live publication.
    pub(crate) fn score_for<'a>(
        &'a self,
        before: crate::commands::DocumentBase,
        current: &'a AppStateInner,
    ) -> Option<&'a Project> {
        self.displaced_score().or_else(|| {
            self.publication_for(before, current)?;
            (current.mixer_touch.is_none() && current.authored.is_some())
                .then_some(&current.project)
        })
    }

    pub(crate) fn source_edits_for(
        &self,
        before: crate::commands::DocumentBase,
        current: &AppStateInner,
    ) -> Option<&[SourceEdit]> {
        self.publication_for(before, current)?.ranges.as_deref()
    }

    /// The extent calculated while refreshing the installed score for this edit.
    pub(crate) fn duration_for(
        &self,
        before: crate::commands::DocumentBase,
        current: &AppStateInner,
    ) -> Option<f64> {
        self.publication_for(before, current)?.duration_seconds
    }
}

impl AppStateInner {
    fn replace_document(
        &mut self,
        authored: Option<clip_document::ClipDocument>,
        project: Option<Project>,
        source: oc_dsl::authored::Shared<String>,
    ) -> PreviousDocument {
        let touched = self.mixer_touch.take().map(|touch| touch.old_project);
        let score = match (project, touched) {
            (Some(project), touched) => {
                let previous = std::mem::replace(&mut self.project, project);
                Some(touched.unwrap_or(previous))
            }
            (None, Some(published)) => {
                // The retained score is the published one, before the uncommitted touch.
                self.project = published;
                None
            }
            (None, None) => None,
        };
        PreviousDocument {
            authored: std::mem::replace(&mut self.authored, authored),
            score,
            source: std::mem::replace(&mut self.dsl_source, source),
            publication: None,
        }
    }
}

/// Pre-transaction snapshot. Rollback restores the project, DSL text, dirty
/// flag, path and undo history; commit squashes the batch into one undo entry.
pub struct ProjectTransaction {
    authored: Option<clip_document::ClipDocument>,
    clip_entry: Option<UndoEntry>,
    // Previous staged states and the number of undo steps taken before
    // the batch. The published cursor stays put until commit.
    clip_steps: Vec<Vec<u8>>,
    clip_step_bytes: usize,
    clip_undos: usize,
    pub(crate) id: u64,
    pub(crate) handoff_media: Vec<crate::commands::HandoffMedia>,
    project: Project,
    dsl_source: oc_dsl::authored::Shared<String>,
    dirty: bool,
    file_path: Option<PathBuf>,
    undo_mark: UndoMark,
    /// Entries the batch undid from below its mark, newest first, so a rollback
    /// can put the pre-batch history back.
    base_undos: Vec<UndoEntry>,
    pub label: String,
    /// The caller that opened the batch: `panel:<conversation>` or `http`. A
    /// caller that does not own the open batch may neither edit nor close it.
    pub owner: String,
    pub(crate) turn: Option<String>,
    /// The publication at begin, including the workspace and save scope.
    base_stamp: crate::commands::DocumentBase,
    /// Set by the first mutation inside the batch; the commit owns the bump.
    pub(crate) changed: bool,
}

impl ProjectTransaction {
    fn capture_base(&self) -> TransactionBase {
        TransactionBase {
            stamp: self.base_stamp,
            dirty: self.dirty,
            project: self.project.clone(),
            authored: self.authored.clone(),
            source: self.dsl_source.clone(),
        }
    }
}

impl AppState {
    /// A test state whose audio subsystem drives an explicit device backend.
    #[cfg(test)]
    pub(crate) fn with_audio_backend(
        backend: std::sync::Arc<dyn oc_audio::audio_io::DeviceBackend>,
    ) -> Self {
        let state = Self::new();
        let mut audio = AudioState::with_backend(backend);
        audio.enable_simulated_output();
        audio.audition_pause_intent = Arc::clone(&state.audition_pause_intent);
        audio.transport_pause_intent = Arc::clone(&state.transport_pause_intent);
        {
            let mut inner = state.lock_inner();
            audio
                .eager_auditions
                .clone_from(&inner.audio.eager_auditions);
            audio.set_mpe_config(inner.midi_live.view().mpe);
            inner.audio = audio;
        }
        state
    }

    pub fn new() -> Self {
        let project = default_project();
        let dsl_source = oc_dsl::serialize(&project);
        let (audition, _) = crate::audition::AuditionController::new();
        let audition = Arc::new(audition);
        let mut presets = PresetRegistry::new();

        let plugins = Vec::new();
        presets.register_clap_plugins(&plugins);

        let mut audio = AudioState::new();
        let eager = Arc::new(oc_engine::eager::EagerAuditions::default());
        let eager_authority = Arc::new(eager_audition::EagerAuthority::new(Arc::clone(&eager)));
        audio.eager_auditions = Some(Arc::clone(&eager_authority));
        // Tests must never open the operator's audio device.
        #[cfg(test)]
        audio.enable_simulated_output();
        let mut midi_live = MidiLive::default();
        midi_live.ensure_loaded();
        audio.set_mpe_config(midi_live.view().mpe);
        Self {
            transport_pause_intent: Arc::clone(&audio.transport_pause_intent),
            audition_pause_intent: Arc::clone(&audio.audition_pause_intent),
            project_load_epoch: Mutex::new(0),
            sample_add: Default::default(),
            project_flush: Mutex::new(()),
            preview_focus: crate::preview_focus::PreviewFocus::default(),
            patch_load: PatchLoadGate::default(),
            range_render_lock: Mutex::new(()),
            trials: Mutex::default(),
            eager: Arc::clone(&eager),
            plugin_load_lock: Mutex::new(()),
            range_cache: Mutex::new(None),
            range_cache_hold: Mutex::new(None),
            sampler_coverage: Default::default(),
            window_guard: Mutex::new(crate::window_guard::WindowGuard::default()),
            audio_exports: Arc::default(),
            native_jobs: Arc::new(crate::native_jobs::NativeJobs::default()),
            audition: Arc::clone(&audition),
            ab: crate::ab_audition::AbController::new(),
            published: std::sync::Condvar::new(),
            inner: Arc::new_cyclic(|weak| {
                Mutex::new(AppStateInner {
                    terminal_writer: None,
                    authored: None,
                    route_facts: None,
                    saved_clip: Default::default(),
                    project,
                    dsl_source: dsl_source.into(),
                    score_edit_reply: Default::default(),
                    score_automation_source: None,
                    snapshot_clock: Default::default(),
                    file_path: None,
                    document_start: 0,
                    placement_clipboard: None,
                    save_epoch: 0,
                    project_file: None,
                    project_origin: None,
                    save_targets: HashMap::new(),
                    pending_flush: Default::default(),
                    project_lock: None,
                    session_lock: None,
                    session_id: crate::autosave::new_session_id(),
                    workspace: None,
                    workspace_epoch: 0,
                    workspace_forget_epoch: 0,
                    dirty: false,
                    discard_pending: false,
                    discard_epoch: 0,
                    exit_ready: false,
                    autosave_at: None,
                    autosave_digest: 0,
                    revision: 0,
                    content_epoch: 0,
                    render_generation: 0,
                    transaction: None,
                    audio,
                    transport_clock: None,
                    presets,
                    plugin_instances: HashMap::new(),
                    plugin_gui_hints: HashMap::new(),
                    vst3_plugin_instances: HashMap::new(),
                    vst2_plugin_instances: HashMap::new(),
                    lv2_plugin_instances: HashMap::new(),
                    #[cfg(target_os = "macos")]
                    au_plugin_instances: HashMap::new(),
                    vst3_editor_sessions: HashMap::new(),
                    vst3_editor_keepalives: HashMap::new(),
                    plugin_automation_gestures: HashMap::new(),
                    plugin_param_cache: ParamCache::default(),
                    effect_write_gestures: HashMap::new(),
                    mixer_touch: None,
                    open_clap_editors: HashSet::new(),
                    editor_helpers: HashMap::new(),
                    insert_editor_serial: None,
                    insert_editor: None,
                    scanned_plugins: plugins,
                    undo: UndoStack::new(),
                    history_move: None,
                    preview: None,
                    midi_live,
                    audition,
                    eager: eager_audition::EagerDocument::new(weak.clone(), eager_authority),
                })
            }),
        }
    }
}

impl AppStateInner {
    /// The document mutex serializes replacement and revision checks. A weak
    /// entry keeps no revision alive once all requests for that path finish.
    pub(crate) fn track_save_target(&mut self, path: &std::path::Path) -> Arc<AtomicU64> {
        self.save_targets
            .retain(|_, target| target.strong_count() > 0);
        let path = crate::project_data::canonical_path(path);
        if let Some(revision) = self.save_targets.get(&path).and_then(Weak::upgrade) {
            return revision;
        }
        let revision = Arc::new(AtomicU64::new(0));
        self.save_targets.insert(path, Arc::downgrade(&revision));
        revision
    }

    /// A missing filename can have several spellings that only resolve to
    /// the same file after the first rename. Update overlapping captures
    /// while the document lock still protects that write.
    pub(crate) fn record_target_write(
        &self,
        written: &AtomicU64,
        revision: u64,
        same_file: impl Fn(&std::path::Path) -> bool,
    ) {
        written.store(revision, Ordering::Relaxed);
        if self.save_targets.len() <= 1 {
            return;
        }
        for (path, target) in &self.save_targets {
            if let Some(other) = target.upgrade()
                && other.load(Ordering::Relaxed) < revision
                && same_file(path)
            {
                other.store(revision, Ordering::Relaxed);
            }
        }
    }

    pub(crate) fn begin_authored_audition(
        &mut self,
        label: &str,
        start_paused: bool,
    ) -> Result<(u64, oc_engine::render_cancel::CancelToken), String> {
        self.audio.replace_authored_audition(start_paused)?;
        Ok(self.audition.begin_cancellable(label))
    }

    pub(crate) fn retire_authored_audition(&mut self) {
        if self.audio.retire_authored_audition() {
            self.audition.cancel_all();
        }
    }

    /// A device sweep can clear the audio slot itself. Capture the authored
    /// owner before changing output so its generation is still retired.
    pub(crate) fn change_audio_output<T>(
        &mut self,
        change: impl FnOnce(&mut AudioState) -> T,
    ) -> T {
        let was_auditioning = self.audio.has_authored_audition();
        let authored_output = (was_auditioning || self.eager.has_focus())
            .then(|| self.audio.authored_preview_output());
        let result = change(&mut self.audio);
        if authored_output.is_some_and(|old| old != self.audio.authored_preview_output()) {
            if was_auditioning {
                self.audio.clear_authored_audition();
                self.audition.cancel_all();
            }
            self.eager.output_changed();
        }
        result
    }

    pub(crate) fn attach_clip_print(&mut self, print: crate::edit_history::AudioPrint) {
        self.undo
            .undo
            .last_mut()
            .expect("a published clip edit owns the print")
            .prints
            .push(print);
    }

    /// Bump the project revision after a mutation or a rollback. Inside an
    /// agent batch the first edit marks the batch and the commit bumps once.
    ///
    /// A mutation is also a new answer on the quit prompt: a discard covers the
    /// document it was given for, not the one this edit makes.
    pub fn bump_revision(&mut self) {
        self.bump_document_revision();
        if self.transaction.is_none() && !self.previewing() {
            self.eager.edited();
        }
    }

    pub(crate) fn bump_replacement_revision(&mut self) {
        self.bump_document_revision();
        self.eager.replaced();
    }

    fn bump_document_revision(&mut self) {
        self.transport_clock = None;
        self.retire_authored_audition();
        // Once a publication installs this score, a pending touch's saved
        // score no longer names its document stamp.
        self.mixer_touch = None;
        self.discard_pending = false;
        self.audition.advance_epoch();
        self.content_epoch = self.content_epoch.wrapping_add(1);
        if let Some(transaction) = &mut self.transaction {
            if let Some(doc) = &mut self.authored {
                doc.project.revision = self.revision;
            }
            transaction.changed = true;
            return;
        }
        self.revision = self.revision.saturating_add(1);
        if let Some(doc) = &mut self.authored {
            doc.project.revision = self.revision;
        }
    }

    pub(crate) fn invalidate_parameter_owners(&mut self) {
        self.undo.invalidate_owned_gestures();
        self.audio.retire_owned_effect_touches();
    }

    pub(crate) fn retire_touches_for_topology_change(&self, old: &ast::Project) {
        if undo_gestures::target_topology_changed(old, &self.project) {
            self.audio.retire_owned_effect_touches();
        }
    }

    /// Rebuild the DSL and the audio graph after history restored the project,
    /// without recording a new undo entry.
    pub fn resync_after_history(&mut self) {
        self.resync_after_document_edit(None);
    }

    fn resync_after_document_edit(
        &mut self,
        edit: Option<(&PreviousDocument, &oc_dsl::authored::lowering::ScoreDelta)>,
    ) -> Option<f64> {
        self.audio.retire_owned_effect_touches();
        self.audio.end_live_synth();
        self.audio.resource_root = self
            .file_path
            .as_deref()
            .and_then(std::path::Path::parent)
            .map(std::path::Path::to_path_buf);
        if self.authored.is_none() {
            oc_dsl::instruments::apply_defaults(&mut self.project);
            self.dsl_source = oc_dsl::serialize(&self.project).into();
            crate::commands::shared::ScoreAutomationSource::bind(self);
        }
        self.dirty = true;
        let duration = self.refresh_document_audio(edit);
        self.bump_revision();
        duration
    }

    fn refresh_document_audio(
        &mut self,
        edit: Option<(&PreviousDocument, &oc_dsl::authored::lowering::ScoreDelta)>,
    ) -> Option<f64> {
        let edit = edit.filter(|_| self.audio.clip_track_solo.is_none());
        if let Some(document) = &self.authored {
            self.audio
                .refresh_clip_track_solo(&document.project, &self.project);
        }
        if self.require_playback().is_err() {
            // An edit outside the playback subset must never leave the old
            // arrangement audible or resumable.
            self.retire_authored_audition();
            self.audio.reset_project();
            None
        } else if self.authored.is_some() {
            if let Some((previous, delta)) = edit {
                let previous = previous.displaced_score().unwrap_or(&self.project);
                self.audio
                    .refresh_edited_clip_graph(previous, &self.project, delta)
            } else {
                self.audio.refresh_clip_graph(&self.project)
            }
        } else {
            self.audio.mark_dirty();
            self.audio.preload_project(&self.project);
            None
        }
    }

    /// Undo the newest edit, whether the open batch made it or it predates the
    /// batch. Entries below the batch's mark are kept, so a rollback still
    /// restores the history the batch found.
    pub fn undo_step(&mut self) -> Result<String, String> {
        self.undo_with_previous().map(|(label, _)| label)
    }

    pub(crate) fn undo_with_previous(&mut self) -> Result<(String, PreviousDocument), String> {
        self.refuse_in_preview()?;
        if self.authored.is_some() && self.transaction.is_some() {
            return self.undo_clip_step();
        }
        self.ensure_history_window(true)?;
        if self.authored.is_some() {
            let label = self.undo.undo.last().ok_or("Nothing to undo")?.tag.clone();
            let previous = self.restore_clip_level(self.undo.applied_level() - 1)?;
            return Ok((label, previous));
        }
        let below_mark = self
            .transaction
            .as_ref()
            .is_some_and(|transaction| self.undo.undo.len() <= transaction.undo_mark.undo);
        let base_entry = below_mark.then(|| self.undo.undo.last().cloned()).flatten();
        let (label, project) = self.undo.undo_candidate(&self.project)?;
        if let (Some(entry), Some(transaction)) = (base_entry, self.transaction.as_mut()) {
            transaction.base_undos.push(entry);
        }
        let previous = self.replace_document(None, Some(project), Default::default());
        self.resync_after_history();
        Ok((label, previous))
    }

    /// Redo the newest undone edit. Refused inside a batch, whose history
    /// only ever moves back.
    pub fn redo_step(&mut self) -> Result<String, String> {
        self.redo_with_previous().map(|(label, _)| label)
    }

    pub(crate) fn redo_with_previous(&mut self) -> Result<(String, PreviousDocument), String> {
        self.refuse_in_preview()?;
        if self.transaction.is_some() {
            return Err("commit or roll back the active transaction before redo".into());
        }
        self.ensure_history_window(false)?;
        if self.authored.is_some() {
            let label = self.undo.redo.last().ok_or("Nothing to redo")?.tag.clone();
            let previous = self.restore_clip_level(self.undo.applied_level() + 1)?;
            return Ok((label, previous));
        }
        let (label, project) = self.undo.redo_candidate(&self.project)?;
        let previous = self.replace_document(None, Some(project), Default::default());
        self.resync_after_history();
        Ok((label, previous))
    }

    /// Move the history cursor to `level` applied entries, loading entries
    /// outside the window from disk. Refused inside a batch.
    #[cfg(test)]
    pub fn restore_level(&mut self, level: usize) -> Result<(), String> {
        self.restore_with_previous(level).map(drop)
    }

    pub(crate) fn restore_with_previous(
        &mut self,
        level: usize,
    ) -> Result<Option<PreviousDocument>, String> {
        self.refuse_in_preview()?;
        if self.transaction.is_some() {
            return Err(
                "commit or roll back the active transaction before restoring a level".into(),
            );
        }
        self.sync_history();
        if self.authored.is_some() {
            if level == self.undo.applied_level() {
                return Ok(None);
            }
            return self.restore_clip_level(level).map(Some);
        }
        let (_, project) = self.undo.restore_candidate(level, &self.project)?;
        let previous = self.replace_document(None, Some(project), Default::default());
        self.resync_after_history();
        Ok(Some(previous))
    }

    /// The project an open batch started from. The commit leaves the document
    /// as it is, so the batch is described from this base to the document.
    pub(crate) fn clip_batch_changes(&self) -> Option<oc_dsl::change::ChangeSet> {
        let transaction = self.transaction.as_ref()?;
        if oc_dsl::authored::Shared::ptr_eq(&self.dsl_source, &transaction.dsl_source) {
            return None;
        }
        self.authored
            .as_ref()?
            .changes_from(transaction.authored.as_ref()?)
    }

    pub(crate) fn transaction_base_clip(&self) -> Option<&clip_document::ClipDocument> {
        self.transaction.as_ref()?.authored.as_ref()
    }

    pub(crate) fn transaction_base_project(&self) -> Option<&Project> {
        self.transaction
            .as_ref()
            .map(|transaction| &transaction.project)
    }

    /// Claim the newest render slot; an older render must not publish over it.
    pub fn begin_offline_render(&mut self) -> u64 {
        self.render_generation = self.render_generation.wrapping_add(1);
        self.render_generation
    }

    pub fn begin_transaction(&mut self, label: String, owner: String) -> Result<u64, String> {
        self.refuse_in_preview()?;
        if self.transaction.is_some() {
            return Err("a project transaction is already active".into());
        }
        self.eager.worker.cancel();
        let base_stamp = crate::commands::DocumentBase::capture(self);
        let project = crate::commands::shared::published_score(self, &self.project).clone();
        self.transaction = Some(ProjectTransaction {
            authored: self.authored.clone(),
            clip_entry: None,
            clip_steps: vec![],
            clip_step_bytes: 0,
            clip_undos: 0,
            id: NEXT_TRANSACTION_ID.fetch_add(1, Ordering::Relaxed),
            handoff_media: Vec::new(),
            project,
            dsl_source: self.dsl_source.clone(),
            dirty: self.dirty,
            file_path: self.file_path.clone(),
            undo_mark: self.undo.rollback_mark(),
            base_undos: Vec::new(),
            label,
            owner,
            turn: None,
            base_stamp,
            changed: false,
        });
        Ok(base_stamp.revision)
    }

    /// Keep the batch, publish exactly one revision and collapse its undo
    /// entries into one transaction entry.
    #[cfg(test)]
    pub fn commit_transaction(&mut self) -> Result<(String, u64), String> {
        let (label, _) = self.finish_transaction(TransactionBaseMode::Close)?;
        Ok((label, self.revision))
    }

    fn finish_transaction(
        &mut self,
        mode: TransactionBaseMode,
    ) -> Result<(String, Option<TransactionBase>), String> {
        let pending = self
            .transaction
            .as_ref()
            .ok_or("no active project transaction")?;
        // Keep the transaction available to its caller on refusal. A terminal
        // batch also restores its private undo snapshot through that path.
        for media in &pending.handoff_media {
            media.check_publication(self).map_err(|error| {
                format!("{error} Roll back the transaction or restore its media before retrying.")
            })?;
        }
        let ProjectTransaction {
            authored,
            mut clip_entry,
            project,
            dsl_source,
            dirty,
            undo_mark,
            mut handoff_media,
            label,
            owner,
            turn,
            base_stamp,
            changed,
            ..
        } = self
            .transaction
            .take()
            .ok_or_else(|| "no active project transaction".to_string())?;
        let mut record_history = |base_score| {
            if self.authored.is_some() {
                if let Some(mut entry) = clip_entry.take() {
                    if turn.is_some() {
                        entry.turn.request.clone_from(&turn);
                    }
                    // A later child edit can replace the provisional patch. Attach
                    // all staged files once, at the outer transaction boundary.
                    entry.prints = handoff_media
                        .iter_mut()
                        .filter_map(|media| media.print_record.take())
                        .collect();
                    self.undo.push_clip_entry(entry);
                }
            } else if changed || self.mixer_touch.is_none() {
                self.undo.squash_since(
                    undo_mark,
                    base_score,
                    &self.project,
                    UndoEdit::new(label.clone(), UndoScope::Project)
                        .by(Author::from_caller(&owner)),
                );
            }
        };
        let base = match mode {
            TransactionBaseMode::Close => {
                record_history(Cow::Owned(project));
                None
            }
            TransactionBaseMode::RetainBase => {
                record_history(Cow::Borrowed(&project));
                Some(TransactionBase {
                    stamp: base_stamp,
                    dirty,
                    project,
                    authored,
                    source: dsl_source,
                })
            }
        };
        if changed {
            self.revision = self.revision.saturating_add(1);
            self.audition.advance_epoch();
            if let Some(doc) = &mut self.authored {
                doc.project.revision = self.revision;
            }
            // The published state is a new content key, not the batch's last edit.
            self.content_epoch = self.content_epoch.wrapping_add(1);
            self.eager.edited();
        }
        for media in &mut handoff_media {
            media.retain();
        }
        Ok((label, base))
    }

    /// Restore the pre-transaction project and undo history.
    pub fn rollback_transaction(&mut self) -> Result<(String, u64), String> {
        let transaction = self
            .transaction
            .take()
            .ok_or_else(|| "no active project transaction".to_string())?;
        self.audio.retire_owned_effect_touches();
        self.authored = transaction.authored;
        if transaction.changed || self.mixer_touch.is_none() {
            self.project = transaction.project;
        }
        self.transport_clock = None;
        self.dsl_source = transaction.dsl_source;
        self.dirty = transaction.dirty;
        self.file_path = transaction.file_path;
        // Keep the base entries the batch undid, then drop what the batch added.
        let keep = transaction
            .undo_mark
            .undo
            .saturating_sub(transaction.base_undos.len());
        self.undo.restore(UndoMark {
            undo: keep,
            redo: transaction.undo_mark.redo,
        });
        self.undo
            .restore_base_entries(transaction.base_undos.into_iter().rev());
        self.audio.resource_root = self
            .file_path
            .as_deref()
            .and_then(std::path::Path::parent)
            .map(std::path::Path::to_path_buf);
        self.refresh_document_audio(None);
        if transaction.changed {
            self.bump_document_revision();
            // The restored project is the pre-batch state, so its render fits again.
            self.content_epoch = transaction.base_stamp.content_epoch;
        }
        Ok((transaction.label, self.revision))
    }

    /// Reject a mutation that was planned against an older project version.
    /// Inside a transaction the revision returned by `begin` is also accepted.
    pub fn check_revision(&self, expected: Option<u64>) -> Result<(), String> {
        let Some(expected) = expected else {
            return Ok(());
        };
        if expected == self.revision {
            return Ok(());
        }
        if self
            .transaction
            .as_ref()
            .is_some_and(|transaction| transaction.base_stamp.revision == expected)
        {
            return Ok(());
        }
        Err(format!(
            "stale revision {expected}: project is at revision {}",
            self.revision
        ))
    }

    /// Refuse a document mutation while an edit preview holds the document.
    ///
    /// The preview keeps two documents; a mutation would land on whichever side
    /// is on screen and make the comparison meaningless, so every mutating
    /// command answers with the same sentence the panel shows.
    pub fn refuse_in_preview(&self) -> Result<(), String> {
        match self.preview {
            Some(_) => Err(crate::preview::READ_ONLY.to_string()),
            None => Ok(()),
        }
    }

    /// Refuse a whole-document replacement while a batch holds pre-commit edits.
    ///
    /// The batch's edits live only in memory until it commits, so replacing the
    /// document would drop them without a recovery copy and leave the agent
    /// committing against a document that is gone.
    pub fn refuse_in_transaction(&self) -> Result<(), String> {
        match self.transaction {
            Some(_) => Err(TRANSACTION_BLOCKS_REPLACEMENT.to_string()),
            None => Ok(()),
        }
    }

    /// Whether an edit preview currently holds the document.
    pub fn previewing(&self) -> bool {
        self.preview.is_some()
    }

    pub(crate) fn vst3_editor_session(&self, preset: &str, id: u64) -> Option<&Vst3EditorSession> {
        let session = self.vst3_editor_sessions.get(preset)?;
        if session.id != id || !session.owns(self.vst3_plugin_instances.get(preset)?) {
            return None;
        }
        let open = match &session.touches {
            #[cfg(any(target_os = "macos", test))]
            Vst3EditorTouches::Preview { .. } => self
                .vst3_editor_keepalives
                .get(preset)
                .is_some_and(|editor| !editor.window_closed()),
            Vst3EditorTouches::Helper(_) => self
                .editor_helpers
                .get(preset)
                .is_some_and(|helper| helper.outcome().is_none()),
        };
        open.then_some(session)
    }

    /// Stop every out-of-process editor helper.
    ///
    /// A helper owns a separate plugin instance loaded from this project, so it
    /// belongs to the document. A replacement, a close and the exit path all
    /// call this; nothing the helper opened outlives the project.
    pub fn close_editor_helpers(&mut self) {
        self.vst3_editor_sessions.clear();
        self.insert_editor_serial = None;
        if let Some(editor) = self.insert_editor.take() {
            oc_host::application_main::ApplicationMainExecutor::retire_deferred(editor);
        }
        for (_, helper) in self.editor_helpers.drain() {
            helper.kill();
        }
    }
}

pub(crate) fn default_project() -> Project {
    Project {
        name: Some("Untitled".to_string()),
        ocp_version: Some(oc_dsl::DSL_VERSION.to_string()),
        properties: ast::ProjectProperties::default(),
        tracks: vec![],
        patterns: vec![],
        presets: vec![],
        buses: vec![],
        master: None,
        sections: vec![],
        markers: Vec::new(),
        groups: Vec::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use oc_dsl::change::Change;

    #[test]
    fn batch_owners_name_their_surface_and_conversation() {
        let panel = panel_batch_owner(Some("abc"));
        let bound = http_session_owner("abc");
        assert_ne!(panel, bound);
        assert_eq!(caller_conversation(&panel), Some("abc"));
        assert_eq!(caller_conversation(&bound), Some("abc"));
        assert_eq!(caller_conversation(&panel_batch_owner(None)), None);
        assert_eq!(caller_conversation(HTTP_BATCH_OWNER), None);
        assert_eq!(caller_conversation("http:"), None);
        assert!(is_external_caller(HTTP_BATCH_OWNER));
        assert!(is_external_caller(&bound));
        assert!(!is_external_caller(&panel));
        // A headless turn publishes its own document; its owner names the
        // conversation and is never a client's.
        let turn = turn_batch_owner("turn-1", "s:1");
        assert!(!is_external_caller(&turn));
        assert_eq!(caller_conversation(&turn), Some("s:1"));
        assert!(loop_batch_owner(&turn) && loop_batch_owner(&panel));
        assert!(!loop_batch_owner(&bound) && !loop_batch_owner(HTTP_BATCH_OWNER));
    }

    fn invalid_reorder_patch(project: &Project) -> Vec<u8> {
        let mut properties = project.properties.clone();
        properties.tempo = 999.0;
        compressed::encode_patch(&diff::ProjectPatch {
            label: "Invalid reorder after an otherwise valid edit".into(),
            changes: vec![
                diff::PatchOp::SetProperties(properties),
                diff::PatchOp::ReorderTracks(vec!["missing track".into()]),
            ],
        })
        .unwrap()
    }

    #[test]
    fn checked_history_application_refuses_invalid_undo_and_redo_without_moving_entries() {
        for redo in [false, true] {
            let mut stack = UndoStack::new();
            let mut project = default_project();
            stack_edit(
                &mut stack,
                &mut project,
                "tempo",
                UndoScope::Transport,
                150.0,
            );
            if redo {
                stack.undo(&mut project).unwrap();
            }
            let bad = invalid_reorder_patch(&project);
            if redo {
                stack.redo.last_mut().unwrap().inverse = bad.clone();
            } else {
                stack.undo.last_mut().unwrap().inverse = bad.clone();
            }
            stack.begin_gesture(UndoScope::Project);
            let before = project.clone();
            let history = serde_json::to_value(stack.history(&project.properties)).unwrap();
            let result = if redo {
                stack.redo(&mut project)
            } else {
                stack.undo(&mut project)
            };
            assert!(result.is_err());
            assert_eq!(project, before);
            assert_eq!(
                serde_json::to_value(stack.history(&project.properties)).unwrap(),
                history
            );
            assert!(stack.is_in_gesture());
            let entry = if redo {
                stack.redo.last().unwrap()
            } else {
                stack.undo.last().unwrap()
            };
            assert_eq!(entry.inverse, bad);
        }
    }

    #[test]
    fn checked_history_jump_refuses_a_later_invalid_operation_without_applying_earlier_patches() {
        for redo in [false, true] {
            let mut stack = UndoStack::new();
            let mut project = default_project();
            for tempo in [130.0, 150.0] {
                stack_edit(
                    &mut stack,
                    &mut project,
                    "tempo",
                    UndoScope::Transport,
                    tempo,
                );
            }
            if redo {
                stack.restore_undo_level(0, &mut project).unwrap();
            }
            let bad = invalid_reorder_patch(&project);
            if redo {
                stack.redo[0].inverse = bad;
            } else {
                stack.undo[0].inverse = bad;
            }
            let before = project.clone();
            let history = serde_json::to_value(stack.history(&project.properties)).unwrap();
            assert!(
                stack
                    .restore_undo_level(if redo { 2 } else { 0 }, &mut project)
                    .is_err()
            );
            assert_eq!(project, before);
            assert_eq!(
                serde_json::to_value(stack.history(&project.properties)).unwrap(),
                history
            );
        }
    }

    fn test_inner() -> AppStateInner {
        let state = AppState::new();
        state.into_test_inner()
    }

    fn edit_tempo(inner: &mut AppStateInner, tempo: f64) {
        let mut project = inner.project.clone();
        project.properties.tempo = tempo;
        let old = std::mem::replace(&mut inner.project, project);
        inner
            .undo
            .push(
                old,
                &inner.project,
                UndoEdit::new("tempo", UndoScope::Transport),
            )
            .expect("the test edit records");
        inner.dsl_source = oc_dsl::serialize(&inner.project).into();
        inner.dirty = true;
        inner.bump_revision();
    }

    #[test]
    fn rollback_restores_project_dsl_dirty_and_undo() {
        let mut inner = test_inner();
        let base_project = inner.project.clone();
        let base_dsl = inner.dsl_source.clone();
        let base_revision = inner.revision;
        assert_eq!(
            inner
                .begin_transaction("batch".into(), "test".into())
                .unwrap(),
            base_revision
        );
        edit_tempo(&mut inner, 142.0);
        assert_eq!(inner.undo.undo.len(), 1);
        assert_ne!(inner.project, base_project);

        let (label, revision) = inner.rollback_transaction().unwrap();
        assert_eq!(label, "batch");
        assert_eq!(revision, base_revision + 1);
        assert_eq!(inner.project, base_project);
        assert_eq!(inner.dsl_source, base_dsl);
        assert!(!inner.dirty);
        assert!(inner.undo.undo.is_empty());
        assert!(inner.transaction.is_none());
        assert!(inner.rollback_transaction().is_err());
    }

    #[test]
    fn rollback_is_byte_identical_and_keeps_one_entry_per_batch() {
        let mut inner = test_inner();
        let base_bytes = oc_dsl::serialize(&inner.project).into_bytes();
        let base_dsl = inner.dsl_source.clone();
        let base_revision = inner.revision;
        inner
            .begin_transaction("bytes".into(), "test".into())
            .unwrap();
        edit_tempo(&mut inner, 90.0);
        edit_tempo(&mut inner, 130.0);
        inner.rollback_transaction().unwrap();
        assert_eq!(oc_dsl::serialize(&inner.project).into_bytes(), base_bytes);
        assert_eq!(inner.dsl_source, base_dsl);
        assert_eq!(inner.revision, base_revision + 1);
        assert!(inner.undo.undo.is_empty());
        assert!(inner.undo.redo.is_empty());
    }

    #[test]
    fn undo_sees_exactly_one_entry_per_transaction() {
        let mut inner = test_inner();
        inner
            .begin_transaction("three edits".into(), "test".into())
            .unwrap();
        edit_tempo(&mut inner, 100.0);
        edit_tempo(&mut inner, 120.0);
        edit_tempo(&mut inner, 140.0);
        // Each edit is its own entry until the batch collapses them.
        assert!(!inner.undo.undo.is_empty());
        inner.commit_transaction().unwrap();
        assert_eq!(inner.undo.undo.len(), 1);
        assert_eq!(inner.undo.undo.last().unwrap().tag, "three edits");
        let mut project = inner.project.clone();
        let label = inner.undo.undo(&mut project).expect("one undo entry");
        assert_eq!(label, "three edits");
        assert_eq!(project.properties.tempo, 120.0);
        let mut redone = project.clone();
        let label = inner.undo.redo(&mut redone).expect("one redo entry");
        assert_eq!(label, "three edits");
        assert_eq!(redone.properties.tempo, 140.0);
    }

    #[test]
    fn a_committed_batch_describes_the_whole_batch_with_no_display_text() {
        let mut inner = test_inner();
        let start = inner.project.properties.tempo;
        inner
            .begin_transaction("turn".into(), crate::state::panel_batch_owner(Some("s1")))
            .unwrap();
        let _acting = crate::edit_history::act_as(Author::Agent {
            session: Some("s1".into()),
        });
        edit_tempo(&mut inner, 130.0);
        edit_tempo(&mut inner, 142.0);
        drop(_acting);
        inner.commit_transaction().unwrap();
        let history = inner.undo.history(&inner.project.properties);
        assert_eq!(history.len(), 1);
        assert_eq!(
            history[0].changes.changes,
            vec![Change::Tempo {
                from: start,
                to: 142.0
            }]
        );
        assert_eq!(
            history[0].author,
            Author::Agent {
                session: Some("s1".into())
            }
        );
        assert!(
            !serde_json::to_string(&history[0])
                .unwrap()
                .contains("Transaction")
        );
    }

    #[test]
    fn a_no_edit_batch_rolls_back_without_moving_the_revision() {
        let mut inner = test_inner();
        let revision = inner.revision;
        let tempo = inner.project.properties.tempo;
        inner
            .begin_transaction("empty".into(), "test".into())
            .unwrap();
        inner.project.properties.tempo = tempo - 1.0;
        let (_, after) = inner.rollback_transaction().unwrap();
        assert_eq!(after, revision);
        assert_eq!(inner.project.properties.tempo, tempo);
    }

    #[test]
    fn commit_squashes_the_batch_into_one_undo_entry() {
        let mut inner = test_inner();
        edit_tempo(&mut inner, 100.0);
        let revision_before_batch = inner.revision;
        inner
            .begin_transaction("batch".into(), "test".into())
            .unwrap();
        edit_tempo(&mut inner, 130.0);
        edit_tempo(&mut inner, 142.0);
        let revision = inner.commit_transaction().unwrap().1;
        assert_eq!(revision, revision_before_batch + 1);
        assert_eq!(inner.project.properties.tempo, 142.0);
        assert_eq!(inner.undo.undo.len(), 2);
        assert_eq!(inner.undo.undo.last().unwrap().tag, "batch");
        assert!(inner.transaction.is_none());
        assert!(
            inner
                .begin_transaction("again".into(), "test".into())
                .is_ok()
        );
        assert!(
            inner
                .begin_transaction("twice".into(), "test".into())
                .is_err()
        );
        inner.rollback_transaction().unwrap();
        assert!(inner.commit_transaction().is_err());
    }

    #[test]
    fn revision_guard_rejects_stale_and_accepts_the_transaction_base() {
        let mut inner = test_inner();
        assert!(inner.check_revision(None).is_ok());
        assert!(inner.check_revision(Some(0)).is_ok());
        inner.bump_revision();
        let error = inner.check_revision(Some(0)).unwrap_err();
        assert!(error.contains("stale revision 0"), "{error}");
        assert!(inner.check_revision(Some(1)).is_ok());

        inner
            .begin_transaction("batch".into(), "test".into())
            .unwrap();
        inner.bump_revision();
        // The batch owns the bump: the revision stays at the base until commit.
        assert!(inner.check_revision(Some(1)).is_ok());
        assert!(inner.check_revision(Some(2)).is_err());
        assert!(inner.check_revision(Some(0)).is_err());
        inner.rollback_transaction().unwrap();
        assert!(inner.check_revision(Some(1)).is_err());
        assert!(inner.check_revision(Some(2)).is_ok());
    }

    // ── Scoped, gesture-driven undo ────────────────────────────────────────

    use std::time::Duration;

    fn stack_edit(
        stack: &mut UndoStack,
        project: &mut Project,
        name: &str,
        scope: UndoScope,
        tempo: f64,
    ) {
        let old = project.clone();
        project.properties.tempo = tempo;
        project.name = Some(name.to_string());
        stack
            .push(old, project, UndoEdit::new(name, scope))
            .expect("the test edit records");
    }

    #[test]
    fn a_slow_gesture_is_one_entry_regardless_of_elapsed_time() {
        let mut stack = UndoStack::new();
        let mut project = default_project();
        let start = UNIX_EPOCH + Duration::from_secs(1_700_000_000);
        stack.begin_gesture(UndoScope::MixerLevels);
        for step in 0..200 {
            let old = project.clone();
            project.properties.tempo = 100.0 + step as f64 * 0.01;
            stack
                .push_at(
                    old,
                    &project,
                    UndoEdit::new("mixer levels", UndoScope::MixerLevels),
                    start + Duration::from_millis(step * 10),
                )
                .expect("the test edit records");
        }
        assert!(stack.is_in_gesture());
        stack.end_gesture();
        assert!(!stack.is_in_gesture());

        assert_eq!(stack.undo.len(), 1, "2 s of updates is still one entry");
        let history = stack.history(&project.properties);
        assert_eq!(history.len(), 1);
        assert!(history[0].changes.changes.iter().any(|change| matches!(
            change,
            Change::Tempo { to, .. } if (*to - 101.99).abs() < 1e-9
        )));
        assert_eq!(history[0].scopes, UndoScopes::one(UndoScope::MixerLevels));
        assert_eq!(history[0].timestamp, 1_700_000_000_000);
        assert!(history[0].applied);
    }

    #[test]
    fn unrelated_quick_edits_stay_separate() {
        let mut stack = UndoStack::new();
        let mut project = default_project();
        stack_edit(
            &mut stack,
            &mut project,
            "tempo",
            UndoScope::Transport,
            121.0,
        );
        stack_edit(
            &mut stack,
            &mut project,
            "clip move",
            UndoScope::Project,
            122.0,
        );
        assert_eq!(stack.undo.len(), 2, "different scopes never merge");
        assert!(stack.history(&project.properties)[1].changes.changes.iter().any(
            |change| matches!(change, Change::ProjectRenamed { to: Some(to), .. } if to == "clip move")
        ));
    }

    #[test]
    fn same_scope_edits_inside_a_gesture_merge() {
        let mut stack = UndoStack::new();
        let mut project = default_project();
        stack.begin_gesture(UndoScope::MixerLevels);
        stack_edit(
            &mut stack,
            &mut project,
            "mixer levels",
            UndoScope::MixerLevels,
            123.0,
        );
        stack_edit(
            &mut stack,
            &mut project,
            "mixer levels",
            UndoScope::MixerLevels,
            124.0,
        );
        assert_eq!(stack.undo.len(), 1, "the gesture merged both updates");
        stack.end_gesture();

        stack_edit(
            &mut stack,
            &mut project,
            "mixer levels",
            UndoScope::MixerLevels,
            125.0,
        );
        assert_eq!(stack.undo.len(), 2, "the gesture ended, so this is new");
    }

    #[test]
    fn one_gesture_merges_every_later_push_into_the_entry_it_opened() {
        let mut stack = UndoStack::new();
        let mut project = default_project();
        let start_tempo = project.properties.tempo;
        stack.begin_gesture(UndoScope::Project);
        for (step, tempo) in [121.0, 122.0, 123.0].into_iter().enumerate() {
            let name = format!("clip move {step}");
            stack_edit(&mut stack, &mut project, &name, UndoScope::Project, tempo);
        }
        stack.end_gesture();

        assert_eq!(stack.undo.len(), 1, "three pushes are one drag");
        let mut reverted = project.clone();
        stack.undo(&mut reverted).unwrap();
        assert_eq!(
            reverted.properties.tempo, start_tempo,
            "undo reverts all three pushes"
        );
    }

    #[test]
    fn two_gestures_are_two_entries_and_undo_reverts_only_the_second() {
        let mut stack = UndoStack::new();
        let mut project = default_project();
        stack.begin_gesture(UndoScope::Project);
        stack_edit(
            &mut stack,
            &mut project,
            "move clip 1",
            UndoScope::Project,
            121.0,
        );
        stack.end_gesture();

        stack.begin_gesture(UndoScope::Project);
        stack_edit(
            &mut stack,
            &mut project,
            "move clip 2",
            UndoScope::Project,
            122.0,
        );
        stack.end_gesture();

        let history = stack.history(&project.properties);
        let names: Vec<&str> = history
            .iter()
            .filter_map(|entry| {
                entry
                    .changes
                    .changes
                    .iter()
                    .find_map(|change| match change {
                        Change::ProjectRenamed { to: Some(name), .. } => Some(name.as_str()),
                        _ => None,
                    })
            })
            .collect();
        assert_eq!(names, ["move clip 1", "move clip 2"]);

        let mut reverted = project.clone();
        assert_eq!(stack.undo(&mut reverted).unwrap(), "move clip 2");
        assert_eq!(
            reverted.properties.tempo, 121.0,
            "only the second drag reverted"
        );
    }

    #[test]
    fn a_gesture_after_a_plain_edit_does_not_extend_its_entry() {
        let mut stack = UndoStack::new();
        let mut project = default_project();
        stack_edit(
            &mut stack,
            &mut project,
            "add clip",
            UndoScope::Project,
            121.0,
        );

        stack.begin_gesture(UndoScope::Project);
        stack_edit(
            &mut stack,
            &mut project,
            "clip move",
            UndoScope::Project,
            122.0,
        );
        stack.end_gesture();

        assert_eq!(stack.undo.len(), 2, "the drag opened its own entry");
        let history = stack.history(&project.properties);
        let names: Vec<&str> = history
            .iter()
            .filter_map(|entry| {
                entry
                    .changes
                    .changes
                    .iter()
                    .find_map(|change| match change {
                        Change::ProjectRenamed { to: Some(name), .. } => Some(name.as_str()),
                        _ => None,
                    })
            })
            .collect();
        assert_eq!(names, ["add clip", "clip move"]);

        let mut reverted = project.clone();
        assert_eq!(stack.undo(&mut reverted).unwrap(), "clip move");
        assert_eq!(
            reverted.properties.tempo, 121.0,
            "undo reverts the drag, not the plain edit"
        );
    }

    #[test]
    fn nested_gestures_share_the_outer_entry() {
        let mut stack = UndoStack::new();
        let mut project = default_project();
        let start_tempo = project.properties.tempo;
        stack.begin_gesture(UndoScope::Project);
        stack.begin_gesture(UndoScope::MixerLevels);
        stack_edit(
            &mut stack,
            &mut project,
            "clip move",
            UndoScope::Project,
            121.0,
        );
        stack.end_gesture();
        assert!(stack.is_in_gesture(), "the outer gesture is still open");
        stack_edit(
            &mut stack,
            &mut project,
            "clip move",
            UndoScope::Project,
            122.0,
        );
        stack.end_gesture();
        assert!(!stack.is_in_gesture());

        assert_eq!(stack.undo.len(), 1, "a nested gesture is still one entry");
        let mut reverted = project.clone();
        stack.undo(&mut reverted).unwrap();
        assert_eq!(reverted.properties.tempo, start_tempo);
    }

    #[test]
    fn a_gesture_that_returns_to_its_start_leaves_no_entry() {
        let mut stack = UndoStack::new();
        let mut project = default_project();
        let before = project.clone();
        stack.begin_gesture(UndoScope::Project);
        stack_edit(
            &mut stack,
            &mut project,
            "clip move",
            UndoScope::Project,
            121.0,
        );
        assert_eq!(stack.undo.len(), 1);

        let old = std::mem::replace(&mut project, before.clone());
        stack
            .push(
                old,
                &project,
                UndoEdit::new("clip move", UndoScope::Project),
            )
            .expect("the test edit records");
        stack.end_gesture();
        assert!(stack.undo.is_empty(), "no net change leaves no entry");
    }

    #[test]
    fn a_gesture_that_changes_nothing_keeps_the_previous_entry() {
        let mut stack = UndoStack::new();
        let mut project = default_project();
        stack_edit(
            &mut stack,
            &mut project,
            "add clip",
            UndoScope::Project,
            121.0,
        );
        stack.begin_gesture(UndoScope::Project);
        let old = project.clone();
        stack
            .push(
                old,
                &project,
                UndoEdit::new("clip move", UndoScope::Project),
            )
            .expect("the test edit records");
        stack.end_gesture();

        assert_eq!(stack.undo.len(), 1, "the empty gesture added nothing");
        assert_eq!(stack.undo[0].tag, "add clip", "and removed nothing");
    }

    #[test]
    fn explicit_merge_needs_an_intersecting_scope() {
        let mut stack = UndoStack::new();
        let mut project = default_project();
        stack_edit(
            &mut stack,
            &mut project,
            "note move",
            UndoScope::Project,
            126.0,
        );
        let old = project.clone();
        project.properties.tempo = 127.0;
        stack
            .push(
                old,
                &project,
                UndoEdit::new("note move", UndoScope::Project).merge(),
            )
            .expect("the test edit records");
        assert_eq!(stack.undo.len(), 1, "same scope plus merge appends");

        let old = project.clone();
        project.properties.tempo = 128.0;
        stack
            .push(
                old,
                &project,
                UndoEdit::new("tempo", UndoScope::Transport).merge(),
            )
            .expect("the test edit records");
        assert_eq!(stack.undo.len(), 2, "no scope intersection, no merge");
    }

    #[test]
    fn restoring_a_level_matches_replaying_the_edits_forward() {
        let mut stack = UndoStack::new();
        let mut project = default_project();
        let mut forward = vec![oc_dsl::serialize(&project).into_bytes()];
        for (name, scope, tempo) in [
            ("note move", UndoScope::Project, 121.0),
            ("mixer levels", UndoScope::MixerLevels, 122.0),
            ("tempo", UndoScope::Transport, 123.0),
            ("clip move", UndoScope::Project, 124.0),
        ] {
            let old = project.clone();
            project.properties.tempo = tempo;
            stack
                .push(old, &project, UndoEdit::new(name, scope))
                .expect("the test edit records");
            forward.push(oc_dsl::serialize(&project).into_bytes());
        }
        assert_eq!(stack.undo.len(), 4);

        let mut jumped = project.clone();
        stack.restore_undo_level(2, &mut jumped).unwrap();
        assert_eq!(
            oc_dsl::serialize(&jumped).into_bytes(),
            forward[2],
            "level 2 must be byte-identical to replaying two edits"
        );
        let history = stack.history(&jumped.properties);
        assert_eq!(history.len(), 4);
        assert!(history[0].applied && history[1].applied);
        assert!(!history[2].applied && !history[3].applied);
        assert_eq!(history[1].index, 2);

        stack.restore_undo_level(4, &mut jumped).unwrap();
        assert_eq!(oc_dsl::serialize(&jumped).into_bytes(), forward[4]);
        assert!(
            stack
                .history(&jumped.properties)
                .iter()
                .all(|entry| entry.applied)
        );

        stack.restore_undo_level(0, &mut jumped).unwrap();
        assert_eq!(oc_dsl::serialize(&jumped).into_bytes(), forward[0]);
        assert!(stack.restore_undo_level(5, &mut jumped).is_err());
    }

    #[test]
    fn undo_inside_a_batch_rewinds_its_last_step_and_the_turn_keeps_one_entry() {
        let mut inner = test_inner();
        edit_tempo(&mut inner, 100.0);
        let history_before = inner.undo.undo.len();
        inner
            .begin_transaction("turn".into(), "test".into())
            .unwrap();
        edit_tempo(&mut inner, 130.0);
        edit_tempo(&mut inner, 142.0);

        let label = inner
            .undo_step()
            .expect("a batch must be able to undo its own last step");
        assert_eq!(label, "tempo");
        assert_eq!(inner.project.properties.tempo, 130.0);
        assert!(inner.transaction.is_some(), "the batch keeps going");

        inner.commit_transaction().unwrap();
        assert_eq!(
            inner.undo.undo.len(),
            history_before + 1,
            "the turn publishes exactly one entry"
        );
        assert_eq!(inner.undo.undo.last().unwrap().tag, "turn");
        assert_eq!(inner.undo_step().unwrap(), "turn");
        assert_eq!(
            inner.project.properties.tempo, 100.0,
            "the turn's entry undoes the two edits it survived with"
        );
    }

    #[test]
    fn a_batch_that_undoes_a_pre_turn_edit_rolls_back_to_both_snapshots() {
        let mut inner = test_inner();
        edit_tempo(&mut inner, 100.0);
        let base_project = inner.project.clone();
        inner
            .begin_transaction("undo first".into(), "test".into())
            .unwrap();

        // The turn's first call is undo, so the newest entry predates the batch.
        assert_eq!(inner.undo_step().unwrap(), "tempo");
        assert_ne!(inner.project, base_project);

        inner.rollback_transaction().unwrap();
        assert_eq!(inner.project, base_project, "rollback restores the project");
        assert_eq!(inner.undo.undo.len(), 1, "and the history it found");
        assert!(inner.undo.redo.is_empty());
        assert_eq!(inner.undo.undo.last().unwrap().tag, "tempo");
    }

    #[test]
    fn a_new_edit_after_a_jump_drops_the_redo_levels() {
        let mut stack = UndoStack::new();
        let mut project = default_project();
        stack_edit(
            &mut stack,
            &mut project,
            "note move",
            UndoScope::Project,
            131.0,
        );
        stack_edit(
            &mut stack,
            &mut project,
            "clip move",
            UndoScope::Project,
            132.0,
        );
        stack.restore_undo_level(1, &mut project).unwrap();
        assert_eq!(stack.history(&project.properties).len(), 2);

        stack_edit(
            &mut stack,
            &mut project,
            "clip move",
            UndoScope::Project,
            133.0,
        );
        assert_eq!(
            stack.history(&project.properties).len(),
            2,
            "redo levels were truncated"
        );
        assert!(
            stack
                .history(&project.properties)
                .iter()
                .all(|entry| entry.applied)
        );
        assert!(stack.redo.is_empty());
    }

    #[test]
    fn a_corrupt_inverse_leaves_the_project_and_the_history_alone() {
        let mut stack = UndoStack::new();
        let mut project = default_project();
        stack_edit(
            &mut stack,
            &mut project,
            "move clip",
            UndoScope::Project,
            130.0,
        );
        stack.undo.last_mut().unwrap().inverse = b"not a patch".to_vec();

        let mut reverted = project.clone();
        let error = stack.undo(&mut reverted).unwrap_err();
        assert!(error.contains("could not undo"), "{error}");
        assert_eq!(reverted, project, "the project did not change");
        assert_eq!(stack.undo.len(), 1, "the corrupt entry stays on the stack");
        assert!(stack.redo.is_empty(), "nothing moved to the redo stack");
    }

    #[test]
    fn an_encode_failure_is_reported_and_keeps_the_recorded_history() {
        let mut stack = UndoStack::new();
        let mut project = default_project();
        stack_edit(
            &mut stack,
            &mut project,
            "move clip",
            UndoScope::Project,
            130.0,
        );
        let mut reverted = project.clone();
        stack.undo(&mut reverted).unwrap();
        assert_eq!(stack.redo.len(), 1);

        stack.fail_encode = true;
        let old = reverted.clone();
        reverted.properties.tempo = 140.0;
        let error = stack
            .push(old, &reverted, UndoEdit::new("tempo", UndoScope::Transport))
            .unwrap_err();
        assert!(error.contains("encoding"), "{error}");
        assert!(stack.undo.is_empty(), "a failed encode records no entry");
        assert_eq!(stack.redo.len(), 1, "and keeps the redo history");
    }

    // ── Parameter inventory cache ─────────────────────────────────────────

    fn cached_param(name: &str) -> PluginParam {
        PluginParam {
            id: 1,
            name: name.to_string(),
            module: "VST3".to_string(),
            min: 0.0,
            max: 1.0,
            default: 0.0,
            current: 0.0,
            display: "0.0000".to_string(),
            flags: 0,
        }
    }

    /// The poll the plugin panel runs: cached when it can, enumerated only on
    /// a miss.
    fn poll_params(
        cache: &mut ParamCache,
        preset: &str,
        enumerate: &mut impl FnMut() -> Vec<PluginParam>,
    ) -> Vec<PluginParam> {
        if let Some(cached) = cache.get(preset) {
            return cached.to_vec();
        }
        let params = enumerate();
        cache.store(preset, params.clone());
        params
    }

    #[test]
    fn a_param_poll_enumerates_once_per_second_until_the_plugin_reports_a_change() {
        let mut cache = ParamCache::default();
        let enumerations = std::cell::Cell::new(0);
        let mut enumerate = || {
            enumerations.set(enumerations.get() + 1);
            vec![cached_param("Gain")]
        };

        // Four polls in one second, a fast panel poll rate.
        let start = std::time::Instant::now();
        while start.elapsed() < Duration::from_secs(1) {
            assert_eq!(poll_params(&mut cache, "Piano", &mut enumerate).len(), 1);
            std::thread::sleep(Duration::from_millis(250));
        }
        assert_eq!(
            enumerations.get(),
            1,
            "a poll with no reported change reuses the inventory"
        );

        // The plugin reported a change: the next poll reads it again.
        cache.invalidate("Piano");
        assert_eq!(poll_params(&mut cache, "Piano", &mut enumerate).len(), 1);
        assert_eq!(enumerations.get(), 2, "a change costs one enumeration");
    }
}

#[cfg(test)]
#[path = "state/undo_failure_tests.rs"]
mod undo_failure_tests;
