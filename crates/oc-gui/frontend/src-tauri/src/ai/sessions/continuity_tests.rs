//! Deterministic continuity through the production store and archive.
use super::*;
use crate::{
    ai::host_notice::HostNotice,
    edit_history::{Author, EditCause, OutsideEntry},
    render_clock,
};
use std::sync::atomic::AtomicBool;

const ORIGINAL: &str = "@project\n  tempo: 120\n";
const HUMAN: &str = "@project\n  tempo: 132\n";
const OTHER: &str = "@project\n  tempo: 96\n";
const CORRECTION: &str = "Leave the chorus alone. Edit the verse instead.";
const REBIND_CORRECTION: &str = "Keep that decision in the old project. Inspect this verse first.";

fn source_sha(dsl: &str) -> String {
    format!("{:x}", Sha256::digest(dsl.as_bytes()))
}

fn call(ids: &[&str]) -> Value {
    json!({
        "role": "assistant", "content": null,
        "tool_calls": ids.iter().map(|id| json!({
            "id":id, "type":"function",
            "function":{"name":"clip_edit","arguments":"{}"}
        })).collect::<Vec<_>>()
    })
}

fn retain(
    store: &Store,
    session: &str,
    workspace: &Path,
    dir: &str,
    project_identity: &str,
    dsl: &str,
) -> Value {
    let folder = workspace.join(dir);
    std::fs::create_dir_all(&folder).unwrap();
    let (mix, digest) = native_audio::tests::capture(&folder, 7, 0);
    let manifest_path = render_clock::manifest_path(&mix);
    let mut manifest = render_clock::read_manifest(&manifest_path, &digest).unwrap();
    manifest.context.project_id = project_identity.to_owned();
    manifest.context.dsl_sha = source_sha(dsl);
    let digest = render_clock::write(&manifest_path, &manifest).unwrap();
    store
        .retain_render_set(session, workspace, &mix, &digest, &AtomicBool::new(false))
        .unwrap()
}

fn assert_quoted(messages: &[Value], text: &str) {
    let summary = messages
        .iter()
        .find(|row| is_compaction_summary(row))
        .unwrap();
    let excerpts = summary["message_meta"]["user_excerpts"].as_array().unwrap();
    let correction = excerpts.iter().find(|row| row["text"] == text).unwrap();
    assert!(crate::project_data::is_sha256(
        correction["source"].as_str().unwrap()
    ));
}

#[test]
fn sixty_turns_keep_checked_evidence_across_compaction_restart_and_rebind() {
    let (mut store, first) = fixture("sixty-turn-continuity");
    let workspace = first.parent().unwrap().canonicalize().unwrap();
    let second = workspace.join("second.ocp");
    std::fs::write(&first, ORIGINAL).unwrap();
    std::fs::write(&second, OTHER).unwrap();
    let session = store
        .create(Some(&workspace), Some(&first), None, None)
        .unwrap();
    let original_id = "a".repeat(64);
    let rebound_id = "b".repeat(64);
    let mut parent = None;
    let mut candidate = None;
    let cancel = AtomicBool::new(false);
    let mut compactions = 0;

    for turn in 1..=60 {
        let mut outside = None;
        if turn == 24 {
            std::fs::write(&first, HUMAN).unwrap();
            let changes = oc_dsl::change::describe_authored(
                &oc_dsl::authored::parse(ORIGINAL).unwrap(),
                &oc_dsl::authored::parse(HUMAN).unwrap(),
            );
            assert!(!changes.is_empty());
            outside = Some(HostNotice::OutsideChanges {
                entries: vec![OutsideEntry {
                    author: Author::Person,
                    cause: EditCause::Edit,
                    changes,
                }],
                more: 0,
                undone: 0,
                own_undone: 0,
                rewritten: false,
                pruned: false,
            });
        }
        if turn == 1 {
            store
                .set_goal(&session.id, Some("Prepare the edit"), false)
                .unwrap();
        }
        if turn == 12 {
            let goal = session_state::state_row(&SessionState::GoalSet {
                author: StateAuthor::Agent,
                text: "Work on the verse".into(),
            });
            store.append_turn(&session.id, &[goal], None).unwrap();
        }
        if turn == 26 {
            store.set_goal(&session.id, None, false).unwrap();
        }
        if turn == 28 {
            store = Store::new(store.root().to_owned());
            assert!(
                session_state::current_state(&store.view(&session.id).unwrap())
                    .0
                    .is_none()
            );
        }
        if turn == 31 {
            store
                .bind(&session.id, Some(&second), BindCause::Chosen)
                .unwrap();
        }
        let project = if turn < 31 { &first } else { &second };
        let dsl = std::fs::read_to_string(project).unwrap();
        let facts = ProjectFacts {
            path: Some(project.display().to_string()),
            dsl_digest: dsl_digest(&dsl),
            track_count: 0,
        };
        let text = match turn {
            8 => CORRECTION.to_owned(),
            31 => REBIND_CORRECTION.to_owned(),
            _ => format!("Continue at milestone {turn}."),
        };
        let request = json!({"role":"user","content":text});
        let prepared = store
            .prepare(
                &session.id,
                &[request],
                Some(project),
                PrepareContext {
                    snapshot: Some(&dsl),
                    history: None,
                    budget: None,
                    facts: &facts,
                    provider: "fixture",
                    model: "fixture",
                    outside,
                    surface: None,
                },
            )
            .unwrap();
        assert_eq!(
            prepared.messages.last().unwrap()["dsl_sha"],
            source_sha(&dsl)
        );
        assert!(turns::check_pairing(&prepared.messages).is_ok());
        if turn == 24 {
            assert!(prepared.messages.iter().any(|row| matches!(
                message_protocol::notice(row), Some(HostNotice::OutsideChanges { entries, .. })
                    if entries.iter().any(|entry| entry.author == Author::Person)
            )));
            assert_eq!(dsl, HUMAN);
        }
        if turn == 28 {
            for (call_id, field) in [
                ("interrupted-27", "outcome_unknown"),
                ("never-started-27", "not_run"),
            ] {
                let results = prepared
                    .messages
                    .iter()
                    .filter(|row| row["tool_call_id"] == call_id)
                    .collect::<Vec<_>>();
                assert_eq!(results.len(), 1);
                let result: Value =
                    serde_json::from_str(results[0]["content"].as_str().unwrap()).unwrap();
                assert_eq!(result[field], true);
                assert!(store.mark_started(&session.id, call_id).is_err());
            }
        }
        if turn == 31 {
            assert!(prepared.messages.iter().any(|row| matches!(
                message_protocol::notice(row), Some(HostNotice::ProjectBound { to, .. })
                    if Path::new(&to) == second.as_path()
            )));
            assert_eq!(dsl, OTHER);
        }
        if turn == 5 {
            parent = Some(retain(
                &store,
                &session.id,
                &workspace,
                "parent-capture",
                &original_id,
                &dsl,
            ));
        }
        if turn == 31 {
            candidate = Some(retain(
                &store,
                &session.id,
                &workspace,
                "rebound-capture",
                &rebound_id,
                &dsl,
            ));
            let references = [parent.as_ref().unwrap(), candidate.as_ref().unwrap()]
                .map(|receipt| receipt["native_reference"].as_str().unwrap().to_owned());
            assert_ne!(references[0], references[1]);
            store.pin_native_audio(&session.id, &references).unwrap();
            for (reference, identity) in references.iter().zip([&original_id, &rebound_id]) {
                let page = store
                    .terminal_native_audio(&session.id, reference, 0, 1, &cancel)
                    .unwrap();
                assert_eq!(page.clock["project_id"], *identity);
                assert_eq!(page.clock["revision"], 7);
                assert_eq!(page.format.sample_rate, 48_000);
            }
        }
        if turn == 27 {
            store
                .append_turn(
                    &session.id,
                    &[call(&["interrupted-27", "never-started-27"])],
                    None,
                )
                .unwrap();
            store.mark_started(&session.id, "interrupted-27").unwrap();
        } else {
            let id = format!("observed-{turn}");
            store.append_turn(&session.id, &[call(&[&id]), json!({
                "role":"tool", "tool_call_id":id,
                "content": json!({"ok":true,"bounded_fixture":"x".repeat(1200)}).to_string()
            })], None).unwrap();
        }
        if matches!(turn, 20 | 40) {
            let outcome = store
                .compact_requested(&session.id, None, &facts, &|| Ok(()))
                .unwrap();
            assert!(outcome.tokens_after < outcome.tokens_before);
            assert_quoted(&outcome.messages, CORRECTION);
            let goal = session_state::current_state(&outcome.messages).0;
            if turn == 20 {
                let goal = goal.unwrap();
                assert_eq!(goal.text, "Work on the verse");
                assert_eq!(goal.author, StateAuthor::Agent);
            } else {
                assert!(goal.is_none());
            }
            assert!(
                outcome
                    .messages
                    .iter()
                    .all(|row| row.get("input_audio").is_none())
            );
            compactions += 1;
        }
    }

    let loaded = Store::new(store.root()).load(&session.id).unwrap();
    assert_eq!(loaded.meta.turns, 60);
    assert_eq!(compactions, 2);
    assert_quoted(&loaded.messages, CORRECTION);
    assert_quoted(&loaded.messages, REBIND_CORRECTION);
    let summary = loaded
        .messages
        .iter()
        .find(|row| is_compaction_summary(row))
        .unwrap();
    let evidence = summary["message_meta"]["evidence"].as_array().unwrap();
    assert!(
        evidence
            .iter()
            .any(|row| row["kind"] == "indeterminate" && row["call"] == "interrupted-27")
    );
    let parent = parent.unwrap();
    let candidate = candidate.unwrap();
    let parent_ref = parent["native_reference"].as_str().unwrap();
    let candidate_ref = candidate["native_reference"].as_str().unwrap();
    for reference in [parent_ref, candidate_ref] {
        assert!(evidence.iter().any(|row| row["reference"] == reference));
    }
    let foreign = store
        .create(Some(&workspace), Some(&second), None, None)
        .unwrap();
    assert!(
        store
            .terminal_native_audio(&foreign.id, parent_ref, 0, 1, &cancel)
            .is_err()
    );
    std::fs::remove_file(parent["source_render"].as_str().unwrap()).unwrap();
    assert!(
        store
            .terminal_native_audio(&session.id, parent_ref, 0, 1, &cancel)
            .is_err()
    );
    let page = store
        .terminal_native_audio(&session.id, candidate_ref, 0, 1, &cancel)
        .unwrap();
    assert_eq!(page.clock["dsl_sha"], source_sha(OTHER));
    assert_eq!(std::fs::read_to_string(first).unwrap(), HUMAN);
    assert_eq!(std::fs::read_to_string(second).unwrap(), OTHER);
    std::fs::remove_dir_all(store.root().parent().unwrap()).unwrap();
}

fn trial_facts(project: &Path) -> ProjectFacts {
    ProjectFacts {
        path: Some(project.display().to_string()),
        dsl_digest: dsl_digest(ORIGINAL),
        track_count: 0,
    }
}

#[test]
fn sibling_trial_replay_keeps_only_observations_visible_at_the_cut() {
    let (store, project) = fixture("sibling-trial-replay");
    let workspace = project.parent().unwrap();
    let root = store
        .create(Some(workspace), Some(&project), None, None)
        .unwrap();
    let user = |content| json!({"role":"user", "content":content});
    let result = |id, payload: Value| json!({"role":"tool", "tool_call_id":id, "content":payload.to_string()});
    for turn in 0..16 {
        store
            .append_turn(
                &root.id,
                &[
                    user(format!("Common brief {turn}")),
                    json!({"role":"assistant", "content":"context ".repeat(512)}),
                ],
                None,
            )
            .unwrap();
    }
    store
        .compact_requested(&root.id, None, &trial_facts(&project), &|| Ok(()))
        .unwrap();
    let checkpoint = store.view(&root.id).unwrap();
    let fork = |parent: &str, through, target: &Path| {
        store
            .create(
                Some(workspace),
                Some(target),
                None,
                Some(Fork { parent, through }),
            )
            .unwrap()
    };

    for (name, expected) in [
        (
            "accepted",
            Some(json!({"ok":true,"path":"trial-only.wav","applied":true})),
        ),
        (
            "refused",
            Some(json!({"ok":false,"code":"permission_denied"})),
        ),
        ("cancelled", Some(json!({"ok":false,"code":"cancelled"}))),
        ("discarded", None),
    ] {
        let target = workspace.join(format!("{name}.ocp"));
        std::fs::write(&target, ORIGINAL).unwrap();
        let child = fork(&root.id, Some(checkpoint.len()), &target);
        let base = store.view(&child.id).unwrap();
        assert_eq!(base, checkpoint);
        let trial_start = base.len();
        let mut render = call(&["trial-result"]);
        render["tool_calls"][0]["function"]["name"] = json!("render_range");
        store
            .append_turn(&child.id, &[user(format!("Try {name}")), render], None)
            .unwrap();
        if let Some(receipt) = &expected {
            store
                .append_turn(&child.id, &[result("trial-result", receipt.clone())], None)
                .unwrap();
        } else {
            let closed = store.close_round(&child.id).unwrap();
            assert_eq!(closed.len(), 1);
            assert!(closed[0]["content"].as_str().unwrap().contains("not_run"));
        }
        let before_action = fork(&child.id, Some(trial_start + 1), &target);
        let earlier = store.view(&before_action.id).unwrap();
        assert_eq!(earlier[..trial_start], base);
        assert_eq!(earlier.len(), trial_start + 1);
        // Neither the action nor its later result may be moved into the summary.
        assert!(
            !earlier
                .iter()
                .any(|row| row.to_string().contains("trial-only.wav"))
        );
        assert_eq!(turns::check_pairing(&earlier), Ok(()));

        let reopened = Store::new(store.root());
        let view = reopened.view(&child.id).unwrap();
        assert_eq!(turns::check_pairing(&view), Ok(()));
        let saved: Value =
            serde_json::from_str(view.last().unwrap()["content"].as_str().unwrap()).unwrap();
        if let Some(receipt) = expected {
            assert_eq!(saved, receipt);
        } else {
            assert_eq!(saved["not_run"], true);
        }
        let point = reopened.recall_point(&child.id, trial_start).unwrap();
        reopened.cut_before_user(&child.id, &point).unwrap();
        assert_eq!(reopened.view(&child.id).unwrap(), checkpoint);
        assert_eq!(store.view(&root.id).unwrap(), checkpoint);
        assert_eq!(std::fs::read_to_string(&target).unwrap(), ORIGINAL);
    }
    std::fs::remove_dir_all(store.root().parent().unwrap()).unwrap();
}

#[test]
fn interrupted_round_survives_compaction_refusal_and_fork_recovery() {
    let (store, project) = fixture("interrupted-fork-recovery");
    let workspace = project.parent().unwrap();
    let parent = store
        .create(Some(workspace), Some(&project), None, None)
        .unwrap();
    let prefix = [
        json!({"role":"user","content":"Try a sibling."}),
        json!({"role":"assistant","content":"Earlier context. ".repeat(1024)}),
        json!({"role":"user","content":"Apply a scoped edit."}),
        call(&["recorded", "started", "unstarted"]),
    ];
    store.append_turn(&parent.id, &prefix, None).unwrap();
    let completed = json!({"role":"tool","tool_call_id":"recorded","content":"{\"ok\":true}"});
    store.append_turn(&parent.id, &[completed], None).unwrap();
    store.mark_started(&parent.id, "started").unwrap();
    let reopened = Store::new(store.root());
    let live = reopened.view(&parent.id).unwrap();
    assert!(
        reopened
            .compact_requested(&parent.id, None, &trial_facts(&project), &|| Ok(()))
            .is_err()
    );
    assert_eq!(reopened.view(&parent.id).unwrap(), live);

    let fork = |through| {
        reopened
            .create(
                Some(workspace),
                Some(&project),
                None,
                Some(Fork {
                    parent: &parent.id,
                    through,
                }),
            )
            .unwrap()
    };
    let child = fork(None);
    let saved = reopened.view(&child.id).unwrap();
    assert_eq!(saved[..live.len()], live);
    for (row, (call, state)) in saved[live.len()..]
        .iter()
        .zip([("started", "outcome_unknown"), ("unstarted", "not_run")])
    {
        assert_eq!(row["tool_call_id"], call);
        let payload: Value = serde_json::from_str(row["content"].as_str().unwrap()).unwrap();
        assert_eq!(payload[state], true);
        assert!(reopened.mark_started(&child.id, call).is_err());
    }
    assert_eq!(saved.len(), live.len() + 2);
    assert_eq!(turns::check_pairing(&saved), Ok(()));
    assert_eq!(reopened.view(&parent.id).unwrap(), live);
    let closed = reopened.close_round(&parent.id).unwrap();
    assert_eq!(closed, saved[live.len()..]);
    let historical = reopened.create(
        Some(workspace),
        Some(&project),
        None,
        Some(Fork {
            parent: &parent.id,
            through: Some(live.len()),
        }),
    );
    assert!(
        historical.is_err(),
        "a historical partial batch lacks a checked outcome"
    );
    std::fs::remove_dir_all(store.root().parent().unwrap()).unwrap();
}

#[test]
fn compacted_goal_changes_stay_on_their_side_of_a_fork_or_rewind() {
    let (store, project) = fixture("goal-history-cut");
    let session = store
        .create(project.parent(), Some(&project), None, None)
        .unwrap();
    let id = &session.id;
    let user = |content| json!({"role":"user", "content":content});
    let reply = |content| json!({"role":"assistant", "content":content});
    store.set_goal(id, Some("Producer goal"), false).unwrap();
    for index in 0..12 {
        store
            .append_turn(
                id,
                &[
                    user(format!("Historical request {index}")),
                    reply("Earlier context. ".repeat(256)),
                ],
                None,
            )
            .unwrap();
    }
    let with_agent_goal = session_state::state_row(&SessionState::GoalSet {
        text: "Agent goal".into(),
        author: StateAuthor::Agent,
    });
    for index in 0..4 {
        let key = format!("goal-check-{index}");
        let mut rows = vec![
            user(format!("Retained ask {index}")),
            call(&[&key]),
            json!({"role":"tool", "tool_call_id":key, "content":"{\"ok\":true}"}),
            reply(format!("Retained answer {index}")),
        ];
        rows[1]["tool_calls"][0]["function"]["arguments"] = json!(format!(r#"{{"name":"{key}"}}"#));
        if index == 1 {
            rows.push(with_agent_goal.clone());
        }
        store.append_turn(id, &rows, None).unwrap();
    }
    store.set_goal(id, None, false).unwrap();
    store
        .append_turn(id, &[user("After the clear".to_owned())], None)
        .unwrap();
    let compacted = store
        .compact_requested(id, None, &trial_facts(&project), &|| Ok(()))
        .unwrap();
    assert!(
        compacted.messages[0]["content"]
            .as_str()
            .unwrap()
            .contains("First request (historical): Historical request 0")
    );
    let reopened = Store::new(store.root());
    let view = reopened.view(id).unwrap();
    for (answer, expected) in [
        (
            "Retained answer 1",
            Some(("Producer goal", StateAuthor::Person)),
        ),
        (
            "Retained answer 3",
            Some(("Agent goal", StateAuthor::Agent)),
        ),
    ] {
        let through = view
            .iter()
            .position(|row| row["content"] == answer)
            .unwrap()
            + 1;
        let fork = reopened
            .create(
                project.parent(),
                Some(&project),
                None,
                Some(Fork {
                    parent: id,
                    through: Some(through),
                }),
            )
            .unwrap();
        let cut = reopened.view(&fork.id).unwrap();
        if answer == "Retained answer 1" {
            assert!(
                view[0]["content"]
                    .as_str()
                    .unwrap()
                    .contains("goal-check-3")
            );
            assert!(
                !serde_json::to_string(&cut)
                    .unwrap()
                    .contains("goal-check-3")
            );
        }
        let goal = session_state::current_state(&cut).0;
        assert_eq!(
            goal.as_ref().map(|goal| (goal.text.as_str(), goal.author)),
            expected
        );
    }
    assert!(session_state::current_state(&view).0.is_none());
    let anchor = view
        .iter()
        .position(|row| row["content"] == "Retained ask 2")
        .unwrap();
    let point = reopened.recall_point(id, anchor).unwrap();
    reopened.cut_before_user(id, &point).unwrap();
    let goal = session_state::current_state(&reopened.view(id).unwrap())
        .0
        .unwrap();
    assert_eq!(goal.text, "Agent goal");
    assert_eq!(goal.author, StateAuthor::Agent);
}

#[test]
fn pending_human_goal_follows_head_and_is_discarded_at_a_historical_cut() {
    let (store, project) = fixture("pending-goal-history");
    let session = store
        .create(project.parent(), Some(&project), None, None)
        .unwrap();
    let id = &session.id;
    store.set_goal(id, Some("Original goal"), false).unwrap();
    store
        .append_turn(
            id,
            &[
                json!({"role":"user","content":"Rewind here"}),
                call(&["before-restart"]),
            ],
            None,
        )
        .unwrap();
    store.set_goal(id, Some("Pending goal"), true).unwrap();
    let reopened = Store::new(store.root());
    let fork = |through| {
        reopened
            .create(
                project.parent(),
                Some(&project),
                None,
                Some(Fork {
                    parent: id,
                    through,
                }),
            )
            .unwrap()
    };
    for (through, expected) in [
        (None, "Pending goal"),
        (Some(2), "Original goal"),
        (Some(3), "Original goal"),
    ] {
        let child = fork(through);
        let view = reopened.view(&child.id).unwrap();
        assert_eq!(
            session_state::current_state(&view).0.unwrap().text,
            expected
        );
        assert_eq!(turns::check_pairing(&view), Ok(()));
    }

    reopened.close_round(id).unwrap();
    reopened.set_goal(id, None, false).unwrap();
    assert_eq!(
        reopened.open_page(id, 10).unwrap().state,
        vec![SessionState::GoalCleared {
            author: StateAuthor::Person
        }]
    );
    reopened
        .set_goal(id, Some("Another pending goal"), true)
        .unwrap();
    let point = reopened.recall_point(id, 1).unwrap();
    reopened.cut_before_user(id, &point).unwrap();
    let restarted = Store::new(store.root());
    assert_eq!(
        restarted.open_page(id, 10).unwrap().state,
        vec![SessionState::GoalSet {
            text: "Original goal".into(),
            author: StateAuthor::Person
        }]
    );
    std::fs::remove_dir_all(store.root().parent().unwrap()).unwrap();
}

#[test]
fn rewind_discards_pending_goal_even_when_metadata_cannot_be_written() {
    for legacy in [false, true] {
        let root = tempfile::tempdir().unwrap();
        let store = Store::new(root.path());
        let session = store.create(None, None, None, None).unwrap();
        let id = &session.id;
        let original = SessionState::GoalSet {
            text: "Original goal".into(),
            author: StateAuthor::Person,
        };
        store.set_goal(id, Some("Original goal"), false).unwrap();
        store
            .append_turn(
                id,
                &[
                    json!({"role":"user","content":"Rewind here"}),
                    call(&["interrupted"]),
                ],
                None,
            )
            .unwrap();
        let clear = SessionState::GoalCleared {
            author: StateAuthor::Person,
        };
        if legacy {
            let (dir, mut meta) = store.find(id).unwrap();
            meta.pending_state = Some(clear.clone());
            write_meta(&dir, &meta).unwrap();
        } else {
            test_support::with_blocked_meta(&store, id, |blocked| {
                blocked
                    .set_goal(id, Some("Edit during the tool round"), true)
                    .unwrap();
            });
            assert_eq!(
                Store::new(store.root()).open_page(id, 1).unwrap().state,
                vec![SessionState::GoalSet {
                    text: "Edit during the tool round".into(),
                    author: StateAuthor::Person,
                }]
            );
            Store::new(store.root()).set_goal(id, None, true).unwrap();
        }
        assert_eq!(store.open_page(id, 1).unwrap().state, vec![clear]);
        let point = store.recall_point(id, 1).unwrap();
        test_support::with_blocked_meta(&store, id, |blocked| {
            assert_eq!(blocked.cut_before_user(id, &point), Ok(1));
            assert_eq!(
                blocked.open_page(id, 1).unwrap().state,
                vec![original.clone()]
            );
        });

        let reopened = Store::new(store.root());
        assert!(matches!(
            reopened.cut_before_user(id, &point),
            Err(turns::CutFailure::ConversationChanged)
        ));
        assert!(reopened.load(id).unwrap().meta.pending_state.is_none());
        let fork = reopened
            .create(
                None,
                None,
                None,
                Some(Fork {
                    parent: id,
                    through: None,
                }),
            )
            .unwrap();
        assert_eq!(
            reopened.open_page(&fork.id, 1).unwrap().state,
            vec![original.clone()]
        );
        let prepared = reopened
            .prepare(
                id,
                &[json!({"role":"user","content":"Resume after the rewind"})],
                None,
                goal_prepare_context(),
            )
            .unwrap();
        assert_eq!(
            session_state::latest_states(&prepared.messages),
            vec![original]
        );
        assert_eq!(prepared.messages.len(), 2);
    }
}

fn goal_prepare_context() -> PrepareContext<'static> {
    static FACTS: ProjectFacts = ProjectFacts {
        path: None,
        dsl_digest: String::new(),
        track_count: 0,
    };
    PrepareContext {
        snapshot: None,
        history: None,
        budget: None,
        facts: &FACTS,
        provider: "fixture",
        model: "fixture",
        outside: None,
        surface: None,
    }
}

#[test]
fn admission_materializes_only_the_latest_queued_goal_once_across_a_metadata_failure() {
    let root = tempfile::tempdir().unwrap();
    let store = Store::new(root.path());
    let session = store.create(None, None, None, None).unwrap();
    let id = &session.id;
    store.set_goal(id, Some("Original goal"), false).unwrap();
    store
        .append_turn(
            id,
            &[
                json!({"role":"user","content":"Try a change"}),
                call(&["unfinished"]),
            ],
            None,
        )
        .unwrap();
    store.set_goal(id, Some("Superseded goal"), true).unwrap();
    let reopened = Store::new(store.root());
    reopened.set_goal(id, None, false).unwrap();
    let request = [json!({"role":"user","content":"Next ask"})];
    let before = reopened.view(id).unwrap();
    let refused =
        reopened.prepare_admitted(id, &request, None, goal_prepare_context(), None, |_| {
            Err("too large".to_owned())
        });
    assert_eq!(
        refused.unwrap_err(),
        PrepareFailure::Admitted("too large".to_owned())
    );
    assert_eq!(reopened.view(id).unwrap(), before);

    let clear = SessionState::GoalCleared {
        author: StateAuthor::Person,
    };
    assert_eq!(
        reopened.open_page(id, 1).unwrap().state,
        vec![clear.clone()]
    );
    test_support::with_blocked_meta(&reopened, id, |blocked| {
        assert!(
            blocked
                .prepare(id, &request, None, goal_prepare_context())
                .is_err()
        );
    });
    let restarted = Store::new(store.root());
    let saved = restarted.load(id).unwrap();
    assert!(saved.meta.pending_state.is_none());
    let tail = &saved.messages[before.len()..];
    assert_eq!(tail.len(), 3);
    assert_eq!(tail[0]["tool_call_id"], "unfinished");
    assert_eq!(message_protocol::state(&tail[1]), Some(clear.clone()));
    assert_eq!(tail[2]["content"], "Next ask");
    assert_eq!(turns::check_pairing(&saved.messages), Ok(()));
    let retry = restarted
        .prepare(id, &request, None, goal_prepare_context())
        .unwrap();
    assert_eq!(retry.appended, 0);
    assert_eq!(retry.messages, saved.messages);
    assert_eq!(session_state::latest_states(&retry.messages), vec![clear]);
}
