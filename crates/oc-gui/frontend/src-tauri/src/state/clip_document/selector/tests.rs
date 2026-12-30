use super::*;
use crate::state::clip_document::Candidate;
use oc_dsl::{
    authored::{self, PlaybackLength},
    probe,
};

const SOURCE: &str = r#"@project
  time_signature: 6/8
    @2:1 4/4
  tempo: 120
    @2:1 60
@section verse [2:1 - 3:1]
@preset p | source: builtin, plugin: "builtin.open_synth"
@clip "Lead \"(A),\"" | length: 6q
  - keys | preset: p
    @0q C4 2q
    @1q D4 q
    @2q E4 3q
    @3q F4 q
    @4q G4 q
  - bass | preset: p
    @0q C3 q
@clip "123" | length: q
@clip sweep | automation: master.vol, length: 9q
  @0q 50%
  @2q 40%
  @4q 20%
  @6q 40%
  @8q 70%
@track "Keys row"
  clip: "Lead \"(A),\"" [0q - 4q], loop: 9q, name: repeat, offset: 1q
  clip: "Lead \"(A),\"" [3q - 4q], name: later
"#;

const KEYS: &str = r#"clip("Lead \"(A),\"").instrument(keys)"#;

fn q(value: i128) -> Rational {
    Rational::from_i128(value)
}

fn resolve<'a>(input: &str, document: &'a ClipDocument) -> ResolvedSelector<'a> {
    Selector::parse(input).unwrap().resolve(document).unwrap()
}

fn ordinals(group: &MatchedEvents) -> Vec<usize> {
    group.events.iter().map(|event| event.ordinal).collect()
}

#[test]
fn typed_addresses_require_escaping_and_reject_incompatible_steps() {
    let doc = Candidate::parse(SOURCE.to_owned()).unwrap().document;
    let named = resolve(KEYS, &doc).events().unwrap();
    let id = named[0].instrument.unwrap();
    let numeric = format!("clip({}).instrument({})", named[0].clip.id().0, id.0);
    assert_eq!(
        resolve(&numeric, &doc).events().unwrap()[0].instrument,
        Some(id)
    );
    assert!(matches!(
        resolve(r#"clip("123")"#, &doc).root,
        ResolvedRoot::Clip(_)
    ));

    for invalid in [
        "placement(repeat).pass(0)",
        "placement(repeat).instrument(keys).pass(2)",
        "project.range(0q,1q).range(1q,2q)",
        "clip(a).section(verse)",
        "track(Keys row)",
        "track(Keys-row)",
        "track(row).range(0q,1q,Overlap)",
        "track(row).",
        "track(row) trailing",
    ] {
        assert_eq!(
            Selector::parse(invalid).unwrap_err().code,
            "clip.selector_syntax",
            "{invalid}"
        );
    }
    for (invalid, code) in [
        (
            r#"clip("Lead \"(A),\"").range(1:1,2:1)"#,
            "clip.selector_time",
        ),
        (
            r#"clip("Lead \"(A),\"").range(0s,1s)"#,
            "clip.selector_time",
        ),
        ("clip(99999999)", "clip.selector_missing"),
        ("placement(repeat).pass(4)", "clip.selector_missing"),
        ("project.range(4q,4q)", "clip.selector_time"),
    ] {
        let issue = Selector::parse(invalid)
            .unwrap()
            .resolve(&doc)
            .err()
            .unwrap();
        assert_eq!(issue.code, code, "{invalid}");
    }
}

#[test]
fn definition_matches_onsets_and_spans_at_half_open_boundaries() {
    let doc = Candidate::parse(SOURCE.to_owned()).unwrap().document;
    let read = |tail| {
        let groups = resolve(&format!("{KEYS}{tail}"), &doc).events().unwrap();
        assert_eq!(groups.len(), 1);
        ordinals(&groups[0])
    };
    assert_eq!(read(".range(3,4)"), vec![3]);
    assert_eq!(read(".range(3q,4q,onset)"), vec![3]);
    assert_eq!(read(".range(3q,4q,overlap)"), vec![2, 3]);
    assert_eq!(read(".range(2q,3q,overlap)"), vec![2]);
    assert_eq!(read(".range(1/2q,1q)"), Vec::<usize>::new());
    assert_eq!(read(".range(1/2q,1q,overlap)"), vec![0]);
}

#[test]
fn pass_keeps_written_and_trimmed_coordinates_distinct() {
    let doc = Candidate::parse(SOURCE.to_owned()).unwrap().document;
    let id = doc.project.tracks[0].placements[0].id;
    let target = format!("placement({}).pass(2).instrument(keys)", id.0);
    let onset = resolve(&format!("{target}.range(4q,5q)"), &doc)
        .events()
        .unwrap();
    assert_eq!(ordinals(&onset[0]), vec![1]);
    let overlap = resolve(&format!("{target}.range(4q,5q,overlap)"), &doc)
        .events()
        .unwrap();
    assert_eq!(ordinals(&overlap[0]), vec![0, 1]);
    let occurrence = overlap[0].occurrence.unwrap();
    assert_eq!(
        (
            occurrence.pass,
            occurrence.start,
            occurrence.end,
            occurrence.origin
        ),
        (2, q(4), q(8), q(3))
    );
    let carried = overlap[0].events[0];
    assert_eq!(
        (carried.source_start, carried.source_end),
        (q(0), Some(q(2)))
    );
    assert_eq!(carried.written_project_start, Some(q(3)));
    assert_eq!(
        (carried.project_start, carried.project_end),
        (Some(q(4)), Some(q(5)))
    );

    let last = resolve(
        "placement(repeat).pass(3).instrument(keys).range(8q,9q)",
        &doc,
    )
    .events()
    .unwrap();
    assert_eq!(ordinals(&last[0]), vec![1]);
    assert_eq!(last[0].occurrence.unwrap().end, q(9));
    assert_eq!(last[0].events[0].project_end, Some(q(9)));
}

#[test]
fn sections_and_mapped_ranges_resolve_to_the_same_project_clock() {
    let doc = Candidate::parse(SOURCE.to_owned()).unwrap().document;
    let section = resolve("project.section(verse)", &doc).range.unwrap();
    let bars = resolve("project.range(2:1,3:1)", &doc).range.unwrap();
    let elapsed = resolve("project.range(1.5s,5.5s)", &doc).range.unwrap();
    for range in [section, bars, elapsed] {
        assert_eq!(
            (range.start, range.end, range.mode),
            (q(3), q(7), MatchMode::Onset)
        );
    }
    let compound = resolve("project.range(1:2,1:3)", &doc).range.unwrap();
    assert_eq!(compound.start, Rational::new(1, 2).unwrap());
    assert_eq!(compound.end, q(1));
}

#[test]
fn elapsed_offsets_and_events_resolve_in_each_pass_clock() {
    let doc = Candidate::parse(
        "@project\n  tempo: 120\n    @2:1 60\n\
         @preset p | source: builtin, plugin: \"builtin.open_synth\"\n\
         @clip line | length: 4q\n  - keys | preset: p\n    @0.75s D4 q\n\
         @track row\n  clip: line [2q - 4q], x2, offset: 0.5s, name: clocked\n"
            .to_owned(),
    )
    .unwrap()
    .document;
    let first = resolve("placement(clocked).pass(1).range(1s,1.5s)", &doc)
        .events()
        .unwrap();
    let second = resolve("placement(clocked).pass(2).range(2s,2.5s)", &doc)
        .events()
        .unwrap();
    assert_eq!(first[0].occurrence.unwrap().origin, q(1));
    assert_eq!(second[0].occurrence.unwrap().origin, q(3));
    assert_eq!(
        first[0].events[0].source_start,
        Rational::new(3, 2).unwrap()
    );
    assert_eq!(
        second[0].events[0].source_start,
        Rational::new(5, 4).unwrap()
    );
    assert_eq!(
        resolve("clip(line).range(0q,2q)", &doc)
            .events()
            .unwrap_err()
            .code,
        "clip.selector_time"
    );
}

#[test]
fn onset_placements_and_events_use_their_own_attack_times() {
    let doc = Candidate::parse(SOURCE.to_owned()).unwrap().document;
    let track = r#"track("Keys row")"#;
    let onset = resolve(&format!("{track}.range(2:1,3:1)"), &doc);
    let placements = onset.placements().unwrap();
    assert_eq!(placements.len(), 1);
    assert_eq!(
        placements[0].placement,
        doc.project.tracks[0].placements[1].id
    );
    let events = onset.events().unwrap();
    assert!(
        events
            .iter()
            .any(|group| group.occurrence.unwrap().pass == 2 && !group.events.is_empty())
    );

    let overlap = resolve(&format!("{track}.range(2:1,3:1,overlap)"), &doc)
        .placements()
        .unwrap();
    assert_eq!(overlap.len(), 2);
    assert_eq!(
        (overlap[0].start, overlap[0].end, overlap[0].pass_count),
        (q(0), q(9), 3)
    );
    assert_eq!(
        (overlap[0].clipped_start, overlap[0].clipped_end),
        (q(3), q(7))
    );
    assert_eq!(overlap[1].placement, placements[0].placement);
    let overview = onset.overview().unwrap();
    assert_eq!(
        overview
            .iter()
            .map(|item| item.placement)
            .collect::<Vec<_>>(),
        overlap
            .iter()
            .map(|item| item.placement)
            .collect::<Vec<_>>()
    );
    assert_eq!(resolve(KEYS, &doc).placements().unwrap().len(), 2);
}

#[test]
fn indexed_names_follow_a_local_transfer_and_a_renamed_source() {
    use crate::{
        commands::clip_operation::{Action, ClipOperation},
        tool_registry::arguments::ProjectRevision,
    };

    let original = Candidate::parse(
        r#"@preset p | source: builtin
@clip inline_take
  - keys | preset: p
    @0q C4 q

@clip stub | length: q

@track from
  clip: inline_take [0q - 4q], name: take
@track to
  clip: stub [0q - 1q]
"#
        .into(),
    )
    .unwrap();
    let project = &original.document.project;
    let placement_id = project.tracks[0].placements[0].id;
    let request = ClipOperation {
        action: Action::Move,
        placement_id: placement_id.0,
        track_id: Some(project.tracks[1].id.0),
        start: Some("8q".into()),
        edge: None,
        position: None,
        name: None,
        delta_quarters: None,
        expected_revision: ProjectRevision(project.revision),
        expected_content_epoch: None,
    };
    let moved = request
        .stage_in_session(
            project.clone(),
            original.document.session.as_ref(),
            &original.source,
        )
        .unwrap()
        .into_candidate();
    assert!(moved.document.local_edit_from(&original.document).is_some());
    let clip = resolve("clip(inline_take)", &moved.document);
    assert!(matches!(
        clip.root,
        ResolvedRoot::Clip(DefinitionSlot::TopLevel { index: 0, .. })
    ));
    let inline = moved
        .document
        .project
        .definition_slots()
        .find(|(_, def)| def.name == "inline_take")
        .unwrap()
        .0;
    let numeric = format!("clip({})", inline.id().0);
    assert!(
        matches!(resolve(&numeric, &moved.document).root, ResolvedRoot::Clip(slot) if slot == inline)
    );
    let item = resolve("placement(take)", &moved.document)
        .placements()
        .unwrap()[0];
    assert_eq!((item.row, item.slot, item.placement), (1, 1, placement_id));

    let renamed = Candidate::parse_edit(
        moved
            .source
            .replace("name: take", "name: new_take")
            .replace("inline_take", "new_inline"),
        &moved.document.project,
    )
    .unwrap();
    assert_eq!(
        resolve("placement(new_take)", &renamed.document)
            .placements()
            .unwrap()[0]
            .row,
        1
    );
    assert!(matches!(
        resolve("clip(new_inline)", &renamed.document).root,
        ResolvedRoot::Clip(DefinitionSlot::TopLevel { index: 0, .. })
    ));
    for expired in ["placement(take)", "clip(inline_take)"] {
        assert_eq!(
            Selector::parse(expired)
                .unwrap()
                .resolve(&renamed.document)
                .err()
                .unwrap()
                .code,
            "clip.selector_missing"
        );
    }
}

#[test]
fn point_ranges_never_synthesize_interpolated_values() {
    let doc = Candidate::parse(SOURCE.to_owned()).unwrap().document;
    for suffix in ["", ",onset", ",overlap"] {
        let groups = resolve(&format!("clip(sweep).range(2q,6q{suffix})"), &doc)
            .events()
            .unwrap();
        assert_eq!(ordinals(&groups[0]), vec![1, 2]);
        assert!(groups[0].instrument.is_none());
        assert!(
            groups[0]
                .events
                .iter()
                .all(|point| point.source_end.is_none())
        );
    }
    let groups = resolve("clip(sweep).range(1q,2q)", &doc).events().unwrap();
    assert!(groups[0].events.is_empty());
}

#[test]
fn repeats_are_bounded_by_the_intersection_before_event_expansion() {
    let mut project = authored::parse(SOURCE).unwrap();
    project.tracks[0].make_mut().placements[0].loop_length =
        Some(PlaybackLength::Quarters(q(4_000_004)));
    let doc = ClipDocument::new(project, None, &[]);
    let probe = probe::scope();
    let close = resolve(r#"track("Keys row").range(900001:2,900001:3)"#, &doc)
        .events()
        .unwrap();
    assert_eq!(close.len(), 1);
    assert_eq!(close[0].occurrence.unwrap().pass, 900_001);
    assert_eq!(ordinals(&close[0]), vec![1]);
    assert_eq!(probe.work(probe::Stage::ScheduledPass), 0);
    let too_large = resolve("placement(repeat).instrument(keys)", &doc)
        .events()
        .unwrap_err();
    assert_eq!(too_large.code, "clip.selector_limit");
}

#[test]
fn readback_rebinds_names_and_preserves_the_time_filter_after_copying() {
    let scope =
        Selector::parse("placement(5).pass(2).instrument(6).range(1:1,2:1,overlap)").unwrap();
    let text = scope
        .into_placement_readback(Some("A \"(B)\""))
        .bind(PlacementId(7))
        .unwrap();
    assert_eq!(
        text,
        r#"placement(7).instrument("A \"(B)\"").range(1:1,2:1,overlap)"#
    );
    assert!(Selector::parse(&text).is_ok());
    let scope = Selector::parse(r#"track(guide).section("one, two")"#).unwrap();
    let text = scope
        .into_placement_readback(None)
        .bind(PlacementId(8))
        .unwrap();
    assert_eq!(text, r#"placement(8).section("one, two")"#);
    assert!(Selector::parse(&text).is_ok());
    assert!(
        Selector::parse("track(T).instrument(v)")
            .unwrap_err()
            .message
            .contains("placement(id)")
    );
}

#[test]
fn installed_declaration_orders_bound_hits_and_misses_and_keep_ambiguity_order() {
    use std::cell::Cell;
    let mut source =
        String::from("@bus z\n@bus a\n@preset z | source: builtin\n@preset a | source: builtin\n");
    for i in (0..1024).rev() {
        source.push_str(&format!("@track row_{i:04}\n"));
    }
    source.push_str("@track duplicate\n@track duplicate\n");
    let doc = Candidate::parse(source).unwrap().document;
    let p = &doc.project;
    let order = &doc.integrity().unwrap().declarations;
    let reads = Cell::new(0);
    for key in ["row_0000", "row_0512", "row_1023", "absent"] {
        reads.set(0);
        let found = declarations::named("track", Some(&order.tracks), &p.tracks, key, |row| {
            reads.set(reads.get() + 1);
            (&row.name, Some(row.id.0))
        });
        assert!(reads.get() <= 14, "{key} inspected {} rows", reads.get());
        if key == "absent" {
            assert_eq!(found.unwrap_err().code, "clip.selector_missing");
        } else {
            let slot = found.unwrap();
            assert_eq!(p.tracks[slot].name, key);
            for selector in [
                format!("track({key})"),
                format!("track({})", p.tracks[slot].id.0),
            ] {
                assert!(
                    matches!(resolve(&selector,&doc).root,ResolvedRoot::Track{row,..} if row==slot)
                );
            }
        }
    }
    let err = Selector::parse("track(duplicate)")
        .unwrap()
        .resolve(&doc)
        .err()
        .unwrap();
    assert_eq!(err.code, "clip.selector_ambiguous");
    let ids = format!("{}, {}", p.tracks[1024].id.0, p.tracks[1025].id.0);
    assert!(err.hint.contains(&ids));
    for key in ["a".to_string(), p.presets[1].id.0.to_string()] {
        assert!(matches!(
            resolve(&format!("preset({key})"), &doc).root,
            ResolvedRoot::Preset(1)
        ));
    }
    for key in ["z".to_string(), p.buses[0].id.0.to_string()] {
        assert!(matches!(
            resolve(&format!("bus({key})"), &doc).root,
            ResolvedRoot::Bus(0)
        ));
    }
}
