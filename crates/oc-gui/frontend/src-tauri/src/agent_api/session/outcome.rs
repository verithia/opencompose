//! A committed request can retry its completion stages without running tools.
use super::{
    AppStateInner, Binding, Client, Deserialize, Error, Result, Serialize, Value,
    execution::{Version, idle},
    json,
};
use crate::ai::sessions::TerminalArchive;
use std::path::PathBuf;

#[cfg(test)]
thread_local! {
    pub(super) static FAIL_HISTORY: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    /// Simulate a lost acknowledgement after the archive append.
    pub(super) static FAIL_ARCHIVE_ACK: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

#[derive(Debug, Clone, Copy, Deserialize, PartialEq, Eq, Serialize)]
#[serde(tag = "state", content = "code", rename_all = "snake_case")]
pub(super) enum Stage {
    Pending,
    Done,
    Failed(Error),
    Skipped,
    Superseded,
}

impl Stage {
    pub(super) fn unfinished(self) -> bool {
        matches!(self, Self::Pending | Self::Failed(_))
            && self != Self::Failed(Error::ResultExpired)
    }

    fn error(self) -> Option<Error> {
        match self {
            Self::Pending => Some(Error::Indeterminate),
            Self::Failed(error) => Some(error),
            Self::Superseded => Some(Error::Stale),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub(super) struct Commit {
    pub host: String,
    pub destination: PathBuf,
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
    AwaitReopen,
    Inspect,
}

impl Commit {
    pub fn unfinished(&self) -> bool {
        [self.journaled, self.persisted, self.archived]
            .into_iter()
            .any(Stage::unfinished)
    }

    pub fn response(&self, recorded: bool, acknowledged: Stage) -> Value {
        let stages = [self.journaled, self.persisted, self.archived, acknowledged];
        let code = stages.into_iter().find_map(Stage::error);
        let retry = if (!recorded && acknowledged != Stage::Done)
            || self.archived == Stage::Failed(Error::ResultExpired)
        {
            Retry::Inspect
        } else if stages.contains(&Stage::Superseded) {
            Retry::AwaitReopen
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
            if matches!(key.as_str(), "path" | "source_render") {
                return None;
            }
            let value = if key == "audio" {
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
    pub(super) fn settle_document(&self, binding: &Binding, commit: &mut Commit) {
        let mut inner = self.state.lock_inner();
        let same = commit.host == binding.host
            && inner.file_path.as_ref() == Some(&commit.destination)
            && Version::of(&inner) == commit.version
            && Binding::installed(&self.host.id, &inner)
                .is_ok_and(|live| live.host == binding.host);
        if !same {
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
                Ok(()) => Stage::Done,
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
        if commit.archived.unfinished() {
            let archive = self
                .host
                .store
                .record_terminal_once(
                    &binding.session,
                    operation,
                    tools,
                    commit.version.revision(),
                    commit.audition.then_some(&mut *result),
                    recovery,
                )
                .map_err(|_| Error::SessionStore);
            #[cfg(test)]
            let archive = if FAIL_ARCHIVE_ACK.replace(false) {
                Err(Error::SessionStore)
            } else {
                archive
            };
            commit.archived = match archive {
                Ok(TerminalArchive::Recorded) => Stage::Done,
                Ok(TerminalArchive::AudioExpired) => Stage::Failed(Error::ResultExpired),
                Err(error) => Stage::Failed(error),
            };
        }
        if commit.audition && commit.archived != Stage::Done {
            *result = archive_preview(result);
        }
    }
}
