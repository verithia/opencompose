use super::*;

const PERF: &str = r#"@ocp "0.1.0"
@project "Handoff"
  tempo: 96
  time_signature: 3/4
@preset sound_1 | source: builtin, plugin: "builtin.open_synth"
@clip line | length: 4q
  - lead | preset: sound_1, ch: 2
    @0 cc64 127
    @1 C4 8th
    @2 C4 8th
    @3 cc64 0
  - pad | preset: sound_1, ch: 3
    @1 E4 q
@track intro
  clip: line [0 - 4]
@track reused
  clip: line [4 - 7], offset: 1q // keep
"#;

#[test]
fn interrupted_midi_export_cannot_publish_twice_after_reconnect() {
    let root = tempfile::tempdir().unwrap();
    fs::write(root.path().join("song.ocp"), PERF).unwrap();
    let mut rig = Rig::with_project(root.path(), true, None, "song.ocp");
    rig.as_desktop();
    let request = json!({"action":"invoke","id":"midi-once","calls":[{
        "tool":"midi_export_handoff",
        "args":{"expected_revision":rig.revision(),"options":{"scope":{"Track":1}}}
    }]});
    receipt::FAIL_ACK.set(true);
    assert_eq!(rig.send(request.clone())["code"], "indeterminate");
    let output = root.path().join("handoff");
    let published = fs::read(output.join("project.mid")).unwrap();
    assert!(published.starts_with(b"MThd"));
    let previous = rig.binding.clone();
    drop(rig);

    let mut reopened = Rig::with_project(root.path(), true, Some(previous.session), "song.ocp");
    reopened.as_desktop();
    assert_ne!(reopened.binding.host, previous.host);
    let recent = reopened.send(json!({"action":"recent"}));
    assert_eq!(
        recent["items"],
        json!([{
            "id":"midi-once","tools":["midi_export_handoff"],"state":"started"
        }])
    );
    assert_eq!(
        reopened.send(json!({"action":"progress","id":"midi-once"}))["code"],
        "indeterminate"
    );
    assert_eq!(reopened.send(request)["code"], "indeterminate");
    assert_eq!(fs::read_dir(&output).unwrap().count(), 1);
    assert_eq!(fs::read(output.join("project.mid")).unwrap(), published);
    assert_eq!(reopened.source(), PERF);
}

#[test]
fn clip_midi_handoff_respects_timeline_scope_revision_and_undo() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    fs::write(dir.join("song.ocp"), PERF).unwrap();
    let rig = Rig::with_project(dir, true, None, "song.ocp");
    let before = rig.source();
    let revision = rig.revision();
    let export = |id| {
        rig.call(
            id,
            "midi_export_handoff",
            json!({"expected_revision":revision,"options":{"scope":{"Track":1}}}),
        )
    };
    let reply = export("write");
    assert_eq!(reply["ok"], true, "{reply}");
    assert_eq!(reply["changed"], false);
    assert_eq!(reply["result"]["path"], "handoff/project.mid");
    let written = reply["result"]["report"]["written"].as_array().unwrap();
    assert_eq!(written.len(), 2);
    assert!(written.iter().all(|part| part["track"] == 1));
    assert_eq!(export("write")["result"]["path"], "handoff/project.mid");
    assert_eq!(fs::read_dir(dir.join("handoff")).unwrap().count(), 1);
    let path = dir.join("handoff/project.mid");
    let original = fs::read(&path).unwrap();
    let import = |id, path: &str| {
        rig.call(
            id,
            "midi_import_handoff",
            json!({"path":path,"expected_revision":revision}),
        )
    };
    assert_eq!(import("escape", "handoff/../song.mid")["ok"], false);
    let done = import("take", "handoff/project.mid");
    assert_eq!(done["changed"], true, "{done}");
    assert_eq!(done["result"]["summary"]["imported_parts"], 2);
    assert_eq!(done["result"]["summary"]["tracks"][0]["target_track"], 2);
    assert_eq!(done["result"]["summary"]["tracks"][1]["target_track"], 3);
    let after = rig.source();
    assert!(after.starts_with(&before));
    let doc = oc_dsl::authored::parse(&after).unwrap();
    assert_eq!(doc.tracks.len(), 4);
    assert_eq!(doc.presets.len(), 3);
    assert_eq!(doc.clock.tempo, Some(96.0));
    assert_eq!(export("stale")["ok"], false);
    assert_eq!(fs::read_dir(dir.join("handoff")).unwrap().count(), 1);
    assert_eq!(
        rig.call("undo", "undo", json!({"expected_revision":rig.revision()}))["ok"],
        true
    );
    assert_eq!(rig.source(), before);
    assert_eq!(
        rig.call("redo", "redo", json!({"expected_revision":rig.revision()}))["ok"],
        true
    );
    assert_eq!(rig.source(), after);
    assert_eq!(fs::read(&path).unwrap(), original);
    drop(rig);
    let blank = "@ocp \"0.1.0\"\n@project \"Fresh\"\n  tempo: 120 // tempo note\n";
    fs::write(dir.join("fresh.ocp"), blank).unwrap();
    let fresh = Rig::with_project(dir, true, None, "fresh.ocp");
    let import = fresh.call(
        "first",
        "midi_import_handoff",
        json!({"path":"handoff/project.mid","expected_revision":fresh.revision()}),
    );
    assert_eq!(import["ok"], true, "{import}");
    let source = fresh.source();
    let doc = oc_dsl::authored::parse(&source).unwrap();
    assert!(source.contains("// tempo note"));
    assert_eq!(doc.name.as_deref(), Some("Fresh"));
    assert_eq!(doc.clock.tempo, Some(96.0));
    assert_eq!(doc.clock.time_signature.unwrap().numerator, 3);
    assert_eq!(doc.tracks.len(), 2);
}
