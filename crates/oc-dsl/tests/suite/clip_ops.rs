use oc_dsl::{
    authored::{ops::*, *},
    position::Position,
    units::Rational,
};

const SHARED: &str = "@preset p | source: builtin\n@clip song\n  - x | preset: p\n    @2 A4 w\n@track row\n  clip: song [0 - 8], name: a, fade_in: q, fade_out: h\n  clip: song [8 - 10], name: b\n@track other\n";
fn editor(s: &str) -> Editor {
    Editor::new(parse(s).unwrap(), 16).unwrap()
}
fn first(e: &Editor) -> &Placement {
    &e.project().tracks[0].placements[0]
}
fn q(n: i128) -> Rational {
    Rational::from_i128(n)
}
fn at(n: i128) -> Position {
    Position::from_quarters(q(n))
}
fn gesture(e: &Editor, edits: Vec<Edit>) -> Gesture {
    let mut g = e.begin();
    for edit in edits {
        g.push(edit).unwrap()
    }
    g
}
fn apply(e: &mut Editor, edits: Vec<Edit>) {
    let g = gesture(e, edits);
    let prior = e.project().revision;
    assert_eq!(e.commit(g), Ok(prior + 1));
    let text = serialize(e.project());
    assert_eq!(serialize(&parse(&text).unwrap()), text);
}
fn reject(e: &mut Editor, g: Gesture) -> EditError {
    let capture = |e: &Editor| {
        (
            serialize(e.project()),
            e.project().clone(),
            e.selection().clone(),
            e.undo_len(),
            e.redo_len(),
        )
    };
    let before = capture(e);
    let error = e.commit(g).unwrap_err();
    assert_eq!(before, capture(e));
    error
}

#[test]
fn one_commit_for_the_final_gesture_with_exact_undo_redo_and_stale_protection() {
    let mut e = editor(SHARED);
    let id = first(&e).id;
    let to = e.project().tracks[1].id;
    let original = e.project().clone();
    e.select(id, Scope::Single).unwrap();
    let mut g = e.begin();
    g.push(Edit::Trim {
        id,
        start: at(2),
        scope: Scope::Single,
    })
    .unwrap();
    assert_eq!(
        e.preview(&g).unwrap().tracks[0].placements[0].offset,
        Some(ClipOffset::Quarters(q(2)))
    );
    g.cancel();
    assert_eq!(e.project(), &original);
    let stale = e.begin();
    apply(
        &mut e,
        vec![
            Edit::Trim {
                id,
                start: at(2),
                scope: Scope::Single,
            },
            Edit::Repeat {
                id,
                total: Repeat::Count(2),
            },
            Edit::Resize {
                id,
                end: at(6),
                scope: Scope::Single,
            },
            Edit::Move {
                id,
                start: at(4),
                to,
                scope: Scope::Single,
            },
        ],
    );
    assert_eq!(e.undo_len(), 1);
    let placement = &e.project().tracks[1].placements[0];
    assert_eq!(
        placement.pass,
        ProjectRange {
            start: at(4),
            end: at(8)
        }
    );
    assert_eq!(placement.loop_length, Some(PlaybackLength::Quarters(q(12))));
    assert_eq!(placement.offset, Some(ClipOffset::Quarters(q(2))));
    assert_eq!(e.project().clips, original.clips);
    assert_eq!(e.undo().unwrap(), 2);
    assert_eq!(e.project().tracks, original.tracks);
    assert!(matches!(
        reject(&mut e, stale),
        EditError::Conflict {
            expected: 0,
            actual: 2
        }
    ));
    let bad = gesture(
        &e,
        vec![
            Edit::Slip {
                id,
                offset: Some(ClipOffset::Quarters(q(3))),
            },
            Edit::Repeat {
                id,
                total: Repeat::Count(0),
            },
        ],
    );
    assert!(matches!(reject(&mut e, bad), EditError::Invalid));
    assert_eq!(e.redo().unwrap(), 3);
    apply(
        &mut e,
        vec![
            Edit::Repeat {
                id,
                total: Repeat::Count(2),
            },
            Edit::Slip {
                id,
                offset: Some(ClipOffset::Quarters(q(1))),
            },
        ],
    );
    let updated = &e.project().tracks[1].placements[0];
    assert_eq!(updated.loop_length, Some(PlaybackLength::Quarters(q(8))));
    assert_eq!(updated.pass.start, at(4));
    assert_eq!(updated.offset, Some(ClipOffset::Quarters(q(1))));
}

#[test]
fn split_partitions_the_note_and_keeps_only_outer_fades() {
    let mut e = editor(SHARED);
    let id = first(&e).id;
    let notes = e.project().clips.clone();
    apply(
        &mut e,
        vec![Edit::Split {
            id,
            at: at(4),
            right_name: Some("suffix".into()),
        }],
    );
    let parts = &e.project().tracks[0].placements;
    assert_eq!(parts[0].id, id);
    assert_ne!(parts[1].id, id);
    assert_eq!(parts[0].content, parts[1].content);
    assert_eq!(e.project().clips, notes);
    assert!(parts[0].fades.fade_in.is_some() && parts[0].fades.fade_out.is_none());
    assert!(parts[1].fades.fade_out.is_some() && parts[1].fades.fade_in.is_none());
    let plan = e.project().schedule().unwrap();
    let mut events: Vec<_> = plan
        .instances
        .values()
        .flat_map(|instance| instance.events.iter())
        .collect();
    events.sort_by_key(|event| event.start);
    assert_eq!(
        events
            .iter()
            .map(|n| (n.start, n.end.unwrap()))
            .collect::<Vec<_>>(),
        [(q(2), q(4)), (q(4), q(6))]
    );
    assert_ne!(events[0].placement, events[1].placement)
}

#[test]
fn split_repeat_at_a_wrap_or_refuse_an_unrepresentable_suffix() {
    let mut e = editor(
        "@preset p | source: builtin\n@clip a\n  - x | preset: p\n    @0 C4 q\n\n@track t\n  clip: a [0 - 4], loop: 9q",
    );
    let id = first(&e).id;
    let edit = |n| Edit::Split {
        id,
        at: at(n),
        right_name: None,
    };
    let g = gesture(&e, vec![edit(3)]);
    assert_eq!(reject(&mut e, g), EditError::LoopWindow);
    apply(&mut e, vec![edit(4)]);
    let list = &e.project().tracks[0].placements;
    assert_eq!(list[1].offset, None);
    assert_eq!(list[1].loop_length, Some(PlaybackLength::Quarters(q(5))));
    assert_eq!(list[0].content, list[1].content);
    assert_eq!(e.project().clips.len(), 1);
}

#[test]
fn seconds_trim_integrates_the_tempo_map() {
    let mut e = editor(
        "@project\n  tempo: 120\n    @2 60\n@clip a | sample: \"v.wav\"\n\n@track t\n  clip: a [0 - 8], offset: 1s",
    );
    let id = first(&e).id;
    apply(
        &mut e,
        vec![Edit::Trim {
            id,
            start: at(4),
            scope: Scope::Single,
        }],
    );
    let Some(ClipOffset::Seconds(t)) = first(&e).offset else {
        panic!()
    };
    assert_eq!(t.to_f64(), 4.0);
}

#[test]
fn unique_sample_keeps_media_and_placement() {
    let mut e = editor(
        "@clip audio | sample: \"vox.wav\"\n\n@track t\n  clip: audio [2 - 8], name: a, offset: 1s, x2, fade_in: q, mute",
    );
    let before = first(&e).clone();
    let id = before.id;
    apply(
        &mut e,
        vec![Edit::MakeClipUnique {
            id,
            name: "別".into(),
        }],
    );
    assert_eq!(e.project().clips[0].content, e.project().clips[1].content);
    let mut expected = before;
    expected.content = first(&e).content.clone();
    assert_eq!(first(&e), &expected)
}

#[test]
fn group_deltas_are_atomic_and_duplicates_get_a_new_group() {
    let mut e = editor(&format!(
        "{SHARED}@group g | members: [a,b], link: [move,duplicate,range]"
    ));
    let id = first(&e).id;
    e.select(id, Scope::Linked).unwrap();
    assert_eq!(e.selection().len(), 2);
    let linked = |n| Edit::Resize {
        id,
        end: at(n),
        scope: Scope::Linked,
    };
    let g = gesture(&e, vec![linked(6)]);
    assert!(matches!(
        reject(&mut e, g),
        EditError::Window(WindowError::Range)
    ));
    let to = e.project().tracks[0].id;
    apply(
        &mut e,
        vec![
            linked(9),
            Edit::Move {
                id,
                to,
                start: at(1),
                scope: Scope::Linked,
            },
        ],
    );
    assert_eq!(
        e.project().tracks[0].placements[1].pass,
        ProjectRange {
            start: at(9),
            end: at(12)
        }
    );
    apply(
        &mut e,
        vec![Edit::Duplicate {
            id,
            scope: Scope::Linked,
            delta: q(12),
        }],
    );
    let groups = &e.project().placement_groups;
    assert_eq!(groups.len(), 2);
    assert_ne!(groups[0].id, groups[1].id);
    assert!(
        groups[1]
            .members
            .iter()
            .all(|m| e.selection().contains(m) && !groups[0].members.contains(m))
    );
}

#[test]
fn rename_and_delete_resolve_definitions_by_identity() {
    let mut e = editor(&format!("{SHARED}@preset spare | source: builtin"));
    let cid = e.project().clips[0].id;
    let pid = e.project().presets[0].id;
    let spare = e.project().presets[1].id;
    let id = first(&e).id;
    e.select(id, Scope::Single).unwrap();
    let g = gesture(
        &e,
        vec![
            Edit::Delete(Definition::Preset(spare)),
            Edit::Delete(Definition::Clip(cid)),
        ],
    );
    assert_eq!(
        reject(&mut e, g),
        EditError::Dependency(Box::new(Dependency::Placement(id)))
    );
    apply(
        &mut e,
        vec![
            Edit::Rename {
                target: Target::Definition(Definition::Clip(cid)),
                name: "melody".into(),
            },
            Edit::Rename {
                target: Target::Definition(Definition::Preset(pid)),
                name: "bright".into(),
            },
            Edit::Delete(Definition::Preset(spare)),
        ],
    );
    assert_eq!(e.project().presets.len(), 1);
    assert!(e.selection().contains(&id));
    let plan = e.project().schedule().unwrap();
    assert_eq!(plan.instances.len(), 2);
    assert!(
        plan.instances
            .values()
            .all(|instance| instance.preset.name == "bright")
    );
}

#[test]
fn clones_remap_owned_ids_control_targets_and_sidechain_scopes() {
    let mut e = editor(&format!(
        "{}@control_link ctl | from: cc(1, 1)\n  -> target: clip(song).x.mix.pan, formula: linear\n@bus b | routes: [clip(song).x.out(main).fx1.sidechain1]\n@bus c | routes: [clip(song).x.out(main).fx1.sidechain1: {{scope: placement(a)}}]",
        SHARED.replace(
            "source: builtin",
            "source: builtin\n  effects:\n    - compression: ratio=2:1"
        )
    ));
    let id = first(&e).id;
    let original = e.project().clone();
    apply(
        &mut e,
        vec![Edit::MakeClipUnique {
            id,
            name: "copy".into(),
        }],
    );
    let p = e.project();
    assert_eq!(p.controls.links[0].targets.len(), 2);
    let routes = |b: usize| match &p.buses[b].mix.routes {
        AuthoredRoutes::Explicit(r) => r,
        _ => panic!(),
    };
    assert_eq!(routes(0).len(), 2);
    assert_eq!(routes(1).len(), 1);
    assert_eq!(routes(0)[1].destination, routes(1)[0].destination);
    let (ClipContent::Instrument(a), ClipContent::Instrument(b)) =
        (&p.clips[0].content, &p.clips[1].content)
    else {
        panic!()
    };
    assert_ne!(a.instruments[0].events[0].id, b.instruments[0].events[0].id);
    let instrument = b.instruments[0].id;
    apply(
        &mut e,
        vec![Edit::MakePresetUnique {
            id: instrument,
            name: "sound".into(),
            copy_automation: false,
        }],
    );
    let plan = e.project().schedule().unwrap();
    assert!(
        plan.instances
            .values()
            .any(|instance| instance.clip.name == "copy" && instance.preset.name == "sound")
    );
    assert!(
        plan.instances
            .values()
            .filter(|instance| instance.clip.name == "song")
            .all(|instance| instance.preset.name == "p")
    );
    e.undo().unwrap();
    e.undo().unwrap();
    assert_eq!(e.project().tracks, original.tracks);
    assert_eq!(e.project().controls, original.controls);
    assert_eq!(e.project().buses, original.buses);
}

#[test]
fn single_target_automation_blocks_clip_copy_but_leaves_preset_copy_editable() {
    let mut editor_clip = editor(&format!(
        "{SHARED}@clip lane | automation: clip(song).x.filter.cutoff\n  @1 45%"
    ));
    let g = gesture(
        &editor_clip,
        vec![Edit::MakeClipUnique {
            id: first(&editor_clip).id,
            name: "v".into(),
        }],
    );
    let expected = Dependency::Automation(editor_clip.project().clips[1].id);
    assert_eq!(
        reject(&mut editor_clip, g),
        EditError::Dependency(Box::new(expected))
    );

    let mut editor_preset = editor(&format!(
        "{SHARED}@clip lane | automation: preset(p).filter.cutoff\n  @1 45%"
    ));
    let ClipContent::Instrument(score) = &editor_preset.project().clips[0].content else {
        panic!()
    };
    let id = score.instruments[0].id;
    let lane = editor_preset.project().clips[1].clone();
    apply(
        &mut editor_preset,
        vec![Edit::MakePresetUnique {
            id,
            name: "v".into(),
            copy_automation: false,
        }],
    );
    assert_eq!(editor_preset.project().clips[1], lane);
    assert_eq!(editor_preset.project().presets.len(), 2);
}
#[test]
fn meter_specific_resize_changes_the_resolved_end() {
    let mut e = editor(
        "@project\n  time_signature: 3/4\n@clip a | sample: \"v.wav\"\n\n@track r\n  clip: a [1:1 - 2:1]",
    );
    let id = first(&e).id;
    apply(
        &mut e,
        vec![Edit::Resize {
            id,
            end: at(4),
            scope: Scope::Single,
        }],
    );
    assert_eq!(first(&e).pass.end.exact().unwrap().musical, q(4));
}

#[test]
fn elapsed_offsets_at_non_integral_tempos_survive_reopen_and_reverse_trim() {
    let mut e = editor(
        "@project\n  tempo: 137\n@clip a | sample: \"v.wav\"\n\n@track t\n  clip: a [0 - 4], offset: 0.25s",
    );
    let id = first(&e).id;
    for n in [1, 0] {
        apply(
            &mut e,
            vec![Edit::Trim {
                id,
                start: at(n),
                scope: Scope::Single,
            }],
        );
        let reopened = parse(&serialize(e.project())).unwrap();
        let Some(ClipOffset::Seconds(t)) = reopened.tracks[0].placements[0].offset else {
            panic!()
        };
        assert!((t.to_f64() - (0.25 + n as f64 * 60.0 / 137.0)).abs() < 1e-6);
    }
}

#[test]
fn splitting_a_scoped_receiver_cannot_drop_a_named_send() {
    let mut e = editor(&format!(
        "{SHARED}@bus b | routes: [clip(song).x.out(main).fx1.sidechain1: {{scope: placement(a), name: duck}}]"
    ));
    let id = first(&e).id;
    let g = gesture(
        &e,
        vec![Edit::Split {
            id,
            at: at(4),
            right_name: None,
        }],
    );
    let EditError::Dependency(dep) = reject(&mut e, g) else {
        panic!()
    };
    assert!(matches!(*dep,Dependency::Sidechain{name:Some(ref n),..} if n=="duck"));
}

#[test]
fn identical_revisions_do_not_transfer_gestures_between_editors() {
    let mut source = editor(SHARED);
    let mut other = editor(&SHARED.replace("A4", "G4"));
    let id = first(&source).id;
    source.select(id, Scope::Single).unwrap();
    other.select(id, Scope::Single).unwrap();
    let g = gesture(
        &source,
        vec![Edit::Resize {
            id,
            end: at(4),
            scope: Scope::Single,
        }],
    );
    let before = source.project().clone();
    assert_eq!(other.preview(&g), Err(EditError::ForeignEditor));
    assert_eq!(reject(&mut other, g), EditError::ForeignEditor);
    assert_eq!(source.project(), &before);
    assert_eq!(source.selection(), other.selection());
    assert_eq!((source.undo_len(), source.redo_len()), (0, 0));
}

#[test]
fn unique_preserves_detector_membership_even_when_the_original_falls_idle() {
    for (suffix, active) in [
        ("", 1),
        ("\n  clip: song [1 - 2]", 2),
        ("\n  clip: song [1 - 2], mute", 1),
    ] {
        let mut e = editor(&format!(
            r#"@preset p | source: builtin, plugin: "builtin.open_synth"
  effects:
    - duck | compression: threshold=-40dB, ratio=10:1, attack=0.1ms, release=100ms, knee=0dB, makeup=0dB, mix=100%
@bus b | routes: [clip(song).x.out(main).fx1.sidechain1]
@clip song
  - x | preset: p
    @0 C4 q
@track t
  clip: song [0 - 1]{suffix}"#
        ));
        let before = serialize(e.project());
        e.project().lower().unwrap();
        let id = first(&e).id;
        apply(
            &mut e,
            vec![Edit::MakeClipUnique {
                id,
                name: "unique".into(),
            }],
        );
        let score = e.project().lower().unwrap();
        assert_eq!(score.tracks.len(), active);
        assert_eq!(
            score
                .buses
                .iter()
                .flat_map(|b| &b.effects)
                .filter(|fx| fx.sidechain_source.is_some())
                .count(),
            score.tracks.len()
        );
        assert_eq!(e.project().clips.len(), 2);
        apply(
            &mut e,
            vec![Edit::MakeClipUnique {
                id,
                name: "again".into(),
            }],
        );
        assert_eq!(e.project().clips.len(), 3);
        assert_eq!(e.project().lower().unwrap().tracks.len(), active);
        e.undo().unwrap();
        e.project().lower().unwrap();
        e.undo().unwrap();
        assert_eq!(serialize(e.project()), before);
        e.project().lower().unwrap();
    }
}

#[test]
fn validate_final_writers_before_preview_or_publication() {
    use oc_dsl::authored::validation::FindingKind;
    let mut e = editor(
        "@bus mix\n@clip fader | automation: bus(mix).vol\n  @1 80%\n@track row\n  clip: fader [0 - 1], name: left\n  clip: fader [1 - 2], name: right",
    );
    let row = &e.project().tracks[0];
    let to = row.id;
    let (left, right) = (row.placements[0].id, row.placements[1].id);
    let move_to = |id, start| Edit::Move {
        id,
        to,
        start: at(start),
        scope: Scope::Single,
    };
    // Populate both stacks while keeping the two windows adjacent.
    apply(
        &mut e,
        vec![Edit::Rename {
            target: Target::Placement(left),
            name: "first".into(),
        }],
    );
    apply(&mut e, vec![move_to(right, 2)]);
    e.undo().unwrap();
    e.select(right, Scope::Single).unwrap();
    assert_eq!((e.undo_len(), e.redo_len()), (1, 1));
    let before = (
        e.project().clone(),
        e.selection().clone(),
        serialize(e.project()),
    );
    let g = gesture(&e, vec![move_to(right, 0)]);
    let error = e.preview(&g).unwrap_err();
    assert_eq!(error, reject(&mut e, g));
    let EditError::Validation(f) = error else {
        panic!()
    };
    let FindingKind::AutomationOverlap { first, second, .. } = f.kind else {
        panic!()
    };
    assert_eq!(first.placement, left);
    assert_eq!(first.name.as_deref(), Some("first"));
    assert_eq!(second.placement, right);
    assert_eq!(second.name.as_deref(), Some("right"));
    assert_eq!(
        (
            e.project().clone(),
            e.selection().clone(),
            serialize(e.project())
        ),
        before
    );
    assert_eq!((e.undo_len(), e.redo_len()), (1, 1));
    e.redo().unwrap();
    assert_eq!(e.project().tracks[0].placements[1].pass.start, at(2));
    e.undo().unwrap();
    e.undo().unwrap();
    assert_eq!(first_name(&e), Some("left"));
    e.redo().unwrap();
    assert_eq!(first_name(&e), Some("first"));
    let g = gesture(&e, vec![move_to(right, 0), move_to(left, 1)]);
    let preview = e.preview(&g).unwrap();
    e.commit(g).unwrap();
    assert_eq!(e.project().tracks, preview.tracks);
    assert_eq!((e.undo_len(), e.redo_len()), (2, 0));
    fn first_name(e: &Editor) -> Option<&str> {
        e.project().tracks[0].placements[0].name.as_deref()
    }
}

#[test]
fn validate_controller_edits_without_requiring_playback() {
    let mut e = editor(
        "@preset p | source: builtin\n@clip c | length: 1q\n  - x | preset: p\n    @0 cc64 127\n\n@track row\n  clip: c [0 - 1]",
    );
    let id = first(&e).id;
    apply(
        &mut e,
        vec![Edit::Resize {
            id,
            end: at(3),
            scope: Scope::Single,
        }],
    );
}

#[test]
fn validate_song_bound_for_compound_edits() {
    let p = parse(SHARED).unwrap();
    let caps = validation::Capabilities {
        song_end: Some(q(10)),
        ..Default::default()
    };
    let mut e = Editor::with_capabilities(p, 3, caps).unwrap();
    let g = gesture(
        &e,
        vec![
            Edit::Rename {
                target: Target::Placement(first(&e).id),
                name: "new".into(),
            },
            Edit::Resize {
                id: e.project().tracks[0].placements[1].id,
                end: at(11),
                scope: Scope::Single,
            },
        ],
    );
    assert!(
        matches!(reject(&mut e,g),EditError::Validation(f) if matches!(f.kind,validation::FindingKind::PlacementRange{..}))
    );
}

#[test]
fn oversize_publication_preserves_selection_and_both_history_stacks() {
    let mut e = editor(SHARED);
    let id = first(&e).id;
    let rename = |name| Edit::Rename {
        target: Target::Placement(id),
        name,
    };
    apply(&mut e, vec![rename("first".into())]);
    apply(&mut e, vec![rename("second".into())]);
    e.undo().unwrap();
    e.select(id, Scope::Single).unwrap();
    assert_eq!((e.undo_len(), e.redo_len()), (1, 1));
    let name = "x".repeat(MAX_LINE_BYTES);
    let mut candidate = e.project().clone();
    candidate.rename_placement(id, &name).unwrap();
    let expected = serialize_checked(&candidate).unwrap_err();
    assert_eq!(expected.kind, DiagnosticKind::Limit);
    assert_eq!(expected.span.text(&serialize(&candidate)), Some("x"));
    let g = gesture(&e, vec![rename(name)]);
    let err = e.preview(&g).unwrap_err();
    assert_eq!(err, EditError::Source(Box::new(expected)));
    assert_eq!(err, reject(&mut e, g));
    e.redo().unwrap();
    assert_eq!(first(&e).name.as_deref(), Some("second"));
}

#[test]
fn a_deferred_preview_validates_only_when_asked_and_refuses_like_a_preview() {
    use oc_dsl::probe;
    let lanes = r#"@preset p | source: builtin, plugin: "builtin.open_synth"
@clip a
  - x | preset: p
    @0 C4 w
@clip fade | automation: clip(a).x.mix.vol
  @0 50%
  @2 25%
@track row
  clip: a [0 - 8]
@track lanes
  clip: fade [0 - 4], name: early
  clip: fade [8 - 12], name: late
"#;
    let e = editor(lanes);
    let late = e.project().tracks[1].placements[1].id;
    let lane_row = e.project().tracks[1].id;
    for (start, refused) in [(16, false), (2, true)] {
        let g = gesture(
            &e,
            vec![Edit::Move {
                id: late,
                to: lane_row,
                start: at(start),
                scope: Scope::Single,
            }],
        );
        let scope = probe::scope();
        let (deferred, text) = e
            .with_deferred_preview(&g, |_, document| document.source.text.to_owned())
            .unwrap();
        let staged = scope.take();
        assert_eq!(text, serialize(deferred.project()));
        if probe::ENABLED {
            assert_eq!((staged.identity_walks, staged.validations), (1, 0));
            assert_eq!(staged.parses, 1);
        }
        let preview = e.preview(&g);
        assert_eq!(deferred.validate().err().as_ref(), preview.as_ref().err());
        assert_eq!(preview.is_err(), refused);
        if !refused {
            let checked = deferred.into_validated();
            assert_eq!(checked.project(), &preview.unwrap());
            assert_eq!(checked.last_id(), e.project().checked_last_id().unwrap());
        }
    }
}

#[test]
fn a_session_proof_covers_only_the_declarations_it_walked() {
    use oc_dsl::probe;
    let mut project = parse(SHARED).unwrap();
    project.identity_high_water = 0;
    let proof = SessionProof::new(&project).unwrap();
    let last = project.checked_last_id().unwrap();
    assert_eq!(proof.last_id_for(&project), Some(last));

    // Revision and watermark are not declarations.
    let mut copy = project.clone();
    copy.revision += 3;
    copy.identity_high_water = last + 40;
    assert_eq!(proof.last_id_for(&copy), Some(last + 40));

    // An equal value in a separate allocation is still covered.
    let row = copy.tracks[0].as_ref().clone();
    copy.tracks[0] = row.into();
    assert_eq!(proof.last_id_for(&copy), Some(last + 40));

    // Any changed, added or respelled declaration needs a new walk.
    let mut moved = project.clone();
    moved.tracks[0].make_mut().placements[1].name = Some("c".into());
    assert_eq!(proof.last_id_for(&moved), None);
    let mut added = project.clone();
    let clip = added.clips[0].as_ref().clone();
    added.clips.push(clip.into());
    assert_eq!(proof.last_id_for(&added), None);
    let mut grouped = project.clone();
    grouped.placement_groups.clear();
    grouped.tracks.pop();
    assert_eq!(proof.last_id_for(&grouped), None);

    let scope = probe::scope();
    Editor::with_proof(copy.clone(), 2, Some(&proof)).unwrap();
    let covered = scope.take();
    Editor::with_proof(moved, 2, Some(&proof)).unwrap();
    let uncovered = scope.take();
    if probe::ENABLED {
        assert_eq!(covered.identity_walks, 0);
        assert_eq!(uncovered.identity_walks, 1);
    }

    // A proof never certifies an invalid copy of the same shape.
    let mut duplicate = project.clone();
    let id = duplicate.tracks[0].placements[0].id;
    duplicate.tracks[0].make_mut().placements[1].id = id;
    assert_eq!(proof.last_id_for(&duplicate), None);
    assert!(Editor::with_proof(duplicate, 2, Some(&proof)).is_err());
}

#[test]
fn a_move_copies_only_the_rows_it_changes() {
    use oc_dsl::probe;
    let e = editor(SHARED);
    let id = first(&e).id;
    let to = e.project().tracks[1].id;
    let g = gesture(
        &e,
        vec![Edit::Move {
            id,
            to,
            start: at(20),
            scope: Scope::Single,
        }],
    );
    let scope = probe::scope();
    let moved = e.preview(&g).unwrap();
    let counts = scope.take();
    assert!(Shared::ptr_eq(&moved.clips[0], &e.project().clips[0]));
    assert!(!Shared::ptr_eq(&moved.tracks[0], &e.project().tracks[0]));
    assert!(!Shared::ptr_eq(&moved.tracks[1], &e.project().tracks[1]));
    if probe::ENABLED {
        assert_eq!(counts.definition_copies, 0);
        assert_eq!((counts.identity_walks, counts.validations), (1, 1));
    }
    assert_eq!(
        serde_json::to_value(&moved).unwrap()["tracks"][1]["placements"][0]["id"],
        serde_json::json!(id.0)
    );
}
