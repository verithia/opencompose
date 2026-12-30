//! One activity record per HTTP tool call, addressed to the conversation at admission.
use super::{AppHandle, AppState, Emitter, Manager, ToolError, ToolId, Value, json, session};
use crate::ai::host_notice::{ExternalCallEntry, ExternalCallStatus, ExternalSource};
use crate::ai::sessions::Store;
use crate::state::AppStateInner;

pub(super) fn dispatch(
    app: &AppHandle,
    bound_session: Option<&str>,
    tool: &str,
    args: &Value,
    description: Option<&str>,
    caller: &str,
) -> Result<Value, ToolError> {
    let state = app.state::<AppState>();
    let activity = if app
        .try_state::<session::Host>()
        .is_some_and(|host| host.standalone())
    {
        None
    } else {
        Activity::begin(&state.lock_inner(), bound_session, tool, args, description)
    };
    if let Some(activity) = &activity {
        activity.emit(app);
    }
    let outcome = super::dispatch(app, tool, args, caller);
    if let Some(mut activity) = activity {
        activity.finish(&state, &outcome);
        activity.emit(app);
        // Archive after completion has reached the live conversation and
        // outside the document lock. Storage errors cannot undo a tool call.
        if activity.archive(&Store::config()).is_err() {
            log::warn!(
                "[agent] could not archive HTTP activity {}",
                activity.operation
            );
        }
    }
    outcome
}

struct Activity {
    session_id: String,
    operation: String,
    document_start: u64,
    revision: u64,
    known_tool: bool,
    call: ExternalCallEntry,
}

impl Activity {
    fn begin(
        inner: &AppStateInner,
        bound_session: Option<&str>,
        tool: &str,
        args: &Value,
        description: Option<&str>,
    ) -> Option<Self> {
        let session_id =
            bound_session.or_else(|| inner.session_lock.as_ref().map(|s| s.id.as_str()))?;
        let operation = format!("http-{}", super::make_token().ok()?);
        let tool = ToolId::parse(&tool.replace('.', "_"));
        Some(Self {
            session_id: session_id.to_owned(),
            operation,
            document_start: inner.document_start,
            revision: inner.revision,
            known_tool: tool.is_some(),
            call: ExternalCallEntry {
                tool: tool.map_or("unknown_tool", ToolId::name).to_owned(),
                description: description.map(str::to_owned),
                status: None,
                args_preview: tool.and_then(|_| session::bounded_args_preview(args)),
                ok: true,
                error_code: None,
                error_message: None,
                result_preview: None,
                result_sha: None,
                warnings: 0,
                changed: false,
            },
        })
    }

    fn finish(&mut self, state: &AppState, outcome: &Result<Value, ToolError>) {
        {
            let inner = state.lock_inner();
            if self.document_start == inner.document_start {
                self.revision = inner.revision;
            }
        }
        self.call.ok = match outcome {
            Ok(value) => {
                let ok = value["ok"] != false && value["valid"] != false;
                if !ok {
                    self.call.error_code =
                        Some(value["code"].as_str().unwrap_or("tool_failed").into());
                    self.call.error_message = value["error"]
                        .as_str()
                        .or_else(|| value["message"].as_str())
                        .map(session::sanitize_error_message);
                }
                self.call.result_preview = session::bounded_result_preview(value);
                self.call.warnings = value["warnings"].as_array().map_or(0, Vec::len);
                self.call.changed = ok && value["changed"].as_bool().unwrap_or(false);
                ok
            }
            Err(error) => {
                self.call.error_code = Some(error.kind().unwrap_or("tool_failed").into());
                self.call.error_message = if self.known_tool {
                    Some(session::sanitize_error_message(&error.message))
                } else {
                    Some("Unknown tool".into())
                };
                false
            }
        };
        self.call.status = Some(if self.call.ok {
            ExternalCallStatus::Done
        } else {
            ExternalCallStatus::Failed
        });
    }

    fn payload(&self) -> Value {
        let status = self
            .call
            .status
            .map_or_else(|| json!("running"), |status| json!(status));
        json!({
            "external_activity": {
                "session_id": self.session_id,
                "operation": self.operation,
                "source": ExternalSource::Http,
                "status": status,
                "revision": self.revision,
                "calls": [&self.call],
            }
        })
    }

    fn emit(&self, app: &AppHandle) {
        let _ = app.emit(crate::commands::AUTO_SESSION_EVENT, self.payload());
    }

    fn archive(&self, store: &Store) -> Result<(), String> {
        store.record_external_activity(
            &self.session_id,
            ExternalSource::Http,
            &self.operation,
            self.revision,
            std::slice::from_ref(&self.call),
        )?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::OpenSessionLock;

    #[test]
    fn external_description_http_activity_finishes_and_archives_in_the_original_conversation() {
        let root = tempfile::tempdir().unwrap();
        let store = Store::new(root.path().join("sessions"));
        let first = store.create(None, None, Some("First"), None).unwrap();
        let second = store.create(None, None, Some("Second"), None).unwrap();
        let state = AppState::new();
        let select = |id: &str| {
            state.lock_inner().session_lock = Some(OpenSessionLock {
                id: id.to_owned(),
                _guard: store.acquire_lock(id).unwrap(),
            });
        };
        select(&first.id);
        let title = "Trim 2.5 dB at 1 kHz";
        let start = |bound_session| {
            Activity::begin(
                &state.lock_inner(),
                bound_session,
                "project_get",
                &json!({}),
                Some(title),
            )
            .unwrap()
        };
        let mut call = start(None);
        let live = call.payload();
        assert_eq!(live["external_activity"]["status"], "running");
        assert_eq!(live["external_activity"]["calls"][0]["description"], title);
        select(&second.id);

        let explicitly_bound = start(Some(&first.id));
        assert_eq!(explicitly_bound.session_id, first.id);
        assert_ne!(explicitly_bound.operation, call.operation);
        call.finish(&state, &Err(ToolError::new("tool_failed", "Read failed")));
        let finished = call.payload();
        assert_eq!(finished["external_activity"]["session_id"], first.id);
        assert_eq!(
            finished["external_activity"]["operation"],
            live["external_activity"]["operation"]
        );
        assert_eq!(
            finished["external_activity"]["calls"][0]["status"],
            "failed"
        );
        call.archive(&store).unwrap();
        let loaded = store.load(&first.id).unwrap();
        assert_eq!(loaded.messages.len(), 1);
        let notice = &loaded.messages[0]["message_meta"]["notice"];
        assert_eq!(notice["operation"], call.operation);
        assert_eq!(notice["source"], "http");
        assert_eq!(notice["calls"][0]["description"], title);
        assert_eq!(notice["calls"][0]["status"], "failed");
        assert!(store.load(&second.id).unwrap().messages.is_empty());
    }
}
