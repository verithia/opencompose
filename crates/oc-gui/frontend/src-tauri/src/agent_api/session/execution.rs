//! The service slot stays owned through rollback, history sync, publication,
//! activity recording and the durable final receipt, even after a disconnect.
use super::{
    Action, AppState, AppStateInner, Binding, Client, DispatchFailure, Error, Host, Result,
    SessionMeta, Value, json,
    outcome::{ActivityStatus, Commit, DocumentEvidence, Stage, archive_preview},
    policy, receipt,
};
use crate::{
    ai::{
        activity_description::absolute_path_like,
        agent_loop::Dispatched,
        host_notice::{
            ExternalCallEntry, ExternalCallStatus, MAX_EXTERNAL_ERROR_CHARS,
            MAX_EXTERNAL_PREVIEW_CHARS,
        },
    },
    commands::DocumentBase,
    state,
    tool_registry::ToolId,
};
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};

#[cfg(test)]
thread_local! {
    pub(super) static BEFORE_AUDITION_MARKER: std::cell::Cell<Option<Box<dyn FnOnce()>>> =
        const { std::cell::Cell::new(None) };
}

/// The caller's admitted operations and whether they form an atomic batch.
pub(super) struct Invocation {
    pub(super) calls: Vec<policy::Call>,
    pub(super) batch: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Deserialize, serde::Serialize)]
pub(crate) struct Version {
    revision: u64,
    document_start: u64,
    #[serde(rename = "content_epoch")]
    epoch: u64,
}

impl Version {
    pub(super) fn revision(self) -> u64 {
        self.revision
    }

    pub(super) fn follows_header_save(self, before: Self) -> bool {
        self.document_start == before.document_start
            && self.revision == before.revision
            && self.epoch == before.epoch.wrapping_add(1)
    }

    pub(super) fn content_epoch(self) -> u64 {
        self.epoch
    }

    pub(super) fn with_content_epoch(self, epoch: u64) -> Self {
        Self { epoch, ..self }
    }

    pub(super) fn of(inner: &AppStateInner) -> Self {
        Self {
            revision: inner.revision,
            document_start: inner.document_start,
            epoch: inner.published_content_epoch(),
        }
    }
}

pub(super) struct Job {
    binding: Binding,
    id: String,
    completed: usize,
    total: usize,
    finalizing: bool,
    cancel: Arc<AtomicBool>,
}

impl Job {
    pub(super) fn new(binding: &Binding, id: &str, total: usize) -> Self {
        Self {
            binding: binding.clone(),
            id: id.to_owned(),
            completed: 0,
            total,
            finalizing: false,
            cancel: Arc::default(),
        }
    }

    pub(super) fn cancellation(&self) -> Arc<AtomicBool> {
        self.cancel.clone()
    }

    pub(super) fn poll(&mut self, action: &Action) -> Result<Value> {
        let (Action::Progress { binding, id } | Action::Cancel { binding, id }) = action else {
            return Err(Error::Busy);
        };
        if binding != &self.binding || id != &self.id {
            return Err(Error::NotFound);
        }
        if matches!(action, Action::Cancel { .. }) {
            if self.finalizing {
                return Err(Error::TooLate);
            }
            self.cancel.store(true, Ordering::Release);
        }
        Ok(
            json!({"ok":true,"state":if self.finalizing{"finalizing"}else{"running"},
            "completed":self.completed,"total":self.total,"cancel_requested":self.cancel.load(Ordering::Acquire)}),
        )
    }
}

/// Release the scratch pin even if final revalidation or archiving fails.
#[derive(Default)]
struct Handoff(Option<std::path::PathBuf>);

impl Drop for Handoff {
    fn drop(&mut self) {
        if let Some(path) = &self.0 {
            crate::commands::audition_scratch::finish_handoff(path);
        }
    }
}

struct Running<'a>(&'a Host);
impl Drop for Running<'_> {
    fn drop(&mut self) {
        self.0
            .control
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .running = None;
    }
}

pub(super) fn idle(inner: &AppStateInner) -> Result<()> {
    if inner.transaction.is_some()
        || inner.previewing()
        || inner.undo.is_in_gesture()
        || inner.discard_pending
        || inner.exit_ready
        || inner.audio.recorder.recording()
        || inner.audio.midi_recorder.recording()
    {
        return Err(Error::Busy);
    }
    Ok(())
}

struct Batch<'a> {
    state: &'a AppState,
    owner: &'a str,
    rollback: Option<BatchRollback>,
    base: state::TransactionSnapshot,
}

enum BatchRollback {
    Clip,
    Score(state::UndoHistory),
}

impl<'a> Batch<'a> {
    fn begin(state: &'a AppState, owner: &'a str) -> Result<Self> {
        let rollback = {
            let inner = state.lock_inner();
            // Clip edits keep their deltas in the transaction. Score edits
            // can evict undo entries or drop the published redo branch.
            if inner.authored.is_some() {
                BatchRollback::Clip
            } else {
                BatchRollback::Score(inner.undo.take_copy())
            }
        };
        let snapshot = state
            .begin_owned_transaction("Terminal edit".into(), owner.to_owned())
            .map_err(|_| Error::Busy)?;
        Ok(Self {
            state,
            owner,
            rollback: Some(rollback),
            base: snapshot,
        })
    }

    fn commit(mut self, mode: state::TransactionBaseMode) -> Result<state::ClosedTransaction> {
        let commit = self
            .state
            .close_owned_transaction(Some(self.owner), state::TransactionAction::Commit, mode)
            .map_err(|_| Error::ToolFailed)?;
        self.rollback = None;
        Ok(commit)
    }
}

impl Drop for Batch<'_> {
    fn drop(&mut self) {
        if let Some(rollback) = self.rollback.take()
            && self
                .state
                .close_owned_transaction(
                    Some(self.owner),
                    state::TransactionAction::Rollback,
                    state::TransactionBaseMode::Close,
                )
                .is_ok()
        {
            // These provisional changes are never observable by another
            // editor. Preserve even a redo branch discarded by an early edit.
            let mut inner = self.state.lock_inner();
            if let BatchRollback::Score(history) = rollback {
                inner.undo.put_back(history);
            }
            inner.revision = self.base.revision;
            // An inverse can clear the transaction's changed flag while
            // advancing its epoch. Aborted terminal edits expose neither.
            inner.content_epoch = self.base.content_epoch;
            if let Some(doc) = &mut inner.authored {
                doc.project.revision = self.base.revision;
            }
        }
    }
}

enum Delivery {
    Reply(Value),
    AuditionMarkerFailed(Error),
    Committed { commit: Box<Commit>, recorded: bool },
}

fn finish_activity(entries: &mut [ExternalCallEntry], reply: &Value) -> ActivityStatus {
    if reply["ok"] == true {
        return ActivityStatus::Done;
    }
    let cancelled = reply["code"] == "cancelled";
    let failed = reply["index"]
        .as_u64()
        .and_then(|index| usize::try_from(index).ok())
        .or_else(|| entries.iter().position(|entry| entry.status.is_none()));
    for (index, entry) in entries.iter_mut().enumerate() {
        if Some(index) == failed {
            entry.status = Some(if cancelled {
                ExternalCallStatus::Cancelled
            } else {
                ExternalCallStatus::Failed
            });
            entry.error_code = reply["tool_code"]
                .as_str()
                .or_else(|| reply["code"].as_str())
                .map(|code| clip_chars(code, crate::ai::host_notice::MAX_TOOL_NAME_CHARS));
            entry.error_message = reply["message"].as_str().map(sanitize_error_message);
        } else if entry.status.is_none() {
            entry.status = Some(ExternalCallStatus::Skipped);
        } else if entry.changed {
            entry.status = Some(ExternalCallStatus::RolledBack);
            entry.result_preview = None;
        }
        entry.ok = entry.status == Some(ExternalCallStatus::Done);
        entry.changed = false;
    }
    if cancelled {
        ActivityStatus::Cancelled
    } else {
        ActivityStatus::Failed
    }
}

/// Sanitize and bound a backend failure message before sending it across the
/// session boundary or recording it in GUI activity. Absolute filesystem paths
/// are redacted and whitespace is collapsed before retaining the preview.
pub(in crate::agent_api) fn sanitize_error_message(raw: &str) -> String {
    let max_bytes = MAX_EXTERNAL_ERROR_CHARS * 8;
    let clipped = raw.len() > max_bytes;
    let raw = if clipped {
        let prefix = &raw[..raw.floor_char_boundary(max_bytes)];
        // A cut can land inside a token whose remainder would identify it as
        // sensitive. Drop the final partial token before redacting.
        prefix
            .rsplit_once(char::is_whitespace)
            .map_or("", |(rest, _)| rest)
    } else {
        raw
    };
    let mut collapsed = String::new();
    let mut tokens = raw.split_whitespace().peekable();
    let mut remaining = MAX_EXTERNAL_ERROR_CHARS;
    while let Some(token) = tokens.next() {
        let trimmed = token.trim_matches(['"', '\'', ',', ';', '(', ')', '[', ']', '<', '>']);
        let token = if absolute_path_like(trimmed) {
            "[path]"
        } else {
            token
        };
        let mut chars = token.chars();
        for ch in chars.by_ref().take(remaining) {
            collapsed.push(if ch.is_control() { ' ' } else { ch });
            remaining -= 1;
        }
        if chars.next().is_some() || (remaining <= 1 && tokens.peek().is_some()) {
            if remaining == 0 {
                collapsed.pop();
            }
            collapsed.push('…');
            break;
        }
        if tokens.peek().is_some() {
            collapsed.push(' ');
            remaining -= 1;
        }
    }
    if clipped && !collapsed.ends_with('…') {
        if remaining == 0 {
            collapsed.pop();
        }
        collapsed.push('…');
    }
    collapsed
}

fn clip_chars(text: &str, max: usize) -> String {
    let mut chars = text.char_indices();
    let Some((end, _)) = chars.nth(max.saturating_sub(1)) else {
        return text.to_owned();
    };
    if chars.next().is_none() {
        return text.to_owned();
    }
    let mut clipped = text[..end].to_owned();
    clipped.push('…');
    clipped
}

fn safe_dsl_path(value: &Value) -> Option<&str> {
    let path = value.as_str()?;
    if path.is_empty()
        || path.len() > 128
        || path.starts_with('/')
        || path.contains('\\')
        || path.contains("..")
    {
        return None;
    }
    Some(path)
}

pub(in crate::agent_api) fn bounded_args_preview(args: &Value) -> Option<String> {
    let map = args.as_object()?;
    if map.is_empty() {
        return None;
    }
    let mut remaining = 64;
    if let Some(preview) = redact_preview(args, &mut remaining, 0, PreviewKind::Args)
        && let Ok(text) = serde_json::to_string(&preview)
        && text.len() <= MAX_EXTERNAL_PREVIEW_CHARS
    {
        return Some(text);
    }
    // Keep the requested action and target when the full redacted preview cannot fit.
    let mut headline = preview_headline(map);
    if let Some(changes) = map.get("changes").and_then(Value::as_array) {
        headline.insert(
            "changes".into(),
            Value::Array(
                changes
                    .iter()
                    .take(2)
                    .filter_map(Value::as_object)
                    .map(|change| Value::Object(preview_headline(change)))
                    .collect(),
            ),
        );
    }
    headline.insert("preview_truncated".into(), Value::Bool(true));
    serde_json::to_string(&headline)
        .ok()
        .filter(|text| text.len() <= MAX_EXTERNAL_PREVIEW_CHARS)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum PreviewKind {
    Args,
    Result,
}

fn redact_preview(
    value: &Value,
    remaining: &mut usize,
    depth: usize,
    kind: PreviewKind,
) -> Option<Value> {
    if depth == 8 {
        return None;
    }
    *remaining = remaining.checked_sub(1)?;
    match value {
        Value::Object(object) => {
            if object.len() > *remaining {
                return None;
            }
            let mut clean = serde_json::Map::new();
            for (key, value) in object {
                if key.len() > 160 || absolute_path_like(key) {
                    return None;
                }
                if kind == PreviewKind::Result
                    && matches!(
                        key.as_str(),
                        "base64" | "path" | "source_render" | "manifest_path"
                    )
                {
                    *remaining = remaining.checked_sub(1)?;
                    continue;
                }
                let value = match key.as_str() {
                    "dsl" | "old_dsl" | "new_dsl" | "expected_dsl" | "dsl_text" | "source_text" => {
                        *remaining = remaining.checked_sub(1)?;
                        json!(format!(
                            "[dsl: {} bytes]",
                            value.as_str().map_or(0, str::len)
                        ))
                    }
                    "authorization" | "api_key" | "password" | "secret" | "token" => {
                        *remaining = remaining.checked_sub(1)?;
                        json!("[redacted]")
                    }
                    _ => redact_preview(value, remaining, depth + 1, kind)?,
                };
                clean.insert(key.clone(), value);
            }
            Some(Value::Object(clean))
        }
        Value::Array(items) if items.len() <= *remaining => items
            .iter()
            .map(|item| redact_preview(item, remaining, depth + 1, kind))
            .collect::<Option<Vec<_>>>()
            .map(Value::Array),
        Value::Array(_) => None,
        Value::String(text) if preview_path_like(text) => Some(json!("[path]")),
        Value::String(text) if kind == PreviewKind::Result => {
            Some(Value::String(sanitize_error_message(text)))
        }
        Value::String(text) => Some(Value::String(clip_chars(text, 160))),
        scalar => Some(scalar.clone()),
    }
}

fn preview_path_like(text: &str) -> bool {
    let prefix = &text[..text.floor_char_boundary(text.len().min(256))];
    absolute_path_like(prefix)
}

fn preview_headline(args: &serde_json::Map<String, Value>) -> serde_json::Map<String, Value> {
    let mut headline = serde_json::Map::new();
    for key in ["op", "action", "selector", "path"] {
        if let Some(value) = args.get(key).and_then(Value::as_str) {
            let value = if preview_path_like(value) {
                "[path]".into()
            } else {
                clip_chars(value, 48)
                    .chars()
                    .map(|ch| if ch.is_control() { ' ' } else { ch })
                    .collect::<String>()
            };
            headline.insert(key.into(), Value::String(value));
        }
    }
    if let Some(id) = args.get("placement_id").and_then(Value::as_u64) {
        headline.insert("placement_id".into(), json!(id));
    }
    if let Some(dry_run) = args.get("dry_run").and_then(Value::as_bool) {
        headline.insert("dry_run".into(), json!(dry_run));
    }
    headline
}

pub(in crate::agent_api) fn bounded_result_preview(result: &Value) -> Option<String> {
    if result.is_null() {
        return None;
    }
    let mut remaining = 64;
    let preview = redact_preview(result, &mut remaining, 0, PreviewKind::Result)
        .and_then(|value| serde_json::to_string(&value).ok())
        .filter(|text| text.len() <= MAX_EXTERNAL_PREVIEW_CHARS);
    preview.or_else(|| Some(r#"{"preview_truncated":true}"#.into()))
}

fn structured_tool_failure(
    index: usize,
    tool: &str,
    stage: &'static str,
    tool_code: Option<&str>,
    message: Option<String>,
    result: Option<&Value>,
) -> Value {
    let mut reply = json!({
        "ok": false,
        "code": Error::ToolFailed,
        "index": index,
        "tool": tool,
        "stage": stage,
        "tool_code": tool_code,
    });
    if let Some(message) = message.filter(|m| !m.is_empty()) {
        reply["message"] = json!(message);
    }
    if let Some(result) = result {
        if let Some(skill) = result.get("skill").filter(|v| !v.is_null()) {
            reply["skill"] = skill.clone();
        }
        if let Some(path) = result.get("path").and_then(safe_dsl_path) {
            reply["path"] = json!(path);
        }
        if let Some(span) = result
            .pointer("/diagnostic/span")
            .or_else(|| result.get("span"))
            .filter(|v| v.is_object())
        {
            reply["span"] = span.clone();
        }
        for key in ["expected_revision", "actual_revision", "placement_id"] {
            if let Some(value) = result.get(key).filter(|v| v.is_u64() || v.is_i64()) {
                reply[key] = value.clone();
            }
        }
    }
    reply
}

fn has_parent_dir(path: &std::path::Path) -> bool {
    path.components()
        .any(|c| matches!(c, std::path::Component::ParentDir))
}

fn resolve_workspace_input(
    workspace: &std::path::Path,
    raw: &str,
) -> std::result::Result<std::path::PathBuf, DispatchFailure> {
    if raw.is_empty() {
        return Err(DispatchFailure::Protocol(Error::InvalidArgs));
    }
    let candidate = std::path::Path::new(raw);
    if has_parent_dir(candidate) {
        return Err(DispatchFailure::Protocol(Error::Unavailable));
    }
    let canonical_ws = workspace
        .canonicalize()
        .map_err(|_| DispatchFailure::Protocol(Error::Binding))?;
    if canonical_ws != workspace {
        return Err(DispatchFailure::Protocol(Error::Binding));
    }
    let joined = if candidate.is_absolute() {
        candidate.to_path_buf()
    } else {
        canonical_ws.join(candidate)
    };
    let canonical = joined
        .canonicalize()
        .map_err(|_| DispatchFailure::Protocol(Error::Archive))?;
    if !canonical.starts_with(&canonical_ws) || !canonical.is_file() {
        return Err(DispatchFailure::Protocol(Error::Unavailable));
    }
    Ok(canonical)
}

fn resolve_workspace_output(
    workspace: &std::path::Path,
    raw: &str,
) -> std::result::Result<std::path::PathBuf, DispatchFailure> {
    if raw.is_empty() {
        return Err(DispatchFailure::Protocol(Error::InvalidArgs));
    }
    let candidate = std::path::Path::new(raw);
    if has_parent_dir(candidate) {
        return Err(DispatchFailure::Protocol(Error::Unavailable));
    }
    let canonical_ws = workspace
        .canonicalize()
        .map_err(|_| DispatchFailure::Protocol(Error::Binding))?;
    if canonical_ws != workspace {
        return Err(DispatchFailure::Protocol(Error::Binding));
    }
    let joined = if candidate.is_absolute() {
        candidate.to_path_buf()
    } else {
        canonical_ws.join(candidate)
    };
    // An existing symlink, including a dangling one, cannot name an output.
    let mut probe = joined.as_path();
    loop {
        match probe.symlink_metadata() {
            Ok(metadata) if metadata.file_type().is_symlink() => {
                return Err(DispatchFailure::Protocol(Error::Unavailable));
            }
            Ok(_) => break,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                probe = probe
                    .parent()
                    .ok_or(DispatchFailure::Protocol(Error::Unavailable))?;
            }
            Err(_) => return Err(DispatchFailure::Protocol(Error::Unavailable)),
        }
    }
    let canonical_ancestor = probe
        .canonicalize()
        .map_err(|_| DispatchFailure::Protocol(Error::Unavailable))?;
    if !canonical_ancestor.starts_with(&canonical_ws) {
        return Err(DispatchFailure::Protocol(Error::Unavailable));
    }
    let remainder = joined
        .strip_prefix(probe)
        .map_err(|_| DispatchFailure::Protocol(Error::Unavailable))?;
    if remainder.as_os_str().is_empty() {
        Ok(canonical_ancestor)
    } else {
        Ok(canonical_ancestor.join(remainder))
    }
}

impl Client<'_> {
    fn checkpoint(&self, completed: usize, finalizing: bool) -> Result<Arc<AtomicBool>> {
        let mut control = self.host.control.lock().map_err(|_| Error::Busy)?;
        let job = control.running.as_mut().ok_or(Error::Busy)?;
        if job.cancel.load(Ordering::Acquire) {
            return Err(Error::Cancelled);
        }
        job.completed = completed;
        job.finalizing = finalizing;
        Ok(job.cancel.clone())
    }

    pub(super) fn execute_and_record(
        &self,
        binding: &Binding,
        version: Version,
        clips: bool,
        meta: SessionMeta,
        invocation: Invocation,
        mut receipt: receipt::Receipt,
    ) -> Result<Value> {
        let _running = Running(self.host);
        let Invocation { calls, batch } = invocation;
        if let Some(mut commit) = receipt.committed() {
            self.checkpoint(calls.len(), true)?;
            if commit.journaled.unfinished() || commit.persisted.unfinished() {
                let _writing = self.state.terminal_edit();
                self.settle_document(binding, &mut commit);
            }
            let mut result = commit.reply["result"].take();
            let tools = calls
                .iter()
                .filter_map(policy::Call::identity)
                .map(ToolId::name)
                .collect::<Vec<_>>()
                .join(", ");
            self.settle_archive(
                binding,
                &receipt.operation(),
                &tools,
                &mut commit,
                &mut result,
                true,
            );
            commit.reply["result"] = result;
            return Ok(receipt.acknowledge(commit, true));
        }
        let transient_listening = !batch
            && calls.first().is_some_and(|call| match call.identity() {
                Some(ToolId::TrialPrepare | ToolId::TrialCompare) => true,
                Some(ToolId::AudioCompare) => matches!(
                    call.preview_args()
                        .pointer("/blind/op")
                        .and_then(Value::as_str),
                    Some("prepare" | "replay")
                ),
                _ => false,
            });
        let operation = receipt.operation();
        let mut entries: Vec<_> = calls
            .iter()
            .map(|call| {
                let id = call.identity();
                ExternalCallEntry {
                    tool: id.map_or("unknown_tool", ToolId::name).to_owned(),
                    description: call.description().map(str::to_owned),
                    status: None,
                    args_preview: id.and_then(|id| {
                        let args = call.preview_args();
                        if id == ToolId::AudioCompare && args.get("blind").is_some() {
                            let op = args.pointer("/blind/op").and_then(Value::as_str);
                            return match op {
                                Some("prepare" | "replay" | "judge") => {
                                    Some(json!({"blind": {"op": op}}).to_string())
                                }
                                _ => None,
                            };
                        }
                        bounded_args_preview(args)
                    }),
                    ok: true,
                    error_code: None,
                    error_message: None,
                    result_preview: None,
                    result_sha: None,
                    warnings: 0,
                    changed: false,
                }
            })
            .collect();
        self.publish_activity(
            binding,
            &operation,
            version.revision,
            ActivityStatus::Running,
            &entries,
        );
        let delivery = policy::check(
            calls,
            batch,
            &meta,
            clips,
            self.host.edits,
            version.revision,
        )
        .and_then(|calls| {
            self.execute(binding, version, &meta, calls, &mut receipt, &mut entries)
                .map_err(Error::reply)
        });
        let (mut reply, archive_activity) = match delivery {
            Ok(Delivery::Committed { commit, recorded }) => {
                return Ok(receipt.acknowledge(*commit, recorded));
            }
            Ok(Delivery::AuditionMarkerFailed(error)) => (error.reply(), false),
            Ok(Delivery::Reply(reply)) | Err(reply) => (reply, true),
        };
        reply["host"] = json!(binding.host);
        if !reply["revision"].is_u64() {
            reply["revision"] = json!(self.state.lock_inner().revision);
        }
        let activity_revision = if reply["ok"] == true {
            reply["revision"].as_u64().unwrap_or(version.revision)
        } else {
            version.revision
        };
        let status = finish_activity(&mut entries, &reply);
        (self.release_ui)();
        self.publish_activity(binding, &operation, activity_revision, status, &entries);
        if archive_activity {
            self.settle_uncommitted_activity(
                binding,
                &operation,
                activity_revision,
                status,
                &entries,
                receipt.recovering,
            );
        }
        if transient_listening && reply["ok"] == true {
            return receipt.finish_transient(reply);
        }
        receipt.finish(reply)
    }

    fn checked_document(
        &self,
        binding: &Binding,
        version: Version,
        meta: &SessionMeta,
        own_batch: bool,
    ) -> Result<std::sync::MutexGuard<'_, AppStateInner>> {
        let (selected, current) = self.validate_binding(binding)?;
        let inner = self.state.lock_inner();
        self.check_selection(&selected, &inner)?;
        if !super::same_authority(&current, meta) {
            return Err(Error::Binding);
        }
        if !own_batch {
            idle(&inner)?;
            if Version::of(&inner) != version {
                return Err(Error::Stale);
            }
        } else if inner.revision != version.revision
            || inner.document_start != version.document_start
        {
            return Err(Error::Stale);
        }
        Ok(inner)
    }

    pub(super) fn dispatch_scoped(
        &self,
        id: ToolId,
        args: &Value,
        binding: &Binding,
        owner: &str,
        cancel: &Arc<AtomicBool>,
    ) -> std::result::Result<Dispatched, DispatchFailure> {
        use crate::{content_library, soundfont_store};
        if cancel.load(Ordering::Acquire) {
            return Err(DispatchFailure::Protocol(Error::Cancelled));
        }
        let before_publish = |inner: &AppStateInner| {
            let admit = || {
                self.check_workspace(binding)?;
                if Binding::current(&self.host.id, inner)? != *binding {
                    return Err(Error::Binding);
                }
                // Finalizing and accepting a cancel contend on the job lock
                // before staged files can replace any workspace output.
                self.checkpoint(0, true).map(drop)
            };
            admit().map_err(|error| {
                error
                    .message()
                    .unwrap_or("Render publication was refused.")
                    .to_owned()
            })
        };
        if id.is_trial() {
            return crate::agent_tools::clips::trials::dispatch(
                self.state,
                id,
                args,
                owner,
                false,
                Arc::clone(cancel),
            )
            .map_err(|issue| {
                DispatchFailure::tool("trial", Some(issue.code.to_owned()), issue.message)
            });
        }
        match id {
            ToolId::MidiImportHandoff => {
                use crate::tool_registry::arguments::ToolArguments;
                let request = crate::agent_tools::midi::MidiImportHandoffArgs::decode(args)
                    .map_err(|e| DispatchFailure::tool("validation", None, e.to_string()))?;
                let (summary, revision) = crate::midi_commands::import_handoff_for_agent(
                    self.state,
                    std::path::Path::new(&request.path),
                    request.expected_revision.0,
                    owner,
                )
                .map_err(|e| DispatchFailure::tool("import", None, e))?;
                let tracks = summary
                    .tracks
                    .iter()
                    .filter(|row| row.target_track.is_some());
                let count = tracks.clone().count();
                let rows: Vec<_> = tracks
                    .take(16)
                    .map(|row| {
                        json!({
                            "source_track":row.source_track, "channel":row.channel,
                            "target_track":row.target_track, "name":clip_chars(&row.name, 96),
                            "preset":row.preset.as_deref().map(|s|clip_chars(s,96)),
                            "note_count":row.note_count,
                        })
                    })
                    .collect();
                let warnings: Vec<_> = summary
                    .warnings
                    .iter()
                    .take(8)
                    .map(|s| clip_chars(s, 256))
                    .collect();
                Ok(json!({"revision":revision, "warnings":warnings, "warning_count":summary.warnings.len(),
                    "summary":{"tracks":rows,"imported_parts":count,"source_ppq":summary.source_ppq}
                }).into())
            }
            ToolId::MidiExportHandoff => {
                use crate::tool_registry::arguments::ToolArguments;
                let request = crate::agent_tools::midi::MidiExportHandoffArgs::decode(args)
                    .map_err(|error| {
                        DispatchFailure::tool("validation", None, error.to_string())
                    })?;
                let output = crate::midi_commands::export_checked(
                    self.state,
                    request.expected_revision.0,
                    request.export_options(),
                    before_publish,
                )
                .map_err(|error| DispatchFailure::tool("export", None, error))?;
                Ok(Dispatched::from(json!(output)))
            }
            ToolId::DevicePresetsList => {
                use crate::agent_tools::device::DevicePresetsListArgs;
                use crate::tool_registry::arguments::ToolArguments;
                let request = DevicePresetsListArgs::decode(args)
                    .map_err(|error| DispatchFailure::tool("catalog", None, error.to_string()))?;
                let library = oc_engine::preset::PresetLibrary::at(
                    crate::private_fs::config_dir().join("presets"),
                );
                crate::device_presets::list_request(&request, &library)
                    .map(Dispatched::from)
                    .map_err(|error| DispatchFailure::tool("catalog", None, error))
            }
            ToolId::ContentLibraries => {
                let listing = content_library::list(&content_library::default_catalogue_path())
                    .map_err(|error| DispatchFailure::tool("catalog", None, error))?;
                let mut listing = json!(listing);
                listing["soundfonts"] = json!(
                    soundfont_store::installed(&soundfont_store::dir())
                        .map_err(|error| DispatchFailure::tool("catalog", None, error))?
                );
                listing["discovered_soundfonts"] = json!(
                    soundfont_store::bundled_discovered()
                        .into_iter()
                        .collect::<Vec<_>>()
                );
                Ok(listing.into())
            }
            ToolId::SoundfontsList => {
                use crate::agent_tools::soundfonts::SoundfontsListArgs;
                use crate::tool_registry::arguments::ToolArguments;
                let catalog_error = |error| DispatchFailure::tool("catalog", None, error);
                let request = SoundfontsListArgs::decode(args)
                    .map_err(|error| catalog_error(error.to_string()))?;
                let dir = soundfont_store::dir();
                if let Some(inspection) = request.inspection(&dir).map_err(catalog_error)? {
                    return Ok(json!({"inspection": inspection}).into());
                }
                let mut listing =
                    soundfont_store::registered_listing(&dir, &[]).map_err(catalog_error)?;
                listing
                    .discovered
                    .extend(soundfont_store::bundled_discovered());
                Ok(json!(listing).into())
            }
            ToolId::SampleSearch => {
                use crate::samples::{SearchArgs, project_history};
                use crate::tool_registry::arguments::ToolArguments;
                let request = SearchArgs::decode(args)
                    .map_err(|error| DispatchFailure::tool("samples", None, error.to_string()))?;
                if project_history::selected(&request) {
                    project_history::search(self.state, &request, Some(&binding.workspace))
                        .map(Dispatched::from)
                        .map_err(|error| {
                            DispatchFailure::tool(
                                "samples",
                                error.code().map(str::to_owned),
                                error.message(),
                            )
                        })
                } else {
                    (self.dispatch)(id, args, owner)
                }
            }
            ToolId::AudioReferenceAttach => {
                let path = args["path"]
                    .as_str()
                    .ok_or(DispatchFailure::Protocol(Error::InvalidArgs))?;
                self.host
                    .store
                    .attach_reference_audio(&binding.session, &binding.workspace, path)
                    .map(Dispatched::from)
                    .map_err(|error| DispatchFailure::tool("reference", None, error))
            }
            ToolId::AuditionClipSource | ToolId::AudioClipTransients => {
                if let Some(path) = args.get("path").and_then(Value::as_str) {
                    let retained = self
                        .host
                        .store
                        .terminal_render(&binding.session, path)
                        .map_err(|_| DispatchFailure::Protocol(Error::Archive))?;
                    let mut scoped = args.clone();
                    scoped["path"] = json!(retained);
                    if id == ToolId::AuditionClipSource {
                        let start = scoped["source_start_seconds"].as_f64().unwrap_or(0.0);
                        let duration = scoped["duration_seconds"].as_f64().unwrap_or(8.0);
                        let channel = crate::commands::AuditionChannel::parse(
                            scoped["channel"].as_str().unwrap_or("mono"),
                        )
                        .map_err(|error| DispatchFailure::tool("audition", None, error))?;
                        let target_rate = scoped["clip_sample_rate"]
                            .as_u64()
                            .and_then(|v| u32::try_from(v).ok())
                            .unwrap_or(crate::ai::catalog::AudioInput::DEFAULT_SAMPLE_RATE)
                            .clamp(8_000, 48_000);
                        let mut result = serde_json::to_value(
                            crate::commands::audition_source_window(
                                &retained,
                                None,
                                start,
                                duration,
                                channel,
                                target_rate,
                            )
                            .map_err(|error| DispatchFailure::tool("audition", None, error))?,
                        )
                        .map_err(|error| {
                            DispatchFailure::tool("audition", None, error.to_string())
                        })?;
                        result["archived_render"] = json!(true);
                        return Ok(Dispatched::from(result));
                    }
                    let result = crate::commands::measure_audio_clip_transients(
                        &retained,
                        scoped["source_start_seconds"].as_f64().unwrap_or(0.0),
                        scoped["duration_seconds"].as_f64().unwrap_or(30.0),
                        scoped["limit"]
                            .as_u64()
                            .and_then(|v| usize::try_from(v).ok())
                            .unwrap_or(24),
                    )
                    .map_err(|error| DispatchFailure::tool("analysis", None, error))?;
                    return serde_json::to_value(result)
                        .map(Dispatched::from)
                        .map_err(|error| {
                            DispatchFailure::tool("analysis", None, error.to_string())
                        });
                }
                (self.dispatch)(id, args, owner)
            }
            ToolId::RenderRange => {
                let raw_path = args["path"]
                    .as_str()
                    .ok_or(DispatchFailure::Protocol(Error::InvalidArgs))?;
                let resolved = resolve_workspace_output(&binding.workspace, raw_path)?;
                let mut scoped = args.clone();
                scoped["path"] = json!(resolved);
                let fields = scoped.as_object_mut().expect("validated object");
                fields.remove("retain_audio");
                let preferred = fields
                    .remove("retain_tracks")
                    .map(serde_json::from_value::<Vec<usize>>)
                    .transpose()
                    .map_err(|_| DispatchFailure::Protocol(Error::InvalidArgs))?
                    .unwrap_or_default();
                let mut delivery = super::super::dispatch_render_range(
                    self.state,
                    &scoped,
                    crate::commands::RangeRenderControl {
                        require_canonical_output: true,
                        cancellation: Some(cancel.clone()),
                        before_publish: Some(&before_publish),
                    },
                )
                .map(Dispatched::from)
                .map_err(|error| {
                    DispatchFailure::tool("render", error.kind.map(str::to_owned), error.message)
                })?;
                if args["retain_audio"] == true
                    && delivery.value["ok"] != false
                    && !cancel.load(Ordering::Acquire)
                {
                    let retained = self.check_workspace(binding).ok().and_then(|_| {
                        let store = &self.host.store;
                        if let Some(digest) = delivery.value["manifest_sha256"].as_str() {
                            store
                                .retain_render_set_prioritized(
                                    &binding.session,
                                    &binding.workspace,
                                    &resolved,
                                    digest,
                                    &preferred,
                                    cancel,
                                )
                                .ok()
                        } else {
                            store
                                .attach_reference_audio(
                                    &binding.session,
                                    &binding.workspace,
                                    resolved.to_str()?,
                                )
                                .ok()
                        }
                    });
                    delivery.value["source_render_unavailable"] = json!(
                        retained
                            .as_ref()
                            .is_none_or(|result| !result["source_render"].is_string())
                    );
                    if let Some(mut retained) = retained {
                        for key in [
                            "source_render",
                            "source_render_format",
                            "native_reference",
                            "native_format",
                            "capture_tap",
                            "capture_validity",
                            "clock",
                            "retention_manifest",
                            "retained_sources",
                            "retention_limited",
                        ] {
                            if let Some(field) = retained.get_mut(key) {
                                delivery.value[key] = field.take();
                            }
                        }
                    }
                }
                Ok(delivery)
            }
            ToolId::SeparateStems => {
                let raw_path = args["path"]
                    .as_str()
                    .ok_or(DispatchFailure::Protocol(Error::InvalidArgs))?;
                let input = match self.host.store.terminal_render(&binding.session, raw_path) {
                    Ok(retained) => retained,
                    Err(_) => resolve_workspace_input(&binding.workspace, raw_path)?,
                };
                let mut scoped = args.clone();
                scoped["path"] = json!(input);
                let raw_out = args["out_dir"].as_str().unwrap_or(".");
                let out = resolve_workspace_output(&binding.workspace, raw_out)?;
                if crate::project_ownership::open_directory_handle(&out).is_none() {
                    return Err(DispatchFailure::Protocol(Error::Unavailable));
                }
                scoped["out_dir"] = json!(out);
                (self.dispatch)(id, &scoped, owner)
            }
            ToolId::AudioCompare if args.get("blind").is_some() => {
                use crate::agent_tools::audio_analysis::decode_blind;
                use crate::ai::sessions::blind_listening::Authority;
                decode_blind(args)
                    .and_then(|command| {
                        self.host.store.blind_listening(
                            &binding.session,
                            Authority::Terminal(&binding.host),
                            command,
                            cancel,
                        )
                    })
                    .map(Dispatched::from)
                    .map_err(|error| {
                        DispatchFailure::tool(
                            "analysis",
                            error.kind().map(str::to_owned),
                            error.to_string(),
                        )
                    })
            }
            ToolId::AnalyzeNotes | ToolId::AudioAnalyze | ToolId::AudioCompare => {
                let keys: &[&str] = if id == ToolId::AudioCompare {
                    &["reference", "candidate"]
                } else {
                    &["path"]
                };
                let mut scoped = args.clone();
                for &key in keys {
                    if cancel.load(Ordering::Acquire) {
                        return Err(DispatchFailure::Protocol(Error::Cancelled));
                    }
                    let path = args[key]
                        .as_str()
                        .ok_or(DispatchFailure::Protocol(Error::InvalidArgs))?;
                    let retained = self
                        .host
                        .store
                        .terminal_render(&binding.session, path)
                        .map_err(|_| DispatchFailure::Protocol(Error::Archive))?;
                    scoped[key] = json!(retained);
                }
                // Resolution is private to the worker. Preserve the caller's
                // identity even when both references resolve to one stored file.
                let restore = |mut message: String| {
                    for &key in keys {
                        if let (Some(path), Some(reference)) =
                            (scoped[key].as_str(), args[key].as_str())
                        {
                            message = message.replace(path, reference);
                        }
                    }
                    message
                };
                let mut report =
                    crate::agent_tools::audio_analysis::dispatch_retained(id, &scoped, cancel)
                        .map_err(|error| {
                            DispatchFailure::tool(
                                "analysis",
                                error.kind().map(str::to_owned),
                                restore(error.to_string()),
                            )
                        })?;
                for &key in keys {
                    let source = if key == "path" {
                        &mut report
                    } else {
                        &mut report[key]
                    };
                    if let Some(path) = source.get_mut("path") {
                        *path = args[key].clone();
                    }
                }
                Ok(report.into())
            }
            _ => (self.dispatch)(id, args, owner),
        }
    }

    fn execute(
        &self,
        binding: &Binding,
        version: Version,
        meta: &SessionMeta,
        mut calls: Vec<policy::Checked>,
        receipt: &mut receipt::Receipt,
        entries: &mut [ExternalCallEntry],
    ) -> Result<Delivery> {
        let revision = version.revision;
        // Only the base IDs are visible to the caller. Reject guesses at
        // provisional epochs even when a source edit precedes the operation.
        if calls.len() > 1
            && calls.iter().any(|call| {
                call.id == ToolId::ClipOperation
                    && call
                        .args
                        .get("expected_content_epoch")
                        .is_some_and(|epoch| epoch.as_u64() != Some(version.epoch))
            })
        {
            return Err(Error::Stale);
        }
        // Only placement operations preserve target IDs across staged edits.
        let placements = calls.len() > 1 && calls.iter().all(|c| c.id == ToolId::ClipOperation);
        let multiple_calls = calls.len() > 1;
        let first = calls[0].id;
        let edit = first.metadata().mutation;
        let history = matches!(first, ToolId::Undo | ToolId::Redo);
        let writes_during_dispatch = history
            || (!edit
                && (first.effects().workspace_write || first == ToolId::AudioReferenceAttach));
        let audition = first == ToolId::AuditionRange;
        let owner = state::terminal_owner(&binding.session);
        if edit {
            let outcome = self.ready.call(super::permit::Preflight {
                version,
                cancel: self.checkpoint(0, false)?,
            });
            self.checkpoint(0, false)?;
            match outcome {
                super::permit::AskOutcome::Admitted => {}
                super::permit::AskOutcome::Refused => return Err(Error::PendingDraft),
                super::permit::AskOutcome::TimedOut => return Err(Error::UiUnresponsive),
            }
        }
        let writing = edit.then(|| self.state.terminal_edit());
        let desktop = !self.host.standalone();
        let (mut before, base, initial_clip_base) = {
            let inner = self.checked_document(binding, version, meta, false)?;
            (
                (history && desktop).then(|| super::super::DesktopProjectBase::capture(&inner)),
                DocumentBase::capture(&inner),
                crate::agent_tools::clips::ClipInput::capture(&inner)
                    .and_then(|input| input.staged_base())
                    .map(|b| json!(b)),
            )
        };
        if edit && self.host.standalone() {
            drop(self.checked_destination(binding)?);
        }
        let _acting = crate::edit_history::act_as(crate::edit_history::Author::from_caller(&owner));
        let batch = if edit && !history {
            Some(Batch::begin(self.state, &owner)?)
        } else {
            None
        };
        let operation = receipt.operation();
        let mut handoff = Handoff::default();
        let mut results = Vec::new();
        let mut previous_edit = (version.revision, version.epoch);
        let mut size = 0usize;
        let mut staged_epoch = version.epoch;
        let mut clip_edit = None;
        let keep_edit_receipt = desktop && calls.len() == 1;
        for (index, call) in calls.iter_mut().enumerate() {
            let cancel = self.checkpoint(index, history)?;
            if placements {
                // The client sees only the batch base. A no-op can leave the
                // provisional epoch unchanged, so carry it from the last result.
                call.args["expected_content_epoch"] = json!(staged_epoch);
            } else if index > 0
                && matches!(call.id, ToolId::ProjectEdit | ToolId::ProjectInsert)
                && let Some(ref initial) = initial_clip_base
                && call.args.get("base") == Some(initial)
                && let Some(provisional) =
                    crate::agent_tools::clips::ClipInput::capture(&self.state.lock_inner())
                        .and_then(|input| input.staged_base())
            {
                // Multi-call batches pass the published base from before step 0.
                // Advance it to the exact live provisional base so sequential
                // scoped edits/inserts compose atomically without a stale error.
                call.args["base"] = json!(provisional);
            }
            super::super::guard_mutation(self.state, call.id.name(), &call.args, &owner)
                .map_err(|_| Error::Busy)?;
            // These writes can publish inside dispatch, before a final reply
            // exists. A retry after that gap must inspect the outcome.
            if writes_during_dispatch {
                receipt.start()?;
            }
            let result = if let Err(error) = self.check_workspace(binding) {
                Err(DispatchFailure::Protocol(error))
            } else if audition {
                super::super::dispatch_audition(
                    self.state,
                    &call.args,
                    &owner,
                    Some(cancel.clone()),
                )
                .map(Dispatched::from)
                .map_err(|error| {
                    DispatchFailure::tool("render", error.kind.map(str::to_owned), error.message)
                })
            } else {
                self.dispatch_scoped(call.id, &call.args, binding, &owner, &cancel)
            };
            if audition && let Ok(delivery) = &result {
                handoff.0 = delivery.value["source_render"].as_str().map(Into::into);
            }
            if cancel.load(Ordering::Acquire) {
                return Err(Error::Cancelled);
            }
            let dispatched = match result {
                Ok(dispatched) => dispatched,
                Err(DispatchFailure::Protocol(error)) => {
                    let mut reply = error.reply();
                    reply["tool"] = json!(call.id.name());
                    reply["stage"] = json!("dispatch");
                    if multiple_calls {
                        reply["index"] = json!(index);
                    }
                    return Ok(Delivery::Reply(reply));
                }
                Err(DispatchFailure::Tool {
                    stage,
                    code,
                    message,
                }) => {
                    let safe = sanitize_error_message(&message);
                    return Ok(Delivery::Reply(structured_tool_failure(
                        index,
                        call.id.name(),
                        stage,
                        code.as_deref(),
                        Some(safe),
                        None,
                    )));
                }
            };
            if keep_edit_receipt {
                clip_edit = dispatched.clip_edit;
            }
            let mut result = dispatched.value;
            if call.id == ToolId::ReadSkill && self.state.lock_inner().authored.is_some() {
                let names = crate::tool_registry::catalog()
                    .into_iter()
                    .filter(|spec| policy::access(spec.id, meta, true, self.host.edits).is_ok())
                    .map(|spec| spec.id.name())
                    .collect();
                crate::agent_tools::reference::terminal_clip_skill(&mut result, &names);
            }
            if result["code"] == crate::agent_tools::clips::RESULT_TOO_LARGE {
                return Err(Error::TooLarge);
            }
            if result["ok"] == false || result["valid"] == false {
                let tool_code = result["code"].as_str().map(str::to_owned);
                let raw_msg = result["error"]
                    .as_str()
                    .or_else(|| {
                        result
                            .pointer("/diagnostic/message")
                            .and_then(Value::as_str)
                    })
                    .or_else(|| result["message"].as_str());
                let safe = raw_msg.map(sanitize_error_message);
                return Ok(Delivery::Reply(structured_tool_failure(
                    index,
                    call.id.name(),
                    "validate",
                    tool_code.as_deref(),
                    safe,
                    Some(&result),
                )));
            }
            if placements {
                staged_epoch = result["content_epoch"].as_u64().ok_or(Error::ToolFailed)?;
            }
            let warnings = result["warnings"].as_array().map_or(0, Vec::len);
            if edit {
                // Mutation snapshots belong to the GUI event. The caller
                // receives the final revision, never a provisional snapshot.
                let mut receipt =
                    json!({"tool":call.id.name(),"warnings":result["warnings"].take()});
                if call.id == ToolId::MidiImportHandoff {
                    receipt["summary"] = result["summary"].take();
                }
                for key in [
                    "warning_count",
                    "next_warning_offset",
                    "created",
                    "transform",
                    "print",
                    "declaration_count",
                    "transform_count",
                    "variation_seeds",
                    "macro_results",
                    "copied_preset",
                    "created_count",
                    "placement_id",
                    "created_placements",
                    "created_clip_id",
                    "readback_selector",
                    "trial_id",
                    "candidate",
                ] {
                    if let Some(value) = result.get_mut(key) {
                        receipt[key] = value.take();
                    }
                }
                result = receipt;
            }
            size = size.saturating_add(result.to_string().len());
            if size > receipt::MAX_RESULT - 4096 {
                return Err(Error::TooLarge);
            }
            let entry = &mut entries[index];
            entry.status = Some(ExternalCallStatus::Done);
            entry.result_preview = if call.id == ToolId::AudioCompare
                && result
                    .pointer("/blind/status")
                    .is_some_and(|status| status == "awaiting_judgment")
            {
                Some(json!({"blind": {"status": "awaiting_judgment"}}).to_string())
            } else {
                bounded_result_preview(&result)
            };
            entry.warnings = warnings;
            if edit {
                let inner = self.state.lock_inner();
                let current_edit = (inner.revision, inner.content_epoch);
                entry.changed = current_edit != previous_edit;
                previous_edit = current_edit;
            }
            results.push(result);
        }
        self.checkpoint(calls.len(), true)?;
        // Writers still hold the document guard through publication. Reads
        // keep the final validation lock until their revision and content
        // epoch are captured, so a later edit cannot stamp an older result.
        let mut staged_reply = None;
        let mut committed = None;
        let mut journal_entry = None;
        let inner = if let Some(batch) = batch {
            let inner = self.checked_document(binding, version, meta, true)?;
            if let Some(edit) = &clip_edit {
                staged_reply = Some(edit.stage_commit(base, &inner).ok_or(Error::Stale)?);
            }
            let mode = if desktop && inner.content_epoch != version.epoch && staged_reply.is_none()
            {
                state::TransactionBaseMode::RetainBase
            } else {
                state::TransactionBaseMode::Close
            };
            drop(inner);
            receipt.start()?;
            let commit = batch.commit(mode)?;
            before = commit
                .base
                .map(super::super::DesktopProjectBase::from_transaction);
            journal_entry = commit.journal_entry;
            committed = Some(commit.publication);
            self.state.lock_inner()
        } else if history {
            self.state.lock_inner()
        } else {
            self.checked_document(binding, version, meta, false)?
        };
        let mut result = if results.len() == 1 {
            results.pop().unwrap()
        } else {
            Value::Array(results)
        };
        // Report only the final authored state. An intermediate edit can make
        // an owner unavailable until the next call in the same batch.
        let playback_gap = edit
            .then(|| {
                inner
                    .authored
                    .as_ref()?
                    .playback_gap
                    .as_ref()
                    .map(crate::agent_tools::clips::playback_gap)
            })
            .flatten();
        let changed = edit && inner.revision != revision;
        let current = Version::of(&inner);
        let destination = inner.file_path.clone().ok_or(Error::Binding)?;
        let history = changed
            .then(|| state::HistoryCursor::captured(&inner.undo))
            .flatten();
        let history_entry_id = changed.then(|| inner.undo.mark().at).flatten();
        // A clip batch can return to its original text and IDs with a new
        // epoch. The desktop still needs the committed base for its next edit.
        let refresh_base = edit && inner.authored.is_some() && current.epoch != version.epoch;
        // Standalone edits never need to materialize a desktop snapshot.
        let update = (desktop && (changed || refresh_base))
            .then(|| {
                if let Some(snapshot) = staged_reply
                    .zip(committed)
                    .and_then(|(reply, publication)| reply.finish(&inner, publication))
                {
                    return Some(super::super::DesktopProjectNotification {
                        snapshot,
                        replaces_document: false,
                    });
                }
                super::super::capture_external_project_update(
                    &inner,
                    first.name(),
                    &owner,
                    &result,
                    super::super::DesktopEditBase {
                        before: before.as_ref(),
                        edit: clip_edit.as_deref(),
                    },
                )
            })
            .flatten();
        // Standalone publication may supply the omitted header. Record the
        // bytes it will write so receipt recovery can verify them after restart.
        let stamped = (changed && self.host.standalone() && inner.project.ocp_version.is_none())
            .then(|| oc_dsl::version::source_for_save(&inner.dsl_source, None).ok())
            .flatten()
            .and_then(|source| crate::project_data::content_sha256_bytes(source.as_bytes()));
        let source = (changed && stamped.is_none())
            .then(|| state::clip_document::EditSource::capture_indexed(&inner))
            .flatten();
        let fallback = (changed && stamped.is_none() && source.is_none())
            .then(|| crate::project_data::content_sha256_bytes(inner.dsl_source.as_bytes()))
            .flatten();
        drop(inner);
        drop(before);
        let saved_content_epoch = stamped.as_ref().map(|_| current.epoch.wrapping_add(1));
        let source_hash = stamped
            .or_else(|| source.and_then(|text| text.source_sha256()))
            .or(fallback);
        let mut reply = json!({
            "ok":true, "code":null, "host": binding.host, "revision":current.revision,
            "content_epoch":current.epoch, "changed":changed, "ui_synced":update.is_none()
        });
        if let Some(id) = journal_entry {
            reply["journal_entry"] = json!(id);
        }
        if let Some(gap) = playback_gap {
            reply["playback_gap_code"] = gap["code"].clone();
            reply["playback_gap"] = gap;
        }

        if !edit && !audition {
            reply["result"] = result;
            return Ok(Delivery::Reply(reply));
        }

        if !changed {
            for entry in entries.iter_mut() {
                entry.changed = false;
            }
        }
        reply["result"] = if audition {
            archive_preview(&result)
        } else {
            result.clone()
        };
        let journaled = if history.is_some() {
            Stage::Pending
        } else {
            Stage::Skipped
        };
        let document = source_hash.map(|source_sha256| DocumentEvidence {
            source_sha256,
            history,
            saved_content_epoch,
        });
        let mut commit = Commit {
            host: binding.host.clone(),
            destination,
            document,
            calls: entries.to_vec(),
            history_entry_id,
            version: current,
            acknowledged: Stage::Pending,
            audition,
            reply,
            journaled,
            persisted: if changed && self.host.standalone() {
                Stage::Pending
            } else {
                Stage::Skipped
            },
            archived: Stage::Pending,
        };
        // The terminal writer keeps the committed document private until its
        // marker is stored. Files, history and notifications follow that point.
        // Audition has no document mutation. Its first durable effect is the
        // archive below. Publish Started with the recoverable commit, and
        // never append a session row if that publication failed.
        #[cfg(test)]
        if audition && let Some(inject) = BEFORE_AUDITION_MARKER.take() {
            inject();
        }
        let published = receipt.commit(commit.clone());
        let recorded = published.is_ok();
        if audition && let Err(error) = published {
            entries[0].status = None;
            return Ok(Delivery::AuditionMarkerFailed(error));
        }
        if edit {
            self.settle_document(binding, &mut commit);
        }
        drop(writing);
        commit.reply["ui_synced"] = json!(update.as_ref().is_none_or(self.notify));
        // End the desktop UI hold immediately after publishing the committed
        // document so slower `.sessions.lock` archival or receipt fsyncs never
        // stall interactive editing or trigger false timeout banners.
        (self.release_ui)();
        self.publish_activity(
            binding,
            &operation,
            current.revision,
            ActivityStatus::Done,
            &commit.calls,
        );
        self.settle_archive(
            binding,
            &operation,
            first.name(),
            &mut commit,
            &mut result,
            false,
        );
        commit.reply["result"] = result;
        Ok(Delivery::Committed {
            commit: Box::new(commit),
            recorded,
        })
    }
}
