use super::*;
use oc_dsl::authored::{EventId, InstrumentClip, Level, PlacedContent};

fn fixture() -> String {
    let notes = "    A4 q // 大きい unrelated payload 🎼\r\n".repeat(2_000);
    format!(
        "// session 🎸\r\n\
         @preset p | source: builtin\r\n\
         @track active\r\n  clip: lead [1:1 - 2:1], name: a\r\n\
         @clip lead\r\n  - keys | preset: p\r\n    C4 q\r\n\
         @track unrelated\r\n  @clip inline [0 - 4]\r\n    - pad | preset: p\r\n\
         {}\
         // exact tail 🎉\r\n",
        notes.replace("    A4", "      A4")
    )
}

fn refresh(old: &OwnedEditSession, from: &str, to: &str) -> (OwnedEditSession, [SourceEdit; 1]) {
    let start = old.text().find(from).unwrap();
    let end = start + from.len();
    let new = old.refresh_splice(start..end, to).unwrap();
    (new, [(start..end, start..start + to.len())])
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
    let EncodedPair {
        forward,
        inverse,
        provisional,
    } = local_pair(
        a,
        b,
        &ranges,
        owner,
        (&first, &third),
        PairMode::WithProvisionalInverse,
    )
    .unwrap()
    .unwrap();
    assert!(forward.starts_with(LOCAL_HEADER) && is_delta(&inverse));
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
    let expected_provisional = local_inverse(b, a, &ranges, owner, (&third, &first))
        .unwrap()
        .unwrap();
    assert_eq!(proof::probe::take_typed_bytes(), typed_bytes);
    assert_eq!(provisional.as_ref(), Some(&expected_provisional));
    assert_eq!(describe(&expected_provisional).unwrap().changes, []);
    let unproven = OwnedEditSession::open(last.text(), Default::default()).unwrap();
    assert!(
        first
            .revise(last.project(), &initial, &unproven, owner)
            .is_none()
    );

    let (mut typed, mut text) = (a.0.clone(), a.1.to_owned());
    proof::probe::take_typed_bytes();
    let mut cached = Some(first);
    let applied = apply_cached(&forward, &mut typed, &mut text, &mut cached)
        .unwrap()
        .unwrap();
    assert_eq!(applied.owner, owner);
    assert_eq!(applied.ranges, ranges);
    assert_eq!(applied.placement_slot, Some(0));
    assert_eq!((typed.clone(), text.as_str()), (b.0.clone(), b.1));
    let restored = apply_cached(&inverse, &mut typed, &mut text, &mut cached)
        .unwrap()
        .unwrap();
    assert_eq!(
        restored.ranges,
        [(ranges[0].1.clone(), ranges[0].0.clone())]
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
fn cold_scoped_replay_and_legacy_replay_reject_corrupted_endpoints() {
    let initial = OwnedEditSession::open(&fixture(), Default::default()).unwrap();
    let a = (initial.project(), initial.text());
    let (next, ranges) = refresh(&initial, "C4 q", "D4 q // retouch 🎵");
    let b = (next.project(), next.text());
    let owner = EditOwner::Clip(0);
    let first = Proof::new(a.0, &initial).unwrap();
    let second = first.revise(b.0, &initial, &next, owner).unwrap();
    let EncodedPair { forward: local, .. } =
        local_pair(a, b, &ranges, owner, (&first, &second), PairMode::Journal)
            .unwrap()
            .unwrap();
    let EncodedPair {
        forward: legacy, ..
    } = pair_with_ranges(a, b, &ranges, PairMode::Journal).unwrap();
    let mut live = a.0.clone();
    let mut cache = Some(first.clone());
    let (_, replay) = apply_local(&local, &mut live, a.1, &mut cache)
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
        let PlacedContent::Inline(inline) = &mut typed.tracks[1].make_mut().placements[0].content
        else {
            unreachable!()
        };
        let ClipContent::Instrument(clip) = &mut inline.make_mut().content else {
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

    let mut bad = decode_local(&local).unwrap();
    bad.text[0].insert = "E4 q".into();
    let malformed = encode_version(LOCAL_HEADER, &bad).unwrap();
    let (mut typed, mut text) = (a.0.clone(), a.1.to_owned());
    let mut cached = Some(first);
    assert!(apply_cached(&malformed, &mut typed, &mut text, &mut cached).is_err());
    assert_eq!((&typed, text.as_str()), a);
    assert!(cached.is_some());
    assert!(
        apply_cached(&legacy, &mut typed, &mut text, &mut cached)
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
    let EncodedPair { forward, .. } = local_pair(
        (old, initial.text()),
        (new, next.text()),
        &ranges,
        owner,
        (&first, &second),
        PairMode::Journal,
    )
    .unwrap()
    .unwrap();

    let mut typed = old.clone();
    typed.tracks[0].make_mut().placements[0].trim = Some(Level::Db(0.0));
    assert_eq!(&typed, old);
    let mut text = initial.text().to_owned();
    let mut cache = Some(first);
    assert_eq!(
        apply_cached(&forward, &mut typed, &mut text, &mut cache)
            .unwrap_err()
            .to_string(),
        "Clip history base changed"
    );

    let mut disguised = new.clone();
    disguised.tracks[0].make_mut().name = "altered".into();
    let mut patch = decode_local(&forward).unwrap();
    patch.project = LocalEdit::between(old, &disguised, owner).unwrap();
    let malformed = encode_version(LOCAL_HEADER, &patch).unwrap();
    let mut typed = old.clone();
    assert!(apply_cached(&malformed, &mut typed, &mut text, &mut cache).is_err());
    assert_eq!((&typed, text.as_str()), (old, initial.text()));
    assert!(verify_result(&forward, &disguised, next.text()).is_err());

    apply_cached(&forward, &mut typed, &mut text, &mut cache).unwrap();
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
    let EncodedPair {
        forward, inverse, ..
    } = local_pair(
        (old.project(), old.text()),
        (new.project(), new.text()),
        &ranges,
        owner,
        (&first, &second),
        PairMode::Journal,
    )
    .unwrap()
    .unwrap();
    let mut typed = old.project().clone();
    let mut source = old.text().to_owned();
    let mut cache = Some(first);
    for (bytes, negative, text) in [(&forward, false, new.text()), (&inverse, true, old.text())] {
        apply_cached(bytes, &mut typed, &mut source, &mut cache).unwrap();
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
    let EncodedPair {
        forward, inverse, ..
    } = local_pair(
        (old.project(), old.text()),
        (new.project(), new.text()),
        &ranges,
        owner,
        (&first, &second),
        PairMode::Journal,
    )
    .unwrap()
    .unwrap();
    let mut typed = old.project().clone();
    let mut source = old.text().to_owned();
    let mut cache = Some(first);
    for (bytes, expected) in [(&forward, &new), (&inverse, &old)] {
        apply_cached(bytes, &mut typed, &mut source, &mut cache).unwrap();
        assert_eq!(source, expected.text());
        assert_eq!(pan_sign(&typed), pan_sign(expected.project()));
    }
}

#[test]
fn scoped_clip_mix_history_restores_instrument_pan_sign() {
    check_clip_mix_history("  - keys | preset: p, pan: -0\n    C4 q", |clip| {
        clip.instruments[0].main_mix.as_ref().unwrap().pan.unwrap()
    });
}

#[test]
fn scoped_clip_mix_history_restores_output_route_pan_sign() {
    check_clip_mix_history(
        "  - keys | preset: p\n    C4 q\n  - keys.out2 | routes: [master: {pan: -0}]",
        |clip| clip.outputs[0].mix.routes.effective()[0].pan.unwrap(),
    );
}

#[test]
fn cross_track_history_reuses_intervening_declarations_in_both_directions() {
    const MOVED: &str = "  clip: moved [2 - 3], name: run\r\n";
    let placeholder = format!("//{}\r\n", " ".repeat(MOVED.len() - 4));
    let filler = "    D4 q // retained 🎵\r\n".repeat(6_000);
    let source = format!(
        "@preset p | source: builtin\r\n\
         @clip moved\r\n  - keys | preset: p\r\n    C4 q\r\n\
         @clip idle | length: q\r\n\
         @track first\r\n  clip: idle [0 - 1]\r\n{placeholder}\
         @clip filler\r\n  - keys | preset: p\r\n{filler}\
         @track middle\r\n\
         @track final\r\n{MOVED}"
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
        let EncodedPair {
            forward,
            inverse,
            provisional,
        } = local_pair(
            b,
            a,
            &ranges,
            owner,
            (&original, &next),
            PairMode::WithProvisionalInverse,
        )
        .unwrap()
        .unwrap();
        let rollback = local_inverse(a, b, &ranges, owner, (&next, &original))
            .unwrap()
            .unwrap();
        assert_eq!(provisional.as_ref(), Some(&rollback));
        assert_eq!(describe(&rollback).unwrap().changes, []);
        assert_eq!(describe(&forward).unwrap(), super::super::changes(b.0, a.0));
        assert_eq!(describe(&inverse).unwrap(), super::super::changes(a.0, b.0));
        let wire = decode_local(&forward).unwrap();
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
        assert!(apply_cached(&bad, &mut typed, &mut text, &mut cache).is_err());
        assert_eq!((&typed, text.as_str()), b);
        take_proof_work();
        let applied = apply_cached(&forward, &mut typed, &mut text, &mut cache)
            .unwrap()
            .unwrap();
        assert!(matches!(applied.owner, EditOwner::Tracks(0, 2)));
        assert_eq!(applied.ranges, ranges);
        assert!(applied.placement_slot.is_none());
        assert_eq!((&typed, text.as_str()), a);
        verify_result(&forward, &typed, &text).unwrap();
        take_proof_work();
        apply_cached(&inverse, &mut typed, &mut text, &mut cache).unwrap();
        assert_eq!((&typed, text.as_str()), b);
        let restored = cache.as_ref().unwrap();
        assert_eq!(take_proof_work(), (source_size(restored), 2));
        description(restored, b.0);
        apply(&forward, &mut typed, &mut text).unwrap();
        apply(&rollback, &mut typed, &mut text).unwrap();
        assert_eq!((&typed, text.as_str()), b);
    }
}

#[test]
fn scoped_distant_edits_materialize_only_the_replacement_owner() {
    let retained = "    D4 q // retained 🎵 source\r\n".repeat(256);
    let previous_notes = format!("    C4 q // old 🎸\r\n{retained}    E4 q\r\n");
    let next_notes = format!("    F4 q // 変更 🎹\r\n{retained}    G4 q // new tail\r\n");
    let source = fixture().replace("    C4 q\r\n", &previous_notes);
    let initial = OwnedEditSession::open(&source, Default::default()).unwrap();
    let (next, _) = refresh(&initial, &previous_notes, &next_notes);
    let owner = EditOwner::Clip(0);
    let before = (initial.project(), initial.text());
    let after = (next.project(), next.text());
    let original = Proof::new(before.0, &initial).unwrap();
    let revised = original.revise(after.0, &initial, &next, owner).unwrap();
    let ranges = source_edits(before.1, after.1);
    assert!(ranges.len() >= 2);
    let EncodedPair {
        forward, inverse, ..
    } = local_pair(
        before,
        after,
        &ranges,
        owner,
        (&original, &revised),
        PairMode::Journal,
    )
    .unwrap()
    .unwrap();
    let (mut typed, mut text) = (before.0.clone(), before.1.to_owned());
    let mut cached = Some(original.clone());

    FRAGMENT_BYTES.set(0);
    let mut bad = decode_local(&forward).unwrap();
    bad.text[0].start = before.1.find("old 🎸").unwrap() + "old ".len() + 1;
    assert!(check_local_delta(bad, &typed, &text, &original).is_err());

    let mut bad = decode_local(&forward).unwrap();
    bad.text.resize_with(MAX_TEXT_EDITS + 1, || TextEdit {
        start: 0,
        removed: 0,
        insert: String::new(),
    });
    assert!(check_local_delta(bad, &typed, &text, &original).is_err());

    let mut stale = typed.clone();
    stale.clips[0].make_mut().color = Some("blue".into());
    assert_eq!(
        apply_cached(&forward, &mut stale, &mut text, &mut cached)
            .unwrap_err()
            .to_string(),
        "Clip history base changed"
    );
    assert_eq!(text, before.1);
    assert_eq!(FRAGMENT_BYTES.replace(0), 0);

    let hint = apply_cached(&forward, &mut typed, &mut text, &mut cached)
        .unwrap()
        .unwrap();
    assert_eq!(hint.ranges, ranges);
    assert_eq!((&typed, text.as_str()), after);
    assert_eq!(
        FRAGMENT_BYTES.replace(0),
        revised.range(owner).unwrap().len()
    );
    apply_cached(&inverse, &mut typed, &mut text, &mut cached).unwrap();
    assert_eq!((&typed, text.as_str()), before);
    assert_eq!(
        FRAGMENT_BYTES.replace(0),
        original.range(owner).unwrap().len()
    );
}

#[test]
fn scoped_placement_history_skips_retained_inline_bodies() {
    let neighbor = format!(
        "  @clip neighbor [8 - 12]\r\n    - pad | preset: p\r\n{}",
        "      G4 q // retained sibling 🎵\r\n".repeat(2_000)
    );
    let source = fixture().replace("// exact tail", &format!("{neighbor}// exact tail"));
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
    let EncodedPair {
        forward, inverse, ..
    } = local_pair(
        before,
        after,
        &ranges,
        owner,
        (&original, &revised),
        PairMode::Journal,
    )
    .unwrap()
    .unwrap();
    assert_eq!(subtrees::take_inline_body_comparisons(), 0);

    let (mut typed, mut text) = (before.0.clone(), before.1.to_owned());
    let mut cached = Some(original);
    for (bytes, expected) in [(&forward, after), (&inverse, before)] {
        let hint = apply_cached(bytes, &mut typed, &mut text, &mut cached)
            .unwrap()
            .unwrap();
        assert_eq!(hint.placement_slot, Some(0));
        assert_eq!((&typed, text.as_str()), expected);
    }
    assert_eq!(subtrees::take_inline_body_comparisons(), 0);

    let detached_source = source.replacen("G4 q", "D4 q", 1);
    let detached = OwnedEditSession::open(&detached_source, Default::default()).unwrap();
    assert!(!same_placement(
        &before.0.tracks[1].placements[1],
        &detached.project().tracks[1].placements[1],
    ));
    assert_eq!(subtrees::take_inline_body_comparisons(), 1);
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
        let EncodedPair {
            forward, inverse, ..
        } = local_pair(
            before,
            after,
            &ranges,
            owner,
            (&original, &revised),
            PairMode::Journal,
        )
        .unwrap()
        .unwrap();
        assert_eq!(subtrees::take_point_comparisons(), 2 * COUNT);
        assert!(forward.len() < 2_048 && inverse.len() < 2_048);

        let (mut typed, mut text) = (before.0.clone(), before.1.to_owned());
        let mut cached = Some(original.clone());
        for (bytes, (expected, source)) in [(&forward, after), (&inverse, before)] {
            apply_cached(bytes, &mut typed, &mut text, &mut cached).unwrap();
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
