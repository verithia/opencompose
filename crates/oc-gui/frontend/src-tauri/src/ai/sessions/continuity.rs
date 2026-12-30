//! Bounded conversation evidence kept outside model-written summary prose.
use super::{MessageKind, message_protocol, native_audio};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::borrow::Cow;
use std::collections::{HashMap, HashSet};

const MAX_EXCERPTS: usize = 64;
const MAX_EXCERPT_BYTES: usize = 640;
const MAX_EXCERPT_TOTAL: usize = 3_072;
const MAX_EVIDENCE: usize = 8;
const MAX_UNRESOLVED: usize = crate::ai::MAX_TOOL_CALLS_PER_BATCH;
const MAX_CALL_ID: usize = 128;
pub(in crate::ai) const CALL_DIGEST: &str = "sha256:";

#[derive(Clone, Copy, PartialEq, Eq)]
pub(in crate::ai) enum ResultStatus {
    Unknown,
    NotRun,
    Failed,
    AwaitingApproval,
    Recorded,
}

pub(in crate::ai) fn result_text(row: &Value) -> &str {
    let text = row["content"].as_str().unwrap_or_default();
    text.strip_prefix(super::turns::APPLICATION_RESULT_PREFIX)
        .unwrap_or(text)
}

pub(in crate::ai) fn receipt_digest(row: &Value) -> String {
    row[super::tool_results::RESULT_SHA]
        .as_str()
        .filter(|value| crate::project_data::is_sha256(value))
        .map(str::to_owned)
        .unwrap_or_else(|| super::tool_results::digest(result_text(row)))
}

pub(in crate::ai) fn result_status(value: &Value) -> ResultStatus {
    if value["outcome_unknown"] == true {
        ResultStatus::Unknown
    } else if value["not_run"] == true {
        ResultStatus::NotRun
    } else if value["ok"] == false || value["tool_failed"] == true || !value["error"].is_null() {
        ResultStatus::Failed
    } else if value["status"] == "pending_user_confirmation" {
        ResultStatus::AwaitingApproval
    } else {
        ResultStatus::Recorded
    }
}

pub(super) fn result_round(before: &[Value]) -> Option<&Value> {
    before.iter().rev().find(|row| row["role"] == "assistant")
}

pub(super) fn result_tool(before: &[Value], id: &str) -> Option<String> {
    super::turns::calls_of(result_round(before)?)
        .into_iter()
        .find_map(|(call, tool)| (call == id).then_some(tool))
}

fn planning_result(row: &Value, before: &[Value], id: &str) -> bool {
    observation_tool(row, before, id).as_deref() == Some(crate::ai::agent_loop::PLAN_UPDATE)
}

pub(in crate::ai) fn observation_tool(row: &Value, before: &[Value], id: &str) -> Option<String> {
    message_protocol::text_call(row)
        .map(|call| call.tool)
        .or_else(|| result_tool(before, id))
}

pub(in crate::ai) fn native_reference(row: &Value, before: &[Value]) -> Option<String> {
    let reference = match message_protocol::kind(row)? {
        MessageKind::Audition | MessageKind::HostNotice => {
            row["native_reference"].as_str()?.to_owned()
        }
        MessageKind::Tool | MessageKind::ApplicationResult => {
            let text = result_text(row);
            if !text.contains("\"native_reference\"") {
                return None;
            }
            let call = super::turns::answered_call(row)?;
            if !matches!(
                observation_tool(row, before, &call).as_deref(),
                Some("audition_range" | "render_range")
            ) {
                return None;
            }
            let result: Value = serde_json::from_str(text).ok()?;
            if result_status(&result) != ResultStatus::Recorded {
                return None;
            }
            result["native_reference"].as_str()?.to_owned()
        }
        _ => return None,
    };
    native_audio::reference_token(&reference)?;
    Some(reference)
}

pub(in crate::ai) fn valid_call(call: &str) -> bool {
    !call.is_empty() && call.len() <= MAX_CALL_ID && !call.chars().any(char::is_control)
}

pub(in crate::ai) fn call_label<'a>(call: impl Into<Cow<'a, str>>) -> Cow<'a, str> {
    // Some providers put a large opaque signature in their call id. Keep a
    // bounded label for matching historical evidence without replaying it.
    let call = call.into();
    if valid_call(&call) && !call.starts_with(CALL_DIGEST) {
        call
    } else {
        format!("{CALL_DIGEST}{:x}", Sha256::digest(call.as_bytes())).into()
    }
}

fn unresolved_calls(rows: &[Value]) -> impl Iterator<Item = String> {
    rows.iter().enumerate().flat_map(|(index, row)| {
        if row["message_meta"]["kind"] == "summary"
            && let Some(message_protocol::MessageMeta::Summary(summary)) =
                message_protocol::read(row)
        {
            return summary
                .evidence
                .into_iter()
                .filter_map(|item| match item {
                    EvidenceReference::Indeterminate { call, .. } => Some(call),
                    _ => None,
                })
                .collect::<Vec<_>>();
        }
        let text = result_text(row);
        if text.contains("\"outcome_unknown\"")
            && let Some(call) = super::turns::answered_call(row)
            && !planning_result(row, &rows[..index], &call)
            && serde_json::from_str::<Value>(text)
                .is_ok_and(|value| result_status(&value) == ResultStatus::Unknown)
        {
            vec![call_label(call).into_owned()]
        } else {
            Vec::new()
        }
    })
}

pub(crate) fn preserves_unresolved(before: &[Value], after: &[Value]) -> bool {
    let mut retained = HashMap::<_, usize>::new();
    for call in unresolved_calls(after) {
        *retained.entry(call).or_default() += 1;
    }
    // Providers may reuse an id in separate replies. A single unresolved
    // reference cannot account for an intervening call with the same id.
    unresolved_calls(before).all(|call| {
        let Some(count) = retained.get_mut(&call) else {
            return false;
        };
        let present = *count > 0;
        *count = count.saturating_sub(1);
        present
    })
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct UserExcerpt {
    /// Content address of the original user row, bound to its known source.
    source: String,
    text: String,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    excerpt: bool,
}

impl UserExcerpt {
    fn from_row(row: &Value) -> Option<Self> {
        let metadata = message_protocol::legacy(row)?;
        if metadata.kind() != MessageKind::User {
            return None;
        }
        let content = row["content"].as_str()?;
        if content.trim().is_empty() {
            return None;
        }
        let mut digest = Sha256::new();
        let history = row
            .get("history_at")
            .map(Value::to_string)
            .unwrap_or_default();
        for value in [
            "opencompose-user-excerpt-v1",
            metadata.steer_id().unwrap_or_default(),
            row["dsl_sha"].as_str().unwrap_or_default(),
            &history,
            content,
        ] {
            digest.update((value.len() as u64).to_le_bytes());
            digest.update(value.as_bytes());
        }
        let end = content.floor_char_boundary(content.len().min(MAX_EXCERPT_BYTES));
        Some(Self {
            source: format!("{:x}", digest.finalize()),
            text: content[..end].to_owned(),
            excerpt: end != content.len(),
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub(crate) enum EvidenceReference {
    Indeterminate {
        call: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        result_sha: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        tool: Option<String>,
    },
    ToolResult {
        call: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        result_sha: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        tool: Option<String>,
    },
    NativeAudio {
        reference: String,
    },
}

impl EvidenceReference {
    fn valid(&self) -> bool {
        match self {
            Self::Indeterminate {
                call,
                result_sha,
                tool,
            }
            | Self::ToolResult {
                call,
                result_sha,
                tool,
            } => {
                valid_call(call)
                    && tool.as_deref().is_none_or(valid_call)
                    && result_sha
                        .as_deref()
                        .is_none_or(crate::project_data::is_sha256)
            }
            Self::NativeAudio { reference } => native_audio::reference_token(reference).is_some(),
        }
    }

    fn from_row(row: &Value, before: &[Value]) -> Option<Self> {
        match message_protocol::kind(row)? {
            MessageKind::Tool | MessageKind::ApplicationResult => {
                let call = super::turns::answered_call(row)?;
                let tool = observation_tool(row, before, &call);
                if tool.as_deref() == Some(crate::ai::agent_loop::PLAN_UPDATE) {
                    return None;
                }
                if let Ok(value) = serde_json::from_str::<Value>(result_text(row)) {
                    match result_status(&value) {
                        ResultStatus::Unknown => {
                            return Some(Self::Indeterminate {
                                call: call_label(call).into_owned(),
                                result_sha: Some(receipt_digest(row)),
                                tool,
                            });
                        }
                        ResultStatus::NotRun
                        | ResultStatus::Failed
                        | ResultStatus::AwaitingApproval => return None,
                        ResultStatus::Recorded => {}
                    }
                }
                let result = Self::ToolResult {
                    call: call_label(call).into_owned(),
                    result_sha: Some(receipt_digest(row)),
                    tool,
                };
                result.valid().then_some(result)
            }
            _ => None,
        }
    }
}

pub(super) fn valid(excerpts: &[UserExcerpt], evidence: &[EvidenceReference]) -> bool {
    excerpts.len() <= MAX_EXCERPTS
        && excerpts.iter().all(|excerpt| {
            crate::project_data::is_sha256(&excerpt.source)
                && excerpt.text.len() <= MAX_EXCERPT_BYTES
                && !excerpt.text.is_empty()
        })
        && excerpts
            .iter()
            .map(|excerpt| excerpt.text.len())
            .sum::<usize>()
            <= MAX_EXCERPT_TOTAL
        && evidence.len() <= MAX_EVIDENCE + MAX_UNRESOLVED
        && evidence.iter().all(EvidenceReference::valid)
}

pub(crate) fn collect<'a>(
    rows: impl DoubleEndedIterator<Item = (&'a Value, &'a [Value])>,
) -> (Vec<UserExcerpt>, Vec<EvidenceReference>) {
    collect_reversed(rows.rev())
}

pub(super) fn collect_saved(rows: &[Value]) -> (Vec<UserExcerpt>, Vec<EvidenceReference>) {
    collect_reversed(
        rows.iter()
            .enumerate()
            .rev()
            .map(|(index, row)| (row, &rows[..index])),
    )
}

fn collect_reversed<'a>(
    rows: impl Iterator<Item = (&'a Value, &'a [Value])>,
) -> (Vec<UserExcerpt>, Vec<EvidenceReference>) {
    let mut excerpts = Vec::new();
    let mut evidence = Vec::new();
    let mut user_rows = HashSet::new();
    let mut references = HashSet::new();
    let mut unresolved_ids = HashSet::new();
    let mut remaining = MAX_EXCERPT_TOTAL;
    let mut audio = 0;
    let mut tools = 0;
    let mut unresolved = 0;
    for (row, before) in rows {
        let summary = message_protocol::legacy(row).and_then(|meta| meta.summary().cloned());
        if excerpts.len() < MAX_EXCERPTS && remaining > 0 {
            let direct = summary
                .is_none()
                .then(|| UserExcerpt::from_row(row))
                .flatten();
            let carried = summary
                .as_ref()
                .into_iter()
                .flat_map(|summary| summary.user_excerpts.iter().rev().cloned());
            for excerpt in direct.into_iter().chain(carried) {
                if excerpts.len() == MAX_EXCERPTS {
                    break;
                }
                if excerpt.text.len() <= remaining && user_rows.insert(excerpt.source.clone()) {
                    remaining -= excerpt.text.len();
                    excerpts.push(excerpt);
                }
            }
        }
        if audio + tools < MAX_EVIDENCE || unresolved < MAX_UNRESOLVED {
            let direct = summary
                .is_none()
                .then(|| EvidenceReference::from_row(row, before))
                .flatten();
            let native = (summary.is_none() && audio < MAX_EVIDENCE / 2)
                .then(|| native_reference(row, before))
                .flatten()
                .map(|reference| EvidenceReference::NativeAudio { reference });
            let carried = summary
                .into_iter()
                .flat_map(|summary| summary.evidence.into_iter().rev());
            for reference in direct.into_iter().chain(native).chain(carried) {
                let (count, max) = match &reference {
                    EvidenceReference::Indeterminate { call, .. } => {
                        if !unresolved_ids.insert(call.clone()) {
                            continue;
                        }
                        (&mut unresolved, MAX_UNRESOLVED)
                    }
                    EvidenceReference::NativeAudio { .. } => (&mut audio, MAX_EVIDENCE / 2),
                    EvidenceReference::ToolResult { .. } => (&mut tools, MAX_EVIDENCE / 2),
                };
                if *count < max && references.insert(reference.clone()) {
                    *count += 1;
                    evidence.push(reference);
                }
            }
        }
        if (remaining == 0 || excerpts.len() == MAX_EXCERPTS)
            && audio + tools == MAX_EVIDENCE
            && unresolved == MAX_UNRESOLVED
        {
            break;
        }
    }
    excerpts.reverse();
    evidence.reverse();
    (excerpts, evidence)
}

pub(crate) fn append_context(
    content: &mut String,
    excerpts: &[UserExcerpt],
    evidence: &[EvidenceReference],
) {
    use std::fmt::Write;
    if !excerpts.is_empty() {
        content.push_str(
            "\nEarlier user messages (oldest first; newer instructions take precedence):\n",
        );
        for excerpt in excerpts {
            let label = if excerpt.excerpt { "excerpt" } else { "text" };
            let _ = writeln!(
                content,
                "- User {} ({label}): {}",
                &excerpt.source[..12],
                serde_json::json!(excerpt.text)
            );
        }
    }
    if !evidence.is_empty() {
        content.push_str("\nHistorical references. Check the current receipt or artifact before relying on it:\n");
        for reference in evidence {
            match reference {
                EvidenceReference::Indeterminate {
                    call, result_sha, ..
                } => {
                    let label = if call.starts_with(CALL_DIGEST) {
                        "Tool call digest"
                    } else {
                        "Tool call"
                    };
                    let digest = result_sha
                        .as_ref()
                        .map_or(String::new(), |sha| format!(" (result_sha {sha})"));
                    let _ = writeln!(
                        content,
                        "- {label} {}{digest} has an unknown outcome. Check the live project or original receipt before repeating the operation.",
                        serde_json::json!(call)
                    );
                }
                EvidenceReference::ToolResult {
                    call, result_sha, ..
                } => {
                    if let Some(hash) = result_sha {
                        let _ = writeln!(
                            content,
                            "- Tool result {} (result_sha {hash})",
                            serde_json::json!(call)
                        );
                    } else {
                        let _ = writeln!(
                            content,
                            "- Recorded result for provider call {}",
                            serde_json::json!(call)
                        );
                    }
                }
                EvidenceReference::NativeAudio { reference } => {
                    let _ = writeln!(content, "- Native audio {reference}");
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use message_protocol::{MessageMeta, SummaryMeta};
    use serde_json::json;

    fn answer(id: &str, tool: &str, result: Value) -> [Value; 2] {
        [
            json!({"role":"assistant","tool_calls":[{"id":id,"function":{"name":tool}}]}),
            json!({"role":"tool","tool_call_id":id,"content":result.to_string()}),
        ]
    }

    fn folded(evidence: Vec<EvidenceReference>) -> Value {
        message_protocol::typed_row(
            MessageMeta::Summary(SummaryMeta {
                evidence,
                ..SummaryMeta::default()
            }),
            "Earlier conversation".into(),
        )
    }

    #[test]
    fn plans_failed_calls_and_unstarted_calls_do_not_displace_recorded_evidence() {
        let mut view = Vec::from(answer(
            "edit",
            "project_edit",
            json!({"applied":true, "error":null}),
        ));
        for index in 0..4 {
            view.extend(answer(
                &format!("plan-{index}"),
                "plan_update",
                json!({"ok":true}),
            ));
            view.extend(answer(
                &format!("fail-{index}"),
                "render_range",
                json!({"ok":false}),
            ));
            view.extend(answer(
                &format!("skip-{index}"),
                "edit",
                json!({"not_run":true}),
            ));
        }
        let (_, evidence) = collect_saved(&view);
        assert_eq!(
            evidence,
            vec![EvidenceReference::ToolResult {
                call: "edit".into(),
                result_sha: Some(receipt_digest(&view[1])),
                tool: Some("project_edit".into()),
            }]
        );
    }

    #[test]
    fn long_unknown_call_id_survives_compaction_without_its_signature() {
        let signature = "opaque-provider-state-".repeat(30);
        let view = answer(&signature, "project_edit", json!({"outcome_unknown":true}));
        let (_, evidence) = collect_saved(&view);
        assert_eq!(
            evidence,
            collect(
                view.iter()
                    .enumerate()
                    .map(|(index, row)| (row, &view[..index]))
            )
            .1
        );
        let [EvidenceReference::Indeterminate { call, .. }] = evidence.as_slice() else {
            panic!("expected unresolved edit evidence: {evidence:?}");
        };
        assert!(valid_call(call) && call.starts_with(CALL_DIGEST));
        let mut context = String::new();
        append_context(&mut context, &[], &evidence);
        assert!(context.contains("unknown outcome"));
        assert!(!context.contains("opaque-provider-state"));
        let compacted = [folded(evidence)];
        assert!(preserves_unresolved(&view, &compacted));
        assert!(preserves_unresolved(&compacted, &compacted));
        assert!(!preserves_unresolved(&view, &[]));
    }

    #[test]
    fn dropping_an_unresolved_outcome_to_fit_the_summary_cap_is_observable() {
        let view: Vec<_> = (0..=MAX_UNRESOLVED)
            .flat_map(|index| {
                answer(
                    &format!("edit-{index}"),
                    "edit",
                    json!({"outcome_unknown":true}),
                )
            })
            .collect();
        let (_, evidence) = collect_saved(&view);
        assert_eq!(evidence.len(), MAX_UNRESOLVED);
        let compacted = [folded(evidence)];
        assert!(!preserves_unresolved(&view, &compacted));
    }

    #[test]
    fn one_reference_cannot_cover_unresolved_calls_with_a_reused_provider_id() {
        let mut view = Vec::from(answer(
            "call_0",
            "project_edit",
            json!({"outcome_unknown":true}),
        ));
        view.extend(answer(
            "call_0",
            "project_set_tempo",
            json!({"outcome_unknown":true}),
        ));
        let compacted = [folded(collect_saved(&view).1)];
        assert!(!preserves_unresolved(&view, &compacted));
        assert!(preserves_unresolved(&view, &view));
    }
}
