use super::*;
use crate::{commands, state::clip_document::Candidate};
use oc_dsl::{authored::PlacedContent, units::Rational};
use serde_json::json;

const SOURCE: &str = r#"// Arrangement comment.
@bus aux
  effects:
    - amp | gain: factor=1
@clip fade | automation: bus(aux).fx(amp).factor, length: 4q, mapping(linear) // Keep the target.
  @0 0.1 // Opening.
  @1 0.6 curve=smooth tension=0.5 // Fixed-step anchor.
  @3q 0.8 // Closing.
@track controls
  clip: fade [0q - 4q]
  clip: fade [4q - 8q]
"#;

fn opened(source: &str) -> (tempfile::TempDir, AppState) {
    let dir = tempfile::tempdir().unwrap();
    let state = AppState::new();
    let mut inner = state.lock_inner();
    inner.audio.set_automatic_preload(false);
    inner.audio.soundfont_path = None;
    commands::install_clip_project(
        &mut inner,
        dir.path().join("Song.ocp"),
        Candidate::parse(source.into()).unwrap(),
        true,
    )
    .unwrap();
    assert!(inner.authored.as_ref().unwrap().playback_gap.is_none());
    drop(inner);
    (dir, state)
}

fn request(
    state: &AppState,
    index: usize,
    scope: &str,
    change: serde_json::Value,
) -> AutomationPointsRequest {
    let inner = state.lock_inner();
    let placement = &inner.authored.as_ref().unwrap().project.tracks[0].placements[index];
    let id = match &placement.content {
        PlacedContent::Inline(clip) => clip.id,
        PlacedContent::Shared(clip) => clip.id.unwrap(),
    };
    serde_json::from_value(json!({
        "base": {"document_start": inner.document_start, "revision": inner.revision,
            "content_epoch": inner.content_epoch, "save_epoch": inner.save_epoch},
        "placement_id":placement.id, "clip_id":id, "scope":scope, "change":change
    }))
    .unwrap()
}

fn submit(
    state: &AppState,
    request: AutomationPointsRequest,
) -> Result<crate::commands::shared::ProjectSnapshot, Issue> {
    tauri::async_runtime::block_on(apply(state, request))?;
    Ok(crate::commands::snapshot(&state.lock_inner()))
}

fn points(project: &Project, index: usize) -> &[AutomationPoint] {
    &automation(&project.definitions().nth(index).unwrap().content)
        .unwrap()
        .points
}

fn set_point(point_id: PointId, value: &str) -> PointTransform {
    serde_json::from_value(json!({"op": "set_value", "point_id": point_id, "value": value}))
        .unwrap()
}

#[test]
fn prepared_point_values_change_only_frozen_existing_anchors_and_undo_together() {
    let source = r#"// Sweep
@master | vol: -1dB
@clip sweep | automation: master.vol, length: 9q
  @0q -8dB // opening
  @2q -6dB curve=smooth tension=0.5 // first selected anchor
  @4q -4dB // second selected anchor
  @6q -2dB // excluded endpoint
  @8q -8dB // ending
@track controls
  clip: sweep [0q - 9q]
"#;
    let (_dir, state) = opened(source);
    let inner = state.lock_inner();
    let original = &inner.authored.as_ref().unwrap().project;
    let clip = original.clips[0].id;
    let base = Base::capture(&inner);
    let old = points(original, 0).to_vec();
    drop(inner);

    let submit = |changes: Vec<PointTransform>| {
        tauri::async_runtime::block_on(clip_scoped::edit_staged_with_result(
            &state,
            base,
            "Edit automation points",
            move |project, session, source, _| {
                let (prepared, transform) = clip_scoped::prepare_with(
                    project,
                    session,
                    clip_scoped::Target::Definition(clip),
                    |_, definition| prepare_point_transform(definition, &[1, 1, 2], &changes),
                )?;
                let stats = transform.stats();
                let candidate =
                    clip_scoped::stage_prepared(prepared, session, source, |project, id, ids| {
                        transform.apply(project, id, ids, Rational::zero(), None)
                    })?;
                Ok((candidate, stats))
            },
            |_| Ok(()),
        ))
    };
    let (_, unchanged) = submit(vec![
        set_point(old[1].id, "-8dB"),
        set_point(old[1].id, "-6dB"),
    ])
    .unwrap();
    assert_eq!(unchanged, PointTransformStats::default());
    assert_eq!(state.lock_inner().undo.applied_level(), 0);
    let invalid = submit(vec![
        set_point(old[1].id, "-12dB"),
        set_point(old[2].id, "1Hz"),
    ]);
    assert_eq!(invalid.unwrap_err().code, "authored.invalid_value");
    assert_eq!(state.lock_inner().dsl_source, source);
    assert_eq!(state.lock_inner().undo.applied_level(), 0);
    assert_eq!(
        submit(vec![set_point(old[3].id, "-12dB")])
            .unwrap_err()
            .code,
        "clip.target"
    );

    let (_, changed) = submit(vec![
        set_point(old[1].id, "-12dB"),
        set_point(old[2].id, "-10dB"),
    ])
    .unwrap();
    assert_eq!(
        changed,
        PointTransformStats {
            changed_points: 2,
            ..PointTransformStats::default()
        }
    );
    let mut expected = old.clone();
    expected[1].value = oc_dsl::authored::parse_automation_value("-12dB").unwrap();
    expected[2].value = oc_dsl::authored::parse_automation_value("-10dB").unwrap();
    let changed_source = source
        .replace("@2q -6dB", "@2q -12dB")
        .replace("@4q -4dB", "@4q -10dB");
    let mut inner = state.lock_inner();
    assert_eq!(
        points(&inner.authored.as_ref().unwrap().project, 0),
        expected
    );
    assert_eq!(inner.dsl_source, changed_source);
    assert_eq!(inner.undo.applied_level(), 1);
    inner.undo_step().unwrap();
    assert_eq!(inner.dsl_source, source);
    inner.redo_step().unwrap();
    assert_eq!(inner.dsl_source, changed_source);
}

#[test]
fn prepared_point_values_refuse_an_id_when_the_range_has_no_anchors() {
    let project = oc_dsl::authored::parse(SOURCE).unwrap();
    let empty = prepare_point_transform(&project.clips[0], &[], &[]).unwrap();
    assert_eq!(empty.stats(), PointTransformStats::default());
    let point_id = points(&project, 0)[0].id;
    assert_eq!(
        prepare_point_transform(&project.clips[0], &[], &[set_point(point_id, "0.5")])
            .unwrap_err()
            .code,
        "clip.target"
    );
    assert!(
        serde_json::from_value::<PointTransform>(json!({
            "op":"set_value", "point_id":point_id, "value":"0.5\n@2q 0.2"
        }))
        .is_err()
    );
    assert!(
        serde_json::from_value::<PointTransform>(json!({
            "op":"set_value", "point_id":point_id, "value":{"Number":0.5}
        }))
        .is_err()
    );
}

#[test]
fn seconds_edit_round_trips_all_eighteen_places_through_the_command_and_source() {
    let source = r#"@bus motion
  effects:
    - delay: time_l=1ms, time_r=1ms, feedback=0%, mix=100%, interpolate=true
@clip sweep | automation: bus(motion).fx1.time_l
  @0 1.123456789012345678s
  @1 126ms
@track Sweep
  clip: sweep [0q - 2q]
"#;
    let (_dir, state) = opened(source);
    let point = {
        let inner = state.lock_inner();
        points(&inner.authored.as_ref().unwrap().project, 0)[0].id
    };
    let value = json!({"Seconds": {"exact_mantissa": "1123456789012345679", "scale": 18}});
    let edit = request(
        &state,
        0,
        "linked",
        json!({"action": "update", "point_id": point, "value": value}),
    );
    let published = submit(&state, edit).unwrap();
    let updated = source.replace("1.123456789012345678s", "1.123456789012345679s");
    assert_eq!(published.dsl_source, updated);
    let reopened = Candidate::parse(updated).unwrap();
    assert_eq!(
        serde_json::to_value(&points(&reopened.document.project, 0)[0].value).unwrap(),
        value
    );
    let mut inner = state.lock_inner();
    inner.undo_step().unwrap();
    assert_eq!(inner.dsl_source, source);
}

#[test]
fn definition_automation_inserts_without_a_placement_and_pins_the_successor() {
    let source = SOURCE.split("@track").next().unwrap();
    let (_dir, state) = opened(source);
    let change = {
        let inner = state.lock_inner();
        let clip = &inner.authored.as_ref().unwrap().project.clips[0];
        serde_json::from_value(json!({
            "base": {"document_start":inner.document_start, "revision":inner.revision,
                "content_epoch":inner.content_epoch, "save_epoch":inner.save_epoch},
            "clip_id":clip.id, "scope":"definition",
            "change":{"action":"insert", "position":"1/2q", "value":{"Number":0.4}}
        }))
        .unwrap()
    };
    let project = submit(&state, change).unwrap().authored.unwrap().project;
    assert!(project.tracks.is_empty());
    assert_eq!(project.clips.len(), 1);
    let points = points(&project, 0);
    assert_eq!(points.len(), 4);
    assert_eq!(points[1].value, Value::Number(0.4));
    assert_eq!(
        points[2].position,
        Some(Position::from_quarters(Rational::from_i128(1)))
    );
    let mut inner = state.lock_inner();
    assert!(inner.dsl_source.contains("// Fixed-step anchor."));
    assert_eq!(inner.undo.applied_level(), 1);
    inner.undo_step().unwrap();
    assert_eq!(inner.dsl_source, source);
}

#[test]
fn definition_automation_uses_only_a_placement_of_that_definition_as_its_clock() {
    let source = r#"@project
  tempo: 120
    @2 60
@bus aux
  effects:
    - amp | gain: factor=1
@clip fade | automation: bus(aux).fx(amp).factor, mapping(linear)
  @1s 0.1 // Keep elapsed time.
  @1.5q 0.8
@clip another | automation: bus(aux).fx(amp).factor, mapping(linear)
  @0q 0.5
  @1q 0.7

@track controls
  clip: another [0q - 4q]
  clip: fade [4q - 8q]
  clip: fade [8q - 12q]
"#;
    let (_dir, state) = opened(source);
    let (original, clip, first, reference) = {
        let inner = state.lock_inner();
        let project = &inner.authored.as_ref().unwrap().project;
        let placements = &project.tracks[0].placements;
        (
            project.clone(),
            project.clips[0].id,
            placements[0].id,
            placements[2].id,
        )
    };
    let request = |timing| {
        let inner = state.lock_inner();
        serde_json::from_value(json!({
            "base": {"document_start":inner.document_start, "revision":inner.revision,
                "content_epoch":inner.content_epoch, "save_epoch":inner.save_epoch},
            "clip_id":clip, "scope":"definition", "timing_placement_id":timing,
            "change":{"action":"insert", "position":"5/4q", "value":{"Number":0.4}}
        }))
        .unwrap()
    };
    let unrelated = submit(&state, request(first)).unwrap_err();
    assert_eq!(unrelated.code, "clip.target");
    assert_eq!(state.lock_inner().dsl_source, source);

    let edited = submit(&state, request(reference))
        .unwrap()
        .authored
        .unwrap()
        .project;
    assert_eq!(edited.tracks, original.tracks);
    assert_eq!(edited.clips.len(), 2);
    assert_eq!(edited.clips[1], original.clips[1]);
    let points = points(&edited, 0);
    assert_eq!(
        points[0].position.as_ref().unwrap().authored.as_deref(),
        Some("1s")
    );
    assert_eq!(points[1].value, Value::Number(0.4));
    assert_eq!(points[2].value, Value::Number(0.8));
    let inner = state.lock_inner();
    assert_eq!(inner.undo.applied_level(), 1);
    assert!(inner.dsl_source.contains("// Keep elapsed time."));
}

#[test]
fn linked_edits_preserve_identity_comments_and_implicit_onsets_through_reopen_and_undo() {
    let (_dir, state) = opened(SOURCE);
    let ids: Vec<_> = points(&state.lock_inner().authored.as_ref().unwrap().project, 0)
        .iter()
        .map(|point| point.id)
        .collect();
    let update = |position| {
        request(
            &state,
            0,
            "linked",
            json!({
                "action":"update", "point_id":ids[0], "position":position,
                "value":{"Number":0.25}, "shape":{"curve":"exponential","curvature":2}
            }),
        )
    };
    let stale = update("1/4q");
    let project = submit(&state, update("1/2q"))
        .unwrap()
        .authored
        .unwrap()
        .project;
    assert_eq!(submit(&state, stale).unwrap_err().code, "clip.stale");
    assert_eq!(project.clips.len(), 1);
    let points = points(&project, 0);
    assert_eq!(points.iter().map(|point| point.id).collect::<Vec<_>>(), ids);
    assert_eq!(points[0].value, Value::Number(0.25));
    assert_eq!(points[0].curve, Some(Curve::Exponential));
    assert_eq!(points[0].curvature, Some(2.0));
    assert_eq!(
        points[1]
            .position
            .as_ref()
            .unwrap()
            .exact()
            .unwrap()
            .musical,
        Rational::from_i128(1)
    );
    assert_eq!(points[1].tension, Some(0.5));
    let mut inner = state.lock_inner();
    let source = inner.dsl_source.clone();
    for unchanged in [
        "// Arrangement comment.",
        "// Keep the target.",
        "0.25 curve=exponential curvature=2 // Opening.",
        "0.6 curve=smooth tension=0.5 // Fixed-step anchor.",
        "@3q 0.8 // Closing.",
    ] {
        assert!(source.contains(unchanged), "{source}");
    }
    let reopened = Candidate::parse(source.to_string()).unwrap();
    assert!(reopened.document.playback_gap.is_none());
    assert_eq!(
        oc_dsl::authored::serialize(&reopened.document.project),
        oc_dsl::authored::serialize(&project)
    );
    assert_eq!(inner.undo.applied_level(), 1);
    inner.undo_step().unwrap();
    assert_eq!(inner.dsl_source, SOURCE);
    inner.redo_step().unwrap();
    assert_eq!(inner.dsl_source, source);
}

#[test]
fn occurrence_edits_copy_only_once_and_failures_do_not_split() {
    let (_dir, state) = opened(SOURCE);
    let original = state
        .lock_inner()
        .authored
        .as_ref()
        .unwrap()
        .project
        .clone();
    let point = points(&original, 0)[0].id;
    let change = |change| request(&state, 1, "occurrence", change);
    submit(
        &state,
        change(json!({"action":"update", "point_id":point, "value":{"Number":0.1}})),
    )
    .unwrap();
    assert!(
        submit(
            &state,
            change(json!({"action":"update", "point_id":point, "position":"3q"}))
        )
        .is_err()
    );
    assert_eq!(state.lock_inner().undo.applied_level(), 0);
    assert_eq!(state.lock_inner().dsl_source, SOURCE);
    let result = submit(
        &state,
        change(json!({"action":"update", "point_id":point, "value":{"Number":0.2}})),
    )
    .unwrap()
    .authored
    .unwrap()
    .project;
    assert_eq!(result.clips.len(), 2);
    assert_eq!(points(&result, 0), points(&original, 0));
    assert_eq!(points(&result, 1)[0].value, Value::Number(0.2));
    assert_ne!(points(&result, 1)[0].id, point);
    assert_eq!(
        result.tracks[0].placements[0].content,
        original.tracks[0].placements[0].content
    );
    assert_ne!(
        result.tracks[0].placements[1].content,
        original.tracks[0].placements[1].content
    );
    assert_eq!(state.lock_inner().undo.applied_level(), 1);
}

#[test]
fn inline_insertion_and_deletion_round_trip_crlf_and_keep_adjacent_comments() {
    let source = "@bus aux\r\n  effects:\r\n    - amp | gain: factor=1\r\n@clip fade | automation: bus(aux).fx(amp).factor, length: 4q\r\n  @1q 0.4 // Keep.\r\n  @3q 0.8 // Tail.\r\n\r\n@track controls\r\n  clip: fade [0q - 4q]";
    let (_dir, state) = opened(source);
    let insert = |position, value, shape: serde_json::Value| {
        request(
            &state,
            0,
            "linked",
            json!({
                "action":"insert", "position":position, "value":{"Number":value}, "shape":shape
            }),
        )
    };
    let project = submit(
        &state,
        insert("0q", 0.2, json!({"curve":"smooth", "tension":0.25})),
    )
    .unwrap()
    .authored
    .unwrap()
    .project;
    let added = points(&project, 0)[0].id;
    assert_eq!(points(&project, 0).len(), 3);
    assert_eq!(points(&project, 0)[0].curve, Some(Curve::Smooth));
    assert_eq!(points(&project, 0)[0].tension, Some(0.25));
    assert!(submit(&state, insert("1q", 0.9, json!(null))).is_err());
    let project = submit(
        &state,
        insert(
            "7/2q",
            0.9,
            json!({"curve":"exponential", "curvature":-3.0}),
        ),
    )
    .unwrap()
    .authored
    .unwrap()
    .project;
    assert_eq!(points(&project, 0)[3].value, Value::Number(0.9));
    assert_eq!(points(&project, 0)[3].curve, Some(Curve::Exponential));
    assert_eq!(points(&project, 0)[3].curvature, Some(-3.0));
    let remove = request(
        &state,
        0,
        "linked",
        json!({"action":"delete","point_id":added}),
    );
    let project = submit(&state, remove).unwrap().authored.unwrap().project;
    assert_eq!(points(&project, 0).len(), 3);
    let source = &state.lock_inner().dsl_source.clone();
    assert!(source.contains("@1q 0.4 // Keep.\r\n"));
    assert!(source.contains("@3q 0.8 // Tail.\r\n"));
    assert!(!source.replace("\r\n", "").contains('\n'));
    let reopened = Candidate::parse(source.to_string()).unwrap();
    assert!(reopened.document.playback_gap.is_none());
    assert_eq!(
        points(&reopened.document.project, 0)[2].curvature,
        Some(-3.0)
    );
}

#[test]
fn dense_anchor_update_publishes_only_the_changed_authored_and_score_points() {
    verify_dense_anchor_reply(256, 132);
}

#[test]
#[ignore = "65,536-point command and wire stress case"]
fn dense_anchor_update_stress() {
    verify_dense_anchor_reply(65_536, 34_676);
}

fn verify_dense_anchor_reply(count: usize, index: usize) {
    use serde_json::Value as Json;
    use std::fmt::Write;

    const UPDATED: f64 = -36.8636;
    let mut source = String::from(
        "// Dense automation 🎹\n@master | vol: -1dB\n@clip gain | automation: master.vol, length: 256q\n",
    );
    let (mut from, mut to) = (0, 0);
    for i in 0..count {
        if i == index {
            let at = position(&format!("{i}/256q"))
                .unwrap()
                .canonical_clip_text();
            write!(source, "  @{at} ").unwrap();
            from = source.len();
        } else {
            write!(source, "  @{i}/256q ").unwrap();
        }
        write!(source, "{}", -30.0 + (i % 17) as f64 / 2.0).unwrap();
        if i == index {
            to = source.len();
        }
        source.push_str(if i % 13 == 0 {
            "dB curve=smooth\n"
        } else {
            "dB\n"
        });
    }
    source.push_str("@track controls\n  clip: gain [0q - 256q]\n");
    let (_dir, state) = opened(&source);
    let project = state
        .lock_inner()
        .authored
        .as_ref()
        .unwrap()
        .project
        .clone();
    let point_id = points(&project, 0)[index].id;
    assert_eq!(points(&project, 0).len(), count);
    let change = || {
        request(
            &state,
            0,
            "linked",
            json!({"action":"update", "point_id":point_id, "value":{"Level":{"Db":UPDATED}}}),
        )
    };
    let stale = change();
    let work = oc_dsl::probe::scope();
    let reply = tauri::async_runtime::block_on(apply(&state, change())).unwrap();
    if oc_dsl::probe::ENABLED {
        assert_eq!(
            work.counts().parses,
            1,
            "only refresh the edited declaration"
        );
        assert_eq!(
            work.counts().identity_walks,
            0,
            "admit the retained session identities"
        );
        assert_eq!(
            work.counts().renders,
            0,
            "avoid a complete canonical rendering"
        );
        assert!(work.work(oc_dsl::probe::Stage::ParsedBytes) < source.len());
    }
    drop(work);
    let bytes = serde_json::to_vec(&reply).unwrap();
    println!(
        "dense anchor command reply: {} bytes for {count} points",
        bytes.len()
    );
    assert!(
        bytes.len() < 8 * 1024,
        "dense edit sent {} bytes",
        bytes.len()
    );
    let wire: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    let patch = &wire["edit_patch"];
    assert!(patch.is_object(), "expected an ordinary sparse edit");
    assert_eq!(wire["authored"]["project"]["clips"], json!([]));
    assert!(wire["project"]["master"].is_null());

    let mut expected_source = source.clone();
    expected_source.replace_range(from..to, &UPDATED.to_string());
    let inner = state.lock_inner();
    assert_eq!(inner.dsl_source, expected_source.as_str());
    let start = patch["prefix"].as_u64().unwrap() as usize;
    let end = source.encode_utf16().count() - patch["suffix"].as_u64().unwrap() as usize;
    let mut expanded = source.encode_utf16().collect::<Vec<_>>();
    expanded.splice(
        start..end,
        wire["dsl_source"].as_str().unwrap().encode_utf16(),
    );
    assert_eq!(String::from_utf16(&expanded).unwrap(), expected_source);

    let mut expected = project;
    let ClipContent::Automation(lane) = &mut expected.clips[0].make_mut().content else {
        panic!("expected automation");
    };
    lane.points[index].value = Value::Level(oc_dsl::authored::Level::Db(UPDATED));
    let document = inner.authored.as_ref().unwrap();
    let readback = document
        .session
        .as_ref()
        .unwrap()
        .readback(&inner.dsl_source)
        .unwrap();
    assert_eq!(
        readback.refreshed_owner(),
        Some(oc_dsl::authored::EditOwner::Clip(0))
    );
    let actual = &document.project;
    expected.revision = actual.revision;
    assert_eq!(actual, &expected);

    let cold = Candidate::parse(expected_source).unwrap();
    let cold_reader = cold
        .document
        .session
        .as_ref()
        .unwrap()
        .readback(&cold.source)
        .unwrap();
    assert_eq!(readback.warnings(), cold_reader.warnings());
    assert_eq!(&inner.project, cold.prepared_score());
    let score_points = &inner.project.master.as_ref().unwrap().gain_automation[0].points;
    assert_eq!(score_points.len(), count);
    let amplitude = score_points[index].value.as_f64().unwrap();

    // Inspect the producer's actual recursive edits. A field-only edit on
    // the point keeps its position object and the other points in the base.
    fn field<'a>(change: &'a Json, key: &str) -> &'a Json {
        let fields = &change["Fields"];
        assert_eq!(fields["remove"], json!([]));
        let put = fields["put"].as_array().unwrap();
        assert_eq!(put.len(), 1);
        assert_eq!(put[0][0], key);
        &put[0][1]
    }
    fn item(change: &Json, len: usize, slot: usize) -> &Json {
        assert_eq!(change["Items"]["len"], len);
        let put = change["Items"]["put"].as_array().unwrap();
        assert_eq!(put.len(), 1);
        assert_eq!(put[0][0], slot);
        &put[0][1]
    }
    let definitions = &patch["authored"]["definitions"];
    assert_eq!(definitions["changed"], json!([]));
    let edits = definitions["edits"].as_array().unwrap();
    assert_eq!(edits.len(), 1);
    assert_eq!(edits[0][0], 0);
    let mut authored = &edits[0][1];
    for key in ["content", "Automation", "points"] {
        authored = field(authored, key);
    }
    let authored_point = item(authored, count, index);
    assert_eq!(
        field(field(field(authored_point, "value"), "Level"), "Db")["Set"],
        UPDATED
    );
    let master = patch["score"]["headers"]
        .as_array()
        .unwrap()
        .iter()
        .find(|entry| entry[0] == "master")
        .unwrap();
    let lane = item(field(&master[1], "gain_automation"), 1, 0);
    let score_point = item(field(lane, "points"), count, index);
    assert_eq!(
        field(field(score_point, "value"), "Number")["Set"],
        amplitude
    );
    drop(inner);

    let stale = tauri::async_runtime::block_on(apply(&state, stale)).unwrap_err();
    assert_eq!(stale.code, "clip.stale");
}

#[test]
fn bezier_clip_edit_publishes_playable_sparse_shape_and_reopens_after_history() {
    let source = concat!(
        "@master | vol: -1dB\r\n",
        "@clip gain | automation: master.vol, length: 2q\r\n",
        "  @0q -12dB // outgoing shape\r\n",
        "  @1q -3dB // finish\r\n",
        "@track controls\r\n  clip: gain [0q - 2q]\r\n",
    );
    let (_dir, state) = opened(source);
    let id = points(&state.lock_inner().authored.as_ref().unwrap().project, 0)[0].id;
    let handles = [0.25, 0.1, 0.75, 0.9];
    let edit = request(
        &state,
        0,
        "linked",
        json!({
            "action":"update", "point_id":id, "shape":{"curve":null, "bezier":handles}
        }),
    );
    let reply = tauri::async_runtime::block_on(apply(&state, edit)).unwrap();
    let wire = serde_json::to_value(reply).unwrap();
    let patch = &wire["edit_patch"];
    assert!(patch.is_object(), "expected an ordinary sparse edit");
    assert_eq!(patch["authored"]["definitions"]["changed"], json!([]));
    assert_eq!(wire["project"]["master"], serde_json::Value::Null);

    let field = |value: &serde_json::Value, name: &str| {
        value["Fields"]["put"]
            .as_array()
            .unwrap()
            .iter()
            .find(|entry| entry[0] == name)
            .unwrap()[1]
            .clone()
    };
    let master = patch["score"]["headers"]
        .as_array()
        .unwrap()
        .iter()
        .find(|entry| entry[0] == "master")
        .unwrap();
    let lane = &field(&master[1], "gain_automation")["Items"]["put"][0][1];
    let outgoing = &field(lane, "points")["Items"]["put"][0];
    assert_eq!(outgoing[0], 0);
    assert_eq!(
        field(&outgoing[1], "curve")["Set"],
        json!({"bezier":handles})
    );

    let saved = state.lock_inner().dsl_source.to_string();
    let expected = source.replace(
        "-12dB // outgoing shape",
        "-12dB bezier=bezier(0.25, 0.1, 0.75, 0.9) // outgoing shape",
    );
    assert_eq!(saved, expected);

    let controls = oc_dsl::ast::AutomationBezier::try_from(handles).unwrap();
    let curve = Curve::Bezier(controls);
    let published_score = {
        let mut inner = state.lock_inner();
        let document = inner.authored.as_ref().unwrap();
        assert!(document.playback_gap.is_none());
        let point = &points(&document.project, 0)[0];
        assert_eq!(point.id, id);
        assert_eq!(point.bezier, Some(Bezier(handles)));
        assert_eq!(
            inner.project.master.as_ref().unwrap().gain_automation[0].points[0].curve,
            curve,
        );
        let score = inner.project.clone();
        inner.undo_step().unwrap();
        assert_eq!(inner.dsl_source, source);
        assert_eq!(
            inner.project.master.as_ref().unwrap().gain_automation[0].points[0].curve,
            Curve::Linear,
        );
        inner.redo_step().unwrap();
        assert_eq!(inner.dsl_source, saved);
        assert_eq!(inner.project, score);
        score
    };
    let reopened = Candidate::parse(saved).unwrap();
    assert!(reopened.document.playback_gap.is_none());
    assert_eq!(*reopened.prepared_score(), published_score);
}

#[test]
fn bezier_clip_edit_rejects_invalid_shapes_even_without_a_placement() {
    let source = "@master | vol: -1dB\n@clip gain | automation: master.vol, length: 2q\n  @0q -12dB\n  @1q -3dB\n";
    let (_dir, state) = opened(source);
    for shape in [
        json!({"curve": null, "bezier": [0.25, -0.1, 0.75, 0.9]}),
        json!({"curve": "smooth", "bezier": [0.25, 0.1, 0.75, 0.9]}),
        json!({"curve": null, "bezier": [0.25, 0.1, 0.75, 0.9], "tension": 0.5}),
        json!({"curve": {"bezier": [0.25, 0.1, 0.75, 0.9]}}),
    ] {
        let change = {
            let inner = state.lock_inner();
            let clip = &inner.authored.as_ref().unwrap().project.clips[0];
            serde_json::from_value(json!({
                "base": {"document_start":inner.document_start, "revision":inner.revision,
                    "content_epoch":inner.content_epoch, "save_epoch":inner.save_epoch},
                "clip_id":clip.id, "scope":"definition",
                "change":{"action":"insert", "position":"1/2q", "value":{"Level":{"Db":-6}}, "shape":shape}
            }))
            .unwrap()
        };
        let issue = tauri::async_runtime::block_on(apply(&state, change)).unwrap_err();
        assert_eq!(issue.code, "clip.curve");
        let inner = state.lock_inner();
        assert_eq!(inner.dsl_source, source);
        assert_eq!(inner.undo.applied_level(), 0);
    }
}

#[test]
fn prepared_point_changes_preserve_existing_ids_and_explicit_anchors() {
    let original = Candidate::parse(SOURCE.to_owned()).unwrap();
    let doc = &original.document;
    let clip = &doc.project.clips[0];
    let before = points(&doc.project, 0);
    let insert: PointTransform = serde_json::from_value(json!({
        "op":"insert", "position":"2q", "value":"0.4",
    }))
    .unwrap();
    let delete: PointTransform = serde_json::from_value(json!({
        "op":"delete", "point_id":before[1].id,
    }))
    .unwrap();

    // Insertion has its own anchor. It can be prepared with no matched keys.
    let empty_match = prepare_point_transform(clip, &[], &[insert]).unwrap();
    assert_eq!(empty_match.stats().changed_points, 1);
    assert_eq!(empty_match.stats().inserted_points, 1);

    // Removal still needs a matched identity, even when the lane is known.
    assert_eq!(
        prepare_point_transform(clip, &[0, 2], &[delete])
            .unwrap_err()
            .code,
        "clip.target"
    );
    let operations = [
        serde_json::from_value(json!({"op":"insert", "position":"2q", "value":"0.4"})).unwrap(),
        serde_json::from_value(json!({"op":"delete", "point_id":before[1].id})).unwrap(),
        set_point(before[2].id, "0.9"),
    ];
    let transform = prepare_point_transform(clip, &[1, 2], &operations).unwrap();
    assert_eq!(
        transform.stats(),
        PointTransformStats {
            changed_points: 3,
            inserted_points: 1,
            deleted_points: 1,
        }
    );
    let next = clip_scoped::stage(
        doc.project.clone(),
        doc.session.as_ref(),
        SOURCE,
        clip_scoped::Target::Definition(clip.id),
        move |project, clip, ids| transform.apply(project, clip, ids, Rational::zero(), None),
    )
    .unwrap()
    .unwrap();
    let after = points(&next.document.project, 0);
    assert_eq!(after[0], before[0]);
    assert_eq!(after[2].id, before[2].id);
    assert_eq!(after[2].position, before[2].position);
    assert_eq!(after[2].value, Value::Number(0.9));
    assert_eq!(after[1].value, Value::Number(0.4));
    assert!(before.iter().all(|point| point.id != after[1].id));
    assert!(next.source.contains("@3q 0.9 // Closing."));
    assert!(next.source.contains("@0 0.1 // Opening."));
}

#[test]
fn prepared_insert_orders_elapsed_positions_at_the_selected_repeat_origin() {
    let source = r#"@project "Tempo map"
  tempo: 120
    @2q 60
@bus aux
  effects:
    - amp | gain: factor=1
@clip fade | automation: bus(aux).fx(amp).factor, length: 4q
  @0 0.1
  @1s 0.6
@track controls
  clip: fade [0q - 4q], x2
"#;
    let original = Candidate::parse(source.into()).unwrap();
    let doc = &original.document;
    let clock = doc.project.prepared_clock().unwrap();
    let placement = &doc.project.tracks[0].placements[0];
    let span = clock.placement_span(placement).unwrap();
    let id = doc.project.clips[0].id;
    for (pass, index) in [(1, 1), (2, 2)] {
        let window = clock.pass_window(placement, span, pass).unwrap();
        let transform = prepare_point_transform(
            &doc.project.clips[0],
            &[],
            &[serde_json::from_value(json!({
                "op":"insert", "position":"3/2q", "value":"0.4",
            }))
            .unwrap()],
        )
        .unwrap();
        let mut staged = clip_scoped::prepare(
            doc.project.clone(),
            doc.session.as_ref(),
            clip_scoped::Target::Definition(id),
        )
        .unwrap();
        transform
            .apply(
                &mut staged.project,
                id,
                &mut staged.ids,
                window.origin,
                None,
            )
            .unwrap();
        assert_eq!(points(&staged.project, 0)[index].value, Value::Number(0.4));
    }
}

#[test]
fn replace_stamps_automation_shape_atomically_and_undoes_in_one_step() {
    let (_dir, state) = opened(SOURCE);
    let edit = request(
        &state,
        0,
        "linked",
        json!({
            "action": "replace",
            "points": [
                {"position": "0q", "value": {"Number": 0.0}, "shape": {"curve": "half_sine"}},
                {"position": "2q", "value": {"Number": 1.0}, "shape": {"curve": "exponential", "curvature": -2.5}},
                {"position": "4q", "value": {"Number": 0.0}, "shape": {"curve": "linear"}}
            ]
        }),
    );
    let published = submit(&state, edit).unwrap();
    let authored = published.authored.unwrap();
    let updated_points = points(&authored.project, 0);
    assert_eq!(updated_points.len(), 3);
    assert_eq!(updated_points[0].curve, Some(Curve::HalfSine));
    assert_eq!(updated_points[1].curve, Some(Curve::Exponential));
    assert_eq!(updated_points[1].curvature, Some(-2.5));
    assert_eq!(updated_points[2].value, Value::Number(0.0));

    let mut inner = state.lock_inner();
    assert_eq!(inner.undo.applied_level(), 1);
    let stamped_source = inner.dsl_source.clone();
    inner.undo_step().unwrap();
    assert_eq!(inner.dsl_source, SOURCE);
    inner.redo_step().unwrap();
    assert_eq!(inner.dsl_source, stamped_source);
}

#[test]
fn replace_refuses_empty_oversized_or_invalid_shapes_without_mutating_clip() {
    let (_dir, state) = opened(SOURCE);

    let empty = request(
        &state,
        0,
        "linked",
        json!({"action": "replace", "points": []}),
    );
    assert_eq!(submit(&state, empty).unwrap_err().code, "clip.limit");

    let oversized: Vec<_> = (0..=MAX_REPLACE_POINTS)
        .map(|i| json!({"position": format!("{i}/128q"), "value": {"Number": 0.5}}))
        .collect();
    let too_many = request(
        &state,
        0,
        "linked",
        json!({"action": "replace", "points": oversized}),
    );
    assert_eq!(submit(&state, too_many).unwrap_err().code, "clip.limit");

    let bad_curve = request(
        &state,
        0,
        "linked",
        json!({
            "action": "replace",
            "points": [
                {"position": "0q", "value": {"Number": 0.0}, "shape": {"curve": "linear", "curvature": 2.0}},
                {"position": "4q", "value": {"Number": 1.0}}
            ]
        }),
    );
    assert_eq!(submit(&state, bad_curve).unwrap_err().code, "clip.curve");

    let unordered = request(
        &state,
        0,
        "linked",
        json!({
            "action": "replace",
            "points": [
                {"position": "2q", "value": {"Number": 0.0}},
                {"position": "1q", "value": {"Number": 1.0}}
            ]
        }),
    );
    assert!(submit(&state, unordered).is_err());

    let inner = state.lock_inner();
    assert_eq!(inner.dsl_source, SOURCE);
    assert_eq!(inner.undo.applied_level(), 0);
}
