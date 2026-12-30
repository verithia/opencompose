//! A committed request can retry its completion stages without running tools.
use super::{
    AppStateInner, Binding, Client, Deserialize, Error, Result, Serialize, Value,
    execution::{Version, idle},
    json,
};
use crate::{
    ai::{host_notice::ExternalCallEntry, sessions::TerminalArchive},
    state::HistoryCursor,
};
use std::path::PathBuf;

#[cfg(test)]
thread_local! {
    pub(super) static FAIL_HISTORY: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    /// Simulate a lost acknowledgement after the archive append.
    pub(super) static FAIL_ARCHIVE_ACK: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

#[derive(Clone, Copy, Serialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum ActivityStatus {
    Running,
    Done,
    Failed,
    Cancelled,
}

fn activity_payload(
    binding: &Binding,
    operation: &str,
    revision: u64,
    status: ActivityStatus,
    calls: &[ExternalCallEntry],
) -> Value {
    json!({
        "session_id": binding.session,
        "operation": operation,
        "source": "terminal",
        "status": status,
        "revision": revision,
        "calls": calls,
    })
}

#[derive(Debug, Clone, Copy, Deserialize, PartialEq, Eq, Serialize)]
#[serde(tag = "state", content = "code", rename_all = "snake_case")]
pub(super) enum Stage {
    Pending,
    Done,
    Failed(Error),
    Skipped,
    Superseded,
    Unconfirmed,
}

impl Stage {
    pub(super) fn unfinished(self) -> bool {
        matches!(self, Self::Pending | Self::Failed(_))
            && self != Self::Failed(Error::ResultExpired)
    }

    fn error(self) -> Option<Error> {
        match self {
            Self::Pending | Self::Unconfirmed => Some(Error::Indeterminate),
            Self::Failed(error) => Some(error),
            Self::Superseded => Some(Error::Stale),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub(super) struct DocumentEvidence {
    /// Hash the bytes the in-place writer publishes, including any supplied header.
    pub source_sha256: String,
    pub history: Option<HistoryCursor>,
    /// Source epoch after an omitted header becomes explicit on disk.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub saved_content_epoch: Option<u64>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub(super) struct Commit {
    pub host: String,
    pub destination: PathBuf,
    #[serde(default)]
    pub document: Option<DocumentEvidence>,
    #[serde(default)]
    pub calls: Vec<ExternalCallEntry>,
    #[serde(default)]
    pub history_entry_id: Option<u64>,
    pub version: Version,
    pub acknowledged: Stage,
    pub audition: bool,
    pub reply: Value,
    pub journaled: Stage,
    pub persisted: Stage,
    pub archived: Stage,
}

#[derive(Serialize)]
#[serde(rename_all = "snake_case")]
enum Retry {
    None,
    Resume,
    Inspect,
}

impl Commit {
    fn acknowledge_saved_header(&mut self) {
        if let Some(epoch) = self
            .document
            .as_ref()
            .and_then(|doc| doc.saved_content_epoch)
        {
            self.version = self.version.with_content_epoch(epoch);
            self.reply["content_epoch"] = json!(epoch);
        }
    }

    pub fn unfinished(&self) -> bool {
        [self.journaled, self.persisted, self.archived]
            .into_iter()
            .any(Stage::unfinished)
    }

    pub fn response(&self, recorded: bool, acknowledged: Stage) -> Value {
        let stages = [self.journaled, self.persisted, self.archived, acknowledged];
        let code = stages.into_iter().find_map(Stage::error);
        let retry = if (!recorded && acknowledged != Stage::Done)
            || stages.contains(&Stage::Unconfirmed)
            || stages.contains(&Stage::Superseded)
            || self.archived == Stage::Failed(Error::ResultExpired)
        {
            Retry::Inspect
        } else if self.unfinished() || acknowledged != Stage::Done {
            Retry::Resume
        } else {
            Retry::None
        };
        let mut reply = self.reply.clone();
        reply["ok"] = json!(code.is_none());
        reply["code"] = json!(code);
        reply["outcome"] = json!({
            "version": self.version,
            "applied": if self.audition { Stage::Skipped } else { Stage::Done },
            "recorded": recorded,
            "journaled": self.journaled,
            "persisted": self.persisted,
            "archived": self.archived,
            "acknowledged": acknowledged,
            "retry": retry,
        });
        reply
    }
}

fn checked_history(inner: &mut AppStateInner) -> Result<()> {
    #[cfg(test)]
    if FAIL_HISTORY.replace(false) {
        return Err(Error::History);
    }
    inner.try_sync_history().map_err(|_| Error::History)
}

pub(super) fn archive_preview(result: &Value) -> Value {
    let Some(object) = result.as_object() else {
        return result.clone();
    };
    let fields = object
        .iter()
        .filter_map(|(key, value)| {
            if matches!(key.as_str(), "path" | "source_render" | "manifest_path") {
                return None;
            }
            let value = if matches!(key.as_str(), "stems" | "signal_stems" | "retained_sources")
                && let Some(rows) = value.as_array()
            {
                Value::Array(rows.iter().map(archive_preview).collect())
            } else if key == "audio" {
                value
                    .as_object()
                    .map(|audio| {
                        Value::Object(
                            audio
                                .iter()
                                .filter(|(key, _)| key.as_str() != "base64")
                                .map(|(key, value)| (key.clone(), value.clone()))
                                .collect(),
                        )
                    })
                    .unwrap_or_else(|| value.clone())
            } else {
                value.clone()
            };
            Some((key.clone(), value))
        })
        .collect();
    Value::Object(fields)
}

impl Client<'_> {
    pub(super) fn publish_activity(
        &self,
        binding: &Binding,
        operation: &str,
        revision: u64,
        status: ActivityStatus,
        calls: &[ExternalCallEntry],
    ) {
        if !self.host.standalone() {
            let external_activity = activity_payload(binding, operation, revision, status, calls);
            (self.emit_activity)(json!({ "external_activity": external_activity }));
        }
    }

    pub(super) fn settle_uncommitted_activity(
        &self,
        binding: &Binding,
        operation: &str,
        revision: u64,
        status: ActivityStatus,
        calls: &[ExternalCallEntry],
        recovery: bool,
    ) {
        match self.host.store.record_terminal_once(
            &binding.session,
            operation,
            "",
            calls,
            revision,
            None,
            None,
            recovery,
        ) {
            Ok(TerminalArchive::Recorded { meta, .. }) if !self.host.standalone() => {
                let mut activity = activity_payload(binding, operation, revision, status, calls);
                activity["meta"] = json!({"updated": meta.updated, "tokens": meta.tokens});
                (self.emit_activity)(json!({"external_activity": activity}));
            }
            Err(error) => log::warn!("[session] archive failed for {operation}: {error}"),
            _ => {}
        }
    }

    pub(super) fn settle_document(&self, binding: &Binding, commit: &mut Commit) {
        let mut inner = self.state.lock_inner();
        if commit.host != binding.host {
            let history = commit
                .document
                .as_ref()
                .and_then(|document| document.history.as_ref())
                .is_some_and(|history| history.matches(&inner.undo));
            let same_path = inner.file_path.as_ref() == Some(&commit.destination);
            drop(inner);
            let bytes = same_path
                && commit.document.as_ref().is_some_and(|document| {
                    crate::project_data::content_sha256(&binding.project).as_deref()
                        == Some(&document.source_sha256)
                });
            // A reopened host can verify visible bytes and the cursor it
            // loaded alongside them. It never writes on behalf of the old edit.
            if commit.journaled.unfinished() {
                commit.journaled = if bytes && history {
                    Stage::Done
                } else {
                    Stage::Unconfirmed
                };
            }
            if commit.persisted.unfinished() {
                commit.persisted = if bytes {
                    Stage::Done
                } else {
                    Stage::Unconfirmed
                };
            }
            if bytes {
                commit.acknowledge_saved_header();
            }
            return;
        }
        let same_document = inner.file_path.as_ref() == Some(&commit.destination)
            && Binding::installed(&self.host.id, &inner)
                .is_ok_and(|live| live.host == binding.host);
        let version = Version::of(&inner);
        if same_document
            && version.follows_header_save(commit.version)
            && commit.document.as_ref().is_some_and(|document| {
                document.saved_content_epoch == Some(version.content_epoch())
                    && inner.project_file.as_ref().is_some_and(|file| {
                        file.hex_digest() == document.source_sha256
                            && crate::project_data::content_sha256_bytes(
                                inner.dsl_source.as_bytes(),
                            )
                            .as_ref()
                                == Some(&document.source_sha256)
                    })
            })
        {
            commit.acknowledge_saved_header();
            commit.persisted = Stage::Done;
        }
        if !same_document || version != commit.version {
            if commit.journaled.unfinished() {
                commit.journaled = Stage::Superseded;
            }
            if commit.persisted.unfinished() {
                commit.persisted = Stage::Superseded;
            }
            return;
        }
        if let Err(error) = idle(&inner) {
            if commit.journaled.unfinished() {
                commit.journaled = Stage::Failed(error);
            }
            if commit.persisted.unfinished() {
                commit.persisted = Stage::Failed(error);
            }
            return;
        }
        if commit.journaled.unfinished() {
            commit.journaled = if !inner.undo.journaled() {
                Stage::Skipped
            } else if inner.history_move.is_some() {
                Stage::Failed(Error::History)
            } else {
                match checked_history(&mut inner) {
                    Ok(()) => Stage::Done,
                    Err(error) => Stage::Failed(error),
                }
            };
        }
        drop(inner);
        if commit.persisted.unfinished() {
            commit.persisted = match self.flush_standalone(binding) {
                Ok(()) => {
                    let version = Version::of(&self.state.lock_inner());
                    if version.follows_header_save(commit.version) {
                        commit.acknowledge_saved_header();
                    }
                    Stage::Done
                }
                Err(error) => Stage::Failed(error),
            };
        }
    }

    pub(super) fn settle_archive(
        &self,
        binding: &Binding,
        operation: &str,
        tools: &str,
        commit: &mut Commit,
        result: &mut Value,
        recovery: bool,
    ) {
        let mut recorded_gui = None;
        if commit.archived.unfinished() {
            let history_id = commit.history_entry_id.or_else(|| {
                commit
                    .document
                    .as_ref()
                    .and_then(|document| document.history.as_ref())
                    .and_then(HistoryCursor::entry_id)
            });
            let archive = self
                .host
                .store
                .record_terminal_once(
                    &binding.session,
                    operation,
                    tools,
                    &commit.calls,
                    commit.version.revision(),
                    history_id,
                    commit.audition.then_some(&mut *result),
                    recovery,
                )
                .map_err(|error| {
                    log::warn!("[session] archive failed for {operation}: {error}");
                    Error::SessionStore
                });
            #[cfg(test)]
            let archive = if FAIL_ARCHIVE_ACK.replace(false) {
                Err(Error::SessionStore)
            } else {
                archive
            };
            commit.archived = match archive {
                Ok(TerminalArchive::Recorded { rows, meta }) => {
                    recorded_gui = Some((rows, meta));
                    Stage::Done
                }
                Ok(TerminalArchive::AudioExpired) => Stage::Failed(Error::ResultExpired),
                Ok(TerminalArchive::Unconfirmed) => Stage::Unconfirmed,
                Err(error) => Stage::Failed(error),
            };
        }
        if commit.audition && commit.archived != Stage::Done {
            *result = archive_preview(result);
        }
        if let Some((rows, meta)) = recorded_gui
            && !self.host.standalone()
        {
            let auditions: Vec<Value> = rows
                .into_iter()
                .filter(|row| {
                    crate::ai::sessions::message_kind(row)
                        == Some(crate::ai::sessions::MessageKind::Audition)
                })
                .collect();
            let mut activity = activity_payload(
                binding,
                operation,
                commit.version.revision(),
                ActivityStatus::Done,
                &commit.calls,
            );
            activity["meta"] = json!({"updated": meta.updated, "tokens": meta.tokens});
            if !auditions.is_empty() {
                activity["auditions"] = json!(auditions);
            }
            (self.emit_activity)(json!({"external_activity": activity}));
        }
    }
}
