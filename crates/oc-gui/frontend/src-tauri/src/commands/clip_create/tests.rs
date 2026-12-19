use super::*;
use crate::commands::shared::ProjectSnapshot;
use serde_json::{Value, json};

fn request(
    snapshot: &ProjectSnapshot,
    track: Option<TrackId>,
    start: &str,
    source: Value,
) -> Request {
    serde_json::from_value(json!({
        "base": {
            "document_start": snapshot.document_start,
            "revision": snapshot.revision,
            "content_epoch": snapshot.content_epoch,
            "save_epoch": snapshot.save_epoch,
        },
        "track_id": track,
        "start": start,
        "source": source,
    }))
    .unwrap()
}

#[test]
fn instrument_creation_and_first_track_commit_as_one_edit_and_keep_source() {
    let directory = tempfile::tempdir().unwrap();
    let source = "@project\r\n  time_signature: 7/8\r\n\r\n// session note\r\n";
    let state = AppState::new();
    let mut inner = state.lock_inner();
    inner.audio.set_automatic_preload(false);
    let snapshot = crate::commands::install_clip_project(
        &mut inner,
        directory.path().join("Song.ocp"),
        Candidate::parse(source.into()).unwrap(),
        true,
    )
    .unwrap();
    let doc = snapshot.authored.as_ref().unwrap().project.clone();
    let request = request(
        &snapshot,
        None,
        "1/3q",
        json!({"kind":"instrument", "source":{"kind":"synth"}}),
    );
    let base = request.base;
    let (next, track, placed) = stage(doc, source, request, None).unwrap();
    let placed = placed.unwrap();
    let project = &next.document.project;
    let row = &project.tracks[0];
    assert_eq!(row.id, track);
    assert_eq!(row.placements[0].id, placed);
    assert_eq!(
        row.placements[0].pass.start,
        Position::from_quarters(Rational::new(1, 3).unwrap())
    );
    assert_eq!(
        row.placements[0].pass.end,
        Position::from_quarters(Rational::new(23, 6).unwrap())
    );
    let [clip] = project.clips.as_slice() else {
        panic!("expected one definition");
    };
    let ClipContent::Instrument(score) = &clip.content else {
        panic!("expected instrument content");
    };
    assert_eq!(project.presets.len(), 1);
    assert_eq!(score.instruments[0].preset, project.presets[0].name);
    assert!(next.source.starts_with(source));
    assert!(!next.source.replace("\r\n", "").contains('\n'));
    let next = base.publish(&mut inner, Some(next), "Add clip").unwrap();
    assert_eq!(inner.undo.applied_level(), 1);
    assert!(!base.matches(&inner));
    let reference = &inner.authored.as_ref().unwrap().project.tracks[0].placements[0].content;
    assert!(matches!(reference, PlacedContent::Shared(_)));
    let reply = serde_json::to_value(Created {
        snapshot: next,
        track_id: track,
        placement_id: Some(placed),
    })
    .unwrap();
    assert_eq!(reply["track_id"], track.0);
    assert_eq!(reply["placement_id"], placed.0);
    assert_eq!(
        reply["snapshot"]["edit_patch"]["authored"]["tracks"]["changed"],
        json!([0])
    );
    assert_eq!(
        reply["snapshot"]["edit_patch"]["authored"]["definitions"]["changed"],
        json!([0])
    );
    inner.undo_step().unwrap();
    assert_eq!(inner.dsl_source, source);
}

#[test]
fn reusing_a_declared_clip_preserves_its_id_and_uses_its_extent() {
    let source = "@clip melody | length: 2q // definition\n@track Lead // destination\n";
    let initial = Candidate::parse(source.into()).unwrap();
    let project = initial.document.project;
    let clip = project.clips[0].id;
    let track = project.tracks[0].id;
    let request = |track| {
        serde_json::from_value(json!({
            "base":{"document_start":1,"revision":0,"content_epoch":0,"save_epoch":0},
            "track_id":track, "start":"5q", "source":{"kind":"reuse","clip_id":clip}
        }))
        .unwrap()
    };
    assert!(stage(project.clone(), source, request(TrackId(u64::MAX)), None).is_err());
    let (next, _, _) = stage(project, source, request(track), None).unwrap();
    assert_eq!(next.document.project.clips.len(), 1);
    let p = &next.document.project.tracks[0].placements[0];
    assert!(matches!(&p.content, PlacedContent::Shared(r) if r.id == Some(clip)));
    assert_eq!(p.pass.end, Position::from_quarters(Rational::from_i128(7)));
    assert!(next.source.starts_with(source));
}

#[test]
fn a_master_automation_clip_creates_a_receiver_and_an_initial_point() {
    let source = "@project\n  tempo: 120\n";
    let doc = Candidate::parse(source.into()).unwrap();
    let request = serde_json::from_value(json!({
        "base":{"document_start":1,"revision":0,"content_epoch":0,"save_epoch":0},
        "start":"2q", "source":{"kind":"automation","target":{"MasterMix":{"control":"Vol"}},"value":{"Level":{"Db":0}}}
    })).unwrap();
    let (next, _, _) = stage(doc.document.project, source, request, None).unwrap();
    assert!(next.document.playback_gap.is_none());
    assert!(next.source.contains("@master"));
    let clip = &next.document.project.clips[0];
    let ClipContent::Automation(lane) = &clip.content else {
        panic!("expected an automation lane");
    };
    assert_eq!(lane.points.len(), 1);
    assert_eq!(
        lane.points[0].position,
        Some(Position::from_quarters(Rational::zero()))
    );
}

#[test]
fn inserted_tracks_keep_order_and_identity_through_undo_redo_save_and_reopen() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("Rows.ocp");
    let source = "@project\n  tempo: 120\n@track Lead\n@track Bass\n";
    let state = AppState::new();
    let rows = |inner: &crate::state::AppStateInner| -> Vec<(TrackId, String)> {
        inner
            .authored
            .as_ref()
            .unwrap()
            .project
            .tracks
            .iter()
            .map(|row| (row.id, row.name.clone()))
            .collect()
    };
    let (original, inserted, published) = {
        let mut inner = state.lock_inner();
        inner.audio.set_automatic_preload(false);
        crate::commands::install_clip_project(
            &mut inner,
            path.clone(),
            Candidate::parse(source.into()).unwrap(),
            true,
        )
        .unwrap();
        let original = rows(&inner);
        let (lead, bass) = (original[0].0, original[1].0);
        let mut inserted = Vec::new();
        // First row, last row and between two rows.
        for position in [
            TrackPosition::Before(lead),
            TrackPosition::After(bass),
            TrackPosition::After(lead),
        ] {
            let request = Request {
                base: Base::capture(&inner),
                track_id: None,
                start: None,
                duration: None,
                source: Source::Track {
                    position,
                    label: "Track".into(),
                },
            };
            let base = request.base;
            let project = inner.authored.as_ref().unwrap().project.clone();
            let text = inner.dsl_source.clone();
            let (next, track, placed) = stage(project, &text, request, None).unwrap();
            assert_eq!(placed, None);
            let level = inner.undo.applied_level();
            base.publish(&mut inner, Some(next), "Add track").unwrap();
            assert_eq!(
                inner.undo.applied_level(),
                level + 1,
                "one undo step per row"
            );
            inserted.push(track);
        }
        let published = rows(&inner);
        assert_eq!(
            published,
            [
                (inserted[0], "Track".to_owned()),
                (lead, "Lead".to_owned()),
                (inserted[2], "Track 3".to_owned()),
                (bass, "Bass".to_owned()),
                (inserted[1], "Track 2".to_owned()),
            ]
        );
        for _ in 0..3 {
            inner.undo_step().unwrap();
        }
        assert_eq!(rows(&inner), original);
        assert_eq!(inner.dsl_source, source);
        for _ in 0..3 {
            inner.redo_step().unwrap();
        }
        assert_eq!(
            rows(&inner),
            published,
            "redo restores the same rows and ids"
        );
        (original, inserted, published)
    };
    assert_eq!(original.len() + inserted.len(), published.len());
    crate::commands::project::save_document(None, &state, None).unwrap();
    let saved = std::fs::read_to_string(&path).unwrap();
    assert_eq!(saved, state.lock_inner().dsl_source);
    drop(state);

    let reopened = AppState::new();
    let mut inner = reopened.lock_inner();
    inner.audio.set_automatic_preload(false);
    crate::commands::install_clip_project(
        &mut inner,
        path.clone(),
        Candidate::parse(saved).unwrap(),
        false,
    )
    .unwrap();
    let names: Vec<String> = rows(&inner).into_iter().map(|(_, name)| name).collect();
    assert_eq!(names, ["Track", "Lead", "Track 3", "Bass", "Track 2"]);
}
