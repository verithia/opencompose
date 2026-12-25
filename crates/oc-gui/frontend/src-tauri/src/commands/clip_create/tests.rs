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

#[test]
fn definition_audition_uses_its_own_audio_and_authored_mix() {
    let mix = r#"@project
  tempo: 150
@preset tone | source: builtin, plugin: "builtin.open_synth"
  effects:
    - duck | compression: ratio=4:1
@bus sum | routes: [return]
  effects:
    - duck | compression: ratio=4:1
@bus return
  effects:
    - amp | gain: factor=0.5
@master
  vol: -3dB
  effects:
    - amp | gain: factor=0.75
"#;
    let melody = r#"@clip melody | length: 2q
  - lead | preset: tone, routes: [sum]
    A4 q
  - own_key | preset: tone, routes: [clip(melody).lead.out(main).fx(duck).sidechain1]
    D3 q
"#;
    let arrangement = r#"@bus foreign | routes: [bus(sum).fx(duck).sidechain1]
@clip outside
  - trigger | preset: tone, routes: [foreign]
    C4 q
@clip level | automation: bus(sum).vol, hold, length: 1q
  @0 10%
@clip cutoff | automation: preset(tone).filter.cutoff, hold, length: 1q
  @0 200Hz
@track muted | mute
  clip: melody [4 - 5], name: arrangement, offset: 1q, loop: 2q, mute
@track other
  clip: outside [0 - 1], name: outside_use
  clip: level [0 - 1]
  clip: cutoff [0 - 1]
"#;
    let outbound = melody.replace(
        "fx(duck).sidechain1]",
        "fx(duck).sidechain1, clip(outside).trigger.out(main).fx(duck).sidechain1: {scope: placement(outside_use)}]",
    );
    let original = Candidate::parse(format!("{mix}{outbound}{arrangement}"))
        .unwrap()
        .document
        .project;
    let (audition, selected) = definition_project(&original, original.clips[0].id).unwrap();
    let prepared = oc_engine::clip_preview::prepare(&audition, &[], &[selected], None, None)
        .unwrap()
        .unwrap();
    assert_eq!(prepared.window_seconds, Some((0.0, 0.8)));
    assert!(prepared.plan.edges.iter().any(|edge| {
        use oc_dsl::authored::preview::Node;
        edge.from == Node::Placement(selected)
            && edge.route.to == Node::Placement(selected)
            && edge.route.detector.is_some()
            && edge.role.key
    }));
    let score = prepared.score.unwrap();
    assert_eq!(score.tracks.len(), 2);
    let sum = score.buses.iter().find(|bus| bus.name == "sum").unwrap();
    assert!(sum.gain_automation.is_empty());
    assert_eq!(sum.effects.len(), 1);
    assert_eq!(sum.routes(), ["return"]);
    assert_eq!(audition.buses.len(), 2);
    let return_bus = score.buses.iter().find(|bus| bus.name == "return").unwrap();
    assert_eq!(return_bus.effects.len(), 1);
    let master = score.master.unwrap();
    assert_eq!(master.volume_db, -3.0);
    assert_eq!(master.effects.len(), 1);

    let clean = Candidate::parse(format!(
        "{mix}{melody}@track audition\n  clip: melody [0 - 2]\n"
    ))
    .unwrap()
    .document
    .project;
    let render = |project, placement| {
        oc_engine::clip_preview::render(
            project,
            &[],
            &[placement],
            oc_engine::clip_preview::Window {
                start_sample: 0,
                frames: 38_400,
                sample_rate: 48_000,
                resource_root: None,
                cancel: None,
            },
        )
        .unwrap()
        .unwrap()
        .audio
    };
    let expected = render(&clean, clean.tracks[0].placements[0].id);
    assert!(expected.iter().any(|sample| sample.abs() > 0.001));
    assert!(render(&audition, selected) == expected);
    assert!(original.tracks[0].muted && original.tracks[0].placements[0].muted);
    assert_eq!(original.clips.len(), 4);
}

#[test]
fn definition_audition_resolves_an_inline_clip_by_its_definition_id() {
    let original = Candidate::parse(
        r#"@project
  tempo: 100
@preset p | source: builtin, plugin: "builtin.open_synth"
@track take | mute
  @clip line [3 - 4], offset: 1q, loop: 2q, mute | length: 2q
    - x | preset: p
      C4 q
"#
        .into(),
    )
    .unwrap()
    .document
    .project;
    let PlacedContent::Inline(clip) = &original.tracks[0].placements[0].content else {
        panic!("expected an inline definition");
    };
    let (audition, selected) = definition_project(&original, clip.id).unwrap();
    let prepared = oc_engine::clip_preview::prepare(&audition, &[], &[selected], None, None)
        .unwrap()
        .unwrap();
    assert_eq!(prepared.window_seconds, Some((0.0, 1.2)));
    assert_eq!(prepared.score.unwrap().tracks.len(), 1);
    assert_eq!(audition.clips[0].id, clip.id);
    assert!(Shared::ptr_eq(&audition.clips[0], clip));
}
