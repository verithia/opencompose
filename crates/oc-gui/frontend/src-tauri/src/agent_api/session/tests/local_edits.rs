//! Exercise the production session boundary on a four-bar phrase reused twice.
use super::*;

use crate::commands::clip_local::fixture::{WINDOW, passage, transform};

mod automation_detail;
mod bounce_stages;
mod timing;

// A Save As copy retains the original author. A newly attached agent
// cannot claim those edits, but the person can still traverse the copy.
fn desktop_copy_step(rig: &Rig, op: &str) {
    let rev = rig.revision();
    let source = rig.source();
    let reply = rig.call(
        &format!("foreign-{op}-{rev}"),
        op,
        json!({"expected_revision":rev}),
    );
    assert_eq!(reply["tool_code"], "clip.history", "{reply}");
    assert_eq!(rig.revision(), rev);
    assert_eq!(rig.source(), source);
    let step = tauri::async_runtime::block_on(async {
        match op {
            "undo" => crate::commands::history_undo(rev, rig.app.clone()).await,
            "redo" => crate::commands::history_redo(rev, rig.app.clone()).await,
            _ => unreachable!(),
        }
    })
    .unwrap();
    assert!(matches!(step, crate::commands::HistoryStep::Applied { .. }));
}

fn read(rig: &Rig, id: &str, selector: &str) -> Value {
    let reply = rig.call(
        id,
        "query",
        json!({"op":"events","selector":selector,"limit":2,"resolved":true}),
    );
    assert_eq!(reply["ok"], true, "{reply}");
    reply["result"].clone()
}

#[test]
fn isolate_one_repeat_in_one_undo_and_reopen() {
    let dir = tempfile::tempdir().unwrap();
    let original = passage();
    fs::write(dir.path().join("Two voices Ω.ocp"), &original).unwrap();
    let rig = Rig::new(dir.path(), true, None);
    let rev = rig.revision();
    let page = read(&rig, "page", WINDOW);
    assert_eq!(page["matched"], 128, "{page}");
    assert_eq!(page["next_offset"], 2);
    let mut continuation = json!({"op":"events","selector":WINDOW,"resolved":true,
        "cursor":page["next_cursor"],"offset":page["next_offset"],
        "document_start":page["document_start"],"expected_revision":page["revision"],
        "expected_content_epoch":page["content_epoch"],"limit":1});
    let next = rig.call("more", "query", continuation.clone());
    assert_eq!(next["result"]["items"][0]["index"], 2, "{next}");
    continuation["resolved"] = json!(false);
    let mixed = rig.call("mixed", "query", continuation);
    assert!(mixed.to_string().contains("clip.cursor"), "{mixed}");
    assert!(
        page["items"][0]["dsl"]
            .as_str()
            .unwrap()
            .contains("[C4 E4]")
    );
    let mut args = transform(&page);
    let failure = rig.call("refuse", "edit", args.clone());
    assert!(
        failure.to_string().contains("clip.isolation_required"),
        "{failure}"
    );
    args["make_unique"] = json!(true);
    args["dry_run"] = json!(true);
    let dry = rig.call("dry", "edit", args.clone());
    assert_eq!(dry["changed"], false, "{dry}");
    assert!(
        dry["result"]["transform"]
            .get("readback_selector")
            .is_none()
    );
    assert_eq!(dry["result"]["transform"]["changed_events"], 128, "{dry}");
    assert_eq!(rig.revision(), rev);
    assert_eq!(rig.source(), original);
    args["dry_run"] = json!(false);
    let done = rig.call("commit", "edit", args.clone());
    assert_eq!(done["changed"], true, "{done}");
    assert_eq!(done["result"]["transform"]["changed_events"], 128, "{done}");
    assert_eq!(rig.call("commit", "edit", args), done);
    assert_eq!(rig.revision(), rev + 1);
    let edited = rig.source();
    assert_eq!(edited.matches("v=68").count(), 128);
    assert!(edited.contains("[C4 G4]"));
    assert!(edited.contains("G4 q v=80"));
    assert!(edited.contains("  clip: line [9:1 - 13:1], name: b // unchanged"));
    assert!(edited.contains(original.split("@track").next().unwrap()));
    let id = done["result"]["transform"]["placement"].as_u64().unwrap();
    let selector = done["result"]["transform"]["readback_selector"]
        .as_str()
        .unwrap();
    assert_eq!(
        selector,
        format!(r#"placement({id}).instrument("voice").range(5:1,7:1)"#)
    );
    let after = read(&rig, "after", selector);
    assert_eq!(after["matched"], 128);
    let isolated = done["result"]["transform"]["clip"].as_u64().unwrap();
    let by_id = format!("clip({isolated}).instrument(voice)");
    let isolated_line = read(&rig, "isolated", &by_id)["items"][0]["dsl"].clone();
    assert_eq!(isolated_line, after["items"][0]["dsl"]);
    assert!(
        after["items"][0]["dsl"]
            .as_str()
            .unwrap()
            .contains("[C4 G4]")
    );
    assert_eq!(
        rig.call("undo", "undo", json!({"expected_revision":rev+1}))["ok"],
        true
    );
    assert_eq!(rig.source(), original);
    let absent = rig.call(
        "isolated-removed",
        "query",
        json!({"op":"events","selector":by_id}),
    );
    assert_eq!(absent["ok"], false, "{absent}");
    assert_eq!(
        rig.call("redo", "redo", json!({"expected_revision":rev+2}))["ok"],
        true
    );
    assert_eq!(rig.source(), edited);
    assert_eq!(
        read(&rig, "isolated-restored", &by_id)["items"][0]["dsl"],
        isolated_line
    );
    let session = rig.binding.session.clone();
    assert_eq!(
        rig.send(json!({"action":"shutdown","proof":rig.host.proof}))["shutdown"],
        true
    );
    drop(rig);
    let reopened = Rig::new(dir.path(), true, Some(session));
    assert_eq!(reopened.source(), edited);
}

#[test]
fn attached_selector_refuses_invalid_member_and_stale_pages() {
    let dir = tempfile::tempdir().unwrap();
    fs::write(dir.path().join("Two voices Ω.ocp"), passage()).unwrap();
    let mut rig = Rig::new(dir.path(), true, None);
    rig.as_desktop();
    let page = read(&rig, "page", WINDOW);
    let mut args = transform(&page);
    args["make_unique"] = json!(true);
    args["changes"][0]["member"] = json!(9);
    let invalid = rig.call("invalid", "edit", args);
    assert_eq!(invalid["ok"], false, "{invalid}");
    assert_eq!(rig.source(), passage());
    let mut edit = transform(&page);
    edit["make_unique"] = json!(true);
    let changed = rig.call("accepted", "edit", edit.clone());
    assert_eq!(changed["changed"], true, "{changed}");
    let stale = rig.call("stale", "edit", edit);
    assert_eq!(stale["ok"], false, "{stale}");
    let outdated = rig.call(
        "outdated",
        "query",
        json!({"op":"events","selector":WINDOW,
        "offset":2,"document_start":page["document_start"],"expected_revision":page["revision"],
        "expected_content_epoch":page["content_epoch"]}),
    );
    assert_eq!(outdated["ok"], false, "{outdated}");
}

#[test]
fn point_transform_checks_membership_and_only_changes_existing_keys() {
    let dir = tempfile::tempdir().unwrap();
    let lane = "@clip sweep | automation: master.vol, length: 4q\n  @0q 50% // first\n  @1q 45% // target\n  @2q 60% // boundary\n";
    let source = CLIPS.replace("@track Keys", &format!("{lane}@track Keys"));
    fs::write(dir.path().join("Two voices Ω.ocp"), &source).unwrap();
    let rig = Rig::new(dir.path(), true, None);
    let selector = "clip(sweep).range(1q,2q)";
    let page = read(&rig, "points", selector);
    assert_eq!(page["matched"], 1, "{page}");
    let id = &page["items"][0]["point_id"];
    let mut args = json!({"op":"transform_points","selector":"clip(sweep).range(1/4q,1q)",
        "document_start":page["document_start"],"expected_revision":page["revision"],
        "expected_content_epoch":page["content_epoch"],"changes":[{"op":"set_value","point_id":id,"value":"35%"}]});
    let empty = rig.call("empty", "edit", args.clone());
    assert_eq!(empty["ok"], false, "{empty}");
    args["selector"] = json!("clip(sweep).range(2q,3q)");
    let other = rig.call("other", "edit", args.clone());
    assert_eq!(other["ok"], false, "{other}");
    assert_eq!(rig.source(), source);
    args["selector"] = json!(selector);
    let accepted = rig.call("apply", "edit", args);
    assert_eq!(
        accepted["result"]["transform"]["changed_points"], 1,
        "{accepted}"
    );
    assert_eq!(rig.source(), source.replace("45%", "35%"));
    assert_eq!(
        rig.call("undo", "undo", json!({"expected_revision":rig.revision()}))["ok"],
        true
    );
    assert_eq!(rig.source(), source);
}

#[test]
fn whole_placement_touches_each_authored_event_once() {
    let dir = tempfile::tempdir().unwrap();
    fs::write(
        dir.path().join("Two voices Ω.ocp"),
        CLIPS.replace("C4 q", "C4 q v=80"),
    )
    .unwrap();
    let rig = Rig::new(dir.path(), true, None);
    let intervals = rig.call(
        "intervals",
        "query",
        json!({"op":"placements","selector":"track(Keys)"}),
    );
    let page = &intervals["result"];
    let row = &page["items"][0];
    assert_eq!(row["pass_count"], 2, "{intervals}");
    let selector = format!("placement({})", row["placement_id"]);
    let args = json!({"op":"transform_notes","selector":selector,
        "expected_revision":page["revision"],"document_start":page["document_start"],
        "expected_content_epoch":page["content_epoch"],"changes":[{"op":"scale_velocity","factor":0.5}]});
    let result = rig.call("all", "edit", args);
    assert_eq!(
        result["result"]["transform"]["changed_events"], 2,
        "{result}"
    );
    assert_eq!(rig.source().matches("@clip ").count(), 1);
    assert!(rig.source().contains("v=40"));
}

#[test]
fn ramp_uses_clip_time_and_pitch_changes_compose_once_per_written_member() {
    let dir = tempfile::tempdir().unwrap();
    let source = CLIPS.replace(
        "@0 C4 q",
        "@0 C4 q v=72\n    @1/2q D4 q\n    @0 B3 q\n    @1q cc1 45",
    );
    fs::write(dir.path().join("Two voices Ω.ocp"), &source).unwrap();
    let rig = Rig::new(dir.path(), true, None);
    let selector = "clip(line).instrument(voice)";
    let edit = |id: &str, changes: Value| {
        let page = read(&rig, &format!("read-{id}"), selector);
        rig.call(
            id,
            "edit",
            json!({"op":"transform_notes","selector":selector,
            "document_start":page["document_start"],"expected_revision":page["revision"],
            "expected_content_epoch":page["content_epoch"],"changes":changes}),
        )
    };
    let failed = edit(
        "bounds",
        json!([{"op":"reset_velocity"},{"op":"transpose","semitones":90}]),
    );
    assert_eq!(failed["ok"], false, "{failed}");
    assert_eq!(rig.source(), source);
    let result = edit(
        "bulk",
        json!([
            {"op":"transpose","semitones":2},{"op":"invert_pitch","axis":63},
            {"op":"velocity_ramp","from":90,"to":60}
        ]),
    );
    assert_eq!(
        result["result"]["transform"]["changed_events"], 4,
        "{result}"
    );
    let after = rig.source();
    // 1/2q is one quarter of the span. 82.5 rounds up despite the descending ramp.
    for fragment in [
        "E4 1q v=90",
        "D4 1q v=83",
        "F4 1q v=90",
        "cc1 45",
        "[C4 A3] 2q mf v=60",
    ] {
        assert!(after.contains(fragment), "{after}");
    }
    let reset = edit("reset", json!([{"op":"reset_velocity"}]));
    assert_eq!(reset["result"]["transform"]["changed_events"], 4, "{reset}");
    assert!(!rig.source().contains("v="));
    assert!(rig.source().contains("[C4 A3] 2q mf"));
}

#[test]
fn repeat_with_different_elapsed_onsets_requires_a_pass_for_a_timed_ramp_only() {
    let dir = tempfile::tempdir().unwrap();
    let source = CLIPS
        .replace("tempo: 110", "tempo: 120\n    @2:1 60")
        .replace("@2 [E4 G4] h mf", "@0.75s [E4 G4] q mf\n    @3q A4 q")
        .replace(", x2", ", x2, name: clocked");
    fs::write(dir.path().join("Two voices Ω.ocp"), &source).unwrap();
    let rig = Rig::new(dir.path(), true, None);
    let selector = "placement(clocked)";
    let page = read(&rig, "read", selector);
    let mut args = json!({"op":"transform_notes","selector":selector,"dry_run":true,
        "expected_revision":page["revision"],"document_start":page["document_start"],
        "expected_content_epoch":page["content_epoch"],"changes":[{"op":"velocity_ramp","from":60,"to":96}]});
    let failed = rig.call("both", "edit", args.clone());
    assert!(failed.to_string().contains("clip.ambiguous"), "{failed}");
    args["changes"][0]["to"] = json!(60);
    let flat = rig.call("flat", "edit", args.clone());
    assert_eq!(flat["result"]["transform"]["matched_events"], 3, "{flat}");
    args["selector"] = json!("placement(clocked).pass(2)");
    args["changes"][0]["to"] = json!(96);
    args["make_unique"] = json!(true);
    let single = rig.call("one", "edit", args);
    assert_eq!(single["ok"], true, "{single}");
    assert_eq!(rig.source(), source);
}

#[test]
fn guarded_transform_rechecks_off_page_events_and_preserves_disjoint_edits() {
    let dir = tempfile::tempdir().unwrap();
    fs::write(dir.path().join("Two voices Ω.ocp"), passage()).unwrap();
    let rig = Rig::new(dir.path(), true, None);
    let edit = |page: &Value, selector: &str| {
        json!({
            "op":"transform_notes", "selector":selector,
            "document_start":page["document_start"],"event_base":page["event_base"],
            "expected_revision":page["revision"],"expected_content_epoch":page["content_epoch"],
            "changes":[{"op":"scale_velocity","factor":0.85}]
        })
    };
    let first = "clip(line).instrument(voice).range(0q,8q)";
    let last = "clip(line).instrument(voice).range(8q,9q)";
    let page = read(&rig, "first", first);
    let outside = read(&rig, "outside", last);
    let old = edit(&page, first);
    assert!(old["event_base"].is_string(), "{page}");
    let other = rig.call("later", "edit", edit(&outside, last));
    assert_eq!(other["changed"], true, "{other}");
    let merged = rig.call("merge", "edit", old);
    assert_eq!(merged["changed"], true, "{merged}");
    assert_eq!(rig.source().matches("v=68").count(), 129);
    let page = read(&rig, "updated", first);
    let interior = "clip(line).instrument(voice).range(7q,8q)";
    let inner = read(&rig, "inside", interior);
    let changed = rig.call("intervene", "edit", edit(&inner, interior));
    assert_eq!(changed["changed"], true, "{changed}");
    let current = rig.source();
    let refused = rig.call("conflict", "edit", edit(&page, first));
    assert!(refused.to_string().contains("clip.stale"), "{refused}");
    assert_eq!(rig.source(), current);
}

#[test]
fn musical_windows_bind_an_exact_pass_or_bus_and_reject_mixed_scopes() {
    use crate::{
        agent_api::window,
        commands::{RangeFilter, RangeRequest},
    };
    let dir = tempfile::tempdir().unwrap();
    fs::write(
        dir.path().join("Two voices Ω.ocp"),
        passage() + "@bus room\n",
    )
    .unwrap();
    let rig = Rig::new(dir.path(), true, None);
    let resolve = |input: &str| {
        let (mut range, mut filter, mut bus) =
            (RangeRequest::default(), RangeFilter::default(), None);
        window::resolve(rig.state(), Some(input), &mut range, &mut filter, &mut bus)?;
        Ok::<_, String>((range, filter, bus))
    };
    let (range, filter, bus) = resolve(WINDOW).unwrap();
    assert_eq!((range.start_s, range.end_s), (Some(8.0), Some(12.0)));
    assert!(filter.instrument_id.is_some() && filter.placement_id.is_some());
    assert!(filter.resolved_on.is_some() && bus.is_none());
    assert_eq!(filter.signal_selector.as_deref(), Some(WINDOW));
    let (mut range, mut filter, mut bus) = resolve("bus(room).range(8s,10s)").unwrap();
    assert_eq!((range.start_s, range.end_s), (Some(8.0), Some(10.0)));
    assert_eq!(bus.as_deref(), Some("room"));
    assert!(!filter.is_targeted() && range.tracks.is_none());
    assert!(window::resolve(rig.state(), Some(WINDOW), &mut range, &mut filter, &mut bus).is_err());
    assert!(resolve("clip(line).range(0q,1q)").is_err());
    assert!(resolve("placement(a).pass(1).range(5:1,7:1)").is_err());
    assert!(resolve("bus(none).range(1:1,2:1)").is_err());
    use oc_dsl::authored::lowering::contributions::TapPoint;
    let point = "placement(a).pass(2).instrument(voice).out(out2).tap(fx3).range(5:1,7:1)";
    let (_, filter, _) = resolve(point).unwrap();
    let tap = filter.tap.unwrap();
    assert_eq!(tap.port, Some(oc_dsl::address::OutputSelector::Output(2)));
    assert_eq!(tap.point, TapPoint::AfterInsert(3.try_into().unwrap()));
    assert_eq!(filter.signal_selector.as_deref(), Some(point));
    assert!(crate::state::clip_document::selector::Selector::parse(point).is_err());
    for input in [
        "track(Keys).tap(fx0).range(5:1,7:1)",
        "bus(room).tap(source).tap(post_fx).range(8s,10s)",
        "placement(a).instrument(voice).out(out2)",
        "placement(a).instrument(voice).out(out0).tap(source)",
        "placement(a).instrument(voice).out(2).tap(source)",
        "placement(a).instrument(voice).out(out4294967296).tap(source)",
        "placement(a).tap(post_fx).instrument(voice)",
        "project.tap(fx1).range(0,1)",
    ] {
        assert!(resolve(input).is_err(), "{input}");
    }
    let (row, _, _) = resolve("track(Keys).range(5:1,7:1)").unwrap();
    assert_eq!(row.tracks, Some(vec![0]));
}

#[test]
fn one_line_dsl_replacement_preserves_source_boundaries_and_fresh_ids() {
    let dir = tempfile::tempdir().unwrap();
    fs::write(dir.path().join("Two voices Ω.ocp"), passage()).unwrap();
    let rig = Rig::new(dir.path(), true, None);
    let page = read(&rig, "page", WINDOW);
    let mut args = transform(&page);
    args["make_unique"] = json!(true);
    args["changes"][0] = json!({"op":"replace_event","event_id":page["items"][0]["event_id"],
        "dsl":"@8q [C4 D4] h v=60"});
    for (i, bad) in [
        "@8q D4 q",
        "@0q D4 q\n@1q E4 h",
        "D4 q",
        "@0q D4 q // extra",
    ]
    .into_iter()
    .enumerate()
    {
        args["changes"][0]["dsl"] = json!(bad);
        let reply = rig.call(&format!("bad-{i}"), "edit", args.clone());
        assert_eq!(reply["ok"], false, "{reply}");
        assert_eq!(rig.source(), passage());
    }
    args["changes"][0]["dsl"] = json!("@0q [C4 F4] h v=60");
    let done = rig.call("line", "edit", args);
    assert_eq!(done["changed"], true, "{done}");
    let id = done["result"]["transform"]["placement"].as_u64().unwrap();
    let current = read(&rig, "check", &format!("placement({id}).instrument(voice)"));
    assert_ne!(
        page["items"][0]["event_id"],
        current["items"][0]["event_id"]
    );
    let line = current["items"][0]["dsl"].as_str().unwrap();
    assert!(line.contains("[C4 F4]") && line.contains("v=51"), "{line}");
    assert_eq!(rig.source().matches("// first chord").count(), 2);
    assert_eq!(
        rig.call(
            "undo-line",
            "undo",
            json!({"expected_revision":done["revision"]})
        )["ok"],
        true
    );
    assert_eq!(rig.source(), passage());
}

#[test]
fn moving_a_placement_invalidates_its_pass_even_if_the_notes_are_unchanged() {
    let dir = tempfile::tempdir().unwrap();
    fs::write(dir.path().join("Two voices Ω.ocp"), passage()).unwrap();
    let rig = Rig::new(dir.path(), true, None);
    let page = read(&rig, "before-move", WINDOW);
    let mut pending = transform(&page);
    pending["make_unique"] = json!(true);
    assert!(page["event_base"].is_string());
    pending["event_base"] = page["event_base"].clone();
    let moved = rig.call(
        "move",
        "clip_operation",
        placement_move(&rig, "1:2")["args"].clone(),
    );
    assert_eq!(moved["changed"], true, "{moved}");
    let source = rig.source();
    let refused = rig.call("apply-after-move", "edit", pending);
    assert!(refused.to_string().contains("clip.stale"), "{refused}");
    assert_eq!(rig.source(), source);
    assert_eq!(rig.revision(), moved["revision"]);
}

#[test]
fn declaration_batch_resolves_the_base_once_and_checks_only_the_final_graph() {
    let dir = tempfile::tempdir().unwrap();
    let original = passage();
    fs::write(dir.path().join("Two voices Ω.ocp"), &original).unwrap();
    let rig = Rig::new(dir.path(), true, None);
    let page = read(&rig, "read", WINDOW);
    let rev = rig.revision();
    let mut args = json!({"op":"batch","selector":"project","document_start":page["document_start"],
    "expected_revision":rev,"expected_content_epoch":page["content_epoch"],
    "changes":[
        {"op":"replace","selector":"clip(line).instrument(voice)","dsl":"- voice | preset: newkeys\n    @0q D5 q v=92"},
        {"op":"remove","selector":"preset(keys)"},
        {"op":"insert","dsl":"@preset newkeys | source: builtin, plugin: \"builtin.open_synth\""}
    ]});
    let mut invalid = args.clone();
    invalid["changes"].as_array_mut().unwrap().pop();
    let bad = rig.call("incomplete", "edit", invalid);
    assert_eq!(bad["ok"], false, "{bad}");
    for (index, bad_op) in [
        json!({"op":"remove","selector":"clip(line)"}),
        json!({"op":"remove","selector":"placement(a).pass(1)"}),
        json!({"op":"remove","selector":"track(Keys).range(1:1,2:1)"}),
        json!({"op":"replace","selector":"track(Return)","dsl":"@track Return\n@track Escaped"}),
    ]
    .into_iter()
    .enumerate()
    {
        let mut bad_args = args.clone();
        bad_args["changes"].as_array_mut().unwrap().push(bad_op);
        let result = rig.call(&format!("refuse-{index}"), "edit", bad_args);
        assert_eq!(result["ok"], false, "{result}");
    }
    args["dry_run"] = json!(true);
    let dry = rig.call("dry", "edit", args.clone());
    assert_eq!(dry["result"]["declaration_count"], 3, "{dry}");
    assert_eq!(rig.source(), original);
    assert_eq!(rig.revision(), rev);
    args["dry_run"] = json!(false);
    let edit = rig.call("commit", "edit", args.clone());
    assert_eq!(edit["changed"], true, "{edit}");
    assert_eq!(rig.call("commit", "edit", args), edit);
    assert_eq!(rig.revision(), rev + 1);
    let edited = rig.source();
    assert!(edited.contains("preset: newkeys") && edited.contains("@preset newkeys"));
    assert!(!edited.contains("@preset keys"));
    assert!(edited.contains(original.split_once("@track").unwrap().1));
    assert_eq!(
        rig.call("undo", "undo", json!({"expected_revision":rev+1}))["ok"],
        true
    );
    assert_eq!(rig.source(), original);
    assert_eq!(
        rig.call("redo", "redo", json!({"expected_revision":rev+2}))["ok"],
        true
    );
    assert_eq!(rig.source(), edited);
}

#[test]
fn declaration_batch_reports_materialized_clips_and_replays_the_same_receipt() {
    for extra_insert in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let original = passage();
        fs::write(dir.path().join("Two voices Ω.ocp"), &original).unwrap();
        let rig = Rig::new(dir.path(), true, None);
        let page = read(&rig, "read", WINDOW);
        let rev = rig.revision();
        let mut changes = vec![json!({
            "op":"replace", "selector":"track(Return)",
            "dsl":"@track Return\n  @clip [9:1 - 13:1], name: reprise\n    - voice | preset: keys\n      D5 q"
        })];
        if extra_insert {
            changes.push(json!({
                "op":"insert",
                "dsl":"@track Added\n  @clip added [0 - 1]\n    - voice | preset: keys\n      E5 q"
            }));
        }
        let count = changes.len();
        let mut args = json!({
            "op":"batch","selector":"project","document_start":page["document_start"],
            "expected_revision":rev,"expected_content_epoch":page["content_epoch"],
            "changes":changes,"dry_run":true
        });
        let preview = rig.call("dry", "edit", args.clone());
        assert_eq!(preview["changed"], false, "{preview}");
        assert_eq!(preview["result"]["created_count"], count, "{preview}");
        assert!(preview["result"].get("created").is_none(), "{preview}");
        assert_eq!(rig.revision(), rev);
        assert_eq!(rig.source(), original);

        args["dry_run"] = json!(false);
        let live = rig.call("commit", "edit", args.clone());
        assert_eq!(live["changed"], true, "{live}");
        assert_eq!(live["result"]["created_count"], count, "{live}");
        let created = live["result"]["created"].as_array().unwrap();
        assert_eq!(created.len(), count);
        assert_eq!(created[0]["name"], "Return_clip");
        if extra_insert {
            assert_eq!(created[1]["name"], "added");
        }
        for (index, hit) in created.iter().enumerate() {
            assert_eq!(hit["kind"], "clip");
            assert_eq!(hit["affected_placements"], 1);
            let id = hit["id"].as_u64().unwrap();
            assert_eq!(hit["path"], format!("clip:{id}"));
            let actual = read(&rig, &format!("target-{index}"), &format!("clip({id})"));
            let note = if index == 0 { "D5 q" } else { "E5 q" };
            assert!(actual["items"][0]["dsl"].as_str().unwrap().contains(note));
        }
        assert_eq!(rig.call("commit", "edit", args), live);
        assert_eq!(rig.revision(), rev + 1);
        assert_eq!(
            rig.call("undo", "undo", json!({"expected_revision":rev + 1}))["ok"],
            true
        );
        assert_eq!(rig.source(), original);
    }
}

#[test]
fn declaration_batch_rejects_overlapping_owners_before_lowering() {
    let dir = tempfile::tempdir().unwrap();
    let original = passage();
    fs::write(dir.path().join("Two voices Ω.ocp"), &original).unwrap();
    let rig = Rig::new(dir.path(), true, None);
    let page = read(&rig, "read", WINDOW);
    let rev = rig.revision();
    let args = json!({
        "op":"batch","selector":"project","document_start":page["document_start"],
        "expected_revision":rev,"expected_content_epoch":page["content_epoch"],
        "changes":[
            {"op":"replace","selector":"track(Keys)","dsl":"stop before inspecting this text"},
            {"op":"remove","selector":"placement(a)"}
        ]
    });
    let refused = rig.call("overlap", "edit", args);
    assert_eq!(refused["tool_code"], "clip.overlapping_owners", "{refused}");
    assert!(
        refused["message"]
            .as_str()
            .unwrap()
            .contains("changes 1 and 2")
    );
    assert_eq!(rig.source(), original);
    assert_eq!(rig.revision(), rev);
}

#[test]
fn declaration_batch_refuses_an_oversized_created_list_without_publishing() {
    let dir = tempfile::tempdir().unwrap();
    let original = passage();
    fs::write(dir.path().join("Two voices Ω.ocp"), &original).unwrap();
    let rig = Rig::new(dir.path(), true, None);
    let page = read(&rig, "read", WINDOW);
    let rev = rig.revision();
    let mut dsl = String::from("@track Added\n");
    for start in 0..65 {
        use std::fmt::Write;
        writeln!(dsl, "  @clip [{start} - {}] | length: q", start + 1).unwrap();
    }
    let args = json!({
        "op":"batch","selector":"project","document_start":page["document_start"],
        "expected_revision":rev,"expected_content_epoch":page["content_epoch"],
        "changes":[{"op":"insert","dsl":dsl}]
    });
    // Check the exact boundary so a transport-level input rejection cannot
    // accidentally satisfy the generated receipt test.
    let mut boundary = args.clone();
    boundary["dry_run"] = json!(true);
    boundary["changes"][0]["dsl"] = json!(dsl.trim_end().rsplit_once('\n').unwrap().0);
    let preview = rig.call("at-limit", "edit", boundary);
    assert_eq!(preview["result"]["created_count"], 64, "{preview}");
    let refused = rig.call("too-many", "edit", args);
    assert_eq!(refused["code"], "too_large", "{refused}");
    assert_eq!(rig.source(), original);
    assert_eq!(rig.revision(), rev);
}

#[test]
fn extracted_subtrees_keep_inline_comments_through_replace_copy_and_undo() {
    let dir = tempfile::tempdir().unwrap();
    let preset = "@preset p | source: builtin, plugin: \"builtin.open_synth\"";
    let instrument = "- lead | preset: p // Voice\r\n      @0 C4 q // Last note 🎵  ";
    let clip = format!("@clip melody | length: 1q\r\n   {instrument}");
    let track = "@track Keys\r\n   clip: melody [0q - 1q], name: first // First placement";
    let neighboring_track =
        "// Introduces Other\r\n@track Other\r\n   clip: melody [0q - 1q] // Leave this at EOF";
    let original = format!(
        "@ocp \"{}\"\r\n{preset}\r\n{clip}\r\n\r\n// Introduces Keys\r\n{track}\r\n{neighboring_track}",
        oc_dsl::DSL_VERSION
    );
    fs::write(dir.path().join("Two voices Ω.ocp"), &original).unwrap();
    let rig = Rig::new(dir.path(), true, None);

    let targets = rig.call("targets", "project_get", json!({}));
    let path = |kind: &str, name: &str| {
        targets["result"]["targets"]
            .as_array()
            .unwrap()
            .iter()
            .find(|target| target["kind"] == kind && target["name"] == name)
            .unwrap()["path"]
            .clone()
    };
    let extract = |request: &str, kind: &str, name: &str| {
        let reply = rig.call(request, "project_extract", json!({"path":path(kind, name)}));
        assert_eq!(reply["ok"], true, "{reply}");
        reply["result"].clone()
    };
    let read_instrument = extract("instrument", "instrument", "lead");
    assert_eq!(read_instrument["dsl_text"], instrument);
    let changed_instrument = instrument.replace("C4 q", "E4 q");
    let single = rig.call(
        "replace-note",
        "project_edit",
        json!({
            "path":read_instrument["path"], "base":read_instrument["base"],
            "expected_revision":rig.revision(), "dsl":changed_instrument.replace("\r\n", "\n"),
        }),
    );
    assert_eq!(single["changed"], true, "{single}");
    assert_eq!(
        rig.source(),
        original.replace(instrument, &changed_instrument)
    );
    let undo = |id| {
        let result = rig.call(id, "undo", json!({"expected_revision":rig.revision()}));
        assert_eq!(result["ok"], true, "{result}");
        assert_eq!(rig.source(), original);
    };
    undo("undo-replacement");

    let read_clip = extract("clip", "clip", "melody");
    let read_track = extract("track", "track", "Keys");
    let read_placement = extract("placement", "placement", "first");
    assert_eq!(read_clip["dsl_text"], clip);
    assert_eq!(read_track["dsl_text"], track);
    assert_eq!(
        read_placement["dsl_text"],
        "clip: melody [0q - 1q], name: first // First placement"
    );
    let copy =
        read_clip["dsl_text"]
            .as_str()
            .unwrap()
            .replacen("@clip melody", "@clip melody_copy", 1);
    let extra = "   clip: melody_copy [1q - 2q], name: second";
    let updated_track = format!("{}\n{extra}", read_track["dsl_text"].as_str().unwrap());
    let base = &read_track["base"];
    let batch = rig.call(
        "replace-and-copy",
        "edit",
        json!({
            "op":"batch", "selector":"project", "document_start":base["document_start"],
            "expected_revision":rig.revision(), "expected_content_epoch":base["content_epoch"],
            "changes":[
                {"op":"replace", "selector":"track(Keys)", "dsl":updated_track},
                {"op":"insert", "dsl":copy}
            ]
        }),
    );
    assert_eq!(batch["changed"], true, "{batch}");
    let edited = original.replace(track, &format!("{track}\r\n{extra}")) + "\r\n" + &copy + "\r\n";
    assert_eq!(rig.source(), edited);
    undo("undo-copy");
    let redo = rig.call(
        "redo-copy",
        "redo",
        json!({"expected_revision":rig.revision()}),
    );
    assert_eq!(redo["ok"], true, "{redo}");
    assert_eq!(rig.source(), edited);
}

#[test]
fn mixed_batch_stages_references_and_changes_only_selected_events_in_one_undo() {
    let dir = tempfile::tempdir().unwrap();
    let lane = "@clip sweep | automation: master.vol, length: 4q\n  @0q 50% // first\n  @1q 45% // target\n  @2q 60% // boundary\n";
    let original = passage().replace("@track Keys", &format!("{lane}@track Keys"))
        + "@bus room | vol: -6dB\n@preset spare | source: soundfont, program: 0\n";
    fs::write(dir.path().join("Two voices Ω.ocp"), &original).unwrap();
    let rig = Rig::new(dir.path(), true, None);
    let rev = rig.revision();
    let notes = "clip(line).instrument(voice).range(0q,1/16q)";
    let points = "clip(sweep).range(1q,2q)";
    let note = read(&rig, "note-base", notes);
    let point = read(&rig, "point-base", points);
    assert_eq!(note["matched"], 1);
    assert_eq!(point["matched"], 1);
    let mut args = json!({
        "op":"batch", "selector":"project", "document_start":note["document_start"],
        "expected_revision":rev, "expected_content_epoch":note["content_epoch"],
        "changes":[
            {"op":"insert","dsl":"@clip added\n  - keys | preset: later\n    @0 A4 q"},
            {"op":"transform_notes","selector":notes,"changes":[
                {"op":"set_pitch","event_id":note["items"][0]["event_id"],"member":1,"pitch":67},
                {"op":"scale_velocity","factor":0.5}
            ]},
            {"op":"replace","selector":"bus(room)","dsl":"@bus room | vol: -3dB"},
            {"op":"transform_points","selector":points,"changes":[
                {"op":"set_value","point_id":point["items"][0]["point_id"],"value":"35%"}
            ]},
            {"op":"remove","selector":"preset(spare)"},
            {"op":"insert","dsl":"@preset later | source: soundfont, program: 0"}
        ]
    });

    let mut missing = args.clone();
    missing["changes"].as_array_mut().unwrap().pop();
    let refused = rig.call("missing-reference", "edit", missing);
    assert_eq!(refused["ok"], false, "{refused}");
    assert!(refused.to_string().contains("later"), "{refused}");

    let mut invalid = args.clone();
    invalid["changes"][1]["changes"][0]["member"] = json!(9);
    let refused = rig.call("invalid-member", "edit", invalid);
    assert_eq!(refused["ok"], false, "{refused}");

    let mut nested_witness = args.clone();
    assert!(note["event_base"].is_string(), "{note}");
    nested_witness["changes"][1]["event_base"] = note["event_base"].clone();
    let refused = rig.call("nested-witness", "edit", nested_witness);
    assert_eq!(refused["ok"], false, "{refused}");

    let mut overlap = args.clone();
    overlap["changes"].as_array_mut().unwrap().push(json!({
        "op":"replace","selector":"clip(line).instrument(voice)",
        "dsl":"- voice | preset: keys\n    @0 C4 q"
    }));
    let refused = rig.call("overlapping-owner", "edit", overlap);
    assert_eq!(refused["tool_code"], "clip.overlapping_owners", "{refused}");
    assert_eq!(rig.source(), original);
    assert_eq!(rig.revision(), rev);

    args["dry_run"] = json!(true);
    let dry = rig.call("dry", "edit", args.clone());
    assert_eq!(dry["ok"], true, "{dry}");
    assert_eq!(dry["changed"], false, "{dry}");
    assert_eq!(dry["result"]["transform_count"], 2, "{dry}");
    assert_eq!(dry["result"]["declaration_count"], 4, "{dry}");
    assert!(dry["result"].get("created").is_none(), "{dry}");
    assert_eq!(rig.source(), original);
    assert_eq!(rig.revision(), rev);

    args["dry_run"] = json!(false);
    let done = rig.call("commit", "edit", args.clone());
    assert_eq!(done["changed"], true, "{done}");
    assert_eq!(done["result"]["transform_count"], 2, "{done}");
    assert_eq!(done["result"]["declaration_count"], 4, "{done}");
    assert_eq!(rig.call("commit", "edit", args.clone()), done);
    assert_eq!(rig.revision(), rev + 1);
    let stale = rig.call("stale-new-invocation", "edit", args);
    assert_eq!(stale["ok"], false, "{stale}");
    assert_eq!(rig.revision(), rev + 1);
    let edited = rig.source();
    let carried = original
        .replace(
            "[C4 E4] q v=80 // first chord",
            "[C4 G4] 1q v=40 // first chord",
        )
        .replace("45% // target", "35% // target")
        .replace("vol: -6dB", "vol: -3dB")
        .replace("@preset spare | source: soundfont, program: 0\n", "");
    assert!(edited.starts_with(carried.trim_end()), "{edited}");
    assert!(edited.contains("@clip added") && edited.contains("preset: later"));
    assert!(edited.contains("@preset later"));
    assert!(!edited.contains("@preset spare"));
    assert_eq!(
        rig.call("undo", "undo", json!({"expected_revision":rev + 1}))["ok"],
        true
    );
    assert_eq!(rig.source(), original);
}

#[test]
fn mixed_batch_requires_entry_isolation_grant_and_reports_generated_clips() {
    let dir = tempfile::tempdir().unwrap();
    let original = passage();
    fs::write(dir.path().join("Two voices Ω.ocp"), &original).unwrap();
    let rig = Rig::new(dir.path(), true, None);
    let rev = rig.revision();
    let page = read(&rig, "base", WINDOW);
    let mut args = json!({
        "op":"batch","selector":"project","document_start":page["document_start"],
        "expected_revision":rev,"expected_content_epoch":page["content_epoch"],
        "changes":[
            {"op":"insert","dsl":"@track Added\n  @clip added [0 - 1]\n    - voice | preset: keys\n      E5 q"},
            {"op":"transform_notes","selector":WINDOW,"changes":[
                {"op":"set_pitch","event_id":page["items"][0]["event_id"],"member":1,"pitch":67}
            ]}
        ]
    });
    let refused = rig.call("ungranted", "edit", args.clone());
    assert!(
        refused.to_string().contains("clip.isolation_required"),
        "{refused}"
    );
    let mut outer_grant = args.clone();
    outer_grant["make_unique"] = json!(true);
    let refused = rig.call("outer-grant", "edit", outer_grant);
    assert_eq!(refused["ok"], false, "{refused}");
    assert_eq!(rig.revision(), rev);
    assert_eq!(rig.source(), original);

    args["changes"][1]["make_unique"] = json!(true);
    args["dry_run"] = json!(true);
    let dry = rig.call("dry", "edit", args.clone());
    assert_eq!(dry["ok"], true, "{dry}");
    assert_eq!(dry["changed"], false, "{dry}");
    assert_eq!(dry["result"]["transform_count"], 1, "{dry}");
    assert_eq!(dry["result"]["declaration_count"], 1, "{dry}");
    assert_eq!(dry["result"]["created_count"], 2, "{dry}");
    assert!(dry["result"].get("created").is_none(), "{dry}");
    assert_eq!(rig.revision(), rev);
    assert_eq!(rig.source(), original);

    args["dry_run"] = json!(false);
    let done = rig.call("commit", "edit", args.clone());
    assert_eq!(done["changed"], true, "{done}");
    assert_eq!(done["result"]["transform_count"], 1, "{done}");
    assert_eq!(done["result"]["declaration_count"], 1, "{done}");
    assert_eq!(done["result"]["created_count"], 2, "{done}");
    let created = done["result"]["created"].as_array().unwrap();
    assert_eq!(created.len(), 2, "{done}");
    for (index, hit) in created.iter().enumerate() {
        assert_eq!(hit["kind"], "clip");
        assert_eq!(hit["affected_placements"], 1);
        let id = hit["id"].as_u64().unwrap();
        assert_eq!(hit["path"], format!("clip:{id}"));
        let actual = read(&rig, &format!("created-{index}"), &format!("clip({id})"));
        let line = actual["items"][0]["dsl"].as_str().unwrap();
        if hit["name"] == "added" {
            assert!(line.contains("E5"), "{actual}");
        } else {
            assert!(line.contains("[C4 G4]"), "{actual}");
        }
    }
    assert_ne!(created[0]["id"], created[1]["id"]);
    assert_eq!(
        created.iter().filter(|hit| hit["name"] == "added").count(),
        1
    );
    assert_eq!(rig.call("commit", "edit", args), done);
    assert_eq!(rig.revision(), rev + 1);
    let edited = rig.source();
    assert!(edited.starts_with(original.split_once("@track Keys").unwrap().0));
    assert!(edited.contains("  clip: line [9:1 - 13:1], name: b // unchanged"));
    assert!(edited.lines().all(|line| !line.starts_with("  @clip")));
    assert_eq!(
        rig.call("undo", "undo", json!({"expected_revision":rev + 1}))["ok"],
        true
    );
    assert_eq!(rig.source(), original);
    for (index, hit) in created.iter().enumerate() {
        let id = hit["id"].as_u64().unwrap();
        let missing = rig.call(
            &format!("removed-{index}"),
            "query",
            json!({"op":"events","selector":format!("clip({id})")}),
        );
        assert_eq!(missing["ok"], false, "{missing}");
    }
}

#[test]
fn batch_transforms_keep_disjoint_ranges_and_refuse_a_second_write_to_the_same_event() {
    let dir = tempfile::tempdir().unwrap();
    let original = passage();
    fs::write(dir.path().join("Two voices Ω.ocp"), &original).unwrap();
    let rig = Rig::new(dir.path(), true, None);
    let rev = rig.revision();
    let page = read(&rig, "before", WINDOW);
    let change = |range: &str, factor: f64| {
        json!({
            "op": "transform_notes",
            "selector": format!("clip(line).instrument(voice).range({range})"),
            "changes":[{"op":"scale_velocity", "factor":factor}]
        })
    };
    let batch = |changes: Vec<Value>| {
        json!({
            "op":"batch","selector":"project","document_start":page["document_start"],
            "expected_revision":rev,"expected_content_epoch":page["content_epoch"],
            "changes":changes
        })
    };
    let noop = rig.call("noop", "edit", batch(vec![change("0q,1q", 1.0)]));
    assert_eq!(noop["ok"], true, "{noop}");
    assert_eq!(noop["changed"], false, "{noop}");
    let first = change("0q,1/16q", 0.5);
    let refused = rig.call(
        "overlap",
        "edit",
        batch(vec![first.clone(), change("0q,2q", 0.25)]),
    );
    assert_eq!(refused["tool_code"], "clip.overlapping_owners", "{refused}");
    assert_eq!(rig.source(), original);
    assert_eq!(rig.revision(), rev);
    let applied = rig.call("commit", "edit", batch(vec![first, change("8q,9q", 0.25)]));
    assert_eq!(applied["changed"], true, "{applied}");
    let edited = rig.source();
    assert!(edited.contains("v=40 // first chord"));
    assert!(edited.contains("v=20 // outside"));
    assert_eq!(edited.matches("v=80").count(), 127);
    assert_eq!(rig.revision(), rev + 1);
    assert_eq!(
        rig.call("undo", "undo", json!({"expected_revision":rev+1}))["ok"],
        true
    );
    assert_eq!(rig.source(), original);
}

#[test]
fn empty_automation_window_accepts_ordered_inserts_and_mixed_edits_undo_exactly() {
    let dir = tempfile::tempdir().unwrap();
    let lane = "@clip sweep | automation: master.vol, length: 4q\n  @0q 50% // first\n  @2q 60% // boundary\n";
    let source = CLIPS.replace("@track Keys", &format!("{lane}@track Keys"));
    fs::write(dir.path().join("Two voices Ω.ocp"), &source).unwrap();
    let rig = Rig::new(dir.path(), true, None);
    let selector = "clip(sweep).range(1q,2q)";
    let args = |page: &Value, changes: Value| {
        json!({"op":"transform_points","selector":selector,
        "document_start":page["document_start"],"expected_revision":page["revision"],
        "expected_content_epoch":page["content_epoch"],"changes":changes})
    };
    let insert =
        |position: &str, value: &str| json!({"op":"insert","position":position,"value":value});
    let empty = read(&rig, "empty", selector);
    assert_eq!(empty["matched"], 0);
    for (name, pos) in [("before", "0.5q"), ("after", "2q")] {
        let rejected = rig.call(
            name,
            "edit",
            args(&empty, json!([insert("1q", "30%"), insert(pos, "70%")])),
        );
        assert_eq!(rejected["ok"], false, "{rejected}");
        assert_eq!(rig.source(), source);
    }
    let changes = args(&empty, json!([insert("1.25q", "35%"), insert("1q", "30%")]));
    let mut dry = changes.clone();
    dry["dry_run"] = json!(true);
    let preview = rig.call("dry", "edit", dry);
    assert_eq!(preview["ok"], true, "{preview}");
    assert_eq!(rig.source(), source);
    let reply = rig.call("insert", "edit", changes);
    assert_eq!(reply["ok"], true, "{reply}");
    let mid = rig.source();
    assert!(mid.find("30%").unwrap() < mid.find("35%").unwrap(), "{mid}");
    let page = read(&rig, "page", selector);
    assert_eq!(page["matched"], 2, "{page}");
    let edit = rig.call(
        "mixed",
        "edit",
        args(
            &page,
            json!([
                {"op":"delete","point_id":page["items"][0]["point_id"]},
                insert("1.5q","90%"),
                {"op":"set_value","point_id":page["items"][1]["point_id"],"value":"80%"}
            ]),
        ),
    );
    assert_eq!(edit["ok"], true, "{edit}");
    let result = rig.source();
    assert!(
        result.contains("@0q 50% // first") && result.contains("@2q 60% // boundary"),
        "{result}"
    );
    assert!(
        result.find("80%").unwrap() < result.find("90%").unwrap(),
        "{result}"
    );
    assert_eq!(read(&rig, "again", selector)["matched"], 2);
    for (id, expected) in [("undo1", mid), ("undo2", source)] {
        let reverted = rig.call(id, "undo", json!({"expected_revision": rig.revision()}));
        assert_eq!(reverted["ok"], true, "{id}: {reverted}");
        assert_eq!(rig.source(), expected);
    }
}

#[test]
fn consolidate_publishes_one_relative_print_and_rolls_back_a_failed_outer_batch() {
    let dir = tempfile::tempdir().unwrap();
    let original = r#"@ocp "0.1.0"
@project
  tempo: 120
  export: {container: wav, sample_rate: 48000}
@clip hit | sample: "beat.wav", routes: [master: -6dB]
@clip other | sample: "beat.wav"
@track Hits
  clip: hit [0 - 1], name: carry
  clip: hit [1 - 2], name: a, trim: -6dB
  clip: hit [3 - 4], name: b
  clip: other [5 - 6]
"#;
    fs::write(dir.path().join("Two voices Ω.ocp"), original).unwrap();
    let input = dir.path().join("beat.wav");
    let audio = oc_engine::wav::mono_wav_bytes(&vec![0.125; 24000], 48000).unwrap();
    fs::write(&input, &audio).unwrap();
    let rig = Rig::new(dir.path(), true, None);
    let base = rig.call(
        "inspect",
        "query",
        json!({"op":"overview","selector":"track(Hits)"}),
    );
    let page = &base["result"];
    let revision = rig.revision();
    let mut args = json!({"op":"batch","selector":"project","document_start":page["document_start"],
        "expected_revision":revision,"expected_content_epoch":page["content_epoch"],
        "changes":[{"op":"consolidate","selector":"track(Hits)"}]});
    let incompatible = rig.call("different-mixes", "edit", args.clone());
    assert!(
        incompatible.to_string().contains("clip.print"),
        "{incompatible}"
    );
    args["changes"][0]["selector"] = json!("track(Hits).range(1,4)");
    args["dry_run"] = json!(true);
    let dry = rig.call("preview", "edit", args.clone());
    assert_eq!(dry["result"]["print"]["frames"], 72000, "{dry}");
    assert!(dry["result"]["print"].get("file").is_none());
    let media = dir.path().join("media");
    assert!(!media.exists());
    args["dry_run"] = json!(false);
    let failure = rig.send(json!({"action":"invoke","id":"failed","calls":[
        {"tool":"edit","args":args}, edit(original,"invalid",revision)]}));
    assert_eq!(failure["ok"], false, "{failure}");
    assert_eq!(rig.source(), original);
    assert_eq!(rig.revision(), revision);
    assert!(media.read_dir().unwrap().next().is_none());
    let done = rig.call("commit", "edit", args.clone());
    assert_eq!(done["changed"], true, "{done}");
    assert_eq!(rig.call("commit", "edit", args), done);
    let relative = done["result"]["print"]["file"].as_str().unwrap();
    assert!(relative.starts_with("media/"));
    let print = dir.path().join(relative);
    let printed = fs::read(&print).unwrap();
    assert_eq!(
        done["result"]["print"]["sha256"],
        crate::project_ownership::FileFingerprint::of_bytes(None, &printed).hex_digest()
    );
    let after = rig.source();
    assert!(after.contains(relative) && after.contains("name: carry"));
    assert_eq!(rig.revision(), revision + 1);
    assert_eq!(
        rig.call("undo", "undo", json!({"expected_revision":revision+1}))["ok"],
        true
    );
    assert_eq!(rig.source(), original);
    assert_eq!(fs::read(&print).unwrap(), printed);
    // The print is now held only by Redo. Save As must keep the copy
    // playable even when the original project folder goes away.
    let copy = dir.path().join("copy");
    fs::create_dir(&copy).unwrap();
    let target = copy.join("Undo.ocp");
    let session = rig.binding.session.clone();
    drop(rig);
    let rig = Rig::new(dir.path(), true, Some(session));
    let mut swapped = printed.clone();
    *swapped.last_mut().unwrap() ^= 1;
    fs::write(&print, swapped).unwrap();
    let mut refused =
        crate::commands::snapshot_for_save(Some(target.display().to_string()), rig.state())
            .unwrap();
    let err = crate::commands::write_save_with_library(&mut refused, dir.path()).unwrap_err();
    assert!(err.contains("changed since it was printed"), "{err}");
    assert!(!target.exists() && !copy.join(relative).exists());
    assert!(crate::commands::write_save_with_library(&mut refused, dir.path()).is_err());
    assert!(!target.exists());
    drop(refused);
    fs::write(&print, &printed).unwrap();
    let mut save =
        crate::commands::snapshot_for_save(Some(target.display().to_string()), rig.state())
            .unwrap();
    crate::commands::write_save_with_library(&mut save, dir.path()).unwrap();
    assert!(
        copy.join(relative).is_file(),
        "Save As lost the undone print"
    );
    assert!(fs::read(copy.join(relative)).unwrap() == printed);
    assert_eq!(
        crate::commands::publish_save(rig.state(), &mut save),
        Some(true)
    );
    drop(save);
    drop(rig);
    let rig = Rig::with_project(&copy, true, None, "Undo.ocp");
    assert_eq!(rig.source(), original);
    desktop_copy_step(&rig, "redo");
    assert_eq!(rig.source(), after);
    assert_eq!(fs::read(&print).unwrap(), printed);
    assert_eq!(fs::read(input).unwrap(), audio);
}

#[test]
fn bounce_direct_samplers_and_kits_matches_the_project_mix_at_export_rate() {
    verify_sampler_print(false);
}

#[test]
fn port_inserts_are_printed_once_but_pan_bus_and_master_remain_live() {
    verify_sampler_print(true);
}

fn verify_sampler_print(wet: bool) {
    let dir = tempfile::tempdir().unwrap();
    let source = r#"@ocp "0.1.0"
@project
  tempo: 120
  export: {container: wav, sample_rate: 48000}
@preset keys | source: builtin, plugin: "builtin.sampler"
  params: {sampler.sample_file: "keys.wav"}
@kit drums
  pad kick | note: C2, one_shot: true
  layer kick | low: 1, high: 127, sample: "kick.wav"
@clip line | length: 2q
  - part | preset: keys, routes: [master: -3dB]
    @0 C4 8th v=90
  - kit | preset: drums, ch: 10, routes: [master: -3dB]
    @1 kick 16th f
@track Both
  clip: line [0 - 2], name: first
  clip: line [4 - 6], name: untouched
"#;
    let with_inserts;
    let source = if wet {
        with_inserts = source.replace("@kit drums", "  effects:\n    - gain: factor=0.42\n@kit drums")
            .replace("@clip line", "  effects:\n    - gain: factor=0.64\n@bus room\n  effects:\n    - gain: factor=0.8\n@master\n  effects:\n    - gain: factor=0.75\n@clip line")
            .replace("routes: [master: -3dB]", "pan: 0.25, vol: -2dB, routes: [room: -3dB]");
        with_inserts.as_str()
    } else {
        source
    };
    fs::write(dir.path().join("Two voices Ω.ocp"), source).unwrap();
    let rig = Rig::new(dir.path(), true, None);
    let overview = rig.call(
        "inspect",
        "query",
        json!({"op":"overview","selector":"project"}),
    );
    let page = &overview["result"];
    let mut edit = json!({"op":"batch","selector":"project","document_start":page["document_start"],
        "expected_revision":rig.revision(),"expected_content_epoch":page["content_epoch"],"dry_run":true,
        "changes":[{"op":"bounce","selector":"placement(first)"}]});
    for (i, name) in ["keys.wav", "kick.wav"].iter().enumerate() {
        let denied = rig.call(&format!("missing-{i}"), "edit", edit.clone());
        assert_eq!(denied["tool_code"], "clip.print", "{denied}");
        assert_eq!(rig.source(), source);
        let pcm: Vec<f32> = (0..7000)
            .map(|j| (j as f32 * (0.02 + i as f32 * 0.05)).sin() * 0.3)
            .collect();
        fs::write(
            dir.path().join(name),
            oc_engine::wav::mono_wav_bytes(&pcm, 48000).unwrap(),
        )
        .unwrap();
    }
    let dry = rig.call("dry", "edit", edit.clone());
    assert_eq!(dry["ok"], true, "{dry}");
    assert!(!dir.path().join("media").exists());
    assert_eq!(dry["result"]["print"]["includes_port_inserts"], wet);
    let render = |id: &str| {
        let file = format!("{id}.wav");
        let result=rig.call(id,"render_range",json!({"selector":"project.range(0,8)", "path":file,"stems":true,"retain_audio":true,"float_wav":true}));
        assert_eq!(result["ok"], true, "{result}");
        let mut wav = hound::WavReader::open(dir.path().join(file)).unwrap();
        assert_eq!(wav.spec().sample_rate, 48000);
        assert_eq!(wav.spec().channels, 2);
        let pcm = wav
            .samples::<f32>()
            .collect::<hound::Result<Vec<_>>>()
            .unwrap();
        for beat in [0, 1, 4, 5] {
            let start = beat * 48000;
            assert!(
                pcm[start..start + 16000].iter().any(|x| x.abs() > 0.01),
                "silent beat {beat}"
            );
        }
        pcm
    };
    let before = render("before");
    edit["dry_run"] = json!(false);
    let done = rig.call("commit", "edit", edit);
    assert_eq!(done["changed"], true, "{done}");
    assert!(rig.source().contains("name: first, mute"));
    assert!(
        rig.source()
            .contains("clip: line [4 - 6], name: untouched\n")
    );
    assert_eq!(rig.source().contains("pan_law: balance"), wet);
    let after = render("after");
    assert_eq!(before.len(), after.len());
    let worst = before
        .iter()
        .zip(&after)
        .map(|(a, b)| (a - b).abs())
        .fold(0.0f32, f32::max);
    assert!(worst < 1e-6, "peak error {worst}");
    let undo = rig.call("undo", "undo", json!({"expected_revision":rig.revision()}));
    assert_eq!(undo["ok"], true, "{undo}");
    assert_eq!(rig.source(), source);
}

#[test]
fn bounce_mutes_only_the_selected_source_and_declares_its_release() {
    let dir = tempfile::tempdir().unwrap();
    let source = r#"@ocp "0.1.0"
@project
  tempo: 120
  export: {container: wav, sample_rate: 48000}
@preset keys | source: builtin, plugin: "builtin.open_synth"
@clip line | length: 1q
  - voice | preset: keys, routes: [master: -3dB]
    @0q C4 1q v=80
@track Keys
  clip: line [0 - 1], name: key
  clip: line [4 - 5], name: unchanged
"#;
    fs::write(dir.path().join("Two voices Ω.ocp"), source).unwrap();
    let rig = Rig::new(dir.path(), true, None);
    let base = rig.call(
        "inspect",
        "query",
        json!({"op":"overview","selector":"project"}),
    );
    let page = &base["result"];
    let mut args = json!({"op":"batch","selector":"project","document_start":page["document_start"],
        "expected_revision":rig.revision(),"expected_content_epoch":page["content_epoch"],"dry_run":true,
        "changes":[{"op":"bounce","selector":"placement(key)","cut_exactly":true}]});
    let cut = rig.call("cut", "edit", args.clone());
    assert_eq!(cut["result"]["print"]["frames"], 24000, "{cut}");
    assert!(!dir.path().join("media").exists());
    args["changes"][0] = json!({"op":"bounce","selector":"placement(key)"});
    args["dry_run"] = json!(false);
    let done = rig.call("bounce", "edit", args);
    assert_eq!(done["changed"], true, "{done}");
    let receipt = &done["result"]["print"];
    assert!(receipt["tail_seconds"].as_f64().unwrap() > 0.);
    assert!(receipt["frames"].as_u64().unwrap() > 24000);
    let after = rig.source();
    assert!(after.contains("name: key, mute"));
    assert!(after.contains("clip: line [4 - 5], name: unchanged\n"));
    assert!(after.contains(receipt["file"].as_str().unwrap()));
    assert_eq!(after.matches("routes: [master: -3dB]").count(), 2);
    let mut prints = vec![];
    rig.state()
        .lock_inner()
        .undo
        .capture_media_history()
        .unwrap()
        .visit(|record| {
            prints.push(record);
            Ok(())
        })
        .unwrap();
    assert_eq!(prints.len(), 1);
    assert!(prints[0].bounce);
    assert_eq!(
        prints[0].relative(),
        std::path::Path::new(receipt["file"].as_str().unwrap())
    );
    assert_eq!(prints[0].frames, receipt["frames"].as_u64().unwrap());
    let foreign = |tool| {
        let denied = crate::agent_tools::clips::dispatch(
            rig.state(),
            tool,
            &json!({"expected_revision":rig.revision()}),
            "terminal:unrelated",
        )
        .unwrap();
        assert_eq!(denied["code"], "clip.history", "{denied}");
    };
    foreign(ToolId::Undo);
    assert_eq!(rig.source(), after);
    let file = dir.path().join(prints[0].relative());
    let printed = fs::read(&file).unwrap();
    let undo = rig.call("undo", "undo", json!({"expected_revision":rig.revision()}));
    assert_eq!(undo["ok"], true, "{undo}");
    let base = rig.revision();
    let redo = |id| rig.call(id, "redo", json!({"expected_revision":base}));
    let expect_unchanged = || {
        assert_eq!(rig.revision(), base);
        assert_eq!(rig.source(), source);
        assert!(rig.state().lock_inner().undo.can_redo());
    };
    foreign(ToolId::Redo);
    expect_unchanged();
    let total = rig.state().lock_inner().undo.total_levels();
    let jump = || {
        tauri::async_runtime::block_on(crate::commands::history_jump(
            total,
            total,
            base,
            rig.app.clone(),
        ))
    };
    let mut other = printed.clone();
    *other.last_mut().unwrap() ^= 1;
    fs::write(&file, &other).unwrap();
    let changed = redo("different");
    assert_eq!(changed["ok"], false, "{changed}");
    expect_unchanged();
    assert_eq!(fs::read(&file).unwrap(), other);
    assert!(jump().is_err());
    assert!(
        tauri::async_runtime::block_on(crate::commands::history_redo(base, rig.app.clone()))
            .is_err()
    );
    expect_unchanged();
    fs::remove_file(&file).unwrap();
    let missing = redo("missing");
    assert_eq!(missing["ok"], false, "{missing}");
    expect_unchanged();
    #[cfg(unix)]
    {
        let external = dir.path().join("unrelated.wav");
        fs::write(&external, &printed).unwrap();
        std::os::unix::fs::symlink(&external, &file).unwrap();
        assert_eq!(redo("redirected")["ok"], false);
        expect_unchanged();
        fs::remove_file(&file).unwrap();
        assert_eq!(fs::read(external).unwrap(), printed);
    }
    fs::write(&file, &printed).unwrap();
    let restored = redo("restored");
    assert_eq!(restored["ok"], true, "{restored}");
    assert_eq!(rig.source(), after);
}

#[test]
fn comp_take_is_an_undoable_source_preserving_window_and_saves_both_passes() {
    let dir = tempfile::tempdir().unwrap();
    let source = r#"@ocp "0.1.0"
@project
  tempo: 120
  export: {container: wav, sample_rate: 48000}
@clip lead | sample: "lead.wav"
@clip alt | sample: "alt.wav"
  source_range: [0.25s - 3s]
@track Vox
  clip: lead [0 - 4], name: first, take_group: "verse", take: 1 // keep the pickup
  clip: alt [0 - 4], name: second, take_group: "verse", take: 2, offset: 0.125s, mute
  clip: lead [6 - 7], name: next, take_group: "verse", take: 1
  clip: alt [0 - 4], name: double, take_group: "other", take: 2, mute
"#;
    fs::write(dir.path().join("Two voices Ω.ocp"), source).unwrap();
    for (name, value) in [("lead.wav", 0.125), ("alt.wav", -0.25)] {
        fs::write(
            dir.path().join(name),
            oc_engine::wav::mono_wav_bytes(&vec![value; 144000], 48000).unwrap(),
        )
        .unwrap();
    }
    let rig = Rig::new(dir.path(), true, None);
    let range = "track(Vox).range(1,3,overlap)";
    let view = json!({"op":"placements","selector":range});
    let page = rig.call("before", "query", view.clone())["result"].clone();
    let rev = rig.revision();
    assert_eq!(page["matched"], 3, "{page}");
    assert_eq!(page["items"][1]["source_range_seconds"], json!([0.25, 3.0]));
    assert_eq!(page["items"][1]["take_group"], "verse");
    assert_eq!(page["items"][1]["muted"], true);
    let mut args = json!({"op":"batch","selector":"project","document_start":page["document_start"],
        "expected_revision":rev,"expected_content_epoch":page["content_epoch"],
        "changes":[{"op":"comp_take","selector":range,"take_group":"verse","take":2,"trim_db":-3.0,"crossfade_ms":25}]});
    for (i, (key, value)) in [
        ("take", json!(3)),
        ("selector", json!("track(Vox).range(1,3)")),
        ("selector", json!("track(Vox).range(1,5,overlap)")),
        ("crossfade_ms", json!(501)),
        ("take_group", json!("missing")),
    ]
    .into_iter()
    .enumerate()
    {
        let mut bad = args.clone();
        bad["changes"][0][key] = value;
        let refused = rig.call(&format!("bad-{i}"), "edit", bad);
        assert_eq!(refused["tool_code"], "clip.take", "{refused}");
    }
    let mut collision = args.clone();
    collision["changes"]
        .as_array_mut()
        .unwrap()
        .push(args["changes"][0].clone());
    assert_eq!(rig.call("twice", "edit", collision)["ok"], false);
    args["dry_run"] = json!(true);
    let dry = rig.call("preview", "edit", args.clone());
    assert_eq!(dry["ok"], true, "{dry}");
    assert_eq!(rig.revision(), rev);
    assert_eq!(rig.source(), source);
    args["dry_run"] = json!(false);
    let edited = rig.call("apply", "edit", args.clone());
    assert_eq!(edited["changed"], true, "{edited}");
    assert_eq!(edited, rig.call("apply", "edit", args));
    let after = rig.source();
    assert_eq!(after.matches("// keep the pickup").count(), 1, "{after}");
    assert!(
        after
            .lines()
            .find(|line| line.contains("name: first"))
            .unwrap()
            .ends_with("// keep the pickup")
    );
    assert!(after.ends_with(source.split_once("  clip: lead [6").unwrap().1));
    let result = rig.call("after", "query", view);
    let items = result["result"]["items"].as_array().unwrap();
    let active = items
        .iter()
        .find(|item| item["take"] == 2 && item["muted"] == false)
        .unwrap();
    assert_eq!(active["trim"], "-3dB");
    assert_eq!(active["offset"], "0.625s");
    assert_eq!(active["start_q"], "1");
    assert_eq!(active["end_q"], "3");
    assert_eq!(active["fade_in"], "1/20q");
    assert_eq!(active["fade_out"], "1/20q");
    assert_eq!(
        rig.call("undo", "undo", json!({"expected_revision":rev+1}))["ok"],
        true
    );
    assert_eq!(rig.source(), source);
    let copy = dir.path().join("copy");
    fs::create_dir(&copy).unwrap();
    let mut save = crate::commands::snapshot_for_save(
        Some(copy.join("Comp.ocp").display().to_string()),
        rig.state(),
    )
    .unwrap();
    crate::commands::write_save_with_library(&mut save, dir.path()).unwrap();
    assert_eq!(
        crate::commands::publish_save(rig.state(), &mut save),
        Some(true)
    );
    drop(save);
    drop(rig);
    for name in ["lead.wav", "alt.wav"] {
        assert!(fs::read(dir.path().join(name)).unwrap() == fs::read(copy.join(name)).unwrap());
    }
    let copy_rig = Rig::with_project(&copy, true, None, "Comp.ocp");
    desktop_copy_step(&copy_rig, "redo");
    assert_eq!(copy_rig.source(), after);
}

#[test]
fn save_as_retains_sample_paths_on_both_sides_of_the_clip_cursor() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().join("original");
    let copy = dir.path().join("copy");
    fs::create_dir_all(home.join("takes")).unwrap();
    fs::create_dir(&copy).unwrap();
    let names = ["first", "middle", "last"];
    let files = names.map(|name| format!("takes/{name}.wav"));
    let sources = files.each_ref().map(|path| format!(
        "@ocp \"0.1.0\"\n@project \"Takes\"\n  tempo: 120\n@clip vocal | sample: \"{path}\"\n@track Voice\n  clip: vocal [0 - 1]\n"
    ));
    for (i, path) in files.iter().enumerate() {
        let bytes =
            oc_engine::wav::mono_wav_bytes(&vec![0.1 * (i + 1) as f32; 24000], 48000).unwrap();
        fs::write(home.join(path), bytes).unwrap();
    }
    fs::write(home.join("Song.ocp"), &sources[0]).unwrap();
    let rig = Rig::with_project(&home, true, None, "Song.ocp");
    let render = |rig: &Rig, root: &std::path::Path, id: &str| {
        let file = format!("{id}.wav");
        let rendered = rig.call(
            &format!("read-{id}"),
            "render_range",
            json!({"selector":"project.range(0,1)","path":file,"float_wav":true}),
        );
        assert_eq!(rendered["ok"], true, "{rendered}");
        let mut wav = hound::WavReader::open(root.join(file)).unwrap();
        assert_eq!(wav.duration(), wav.spec().sample_rate / 2);
        let pcm = wav
            .samples::<f32>()
            .collect::<hound::Result<Vec<_>>>()
            .unwrap();
        assert!(pcm.iter().any(|s| s.abs() > 0.05));
        pcm
    };
    let mut expected = vec![render(&rig, &home, "initial")];
    for (i, pair) in sources.windows(2).enumerate() {
        let done = rig.send(json!({
            "action":"invoke", "id":format!("swap-{i}"),
            "calls":[edit(&pair[0],&pair[1],rig.revision())]
        }));
        assert_eq!(done["ok"], true, "{done}");
        let output = render(&rig, &home, &format!("source-{i}"));
        assert!(!expected.contains(&output));
        expected.push(output);
    }
    let undo = rig.call("undo", "undo", json!({"expected_revision":rig.revision()}));
    assert_eq!(undo["ok"], true, "{undo}");
    assert_eq!(rig.source(), sources[1]);
    let session = rig.binding.session.clone();
    drop(rig);
    let rig = Rig::with_project(&home, true, Some(session), "Song.ocp");
    let target = copy.join("New.ocp");
    let lost = home.join(&files[2]);
    let held = home.join("held.wav");
    fs::rename(&lost, &held).unwrap();
    let mut refused =
        crate::commands::snapshot_for_save(Some(target.display().to_string()), rig.state())
            .unwrap();
    let err = crate::commands::write_save_with_library(&mut refused, dir.path()).unwrap_err();
    assert!(err.contains("last.wav"), "{err}");
    assert!(fs::read_dir(&copy).unwrap().next().is_none());
    assert_eq!(rig.source(), sources[1]);
    drop(refused);
    fs::rename(held, lost).unwrap();
    let mut save =
        crate::commands::snapshot_for_save(Some(target.display().to_string()), rig.state())
            .unwrap();
    crate::commands::write_save_with_library(&mut save, dir.path()).unwrap();
    assert_eq!(
        crate::commands::publish_save(rig.state(), &mut save),
        Some(true)
    );
    drop(save);
    drop(rig);
    for path in &files {
        assert!(
            copy.join(path).is_file(),
            "missing historical sample {path}"
        );
        assert_eq!(
            fs::read(copy.join(path)).unwrap(),
            fs::read(home.join(path)).unwrap()
        );
    }
    fs::rename(&home, dir.path().join("held")).unwrap();
    let rig = Rig::with_project(&copy, true, None, "New.ocp");
    assert_eq!(rig.source(), sources[1]);
    for (id, op, i) in [
        ("older", "undo", 0),
        ("current", "redo", 1),
        ("newer", "redo", 2),
    ] {
        desktop_copy_step(&rig, op);
        assert_eq!(rig.source(), sources[i]);
        assert!(
            render(&rig, &copy, id) == expected[i],
            "audio differs for {id}"
        );
    }
}

#[test]
fn a_real_print_remains_recoverable_until_another_edit_discards_its_redo() {
    use crate::commands::{CleanupKind, review_project_media};
    let dir = tempfile::tempdir().unwrap();
    let source = "@ocp \"0.1.0\"\n@project\n  tempo: 120\n@preset keys | source: builtin, plugin: \"builtin.open_synth\"\n@clip line | length: 1q\n  - voice | preset: keys\n    @0q C4 q v=80\n@track Keys\n  clip: line [0 - 1], name: key\n";
    fs::write(dir.path().join("Two voices Ω.ocp"), source).unwrap();
    let rig = Rig::new(dir.path(), true, None);
    let overview = rig.call(
        "info",
        "query",
        json!({"op":"overview","selector":"project"}),
    );
    let page = &overview["result"];
    let result = rig.call(
        "print",
        "edit",
        json!({"op":"batch","selector":"project","document_start":page["document_start"],
        "expected_revision":rig.revision(),"expected_content_epoch":page["content_epoch"],
        "changes":[{"op":"bounce","selector":"placement(key)","cut_exactly":true}]}),
    );
    assert_eq!(result["ok"], true, "{result}");
    let printed = &result["result"]["print"];
    let file = dir.path().join(printed["file"].as_str().unwrap());
    let size = fs::metadata(&file).unwrap().len();
    let review = |rig: &Rig, confirmation| {
        json!(
            tauri::async_runtime::block_on(review_project_media(
                rig.app.clone(),
                CleanupKind::Prints,
                confirmation
            ))
            .unwrap()
        )
    };
    let undo = rig.call("undo", "undo", json!({"expected_revision":rig.revision()}));
    assert_eq!(undo["ok"], true, "{undo}");
    assert_eq!(review(&rig, None)["files"], 0);
    let changed = source.replace("C4 q", "E4 q");
    let done = rig.send(
        json!({"action":"invoke","id":"replace","calls":[edit(source,&changed,rig.revision())]}),
    );
    assert_eq!(done["ok"], true, "{done}");
    let session = rig.binding.session.clone();
    drop(rig);
    let reopened = Rig::new(dir.path(), true, Some(session));
    let proposal = review(&reopened, None);
    assert_eq!(proposal["files"], 1, "{proposal}");
    assert_eq!(proposal["bytes"], size);
    assert!(file.exists());
    review(
        &reopened,
        Some(proposal["review"].as_str().unwrap().to_owned()),
    );
    assert!(!file.exists());
    assert_eq!(reopened.source(), changed);
    let undo = reopened.call(
        "undo-last",
        "undo",
        json!({"expected_revision":reopened.revision()}),
    );
    assert_eq!(undo["ok"], true, "{undo}");
    assert_eq!(reopened.source(), source);
}

fn range_replace(page: &Value, selector: &str, dsl: &str) -> Value {
    json!({
        "op":"batch", "selector":"project",
        "document_start":page["document_start"], "expected_revision":page["revision"],
        "expected_content_epoch":page["content_epoch"],
        "changes":[{"op":"replace", "selector":selector, "dsl":dsl, "event_base":page["event_base"]}]
    })
}

#[test]
fn scoped_dsl_replaces_one_reused_pass_and_round_trips_history() {
    let dir = tempfile::tempdir().unwrap();
    let original = passage().replace('\n', "\r\n");
    let original = original.trim_end_matches("\r\n");
    fs::write(dir.path().join("Two voices Ω.ocp"), original).unwrap();
    let rig = Rig::new(dir.path(), true, None);
    let selector = "placement(a).pass(2).instrument(voice).range(5:1,5:2)";
    let before = read(&rig, "range-source", selector);
    assert_eq!(before["matched"], 16);
    let mut request = range_replace(&before, selector, "@0q [C4 G4] 8th v=75\n@1/2q A4 8th v=72");
    let denied = rig.call("rewrite-denied", "edit", request.clone());
    assert_eq!(denied["tool_code"], "clip.isolation_required", "{denied}");
    request["changes"][0]["make_unique"] = json!(true);
    request["dry_run"] = json!(true);
    let dry = rig.call("rewrite-preview", "edit", request.clone());
    assert_eq!(dry["ok"], true, "{dry}");
    assert_eq!(dry["changed"], false, "{dry}");
    assert_eq!(rig.source(), original);
    assert_eq!(rig.revision(), before["revision"].as_u64().unwrap());

    request["dry_run"] = json!(false);
    let applied = rig.call("rewrite-apply", "edit", request.clone());
    assert_eq!(applied["changed"], true, "{applied}");
    assert_eq!(rig.call("rewrite-apply", "edit", request), applied);
    let edited = rig.source();
    assert!(
        edited.contains("@0q [C4 G4] 1/2q v=75 // first chord"),
        "{edited}"
    );
    assert!(edited.contains("@1/2q A4 1/2q v=72"));
    assert!(edited.contains("@0q [C4 E4] q v=80 // first chord"));
    assert!(edited.contains("name: b // unchanged"));
    assert_eq!(edited.matches("// outside").count(), 2);
    assert_eq!(
        rig.call(
            "rewrite-undo",
            "undo",
            json!({"expected_revision":rig.revision()})
        )["changed"],
        true
    );
    assert_eq!(rig.source(), original);
    assert_eq!(
        rig.call(
            "rewrite-redo",
            "redo",
            json!({"expected_revision":rig.revision()})
        )["changed"],
        true
    );
    assert_eq!(rig.source(), edited);
    drop(rig);
    let fresh = Rig::new(dir.path(), true, None);
    assert_eq!(fresh.source(), edited);
}

#[test]
fn mixed_local_batch_rebases_disjoint_changes_and_refuses_intersections() {
    let dir = tempfile::tempdir().unwrap();
    let original = passage() + "@clip lane | automation: master.vol, length: 4q\n  @0q 50%\n";
    fs::write(dir.path().join("Two voices Ω.ocp"), &original).unwrap();
    let rig = Rig::new(dir.path(), true, None);
    let first = "clip(line).instrument(voice).range(0q,1/16q)";
    let last = "clip(line).instrument(voice).range(8q,9q)";
    let lane = "clip(lane).range(0q,1q)";
    let read_batch = |id: &str| {
        let notes = read(&rig, &format!("{id}-notes"), first);
        let points = read(&rig, &format!("{id}-points"), lane);
        let mut args = range_replace(&notes, first, "@0q [C4 A4] 2q v=60");
        args["changes"].as_array_mut().unwrap().push(json!({
            "op":"transform_points", "selector":lane, "event_base":points["event_base"],
            "changes":[{"op":"set_value","point_id":points["items"][0]["point_id"],"value":"35%"}]
        }));
        args
    };
    let pending = read_batch("initial");
    let outside = read(&rig, "outside-base", last);
    let independent = rig.call(
        "outside",
        "edit",
        range_replace(&outside, last, "@8q D4 q v=88"),
    );
    assert_eq!(independent["changed"], true, "{independent}");
    let merged = rig.call("merge-rewrites", "edit", pending);
    assert_eq!(merged["changed"], true, "{merged}");
    let edited = rig.source();
    assert!(edited.contains("@0q [C4 A4] 2q v=60 // first chord"));
    assert!(edited.contains("@8q D4 1q v=88 // outside"));
    assert!(edited.contains("@0q 35%"));

    let pending = read_batch("later");
    let inside = read(&rig, "inside-base", first);
    let intersecting = rig.call("inside", "edit", range_replace(&inside, first, "@0q D5 q"));
    assert_eq!(intersecting["changed"], true, "{intersecting}");
    let current = rig.source();
    let refused = rig.call("reject-intersection", "edit", pending);
    assert_eq!(refused["tool_code"], "clip.stale", "{refused}");
    assert_eq!(rig.source(), current);
}

#[test]
fn structural_batch_rebases_exact_declarations_and_rejects_changed_anchors() {
    let dir = tempfile::tempdir().unwrap();
    let original = concat!(
        "@project\r\n",
        "@track Draft // rename me\r\n",
        "@track Anchor\r\n",
        "@track Keep // human edits this\r\n",
        "@track Old // delete me\r\n",
        "@track Tail",
    );
    fs::write(dir.path().join("Two voices Ω.ocp"), original).unwrap();
    let rig = Rig::new(dir.path(), true, None);
    let declare = |id: &str, selector: &str| {
        let reply = rig.call(id, "query", json!({"op":"declaration","selector":selector}));
        assert_eq!(reply["ok"], true, "{reply}");
        reply["result"].clone()
    };
    let request = |read: &Value, changes: Value| {
        json!({
            "op": "batch", "selector": "project",
            "document_start": read["document_start"], "expected_revision": read["revision"],
            "expected_content_epoch": read["content_epoch"], "changes": changes,
        })
    };
    let rename = declare("read-draft", "track(Draft)");
    assert_eq!(rename["items"][0]["dsl"], "@track Draft // rename me");
    let anchor = declare("read-anchor", "track(Anchor)");
    let remove = declare("read-old", "track(Old)");
    let proposed = request(
        &rename,
        json!([
            {"op":"replace", "selector":"track(Draft)", "dsl":"@track Final // rename me",
                "declaration_base":rename["declaration_base"]},
            {"op":"insert", "after":"track(Anchor)", "dsl":"@track Added",
                "declaration_base":anchor["insert_base"]},
            {"op":"remove", "selector":"track(Old)", "declaration_base":remove["declaration_base"]},
        ]),
    );

    let keep = declare("read-keep", "track(Keep)");
    let independent = rig.call("human-outside", "edit", request(&keep, json!([
        {"op":"replace", "selector":"track(Keep)", "dsl":"@track Keep | mute // human edits this"}
    ])));
    assert_eq!(independent["changed"], true, "{independent}");
    let current = rig.source();
    let applied = rig.call("merge-structural", "edit", proposed.clone());
    assert_eq!(applied["changed"], true, "{applied}");
    let merged = rig.source();
    assert!(merged.contains("@track Final // rename me\r\n"));
    assert!(merged.contains("@track Anchor\r\n@track Added\r\n@track Keep | mute"));
    assert!(!merged.contains("@track Old"));
    let removed = rig.call(
        "read-removed",
        "query",
        json!({"op":"declaration","selector":"track(Old)"}),
    );
    assert_eq!(removed["ok"], false, "{removed}");
    assert_eq!(
        declare("read-final", "track(Final)")["items"][0]["id"],
        rename["items"][0]["id"]
    );

    let stale = rig.call("changed-structural", "edit", proposed);
    assert_eq!(stale["tool_code"], "clip.stale", "{stale}");
    assert_eq!(rig.source(), merged);

    let now = declare("read-anchor-with-neighbor", "track(Anchor)");
    let pending = request(
        &now,
        json!([
            {"op":"insert", "after":"track(Anchor)", "dsl":"@track Concurrent",
                "declaration_base":now["insert_base"]}
        ]),
    );
    assert_eq!(
        rig.call(
            "undo-structural",
            "undo",
            json!({"expected_revision":rig.revision()})
        )["changed"],
        true
    );
    assert_eq!(rig.source(), current);
    let stale = rig.call("changed-gap", "edit", pending);
    assert_eq!(stale["tool_code"], "clip.stale", "{stale}");
    assert_eq!(rig.source(), current);
    assert_eq!(
        rig.call(
            "redo-structural",
            "redo",
            json!({"expected_revision":rig.revision()})
        )["changed"],
        true
    );
    assert_eq!(rig.source(), merged);

    drop(rig);
    assert_eq!(Rig::new(dir.path(), true, None).source(), merged);
}
