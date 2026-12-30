use super::*;

fn q(n: i128) -> Rational {
    Rational::from_i128(n)
}

fn range(start: i128, end: i128) -> ArrangementRange {
    ArrangementRange {
        start: q(start),
        end: q(end),
    }
}

fn prepare(p: &Project, operations: &[ArrangementEdit]) -> Result<ArrangementPlan> {
    p.plan_arrangement(operations, &SessionProof::new(p).unwrap())
}

fn windows(p: &Project, row: usize) -> Vec<(Rational, Rational)> {
    let clock = p.prepared_clock().unwrap();
    p.tracks[row]
        .placements
        .iter()
        .map(|placement| clock.placement_window(placement).unwrap())
        .collect()
}

#[test]
fn partial_loop_slices_keep_the_offset_and_each_wrap() {
    let p = parse("@clip hit | sample: \"hit.wav\"\n@track row\n  clip: hit [0q - 4q], name: looped, loop: 11q, offset: 0.25s\n  clip: hit [11q - 12q], name: neighbor\n").unwrap();
    let mut change = RangeTransfer {
        kind: TransferKind::Move,
        range: range(1, 6),
        row: Some(0),
        to_row: None,
        at: q(16),
        make_unique: false,
    };
    assert!(matches!(
        prepare(&p, &[ArrangementEdit::Transfer(change)]),
        Err(EditError::IsolationRequired)
    ));
    change.make_unique = true;
    let next = prepare(&p, &[ArrangementEdit::Transfer(change)]).unwrap();
    assert!(next.cuts);
    assert_eq!(
        windows(&next.project, 0),
        [
            (q(0), q(1)),
            (q(6), q(8)),
            (q(8), q(11)),
            (q(16), q(19)),
            (q(19), q(21)),
            (q(11), q(12))
        ]
    );
    let tracks = &next.project.tracks[0].placements;
    assert_eq!(tracks[0].id, p.tracks[0].placements[0].id);
    assert_eq!(
        tracks[1].offset,
        Some(ClipOffset::Seconds(
            ExactDecimal::parse_decimal("1.25").unwrap()
        ))
    );
    assert_eq!(
        tracks[3].offset,
        Some(ClipOffset::Seconds(
            ExactDecimal::parse_decimal("0.75").unwrap()
        ))
    );
    assert_eq!(tracks[4].offset, p.tracks[0].placements[0].offset);
    assert_eq!(tracks[5], p.tracks[0].placements[1]);
    assert_eq!(next.project.clips, p.clips);
    assert_eq!(
        serialize(&parse(&serialize(&next.project)).unwrap()),
        serialize(&next.project)
    );
    change.kind = TransferKind::Duplicate;
    change.make_unique = false;
    let copies = prepare(&p, &[ArrangementEdit::Transfer(change)]).unwrap();
    assert_eq!(
        windows(&copies.project, 0),
        [
            (q(0), q(11)),
            (q(16), q(19)),
            (q(19), q(21)),
            (q(11), q(12))
        ]
    );
    assert_eq!(
        copies.project.tracks[0].placements[0],
        p.tracks[0].placements[0]
    );
}

#[test]
fn bar_insert_and_delete_carry_meter_tempo_and_restore_the_join() {
    let p = parse(concat!(
        "@project\n",
        "  tempo: 120\n    @18:1 90\n    @19:1 120\n    @49:3 72\n    @50:1 120\n",
        "  time_signature: 4/4\n    @18:1 3/4\n    @19:1 4/4\n    @50:1 5/4\n    @51:1 4/4\n",
        "@clip hit | sample: \"hit.wav\"\n",
        "@track row\n  clip: hit [48:4 - 49:3], name: crossing\n  clip: hit [50:1 - 51:1], name: downstream\n"
    )).unwrap();
    let pclock = p.prepared_clock().unwrap();
    let bar =
        |clock: &PreparedClock, bar| clock.project_position(&Position::new(bar, 1, 0)).unwrap();
    let source = ArrangementRange {
        start: bar(&pclock, 17),
        end: bar(&pclock, 19),
    };
    let at = bar(&pclock, 49);
    assert_eq!(source.end.checked_sub(source.start).unwrap(), q(7));
    let insert = ArrangementEdit::InsertBars {
        source,
        at,
        carry_clock: true,
        make_unique: false,
    };
    assert!(matches!(
        prepare(&p, &[insert]),
        Err(EditError::IsolationRequired)
    ));
    let inserted = prepare(
        &p,
        &[ArrangementEdit::InsertBars {
            source,
            at,
            carry_clock: true,
            make_unique: true,
        }],
    )
    .unwrap();
    let clock = inserted.project.prepared_clock().unwrap();
    let join = at.checked_add(q(7)).unwrap();
    assert_eq!(bar(&clock, 51), join);
    assert_eq!(
        clock.seconds_at(join).unwrap() - clock.seconds_at(at).unwrap(),
        4.
    );
    assert_eq!(clock.project_clock().meter_at_bar(50).unwrap().numerator, 3);
    assert_eq!(clock.project_clock().meter_at_bar(51).unwrap().numerator, 4);
    assert_eq!(clock.project_clock().meter_at_bar(52).unwrap().numerator, 5);
    assert_eq!(
        clock
            .project_clock()
            .tempo_at_quarter(join.checked_add(q(2)).unwrap().to_f64()),
        Ok(72.)
    );
    assert_eq!(
        windows(&inserted.project, 0)[1],
        (join, join.checked_add(q(2)).unwrap())
    );
    assert_eq!(windows(&inserted.project, 0)[2].0, bar(&clock, 52));

    let removed = prepare(
        &inserted.project,
        &[ArrangementEdit::DeleteBars {
            range: ArrangementRange {
                start: at,
                end: join,
            },
            carry_clock: true,
            make_unique: false,
        }],
    )
    .unwrap()
    .project;
    assert_eq!(windows(&removed, 0)[1].0, at);
    let clock = removed.prepared_clock().unwrap();
    assert_eq!(
        clock
            .project_clock()
            .tempo_at_quarter(at.checked_add(q(2)).unwrap().to_f64()),
        Ok(72.)
    );
    assert_eq!(clock.project_clock().meter_at_bar(50).unwrap().numerator, 5);
    assert_eq!(
        serialize(&parse(&serialize(&removed)).unwrap()),
        serialize(&removed)
    );

    let no_clock = prepare(
        &p,
        &[ArrangementEdit::InsertBars {
            source,
            at,
            carry_clock: false,
            make_unique: true,
        }],
    )
    .unwrap();
    assert_eq!(no_clock.project.clock, p.clock);
    assert_eq!(
        windows(&no_clock.project, 0)[1].0,
        at.checked_add(q(9)).unwrap()
    );
    assert!(matches!(
        prepare(
            &p,
            &[ArrangementEdit::DeleteBars {
                range: range(1, 4),
                carry_clock: true,
                make_unique: true
            }]
        ),
        Err(EditError::Arrangement(_))
    ));
}

#[test]
fn linked_duplicate_requires_the_complete_group_and_preserves_membership() {
    let p = parse(concat!(
        "@clip hit | sample: \"hit.wav\"\n",
        "@track A\n  clip: hit [0q - 2q], name: first\n",
        "@track B\n  clip: hit [0q - 2q], name: second\n",
        "@group pair | members: [first, second], link: [move, duplicate]\n"
    ))
    .unwrap();
    let operation = |row, from, end| {
        ArrangementEdit::Transfer(RangeTransfer {
            kind: TransferKind::Duplicate,
            range: range(from, end),
            row: Some(row),
            to_row: None,
            at: q(8),
            make_unique: true,
        })
    };
    assert!(
        matches!(prepare(&p, &[operation(0, 0, 2)]), Err(EditError::Dependency(dep)) if matches!(*dep, Dependency::Group(_)))
    );
    assert!(prepare(&p, &[operation(0, 0, 2), operation(1, 1, 2)]).is_err());
    let next = prepare(&p, &[operation(0, 0, 2), operation(1, 0, 2)])
        .unwrap()
        .project;
    assert_eq!(next.placement_groups[0], p.placement_groups[0]);
    assert_eq!(
        next.placement_groups[1].members,
        [
            next.tracks[0].placements[1].id,
            next.tracks[1].placements[1].id
        ]
    );
    assert_eq!(
        next.placement_groups[1].linked_operations,
        p.placement_groups[0].linked_operations
    );
    assert!(matches!(
        prepare(&p, &[operation(0, 0, 2), operation(0, 0, 2)]),
        Err(EditError::Arrangement(_))
    ));
}

#[test]
fn a_cut_refuses_a_scoped_detector_and_active_fade() {
    let text = concat!(
        "@preset p | source: builtin\n",
        "@clip song\n  - x | preset: p\n    @1 A4 w\n",
        "@track row\n  clip: song [0q - 4q], name: a\n",
        "@bus b | routes: [clip(song).x.out(main).fx1.sidechain1: {scope: placement(a), name: duck}]\n"
    );
    let mut move_range = RangeTransfer {
        kind: TransferKind::Move,
        range: range(1, 3),
        row: None,
        to_row: None,
        at: q(8),
        make_unique: true,
    };
    let p = parse(text).unwrap();
    assert!(
        matches!(prepare(&p, &[ArrangementEdit::Transfer(move_range)]), Err(EditError::Dependency(dep)) if matches!(*dep, Dependency::Sidechain { .. }))
    );
    move_range.range = range(0, 4);
    assert!(prepare(&p, &[ArrangementEdit::Transfer(move_range)]).is_ok());
    let p =
        parse("@clip hit | sample: \"hit.wav\"\n@track row\n  clip: hit [0q - 4q], fade_in: 2q\n")
            .unwrap();
    move_range.range = range(1, 3);
    assert!(matches!(
        prepare(&p, &[ArrangementEdit::Transfer(move_range)]),
        Err(EditError::Arrangement(_))
    ));
}

#[test]
fn selection_links_follow_the_action_and_stop_at_unlinked_edges() {
    let p = parse(
        r#"@clip hit | sample: "hit.wav"
@track row
  clip: hit [0q - 2q], name: a
  clip: hit [2q - 4q], name: b
  clip: hit [4q - 6q], name: c
@group ab | members: [a, b], link: [move, range]
@group bc | members: [b, c], link: [duplicate]
"#,
    )
    .unwrap();
    let proof = SessionProof::new(&p).unwrap();
    let row = &p.tracks[0];
    let b = row.placements[1].id;
    let plan = |scope, action| {
        p.plan_selection(&proof, &[b], scope, action, |id| {
            row.placements
                .iter()
                .position(|e| e.id == id)
                .map(|i| (0, i))
        })
    };
    let shift = || SelectionAction::Move {
        anchor: b,
        start: Some(position(q(3)).unwrap()),
        to: row.id,
    };
    let moved = plan(Scope::Linked, shift()).unwrap().edit.unwrap();
    assert_eq!(
        windows(&moved.project, 0),
        [(q(1), q(3)), (q(3), q(5)), (q(4), q(6))]
    );
    let single = plan(Scope::Single, shift()).unwrap().edit.unwrap();
    assert_eq!(
        windows(&single.project, 0),
        [(q(0), q(2)), (q(3), q(5)), (q(4), q(6))]
    );
    let trimmed = plan(
        Scope::Linked,
        SelectionAction::Trim {
            anchor: b,
            boundary: Boundary::End(position(q(3)).unwrap()),
        },
    )
    .unwrap()
    .edit
    .unwrap();
    assert_eq!(
        windows(&trimmed.project, 0),
        [(q(0), q(1)), (q(2), q(3)), (q(4), q(6))]
    );
    let dup = plan(Scope::Linked, SelectionAction::Duplicate)
        .unwrap()
        .edit
        .unwrap();
    assert_eq!(windows(&dup.project, 0)[3..], [(q(6), q(8)), (q(8), q(10))]);
    assert_eq!(dup.project.placement_groups.len(), 3);
    assert!(plan(Scope::Single, SelectionAction::Cut).is_err());
    let deleted = plan(Scope::Linked, SelectionAction::Delete)
        .unwrap()
        .edit
        .unwrap();
    assert!(deleted.project.placement_groups.is_empty());
    assert!(deleted.project.tracks[0].placements.is_empty());
    assert_eq!(deleted.project.clips.len(), 1);
}

#[test]
fn vertical_moves_keep_the_stored_expression_including_elapsed_time() {
    let p = parse("@clip hit | sample: \"hit.wav\"\n@track row\n  clip: hit [1:1+0.25s - 2:1]\n@track empty\n").unwrap();
    let orig = &p.tracks[0].placements[0];
    let proof = SessionProof::new(&p).unwrap();
    let moved = p
        .plan_selection(
            &proof,
            &[orig.id],
            Scope::Linked,
            SelectionAction::Move {
                anchor: orig.id,
                start: None,
                to: p.tracks[1].id,
            },
            |_| Some((0, 0)),
        )
        .unwrap()
        .edit
        .unwrap();
    assert!(moved.project.tracks[0].placements.is_empty());
    assert_eq!(&moved.project.tracks[1].placements[0], orig);
}
