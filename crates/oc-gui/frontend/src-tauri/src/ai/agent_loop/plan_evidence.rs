//! Resolve plan citations against the conversation prefix the model could see.

use crate::ai::session_state::{PlanItem, PlanReference, SessionState};
use crate::ai::sessions::{
    continuity::{self, EvidenceReference, ResultStatus},
    message_protocol,
    turns::answered_call,
};
use crate::tool_registry::ToolId;
use serde_json::Value;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Observation {
    Recorded,
    Committed,
    Provisional,
    Unknown,
    Failed,
    Historical,
    Audio,
}

impl Observation {
    pub(super) fn label(self) -> &'static str {
        match self {
            Self::Recorded => "Prior tool result",
            Self::Committed => "Prior host commit receipt",
            Self::Provisional => "Prior provisional result (commit unverified)",
            Self::Unknown => "Prior tool call (outcome unknown)",
            Self::Failed => "Prior tool call (failed, refused, or not run)",
            Self::Historical => "Historical tool result (receipt unavailable at this cut)",
            Self::Audio => "Original native audio verified when this plan was resolved",
        }
    }
}

pub(super) fn references(items: &[PlanItem]) -> impl Iterator<Item = &PlanReference> {
    items
        .iter()
        .filter_map(|item| item.evidence.as_ref())
        .flat_map(|evidence| &evidence.references)
}

pub(super) fn validate(
    states: &mut [SessionState],
    visible: &[Value],
    toolsets: Option<&[String]>,
) -> Result<(), &'static str> {
    for state in states {
        let SessionState::PlanSet { items } = state else {
            continue;
        };
        for evidence in items.iter_mut().filter_map(|item| item.evidence.as_mut()) {
            for reference in &mut evidence.references {
                let (_, hash) = resolve(reference, visible, toolsets).ok_or(
                    "Plan evidence must identify an authorized prior tool result or native audio reference visible to this request.",
                )?;
                if let PlanReference::ToolResult { result_sha, .. } = reference {
                    *result_sha = hash;
                }
            }
        }
        // A bare ID and the matching explicit hash name the same result.
        if !state.valid() {
            return Err("Plan evidence contains a repeated citation for the same step.");
        }
    }
    Ok(())
}

fn allowed(tool: &str, toolsets: Option<&[String]>) -> bool {
    receipt_tool(tool)
        && toolsets.is_none_or(|selection| crate::ai::toolsets::offers(tool, selection))
}

pub(super) fn allows_audio_origin(tool: ToolId, toolsets: Option<&[String]>) -> bool {
    allowed(tool.name(), toolsets)
}

pub(super) fn receipt_tool(tool: &str) -> bool {
    ToolId::parse(tool).is_some_and(|id| !matches!(id, ToolId::PlanUpdate | ToolId::AskUser))
}

fn summaries(row: &Value) -> impl Iterator<Item = EvidenceReference> {
    // A model's summary prose has no authority to introduce a citation.
    message_protocol::summary_evidence(row)
        .into_iter()
        .flatten()
}

pub(super) fn observe(
    reference: &PlanReference,
    visible: &[Value],
    toolsets: Option<&[String]>,
) -> Option<Observation> {
    resolve(reference, visible, toolsets).map(|(status, _)| status)
}

fn resolve(
    reference: &PlanReference,
    visible: &[Value],
    toolsets: Option<&[String]>,
) -> Option<(Observation, Option<String>)> {
    match reference {
        PlanReference::ToolResult { call, result_sha } => {
            let matches = |id: &str, hash: Option<&str>| {
                id == call
                    && result_sha
                        .as_deref()
                        .is_none_or(|wanted| hash == Some(wanted))
            };
            let mut answers = visible.iter().enumerate().flat_map(|(index, row)| {
                let carried = summaries(row).filter_map(|entry| match entry {
                    EvidenceReference::ToolResult {
                        call,
                        result_sha,
                        tool,
                    } if matches(&call, result_sha.as_deref()) => {
                        Some((tool, Observation::Historical, result_sha))
                    }
                    EvidenceReference::Indeterminate {
                        call,
                        result_sha,
                        tool,
                    } if matches(&call, result_sha.as_deref()) => {
                        Some((tool, Observation::Unknown, result_sha))
                    }
                    _ => None,
                });
                let direct = answered_call(row).and_then(|id| {
                    let label = continuity::call_label(id.as_str());
                    if label.as_ref() != call.as_str() {
                        return None;
                    }
                    let digest = continuity::receipt_digest(row);
                    matches(&label, Some(&digest)).then(|| {
                        (
                            continuity::observation_tool(row, &visible[..index], &id),
                            result_observation(row),
                            Some(digest),
                        )
                    })
                });
                carried.chain(direct)
            });
            let (tool, status, hash) = answers.next()?;
            // Providers may reuse ids across rounds. A bare id must identify
            // one response, and a supplied hash must match exactly.
            (answers.next().is_none() && allowed(tool.as_deref()?, toolsets))
                .then_some((status, hash))
        }
        PlanReference::NativeAudio { reference } => {
            // The transcript establishes visibility. Only the session's native
            // grant identifies the tool that authorizes access.
            visible.iter().enumerate().any(|(index, row)| {
                (continuity::native_reference(row, &visible[..index]).as_ref() == Some(reference)
                    && (row["role"] == "tool" || continuity::result_text(row).contains(reference.as_str())))
                    || summaries(row).any(|evidence| {
                    matches!(evidence, EvidenceReference::NativeAudio { reference: found } if found == *reference)
                })
            }).then_some((Observation::Audio, None))
        }
    }
}

fn result_observation(row: &Value) -> Observation {
    let Ok(result) = serde_json::from_str::<Value>(continuity::result_text(row)) else {
        return Observation::Unknown;
    };
    match continuity::result_status(&result) {
        ResultStatus::Unknown | ResultStatus::AwaitingApproval => Observation::Unknown,
        ResultStatus::NotRun | ResultStatus::Failed => Observation::Failed,
        ResultStatus::Recorded if result["commit_failure"] == "commit" => Observation::Unknown,
        ResultStatus::Recorded if result["provisional"] == true => Observation::Provisional,
        ResultStatus::Recorded
            if result["journal_entry"].is_u64() || result["committed"] == true =>
        {
            Observation::Committed
        }
        ResultStatus::Recorded => Observation::Recorded,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use message_protocol::{MessageMeta, SummaryMeta};
    use serde_json::json;

    fn receipt(call: &str, result: Value) -> [Value; 2] {
        [
            json!({"role":"assistant", "tool_calls":[{"id":call, "function":{"name":"edit_subtree"}}]}),
            json!({"role":"tool", "tool_call_id":call, "content":result.to_string()}),
        ]
    }

    #[test]
    fn compacted_plan_evidence_requires_a_typed_reference_and_current_tool_authorization() {
        let mut rows = receipt("earlier", json!({"journal_entry":12,"provisional":false}));
        let hash = "a".repeat(64);
        rows[1][crate::ai::sessions::tool_results::RESULT_SHA] = json!(hash);
        let (_, evidence) = continuity::collect(
            rows.iter()
                .enumerate()
                .map(|(index, row)| (row, &rows[..index])),
        );
        let summary = message_protocol::typed_row(
            MessageMeta::Summary(SummaryMeta {
                evidence,
                ..Default::default()
            }),
            "Earlier result attributed to render_range in prose.".into(),
        );
        let named = PlanReference::ToolResult {
            call: "earlier".into(),
            result_sha: Some(hash),
        };
        assert_eq!(observe(&named, &rows, None), Some(Observation::Committed));
        assert_eq!(
            observe(&named, std::slice::from_ref(&summary), None),
            Some(Observation::Historical)
        );
        assert_eq!(observe(&named, &[summary], Some(&["ears".into()])), None);
        let legacy = message_protocol::typed_row(
            MessageMeta::Summary(SummaryMeta {
                evidence: vec![EvidenceReference::ToolResult {
                    call: "earlier".into(),
                    result_sha: Some("a".repeat(64)),
                    tool: None,
                }],
                ..Default::default()
            }),
            "Earlier result attributed to edit_subtree in prose.".into(),
        );
        assert_eq!(observe(&named, &[legacy], Some(&["dsl-edit".into()])), None);
        let prose = json!({"role":"user", "content":format!("Earlier result: {}", json!(named))});
        assert_eq!(observe(&named, &[prose], None), None);
    }

    #[test]
    fn plan_evidence_distinguishes_previews_and_indeterminate_calls_from_commits() {
        let named = PlanReference::ToolResult {
            call: "call".into(),
            result_sha: None,
        };
        let rows = receipt("call", json!({"applied":true,"provisional":true}));
        assert_eq!(observe(&named, &rows, None), Some(Observation::Provisional));
        let unknown = receipt("call", json!({"outcome_unknown":true}));
        assert_eq!(observe(&named, &unknown, None), Some(Observation::Unknown));
        let reused = [rows, unknown].concat();
        assert_eq!(observe(&named, &reused, None), None);
    }

    #[test]
    fn saved_plan_evidence_does_not_retarget_to_a_reused_id() {
        let original = receipt("reused", json!({"revision": 1, "journal_entry": 4}));
        let mut plan = [serde_json::from_value::<SessionState>(json!({
            "kind":"plan_set", "items":[{"text":"Edit the bridge", "status":"done",
                "evidence":{"references":[{"kind":"tool_result", "call":"reused"}]}}]
        }))
        .unwrap()];
        validate(&mut plan, &original, None).unwrap();
        let SessionState::PlanSet { items } = &plan[0] else {
            panic!("expected plan")
        };
        let reference = references(items).next().unwrap();
        let later = receipt("reused", json!({"revision": 2, "journal_entry": 9}));
        assert_eq!(observe(reference, &later, None), None);
        assert_eq!(
            observe(reference, &[original, later].concat(), None),
            Some(Observation::Committed)
        );
    }
}
