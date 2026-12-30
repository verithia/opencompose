use super::*;
use crate::commands;
use serde_json::json;

const SONG: &str = r##"@preset p | source: builtin, plugin: "builtin.open_synth"
@clip song // title
  - keys | preset: p
    @0 C4 q // keep
@track row
  color: "#112233", mute // details
  clip: song [0 - 1], name: first // one
  clip: song [1 - 2], name: second // two
@group pair | members: [first, second], link: [move] // pair"##;

fn staged(input: &Candidate, edit: LabelEdit) -> Candidate {
    let candidate = edit
        .stage(
            input.document.project.clone(),
            &input.source,
            input.document.session.as_ref(),
        )
        .unwrap()
        .unwrap();
    let parsed = Candidate::parse(candidate.source.to_string()).unwrap();
    assert_eq!(
        oc_dsl::authored::serialize(&parsed.document.project),
        oc_dsl::authored::serialize(&candidate.document.project)
    );
    candidate
}

#[test]
fn installed_clip_rename_reuses_the_original_parser_index_and_verifies_the_result() {
    use oc_dsl::probe;

    let source = SONG.replace('\n', "\r\n");
    let input = Candidate::parse(source.clone()).unwrap();
    let clip = input.document.project.clips[0].id;
    let edit = LabelEdit::ClipName {
        id: clip,
        name: "Bridge | 1".into(),
    };
    let renamed = source
        .replace("@clip song", r#"@clip "Bridge | 1""#)
        .replace("clip: song", r#"clip: "Bridge | 1""#);
    let work = probe::scope();
    for (source, expected, session, parses) in [
        (
            source.clone(),
            renamed.clone(),
            input.document.session.as_ref(),
            2,
        ),
        (source.clone(), renamed.clone(), None, 3),
        (
            format!("// new source prefix\r\n{source}"),
            format!("// new source prefix\r\n{renamed}"),
            input.document.session.as_ref(),
            3,
        ),
    ] {
        let next = edit
            .stage(input.document.project.clone(), &source, session)
            .unwrap()
            .unwrap();
        if probe::ENABLED {
            let counts = work.take();
            assert_eq!(counts.parses, parses, "{counts:?}");
        }
        assert_eq!(next.source.as_str(), expected.as_str());
        assert_eq!(next.document.project.clips[0].id, clip);
        let parsed = oc_dsl::authored::parse_document(&next.source).unwrap();
        assert_eq!(
            oc_dsl::authored::serialize(&parsed.project),
            oc_dsl::authored::serialize(&next.document.project)
        );
        work.take();
    }
}

#[test]
fn oversized_label_input_is_refused_before_staging() {
    let song = Candidate::parse(SONG.into()).unwrap();
    let id = song.document.project.tracks[0].id;
    let name = "音".repeat(oc_dsl::authored::MAX_LINE_BYTES / 3 + 1);
    let edit = LabelEdit::TrackName { id, name };
    assert_eq!(edit.validate().unwrap_err().code, "clip.name");
}

#[test]
fn track_metadata_keeps_property_lines_at_the_header_length_limit() {
    let song = Candidate::parse(SONG.replace('\n', "\r\n")).unwrap();
    let id = song.document.project.tracks[0].id;
    let name = "a".repeat(oc_dsl::authored::MAX_LINE_BYTES - "@track ".len());
    let edited = staged(
        &song,
        LabelEdit::TrackName {
            id,
            name: name.clone(),
        },
    );
    let track = &edited.document.project.tracks[0];
    assert_eq!(track.id, id);
    assert_eq!(track.name, name);
    assert_eq!(track.color.as_deref(), Some("#112233"));
    assert!(track.muted);
    assert!(edited.source.contains("// details\r\n"));
    assert!(
        edited
            .source
            .contains("  clip: song [1 - 2], name: second // two\r\n")
    );
}

#[test]
fn label_changes_keep_groups_uses_comments_and_clip_colors() {
    let song = Candidate::parse(SONG.replace('\n', "\r\n")).unwrap();
    let track = &song.document.project.tracks[0];
    let id = track.id;
    let placement = track.placements[0].id;
    let clip = song.document.project.clips[0].id;
    let named = staged(
        &song,
        LabelEdit::PlacementName {
            id: placement,
            name: "Bridge | 1".into(),
        },
    );
    assert!(named.source.contains(r#"members: ["Bridge | 1", second]"#));
    assert_eq!(
        named.document.project.placement_groups[0].members[0],
        placement
    );
    let muted = staged(
        &named,
        LabelEdit::PlacementMute {
            id: placement,
            muted: true,
        },
    );
    assert!(muted.document.project.tracks[0].placements[0].muted);
    assert!(!muted.document.project.tracks[0].placements[1].muted);
    let renamed = staged(
        &muted,
        LabelEdit::TrackName {
            id,
            name: "Flûte".into(),
        },
    );
    let recolored = staged(
        &renamed,
        LabelEdit::TrackColor {
            id,
            color: "#cc3311".into(),
        },
    );
    let live = staged(&recolored, LabelEdit::TrackMute { id, muted: false });
    let linked = staged(
        &live,
        LabelEdit::ClipColor {
            id: clip,
            color: "#00ffaa".into(),
        },
    );
    let result = staged(
        &linked,
        LabelEdit::ClipName {
            id: clip,
            name: "Tune".into(),
        },
    );
    let row = &result.document.project.tracks[0];
    assert_eq!(row.color.as_deref(), Some("#cc3311"));
    assert!(!row.muted);
    assert_eq!(row.name, "Flûte");
    assert_eq!(
        result.document.project.clips[0].color.as_deref(),
        Some("#00ffaa")
    );
    assert_eq!(result.source.matches("clip: Tune").count(), 2);
    assert_eq!(
        result.source.matches("\r\n").count(),
        SONG.matches('\n').count()
    );
    for comment in ["title", "keep", "details", "one", "two", "pair"] {
        assert_eq!(result.source.matches(&format!("// {comment}")).count(), 1);
    }
    let single_use = Candidate::parse(
        r#"@clip "A | B" | length: q

@track row
  clip: "A | B" [0 - 2], name: "bar | baz" // placement"#
            .into(),
    )
    .unwrap();
    let item = &single_use.document.project.tracks[0].placements[0];
    let def = &single_use.document.project.clips[0];
    let colored = staged(
        &single_use,
        LabelEdit::ClipColor {
            id: def.id,
            color: "#00ccff".into(),
        },
    );
    let result = staged(
        &colored,
        LabelEdit::PlacementMute {
            id: item.id,
            muted: true,
        },
    );
    assert!(
        result
            .source
            .contains(r##""bar | baz", mute // placement"##)
    );
    assert!(
        result
            .source
            .contains(r##"@clip "A | B" | length: q, color: "#00ccff""##)
    );
}

#[test]
fn renaming_updates_control_automation_and_scoped_sidechain_dependencies() {
    let song = Candidate::parse(
        r#"@preset p | source: builtin
  effects:
    - compression: ratio=2:1
@clip song
  - x | preset: p
    @2 A4 w
@clip envelope | automation: clip(song).x.mix.vol
  @0 100%
  @1 50%
@track row
  clip: song [0 - 8], name: a
  clip: song [8 - 10], name: b
@control_link ctl | from: cc(1, 1)
  -> target: clip(song).x.mix.pan, formula: linear // link
@bus c
  routes: [clip(song).x.out(main).fx1.sidechain1: {scope: placement(a)}] // scoped"#
            .into(),
    )
    .unwrap();
    let project = &song.document.project;
    let renamed = staged(
        &song,
        LabelEdit::ClipName {
            id: project.clips[0].id,
            name: "echo".into(),
        },
    );
    let result = staged(
        &renamed,
        LabelEdit::PlacementName {
            id: project.tracks[0].placements[0].id,
            name: "intro".into(),
        },
    );
    assert_eq!(result.source.matches("clip(echo)").count(), 3);
    assert!(result.source.contains("placement(intro)"));
    assert!(result.source.contains("// link"));
    assert!(result.source.contains("// scoped"));
}

#[test]
fn label_publication_rechecks_the_owner_and_commits_one_undo() {
    let dir = tempfile::tempdir().unwrap();
    let state = AppState::new();
    let mut inner = state.lock_inner();
    inner.audio.set_automatic_preload(false);
    commands::install_clip_project(
        &mut inner,
        dir.path().join("Song.ocp"),
        Candidate::parse(SONG.into()).unwrap(),
        true,
    )
    .unwrap();
    let stamp = json!({
        "document_start": inner.document_start,
        "revision": inner.revision,
        "content_epoch": inner.content_epoch,
        "save_epoch": inner.save_epoch,
    });
    let base: Base = serde_json::from_value(stamp.clone()).unwrap();
    let project = inner.authored.as_ref().unwrap().project.clone();
    let id = project.tracks[0].placements[0].id;
    let stage = || {
        LabelEdit::PlacementName {
            id,
            name: "Intro".into(),
        }
        .stage(project.clone(), SONG, None)
        .unwrap()
    };
    for field in ["document_start", "revision", "content_epoch", "save_epoch"] {
        let mut changed = stamp.clone();
        changed[field] = json!(stamp[field].as_u64().unwrap() + 1);
        let stale: Base = serde_json::from_value(changed).unwrap();
        assert_eq!(
            stale
                .publish(&mut inner, stage(), "Timeline edit")
                .err()
                .unwrap()
                .code,
            "clip.stale"
        );
    }
    let dup = LabelEdit::PlacementName {
        id,
        name: "second".into(),
    }
    .stage(project.clone(), SONG, None);
    assert_eq!(dup.unwrap_err().code, "clip.duplicate");
    assert!(
        LabelEdit::PlacementName {
            id,
            name: "first".into()
        }
        .stage(project.clone(), SONG, None)
        .unwrap()
        .is_none()
    );
    assert!(
        LabelEdit::TrackColor {
            id: project.tracks[0].id,
            color: "url(x)".into()
        }
        .validate()
        .is_err()
    );
    assert!(
        serde_json::from_value::<LabelEdit>(
            json!({"action":"placement_color","id":id,"color":"#123456"})
        )
        .is_err()
    );
    assert_eq!(inner.undo.applied_level(), 0);
    assert_eq!(inner.dsl_source, SONG);
    base.publish(&mut inner, stage(), "Timeline edit").unwrap();
    assert_eq!(inner.undo.applied_level(), 1);
    let changed = inner.dsl_source.clone();
    inner.undo_step().unwrap();
    assert_eq!(inner.dsl_source, SONG);
    inner.redo_step().unwrap();
    assert_eq!(inner.dsl_source, changed);
    assert_eq!(
        inner.authored.as_ref().unwrap().project.tracks[0].placements[0].id,
        id
    );

    drop(inner);
    let mut save = commands::snapshot_for_save(None, &state).unwrap();
    commands::write_save_with_library(&mut save, dir.path()).unwrap();
    commands::publish_save(&state, &mut save).unwrap();
    drop(state);

    let state = AppState::new();
    let mut inner = state.lock_inner();
    inner.audio.set_automatic_preload(false);
    let path = dir.path().join("Song.ocp");
    let reopened = Candidate::parse(std::fs::read_to_string(&path).unwrap()).unwrap();
    commands::install_clip_project(&mut inner, path, reopened, false).unwrap();
    assert_eq!(inner.dsl_source, format!("@ocp \"0.1.0\"\n{changed}"));
    let item = &inner.authored.as_ref().unwrap().project.tracks[0].placements[0];
    assert_eq!(item.name.as_deref(), Some("Intro"));
    assert_eq!(item.id, id);
    inner.undo_step().unwrap();
    assert_eq!(inner.dsl_source, format!("@ocp \"0.1.0\"\n{SONG}"));
}

#[test]
fn placement_edits_preserve_pass_and_repetition_spelling() {
    let source = "@clip song | length: q\n@track row\n  clip: song [0 - 1], x3 // repeat";
    let input = Candidate::parse(source.to_owned()).unwrap();
    let id = input.document.project.tracks[0].placements[0].id;
    let named = staged(
        &input,
        LabelEdit::PlacementName {
            id,
            name: "A | B".into(),
        },
    );
    let muted = staged(&named, LabelEdit::PlacementMute { id, muted: true });
    assert_eq!(
        muted.source,
        source.replace("x3", r#"x3, name: "A | B", mute"#)
    );
    let updated = staged(
        &muted,
        LabelEdit::PlacementName {
            id,
            name: "step".into(),
        },
    );
    assert_eq!(updated.source, source.replace("x3", "x3, name: step, mute"));
}

#[test]
fn placement_mute_targets_a_named_reference_after_other_tracks() {
    use crate::{
        commands::clip_operation::ClipOperation, state::clip_document::placement::PlacementEdit,
    };

    let source = r##"@preset p | source: builtin
@clip song | length: q
@clip advisory | length: q
  - keys | preset: p
    @0 C4 2q
@clip phrase | length: q
  - keys | preset: p
    @0 C4 q // nested note

@track A
  clip: phrase [0 - 1]
@track B
  color: "#112233" // track info
  clip: song [2 - 3], name: "late, mute" // placement comment"##
        .replace('\n', "\r\n");
    let input = Candidate::parse(source.clone()).unwrap();
    let id = input.document.project.tracks[1].placements[0].id;
    let stage_agent = |input: &Candidate, action: &str| {
        let request: ClipOperation = serde_json::from_value(json!({
            "action": action,
            "placement_id": id.0,
            "expected_revision": input.document.project.revision,
        }))
        .unwrap();
        request
            .stage_in_session(
                input.document.project.clone(),
                input.document.session.as_ref(),
                &input.source,
            )
            .unwrap()
    };
    let edit = LabelEdit::PlacementMute { id, muted: true };
    let muted = staged(&input, edit.clone());
    assert_eq!(
        muted.source,
        source.replace(" // placement comment", ", mute // placement comment")
    );
    assert!(!muted.document.project.tracks[0].placements[0].muted);
    assert!(muted.document.project.tracks[1].placements[0].muted);
    assert_eq!(muted.document.project.tracks[1].placements[0].id, id);
    let agent_muted = stage_agent(&input, "mute").into_candidate();
    assert_eq!(agent_muted.source, muted.source);
    assert_eq!(agent_muted.document.project, muted.document.project);
    assert_eq!(agent_muted.prepared_score(), muted.prepared_score());
    let PlacementEdit::Unchanged(warnings) = stage_agent(&agent_muted, "mute") else {
        panic!("a repeated agent mute should keep the installed warnings");
    };
    assert!(!warnings.is_empty());
    assert_eq!(
        warnings.iter().map(|issue| issue.code).collect::<Vec<_>>(),
        muted
            .warnings
            .iter()
            .map(|issue| issue.code)
            .collect::<Vec<_>>()
    );
    assert!(
        edit.stage(
            muted.document.project.clone(),
            &muted.source,
            muted.document.session.as_ref()
        )
        .unwrap()
        .is_none()
    );
    let unmuted = staged(&muted, LabelEdit::PlacementMute { id, muted: false });
    assert_eq!(unmuted.source, source);
    let agent_unmuted = stage_agent(&agent_muted, "unmute").into_candidate();
    assert_eq!(agent_unmuted.source, unmuted.source);
    assert_eq!(agent_unmuted.document.project, unmuted.document.project);
    assert_eq!(agent_unmuted.prepared_score(), unmuted.prepared_score());
}

#[test]
fn renaming_a_gapped_owner_preserves_the_gap_without_weakening_other_edits() {
    const GAPPED: &str = r#"@clip vox | sample: "a.wav"
  tune: | scale: G major, snap: scale, retune: 12ms
@track vox
  clip: vox [0 - 4]
  clip: vox [4 - 8]"#;
    let dir = tempfile::tempdir().unwrap();
    let state = AppState::new();
    let mut inner = state.lock_inner();
    inner.audio.set_automatic_preload(false);
    let stamp = |inner: &AppStateInner| -> Base {
        serde_json::from_value(json!({
            "document_start": inner.document_start,
            "revision": inner.revision,
            "content_epoch": inner.content_epoch,
            "save_epoch": inner.save_epoch,
        }))
        .unwrap()
    };
    for (index, source) in [SONG, GAPPED].into_iter().enumerate() {
        commands::install_clip_project(
            &mut inner,
            dir.path().join(format!("test{index}.ocp")),
            Candidate::parse(source.into()).unwrap(),
            true,
        )
        .unwrap();
        let base = stamp(&inner);
        let input = Candidate::parse(GAPPED.into()).unwrap();
        let rename = LabelEdit::ClipName {
            id: input.document.project.clips[0].id,
            name: "lead".into(),
        };
        let candidate = || Some(staged(&input, rename.clone()));
        if source == SONG {
            assert!(inner.authored.as_ref().unwrap().playback_gap.is_none());
            assert_eq!(
                rename
                    .publish(base, &mut inner, candidate())
                    .err()
                    .unwrap()
                    .code,
                "clip.playback"
            );
            assert_eq!(inner.dsl_source, SONG);
            continue;
        }
        let old = inner
            .authored
            .as_ref()
            .unwrap()
            .playback_gap
            .clone()
            .unwrap();
        assert_eq!(old.owner.as_deref(), Some("vox"));
        assert_eq!(
            base.publish(&mut inner, candidate(), "Note edit")
                .err()
                .unwrap()
                .code,
            "clip.playback"
        );
        let mute = LabelEdit::PlacementMute {
            id: input.document.project.tracks[0].placements[0].id,
            muted: true,
        };
        assert_eq!(
            mute.publish(base, &mut inner, candidate())
                .err()
                .unwrap()
                .code,
            "clip.playback"
        );
        assert_eq!(inner.dsl_source, GAPPED);
        rename.publish(base, &mut inner, candidate()).unwrap();
        let gap = inner
            .authored
            .as_ref()
            .unwrap()
            .playback_gap
            .as_ref()
            .unwrap();
        assert_eq!(gap.owner.as_deref(), Some("lead"));
        assert_eq!(gap.form, old.form);
        assert!(inner.dsl_source.contains("clip: lead [0 - 4]"));
        inner.undo_step().unwrap();
        assert_eq!(inner.dsl_source, GAPPED);
    }
}

#[test]
fn formatting_edit_projects_the_installed_ids_and_preserves_unchanged_columns() {
    let dir = tempfile::tempdir().unwrap();
    let state = AppState::new();
    let mut inner = state.lock_inner();
    inner.audio.set_automatic_preload(false);
    let mut live = Candidate::parse(SONG.into()).unwrap();
    live.document.project.tracks[0].make_mut().id = TrackId(900);
    live.document.project.identity_high_water = 900;
    let before =
        commands::install_clip_project(&mut inner, dir.path().join("Song.ocp"), live, true)
            .unwrap();
    let base = Base::capture(&inner);
    let next = Candidate::parse(format!("{SONG}\n// outro")).unwrap();
    assert_ne!(next.document.project.tracks[0].id, TrackId(900));
    let reply = base.publish(&mut inner, Some(next), "Comment").unwrap();
    let after = commands::snapshot(&inner);
    assert_eq!(
        after.authored.as_ref().unwrap().project.tracks[0].id,
        TrackId(900)
    );
    let wire = serde_json::to_value(reply).unwrap();
    assert_eq!(wire["authored"]["project"]["tracks"], json!([]));
    assert_eq!(wire["dsl_source"], "\n// outro");
    let expected = commands::clip_reply::EditReply::between(base, &before, after);
    assert_eq!(wire, serde_json::to_value(expected).unwrap());
}

#[test]
fn timeline_mute_reuses_the_reader_for_both_track_and_placement() {
    use oc_dsl::probe::{self, Stage};

    let input = Candidate::parse(SONG.into()).unwrap();
    let row = &input.document.project.tracks[0];
    let edits = [
        LabelEdit::TrackMute {
            id: row.id,
            muted: false,
        },
        LabelEdit::PlacementMute {
            id: row.placements[0].id,
            muted: true,
        },
    ];
    for edit in edits {
        let stage = |session| {
            edit.stage(input.document.project.clone(), &input.source, session)
                .unwrap()
                .unwrap()
        };
        let expected = stage(None);
        let scope = oc_dsl::probe::scope();
        let actual = stage(input.document.session.as_ref());
        assert_eq!(scope.counts().renders, 0);
        assert_eq!(scope.counts().identity_walks, 0);
        assert_eq!(
            scope.work(Stage::RetainedOwners),
            usize::from(probe::ENABLED)
        );
        assert_eq!(actual.source, expected.source);
        assert_eq!(actual.document.project, expected.document.project);
        assert_eq!(actual.prepared_score(), expected.prepared_score());
    }
}

#[test]
fn local_track_rename_reorders_names_without_reassigning_live_ids() {
    use crate::state::clip_document::selector::{ResolvedRoot, Selector};
    let original = Candidate::parse("@track zebra\n@track fox\n@track hare\n".into()).unwrap();
    let id = original.document.project.tracks[0].id;
    let edited = staged(
        &original,
        LabelEdit::TrackName {
            id,
            name: "ant".into(),
        },
    );
    for (candidate, current, missing) in [(&original, "zebra", "ant"), (&edited, "ant", "zebra")] {
        for key in [current.to_owned(), id.0.to_string()] {
            let selector = Selector::parse(&format!("track({key})")).unwrap();
            let resolved = selector.resolve(&candidate.document).unwrap();
            assert!(matches!(resolved.root,ResolvedRoot::Track{row:0,id:actual} if actual==id));
        }
        let selector = Selector::parse(&format!("track({missing})")).unwrap();
        assert!(selector.resolve(&candidate.document).is_err());
    }
}
