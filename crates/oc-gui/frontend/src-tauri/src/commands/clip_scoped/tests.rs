use super::*;
use oc_dsl::probe;

#[test]
fn definition_slots_refuse_stale_ordinals_and_cold_mutation_resolves_the_id() {
    let mut project = oc_dsl::authored::parse(concat!(
        "@clip first | length: q\n@clip second | length: q\n",
        "@track row\n  clip: first [0 - 1]\n  @clip inline [1 - 2] | length: q\n",
    ))
    .unwrap();
    let shared = project.placed_clip_slot(0, 0, None).unwrap();
    let inline = project.placed_clip_slot(0, 1, None).unwrap();
    assert_eq!(shared.get(&project).unwrap().name, "first");
    assert_eq!(inline.get(&project).unwrap().name, "inline");

    project.clips.swap(0, 1);
    project.tracks[0].make_mut().placements.swap(0, 1);
    for (slot, name) in [(shared, "first"), (inline, "inline")] {
        assert!(slot.get(&project).is_none());
        assert!(slot.get_mut(&mut project).is_none());
        assert_eq!(project.definition_mut(slot.id()).unwrap().name, name);
    }
}

#[test]
fn indexed_shared_placement_checks_live_name_and_id_at_the_retained_slot() {
    let mut project = oc_dsl::authored::parse(concat!(
        "@preset p | source: builtin, plugin: \"builtin.open_synth\"\n",
        "@clip first\n  - v | preset: p\n    C4 q\n",
        "@clip second\n  - v | preset: p\n    E4 q\n",
        "@track row\n  clip: second [0 - 1]\n",
    ))
    .unwrap();
    let id = ClipId(10_000);
    project.clips[1].make_mut().id = id;
    let PlacedContent::Shared(reference) = &mut project.tracks[0].make_mut().placements[0].content
    else {
        panic!("expected a shared placement");
    };
    reference.id = Some(id);

    let candidate = Candidate::from_project(project).unwrap();
    let project = &candidate.document.project;
    let session = candidate.document.session.as_ref().unwrap();
    let reader = session.readback(&candidate.source).unwrap();
    assert_ne!(reader.project().clips[1].id, id);
    let expected = Some(DefinitionSlot::TopLevel { index: 1, id });
    assert_eq!(
        ClipSession::placed_clip_slot(Some(session), project, 0, 0),
        expected
    );
    assert_eq!(ClipSession::placed_clip_slot(None, project, 0, 0), expected);

    let mut renamed = project.clone();
    renamed.clips[1].make_mut().name = "renamed".into();
    assert!(ClipSession::placed_clip_slot(Some(session), &renamed, 0, 0).is_none());

    let mut rebound = project.clone();
    let PlacedContent::Shared(reference) = &mut rebound.tracks[0].make_mut().placements[0].content
    else {
        panic!("expected a shared placement");
    };
    reference.id = Some(rebound.clips[0].id);
    assert!(ClipSession::placed_clip_slot(Some(session), &rebound, 0, 0).is_none());
}

#[test]
fn occurrence_preparation_counts_muted_uses_within_and_across_rows() {
    let source = concat!(
        "@preset p | source: builtin, plugin: \"builtin.open_synth\"\n",
        "@clip c\n  - v | preset: p\n    C4 q\n",
        "@track selected\n  clip: c [0 - 1], name: first\n",
    );
    for (extra, users, shared) in [
        ("", 1, false),
        ("  clip: c [1 - 2], mute\n", 1, true),
        ("@track other | mute\n  clip: c [1 - 2]\n", 2, true),
    ] {
        let current = Candidate::parse(format!("{source}{extra}"))
            .unwrap()
            .document;
        let slot = &current.project.tracks[0].placements[0];
        let id = current.project.clips[0].id;
        let selection = Target::Placement {
            id: slot.id,
            clip: Some(id),
            isolate: true,
        };
        let session = current.session.as_ref().unwrap();
        assert_eq!(session.clip_user_rows(0), Some(users));
        let work = probe::scope();
        let warm = prepare(current.project.clone(), Some(session), selection).unwrap();
        if !shared {
            assert_eq!(
                work.work(probe::Stage::SessionBase),
                usize::from(probe::ENABLED)
            );
            assert_eq!(work.counts().identity_walks, 0);
        }
        drop(work);
        let cold = prepare(current.project.clone(), None, selection).unwrap();
        assert_eq!(warm.project, cold.project, "{extra}");
        assert_eq!(warm.selected, cold.selected, "{extra}");
        assert_eq!(warm.selected != id, shared, "{extra}");
        let PlacedContent::Shared(reference) = &warm.project.tracks[0].placements[0].content else {
            panic!("expected a shared placement");
        };
        assert_eq!(reference.id, Some(warm.selected), "{extra}");
    }
}
