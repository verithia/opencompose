use super::{Candidate, Reference};
use crate::{
    commands::clip_operation::{Action, ClipOperation},
    tool_registry::arguments::ProjectRevision,
};
use oc_dsl::authored::{EditOwner, PlacementId, TrackId};

fn move_grouped_inline(
    previous: &Candidate,
    placement: PlacementId,
    track: TrackId,
    start: &str,
) -> Candidate {
    let request = ClipOperation {
        action: Action::Move,
        placement_id: placement.0,
        track_id: Some(track.0),
        start: Some(start.into()),
        edge: None,
        position: None,
        name: None,
        delta_quarters: None,
        expected_revision: ProjectRevision(previous.document.project.revision),
        expected_content_epoch: None,
    };
    let next = request
        .stage_in_session(
            previous.document.project.clone(),
            previous.document.session.as_ref(),
            &previous.source,
        )
        .unwrap()
        .into_candidate();
    let reference = request
        .placement_operation(&previous.document.project)
        .unwrap()
        .stage_with::<Reference>(previous.document.project.clone(), None, &previous.source)
        .unwrap()
        .into_candidate();
    assert_eq!(next.source, reference.source);
    assert_eq!(next.document.project, reference.document.project);
    assert_eq!(next.score, reference.score);
    let (EditOwner::Tracks(0, 1), ranges) = next
        .document
        .local_edit_from(&previous.document)
        .expect("move uses the indexed track pair")
    else {
        panic!("move should edit the first two tracks")
    };
    assert_eq!(ranges.len(), 2);
    next
}

#[test]
fn indexed_cross_track_move_preserves_inline_notes_groups_and_crlf_in_both_directions() {
    let source = concat!(
        "@preset p | source: builtin\r\n",
        "@track A // origin\r\n",
        "    // phrase 🎵\r\n",
        "    @clip \"take [1]\" [0 - 4], name: one // take\r\n",
        "        - hand | preset: p\r\n",
        "            C4 q  // note\r\n",
        "            // note tail\r\n",
        "@track B // destination\r\n",
        "  @clip tail [0 - 1], name: two | length: q\r\n",
        "    // tail annotation\r\n",
        "@track spare // untouched\r\n",
        "@group pair | members: [one, two], link: [move] // group\r\n",
    );
    let original = Candidate::parse(source.into()).unwrap();
    let project = &original.document.project;
    let origin = &project.tracks[0];
    let destination = &project.tracks[1];
    let placement = origin.placements[0].id;

    let forward = move_grouped_inline(&original, placement, destination.id, "3:1");
    let moved = &forward.document.project;
    assert_eq!(moved.placement_slot(placement), Some((1, 1)));
    assert_eq!(moved.tracks[1].placements[0], destination.placements[0]);
    assert_eq!(moved.placement_groups, project.placement_groups);
    assert!(forward.source.starts_with(concat!(
        "@preset p | source: builtin\r\n",
        "@track A // origin\r\n",
        "@track B // destination\r\n",
        "  @clip tail [0 - 1], name: two | length: q\r\n",
        "    // tail annotation\r\n",
        "  // phrase 🎵\r\n",
    )));
    assert!(forward.source.ends_with(concat!(
        "          C4 q  // note\r\n",
        "          // note tail\r\n",
        "@track spare // untouched\r\n",
        "@group pair | members: [one, two], link: [move] // group\r\n",
    )));

    let reverse = move_grouped_inline(&forward, placement, origin.id, "5:1");
    let moved = &reverse.document.project;
    assert_eq!(moved.placement_slot(placement), Some((0, 0)));
    assert_eq!(moved.tracks[1].placements[0], destination.placements[0]);
    assert_eq!(moved.placement_groups, project.placement_groups);
    assert!(reverse.source.starts_with(concat!(
        "@preset p | source: builtin\r\n",
        "@track A // origin\r\n",
        "  // phrase 🎵\r\n",
        "  @clip \"take [1]\" ",
    )));
    assert!(reverse.source.ends_with(concat!(
        "          C4 q  // note\r\n",
        "          // note tail\r\n",
        "@track B // destination\r\n",
        "  @clip tail [0 - 1], name: two | length: q\r\n",
        "    // tail annotation\r\n",
        "@track spare // untouched\r\n",
        "@group pair | members: [one, two], link: [move] // group\r\n",
    )));
}
