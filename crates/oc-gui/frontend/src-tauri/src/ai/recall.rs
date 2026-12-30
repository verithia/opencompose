//! Cuts a saved conversation back to a person's message, optionally moving the
//! project's history cursor with it.

use crate::agent_api::DesktopProjectNotification;
use crate::ai::agent_loop::host::scopeguard;
use crate::ai::sessions::Store;
use crate::ai_service::Requests;
use crate::commands::clip_reply::EditReply;
use crate::commands::shared::DocumentBase;
use crate::edit_history::{Author, MAX_OUTSIDE_ENTRIES};
use crate::state::AppState;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tauri::{AppHandle, Emitter, Manager};

/// What a window asks a recall to do.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RecallRequest {
    pub index: usize,
    /// Whether to move the project's history cursor back to the position the
    /// message recorded, undoing the edits made since.
    pub undo_edits: bool,
    /// Whether the caller accepted undoing edits by other authors.
    pub confirmed: bool,
    /// The history position the confirmation named. A confirmed call whose
    /// history moved since refuses instead of undoing edits it never listed.
    pub token: Option<RecallToken>,
}

/// The history position a recall confirmation was shown for: the applied level
/// and the newest applied entry. Either moving means the dialog described a
/// history that no longer exists.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecallToken {
    pub applied: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub newest: Option<u64>,
}

impl RecallToken {
    fn of(inner: &crate::state::AppStateInner) -> Self {
        Self {
            applied: inner.undo.applied_level(),
            newest: inner.undo.mark().at,
        }
    }
}

/// One author whose edits a recall would undo, and how many.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RecallOther {
    pub author: Author,
    pub count: usize,
}

/// Why a recall did not run. The frontend localizes these; no prose crosses
/// the command boundary.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum RecallRefusal {
    TurnRunning,
    BatchOpen,
    OtherProject,
    NoRecordedPosition,
    PositionCleared,
    NotAPersonMessage,
    ConversationChanged,
    EditsChanged,
    PreviewOpen,
}

/// What the cut message gives back to the composer.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct RecallMessage {
    pub content: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub media: Option<Value>,
}

/// The answer to a recall.
#[derive(Debug, Clone, Serialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum RecallOutcome {
    Recalled {
        kept: usize,
        message: RecallMessage,
        #[serde(skip_serializing_if = "Option::is_none")]
        snapshot: Option<Box<EditReply>>,
        #[serde(skip_serializing_if = "Option::is_none")]
        unsaved: Option<String>,
    },
    NeedsConfirmation {
        others: Vec<RecallOther>,
        #[serde(skip_serializing_if = "is_zero")]
        more_edits: usize,
        token: RecallToken,
    },
    Refused {
        reason: RecallRefusal,
    },
}

fn is_zero(count: &usize) -> bool {
    *count == 0
}

impl RecallOutcome {
    fn refused(reason: RecallRefusal) -> Self {
        Self::Refused { reason }
    }
}

/// Cuts the conversation just before a person's message and returns that
/// message. With `undo_edits` it also moves the project's history cursor back
/// to the position the message recorded, as one history jump: a redo brings
/// the edits back, and no new entry is pushed. Refused while any turn runs.
pub fn recall(
    app: &AppHandle,
    session_id: &str,
    request: RecallRequest,
) -> Result<RecallOutcome, String> {
    let state = app.state::<AppState>();
    let mut recovery = None;
    let outcome = recall_with(
        &app.state::<Requests>(),
        &state,
        &Store::config(),
        session_id,
        request,
        |store, point| store.cut_before_user(session_id, point),
        &mut recovery,
    );
    // A cut that failed after moving the cursor puts the document back under a
    // new revision. The window hears it, so its next edit is not refused as
    // stale. A successful recall returns its snapshot to the caller instead.
    if let Some(publication) = recovery
        && let Err(error) = app.emit("agent_project_changed", &publication)
    {
        log::warn!("Recall rollback could not notify the GUI: {error}");
    }
    outcome
}

/// [`recall`] over its parts.
#[cfg(test)]
pub(crate) fn recall_in(
    requests: &Requests,
    state: &AppState,
    store: &Store,
    session_id: &str,
    request: RecallRequest,
) -> Result<RecallOutcome, String> {
    recall_with(
        requests,
        state,
        store,
        session_id,
        request,
        |store, point| store.cut_before_user(session_id, point),
        &mut None,
    )
}

struct RewindBase {
    stamp: DocumentBase,
    dirty: bool,
    discard_pending: bool,
    history: crate::state::UndoHistory,
    solo: Option<crate::audio::clip_track_solo::ClipTrackSolo>,
    document: crate::state::PreviousDocument,
}

/// The recall with its cut supplied, so a test can make the cut fail.
///
/// The document lock is held from the cursor move through the cut, so no
/// other edit lands between them and a failed cut puts the cursor, the
/// document and both history stacks back exactly. Nothing is written to disk
/// until the cut has succeeded.
fn recall_with(
    requests: &Requests,
    state: &AppState,
    store: &Store,
    session_id: &str,
    request: RecallRequest,
    cut: impl FnOnce(
        &Store,
        &crate::ai::sessions::turns::RecallPoint,
    ) -> Result<usize, crate::ai::sessions::turns::CutFailure>,
    recovery: &mut Option<DesktopProjectNotification>,
) -> Result<RecallOutcome, String> {
    use crate::ai::sessions::turns::{CutFailure, RecallPointError};

    // Holding the slot for the whole recall keeps a turn from starting in it.
    let slot = format!("recall-{session_id}");
    let Some(claim) = requests.claim_internal(&slot)? else {
        return Ok(RecallOutcome::refused(RecallRefusal::TurnRunning));
    };
    let _release = scopeguard(requests, &slot, &claim.identity);
    let point = match store.recall_point(session_id, request.index) {
        Ok(point) => point,
        Err(RecallPointError::NotAPersonMessage) => {
            return Ok(RecallOutcome::refused(RecallRefusal::NotAPersonMessage));
        }
        Err(RecallPointError::Store(message)) => return Err(message),
    };
    let mut inner = state.lock_inner();
    if inner.transaction.is_some() {
        return Ok(RecallOutcome::refused(RecallRefusal::BatchOpen));
    }
    // A preview holds two documents; moving the history under it would land
    // the cursor on whichever side is on screen. The typed refusal says so
    // before a confirmation dialog can offer the action.
    if request.undo_edits && inner.previewing() {
        return Ok(RecallOutcome::refused(RecallRefusal::PreviewOpen));
    }
    let mut before = None;
    let mut selective = false;
    if request.undo_edits {
        let Some(recorded) = point.history_at.as_ref() else {
            return Ok(RecallOutcome::refused(RecallRefusal::NoRecordedPosition));
        };
        // The position names one project file; moving another file's history
        // would undo edits the message never saw.
        let open = inner
            .file_path
            .as_deref()
            .map(crate::ai::sessions::canonical_path)
            .map(|path| path.to_string_lossy().into_owned());
        if open.as_deref() != Some(recorded.project.as_str()) {
            return Ok(RecallOutcome::refused(RecallRefusal::OtherProject));
        }
        let applied = inner.undo.applied_level();
        let level = match recorded.at {
            None => 0,
            Some(id) => match inner.undo.level_of(id) {
                Some(level) => level,
                None => return Ok(RecallOutcome::refused(RecallRefusal::PositionCleared)),
            },
        };
        // A user undo can land at or before the recorded level while the
        // dialog is open. A stale confirmation must not cut the conversation.
        let token = RecallToken::of(&inner);
        if (request.confirmed || request.token.is_some()) && request.token != Some(token) {
            return Ok(RecallOutcome::refused(RecallRefusal::EditsChanged));
        }
        if let Some(turn) = recorded
            .turn
            .as_deref()
            .filter(|_| inner.authored.is_some())
        {
            selective = true;
            let current = inner
                .authored
                .as_ref()
                .expect("the turn belongs to a Clip document");
            let staged = match inner.undo.rewind_clip_turn(
                current,
                &inner.dsl_source,
                session_id,
                turn,
                recorded.max_id.max(recorded.at.unwrap_or_default()),
            ) {
                Ok(staged) => staged,
                Err(error) => {
                    log::info!("[history] selective rewind refused: {error}");
                    return Ok(RecallOutcome::refused(RecallRefusal::EditsChanged));
                }
            };
            if let Some((next, reversed)) = staged {
                let mut edit = crate::state::UndoEdit::new(
                    "Rewind agent turn",
                    crate::state::UndoScope::Project,
                );
                edit.turn.reversed = reversed;
                let stamp = DocumentBase::capture(&inner);
                let dirty = inner.dirty;
                let discard_pending = inner.discard_pending;
                let solo = inner.audio.clip_track_solo.clone();
                let history = inner.undo.take_copy();
                let revision = inner.revision;
                let document = match inner.commit_clip(next, edit, revision, None) {
                    Ok(document) => document,
                    Err(error) => {
                        log::info!("[history] selective rewind refused: {error}");
                        return Ok(RecallOutcome::refused(RecallRefusal::EditsChanged));
                    }
                };
                before = document.map(|document| RewindBase {
                    stamp,
                    dirty,
                    discard_pending,
                    history,
                    solo,
                    document,
                });
            }
        } else if applied > level {
            if !request.confirmed {
                let mut others: Vec<RecallOther> = Vec::new();
                let mut more_edits = 0;
                inner.undo.for_each_applied_author(level, applied, |author| {
                    if matches!(author, Author::Agent { session: Some(session) } if session == session_id) {
                        return;
                    }
                    if let Some(other) = others.iter_mut().find(|other| &other.author == author) {
                        other.count += 1;
                    } else if others.len() < MAX_OUTSIDE_ENTRIES {
                        others.push(RecallOther {
                            author: author.clone(),
                            count: 1,
                        });
                    } else {
                        more_edits += 1;
                    }
                })?;
                if !others.is_empty() {
                    return Ok(RecallOutcome::NeedsConfirmation {
                        others,
                        more_edits,
                        token,
                    });
                }
            }
            // Keep the document, history cursor and live solo selection so a
            // failed cut can recover a solo whose track is absent at the target.
            before = Some(RewindBase {
                stamp: DocumentBase::capture(&inner),
                dirty: inner.dirty,
                discard_pending: inner.discard_pending,
                history: inner.undo.take_copy(),
                solo: inner.audio.clip_track_solo.clone(),
                document: inner
                    .restore_with_previous(level)?
                    .ok_or("History position changed")?,
            });
        }
    }
    // The session store never takes the document lock, so holding it here
    // cannot deadlock. The cut checks that the message is still the one that
    // was chosen, so a compaction in between cannot move it.
    let cut_result = (|| {
        if request.undo_edits
            && !selective
            && (inner.authored.is_some()
                || point
                    .history_at
                    .as_ref()
                    .is_some_and(|position| position.at.is_none()))
            && !recall_root_matches(store, session_id, &point.message, &inner)?
        {
            return Err(CutFailure::PositionCleared);
        }
        cut(store, &point)
    })();
    if let Err(error) = cut_result {
        if let Some(base) = before {
            inner.authored = base.document.authored.clone();
            let displaced_score = base.document.displaced_score();
            if let Some(score) = displaced_score {
                inner.project.clone_from(score);
            }
            inner.undo.put_back(base.history);
            inner.audio.clip_track_solo = base.solo;
            inner.resync_after_history();
            inner.dsl_source.clone_from(&base.document.source);
            inner.dirty = base.dirty;
            inner.discard_pending = base.discard_pending;
            // A retained score never left the live document during this locked
            // rewind, and its original authored source is back in place.
            *recovery = Some(DesktopProjectNotification {
                snapshot: EditReply::published(
                    base.stamp,
                    displaced_score.map(|_| &base.document),
                    &inner,
                ),
                replaces_document: false,
            });
        }
        return match error {
            CutFailure::ConversationChanged => {
                Ok(RecallOutcome::refused(RecallRefusal::ConversationChanged))
            }
            CutFailure::PositionCleared => {
                Ok(RecallOutcome::refused(RecallRefusal::PositionCleared))
            }
            CutFailure::Store(message) => Err(message),
        };
    }
    let (snapshot, unsaved) = if let Some(base) = before {
        let unsaved = crate::commands::publish_restored(&mut inner).err();
        let reply = EditReply::published(base.stamp, Some(&base.document), &inner);
        (Some(Box::new(reply)), unsaved)
    } else {
        (None, None)
    };
    let message = RecallMessage {
        content: point.message["content"]
            .as_str()
            .unwrap_or_default()
            .to_owned(),
        media: point
            .message
            .get("media")
            .filter(|media| media.as_array().is_some_and(|entries| !entries.is_empty()))
            .cloned(),
    };
    drop(inner);
    crate::ai::agent_loop::results::with_results(|results| results.forget(session_id));
    Ok(RecallOutcome::Recalled {
        kept: point.keep,
        message,
        snapshot,
        unsaved,
    })
}

/// An absent entry id identifies the original root only while its saved
/// document still matches. Pruning may rebase level zero without changing
/// the project path, so the existing snapshot supplies the root identity.
fn recall_root_matches(
    store: &Store,
    session_id: &str,
    message: &Value,
    inner: &crate::state::AppStateInner,
) -> Result<bool, String> {
    let Some(sha) = message["dsl_sha"].as_str() else {
        return Ok(false);
    };
    if inner.authored.is_some() {
        return Ok(store.dsl_version(session_id, sha)? == inner.dsl_source);
    }
    let project = &inner.project;
    let expected = crate::commands::installed_project(&store.dsl_version(session_id, sha)?)?;
    let actual = crate::commands::installed_project(&oc_dsl::serialize(project))?;
    Ok(expected == actual)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ai::sessions;
    use crate::ai::sessions::HistoryAt;
    use crate::ai::sessions::turns::SnapshotAt;
    use serde_json::json;

    const BEFORE: &str = "@project \"Recall\"\n  tempo: 120\n";
    const AFTER: &str = "@project \"Recall\"\n  tempo: 150\n";

    fn user(text: &str, sha: &str) -> Value {
        json!({
            "role": "user", "content": text, "dsl_sha": sha,
            "message_meta": sessions::message_meta(sessions::MessageKind::User),
        })
    }

    /// Records a person's message from the state's current document, with the
    /// history position beside it.
    fn record_user(state: &AppState, store: &Store, id: &str, text: &str) -> HistoryAt {
        record_user_for_turn(state, store, id, text, None)
    }

    fn record_user_for_turn(
        state: &AppState,
        store: &Store,
        id: &str,
        text: &str,
        turn: Option<&str>,
    ) -> HistoryAt {
        let (dsl, project, history) = {
            let inner = state.lock_inner();
            (
                inner.dsl_source.clone(),
                inner.file_path.clone(),
                HistoryAt::of(&inner)
                    .expect("the fixture has a project file")
                    .for_turn(turn),
            )
        };
        let sha = store.snapshot_dsl(id, &dsl).unwrap();
        store
            .append_turn_with_snapshot(
                id,
                &[user(text, &sha)],
                None,
                SnapshotAt {
                    dsl: &dsl,
                    project: project.as_deref(),
                    history: Some(&history),
                },
            )
            .unwrap();
        history
    }

    #[test]
    fn a_clip_turn_rewind_preserves_independent_work_and_refuses_dependent_work() {
        use crate::{
            commands::clip_operation::{Action, ClipOperation},
            state::{UndoEdit, UndoScope, clip_document::Candidate},
            tool_registry::arguments::ProjectRevision,
        };

        fn install(path: &std::path::Path, source: String, create: bool) -> AppState {
            let state = AppState::new();
            let mut inner = state.lock_inner();
            inner.audio.set_automatic_preload(false);
            crate::commands::install_clip_project(
                &mut inner,
                path.into(),
                Candidate::parse(source).unwrap(),
                create,
            )
            .unwrap();
            drop(inner);
            state
        }

        fn change(state: &AppState, row: usize, action: Action, owner: Option<&str>) {
            let mut inner = state.lock_inner();
            let current = inner.authored.as_ref().unwrap();
            let track = &current.project.tracks[row];
            let moving = matches!(action, Action::Move);
            let operation = ClipOperation {
                action,
                placement_id: track.placements[0].id.0,
                track_id: moving.then_some(track.id.0),
                start: moving.then(|| "16q".to_owned()),
                edge: None,
                position: None,
                name: None,
                delta_quarters: None,
                expected_revision: ProjectRevision(inner.revision),
                expected_content_epoch: Some(inner.content_epoch),
            };
            let next = operation
                .stage_in_session(
                    current.project.clone(),
                    current.session.as_ref(),
                    &inner.dsl_source,
                )
                .unwrap()
                .into_candidate();
            assert!(next.document.local_edit_from(current).is_some());
            let revision = inner.revision;
            let edit = UndoEdit::new("Change placement", UndoScope::Project);
            let edit = owner.map_or_else(
                || edit.clone(),
                |owner| edit.clone().by(Author::from_caller(owner)),
            );
            inner.commit_clip(next, edit, revision, owner).unwrap();
        }

        for dependent in [false, true] {
            let root = tempfile::tempdir().unwrap();
            let _history = crate::edit_history::journal::test_root(root.path().join("history"));
            let file = root.path().join("song.ocp");
            let store = Store::new(root.path().join("sessions"));
            let session = store
                .create(None, None, Some("Clip rewind"), None)
                .unwrap()
                .id;
            let turn = "fixture-turn";
            let source = format!(
                "@ocp \"{}\"\n@clip c | length: 4q\n@track one\n  clip: c [0q - 4q]\n@track two\n  clip: c [4q - 8q]\n@track three\n  clip: c [8q - 12q]\n",
                oc_dsl::DSL_VERSION
            );
            let state = install(&file, source, true);
            record_user_for_turn(&state, &store, &session, "make two changes", Some(turn));
            let owner = crate::state::panel_batch_owner(Some(&session));
            let apply_agent = |row| {
                {
                    let mut inner = state.lock_inner();
                    inner
                        .begin_transaction("Agent change".into(), owner.clone())
                        .unwrap();
                    inner.transaction.as_mut().unwrap().turn = Some(turn.to_owned());
                }
                change(&state, row, Action::Mute, Some(&owner));
                crate::agent_api::transaction_commit(&state, &owner).unwrap();
            };
            apply_agent(0);
            if dependent {
                change(&state, 0, Action::Move, None);
            } else {
                change(&state, 1, Action::Mute, None);
            }
            apply_agent(2);
            crate::commands::publish_restored(&mut state.lock_inner()).unwrap();
            let prior = state.lock_inner().dsl_source.clone();
            drop(state);

            let state = install(&file, std::fs::read_to_string(&file).unwrap(), false);
            let conversation = store.view(&session).unwrap();
            let history = state.lock_inner().undo.mark();
            let request = RecallRequest {
                index: 0,
                undo_edits: true,
                confirmed: false,
                token: None,
            };
            let result = recall_in(&Default::default(), &state, &store, &session, request).unwrap();
            let mut inner = state.lock_inner();
            if dependent {
                assert!(matches!(
                    result,
                    RecallOutcome::Refused {
                        reason: RecallRefusal::EditsChanged
                    }
                ));
                assert_eq!(inner.dsl_source, prior);
                assert_eq!(inner.undo.mark(), history);
                assert_eq!(store.view(&session).unwrap(), conversation);
            } else {
                assert!(
                    matches!(result, RecallOutcome::Recalled { unsaved: None, .. }),
                    "{result:?}"
                );
                let tracks = &inner.authored.as_ref().unwrap().project.tracks;
                assert!(!tracks[0].placements[0].muted);
                assert!(tracks[1].placements[0].muted);
                assert!(!tracks[2].placements[0].muted);
                assert_eq!(inner.undo.applied_level(), 4);
                assert!(store.view(&session).unwrap().is_empty());
                inner.undo_step().unwrap();
                assert_eq!(inner.dsl_source, prior);
            }
        }
    }

    #[test]
    fn structural_turn_rewind_reopens_with_stable_anchors_and_refuses_dependencies() {
        use crate::state::clip_document::Candidate;
        use crate::tool_registry::ToolId;

        fn install(path: &std::path::Path, source: String, create: bool) -> AppState {
            let state = AppState::new();
            let mut inner = state.lock_inner();
            inner.audio.set_automatic_preload(false);
            crate::commands::install_clip_project(
                &mut inner,
                path.into(),
                Candidate::parse(source).unwrap(),
                create,
            )
            .unwrap();
            drop(inner);
            state
        }

        for conflict in [false, true] {
            let root = tempfile::tempdir().unwrap();
            let _history = crate::edit_history::journal::test_root(root.path().join("history"));
            let file = root.path().join("song.ocp");
            let store = Store::new(root.path().join("sessions"));
            let session = store
                .create(None, None, Some("Structural rewind"), None)
                .unwrap()
                .id;
            let turn = "structural-turn";
            let source = format!(
                "@ocp \"{}\"\n@track Draft\n@track Anchor\n@clip old | length: 4q\n@track Keep\n@track Tail\n",
                oc_dsl::DSL_VERSION,
            );
            let state = install(&file, source.clone(), true);
            let original = state
                .lock_inner()
                .authored
                .as_ref()
                .unwrap()
                .project
                .clone();
            record_user_for_turn(&state, &store, &session, "rearrange", Some(turn));
            let owner = crate::state::panel_batch_owner(Some(&session));
            let staging = |change: Value| {
                let _author = crate::edit_history::act_as(Author::from_caller(&owner));
                let base = crate::agent_tools::clips::dispatch_with_changes(
                    &state,
                    ToolId::ClipQuery,
                    &json!({"op":"overview","selector":"project"}),
                    &owner,
                    false,
                )
                .unwrap()
                .value;
                {
                    let mut inner = state.lock_inner();
                    inner
                        .begin_transaction("Agent structural change".into(), owner.clone())
                        .unwrap();
                    inner.transaction.as_mut().unwrap().turn = Some(turn.to_owned());
                }
                let result = crate::agent_tools::clips::dispatch_with_changes(
                    &state, ToolId::ClipEdit, &json!({
                        "op":"batch", "selector":"project", "document_start":base["document_start"],
                        "expected_revision":base["revision"], "expected_content_epoch":base["content_epoch"],
                        "changes":[change],
                    }), &owner, false,
                ).unwrap().value;
                assert_eq!(result["ok"], true, "{result}");
                let committed = crate::agent_api::transaction_commit(&state, &owner).unwrap();
                assert!(committed["journal_entry"].is_number(), "{committed}");
            };
            staging(json!({"op":"replace","selector":"track(Draft)","dsl":"@track Final"}));
            staging(
                json!({"op":"insert","after":"track(Anchor)","dsl":"@clip added | length: 4q"}),
            );
            staging(json!({"op":"remove","selector":"clip(old)"}));
            let independent = if conflict {
                "@track Keep\n  clip: added [0q - 4q]"
            } else {
                "@track Keep | mute"
            };
            let current = state
                .lock_inner()
                .dsl_source
                .replace("@track Keep", independent);
            let current = if conflict {
                current
            } else {
                current.replace("@track Final", "@track Human\n@track Final")
            };
            {
                use crate::state::{UndoEdit, UndoScope};
                let mut inner = state.lock_inner();
                let next =
                    Candidate::parse_edit(current, &inner.authored.as_ref().unwrap().project)
                        .unwrap();
                let revision = inner.revision;
                inner
                    .commit_clip(
                        next,
                        UndoEdit::new("Independent human edit", UndoScope::Project),
                        revision,
                        None,
                    )
                    .unwrap();
            }
            crate::project_persist::flush_exit(&state);
            let prior = state.lock_inner().dsl_source.clone();
            let live = state
                .lock_inner()
                .authored
                .as_ref()
                .unwrap()
                .project
                .clone();
            drop(state);

            let state = install(&file, std::fs::read_to_string(&file).unwrap(), false);
            let reopened = state
                .lock_inner()
                .authored
                .as_ref()
                .unwrap()
                .project
                .clone();
            assert_eq!(
                live.clips
                    .iter()
                    .map(|clip| (&clip.name, clip.id))
                    .collect::<Vec<_>>(),
                reopened
                    .clips
                    .iter()
                    .map(|clip| (&clip.name, clip.id))
                    .collect::<Vec<_>>(),
                "reopened clip identities",
            );
            let conversation = store.view(&session).unwrap();
            let history = state.lock_inner().undo.mark();
            let request = RecallRequest {
                index: 0,
                undo_edits: true,
                confirmed: false,
                token: None,
            };
            let result = recall_in(&Default::default(), &state, &store, &session, request).unwrap();
            let mut inner = state.lock_inner();
            if conflict {
                assert!(
                    matches!(
                        result,
                        RecallOutcome::Refused {
                            reason: RecallRefusal::EditsChanged
                        }
                    ),
                    "{result:?}"
                );
                assert_eq!(inner.dsl_source, prior);
                assert_eq!(inner.undo.mark(), history);
                assert_eq!(store.view(&session).unwrap(), conversation);
            } else {
                assert!(
                    matches!(result, RecallOutcome::Recalled { unsaved: None, .. }),
                    "{result:?}"
                );
                let expected = source
                    .replace("@track Keep", independent)
                    .replace("@track Draft", "@track Human\n@track Draft");
                assert_eq!(inner.dsl_source, expected.as_str());
                let current = &inner.authored.as_ref().unwrap().project;
                assert_eq!(current.clips[0].id, original.clips[0].id);
                assert_eq!(current.tracks[1].id, original.tracks[0].id);
                assert!(store.view(&session).unwrap().is_empty());
                inner.undo_step().unwrap();
                assert_eq!(inner.dsl_source, prior);
            }
        }
    }

    fn apply_edit(state: &AppState, source: &str) {
        let mut inner = state.lock_inner();
        crate::commands::update_dsl_inner(source.to_string(), &mut inner).unwrap();
    }

    /// A conversation of two person messages, the first sent against `BEFORE`.
    /// The project has moved on to `AFTER`, by the conversation's own agent
    /// when `own` is set.
    fn fixture_edited_as(
        own: bool,
    ) -> (
        tempfile::TempDir,
        Store,
        String,
        AppState,
        std::path::PathBuf,
    ) {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("song.ocp");
        std::fs::write(&path, BEFORE).unwrap();
        let store = Store::new(root.path().join("sessions"));
        let id = store.create(None, None, Some("Recall"), None).unwrap().id;
        let state = AppState::new();
        {
            let mut inner = state.lock_inner();
            inner.project = oc_dsl::parse(BEFORE).unwrap();
            inner.dsl_source = oc_dsl::serialize(&inner.project).into();
            inner.file_path = Some(path.clone());
        }
        record_user(&state, &store, &id, "first");
        store
            .append_turn(
                &id,
                &[json!({"role": "assistant", "content": "done"})],
                None,
            )
            .unwrap();
        let author = if own {
            crate::edit_history::Author::Agent {
                session: Some(id.clone()),
            }
        } else {
            crate::edit_history::Author::Person
        };
        let _acting = crate::edit_history::act_as(author);
        apply_edit(&state, AFTER);
        record_user(&state, &store, &id, "second");
        (root, store, id, state, path)
    }

    fn fixture() -> (
        tempfile::TempDir,
        Store,
        String,
        AppState,
        std::path::PathBuf,
    ) {
        fixture_edited_as(false)
    }

    fn recalled(outcome: RecallOutcome) -> (usize, RecallMessage, Option<Value>, Option<String>) {
        match outcome {
            RecallOutcome::Recalled {
                kept,
                message,
                snapshot,
                unsaved,
            } => (
                kept,
                message,
                snapshot.and_then(|snapshot| serde_json::to_value(snapshot).ok()),
                unsaved,
            ),
            other => panic!("expected a recall, got {other:?}"),
        }
    }

    fn refused(outcome: RecallOutcome) -> RecallRefusal {
        match outcome {
            RecallOutcome::Refused { reason } => reason,
            other => panic!("expected a refusal, got {other:?}"),
        }
    }

    fn plain(index: usize) -> RecallRequest {
        RecallRequest {
            index,
            undo_edits: false,
            confirmed: false,
            token: None,
        }
    }

    fn with_undo(state: &AppState, index: usize) -> RecallRequest {
        RecallRequest {
            index,
            undo_edits: true,
            confirmed: true,
            token: Some(RecallToken::of(&state.lock_inner())),
        }
    }

    #[test]
    fn a_plain_recall_cuts_without_touching_the_document_or_history() {
        let (_root, store, id, state, _path) = fixture();
        let (source, history, revision) = {
            let inner = state.lock_inner();
            (
                inner.dsl_source.clone(),
                serde_json::to_value(inner.undo.history(&inner.project.properties)).unwrap(),
                inner.revision,
            )
        };
        let requests = Requests::default();
        let (kept, message, snapshot, unsaved) =
            recalled(recall_in(&requests, &state, &store, &id, plain(0)).unwrap());
        assert_eq!(kept, 0);
        assert_eq!(message.content, "first");
        assert!(message.media.is_none());
        assert!(snapshot.is_none(), "the project is untouched");
        assert!(unsaved.is_none());
        let inner = state.lock_inner();
        assert_eq!(inner.dsl_source, source);
        assert_eq!(inner.project.properties.tempo, 150.0);
        assert_eq!(inner.revision, revision, "no document revision moved");
        assert_eq!(
            serde_json::to_value(inner.undo.history(&inner.project.properties)).unwrap(),
            history,
            "no history entry was pushed"
        );
        drop(inner);
        assert!(
            store.view(&id).unwrap().is_empty(),
            "the conversation is cut before the message"
        );
        assert!(requests.active().unwrap().is_none(), "the slot is released");
    }

    #[test]
    fn a_recall_and_undo_moves_the_cursor_back_and_a_redo_restores_the_edits() {
        let (_root, store, id, state, _path) = fixture_edited_as(true);
        let requests = Requests::default();
        let revision = state.lock_inner().revision;
        let (kept, message, snapshot, unsaved) =
            recalled(recall_in(&requests, &state, &store, &id, with_undo(&state, 0)).unwrap());
        assert_eq!(kept, 0);
        assert_eq!(message.content, "first");
        let snapshot = snapshot.expect("the undone document is published");
        assert_eq!(snapshot["edit_patch"]["base"]["revision"], revision);
        assert_eq!(
            snapshot["edit_patch"]["score"]["tracks"]["changed"],
            json!([])
        );
        assert_ne!(
            snapshot["dsl_source"],
            state.lock_inner().dsl_source.as_str()
        );
        assert!(unsaved.is_none());
        {
            let inner = state.lock_inner();
            assert_eq!(inner.project.properties.tempo, 120.0);
            assert_eq!(inner.undo.applied_level(), 0);
            assert_eq!(
                inner.undo.redo_entries().len(),
                1,
                "the edit is one redo away"
            );
        }
        assert!(store.view(&id).unwrap().is_empty());
        state.lock_inner().redo_step().unwrap();
        assert_eq!(
            state.lock_inner().project.properties.tempo,
            150.0,
            "a redo brings the edit back"
        );
    }

    #[test]
    fn edits_by_another_author_need_confirmation_and_confirmed_recall_proceeds() {
        let (_root, store, id, state, _path) = fixture();
        let requests = Requests::default();
        let (source, history) = {
            let inner = state.lock_inner();
            (
                inner.dsl_source.clone(),
                serde_json::to_value(inner.undo.history(&inner.project.properties)).unwrap(),
            )
        };
        let outcome = recall_in(
            &requests,
            &state,
            &store,
            &id,
            RecallRequest {
                index: 0,
                undo_edits: true,
                confirmed: false,
                token: None,
            },
        )
        .unwrap();
        match outcome {
            RecallOutcome::NeedsConfirmation { others, .. } => assert_eq!(
                others,
                vec![RecallOther {
                    author: crate::edit_history::Author::Person,
                    count: 1,
                }]
            ),
            other => panic!("expected a confirmation, got {other:?}"),
        }
        {
            let inner = state.lock_inner();
            assert_eq!(inner.dsl_source, source, "nothing moved");
            assert_eq!(inner.project.properties.tempo, 150.0);
            assert_eq!(
                serde_json::to_value(inner.undo.history(&inner.project.properties)).unwrap(),
                history
            );
        }
        assert_eq!(store.view(&id).unwrap().len(), 3);

        let (kept, _, snapshot, _) =
            recalled(recall_in(&requests, &state, &store, &id, with_undo(&state, 0)).unwrap());
        assert_eq!(kept, 0);
        assert!(snapshot.is_some());
        assert_eq!(state.lock_inner().project.properties.tempo, 120.0);
    }

    #[test]
    fn confirmation_bounds_the_author_list_and_counts_the_remaining_edits() {
        let (_root, store, id, state, _path) = fixture();
        for index in 0..MAX_OUTSIDE_ENTRIES + 1 {
            let _author = crate::edit_history::act_as(Author::Client {
                owner: format!("client-{index}"),
            });
            apply_edit(&state, &AFTER.replace("150", &(160 + index).to_string()));
        }
        let _own = crate::edit_history::act_as(Author::Agent {
            session: Some(id.clone()),
        });
        apply_edit(&state, &AFTER.replace("150", "170"));
        let outcome = recall_in(
            &Requests::default(),
            &state,
            &store,
            &id,
            RecallRequest {
                index: 0,
                undo_edits: true,
                confirmed: false,
                token: None,
            },
        )
        .unwrap();
        let RecallOutcome::NeedsConfirmation {
            others, more_edits, ..
        } = outcome
        else {
            panic!("expected a confirmation");
        };
        assert_eq!(others.len(), MAX_OUTSIDE_ENTRIES);
        assert_eq!(others[0].author, Author::Person);
        assert_eq!(more_edits, 2, "only undisplayed outside edits are counted");
    }

    #[cfg(unix)]
    #[test]
    fn a_recall_stands_when_the_session_metadata_cannot_be_written() {
        use std::os::unix::fs::PermissionsExt;
        let (_root, store, id, state, _path) = fixture_edited_as(true);
        let (dir, _) = store.find(&id).unwrap();
        let outcome = {
            std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o500)).unwrap();
            let requests = Requests::default();
            let outcome = recall_in(&requests, &state, &store, &id, with_undo(&state, 0));
            std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).unwrap();
            outcome
        };
        let (kept, _, snapshot, _) = recalled(outcome.unwrap());
        assert_eq!(kept, 0);
        assert!(snapshot.is_some(), "the moved document is published");
        let inner = state.lock_inner();
        assert_eq!(inner.project.properties.tempo, 120.0, "the history moved");
        assert_eq!(inner.undo.applied_level(), 0);
        drop(inner);
        assert!(store.view(&id).unwrap().is_empty(), "the cut is committed");
    }

    #[test]
    fn a_confirmation_refuses_when_edits_land_after_it_was_shown() {
        let (_root, store, id, state, _path) = fixture();
        let requests = Requests::default();
        let token = match recall_in(
            &requests,
            &state,
            &store,
            &id,
            RecallRequest {
                index: 0,
                undo_edits: true,
                confirmed: false,
                token: None,
            },
        )
        .unwrap()
        {
            RecallOutcome::NeedsConfirmation { token, .. } => token,
            other => panic!("expected a confirmation, got {other:?}"),
        };
        // Another edit lands while the dialog is open.
        apply_edit(&state, "@project \"Recall\"\n  tempo: 160\n");
        let outcome = recall_in(
            &requests,
            &state,
            &store,
            &id,
            RecallRequest {
                index: 0,
                undo_edits: true,
                confirmed: true,
                token: Some(token),
            },
        )
        .unwrap();
        assert_eq!(refused(outcome), RecallRefusal::EditsChanged);
        assert_eq!(
            state.lock_inner().project.properties.tempo,
            160.0,
            "the unlisted edit stays"
        );
        assert_eq!(
            store.view(&id).unwrap().len(),
            3,
            "the conversation is whole"
        );
    }

    #[test]
    fn stale_confirmation_cannot_cut_a_conversation_after_undo_reaches_or_passes_the_target() {
        for undo_count in [1, 2] {
            let (_root, store, id, state, _path) = fixture();
            let requests = Requests::default();
            apply_edit(&state, "@project \"Recall\"\n  tempo: 160\n");
            let request = RecallRequest {
                index: 2,
                undo_edits: true,
                confirmed: false,
                token: None,
            };
            let RecallOutcome::NeedsConfirmation { token, .. } =
                recall_in(&requests, &state, &store, &id, request).unwrap()
            else {
                panic!("the user edit requires confirmation")
            };
            for _ in 0..undo_count {
                state.lock_inner().undo_step().unwrap();
            }
            let before = store.view(&id).unwrap();
            let source = state.lock_inner().dsl_source.clone();
            let outcome = recall_in(
                &requests,
                &state,
                &store,
                &id,
                RecallRequest {
                    index: 2,
                    undo_edits: true,
                    confirmed: true,
                    token: Some(token),
                },
            )
            .unwrap();
            assert_eq!(refused(outcome), RecallRefusal::EditsChanged);
            assert_eq!(store.view(&id).unwrap(), before);
            assert_eq!(state.lock_inner().dsl_source, source);
        }
    }

    #[test]
    fn a_failed_cut_after_the_cursor_moved_puts_everything_back() {
        let (_root, store, id, state, _path) = fixture_edited_as(true);
        let (source, history, redo, revision) = {
            let inner = state.lock_inner();
            (
                inner.dsl_source.clone(),
                serde_json::to_value(inner.undo.history(&inner.project.properties)).unwrap(),
                inner.undo.redo_entries().len(),
                inner.revision,
            )
        };
        let requests = Requests::default();
        let mut recovery = None;
        let error = recall_with(
            &requests,
            &state,
            &store,
            &id,
            with_undo(&state, 0),
            |_, _| {
                Err(crate::ai::sessions::turns::CutFailure::Store(
                    "the session store is read-only".into(),
                ))
            },
            &mut recovery,
        )
        .unwrap_err();
        assert!(error.contains("read-only"), "{error}");
        // The text is back under a new revision, which the window is told.
        let wire = serde_json::to_value(recovery.expect("the revision moved")).unwrap();
        assert_eq!(wire["replaces_document"], false);
        let reply = &wire["snapshot"];
        assert_eq!(reply["edit_patch"]["base"]["revision"], revision);
        assert!(reply["revision"].as_u64().unwrap() > revision);
        assert_eq!(reply["edit_patch"]["score"]["tracks"]["changed"], json!([]));
        assert_eq!(reply["dsl_source"], "");
        let inner = state.lock_inner();
        assert_eq!(inner.dsl_source, source, "the exact text is back");
        assert_eq!(inner.project.properties.tempo, 150.0);
        assert_eq!(
            serde_json::to_value(inner.undo.history(&inner.project.properties)).unwrap(),
            history,
            "the cursor is back where it was"
        );
        assert_eq!(
            inner.undo.redo_entries().len(),
            redo,
            "and no redo entry appears"
        );
        drop(inner);
        assert_eq!(
            store.view(&id).unwrap().len(),
            3,
            "the conversation is whole"
        );
        assert!(requests.active().unwrap().is_none(), "the slot is released");
    }

    #[test]
    fn a_failed_source_only_recall_keeps_the_installed_score() {
        use crate::state::{
            UndoEdit, UndoScope,
            clip_document::{Candidate, SourcePatch},
        };

        let root = tempfile::tempdir().unwrap();
        let store = Store::new(root.path().join("sessions"));
        let id = store.create(None, None, Some("Recall"), None).unwrap().id;
        let state = AppState::new();
        let source = "@preset keys | source: builtin, plugin: \"builtin.open_synth\"\n@clip line\n  - voice | preset: keys\n    @0 C4 q\n@track original\n  clip: line [0 - 1]\n";
        {
            let mut inner = state.lock_inner();
            inner.audio.set_automatic_preload(false);
            crate::commands::install_clip_project(
                &mut inner,
                root.path().join("Clip.ocp"),
                Candidate::parse(source.into()).unwrap(),
                true,
            )
            .unwrap();
        }
        record_user(&state, &store, &id, "Comment on the clip");
        let (tracks, edited, applied) = {
            let mut inner = state.lock_inner();
            let current = inner.authored.as_ref().unwrap();
            let start = source.find("    @0 C4 q").unwrap();
            let patch =
                SourcePatch::new(source, vec![(start..start, "    // review\n".into())]).unwrap();
            let next = Candidate::parse_edit_in_session(
                patch,
                current,
                &inner.dsl_source,
                |reader, owner| {
                    (owner == oc_dsl::authored::EditOwner::Clip(0)).then_some((
                        oc_dsl::authored::IdentityAnchor::Clip(
                            current.project.clips[0].id,
                            reader.project().clips[0].id,
                        ),
                        None,
                    ))
                },
                |_| Ok(None),
            )
            .unwrap();
            let revision = inner.revision;
            let previous = inner
                .commit_clip(
                    next,
                    UndoEdit::new("Comment", UndoScope::Project),
                    revision,
                    None,
                )
                .unwrap()
                .unwrap();
            assert!(previous.displaced_score().is_none());
            (
                inner.project.tracks.as_ptr(),
                inner.dsl_source.clone(),
                inner.undo.applied_level(),
            )
        };
        let mut recovery = None;
        assert!(
            recall_with(
                &Requests::default(),
                &state,
                &store,
                &id,
                with_undo(&state, 0),
                |_, _| Err(crate::ai::sessions::turns::CutFailure::Store(
                    "Cut failed".into()
                )),
                &mut recovery,
            )
            .is_err()
        );
        let inner = state.lock_inner();
        assert_eq!(inner.project.tracks.as_ptr(), tracks);
        assert!(oc_dsl::authored::Shared::ptr_eq(&inner.dsl_source, &edited));
        assert_eq!(inner.undo.applied_level(), applied);
        let wire = serde_json::to_value(recovery.unwrap()).unwrap();
        assert_eq!(
            wire["snapshot"]["edit_patch"]["score"]["tracks"]["changed"],
            json!([])
        );
        assert_eq!(wire["snapshot"]["dsl_source"], "");
    }

    #[test]
    fn a_failed_recall_restores_clip_solo_when_the_rewind_removes_its_track() {
        use crate::audio::clip_track_solo::ClipTrackSolo;
        use crate::state::{UndoEdit, UndoScope, clip_document::Candidate};

        let root = tempfile::tempdir().unwrap();
        let store = Store::new(root.path().join("sessions"));
        let id = store.create(None, None, Some("Recall"), None).unwrap().id;
        let state = AppState::new();
        let source = "@preset keys | source: builtin, plugin: \"builtin.open_synth\"\n@clip line\n  - voice | preset: keys\n    @0 C4 q\n@track original\n  clip: line [0 - 1]\n";
        let path = root.path().join("Clip.ocp");
        {
            let mut inner = state.lock_inner();
            inner.audio.set_automatic_preload(false);
            crate::commands::install_clip_project(
                &mut inner,
                path.clone(),
                Candidate::parse(source.into()).unwrap(),
                true,
            )
            .unwrap();
        }
        record_user(&state, &store, &id, "Add another track");
        let edited = format!("{source}@track added\n  clip: line [1 - 2]\n");
        let (track, solo_score) = {
            let mut inner = state.lock_inner();
            let project = &inner.authored.as_ref().unwrap().project;
            let candidate = Candidate::parse_edit(edited.clone(), project).unwrap();
            let revision = inner.revision;
            inner
                .commit_clip(
                    candidate,
                    UndoEdit::new("Add track", UndoScope::Project),
                    revision,
                    None,
                )
                .unwrap();
            let project = &inner.authored.as_ref().unwrap().project;
            let track = project.tracks[1].id;
            let solo =
                ClipTrackSolo::prepare(project, &inner.project, vec![track], Default::default())
                    .unwrap()
                    .unwrap();
            let score = oc_dsl::serialize(&solo.score);
            inner.audio.clip_track_solo = Some(solo);
            (track, score)
        };

        let mut recovery = None;
        let error = recall_with(
            &Requests::default(),
            &state,
            &store,
            &id,
            with_undo(&state, 0),
            |_, _| {
                Err(crate::ai::sessions::turns::CutFailure::Store(
                    "Cut failed".into(),
                ))
            },
            &mut recovery,
        )
        .unwrap_err();
        assert_eq!(error, "Cut failed");
        let inner = state.lock_inner();
        let solo = inner.audio.clip_track_solo.as_ref().unwrap();
        assert_eq!(solo.tracks, [track]);
        assert_eq!(oc_dsl::serialize(&solo.score), solo_score);
        assert_eq!(inner.dsl_source, edited);
        let wire = serde_json::to_value(recovery.unwrap()).unwrap();
        assert_eq!(wire["snapshot"]["clip_solo_tracks"], json!([track]));
        assert_eq!(store.view(&id).unwrap().len(), 1);
    }

    #[test]
    fn a_changed_conversation_is_a_typed_refusal_and_puts_the_cursor_back() {
        let (_root, store, id, state, _path) = fixture_edited_as(true);
        let source = state.lock_inner().dsl_source.clone();
        let requests = Requests::default();
        let outcome = recall_with(
            &requests,
            &state,
            &store,
            &id,
            with_undo(&state, 0),
            |_, _| Err(crate::ai::sessions::turns::CutFailure::ConversationChanged),
            &mut None,
        )
        .unwrap();
        assert_eq!(refused(outcome), RecallRefusal::ConversationChanged);
        assert_eq!(state.lock_inner().dsl_source, source);
        assert_eq!(state.lock_inner().project.properties.tempo, 150.0);
        assert_eq!(store.view(&id).unwrap().len(), 3);
    }

    #[test]
    fn a_failed_cut_keeps_a_full_history_and_its_redo_entries_exactly() {
        let (_root, store, id, state, _path) = fixture_edited_as(true);
        for tempo in 0..crate::state::MAX_UNDO + 2 {
            let source = AFTER.replace("150", &(151 + tempo).to_string());
            apply_edit(&state, &source);
            if tempo == crate::state::MAX_UNDO - 2 {
                // The original root is evicted. Target a retained entry so
                // the failed cut still exercises restoration after a move.
                record_user(&state, &store, &id, "retained position");
            }
        }
        {
            let mut inner = state.lock_inner();
            // A full undo stack and two redo entries: a restore that pushed an
            // entry would evict the oldest one and clear the redo stack.
            inner.undo_step().unwrap();
            inner.undo_step().unwrap();
        }
        let (source, undo, redo, tempo) = {
            let inner = state.lock_inner();
            (
                inner.dsl_source.clone(),
                serde_json::to_value(inner.undo.history(&inner.project.properties)).unwrap(),
                inner.undo.redo_entries().len(),
                inner.project.properties.tempo,
            )
        };
        assert_eq!(redo, 2);
        let requests = Requests::default();
        recall_with(
            &requests,
            &state,
            &store,
            &id,
            with_undo(&state, 3),
            |_, _| {
                Err(crate::ai::sessions::turns::CutFailure::Store(
                    "the session store is read-only".into(),
                ))
            },
            &mut None,
        )
        .unwrap_err();
        let mut inner = state.lock_inner();
        assert_eq!(inner.dsl_source, source);
        assert_eq!(inner.project.properties.tempo, tempo);
        assert_eq!(
            serde_json::to_value(inner.undo.history(&inner.project.properties)).unwrap(),
            undo,
            "no entry was evicted"
        );
        assert_eq!(inner.undo.redo_entries().len(), redo, "redo is kept");
        // The kept redo still works.
        let mut project = inner.project.clone();
        inner.undo.redo(&mut project).unwrap();
        assert_ne!(project.properties.tempo, tempo);
    }

    #[test]
    fn recall_is_refused_while_a_turn_runs_and_changes_nothing() {
        let (_root, store, id, state, _path) = fixture();
        let requests = Requests::default();
        let _turn = requests
            .claim_for("turn-1", None)
            .unwrap()
            .expect("the turn holds the slot");
        let outcome = recall_in(&requests, &state, &store, &id, plain(0)).unwrap();
        assert_eq!(refused(outcome), RecallRefusal::TurnRunning);
        assert_eq!(state.lock_inner().project.properties.tempo, 150.0);
        assert_eq!(store.view(&id).unwrap().len(), 3);
    }

    #[test]
    fn recall_is_refused_on_anything_but_a_person_message() {
        let (_root, store, id, state, _path) = fixture();
        let requests = Requests::default();
        assert_eq!(
            refused(recall_in(&requests, &state, &store, &id, plain(1)).unwrap()),
            RecallRefusal::NotAPersonMessage,
            "an assistant row"
        );
        assert_eq!(
            refused(recall_in(&requests, &state, &store, &id, plain(9)).unwrap()),
            RecallRefusal::NotAPersonMessage,
            "past the end"
        );
        assert_eq!(state.lock_inner().project.properties.tempo, 150.0);
        assert_eq!(store.view(&id).unwrap().len(), 3);
        assert!(requests.active().unwrap().is_none());
    }

    #[test]
    fn recall_with_an_open_batch_changes_nothing() {
        let (_root, store, id, state, _path) = fixture();
        state
            .begin_transaction("turn".into(), "panel:x".into())
            .unwrap();
        let requests = Requests::default();
        assert_eq!(
            refused(recall_in(&requests, &state, &store, &id, plain(0)).unwrap()),
            RecallRefusal::BatchOpen
        );
        assert_eq!(store.view(&id).unwrap().len(), 3);
        assert_eq!(state.lock_inner().project.properties.tempo, 150.0);
    }

    #[test]
    fn a_recall_and_undo_refuses_a_position_from_another_project_file() {
        let (root, store, id, state, _path) = fixture();
        let other = root.path().join("other.ocp");
        std::fs::write(&other, AFTER).unwrap();
        state.lock_inner().file_path = Some(other);
        let requests = Requests::default();
        assert_eq!(
            refused(recall_in(&requests, &state, &store, &id, with_undo(&state, 0)).unwrap()),
            RecallRefusal::OtherProject
        );
        assert_eq!(state.lock_inner().project.properties.tempo, 150.0);
        assert_eq!(store.view(&id).unwrap().len(), 3);
        // A plain recall does not touch the document, so it still runs.
        assert!(matches!(
            recall_in(&requests, &state, &store, &id, plain(0)).unwrap(),
            RecallOutcome::Recalled { .. }
        ));
        assert!(store.view(&id).unwrap().is_empty());
    }

    #[test]
    fn a_recall_and_undo_refuses_a_message_without_a_recorded_position() {
        let (_root, store, id, state, _path) = fixture();
        let row = user("no position", &"c".repeat(64));
        store.append_turn(&id, &[row], None).unwrap();
        let requests = Requests::default();
        // The fixture's rows are indices 0..2; the appended row is 3.
        assert_eq!(
            refused(recall_in(&requests, &state, &store, &id, with_undo(&state, 3)).unwrap()),
            RecallRefusal::NoRecordedPosition
        );
        assert_eq!(store.view(&id).unwrap().len(), 4);
        assert_eq!(state.lock_inner().project.properties.tempo, 150.0);
        // A plain recall still cuts at that message.
        assert!(matches!(
            recall_in(&requests, &state, &store, &id, plain(3)).unwrap(),
            RecallOutcome::Recalled { .. }
        ));
        assert_eq!(store.view(&id).unwrap().len(), 3);
    }

    #[test]
    fn a_recall_and_undo_refuses_a_cleared_position() {
        let (_root, store, id, state, path) = fixture();
        let project = crate::ai::sessions::canonical_path(&path)
            .to_string_lossy()
            .into_owned();
        let row = json!({
            "role": "user", "content": "lost",
            "message_meta": sessions::message_meta(sessions::MessageKind::User),
            "history_at": { "project": project, "level": 3, "at": 999_999_u64 },
        });
        store.append_turn(&id, &[row], None).unwrap();
        let requests = Requests::default();
        assert_eq!(
            refused(recall_in(&requests, &state, &store, &id, with_undo(&state, 3)).unwrap()),
            RecallRefusal::PositionCleared
        );
        assert_eq!(store.view(&id).unwrap().len(), 4);
    }

    #[test]
    fn a_recall_refuses_a_root_rebased_by_history_cleanup() {
        let (_root, store, id, state, _path) = fixture_edited_as(true);
        let _acting = crate::edit_history::act_as(crate::edit_history::Author::Agent {
            session: Some(id.clone()),
        });
        apply_edit(&state, "@project \"Recall\"\n  tempo: 160\n");
        let before = {
            let mut inner = state.lock_inner();
            assert_eq!(inner.undo.clear_older(1).unwrap(), 1);
            (
                inner.project.clone(),
                inner.dsl_source.clone(),
                inner.undo.applied_level(),
                inner.undo.total_levels(),
            )
        };
        let rows = store.view(&id).unwrap();
        let requests = Requests::default();
        assert_eq!(
            refused(recall_in(&requests, &state, &store, &id, with_undo(&state, 0)).unwrap()),
            RecallRefusal::PositionCleared,
        );
        let inner = state.lock_inner();
        assert_eq!(inner.project, before.0);
        assert_eq!(inner.dsl_source, before.1);
        assert_eq!(inner.undo.applied_level(), before.2);
        assert_eq!(inner.undo.total_levels(), before.3);
        assert_eq!(store.view(&id).unwrap(), rows);
    }

    #[test]
    fn a_recall_with_undo_is_refused_inside_an_edit_preview() {
        let (_root, store, id, state, _path) = fixture();
        {
            let mut inner = state.lock_inner();
            inner.preview = Some(crate::preview::PreviewSession {
                base_project: inner.project.clone(),
                base_dsl: inner.dsl_source.to_string(),
                proposal_project: inner.project.clone(),
                proposal_dsl: inner.dsl_source.to_string(),
                subtree_dsl: String::new(),
                side: crate::preview::PreviewSide::Base,
                target_path: "project".into(),
                highlight: crate::preview::PreviewHighlight::default(),
                base_dirty: inner.dirty,
            });
        }
        let requests = Requests::default();
        let outcome = recall_in(&requests, &state, &store, &id, with_undo(&state, 0)).unwrap();
        assert_eq!(refused(outcome), RecallRefusal::PreviewOpen);
        assert_eq!(state.lock_inner().project.properties.tempo, 150.0);
        assert_eq!(store.view(&id).unwrap().len(), 3);
    }

    #[test]
    fn a_recall_reports_a_file_it_could_not_write() {
        let root = tempfile::tempdir().unwrap();
        let blocked = root.path().join("blocked");
        std::fs::write(&blocked, "not a directory").unwrap();
        let path = blocked.join("song.ocp");
        let store = Store::new(root.path().join("sessions"));
        let id = store.create(None, None, Some("Blocked"), None).unwrap().id;
        let state = AppState::new();
        {
            let mut inner = state.lock_inner();
            inner.project = oc_dsl::parse(BEFORE).unwrap();
            inner.dsl_source = oc_dsl::serialize(&inner.project).into();
            inner.file_path = Some(path);
        }
        record_user(&state, &store, &id, "first");
        let _acting = crate::edit_history::act_as(crate::edit_history::Author::Agent {
            session: Some(id.clone()),
        });
        apply_edit(&state, AFTER);
        let requests = Requests::default();
        let (_, _, snapshot, unsaved) =
            recalled(recall_in(&requests, &state, &store, &id, with_undo(&state, 0)).unwrap());
        assert!(snapshot.is_some());
        assert!(
            unsaved
                .as_deref()
                .is_some_and(|reason| reason.contains("not written")),
            "{unsaved:?}"
        );
        assert_eq!(state.lock_inner().project.properties.tempo, 120.0);
    }
}
