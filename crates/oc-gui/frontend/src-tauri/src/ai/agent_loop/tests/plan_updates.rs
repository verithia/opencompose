use super::*;
use crate::ai::session_state::{PlanItem, PlanStatus, StateAuthor, current_state};
use crate::ai::sessions::{
    MESSAGES_FILE, META_FILE, PrepareContext, PrepareFailure, ProjectFacts, turns,
};
use crate::ai::{Block, Role, turns_from_wire};

fn set_args() -> Value {
    json!({
        "goal": "Finish the bridge",
        "items": [{"text": "Mix the bridge", "status": "in_progress"}],
    })
}

fn set_args_at(reply: &mut Value, index: usize, args: Value) {
    reply["tool_calls"][index]["function"]["arguments"] = json!(args.to_string());
}

fn plan_reply(native: bool) -> Value {
    if native {
        let mut reply = round(&[
            ("plan", PLAN_UPDATE),
            ("read", "project_get"),
            ("later", "tracks_list"),
        ]);
        set_args_at(&mut reply, 0, set_args());
        reply
    } else {
        json!({
            "role": "assistant",
            "content": json!({"tool": PLAN_UPDATE, "args": set_args()}).to_string(),
        })
    }
}

fn payload(message: &Value) -> Value {
    let text = message["content"].as_str().unwrap();
    serde_json::from_str(text.strip_prefix(APPLICATION_RESULT_PREFIX).unwrap_or(text)).unwrap()
}

fn assert_applied(view: &[Value]) {
    let (goal, plan) = current_state(view);
    let goal = goal.unwrap();
    assert_eq!(goal.text, "Finish the bridge");
    assert_eq!(goal.author, StateAuthor::Agent);
    assert_eq!(
        plan.unwrap(),
        [PlanItem {
            text: "Mix the bridge".into(),
            status: PlanStatus::InProgress,
            evidence: None,
        }]
    );
}

fn prepare_context(facts: &ProjectFacts) -> PrepareContext<'_> {
    PrepareContext {
        snapshot: None,
        history: None,
        budget: None,
        facts,
        provider: "scripted",
        model: "fixture",
        outside: None,
        surface: None,
    }
}

fn citation_args(reference: Value) -> Value {
    json!({
        "goal": "Finish the bridge",
        "items": [{"text": "Compare the bridge", "status": "done", "evidence": {
            "references": [reference],
            "judgment": "The attack sounds less clear.",
            "rejection_reason": "The alternate balance obscures the beat."
        }}]
    })
}

fn citation_round(id: &str, reference: Value) -> Value {
    let mut reply = round(&[(id, PLAN_UPDATE)]);
    set_args_at(&mut reply, 0, citation_args(reference));
    reply
}

fn derived_plan(wire: &[Value]) -> &str {
    wire.iter()
        .find(|row| row["context"] == crate::ai::session_state::CONTEXT_STATE)
        .and_then(|row| row["content"].as_str())
        .unwrap_or_default()
}

#[test]
fn plan_evidence_requires_a_prior_request_and_refuses_forged_citations_atomically() {
    let link = json!({"kind": "tool_result", "call": "observation"});
    let mut siblings = round(&[
        ("observation", "project_get"),
        ("sibling-plan", PLAN_UPDATE),
    ]);
    set_args_at(&mut siblings, 1, citation_args(link.clone()));
    let fake = Fake::new(vec![
        siblings,
        citation_round("forged", json!({"kind": "tool_result", "call": "missing"})),
        citation_round("verified", link.clone()),
    ]);
    let outcome = block_on(fake.run(SessionPermission::Write));
    assert!(!outcome.failed, "{outcome:?}");
    let results = fake.results();
    for (_, refusal) in &results[1..3] {
        assert!(refusal["error"].is_string(), "{refusal}");
    }
    assert_eq!(results[3].1, json!({"status":"ok"}));
    let saved = fake.saved();
    assert_eq!(check_pairing(&saved), Ok(()));
    assert_eq!(
        saved
            .iter()
            .filter(|row| turns::is_agent_state(row))
            .count(),
        2
    );
    let world = fake.world();
    assert!(
        world.sent[..3]
            .iter()
            .all(|wire| derived_plan(wire).is_empty())
    );
    let plan = derived_plan(&world.sent[3]);
    assert!(plan.contains("Prior tool result"), "{plan}");
    assert!(plan.contains("Agent judgment"), "{plan}");
    assert!(
        plan.contains("Agent's reason for rejecting the trial"),
        "{plan}"
    );
    let saved_plan = serde_json::to_value(current_state(&saved).1.unwrap()).unwrap();
    let saved_link = &saved_plan[0]["evidence"]["references"][0];
    assert_eq!(saved_link["call"], link["call"]);
    assert!(
        saved_link["result_sha"]
            .as_str()
            .is_some_and(crate::project_data::is_sha256)
    );
}

#[test]
fn temporary_fold_rechecks_plan_evidence_before_sending_the_request() {
    let receipt = json!({
        "role": "tool",
        "tool_call_id": "reused",
        "content": json!({"journal_entry": 4, "committed": true}).to_string()
    });
    let citation = json!({
        "kind": "tool_result",
        "call": "reused",
        "result_sha": crate::ai::sessions::continuity::receipt_digest(&receipt)
    });
    let plan = serde_json::from_value(json!({
        "kind": "plan_set",
        "items": [{
            "text": "Check the bridge edit",
            "status": "done",
            "evidence": {"references": [citation.clone()]}
        }]
    }))
    .unwrap();
    let state = crate::ai::session_state::state_row(&plan);
    for (folded, label, receipts) in [
        (false, "Prior host commit receipt", 2),
        (
            true,
            "Historical reference (unresolved or unauthorized at this cut)",
            1,
        ),
    ] {
        let mut history = vec![
            round(&[("reused", "edit_subtree")]),
            receipt.clone(),
            citation_round("plan", citation.clone()),
            json!({"role": "tool", "tool_call_id": "plan", "content": r#"{"status":"ok"}"#}),
            state.clone(),
        ];
        if folded {
            history.extend(
                (0..wire::WIRE_MESSAGE_BUDGET)
                    .map(|_| json!({"role": "assistant", "content": "Older discussion"})),
            );
        }
        for index in 0..wire::WIRE_KEPT_TOOL_PAIRS - 1 {
            let id = format!("recent-{index}");
            history.push(round(&[(&id, "project_get")]));
            history.push(json!({"role": "tool", "tool_call_id": id, "content": "{}"}));
        }
        // The same provider ID and receipt body later in the conversation
        // cannot stand in for the original response at the plan's cut.
        history.extend([round(&[("reused", "edit_subtree")]), receipt.clone()]);
        let fake = Fake::new(vec![json!({"role":"assistant", "content":"Done."})]);
        let mut spec = fake.spec(SessionPermission::Write);
        spec.wire.splice(1..1, history);
        let outcome = block_on(run_turn(&fake, spec, fake.cancel.clone()));
        assert!(!outcome.failed, "{outcome:?}");
        let world = fake.world();
        let sent = &world.sent[0];
        assert_eq!(
            world
                .events
                .iter()
                .any(|event| matches!(event, TurnEvent::WireFolded { .. })),
            folded
        );
        assert_eq!(
            sent.iter()
                .filter(|row| {
                    turns::answered_call(row).as_deref() == Some("reused")
                        && row["content"] == receipt["content"]
                })
                .count(),
            receipts
        );
        assert_eq!(check_pairing(sent), Ok(()));
        assert_eq!(
            wire::turn_ask(sent).map(|index| &sent[index]["content"]),
            Some(&json!("make it"))
        );
        let derived = derived_plan(sent);
        assert!(derived.contains(label), "{derived}");
        assert_eq!(derived.contains("Prior host commit receipt"), !folded);
    }
}

#[test]
fn repeated_temporary_folds_keep_the_ask_after_a_steer_and_plan_update() {
    let plan = |id, goal| {
        let mut reply = round(&[(id, PLAN_UPDATE)]);
        set_args_at(&mut reply, 0, json!({"goal": goal}));
        reply
    };
    let mut replies = vec![
        plan("plan-before-steer", "Mix the bridge"),
        plan("plan-after-steer", "Extend and mix the drop"),
    ];
    for batch in 0..3 {
        let ids: Vec<_> = (0..crate::ai::MAX_TOOL_CALLS_PER_BATCH)
            .map(|index| format!("read-{batch}-{index}"))
            .collect();
        let tools: Vec<_> = ids.iter().map(|id| (id.as_str(), "project_get")).collect();
        replies.push(round(&tools));
    }
    replies.push(json!({"role": "assistant", "content": "Done."}));
    let fake = Fake::new(replies);
    fake.world().steer_on_send = Some(1);
    let mut spec = fake.spec(SessionPermission::Write);
    spec.wire.splice(
        1..1,
        (0..wire::WIRE_MESSAGE_BUDGET)
            .map(|_| json!({"role": "assistant", "content": "Older discussion"})),
    );
    let outcome = block_on(run_turn(&fake, spec, fake.cancel.clone()));
    assert!(!outcome.failed, "{outcome:?}");
    let world = fake.world();
    assert!(
        world
            .events
            .iter()
            .filter(|event| matches!(event, TurnEvent::WireFolded { .. }))
            .count()
            >= 2
    );
    let sent = world.sent.last().unwrap();
    let ask = sent
        .iter()
        .position(|row| row["content"] == "make it")
        .unwrap();
    let steer = sent
        .iter()
        .position(|row| row["content"] == "make the drop longer")
        .unwrap();
    assert!(ask < steer, "{ask} >= {steer}");
    assert_eq!(check_pairing(sent), Ok(()));
    assert!(derived_plan(sent).contains("Extend and mix the drop"));
}

#[test]
fn plan_evidence_reopens_audio_and_keeps_the_rejection_when_the_artifact_expires() {
    use crate::ai::sessions::native_audio::tests::capture;
    let workspace = tempfile::tempdir().unwrap();
    let workspace = workspace.path().canonicalize().unwrap();
    let (wav, sha) = capture(&workspace, 7, 0);
    let fake = Fake::new(Vec::new());
    fake.store
        .append_turn(
            &fake.session,
            &[json!({"role":"user", "content":"Render the revision"})],
            None,
        )
        .unwrap();
    let retained = fake
        .store
        .retain_render_set(&fake.session, &workspace, &wav, &sha, &fake.cancel.flag())
        .unwrap();
    let reference = retained["native_reference"].as_str().unwrap();
    let cited = json!({"kind":"native_audio", "reference":reference});
    fake.store
        .append_turn(
            &fake.session,
            &[
                json!({"role":"user", "content":"Check the capture receipt"}),
                round(&[("capture", "render_range")]),
                json!({"role":"tool", "tool_call_id":"capture", "content":retained.to_string()}),
                json!({"role":"assistant", "content":"Render ready."}),
            ],
            None,
        )
        .unwrap();
    let history = fake.saved();
    let mut spec = fake.spec(SessionPermission::Write);
    spec.wire.splice(1..1, history);
    fake.world()
        .replies
        .push_back(Ok(citation_round("plan", cited.clone())));
    let outcome = block_on(run_turn(&fake, spec, fake.cancel.clone()));
    assert!(!outcome.failed, "{outcome:?}");
    assert!(
        derived_plan(fake.world().sent.last().unwrap()).contains("Original native audio verified")
    );

    let reopened = Store::new(fake.store.root());
    let saved = reopened.view(&fake.session).unwrap();
    let linked = current_state(&saved).1.unwrap();
    assert_eq!(
        serde_json::to_value(&linked).unwrap()[0]["evidence"]["references"][0],
        cited
    );
    reopened
        .release_native_audio(&fake.session, &[reference.into()])
        .unwrap();
    fake.world()
        .replies
        .push_back(Ok(citation_round("expired-reference", cited.clone())));
    let mut spec = fake.spec(SessionPermission::Write);
    spec.wire.splice(1..1, saved);
    block_on(run_turn(&fake, spec, fake.cancel.clone()));
    assert_eq!(
        fake.results().last().unwrap().1["error"],
        "Plan audio evidence requires an authorized native reference in this conversation."
    );
    let world = fake.world();
    let plan = derived_plan(world.sent.last().unwrap());
    assert!(plan.contains("original artifact unavailable"), "{plan}");
    assert!(plan.contains("obscures the beat"), "{plan}");
    drop(world);

    let cut = reopened.recall_point(&fake.session, 0).unwrap();
    reopened.cut_before_user(&fake.session, &cut).unwrap();
    assert!(
        current_state(&reopened.view(&fake.session).unwrap())
            .1
            .is_none()
    );
    fake.world()
        .replies
        .push_back(Ok(citation_round("after-rewind", cited)));
    block_on(fake.run(SessionPermission::Write));
    assert!(fake.results().last().unwrap().1["error"].is_string());
}

#[test]
fn compacted_native_audio_uses_the_current_grant_and_tool_authority() {
    use crate::ai::sessions::continuity::EvidenceReference;
    use crate::ai::sessions::message_protocol::{self, MessageMeta, SummaryMeta};
    use crate::ai::sessions::native_audio::tests::capture;

    let workspace = tempfile::tempdir().unwrap();
    let workspace = workspace.path().canonicalize().unwrap();
    let (wav, sha) = capture(&workspace, 7, 0);
    let fake = Fake::new(Vec::new());
    let retained = fake
        .store
        .retain_render_set(&fake.session, &workspace, &wav, &sha, &fake.cancel.flag())
        .unwrap();
    let reference = retained["native_reference"].as_str().unwrap();
    let cited = json!({"kind": "native_audio", "reference": reference});
    let summary = message_protocol::typed_row(
        MessageMeta::Summary(SummaryMeta {
            evidence: vec![EvidenceReference::NativeAudio {
                reference: reference.into(),
            }],
            ..Default::default()
        }),
        format!("Historical capture {reference}"),
    );
    for (id, toolsets, expected) in [
        ("removed-origin", Some(vec!["dsl-edit".into()]), false),
        (
            "restored-origin",
            Some(vec!["dsl-edit".into(), "ears".into()]),
            true,
        ),
    ] {
        fake.world()
            .replies
            .push_back(Ok(citation_round(id, cited.clone())));
        let mut spec = fake.spec(SessionPermission::Write);
        spec.toolsets = toolsets;
        spec.wire.insert(1, summary.clone());
        let outcome = block_on(run_turn(&fake, spec, fake.cancel.clone()));
        assert!(!outcome.failed, "{outcome:?}");
        let (_, result) = fake.results().pop().unwrap();
        assert_eq!(result["status"] == "ok", expected, "{result}");
        let world = fake.world();
        let derived = derived_plan(world.sent.last().unwrap());
        assert_eq!(derived.contains("Original native audio verified"), expected);
    }
}

#[test]
fn text_protocol_exposes_the_host_call_id_the_model_can_cite() {
    let fake = Fake::new(vec![
        json!({"role":"assistant", "content":r#"{"tool":"project_get","args":{}}"#}),
    ]);
    fake.world().text_protocol = true;
    fake.world().scripted_reply = Some(Box::new(|_, wire| {
        if !derived_plan(wire).is_empty() {
            return json!({"role":"assistant", "content":"Done."});
        }
        let Some(result) = wire
            .iter()
            .find(|row| row["message_meta"]["kind"] == "application_result")
        else {
            return json!({"role":"assistant", "content":r#"{"tool":"project_get","args":{}}"#});
        };
        let result = payload(result);
        assert!(result["evidence_call"].is_string(), "{result}");
        let args = citation_args(json!({"kind":"tool_result", "call":result["evidence_call"]}));
        json!({"role":"assistant", "content":json!({"tool":PLAN_UPDATE, "args":args}).to_string()})
    }));
    let outcome = block_on(fake.run(SessionPermission::Write));
    assert!(!outcome.failed, "{outcome:?}");
    let result = fake
        .saved()
        .into_iter()
        .rfind(|row| turns::answered_call(row).is_some())
        .unwrap();
    assert_eq!(payload(&result), json!({"status":"ok"}));
    assert!(derived_plan(fake.world().sent.last().unwrap()).contains("Prior tool result"));
}

#[test]
fn native_protocol_exposes_a_bounded_citation_for_an_opaque_provider_id() {
    let id = "opaque-provider-call-".repeat(20);
    let fake = Fake::new(Vec::new());
    fake.world().scripted_reply = Some(Box::new(move |_, wire| {
        if !derived_plan(wire).is_empty() {
            return json!({"role":"assistant", "content":"Done."});
        }
        let Some(result) = wire.iter().find(|row| row["tool_call_id"] == id.as_str()) else {
            return round(&[(&id, "project_get")]);
        };
        let result = payload(result);
        let label = result["evidence_call"].as_str().unwrap();
        assert!(label.starts_with("sha256:") && label.len() == 71);
        citation_round("verified", json!({"kind":"tool_result", "call":label}))
    }));
    let outcome = block_on(fake.run(SessionPermission::Write));
    assert!(!outcome.failed, "{outcome:?}");
    assert_eq!(fake.results().last().unwrap().1, json!({"status":"ok"}));
}

#[test]
fn plan_update_survives_a_stop_before_the_next_call() {
    for native in [true, false] {
        let fake = Fake::new(vec![plan_reply(native)]);
        fake.world().cancel_on = Some(PLAN_UPDATE.into());
        let outcome = block_on(fake.run(SessionPermission::Write));
        let stop = outcome.stop.unwrap();
        assert!(stop.cancelled, "{stop:?}");
        assert_eq!((stop.done, stop.not_run), (1, if native { 2 } else { 0 }));

        let saved = fake.saved();
        assert_eq!(check_pairing(&saved), Ok(()));
        assert!(turns::open_calls(&saved).is_empty());
        assert_applied(&saved);
        let calls = turns::calls_of(&saved[1]);
        let results: Vec<_> = saved
            .iter()
            .filter_map(|row| turns::answered_call(row).map(|id| (id, payload(row))))
            .collect();
        assert_eq!(results.len(), calls.len());
        assert_eq!(results[0], (calls[0].0.clone(), json!({"status": "ok"})));
        assert!(
            results[1..]
                .iter()
                .all(|(_, result)| result["not_run"] == true)
        );
        assert!(fake.world().calls.is_empty(), "no sibling dispatched");

        let projected = turns_from_wire(&json!(saved)).unwrap();
        if native {
            assert_eq!(projected[1].role, Role::Assistant);
            assert!(projected[2..5].iter().all(|turn| turn.role == Role::Tool));
            assert!(projected[5..].iter().all(|turn| turn.role == Role::User));
        } else {
            assert!(matches!(
                projected[2].blocks.as_slice(),
                [Block::Text(text)] if text.starts_with(APPLICATION_RESULT_PREFIX)
            ));
        }
    }
}

#[test]
fn plan_updates_share_a_native_round_without_breaking_results_or_attribution() {
    let mut batch = round(&[
        ("reused", PLAN_UPDATE),
        ("read", "project_get"),
        ("clear", PLAN_UPDATE),
        ("invalid", PLAN_UPDATE),
        ("tail", "tracks_list"),
    ]);
    set_args_at(&mut batch, 0, set_args());
    set_args_at(
        &mut batch,
        2,
        json!({"goal": null, "items": [{"text": "Check the bridge", "status": "pending"}]}),
    );
    set_args_at(
        &mut batch,
        3,
        json!({"goal": "Unapplied", "items": [
            {"text": "One", "status": "in_progress"},
            {"text": "Two", "status": "in_progress"}
        ]}),
    );
    let fake = Fake::new(vec![
        batch,
        round(&[("reused", "project_get")]),
        json!({"role": "assistant", "content": "Done."}),
    ]);
    fake.store
        .append_turn(
            &fake.session,
            &[
                json!({"role": "user", "content": "Older request"}),
                json!({"role": "assistant", "content": "Older answer. ".repeat(400)}),
            ],
            None,
        )
        .unwrap();
    let outcome = block_on(fake.run(SessionPermission::Write));
    assert!(!outcome.failed, "{outcome:?}");
    let saved = fake.saved();
    assert_eq!(check_pairing(&saved), Ok(()));
    assert_eq!(
        saved
            .iter()
            .filter(|row| turns::is_agent_state(row))
            .count(),
        4,
        "only the two valid calls wrote state"
    );
    let (goal, plan) = current_state(&saved);
    assert!(goal.is_none());
    assert_eq!(plan.unwrap()[0].text, "Check the bridge");
    assert!(fake.results()[3].1["error"].is_string());

    let world = fake.world();
    let replay = &world.sent[2];
    let context = replay
        .iter()
        .find(|row| row["context"] == crate::ai::session_state::CONTEXT_STATE)
        .unwrap();
    assert_eq!(context["content"], "Plan:\n1. [pending] Check the bridge");
    let projected = turns_from_wire(&json!(replay)).unwrap();
    let first_round = projected
        .iter()
        .position(|turn| turn.role == Role::Assistant)
        .unwrap();
    let paired: Vec<_> = projected[first_round + 1..]
        .iter()
        .take(5)
        .map(|turn| match turn.blocks.as_slice() {
            [Block::ToolResult { call_id, name, .. }] => (call_id.as_str(), name.as_str()),
            other => panic!("non-result inside the native batch: {other:?}"),
        })
        .collect();
    assert_eq!(
        paired,
        [
            ("reused", PLAN_UPDATE),
            ("read", "project_get"),
            ("clear", PLAN_UPDATE),
            ("invalid", PLAN_UPDATE),
            ("tail", "tracks_list"),
        ]
    );
    assert!(matches!(
        projected.last().unwrap().blocks.as_slice(),
        [Block::ToolResult { call_id, name, .. }] if call_id == "reused" && name == "project_get"
    ));
    drop(world);

    let compacted = fake
        .store
        .compact(&fake.session, None, &ProjectFacts::default())
        .unwrap();
    assert_eq!(check_pairing(&compacted.messages), Ok(()));
    let (goal, plan) = current_state(&compacted.messages);
    assert!(goal.is_none());
    assert_eq!(plan.unwrap()[0].text, "Check the bridge");
}

#[test]
fn only_valid_agent_state_can_follow_a_plan_result_with_open_siblings() {
    let mut saved = vec![
        plan_reply(true),
        result_message(
            &Call::from_wire(&plan_reply(true)["tool_calls"][0]).unwrap(),
            true,
            r#"{"status":"ok"}"#,
        ),
    ];
    let agent = state_row(&SessionState::GoalSet {
        text: "New goal".into(),
        author: StateAuthor::Agent,
    });
    let person = state_row(&SessionState::GoalCleared {
        author: StateAuthor::Person,
    });
    let mut invalid = agent.clone();
    invalid["message_meta"]["state"]["text"] = json!("");
    for row in [person, invalid] {
        saved.push(row);
        assert!(matches!(
            check_pairing(&saved),
            Err(turns::PairingError::OpenRound(_))
        ));
        saved.pop();
    }
    saved.push(agent);
    assert_eq!(check_pairing(&saved), Ok(()));
    saved[0]["tool_calls"][0]["function"]["name"] = json!("project_context");
    assert!(matches!(
        check_pairing(&saved),
        Err(turns::PairingError::OpenRound(_))
    ));
}

#[test]
fn interrupted_plan_write_recovers_the_whole_record_or_none() {
    for native in [true, false] {
        for complete in [true, false] {
            let fake = Fake::new(vec![plan_reply(native)]);
            let prior = state_row(&SessionState::GoalSet {
                text: "Earlier goal".into(),
                author: StateAuthor::Person,
            });
            fake.store
                .append_turn(&fake.session, &[prior], None)
                .unwrap();
            fake.world().hold_plan_record = true;
            block_on(async {
                tokio::select! {
                    () = fake.plan_recorded.notified() => {},
                    outcome = fake.run(SessionPermission::Write) => {
                        panic!("the loop closed instead of being interrupted: {outcome:?}");
                    }
                }
            });

            let path = fake
                .store
                .find(&fake.session)
                .unwrap()
                .0
                .join(MESSAGES_FILE);
            let journal = std::fs::read_to_string(&path).unwrap();
            let line = journal.lines().last().unwrap();
            let record: Value = serde_json::from_str(line).unwrap();
            let rows = record["messages"].as_array().unwrap();
            assert_eq!(rows.len(), 3, "the final journal entry is the whole update");
            assert_eq!(payload(&rows[0]), json!({"status": "ok"}));
            assert!(rows[1..].iter().all(turns::is_agent_state));

            // An interruption after the result bytes can leave the record's
            // JSON incomplete. A complete record can also lack its newline.
            let end_of_record = journal.len() - 1;
            let end = if complete {
                end_of_record
            } else {
                let result = rows[0].to_string();
                end_of_record - line.len() + line.find(&result).unwrap() + result.len()
            };
            std::fs::write(path, &journal.as_bytes()[..end]).unwrap();

            let store = Store::new(fake.store.root().to_owned());
            let facts = ProjectFacts::default();
            let prepared = store
                .prepare(
                    &fake.session,
                    &[json!({"role": "user", "content": "Resume"})],
                    None,
                    prepare_context(&facts),
                )
                .unwrap();
            let view = store.view(&fake.session).unwrap();
            assert_eq!(view, prepared.messages);
            assert_eq!(check_pairing(&view), Ok(()));
            assert!(turns::open_calls(&view).is_empty());
            let calls = turns::calls_of(&view[2]);
            let results: Vec<_> = view
                .iter()
                .filter_map(|row| turns::answered_call(row).map(|id| (id, payload(row))))
                .collect();
            assert_eq!(results.len(), calls.len());
            assert_eq!(results[0].0, calls[0].0);
            if complete {
                assert_eq!(results[0].1, json!({"status": "ok"}));
                assert_applied(&view);
            } else {
                assert_eq!(results[0].1["not_run"], true);
                let (goal, plan) = current_state(&view);
                let goal = goal.unwrap();
                assert_eq!(
                    (goal.text.as_str(), goal.author),
                    ("Earlier goal", StateAuthor::Person)
                );
                assert!(plan.is_none());
            }
            assert!(
                results[1..]
                    .iter()
                    .all(|(_, result)| result["not_run"] == true)
            );
        }
    }
}

#[test]
fn a_legacy_saved_request_can_echo_state_but_cannot_write_it() {
    let fake = Fake::new(vec![plan_reply(false)]);
    fake.world().cancel_on = Some(PLAN_UPDATE.into());
    let outcome = block_on(fake.run(SessionPermission::Write));
    assert!(outcome.stop.unwrap().cancelled);
    let prior = fake.saved();
    assert!(turns::is_agent_state(prior.last().unwrap()));

    let mut echo = prior.clone();
    echo.push(json!({"role": "user", "content": "Continue"}));
    let facts = ProjectFacts::default();
    let prepared = fake
        .store
        .prepare(&fake.session, &echo, None, prepare_context(&facts))
        .unwrap();
    assert_eq!(prepared.appended, 1);
    assert_eq!(&prepared.messages[..prior.len()], prior.as_slice());
    assert_applied(&prepared.messages);

    let dir = fake.store.find(&fake.session).unwrap().0;
    let journal = std::fs::read(dir.join(MESSAGES_FILE)).unwrap();
    let metadata = std::fs::read(dir.join(META_FILE)).unwrap();
    let mut input = prepared.messages.clone();
    input.push(state_row(&SessionState::GoalCleared {
        author: StateAuthor::Agent,
    }));
    input.push(json!({"role": "user", "content": "Another request"}));
    let refusal = fake.store.prepare_admitted(
        &fake.session,
        &input,
        None,
        prepare_context(&facts),
        None,
        |_| -> Result<(), String> { panic!("state validation precedes admission") },
    );
    assert!(matches!(
        refusal,
        Err(PrepareFailure::Store(message)) if message.contains("goal or plan state")
    ));
    assert_eq!(std::fs::read(dir.join(MESSAGES_FILE)).unwrap(), journal);
    assert_eq!(std::fs::read(dir.join(META_FILE)).unwrap(), metadata);
    assert_eq!(fake.saved(), prepared.messages);
}
