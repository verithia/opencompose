//! The agent turn: provider rounds, tool dispatch and the saved conversation,
//! run by the backend for the desktop panel and for headless callers alike.
//!
//! The loop holds the wire it sends and is the only writer of the turn's
//! saved messages. Every message is recorded the moment it exists: the
//! assistant round before its calls run, each result as its call returns, and
//! the round's listening deliveries after the last result. A plan update
//! records its state in the same journal entry as the result. Dispatching a
//! tool that can act outside the transcript first records a start marker.
//! When a turn stops, completed calls keep their results, a started call
//! whose result is missing reads "outcome unknown" and an unstarted call
//! reads "not run". This holds for text-protocol calls too: their id travels
//! in the saved messages' metadata. Committed Clip edits stay through a
//! stop and retain their individual undo entries.
//!
//! The loop knows nothing about Tauri. A [`Host`] supplies the provider, the
//! tools, the person (if any) and the store; the desktop and headless hosts
//! differ only in who answers an approval.

pub mod gate;
pub mod host;
mod plan_evidence;
mod projection;
#[cfg(test)]
pub(crate) use projection::Projection;
pub mod results;
pub mod steering;
mod transactions;
pub mod wire;

use crate::ai::session_state::{PlanReference, SessionState, state_row};
use crate::ai::sessions::native_audio::PlanAudioCheck;
use crate::ai::sessions::tool_results::{FULL_RESULT, RESULT_SHA};
use crate::ai::sessions::turns::APPLICATION_RESULT_PREFIX;
use crate::ai::sessions::{CompactionFailure, MessageKind, SessionPermission, message_meta};
use crate::ai_service::AiError;
use gate::{Need, call_path};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use std::future::Future;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use tokio::sync::watch;
use wire::{Call, MAX_TOOL_ROUNDS, ROUNDS_LEFT_NOTICE};

/// The transaction tools share the same owner as the turn's independent edits.
const TRANSACTION_TOOLS: [&str; 3] = [
    "transaction_begin",
    "transaction_commit",
    "transaction_rollback",
];
/// The panel-local pager over truncated results.
pub const READ_TOOLCALL: &str = "read_toolcall";
/// The panel-local goal and plan writer.
pub const PLAN_UPDATE: &str = "plan_update";
/// The panel-local question to the person.
pub const ASK_USER: &str = "ask_user";
/// The panel-local subtree edit; it runs through the host, not the registry.
pub const EDIT_SUBTREE: &str = "edit_subtree";

/// The tools the loop answers itself, without the registry dispatcher.
#[derive(Clone, Copy)]
enum LocalTool {
    AskUser,
    ReadToolcall,
    PlanUpdate,
    EditSubtree,
}

impl LocalTool {
    fn parse(name: &str) -> Option<Self> {
        match name {
            ASK_USER => Some(Self::AskUser),
            READ_TOOLCALL => Some(Self::ReadToolcall),
            PLAN_UPDATE => Some(Self::PlanUpdate),
            EDIT_SUBTREE => Some(Self::EditSubtree),
            _ => None,
        }
    }
}

/// How a running turn is stopped. Cloned into every place that waits.
#[derive(Clone)]
pub struct Cancel(Arc<CancelState>);

struct CancelState {
    flag: Arc<AtomicBool>,
    notify: watch::Sender<bool>,
}

impl Default for Cancel {
    fn default() -> Self {
        Self(Arc::new(CancelState {
            flag: Arc::new(AtomicBool::new(false)),
            notify: watch::channel(false).0,
        }))
    }
}

impl Cancel {
    pub fn cancel(&self) {
        self.0.flag.store(true, Ordering::Release);
        self.0.notify.send_replace(true);
    }

    pub fn is_cancelled(&self) -> bool {
        self.0.flag.load(Ordering::Acquire)
    }

    /// The flag a blocking helper polls, so it needs no forwarding task.
    pub fn flag(&self) -> Arc<AtomicBool> {
        Arc::clone(&self.0.flag)
    }

    /// Resolves once the turn is cancelled.
    pub async fn cancelled(&self) {
        let mut receiver = self.0.notify.subscribe();
        let _ = receiver.wait_for(|cancelled| *cancelled).await;
    }
}

/// The document as the loop needs it.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Document {
    pub epoch: Option<u64>,
    pub transaction_id: Option<u64>,
    pub dsl: oc_dsl::authored::Shared<String>,
    pub revision: u64,
    pub track_count: usize,
}

impl Document {
    pub(crate) fn capture(inner: &crate::state::AppStateInner) -> Self {
        Self {
            epoch: inner.authored.as_ref().map(|_| inner.content_epoch),
            transaction_id: inner
                .authored
                .as_ref()
                .and_then(|_| inner.transaction.as_ref().map(|tx| tx.id)),
            dsl: inner.dsl_source.clone(),
            revision: inner.revision,
            track_count: inner.track_count(),
        }
    }

    pub(crate) fn matches_clip(&self, inner: &crate::state::AppStateInner, owner: &str) -> bool {
        inner.authored.is_some()
            && self.epoch == Some(inner.content_epoch)
            && self.revision == inner.revision
            && oc_dsl::authored::Shared::ptr_eq(&self.dsl, &inner.dsl_source)
            && match (self.transaction_id, &inner.transaction) {
                (Some(id), Some(batch)) => id == batch.id && batch.owner == owner,
                (None, None) => true,
                _ => false,
            }
    }
}

/// An applied edit: the document it left and the typed facts of what it
/// changed, which the call's row shows.
pub struct Edited {
    pub document: Document,
    pub changes: Option<oc_dsl::change::ChangeSet>,
    pub(crate) warnings: crate::agent_tools::warnings::WarningPage,
    pub(crate) playback_gap: Option<crate::state::clip_document::PlaybackGap>,
    pub(crate) clip_edit: Option<Box<crate::commands::clip_reply::ScopedClipEdit>>,
}

/// One dispatched tool call: the payload the model reads, and the typed edit
/// facts that belong to its saved row rather than to that payload.
pub struct Dispatched {
    pub value: Value,
    pub changes: Option<oc_dsl::change::ChangeSet>,
    pub(crate) written: Option<ReviewedWrite>,
    pub(crate) clip_edit: Option<Box<crate::commands::clip_reply::ScopedClipEdit>>,
}

impl From<Value> for Dispatched {
    fn from(value: Value) -> Self {
        Self {
            value,
            changes: None,
            written: None,
            clip_edit: None,
        }
    }
}

/// The source and batch left by a tool that added an undo step.
pub struct ReviewedWrite {
    before: oc_dsl::authored::Shared<String>,
    document: Document,
    epoch: u64,
    batch: u64,
}

pub(crate) struct RewoundWrite {
    pub(crate) document: Document,
    pub(crate) clip_edit: Option<Box<crate::commands::clip_reply::ScopedClipEdit>>,
}

impl ReviewedWrite {
    pub(crate) fn capture(
        inner: &crate::state::AppStateInner,
        owner: &str,
        before: &oc_dsl::authored::Shared<String>,
    ) -> Option<Self> {
        let batch = inner
            .transaction
            .as_ref()
            .filter(|batch| batch.owner == owner)?;
        Some(Self {
            before: before.clone(),
            document: Document::capture(inner),
            epoch: inner.content_epoch,
            batch: batch.id,
        })
    }

    pub(crate) fn undo(
        &self,
        inner: &mut crate::state::AppStateInner,
        owner: &str,
    ) -> Result<RewoundWrite, String> {
        if inner.revision != self.document.revision
            || inner.content_epoch != self.epoch
            || !oc_dsl::authored::Shared::ptr_eq(&inner.dsl_source, &self.document.dsl)
            || !inner
                .transaction
                .as_ref()
                .is_some_and(|batch| batch.id == self.batch && batch.owner == owner)
        {
            return Err("the project changed after the edit".into());
        }
        let base = crate::commands::DocumentBase::capture(inner);
        let (_, previous) = inner.undo_with_previous()?;
        Ok(RewoundWrite {
            document: Document::capture(inner),
            clip_edit: crate::commands::clip_reply::ScopedClipEdit::capture(base, previous, inner),
        })
    }
}

/// The audio a model can take in; `None` in [`TurnSpec`] means it cannot.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct AudioShape {
    pub channels: u8,
    pub sample_rate: u32,
}

/// One DSL-modifying call waiting for a person.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ApprovalRequest {
    pub call_id: String,
    pub tool: String,
    pub args: Map<String, Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    /// The subtree's DSL before the call, when a replacement names one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub before: Option<String>,
    /// The subtree's DSL a replacement would write.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub after: Option<String>,
}

/// A question the model asks a person, carrying no project change.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct UserQuestion {
    pub call_id: String,
    pub question: String,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub options: Vec<String>,
    pub free_text: bool,
    /// Longest free-text answer this question accepts, so the card and the
    /// host validate against one bound.
    pub max_chars: usize,
}

/// Longest free-text answer a question accepts, in characters.
pub const MAX_ANSWER_CHARS: usize = 4_000;

/// A person's answer to [`UserQuestion`]. `option` indexes `options`; `text` is
/// the free-text answer when one was typed.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
pub struct Reply {
    #[serde(default)]
    pub option: Option<usize>,
    #[serde(default)]
    pub text: Option<String>,
    /// Nobody answered in time. Only the host sets it; a view cannot.
    #[serde(skip)]
    pub expired: bool,
    /// The turn already holds all the questions a person may be shown.
    #[serde(skip)]
    pub busy: bool,
}

impl Reply {
    /// The answer a question gets when its wait runs out.
    pub fn expired() -> Self {
        Self {
            expired: true,
            ..Self::default()
        }
    }

    /// The refusal a question gets when the turn already holds its limit.
    pub fn busy() -> Self {
        Self {
            busy: true,
            ..Self::default()
        }
    }
}

/// A question a running turn waits on, as a window that reloaded reads it.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum PendingQuestion {
    Approval {
        #[serde(flatten)]
        request: ApprovalRequest,
    },
    UserQuestion {
        #[serde(flatten)]
        request: UserQuestion,
    },
}

/// A person's answer. `target` is the object the card named, so a refusal
/// can say what was refused; `always` allows the tool for the rest of the
/// conversation.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
pub struct Decision {
    pub approved: bool,
    #[serde(default)]
    pub target: Option<String>,
    #[serde(default)]
    pub always: bool,
    /// Nobody answered in time. Only the host sets it; a view cannot.
    #[serde(skip)]
    pub expired: bool,
}

impl Decision {
    /// The refusal a question gets when its wait runs out.
    pub fn expired() -> Self {
        Self {
            expired: true,
            ..Self::default()
        }
    }
}

/// What a view hears while a turn runs. A saved message is sent in its saved
/// form, so a live transcript and a reloaded one render the same rows.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum TurnEvent {
    /// A message the turn just saved.
    Message { message: Value },
    /// A call is about to run.
    Running { call_id: String, tool: String },
    /// A call waits for a person; answered with `ai_turn_answer`.
    Ask { request: ApprovalRequest },
    /// The model asks the person a question; answered with `ai_turn_reply`.
    AskUser { request: UserQuestion },
    /// A question's wait ran out; the call was refused and its card is gone.
    Expired { call_id: String },
    /// A replacement the loop is about to apply under `autoreview`.
    Preview {
        call_id: String,
        tool: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        path: Option<String>,
        before: String,
        after: String,
    },
    /// The request grew past the provider bounds, so its oldest tool pairs
    /// were folded into one summary row before the send.
    WireFolded {
        before_rows: usize,
        before_bytes: usize,
        after_rows: usize,
        after_bytes: usize,
        /// Tool pairs folded into the summary, and pairs kept whole.
        folded: usize,
        kept: usize,
    },
    /// Attachments the provider layer found changed or missing.
    Media { notices: Value },
}

/// Which step of closing a turn's batch failed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CommitFailure {
    /// The batch did not commit; it stays open.
    Commit,
    /// The batch committed; the project file was not written.
    Save,
}

/// A failed batch close: the step and the host's reason.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommitError {
    pub failure: CommitFailure,
    pub message: String,
}

impl CommitError {
    pub fn commit(message: impl Into<String>) -> Self {
        Self {
            failure: CommitFailure::Commit,
            message: message.into(),
        }
    }

    pub fn save(message: impl Into<String>) -> Self {
        Self {
            failure: CommitFailure::Save,
            message: message.into(),
        }
    }
}

/// Facts about a turn that stopped early. The loop reports numbers; a view
/// owns the prose and its translation.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct TurnStop {
    /// A person cancelled the turn; otherwise the loop stopped it.
    pub cancelled: bool,
    /// Calls that returned, and calls the model asked for.
    pub done: usize,
    pub planned: usize,
    /// Calls the stop left unstarted; each reads "not run" in the transcript.
    pub not_run: usize,
    /// Successful edits in this turn.
    pub edits: usize,
    /// This turn committed at least one edit.
    pub committed: bool,
    pub timed_out: bool,
    /// A failure ended the turn after it had edited; the edits stayed.
    pub failure_kept: bool,
    /// Why the batch did not end in the project file, in the host's words.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub commit_error: Option<String>,
    /// Which step failed: a `save` failure committed the edits in memory and
    /// in undo, and only the file is behind; a `commit` failure left the
    /// batch open, and the next turn commits it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub commit_failure: Option<CommitFailure>,
    /// The call that was running when the cancel arrived.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub in_flight: Option<String>,
}

/// How a turn ended. `failed` marks a turn that did not answer: `text` says
/// why in English for a headless caller; a view renders `stop` and `error`.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct TurnOutcome {
    pub text: String,
    pub failed: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stop: Option<TurnStop>,
    /// The provider or store failure that ended the turn.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<AiError>,
    /// The bounded facts from the turn's committed edits and batches.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub changes: Option<oc_dsl::change::ChangeSet>,
    /// Undo entry IDs created by this turn, in commit order.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub journal_entries: Vec<u64>,
}

/// What one turn is allowed to do.
#[derive(Debug, Clone)]
pub struct TurnSpec {
    /// System prompt, the saved conversation and the new user message, as
    /// the host prepared them.
    pub wire: Vec<Value>,
    pub permission: SessionPermission,
    /// Default label for the turn's edits.
    pub label: String,
    pub audio: Option<AudioShape>,
    /// Scopes `read_toolcall` pages to this conversation.
    pub scope: String,
    /// The conversation's toolset selection; `None` offers the whole panel.
    pub toolsets: Option<Vec<String>>,
    /// The model calls tools by writing `{tool, args}` in its text, because
    /// it has no native tool calling. Off, a text reply is only an answer:
    /// a call quoted in prose never runs.
    pub text_protocol: bool,
    /// The model's input window in tokens; 0 when unknown. The loop folds
    /// the wire to stay inside it and refuses a send that cannot fit.
    pub context_length: u64,
    /// Output tokens the model may write, held back from the compaction
    /// trigger so a summary-sized answer still fits after the request.
    pub max_output: u64,
}

/// Everything outside the loop. Every method that touches the project or
/// the store is the same domain operation the panel and `/call` use.
pub trait Host: Sync {
    /// Re-read the active model's cost when the next round starts.
    fn audio_token_rate(&self) -> Option<u32> {
        None
    }

    /// Resolve the live profile once per listen. Receipt and delivery must
    /// agree even when the user updates a profile during rendering.
    fn listening_shape(&self, initial: Option<AudioShape>) -> Option<AudioShape> {
        initial
    }

    type PreparedEdit: Send;

    /// A running turn may accept user messages without interrupting its work.
    fn checkpoint_steering(&self) -> bool {
        false
    }
    fn steering(&self) -> Option<&steering::Steering> {
        None
    }
    /// One provider round over exactly this wire.
    fn send(
        &self,
        wire: &[Value],
        round: usize,
        tools: Vec<crate::ai::ToolSpec>,
        output_limit: Option<u64>,
    ) -> impl Future<Output = Result<Value, AiError>> + Send;
    /// Opens a batch under the turn's own owner.
    fn begin_batch(&self, label: &str) -> impl Future<Output = Result<(), String>> + Send;
    /// Commits the open batch and writes the project file.
    fn commit_batch(&self) -> impl Future<Output = host::batch::BatchClose> + Send;
    /// Discards the turn's unpublished batch after a stop or a refused edit.
    fn abort_batch(&self) -> impl Future<Output = Result<Value, String>> + Send {
        async {
            self.call("transaction_rollback", &json!({}), &Cancel::default())
                .await
                .map(|reply| reply.value)
                .map_err(|refusal| refusal.to_string())
        }
    }
    /// The typed facts of the open batch, read before its commit.
    fn batch_changes(&self) -> impl Future<Output = Option<oc_dsl::change::ChangeSet>> + Send;
    /// Dispatches one registry tool. A refusal is the payload the model reads.
    fn call(
        &self,
        tool: &str,
        args: &Value,
        cancel: &Cancel,
    ) -> impl Future<Output = Result<Dispatched, Value>> + Send;
    /// Archive an audition's live native handoff before publishing its receipt.
    fn archive_audition(
        &self,
        _result: &mut Value,
        _delivery: &mut Value,
        _keep_listening: bool,
        _cancel: &Cancel,
    ) -> impl Future<Output = Result<(), String>> + Send {
        async { Ok(()) }
    }
    /// Looks up the origin of the conversation's grant without reading audio.
    fn plan_audio_tool(
        &self,
        _reference: &str,
    ) -> impl Future<Output = Option<crate::tool_registry::ToolId>> + Send {
        async { None }
    }
    /// Checks the grant's origin before verifying the original native artifact.
    fn verify_plan_audio(
        &self,
        _reference: &str,
        _toolsets: Option<&[String]>,
        _cancel: &Cancel,
    ) -> impl Future<Output = PlanAudioCheck> + Send {
        async { PlanAudioCheck::Unavailable }
    }
    /// Asks the person; `None` when nobody is there to ask.
    fn ask(&self, request: ApprovalRequest) -> impl Future<Output = Option<Decision>> + Send;
    /// Asks the person a question; `None` when nobody is there to ask.
    fn ask_user(&self, request: UserQuestion) -> impl Future<Output = Option<Reply>> + Send;
    /// Tools this conversation answered "always allow" for, read per call.
    fn allowed(&self) -> Vec<String>;
    /// Appends messages to the saved conversation, refusing a broken pairing,
    /// and returns their saved form: that is what the next request sends.
    fn record(&self, messages: &[Value])
    -> impl Future<Output = Result<Vec<Value>, String>> + Send;
    /// Compacts the saved conversation mid-turn and returns the new saved
    /// view. The host plans, calls the model with no store lock, and commits
    /// one record; a failure leaves the saved conversation unchanged.
    fn compact(
        &self,
        cancel: &Cancel,
    ) -> impl Future<Output = Result<Vec<Value>, CompactionFailure>> + Send;
    /// The full result a saved row recorded under `sha`, read from the saved
    /// conversation when the in-memory cache does not hold it.
    fn stored_result(&self, call: &str, sha: &str) -> impl Future<Output = Option<String>> + Send;
    /// Saves admitted human steering messages with their rewind snapshot.
    fn record_steering(
        &self,
        messages: &[Value],
    ) -> impl Future<Output = Result<Vec<Value>, String>> + Send {
        self.record(messages)
    }
    /// Marks a call as dispatched, before it runs.
    fn started(&self, call_id: &str) -> impl Future<Output = Result<(), String>> + Send;
    /// Answers the open calls of the last round and returns those results.
    fn close_round(
        &self,
    ) -> impl Future<Output = Result<Vec<crate::ai::sessions::turns::Closed>, String>> + Send;
    fn emit(&self, event: TurnEvent);
    /// The current document; a host with a view publishes it too.
    fn refresh(&self) -> impl Future<Output = Document> + Send;
    fn prepare_edit(
        &self,
        path: &str,
        dsl: &str,
        expected: &Document,
    ) -> impl Future<Output = Result<Self::PreparedEdit, Vec<String>>> + Send;
    fn apply_edit(
        &self,
        prepared: Self::PreparedEdit,
        expected: &Document,
    ) -> impl Future<Output = Result<Edited, String>> + Send;
    /// The original subtree's DSL, or an empty string when it is not there yet.
    fn subtree(&self, prepared: &Self::PreparedEdit) -> String;
    /// The errors the document `after` has that `before` did not. `Err` means
    /// there is no baseline to compare against.
    fn introduced_errors(
        &self,
        before: &oc_dsl::authored::Shared<String>,
        after: &Document,
    ) -> impl Future<Output = Result<Vec<String>, String>> + Send;
    /// Takes back the last edit as one undo step, only while the document is
    /// still at `written`: a change after the reviewed one owns the top entry.
    fn undo(&self, written: ReviewedWrite)
    -> impl Future<Output = Result<Document, String>> + Send;
}

/// Why the rounds ended; the turn closes the same way for each.
enum Ending {
    Answer(String),
    Empty,
    Cancelled,
    Cap,
    Repeated(String),
    CommitFailed,
    Failed(AiError),
}

/// The result of one call before it is shaped for the wire.
struct Ran {
    result: Value,
    changes: Option<oc_dsl::change::ChangeSet>,
    failed: bool,
    declined: bool,
    mutates: bool,
    deferred: bool,
    review_conflict: bool,
    /// State that takes effect only when the result is recorded with it.
    states: Vec<SessionState>,
}

struct ReviewRefusal {
    payload: Value,
    intervening_change: bool,
}

struct SavedToolResult<'a> {
    call_id: String,
    sha: &'a str,
}

struct Turn<'a, H: Host> {
    host: &'a H,
    spec: TurnSpec,
    tools: projection::Projection,
    cancel: Cancel,
    wire: Vec<Value>,
    expected: Document,
    // Only a batch opened on observed clip content may restore that base.
    known_base_epoch: Option<u64>,
    // Steering checkpoints survive a rollback of the next instruction.
    committed_edits: usize,
    committed_changes: Option<oc_dsl::change::ChangeSet>,
    journal_entries: Vec<u64>,
    commit_error: Option<CommitError>,
    batch: bool,
    explicit_batch: bool,
    independent: bool,
    planned: usize,
    done: usize,
    edits: usize,
    previous: Vec<String>,
    last_action: String,
    in_flight: Option<String>,
    /// Unique per turn; names its text-protocol calls.
    nonce: String,
    /// The token budget, calibrated by each round's reported input, and
    /// where the turn's ask sits in the wire.
    budget: Option<wire::TokenBudget>,
    ask: Option<usize>,
    /// Leading system rows, which every resend keeps in front of the saved view.
    system_len: usize,
    /// Mid-turn compaction attempts, bounded so a request that cannot
    /// shrink does not call the model again every round.
    mid_compactions: usize,
    /// The context-share thresholds this turn already reported.
    context_warned: [bool; 2],
}

/// How many times one turn may compact its saved conversation.
const MAX_MID_TURN_COMPACTIONS: usize = 2;

/// Runs one turn to its end. Never returns with the batch open unless its
/// commit failed, and never leaves a call of the last round unanswered.
async fn run_projected<H: Host>(
    host: &H,
    spec: TurnSpec,
    cancel: Cancel,
    tools: projection::Projection,
) -> TurnOutcome {
    let mut wire = spec.wire.clone();
    for message in &mut wire {
        if message.get("message_meta").is_none()
            && let Some(object) = message.as_object_mut()
            && matches!(
                object.get("role").and_then(Value::as_str),
                Some("user" | "assistant" | "tool")
            )
        {
            let kind = match object["role"].as_str() {
                Some("assistant") => MessageKind::Assistant,
                Some("tool") => MessageKind::Tool,
                _ if object.contains_key("context") => continue,
                _ => MessageKind::User,
            };
            object.insert("message_meta".into(), message_meta(kind));
        }
    }
    let expected = host.refresh().await;
    let system_len = wire
        .iter()
        .take_while(|message| message["role"] == "system")
        .count();
    let independent = expected.epoch.is_some();
    let mut turn = Turn {
        host,
        tools,
        spec,
        cancel,
        wire,
        expected,
        known_base_epoch: None,
        committed_edits: 0,
        committed_changes: None,
        journal_entries: Vec::new(),
        commit_error: None,
        batch: false,
        explicit_batch: false,
        independent,
        planned: 0,
        done: 0,
        edits: 0,
        previous: Vec::new(),
        last_action: "none".into(),
        in_flight: None,
        nonce: turn_nonce(),
        budget: None,
        ask: None,
        system_len,
        mid_compactions: 0,
        context_warned: [false; 2],
    };
    turn.budget =
        wire::TokenBudget::new(turn.spec.context_length, turn.tools.tokens()).map(|budget| {
            budget.for_compaction(
                turn.spec.max_output,
                crate::ai::compaction_prompt::prompt_tokens(),
            )
        });
    turn.ask = wire::turn_ask(&turn.wire);
    turn.refresh_state_context().await;
    let ending = match turn.rounds().await {
        Ok(ending) | Err(ending) => ending,
    };
    if let Some(inbox) = host.steering() {
        inbox.close();
    }
    turn.close(ending).await
}

impl<H: Host> Turn<'_, H> {
    async fn rounds(&mut self) -> Result<Ending, Ending> {
        let mut observation: Option<(Value, Document)> = None;
        for round in 0..MAX_TOOL_ROUNDS {
            self.stop_if_cancelled()?;
            self.deliver_steering(steering::Boundary::Continue).await?;
            if let Some(budget) = &mut self.budget {
                budget.audio_rate = self.host.audio_token_rate();
            }
            self.compact_saved().await?;
            let output_limit = self.fit_wire().await?;
            let visible = self.wire.len();
            // A native reply can contain several calls. Its author has not
            // seen the reads from that reply until this next request, and
            // compaction may have removed the observation altogether.
            if let Some((row, mut document)) = observation.take()
                && self.wire.contains(&row)
            {
                // A read proves content, never ownership. Our own batch may
                // have opened or closed since that read. Keep its current stamp
                // and require the observed source, revision and epoch at edit.
                if document.epoch.is_some() {
                    document.transaction_id = self.expected.transaction_id.filter(|_| self.batch);
                }
                self.expected = document;
            }
            let reply = tokio::select! {
                biased;
                () = self.cancel.cancelled() => return Err(Ending::Cancelled),
                reply = self.host.send(&self.wire, round, self.tools.specs(), output_limit) => reply,
            };
            let reply = match reply {
                Ok(reply) => {
                    self.observe_usage(&reply);
                    reply
                }
                Err(_) if self.cancel.is_cancelled() => return Err(Ending::Cancelled),
                Err(error) => return Err(Ending::Failed(error)),
            };
            let native = reply["tool_calls"].is_array();
            let calls: Vec<Call> = if native {
                let raw = reply["tool_calls"].as_array().cloned().unwrap_or_default();
                let calls: Vec<Call> = raw.iter().filter_map(Call::from_wire).collect();
                let mut ids: Vec<&str> = calls.iter().map(|call| call.id.as_str()).collect();
                ids.sort_unstable();
                ids.dedup();
                if calls.len() != raw.len() || ids.len() != calls.len() {
                    return Err(Ending::Failed(AiError::new(
                        "provider",
                        "Malformed tool call envelope",
                    )));
                }
                calls
            } else if self.spec.text_protocol {
                let id = wire::text_call_id(&self.nonce, round);
                wire::text_tool_call(reply["content"].as_str().unwrap_or_default(), &id)
                    .into_iter()
                    .collect()
            } else {
                Vec::new()
            };
            if calls.len() > crate::ai::MAX_TOOL_CALLS_PER_BATCH {
                return Err(Ending::Failed(AiError::new(
                    "provider",
                    format!(
                        "Tool batch has {} calls; limit is {}",
                        calls.len(),
                        crate::ai::MAX_TOOL_CALLS_PER_BATCH
                    ),
                )));
            }
            let assistant = assistant_message(
                &reply,
                native.then_some(&calls),
                calls.first().filter(|_| !native),
            );
            self.push(vec![assistant]).await?;
            if calls.is_empty() {
                self.stop_if_cancelled()?;
                // A message needs a round to be answered in. The last round has
                // none left, so its inbox is not drained: closing the turn
                // refuses what waits, and the caller still holds it.
                let rounds_left = round + 1 < MAX_TOOL_ROUNDS;
                if rounds_left && self.deliver_steering(steering::Boundary::Finish).await? {
                    continue;
                }
                let text = reply["content"].as_str().unwrap_or_default();
                return Ok(if text.trim().is_empty() {
                    Ending::Empty
                } else {
                    Ending::Answer(text.to_owned())
                });
            }
            // A reply that arrived after Stop is saved, and none of its calls run.
            self.stop_if_cancelled()?;
            self.planned += calls.len();
            let keys: Vec<String> = calls.iter().map(Call::key).collect();
            if let Some(repeated) = calls.iter().zip(&keys).find_map(|(call, key)| {
                (self.previous.contains(key) && crate::tool_registry::is_mutation_tool(&call.name))
                    .then_some(call)
            }) {
                let text = format!(
                    "the model repeated the same call twice ({}); stopping instead of looping",
                    repeated.key()
                );
                let message =
                    result_message(repeated, native, &json!({ "error": text }).to_string());
                self.push(vec![message]).await?;
                self.done += 1;
                return Err(Ending::Repeated(text));
            }
            self.previous = keys;
            let mut deliveries = Vec::new();
            let mut state_changed = false;
            for call in &calls {
                self.stop_if_cancelled()?;
                self.last_action = call.name.clone();
                self.host.emit(TurnEvent::Running {
                    call_id: call.id.clone(),
                    tool: call.name.clone(),
                });
                let ran = self.run_call(call, &deliveries, visible).await?;
                state_changed |= !ran.states.is_empty();
                self.finish_call(call, native, ran, &mut deliveries, &mut observation)
                    .await?;
                if self.cancel.is_cancelled() {
                    self.in_flight = Some(call.name.clone());
                    return Err(Ending::Cancelled);
                }
                if self.commit_error.is_some() {
                    return Err(Ending::CommitFailed);
                }
            }
            let remaining = MAX_TOOL_ROUNDS - round - 1;
            deliveries.extend(self.budget_notices(remaining));
            if !deliveries.is_empty() {
                self.push(deliveries).await?;
            }
            if state_changed {
                self.refresh_state_context().await;
            }
        }
        Ok(Ending::Cap)
    }

    /// Keeps the one derived goal-and-plan row in front of the conversation.
    /// It is rebuilt from the saved state rows after a round writes them, and
    /// it is never saved.
    async fn refresh_state_context(&mut self) {
        use crate::ai::session_state;
        use plan_evidence::Observation;
        use std::collections::HashMap;

        let (goal, plan) = crate::ai::session_state::current_state(&self.wire);
        let mut labels = HashMap::new();
        if let Some(plan) = &plan
            && let Some((index, _)) = session_state::latest_state_rows(&self.wire)
                .into_iter()
                .find(|(_, state)| state.is_plan())
        {
            // Later responses, including a reused call id, cannot change the
            // evidence a plan step originally cited.
            let prefix = &self.wire[..index];
            for reference in plan_evidence::references(plan) {
                if labels.contains_key(reference) {
                    continue;
                }
                let label = match plan_evidence::observe(
                    reference,
                    prefix,
                    self.spec.toolsets.as_deref(),
                ) {
                    Some(Observation::Audio) => {
                        let PlanReference::NativeAudio { reference } = reference else {
                            unreachable!("audio observations belong to native audio references")
                        };
                        match self
                            .host
                            .verify_plan_audio(
                                reference,
                                self.spec.toolsets.as_deref(),
                                &self.cancel,
                            )
                            .await
                        {
                            PlanAudioCheck::Verified => Observation::Audio.label(),
                            PlanAudioCheck::Deferred => {
                                "Original native audio listed (verify the artifact on access)"
                            }
                            PlanAudioCheck::Unavailable => {
                                "Historical native audio (original artifact unavailable)"
                            }
                            PlanAudioCheck::Unauthorized => {
                                "Historical reference (unresolved or unauthorized at this cut)"
                            }
                        }
                    }
                    Some(observation) => observation.label(),
                    None => "Historical reference (unresolved or unauthorized at this cut)",
                };
                labels.insert(reference, label);
            }
        }
        let row =
            session_state::context_with_evidence(goal.as_ref(), plan.as_deref(), |reference| {
                labels.get(reference).copied()
            });
        let context = crate::ai::session_state::CONTEXT_STATE;
        let existing = self
            .wire
            .iter()
            .position(|message| message["context"] == context);
        match (existing, row) {
            (Some(index), Some(row)) => self.wire[index] = row,
            (Some(index), None) => {
                self.wire.remove(index);
                self.ask = self.ask.map(|ask| ask - usize::from(index < ask));
            }
            (None, Some(row)) => {
                let index = crate::ai::session_state::insert_after_system(&mut self.wire, row);
                self.ask = self.ask.map(|ask| ask + usize::from(index <= ask));
            }
            (None, None) => {}
        }
    }

    async fn deliver_steering(&mut self, boundary: steering::Boundary) -> Result<bool, Ending> {
        let pending = self
            .host
            .steering()
            .map(|inbox| inbox.take(boundary))
            .unwrap_or_default();
        if pending.is_empty() {
            return Ok(false);
        }
        // A steering row is a rewind anchor. Its document must already
        // have a real journal position when the session records the row.
        if self.batch
            && !self.independent
            && self.host.checkpoint_steering()
            && let Err(error) = self.commit_open_batch().await.outcome
        {
            for row in pending {
                let _ = row
                    .receipt
                    .send(Err(steering::Undelivered::Save(error.message.clone())));
            }
            return Err(Ending::Failed(AiError::new("session_save", error.message)));
        }
        let messages: Vec<Value> = pending.iter().map(|row| row.message.clone()).collect();
        // A message inside an explicit transaction belongs to this turn. Its
        // provisional document has no corresponding committed rewind point.
        let result = if self.independent && self.batch {
            self.host.record(&messages).await
        } else {
            self.host.record_steering(&messages).await
        }
        .map(|saved| self.extend_saved(saved));
        for row in pending {
            let _ = row.receipt.send(match &result {
                Ok(()) => Ok(()),
                Err(error) => Err(steering::Undelivered::Save(error.clone())),
            });
        }
        result.map_err(|error| Ending::Failed(AiError::new("session_save", error)))?;
        // A new instruction may intentionally revisit the previous edit.
        self.previous.clear();
        Ok(true)
    }

    fn stop_if_cancelled(&self) -> Result<(), Ending> {
        if self.cancel.is_cancelled() {
            Err(Ending::Cancelled)
        } else {
            Ok(())
        }
    }

    /// Records messages, then extends the wire with their saved form. A
    /// message the store refused is not sent either, so the request and the
    /// saved conversation never diverge.
    async fn push(&mut self, mut messages: Vec<Value>) -> Result<(), Ending> {
        // Persist anonymous delivery labels without publishing or indexing
        // the corresponding bytes as ordinary conversation attachments.
        let mut live = Vec::new();
        for (index, message) in messages.iter_mut().enumerate() {
            if wire::live_blind_pair(message).is_some()
                && let Some(audio) = message
                    .as_object_mut()
                    .and_then(|row| row.remove("input_audio"))
            {
                live.push((index, audio));
            }
        }
        let mut saved = self
            .host
            .record(&messages)
            .await
            .map_err(|error| Ending::Failed(AiError::new("session_save", error)))?;
        if saved.len() == messages.len() {
            for (index, audio) in live {
                if saved[index]["content"] == messages[index]["content"] {
                    saved[index]["input_audio"] = audio;
                }
            }
        }
        self.extend_saved(saved);
        Ok(())
    }

    fn extend_saved(&mut self, saved: Vec<Value>) {
        for message in saved {
            self.host.emit(TurnEvent::Message {
                message: without_inline_bytes(&message),
            });
            self.wire.push(message);
        }
    }

    /// Asks the host to compact the saved conversation when the wire reaches
    /// the compaction threshold, then rebuilds the wire from the saved view.
    /// The open round stays verbatim because rounds are saved as they happen.
    async fn compact_saved(&mut self) -> Result<(), Ending> {
        let Some(budget) = self.budget else {
            return Ok(());
        };
        if self
            .wire
            .iter()
            .any(|message| wire::live_blind_pair(message).is_some())
        {
            return Ok(());
        }
        if self.mid_compactions >= MAX_MID_TURN_COMPACTIONS {
            return Ok(());
        }
        if budget.measure(&self.wire) <= budget.limit() {
            return Ok(());
        }
        self.mid_compactions += 1;
        let saved = match self.host.compact(&self.cancel).await {
            Ok(saved) if !saved.is_empty() => saved,
            Err(CompactionFailure::Cancelled) => return Err(Ending::Cancelled),
            // A failed compaction leaves the saved conversation unchanged; the
            // fold below still keeps the request inside the provider bounds.
            Ok(_) | Err(_) => return Ok(()),
        };
        self.stop_if_cancelled()?;
        let mut wire = self.wire[..self.system_len].to_vec();
        wire.extend(saved);
        if !crate::ai::media::preserves_deliveries(&self.wire, &wire) {
            return Ok(());
        }
        self.wire = wire;
        self.ask = wire::turn_ask(&self.wire);
        self.refresh_state_context().await;
        Ok(())
    }

    /// Keeps the request under the provider bounds by folding the oldest
    /// rows into one summary row: the row and byte bounds the request
    /// validator enforces, and the model's window measured as the larger of
    /// the estimate and what the provider reported for the last round.
    async fn fit_wire(&mut self) -> Result<Option<u64>, Ending> {
        let limits = wire::FoldLimits::round(self.budget);
        let measured = self
            .budget
            .map(|budget| (budget, budget.measure(&self.wire)));
        crate::ai::media::wire_bytes(&self.wire)
            .map_err(|error| Ending::Failed(AiError::from(error)))?;
        if limits.fits_shape(&self.wire)
            && measured.is_none_or(|(budget, used)| used <= budget.limit())
        {
            return Self::reply_space(measured);
        }
        let (rows, bytes) = wire::wire_budget(&self.wire);
        // A window no cut can reach still leaves the row and byte bounds to
        // meet, so the shape-only fold is the fallback.
        let fold = wire::fold_wire(&mut self.wire, &limits, self.ask)
            .or_else(|| wire::fold_wire(&mut self.wire, &wire::FoldLimits::round(None), self.ask));
        let ((after_rows, after_bytes), measured) = if let Some(fold) = &fold {
            self.ask = fold.ask;
            // A fold carries evidence in a summary after any pinned plan in
            // its prefix. Resolve on the plan's side of the cut again before
            // showing an observation or counting the outgoing request.
            self.refresh_state_context().await;
            self.stop_if_cancelled()?;
            (
                wire::wire_budget(&self.wire),
                self.budget
                    .map(|budget| (budget, budget.measure(&self.wire))),
            )
        } else {
            ((rows, bytes), measured)
        };
        let output_limit = Self::reply_space(measured)?;
        if after_rows > crate::ai::MAX_WIRE_MESSAGES || after_bytes > crate::ai::LIMIT {
            return Err(Ending::Failed(AiError::new(
                "config",
                format!(
                    "the request wire is {after_rows} messages and {after_bytes} bytes after attempting to fit the provider's limits"
                ),
            )));
        }
        if let Some(fold) = fold {
            self.host.emit(TurnEvent::WireFolded {
                before_rows: rows,
                before_bytes: bytes,
                after_rows,
                after_bytes,
                folded: fold.dropped,
                kept: fold.pairs,
            });
        }
        Ok(output_limit)
    }

    // A pinned request can exceed the soft compaction threshold. Limit the
    // provider's generation to the space left by the actual folded request.
    fn reply_space(measured: Option<(wire::TokenBudget, u64)>) -> Result<Option<u64>, Ending> {
        let Some((budget, used)) = measured else {
            return Ok(None);
        };
        if used >= budget.window {
            return Err(Ending::Failed(AiError::new(
                "context_overflow",
                format!(
                    "the request is about {used} tokens and the model's window is {}; folding leaves no room for a reply",
                    budget.window
                ),
            )));
        }
        Ok(Some(budget.window - used))
    }

    /// Calibrates the token budget from the input the provider reported for
    /// the wire it was just sent, so the next fold measures what it counts.
    fn observe_usage(&mut self, reply: &Value) {
        if let Some(budget) = self.budget.as_mut()
            && let Some(input) = reply["usage"]["input"].as_u64()
        {
            budget.calibrate(&self.wire, input);
        }
    }

    fn bind_batch(&mut self, live: &Document) {
        // A begin receipt proves ownership, not that the model has read the base.
        self.expected.transaction_id = live.transaction_id;
        self.known_base_epoch = (self.expected == *live).then_some(live.epoch).flatten();
    }

    /// Opens a transaction before applying an edit.
    async fn open_batch(&mut self) -> Result<(), Value> {
        if self.batch {
            return Ok(());
        }
        self.host
            .begin_batch(&self.spec.label)
            .await
            .map_err(|error| crate::ai::skill_hints::refusal(&error))?;
        self.batch = true;
        if self.expected.epoch.is_some() {
            let live = self.host.refresh().await;
            self.bind_batch(&live);
        }
        Ok(())
    }

    async fn run_call(
        &mut self,
        call: &Call,
        deliveries: &[Value],
        visible: usize,
    ) -> Result<Ran, Ending> {
        let name = call.name.as_str();
        let gate = gate::gate(name, self.spec.permission, &self.host.allowed());
        let transaction = TRANSACTION_TOOLS.contains(&name);
        let mut ran = Ran {
            result: Value::Null,
            changes: None,
            failed: false,
            declined: false,
            mutates: gate.modifies,
            deferred: false,
            review_conflict: false,
            states: Vec::new(),
        };
        let args = match call.args() {
            Ok(args) => args,
            Err(error) => {
                ran.result = json!({ "error": error });
                ran.failed = true;
                return Ok(ran);
            }
        };
        if name == projection::LOOKUP {
            match self
                .tools
                .lookup(Value::Object(args), self.spec.text_protocol)
            {
                Ok(result) => {
                    ran.result = result;
                    if let Some(budget) = &mut self.budget {
                        budget.fixed = self.tools.tokens();
                    }
                }
                Err(message) => {
                    ran.failed = true;
                    ran.result = json!({"error": message});
                }
            }
            return Ok(ran);
        }
        if let Some(local) = LocalTool::parse(name) {
            if name != READ_TOOLCALL
                && let Some(selection) = self.spec.toolsets.as_deref()
                && !crate::ai::toolsets::offers(name, selection)
            {
                ran.result =
                    crate::ai::skill_hints::refusal(&crate::ai::toolsets::refusal(name, selection));
                ran.failed = true;
                return Ok(ran);
            }
            return match local {
                LocalTool::AskUser => self.ask_user_call(call, &args, ran).await,
                LocalTool::ReadToolcall => Ok(self.read_toolcall(&args, ran).await),
                LocalTool::PlanUpdate => Ok(self.plan_update(&args, visible, ran).await),
                LocalTool::EditSubtree => self.edit_subtree(call, &args, gate.need).await.map(
                    |(result, changes, failed, declined)| Ran {
                        result,
                        changes,
                        failed,
                        declined,
                        ..ran
                    },
                ),
            };
        }
        if gate.need == Need::Approval && name != "edit_subtree" {
            let request = ApprovalRequest {
                call_id: call.id.clone(),
                tool: name.to_owned(),
                path: call_path(name, &args),
                args: args.clone(),
                before: None,
                after: None,
            };
            match self.ask(request).await? {
                None => {
                    return Ok(Ran {
                        result: gate::unapproved(name, &args),
                        declined: true,
                        ..ran
                    });
                }
                Some(decision) if decision.expired => {
                    return Ok(Ran {
                        result: gate::expired(name, &args),
                        declined: true,
                        ..ran
                    });
                }
                Some(decision) if !decision.approved => {
                    return Ok(Ran {
                        result: gate::declined(name, &args, decision.target.as_deref()),
                        declined: true,
                        ..ran
                    });
                }
                Some(_) => {}
            }
        }
        // A score turn keeps its existing transaction lifetime.
        if transaction && self.batch && !self.independent && name != "transaction_rollback" {
            ran.deferred = true;
            ran.result = if name == "transaction_commit" {
                json!({ "committed": false, "note": "this turn commits as one transaction when it ends" })
            } else {
                json!({ "active": true, "label": self.spec.label, "note": "this turn is already one transaction" })
            };
            return Ok(ran);
        }
        if self.independent && matches!(name, "transaction_begin" | "transaction_commit") {
            return self.explicit_transaction(call, args, ran).await;
        }
        if name == "trial_adopt" && self.explicit_batch {
            return Ok(Ran {
                result: json!({"ok":false,"code":"trial.busy","error":"Close the explicit batch before adopting a trial."}),
                failed: true,
                ..ran
            });
        }
        if gate.modifies
            && !transaction
            && let Err(refusal) = self.open_batch().await
        {
            return Ok(Ran {
                result: refusal,
                failed: true,
                ..ran
            });
        }
        if matches!(
            name,
            "audition_range" | "audition_clip_source" | "audio_compare" | "trial_compare"
        ) {
            self.spec.audio = self.host.listening_shape(self.spec.audio);
        }
        if name == "audio_compare"
            && let Some(blind) = args.get("blind")
            && blind["op"] == "judge"
            && let Some(id) = blind["pair_id"].as_str()
            && self
                .wire
                .iter()
                .filter(|message| wire::live_blind_pair(message) == Some(id))
                .count()
                != 2
        {
            ran.failed = true;
            ran.result = json!({"ok": false, "code": "blind_listening.playback_required",
                "error": "Listen to both anonymous excerpts in a completed round before judging. Replay the pair if it is still active."});
            return Ok(ran);
        }
        let (shaped, answered) = shape_audio(name, &args, self.spec.audio);
        if let Some(result) = answered {
            ran.failed = result["ok"] == false;
            ran.result = result;
            return Ok(ran);
        }
        if let Some(shape) = self.spec.audio
            && let Some((clips, encoded, seconds, shape)) =
                proposed_listening_size(name, &shaped, shape)
            && let Some(refusal) =
                self.admit_listening_size(deliveries, clips, encoded, seconds, shape)
        {
            ran.failed = true;
            ran.result = refusal;
            return Ok(ran);
        }
        self.mark_started(call).await?;
        let mut written = None;
        match self
            .host
            .call(name, &Value::Object(shaped), &self.cancel)
            .await
        {
            Ok(Dispatched {
                mut value,
                changes,
                written: publication,
                ..
            }) => {
                let paired = name == "audio_compare" && args.get("listen") == Some(&json!(true));
                if paired && self.spec.audio.is_none() {
                    value["listening"] = json!({ "status": "unsupported" });
                }
                if name == "audio_compare"
                    && value["blind"]["status"] == "awaiting_judgment"
                    && let Some(shape) = self.spec.audio
                    && (value["blind"]["delivered_format"]["channels"].as_u64()
                        > Some(u64::from(shape.channels))
                        || value["blind"]["delivered_format"]["sample_rate"].as_u64()
                            > Some(u64::from(shape.sample_rate)))
                {
                    value = json!({"ok": false, "code": "blind_listening.unsupported_format",
                        "error": "Prepare a new pair for the current model's audio input format."});
                }
                ran.failed = value.get("ok").and_then(Value::as_bool) == Some(false);
                ran.result = value;
                ran.changes = changes;
                written = publication;
            }
            Err(refusal) => {
                ran.result = refusal;
                ran.failed = true;
            }
        }
        if gate.need == Need::Review
            && !ran.failed
            && let Some(written) = written
            && let Some(refusal) = self.check_written(written).await
        {
            ran.result = refusal.payload;
            ran.failed = true;
            ran.review_conflict = refusal.intervening_change;
        }
        Ok(ran)
    }

    async fn ask_user_call(
        &mut self,
        call: &Call,
        args: &Map<String, Value>,
        mut ran: Ran,
    ) -> Result<Ran, Ending> {
        use crate::tool_registry::arguments::ToolArguments;
        let request =
            crate::agent_tools::question::AskUserArgs::decode(&Value::Object(args.clone()))
                .map_err(|error| error.to_string());
        let prompt = match request.and_then(|request| request.into_prompt()) {
            Ok(prompt) => prompt,
            Err(error) => {
                ran.result = json!({ "error": error });
                ran.failed = true;
                return Ok(ran);
            }
        };
        self.mark_started(call).await?;
        let options = prompt.options;
        let question = UserQuestion {
            call_id: call.id.clone(),
            question: prompt.question,
            options: options.clone(),
            free_text: prompt.free_text,
            max_chars: MAX_ANSWER_CHARS,
        };
        match self.ask_user(question).await? {
            None => ran.result = crate::agent_tools::question::unanswered("no_user"),
            Some(reply) if reply.expired => {
                ran.result = crate::agent_tools::question::unanswered("expired");
            }
            Some(reply) if reply.busy => {
                ran.result = crate::agent_tools::question::unanswered("busy");
            }
            Some(reply) => {
                let mut result = json!({ "answered": true });
                if let Some(option) = reply.option.and_then(|index| options.get(index)) {
                    result["option"] = json!(option);
                }
                if let Some(text) = reply.text.filter(|text| !text.trim().is_empty()) {
                    result["text"] = json!(text);
                }
                ran.result = result;
            }
        }
        Ok(ran)
    }

    async fn read_toolcall(&self, args: &Map<String, Value>, mut ran: Ran) -> Ran {
        let stored = args
            .get("id")
            .and_then(Value::as_str)
            .and_then(results::CallSelector::parse)
            .and_then(|selector| self.saved_result(selector));
        let Some(SavedToolResult { call_id, sha }) = stored else {
            ran.failed = true;
            ran.result = results::unavailable();
            return ran;
        };
        let scope = &self.spec.scope;
        let mut text = results::with_results(|store| store.full(scope, sha));
        if text.is_none()
            && let Some(body) = self.host.stored_result(&call_id, sha).await
        {
            let body: Arc<str> = body.into();
            results::with_results(|store| store.remember(scope, sha, body.clone()));
            text = Some(body);
        }
        let page = results::page(
            text.as_deref(),
            &call_id,
            args.get("offset").and_then(Value::as_f64),
            args.get("limit").and_then(Value::as_f64),
        );
        ran.failed = page.is_err();
        ran.result = page.unwrap_or_else(|refusal| refusal);
        ran
    }

    async fn plan_update(&self, args: &Map<String, Value>, visible: usize, mut ran: Ran) -> Ran {
        use crate::tool_registry::arguments::ToolArguments;
        use std::collections::HashSet;

        let selection = self.spec.toolsets.as_deref();
        let states = async {
            let mut states = crate::ai::plan_update::PlanUpdateArgs::decode(&Value::Object(args.clone()))
                .map_err(|error| error.to_string())?
                .into_states()?;
            plan_evidence::validate(&mut states, &self.wire[..visible], selection)?;
            let mut checked = HashSet::new();
            for reference in states
                .iter()
                .filter_map(|state| match state {
                    SessionState::PlanSet { items } => Some(items.as_slice()),
                    _ => None,
                })
                .flat_map(plan_evidence::references)
            {
                if let PlanReference::NativeAudio { reference } = reference
                    && checked.insert(reference)
                    && !self.host.plan_audio_tool(reference).await.is_some_and(|tool| {
                        plan_evidence::allows_audio_origin(tool, selection)
                    })
                {
                    return Err("Plan audio evidence requires an authorized native reference in this conversation.".into());
                }
            }
            Ok::<_, String>(states)
        }
        .await;
        match states {
            Ok(states) => {
                ran.states = states;
                ran.result = json!({ "status": "ok" });
            }
            Err(error) => {
                ran.result = json!({ "error": error });
                ran.failed = true;
            }
        }
        ran
    }

    async fn ask(&self, request: ApprovalRequest) -> Result<Option<Decision>, Ending> {
        tokio::select! {
            biased;
            () = self.cancel.cancelled() => Err(Ending::Cancelled),
            decision = self.host.ask(request) => Ok(decision),
        }
    }

    async fn ask_user(&self, request: UserQuestion) -> Result<Option<Reply>, Ending> {
        tokio::select! {
            biased;
            () = self.cancel.cancelled() => Err(Ending::Cancelled),
            reply = self.host.ask_user(request) => Ok(reply),
        }
    }

    /// The budget rows this round owes the model: one when the rounds run
    /// low, and one when the measured context share first reaches 60% or 75%.
    /// The two facts share a row when they happen in the same round.
    fn budget_notices(&mut self, remaining: usize) -> Vec<Value> {
        let rounds = (remaining > 0 && remaining <= ROUNDS_LEFT_NOTICE).then_some(remaining as u32);
        let share = self.budget.map(|budget| {
            let measured = budget.measure(&self.wire);
            let percent = (measured as f64 / budget.window as f64 * 100.0).ceil();
            percent.clamp(0.0, 100.0) as u8
        });
        let mut crossed = None;
        if let Some(share) = share {
            for (index, threshold) in [60u8, 75].into_iter().enumerate() {
                if !self.context_warned[index] && share >= threshold {
                    self.context_warned[index] = true;
                    crossed = Some(share);
                }
            }
        }
        if rounds.is_none() && crossed.is_none() {
            return Vec::new();
        }
        vec![wire::budget_notice(rounds, crossed)]
    }

    async fn mark_started(&self, call: &Call) -> Result<(), Ending> {
        self.host
            .started(&call.id)
            .await
            .map_err(|error| Ending::Failed(AiError::new("session_save", error)))
    }

    /// A whole-subtree replacement: validated first, so one that cannot apply
    /// never reaches a person, then asked, previewed or applied by the mode.
    /// With nobody to ask, a validated replacement applies in the turn.
    async fn edit_subtree(
        &mut self,
        call: &Call,
        args: &Map<String, Value>,
        need: Need,
    ) -> Result<(Value, Option<oc_dsl::change::ChangeSet>, bool, bool), Ending> {
        let (Some(path), Some(dsl)) = (
            args.get("path").and_then(Value::as_str),
            args.get("new_dsl").and_then(Value::as_str),
        ) else {
            return Ok((
                json!({ "error": "Invalid tool arguments" }),
                None,
                true,
                false,
            ));
        };
        if self.host.refresh().await != self.expected {
            return Ok((
                json!({ "error": "Project changed during request; retry on the current project." }),
                None,
                true,
                false,
            ));
        }
        let prepared = match self.host.prepare_edit(path, dsl, &self.expected).await {
            Ok(prepared) => prepared,
            Err(errors) => {
                return Ok((
                    json!({ "valid": false, "errors": errors, "tool_failed":true }),
                    None,
                    true,
                    false,
                ));
            }
        };
        match need {
            Need::Approval => {
                let request = ApprovalRequest {
                    call_id: call.id.clone(),
                    tool: call.name.clone(),
                    args: args.clone(),
                    path: Some(path.to_owned()),
                    before: Some(self.host.subtree(&prepared)),
                    after: Some(dsl.to_owned()),
                };
                if let Some(decision) = self.ask(request).await?
                    && !decision.approved
                {
                    if decision.expired {
                        return Ok((gate::expired(&call.name, args), None, false, true));
                    }
                    let target = decision.target.as_deref().unwrap_or(path);
                    return Ok((
                        gate::declined(&call.name, args, Some(target)),
                        None,
                        false,
                        true,
                    ));
                }
            }
            Need::Review => self.host.emit(TurnEvent::Preview {
                call_id: call.id.clone(),
                tool: call.name.clone(),
                path: Some(path.to_owned()),
                before: self.host.subtree(&prepared),
                after: dsl.to_owned(),
            }),
            Need::None => {}
        }
        self.stop_if_cancelled()?;
        if let Err(refusal) = self.open_batch().await {
            return Ok((refusal, None, true, false));
        }
        self.mark_started(call).await?;
        match self.host.apply_edit(prepared, &self.expected).await {
            Ok(Edited {
                document,
                changes,
                warnings,
                playback_gap,
                ..
            }) => {
                self.expected = document.clone();
                let mut result = json!({
                    "status": "applied", "applied": true, "path": path,
                    "revision": document.revision, "track_count": document.track_count,
                    "content_epoch":document.epoch,"provisional":document.transaction_id.is_some(),
                });
                warnings.attach(&mut result);
                if let Some(gap) = playback_gap {
                    result["playback_gap"] = json!(gap);
                }
                Ok((result, changes, false, false))
            }
            Err(error) => Ok((json!({ "error": error }), None, true, false)),
        }
    }

    /// Validates the document a reviewed call wrote, and takes the call back
    /// as one undo step when it introduced errors. A provisional write can
    /// advance the content epoch while retaining the same public revision.
    async fn check_written(&mut self, written: ReviewedWrite) -> Option<ReviewRefusal> {
        let document = &written.document;
        // Clip writes carry the displaced source from a source-changing commit.
        // A score can add undo state whose canonical text is unchanged.
        if document.track_count == 0 || (document.epoch.is_none() && document.dsl == written.before)
        {
            return None;
        }
        let errors = self
            .host
            .introduced_errors(&written.before, document)
            .await
            .ok()?;
        if errors.is_empty() {
            return None;
        }
        self.expected = match self.host.undo(written).await {
            Ok(document) => document,
            Err(error) => {
                return Some(ReviewRefusal {
                    payload: json!({
                        "errors": errors,
                        "error": format!("the edit did not validate and could not be undone: {error}"),
                    }),
                    intervening_change: true,
                });
            }
        };
        Some(ReviewRefusal {
            payload: json!({
                "undone": true,
                "error": format!("the edit did not validate and was undone: {}", errors.join("; ")),
                "errors": errors,
            }),
            intervening_change: false,
        })
    }

    /// The original provider ID and hash of the selected answer in this view.
    fn saved_result(&self, selector: results::CallSelector<'_>) -> Option<SavedToolResult<'_>> {
        use crate::ai::sessions::turns::{answered_call, calls_of};
        // Resolve the latest answer first. A small result with the same id
        // shadows older pages, including pages still in the session cache.
        let (at, call_id) = self
            .wire
            .iter()
            .enumerate()
            .rev()
            .find_map(|(index, row)| {
                let call_id = answered_call(row)?;
                selector.matches(&call_id).then_some((index, call_id))
            })?;
        let sha = self.wire[at][RESULT_SHA].as_str()?;
        let origin = self.wire[..at]
            .iter()
            .rev()
            .find(|row| row["role"] == "assistant")?;
        let (_, name) = calls_of(origin)
            .into_iter()
            .find(|(call, _)| call == &call_id)?;
        if let Some(selection) = self.spec.toolsets.as_deref()
            && !crate::ai::toolsets::offers(&name, selection)
        {
            return None;
        }
        Some(SavedToolResult { call_id, sha })
    }

    async fn finish_call(
        &mut self,
        call: &Call,
        native: bool,
        ran: Ran,
        deliveries: &mut Vec<Value>,
        observation: &mut Option<(Value, Document)>,
    ) -> Result<(), Ending> {
        let name = call.name.as_str();
        let Ran {
            mut result,
            mut changes,
            mut failed,
            declined,
            mutates,
            deferred,
            review_conflict,
            states,
        } = ran;
        let transaction = TRANSACTION_TOOLS.contains(&name);
        let mut observed = None;
        if !failed
            && !declined
            && let Some(revision) = result["revision"].as_u64()
        {
            let live = self.host.refresh().await;
            if revision == live.revision
                && (live.epoch.is_none() || result["content_epoch"].as_u64() == live.epoch)
            {
                if name == "transaction_begin" {
                    self.bind_batch(&live);
                } else if transaction && live.epoch.is_some() {
                    // Rolling back closes the batch even when the model never
                    // saw its starting document. Only a known base is safe.
                    if name == "transaction_rollback" && live.epoch == self.known_base_epoch {
                        *observation = None;
                        self.expected = live;
                    } else {
                        self.expected.transaction_id = None;
                    }
                } else if mutates || transaction {
                    *observation = None;
                    self.expected = live;
                } else if matches!(
                    name,
                    "project_get" | "project_dsl" | "project_extract" | "project_context" | "query"
                ) && live != self.expected
                {
                    observed = Some(live);
                }
            }
        }
        if states.is_empty() {
            self.done += 1;
        }
        let edited = mutates && !failed && !transaction && !declined;
        if edited {
            self.edits += 1;
        }
        let mut rolled_back = false;
        if transaction && !failed && !declined && !deferred {
            self.batch = name == "transaction_begin";
            self.explicit_batch = self.batch;
            if !self.batch {
                self.known_base_epoch = None;
                rolled_back = name == "transaction_rollback";
                if rolled_back {
                    self.edits = self.committed_edits;
                }
            }
        }
        if self.independent && self.batch && !self.explicit_batch && !transaction {
            // A review can lose ownership of the newest write. Keep the
            // intervening state when taking back the reviewed call was refused.
            if !review_conflict && (failed || self.cancel.is_cancelled()) {
                let receipt = self.abort_open_batch().await;
                changes = None;
                if !failed {
                    result = json!({ "error": "The edit was cancelled before commit.", "rolled_back": receipt.is_some() });
                    failed = true;
                }
            } else {
                let report = self.commit_open_batch().await;
                transactions::attach_commit(&mut result, &report);
                if self
                    .commit_error
                    .as_ref()
                    .is_some_and(|error| error.failure == CommitFailure::Commit)
                {
                    changes = None;
                    failed = true;
                }
            }
        }
        let source = name == "audition_clip_source";
        let mut delivery = wire::delivered_audio(&result, source);
        let mut comparison =
            if matches!(name, "audio_compare" | "trial_compare") && self.spec.audio.is_some() {
                wire::delivered_comparison(&result)
            } else {
                Vec::new()
            };
        if let Some(shape) = self.spec.audio {
            let proposed = delivery.iter().chain(comparison.iter());
            if let Some(refusal) = self.admit_listening(deliveries, proposed, shape) {
                if let Some(path) = result["source_render"].as_str() {
                    crate::commands::audition_scratch::finish_handoff(std::path::Path::new(path));
                }
                result = refusal;
                failed = true;
                delivery = None;
                comparison.clear();
            }
        }
        if name == "audition_range"
            && let Some(audio) = &mut delivery
        {
            let archived = self
                .host
                .archive_audition(&mut result, audio, self.spec.audio.is_some(), &self.cancel)
                .await;
            if let Err(error) = archived {
                result = crate::ai::skill_hints::refusal(&error);
                failed = true;
                delivery = None;
            } else {
                let scratch_output = result["source_render"]
                    .as_str()
                    .is_some_and(|source| result["path"].as_str() == Some(source));
                if let Some(object) = result.as_object_mut() {
                    if scratch_output {
                        object.remove("path");
                    }
                    object.remove("source_render");
                    object.remove("source_render_sha256");
                    object.remove("source_render_format");
                }
            }
        }
        let shaped = if (mutates || name == "project_get") && !failed && !declined {
            wire::without_project_ast(&wire::without_inline_audio(&result))
        } else {
            wire::without_inline_audio(&result)
        };
        let mut full = None;
        let content = if name == READ_TOOLCALL {
            shaped.to_string()
        } else {
            let shaped = if name == "devices_catalog" && !failed {
                wire::catalog_columns(&shaped)
            } else {
                shaped
            };
            // Providers can hide their native tool-call envelope from the
            // model. The result body supplies the same bounded label on both
            // protocols without exposing opaque provider state.
            let (content, keep) = wire::bounded_with_evidence(
                &shaped,
                failed,
                &call.id,
                plan_evidence::receipt_tool(name),
            );
            if keep {
                full = Some(shaped.to_string());
            }
            content
        };
        let mut message = result_message(call, native, &content);
        if let Some(changes) = changes {
            message["changes"] = json!(changes);
        }
        if let Some(text) = &full {
            // The append saves this text beside the conversation and keeps
            // only its hash on the row, so a restart still reads it.
            message[FULL_RESULT] = json!(text);
        }
        let mut rows = vec![message];
        if !failed {
            // The journal can recover either the entire update or none of it.
            rows.extend(states.iter().map(state_row));
        }
        self.push(rows).await?;
        if !states.is_empty() {
            self.done += 1;
        }
        if let Some(text) = full
            && let Some(sha) = self.wire.last().and_then(|row| row[RESULT_SHA].as_str())
        {
            let text = text.into();
            results::with_results(|store| store.remember(&self.spec.scope, sha, text));
        }
        if let (Some(row), Some(document)) = (self.wire.last(), observed) {
            *observation = Some((row.clone(), document));
        }
        if rolled_back {
            deliveries.push(host_notice(
                "The host rolled back the current batch. Earlier committed edits remain in the project. Read the current project before editing again.",
            ));
        }
        match (delivery, self.spec.audio) {
            (Some(_), None) if source => deliveries.push(host_notice(
                "This model cannot listen to audio. Use audio_clip_transients to measure source attacks.",
            )),
            (Some(_), None) => {
                let notice = if let Some(reference) = result["native_reference"].as_str() {
                    let mut notice = host_notice("This model cannot listen to audio. Pass the audition's native_reference as path to audio_analyze for measurements.");
                    notice["native_reference"] = json!(reference);
                    notice
                } else {
                    host_notice("This model cannot listen to audio. The native audition is unavailable in this conversation.")
                };
                deliveries.push(notice);
            },
            (Some(audio), Some(_)) => deliveries.push(audio),
            (None, _) => {}
        }
        if matches!(name, "audio_compare" | "trial_compare") && self.spec.audio.is_some() {
            if comparison
                .iter()
                .any(|message| wire::live_blind_pair(message).is_some())
                || result["blind"]["status"] == "revealed"
            {
                for message in &mut self.wire {
                    if wire::live_blind_pair(message).is_some()
                        && let Some(row) = message.as_object_mut()
                    {
                        row.remove("input_audio");
                    }
                }
                deliveries.retain(|message| wire::live_blind_pair(message).is_none());
            }
            deliveries.extend(comparison);
        }
        Ok(())
    }

    /// Admit the whole delivery against what the next request must retain.
    fn admit_listening<'b>(
        &self,
        pending: &[Value],
        proposed: impl Iterator<Item = &'b Value>,
        shape: AudioShape,
    ) -> Option<Value> {
        let mut clips = 0;
        let mut encoded = 0usize;
        let mut seconds = 0.0_f64;
        for row in proposed {
            clips += 1;
            encoded =
                encoded.saturating_add(row["input_audio"]["data"].as_str().map_or(0, str::len));
            seconds = seconds.max(wire::TokenBudget::delivered_seconds(row).unwrap_or_default());
        }
        self.admit_listening_size(pending, clips, encoded, seconds, shape)
    }

    fn admit_listening_size(
        &self,
        pending: &[Value],
        clips: usize,
        encoded: usize,
        seconds: f64,
        shape: AudioShape,
    ) -> Option<Value> {
        if clips == 0 {
            return None;
        }
        let max = crate::ai::media::MAX_REQUEST_INLINE_BYTES;
        let wire_bytes = crate::ai::media::wire_bytes(&self.wire);
        let pending_bytes = crate::ai::media::wire_bytes(pending);
        let used = match wire_bytes
            .and_then(|wire| pending_bytes.map(|pending| wire.saturating_add(pending)))
        {
            Ok(used) => used,
            Err(error) => {
                return Some(
                    json!({"ok": false, "code": "listening.request_budget", "error": error.message}),
                );
            }
        };
        if used.saturating_add(encoded) > max {
            return Some(listening_budget_refusal(used, encoded, clips, shape));
        }
        let mut budget = self.budget?;
        budget.audio_rate = self.host.audio_token_rate();
        let room = budget.listening_room(&self.wire, pending, clips);
        (seconds > room).then(|| json!({
            "ok": false, "code":"listening.request_budget", "limit":"context_window",
            "context_window":budget.window, "max_seconds_per_excerpt":room,
            "error":format!("The retained audio and tools leave at most {:.3} seconds per excerpt in the {}-token window. Shorten the request or continue without more audio.", (room * 1000.0).floor() / 1000.0, budget.window)
        }))
    }

    /// Answer the round's unstarted calls and settle its open transaction.
    async fn close(mut self, ending: Ending) -> TurnOutcome {
        let mut save_error = None;
        let mut not_run = 0;
        match self.host.close_round().await {
            Ok(closed) => {
                // A dispatched call whose result was lost is closed too, but
                // it may have run, so only the calls never started count.
                not_run = closed
                    .iter()
                    .filter(|closed| closed.state == crate::ai::sessions::turns::Unanswered::NotRun)
                    .count();
                for message in closed.into_iter().map(|closed| closed.message) {
                    self.host.emit(TurnEvent::Message {
                        message: message.clone(),
                    });
                    self.wire.push(message);
                }
            }
            Err(error) => save_error = Some(error),
        }
        if self.batch && self.commit_error.is_none() {
            if self.independent && (!self.explicit_batch || matches!(&ending, Ending::Cancelled)) {
                self.abort_open_batch().await;
            } else {
                self.commit_open_batch().await;
            }
        }
        let commit_error = self
            .commit_error
            .as_ref()
            .map(|error| error.message.clone());
        let mut stop = TurnStop {
            cancelled: false,
            done: self.done,
            planned: self.planned,
            not_run,
            edits: self.edits,
            committed: self.committed_edits > 0,
            commit_error: commit_error.clone(),
            commit_failure: self.commit_error.as_ref().map(|error| error.failure),
            in_flight: self.in_flight.take(),
            ..TurnStop::default()
        };
        let mut outcome = match ending {
            Ending::Answer(text) if commit_error.is_none() => TurnOutcome {
                text,
                ..TurnOutcome::default()
            },
            Ending::Answer(_) | Ending::CommitFailed => TurnOutcome {
                text: stop_text(&stop),
                failed: true,
                stop: Some(stop),
                error: None,
                ..TurnOutcome::default()
            },
            Ending::Empty => TurnOutcome {
                text: "Provider returned no text.".into(),
                failed: true,
                stop: (self.edits > 0 || commit_error.is_some()).then_some(stop),
                error: None,
                ..TurnOutcome::default()
            },
            Ending::Cancelled => {
                stop.cancelled = true;
                TurnOutcome {
                    text: stop_text(&stop),
                    failed: true,
                    stop: Some(stop),
                    error: None,
                    ..TurnOutcome::default()
                }
            }
            Ending::Cap => TurnOutcome {
                text: format!(
                    "stopped after {MAX_TOOL_ROUNDS} tool rounds; the work is unfinished; the last action was {}; {}",
                    self.last_action,
                    stop_text(&stop)
                ),
                failed: true,
                stop: Some(stop),
                error: None,
                ..TurnOutcome::default()
            },
            Ending::Repeated(text) => {
                stop.failure_kept = stop.committed;
                TurnOutcome {
                    text: format!("{text}; {}", stop_text(&stop)),
                    failed: true,
                    stop: Some(stop),
                    error: None,
                    ..TurnOutcome::default()
                }
            }
            Ending::Failed(error) => {
                stop.timed_out = error.kind == "timeout" && stop.committed;
                stop.failure_kept = stop.committed && !stop.timed_out;
                let edited = self.edits > 0 || stop.commit_error.is_some() || stop.not_run > 0;
                TurnOutcome {
                    text: if edited {
                        format!("{}; {}", error.message, stop_text(&stop))
                    } else {
                        error.message.clone()
                    },
                    failed: true,
                    stop: edited.then_some(stop),
                    error: Some(error),
                    ..TurnOutcome::default()
                }
            }
        };
        outcome.changes = self.committed_changes;
        outcome.journal_entries = self.journal_entries;
        if let Some(error) = save_error {
            outcome.failed = true;
            outcome.text = format!(
                "{}; the conversation could not close its last round: {error}",
                outcome.text
            );
            outcome
                .error
                .get_or_insert(AiError::new("session_save", error));
        }
        outcome
    }
}

/// A per-turn tag for text-protocol call ids; unique across a conversation's
/// turns, which is all pairing needs.
fn turn_nonce() -> String {
    static COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_nanos());
    let count = COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    format!("{nanos:x}{count:x}")
}

/// The English line a headless caller reads; a view localizes the facts.
pub fn stop_text(stop: &TurnStop) -> String {
    if let Some(error) = &stop.commit_error {
        return match stop.commit_failure {
            Some(CommitFailure::Save) => format!(
                "{} applied edits are committed, but the project file was not written: {error}",
                stop.edits
            ),
            _ if stop.committed => format!(
                "earlier committed edits were kept, and the open transaction could not be closed: {error}"
            ),
            _ => format!("the turn stopped and its edits could not be committed: {error}"),
        };
    }
    let verb = if stop.cancelled {
        "cancelled"
    } else {
        "stopped"
    };
    if stop.planned == 0 {
        return format!("{verb} before any tool call ran; the project is unchanged");
    }
    let calls = format!("{} of {} requested calls", stop.done, stop.planned);
    if stop.edits == 0 {
        return format!(
            "{verb} after {calls}; no edit had been applied, so the project is unchanged"
        );
    }
    format!(
        "{verb} after {calls}; {} applied edits were kept",
        stop.edits
    )
}

/// The assistant message as saved: content, calls and the provider state a
/// signed round needs replayed.
fn assistant_message(reply: &Value, calls: Option<&Vec<Call>>, text_call: Option<&Call>) -> Value {
    let mut message = json!({
        "role": "assistant",
        "message_meta": message_meta(MessageKind::Assistant),
        "content": reply.get("content").cloned().unwrap_or(Value::Null),
    });
    if let Some(call) = text_call {
        message["message_meta"]["text_call"] = json!({ "id": call.id, "tool": call.name });
    }
    if let Some(calls) = calls {
        message["tool_calls"] = json!(
            calls
                .iter()
                .map(|call| json!({
                    "id": call.id, "type": "function",
                    "function": { "name": call.name, "arguments": call.arguments },
                }))
                .collect::<Vec<_>>()
        );
    }
    for key in [
        "provider_state",
        "thinking",
        "reasoning_content",
        "reasoning",
        "usage",
    ] {
        if let Some(value) = reply.get(key).filter(|value| !value.is_null()) {
            message[key] = value.clone();
        }
    }
    message
}

fn result_message(call: &Call, native: bool, content: &str) -> Value {
    if native {
        json!({
            "role": "tool",
            "message_meta": message_meta(MessageKind::Tool),
            "tool_call_id": call.id,
            "content": content,
        })
    } else {
        let mut meta = message_meta(MessageKind::ApplicationResult);
        meta["text_call"] = json!({ "id": call.id, "tool": call.name });
        json!({
            "role": "user",
            "message_meta": meta,
            "content": format!("{APPLICATION_RESULT_PREFIX}{content}"),
        })
    }
}

fn host_notice(text: &str) -> Value {
    json!({ "role": "user", "message_meta": message_meta(MessageKind::HostNotice), "content": text })
}

/// A view never needs the clip bytes; the transcript says a clip was heard.
fn without_inline_bytes(message: &Value) -> Value {
    let mut message = message.clone();
    if let Some(audio) = message
        .get_mut("input_audio")
        .and_then(Value::as_object_mut)
    {
        audio.remove("data");
    }
    message
}

/// A conservative size from an explicit PCM listening span. Selectors and
/// archived replays are checked using their produced bytes instead.
fn proposed_listening_size(
    name: &str,
    args: &Map<String, Value>,
    shape: AudioShape,
) -> Option<(usize, usize, f64, AudioShape)> {
    let (clips, seconds, format) = match name {
        "audition_range" if args.get("selector").is_none_or(Value::is_null) => (
            1,
            args.get("end")?.as_f64()? - args.get("start")?.as_f64()?,
            args,
        ),
        "audio_compare" if args.get("listen") == Some(&json!(true)) => {
            (2, args.get("duration")?.as_f64()?, args)
        }
        "audio_compare" => {
            let blind = args.get("blind")?.as_object()?;
            if blind.get("op")?.as_str()? != "prepare" {
                return None;
            }
            (2, blind.get("duration")?.as_f64()?, blind)
        }
        _ => return None,
    };
    let sample_rate = u32::try_from(format.get("clip_sample_rate")?.as_u64()?).ok()?;
    let channels = match format
        .get("channel")?
        .as_str()?
        .to_ascii_lowercase()
        .as_str()
    {
        "stereo" | "both" => 2,
        "mono" | "left" | "right" => 1,
        _ => return None,
    };
    if !(8000..=shape.sample_rate).contains(&sample_rate)
        || !seconds.is_finite()
        || seconds <= 0.0
        || (clips == 2 && !(0.4..=crate::commands::render::PAIR_MAX_SECONDS).contains(&seconds))
    {
        return None;
    }
    let encoded =
        crate::commands::render::audition_encoded_bytes(seconds, sample_rate, u16::from(channels));
    Some((
        clips,
        encoded * clips,
        seconds.min(crate::commands::render::AUDITION_MAX_SECONDS),
        AudioShape {
            sample_rate,
            channels,
        },
    ))
}

fn listening_budget_refusal(used: usize, encoded: usize, clips: usize, shape: AudioShape) -> Value {
    let max = crate::ai::media::MAX_REQUEST_INLINE_BYTES;
    let available = max.saturating_sub(used);
    let frames = crate::commands::render::audition_frame_cap(
        available / clips,
        shape.sample_rate,
        u16::from(shape.channels),
    );
    let seconds = frames as f64 / f64::from(shape.sample_rate.max(1));
    let error = if seconds >= 0.001 {
        format!(
            "The requested audio needs {encoded} encoded bytes; {available} of {max} remain. Request at most {:.3} seconds per excerpt at {} Hz and {} channels.",
            (seconds * 1000.0).floor() / 1000.0,
            shape.sample_rate,
            shape.channels
        )
    } else {
        format!(
            "The requested audio needs {encoded} encoded bytes; {available} of {max} remain. Continue without a new audition or explicitly reduce the conversation's listening context."
        )
    };
    json!({"ok": false, "code": "listening.request_budget", "error": error,
        "used_bytes": used, "requested_bytes": encoded, "max_bytes": max,
        "max_seconds_per_excerpt": seconds})
}

/// Shapes a listening call for the model's audio input. Returns the shaped
/// arguments, or the answer when the call needs no dispatch at all.
fn shape_audio(
    name: &str,
    args: &Map<String, Value>,
    audio: Option<AudioShape>,
) -> (Map<String, Value>, Option<Value>) {
    let paired = name == "audio_compare" && args.get("listen") == Some(&json!(true));
    let mut shaped = args.clone();
    if name == "audio_compare"
        && let Some(blind) = shaped.get_mut("blind").and_then(Value::as_object_mut)
        && matches!(
            blind.get("op").and_then(Value::as_str),
            Some("prepare" | "replay")
        )
    {
        let Some(shape) = audio else {
            return (
                shaped,
                Some(json!({"ok": false, "code": "blind_listening.unsupported",
                "error": "This model does not accept audio for blind listening."})),
            );
        };
        if blind["op"] == "prepare" {
            shape_listening_format(blind, shape, false);
        }
        return (shaped, None);
    }
    match audio {
        None if paired && args.get("listening_only") == Some(&json!(true)) => {
            return (
                shaped,
                Some(json!({ "listening_only": true, "listening": { "status": "unsupported" } })),
            );
        }
        None if paired => {
            shaped.insert("listen".into(), json!(false));
        }
        Some(shape)
            if paired
                || matches!(
                    name,
                    "audition_range" | "audition_clip_source" | "trial_compare"
                ) =>
        {
            shape_listening_format(&mut shaped, shape, paired);
        }
        _ => {}
    }
    (shaped, None)
}

fn shape_listening_format(
    args: &mut Map<String, Value>,
    shape: AudioShape,
    use_profile_rate: bool,
) {
    let default = if shape.channels == 2 {
        "stereo"
    } else {
        "mono"
    };
    let requested = args
        .get("channel")
        .and_then(Value::as_str)
        .unwrap_or(default)
        .trim()
        .to_lowercase();
    let fold = shape.channels == 1 && matches!(requested.as_str(), "stereo" | "both");
    let channel = args.entry("channel").or_insert_with(|| json!(default));
    if fold {
        *channel = json!("mono");
    }
    let rate = args
        .entry("clip_sample_rate")
        .or_insert_with(|| json!(shape.sample_rate));
    if use_profile_rate
        || rate
            .as_u64()
            .is_some_and(|rate| rate > u64::from(shape.sample_rate))
    {
        *rate = json!(shape.sample_rate);
    }
}

#[cfg(test)]
mod tests;
