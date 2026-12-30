use super::*;

#[test]
fn recent_keeps_edits_through_read_churn_and_rechecks_access_after_reopen() {
    let root = tempfile::tempdir().unwrap();
    let rig = Rig::new(root.path(), true, None);
    let list = json!({"action":"recent"});
    assert_eq!(rig.send(list.clone())["items"], json!([]));
    let body = json!({"action":"invoke","id":"edit-once","calls":[edit(CLIPS,&CLIPS.replace("C4 q", "F4 q"),rig.revision())]});
    let committed = rig.send(body.clone());
    assert_eq!(committed["ok"], true);
    let refused = rig.call(
        "stale",
        "undo",
        json!({"expected_revision":rig.revision()-1}),
    );
    assert_eq!(refused["code"], "stale");
    for i in 0..10 {
        assert_eq!(
            rig.call(&format!("read-{i}"), "project_get", json!({}))["ok"],
            true
        );
    }
    let before = rig.send(list.clone());
    let items = before["items"].as_array().unwrap();
    assert_eq!(items.len(), 10);
    assert_eq!(items[0]["id"], "read-9");
    assert_eq!(items[7]["id"], "read-2");
    assert_eq!(items[8]["id"], "stale");
    assert_eq!(items[8]["state"], "failed");
    assert_eq!(items[9]["id"], "edit-once");
    assert_eq!(items[9]["state"], "succeeded");
    for item in items {
        assert_eq!(item.as_object().unwrap().len(), 3);
        assert!(item["tools"].is_array());
    }
    assert_eq!(rig.send(body), committed);
    assert_eq!(rig.send(list.clone()), before);
    let session = rig.binding.session.clone();
    drop(rig);
    let mut rig = Rig::new(root.path(), true, Some(session));
    assert_eq!(rig.send(list.clone()), before);
    assert_eq!(rig.send(json!({"action":"progress","id":"stale"})), refused);
    let mut different = rig.binding.clone();
    different.project = different.workspace.join("another.ocp");
    assert_eq!(
        receipt::recent(&rig.host.store, &different, |_| Ok(())).unwrap()["items"],
        json!([])
    );
    rig.host
        .store
        .set_permission(&rig.binding.session, SessionPermission::RequireApproval)
        .unwrap();
    let filtered = rig.send(list.clone());
    assert_eq!(filtered["items"].as_array().unwrap().len(), 8);
    assert!(!filtered.to_string().contains("edit-once"));
    assert!(!filtered.to_string().contains("stale"));
    rig.as_desktop();
    assert_eq!(rig.send(json!({"action":"detach"}))["ok"], true);
    assert_eq!(rig.send(list)["code"], "not_attached");
}

#[test]
fn recent_distinguishes_start_from_reservation_without_reexecuting_either() {
    let root = tempfile::tempdir().unwrap();
    let rig = Rig::new(root.path(), true, None);
    let calls: Vec<policy::Call> =
        serde_json::from_value(json!([{"tool":"project_get","args":{}}])).unwrap();
    let reserve = |id| {
        receipt::Receipt::reserve(&rig.host.store, &rig.binding, id, &calls, false, |_| Ok(()))
            .unwrap()
    };
    drop(reserve("pending"));
    reserve("running").start().unwrap();
    let recent = rig.send(json!({"action":"recent"}));
    assert_eq!(
        recent["items"],
        json!([
            {"id":"running","tools":["project_get"],"state":"started"},
            {"id":"pending","tools":["project_get"],"state":"reserved"}
        ])
    );
    assert_eq!(
        rig.send(json!({"action":"progress","id":"running"}))["code"],
        "indeterminate"
    );
    assert!(
        rig.host
            .store
            .view(&rig.binding.session)
            .unwrap()
            .is_empty()
    );
}
