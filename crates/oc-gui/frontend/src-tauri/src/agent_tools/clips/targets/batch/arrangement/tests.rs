use super::*;
use oc_dsl::{
    position::Position,
    units::{ExactDecimal, Rational},
};

fn stage_json(before: &Candidate, changes: serde_json::Value) -> Result<Batch, Issue> {
    let ops: Vec<DeclarationChange> = serde_json::from_value(changes).unwrap();
    super::super::declarations(&before.document, &before.source, &ops, None)
}

#[test]
fn exact_arrangement_mixed_clips_keep_source_and_follow_destination_clock() {
    let source = r#"@project
  tempo: 120 // tempo
    @18:1 90
    @19:1 120
  time_signature: 4/4
    @18:1 3/4
    @19:1 4/4
@section chorus [17:1 - 19:1]
@preset synth | source: builtin, plugin: "builtin.open_synth"
@clip line | length: 12q
  - lead | preset: synth
    @0q C4 12q // held across both cuts
@clip audio | sample: "sample.wav"
@clip lane | automation: master.vol, length: 10q
  @0q -12dB
  @5q -6dB
  @10q -9dB
@track Music
  clip: line [16:4 - 19:3], name: keys // retain note placement
@track Samples
  clip: audio [16:4 - 19:3], name: tone, offset: 0.25s // retain sample
@track Control
  clip: lane [16:4 - 19:3], name: curve // retain automation
"#
    .replace('\n', "\r\n");
    let before = Candidate::parse(source).unwrap();
    let batch = stage_json(
        &before,
        serde_json::json!([{
            "op":"duplicate_range", "selector":"project.section(chorus)", "at":"49:1"
        }]),
    )
    .unwrap();
    assert_eq!(batch.created_total, 3);
    let next = batch.candidate.unwrap();
    assert!(
        next.document.playback_gap.is_none(),
        "{:?}",
        next.document.playback_gap
    );
    assert!(
        next.warnings
            .iter()
            .any(|w| w.code == "clip.arrangement_clock" && w.message.contains("3.500000 seconds"))
    );
    assert!(
        next.warnings
            .iter()
            .any(|w| w.code == "clip.arrangement_cut")
    );
    let p = &next.document.project;
    let clock = p.prepared_clock().unwrap();
    let at = |bar, beat| {
        clock
            .project_position(&Position::new(bar, beat, 0))
            .unwrap()
    };
    for (i, row) in p.tracks.iter().enumerate() {
        assert_eq!(
            row.placements[0],
            before.document.project.tracks[i].placements[0]
        );
        assert_eq!(
            clock.placement_window(&row.placements[1]),
            Some((at(49, 1), at(50, 4)))
        );
        assert_eq!(row.placements[0].content, row.placements[1].content);
    }
    assert_eq!(
        p.tracks[1].placements[1].offset,
        Some(authored::ClipOffset::Seconds(
            ExactDecimal::parse_decimal("0.75").unwrap()
        ))
    );
    assert_eq!(
        p.tracks[2].placements[1].offset,
        Some(authored::ClipOffset::Quarters(Rational::from_i128(1)))
    );
    assert_eq!(p.clock, before.document.project.clock);
    assert_eq!(p.sections, before.document.project.sections);
    assert!(next.source.contains("// tempo\r\n"));
    assert!(next.source.contains("// retain note placement\r\n"));
    assert!(next.source.contains("// retain sample\r\n"));
    assert!(next.source.contains("// retain automation\r\n"));
    assert!(!next.source.replace("\r\n", "").contains('\n'));
    let reopened = Candidate::parse(next.source.to_string()).unwrap();
    assert_eq!(
        authored::serialize(&reopened.document.project),
        authored::serialize(p)
    );
}

#[test]
fn exact_arrangement_scoped_transfers_move_comments_and_duplicate_groups() {
    let source = concat!(
        "@clip Line | length: 6q\n",
        "@track A\n  // follow A\n  clip: Line [2q - 4q], name: original // follow\n",
        "@track B\n  clip: Line [5q - 6q], name: neighbor\n",
        "@group kept | members: [original, neighbor], link: [move, duplicate] // group\n"
    );
    let before = Candidate::parse(source.into()).unwrap();
    let blocked = stage_json(
        &before,
        serde_json::json!([{
            "op":"move_range", "selector":"track(A).range(2q,4q)", "to_track":"track(B)", "at":"12q"
        }]),
    );
    assert!(matches!(blocked, Err(issue) if issue.code == "clip.arrangement_dependency"));
    let next = stage_json(&before, serde_json::json!([
        {"op":"move_range", "selector":"track(A).range(2q,4q)", "to_track":"track(B)", "at":"12q"},
        {"op":"move_range", "selector":"track(B).range(5q,6q)", "at":"15q"}
    ])).unwrap().candidate.unwrap();
    let p = &next.document.project;
    assert_eq!(p.placement_groups, before.document.project.placement_groups);
    assert!(p.tracks[0].placements.is_empty());
    assert_eq!(
        p.tracks[1].placements[1].id,
        before.document.project.tracks[0].placements[0].id
    );
    assert!(
        next.source
            .split("@track B")
            .nth(1)
            .unwrap()
            .contains("  // follow A\n  clip: Line [12 - 14], name: original // follow"),
        "{}",
        next.source
    );
    let duplicate = stage_json(
        &next,
        serde_json::json!([{
            "op":"duplicate_range", "selector":"track(B).range(12q,16q)", "at":"22q"
        }]),
    )
    .unwrap()
    .candidate
    .unwrap();
    assert_eq!(duplicate.document.project.placement_groups.len(), 2);
    assert!(duplicate.source.contains("// group"));
}

#[test]
fn exact_arrangement_clock_splice_changes_the_header_and_keeps_comments() {
    let source = concat!(
        "@project Clock // title\n",
        "  tempo: 120\n    @2:1 90 // modulation\n    @3:1 120\n",
        "  time_signature: 4/4\n    @2:1 3/4\n    @3:1 4/4\n",
        "@clip Line | length: 8q // clip\n",
        "@track A\n  clip: Line [4:1 - 6:1], name: original // crossing\n"
    );
    let before = Candidate::parse(source.into()).unwrap();
    let next = stage_json(&before, serde_json::json!([{
        "op":"insert_bars", "selector":"project.range(1:1,3:1)", "at":"5:1", "carry_clock":true, "make_unique":true
    }])).unwrap().candidate.unwrap();
    assert!(
        next.document.playback_gap.is_none(),
        "{:?}",
        next.document.playback_gap
    );
    let p = &next.document.project;
    let clock = p.prepared_clock().unwrap();
    let at = |bar| clock.project_position(&Position::new(bar, 1, 0)).unwrap();
    assert_eq!(p.tracks[0].placements.len(), 2);
    assert_eq!(
        clock.placement_window(&p.tracks[0].placements[0]),
        Some((at(4), at(5)))
    );
    assert_eq!(
        clock.placement_window(&p.tracks[0].placements[1]),
        Some((at(7), at(8)))
    );
    assert_eq!(
        clock.seconds_at(at(7)).unwrap() - clock.seconds_at(at(5)).unwrap(),
        4.0
    );
    for comment in ["// title", "// modulation", "// clip", "// crossing"] {
        assert_eq!(next.source.matches(comment).count(), 1);
    }
    let deleted = stage_json(
        &next,
        serde_json::json!([{
            "op":"delete_bars", "selector":"project.range(5:1,7:1)", "carry_clock":true
        }]),
    )
    .unwrap()
    .candidate
    .unwrap();
    let p = &deleted.document.project;
    let clock = p.prepared_clock().unwrap();
    let at = |bar| clock.project_position(&Position::new(bar, 1, 0)).unwrap();
    assert_eq!(
        clock.placement_window(&p.tracks[0].placements[1]),
        Some((at(5), at(6)))
    );
    assert_eq!(
        p.clock.tempo_map.len(),
        before.document.project.clock.tempo_map.len()
    );
    assert_eq!(
        p.clock.time_sig_map.len(),
        before.document.project.clock.time_sig_map.len()
    );
}
