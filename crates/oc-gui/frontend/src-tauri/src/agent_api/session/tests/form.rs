//! Form addresses share the declaration batch and history.
use super::*;

#[test]
fn form_read_edit_and_recover_on_the_installed_source() {
    let dir = tempfile::tempdir().unwrap();
    let original = concat!(
        "// opener\n@ocp \"0.1.0\"\n@project \"Dawn\"\n  tempo: 96\n    @1:1 115\n  time_signature: 4/4 // meter\n",
        "@section verse [1:1 - 5:1]\n@marker \"A, B\" @1:1 // first\n",
        "@track Elec\n  // retained\n@marker end @5:1\n"
    )
    .replace('\n', "\r\n");
    fs::write(dir.path().join("Song.ocp"), &original).unwrap();
    let rig = Rig::with_project(dir.path(), true, None, "Song.ocp");
    let read = rig.call("read", "query", json!({"op":"form","selector":"project"}));
    assert_eq!(read["ok"], true, "{read}");
    let r = &read["result"];
    assert_eq!(r["matched"], 4, "{r}");
    let bad = rig.call(
        "range",
        "query",
        json!({"op":"form","selector":"marker(end).range(0,1)"}),
    );
    assert_eq!(bad["ok"], false);
    let marker = &r["items"][2];
    assert_eq!(marker["selector"], r#"marker("A, B")"#);
    assert_eq!(marker["dsl"], r#"@marker "A, B" @1:1"#);
    let header = r["items"][0]["dsl"].as_str().unwrap();
    let edit = |id: &str, changes: Value| {
        rig.call(id, "edit", json!({
        "op":"batch","selector":"project","document_start":r["document_start"],
        "expected_revision":r["revision"],"expected_content_epoch":r["content_epoch"],"changes":changes
    }))
    };
    for (id, selector, dsl) in [
        ("masked", "header", header.replace("96", "88")),
        (
            "duplicate",
            "marker(end)",
            r#"@marker "A, B" @4:1"#.to_owned(),
        ),
        (
            "inject",
            "section(verse)",
            "@section part [1:1 - 4:1]\n@track Extra".to_owned(),
        ),
    ] {
        let res = edit(id, json!([{"op":"replace","selector":selector,"dsl":dsl}]));
        assert_eq!(res["ok"], false, "{res}");
        assert_eq!(rig.source(), original);
    }
    let res = edit(
        "exchange",
        json!([
            {"op":"replace","selector":"header","dsl":header.replace("115","121")},
            {"op":"replace","selector":"section(verse)","dsl":"@section bridge [2:1 - 6:1]"},
            {"op":"replace","selector":marker["selector"],"dsl":"@marker end @2:1"},
            {"op":"replace","selector":"marker(end)","dsl":"@marker \"A, B\" @6:1"}
        ]),
    );
    assert_eq!(res["ok"], true, "{res}");
    let expected = original
        .replace("115", "121")
        .replace("verse [1:1 - 5:1]", "bridge [2:1 - 6:1]")
        .replace("\"A, B\" @1:1", "end @2:1")
        .replace("end @5:1", "\"A, B\" @6:1");
    assert_eq!(rig.source(), expected);
    let got = rig.call(
        "one",
        "query",
        json!({"op":"form","selector":marker["selector"]}),
    );
    assert_eq!(
        got["result"]["items"][0]["dsl"], "@marker \"A, B\" @6:1",
        "{got}"
    );
    for (op, text) in [("undo", &original), ("redo", &expected)] {
        let res = rig.call(op, op, json!({"expected_revision":rig.revision()}));
        assert_eq!(res["ok"], true, "{res}");
        assert_eq!(&rig.source(), text);
    }
}
