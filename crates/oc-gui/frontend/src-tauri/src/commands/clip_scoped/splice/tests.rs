use super::super::{Target, stage};
use crate::state::clip_document::Candidate;
use oc_dsl::{
    authored::{ClipContent, EditOwner, EventId, Project, Shared},
    position::Position,
    units::Rational,
};

fn event_ids(project: &Project, index: usize) -> Vec<EventId> {
    let ClipContent::Instrument(clip) = &project.clips[index].content else {
        panic!("expected instrument clip");
    };
    clip.instruments[0]
        .events
        .iter()
        .map(|event| event.id)
        .collect()
}

#[test]
fn event_count_changes_keep_the_indexed_owner_and_exact_source() {
    let source = concat!(
        "// Arrangement\r\n",
        "@preset p | source: builtin\r\n",
        "@clip lead | length: 4q\r\n",
        "  - keyboard | preset: p\r\n",
        "    @0q C4 q  // keep 🎹  \r\n",
        "@track row\r\n",
        "  clip: lead [0q - 4q] // keep placement\r\n",
        "@clip reply\r\n",
        "  - keyboard | preset: p\r\n",
        "    G4 q // keep reply\r\n",
    );
    let original = Candidate::parse(source.to_owned()).unwrap();
    let project = &original.document.project;
    let lead = project.clips[0].id;
    let reply = project.clips[1].id;
    let existing = event_ids(project, 0)[0];
    let follower = event_ids(project, 1)[0];
    let target = Target::Placement {
        id: project.tracks[0].placements[0].id,
        clip: Some(lead),
        isolate: false,
    };
    let appended = stage(
        project.clone(),
        original.document.session.as_ref(),
        &original.source,
        target,
        |project, clip, ids| {
            let ClipContent::Instrument(body) =
                &mut ids.selected_definition_mut(project, clip)?.content
            else {
                return Err(super::super::target());
            };
            let notes = &mut body.instruments[0].events;
            for start in [2, 3] {
                let mut note = notes[0].clone();
                note.id = EventId(ids.next()?);
                note.position = Some(Position::from_quarters(Rational::from_i128(start)));
                notes.push(note);
            }
            Ok(())
        },
    )
    .unwrap()
    .unwrap();
    let (EditOwner::Clip(0), ranges) = appended
        .document
        .local_edit_from(&original.document)
        .expect("append uses the existing clip reader")
    else {
        panic!("append should update only the lead clip")
    };
    let at = source.find("\r\n@track").unwrap();
    assert_eq!(ranges.len(), 2);
    assert!(ranges.iter().all(|(old, _)| *old == (at..at)));
    assert_eq!(
        appended.source,
        source.replacen(
            "\r\n@track",
            "\r\n    @2 C4 1q\r\n    @3 C4 1q\r\n@track",
            1
        ),
    );
    let appended_ids = event_ids(&appended.document.project, 0);
    assert_eq!(appended_ids.len(), 3);
    assert_eq!(appended_ids[0], existing);

    let deleted = stage(
        appended.document.project.clone(),
        appended.document.session.as_ref(),
        &appended.source,
        target,
        |project, clip, ids| {
            let ClipContent::Instrument(body) =
                &mut ids.selected_definition_mut(project, clip)?.content
            else {
                return Err(super::super::target());
            };
            body.instruments[0].events.remove(0);
            Ok(())
        },
    )
    .unwrap()
    .unwrap();
    assert!(matches!(
        deleted.document.local_edit_from(&appended.document),
        Some((EditOwner::Clip(0), _))
    ));
    assert_eq!(deleted.source, appended.source.replacen("@0q C4 q", "", 1));
    assert_eq!(event_ids(&deleted.document.project, 0), appended_ids[1..]);
    assert_eq!(event_ids(&deleted.document.project, 1), [follower]);
    assert!(Shared::ptr_eq(
        &deleted.document.project.clips[1],
        &project.clips[1]
    ));
    assert!(Shared::ptr_eq(
        &deleted.document.project.tracks[0],
        &project.tracks[0]
    ));

    let updated = stage(
        deleted.document.project.clone(),
        deleted.document.session.as_ref(),
        &deleted.source,
        Target::Definition(reply),
        |project, clip, ids| {
            let ClipContent::Instrument(body) =
                &mut ids.selected_definition_mut(project, clip)?.content
            else {
                return Err(super::super::target());
            };
            body.instruments[0].events[0].position =
                Some(Position::from_quarters(Rational::from_i128(0)));
            Ok(())
        },
    )
    .unwrap()
    .unwrap();
    assert!(matches!(
        updated.document.local_edit_from(&deleted.document),
        Some((EditOwner::Clip(1), _))
    ));
    assert_eq!(
        updated.source,
        deleted.source.replacen("G4 q", "@0 G4 1q", 1)
    );
    assert_eq!(event_ids(&updated.document.project, 1), [follower]);
}
