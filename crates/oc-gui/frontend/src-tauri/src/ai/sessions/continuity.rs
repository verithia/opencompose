//! Bounded conversation evidence kept outside model-written summary prose.
use super::{MessageKind, message_protocol, native_audio};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::collections::HashSet;

const MAX_EXCERPTS: usize = 64;
const MAX_EXCERPT_BYTES: usize = 640;
const MAX_EXCERPT_TOTAL: usize = 3_072;
const MAX_EVIDENCE: usize = 8;
const MAX_UNRESOLVED: usize = crate::ai::MAX_TOOL_CALLS_PER_BATCH;
const MAX_CALL_ID: usize = 128;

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
    },
    ToolResult {
        call: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        result_sha: Option<String>,
    },
    NativeAudio {
        reference: String,
    },
}

impl EvidenceReference {
    fn valid(&self) -> bool {
        let valid_call = |call: &str| {
            !call.is_empty() && call.len() <= MAX_CALL_ID && !call.chars().any(char::is_control)
        };
        match self {
            Self::Indeterminate { call } => valid_call(call),
            Self::ToolResult { call, result_sha } => {
                valid_call(call)
                    && result_sha
                        .as_deref()
                        .is_none_or(crate::project_data::is_sha256)
            }
            Self::NativeAudio { reference } => native_audio::reference_token(reference).is_some(),
        }
    }

    fn from_row(row: &Value) -> Option<Self> {
        match message_protocol::kind(row)? {
            MessageKind::Tool | MessageKind::ApplicationResult => {
                let call = super::turns::answered_call(row)?;
                let text = row["content"].as_str().unwrap_or_default();
                let payload = text
                    .strip_prefix(super::turns::APPLICATION_RESULT_PREFIX)
                    .unwrap_or(text);
                if payload.len() <= 1024
                    && serde_json::from_str::<Value>(payload)
                        .is_ok_and(|value| value["outcome_unknown"] == true)
                {
                    let result = Self::Indeterminate { call };
                    return result.valid().then_some(result);
                }
                let result_sha = row[super::tool_results::RESULT_SHA]
                    .as_str()
                    .filter(|value| crate::project_data::is_sha256(value))
                    .map(str::to_owned);
                let result = Self::ToolResult { call, result_sha };
                result.valid().then_some(result)
            }
            MessageKind::Audition | MessageKind::HostNotice => {
                let result = Self::NativeAudio {
                    reference: row["native_reference"].as_str()?.to_owned(),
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
    rows: impl DoubleEndedIterator<Item = &'a Value>,
) -> (Vec<UserExcerpt>, Vec<EvidenceReference>) {
    let mut excerpts = Vec::new();
    let mut evidence = Vec::new();
    let mut user_rows = HashSet::new();
    let mut references = HashSet::new();
    let mut remaining = MAX_EXCERPT_TOTAL;
    let mut audio = 0;
    let mut tools = 0;
    let mut unresolved = 0;
    for row in rows.rev() {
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
                .then(|| EvidenceReference::from_row(row))
                .flatten();
            let carried = summary
                .into_iter()
                .flat_map(|summary| summary.evidence.into_iter().rev());
            for reference in direct.into_iter().chain(carried) {
                let (count, max) = match reference {
                    EvidenceReference::Indeterminate { .. } => (&mut unresolved, MAX_UNRESOLVED),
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
                EvidenceReference::Indeterminate { call } => {
                    let _ = writeln!(
                        content,
                        "- Tool call {} has an unknown outcome. Resolve it before repeating the operation.",
                        serde_json::json!(call)
                    );
                }
                EvidenceReference::ToolResult { call, .. } => {
                    let _ = writeln!(content, "- Tool result {}", serde_json::json!(call));
                }
                EvidenceReference::NativeAudio { reference } => {
                    let _ = writeln!(content, "- Native audio {reference}");
                }
            }
        }
    }
}
