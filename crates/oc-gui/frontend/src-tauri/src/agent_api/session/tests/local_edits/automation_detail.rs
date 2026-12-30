//! Exercise point neighborhoods and direct receiver queries through the session.
use super::*;

const SOURCE: &str = r#"@ocp "0.1.0"
@project
  tempo: 120
@preset p | source: builtin, plugin: "builtin.open_synth"
@bus room
  effects:
    - duck | compression: ratio=4:1
@bus key | routes: [bus(room).fx(duck).sidechain1]
@bus unrelated | routes: []
@clip song | length: 8q
  - voice | preset: p, routes: [room: {level: -3dB, tap: pre, name: direct}, room: {level: -6dB, name: parallel}]
    @0q C4 q
@clip other | length: 8q
  - voice | preset: p, routes: [unrelated]
    @0q D4 q
@clip sweep | automation: bus(room).vol, hold, length: 4q
  @0q 25% // lead-in
  @1q 50% // movable
  @2q 100% // following
@clip inherited | automation: preset(p).filter.cutoff, hold, length: 4q
  @0q 220Hz
  @2q 660Hz
@clip local | automation: clip(song).voice.filter.cutoff, hold, length: 4q
  @0q 880Hz
  @2q 1760Hz
@track Controls
  clip: sweep [0q - 4q], name: sweep_writer
  clip: inherited [0q - 4q], name: inherited_writer
  clip: local [0q - 4q], name: local_writer
@track Parts
  clip: song [0q - 8q], name: primary
  clip: other [0q - 8q], name: secondary
"#;

fn rig() -> (tempfile::TempDir, Rig) {
    let dir = tempfile::tempdir().unwrap();
    fs::write(dir.path().join("Two voices Ω.ocp"), SOURCE).unwrap();
    let rig = Rig::new(dir.path(), true, None);
    (dir, rig)
}

#[test]
fn point_motion_and_shape_use_one_checked_edit_and_report_neighbors() {
    let (_dir, rig) = rig();
    let selector = "clip(sweep).range(1q,2q)";
    let page = read(&rig, "point", selector);
    let all = read(&rig, "neighbors", "clip(sweep)");
    let id = &page["items"][0]["point_id"];
    let previous = &all["items"][0]["point_id"];
    let args = |changes| {
        json!({
            "op":"transform_points", "selector":selector, "changes":changes,
            "document_start":page["document_start"], "expected_revision":page["revision"],
            "expected_content_epoch":page["content_epoch"], "event_base":page["event_base"],
        })
    };
    let outside = rig.call(
        "outside",
        "edit",
        args(json!([{"op":"move","point_id":id,"position":"2q"}])),
    );
    assert_eq!(outside["tool_code"], "clip.scope", "{outside}");
    let mut crossing = args(json!([{"op":"move","point_id":id,"position":"5/2q"}]));
    crossing["selector"] = json!("clip(sweep).range(1q,3q)");
    crossing["event_base"] = Value::Null;
    let crossing = rig.call("crossing", "edit", crossing);
    assert_eq!(crossing["ok"], false, "{crossing}");
    let wrong = rig.call(
        "wrong",
        "edit",
        args(json!([{"op":"set_curve","point_id":previous,"shape":{"curve":"smooth"}}])),
    );
    assert_eq!(wrong["tool_code"], "clip.target", "{wrong}");
    let malformed = rig.call(
        "bezier",
        "edit",
        args(json!([{"op":"set_curve","point_id":id,"shape":{"bezier":[0,2,0.7,1]}}])),
    );
    assert_eq!(malformed["tool_code"], "clip.curve", "{malformed}");
    let mismatched = rig.call(
        "mismatched-shape",
        "edit",
        args(json!([{"op":"set_curve","point_id":id,"shape":{"curve":"linear","tension":0.5}}])),
    );
    assert_eq!(mismatched["tool_code"], "clip.curve", "{mismatched}");
    assert_eq!(rig.source(), SOURCE);
    let changed = rig.call(
        "commit",
        "edit",
        args(json!([
            {"op":"move","point_id":id,"position":"3/2q"},
            {"op":"set_curve","point_id":id,"shape":{"curve":"smooth","tension":0.5}},
        ])),
    );
    assert_eq!(changed["changed"], true, "{changed}");
    let transform = &changed["result"]["transform"];
    assert_eq!(transform["changed_points"], 1);
    let entry = &transform["point_neighborhoods"][0];
    assert_eq!(entry["before"]["previous"]["point_id"], *previous);
    assert_eq!(entry["before"]["next"], entry["after"]["next"]);
    assert_eq!(entry["before"]["previous"], entry["after"]["previous"]);
    assert_eq!(entry["after"]["point"]["shape"]["curve"], "smooth");
    let changed = read(&rig, "point-after", selector);
    assert_eq!(changed["items"][0]["start_q"], "3/2");
    assert_eq!(
        changed["items"][0]["neighbors"]["previous"]["point_id"],
        *previous
    );
    let source = rig.source();
    assert!(
        source.contains("50% curve=smooth tension=0.5 // movable"),
        "{source}"
    );
    assert!(source.contains("  @0q 25% // lead-in\n"));
    assert!(source.contains("  @2q 100% // following\n"));
    assert_eq!(
        rig.call("undo", "undo", json!({"expected_revision":rig.revision()}))["ok"],
        true
    );
    assert_eq!(rig.source(), SOURCE);
}

#[test]
fn effective_queries_follow_inheritance_and_read_held_targets() {
    let (_dir, rig) = rig();
    let query = |id, selector, at| {
        let reply = rig.call(
            id,
            "query",
            json!({"op":"effective_automation","selector":selector,"at":at}),
        );
        assert_eq!(reply["ok"], true, "{reply}");
        reply["result"].clone()
    };
    let beginning = query("bus-beginning", "bus(room)", "1:2");
    assert_eq!(beginning["at_q"], "1");
    assert_eq!(beginning["matched"], 1);
    assert_eq!(
        beginning["items"][0]["target_value"]["domain"],
        "linear_gain"
    );
    assert!(
        (beginning["items"][0]["target_value"]["value"]
            .as_f64()
            .unwrap()
            - 0.5)
            .abs()
            < 1e-6
    );
    let held = query("held", "bus(room)", "5q");
    assert_eq!(
        held["items"][0]["placement_id"],
        beginning["items"][0]["placement_id"]
    );
    assert_eq!(held["items"][0]["target_value"]["value"], 1.0);
    assert_eq!(query("unrelated", "bus(unrelated)", "1q")["matched"], 0);
    let primary = query("local", "placement(primary).instrument(voice)", "1q");
    let secondary = query("inherited", "placement(secondary).instrument(voice)", "1q");
    assert_eq!(primary["matched"], 1, "{primary}");
    assert_eq!(secondary["matched"], 1, "{secondary}");
    assert_eq!(
        primary["items"][0]["target"],
        "clip(song).voice.filter.cutoff"
    );
    assert_eq!(secondary["items"][0]["target"], "preset(p).filter.cutoff");
    assert_eq!(
        secondary["items"][0]["target_value"]["domain"],
        "normalized"
    );
    assert_ne!(
        primary["items"][0]["target_value"]["value"],
        secondary["items"][0]["target_value"]["value"]
    );
    let out_of_scope = rig.call(
        "range",
        "query",
        json!({"op":"effective_automation","selector":"bus(room).range(0q,2q)","at":"1q"}),
    );
    assert_eq!(
        out_of_scope["tool_code"], "clip.selector_unsupported",
        "{out_of_scope}"
    );
}

#[test]
fn incoming_routes_keep_parallel_sends_and_detectors_on_the_requested_receiver() {
    let (_dir, rig) = rig();
    let query = |id, args| {
        let reply = rig.call(id, "query", args);
        assert_eq!(reply["ok"], true, "{reply}");
        reply["result"].clone()
    };
    let first = query(
        "room",
        json!({"op":"incoming_routes","selector":"bus(room)","limit":1}),
    );
    assert_eq!(first["matched"], 3, "{first}");
    assert_eq!(first["items"][0]["source"]["kind"], "bus");
    assert_eq!(first["items"][0]["detector"]["input"], 1);
    let mut next = json!({"op":"incoming_routes","selector":"bus(room)","limit":2,
        "cursor":first["next_cursor"],"offset":first["next_offset"],"document_start":first["document_start"],
        "expected_revision":first["revision"],"expected_content_epoch":first["content_epoch"]});
    let sends = query("sends", next.clone());
    assert_eq!(sends["items"][0]["name"], "direct");
    assert_eq!(sends["items"][0]["level"], "-3dB");
    assert_eq!(sends["items"][1]["name"], "parallel");
    assert_ne!(sends["items"][0]["index"], sends["items"][1]["index"]);
    assert!(sends["next_offset"].is_null());
    next["selector"] = json!("bus(unrelated)");
    let rejected = rig.call("cursor-scope", "query", next);
    assert_eq!(rejected["tool_code"], "clip.cursor", "{rejected}");
    let other = query(
        "other",
        json!({"op":"incoming_routes","selector":"bus(unrelated)"}),
    );
    assert_eq!(other["matched"], 1);
    assert_ne!(
        other["items"][0]["source"]["placement_id"],
        sends["items"][0]["source"]["placement_id"]
    );
}
