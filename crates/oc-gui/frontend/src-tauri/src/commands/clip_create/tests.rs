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
    let reference = &next.authored.as_ref().unwrap().project.tracks[0].placements[0].content;
    assert!(matches!(reference, PlacedContent::Shared(_)));
    let reply = serde_json::to_value(Created {
        snapshot: next.into(),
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
