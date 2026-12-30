use super::*;
use oc_dsl::authored::{EventId, InstrumentClip, Level, Shared};

fn fixture() -> String {
    let notes = (0..2_000)
        .map(|onset| format!("    @{onset} A4 q // 大きい unrelated payload 🎼\r\n"))
        .collect::<String>();
    format!(
        "// session 🎸\r\n\
         @preset p | source: builtin\r\n\
         @track active\r\n  clip: lead [1:1 - 2:1], name: a\r\n\
         @clip lead\r\n  - keys | preset: p\r\n    @0 C4 q\r\n\
         @clip retained\r\n  - pad | preset: p\r\n\
         {notes}\
         @track unrelated\r\n  clip: retained [0 - 4]\r\n\
         // exact tail 🎉\r\n",
    )
}

fn refresh(old: &OwnedEditSession, from: &str, to: &str) -> (OwnedEditSession, [SourceEdit; 1]) {
    let start = old.text().find(from).unwrap();
    let end = start + from.len();
    let new = old.refresh_splice(start..end, to).unwrap();
    (new, [(start..end, start..start + to.len())])
}

#[test]
fn sample_paths_follow_preset_edits_insertions_and_removals() {
    use crate::edit_history::SampleRefs;
    let a = r#"@preset keys | source: builtin, plugin: "builtin.sampler", params: {sampler.sample_file: "keys.wav"}
@preset other | source: vst3, plugin: "keys"
  state: "ignore.ocstate"
"#;
    let b = a.replace("keys.wav", "pad.wav");
    let c = format!(
        "{b}@kit kit\n  pad kick | note: C2\n  layer kick | low: 1, high: 127, sample: \"kick.wav\"\n"
    );
    for (before, after, names) in [
        (a, b.as_str(), vec!["keys.wav", "pad.wav"]),
        (b.as_str(), c.as_str(), vec!["kick.wav"]),
        (c.as_str(), b.as_str(), vec!["kick.wav"]),
        (a, "", vec!["keys.wav"]),
    ] {
        let old = oc_dsl::authored::parse(before).unwrap();
        let new = oc_dsl::authored::parse(after).unwrap();
        let result = edit_with_ranges(
            (&old, before),
            (&new, after),
            &source_edits(before, after),
            None,
        )
        .unwrap();
        assert_eq!(
            result.samples,
            SampleRefs::Paths(names.into_iter().map(String::from).collect())
        );
    }
}

#[test]
fn sample_paths_follow_only_changed_declarations_in_both_directions() {
    let text = "@clip lead | sample: \"first.wav\"\n@clip bed | sample: \"untouched.wav\"\n";
    let reader = OwnedEditSession::open(text, Default::default()).unwrap();
    let proof = Proof::new(reader.project(), &reader).unwrap();
    for (to, expected) in [
        (
            "\"other.wav\"",
            crate::edit_history::SampleRefs::Paths(vec!["first.wav".into(), "other.wav".into()]),
        ),
        (
            "\"first.wav\", gain: -3dB",
            crate::edit_history::SampleRefs::Empty,
        ),
    ] {
        let (changed, ranges) = refresh(&reader, "\"first.wav\"", to);
        let owner = EditOwner::Clip(0);
        let updated = proof
            .revise(changed.project(), &reader, &changed, owner)
            .unwrap();
        let a = (reader.project(), reader.text());
        let b = (changed.project(), changed.text());
        let pair = local_edit(a, b, &ranges, owner, (&proof, &updated))
            .unwrap()
            .unwrap();
        assert_eq!(pair.samples, expected);
        assert_eq!(
            edit_with_ranges(a, b, &ranges, None).unwrap().samples,
            expected
        );
    }
}

#[test]
fn local_history_only_hashes_the_track_and_keeps_its_exact_base_across_a_turn() {
    let source = fixture();
    let initial = OwnedEditSession::open(&source, Default::default()).unwrap();
    let first = Proof::new(initial.project(), &initial).unwrap();
    let owner = EditOwner::Track(0);
    let (middle, _) = refresh(&initial, "1:1 - 2:1", "3:1 - 4:1");
    let (last, _) = refresh(&middle, "3:1 - 4:1", "10:1 - 11:1");
    take_proof_work();
    let second = first
        .revise(middle.project(), &initial, &middle, owner)
        .unwrap();
    let third = second
        .revise(last.project(), &middle, &last, owner)
        .unwrap();
    let a = (initial.project(), initial.text());
    let b = (last.project(), last.text());
    let start = a.1.find("1:1 - 2:1").unwrap();
    let ranges = [(start..start + 9, start..start + 11)];
    proof::probe::take_typed_bytes();
    let EncodedEdit { bytes: forward, .. } = local_edit(a, b, &ranges, owner, (&first, &third))
        .unwrap()
        .unwrap();
    assert!(forward.starts_with(LOCAL_REVERSIBLE_HEADER));
    assert_eq!(
        take_proof_work(),
        (
            second.range(owner).unwrap().len() + third.range(owner).unwrap().len(),
            2
        )
    );
    let typed_bytes = serde_json::to_vec(&a.0.tracks[0]).unwrap().len()
        + serde_json::to_vec(&b.0.tracks[0]).unwrap().len();
    assert_eq!(proof::probe::take_typed_bytes(), typed_bytes);
    assert_eq!(describe(&forward).unwrap(), super::super::changes(a.0, b.0));
    for text in [initial.text(), last.text()] {
        let proof = if text == initial.text() {
            &first
        } else {
            &third
        };
        for index in [0, 12, start, text.len() - 2, text.len()] {
            assert_eq!(
                proof.utf16_at(text, index),
                text.get(..index).map(|s| s.encode_utf16().count())
            );
        }
    }
    let unproven = OwnedEditSession::open(last.text(), Default::default()).unwrap();
    assert!(
        first
            .revise(last.project(), &initial, &unproven, owner)
            .is_none()
    );

    let (mut typed, mut text) = (a.0.clone(), a.1.to_owned());
    proof::probe::take_typed_bytes();
    let mut cached = Some(first);
    let applied = apply_cached(
        &forward,
        Direction::Forward,
        &mut typed,
        &mut text,
        &mut cached,
    )
    .unwrap()
    .unwrap();
    assert_eq!(applied.owner, owner);
    assert_eq!(applied.ranges, ranges);
    assert_eq!(applied.placement_slot, Some(0));
    assert_eq!((typed.clone(), text.as_str()), (b.0.clone(), b.1));
    let restored = apply_cached(
        &forward,
        Direction::Reverse,
        &mut typed,
        &mut text,
        &mut cached,
    )
    .unwrap()
    .unwrap();
    assert_eq!(
        restored.ranges,
        [(applied.ranges[0].1.clone(), applied.ranges[0].0.clone())]
    );
    assert_eq!(restored.placement_slot, Some(0));
    assert_eq!((typed, text.as_str()), (a.0.clone(), a.1));
    assert_eq!(proof::probe::take_typed_bytes(), 2 * typed_bytes);
    assert_eq!(
        take_proof_work(),
        (
            third.range(owner).unwrap().len() + second.range(owner).unwrap().len(),
            2
        )
    );
}

#[test]
fn isolated_append_reuses_untouched_proof_leaves_and_matches_a_cold_proof() {
    use oc_dsl::authored::IsolationReadback;

    let filler = (0..6_000)
        .map(|onset| format!("    @{onset} D4 q // retained 🎵\r\n"))
        .collect::<String>();
    let untouched = format!("@clip filler\r\n  - keys | preset: p\r\n{filler}");
    let original_row = concat!(
        "@track edited\r\n",
        "  clip: a [0 - 1], x2, name: first\r\n",
        "  clip: a [4 - 5], name: keep\r\n",
    );
    let changed_row = concat!(
        "@track edited\r\n",
        "  clip: a [0 - 1], name: first\r\n",
        "  clip: local [1 - 2]\r\n",
        "  clip: a [4 - 5], name: keep\r\n",
    );
    let header = "// proof test 🎸\r\n@preset p | source: builtin\r\n@clip a | length: q\r\n";
    let last = "@bus room // retained tail 🎉";
    let appended = "@clip local\r\n  - keys | preset: p\r\n    @0 F4 q // isolated 🎼";
    for ending in ["", "\r\n"] {
        let text = format!("{header}{original_row}{untouched}{last}{ending}");
        let old = OwnedEditSession::open(&text, Default::default()).unwrap();
        let before = Proof::new(old.project(), &old).unwrap();
        let body = format!("{header}{changed_row}{untouched}{last}{ending}");
        let edit = IsolationReadback {
            row: 0,
            slot: 0,
            added_placements: 1,
            added_clips: 1,
            append_at: body.len(),
        };
        let separator = if ending.is_empty() { "\r\n" } else { "" };
        let new = old
            .refresh_isolation(format!("{body}{separator}{appended}{ending}"), edit)
            .unwrap();
        take_proof_work();
        let revised = before
            .revise_isolation(new.project(), &old, &new, edit)
            .unwrap();
        let row = EditOwner::Track(0);
        let added = EditOwner::Clip(2);
        let mut expected_bytes =
            new.owner_range(row).unwrap().len() + new.owner_range(added).unwrap().len();
        if !separator.is_empty() {
            expected_bytes += new.owner_range(EditOwner::Bus(0)).unwrap().len();
        }
        assert_eq!(take_proof_work(), (expected_bytes, 2));

        let cold = Proof::new(new.project(), &new).unwrap();
        assert_eq!(revised.source_key(), cold.source_key());
        for owner in [
            row,
            EditOwner::Clip(0),
            EditOwner::Clip(1),
            added,
            EditOwner::Bus(0),
        ] {
            assert_eq!(revised.range(owner), cold.range(owner));
            assert_eq!(
                revised.project_stamp(new.project(), owner),
                cold.project_stamp(new.project(), owner)
            );
        }
        assert_eq!(
            revised.named_placement_slot(new.project(), "keep"),
            Some((0, 2))
        );
        let placement = new.project().tracks[0].placements[1].id;
        assert_eq!(
            revised.placement_slot(new.project(), placement),
            Some((0, 1))
        );
        assert_eq!(
            revised.named_definition(new.project(), "local"),
            cold.named_definition(new.project(), "local")
        );
        for (name, expected) in [("a", vec![0]), ("filler", vec![]), ("local", vec![0])] {
            let slot = cold.clip_slot_for_name(name).unwrap();
            assert_eq!(revised.clip_slot_for_name(name), Some(slot));
            assert_eq!(revised.referencing_rows(slot), Some(expected));
            assert_eq!(revised.referencing_rows(slot), cold.referencing_rows(slot));
        }
        assert_isolation_history(&old, &new, &before, &revised, edit);
        let foreign = OwnedEditSession::open(&text, Default::default()).unwrap();
        assert!(
            before
                .revise_isolation(new.project(), &foreign, &new, edit)
                .is_none()
        );
    }
}

#[test]
fn isolated_append_keeps_other_definition_names_and_references() {
    use oc_dsl::authored::{DefinitionSlot, IsolationReadback};

    let prefix = "@preset p | source: builtin\n";
    let definition = "@clip origin\n  - keys | preset: p\n    @0 C4 q\n\n";
    let original = "@track edited\n  clip: origin [0 - 1], x2, name: take\n";
    let changed = "@track edited\n  clip: origin [0 - 1], name: take\n  clip: local [1 - 2]\n";
    let untouched = "@clip retained | length: q\n\n@track other\n  clip: retained [4 - 5]\n";
    let appended = "@clip local\n  - keys | preset: p\n    @0 D4 q\n";
    let old = OwnedEditSession::open(
        &format!("{prefix}{definition}{original}{untouched}"),
        Default::default(),
    )
    .unwrap();
    let before = Proof::new(old.project(), &old).unwrap();
    let body = format!("{prefix}{definition}{changed}{untouched}");
    let edit = IsolationReadback {
        row: 0,
        slot: 0,
        added_placements: 1,
        added_clips: 1,
        append_at: body.len(),
    };
    let new = old
        .refresh_isolation(format!("{body}{appended}"), edit)
        .unwrap();
    take_proof_work();
    let revised = before
        .revise_isolation(new.project(), &old, &new, edit)
        .unwrap();
    assert_eq!(take_proof_work(), (changed.len() + appended.len(), 2));
    let cold = Proof::new(new.project(), &new).unwrap();
    assert_eq!(
        revised.project_stamp(new.project(), EditOwner::Track(1)),
        cold.project_stamp(new.project(), EditOwner::Track(1))
    );
    assert!(matches!(
        revised.named_definition(new.project(), "origin"),
        Some(DefinitionSlot::TopLevel { index: 0, .. })
    ));
    assert!(matches!(
        revised.named_definition(new.project(), "retained"),
        Some(DefinitionSlot::TopLevel { index: 1, .. })
    ));
    assert_eq!(revised.referencing_rows(0), Some(vec![0]));
    assert_eq!(revised.referencing_rows(2), Some(vec![0]));
    assert_isolation_history(&old, &new, &before, &revised, edit);
}

#[test]
fn isolation_history_restores_the_last_row_without_a_newline() {
    let before = "@clip first | length: q\n@track lead\n  clip: first [0 - 1], x2";
    let body = "@clip first | length: q\n@track lead\n  clip: first [0 - 1]\n  clip: copy [1 - 2]";
    let old = OwnedEditSession::open(before, Default::default()).unwrap();
    let proof = Proof::new(old.project(), &old).unwrap();
    let edit = IsolationReadback {
        row: 0,
        slot: 0,
        added_placements: 1,
        added_clips: 1,
        append_at: body.len(),
    };
    let new = old
        .refresh_isolation(format!("{body}\n@clip copy | length: q"), edit)
        .unwrap();
    let revised = proof
        .revise_isolation(new.project(), &old, &new, edit)
        .unwrap();
    assert_isolation_history(&old, &new, &proof, &revised, edit);
}

fn assert_isolation_history(
    old: &OwnedEditSession,
    new: &OwnedEditSession,
    before: &Proof,
    after: &Proof,
    edit: IsolationReadback,
) {
    let owner = EditOwner::Track(edit.row);
    let old_row = old.owner_range(owner).unwrap();
    let new_row_end = edit.append_at - (old.text().len() - old_row.end);
    let new_row = old_row.start..new_row_end;
    let ranges = [
        (old_row.clone(), new_row.clone()),
        (
            old.text().len()..old.text().len(),
            edit.append_at..new.text().len(),
        ),
    ];
    let a = (old.project(), old.text());
    let b = (new.project(), new.text());
    take_proof_work();
    proof::probe::take_typed_bytes();
    let pair = isolation_edit(a, b, &ranges, edit, (before, after))
        .unwrap()
        .unwrap();
    assert_eq!(take_proof_work(), (0, 0));
    let first_clip = a.0.clips.len();
    let typed = serde_json::to_vec(&a.0.tracks[edit.row]).unwrap().len()
        + serde_json::to_vec(&b.0.tracks[edit.row]).unwrap().len()
        + serde_json::to_vec(&a.0.clips[first_clip..]).unwrap().len()
        + serde_json::to_vec(&b.0.clips[first_clip..]).unwrap().len();
    assert_eq!(proof::probe::take_typed_bytes(), typed);
    let record = reversible::decode::<ProjectEdit>(&pair.bytes, reversible::HEADER)
        .unwrap()
        .orient(Direction::Forward, a.0, a.1, Some(before), None)
        .unwrap();
    assert!(record.isolation.is_some_and(|shape| shape.append));
    assert_eq!(record.text.len(), 2);
    assert_eq!(record.text[0].insert, b.1[new_row]);
    assert_eq!(record.text[1].insert, b.1[edit.append_at..]);
    let mut corrupted = reversible::decode::<ProjectEdit>(&pair.bytes, reversible::HEADER)
        .unwrap()
        .orient(Direction::Forward, a.0, a.1, Some(before), None)
        .unwrap();
    corrupted.to[0] ^= 1;
    let bad = encode(&corrupted).unwrap();
    let (mut project, mut source, mut cache) = (a.0.clone(), a.1.to_owned(), Some(before.clone()));
    assert!(matches!(
        apply_cached(
            &bad,
            Direction::Forward,
            &mut project,
            &mut source,
            &mut cache
        ),
        Err(ReplayError::Invalid(_))
    ));
    assert_eq!((&project, source.as_str()), a);
    assert_eq!(cache.as_ref().unwrap().source_key(), before.source_key());
    take_proof_work();
    apply_cached(
        &pair.bytes,
        Direction::Forward,
        &mut project,
        &mut source,
        &mut cache,
    )
    .unwrap();
    let (bytes, owners) = take_proof_work();
    assert_eq!(owners, 1 + edit.added_clips);
    assert!(bytes <= after.range(owner).unwrap().len() + b.1.len() - edit.append_at + 80);
    assert_eq!((&project, source.as_str()), b);
    let proof = cache.as_ref().unwrap();
    assert_eq!(proof.source_key(), after.source_key());
    assert_eq!(
        proof.project_stamp(&project, owner),
        after.project_stamp(b.0, owner)
    );
    for clip in &project.clips[first_clip..] {
        assert_eq!(
            proof.named_definition(&project, &clip.name),
            after.named_definition(b.0, &clip.name)
        );
    }

    apply_cached(
        &pair.bytes,
        Direction::Reverse,
        &mut project,
        &mut source,
        &mut cache,
    )
    .unwrap();
    let (bytes, owners) = take_proof_work();
    assert_eq!(owners, 1);
    assert!(bytes <= old_row.len() + 80);
    assert_eq!((&project, source.as_str()), a);
    let proof = cache.as_ref().unwrap();
    assert_eq!(proof.source_key(), before.source_key());
    assert_eq!(
        proof.project_stamp(&project, owner),
        before.project_stamp(a.0, owner)
    );
    for clip in &b.0.clips[first_clip..] {
        assert_eq!(
            proof.named_definition(&project, &clip.name),
            before.named_definition(a.0, &clip.name)
        );
    }
}

#[test]
fn cold_scoped_replay_and_legacy_replay_reject_corrupted_endpoints() {
    let initial = OwnedEditSession::open(&fixture(), Default::default()).unwrap();
    let a = (initial.project(), initial.text());
    let (next, ranges) = refresh(&initial, "C4 q", "D4 q // retouch 🎵");
    let b = (next.project(), next.text());
    let owner = EditOwner::Clip(0);
    let first = Proof::new(a.0, &initial).unwrap();
    let second = first.revise(b.0, &initial, &next, owner).unwrap();
    let EncodedEdit { bytes: local, .. } = local_edit(a, b, &ranges, owner, (&first, &second))
        .unwrap()
        .unwrap();
    let legacy = encode(&Delta {
        from: stamp(a.0, a.1),
        to: stamp(b.0, b.1),
        text: ranges
            .iter()
            .map(|(old, new)| TextEdit::from_ranges(old.clone(), new.clone(), b.1))
            .collect(),
        project: ProjectEdit::between(a.0, b.0),
        description: super::super::changes(a.0, b.0),
        scope: None,
        isolation: None,
    })
    .unwrap();
    let mut live = a.0.clone();
    let mut cache = Some(first.clone());
    let (_, replay) = apply_local(&local, Direction::Forward, &mut live, a.1, &mut cache)
        .unwrap()
        .unwrap();
    let attached = first
        .attach_replay(&replay, &live, &initial, &next, owner)
        .unwrap();
    assert_eq!(
        attached.project_stamp(&live, owner).unwrap(),
        second.project_stamp(b.0, owner).unwrap()
    );
    let detached = OwnedEditSession::open(a.1, Default::default()).unwrap();
    let detached_proof = Proof::new(detached.project(), &detached).unwrap();
    let (detached_next, _) = refresh(&detached, "C4 q", "D4 q // retouch 🎵");
    assert!(
        detached_proof
            .attach_replay(&replay, &live, &detached, &detached_next, owner)
            .is_none()
    );
    let (different, _) = refresh(&initial, "C4 q", "D4 q // changed 🎵");
    assert!(
        first
            .attach_replay(&replay, &live, &initial, &different, owner)
            .is_none()
    );

    assert_eq!(describe(&local), describe(&legacy));
    let (mut typed, mut text) = (a.0.clone(), a.1.to_owned());
    apply(&local, &mut typed, &mut text).unwrap();
    assert_eq!((&typed, text.as_str()), b);
    verify_result(&local, b.0, b.1).unwrap();
    verify_result(&legacy, b.0, b.1).unwrap();
    for bytes in [&local, &legacy] {
        let mut typed = a.0.clone();
        let ClipContent::Instrument(clip) = &mut typed.clips[1].make_mut().content else {
            unreachable!()
        };
        clip.instruments[0].events[1700].id = EventId(10_000);
        let mut text = a.1.to_owned();
        assert_eq!(
            apply(bytes, &mut typed, &mut text).unwrap_err(),
            "Clip history base changed"
        );
        let mut typed = a.0.clone();
        let mut text = a.1.replace("exact tail", "other tail");
        assert_eq!(
            apply(bytes, &mut typed, &mut text).unwrap_err(),
            "Clip history base changed"
        );
        assert!(verify_result(bytes, b.0, &b.1.replace("exact tail", "other tail")).is_err());
    }

    let mut bad = read_local(&local, Direction::Forward, a.0, a.1, &first).unwrap();
    bad.text[0].insert = "E4 q".into();
    let malformed = encode_version(LOCAL_HEADER, &bad).unwrap();
    let (mut typed, mut text) = (a.0.clone(), a.1.to_owned());
    let mut cached = Some(first);
    assert!(
        apply_cached(
            &malformed,
            Direction::Forward,
            &mut typed,
            &mut text,
            &mut cached
        )
        .is_err()
    );
    assert_eq!((&typed, text.as_str()), a);
    assert!(cached.is_some());
    assert!(
        apply_cached(
            &legacy,
            Direction::Forward,
            &mut typed,
            &mut text,
            &mut cached
        )
        .unwrap()
        .is_none()
    );
    assert!(cached.is_none());
    assert_eq!((&typed, text.as_str()), b);
}

#[test]
fn scoped_history_rejects_typed_owner_corruption_even_when_source_and_ids_match() {
    let source = fixture().replace("name: a", "name: a, trim: -0dB");
    let initial = OwnedEditSession::open(&source, Default::default()).unwrap();
    let (next, ranges) = refresh(&initial, "1:1 - 2:1", "3:1 - 4:1");
    let old = initial.project();
    let new = next.project();
    assert!(matches!(
        old.tracks[0].placements[0].trim,
        Some(Level::Db(level)) if level.is_sign_negative()
    ));
    let owner = EditOwner::Track(0);
    let first = Proof::new(old, &initial).unwrap();
    let second = first.revise(new, &initial, &next, owner).unwrap();
    let EncodedEdit { bytes: forward, .. } = local_edit(
        (old, initial.text()),
        (new, next.text()),
        &ranges,
        owner,
        (&first, &second),
    )
    .unwrap()
    .unwrap();

    let mut typed = old.clone();
    typed.tracks[0].make_mut().placements[0].trim = Some(Level::Db(0.0));
    assert_eq!(&typed, old);
    let mut text = initial.text().to_owned();
    let mut cache = Some(first.clone());
    assert_eq!(
        apply_cached(
            &forward,
            Direction::Forward,
            &mut typed,
            &mut text,
            &mut cache
        )
        .unwrap_err()
        .to_string(),
        "Clip history base changed"
    );

    let mut disguised = new.clone();
    disguised.tracks[0].make_mut().name = "altered".into();
    let mut patch = read_local(&forward, Direction::Forward, old, initial.text(), &first).unwrap();
    patch.project = LocalEdit::between(old, &disguised, owner).unwrap();
    let malformed = encode_version(LOCAL_HEADER, &patch).unwrap();
    let mut typed = old.clone();
    assert!(
        apply_cached(
            &malformed,
            Direction::Forward,
            &mut typed,
            &mut text,
            &mut cache
        )
        .is_err()
    );
    assert_eq!((&typed, text.as_str()), (old, initial.text()));
    assert!(verify_result(&forward, &disguised, next.text()).is_err());

    apply_cached(
        &forward,
        Direction::Forward,
        &mut typed,
        &mut text,
        &mut cache,
    )
    .unwrap();
    assert_eq!((&typed, text.as_str()), (new, next.text()));
}

#[test]
fn scoped_placement_history_restores_signed_zero() {
    let source = fixture().replace("name: a", "name: a, trim: -0dB");
    let old = OwnedEditSession::open(&source, Default::default()).unwrap();
    let (new, ranges) = refresh(&old, "-0dB", "0dB");
    let owner = EditOwner::Track(0);
    let first = Proof::new(old.project(), &old).unwrap();
    let second = first.revise(new.project(), &old, &new, owner).unwrap();
    let EncodedEdit { bytes: forward, .. } = local_edit(
        (old.project(), old.text()),
        (new.project(), new.text()),
        &ranges,
        owner,
        (&first, &second),
    )
    .unwrap()
    .unwrap();
    let mut typed = old.project().clone();
    let mut source = old.text().to_owned();
    let mut cache = Some(first);
    for (direction, negative, text) in [
        (Direction::Forward, false, new.text()),
        (Direction::Reverse, true, old.text()),
    ] {
        apply_cached(&forward, direction, &mut typed, &mut source, &mut cache).unwrap();
        assert_eq!(source, text);
        assert!(matches!(
            typed.tracks[0].placements[0].trim,
            Some(Level::Db(level)) if level.is_sign_negative() == negative
        ));
    }
}

fn check_clip_mix_history(definition: &str, pan: impl Fn(&InstrumentClip) -> f64) {
    let source = format!(
        "@preset p | source: builtin\n@clip line\n{definition}\n@track row\n  clip: line [0 - 1]\n"
    );
    let old = OwnedEditSession::open(&source, Default::default()).unwrap();
    let (new, ranges) = refresh(&old, "pan: -0", "pan: 0");
    let pan_sign = |project: &Project| {
        let ClipContent::Instrument(clip) = &project.clips[0].content else {
            panic!("expected an instrument clip");
        };
        pan(clip).to_bits()
    };
    assert_eq!(pan_sign(old.project()), (-0.0f64).to_bits());
    assert_eq!(pan_sign(new.project()), 0.0f64.to_bits());
    let owner = EditOwner::Clip(0);
    let first = Proof::new(old.project(), &old).unwrap();
    let second = first.revise(new.project(), &old, &new, owner).unwrap();
    let EncodedEdit { bytes: forward, .. } = local_edit(
        (old.project(), old.text()),
        (new.project(), new.text()),
        &ranges,
        owner,
        (&first, &second),
    )
    .unwrap()
    .unwrap();
    let mut typed = old.project().clone();
    let mut source = old.text().to_owned();
    let mut cache = Some(first);
    for (direction, expected) in [(Direction::Forward, &new), (Direction::Reverse, &old)] {
        apply_cached(&forward, direction, &mut typed, &mut source, &mut cache).unwrap();
        assert_eq!(source, expected.text());
        assert_eq!(pan_sign(&typed), pan_sign(expected.project()));
    }
}

#[test]
fn scoped_clip_mix_history_restores_instrument_pan_sign() {
    check_clip_mix_history("  - keys | preset: p, pan: -0\n    @0 C4 q", |clip| {
        clip.instruments[0].main_mix.as_ref().unwrap().pan.unwrap()
    });
}

#[test]
fn scoped_clip_mix_history_restores_output_route_pan_sign() {
    check_clip_mix_history(
        "  - keys | preset: p\n    @0 C4 q\n  - keys.out2 | routes: [master: {pan: -0}]",
        |clip| clip.outputs[0].mix.routes.effective()[0].pan.unwrap(),
    );
}

#[test]
fn cross_track_history_reuses_intervening_declarations_in_both_directions() {
    const MOVED: &str = "  clip: moved [2 - 3], name: run\r\n";
    let placeholder = format!("//{}\r\n", " ".repeat(MOVED.len() - 4));
    let filler = (0..6_000)
        .map(|onset| format!("    @{onset} D4 q // retained 🎵\r\n"))
        .collect::<String>();
    let source = format!(
        "@preset p | source: builtin\r\n@clip moved\r\n  - keys | preset: p\r\n    @0 C4 q\r\n@clip idle | length: q\r\n@track first\r\n  clip: idle [0 - 1]\r\n{placeholder}@clip filler\r\n  - keys | preset: p\r\n{filler}@track middle\r\n@track final\r\n{MOVED}"
    );
    let base = OwnedEditSession::open(&source, Default::default()).unwrap();
    let owner = EditOwner::Tracks(0, 2);
    for (replacement, own_insert, consumes_placeholder) in [
        ("", "  clip: moved [10 - 11], name: run\r\n", false),
        (placeholder.as_str(), MOVED, true),
    ] {
        let start = source.find(MOVED).unwrap();
        let to = source.find(&placeholder).unwrap();
        let end = to + usize::from(consumes_placeholder) * placeholder.len();
        let after = base
            .refresh_track_move(
                (2, 0),
                (0, 1),
                [
                    (start..start + MOVED.len(), replacement),
                    (to..end, own_insert),
                ],
            )
            .unwrap();
        let ranges = [
            after.track_change(0).unwrap(),
            after.track_change(2).unwrap(),
        ];
        let b = (base.project(), base.text());
        let a = (after.project(), after.text());
        let original = Proof::new(b.0, &base).unwrap();
        take_proof_work();
        let next = original.revise(a.0, &base, &after, owner).unwrap();
        let source_size = |proof: &Proof| {
            proof
                .ranges(owner)
                .unwrap()
                .iter()
                .map(Range::len)
                .sum::<usize>()
        };
        assert_eq!(take_proof_work(), (source_size(&next), 2));
        assert!(original.same_except(&next, owner));
        assert!(!original.same_except(&next, EditOwner::Track(2)));
        let EncodedEdit { bytes: forward, .. } =
            local_edit(b, a, &ranges, owner, (&original, &next))
                .unwrap()
                .unwrap();
        assert_eq!(describe(&forward).unwrap(), super::super::changes(b.0, a.0));
        let wire = read_local(&forward, Direction::Forward, b.0, b.1, &original).unwrap();
        assert_eq!(wire.text.len(), 2);
        assert_eq!(wire.project.first_source_edits(), Some(1));
        assert!(
            wire.text
                .iter()
                .all(|edit| !edit.insert.contains("retained"))
        );

        let shared =
            a.0.clips
                .iter()
                .position(|clip| clip.name == "moved")
                .unwrap();
        let description = |proof: &Proof, project: &Project| {
            let mut recolored = project.clone();
            recolored.clips[shared].make_mut().color = Some("blue".into());
            assert_eq!(
                proof.describe(project, &recolored, EditOwner::Clip(shared)),
                Some(super::super::changes(project, &recolored)),
            );
        };
        description(&next, a.0);
        let mut corrupt = wire;
        corrupt.project = LocalEdit::between_with_split(b.0, a.0, owner, Some(0)).unwrap();
        let bad = encode_version(LOCAL_HEADER, &corrupt).unwrap();
        let (mut typed, mut text, mut cache) = (b.0.clone(), b.1.to_owned(), Some(original));
        assert!(apply_cached(&bad, Direction::Forward, &mut typed, &mut text, &mut cache).is_err());
        assert_eq!((&typed, text.as_str()), b);
        take_proof_work();
        let applied = apply_cached(
            &forward,
            Direction::Forward,
            &mut typed,
            &mut text,
            &mut cache,
        )
        .unwrap()
        .unwrap();
        assert!(matches!(applied.owner, EditOwner::Tracks(0, 2)));
        assert_eq!(applied.ranges, ranges);
        assert!(applied.placement_slot.is_none());
        assert_eq!((&typed, text.as_str()), a);
        verify_result(&forward, &typed, &text).unwrap();
        take_proof_work();
        apply_cached(
            &forward,
            Direction::Reverse,
            &mut typed,
            &mut text,
            &mut cache,
        )
        .unwrap();
        assert_eq!((&typed, text.as_str()), b);
        let restored = cache.as_ref().unwrap();
        assert_eq!(take_proof_work(), (source_size(restored), 2));
        description(restored, b.0);
        apply(&forward, &mut typed, &mut text).unwrap();
        apply_cached(
            &forward,
            Direction::Reverse,
            &mut typed,
            &mut text,
            &mut None,
        )
        .unwrap();
        assert_eq!((&typed, text.as_str()), b);
    }
}

#[test]
fn scoped_distant_edits_materialize_only_the_replacement_owner() {
    let retained = (1..=256)
        .map(|onset| format!("    @{onset} D4 q // retained 🎵 source\r\n"))
        .collect::<String>();
    let previous_notes = format!("    @0 C4 q // old 🎸\r\n{retained}    @257 E4 q\r\n");
    let next_notes = format!("    @0 F4 q // 変更 🎹\r\n{retained}    @257 G4 q // new tail\r\n");
    let source = fixture().replace("    @0 C4 q\r\n", &previous_notes);
    let initial = OwnedEditSession::open(&source, Default::default()).unwrap();
    let (next, _) = refresh(&initial, &previous_notes, &next_notes);
    let owner = EditOwner::Clip(0);
    let before = (initial.project(), initial.text());
    let after = (next.project(), next.text());
    let original = Proof::new(before.0, &initial).unwrap();
    let revised = original.revise(after.0, &initial, &next, owner).unwrap();
    let ranges = source_edits(before.1, after.1);
    assert!(ranges.len() >= 2);
    let EncodedEdit { bytes: forward, .. } =
        local_edit(before, after, &ranges, owner, (&original, &revised))
            .unwrap()
            .unwrap();
    let (mut typed, mut text) = (before.0.clone(), before.1.to_owned());
    let mut cached = Some(original.clone());

    FRAGMENT_BYTES.set(0);
    let mut bad = read_local(&forward, Direction::Forward, before.0, before.1, &original).unwrap();
    bad.text[0].start = before.1.find("old 🎸").unwrap() + "old ".len() + 1;
    assert!(check_local_delta(bad, &typed, &text, &original, false).is_err());

    let mut bad = read_local(&forward, Direction::Forward, before.0, before.1, &original).unwrap();
    bad.text.resize_with(MAX_TEXT_EDITS + 1, || TextEdit {
        start: 0,
        removed: 0,
        insert: String::new(),
    });
    assert!(check_local_delta(bad, &typed, &text, &original, false).is_err());

    let mut stale = typed.clone();
    stale.clips[0].make_mut().color = Some("blue".into());
    assert_eq!(
        apply_cached(
            &forward,
            Direction::Forward,
            &mut stale,
            &mut text,
            &mut cached
        )
        .unwrap_err()
        .to_string(),
        "Clip history base changed"
    );
    assert_eq!(text, before.1);
    assert_eq!(FRAGMENT_BYTES.replace(0), 0);

    let hint = apply_cached(
        &forward,
        Direction::Forward,
        &mut typed,
        &mut text,
        &mut cached,
    )
    .unwrap()
    .unwrap();
    assert_eq!(hint.ranges, ranges);
    assert_eq!((&typed, text.as_str()), after);
    assert_eq!(
        FRAGMENT_BYTES.replace(0),
        revised.range(owner).unwrap().len()
    );
    apply_cached(
        &forward,
        Direction::Reverse,
        &mut typed,
        &mut text,
        &mut cached,
    )
    .unwrap();
    assert_eq!((&typed, text.as_str()), before);
    assert_eq!(
        FRAGMENT_BYTES.replace(0),
        original.range(owner).unwrap().len()
    );
}

#[test]
fn scoped_placement_history_reuses_the_referenced_definition() {
    let source = fixture();
    let initial = OwnedEditSession::open(&source, Default::default()).unwrap();
    let (reader, ranges) = refresh(&initial, "[0 - 4]", "[1 - 5]");
    let mut next = initial.project().clone();
    next.tracks[1].make_mut().placements[0].pass =
        reader.project().tracks[1].placements[0].pass.clone();
    let owner = EditOwner::Track(1);
    let before = (initial.project(), initial.text());
    let after = (&next, reader.text());
    let original = Proof::new(before.0, &initial).unwrap();
    let revised = original.revise(after.0, &initial, &reader, owner).unwrap();

    subtrees::take_inline_body_comparisons();
    let EncodedEdit { bytes: forward, .. } =
        local_edit(before, after, &ranges, owner, (&original, &revised))
            .unwrap()
            .unwrap();
    assert_eq!(subtrees::take_inline_body_comparisons(), 0);

    let (mut typed, mut text) = (before.0.clone(), before.1.to_owned());
    let mut cached = Some(original);
    for (direction, expected) in [(Direction::Forward, after), (Direction::Reverse, before)] {
        let hint = apply_cached(&forward, direction, &mut typed, &mut text, &mut cached)
            .unwrap()
            .unwrap();
        assert_eq!(hint.placement_slot, Some(0));
        assert_eq!((&typed, text.as_str()), expected);
    }
    assert_eq!(subtrees::take_inline_body_comparisons(), 0);

    assert!(Shared::ptr_eq(&typed.clips[1], &before.0.clips[1]));
}

#[test]
fn scoped_automation_history_compares_each_anchor_once_per_direction() {
    const COUNT: usize = 1_024;
    let mut source =
        format!("@master | vol: -1dB\n@clip gain | automation: master.vol, length: {COUNT}q\n");
    for index in 0..COUNT - 1 {
        use std::fmt::Write;
        writeln!(&mut source, "  @{index}q -1dB").unwrap();
    }
    source.push_str(&format!("  @{}q 0dB // target\n", COUNT - 1));
    let initial = OwnedEditSession::open(&source, Default::default()).unwrap();
    let owner = EditOwner::Clip(0);
    let before = (initial.project(), initial.text());
    let original = Proof::new(before.0, &initial).unwrap();
    for replacement in ["-2dB // target", "-0dB // target"] {
        let (next, ranges) = refresh(&initial, "0dB // target", replacement);
        let after = (next.project(), next.text());
        let revised = original.revise(after.0, &initial, &next, owner).unwrap();

        subtrees::take_point_comparisons();
        let EncodedEdit { bytes: forward, .. } =
            local_edit(before, after, &ranges, owner, (&original, &revised))
                .unwrap()
                .unwrap();
        assert_eq!(subtrees::take_point_comparisons(), 2 * COUNT);
        assert!(forward.len() < 2_048);

        let (mut typed, mut text) = (before.0.clone(), before.1.to_owned());
        let mut cached = Some(original.clone());
        for (direction, (expected, source)) in
            [(Direction::Forward, after), (Direction::Reverse, before)]
        {
            apply_cached(&forward, direction, &mut typed, &mut text, &mut cached).unwrap();
            assert_eq!(text, source);
            // Ordinary equality folds negative zero. Compare the actual typed wire.
            assert_eq!(
                serde_json::to_vec(&typed).unwrap(),
                serde_json::to_vec(expected).unwrap()
            );
        }
        assert_eq!(subtrees::take_point_comparisons(), 0);
    }
}
