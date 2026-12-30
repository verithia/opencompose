use super::*;

const MUSIC: &str = r#"@0.5 [C4 E4] 1/4q v=80 // chord
    @0.5 G4 1/4q v=60 // independent
    @1q rest q // hold
    @1.5 D4 1/4q v=96
    @3 F4 1/4q v=64"#;

fn apply(rig: &Rig, label: &str, changes: Value) -> Value {
    let selector = "clip(line).instrument(voice).range(0q,4q)";
    let page = read(rig, &format!("read-{label}"), selector);
    let mut args = json!({"op":"transform_notes","selector":selector,
        "expected_revision":page["revision"],"document_start":page["document_start"],
        "expected_content_epoch":page["content_epoch"],"changes":changes});
    if let Some(base) = page.get("event_base") {
        args["event_base"] = base.clone();
    }
    rig.call(label, "edit", args)
}

fn fixture(dir: &tempfile::TempDir) -> Rig {
    fs::write(
        dir.path().join("Two voices Ω.ocp"),
        CLIPS.replace("@0 C4 q\n    @2 [E4 G4] h mf", MUSIC),
    )
    .unwrap();
    Rig::new(dir.path(), true, None)
}

#[test]
fn ordered_clock_edits_use_exact_gates_and_preserve_grouping() {
    let root = tempfile::tempdir().unwrap();
    let rig = fixture(&root);
    let before = rig.source();
    let r = apply(
        &rig,
        "clock",
        json!([
            {"op":"quantize","grid":"1q","strength_percent":100},
            {"op":"legato","gap":"1/4q"},
            {"op":"stretch_time","from":"2q","to":"1q","anchor":"1q"},
            {"op":"reverse_time","start":"0q","end":"4q"}
        ]),
    );
    assert_eq!(r["result"]["transform"]["changed_events"], 4, "{r}");
    let text = rig.source();
    for line in [
        "@2.625 [C4 E4] 3/8q v=80 // chord",
        "@2.625 G4 3/8q v=60 // independent",
        "@1q rest q // hold",
        "@2.125 D4 3/8q v=96",
        "@1.875 F4 1/8q v=64",
    ] {
        assert!(text.contains(line), "{text}");
    }
    assert_eq!(
        rig.call(
            "undo-clock",
            "undo",
            json!({"expected_revision":r["revision"]})
        )["ok"],
        true
    );
    assert_eq!(rig.source(), before);
    let half = apply(
        &rig,
        "partial",
        json!([{"op":"quantize","grid":"1q","strength_percent":50},{"op":"shift_time","amount":"-1/12q"}]),
    );
    assert_eq!(half["ok"], true, "{half}");
    assert!(rig.source().contains("@2/3q [C4 E4]"), "{}", rig.source());
}

#[test]
fn invalid_timing_never_publishes_a_preceding_edit() {
    let root = tempfile::tempdir().unwrap();
    let rig = fixture(&root);
    let before = rig.source();
    let revision = rig.revision();
    for (i, invalid) in [
        json!({"op":"shift_time","amount":"1q"}),
        json!({"op":"shift_time","amount":"-1q"}),
        json!({"op":"stretch_time","from":"0q","to":"1q","anchor":"0q"}),
        json!({"op":"quantize","grid":"1q","strength_percent":101}),
        json!({"op":"reverse_time","start":"0q","end":"3q"}),
        json!({"op":"legato","gap":"1q"}),
        json!({"op":"humanize","timing":"1s","velocity":0,"seed":5}),
    ]
    .into_iter()
    .enumerate()
    {
        let result = apply(
            &rig,
            &format!("bad-{i}"),
            json!([{"op":"reset_velocity"},invalid]),
        );
        assert_eq!(result["ok"], false, "{result}");
        assert_eq!(rig.source(), before);
        assert_eq!(rig.revision(), revision);
    }
}

#[test]
fn seeded_variation_keeps_chord_members_together_and_replays_the_written_delta() {
    let root = tempfile::tempdir().unwrap();
    let rig = fixture(&root);
    let before = rig.source();
    let variation = json!([{"op":"humanize","timing":"1/32q","velocity":7,"seed":123456}]);
    let first = apply(&rig, "jitter", variation.clone());
    assert_eq!(first["result"]["variation_seeds"], json!([123456]));
    assert_eq!(first["result"]["transform"]["changed_events"], 4, "{first}");
    let text = rig.source();
    assert!(
        text.contains("@59/120q [C4 E4] 1/4q v=84 // chord"),
        "{text}"
    );
    assert!(text.contains("@1q rest q // hold"));
    let undone = rig.call(
        "undo-jitter",
        "undo",
        json!({"expected_revision":first["revision"]}),
    );
    assert_eq!(rig.source(), before);
    let redone = rig.call(
        "redo-jitter",
        "redo",
        json!({"expected_revision":undone["revision"]}),
    );
    assert_eq!(rig.source(), text);
    rig.call(
        "undo-again",
        "undo",
        json!({"expected_revision":redone["revision"]}),
    );
    let second = apply(&rig, "jitter-again", variation);
    assert_eq!(second["ok"], true, "{second}");
    assert_eq!(rig.source(), text);
}

#[test]
fn nested_variations_report_seeds_in_order_and_validate_final_attacks() {
    let root = tempfile::tempdir().unwrap();
    let rig = fixture(&root);
    let selector = "clip(line).instrument(voice).range(0q,4q)";
    let page = read(&rig, "base", selector);
    let r = rig.call(
        "batch",
        "edit",
        json!({
            "op":"batch","selector":"project","document_start":page["document_start"],
            "expected_revision":page["revision"],"expected_content_epoch":page["content_epoch"],
            "changes":[{"op":"transform_notes","selector":selector,"changes":[
                {"op":"shift_time","amount":"4q"},
                {"op":"humanize","seed":32,"timing":"0q","velocity":8},
                {"op":"humanize","seed":0,"timing":"0q","velocity":5},
                {"op":"shift_time","amount":"-4q"}
            ]}]
        }),
    );
    assert_eq!(r["result"]["variation_seeds"], json!([32, 0]), "{r}");
    assert!(rig.source().contains("@0.5 [C4 E4]"));
}
