use crate::agent_tools::clips::{Action, Candidate, ClipOperation, ProjectRevision};

fn operation(doc: &Candidate, action: Action, row: usize) -> ClipOperation {
    let track = &doc.document.project.tracks[row];
    let moving = matches!(action, Action::Move);
    ClipOperation {
        action,
        placement_id: track.placements[0].id.0,
        track_id: moving.then_some(track.id.0),
        start: moving.then(|| "3:1".into()),
        name: (!moving).then(|| "copy".into()),
        expected_revision: ProjectRevision(0),
        expected_content_epoch: None,
    }
}

#[test]
fn placement_comments_move_with_inline_notes_and_recovered_ordinals() {
    let source = r#"// top
@preset p | source: builtin
@track A // row A
    // phrase
    @clip "take [1]" [0 - 4], name: one // owned
        - hand | preset: p
            // note
            C4 q  // after
// row B
@track B
  @clip tail [0 - 1], name: two | length: q
    // tail annotation
"#
    .replace('\n', "\r\n");
    let doc = Candidate::parse(source.clone()).unwrap();
    let mut request = operation(&doc, Action::Move, 0);
    let first = request.track_id;
    request.track_id = Some(doc.document.project.tracks[1].id.0);
    let moved = request.stage(doc.document.project, &source).unwrap();
    assert!(moved.source.starts_with("// top\r\n@preset p | source: builtin\r\n@track A // row A\r\n// row B\r\n@track B\r\n  @clip tail [0 - 1], name: two | length: q\r\n    // tail annotation\r\n  // phrase\r\n  @clip \"take [1]\""));
    assert!(moved.source.contains("name: one // owned\r\n      - hand | preset: p\r\n          // note\r\n          C4 q  // after\r\n"));
    let mut back = operation(&moved, Action::Move, 1);
    back.track_id = first;
    back.placement_id = request.placement_id;
    let moved = back.stage(moved.document.project, &moved.source).unwrap();
    assert_eq!(
        moved.source.matches("//").count(),
        source.matches("//").count()
    );
    assert!(moved.source.find("// owned").unwrap() < moved.source.find("// row B").unwrap());
}

#[test]
fn placement_comments_survive_unique_sidechains_and_control_links() {
    let source = r#"@preset p | source: builtin
  effects:
    - compression: ratio=2:1
@clip song // shared
  - x | preset: p
    @2 A4 w // note
@track row
  clip: song [0 - 8], name: a, fade_in: q, fade_out: h // first
  clip: song [8 - 10], name: b // second
@control_link ctl | from: cc(1, 1)
  -> target: clip(song).x.mix.pan, formula: linear // target
@bus b | routes: [clip(song).x.out(main).fx1.sidechain1] // all
@bus c
  routes: [clip(song).x.out(main).fx1.sidechain1: {scope: placement(a)}] // scoped"#;
    let doc = Candidate::parse(source.into()).unwrap();
    let next = operation(&doc, Action::MakeUnique, 0)
        .stage(doc.document.project, source)
        .unwrap();
    for comment in [
        "shared", "note", "first", "second", "target", "all", "scoped",
    ] {
        assert_eq!(next.source.matches(&format!("// {comment}")).count(), 1);
    }
    assert!(
        next.source
            .contains("clip: copy [0 - 8], name: a, fade_in: q, fade_out: h // first")
    );
    assert!(
        next.source
            .contains("clip: song [8 - 10], name: b // second")
    );
    assert!(
        next.source
            .contains("formula: linear // target\n  -> target: clip(copy).x.mix.pan")
    );
    assert_eq!(
        next.source
            .matches("clip(copy).x.out(main).fx1.sidechain1")
            .count(),
        2
    );
    assert_eq!(next.document.project.controls.links[0].targets.len(), 2);
}

#[test]
fn placement_mute_ignores_quoted_flags_and_preserves_an_inline_definition() {
    let source = r#"@track A
  @clip pad [0 - 4], name: "mute, mute | test", mute, x2 | length: q // mute
  @clip tail [8 - 9] | length: q"#
        .replace('\n', "\r\n");
    let doc = Candidate::parse(source.clone()).unwrap();
    let mut request = operation(&doc, Action::Unmute, 0);
    request.name = None;
    let next = request.stage(doc.document.project, &source).unwrap();
    assert_eq!(next.source, source.replace(", mute, x2", ", x2"));
    assert!(!next.document.project.tracks[0].placements[0].muted);
    request.action = Action::Mute;
    let muted = request.stage(next.document.project, &next.source).unwrap();
    assert_eq!(muted.source, source.replace(", mute, x2", ", x2, mute"));
    let row = &muted.document.project.tracks[0];
    assert!(row.placements[0].muted);
    assert!(!row.placements[1].muted);
    assert!(!row.muted);
    request.start = Some("3:1".into());
    assert!(
        request
            .stage(muted.document.project, &muted.source)
            .is_err()
    );
}
