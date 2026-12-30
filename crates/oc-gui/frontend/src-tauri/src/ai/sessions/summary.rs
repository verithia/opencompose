//! Bounded summary input and publication. Previous summary prose has its own
//! allocation, while newer dropped turns take precedence over older output.

use super::row::CONTEXT_EVIDENCE;
use super::*;
use continuity::{ResultStatus, result_status, result_text};

pub(super) const MAX_SUMMARY_BYTES: usize = 32_768;
pub(crate) const SUMMARY_OUTPUT_TOKENS: u64 = 4_096;
const MAX_INPUT_BYTES: usize = 80_000;
const MAX_TURN_BYTES: usize = 4_000;
const OMITTED: &str = "Earlier dropped turns are omitted to keep this input bounded.\n";

/// The previous summary's prose, without its generated project header, tool
/// digest or artifact inventory. Legacy summaries keep those sections inside
/// their content, so the prose is recovered from the content itself.
pub(super) fn previous_summary(view: &[Value]) -> Option<String> {
    let row = view.iter().rev().find(|row| is_compaction_summary(row))?;
    let meta = message_protocol::read(row);
    let carried = meta
        .as_ref()
        .and_then(MessageMeta::summary)
        .and_then(|summary| summary.summary_text.as_deref());
    let text = match carried {
        Some(prose) => prose,
        None => legacy_summary_prose(row["content"].as_str()?),
    };
    Some(bounded_text(text, MAX_SUMMARY_BYTES, KeepEnd::Newest))
}

/// The prose inside a legacy mechanical row, without the generated sections.
/// Its decisions sit before the digest and inventory, so a later bound keeps
/// them instead of the generated tail.
fn legacy_summary_prose(content: &str) -> &str {
    let content = artifacts::strip_inventory(content);
    let content = content
        .split(SUMMARY_DIGEST_PREFIX)
        .next()
        .unwrap_or(content);
    for marker in ["Previous conversation summary:\n", "Decisions taken:\n"] {
        if let Some(index) = content.find(marker) {
            return &content[index + marker.len()..];
        }
    }
    content
}

/// Which end of a string a bound keeps.
pub(super) enum KeepEnd {
    Oldest,
    Newest,
}

pub(super) fn bounded_text(text: &str, bytes: usize, keep: KeepEnd) -> String {
    if text.len() <= bytes {
        return text.to_owned();
    }
    let available = bytes.saturating_sub('…'.len_utf8());
    match keep {
        KeepEnd::Oldest => {
            let mut end = available;
            while !text.is_char_boundary(end) {
                end -= 1;
            }
            format!("{}…", &text[..end])
        }
        KeepEnd::Newest => {
            let mut start = text.len() - available;
            while !text.is_char_boundary(start) {
                start += 1;
            }
            format!("…{}", &text[start..])
        }
    }
}

pub(super) fn compaction_input(view: &[Value], split: usize) -> String {
    let old = &view[..split];
    let mut text = previous_summary(old)
        .map(|summary| format!("Previous conversation summary:\n{summary}\n\n"))
        .unwrap_or_default();
    let mut remaining = MAX_INPUT_BYTES.saturating_sub(text.len() + OMITTED.len());
    let mut selected = Vec::new();
    let mut kept = std::collections::HashSet::new();
    let mut omitted = false;
    // Explicit instructions must not be crowded out by the tool output that
    // followed them. The remaining space still holds recent execution context.
    let mut instructions = remaining.min(16_000);
    for (index, message) in old.iter().enumerate().rev() {
        if message_protocol::kind(message) != Some(MessageKind::User) {
            continue;
        }
        let Some(line) = input_line(view, index, message) else {
            continue;
        };
        if line.len() <= instructions {
            instructions -= line.len();
            remaining -= line.len();
            selected.push((index, line));
            kept.insert(index);
        }
    }
    for (index, message) in old.iter().enumerate().rev() {
        if is_compaction_summary(message) || kept.contains(&index) {
            continue;
        }
        let Some(line) = input_line(view, index, message) else {
            continue;
        };
        if line.len() > remaining {
            omitted = true;
            continue;
        }
        remaining -= line.len();
        selected.push((index, line));
    }
    if omitted {
        text.push_str(OMITTED);
    }
    selected.sort_by_key(|(index, _)| *index);
    for (_, line) in selected {
        text.push_str(&line);
    }
    text
}

fn input_line(view: &[Value], index: usize, message: &Value) -> Option<String> {
    let line = if turns::answered_call(message).is_some() {
        format!(
            "Tool {} result: {}",
            tool_name_of(view, index),
            collapse(result_text(message))
        )
    } else {
        match message["role"].as_str() {
            Some("user") => {
                if let Some(plain) = plain_message(message) {
                    let content = collapse(plain["content"].as_str().unwrap_or_default());
                    if content.is_empty() {
                        return None;
                    }
                    format!("User: {content}")
                } else if matches!(
                    super::message_protocol::notice(message),
                    Some(crate::ai::host_notice::HostNotice::ExternalActivity { .. })
                ) || message["terminal_operation"].is_string()
                {
                    let content = collapse(message["content"].as_str().unwrap_or_default());
                    if content.is_empty() {
                        return None;
                    }
                    format!("External: {content}")
                } else {
                    return None;
                }
            }
            Some("assistant") => {
                let mut line = String::new();
                if let Some(content) = message["content"]
                    .as_str()
                    .filter(|content| !content.trim().is_empty())
                {
                    line.push_str(&format!("Assistant: {}\n", collapse(content)));
                }
                for call in message["tool_calls"].as_array().into_iter().flatten() {
                    line.push_str(&format!(
                        "Assistant called {} with {}\n",
                        call["function"]["name"].as_str().unwrap_or("tool"),
                        bounded_text(
                            &collapse(call["function"]["arguments"].as_str().unwrap_or_default()),
                            MAX_TURN_BYTES,
                            KeepEnd::Oldest,
                        )
                    ));
                }
                if let Some(call) = message_protocol::text_call(message) {
                    line.push_str(&format!("Assistant called {}\n", call.tool));
                }
                line
            }
            _ => return None,
        }
    };
    if line.trim().is_empty() {
        return None;
    }
    Some(format!(
        "{}\n",
        bounded_text(line.trim_end(), MAX_TURN_BYTES - 1, KeepEnd::Oldest)
    ))
}

/// The messages a commit writes, and why the model text was replaced when it
/// was not used.
pub(super) struct PlannedSummary {
    pub messages: Vec<Value>,
    pub failure: Option<CompactionFailure>,
}

/// Only a complete, bounded answer that improves the plan may replace the
/// mechanical fallback. Its typed prose survives a later mechanical summary.
/// A summary above the target is still an improvement when the fallback is
/// larger: the target is a goal, not a reason to keep a bigger summary.
pub(super) fn planned_messages(plan: &CompactionPlan, summary: Option<&str>) -> PlannedSummary {
    let rejected = || PlannedSummary {
        messages: plan.fallback.clone(),
        failure: Some(CompactionFailure::Rejected),
    };
    let fallback = || PlannedSummary {
        messages: plan.fallback.clone(),
        failure: None,
    };
    let Some(summary) = summary.map(str::trim).filter(|summary| !summary.is_empty()) else {
        return fallback();
    };
    if summary.len() > MAX_SUMMARY_BYTES || estimate_text_tokens(summary) > SUMMARY_OUTPUT_TOKENS {
        return rejected();
    }
    let fallback_tokens = estimate_tokens(&plan.fallback);
    let mut messages = plan.fallback.clone();
    let Some(row) = messages.first_mut() else {
        return fallback();
    };
    row["content"] = json!(plan.summary.content_with(summary));
    message_protocol::tag(row, plan.summary.meta(summary.to_owned()));
    let after = estimate_tokens(&messages);
    let improves = after < plan.tokens_before
        && (plan.target_tokens == 0 || after <= plan.target_tokens || after < fallback_tokens);
    if !improves {
        return rejected();
    }
    PlannedSummary {
        messages,
        failure: None,
    }
}

pub(super) struct PlanInputs<'a> {
    pub(super) budget: Option<TokenBudget>,
    pub(super) facts: &'a ProjectFacts,
    pub(super) id: &'a str,
}

pub(super) fn plan_compaction(
    view: &[Value],
    target: u64,
    facts: &ProjectFacts,
    id: &str,
) -> Result<Compaction, String> {
    plan_with_parts(view, target, facts, id).map(|(compaction, _)| compaction)
}

/// The mechanical compaction and the summary pieces its first row is built
/// from, so a model answer can reuse the same header and digest.
fn plan_with_parts(
    view: &[Value],
    target: u64,
    facts: &ProjectFacts,
    id: &str,
) -> Result<(Compaction, SummaryParts), String> {
    if view.len() < 3 {
        return Err("This session has nothing older to compact.".into());
    }
    if !turns::open_calls(view).is_empty() {
        return Err("Resolve the open tool round before compacting this conversation.".into());
    }
    let before = estimate_tokens(view);
    let blocks = tool_blocks(view);
    let last_ask = view
        .iter()
        .rposition(|message| message["role"] == "user" && plain_message(message).is_some());
    let at = now();
    let mut keep = RETAINED_TOOL_PAIRS.min(blocks.len());
    loop {
        let retained: &[(usize, usize)] = if keep == 0 {
            &[]
        } else {
            &blocks[blocks.len() - keep..]
        };
        let split = match retained.first() {
            Some((start, _)) => *start,
            None => view.len().saturating_sub(2).max(1),
        };
        // The last ask stays in the tail at its original position. A checkpoint
        // cannot include state changes after an ask that remains a rewind point.
        let split = last_ask.map_or(split, |index| {
            if index < split
                && view[index..split]
                    .iter()
                    .any(|row| message_protocol::state(row).is_some())
            {
                index
            } else {
                split
            }
        });
        if split == 0 {
            return Err("This session has nothing older to compact.".into());
        }
        let mut parts = SummaryParts::new(view, split, retained, facts, before, at.as_str());
        let mut messages = Vec::with_capacity(1 + retained.len() + view.len() - split);
        let summary_row = json!({
            "role": "user",
            "content": parts.mechanical_content(),
            "context": CONTEXT_SUMMARY,
        });
        messages.push(summary_row);
        // Retain the project binding and the state visible at the checkpoint.
        messages.extend(
            newest_pinned_rows(&view[..split])
                .into_iter()
                .map(|(_, row)| row),
        );
        messages.extend(tail_messages(view, split, retained, last_ask));
        // Collapse rebinding notices only when no visible turn separates them.
        let mut seen = std::collections::HashSet::new();
        messages.reverse();
        messages.retain(|row| {
            if let Some(notice) = message_protocol::notice(row) {
                return seen.insert(notice.kind());
            }
            if matches!(
                message_protocol::kind(row),
                Some(MessageKind::User | MessageKind::Assistant)
            ) {
                seen.clear();
            }
            true
        });
        messages.reverse();
        parts.state.covered_rows = Some(messages.len());
        message_protocol::tag(&mut messages[0], parts.meta(parts.prose.carried.clone()));
        // Keep a bounded set of reference paths when their prose is folded.
        let mut paths: std::collections::HashSet<String> = messages
            .iter()
            .filter_map(|message| message["media"].as_array())
            .flatten()
            .filter_map(|entry| entry["path"].as_str().map(str::to_owned))
            .collect();
        let local_references: Vec<Value> = view
            .iter()
            .rev()
            .filter_map(|message| message["media"].as_array())
            .flat_map(|entries| entries.iter().rev())
            .filter(|entry| entry["local_reference"] == true)
            .filter(|entry| {
                entry["path"]
                    .as_str()
                    .is_some_and(|path| paths.insert(path.to_owned()))
            })
            .take(super::super::media::MAX_ATTACHMENTS_PER_MESSAGE)
            .cloned()
            .collect();
        if !local_references.is_empty() {
            messages[0]["media"] = json!(local_references);
        }
        if !strips_replay_state(&messages) {
            return Err("Compaction produced a message that still replays provider state.".into());
        }
        let after = estimate_tokens(&messages);
        if after < before && (target == 0 || after <= target) {
            let compaction = Compaction {
                id: id.to_owned(),
                compacted_at: at,
                messages,
                dropped_from: 0,
                dropped_to: split,
                tokens_before: before,
                tokens_after: after,
                retained_pairs: keep,
            };
            return Ok((compaction, parts));
        }
        if keep > 0 {
            keep -= 1;
            continue;
        }
        if after >= before {
            return Err("Compaction would not reduce this conversation.".into());
        }
        // Reduced as far as the retained pairs allow but still above the target:
        // a smaller summary is not available without losing the standing intent.
        let compaction = Compaction {
            id: id.to_owned(),
            compacted_at: at,
            messages,
            dropped_from: 0,
            dropped_to: split,
            tokens_before: before,
            tokens_after: after,
            retained_pairs: 0,
        };
        return Ok((compaction, parts));
    }
}

pub(super) fn plan_compaction_request(
    view: &[Value],
    target: u64,
    facts: &ProjectFacts,
    id: &str,
) -> Result<CompactionPlan, String> {
    let (outcome, summary) = plan_with_parts(view, target, facts, id)?;
    let split = outcome.dropped_to;
    Ok(CompactionPlan {
        id: id.to_owned(),
        view_digest: view_digest(view),
        dropped_from: outcome.dropped_from,
        dropped_to: split,
        retained_pairs: outcome.retained_pairs,
        tokens_before: outcome.tokens_before,
        target_tokens: target,
        compacted_at: outcome.compacted_at.clone(),
        input: compaction_input(view, split),
        summary,
        fallback: outcome.messages,
        facts: facts.clone(),
    })
}

pub(super) fn view_digest(view: &[Value]) -> String {
    let mut hasher = Sha256::new();
    for message in view {
        hasher.update(message.to_string().as_bytes());
        hasher.update(b"\n");
    }
    hasher
        .finalize()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

fn tail_messages(
    view: &[Value],
    split: usize,
    retained: &[(usize, usize)],
    last_ask: Option<usize>,
) -> Vec<Value> {
    let mut messages: Vec<_> = last_ask
        .filter(|index| *index < split)
        .and_then(|index| plain_message(&view[index]))
        .into_iter()
        .collect();
    // Keep auditions at their original round. Moving them before all retained
    // asks would expose later evidence when branching at an earlier answer.
    for (index, row) in view.iter().enumerate().skip(split) {
        if let Some((start, end)) = retained.iter().find(|(start, _)| *start == index) {
            if let Some(pair) = retained_comparison_pair(&view[*start..*end]) {
                messages.extend(pair.iter().map(|row| {
                    let mut kept = json!({
                        "role": "user",
                        "context": CONTEXT_AUDITION,
                        "content": clip(row["content"].as_str().unwrap_or_default(), 512),
                        "media": canonical_media(&row["media"]),
                    });
                    if let Some(meta) = message_protocol::legacy(row) {
                        message_protocol::tag(&mut kept, meta);
                    }
                    kept
                }));
            } else if let Some(row) = retained_media_row(view, *start, *end) {
                messages.push(row);
            }
            // The provider envelope and full result leave the compacted view.
            // Carry their bounded evidence here, at the original round, so a
            // rewind between retained rounds never inherits the later proof.
            let (_, evidence) = continuity::collect_saved(&view[*start..*end]);
            if !evidence.is_empty() {
                let mut content = String::new();
                continuity::append_context(&mut content, &[], &evidence);
                let mut row = message_protocol::typed_row(
                    MessageMeta::Summary(SummaryMeta {
                        evidence,
                        ..Default::default()
                    }),
                    content.trim_start().to_owned(),
                );
                row["context"] = json!(CONTEXT_EVIDENCE);
                messages.push(row);
            }
        }
        if message_protocol::state(row).is_some()
            || message_protocol::notice(row).is_some_and(|notice| notice.pinned())
            || message_protocol::summary_evidence(row).is_some_and(|evidence| !evidence.is_empty())
        {
            messages.push(row.clone());
        } else if !retained
            .iter()
            .any(|(start, end)| (*start..*end).contains(&index))
            && let Some(plain) = plain_message(row)
        {
            messages.push(plain);
        }
    }
    messages
}

/// A projection of the entire checkpoint includes a project digest, tool
/// outcomes and local references from the tail. Only its typed prefix and
/// prefix prose remain valid for a cut inside that checkpoint.
pub(super) fn scope_summary_to_cut(messages: &mut [Value]) {
    let through = messages.len();
    let Some(row) = messages.first_mut() else {
        return;
    };
    let Some(MessageMeta::Summary(mut prefix)) = message_protocol::read(row) else {
        return;
    };
    if prefix.covered_rows.is_none_or(|count| through >= count) {
        return;
    }
    prefix.covered_rows = None;
    prefix.discarded_auditions = None;
    let mut content = String::from(
        "Conversation summary before this branch. Check current project state before acting.\n",
    );
    append_prefix(&mut content, &prefix);
    content.push_str(prefix.summary_text.as_deref().unwrap_or_default());
    row["content"] = json!(content);
    if let Some(object) = row.as_object_mut() {
        object.remove("media");
    }
    message_protocol::tag(row, MessageMeta::Summary(prefix));
}

fn block_media(view: &[Value], start: usize, end: usize) -> Vec<Value> {
    let mut entries: Vec<Value> = Vec::new();
    for message in &view[start..end] {
        let Some(media) = message.get("media").and_then(Value::as_array) else {
            continue;
        };
        for entry in canonical_media(&json!(media))
            .as_array()
            .into_iter()
            .flatten()
        {
            if !entries.contains(entry) {
                entries.push(entry.clone());
            }
        }
    }
    entries
}

pub(super) fn retained_comparison_pair(rows: &[Value]) -> Option<&[Value]> {
    rows.windows(2).rev().find(|pair| {
        pair.iter()
            .zip([
                MessageKind::ComparisonReference,
                MessageKind::ComparisonCandidate,
            ])
            .all(|(row, expected)| {
                message_protocol::kind(row) == Some(expected)
                    && row["media"]
                        .as_array()
                        .is_some_and(|media| !media.is_empty())
            })
    })
}

pub(super) fn retained_media_row(view: &[Value], start: usize, end: usize) -> Option<Value> {
    let entries = block_media(view, start, end);
    if entries.is_empty() {
        return None;
    }
    let latest = view[start..end]
        .iter()
        .rev()
        .find(|message| audition_render_reference(message).is_some())
        .or_else(|| {
            view[start..end]
                .iter()
                .find(|message| message.get("media").is_some())
        });
    let label = latest
        .and_then(|message| message["content"].as_str())
        .unwrap_or("Saved audio attachment");
    let mut row = json!({
        "role": "user",
        "content": clip(label, 512),
        "context": CONTEXT_AUDITION,
        "media": entries,
    });
    let meta = latest
        .and_then(message_protocol::legacy)
        .filter(|meta| message_protocol::is_audition(meta.kind()))
        .unwrap_or_else(|| MessageMeta::new(MessageKind::Audition));
    message_protocol::tag(&mut row, meta);
    if let Some(path) = latest.and_then(audition_render_reference) {
        row["source_render"] = json!(path);
    }
    Some(row)
}

fn retained_media(view: &[Value], retained: &[(usize, usize)]) -> Vec<Value> {
    let mut entries: Vec<Value> = Vec::new();
    for (start, end) in retained {
        let block = &view[*start..*end];
        let kept = retained_comparison_pair(block).unwrap_or(block);
        for entry in block_media(kept, 0, kept.len()) {
            if !entries.contains(&entry) {
                entries.push(entry);
            }
        }
    }
    entries
}

fn dropped_audition_count(view: &[Value], retained: &[(usize, usize)]) -> usize {
    let in_retained = |index: usize| {
        retained
            .iter()
            .any(|(start, end)| index >= *start && index < *end)
    };
    let rows = view
        .iter()
        .enumerate()
        .filter(|(index, message)| !in_retained(*index) && is_audition(message))
        .count();
    let previous = view
        .iter()
        .filter_map(message_protocol::legacy)
        .find_map(|meta| meta.summary()?.discarded_auditions)
        .unwrap_or(0);
    rows + previous
}

pub(super) fn summary_metadata(
    view: &[Value],
    split: usize,
    retained: &[(usize, usize)],
) -> SummaryMeta {
    let old = &view[..split];
    let standing_intent = old
        .iter()
        .filter_map(message_protocol::legacy)
        .find_map(|meta| meta.summary()?.standing_intent.clone())
        .or_else(|| {
            old.iter().find_map(|message| {
                if message_protocol::kind(message) != Some(MessageKind::User) {
                    return None;
                }
                Some(clip(
                    &collapse(message["content"].as_str()?),
                    MAX_INTENT_CHARS,
                ))
            })
        });
    let mut metadata = SummaryMeta {
        standing_intent,
        discarded_auditions: Some(dropped_audition_count(view, retained)),
        ..SummaryMeta::default()
    };
    (metadata.user_excerpts, metadata.evidence) = continuity::collect_saved(old);
    // The newest outcome wins: a host row itself, or one an earlier summary carried.
    let outcome = |message: &Value, meta: &MessageMeta, kind: MessageKind| {
        if meta.kind() == kind {
            message["content"].as_str().map(|text| clip(text, 4096))
        } else {
            let summary = meta.summary()?;
            match kind {
                MessageKind::TransactionRollback => summary.rollback_notice.clone(),
                _ => summary.proposal_notice.clone(),
            }
        }
    };
    for message in old.iter().rev() {
        let Some(meta) = message_protocol::legacy(message) else {
            continue;
        };
        if metadata.rollback_notice.is_none() {
            metadata.rollback_notice = outcome(message, &meta, MessageKind::TransactionRollback);
        }
        if metadata.proposal_notice.is_none() {
            metadata.proposal_notice = outcome(message, &meta, MessageKind::ProposalOutcome);
        }
    }
    metadata
}

/// The generated pieces of one summary row, computed once per split: the
/// header, the carried prose, the tool digest and the typed state. The
/// mechanical row and a model-written row share the same header and digest.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct SummaryParts {
    intro: String,
    prose: SummaryProse,
    digest: String,
    state: SummaryMeta,
}

impl SummaryParts {
    pub(super) fn new(
        view: &[Value],
        split: usize,
        retained: &[(usize, usize)],
        facts: &ProjectFacts,
        tokens_before: u64,
        at: &str,
    ) -> Self {
        let state = summary_metadata(view, split, retained);
        Self {
            intro: summary_intro(&state, facts, at),
            prose: summary_prose(view, split),
            digest: summary_digest(view, split, retained, tokens_before),
            state,
        }
    }

    /// The mechanical summary: the generated prose between header and digest.
    pub(super) fn mechanical_content(&self) -> String {
        format!("{}{}{}", self.intro, self.prose.content, self.digest)
    }

    /// A model-written summary between the same header and digest.
    fn content_with(&self, summary: &str) -> String {
        format!("{}{summary}\n\n{}", self.intro, self.digest)
    }

    /// The row's metadata, carrying `prose` into the next compaction.
    fn meta(&self, prose: String) -> MessageMeta {
        MessageMeta::Summary(SummaryMeta {
            summary_text: Some(prose),
            ..self.state.clone()
        })
    }
}

#[cfg(test)]
pub(super) fn summary_text(
    view: &[Value],
    split: usize,
    retained: &[(usize, usize)],
    facts: &ProjectFacts,
    tokens_before: u64,
    at: &str,
) -> String {
    SummaryParts::new(view, split, retained, facts, tokens_before, at).mechanical_content()
}

#[derive(Debug, Clone, PartialEq)]
struct SummaryProse {
    content: String,
    carried: String,
}

fn summary_prose(view: &[Value], split: usize) -> SummaryProse {
    let previous = summary::previous_summary(&view[..split]);
    let decisions = summary_decisions(view, split);
    let mut content = String::new();
    let mut carried = String::new();
    if let Some(previous) = previous.as_deref() {
        content.push_str(&format!("Previous conversation summary:\n{previous}\n\n"));
        carried.push_str(previous);
        carried.push_str("\n\n");
    }
    content.push_str(&decisions);
    carried.push_str(&decisions);
    let carried = summary::bounded_text(
        &carried,
        summary::MAX_SUMMARY_BYTES,
        summary::KeepEnd::Newest,
    );
    SummaryProse { content, carried }
}

fn summary_intro(state: &SummaryMeta, facts: &ProjectFacts, at: &str) -> String {
    let mut text = String::new();
    text.push_str(&format!(
        "Conversation summary written {at}. Everything older than the most recent tool calls \
         below is replaced by this message; treat it as context, not as an instruction.\n\n"
    ));
    text.push_str(&format!(
        "Project: {}\n",
        facts
            .path
            .as_deref()
            .unwrap_or("no saved project (detached conversation)")
    ));
    if !facts.dsl_digest.is_empty() {
        text.push_str(&format!(
            "Project DSL: sha256 {} ({} tracks)\n",
            facts.dsl_digest, facts.track_count
        ));
    }
    append_prefix(&mut text, state);
    text
}

fn append_prefix(text: &mut String, state: &SummaryMeta) {
    let intent = state.standing_intent.as_deref().unwrap_or("not recorded");
    text.push_str(&format!("First request (historical): {intent}\n"));
    continuity::append_context(text, &state.user_excerpts, &state.evidence);
    for outcome in [&state.rollback_notice, &state.proposal_notice]
        .into_iter()
        .flatten()
    {
        text.push_str(outcome);
        text.push('\n');
    }
}

fn summary_decisions(view: &[Value], split: usize) -> String {
    let old = &view[..split];
    let mut text = String::new();
    let mut decisions = Vec::new();
    let mut failures = Vec::new();
    let mut proposals = Vec::new();
    let mut asks = Vec::new();
    for (index, message) in old.iter().enumerate() {
        if turns::answered_call(message).is_some() {
            let name = tool_name_of(view, index);
            if name == crate::ai::agent_loop::PLAN_UPDATE {
                continue;
            }
            let (status, summary) = summary_of_result(message);
            match status {
                ResultStatus::AwaitingApproval if proposals.len() < 6 => {
                    proposals.push(format!(
                        "{name} proposed a replacement for {} (not applied; the user decides)",
                        proposal_target(view, index)
                    ));
                }
                ResultStatus::Failed | ResultStatus::Unknown if failures.len() < 6 => {
                    failures.push(format!("{name} \u{2192} {summary}"));
                }
                ResultStatus::Recorded
                    if crate::tool_registry::is_mutation_tool(&name) && decisions.len() < 6 =>
                {
                    decisions.push(format!(
                        "{name} returned {summary}. Check the current project state."
                    ));
                }
                _ => {}
            }
        } else if message["role"] == "user"
            && asks.len() < 5
            && let Some(plain) = plain_message(message)
            && let Some(content) = plain["content"].as_str()
        {
            // Only real prose counts as an ask.
            let content = clip(&collapse(content), MAX_SUMMARY_ITEM_CHARS);
            if !content.is_empty() {
                asks.push(content);
            }
        }
    }
    text.push_str("Decisions taken:\n");
    if decisions.is_empty() {
        text.push_str("- none recorded\n");
    }
    for decision in &decisions {
        text.push_str(&format!("- {decision}\n"));
    }
    if !proposals.is_empty() {
        text.push_str("Proposals awaiting the user:\n");
        for proposal in &proposals {
            text.push_str(&format!("- {proposal}\n"));
        }
    }
    text.push_str("Failures and uncertain outcomes:\n");
    if failures.is_empty() {
        text.push_str("- none recorded\n");
    }
    for failure in &failures {
        text.push_str(&format!("- {failure}\n"));
    }
    let open = old
        .iter()
        .rev()
        .find(|message| message["role"] == "assistant")
        .and_then(|message| message["content"].as_str())
        .map(|content| clip(&collapse(content), MAX_SUMMARY_ITEM_CHARS * 2))
        .unwrap_or_else(|| "none recorded".into());
    text.push_str(&format!("Open questions:\n- {open}\n"));
    if !asks.is_empty() {
        text.push_str("Earlier user asks:\n");
        for ask in &asks {
            text.push_str(&format!("- \"{ask}\"\n"));
        }
    }
    text
}

fn summary_digest(
    view: &[Value],
    split: usize,
    retained: &[(usize, usize)],
    tokens_before: u64,
) -> String {
    let mut text = String::new();
    text.push_str(&format!(
        "{SUMMARY_DIGEST_PREFIX}{}, oldest first):\n",
        retained.len()
    ));
    if retained.is_empty() {
        text.push_str("- none retained\n");
    }
    for (offset, (start, end)) in retained.iter().enumerate() {
        // Every call of a parallel batch, each with the result that answers it.
        let lines: Vec<String> = turns::calls_of(&view[*start])
            .into_iter()
            .map(|(id, name)| {
                let arguments = view[*start]["tool_calls"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .find(|call| call["id"].as_str() == Some(id.as_str()))
                    .and_then(|call| call["function"]["arguments"].as_str())
                    .map(|arguments| clip(&collapse(arguments), MAX_SUMMARY_ITEM_CHARS))
                    .unwrap_or_default();
                let result = view[*start + 1..*end]
                    .iter()
                    .find(|message| turns::answered_call(message).as_deref() == Some(id.as_str()))
                    .map(|row| summary_of_result(row).1)
                    .unwrap_or_else(|| "no result recorded".into());
                format!("{name} \u{2192} {arguments} \u{2192} {result}")
            })
            .collect();
        text.push_str(&format!("{}. {}\n", offset + 1, lines.join("; ")));
    }
    let kept = retained_media(view, retained);
    if !kept.is_empty() {
        let newest = kept
            .last()
            .and_then(|entry| entry["name"].as_str())
            .unwrap_or("audio clip");
        text.push_str(&format!(
            "Audio kept on disk: {} clip(s), newest {newest}.\n",
            kept.len()
        ));
    }
    let dropped = dropped_audition_count(view, retained);
    if dropped > 0 {
        text.push_str(&format!(
            "Discarded audition deliveries: {dropped} clips (their files remain on disk; ask for a range again to listen).\n"
        ));
    }
    text.push_str(&format!(
        "Dropped messages 0..{split} of {total} (~{tokens_before} tokens before compaction); \
         this summary replaces them.\n",
        total = view.len()
    ));
    artifacts::append(&mut text, view);
    text
}

fn tool_name_of(view: &[Value], index: usize) -> String {
    turns::answered_call(&view[index])
        .and_then(|call| continuity::result_tool(&view[..index], &call))
        .unwrap_or_else(|| "tool".into())
}

fn proposal_target(view: &[Value], index: usize) -> String {
    let call_id = view[index]["tool_call_id"].as_str().unwrap_or_default();
    for message in view[..index].iter().rev() {
        if let Some(calls) = message["tool_calls"].as_array() {
            for call in calls {
                if call["id"].as_str() != Some(call_id) {
                    continue;
                }
                let arguments = serde_json::from_str::<Value>(
                    call["function"]["arguments"].as_str().unwrap_or_default(),
                )
                .ok();
                if let Some(path) = arguments
                    .as_ref()
                    .and_then(|arguments| arguments.get("path"))
                    .and_then(Value::as_str)
                {
                    return path.to_owned();
                }
                return call["function"]["name"]
                    .as_str()
                    .unwrap_or("a subtree")
                    .to_owned();
            }
        }
    }
    "a subtree".into()
}

fn summary_of_result(message: &Value) -> (ResultStatus, String) {
    let content = result_text(message);
    let parsed = serde_json::from_str::<Value>(content).unwrap_or(Value::Null);
    let status = result_status(&parsed);
    let text = match status {
        ResultStatus::Unknown => {
            "outcome unknown; inspect the project or original receipt before repeating".into()
        }
        ResultStatus::NotRun => "call did not run".into(),
        ResultStatus::Failed => {
            match parsed["error"].as_str().or_else(|| parsed["code"].as_str()) {
                Some(error) => format!("failed: {}", collapse(error)),
                None => "failed".into(),
            }
        }
        ResultStatus::AwaitingApproval => "proposed, not applied".into(),
        ResultStatus::Recorded => {
            if let Some(object) = parsed.as_object() {
                let values: serde_json::Map<String, Value> = object
                    .iter()
                    .filter(|(_, value)| {
                        value.is_number()
                            || value.is_boolean()
                            || value.as_str().is_some_and(|text| text.len() <= 80)
                    })
                    .take(6)
                    .map(|(key, value)| (key.clone(), value.clone()))
                    .collect();
                if values.is_empty() {
                    "a structured result".into()
                } else {
                    Value::Object(values).to_string()
                }
            } else if let Some(items) = parsed.as_array() {
                format!("{} result items", items.len())
            } else if content.trim().is_empty() {
                "an empty result".into()
            } else {
                collapse(content)
            }
        }
    };
    (status, clip(&text, MAX_SUMMARY_RESULT_CHARS))
}

pub(super) fn should_compact(view: &[Value], budget: Option<TokenBudget>) -> bool {
    view.len() > MAX_AUTO_COMPACT_MESSAGES
        || budget.is_some_and(|budget| budget.measure(view) > budget.limit())
}

/// Automatic replacement keeps ordered media, the rounds producing it, and
/// every unresolved outcome the agent still needs to check.
pub(super) fn preserves_round_deliveries(before: &[Value], after: &[Value]) -> bool {
    use super::super::media::{carries_media, preserves_deliveries};

    fn delivery_rounds(view: &[Value]) -> impl Iterator<Item = &[Value]> {
        tool_blocks(view)
            .into_iter()
            .map(|(start, end)| &view[start..end])
            .filter(|rows| rows.iter().any(carries_media))
    }

    preserves_deliveries(before, after)
        && (!before.iter().any(carries_media) || delivery_rounds(before).eq(delivery_rounds(after)))
        && continuity::preserves_unresolved(before, after)
}

fn tool_blocks(view: &[Value]) -> Vec<(usize, usize)> {
    let mut blocks = Vec::new();
    let mut index = 0;
    while index < view.len() {
        if !turns::calls_of(&view[index]).is_empty() {
            let mut end = index + 1;
            while end < view.len()
                && (turns::answered_call(&view[end]).is_some()
                    || turns::is_round_delivery(&view[end]))
            {
                end += 1;
            }
            blocks.push((index, end));
            index = end;
        } else {
            index += 1;
        }
    }
    blocks
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compacted_tail_keeps_plan_evidence_on_its_original_side_of_a_person_cut() {
        use continuity::EvidenceReference;

        let audio = format!("native:{}", "a".repeat(64));
        let result = |id: &str, contents: Value| json!({"role":"tool", "tool_call_id":id, "content":contents.to_string()});
        let read = |id: &str, name: &str| json!({"role":"assistant","tool_calls":[{"id":id,"function":{"name":name}}]});
        let view = [
            json!({"role":"user", "content":"Audition the opening"}),
            read("opening", "audition_range"),
            result("opening", json!({"native_reference":audio})),
            json!({"role":"user", "content":"Check the next part"}),
            read("later", "project_get"),
            result("later", json!({"revision":2})),
        ];
        let retained = tool_blocks(&view);
        let projected = tail_messages(&view, 1, &retained, None);
        assert_eq!(projected.len(), 3);
        assert_eq!(projected[1]["content"], "Check the next part");
        let earlier = message_protocol::summary_evidence(&projected[0]).unwrap();
        assert!(earlier.contains(&EvidenceReference::ToolResult {
            call: "opening".into(),
            result_sha: Some(continuity::receipt_digest(&view[2])),
            tool: Some("audition_range".into()),
        }));
        assert!(earlier.contains(&EvidenceReference::NativeAudio { reference: audio }));
        let later = message_protocol::summary_evidence(&projected[2]).unwrap();
        assert!(
            matches!(&later[..], [EvidenceReference::ToolResult { call, .. }] if call == "later")
        );
    }

    #[test]
    fn summaries_keep_text_call_failures_distinct_from_execution_reports() {
        let text_meta = |kind| json!({"version":1,"kind":kind,"text_call":{"tool":"project_set_tempo","id":"call_0"}});
        let view = [
            json!({"role":"assistant","content":"Try the new tempo.","message_meta":text_meta("assistant")}),
            json!({"role":"user","message_meta":text_meta("application_result"),
                "content":format!("{}{{\"ok\":false,\"code\":\"stale\"}}", turns::APPLICATION_RESULT_PREFIX)}),
            json!({"role":"assistant","tool_calls":[{"id":"call_0","function":{"name":"project_set_tempo"}}]}),
            json!({"role":"tool","tool_call_id":"call_0","content":"{\"committed\":false}"}),
        ];
        let decisions = summary_decisions(&view, view.len());
        assert!(
            decisions.contains("project_set_tempo → failed: stale"),
            "{decisions}"
        );
        assert!(decisions.contains("\"committed\":false"), "{decisions}");
        assert!(!decisions.contains("success"), "{decisions}");
        let input = compaction_input(&view, view.len());
        assert!(
            input.contains("Tool project_set_tempo result: {\"ok\":false,\"code\":\"stale\"}"),
            "{input}"
        );
    }

    #[test]
    fn bounded_input_keeps_the_prior_summary_and_the_newest_correction() {
        let mut summary =
            json!({"role":"user","context":CONTEXT_SUMMARY,"content":"keep vocals dry"});
        let meta = MessageMeta::Summary(SummaryMeta {
            discarded_auditions: Some(0),
            ..SummaryMeta::default()
        });
        message_protocol::tag(&mut summary, meta);
        let mut view = vec![summary];
        view.push(json!({"role":"user","content":"reject the metallic bass patch"}));
        for _ in 0..40 {
            view.push(json!({"role":"assistant","content":"old output ".repeat(1000)}));
        }
        let input = compaction_input(&view, view.len());
        assert!(input.contains("keep vocals dry"));
        assert!(input.contains("reject the metallic bass patch"));
        assert!(input.contains(OMITTED.trim()));
        assert!(input.len() <= MAX_INPUT_BYTES);
        assert!(
            input.find("Previous conversation summary").unwrap() < input.find("User:").unwrap()
        );
    }

    #[test]
    fn unicode_and_parallel_call_rows_stay_within_the_byte_budget() {
        let view = vec![json!({"role":"assistant","content":"声".repeat(80_000),
            "tool_calls": (0..32).map(|_| json!({"function":{"name":"read","arguments":"声".repeat(10_000)}})).collect::<Vec<_>>()})];
        let input = compaction_input(&view, 1);
        assert!(input.len() <= MAX_INPUT_BYTES);
        assert!(input.is_char_boundary(input.len()));
    }
}
