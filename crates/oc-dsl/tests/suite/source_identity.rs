//! Source edits preserve the identities of their authored owners.

use oc_dsl::authored::{ClipContent, IdentityError, parse, reconcile_identity};

#[test]
fn effect_reorder_takes_ids_from_content_and_refuses_stale_fx_selector() {
    let base = r#"@preset tone | source: builtin
  effects:
    - compression: ratio=2:1
    - compression: ratio=4:1
@clip vox
  - voice | preset: tone
    @0 C4 q
@clip lane | automation: preset(tone).out(main).fx1.ratio
  @2 50%
"#;
    let old = parse(base).unwrap();
    let first = old.presets[0].effects[0].chain[0].id;
    let second = old.presets[0].effects[0].chain[1].id;
    let moved = r#"@preset tone | source: builtin
  effects:
    - compression: ratio=4:1
    - compression: ratio=2:1
@clip vox
  - voice | preset: tone
    @0 C4 q
@clip lane | automation: preset(tone).out(main).fx1.ratio
  @2 50%
"#;
    let parsed = parse(moved).unwrap();
    assert!(matches!(
        reconcile_identity(&old, &parsed),
        Err(IdentityError::ReferenceRebound { .. })
    ));

    // Rewriting the selector to follow the original effect makes the same
    // order a valid, identity-preserving edit.
    let rewritten = moved.replace("fx1.ratio", "fx2.ratio");
    let parsed = parse(&rewritten).unwrap();
    let next = reconcile_identity(&old, &parsed).unwrap();
    assert_eq!(next.presets[0].effects[0].chain[0].id, second);
    assert_eq!(next.presets[0].effects[0].chain[1].id, first);
    let ClipContent::Automation(automation) = &next.clips[1].content else {
        panic!("automation clip")
    };
    assert!(automation.target.canonical_text().contains("fx2"));
}

#[test]
fn effect_reorder_without_a_selector_keeps_every_id() {
    let base = r#"@preset tone | source: builtin
  effects:
    - compression: ratio=2:1
    - compression: ratio=4:1
@clip vox
  - voice | preset: tone
    @0 C4 q
"#;
    let old = parse(base).unwrap();
    let first = old.presets[0].effects[0].chain[0].id;
    let second = old.presets[0].effects[0].chain[1].id;
    let moved = base.replace(
        "    - compression: ratio=2:1\n    - compression: ratio=4:1",
        "    - compression: ratio=4:1\n    - compression: ratio=2:1",
    );
    let next = reconcile_identity(&old, &parse(&moved).unwrap()).unwrap();
    assert_eq!(next.presets[0].effects[0].chain[0].id, second);
    assert_eq!(next.presets[0].effects[0].chain[1].id, first);
}

#[test]
fn adjacent_notes_follow_their_own_events() {
    let base = r#"@preset tone | source: builtin
@clip line
  - voice | preset: tone
    @1 C4 q
    @2 D4 q
@track row
  clip: line [0 - 1]
"#;
    let old = parse(base).unwrap();
    let ClipContent::Instrument(content) = &old.clips[0].content else {
        panic!("instrument clip")
    };
    let first = content.instruments[0].events[0].id;
    let second = content.instruments[0].events[1].id;
    let moved = base.replace("@1 C4 q\n    @2 D4 q", "@2 D4 q\n    @1 C4 q");
    let next = reconcile_identity(&old, &parse(&moved).unwrap()).unwrap();
    let ClipContent::Instrument(content) = &next.clips[0].content else {
        panic!("instrument clip")
    };
    assert_eq!(content.instruments[0].events[0].id, second);
    assert_eq!(content.instruments[0].events[1].id, first);
}

#[test]
fn anonymous_shared_placements_follow_their_pass() {
    let base = r#"@preset tone | source: builtin
@clip line
  - voice | preset: tone
    @0 C4 q
@track row
  clip: line [0 - 1]
  clip: line [1 - 2]
"#;
    let old = parse(base).unwrap();
    let first = old.tracks[0].placements[0].id;
    let second = old.tracks[0].placements[1].id;
    let moved = base.replace(
        "  clip: line [0 - 1]\n  clip: line [1 - 2]",
        "  clip: line [1 - 2]\n  clip: line [0 - 1]",
    );
    let next = reconcile_identity(&old, &parse(&moved).unwrap()).unwrap();
    let by_pass = |start: &str| {
        next.tracks[0]
            .placements
            .iter()
            .find(|placement| placement.pass.start.canonical_clip_text() == start)
            .unwrap()
            .id
    };
    assert_eq!(by_pass("0"), first);
    assert_eq!(by_pass("1"), second);
}

#[test]
fn a_removed_identity_is_never_reassigned_to_a_new_object() {
    let base = r#"@preset tone | source: builtin
@clip line
  - voice | preset: tone
    @0 C4 q
"#;
    let old = parse(base).unwrap();
    let removed = old.clips[0].id;
    let mut text = base.to_owned();
    text.push_str("@clip extra\n  - second | preset: tone\n    @0 E4 q\n");
    let next = reconcile_identity(&old, &parse(&text).unwrap()).unwrap();
    let new_clip = next.clips.iter().find(|clip| clip.name == "extra").unwrap();
    assert_ne!(new_clip.id, removed);
    assert!(new_clip.id.0 > old.checked_last_id().unwrap());
}

#[test]
fn groups_and_shared_references_remap_after_placement_reorder() {
    let base = r#"@preset tone | source: builtin
@clip line
  - voice | preset: tone
    @0 C4 q
@track row
  clip: line [0 - 1], name: first
  clip: line [1 - 2], name: second
@group g | members: [first, second]
"#;
    let old = parse(base).unwrap();
    let first = old.tracks[0].placements[0].id;
    let second = old.tracks[0].placements[1].id;
    let moved = base.replace(
        "  clip: line [0 - 1], name: first\n  clip: line [1 - 2], name: second",
        "  clip: line [1 - 2], name: second\n  clip: line [0 - 1], name: first",
    );
    let next = reconcile_identity(&old, &parse(&moved).unwrap()).unwrap();
    assert_eq!(next.placement_groups[0].members, vec![first, second]);
}

// Focused GUI contract tests live next to Candidate::parse_edit:
// - refused reorder leaves revision/source/undo unchanged;
// - accepted selector rewrite creates exactly one undo entry;
// - place selection follows IDs across accepted raw source reorder.

#[test]
fn a_later_edit_cannot_reuse_an_id_retired_by_an_earlier_deletion() {
    let old = parse(
        r#"@clip a | sample: "a.wav"

@clip b | sample: "b.wav"

@track first
  clip: a [0 - 1]
@track last
  clip: b [0 - 1]"#,
    )
    .unwrap();
    let retired = old.checked_last_id().unwrap();
    let deleted = parse(
        r#"@clip a | sample: "a.wav"

@track first
  clip: a [0 - 1]"#,
    )
    .unwrap();
    let current = reconcile_identity(&old, &deleted).unwrap();
    let added = parse(
        r#"@clip a | sample: "a.wav"

@clip c | sample: "c.wav"

@track first
  clip: a [0 - 1]
@track another
  clip: c [0 - 1]"#,
    )
    .unwrap();
    let current = reconcile_identity(&current, &added).unwrap();
    assert!(current.tracks[1].id.0 > retired);
    assert!(current.tracks[1].placements[0].id.0 > retired);
}

#[test]
fn unchanged_sidechain_slot_cannot_follow_a_reordered_effect_chain() {
    let source = "@bus key | routes: [bus(receiver).fx1.sidechain1]
@bus receiver
  effects:
    - compression: ratio=2:1
    - compression: ratio=4:1";
    let initial = parse(source).unwrap();
    let reordered = source.replace(
        "ratio=2:1
    - compression: ratio=4:1",
        "ratio=4:1
    - compression: ratio=2:1",
    );
    let unchanged = parse(&reordered).unwrap();
    assert_eq!(
        reconcile_identity(&initial, &unchanged).unwrap_err(),
        IdentityError::ReferenceRebound { owner: "sidechain" }
    );
    let rewritten = parse(&reordered.replace(".fx1.", ".fx2.")).unwrap();
    assert!(reconcile_identity(&initial, &rewritten).is_ok());
}

#[test]
fn reordered_inline_clips_and_their_event_and_performance_ids_follow_their_definitions() {
    let first = r#"@preset p | source: builtin
@clip first
  - x | preset: p
    @0 C4 q

@clip second
  - x | preset: p
    @0 E4 q

@track line
  clip: first [0 - 1]
  clip: second [1 - 2]"#;
    let second = r#"@preset p | source: builtin
@clip second
  - x | preset: p
    @0 E4 q

@clip first
  - x | preset: p
    @0 C4 q

@track line
  clip: second [1 - 2]
  clip: first [0 - 1]"#;
    let initial = parse(first).unwrap();
    let next = reconcile_identity(&initial, &parse(second).unwrap()).unwrap();
    assert_eq!(
        next.tracks[0].placements[1],
        initial.tracks[0].placements[0]
    );
    assert_eq!(
        next.tracks[0].placements[0],
        initial.tracks[0].placements[1]
    );
    let before = initial
        .schedule()
        .unwrap()
        .instances
        .into_keys()
        .collect::<Vec<_>>();
    let after = next
        .schedule()
        .unwrap()
        .instances
        .into_keys()
        .collect::<Vec<_>>();
    assert_eq!(before, after);
}

#[test]
fn a_scoped_effect_replacement_identifies_which_identical_insert_changes() {
    use oc_dsl::authored::{IdentityAnchor, reconcile_identity_with_anchor};
    let base = parse(
        "@bus b
  effects:
    - compression: ratio=2:1
    - compression: ratio=2:1",
    )
    .unwrap();
    let parsed = parse(
        "@bus b
  effects:
    - compression: ratio=2:1
    - compression: ratio=4:1",
    )
    .unwrap();
    assert!(matches!(
        reconcile_identity(&base, &parsed),
        Err(IdentityError::Ambiguous { .. })
    ));
    let old = &base.buses[0].effects;
    let anchor = IdentityAnchor::Effect(old[1].id, parsed.buses[0].effects[1].id);
    let next = reconcile_identity_with_anchor(&base, &parsed, Some(anchor)).unwrap();
    assert_eq!(next.buses[0].effects[0].id, old[0].id);
    assert_eq!(next.buses[0].effects[1].id, old[1].id);
}

#[test]
fn unreferenced_leaf_edits_allocate_fresh_ids_without_ambiguity_refusal() {
    // 1. Adding/changing multiple unpositioned/identical events inside an instrument clip.
    let before_notes = "@preset p | source: builtin\n@clip melody\n  - lead | preset: p\n    @0 C4 q\n    @1 C4 q\n";
    let after_notes = "@preset p | source: builtin\n@clip melody\n  - lead | preset: p\n    @0 C4 q\n    @1 D4 q\n    @2 E4 q\n    @3 C4 q\n";
    let base = parse(before_notes).unwrap();
    let parsed = parse(after_notes).unwrap();
    let next = reconcile_identity(&base, &parsed).unwrap();
    assert_eq!(next.clips[0].id, base.clips[0].id);
    if let (ClipContent::Instrument(old), ClipContent::Instrument(new)) =
        (&base.clips[0].content, &next.clips[0].content)
    {
        assert_eq!(new.instruments[0].id, old.instruments[0].id);
        assert_eq!(new.instruments[0].events.len(), 4);
    } else {
        panic!("expected instrument clip");
    }

    // 2. Adding/changing multiple automation points.
    let before_auto = "@clip env | automation: master.vol\n  @1 50%\n  @2 50%\n";
    let after_auto =
        "@clip env | automation: master.vol\n  @1 25%\n  @2 75%\n  @3 100%\n  @4 100%\n";
    let base = parse(before_auto).unwrap();
    let parsed = parse(after_auto).unwrap();
    let next = reconcile_identity(&base, &parsed).unwrap();
    assert_eq!(next.clips[0].id, base.clips[0].id);

    // 3. Adding/editing multiple unnamed placements on a track row.
    let before_track = "@preset p | source: builtin\n@clip hit\n  - kick | preset: p\n    @0 C2 q\n@track drums\n  clip: hit [1:1 - 2:1]\n  clip: hit [2:1 - 3:1]\n";
    let after_track = "@preset p | source: builtin\n@clip hit\n  - kick | preset: p\n    @0 C2 q\n@track drums\n  clip: hit [1:1 - 2:1]\n  clip: hit [3:1 - 4:1]\n  clip: hit [5:1 - 6:1]\n  clip: hit [7:1 - 8:1]\n";
    let base = parse(before_track).unwrap();
    let parsed = parse(after_track).unwrap();
    let next = reconcile_identity(&base, &parsed).unwrap();
    assert_eq!(next.tracks[0].id, base.tracks[0].id);
    assert_eq!(next.tracks[0].placements.len(), 4);
}
