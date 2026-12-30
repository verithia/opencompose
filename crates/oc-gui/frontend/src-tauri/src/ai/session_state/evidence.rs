//! Plan citations and the agent's own evaluation of a trial.

use super::{is_blank_text, trim_text};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::fmt::Write;

pub(super) const MAX_REFERENCES: usize = 8;
pub(super) const MAX_NOTES_CHARS: usize = 800;
const MAX_STEP_REFERENCES: usize = 2;
const MAX_NOTE_CHARS: usize = 200;

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PlanEvidence {
    /// References from prior tool responses or structured historical context.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    #[schemars(length(max = 2))]
    pub references: Vec<PlanReference>,
    /// The agent's own listening or creative judgment.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(length(min = 1, max = 200))]
    pub judgment: Option<String>,
    /// The agent's reason for rejecting the cited trial.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(length(min = 1, max = 200))]
    pub rejection_reason: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum PlanReference {
    /// Identifies a prior tool result or an outcome the host could not determine.
    ToolResult {
        #[schemars(length(min = 1, max = 128))]
        call: String,
        /// Copy the result hash if the prior reference includes one.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[schemars(length(min = 64, max = 64))]
        result_sha: Option<String>,
    },
    /// The exact retained native audio reference issued by the host.
    NativeAudio { reference: String },
}

impl PlanEvidence {
    pub(crate) fn trim_notes(&mut self) {
        for text in [&mut self.judgment, &mut self.rejection_reason]
            .into_iter()
            .flatten()
        {
            *text = trim_text(text).to_owned();
        }
    }

    pub(super) fn notes(&self) -> impl Iterator<Item = &str> {
        self.judgment
            .iter()
            .chain(&self.rejection_reason)
            .map(String::as_str)
    }

    pub(super) fn valid(&self) -> bool {
        self.references.len() <= MAX_STEP_REFERENCES
            && self
                .references
                .iter()
                .enumerate()
                .all(|(index, value)| value.valid() && !self.references[..index].contains(value))
            && self
                .notes()
                .all(|note| !is_blank_text(note) && note.chars().count() <= MAX_NOTE_CHARS)
    }

    pub(super) fn append_text(
        &self,
        text: &mut String,
        status: &impl Fn(&PlanReference) -> Option<&'static str>,
    ) {
        for reference in &self.references {
            let label = status(reference).unwrap_or("cited historical reference");
            let _ = write!(text, "\n   {label}: {}", serde_json::json!(reference));
        }
        for (label, note) in [
            ("Agent judgment", &self.judgment),
            (
                "Agent's reason for rejecting the trial",
                &self.rejection_reason,
            ),
        ] {
            if let Some(note) = note {
                let _ = write!(text, "\n   {label}: {}", serde_json::json!(note));
            }
        }
    }
}

impl PlanReference {
    fn valid(&self) -> bool {
        use crate::ai::sessions::{continuity, native_audio};
        match self {
            Self::ToolResult { call, result_sha } => {
                continuity::valid_call(call)
                    && result_sha
                        .as_deref()
                        .is_none_or(crate::project_data::is_sha256)
            }
            Self::NativeAudio { reference } => native_audio::reference_token(reference).is_some(),
        }
    }
}
