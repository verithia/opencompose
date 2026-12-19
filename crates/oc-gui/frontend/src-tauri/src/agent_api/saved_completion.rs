//! Explicit project and conversation ownership for saved HTTP provider turns.

use super::*;
use crate::ai::{session_usage, sessions};
use crate::commands::AiProviderEntry;
use std::path::Path;

pub(super) struct Binding {
    id: String,
    project: std::path::PathBuf,
}

impl Binding {
    pub(super) fn parse(value: &Value) -> Result<Option<Self>, String> {
        match (value.get("session_id"), value.get("project_path")) {
            (None | Some(Value::Null), None | Some(Value::Null)) => Ok(None),
            (Some(Value::String(id)), Some(Value::String(project)))
                if !id.is_empty() && id.len() <= 100 && Path::new(project).is_absolute() =>
            {
                Ok(Some(Self {
                    id: id.clone(),
                    project: project.into(),
                }))
            }
            _ => Err("Saved turns require session_id and an absolute project_path".into()),
        }
    }

    pub(super) fn id(&self) -> &str {
        &self.id
    }

    pub(super) fn project(&self) -> &Path {
        &self.project
    }

    pub(super) fn caller(&self, app: &AppHandle) -> Result<String, AiError> {
        self.validate(&app.state::<AppState>(), &sessions::Store::config())?;
        Ok(crate::state::http_session_owner(&self.id))
    }

    pub(super) fn validate(
        &self,
        state: &AppState,
        store: &sessions::Store,
    ) -> Result<(), AiError> {
        let (project, workspace) = {
            let inner = state.lock_inner();
            (
                inner.file_path.clone(),
                commands::scoped_workspace(&inner, None),
            )
        };
        let (_, meta) = store
            .find(&self.id)
            .map_err(|error| AiError::new("session_binding", error))?;
        commands::validate_saved_project(
            &self.project,
            project.as_deref(),
            workspace.as_deref(),
            store,
            &meta,
        )
        .map_err(|error| AiError::new("session_binding", error))?;
        // The project path on the request must name the file the conversation
        // is bound to, not merely a file in the same workspace.
        if let Some(mismatch) = sessions::binding_status(&meta, Some(&self.project)).mismatch() {
            return Err(AiError::from(mismatch));
        }
        Ok(())
    }
}

pub(super) struct SavedTurn {
    app: AppHandle,
    id: String,
    request_id: String,
    incarnation: String,
    pub(super) messages: Value,
}

impl SavedTurn {
    pub(super) async fn prepare(
        app: &AppHandle,
        binding: &Binding,
        provider: &AiProviderEntry,
        messages: &Value,
        stats: &crate::ai::timing::TurnStatsHandle,
        request_id: &str,
        tools: bool,
    ) -> Result<Self, AiError> {
        // The same ownership check as a bound tool call, so a wrong binding is
        // the caller's to fix and a later preparation failure is the store's.
        binding.validate(&app.state::<AppState>(), &sessions::Store::config())?;
        let lease = session_usage::SessionLease::admit(
            sessions::Store::config(),
            &binding.id,
            request_id,
            session_usage::Purpose::Chat,
        )
        .map_err(|error| AiError::new(error.code.as_str(), error.message))?;
        let incarnation = lease.update().incarnation;
        stats.set_accounting(lease);
        let prepared = commands::prepare_turn_for(
            app,
            provider,
            messages,
            commands::SavedTurnBinding {
                id: &binding.id,
                request_id: Some(request_id),
                incarnation: &incarnation,
                project: Some(&binding.project),
                document_base: None,
                // The panel surface `/ai/complete` offers when it sends tools,
                // counted as the window it takes.
                tool_tokens: if tools {
                    let clips = app.state::<AppState>().lock_inner().authored.is_some();
                    crate::ai::agent_loop::wire::offered_tool_tokens(None, false, clips)
                } else {
                    0
                },
                surface: None,
                cancel: None,
            },
        )
        .await
        .map_err(AiError::from);
        let prepared = match prepared {
            Ok(prepared) => prepared,
            Err(error) => {
                session_usage::checkpoint_final(
                    stats,
                    app,
                    request_id,
                    session_usage::Purpose::Chat,
                )
                .await;
                return Err(error);
            }
        };
        Ok(Self {
            app: app.clone(),
            id: binding.id.clone(),
            request_id: request_id.to_owned(),
            incarnation,
            messages: prepared.messages,
        })
    }

    pub(super) async fn finish(
        self,
        provider: &AiProviderEntry,
        stats: &crate::ai::timing::TurnStatsHandle,
        reply: Option<&mut Value>,
    ) {
        session_usage::checkpoint_final(
            stats,
            &self.app,
            &self.request_id,
            session_usage::Purpose::Chat,
        )
        .await;
        if let Some(reply) = reply {
            let saved = commands::record_reply_for(
                &self.app,
                &self.id,
                reply,
                provider,
                Some(&self.incarnation),
            )
            .map(|_| ());
            crate::ai_service::save_reply(&self.id, reply, || saved);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn opened(project: &Path) -> AppState {
        let state = AppState::new();
        state.lock_inner().file_path = Some(project.to_owned());
        state
    }

    #[test]
    fn saved_completion_requires_explicit_project_and_session() {
        let absolute = std::env::temp_dir().join("song.ocp");
        assert!(Binding::parse(&json!({})).unwrap().is_none());
        for value in [
            json!({"session_id":"x"}),
            json!({"project_path":absolute}),
            json!({"session_id":"x","project_path":"song.ocp"}),
            json!({"session_id":7,"project_path":absolute}),
        ] {
            assert!(Binding::parse(&value).is_err());
        }
        assert!(
            Binding::parse(&json!({"session_id":"x","project_path":absolute}))
                .unwrap()
                .is_some()
        );
    }

    #[test]
    fn saved_completion_refuses_another_open_project() {
        let root = tempfile::tempdir().unwrap();
        let first = root.path().join("first.ocp");
        let second = root.path().join("second.ocp");
        std::fs::write(&first, "first").unwrap();
        std::fs::write(&second, "second").unwrap();
        let store = sessions::Store::new(root.path().join("sessions"));
        let meta = store
            .create(Some(root.path()), Some(&first), None, None)
            .unwrap();
        let binding = Binding {
            id: meta.id,
            project: first.clone(),
        };
        assert!(binding.validate(&opened(&first), &store).is_ok());
        assert!(binding.validate(&opened(&second), &store).is_err());
        assert!(binding.validate(&AppState::new(), &store).is_err());
    }
    #[test]
    fn saved_tool_caller_requires_a_session_in_the_project_workspace() {
        let root = tempfile::tempdir().unwrap();
        let store = sessions::Store::new(root.path().join("sessions"));
        let first = root.path().join("first");
        let other = root.path().join("other");
        std::fs::create_dir_all(&first).unwrap();
        std::fs::create_dir_all(&other).unwrap();
        let project = first.join("song.ocp");
        std::fs::write(&project, "project").unwrap();
        let meta = store
            .create(Some(&first), Some(&project), Some("Fixture"), None)
            .unwrap();
        let mut binding = Binding {
            id: meta.id,
            project,
        };
        assert!(binding.validate(&opened(&binding.project), &store).is_ok());
        binding.project = other.join("song.ocp");
        std::fs::write(&binding.project, "other").unwrap();
        let state = opened(&binding.project);
        assert!(binding.validate(&state, &store).is_err());
        binding.id = "missing".into();
        assert!(binding.validate(&state, &store).is_err());
    }
    #[test]
    fn a_request_for_another_file_in_the_workspace_refuses_the_binding() {
        let root = tempfile::tempdir().unwrap();
        let store = sessions::Store::new(root.path().join("sessions"));
        let first = root.path().join("first.ocp");
        let second = root.path().join("second.ocp");
        std::fs::write(&first, "first").unwrap();
        std::fs::write(&second, "second").unwrap();
        let meta = store
            .create(Some(root.path()), Some(&first), Some("Fixture"), None)
            .unwrap();
        let binding = Binding {
            id: meta.id,
            project: second.clone(),
        };
        let error = binding.validate(&opened(&second), &store).unwrap_err();
        assert_eq!(error.kind, "session_binding");
        assert_eq!(
            error.detail,
            Some(crate::ai_service::AiErrorDetail::BindingMismatch {
                bound: sessions::canonical_path(&first)
                    .to_string_lossy()
                    .into_owned(),
                open: sessions::canonical_path(&second)
                    .to_string_lossy()
                    .into_owned(),
            })
        );
    }

    #[test]
    fn nested_saved_turn_requires_the_exact_selected_root_and_project() {
        use crate::state::WorkspaceChoice;
        let fixture = tempfile::tempdir().unwrap();
        let root = fixture.path().join("songs");
        let child = root.join("set");
        std::fs::create_dir_all(&child).unwrap();
        let project = child.join("first.ocp");
        let sibling = child.join("second.ocp");
        std::fs::write(&project, "one").unwrap();
        std::fs::write(&sibling, "two").unwrap();
        let store = sessions::Store::new(fixture.path().join("sessions"));
        let state = opened(&project);
        let selected = |path: &Path| {
            state.lock_inner().workspace = Some(WorkspaceChoice::Folder(path.to_owned()));
        };
        let session = |workspace: &Path, file: Option<&Path>| Binding {
            id: store
                .create(Some(workspace), file, Some("Sketch"), None)
                .unwrap()
                .id,
            project: project.clone(),
        };
        let binding = session(&root, Some(&project));
        // Falling back to the file's immediate parent cannot select an ancestor.
        assert!(binding.validate(&state, &store).is_err());
        selected(&root);
        binding.validate(&state, &store).unwrap();
        assert!(
            session(&child, Some(&project))
                .validate(&state, &store)
                .is_err()
        );
        assert!(session(&root, None).validate(&state, &store).is_err());
        let error = session(&root, Some(&sibling))
            .validate(&state, &store)
            .unwrap_err();
        assert_eq!(error.kind, "session_binding");
        assert!(matches!(
            error.detail,
            Some(crate::ai_service::AiErrorDetail::BindingMismatch { .. })
        ));

        // Matching the workspace key alone cannot authorize stale directory metadata.
        let (_, mut meta) = store.find(binding.id()).unwrap();
        meta.workspace = Some(child.to_string_lossy().into_owned());
        assert!(
            commands::validate_saved_project(&project, Some(&project), Some(&root), &store, &meta)
                .is_err()
        );

        let outside = fixture.path().join("songs-copy");
        std::fs::create_dir(&outside).unwrap();
        selected(&outside);
        assert!(
            session(&outside, Some(&project))
                .validate(&state, &store)
                .is_err()
        );
    }

    #[test]
    fn a_headless_reply_save_failure_keeps_the_provider_answer() {
        let answer = json!({
            "role":"assistant", "content":"Arrangement complete",
            "tool_calls":[{"id":"call-1","type":"function","function":{"name":"project_get","arguments":"{}"}}],
            "provider_state":{"signature":"fixture-signature"},
        });
        let mut reply = answer.clone();
        crate::ai_service::save_reply("fixture-session", &mut reply, || {
            Err("fixture write failure".into())
        });
        assert!(
            reply["session_warning"]
                .as_str()
                .unwrap()
                .contains("could not be saved")
        );
        for key in ["role", "content", "tool_calls", "provider_state"] {
            assert_eq!(reply[key], answer[key]);
        }
    }
}
