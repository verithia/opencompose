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
fn placement_move_to_its_own_position_is_unchanged_with_and_without_an_index() {
    use super::PlacementEdit;

    let source =
        "@clip line | length: 4q\n@track Keys\n  clip: line [1:1 - 2:1], name: intro // keep\n";
    let doc = Candidate::parse(source.to_owned()).unwrap();
    let mut request = operation(&doc, Action::Move, 0);
    for start in ["1:1", "0"] {
        request.start = Some(start.into());
        for session in [doc.document.session.as_ref(), None] {
            let project = doc.document.project.clone();
            let probe = oc_dsl::probe::scope();
            assert!(matches!(
                request
                    .stage_in_session(project, session, doc.source.as_str())
                    .unwrap(),
                PlacementEdit::Unchanged(_)
            ));
            if session.is_some() {
                assert_eq!(probe.counts().parses, 0);
                assert_eq!(probe.counts().validations, 0);
                assert_eq!(probe.counts().lowerings, 0);
            }
        }
    }
}

#[test]
fn trim_preserves_the_loop_window_until_a_partial_final_pass_is_all_that_remains() {
    let source = r#"@preset p | source: builtin
@clip beat | length: 8q
  - x | preset: p
    @0 C4 q // note

@clip tail | length: q

@track row
  clip: beat [4 - 8], x3, name: "tap, x2", offset: q // head
  clip: tail [20 - 24] // tail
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
            .contains("name: \"tap, x2\", offset: 3/2q // head\r\n")
    );
    assert!(next.source.contains("C4 q // note\r\n"));
}

#[test]
fn trim_unlooped_placement_holds_the_opposite_boundary_and_offsets_the_start() {
    let source =
        "@clip beat | length: 8q\n\n@track row\n  clip: beat [4 - 8], name: pick // marker\n";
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
        next.source.contains("name: pick, offset: q // marker")
            || next.source.contains("name: pick, offset: 1q // marker")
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
fn placement_comments_move_without_touching_definition_notes() {
    let source = r#"// top
@preset p | source: builtin
@clip "take [1]"
    - hand | preset: p
        // note
        @0 C4 q  // after

@clip tail | length: q

@track A // row A
    // phrase
    clip: "take [1]" [0 - 4], name: one // owned
// row B
@track B
  clip: tail [0 - 1], name: two
    // tail annotation
"#
    .replace('\n', "\r\n");
    let doc = Candidate::parse(source.clone()).unwrap();
    let mut request = operation(&doc, Action::Move, 0);
    let first = request.track_id;
    request.track_id = Some(doc.document.project.tracks[1].id.0);
    let moved = request.stage(doc.document.project, &source).unwrap();
    let (definitions, _) = source.split_once("@track A").unwrap();
    assert!(moved.source.starts_with(definitions));
    assert!(
        moved
            .source
            .contains("  // phrase\r\n  clip: \"take [1]\" ")
    );
    assert!(moved.source.contains("name: one // owned\r\n"));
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
    for comment in ["shared", "note"] {
        assert_eq!(next.source.matches(&format!("// {comment}")).count(), 2);
    }
    for comment in ["first", "second", "target", "all", "scoped"] {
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
fn placement_mute_ignores_quoted_flags_and_preserves_the_definition() {
    let source = r#"@preset p | source: builtin
@clip pad | length: q
  - keys | preset: p
    @0 C4 q // nested note

@clip tail | length: q

@track A
  clip: pad [0 - 4], name: "mute, mute | test", mute, x2 // mute
  clip: tail [8 - 9]"#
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
fn placement_headers_use_source_ordinals_and_keep_reassigned_session_ids() {
    use oc_dsl::authored::PlacementId;

    let source = "@clip first | length: q\n@clip second | length: h\n@track A\n  clip: first [0 - 1]\n  clip: second [1 - 3] // take\n@track B\n";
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
            .contains("clip: first [0 - 1]\n@track B\n  clip: second")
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
    assert!(next.source.ends_with(" // take\n"));
}

#[test]
fn split_and_duplicate_placement_operations_stage_valid_authored_documents() {
    let source = "@project \"Edit\"\n  tempo: 120\n@preset p | source: builtin, plugin: \"builtin.open_synth\"\n@clip riff\n  - v | preset: p\n    @0 C4 h\n    @2 E4 h\n@track Lead\n  clip: riff [0 - 4]\n";
    let doc = Candidate::parse(source.to_owned()).unwrap();

    // Split at 2q produces two contiguous placements [0 - 2] and [2 - 4].
    let mut split = operation(&doc, Action::Split, 0);
    split.position = Some("2q".into());
    let after_split = split
        .stage_in_session(
            doc.document.project.clone(),
            doc.document.session.as_ref(),
            &doc.source,
        )
        .expect("split placement")
        .into_candidate();
    let (owner, ranges) = after_split
        .document
        .local_edit_from(&doc.document)
        .expect("split must only refresh the track");
    assert_eq!(owner, oc_dsl::authored::EditOwner::Track(0));
    assert!(
        ranges
            .iter()
            .all(|(range, _)| range.start >= source.find("  clip:").unwrap())
    );
    assert_eq!(after_split.document.project.tracks[0].placements.len(), 2);

    // Duplicate the original placement (defaults to its 4q span -> places copy at [4 - 8]).
    let dup = operation(&doc, Action::Duplicate, 0);
    let after_dup = dup
        .stage(doc.document.project, &doc.source)
        .expect("duplicate placement");
    assert_eq!(after_dup.document.project.tracks[0].placements.len(), 2);
}

#[test]
fn duplicate_advances_by_the_complete_exact_window_and_keeps_the_source() {
    for (period, suffix, expected) in [
        ("1/64q", "", Rational::new(1, 64).unwrap()),
        ("1/7q", ", x3", Rational::new(3, 7).unwrap()),
        ("2", ", loop: 5/2q", Rational::new(5, 2).unwrap()),
        ("2", ", loop: 1.75s", Rational::new(7, 2).unwrap()),
    ] {
        let source = format!(
            "// Keep Ω\r\n@project \"Song\"\r\n  tempo: 120\r\n@clip c | length: 2q\r\n@track t\r\n  clip: c [0 - {period}]{suffix} // anchor\r\n  clip: c [16 - 18] // tail"
        );
        let doc = Candidate::parse(source.clone()).unwrap();
        let mut req = operation(&doc, Action::Duplicate, 0);
        let run = |req: &ClipOperation| {
            req.stage_in_session(
                doc.document.project.clone(),
                doc.document.session.as_ref(),
                &source,
            )
            .map(|edit| edit.into_candidate())
        };
        let copy = run(&req).unwrap();
        let (owner, ranges) = copy
            .document
            .local_edit_from(&doc.document)
            .expect("copy must only refresh the track");
        assert_eq!(owner, oc_dsl::authored::EditOwner::Track(0));
        assert_eq!(ranges.len(), 1);
        assert_eq!(ranges[0].0, source.len()..source.len());
        assert!(copy.source.starts_with(&format!("{source}\r\n  clip: c [")));
        assert!(!copy.source.ends_with('\n'));
        let project = &copy.document.project;
        let placements = &project.tracks[0].placements;
        assert_eq!(placements.len(), 3);
        assert_eq!(
            project.placement_window(&placements[2]).unwrap().0,
            expected
        );
        assert_eq!(
            copy.source,
            req.stage(doc.document.project.clone(), &source)
                .unwrap()
                .source
        );
        req.delta_quarters = Some(1.0 / 7.0);
        let shifted = run(&req).unwrap();
        let project = &shifted.document.project;
        assert_eq!(
            project
                .placement_window(&project.tracks[0].placements[2])
                .unwrap()
                .0,
            Rational::new(1, 7).unwrap()
        );
        req.action = Action::Mute;
        assert_eq!(run(&req).unwrap_err().code, "clip.arguments");
    }
}

#[test]
fn split_second_pass_and_make_unique_keep_local_source_and_window() {
    let source = concat!(
        "@preset keys | source: builtin\r\n",
        "@clip line | length: 16q\r\n",
        "  - voice | preset: keys, routes: [master, bus(room): -18dB]\r\n",
        "    @0q [C4 E4] q v=80 // chord\r\n",
        "    @8q G4 q v=80 // outside\r\n",
        "  // tail\r\n",
        "@track row\r\n",
        "  clip: line [1:1 - 5:1], name: a, x2 // repeat\r\n",
        "@bus room",
    );
    let doc = Candidate::parse(source.into()).unwrap();
    let mut split = operation(&doc, Action::Split, 0);
    split.position = Some("5:1".into());
    let halves = split.stage(doc.document.project, source).unwrap();
    let second = &halves.document.project.tracks[0].placements[1];
    assert!(second.loop_length.is_none());
    let mut copy = operation(&halves, Action::MakeUnique, 0);
    copy.placement_id = second.id.0;
    let copied = copy.stage(halves.document.project, &halves.source).unwrap();
    let body = source
        .split_once("@clip line")
        .unwrap()
        .1
        .split_once("@track")
        .unwrap()
        .0;
    assert!(
        copied
            .source
            .ends_with(&format!("@clip copy{}", body.trim_end()))
    );
    assert_eq!(copied.source.matches("// repeat").count(), 1);
    assert_eq!(copied.source.matches("// outside").count(), 2);
}
