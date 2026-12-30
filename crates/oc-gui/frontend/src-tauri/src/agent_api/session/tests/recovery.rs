use super::*;
use crate::ai::{
    session_state::{PlanItem, PlanStatus, SessionState, state_row},
    sessions::{ProjectFacts, saved_session_state},
};

#[test]
fn attached_reconnect_recovers_an_edit_without_importing_panel_state() {
    const ORIGINAL_GOAL: &str = "Private brief for the first sketch";
    const REVISED_GOAL: &str = "Private revised brief for the second sketch";
    const PLAN_TEXT: &str = "Private plan to compare the two voices";
    let external = |reply: Value| {
        let wire = reply.to_string();
        for text in [ORIGINAL_GOAL, REVISED_GOAL, PLAN_TEXT] {
            assert!(
                !wire.contains(text),
                "panel state in external reply: {reply}"
            );
        }
        reply
    };
    let panel_states = |rig: &Rig| {
        rig.host
            .store
            .view(&rig.binding.session)
            .unwrap()
            .iter()
            .filter_map(saved_session_state)
            .collect::<Vec<_>>()
    };
    let root = tempfile::tempdir().unwrap();
    let mut rig = Rig::new(root.path(), true, None);
    rig.as_desktop();
    let initial = rig.binding.clone();
    let store = &rig.host.store;
    store
        .set_goal(&initial.session, Some(ORIGINAL_GOAL), false)
        .unwrap();
    let plan = SessionState::PlanSet {
        items: vec![PlanItem {
            text: PLAN_TEXT.to_owned(),
            status: PlanStatus::Done,
            evidence: None,
        }],
    };
    store
        .record_reply_owned(
            &initial.session,
            &state_row(&plan),
            &ProjectFacts::default(),
            ("fixture", "fixture"),
            None,
        )
        .unwrap();
    store
        .set_goal(&initial.session, Some(REVISED_GOAL), false)
        .unwrap();
    let active = panel_states(&rig);
    assert_eq!(active.len(), 3);
    assert_eq!(active[1], plan);

    let revision = rig.revision();
    let agent_source = CLIPS.replace("C4 q", "F4 q");
    let request =
        json!({"action":"invoke","id":"edit-once","calls":[edit(CLIPS,&agent_source,revision)]});
    let progress = json!({"action":"progress","id":"edit-once"});
    receipt::FAIL_ACK.set(true);
    let interrupted = external(rig.send(request.clone()));
    assert_eq!(interrupted["outcome"]["applied"]["state"], "done");
    assert_eq!(interrupted["outcome"]["acknowledged"]["state"], "failed");
    assert_eq!(interrupted["outcome"]["retry"], "resume");
    assert_eq!(rig.events.load(Ordering::SeqCst), 1);
    assert_eq!(fs::read_to_string(&initial.project).unwrap(), CLIPS);

    let producer_source = agent_source.replace("[E4 G4]", "[E4 A4]");
    rig.state()
        .lock_inner()
        .commit_clip(
            state::clip_document::Candidate::parse(producer_source.clone()).unwrap(),
            state::UndoEdit::new("Adjust the second voice", state::UndoScope::Project),
            revision + 1,
            None,
        )
        .unwrap();
    let discovered = external(rig.send(json!({"action":"discover"})));
    assert_eq!(discovered["revision"], revision + 2);
    assert_eq!(discovered["session"], initial.session);
    assert_eq!(rig.send(json!({"action":"detach"}))["ok"], true);
    assert_eq!(rig.send(progress.clone())["code"], "not_attached");
    let attached = external(rig.send(json!({"action":"attach","binding":initial})));
    assert_eq!(attached["attached"], true);
    let status = external(rig.send(json!({"action":"status"})));
    assert_eq!(status["revision"], revision + 2);
    assert_eq!(status["dirty"], true);
    let context = external(rig.call("live-source", "project_context", json!({"path":"project"})));
    assert_eq!(context["ok"], true, "{context}");
    let tools = external(rig.send(json!({"action":"tools"})));
    assert!(
        tools["tools"]
            .as_array()
            .unwrap()
            .iter()
            .all(|tool| tool["name"] != "plan_update")
    );
    assert_eq!(
        rig.send(json!({"action":"schema","tool":"plan_update"}))["code"],
        "unavailable"
    );
    let refused_plan = rig.call(
        "external-plan",
        "plan_update",
        json!({"goal":"external goal"}),
    );
    assert_eq!(refused_plan["code"], "unavailable");
    assert_eq!(panel_states(&rig), active);

    let mut changed_arguments = request.clone();
    changed_arguments["calls"][0]["args"]["expected_revision"] = json!(revision + 2);
    store
        .set_permission(&initial.session, SessionPermission::RequireApproval)
        .unwrap();
    let recent = external(rig.send(json!({"action":"recent"})));
    assert!(
        recent["items"]
            .as_array()
            .unwrap()
            .iter()
            .all(|item| item["id"] != "edit-once")
    );
    for denied in [progress.clone(), request.clone(), changed_arguments.clone()] {
        assert_eq!(external(rig.send(denied))["code"], "approval_required");
    }
    store
        .set_permission(&initial.session, SessionPermission::Write)
        .unwrap();
    assert_eq!(rig.send(changed_arguments)["code"], "request_conflict");
    let mut stale = request.clone();
    stale["id"] = json!("stale-edit");
    assert_eq!(rig.send(stale)["code"], "stale");
    assert_eq!(rig.source(), producer_source);
    store.set_goal(&initial.session, None, false).unwrap();
    let cleared = panel_states(&rig);
    assert_eq!(cleared.len(), active.len() + 1);
    assert!(matches!(
        cleared.last(),
        Some(SessionState::GoalCleared { .. })
    ));

    assert!(
        commands::save_document(None, rig.state(), None)
            .unwrap()
            .published
    );
    assert_eq!(
        fs::read_to_string(&initial.project).unwrap(),
        producer_source
    );
    drop(rig);

    let mut reopened = Rig::new(root.path(), true, Some(initial.session.clone()));
    reopened.as_desktop();
    assert_eq!(reopened.send(json!({"action":"detach"}))["ok"], true);
    let discovered = external(reopened.send(json!({"action":"discover"})));
    assert_eq!(discovered["attached"], false);
    assert_eq!(discovered["session"], initial.session);
    assert_ne!(discovered["host"], initial.host);
    assert_eq!(
        reopened.send(json!({"action":"attach","binding":initial}))["code"],
        "wrong_host"
    );
    assert_eq!(
        external(reopened.send(json!({"action":"attach"})))["attached"],
        true
    );
    let mut wrong_session = reopened.binding.clone();
    wrong_session.session = "different-conversation".into();
    assert_eq!(
        reopened.send(json!({"action":"progress","binding":wrong_session,"id":"edit-once"}))["code"],
        "binding"
    );
    let recent = external(reopened.send(json!({"action":"recent"})));
    assert!(
        recent["items"]
            .as_array()
            .unwrap()
            .iter()
            .any(|item| item["id"] == "edit-once" && item["state"] == "committed")
    );
    let pending = external(reopened.send(progress.clone()));
    assert_eq!(pending["host"], initial.host);
    assert_eq!(pending["revision"], revision + 1);
    assert_eq!(pending["outcome"]["acknowledged"]["state"], "pending");
    let reopened_revision = reopened.revision();
    let history_len = reopened.state().lock_inner().undo.total_levels();
    let settled = external(reopened.send(request.clone()));
    assert_eq!(settled["outcome"]["applied"]["state"], "done");
    assert_eq!(settled["outcome"]["archived"]["state"], "done");
    assert_eq!(settled["outcome"]["persisted"]["state"], "skipped");
    assert_eq!(settled["outcome"]["journaled"]["state"], "unconfirmed");
    assert_eq!(settled["outcome"]["retry"], "inspect");
    assert_eq!(reopened.send(progress), settled);
    assert_eq!(reopened.send(request), settled);
    assert_eq!(reopened.source(), producer_source);
    assert_eq!(
        fs::read_to_string(&initial.project).unwrap(),
        producer_source
    );
    assert_eq!(reopened.revision(), reopened_revision);
    assert_eq!(
        reopened.state().lock_inner().undo.total_levels(),
        history_len
    );
    assert_eq!(reopened.events.load(Ordering::SeqCst), 0);
    assert_eq!(panel_states(&reopened), cleared);
    let view = reopened.host.store.view(&initial.session).unwrap();
    assert_eq!(
        view.iter()
            .filter(|row| {
                let call = &row["message_meta"]["notice"]["calls"][0];
                call["tool"] == "project_edit" && call["changed"] == true
            })
            .count(),
        1
    );
}
