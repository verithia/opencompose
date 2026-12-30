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
