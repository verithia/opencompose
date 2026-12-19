use super::*;
use crate::state::clip_document::Candidate;
use oc_dsl::authored::{self, ClipContent, InstrumentDefinition};
use serde_json::{Value, json};

const SONG: &str = r#"// Étude
@preset p | source: builtin, plugin: "builtin.open_synth"
@clip line
  - x | preset: p
    [C4 E4] q v=80 // chord
    cc1 32 // controller
    rest q
    D4 q
@track row
  clip: line [0 - 3], name: a // first
  clip: line [3 - 6], name: b
"#;

fn first(project: &Project) -> &InstrumentDefinition {
    let ClipContent::Instrument(clip) = &project.definitions().next().unwrap().content else {
        panic!()
    };
    &clip.instruments[0]
}

fn run(
    project: Project,
    source: &str,
    scope: Scope,
    change: Value,
) -> Result<Option<Candidate>, Issue> {
    let request = NoteRequest {
        placement_id: Some(project.tracks[0].placements[0].id),
        clip_id: None,
        instrument_id: first(&project).id,
        scope,
        change: serde_json::from_value(change).unwrap(),
    };
    clip_scoped::stage(
        project,
        None,
        source,
        clip_scoped::Target::request(request.placement_id, request.clip_id, scope)?,
        move |doc, id, ids| request.apply(doc, id, ids),
    )
}

#[test]
fn equivalent_onset_spelling_stays_a_structured_note_noop() {
    let source = SONG.replace("[C4 E4]", "@0 C4");
    let project = authored::parse(&source).unwrap();
    let event = first(&project).events[0].id;
    let update = json!({"action": "update", "event_id": event, "member": 0, "start": "0q"});
    assert!(
        run(project, &source, Scope::Linked, update)
            .unwrap()
            .is_none()
    );
}

#[test]
fn definition_note_edit_preserves_an_unplaced_source_and_other_clips() {
    let source = "@clip other | length: 1q\n".to_owned() + SONG.split("@track").next().unwrap();
    let project = authored::parse(&source).unwrap();
    let other = project.clips[0].clone();
    let clip = project.clips[1].id;
    let ClipContent::Instrument(score) = &project.clips[1].content else {
        panic!()
    };
    let instrument = &score.instruments[0];
    let request: NoteRequest = serde_json::from_value(json!({
        "clip_id": clip, "scope":"definition", "instrument_id":instrument.id,
        "change":{"action":"update", "member":1, "event_id":instrument.events[0].id, "pitch":65}
    }))
    .unwrap();
    let event = instrument.events[0].id;
    let updated = clip_scoped::stage(
        project,
        None,
        &source,
        clip_scoped::Target::request(request.placement_id, request.clip_id, request.scope).unwrap(),
        |doc, id, ids| request.apply(doc, id, ids),
    )
    .unwrap()
    .unwrap();
    let doc = updated.document.project;
    assert!(doc.tracks.is_empty());
    assert_eq!(doc.clips.len(), 2);
    assert_eq!(doc.clips[0], other);
    assert_eq!(doc.clips[1].id, clip);
    let ClipContent::Instrument(score) = &doc.clips[1].content else {
        panic!()
    };
    assert_eq!(score.instruments[0].events[0].id, event);
    let EventKind::Notes { pitches, .. } = &score.instruments[0].events[0].kind else {
        panic!()
    };
    assert_eq!(
        pitches.iter().map(Pitch::to_midi).collect::<Vec<_>>(),
        [60, 65]
    );
    assert!(updated.source.contains("// chord"));
    assert!(updated.source.contains("cc1 32 // controller"));
}

#[test]
fn installed_inline_note_edit_splices_only_its_track_and_matches_the_cold_path() {
    let source = format!(
        concat!(
            "// {}\r\n",
            "@preset p | source: builtin, plugin: \"builtin.open_synth\"\r\n",
            "@clip c\r\n  - v | preset: p\r\n    C4 q\r\n",
            "@track untouched\r\n  clip: c [0 - 1]\r\n",
            "@track selected\r\n  clip: c [0 - 1]\r\n",
            "  @clip take [1 - 2], name: solo\r\n    - v | preset: p\r\n      E4 q // inline\r\n",
        ),
        "🎹".repeat(4096)
    );
    let current = Candidate::parse(source.clone()).unwrap().document;
    let project = &current.project;
    let placement = &project.tracks[1].placements[1];
    let authored::PlacedContent::Inline(clip) = &placement.content else {
        panic!("expected an inline clip");
    };
    let ClipContent::Instrument(clip_body) = &clip.content else {
        panic!("expected an instrument clip");
    };
    let instrument = &clip_body.instruments[0];
    let edit = |scope, session| {
        let request = NoteRequest {
            placement_id: Some(placement.id),
            clip_id: Some(clip.id),
            instrument_id: instrument.id,
            scope,
            change: serde_json::from_value(json!({
                "action": "update", "member": 0, "event_id": instrument.events[0].id, "pitch": 65,
            }))
            .unwrap(),
        };
        clip_scoped::stage(
            project.clone(),
            session,
            &source,
            clip_scoped::Target::request(request.placement_id, request.clip_id, scope).unwrap(),
            |doc, id, ids| request.apply(doc, id, ids),
        )
        .unwrap()
        .unwrap()
    };
    for scope in [Scope::Linked, Scope::Occurrence] {
        let work = oc_dsl::probe::scope();
        let warm = edit(scope, current.session.as_ref());
        assert_eq!(
            warm.document.local_edit_from(&current).unwrap().0,
            authored::EditOwner::Track(1)
        );
        assert!(work.parsed_bytes() < 512, "{}", work.parsed_bytes());
        assert_eq!(work.counts().identity_walks, 0);
        assert_eq!(work.counts().validations, 0);
        assert_eq!(work.counts().renders, 0);
        drop(work);
        let cold = edit(scope, None);
        assert_eq!(warm.source, cold.source);
        assert_eq!(
            warm.source.as_str(),
            source.replace("E4 q // inline", "F4 1q // inline")
        );
        assert_eq!(warm.document.project, cold.document.project);
        assert_eq!(warm.prepared_score(), cold.prepared_score());
        assert_eq!(
            serde_json::to_value(&warm.warnings).unwrap(),
            serde_json::to_value(&cold.warnings).unwrap()
        );
    }
}

#[test]
fn linked_member_keeps_expression_and_sequential_controller_at_its_old_onset() {
    let source = SONG
        .replace(
            "v=80",
            "mf v=80 articulation=legato expression={dynamics: mf->p} ch=7",
        )
        .replace('\n', "\r\n");
    let doc = authored::parse(&source).unwrap();
    let old = first(&doc).events.clone();
    let updated = run(
        doc,
        &source,
        Scope::Linked,
        json!({
            "action":"update", "member":1, "event_id":old[0].id, "pitch":65,
            "velocity":101, "start":"1/3q", "duration":"1/3q"
        }),
    )
    .unwrap()
    .unwrap();
    assert_eq!(updated.document.project.clips.len(), 1);
    let new = &first(&updated.document.project).events;
    assert_eq!(new[0].id, old[0].id);
    assert_eq!(new[0].channel, old[0].channel);
    assert_eq!(new[0].position, Some(position("1/3q").unwrap()));
    assert_eq!(new[1].kind, old[1].kind);
    assert_eq!(
        new[1].position,
        Some(Position::from_quarters(Rational::from_i128(1)))
    );
    assert_eq!(new[2..], old[2..]);
    let EventKind::Notes {
        pitches,
        performance,
    } = &new[0].kind
    else {
        panic!()
    };
    assert_eq!(
        pitches.iter().map(Pitch::to_midi).collect::<Vec<_>>(),
        [60, 65]
    );
    let EventKind::Notes {
        performance: mut expected,
        ..
    } = old[0].kind.clone()
    else {
        panic!()
    };
    expected.velocity = Some(101);
    expected.duration = Some(gate("1/3q").unwrap());
    assert_eq!(performance, &expected);
    assert!(updated.source.contains("// chord\r\n"));
    assert!(
        updated
            .source
            .contains("cc1 32 // controller\r\n    rest q\r\n    D4 q\r\n")
    );
}

#[test]
fn batch_splits_selected_members_and_keeps_unselected_notes_and_comments() {
    let source = SONG.replace('\n', "\r\n");
    let doc = authored::parse(&source).unwrap();
    let old = first(&doc).events.clone();
    let updated = run(
        doc,
        &source,
        Scope::Linked,
        json!({"action":"batch", "changes":[
            {"action":"update", "member":1, "event_id":old[0].id, "pitch":65,
             "velocity":101, "start":"1/3q", "duration":"1/3q"},
            {"action":"update", "member":0, "event_id":old[3].id, "pitch":63}
        ]}),
    )
    .unwrap()
    .unwrap();
    let new = &first(&updated.document.project).events;
    let EventKind::Notes {
        pitches,
        performance,
    } = &new[0].kind
    else {
        panic!("expected the retained note");
    };
    let EventKind::Notes {
        performance: old_performance,
        ..
    } = &old[0].kind
    else {
        panic!("expected the original chord");
    };
    assert_eq!(new[0].id, old[0].id);
    assert_eq!(new[0].position, old[0].position);
    assert_eq!(performance, old_performance);
    assert_eq!(pitches[0].to_midi(), 60);
    let EventKind::Notes {
        pitches,
        performance,
    } = &new[1].kind
    else {
        panic!("expected the moved note");
    };
    assert!(old.iter().all(|event| event.id != new[1].id));
    assert_eq!(new[1].position, Some(position("1/3q").unwrap()));
    assert_eq!(performance.duration, Some(gate("1/3q").unwrap()));
    assert_eq!(performance.velocity, Some(101));
    assert_eq!(pitches[0].to_midi(), 65);
    assert_eq!(new[2].id, old[1].id);
    assert_eq!(new[2].position, Some(position("1q").unwrap()));
    assert_eq!(new[3], old[2]);
    assert_eq!(new[4].id, old[3].id);
    assert_eq!(updated.source.matches("// chord\r\n").count(), 1);
    assert!(updated.source.contains("v=80 // chord\r\n    @1/3q F4"));
    assert!(updated.source.contains("cc1 32 // controller\r\n"));
    assert_eq!(authored::parse(&updated.source).unwrap().clips.len(), 1);
}

#[test]
fn batch_updates_adjacent_events_at_their_old_onsets_and_keeps_whole_chords() {
    let source = SONG.replace("    cc1 32 // controller\n    rest q\n", "");
    let doc = authored::parse(&source).unwrap();
    let old = first(&doc).events.clone();
    let updated = run(
        doc,
        &source,
        Scope::Linked,
        json!({"action":"batch", "changes":[
            {"action":"update", "member":1, "event_id":old[0].id, "duration":"2q"},
            {"action":"update", "member":0, "event_id":old[0].id, "duration":"2q"},
            {"action":"update", "member":0, "event_id":old[1].id, "duration":"1/2q"}
        ]}),
    )
    .unwrap()
    .unwrap();
    let new = &first(&updated.document.project).events;
    assert_eq!(new.len(), old.len());
    assert_eq!(new[0].id, old[0].id);
    assert_eq!(new[0].position, None);
    assert_eq!(length(&new[0].kind), gate("2q").unwrap());
    assert_eq!(new[1].id, old[1].id);
    assert_eq!(new[1].position, Some(position("1q").unwrap()));
    assert_eq!(length(&new[1].kind), gate("1/2q").unwrap());
}

#[test]
fn a_batch_refuses_if_splitting_would_move_a_tempo_dependent_sequential_event() {
    let source = SONG.replace("[C4 E4]", "@0.25s [C4 E4]");
    let doc = authored::parse(&source).unwrap();
    let chord = first(&doc).events[0].id;
    let issue = run(
        doc,
        &source,
        Scope::Linked,
        json!({"action":"batch", "changes":[
            {"action":"update", "member":1, "event_id":chord, "duration":"2q"}
        ]}),
    )
    .unwrap_err();
    assert_eq!(issue.code, "clip.cursor");
}

#[test]
fn batch_member_delete_and_pitch_edit_isolate_and_undo_together() {
    let dir = tempfile::tempdir().unwrap();
    let state = AppState::new();
    let mut inner = state.lock_inner();
    inner.audio.set_automatic_preload(false);
    let song = SONG.replace("    cc1 32 // controller\n", "");
    let snap = crate::commands::install_clip_project(
        &mut inner,
        dir.path().join("Song.ocp"),
        Candidate::parse(song.clone()).unwrap(),
        true,
    )
    .unwrap();
    let doc = snap.authored.unwrap().project;
    let old = &first(&doc).events;
    let base = || {
        serde_json::from_value::<Base>(json!({
            "document_start":snap.document_start, "revision":snap.revision,
            "content_epoch":snap.content_epoch, "save_epoch":snap.save_epoch
        }))
        .unwrap()
    };
    let edit = |member, event_id| {
        run(
            doc.clone(),
            &song,
            Scope::Occurrence,
            json!({"action":"batch", "changes":[
                {"action":"delete", "member":0, "event_id":old[0].id},
                {"action":"update", "member":member, "event_id":event_id, "pitch":63}
            ]}),
        )
    };
    assert_eq!(edit(1, old[2].id).unwrap_err().code, "clip.target");
    assert_eq!(edit(0, EventId(u64::MAX)).unwrap_err().code, "clip.target");
    assert_eq!(inner.undo.applied_level(), 0);
    assert_eq!(inner.dsl_source, song);
    let next = edit(0, old[2].id).unwrap().unwrap();
    assert_eq!(next.document.project.clips.len(), 2);
    assert_eq!(next.document.project.clips[0], doc.clips[0]);
    let ClipContent::Instrument(body) = &next.document.project.clips[1].content else {
        panic!("expected an instrument clip");
    };
    let copied = &body.instruments[0].events;
    let EventKind::Notes { pitches, .. } = &copied[0].kind else {
        panic!("expected the retained chord member");
    };
    assert_eq!(pitches.iter().map(Pitch::to_midi).collect::<Vec<_>>(), [64]);
    assert_eq!(copied[2].position, old[2].position);
    assert_ne!(copied[0].id, old[0].id);
    assert!(next.source.contains("[C4 E4] q v=80 // chord"));
    base()
        .publish(&mut inner, Some(next), "Edit clip notes")
        .unwrap();
    let published = inner.dsl_source.clone();
    assert_eq!(
        base()
            .publish(&mut inner, edit(0, old[2].id).unwrap(), "Stale")
            .unwrap_err()
            .code,
        "clip.stale"
    );
    assert_eq!(inner.dsl_source, published);
    assert_eq!(inner.undo.applied_level(), 1);
    inner.undo_step().unwrap();
    assert_eq!(inner.dsl_source, song);
}

#[test]
fn batch_inserts_paste_after_edits_on_one_instrument_as_one_undo_step() {
    let dir = tempfile::tempdir().unwrap();
    let state = AppState::new();
    let mut inner = state.lock_inner();
    inner.audio.set_automatic_preload(false);
    let song = SONG.replace("    cc1 32 // controller\n", "").replace(
        "    D4 q\n",
        "    D4 q\n  - y | preset: p\n    G4 q // other\n",
    );
    let snap = crate::commands::install_clip_project(
        &mut inner,
        dir.path().join("Song.ocp"),
        Candidate::parse(song.clone()).unwrap(),
        true,
    )
    .unwrap();
    let doc = snap.authored.unwrap().project;
    let old = first(&doc).events.clone();
    let ClipContent::Instrument(score) = &doc.clips[0].content else {
        panic!("expected an instrument clip");
    };
    let other = score.instruments[1].clone();
    let base = serde_json::from_value::<Base>(json!({
        "document_start":snap.document_start, "revision":snap.revision,
        "content_epoch":snap.content_epoch, "save_epoch":snap.save_epoch
    }))
    .unwrap();
    let edit = |insert: Value| {
        run(
            doc.clone(),
            &song,
            Scope::Linked,
            json!({"action":"batch", "changes":[
                insert,
                {"action":"update", "member":0, "event_id":old[2].id, "pitch":63},
                {"action":"insert", "pitch":67, "start":"3q", "duration":"1/2q", "velocity":90}
            ]}),
        )
    };
    // One invalid insert refuses the whole batch, including the valid edits.
    for invalid in [
        json!({"action":"insert", "pitch":60, "start":"bad", "duration":"1q", "velocity":90}),
        json!({"action":"insert", "pitch":60, "pad":"x", "start":"1q", "duration":"1q", "velocity":90}),
        json!({"action":"insert", "pitch":60, "start":"1q", "duration":"0q", "velocity":90}),
        json!({"action":"insert", "pitch":60, "start":"1q", "duration":"1q", "velocity":0}),
    ] {
        assert!(edit(invalid).is_err());
    }
    assert_eq!(inner.dsl_source, song);
    let next = edit(
        json!({"action":"insert", "pitch":60, "start":"5/2q", "duration":"1/2q", "velocity":96}),
    )
    .unwrap()
    .unwrap();
    let ClipContent::Instrument(score) = &next.document.project.clips[0].content else {
        panic!("expected an instrument clip");
    };
    assert_eq!(score.instruments[1], other);
    let events = &score.instruments[0].events;
    assert_eq!(events.len(), old.len() + 2);
    assert_eq!(events[..2], old[..2]);
    assert_eq!(events[2].id, old[2].id);
    let midi = |event: &InstrumentEvent| match &event.kind {
        EventKind::Notes { pitches, .. } => pitches.iter().map(Pitch::to_midi).collect::<Vec<_>>(),
        _ => vec![],
    };
    assert_eq!(midi(&events[2]), [63]);
    assert_eq!(midi(&events[3]), [60]);
    assert_eq!(midi(&events[4]), [67]);
    assert_eq!(events[3].position, Some(position("5/2q").unwrap()));
    assert_eq!(events[4].position, Some(position("3q").unwrap()));
    assert!(
        old.iter()
            .all(|event| event.id != events[3].id && event.id != events[4].id)
    );
    assert!(next.source.contains("G4 q // other"));
    base.publish(&mut inner, Some(next), "Edit clip notes")
        .unwrap();
    assert_eq!(inner.undo.applied_level(), 1);
    inner.undo_step().unwrap();
    assert_eq!(inner.dsl_source, song);
}

#[test]
fn one_occurrence_is_one_undo_and_stale_snapshots_cannot_commit() {
    let dir = tempfile::tempdir().unwrap();
    let state = AppState::new();
    let mut inner = state.lock_inner();
    inner.audio.set_automatic_preload(false);
    let song = SONG.replace("    cc1 32 // controller\n", "");
    let snap = crate::commands::install_clip_project(
        &mut inner,
        dir.path().join("Song.ocp"),
        Candidate::parse(song.clone()).unwrap(),
        true,
    )
    .unwrap();
    let base = |epoch| {
        serde_json::from_value::<Base>(json!({
            "document_start":snap.document_start, "revision":snap.revision,
            "content_epoch":epoch, "save_epoch":snap.save_epoch
        }))
        .unwrap()
    };
    let doc = snap.authored.unwrap().project;
    let event = first(&doc).events[0].id;
    let edit = |v| {
        run(
            doc.clone(),
            &song,
            Scope::Occurrence,
            json!({
                "action":"update", "event_id":event, "member":1, "velocity":v
            }),
        )
        .unwrap()
    };
    assert!(edit(80).is_none());
    let next = edit(100).unwrap();
    assert_eq!(next.document.project.clips.len(), 2);
    assert_eq!(next.document.project.clips[0], doc.clips[0]);
    assert_eq!(
        next.document.project.tracks[0].placements[1],
        doc.tracks[0].placements[1]
    );
    assert!(next.source.contains("[C4 E4] q v=80 // chord"));
    assert!(next.source.contains("// first"));
    assert!(
        base(snap.content_epoch + 1)
            .publish(&mut inner, edit(99), "Stale")
            .is_err()
    );
    assert_eq!(inner.undo.applied_level(), 0);
    base(snap.content_epoch)
        .publish(&mut inner, Some(next), "Note")
        .unwrap();
    assert!(
        base(snap.content_epoch)
            .publish(&mut inner, edit(99), "Stale")
            .is_err()
    );
    assert_eq!(inner.undo.applied_level(), 1);
    inner.undo_step().unwrap();
    assert_eq!(inner.dsl_source, song);
}

#[test]
fn inline_kit_edits_only_the_selected_pad_and_deletes_a_whole_chord() {
    let source = r#"@kit k
  pad tap | note: A3
  layer tap | low: 1, high: 127, sample: "tap.wav"
  pad hat | note: C4
  layer hat | low: 1, high: 127, sample: "hat.wav"
@track drums
  @clip fill [0 - 2] | length: 2q
    - hand | preset: k
      [tap hat] q // pulse
      tap q
"#;
    let doc = authored::parse(source).unwrap();
    let id = first(&doc).events[0].id;
    let updated = run(
        doc,
        source,
        Scope::Occurrence,
        json!({
            "action":"update", "event_id":id, "member":0, "pad":"hat"
        }),
    )
    .unwrap()
    .unwrap();
    assert!(updated.document.project.clips.is_empty());
    let EventKind::Hits { pads, .. } = &first(&updated.document.project).events[0].kind else {
        panic!()
    };
    assert_eq!(pads, &["hat", "hat"]);
    let deleted = run(
        updated.document.project,
        &updated.source,
        Scope::Occurrence,
        json!({"action":"delete", "event_id":id}),
    )
    .unwrap()
    .unwrap();
    assert!(deleted.source.contains("rest 1q // pulse"));
    let inserted = run(
        deleted.document.project,
        &deleted.source,
        Scope::Occurrence,
        json!({
            "action":"insert", "start":"1/3q", "duration":"1/3q", "pad":"tap", "velocity":90
        }),
    )
    .unwrap()
    .unwrap();
    let events = &first(&inserted.document.project).events;
    assert_eq!(events.len(), 3);
    let added = events[2].id;
    let removed = run(
        inserted.document.project,
        &inserted.source,
        Scope::Occurrence,
        json!({"action":"delete","event_id":added}),
    )
    .unwrap()
    .unwrap();
    assert_eq!(first(&removed.document.project).events.len(), 2);
    let changed = run(
        removed.document.project,
        &removed.source,
        Scope::Occurrence,
        json!({"action":"channel", "channel":16}),
    )
    .unwrap()
    .unwrap();
    assert_eq!(
        first(&changed.document.project).midi_channel.unwrap().get(),
        16
    );
}

#[test]
fn refuses_incompatible_targets_and_invalid_values() {
    let project = authored::parse(SONG).unwrap();
    let ids = &first(&project).events;
    for patch in [
        json!({"velocity":128}),
        json!({"pitch":255}),
        json!({"member":2}),
        json!({"event_id":ids[1].id}),
        json!({"event_id":ids[2].id}),
        json!({"pad":"wrong"}),
        json!({"start":"bad"}),
        json!({"duration":"0q"}),
    ] {
        let mut change =
            json!({"action":"update", "event_id":ids[0].id, "member":0, "velocity":90});
        change
            .as_object_mut()
            .unwrap()
            .extend(patch.as_object().unwrap().clone());
        assert!(run(project.clone(), SONG, Scope::Occurrence, change).is_err());
    }
    assert!(serde_json::from_value::<Change>(json!({"action":"channel", "channel":17})).is_err());
    assert!(serde_json::from_value::<Change>(json!({"action":"channel"})).is_err());
}

#[test]
fn fixed_step_uses_the_old_step_not_the_gate_and_clock_dependent_edits_refuse() {
    let fixed = SONG.replace("@clip line", "@clip line | step: 1/3q");
    let project = authored::parse(&fixed).unwrap();
    let id = first(&project).events[0].id;
    let changed = run(
        project,
        &fixed,
        Scope::Linked,
        json!({"action":"update", "event_id":id, "member":0, "duration":"2q"}),
    )
    .unwrap()
    .unwrap();
    assert!(
        first(&changed.document.project).events[1]
            .position
            .is_none()
    );
    let moved = run(
        changed.document.project,
        &changed.source,
        Scope::Linked,
        json!({"action":"update", "event_id":id, "member":0, "start":"1/3q"}),
    )
    .unwrap()
    .unwrap();
    assert_eq!(
        first(&moved.document.project).events[1].position,
        Some(position("1/3q").unwrap())
    );

    let elapsed = SONG.replace("[C4 E4]", "@0.25s [C4 E4]");
    let project = authored::parse(&elapsed).unwrap();
    let event = first(&project).events[0].id;
    let issue = run(
        project,
        &elapsed,
        Scope::Linked,
        json!({"action":"update", "event_id":event, "member":0, "duration":"2q"}),
    )
    .unwrap_err();
    assert_eq!(issue.code, "clip.cursor");
}

#[test]
fn a_local_note_edit_keeps_external_detectors_and_control_links() {
    use oc_dsl::address::{RouteDestination, SidechainOwner};
    use oc_dsl::authored::{AuthoredRoutes, PlacedContent};

    let source = r#"@preset p | source: builtin
  effects:
    - compression: ratio=2:1
@clip line // shared
  - x | preset: p
    @2 A4 w // note
@track row
  clip: line [0 - 8], name: a // first
  clip: line [8 - 10], name: b // second
@group pair | members: [a, b], link: [move, duplicate] // both
@control_link ctl | from: cc(1, 1)
  -> target: clip(line).x.mix.pan, formula: linear // target
@bus b | routes: [clip(line).x.out(main).fx1.sidechain1] // all"#;
    let doc = authored::parse(source).unwrap();
    let groups = doc.placement_groups.clone();
    let placements = doc.tracks[0].placements.clone();
    let event = first(&doc).events[0].id;
    let next = run(
        doc,
        source,
        Scope::Occurrence,
        json!({
            "action":"update", "member":0, "event_id":event, "pitch":75
        }),
    )
    .unwrap()
    .unwrap();
    assert_eq!(next.document.project.placement_groups, groups);
    assert_eq!(
        next.document.project.tracks[0].placements[0].id,
        placements[0].id
    );
    assert_eq!(next.document.project.tracks[0].placements[1], placements[1]);
    assert_eq!(next.document.project.controls.links[0].targets.len(), 2);
    assert_eq!(
        next.source.matches(".x.out(main).fx1.sidechain1").count(),
        2
    );
    assert!(next.source.contains("name: a // first"));
    assert!(next.source.contains("A4 w // note"));
    assert!(next.source.contains("link: [move, duplicate] // both"));
    assert!(next.source.contains("formula: linear // target"));
    let reopened = Candidate::parse(next.source.into_inner())
        .unwrap()
        .document
        .project;
    let uses = &reopened.tracks[0].placements;
    assert_eq!(
        reopened.placement_groups[0].members,
        [uses[0].id, uses[1].id]
    );
    assert_eq!(reopened.clips.len(), 2);
    let AuthoredRoutes::Explicit(keys) = &reopened.buses[0].mix.routes else {
        panic!("expected explicit detector sends")
    };
    let targets = &reopened.controls.links[0].targets;
    assert_eq!(keys.len(), 2);
    assert_eq!(targets.len(), 2);
    for (index, clip) in reopened.clips.iter().enumerate() {
        let PlacedContent::Shared(reference) = &uses[1 - index].content else {
            panic!("expected a named clip reference")
        };
        assert_eq!(reference.id, Some(clip.id));
        assert_eq!(targets[index].target.clip_name(), Some(clip.name.as_str()));
        assert!(
            matches!(&keys[index].destination, RouteDestination::Sidechain {
            owner: SidechainOwner::Clip { clip: name, .. }, ..
        } if name == &clip.name)
        );
        let ClipContent::Instrument(part) = &clip.content else {
            panic!("expected instrument")
        };
        let EventKind::Notes { pitches, .. } = &part.instruments[0].events[0].kind else {
            panic!("expected notes")
        };
        assert_eq!(pitches[0].to_midi(), [69, 75][index]);
    }
}

#[test]
fn installed_definition_note_gesture_retains_playback_only_without_placement_uses() {
    use crate::commands::install_clip_project;

    let song = concat!(
        "@preset p | source: builtin, plugin: \"builtin.open_synth\"\n",
        "@clip spare\n  - voice | preset: p\n    C4 q\n",
        "@clip playing\n  - voice | preset: p\n    G4 q\n",
        "@track row\n  clip: playing [0 - 1]\n",
    );
    let dir = tempfile::tempdir().unwrap();
    for muted_use in [false, true] {
        let source = if muted_use {
            format!("{song}  clip: spare [1 - 2], mute\n")
        } else {
            song.to_owned()
        };
        let state = AppState::new();
        let (base, request, tracks) = {
            let mut inner = state.lock_inner();
            inner.audio.set_automatic_preload(false);
            install_clip_project(
                &mut inner,
                dir.path().join(format!("Note-{muted_use}.ocp")),
                Candidate::parse(source.clone()).unwrap(),
                true,
            )
            .unwrap();
            let project = &inner.authored.as_ref().unwrap().project;
            let instrument = first(project);
            let request = NoteRequest {
                placement_id: None,
                clip_id: Some(project.clips[0].id),
                instrument_id: instrument.id,
                scope: Scope::Definition,
                change: Change::Update {
                    event_id: instrument.events[0].id,
                    member: 0,
                    pitch: Some(62),
                    pad: None,
                    start: None,
                    duration: None,
                    velocity: None,
                },
            };
            (
                Base::capture(&inner),
                request,
                inner.project.tracks.as_ptr(),
            )
        };
        let work = oc_dsl::probe::scope();
        let expected_lowerings = usize::from(muted_use && oc_dsl::probe::ENABLED);
        tauri::async_runtime::block_on(apply(&state, base, request)).unwrap();
        assert_eq!(work.take().lowerings, expected_lowerings);

        let mut inner = state.lock_inner();
        assert_eq!(inner.project.tracks.as_ptr() == tracks, !muted_use);
        let edited = inner.dsl_source.clone();
        assert!(edited.contains("D4"));
        assert!(!edited.contains("C4"));

        for (undo, expected) in [(true, source.as_str()), (false, edited.as_str())] {
            let base = Base::capture(&inner);
            let previous = if undo {
                inner.undo_with_previous().unwrap().1
            } else {
                inner.redo_with_previous().unwrap().1
            };
            assert!(previous.source_edits_for(base, &inner).is_some());
            assert_eq!(previous.displaced_score().is_none(), !muted_use);
            assert_eq!(work.take().lowerings, expected_lowerings);
            assert_eq!(inner.dsl_source, expected);
        }
    }
}

#[test]
fn repeated_draw_resize_erase_does_not_leave_redundant_inferred_rests() {
    let original = r#"@preset p | source: builtin, plugin: "builtin.open_synth"
@clip line
  - Bell | preset: p
    C4 q // bell
    E4 q
  - Pad | preset: p
    [C3 G3] w // extent
@track row
  clip: line [0 - 4], name: a
  clip: line [4 - 8], name: b
"#;
    for newline in ["\n", "\r\n"] {
        let original = original.replace('\n', newline);
        let mut project = authored::parse(&original).unwrap();
        let mut source = original.clone();
        for batch in [false, true, false, true] {
            let inserted = run(
            project,
            &source,
            Scope::Linked,
            json!({"action":"insert", "start":"1q", "duration":"1q", "pitch":55, "velocity":80}),
        )
        .unwrap()
        .unwrap();
            let event_id = first(&inserted.document.project).events[2].id;
            let resized = run(
                inserted.document.project,
                &inserted.source,
                Scope::Linked,
                json!({"action":"batch", "changes":[
                    {"action":"update", "event_id":event_id, "member":0, "duration":"3/2q"}
                ]}),
            )
            .unwrap()
            .unwrap();
            let erase = if batch {
                json!({"action":"batch", "changes":[{"action":"delete", "event_id":event_id, "member":0}]})
            } else {
                json!({"action":"delete", "event_id":event_id})
            };
            let deleted = run(
                resized.document.project,
                &resized.source,
                Scope::Linked,
                erase,
            )
            .unwrap()
            .unwrap();
            assert_eq!(first(&deleted.document.project).events.len(), 2);
            assert_eq!(
                deleted.source.len(),
                original.len(),
                "batch deletion: {batch}"
            );
            assert_eq!(deleted.source.as_str(), original, "batch deletion: {batch}");
            assert_eq!(
                deleted
                    .document
                    .project
                    .definitions()
                    .next()
                    .unwrap()
                    .extent()
                    .unwrap(),
                Extent::Musical(gate("4q").unwrap())
            );
            project = deleted.document.project;
            source = deleted.source.to_string();
        }
    }

    let project = authored::parse(original).unwrap();
    let event_id = first(&project).events[1].id;
    let replaced = run(
        project,
        original,
        Scope::Linked,
        json!({"action":"batch", "changes":[
            {"action":"delete", "event_id":event_id, "member":0},
            {"action":"insert", "start":"1q", "duration":"1q", "pitch":55, "velocity":80},
            {"action":"insert", "start":"2q", "duration":"1q", "pitch":57, "velocity":80}
        ]}),
    )
    .unwrap()
    .unwrap();
    assert_eq!(
        replaced.source.lines().count(),
        original.lines().count() + 1
    );
    assert!(replaced.source.lines().all(|line| !line.trim().is_empty()));
    assert_eq!(first(&replaced.document.project).events.len(), 3);

    let commented = original.replace(
        "    E4 q\n",
        "    E4 q\n    @1q G3 3/2q // preserve this note comment\n",
    );
    let project = authored::parse(&commented).unwrap();
    let event_id = first(&project).events[2].id;
    let deleted = run(
        project,
        &commented,
        Scope::Linked,
        json!({"action":"delete", "event_id":event_id}),
    )
    .unwrap()
    .unwrap();
    assert!(!deleted.source.contains("rest"));
    assert!(deleted.source.contains("// preserve this note comment"));

    let only_note = original.replace("    E4 q\n", "");
    let project = authored::parse(&only_note).unwrap();
    let event_id = first(&project).events[0].id;
    let deleted = run(
        project,
        &only_note,
        Scope::Linked,
        json!({"action":"delete", "event_id":event_id}),
    )
    .unwrap()
    .unwrap();
    assert!(first(&deleted.document.project).events.is_empty());
    assert_eq!(
        deleted
            .document
            .project
            .definitions()
            .next()
            .unwrap()
            .extent()
            .unwrap(),
        Extent::Musical(gate("4q").unwrap())
    );
    assert!(deleted.source.contains("// bell"));
}

#[test]
fn generated_rests_keep_sequential_onsets_and_the_only_inferred_extent() {
    let source = SONG.replace("    rest q\n    D4 q", "    @2q D4 q // until end");
    let project = authored::parse(&source).unwrap();
    let events = &first(&project).events;
    let changes = json!({"action":"batch", "changes":[
        {"action":"delete", "event_id":events[0].id, "member":0},
        {"action":"delete", "event_id":events[0].id, "member":1},
        {"action":"delete", "event_id":events[2].id, "member":0}
    ]});
    let deleted = run(project, &source, Scope::Linked, changes)
        .unwrap()
        .unwrap();
    let events = &first(&deleted.document.project).events;
    assert!(matches!(events[0].kind, EventKind::Rest { .. }));
    assert!(matches!(events[1].kind, EventKind::Controller(_)));
    assert!(events[1].position.is_none());
    assert!(matches!(events[2].kind, EventKind::Rest { .. }));
    assert_eq!(events[2].position, Some(position("2q").unwrap()));
    assert!(deleted.source.contains("// until end"));
    assert_eq!(
        deleted
            .document
            .project
            .definitions()
            .next()
            .unwrap()
            .extent()
            .unwrap(),
        Extent::Musical(gate("3q").unwrap())
    );
}

#[test]
fn mixed_batch_keeps_only_the_rest_that_defines_the_extent() {
    let source = r#"@preset p | source: builtin, plugin: "builtin.open_synth"
@clip line | step: q
  - Bell | preset: p
    @0q C4 q
    D4 q
    @2q E4 q
    @3q F4 q // clip extent
    @3q G4 q // tied end
@track row
  clip: line [0 - 4], name: a
"#;
    let project = authored::parse(source).unwrap();
    let events = &first(&project).events;
    let retained = events[3].id;
    let changes = [0, 1, 3, 4]
        .map(|index| json!({"action":"delete", "event_id":events[index].id, "member":0}));
    let deleted = run(
        project,
        source,
        Scope::Linked,
        json!({"action":"batch", "changes":changes}),
    )
    .unwrap()
    .unwrap();
    let events = &first(&deleted.document.project).events;
    assert_eq!(events.len(), 2);
    assert_eq!(events[0].position, Some(position("2q").unwrap()));
    assert!(matches!(events[0].kind, EventKind::Notes { .. }));
    assert_eq!(events[1].id, retained);
    assert!(matches!(events[1].kind, EventKind::Rest { .. }));
    assert!(deleted.source.contains("// clip extent"));
    assert!(deleted.source.contains("// tied end"));
    assert_eq!(
        deleted
            .document
            .project
            .definitions()
            .next()
            .unwrap()
            .extent()
            .unwrap(),
        Extent::Musical(gate("4q").unwrap())
    );
}

#[test]
fn note_reply_carries_retired_event_slots_in_plain_and_packed_edits() {
    use crate::commands::{clip_reply::EditReply, install_clip_project};

    let source = r#"@preset p | source: builtin, plugin: "builtin.open_synth"
@clip line | step: q
  - Bell | preset: p
    @0q [C4 D4] q
    @1q E4 q
    @2q F4 q
    @3q G4 q
@track row
  clip: line [0 - 4], name: a
  clip: line [4 - 8], name: b
"#;
    let state = AppState::new();
    let directory = tempfile::tempdir().unwrap();
    let (base, before, request) = {
        let mut inner = state.lock_inner();
        inner.audio.set_automatic_preload(false);
        let before = install_clip_project(
            &mut inner,
            directory.path().join("Note.ocp"),
            Candidate::parse(source.into()).unwrap(),
            true,
        )
        .unwrap();
        let project = &before.authored.as_ref().unwrap().project;
        let instrument = first(project);
        let changes = [0, 1, 3].map(|slot| batch::MemberChange::Delete {
            event_id: instrument.events[slot].id,
            member: 0,
        });
        let request = NoteRequest {
            placement_id: Some(project.tracks[0].placements[0].id),
            clip_id: Some(project.clips[0].id),
            instrument_id: instrument.id,
            scope: Scope::Occurrence,
            change: Change::Batch {
                changes: changes.into(),
            },
        };
        (Base::capture(&inner), before, request)
    };
    let note = tauri::async_runtime::block_on(apply(&state, base, request)).unwrap();
    let plain = serde_json::to_value(&note).unwrap();
    assert!(plain.get("packed_edit").is_none());
    // The chord retains a member and the last slot retains a rest for the extent.
    assert_eq!(plain["retired_event_slots"], json!([1]));
    assert_eq!(plain["revision"], before.revision + 1);
    let unchanged = serde_json::to_value(NoteReply {
        edit: before.clone().into(),
        retired_event_slots: Vec::new(),
    })
    .unwrap();
    assert!(unchanged.get("retired_event_slots").is_none());

    let mut after = before.clone();
    after
        .dsl_source
        .push_str(&"// Repeat a source note.\n".repeat(2_048));
    let packed = serde_json::to_value(NoteReply {
        edit: EditReply::between(base, &before, after),
        retired_event_slots: note.retired_event_slots,
    })
    .unwrap();
    assert!(packed["packed_edit"].is_object());
    assert_eq!(packed["retired_event_slots"], json!([1]));
}
