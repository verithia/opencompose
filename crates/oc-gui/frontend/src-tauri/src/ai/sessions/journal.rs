//! The append-only transcript journal: one record per model turn, a compaction
//! that replaces the view and a trim that keeps the file under its byte cap.
//! Reads return the conversation a record list adds up to; writes either append
//! whole lines or replace the file after staging the records it keeps.

use super::super::session_state::SessionState;
use super::view;
use super::{
    MESSAGES_FILE, MessageKind, MessageMeta, SessionMeta, canonicalize_media, estimate_tokens,
    is_compaction_summary, message_protocol, newest_pinned_rows, now, tool_results,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::io::{BufRead, Read, Seek, SeekFrom};
use std::path::Path;

/// The record format this build writes.
pub(super) const VERSION: u32 = 1;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(super) enum RecordKind {
    /// Messages appended for one model turn.
    Turn,
    /// Replaces the whole conversation with a summary.
    Compaction,
    /// Replaces the whole conversation with the newest messages that fit.
    Trim,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct Dropped {
    pub from: usize,
    pub to: usize,
}

/// A human goal edit waits outside the message stream until all earlier tool
/// calls have results. Resolution in the same journal record as a rewind or
/// admitted turn makes the edit single-use even if metadata cannot be written.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub(super) enum PendingGoal {
    Queued { state: SessionState },
    Resolved,
}

impl PendingGoal {
    pub(super) fn current<'a>(
        entry: Option<&'a Self>,
        legacy: Option<&'a SessionState>,
    ) -> Option<&'a SessionState> {
        match entry {
            Some(Self::Queued { state }) => Some(state),
            Some(Self::Resolved) => None,
            None => legacy,
        }
        .filter(|state| state.is_person_goal() && state.valid())
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub(super) struct Record {
    pub v: u32,
    pub kind: RecordKind,
    pub at: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dropped: Option<Dropped>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tokens_before: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tokens_after: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub truncated: Option<bool>,
    /// Replacement records carry forward the last entry so indexed reads and
    /// history deletion keep the same queue.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pending_goal: Option<PendingGoal>,
    #[serde(default)]
    pub messages: Vec<Value>,
}

pub(super) fn read_meta(path: &Path) -> Option<SessionMeta> {
    super::lookup::read_meta(path).ok().flatten()
}

pub(super) fn write_meta(dir: &Path, meta: &SessionMeta) -> Result<(), String> {
    let bytes = serde_json::to_vec_pretty(meta).map_err(|error| error.to_string())?;
    crate::private_fs::write_atomic(&dir.join(super::META_FILE), &bytes)
        .map_err(|error| format!("sessions: {error}"))
}

/// The conversation the records add up to, plus how many lines were unreadable.
/// Every turn the file ever recorded, with the compaction records ignored.
/// `read_view` is the conversation the model gets; this is the history the user
/// wrote, so a compacted session can still be inspected in full.
pub fn read_original(dir: &Path) -> Result<(Vec<Value>, u64, u64), String> {
    let path = dir.join(MESSAGES_FILE);
    let file = match std::fs::File::open(&path) {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok((Vec::new(), 0, 0));
        }
        Err(error) => return Err(format!("sessions: {error}")),
    };
    let mut messages = Vec::new();
    let mut compactions = 0;
    let mut skipped = 0;
    for line in std::io::BufReader::new(file).lines() {
        let line = line.map_err(|error| format!("sessions: {error}"))?;
        if line.trim().is_empty() {
            continue;
        }
        match serde_json::from_str::<Record>(&line) {
            Ok(record) => match record.kind {
                RecordKind::Turn => messages.extend(record.messages),
                RecordKind::Compaction => compactions += 1,
                RecordKind::Trim => {}
            },
            Err(_) => skipped += 1,
        }
    }
    canonicalize_media(&mut messages);
    message_protocol::migrate(&mut messages);
    Ok((messages, compactions, skipped))
}

/// A terminal turn is compact. Refuse an oversized record without parsing
/// it or concluding that no prior activity exists.
const MAX_TERMINAL_RECORD_BYTES: usize = 16 * 1024 * 1024;

#[derive(Debug, PartialEq)]
pub(super) enum TerminalLookup {
    Recorded(Value),
    Missing,
    Unconfirmed,
}

pub(super) fn find_terminal_operation(
    dir: &Path,
    operation: &str,
) -> Result<TerminalLookup, String> {
    let path = dir.join(MESSAGES_FILE);
    let file = match oc_audio::bounded_file::open_regular_no_follow(&path) {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok(TerminalLookup::Missing);
        }
        Err(error) => return Err(format!("sessions: {error}")),
    };
    let metadata = file
        .metadata()
        .map_err(|error| format!("sessions: {error}"))?;
    if metadata.len() > super::MAX_SESSION_BYTES {
        return Ok(TerminalLookup::Unconfirmed);
    }
    let mut reader = std::io::BufReader::new((&file).take(metadata.len()));
    let found = find_terminal_record(&mut reader, operation, MAX_TERMINAL_RECORD_BYTES)?;
    let after = file
        .metadata()
        .map_err(|error| format!("sessions: {error}"))?;
    if after.len() != metadata.len() || after.modified().ok() != metadata.modified().ok() {
        return Err("Session transcript changed while checking terminal activity".into());
    }
    if found == TerminalLookup::Missing && reader.get_ref().limit() != 0 {
        return Err("Session transcript ended before its recorded length".into());
    }
    Ok(found)
}

fn find_terminal_record(
    reader: &mut impl BufRead,
    operation: &str,
    limit: usize,
) -> Result<TerminalLookup, String> {
    #[derive(Deserialize)]
    struct Header {
        kind: RecordKind,
    }

    if !crate::project_data::is_sha256(operation) {
        return Err("Invalid terminal operation".into());
    }
    let mut line = Vec::new();
    let mut first_kind = None;
    loop {
        line.clear();
        let read = reader
            .take((limit + 1) as u64)
            .read_until(b'\n', &mut line)
            .map_err(|error| format!("sessions: {error}"))?;
        if read == 0 {
            return Ok(match first_kind {
                // A trim replaces the file. Clear Old History starts the
                // retained file at a compaction. Either can drop activity.
                Some(RecordKind::Trim | RecordKind::Compaction) => TerminalLookup::Unconfirmed,
                _ => TerminalLookup::Missing,
            });
        }
        if line.len() > limit {
            return Ok(TerminalLookup::Unconfirmed);
        }
        if first_kind.is_none() {
            first_kind = serde_json::from_slice::<Header>(&line)
                .ok()
                .map(|header| header.kind);
        }
        if !line
            .windows(operation.len())
            .any(|bytes| bytes == operation.as_bytes())
        {
            continue;
        }
        let Ok(record) = serde_json::from_slice::<Record>(&line) else {
            continue;
        };
        if let Some(mut row) = record.messages.into_iter().find(|row| {
            row["terminal_operation"] == operation
                && matches!(
                    message_protocol::kind(row),
                    Some(MessageKind::HostNotice | MessageKind::Audition)
                )
        }) {
            canonicalize_media(std::slice::from_mut(&mut row));
            return Ok(TerminalLookup::Recorded(row));
        }
    }
}

#[cfg(test)]
mod terminal_lookup_tests {
    use super::*;

    #[test]
    fn terminal_lookup_stops_on_oversized_records_and_repairs_only_the_matching_row() {
        let operation = "a".repeat(64);
        let mut row = json!({"role":"user","content":"activity","terminal_operation":operation});
        message_protocol::tag(&mut row, MessageMeta::new(MessageKind::HostNotice));
        let record =
            serde_json::to_string(&super::super::turn_record("stamp", vec![row.clone()])).unwrap();
        let log = format!("unrelated\n{record}\n{}", "z".repeat(4096));
        let found = find_terminal_record(&mut log.as_bytes(), &operation, 1024).unwrap();
        assert_eq!(found, TerminalLookup::Recorded(row));
        let log = format!("{}\n{record}", "z".repeat(4096));
        assert_eq!(
            find_terminal_record(&mut log.as_bytes(), &operation, 1024).unwrap(),
            TerminalLookup::Unconfirmed
        );
    }
}

/// The metadata of one session directory, for callers that only need its name
/// and size. `None` when the directory is not a session this build can read.
pub fn read_meta_for_storage(dir: &Path) -> Option<SessionMeta> {
    read_meta(&dir.join(super::META_FILE))
}

pub(super) fn read_view(dir: &Path) -> Result<(Vec<Value>, u64), String> {
    read_current(dir).map(|current| (current.messages, current.skipped))
}

/// The repaired view with what the read learned about the file.
pub(super) fn read_current(dir: &Path) -> Result<view::Tail, String> {
    let mut current = view::read_tail(dir)?;
    let view = &mut current.messages;
    canonicalize_media(view);
    message_protocol::migrate(view);
    super::turns::repair_pairing(view);
    Ok(current)
}

/// Every record in order. Unlike [`read_view`] this keeps the compaction and
/// trim records, so a rewrite can decide what to keep.
pub(super) fn read_records(dir: &Path) -> Result<Vec<Record>, String> {
    let path = dir.join(MESSAGES_FILE);
    let file = match std::fs::File::open(&path) {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(format!("sessions: {error}")),
    };
    let mut records = Vec::new();
    for line in std::io::BufReader::new(file).lines() {
        let line = line.map_err(|error| format!("sessions: {error}"))?;
        if line.trim().is_empty() {
            continue;
        }
        if let Ok(record) = serde_json::from_str::<Record>(&line) {
            records.push(record);
        }
    }
    Ok(records)
}

/// The record indices of every compaction, oldest first.
pub(super) fn compaction_indices(records: &[Record]) -> Vec<usize> {
    records
        .iter()
        .enumerate()
        .filter(|(_, record)| record.kind == RecordKind::Compaction)
        .map(|(index, _)| index)
        .collect()
}

pub(super) fn write_records(dir: &Path, records: &[Record]) -> Result<(), String> {
    // The index points into the file this replaces; without it the next read
    // scans the new file and indexes it.
    view::forget(dir)?;
    let mut bytes = Vec::new();
    for record in records {
        bytes.extend(
            serde_json::to_vec(record)
                .map_err(|error| format!("sessions: {error}"))?
                .as_slice(),
        );
        bytes.push(b'\n');
    }
    crate::private_fs::write_atomic(&dir.join(MESSAGES_FILE), &bytes)
        .map_err(|error| format!("sessions: {error}"))
}

/// What an append did to the saved view.
#[must_use = "count the tokens of the view the append left"]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum AppendOutcome {
    /// The records joined the existing view.
    Appended,
    /// The cap replaced the view with its newest rows; the caller counts these.
    Trimmed { tokens_after: u64 },
}

impl AppendOutcome {
    /// The token count of the view the append left, from the caller's view
    /// after it added the same records.
    pub(super) fn kept_tokens(self, view: &[Value]) -> u64 {
        match self {
            Self::Appended => estimate_tokens(view),
            Self::Trimmed { tokens_after } => tokens_after,
        }
    }
}

/// Appends records as lines, keeping the file under [`MAX_SESSION_BYTES`]. An
/// append that would exceed the cap first replaces the conversation with a
/// `trim` record that states what it dropped.
#[cfg(test)]
pub(super) fn append_records(dir: &Path, records: &[Record]) -> Result<AppendOutcome, String> {
    append_records_under(dir, records, super::MAX_SESSION_BYTES)
}

/// The cap is a parameter so the trimming path is testable without writing a
/// gigabyte.
pub(super) fn append_records_under(
    dir: &Path,
    records: &[Record],
    cap: u64,
) -> Result<AppendOutcome, String> {
    let path = dir.join(MESSAGES_FILE);
    let mut bytes = Vec::new();
    let (current, needs_newline) =
        append_position(&path).map_err(|error| format!("sessions: {error}"))?;
    if needs_newline {
        // A stopped append may leave an incomplete line. Separate it from
        // the next record, preserving any valid record at the old EOF.
        bytes.push(b'\n');
    }
    for record in records {
        bytes.extend(
            serde_json::to_vec(record)
                .map_err(|error| format!("sessions: {error}"))?
                .as_slice(),
        );
        bytes.push(b'\n');
    }
    if current + bytes.len() as u64 <= cap {
        crate::private_fs::append_private(&path, &bytes)
            .map_err(|error| format!("sessions: {error}"))?;
        return Ok(AppendOutcome::Appended);
    }
    let mut current = read_current(dir)?;
    for record in records {
        if let Some(entry) = &record.pending_goal {
            current.pending_goal = Some(entry.clone());
        }
        match record.kind {
            RecordKind::Turn => current.messages.extend(record.messages.clone()),
            RecordKind::Compaction | RecordKind::Trim => current.messages = record.messages.clone(),
        }
    }
    let mut view = current.messages;
    super::turns::repair_pairing(&mut view);
    let kept = newest_that_fit(&view, cap / 2);
    if !super::summary::preserves_round_deliveries(&view, &kept) {
        return Err(format!(
            "This write would exceed the {cap}-byte session limit and trimming would remove media, a related tool result or an unresolved outcome. Check outstanding writes before compacting the conversation or starting a new session."
        ));
    }
    if kept.is_empty() {
        return Err("This turn is larger than a session may hold.".into());
    }
    let mut note = json!({
        "role": "user",
        "content": format!(
            "Earlier messages of this session were dropped to keep it under {} bytes. \
             Messages {}..{} are gone; the conversation resumes below.",
            cap,
            view.len() - kept.len(),
            view.len()
        )
    });
    message_protocol::tag(&mut note, MessageMeta::new(MessageKind::HostNotice));
    let mut messages = vec![note];
    messages.extend(kept);
    let tokens_after = estimate_tokens(&messages);
    let trim = Record {
        v: VERSION,
        kind: RecordKind::Trim,
        at: now(),
        dropped: Some(Dropped {
            from: 0,
            to: view.len() - messages.len() + 1,
        }),
        tokens_before: Some(estimate_tokens(&view)),
        tokens_after: Some(tokens_after),
        truncated: Some(true),
        pending_goal: current.pending_goal,
        messages,
    };
    write_records(dir, &[trim])?;
    // The rows the trim dropped were the only owners of their results.
    tool_results::collect(dir);
    Ok(AppendOutcome::Trimmed { tokens_after })
}

fn append_position(path: &Path) -> std::io::Result<(u64, bool)> {
    let mut file = match oc_audio::bounded_file::open_regular_no_follow(path) {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok((0, false)),
        Err(error) => return Err(error),
    };
    let len = file.metadata()?.len();
    if len == 0 {
        return Ok((0, false));
    }
    file.seek(SeekFrom::End(-1))?;
    let mut last = [0];
    file.read_exact(&mut last)?;
    Ok((len, last != [b'\n']))
}

/// The newest messages of a conversation that fit in `budget` bytes, in order.
/// The latest compaction summary leads them when the cut fell after it: it
/// holds the standing intent and the decisions the dropped turns made.
pub(super) fn newest_that_fit(view: &[Value], budget: u64) -> Vec<Value> {
    let size_of = |message: &Value| {
        serde_json::to_vec(message)
            .map(|bytes| bytes.len())
            .unwrap_or(0) as u64
            + 1
    };
    let summary = view.iter().rposition(is_compaction_summary);
    let pinned = newest_pinned_rows(view);
    let reserved = summary.map_or(0, |index| size_of(&view[index]))
        + pinned.iter().map(|(_, row)| size_of(row)).sum::<u64>();
    let mut kept: Vec<Value> = Vec::new();
    let mut used = 0u64;
    for message in view.iter().rev() {
        let size = size_of(message);
        if used + size + reserved > budget && !kept.is_empty() {
            break;
        }
        used += size;
        kept.push(message.clone());
    }
    kept.reverse();
    // A cut inside a round can keep results whose call fell off the front;
    // dropping them keeps the conversation one every later append accepts.
    while !kept.is_empty() && super::turns::check_pairing(&kept).is_err() {
        kept.remove(0);
    }
    // The summary and the pinned notices are user rows, so they open no call
    // and answer none: in front of a well-paired tail the conversation stays
    // well paired.
    let dropped = view.len() - kept.len();
    if !kept.is_empty() {
        let mut front = Vec::new();
        if let Some(index) = summary
            && dropped > index
        {
            front.push(view[index].clone());
        }
        front.extend(
            pinned
                .into_iter()
                .filter(|(index, _)| dropped > *index)
                .map(|(_, row)| row),
        );
        if !front.is_empty() {
            front.extend(kept);
            return front;
        }
    }
    kept
}
