//! The loop against a scripted host: a provider that replies from a list, a
//! project that counts edits, and a real session store on disk.

use super::*;
use crate::ai::sessions::Store;
use crate::ai::sessions::turns::check_pairing;
use crate::tool_registry::ToolId;
use std::collections::VecDeque;
use std::sync::Mutex;

async fn run_turn<H: Host>(host: &H, spec: TurnSpec, cancel: Cancel) -> TurnOutcome {
    let tools = Projection::new(
        spec.toolsets.as_deref(),
        host.refresh().await.epoch.is_some(),
    );
    run_projected(host, spec, cancel, tools).await
}

type ScriptedReply = Box<dyn FnMut(&Fake, &[Value]) -> Value + Send>;

#[derive(Default)]
struct World {
    offered: Vec<Vec<String>>,
    schema_tokens: Vec<u64>,
    output_limits: Vec<Option<u64>>,
    replies: VecDeque<Result<Value, AiError>>,
    scripted_reply: Option<ScriptedReply>,
    history_turn: Option<String>,
    sent: Vec<Vec<Value>>,
    calls: Vec<String>,
    stored_result_calls: Vec<String>,
    dsl: String,
    revision: u64,
    batch: Option<String>,
    committed: usize,
    events: Vec<TurnEvent>,
    decisions: VecDeque<Option<Decision>>,
    asked: Vec<ApprovalRequest>,
    user_replies: VecDeque<Option<Reply>>,
    user_questions: Vec<UserQuestion>,
    /// Cancel when this tool is dispatched, after it ran.
    cancel_on: Option<String>,
    /// Pause after the journal accepts an agent state update.
    hold_plan_record: bool,
    /// Fail the store write after this many records.
    record_budget: Option<usize>,
    invalid: bool,
    /// Documents from this revision on do not validate.
    invalid_from: Option<u64>,
    /// Mutations succeed without changing the document.
    noop: bool,
    /// The call whose result carries typed edit facts.
    typed_changes_on: Option<String>,
    /// The model writes its calls in text.
    text_protocol: bool,
    undos: usize,
    steer_on_tool: Option<String>,
    /// Enqueue a steer during this send (1 is the first).
    steer_on_send: Option<usize>,
    /// Make the batch close fail at this step.
    commit_failure: Option<CommitFailure>,
    /// The facts the open batch would describe at close.
    turn_changes: Option<oc_dsl::change::ChangeSet>,
    /// Someone else edits the project while this tool runs.
    edit_elsewhere_on: Option<String>,
    clip_edit_during_send: Option<String>,
    clip_review_error: bool,
    clip_edit_during_review: Option<String>,
    clip_reviewed: Vec<Document>,
    /// The model's input window in tokens; 0 when unknown.
    context_length: u64,
    hold_compaction: bool,
    /// Why a modifying call cannot run on the open project.
    binding_refusal: Option<String>,
    /// Authoring warnings the next edit reports once.
    warning_once: Option<String>,
}

mod clip_workflow;
mod plan_updates;

struct Fake {
    clips: Option<crate::state::AppState>,
    world: Mutex<World>,
    store: Store,
    session: String,
    cancel: Cancel,
    steering: steering::Steering,
    compaction_started: tokio::sync::Notify,
    plan_recorded: tokio::sync::Notify,
    _root: tempfile::TempDir,
}

impl Fake {
    /// The fake validator: every document is invalid with `invalid`, and
    /// documents from revision `invalid_from` on are too.
    fn errors_of(&self, dsl: &str) -> Vec<String> {
        let world = self.world();
        let revision = dsl
            .strip_prefix("@project r")
            .and_then(|n| n.parse::<u64>().ok())
            .unwrap_or(0);
        if world.invalid || world.invalid_from.is_some_and(|from| revision >= from) {
            vec!["bad".into()]
        } else {
            Vec::new()
        }
    }

    fn new(replies: Vec<Value>) -> Self {
        let root = tempfile::tempdir().unwrap();
        let store = Store::new(root.path().join("sessions"));
        let session = store.create(None, None, Some("Fixture"), None).unwrap().id;
        Self {
            clips: None,
            world: Mutex::new(World {
                replies: replies.into_iter().map(Ok).collect(),
                dsl: "@project".into(),
                text_protocol: true,
                ..World::default()
            }),
            store,
            session,
            cancel: Cancel::default(),
            steering: steering::Steering::default(),
            compaction_started: tokio::sync::Notify::new(),
            plan_recorded: tokio::sync::Notify::new(),
            _root: root,
        }
    }

    fn world(&self) -> std::sync::MutexGuard<'_, World> {
        self.world.lock().unwrap()
    }

    fn spec(&self, permission: SessionPermission) -> TurnSpec {
        let user =
            json!({"role":"user","content":"make it","message_meta":{"version":1,"kind":"user"}});
        self.store
            .append_turn(&self.session, std::slice::from_ref(&user), None)
            .unwrap();
        let (text_protocol, context_length) = {
            let world = self.world();
            (world.text_protocol, world.context_length)
        };
        TurnSpec {
            wire: vec![json!({"role":"system","content":"sys"}), user],
            permission,
            label: "AI edit".into(),
            audio: None,
            scope: self.session.clone(),
            toolsets: None,
            text_protocol,
            context_length,
            max_output: 0,
        }
    }

    async fn run(&self, permission: SessionPermission) -> TurnOutcome {
        let spec = self.spec(permission);
        run_turn(self, spec, self.cancel.clone()).await
    }

    fn saved(&self) -> Vec<Value> {
        self.store.view(&self.session).unwrap()
    }

    fn results(&self) -> Vec<(String, Value)> {
        self.saved()
            .iter()
            .filter(|message| message["role"] == "tool")
            .map(|message| {
                (
                    message["tool_call_id"].as_str().unwrap().to_owned(),
                    serde_json::from_str(message["content"].as_str().unwrap())
                        .unwrap_or(Value::Null),
                )
            })
            .collect()
    }
}

impl Host for Fake {
    type PreparedEdit = host::PreparedEdit;

    async fn plan_audio_tool(&self, reference: &str) -> Option<ToolId> {
        self.store.native_audio_tool(&self.session, reference).ok()
    }

    async fn verify_plan_audio(
        &self,
        reference: &str,
        toolsets: Option<&[String]>,
        cancel: &Cancel,
    ) -> PlanAudioCheck {
        self.store.verify_plan_audio(
            &self.session,
            reference,
            |tool| plan_evidence::allows_audio_origin(tool, toolsets),
            &cancel.flag(),
        )
    }

    fn checkpoint_steering(&self) -> bool {
        self.clips.is_some()
    }

    async fn record_steering(&self, messages: &[Value]) -> Result<Vec<Value>, String> {
        if let Some(state) = &self.clips {
            let inner = state.lock_inner();
            return steering::record(
                &self.store,
                &self.session,
                messages,
                None,
                &inner.dsl_source,
                inner.file_path.as_deref(),
                crate::ai::sessions::HistoryAt::of(&inner).as_ref(),
            );
        }
        self.record(messages).await
    }

    fn steering(&self) -> Option<&steering::Steering> {
        Some(&self.steering)
    }
    async fn begin_batch(&self, label: &str) -> Result<(), String> {
        if let Some(state) = &self.clips {
            if let Some(turn) = self.world().history_turn.clone() {
                let mut inner = state.lock_inner();
                inner.begin_transaction(label.into(), self.owner())?;
                inner.transaction.as_mut().unwrap().turn = Some(turn);
                return Ok(());
            }
            return state
                .begin_transaction(label.into(), self.owner())
                .map(|_| ());
        }
        if let Some(refusal) = self.world().binding_refusal.clone() {
            return Err(refusal);
        }
        self.call(
            "transaction_begin",
            &json!({ "label": label }),
            &Cancel::default(),
        )
        .await
        .map(|_| ())
        .map_err(|refusal| refusal.to_string())
    }

    async fn batch_changes(&self) -> Option<oc_dsl::change::ChangeSet> {
        self.world().turn_changes.clone()
    }

    async fn commit_batch(&self) -> host::batch::BatchClose {
        if let Some(state) = &self.clips {
            self.world().committed += 1;
            return host::commit_batch_and_save(state, &self.owner());
        }
        let failure = self.world().commit_failure;
        if let Some(failure) = failure {
            // A save failure is a commit that landed and a file that did not.
            if failure == CommitFailure::Save {
                self.world().committed += 1;
            }
            return host::batch::BatchClose {
                publication: None,
                journal_entry: None,
                outcome: Err(CommitError {
                    failure,
                    message: "the disk is full".into(),
                }),
            };
        }
        let outcome = self
            .call("transaction_commit", &json!({}), &Cancel::default())
            .await
            .map(|_| ())
            .map_err(|refusal| CommitError::commit(refusal.to_string()));
        host::batch::BatchClose {
            publication: None,
            journal_entry: None,
            outcome,
        }
    }

    async fn send(
        &self,
        wire: &[Value],
        _round: usize,
        tools: Vec<crate::ai::ToolSpec>,
        output_limit: Option<u64>,
    ) -> Result<Value, AiError> {
        let mut world = self.world();
        world
            .schema_tokens
            .push(tools.iter().map(crate::ai::sessions::tool_tokens).sum());
        world
            .offered
            .push(tools.into_iter().map(|spec| spec.name).collect());
        world.output_limits.push(output_limit);
        world.sent.push(wire.to_vec());
        if let Some(source) = world.clip_edit_during_send.take() {
            self.edit_during_send(source);
        }
        if world.steer_on_send == Some(world.sent.len()) {
            world.steer_on_send = None;
            // The fake reads no receipt; the loop's delivery is checked on the wire.
            drop(self.steering.enqueue(json!({"role":"user", "content":"make the drop longer", "message_meta":message_meta(MessageKind::User)})).unwrap());
        }
        if let Some(mut model) = world.scripted_reply.take() {
            drop(world);
            let reply = model(self, wire);
            self.world().scripted_reply = Some(model);
            return Ok(reply);
        }
        world
            .replies
            .pop_front()
            .unwrap_or_else(|| Ok(json!({"role":"assistant","content":"done"})))
    }

    async fn call(&self, tool: &str, args: &Value, cancel: &Cancel) -> Result<Dispatched, Value> {
        let mut world = self.world();
        world.calls.push(tool.to_owned());
        if world.steer_on_tool.as_deref() == Some(tool) {
            world.steer_on_tool = None;
            // The fake reads no receipt; the loop's delivery is checked on the wire.
            drop(self.steering.enqueue(json!({"role":"user", "content":"soften the highs", "message_meta":message_meta(MessageKind::User)})).unwrap());
        }
        if world.cancel_on.as_deref() == Some(tool) {
            self.cancel.cancel();
        }
        if world.edit_elsewhere_on.as_deref() == Some(tool) {
            world.edit_elsewhere_on = None;
            world.revision += 1;
            world.dsl = format!("@project r{}", world.revision);
        }
        if tool == "audio_compare" && args.get("blind").is_some() {
            use crate::ai::session_usage::{Purpose, SessionLease};
            let id = format!("panel-blind-{}", world.calls.len());
            drop(world);
            let lease = SessionLease::admit(
                Store::new(self.store.root()),
                &self.session,
                &id,
                Purpose::Chat,
            )
            .unwrap();
            return host::dispatch_blind_comparison(
                &self.store,
                &self.session,
                &lease.update().incarnation,
                args,
                cancel.flag().as_ref(),
            );
        }
        if let Some(result) = host::dispatch_native_analysis(
            &self.store,
            &self.session,
            tool,
            args,
            cancel.flag().as_ref(),
        ) {
            return result.map_err(|error| json!({"error":error}));
        }
        if let Some(state) = &self.clips {
            drop(world);
            return self.call_clips(state, tool, args);
        }
        if let Some(id @ (ToolId::AudioAnalyze | ToolId::AudioCompare)) = ToolId::parse(tool) {
            drop(world);
            let flag = cancel.flag();
            return crate::agent_tools::audio_analysis::dispatch_cancellable(
                id,
                args,
                Some(flag.as_ref()),
            )
            .map(Dispatched::from)
            .map_err(|error| json!({"error": error.to_string()}));
        }
        let previous = world.revision;
        let before = world.dsl.clone();
        let result = match tool {
            "transaction_begin" => {
                world.batch = Some(args["label"].as_str().unwrap_or_default().to_owned());
                Ok(json!({"active": true}))
            }
            "transaction_commit" => {
                world
                    .batch
                    .take()
                    .ok_or_else(|| json!({"error":"no batch"}))?;
                world.committed += 1;
                Ok(json!({"committed": true}))
            }
            "transaction_rollback" => {
                world.batch = None;
                Ok(json!({"rolled_back": true}))
            }
            "tracks_add" | "project_set_tempo" | "tracks_remove" => {
                if world.batch.is_none() {
                    return Err(json!({"error":"outside the turn's batch"}));
                }
                if world.noop {
                    return Ok(json!({"ok": true}).into());
                }
                world.revision += 1;
                world.dsl = format!("@project r{}", world.revision);
                Ok(
                    json!({"revision": world.revision, "dsl_source": world.dsl, "project": {"tracks": []}}),
                )
            }
            "big_read" => Ok(json!({"rows": "x".repeat(20_000)})),
            "refused" => Err(json!({"error": "refused: nope"})),
            _ => Ok(json!({"ok": true})),
        };
        let result = result?;
        let changes =
            (world.typed_changes_on.as_deref() == Some(tool)).then(|| oc_dsl::change::ChangeSet {
                changes: vec![oc_dsl::change::Change::Tempo {
                    from: 120.0,
                    to: 132.0,
                }],
                more: 0,
            });
        Ok(Dispatched {
            value: result,
            changes,
            written: (world.revision != previous).then(|| ReviewedWrite {
                before: before.into(),
                document: Document {
                    epoch: None,
                    transaction_id: None,
                    dsl: world.dsl.clone().into(),
                    revision: world.revision,
                    track_count: 1,
                },
                epoch: world.revision,
                batch: 0,
            }),
            clip_edit: None,
        })
    }

    async fn archive_audition(
        &self,
        result: &mut Value,
        delivery: &mut Value,
        keep_listening: bool,
        cancel: &Cancel,
    ) -> Result<(), String> {
        self.store.archive_loop_audition(
            &self.session,
            None,
            result,
            delivery,
            keep_listening,
            cancel.flag().as_ref(),
        )
    }

    async fn ask(&self, request: ApprovalRequest) -> Option<Decision> {
        let mut world = self.world();
        world.asked.push(request);
        world.decisions.pop_front().flatten()
    }

    async fn ask_user(&self, request: UserQuestion) -> Option<Reply> {
        let mut world = self.world();
        world.user_questions.push(request);
        world.user_replies.pop_front().flatten()
    }

    fn allowed(&self) -> Vec<String> {
        Vec::new()
    }

    async fn compact(&self, cancel: &Cancel) -> Result<Vec<Value>, CompactionFailure> {
        let hold = self.world().hold_compaction;
        if hold {
            self.compaction_started.notify_one();
            cancel.cancelled().await;
            return Err(CompactionFailure::Cancelled);
        }
        let dsl = self.world().dsl.clone();
        let facts = crate::ai::sessions::ProjectFacts {
            path: None,
            dsl_digest: crate::ai::sessions::dsl_digest(&dsl),
            track_count: 1,
        };
        self.store
            .compact(&self.session, None, &facts)
            .map(|compaction| compaction.messages)
            .map_err(|_| CompactionFailure::Conflict)
    }

    async fn record(&self, messages: &[Value]) -> Result<Vec<Value>, String> {
        {
            let mut world = self.world();
            if let Some(budget) = world.record_budget.as_mut() {
                if *budget == 0 {
                    return Err("disk full".into());
                }
                *budget -= 1;
            }
        }
        let saved = self.store.append_turn(&self.session, messages, None)?;
        if saved.iter().any(crate::ai::sessions::turns::is_agent_state) {
            let (cancel, hold) = {
                let world = self.world();
                (
                    world.cancel_on.as_deref() == Some(PLAN_UPDATE),
                    world.hold_plan_record,
                )
            };
            if cancel {
                self.cancel.cancel();
            }
            if hold {
                self.plan_recorded.notify_one();
                std::future::pending::<()>().await;
            }
        }
        Ok(saved)
    }

    async fn stored_result(&self, call: &str, sha: &str) -> Option<String> {
        self.world().stored_result_calls.push(call.to_owned());
        self.store.stored_result(&self.session, sha).ok().flatten()
    }

    async fn started(&self, call_id: &str) -> Result<(), String> {
        self.store.mark_started(&self.session, call_id)
    }

    async fn close_round(&self) -> Result<Vec<crate::ai::sessions::turns::Closed>, String> {
        self.store.close_round_typed(&self.session)
    }

    fn emit(&self, event: TurnEvent) {
        self.world().events.push(event);
    }

    async fn refresh(&self) -> Document {
        if let Some(state) = &self.clips {
            return Document::capture(&state.lock_inner());
        }
        let world = self.world();
        Document {
            epoch: None,
            transaction_id: None,
            dsl: world.dsl.clone().into(),
            revision: world.revision,
            track_count: 1,
        }
    }

    async fn prepare_edit(
        &self,
        path: &str,
        dsl: &str,
        expected: &Document,
    ) -> Result<Self::PreparedEdit, Vec<String>> {
        if let Some(state) = &self.clips {
            let prepared = crate::agent_tools::clips::prepare_proposal(
                state,
                path,
                dsl,
                expected,
                &self.owner(),
            )
            .map_err(|issue| vec![crate::commands::clip_validation_message(&issue)])?;
            return Ok(host::PreparedEdit(host::EditPreparation::Clip(Box::new(
                prepared,
            ))));
        }
        let errors = self.errors_of(dsl);
        if errors.is_empty() {
            Ok(host::PreparedEdit(host::EditPreparation::Score {
                path: path.to_owned(),
                dsl: dsl.to_owned(),
            }))
        } else {
            Err(errors)
        }
    }

    async fn apply_edit(
        &self,
        prepared: Self::PreparedEdit,
        expected: &Document,
    ) -> Result<Edited, String> {
        let dsl = match prepared.0 {
            host::EditPreparation::Clip(proposal) => {
                let _acting = crate::edit_history::act_as(
                    crate::edit_history::Author::from_caller(&self.owner()),
                );
                return proposal.apply(self.clips.as_ref().unwrap(), expected);
            }
            host::EditPreparation::Score { dsl, .. } => dsl,
        };
        let mut world = self.world();
        if world.dsl != expected.dsl || world.revision != expected.revision {
            return Err("changed".into());
        }
        if world.batch.is_none() {
            return Err("outside the turn's batch".into());
        }
        world.revision += 1;
        world.dsl = dsl;
        // A fixture document that parses is described like the app's.
        let changes = match (oc_dsl::parse(&expected.dsl), oc_dsl::parse(&world.dsl)) {
            (Ok(before), Ok(after)) => crate::agent_api::describe_edit(&before, &after),
            _ => None,
        };
        let warnings: Vec<_> = world.warning_once.take().into_iter().collect();
        Ok(Edited {
            document: Document {
                epoch: None,
                transaction_id: None,
                dsl: world.dsl.clone().into(),
                revision: world.revision,
                track_count: 1,
            },
            changes,
            warnings: crate::agent_tools::warnings::WarningPage::score_edit(&warnings),
            playback_gap: None,
            clip_edit: None,
        })
    }

    fn subtree(&self, prepared: &Self::PreparedEdit) -> String {
        match &prepared.0 {
            host::EditPreparation::Clip(proposal) => proposal.original_text(),
            host::EditPreparation::Score { .. } => "old".into(),
        }
    }

    async fn introduced_errors(
        &self,
        before: &oc_dsl::authored::Shared<String>,
        after: &Document,
    ) -> Result<Vec<String>, String> {
        if let Some(state) = &self.clips {
            let (refuse, replacement) = {
                let mut world = self.world();
                world.clip_reviewed.push(after.clone());
                (
                    world.clip_review_error,
                    world.clip_edit_during_review.take(),
                )
            };
            if let Some(source) = replacement {
                let mut inner = state.lock_inner();
                let revision = inner.revision;
                inner
                    .commit_clip(
                        crate::state::clip_document::Candidate::parse(source).unwrap(),
                        crate::state::UndoEdit::new(
                            "Another batch edit",
                            crate::state::UndoScope::Project,
                        ),
                        revision,
                        Some(&self.owner()),
                    )
                    .unwrap();
            }
            if refuse {
                return Ok(vec!["bad".into()]);
            }
            return crate::commands::reviewed_edit_errors(state, before, after, &self.owner());
        }
        let errors = |dsl: &str| self.errors_of(dsl);
        let existing = errors(before);
        Ok(errors(&after.dsl)
            .into_iter()
            .filter(|error| !existing.contains(error))
            .collect())
    }

    async fn undo(&self, written: ReviewedWrite) -> Result<Document, String> {
        if let Some(state) = &self.clips {
            return written
                .undo(&mut state.lock_inner(), &self.owner())
                .map(|rewound| rewound.document);
        }
        let mut world = self.world();
        if world.revision != written.document.revision || world.dsl != written.document.dsl {
            return Err("moved".into());
        }
        world.undos += 1;
        Ok(written.document)
    }
}

fn round(calls: &[(&str, &str)]) -> Value {
    json!({
        "role": "assistant",
        "content": null,
        "tool_calls": calls.iter().map(|(id, name)| json!({
            "id": id, "type": "function", "function": {"name": name, "arguments": "{}"}
        })).collect::<Vec<_>>(),
    })
}

fn block_on<T>(future: impl Future<Output = T>) -> T {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(future)
}

#[test]
fn an_answered_turn_saves_every_round_and_commits_once() {
    let fake = Fake::new(vec![
        round(&[("a", "tracks_add"), ("b", "project_get")]),
        round(&[("c", "project_set_tempo")]),
        json!({"role":"assistant","content":"All set."}),
    ]);
    let outcome = block_on(fake.run(SessionPermission::Write));
    assert_eq!((outcome.text.as_str(), outcome.failed), ("All set.", false));
    let world = fake.world();
    assert_eq!(
        world
            .calls
            .iter()
            .filter(|c| *c == "transaction_begin")
            .count(),
        1
    );
    assert_eq!(world.committed, 1);
    assert!(world.batch.is_none());
    let saved = fake.saved();
    assert_eq!(check_pairing(&saved), Ok(()));
    assert_eq!(saved.last().unwrap()["content"], "All set.");
    // The second request carried the first round's results exactly as saved.
    let second = &world.sent[1];
    assert_eq!(&second[1..], &saved[..second.len() - 1]);
}

#[test]
fn a_file_switch_mid_turn_refuses_every_mutation_before_a_batch_opens() {
    let fake = Fake::new(vec![
        round(&[("a", "tracks_add")]),
        json!({"role":"assistant","content":"nothing applied"}),
    ]);
    fake.world().binding_refusal = Some("The conversation is bound to another file".into());
    let outcome = block_on(fake.run(SessionPermission::Write));
    let world = fake.world();
    assert!(!world.calls.iter().any(|call| call == "tracks_add"));
    assert!(
        !world.calls.iter().any(|call| call == "transaction_begin"),
        "no batch opens on the file the conversation left"
    );
    assert_eq!(world.revision, 0, "the document is untouched");
    assert_eq!(
        world.sent.len(),
        2,
        "the model gets the refusal and answers"
    );
    assert_eq!(outcome.text, "nothing applied");
    assert!(!outcome.failed);
}

#[test]
fn the_turn_outcome_carries_the_committed_batches_changes_once() {
    use oc_dsl::change::{Change, ChangeSet};
    let fake = Fake::new(vec![
        round(&[("a", "tracks_add"), ("b", "transaction_commit")]),
        json!({"role":"assistant","content":"All set."}),
    ]);
    fake.world().turn_changes = Some(ChangeSet {
        changes: vec![Change::Tempo {
            from: 120.0,
            to: 132.0,
        }],
        more: 0,
    });
    // The loop answers the model's commit itself; were it dispatched, the fake
    // would also attach the batch facts to that row.
    fake.world().typed_changes_on = Some("transaction_commit".into());
    let outcome = block_on(fake.run(SessionPermission::Write));
    assert!(!outcome.failed);
    assert_eq!(
        outcome.changes,
        Some(ChangeSet {
            changes: vec![Change::Tempo {
                from: 120.0,
                to: 132.0,
            }],
            more: 0,
        })
    );
    // The deferred commit row itself carries no facts; the turn reports them once.
    assert!(fake.results()[1].1.get("changes").is_none());

    // A read-only turn has no facts to report.
    let plain = Fake::new(vec![json!({"role":"assistant","content":"Nothing to do."})]);
    assert_eq!(block_on(plain.run(SessionPermission::Write)).changes, None);
}

#[test]
fn plan_update_records_typed_rows_and_refreshes_the_derived_context_row() {
    let call = json!({
        "role": "assistant",
        "content": null,
        "tool_calls": [{
            "id": "p1",
            "type": "function",
            "function": {
                "name": "plan_update",
                "arguments": json!({
                    "goal": "finish the bridge",
                    "items": [
                        {"text": "write", "status": "done"},
                        {"text": "mix", "status": "in_progress"}
                    ]
                }).to_string()
            }
        }]
    });
    let fake = Fake::new(vec![call, json!({"role":"assistant","content":"Planned."})]);
    let outcome = block_on(fake.run(SessionPermission::Write));
    assert_eq!((outcome.text.as_str(), outcome.failed), ("Planned.", false));
    let saved = fake.saved();
    assert_eq!(check_pairing(&saved), Ok(()));
    let state_kinds: Vec<&str> = saved
        .iter()
        .filter_map(|row| row["message_meta"]["state"]["kind"].as_str())
        .collect();
    assert_eq!(state_kinds, ["goal_set", "plan_set"]);
    let (goal, plan) = crate::ai::session_state::current_state(&saved);
    assert_eq!(goal.unwrap().text, "finish the bridge");
    assert_eq!(plan.unwrap().len(), 2);
    assert!(
        saved
            .iter()
            .all(|row| row["context"] != crate::ai::session_state::CONTEXT_STATE),
        "the derived row is never saved"
    );
    // The next request carries the refreshed row after its system prompt.
    let world = fake.world();
    let second = &world.sent[1];
    let context = second
        .iter()
        .position(|row| row["context"] == crate::ai::session_state::CONTEXT_STATE)
        .expect("the next round carries the state");
    assert_eq!(second[context]["role"], "user");
    assert_eq!(
        second[context]["content"],
        "Goal: finish the bridge\nPlan:\n1. [done] write\n2. [in progress] mix"
    );
    assert!(context < crate::ai::agent_loop::wire::turn_ask(second).unwrap());
}

#[test]
fn a_failed_batch_commit_reports_no_changes() {
    use oc_dsl::change::{Change, ChangeSet};
    let fake = Fake::new(vec![round(&[("a", "tracks_add")])]);
    fake.world().turn_changes = Some(ChangeSet {
        changes: vec![Change::Tempo {
            from: 120.0,
            to: 132.0,
        }],
        more: 0,
    });
    fake.world().commit_failure = Some(CommitFailure::Commit);
    let outcome = block_on(fake.run(SessionPermission::Write));
    assert!(outcome.failed);
    assert_eq!(
        outcome.stop.as_ref().and_then(|stop| stop.commit_failure),
        Some(CommitFailure::Commit)
    );
    assert!(outcome.changes.is_none());
}

#[test]
fn cancel_mid_round_keeps_completed_results_and_marks_the_rest_not_run() {
    let fake = Fake::new(vec![round(&[
        ("a", "tracks_add"),
        ("b", "project_set_tempo"),
        ("c", "tracks_add"),
    ])]);
    fake.world().cancel_on = Some("project_set_tempo".into());
    let outcome = block_on(fake.run(SessionPermission::Write));
    let stop = outcome.stop.expect("a stop");
    assert!(stop.cancelled && stop.committed);
    assert_eq!(
        (stop.done, stop.planned, stop.not_run, stop.edits),
        (2, 3, 1, 2)
    );
    assert_eq!(stop.in_flight.as_deref(), Some("project_set_tempo"));
    let results = fake.results();
    assert_eq!(results.len(), 3);
    assert_eq!(
        results[0].1["revision"], 1,
        "the real result of a, not a placeholder"
    );
    assert_eq!(
        results[1].1["revision"], 2,
        "b ran before the cancel landed and keeps its result"
    );
    assert_eq!(results[2].1["not_run"], true);
    assert_eq!(
        fake.world().committed,
        1,
        "the edits stay as the turn's one entry"
    );
    assert_eq!(check_pairing(&fake.saved()), Ok(()));
}

fn ask_user_round(id: &str, args: Value) -> Value {
    json!({"role":"assistant","content":null,"tool_calls":[{
        "id":id,"type":"function",
        "function":{"name":"ask_user","arguments":args.to_string()}
    }]})
}

#[test]
fn ask_user_answers_with_a_chosen_option() {
    let fake = Fake::new(vec![
        ask_user_round(
            "q",
            json!({"question":"Which feel?","options":["Warm","Bright"]}),
        ),
        json!({"role":"assistant","content":"ok"}),
    ]);
    fake.world().user_replies.push_back(Some(Reply {
        option: Some(1),
        ..Reply::default()
    }));
    let outcome = block_on(fake.run(SessionPermission::Write));
    assert!(!outcome.failed, "{outcome:?}");
    let world = fake.world();
    assert_eq!(world.user_questions.len(), 1);
    assert_eq!(world.user_questions[0].question, "Which feel?");
    assert!(world.user_questions[0].free_text);
    drop(world);
    let result = &fake.results()[0].1;
    assert_eq!(result["answered"], true);
    assert_eq!(result["option"], "Bright");
    assert!(result.get("text").is_none());
    assert_eq!(fake.world().calls.len(), 0, "ask_user is not dispatched");
}

#[test]
fn ask_user_answers_with_free_text() {
    let fake = Fake::new(vec![
        ask_user_round("q", json!({"question":"What mood?","free_text":true})),
        json!({"role":"assistant","content":"ok"}),
    ]);
    fake.world().user_replies.push_back(Some(Reply {
        text: Some("Late-night jazz".into()),
        ..Reply::default()
    }));
    block_on(fake.run(SessionPermission::Write));
    let result = &fake.results()[0].1;
    assert_eq!(result["answered"], true);
    assert_eq!(result["text"], "Late-night jazz");
    assert!(result.get("option").is_none());
}

#[test]
fn an_expired_question_answers_with_the_typed_reason() {
    let fake = Fake::new(vec![
        ask_user_round("q", json!({"question":"Continue?"})),
        json!({"role":"assistant","content":"ok"}),
    ]);
    fake.world().user_replies.push_back(Some(Reply::expired()));
    block_on(fake.run(SessionPermission::Write));
    let result = &fake.results()[0].1;
    assert_eq!(result["answered"], false);
    assert_eq!(result["reason"], "expired");
}

#[test]
fn nobody_to_ask_answers_a_question_immediately() {
    let fake = Fake::new(vec![
        ask_user_round("q", json!({"question":"Continue?"})),
        json!({"role":"assistant","content":"ok"}),
    ]);
    block_on(fake.run(SessionPermission::Write));
    let result = &fake.results()[0].1;
    assert_eq!(result["answered"], false);
    assert_eq!(result["reason"], "no_user");
    assert_eq!(fake.world().user_questions.len(), 1);
}

#[test]
fn ask_user_refuses_a_question_over_its_bounds() {
    let long = "x".repeat(crate::agent_tools::question::MAX_QUESTION_CHARS + 1);
    let fake = Fake::new(vec![
        ask_user_round("q", json!({"question":long})),
        json!({"role":"assistant","content":"ok"}),
    ]);
    block_on(fake.run(SessionPermission::Write));
    let result = &fake.results()[0].1;
    assert!(
        result["error"]
            .as_str()
            .is_some_and(|text| text.contains("500"))
    );
    assert!(fake.world().user_questions.is_empty());
}

#[test]
fn the_round_cap_commits_and_closes_with_real_results() {
    let replies = (0..MAX_TOOL_ROUNDS)
        .map(|index| {
            let id = format!("r{index}");
            json!({"role":"assistant","content":null,"tool_calls":[{"id":id,"type":"function","function":{"name":"project_get","arguments":format!("{{\"n\":{index}}}")}}]})
        })
        .collect();
    let fake = Fake::new(replies);
    let outcome = block_on(fake.run(SessionPermission::Write));
    let stop = outcome.stop.expect("a stop");
    assert!(!stop.cancelled);
    assert_eq!((stop.done, stop.not_run), (MAX_TOOL_ROUNDS, 0));
    assert!(outcome.text.starts_with("stopped after 64 tool rounds"));
    let results = fake.results();
    assert_eq!(results.len(), MAX_TOOL_ROUNDS);
    assert!(results.iter().all(|(_, body)| body["ok"] == true));
    let notices: Vec<_> = fake
        .saved()
        .into_iter()
        .filter(|message| message["message_meta"]["kind"] == "round_budget")
        .collect();
    assert_eq!(notices.len(), ROUNDS_LEFT_NOTICE);
    for notice in notices {
        assert_eq!(notice["message_meta"]["notice"]["kind"], "budget");
        assert!(notice["message_meta"]["notice"]["rounds_left"].is_u64());
        assert!(notice["content"].as_str().unwrap().contains("tool round"));
    }
}

#[test]
fn context_share_reports_each_threshold_once_and_only_above_it() {
    let fixed = crate::ai::agent_loop::wire::offered_tool_tokens(None, true, false);
    // Size the batch of paged tool results to cross 75% from 62% regardless of
    // catalog growth.
    let mut second = round(&[]);
    second["tool_calls"] = json!(
        (0..5)
            .map(|index| json!({
                "id": format!("b{index}"),
                "type": "function",
                "function": {"name": "big_read", "arguments": "{}"},
            }))
            .collect::<Vec<_>>()
    );
    let fake = Fake::new(vec![
        round(&[("a", "project_get")]),
        second,
        json!({"role":"assistant","content":"ok"}),
    ]);
    // 62% at the first round leaves room below the fold limit; the 20k results
    // push the same turn past 75% without changing the measured shape.
    {
        let mut world = fake.world();
        world.context_length = (fixed as f64 / 0.62) as u64;
    }
    block_on(fake.run(SessionPermission::Write));
    let shares: Vec<u8> = fake
        .saved()
        .iter()
        .filter(|message| message["message_meta"]["kind"] == "round_budget")
        .filter_map(|message| message["message_meta"]["notice"]["context_share"].as_u64())
        .map(|share| share as u8)
        .collect();
    assert!(!shares.is_empty(), "the measured share is reported");
    assert!(shares[0] >= 60 && shares[0] < 75, "{shares:?}");
    assert!(shares.iter().any(|share| *share >= 75), "{shares:?}");
    assert_eq!(
        shares
            .iter()
            .filter(|share| **share >= 60 && **share < 75)
            .count(),
        1,
        "the 60% threshold is reported once: {shares:?}"
    );
}

#[test]
fn a_context_share_below_the_threshold_stays_silent() {
    let fixed = crate::ai::agent_loop::wire::offered_tool_tokens(None, true, false);
    let fake = Fake::new(vec![
        round(&[("a", "project_get")]),
        json!({"role":"assistant","content":"ok"}),
    ]);
    {
        let mut world = fake.world();
        world.context_length = fixed * 2;
    }
    block_on(fake.run(SessionPermission::Write));
    assert!(
        !fake.saved().iter().any(|message| {
            message["message_meta"]["kind"] == "round_budget"
                && message["message_meta"]["notice"]["context_share"].is_u64()
        }),
        "under 60% no context row is written"
    );
}

#[test]
fn a_provider_failure_after_edits_keeps_them_and_the_saved_round() {
    let fake = Fake::new(vec![round(&[("a", "tracks_add")])]);
    fake.world()
        .replies
        .push_back(Err(AiError::new("timeout", "The model request timed out")));
    let outcome = block_on(fake.run(SessionPermission::Write));
    let stop = outcome.stop.expect("a stop");
    assert!(stop.timed_out && stop.committed && !stop.failure_kept);
    assert_eq!(outcome.error.unwrap().kind, "timeout");
    assert_eq!(fake.results()[0].1["revision"], 1);
    assert_eq!(fake.world().committed, 1);
}

#[test]
fn a_failure_before_any_edit_is_a_plain_error() {
    let fake = Fake::new(Vec::new());
    fake.world()
        .replies
        .push_back(Err(AiError::new("auth", "bad key")));
    let outcome = block_on(fake.run(SessionPermission::Write));
    assert!(outcome.failed && outcome.stop.is_none());
    assert_eq!(outcome.text, "bad key");
    assert!(
        !fake
            .world()
            .calls
            .iter()
            .any(|c| c.starts_with("transaction"))
    );
}

#[test]
fn a_store_failure_stops_before_the_unsaved_call_runs() {
    let fake = Fake::new(vec![round(&[("a", "tracks_add"), ("b", "tracks_add")])]);
    // The assistant round and a's result save; b's result write fails.
    fake.world().record_budget = Some(2);
    let outcome = block_on(fake.run(SessionPermission::Write));
    assert_eq!(outcome.error.as_ref().unwrap().kind, "session_save");
    let results = fake.results();
    assert_eq!(results[0].1["revision"], 1);
    assert_eq!(
        results[1].1["outcome_unknown"], true,
        "b ran but its result was not saved"
    );
    assert_eq!(fake.world().committed, 1);
    assert_eq!(check_pairing(&fake.saved()), Ok(()));
}

#[test]
fn a_repeated_mutation_stops_and_keeps_what_landed() {
    let fake = Fake::new(vec![
        round(&[("a", "tracks_add")]),
        round(&[("b", "tracks_add")]),
    ]);
    let outcome = block_on(fake.run(SessionPermission::Write));
    let stop = outcome.stop.expect("a stop");
    assert!(stop.failure_kept && stop.committed);
    assert!(outcome.text.contains("repeated the same call twice"));
    assert_eq!(
        fake.world()
            .calls
            .iter()
            .filter(|c| *c == "tracks_add")
            .count(),
        1
    );
    assert_eq!(check_pairing(&fake.saved()), Ok(()));
}

#[test]
fn a_declined_confirm_call_never_opens_the_batch() {
    let fake = Fake::new(vec![round(&[("a", "tracks_remove")])]);
    fake.world().decisions.push_back(Some(Decision {
        approved: false,
        target: Some("Bass".into()),
        ..Decision::default()
    }));
    let outcome = block_on(fake.run(SessionPermission::Write));
    assert!(!outcome.failed);
    let world = fake.world();
    assert_eq!(world.asked[0].tool, "tracks_remove");
    assert!(
        world.calls.is_empty(),
        "nothing was dispatched: {:?}",
        world.calls
    );
    drop(world);
    assert_eq!(fake.results()[0].1["declined"], true);
}

#[test]
fn an_expired_question_refuses_its_call_and_never_applies_a_replacement() {
    let replace = json!({"role":"assistant","content":null,"tool_calls":[
        {"id":"r","type":"function","function":{"name":"tracks_remove","arguments":"{\"index\":0}"}},
        {"id":"e","type":"function","function":{"name":"edit_subtree","arguments":"{\"path\":\"project\",\"new_dsl\":\"@new\"}"}}
    ]});
    let fake = Fake::new(vec![replace, json!({"role":"assistant","content":"ok"})]);
    fake.world().decisions.push_back(Some(Decision::expired()));
    fake.world().decisions.push_back(Some(Decision::expired()));
    let outcome = block_on(fake.run(SessionPermission::RequireApproval));
    assert!(!outcome.failed, "{outcome:?}");
    let results = fake.results();
    for (_, result) in &results[..2] {
        assert_eq!(result["expired"], true);
        assert_eq!(result["declined"], false);
    }
    let world = fake.world();
    assert!(world.calls.is_empty(), "{:?}", world.calls);
    assert_ne!(
        world.dsl, "@new",
        "an expiry is not the nobody-attends path"
    );
    assert_eq!(world.committed, 0);
}

#[test]
fn nobody_to_ask_refuses_a_confirm_call_and_applies_a_valid_replacement() {
    let replace = json!({"role":"assistant","content":null,"tool_calls":[
        {"id":"r","type":"function","function":{"name":"tracks_remove","arguments":"{\"index\":0}"}},
        {"id":"e","type":"function","function":{"name":"edit_subtree","arguments":"{\"path\":\"project\",\"new_dsl\":\"@new\"}"}}
    ]});
    let fake = Fake::new(vec![replace]);
    let outcome = block_on(fake.run(SessionPermission::RequireApproval));
    assert!(!outcome.failed);
    let results = fake.results();
    assert_eq!(results[0].1["refused"], true);
    assert_eq!(results[1].1["applied"], true);
    assert_eq!(fake.world().dsl, "@new");
    assert_eq!(fake.world().committed, 1);
}

#[test]
fn an_invalid_replacement_never_reaches_the_person() {
    let edit = json!({"role":"assistant","content":null,"tool_calls":[
        {"id":"e","type":"function","function":{"name":"edit_subtree","arguments":"{\"path\":\"project\",\"new_dsl\":\"@x\"}"}}
    ]});
    let fake = Fake::new(vec![edit]);
    fake.world().invalid = true;
    block_on(fake.run(SessionPermission::RequireApproval));
    assert!(fake.world().asked.is_empty());
    assert_eq!(fake.results()[0].1["valid"], false);
    assert_eq!(fake.results()[0].1["tool_failed"], true);
    assert!(fake.world().batch.is_none() && fake.world().committed == 0);
}

#[test]
fn autoreview_previews_a_replacement_before_applying_it() {
    let edit = json!({"role":"assistant","content":null,"tool_calls":[
        {"id":"e","type":"function","function":{"name":"edit_subtree","arguments":"{\"path\":\"track:a\",\"new_dsl\":\"@x\"}"}}
    ]});
    let fake = Fake::new(vec![edit]);
    block_on(fake.run(SessionPermission::Autoreview));
    let world = fake.world();
    let preview = world
        .events
        .iter()
        .position(|event| matches!(event, TurnEvent::Preview { .. }))
        .unwrap();
    let result = world
        .events
        .iter()
        .position(
            |event| matches!(event, TurnEvent::Message { message } if message["role"] == "tool"),
        )
        .unwrap();
    assert!(preview < result);
    assert_eq!(world.dsl, "@x");
}

#[test]
fn a_model_commit_inside_the_turn_is_answered_by_the_loop() {
    let fake = Fake::new(vec![
        round(&[("a", "tracks_add"), ("b", "transaction_commit")]),
        json!({"role":"assistant","content":"ok"}),
    ]);
    block_on(fake.run(SessionPermission::Write));
    assert_eq!(fake.world().committed, 1, "only the loop's own commit ran");
    assert_eq!(fake.results()[1].1["committed"], false);
}

#[test]
fn a_model_rollback_is_saved_as_a_host_notice() {
    let fake = Fake::new(vec![
        round(&[("a", "tracks_add")]),
        round(&[("b", "transaction_rollback")]),
        json!({"role":"assistant","content":"ok"}),
    ]);
    fake.world().decisions.push_back(Some(Decision {
        approved: true,
        ..Decision::default()
    }));
    block_on(fake.run(SessionPermission::Write));
    let world = fake.world();
    let last = world.sent.last().unwrap();
    assert_eq!(world.committed, 0, "nothing is left to commit");
    assert!(
        last.iter()
            .any(|m| m["message_meta"]["kind"] == "host_notice")
    );
    drop(world);
    assert!(
        fake.saved()
            .iter()
            .any(|m| m["message_meta"]["kind"] == "host_notice")
    );
}

#[test]
fn a_large_result_is_paged_only_inside_its_conversation() {
    let page = json!({"role":"assistant","content":null,"tool_calls":[
        {"id":"p","type":"function","function":{"name":"read_toolcall","arguments":"{\"id\":\"big\",\"offset\":10,\"limit\":5}"}}
    ]});
    let fake = Fake::new(vec![round(&[("big", "big_read")]), page]);
    block_on(fake.run(SessionPermission::Write));
    let results = fake.results();
    assert_eq!(results[0].1["result_truncated"], true);
    assert_eq!(results[1].1["text"], "xxxxx");
    assert!(results::with_results(|store| store.full("elsewhere", "big")).is_none());
}

#[test]
fn paging_requires_the_current_answer_and_the_original_tool_grant() {
    use crate::ai::sessions::continuity::call_label;

    let signed = "signed-tool-call-".repeat(30);
    let alias = call_label(signed.as_str());
    for scenario in ["rewound", "reused", "deselected", "granted"] {
        let fake = Fake::new(vec![
            round(&[(signed.as_str(), "big_read")]),
            json!({"role":"assistant","content":"done"}),
        ]);
        block_on(fake.run(SessionPermission::Write));
        let mut spec = fake.spec(SessionPermission::Write);
        let mut wire = fake.saved();
        let call = wire
            .iter_mut()
            .find(|row| row["tool_calls"].is_array())
            .unwrap();
        call["tool_calls"][0]["function"]["name"] = json!("project_get");
        match scenario {
            "rewound" => wire.clear(),
            "reused" => {
                wire.push(round(&[(signed.as_str(), "project_get")]));
                wire.push(json!({"role":"tool","tool_call_id":signed,"content":"{}"}));
            }
            "deselected" => spec.toolsets = Some(vec![]),
            _ => spec.toolsets = Some(vec!["dsl-edit".into()]),
        }
        spec.wire.splice(1..1, wire);
        let page = read_pages(&[("alias", json!(alias)), ("legacy", json!(signed))]);
        fake.world().replies =
            vec![Ok(page), Ok(json!({"role":"assistant","content":"done"}))].into();
        block_on(run_turn(&fake, spec, fake.cancel.clone()));
        let results = fake.results();
        for (id, result) in results
            .iter()
            .filter(|(id, _)| id == "alias" || id == "legacy")
        {
            assert!(!result.to_string().contains(signed.as_str()));
            if scenario == "granted" {
                assert_eq!(result["text"], "xxxxx", "{id}: {result}");
                assert_eq!(result["id"], alias.as_ref());
            } else {
                assert!(
                    result["error"].is_string() && result.get("text").is_none(),
                    "{scenario}, {id}: {result}"
                );
            }
        }
        assert_eq!(
            results
                .iter()
                .filter(|(id, _)| id == "alias" || id == "legacy")
                .count(),
            2
        );
    }
}

fn read_pages(requests: &[(&str, Value)]) -> Value {
    let calls: Vec<_> = requests
        .iter()
        .map(|(id, _)| (*id, READ_TOOLCALL))
        .collect();
    let mut reply = round(&calls);
    for (index, (_, selector)) in requests.iter().enumerate() {
        reply["tool_calls"][index]["function"]["arguments"] =
            json!(json!({"id":selector,"offset":10,"limit":5}).to_string());
    }
    reply
}

#[test]
fn paging_reserves_its_alias_namespace_and_never_echoes_invalid_selectors() {
    use crate::ai::sessions::continuity::call_label;

    let signed = "signed-tool-call-".repeat(30);
    let alias = call_label(signed.as_str());
    let reserved_raw = format!("sha256:{}", "x".repeat(480));
    let unknown_raw = "unknown-tool-call-".repeat(30);
    let mut pages = read_pages(&[
        ("matching-alias", json!(alias)),
        ("reserved-raw", json!(reserved_raw)),
        ("unknown-raw", json!(unknown_raw)),
        ("invalid-type", json!({"id":unknown_raw})),
        ("invalid-args", Value::Null),
    ]);
    pages["tool_calls"][4]["function"]["arguments"] = json!(json!([unknown_raw]).to_string());
    let fake = Fake::new(vec![
        round(&[(signed.as_str(), "big_read")]),
        round(&[(alias.as_ref(), "project_get")]),
        round(&[(reserved_raw.as_str(), "big_read")]),
        pages,
    ]);
    block_on(fake.run(SessionPermission::Write));
    let results = fake.results();
    let matched = &results
        .iter()
        .find(|(id, _)| id == "matching-alias")
        .unwrap()
        .1;
    assert_eq!(matched["id"], alias.as_ref());
    assert_eq!(matched["text"], "xxxxx");
    for denied in [
        "reserved-raw",
        "unknown-raw",
        "invalid-type",
        "invalid-args",
    ] {
        let result = &results.iter().find(|(id, _)| id == denied).unwrap().1;
        assert!(result["error"].is_string(), "{denied}: {result}");
        assert!(result.get("id").is_none() && result.get("text").is_none());
        let content = result.to_string();
        assert!(
            !content.contains(unknown_raw.as_str()) && !content.contains(reserved_raw.as_str())
        );
    }
}

#[test]
fn measurement_validity_survives_bounded_agent_results_and_paging() {
    let fake = Fake::new(vec![]);
    let file = fake._root.path().join("short.wav");
    let mut noise = 123_u32;
    let samples: Vec<_> = (0..9_600)
        .map(|_| {
            noise = noise.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (noise as f32 / u32::MAX as f32 - 0.5) * 0.2
        })
        .collect();
    std::fs::write(
        &file,
        oc_engine::wav::mono_wav_bytes(&samples, 48_000).unwrap(),
    )
    .unwrap();
    let args = json!({"reference": file, "candidate": file});
    let call = |id: &str, name: &str, args: &Value| {
        json!({
            "role": "assistant", "content": null,
            "tool_calls": [{
                "id": id, "type": "function",
                "function": {"name": name, "arguments": args.to_string()},
            }],
        })
    };
    fake.world().replies.extend([
        Ok(call("short-comparison", "audio_compare", &args)),
        Ok(call(
            "page-comparison",
            "read_toolcall",
            &json!({
                "id": "short-comparison", "limit": wire::MAX_READ_CHARS
            }),
        )),
    ]);
    let outcome = block_on(fake.run(SessionPermission::Write));
    assert!(!outcome.failed);

    let saved = fake.saved();
    let row = saved
        .iter()
        .find(|m| m["tool_call_id"] == "short-comparison")
        .unwrap();
    let content = row["content"].as_str().unwrap();
    assert!(content.chars().count() <= wire::MAX_SENT_CHARS);
    let result: Value = serde_json::from_str(content).unwrap();
    assert_eq!(result["result_truncated"], true);
    assert_eq!(result["tool_failed"], false);
    assert!(result.get("preview").is_none());
    let summary = &result["measurement_validity_preview"];
    assert_eq!(summary["sample"]["max_abs_difference"], 0.0);
    assert_eq!(summary["aligned_pcm_frames"], 9_600);
    assert_eq!(summary["reference"]["sample_rate_hz"], 48_000);
    assert_eq!(
        summary["metrics"]["level"]["delta"]["rms_dbfs"]["value"],
        0.0
    );
    let third_octave = &summary["metrics"]["third_octave"];
    assert_eq!(third_octave["reason"], "insufficient_frames");
    assert!(third_octave.get("bands").is_none());
    assert!(summary["score"]["eligible_weight"].as_f64().unwrap() > 0.0);

    let sha = row["result_sha"].as_str().unwrap();
    let raw = fake
        .store
        .stored_result(&fake.session, sha)
        .unwrap()
        .unwrap();
    let report: Value = serde_json::from_str(&raw).unwrap();
    let bands = report["measurement_validity"]["metrics"]["third_octave"]["bands"]
        .as_array()
        .unwrap();
    assert_eq!(bands.len(), 30);
    assert_eq!(bands[0]["delta"].get("value"), Some(&Value::Null));
    let page = fake
        .results()
        .into_iter()
        .find(|(id, _)| id == "page-comparison")
        .unwrap()
        .1;
    assert_eq!(
        page["text"].as_str().unwrap(),
        raw.chars().take(wire::MAX_READ_CHARS).collect::<String>()
    );
}

#[test]
fn a_large_result_is_read_from_the_saved_conversation_once_the_cache_lost_it() {
    use crate::ai::sessions::continuity::call_label;

    let signed = "signed-tool-call-".repeat(30);
    let alias = call_label(signed.as_str());
    let fake = Fake::new(vec![
        round(&[(signed.as_str(), "big_read")]),
        json!({"role":"assistant","content":"done"}),
    ]);
    block_on(fake.run(SessionPermission::Write));
    let saved = fake.saved();
    let row = saved
        .iter()
        .find(|m| m["tool_call_id"] == signed.as_str())
        .unwrap();
    let preview: Value = serde_json::from_str(row["content"].as_str().unwrap()).unwrap();
    assert_eq!(preview["tool_call_id"], alias.as_ref());
    assert!(!preview.to_string().contains(signed.as_str()));
    assert!(row["result_sha"].is_string());
    assert!(row.get("full_result").is_none());
    // A restart, or eviction by other conversations, empties the cache.
    results::with_results(|store| store.forget(&fake.session));
    let page = read_pages(&[("p", json!(alias))]);
    fake.world().replies = vec![Ok(page), Ok(json!({"role":"assistant","content":"done"}))].into();
    let mut wire = vec![json!({"role":"system","content":"sys"})];
    wire.extend(saved);
    wire.push(
        json!({"role":"user","content":"continue","message_meta":{"version":1,"kind":"user"}}),
    );
    let spec = TurnSpec {
        wire,
        permission: SessionPermission::Write,
        label: "AI edit".into(),
        audio: None,
        scope: fake.session.clone(),
        toolsets: None,
        text_protocol: true,
        context_length: 0,
        max_output: 0,
    };
    block_on(run_turn(&fake, spec, fake.cancel.clone()));
    let results = fake.results();
    let read = results
        .iter()
        .find(|(id, _)| id == "p")
        .map(|(_, body)| body)
        .unwrap();
    assert_eq!(read["text"], "xxxxx", "{results:?}");
    assert_eq!(read["id"], alias.as_ref());
    assert_eq!(fake.world().stored_result_calls, [signed]);
    assert_eq!(check_pairing(&fake.saved()), Ok(()));
}

#[test]
fn a_text_protocol_call_runs_and_its_result_is_a_user_message() {
    let fake = Fake::new(vec![
        json!({"role":"assistant","content":"Checking.\n```json\n{\"tool\":\"project_get\",\"args\":{}}\n```"}),
        json!({"role":"assistant","content":"done"}),
    ]);
    let outcome = block_on(fake.run(SessionPermission::Write));
    assert!(!outcome.failed);
    let saved = fake.saved();
    assert!(
        saved
            .iter()
            .any(|m| m["message_meta"]["kind"] == "application_result")
    );
    assert_eq!(check_pairing(&saved), Ok(()));
}

#[test]
fn text_protocol_calls_are_named_and_paired_across_turns_of_one_conversation() {
    let call = json!({"role":"assistant","content":"{\"tool\":\"project_get\",\"args\":{}}"});
    let fake = Fake::new(vec![
        call.clone(),
        json!({"role":"assistant","content":"first"}),
        call,
        json!({"role":"assistant","content":"second"}),
    ]);
    for _ in 0..2 {
        let outcome = block_on(fake.run(SessionPermission::Write));
        assert!(!outcome.failed, "{outcome:?}");
    }
    let saved = fake.saved();
    assert_eq!(check_pairing(&saved), Ok(()));
    let asked: Vec<&str> = saved
        .iter()
        .filter(|m| m["role"] == "assistant")
        .filter_map(|m| m["message_meta"]["text_call"]["id"].as_str())
        .collect();
    let answered: Vec<&str> = saved
        .iter()
        .filter(|m| m["message_meta"]["kind"] == "application_result")
        .filter_map(|m| m["message_meta"]["text_call"]["id"].as_str())
        .collect();
    assert_eq!(asked.len(), 2);
    assert_ne!(asked[0], asked[1], "each turn names its own calls");
    assert_eq!(asked, answered);
}

#[test]
fn a_reply_after_cancel_is_saved_and_none_of_its_calls_run() {
    let fake = Fake::new(vec![round(&[("a", "tracks_add"), ("b", "tracks_add")])]);
    struct CancelOnSend<'a>(&'a Fake);
    impl Host for CancelOnSend<'_> {
        type PreparedEdit = <Fake as Host>::PreparedEdit;

        async fn send(
            &self,
            wire: &[Value],
            round: usize,
            tools: Vec<crate::ai::ToolSpec>,
            output_limit: Option<u64>,
        ) -> Result<Value, AiError> {
            let reply = self.0.send(wire, round, tools, output_limit).await;
            self.0.cancel.cancel();
            reply
        }
        async fn begin_batch(&self, label: &str) -> Result<(), String> {
            self.0.begin_batch(label).await
        }
        async fn batch_changes(&self) -> Option<oc_dsl::change::ChangeSet> {
            self.0.batch_changes().await
        }
        async fn ask_user(&self, request: UserQuestion) -> Option<Reply> {
            self.0.ask_user(request).await
        }
        async fn compact(&self, cancel: &Cancel) -> Result<Vec<Value>, CompactionFailure> {
            self.0.compact(cancel).await
        }
        async fn commit_batch(&self) -> host::batch::BatchClose {
            self.0.commit_batch().await
        }
        async fn call(
            &self,
            tool: &str,
            args: &Value,
            cancel: &Cancel,
        ) -> Result<Dispatched, Value> {
            self.0.call(tool, args, cancel).await
        }
        async fn ask(&self, request: ApprovalRequest) -> Option<Decision> {
            self.0.ask(request).await
        }
        fn allowed(&self) -> Vec<String> {
            self.0.allowed()
        }
        async fn record(&self, messages: &[Value]) -> Result<Vec<Value>, String> {
            self.0.record(messages).await
        }
        async fn stored_result(&self, call: &str, sha: &str) -> Option<String> {
            self.0.stored_result(call, sha).await
        }
        async fn started(&self, call: &str) -> Result<(), String> {
            self.0.started(call).await
        }
        async fn close_round(&self) -> Result<Vec<crate::ai::sessions::turns::Closed>, String> {
            self.0.close_round().await
        }
        fn emit(&self, event: TurnEvent) {
            self.0.emit(event)
        }
        async fn refresh(&self) -> Document {
            self.0.refresh().await
        }
        async fn prepare_edit(
            &self,
            path: &str,
            dsl: &str,
            expected: &Document,
        ) -> Result<Self::PreparedEdit, Vec<String>> {
            self.0.prepare_edit(path, dsl, expected).await
        }
        async fn apply_edit(
            &self,
            prepared: Self::PreparedEdit,
            expected: &Document,
        ) -> Result<Edited, String> {
            self.0.apply_edit(prepared, expected).await
        }
        fn subtree(&self, prepared: &Self::PreparedEdit) -> String {
            self.0.subtree(prepared)
        }
        async fn introduced_errors(
            &self,
            before: &oc_dsl::authored::Shared<String>,
            after: &Document,
        ) -> Result<Vec<String>, String> {
            self.0.introduced_errors(before, after).await
        }
        async fn undo(&self, written: ReviewedWrite) -> Result<Document, String> {
            self.0.undo(written).await
        }
    }
    let spec = fake.spec(SessionPermission::Write);
    let outcome = block_on(run_turn(&CancelOnSend(&fake), spec, fake.cancel.clone()));
    let stop = outcome.stop.unwrap();
    assert!(stop.cancelled);
    assert_eq!((stop.done, stop.not_run, stop.edits), (0, 2, 0));
    assert!(fake.world().calls.is_empty());
    assert!(
        fake.results()
            .iter()
            .all(|(_, body)| body["not_run"] == true)
    );
}

#[test]
fn an_unoffered_replacement_is_refused_by_its_toolset() {
    let edit = json!({"role":"assistant","content":null,"tool_calls":[
        {"id":"e","type":"function","function":{"name":"edit_subtree","arguments":"{\"path\":\"project\",\"new_dsl\":\"@x\"}"}}
    ]});
    let fake = Fake::new(vec![edit]);
    let mut spec = fake.spec(SessionPermission::Write);
    spec.toolsets = Some(vec!["project-edit".into()]);
    block_on(run_turn(&fake, spec, fake.cancel.clone()));
    assert_eq!(fake.world().dsl, "@project");
    assert!(
        fake.results()[0].1["error"]
            .as_str()
            .unwrap()
            .contains("edit_subtree")
    );
}

#[tokio::test]
async fn steering_finishes_all_tool_results_without_cancelling_or_splitting_batch() {
    let fake = Fake::new(vec![
        json!({"role":"assistant", "content":null,"tool_calls":[
            {"id":"a","type":"function","function":{"name":"tracks_add","arguments":"{\"name\":\"bass\"}"}},
            {"id":"b","type":"function","function":{"name":"project_set_tempo","arguments":"{\"tempo\":138}"}}
        ]}),
        json!({"role":"assistant","content":"done"}),
    ]);
    fake.world().steer_on_tool = Some("tracks_add".into());
    let outcome = fake.run(SessionPermission::Write).await;
    assert!(!outcome.failed, "{outcome:?}");
    assert!(!fake.cancel.is_cancelled());
    let world = fake.world();
    assert_eq!(world.committed, 1);
    assert_eq!(world.sent.len(), 2);
    let second = &world.sent[1];
    let steer = second
        .iter()
        .position(|row| row["content"] == "soften the highs")
        .unwrap();
    assert_eq!(second[steer - 1]["tool_call_id"], "b");
    assert_eq!(second[steer - 2]["tool_call_id"], "a");
    drop(world);
    check_pairing(&fake.saved()).unwrap();
    assert_eq!(
        fake.saved()
            .iter()
            .filter(|row| row["content"] == "soften the highs")
            .count(),
        1
    );
}

#[tokio::test]
async fn signed_parallel_calls_retain_provider_state_across_steering_and_reopen() {
    let state =
        json!({"chat_scope":"route", "calls":{"a":{"signature":"one"},"b":{"signature":"two"}}});
    let fake = Fake::new(vec![
        json!({"role":"assistant", "content":null, "provider_state":state, "tool_calls":[
            {"id":"a","type":"function","function":{"name":"project_get","arguments":"{}"}},
            {"id":"b","type":"function","function":{"name":"project_get","arguments":"{}"}}
        ]}),
        json!({"role":"assistant","content":"done"}),
    ]);
    fake.world().steer_on_tool = Some("project_get".into());
    assert!(!fake.run(SessionPermission::Write).await.failed);
    let check = |rows: &[Value]| {
        let index = rows
            .iter()
            .position(|row| row["tool_calls"].is_array())
            .unwrap();
        assert_eq!(rows[index]["provider_state"], state);
        assert_eq!(rows[index + 1]["tool_call_id"], "a");
        assert_eq!(rows[index + 2]["tool_call_id"], "b");
        assert_eq!(rows[index + 3]["role"], "user");
    };
    check(&fake.world().sent[1]);
    check(&fake.saved());
}

#[tokio::test]
async fn steering_arriving_during_a_final_reply_continues_the_same_turn() {
    let fake = Fake::new(vec![
        json!({"role":"assistant","content":"first answer"}),
        json!({"role":"assistant","content":"revised answer"}),
    ]);
    fake.world().steer_on_send = Some(1);
    let outcome = fake.run(SessionPermission::Write).await;
    assert!(!outcome.failed, "{outcome:?}");
    assert_eq!(outcome.text, "revised answer");
    assert_eq!(fake.world().sent.len(), 2);
    assert_eq!(
        fake.saved()
            .iter()
            .map(|row| row["role"].as_str().unwrap())
            .collect::<Vec<_>>(),
        ["user", "assistant", "user", "assistant"]
    );
    assert!(fake.steering.enqueue(json!({})).is_err());
}

#[tokio::test]
async fn steering_save_failure_rejects_delivery_and_does_not_send_the_message() {
    let fake = Fake::new(vec![json!({"role":"assistant","content":"first answer"})]);
    fake.world().steer_on_send = Some(1);
    fake.world().record_budget = Some(1);
    let outcome = fake.run(SessionPermission::Write).await;
    assert!(outcome.failed);
    assert_eq!(fake.world().sent.len(), 1);
    assert!(
        !fake
            .saved()
            .iter()
            .any(|row| row["content"] == "make the drop longer")
    );
    assert!(fake.steering.enqueue(json!({})).is_err());
}

#[test]
fn a_turn_tells_a_failed_commit_from_a_committed_batch_its_file_missed() {
    for failure in [CommitFailure::Commit, CommitFailure::Save] {
        let fake = Fake::new(vec![
            round(&[("a", "tracks_add")]),
            json!({"role":"assistant","content":"done"}),
        ]);
        fake.world().commit_failure = Some(failure);
        let outcome = block_on(fake.run(SessionPermission::Write));
        assert!(outcome.failed, "{outcome:?}");
        let stop = outcome.stop.unwrap();
        assert_eq!(stop.commit_failure, Some(failure));
        assert_eq!(stop.edits, 1);
        // Only a commit that failed leaves the edits outside the project.
        assert_eq!(
            stop.committed,
            failure == CommitFailure::Save,
            "{failure:?}"
        );
        let expected = match failure {
            CommitFailure::Save => "committed, but the project file was not written",
            CommitFailure::Commit => "could not be committed",
        };
        assert!(outcome.text.contains(expected), "{}", outcome.text);
    }
}

#[tokio::test]
async fn a_steer_during_the_last_round_s_answer_is_refused_and_the_answer_stands() {
    let mut replies: Vec<Value> = (0..MAX_TOOL_ROUNDS - 1)
        .map(|n| round(&[(&format!("c{n}"), "tracks_list")]))
        .collect();
    replies.push(json!({"role":"assistant","content":"final answer"}));
    let fake = Fake::new(replies);
    fake.world().steer_on_send = Some(MAX_TOOL_ROUNDS);
    let outcome = fake.run(SessionPermission::Write).await;
    assert!(!outcome.failed, "{outcome:?}");
    assert_eq!(outcome.text, "final answer");
    assert!(
        !fake
            .saved()
            .iter()
            .any(|row| row["content"] == "make the drop longer"),
        "a message with no round to answer it is not saved"
    );
}

#[test]
fn a_review_takes_back_only_an_edit_the_call_made_and_only_for_its_own_errors() {
    // The call writes a document that does not validate: it is taken back.
    let fake = Fake::new(vec![round(&[("a", "tracks_add")])]);
    fake.world().invalid_from = Some(1);
    block_on(fake.run(SessionPermission::Autoreview));
    assert_eq!(fake.world().undos, 1);
    assert_eq!(fake.results()[0].1["undone"], true);

    // A call that changed nothing never undoes an earlier edit, even when the
    // project does not validate.
    let fake = Fake::new(vec![round(&[("a", "project_set_tempo")])]);
    {
        let mut world = fake.world();
        world.invalid = true;
        world.noop = true;
    }
    block_on(fake.run(SessionPermission::Autoreview));
    assert_eq!(fake.world().undos, 0);

    // A change someone else made earlier in the turn is not the call's either,
    // though it moved the text away from the turn's last edit.
    let fake = Fake::new(vec![
        round(&[("r", "tracks_list")]),
        round(&[("a", "project_set_tempo")]),
    ]);
    {
        let mut world = fake.world();
        world.invalid_from = Some(1);
        world.noop = true;
        world.edit_elsewhere_on = Some("tracks_list".into());
    }
    block_on(fake.run(SessionPermission::Autoreview));
    assert_eq!(fake.world().undos, 0);
    assert!(
        fake.results()
            .iter()
            .all(|(_, result)| result.get("undone").is_none())
    );

    // Errors the project already had are not the call's.
    let fake = Fake::new(vec![round(&[("a", "tracks_add")])]);
    fake.world().invalid = true;
    block_on(fake.run(SessionPermission::Autoreview));
    assert_eq!(fake.world().undos, 0);
    assert!(fake.results()[0].1.get("undone").is_none());
}

#[test]
fn a_call_quoted_in_a_native_model_s_answer_never_runs() {
    let fake = Fake::new(vec![json!({"role":"assistant",
        "content":"You could run {\"tool\":\"tracks_add\",\"args\":{\"name\":\"x\"}} yourself."})]);
    fake.world().text_protocol = false;
    let outcome = block_on(fake.run(SessionPermission::Write));
    assert!(!outcome.failed, "{outcome:?}");
    assert!(outcome.text.starts_with("You could run"));
    assert!(fake.world().calls.is_empty(), "{:?}", fake.world().calls);
}

#[test]
fn pinned_input_reserves_only_the_remaining_reply_space_after_folding() {
    for window in [32_768, 65_536] {
        for remaining in [0, 768] {
            let fake = Fake::new(vec![]);
            let mut spec = fake.spec(SessionPermission::Write);
            spec.context_length = window;
            spec.max_output = 4096;
            let tools = Projection::new(Some(&[]), false);
            let budget = wire::TokenBudget::new(window, tools.tokens()).unwrap();
            spec.wire[0]["content"] = json!("");
            let padding = window - remaining - budget.measure(&spec.wire);
            spec.wire[0]["content"] = json!("abcd".repeat(padding as usize));
            let result = block_on(run_projected(&fake, spec, fake.cancel.clone(), tools));
            let world = fake.world();
            if remaining == 0 {
                assert_eq!(result.error.unwrap().kind, "context_overflow");
                assert!(world.sent.is_empty());
            } else {
                assert!(!result.failed, "{result:?}");
                assert_eq!(world.output_limits, [Some(remaining)]);
                assert_eq!(budget.measure(&world.sent[0]), window - remaining);
                assert_eq!(world.sent[0].last().unwrap()["content"], "make it");
            }
        }
    }
}

#[test]
fn a_reported_input_past_the_window_stops_the_turn_before_the_next_send() {
    let window = wire::offered_tool_tokens(None, true, false) + 5_000;
    let mut first = round(&[("a", "project_get")]);
    // The estimate of this small wire is far below the window; the provider's
    // own count for it is not.
    first["usage"] = json!({"input": window + 1});
    let fake = Fake::new(vec![first, json!({"role":"assistant","content":"done"})]);
    let mut spec = fake.spec(SessionPermission::Write);
    spec.context_length = window;
    let outcome = block_on(run_turn(&fake, spec, fake.cancel.clone()));
    assert!(outcome.failed);
    assert_eq!(outcome.error.unwrap().kind, "context_overflow");
    assert_eq!(fake.world().sent.len(), 1, "the oversized wire is not sent");
    assert_eq!(check_pairing(&fake.saved()), Ok(()));
}

#[test]
fn an_edit_subtree_row_saves_the_typed_changes_of_its_edit() {
    let new = "@project \"S\"\n  tempo: 132\n";
    let args = json!({"path": "project", "new_dsl": new}).to_string();
    let edit = json!({"role":"assistant","content":null,"tool_calls":[
        {"id":"e","type":"function","function":{"name":"edit_subtree","arguments": args}}
    ]});
    let fake = Fake::new(vec![edit]);
    fake.world().dsl = "@project \"S\"\n  tempo: 100\n".into();
    block_on(fake.run(SessionPermission::Write));
    assert_eq!(fake.world().dsl, new);
    let saved = fake.saved();
    let row = saved
        .iter()
        .find(|message| message["tool_call_id"] == "e")
        .unwrap();
    assert_eq!(
        row["changes"]["changes"],
        json!([{"kind": "tempo", "from": 100.0, "to": 132.0}])
    );
    assert!(!row["content"].as_str().unwrap().contains("changes"));
}

#[test]
fn a_mutating_tool_row_saves_typed_changes_and_a_read_only_row_does_not() {
    let fake = Fake::new(vec![round(&[
        ("a", "project_set_tempo"),
        ("b", "tracks_list"),
    ])]);
    fake.world().typed_changes_on = Some("project_set_tempo".into());
    block_on(fake.run(SessionPermission::Write));
    let saved = fake.saved();
    let changed = saved
        .iter()
        .find(|message| message["tool_call_id"] == "a")
        .unwrap();
    assert_eq!(
        changed["changes"]["changes"],
        json!([{"kind": "tempo", "from": 120.0, "to": 132.0}])
    );
    assert!(!changed["content"].as_str().unwrap().contains("changes"));
    let read = saved
        .iter()
        .find(|message| message["tool_call_id"] == "b")
        .unwrap();
    assert!(read.get("changes").is_none(), "{read}");
}

#[test]
fn a_mid_turn_compaction_keeps_the_open_round_and_pairing() {
    let fake = Fake::new(vec![
        round(&[("a", "project_get")]),
        json!({"role":"assistant","content":"done"}),
    ]);
    let mut older = Vec::new();
    for step in 0..24 {
        let id = format!("old{step}");
        older.push(round(&[(&id, "project_get")]));
        older.push(json!({
            "role":"tool",
            "tool_call_id": id,
            "content": json!({"ok": true, "data": "x".repeat(600)}).to_string(),
        }));
    }
    fake.store.append_turn(&fake.session, &older, None).unwrap();
    let mut wire = vec![json!({"role":"system","content":"sys"})];
    wire.extend(fake.saved());
    let person =
        json!({"role":"user","content":"make it","message_meta":{"version":1,"kind":"user"}});
    wire.push(person.clone());
    fake.store
        .append_turn(&fake.session, std::slice::from_ref(&person), None)
        .unwrap();
    let spec = TurnSpec {
        wire,
        permission: SessionPermission::Write,
        label: "AI edit".into(),
        audio: None,
        scope: fake.session.clone(),
        // An empty set keeps the fixed tool-list cost small, so the
        // conversation itself drives the trigger.
        toolsets: Some(Vec::new()),
        text_protocol: true,
        context_length: 4_000,
        max_output: 0,
    };
    let outcome = block_on(run_turn(&fake, spec, fake.cancel.clone()));
    assert!(!outcome.failed, "{outcome:?}");
    let sent = fake.world().sent.clone();
    let compacted = sent
        .iter()
        .find(|wire| wire.len() > 1 && wire[1]["context"] == "summary")
        .expect("a later round was sent after a compaction");
    assert_eq!(
        compacted[1]["message_meta"]["kind"], "summary",
        "the first saved row is the compaction summary"
    );
    assert!(
        compacted[1]["message_meta"]
            .get("discarded_auditions")
            .is_some(),
        "the store's summary metadata is kept"
    );
    // The open round is recorded after the compaction and survives verbatim.
    let second = &sent[1];
    assert!(
        second.iter().any(|row| row["tool_call_id"] == "a"),
        "the open round's result stays in the next request: {second:?}"
    );
    let saved = fake.saved();
    assert_eq!(check_pairing(&saved), Ok(()));
    assert!(saved.iter().any(|row| row["tool_call_id"] == "a"));
}

#[test]
fn cancellation_during_compaction_stops_before_another_provider_round() {
    let fake = Fake::new(vec![
        json!({"role":"assistant","content":"must not be sent"}),
    ]);
    fake.world().hold_compaction = true;
    let mut spec = fake.spec(SessionPermission::Write);
    spec.toolsets = Some(Vec::new());
    spec.context_length = 4_000;
    let padding = json!({"role":"assistant","content":"old ".repeat(5_000)});
    fake.store
        .append_turn(&fake.session, std::slice::from_ref(&padding), None)
        .unwrap();
    spec.wire.push(padding);
    let before = fake.saved();
    let outcome = block_on(async {
        let stop = async {
            fake.compaction_started.notified().await;
            fake.cancel.cancel();
        };
        let (outcome, ()) = tokio::time::timeout(std::time::Duration::from_secs(1), async {
            tokio::join!(run_turn(&fake, spec, fake.cancel.clone()), stop)
        })
        .await
        .expect("Stop must not wait for a summary response");
        outcome
    });
    assert!(outcome.stop.is_some_and(|stop| stop.cancelled));
    assert!(fake.world().sent.is_empty());
    assert_eq!(fake.saved(), before);
}

#[test]
fn an_edit_result_carries_new_authoring_warnings_once() {
    let new = "@project \"S\"\n  tempo: 132\n";
    let args = json!({"path": "project", "new_dsl": new}).to_string();
    let edit = json!({"role":"assistant","content":null,"tool_calls":[
        {"id":"e","type":"function","function":{"name":"edit_subtree","arguments": args}}
    ]});
    let fake = Fake::new(vec![edit]);
    fake.world().dsl = "@project \"S\"\n  tempo: 100\n".into();
    fake.world().warning_once = Some("use an a/bq term".into());
    block_on(fake.run(SessionPermission::Write));
    assert_eq!(fake.results()[0].1["warnings"], json!(["use an a/bq term"]));
}

#[test]
fn listening_profile_limits_only_the_delivered_copy() {
    let profile = Some(AudioShape {
        channels: 1,
        sample_rate: 16_000,
    });
    let request = json!({"channel":"stereo","clip_sample_rate":48000,"listen":true});
    let args = request.as_object().unwrap();
    for name in ["audition_range", "audition_clip_source", "audio_compare"] {
        let (wire, reply) = shape_audio(name, args, profile);
        assert!(reply.is_none());
        assert_eq!(wire["channel"], "mono");
        assert_eq!(wire["clip_sample_rate"], 16000);
    }
    let (analysis, _) = shape_audio("audio_analyze", args, profile);
    assert_eq!(&analysis, args);
    let (fresh, _) = shape_audio(
        "audition_range",
        args,
        Some(AudioShape {
            channels: 2,
            sample_rate: 48000,
        }),
    );
    assert_eq!(&fresh, args);
}

#[test]
fn an_oversized_comparison_preserves_the_earlier_audio_and_refuses_both_sides() {
    let fake = Fake::new(vec![]);
    fake.world().text_protocol = false;
    let mut first = true;
    fake.world().scripted_reply = Some(Box::new(move |host, wire| {
        if first {
            first = false;
            let args = json!({"blind":{"op":"prepare","reference":"left.wav","candidate":"right.wav",
                "duration":8.0,"channel":"stereo","clip_sample_rate":48000}});
            return json!({"role":"assistant","content":null,"tool_calls":[
                {"id":"pair","type":"function","function":{"name":"audio_compare","arguments":args.to_string()}}
            ]});
        }
        let results = host.results();
        let refusal = &results.last().unwrap().1;
        assert_eq!(refusal["code"], "listening.request_budget", "{refusal}");
        assert_eq!(refusal["used_bytes"], 18_432_540);
        assert_eq!(refusal["requested_bytes"], 4_096_120);
        let shorter = refusal["max_seconds_per_excerpt"].as_f64().unwrap();
        assert!(shorter > 0.0 && shorter < 8.0);
        assert_eq!(wire.iter().filter(|row| row["media"].is_array()).count(), 9);
        assert!(wire.iter().all(|row| row.get("input_audio").is_none()));
        json!({"role":"assistant","content":"Choose a shorter pair."})
    }));
    let mut spec = fake.spec(SessionPermission::RequireApproval);
    spec.audio = Some(AudioShape {
        channels: 2,
        sample_rate: 48000,
    });
    spec.wire.splice(
        1..1,
        (0..9).map(|i| {
            json!({
                "role":"user","content":format!("Take {i}"),
                "media":[{"kind":"audio","name":"take.wav","path":"take.wav","mime":"audio/wav",
                "bytes":1_536_044,"duration_secs":8.0,"sha256":format!("{i:064x}")}]
            })
        }),
    );
    let outcome = block_on(run_turn(&fake, spec, fake.cancel.clone()));
    assert_eq!(outcome.text, "Choose a shorter pair.");
}

#[test]
fn panel_blind_comparison_delivers_two_live_anonymous_clips_before_reveal() {
    let fake = Fake::new(vec![]);
    let workspace = fake._root.path().canonicalize().unwrap();
    let retain = |name: &str, hz: f32| {
        let samples: Vec<_> = (0..48_000)
            .map(|frame| 0.25 * (std::f32::consts::TAU * hz * frame as f32 / 48_000.0).sin())
            .collect();
        std::fs::write(
            fake._root.path().join(name),
            oc_engine::wav::mono_wav_bytes(&samples, 48_000).unwrap(),
        )
        .unwrap();
        fake.store
            .attach_reference_audio(&fake.session, &workspace, name)
            .unwrap()["source_render"]
            .clone()
    };
    let reference = retain("left-source.wav", 330.0);
    let candidate = retain("right-source.wav", 660.0);
    let mut round = 0;
    fake.world().text_protocol = false;
    fake.world().scripted_reply = Some(Box::new(move |host, wire| {
        let call = |id: &str, args: &Value| {
            json!({"role":"assistant", "content":null, "tool_calls":[
                {"id":id,"type":"function","function":{"name":"audio_compare","arguments":args.to_string()}}
            ]})
        };
        round += 1;
        match round {
            1 => call(
                "prepare-blind",
                &json!({"blind": {"op":"prepare","reference":reference,
                "candidate":candidate,"duration":0.75,"channel":"stereo","clip_sample_rate":48000}}),
            ),
            2 => {
                let results = host.results();
                let prepared = &results.last().unwrap().1["blind"];
                assert_eq!(prepared["status"], "awaiting_judgment", "{results:?}");
                assert_eq!(prepared["delivered_format"]["sample_rate"], 16_000);
                assert_eq!(prepared["delivered_format"]["channels"], 1);
                let id = prepared["pair_id"].as_str().unwrap();
                let clips: Vec<_> = wire
                    .iter()
                    .filter(|row| super::wire::live_blind_pair(row) == Some(id))
                    .collect();
                assert_eq!(clips.len(), 2);
                assert!(
                    clips[0]["content"]
                        .as_str()
                        .unwrap()
                        .starts_with("Blind excerpt A")
                );
                assert!(
                    clips[1]["content"]
                        .as_str()
                        .unwrap()
                        .starts_with("Blind excerpt B")
                );
                assert_ne!(
                    clips[0]["input_audio"]["data"],
                    clips[1]["input_audio"]["data"]
                );
                for row in clips {
                    assert!(row.get("source_render").is_none() && row.get("media").is_none());
                    assert!(row["input_audio"].get("source_path").is_none());
                }
                call(
                    "judge-blind",
                    &json!({"blind":{"op":"judge","pair_id":id,"preference":"b"}}),
                )
            }
            _ => {
                assert!(
                    wire.iter()
                        .all(|row| super::wire::live_blind_pair(row).is_none())
                );
                json!({"role":"assistant","content":"B was my preference."})
            }
        }
    }));
    let mut spec = fake.spec(SessionPermission::RequireApproval);
    spec.audio = Some(AudioShape {
        channels: 1,
        sample_rate: 16_000,
    });
    let outcome = block_on(run_turn(&fake, spec, fake.cancel.clone()));
    assert_eq!(outcome.text, "B was my preference.");
    let results = fake.results();
    assert_eq!(results[1].1["blind"]["preference"], "b");
    assert_eq!(results[1].1["blind"]["status"], "revealed");
    assert!(
        fake.saved()
            .iter()
            .all(|row| row.get("input_audio").is_none())
    );
    assert!(!fake.store.root().join("audition-media").exists());
}
