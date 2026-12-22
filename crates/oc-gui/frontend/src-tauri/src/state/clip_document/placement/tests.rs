use super::Candidate;
use crate::{
    commands::clip_operation::{Action, ClipOperation, Edge},
    tool_registry::arguments::ProjectRevision,
};
use oc_dsl::{
    authored::{ClipOffset, PlaybackLength},
    position::Position,
    units::Rational,
};

fn operation(doc: &Candidate, action: Action, row: usize) -> ClipOperation {
    let track = &doc.document.project.tracks[row];
    let moving = matches!(action, Action::Move);
    let copying = matches!(action, Action::MakeUnique);
    ClipOperation {
        action,
        placement_id: track.placements[0].id.0,
        track_id: moving.then_some(track.id.0),
        start: moving.then(|| "3:1".into()),
        edge: None,
        position: None,
        name: copying.then(|| "copy".into()),
        delta_quarters: None,
        expected_revision: ProjectRevision(0),
        expected_content_epoch: None,
    }
}

#[test]
fn trim_preserves_the_loop_window_until_a_partial_final_pass_is_all_that_remains() {
    let source = r#"@preset p | source: builtin
@track row
  @clip beat [4 - 8], x3, name: "tap, x2", offset: q | length: 8q // head
    - x | preset: p
      C4 q // note
  @clip tail [20 - 24] | length: q // tail
"#
    .replace('\n', "\r\n");
    let doc = Candidate::parse(source.clone()).unwrap();
    let old = doc.document.project.tracks[0].placements.clone();
    let mut request = operation(&doc, Action::Trim, 0);
    request.edge = Some(Edge::End);
    request.position = Some("13".into());
    let next = request.stage(doc.document.project, &source).unwrap();
    let after = &next.document.project.tracks[0].placements;
    let q = Rational::from_i128;
    assert_eq!(after[0].id, old[0].id);
    assert_eq!(after[0].pass, old[0].pass);
    assert_eq!(after[0].offset, old[0].offset);
    assert_eq!(after[0].loop_length, Some(PlaybackLength::Quarters(q(9))));
    assert_eq!(after[1], old[1]);
    assert_eq!(next.source, source.replace(", x3,", ", loop: 9q,"));

    request.edge = Some(Edge::Start);
    request.position = Some("5".into());
    assert_eq!(
        request
            .stage(next.document.project.clone(), &next.source)
            .unwrap_err()
            .code,
        "clip.operation"
    );
    request.position = Some("8".into());
    let next = request.stage(next.document.project, &next.source).unwrap();
    let moved = &next.document.project.tracks[0].placements[0];
    assert_eq!(moved.pass.start, Position::from_quarters(q(8)));
    assert_eq!(moved.pass.end, Position::from_quarters(q(12)));
    assert_eq!(moved.loop_length, Some(PlaybackLength::Quarters(q(5))));
    assert_eq!(moved.offset, old[0].offset);

    request.position = Some("25/2q".into());
    let next = request.stage(next.document.project, &next.source).unwrap();
    let last = &next.document.project.tracks[0].placements[0];
    assert_eq!(last.id, old[0].id);
    assert_eq!(last.pass.end, Position::from_quarters(q(13)));
    assert_eq!(last.loop_length, None);
    assert_eq!(
        last.offset,
        Some(ClipOffset::Quarters(Rational::new(3, 2).unwrap()))
    );
    assert!(
        next.source
            .contains("name: \"tap, x2\", offset: 3/2q | length: 8q // head\r\n")
    );
    assert!(next.source.contains("C4 q // note\r\n"));
}

#[test]
fn trim_unlooped_placement_holds_the_opposite_boundary_and_offsets_the_start() {
    let source = "@track row\n  @clip beat [4 - 8], name: pick | length: 8q // marker\n";
    let doc = Candidate::parse(source.into()).unwrap();
    let mut request = operation(&doc, Action::Trim, 0);
    request.edge = Some(Edge::Start);
    request.position = Some("5".into());
    let next = request.stage(doc.document.project, source).unwrap();
    let q = |n| Position::from_quarters(Rational::from_i128(n));
    let trimmed = &next.document.project.tracks[0].placements[0];
    assert_eq!(trimmed.pass.start, q(5));
    assert_eq!(trimmed.pass.end, q(8));
    assert_eq!(
        trimmed.offset,
        Some(ClipOffset::Quarters(Rational::from_i128(1)))
    );
    assert!(
        next.source
            .contains("name: pick, offset: q | length: 8q // marker")
            || next
                .source
                .contains("name: pick, offset: 1q | length: 8q // marker")
    );

    request.edge = Some(Edge::End);
    request.position = Some("7".into());
    let next = request.stage(next.document.project, &next.source).unwrap();
    let trimmed = &next.document.project.tracks[0].placements[0];
    assert_eq!(trimmed.pass.start, q(5));
    assert_eq!(trimmed.pass.end, q(7));
    assert_eq!(
        trimmed.offset,
        Some(ClipOffset::Quarters(Rational::from_i128(1)))
    );

    request.position = Some("5".into());
    assert!(request.stage(next.document.project, &next.source).is_err());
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
    let source = r#"@preset p | source: builtin
@track A
  @clip pad [0 - 4], name: "mute, mute | test", mute, x2 | length: q // mute
    - keys | preset: p
      C4 q // nested note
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
    let unchanged = request
        .stage(muted.document.project.clone(), &muted.source)
        .unwrap();
    assert_eq!(unchanged.source, muted.source);
    assert_eq!(
        unchanged.document.project.revision,
        muted.document.project.revision
    );
    request.start = Some("3:1".into());
    assert!(
        request
            .stage(muted.document.project, &muted.source)
            .is_err()
    );
}

#[test]
fn alias_headers_use_source_ordinals_and_keep_reassigned_session_ids() {
    use oc_dsl::authored::PlacementId;

    let source = "@track A\n  @pattern first [0 - 1] | length: q\n  @phrase second [1 - 3] | length: h // take\n@track B\n";
    let mut doc = Candidate::parse(source.to_owned()).unwrap();
    let id = PlacementId(doc.document.project.checked_last_id().unwrap() + 10);
    doc.document.project.tracks[0].make_mut().placements[1].id = id;
    let mut request = operation(&doc, Action::Move, 0);
    request.placement_id = id.0;
    request.track_id = Some(doc.document.project.tracks[1].id.0);
    request.start = Some("4q".into());
    let moved = request.stage(doc.document.project, source).unwrap();
    assert!(
        moved
            .source
            .contains("@pattern first [0 - 1] | length: q\n@track B\n  @phrase second")
    );
    assert_eq!(moved.document.project.tracks[1].placements[0].id, id);
    let mut trim = operation(&moved, Action::Trim, 1);
    trim.edge = Some(Edge::End);
    trim.position = Some("5q".into());
    let next = trim.stage(moved.document.project, &moved.source).unwrap();
    let item = &next.document.project.tracks[1].placements[0];
    assert_eq!(item.id, id);
    assert_eq!(
        item.pass.end,
        Position::from_quarters(Rational::from_i128(5))
    );
    assert!(next.source.ends_with("| length: h // take\n"));
}

#[test]
fn split_and_duplicate_placement_operations_stage_valid_authored_documents() {
    let source = "@project \"Edit\"\n  tempo: 120\n@preset p | source: builtin, plugin: \"builtin.open_synth\"\n@clip riff\n  - v | preset: p\n    C4 h\n    E4 h\n@track Lead\n  clip: riff [0 - 4]\n";
    let doc = Candidate::parse(source.to_owned()).unwrap();

    // Split at 2q produces two contiguous placements [0 - 2] and [2 - 4].
    let mut split = operation(&doc, Action::Split, 0);
    split.position = Some("2q".into());
    let after_split = split
        .stage(doc.document.project.clone(), &doc.source)
        .expect("split placement");
    assert_eq!(after_split.document.project.tracks[0].placements.len(), 2);

    // Duplicate the original placement (defaults to its 4q span -> places copy at [4 - 8]).
    let dup = operation(&doc, Action::Duplicate, 0);
    let after_dup = dup
        .stage(doc.document.project, &doc.source)
        .expect("duplicate placement");
    assert_eq!(after_dup.document.project.tracks[0].placements.len(), 2);
}
