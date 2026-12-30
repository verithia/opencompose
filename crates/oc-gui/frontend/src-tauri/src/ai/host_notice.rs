//! Typed host notices the model reads as user rows. The display transcript and
//! its localization stay separate: the row carries the typed value, and its
//! English text is derived from that value alone.

use crate::ai::sessions::message_protocol::{self, MessageMeta};
use crate::ai::{activity_description, sessions::SessionPermission};
use crate::edit_history::{
    Author, MAX_OUTSIDE_AUTHOR_CHARS, MAX_OUTSIDE_COUNT, MAX_OUTSIDE_ENTRIES, OutsideEntry,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeSet;

/// Longest project path a notice may carry.
pub const MAX_NOTICE_PATH_CHARS: usize = 4096;
/// Most tool names one surface or notice may carry.
pub const MAX_TOOL_SURFACE_NAMES: usize = 512;
/// Longest tool name one surface or notice may carry.
pub const MAX_TOOL_NAME_CHARS: usize = 128;
/// Highest remaining-round count a saved budget row may carry.
pub const MAX_BUDGET_ROUNDS: u32 = 10_000;
/// Most tool call summaries one external activity notice may carry.
pub const MAX_EXTERNAL_CALLS: usize = 16;
/// Longest bounded argument or result preview in one external call record.
pub const MAX_EXTERNAL_PREVIEW_CHARS: usize = 2048;
/// Longest bounded error code or message in one external call record.
pub const MAX_EXTERNAL_ERROR_CHARS: usize = 240;

/// Which server-mode surface invoked an external tool call.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExternalSource {
    Terminal,
    Http,
}

/// The final disposition of one call, independent of its operation's outcome.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExternalCallStatus {
    Done,
    Failed,
    RolledBack,
    Skipped,
    Cancelled,
}

/// One bounded tool call record emitted by an external agent framework.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExternalCallEntry {
    pub tool: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<ExternalCallStatus>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub args_preview: Option<String>,
    pub ok: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error_code: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error_message: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result_preview: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result_sha: Option<String>,
    #[serde(default)]
    pub warnings: usize,
    #[serde(default)]
    pub changed: bool,
}

impl ExternalCallEntry {
    pub fn valid(&self) -> bool {
        valid_name(&self.tool)
            && self.description.as_deref().is_none_or(|description| {
                activity_description::validate(description) == Some(description)
            })
            && self
                .args_preview
                .as_ref()
                .is_none_or(|s| s.chars().count() <= MAX_EXTERNAL_PREVIEW_CHARS)
            && self
                .result_preview
                .as_ref()
                .is_none_or(|s| s.chars().count() <= MAX_EXTERNAL_PREVIEW_CHARS)
            && self
                .error_code
                .as_ref()
                .is_none_or(|s| !s.is_empty() && s.chars().count() <= MAX_TOOL_NAME_CHARS)
            && self
                .error_message
                .as_ref()
                .is_none_or(|s| s.chars().count() <= MAX_EXTERNAL_ERROR_CHARS)
            && self
                .result_sha
                .as_ref()
                .is_none_or(|s| crate::project_data::is_sha256(s))
    }

    pub fn bounded(&self) -> Self {
        Self {
            tool: clip_chars(&self.tool, MAX_TOOL_NAME_CHARS),
            description: self
                .description
                .as_deref()
                .and_then(activity_description::validate)
                .map(str::to_owned),
            status: self.status,
            args_preview: self
                .args_preview
                .as_deref()
                .map(|s| clip_chars(s, MAX_EXTERNAL_PREVIEW_CHARS)),
            ok: self.ok,
            error_code: self
                .error_code
                .as_deref()
                .filter(|s| !s.is_empty())
                .map(|s| clip_chars(s, MAX_TOOL_NAME_CHARS)),
            error_message: self
                .error_message
                .as_deref()
                .map(|s| clip_chars(s, MAX_EXTERNAL_ERROR_CHARS)),
            result_preview: self
                .result_preview
                .as_deref()
                .map(|s| clip_chars(s, MAX_EXTERNAL_PREVIEW_CHARS)),
            result_sha: self
                .result_sha
                .as_deref()
                .filter(|s| crate::project_data::is_sha256(s))
                .map(str::to_owned),
            warnings: self.warnings,
            changed: self.changed,
        }
    }
}

/// A host notice a saved conversation carries. New variants extend this enum;
/// each kind states whether a fold and a compaction keep it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum HostNotice {
    /// The conversation's project binding changed.
    ProjectBound {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        from: Option<String>,
        to: String,
        cause: BindCause,
    },
    /// Other people, conversations or clients edited the bound project while
    /// this conversation was away, or undo moved it back.
    OutsideChanges {
        entries: Vec<OutsideEntry>,
        more: usize,
        undone: usize,
        /// This conversation's own edits since its mark that a person undid or
        /// replaced.
        #[serde(default)]
        own_undone: usize,
        #[serde(default)]
        rewritten: bool,
        /// History cleanup dropped entries the model saw; nothing replaced
        /// them and the notice distinguishes this from a rewritten history.
        #[serde(default)]
        pruned: bool,
    },
    /// The tools or permission mode a turn offers changed since an earlier
    /// turn, so the model does not call a tool the turn does not offer.
    ToolSurface {
        added: Vec<String>,
        removed: Vec<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        permission: Option<PermissionChange>,
    },
    /// The turn is running low on rounds or on the model's context window.
    Budget {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        rounds_left: Option<u32>,
        /// Measured share of the model's input window, in percent.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        context_share: Option<u8>,
    },
    /// Bounded tool calls made by an external agent in server mode.
    ExternalActivity {
        source: ExternalSource,
        operation: String,
        revision: u64,
        calls: Vec<ExternalCallEntry>,
    },
}

/// The tools and permission mode a conversation last offered a turn.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolSurface {
    pub names: Vec<String>,
    pub permission: SessionPermission,
}

impl ToolSurface {
    /// Whether every name is bounded, so an untrusted saved surface cannot
    /// grow the session metadata without limit.
    pub fn valid(&self) -> bool {
        self.names.len() <= MAX_TOOL_SURFACE_NAMES && self.names.iter().all(|name| valid_name(name))
    }
}

/// A permission mode change between two turns.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct PermissionChange {
    pub from: SessionPermission,
    pub to: SessionPermission,
}

/// Why a conversation's project binding changed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BindCause {
    /// A person chose the project for this conversation.
    Chosen,
    /// The project file moved and the conversation followed it.
    Moved,
}

/// A binding a saved conversation owes the model on its next turn.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PendingBinding {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from: Option<String>,
    pub cause: BindCause,
}

impl HostNotice {
    /// The stable kind tag, used to keep the newest notice of each kind.
    pub fn kind(&self) -> &'static str {
        match self {
            Self::ProjectBound { .. } => "project_bound",
            Self::OutsideChanges { .. } => "outside_changes",
            Self::ToolSurface { .. } => "tool_surface",
            Self::Budget { .. } => "budget",
            Self::ExternalActivity { .. } => "external_activity",
        }
    }

    /// Whether a fold or a compaction keeps the newest row of this kind: the
    /// model needs the current binding to interpret every later path.
    pub fn pinned(&self) -> bool {
        matches!(self, Self::ProjectBound { .. } | Self::ToolSurface { .. })
    }

    /// Whether every path and count is bounded, so an untrusted saved row
    /// cannot grow the transcript without limit.
    pub fn valid(&self) -> bool {
        match self {
            Self::ProjectBound { from, to, .. } => {
                !to.is_empty()
                    && to.chars().count() <= MAX_NOTICE_PATH_CHARS
                    && from.as_ref().is_none_or(|path| {
                        !path.is_empty() && path.chars().count() <= MAX_NOTICE_PATH_CHARS
                    })
            }
            Self::OutsideChanges {
                entries,
                more,
                undone,
                own_undone,
                rewritten: _,
                pruned: _,
            } => {
                entries.len() <= MAX_OUTSIDE_ENTRIES
                    && *more <= MAX_OUTSIDE_COUNT
                    && *undone <= MAX_OUTSIDE_COUNT
                    && *own_undone <= MAX_OUTSIDE_COUNT
                    && entries.iter().all(valid_outside_entry)
            }
            Self::ToolSurface {
                added,
                removed,
                permission: _,
            } => {
                added.len() <= MAX_TOOL_SURFACE_NAMES
                    && removed.len() <= MAX_TOOL_SURFACE_NAMES
                    && added.iter().all(|name| valid_name(name))
                    && removed.iter().all(|name| valid_name(name))
            }
            Self::Budget {
                rounds_left,
                context_share,
            } => {
                rounds_left.is_none_or(|rounds| rounds <= MAX_BUDGET_ROUNDS)
                    && context_share.is_none_or(|share| share <= 100)
            }
            Self::ExternalActivity {
                operation, calls, ..
            } => {
                !operation.is_empty()
                    && operation.chars().count() <= MAX_TOOL_NAME_CHARS
                    && !calls.is_empty()
                    && calls.len() <= MAX_EXTERNAL_CALLS
                    && calls.iter().all(ExternalCallEntry::valid)
            }
        }
    }

    /// The English text the model reads, derived only from the typed value.
    pub fn model_text(&self) -> String {
        match self {
            Self::ProjectBound { from, to, cause } => match (cause, from) {
                (BindCause::Chosen, Some(from)) => format!(
                    "This conversation is now bound to the project file {to}. Edits apply there; \
                     earlier paths in this conversation referred to {from}."
                ),
                (BindCause::Chosen, None) => format!(
                    "This conversation is now bound to the project file {to}. Edits apply there."
                ),
                (BindCause::Moved, Some(from)) => format!(
                    "The project file of this conversation moved from {from} to {to}. Edits apply \
                     at the new path."
                ),
                (BindCause::Moved, None) => {
                    format!("The project file of this conversation is {to}. Edits apply there.")
                }
            },
            Self::OutsideChanges {
                entries,
                more,
                undone,
                own_undone,
                rewritten,
                pruned,
            } => {
                let mut text = String::from(
                    "Since your previous turn, the project changed outside this conversation.",
                );
                if *undone > 0 {
                    text.push_str(&format!(" Undo moved it back {undone} {}.", steps(*undone)));
                }
                if *own_undone > 0 {
                    let noun = if *own_undone == 1 { "edit" } else { "edits" };
                    let pronoun = if *own_undone == 1 { "it" } else { "they" };
                    let verb = if *own_undone == 1 { "stands" } else { "stand" };
                    text.push_str(&format!(
                        " Undo also removed {own_undone} of your own {noun} since then; do \
                         not assume {pronoun} still {verb}."
                    ));
                }
                if !entries.is_empty() {
                    let facts: Vec<Value> = entries.iter().map(outside_entry_fact).collect();
                    text.push_str(&format!(
                        " Edits by others, newest first: {}.",
                        Value::Array(facts)
                    ));
                }
                if *more > 0 {
                    text.push_str(&format!(" {more} more {}.", more_edits(*more)));
                }
                if *rewritten {
                    text.push_str(
                        " The history before your previous turn was rewritten, so earlier edits \
                         you saw may be gone.",
                    );
                }
                if *pruned {
                    text.push_str(
                        " History cleanup dropped earlier entries, so edits you saw before your \
                         previous turn are no longer kept; none were replaced.",
                    );
                }
                text
            }
            Self::Budget {
                rounds_left,
                context_share,
            } => {
                let mut lines = Vec::new();
                if let Some(rounds) = rounds_left {
                    let plural = if *rounds == 1 { "" } else { "s" };
                    lines.push(format!(
                        "You have {rounds} tool round{plural} left in this turn. Write or answer \
                         with what you have now; if something is still missing, say what it is."
                    ));
                }
                if let Some(share) = context_share {
                    lines.push(format!(
                        "This turn has used about {share}% of the model's context window. Keep \
                         the remaining work small and summarize what you already found."
                    ));
                }
                lines.join(" ")
            }
            Self::ToolSurface {
                added,
                removed,
                permission,
            } => {
                let mut text = String::new();
                if !added.is_empty() || !removed.is_empty() {
                    text.push_str("Your tools changed since earlier in this conversation.");
                    if !added.is_empty() {
                        text.push_str(&format!(" Added: {}.", added.join(", ")));
                    }
                    if !removed.is_empty() {
                        text.push_str(&format!(" Removed: {}.", removed.join(", ")));
                        text.push_str(
                            " Do not call removed tools; earlier calls to them in this \
                             conversation cannot be repeated.",
                        );
                    }
                }
                if let Some(change) = permission {
                    if !text.is_empty() {
                        text.push(' ');
                    }
                    text.push_str(&format!(
                        "Permission mode changed from {} to {}.",
                        permission_wire(change.from),
                        permission_wire(change.to)
                    ));
                }
                text
            }
            Self::ExternalActivity {
                source,
                revision,
                calls,
                ..
            } => {
                let surface = match source {
                    ExternalSource::Terminal => "terminal",
                    ExternalSource::Http => "HTTP",
                };
                let tools: Vec<&str> = calls.iter().map(|call| call.tool.as_str()).collect();
                format!(
                    "External {surface} activity at revision {revision}: {}.",
                    tools.join(", ")
                )
            }
        }
    }

    /// A copy whose paths, entries and counts fit the saved bound.
    fn bounded(&self) -> Self {
        match self {
            Self::ProjectBound { from, to, cause } => Self::ProjectBound {
                from: from.as_ref().map(|path| bounded_path(path)),
                to: bounded_path(to),
                cause: *cause,
            },
            Self::OutsideChanges {
                entries,
                more,
                undone,
                own_undone,
                rewritten,
                pruned,
            } => {
                let mut entries = entries.clone();
                let mut more = *more;
                if entries.len() > MAX_OUTSIDE_ENTRIES {
                    more += entries.len() - MAX_OUTSIDE_ENTRIES;
                    entries.truncate(MAX_OUTSIDE_ENTRIES);
                }
                Self::OutsideChanges {
                    entries,
                    more,
                    undone: *undone,
                    own_undone: *own_undone,
                    rewritten: *rewritten,
                    pruned: *pruned,
                }
            }
            Self::ToolSurface {
                added,
                removed,
                permission,
            } => Self::ToolSurface {
                added: bounded_names(added),
                removed: bounded_names(removed),
                permission: *permission,
            },
            Self::Budget {
                rounds_left,
                context_share,
            } => Self::Budget {
                rounds_left: rounds_left.map(|rounds| rounds.min(MAX_BUDGET_ROUNDS)),
                context_share: context_share.map(|share| share.min(100)),
            },
            Self::ExternalActivity {
                source,
                operation,
                revision,
                calls,
            } => Self::ExternalActivity {
                source: *source,
                operation: clip_chars(operation, MAX_TOOL_NAME_CHARS),
                revision: *revision,
                calls: calls
                    .iter()
                    .take(MAX_EXTERNAL_CALLS)
                    .map(ExternalCallEntry::bounded)
                    .collect(),
            },
        }
    }

    /// The notice that tells the model how a turn's tool surface changed, or
    /// `None` when the previous surface and the new one are the same.
    pub fn tool_surface_change(previous: &ToolSurface, next: &ToolSurface) -> Option<Self> {
        let was: BTreeSet<&str> = previous.names.iter().map(String::as_str).collect();
        let is: BTreeSet<&str> = next.names.iter().map(String::as_str).collect();
        let added: Vec<String> = is.difference(&was).map(|name| (*name).to_owned()).collect();
        let removed: Vec<String> = was.difference(&is).map(|name| (*name).to_owned()).collect();
        let permission = (previous.permission != next.permission).then_some(PermissionChange {
            from: previous.permission,
            to: next.permission,
        });
        if added.is_empty() && removed.is_empty() && permission.is_none() {
            return None;
        }
        Some(Self::ToolSurface {
            added,
            removed,
            permission,
        })
    }
}

fn valid_name(name: &str) -> bool {
    !name.is_empty() && name.chars().count() <= MAX_TOOL_NAME_CHARS
}

fn bounded_names(names: &[String]) -> Vec<String> {
    names
        .iter()
        .take(MAX_TOOL_SURFACE_NAMES)
        .map(|name| {
            if name.chars().count() <= MAX_TOOL_NAME_CHARS {
                return name.clone();
            }
            let mut clipped: String = name
                .chars()
                .take(MAX_TOOL_NAME_CHARS.saturating_sub(1))
                .collect();
            clipped.push('…');
            clipped
        })
        .collect()
}

fn permission_wire(permission: SessionPermission) -> String {
    serde_json::to_value(permission)
        .ok()
        .and_then(|value| value.as_str().map(str::to_owned))
        .unwrap_or_default()
}

fn valid_outside_entry(entry: &OutsideEntry) -> bool {
    let bounded_author = match &entry.author {
        Author::Person | Author::Outside => true,
        Author::Agent { session } => session.as_ref().is_none_or(|session| {
            !session.is_empty() && session.chars().count() <= MAX_OUTSIDE_AUTHOR_CHARS
        }),
        Author::Client { owner } => {
            !owner.is_empty() && owner.chars().count() <= MAX_OUTSIDE_AUTHOR_CHARS
        }
    };
    bounded_author && entry.changes.changes.len() <= oc_dsl::change::MAX_CHANGES
}

fn outside_entry_fact(entry: &OutsideEntry) -> Value {
    let mut fact = serde_json::Map::new();
    fact.insert(
        "author".into(),
        serde_json::to_value(&entry.author).unwrap_or(Value::Null),
    );
    if !entry.cause.is_edit() {
        fact.insert(
            "cause".into(),
            serde_json::to_value(entry.cause).unwrap_or(Value::Null),
        );
    }
    fact.insert(
        "changes".into(),
        serde_json::to_value(&entry.changes).unwrap_or(Value::Null),
    );
    Value::Object(fact)
}

fn steps(count: usize) -> &'static str {
    if count == 1 { "step" } else { "steps" }
}

fn more_edits(count: usize) -> &'static str {
    if count == 1 {
        "edit is not listed"
    } else {
        "edits are not listed"
    }
}

fn clip_chars(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        return text.to_owned();
    }
    let mut clipped: String = text.chars().take(max.saturating_sub(1)).collect();
    clipped.push('…');
    clipped
}

fn bounded_path(path: &str) -> String {
    if path.chars().count() <= MAX_NOTICE_PATH_CHARS {
        return path.to_owned();
    }
    let mut clipped: String = path
        .chars()
        .take(MAX_NOTICE_PATH_CHARS.saturating_sub(1))
        .collect();
    clipped.push('…');
    clipped
}

/// The saved row a notice becomes: a user-kind row whose metadata carries the
/// typed value and whose content is the text the model reads.
pub fn notice_row(notice: &HostNotice) -> Value {
    let notice = notice.bounded();
    let meta = MessageMeta::HostNotice {
        notice: Some(notice.clone()),
    };
    message_protocol::typed_row(meta, notice.model_text())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chosen_text_names_the_old_path_only_when_there_is_one() {
        let bound = HostNotice::ProjectBound {
            from: Some("/songs/old.ocp".into()),
            to: "/songs/new.ocp".into(),
            cause: BindCause::Chosen,
        };
        assert!(bound.model_text().contains("/songs/old.ocp"));
        let fresh = HostNotice::ProjectBound {
            from: None,
            to: "/songs/new.ocp".into(),
            cause: BindCause::Chosen,
        };
        assert!(!fresh.model_text().contains("referred to"));
        assert!(fresh.model_text().contains("/songs/new.ocp"));
    }

    #[test]
    fn moved_text_names_both_paths() {
        let moved = HostNotice::ProjectBound {
            from: Some("/songs/old.ocp".into()),
            to: "/songs/new.ocp".into(),
            cause: BindCause::Moved,
        };
        let text = moved.model_text();
        assert!(text.contains("/songs/old.ocp"));
        assert!(text.contains("/songs/new.ocp"));
        assert!(text.contains("moved"));
    }

    #[test]
    fn a_notice_row_carries_the_typed_value_and_derived_text() {
        let notice = HostNotice::ProjectBound {
            from: None,
            to: "/songs/song.ocp".into(),
            cause: BindCause::Chosen,
        };
        let row = notice_row(&notice);
        assert_eq!(row["role"], "user");
        assert_eq!(row["message_meta"]["version"], 1);
        assert_eq!(row["message_meta"]["kind"], "host_notice");
        assert_eq!(row["message_meta"]["notice"]["kind"], "project_bound");
        assert_eq!(row["message_meta"]["notice"]["to"], "/songs/song.ocp");
        assert_eq!(row["content"], notice.model_text());
        assert!(notice.pinned());
        assert!(notice.valid());
    }

    #[test]
    fn an_oversized_path_is_clipped_when_the_row_is_written() {
        let long = "x".repeat(MAX_NOTICE_PATH_CHARS + 20);
        let row = notice_row(&HostNotice::ProjectBound {
            from: None,
            to: long,
            cause: BindCause::Chosen,
        });
        let to = row["message_meta"]["notice"]["to"].as_str().unwrap();
        assert_eq!(to.chars().count(), MAX_NOTICE_PATH_CHARS);
        assert!(to.ends_with('…'));
        let notice: HostNotice =
            serde_json::from_value(row["message_meta"]["notice"].clone()).unwrap();
        assert!(notice.valid(), "a saved notice stays readable");
    }

    #[test]
    fn pruned_and_rewritten_histories_read_as_different_events() {
        let notice = |rewritten, pruned| HostNotice::OutsideChanges {
            entries: Vec::new(),
            more: 0,
            undone: 0,
            own_undone: 0,
            rewritten,
            pruned,
        };
        let pruned = notice(false, true).model_text();
        assert!(
            pruned.contains("cleanup dropped earlier entries"),
            "{pruned}"
        );
        assert!(!pruned.contains("rewritten"), "{pruned}");
        let rewritten = notice(true, false).model_text();
        assert!(rewritten.contains("was rewritten"), "{rewritten}");
        assert!(!rewritten.contains("cleanup dropped"), "{rewritten}");
    }

    #[test]
    fn a_tool_surface_notice_lists_only_the_applicable_sentences() {
        let added = HostNotice::ToolSurface {
            added: vec!["tracks_add".into()],
            removed: Vec::new(),
            permission: None,
        };
        let text = added.model_text();
        assert!(text.contains("Added: tracks_add."));
        assert!(!text.contains("Removed:"));
        assert!(!text.contains("Do not call removed tools"));
        assert!(!text.contains("Permission mode"));

        let removed = HostNotice::ToolSurface {
            added: Vec::new(),
            removed: vec!["tracks_remove".into()],
            permission: None,
        };
        let text = removed.model_text();
        assert!(text.contains("Removed: tracks_remove."));
        assert!(text.contains("Do not call removed tools"));
        assert!(!text.contains("Added:"));

        let permission = HostNotice::ToolSurface {
            added: Vec::new(),
            removed: Vec::new(),
            permission: Some(PermissionChange {
                from: SessionPermission::RequireApproval,
                to: SessionPermission::Write,
            }),
        };
        assert_eq!(
            permission.model_text(),
            "Permission mode changed from require_approval to write."
        );
        assert!(permission.pinned());
        assert!(permission.valid());
    }

    #[test]
    fn a_budget_notice_derives_its_text_from_the_typed_value() {
        let both = HostNotice::Budget {
            rounds_left: Some(3),
            context_share: Some(61),
        };
        let text = both.model_text();
        assert!(text.contains("3 tool rounds left"));
        assert!(text.contains("61% of the model's context window"));
        assert!(both.valid());
        let rounds = HostNotice::Budget {
            rounds_left: Some(1),
            context_share: None,
        };
        assert!(rounds.model_text().contains("1 tool round left"));
        assert!(!rounds.model_text().contains("context window"));
        let context = HostNotice::Budget {
            rounds_left: None,
            context_share: Some(75),
        };
        assert!(!context.model_text().contains("tool round"));
        assert!(context.model_text().contains("75%"));
    }

    #[test]
    fn a_budget_notice_has_single_spaces_at_its_line_breaks() {
        let text = HostNotice::Budget {
            rounds_left: Some(3),
            context_share: Some(61),
        }
        .model_text();
        assert_eq!(
            text,
            "You have 3 tool rounds left in this turn. Write or answer with what you have now; \
             if something is still missing, say what it is. This turn has used about 61% of the \
             model's context window. Keep the remaining work small and summarize what you already \
             found."
        );
    }

    #[test]
    fn a_budget_notice_refuses_an_unbounded_share_or_count() {
        assert!(
            !HostNotice::Budget {
                rounds_left: Some(MAX_BUDGET_ROUNDS + 1),
                context_share: None,
            }
            .valid()
        );
        assert!(
            !HostNotice::Budget {
                rounds_left: None,
                context_share: Some(101),
            }
            .valid()
        );
        let row = notice_row(&HostNotice::Budget {
            rounds_left: None,
            context_share: Some(101),
        });
        let notice: HostNotice =
            serde_json::from_value(row["message_meta"]["notice"].clone()).unwrap();
        assert!(notice.valid(), "the written row stays readable");
    }

    #[test]
    fn a_tool_surface_notice_is_bounded_when_written() {
        let names: Vec<String> = (0..MAX_TOOL_SURFACE_NAMES + 2)
            .map(|index| format!("tool_{index}"))
            .collect();
        let long = "x".repeat(MAX_TOOL_NAME_CHARS + 20);
        let row = notice_row(&HostNotice::ToolSurface {
            added: names,
            removed: vec![long],
            permission: None,
        });
        let notice: HostNotice =
            serde_json::from_value(row["message_meta"]["notice"].clone()).unwrap();
        let HostNotice::ToolSurface { added, removed, .. } = notice else {
            panic!("expected a tool surface notice");
        };
        assert_eq!(added.len(), MAX_TOOL_SURFACE_NAMES);
        assert_eq!(removed[0].chars().count(), MAX_TOOL_NAME_CHARS);
        assert!(removed[0].ends_with('…'));
    }
}
