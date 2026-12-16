use super::*;
use crate::{commands, state::clip_document::Candidate};
use oc_dsl::{
    address::RouteTap,
    authored::{ClipContent, Level},
};
use serde_json::{Value, json};

const SONG: &str = r#"@preset p | source: builtin, plugin: "builtin.open_synth"
  effects:
    - receive | compression: ratio=4:1
@bus room
  effects:
    - trim | gain: factor=1
    - duck | compression: ratio=4:1
@bus back | routes: [clip(song).x.out(main).fx(receive).sidechain1]
@clip song
  - x | preset: p
    C4 q // retain the note
@track row
  clip: song [0 - 1]
  clip: song [1 - 2]
"#;

fn opened(source: &str) -> (tempfile::TempDir, AppState) {
    let dir = tempfile::tempdir().unwrap();
    let state = AppState::new();
    {
        let mut inner = state.lock_inner();
        inner.audio.set_automatic_preload(false);
        commands::install_clip_project(
            &mut inner,
            dir.path().join("Song.ocp"),
            Candidate::parse(source.into()).unwrap(),
            true,
        )
        .unwrap();
    }
    (dir, state)
}

fn score(project: &Project, index: usize) -> &InstrumentClip {
    let ClipContent::Instrument(clip) = &project.clips[index].content else {
        panic!()
    };
    clip
}

fn request(state: &AppState, action: Value) -> OutputEdit {
    let inner = state.lock_inner();
    let project = &inner.authored.as_ref().unwrap().project;
    let part = &score(project, 0).instruments[0];
    serde_json::from_value(json!({
        "base":Base::capture(&inner),
        "placement_id":project.tracks[0].placements[0].id,"clip_id":project.clips[0].id,"instrument_id":part.id,
        "scope":"linked","action":action
    })).unwrap()
}

fn submit(state: &AppState, request: OutputEdit) -> Result<Project, Issue> {
    let snapshot = tauri::async_runtime::block_on(apply(state, request))?;
    let document = snapshot.authored.unwrap();
    assert!(document.playback_gap.is_none());
    Ok(document.project)
}

fn sends(project: &Project) -> &[Route] {
    let AuthoredRoutes::Explicit(r) = &score(project, 0).instruments[0]
        .main_mix
        .as_ref()
        .unwrap()
        .routes
    else {
        panic!()
    };
    r
}

#[test]
fn last_send_disconnects_and_master_reconnects_with_revision_and_history_checks() {
    let (_dir, state) = opened(SONG);
    let remove = || request(&state, json!({"kind":"remove","index":0}));
    let stale = remove();
    let disconnected = submit(&state, remove()).unwrap();
    assert!(sends(&disconnected).is_empty());
    assert_eq!(submit(&state, stale).unwrap_err().code, "clip.stale");
    let restored = submit(
        &state,
        request(&state, json!({"kind":"add","to":{"kind":"master"}})),
    )
    .unwrap();
    assert_eq!(sends(&restored), [route(RouteDestination::Master)]);
    let mut inner = state.lock_inner();
    inner.undo_step().unwrap();
    assert!(sends(&inner.authored.as_ref().unwrap().project).is_empty());
    inner.undo_step().unwrap();
    assert_eq!(inner.dsl_source, SONG);
    inner.redo_step().unwrap();
    assert!(sends(&inner.authored.as_ref().unwrap().project).is_empty());
}

#[test]
fn cycles_duplicates_and_bad_indices_do_not_publish() {
    let (_dir, state) = opened(SONG);
    let back = state.lock_inner().authored.as_ref().unwrap().project.buses[1].id;
    for (action, code) in [
        (
            json!({"kind":"add","to":{"kind":"bus","bus_id":back}}),
            "authored.routing_cycle",
        ),
        (
            json!({"kind":"add","to":{"kind":"master"}}),
            "authored.duplicate_route",
        ),
        (json!({"kind":"remove","index":18}), "clip.target"),
    ] {
        assert_eq!(
            submit(&state, request(&state, action)).unwrap_err().code,
            code
        );
        let inner = state.lock_inner();
        assert_eq!(inner.dsl_source, SONG);
        assert_eq!(inner.undo.applied_level(), 0);
    }
}

#[test]
fn changes_only_the_selected_output_and_preserves_send_fields_and_comments() {
    let source = r#"@preset p | source: clap, plugin: "instrument"
@bus room
@clip song
  - x | preset: p
    C4 q // untouched
  - x.out2 | vol: -3dB
    routes: [room: {pan: 0.2, level: 60%, tap: pre, name: dry}] // send
  - x.out3 | routes: []
@track row
  clip: song [0 - 1]
  clip: song [1 - 2]
"#;
    let (_dir, state) = opened(source);
    let port = score(&state.lock_inner().authored.as_ref().unwrap().project, 0).outputs[0].id;
    let edit = request(
        &state,
        json!({"kind":"retarget","index":0,"to":{"kind":"master"}}),
    );
    assert_eq!(submit(&state, edit).unwrap_err().code, "clip.target");
    let mut edit = request(
        &state,
        json!({"kind":"retarget","index":0,"to":{"kind":"master"}}),
    );
    edit.output_id = Some(port);
    let project = submit(&state, edit).unwrap();
    let changed = &score(&project, 0).outputs;
    assert_eq!(changed[0].mix.gain, Some(Level::Db(-3.)));
    let AuthoredRoutes::Explicit(routes) = &changed[0].mix.routes else {
        panic!()
    };
    assert_eq!(routes[0].destination, RouteDestination::Master);
    assert_eq!(routes[0].name.as_deref(), Some("dry"));
    assert_eq!(routes[0].pan, Some(0.2));
    assert_eq!(routes[0].level, Some(Level::Percent(60.)));
    assert_eq!(routes[0].tap, Some(RouteTap::Pre));
    let mut inner = state.lock_inner();
    assert!(inner.dsl_source.contains("// untouched"));
    assert!(inner.dsl_source.contains("// send"));
    inner.undo_step().unwrap();
    assert_eq!(inner.dsl_source, source);
}

#[test]
fn new_bus_and_parallel_send_publish_as_one_edit_from_no_buses() {
    let text = r#"@preset p | source: builtin, plugin: "builtin.open_synth"
@clip song // definition
  - x | preset: p
    C4 q // note
@track row
  clip: song [0 - 1] // first
  clip: song [1 - 2] // second"#
        .replace('\n', "\r\n");
    let (_dir, state) = opened(&text);
    let name = "Room 北";
    let add = || {
        request(
            &state,
            json!({"kind":"add","to":{"kind":"new_bus","name":name}}),
        )
    };
    let stale = add();
    let changed = submit(&state, add()).unwrap();
    assert_eq!(changed.buses.len(), 1);
    let bus = &changed.buses[0];
    assert_eq!(bus.name, name);
    assert_eq!(bus.mix, OutputMix::default());
    assert!(bus.effects.is_empty() && !bus.muted);
    assert_eq!(changed.clips.len(), 1);
    assert_eq!(
        sends(&changed),
        [
            route(RouteDestination::Master),
            route(RouteDestination::Bus(name.into()))
        ]
    );
    assert_eq!(submit(&state, stale).unwrap_err().code, "clip.stale");
    let mut inner = state.lock_inner();
    let edited = inner.dsl_source.clone();
    assert_eq!(inner.undo.applied_level(), 1);
    assert!(edited.contains("clip: song [1 - 2] // second\r\n@bus \"Room 北\"\r\n"));
    assert!(edited.contains("C4 q // note\r\n"));
    assert!(!edited.replace("\r\n", "").contains('\n'));
    let reopened = Candidate::parse(edited.clone()).unwrap();
    assert!(reopened.document.playback_gap.is_none());
    assert_eq!(sends(&reopened.document.project), sends(&changed));
    inner.undo_step().unwrap();
    assert_eq!(inner.dsl_source, text);
    assert!(inner.authored.as_ref().unwrap().project.buses.is_empty());
    inner.redo_step().unwrap();
    assert_eq!(inner.dsl_source, edited);
    assert_eq!(inner.authored.as_ref().unwrap().project.buses[0].id, bus.id);
}

#[test]
fn new_bus_replaces_only_the_selected_occurrence_port_and_keeps_send_metadata() {
    let source = r#"@preset p | source: clap, plugin: "instrument"
@bus room // original bus
@clip song
  - x | preset: p
    C4 q // note
  - x.out2 | routes: [room: {pan: 0.2, level: 60%, tap: pre, name: dry}] // send
  - x.out3 | routes: []
@track row
  clip: song [0 - 1] // first
  clip: song [1 - 2] // second
"#;
    let (_dir, state) = opened(source);
    let mut edit = request(
        &state,
        json!({"kind":"retarget","index":0,"to":{"kind":"new_bus","name":"Hall"}}),
    );
    edit.scope = Scope::Occurrence;
    edit.output_id =
        Some(score(&state.lock_inner().authored.as_ref().unwrap().project, 0).outputs[0].id);
    let doc = submit(&state, edit).unwrap();
    assert_eq!(doc.clips.len(), 2);
    assert_eq!(doc.buses.len(), 2);
    let old = &score(&doc, 0).outputs;
    let new = &score(&doc, 1).outputs;
    assert_eq!(old[1].mix, new[1].mix);
    let AuthoredRoutes::Explicit(mut expected) = old[0].mix.routes.clone() else {
        panic!()
    };
    assert_eq!(
        expected[0].destination,
        RouteDestination::Bus("room".into())
    );
    expected[0].destination = RouteDestination::Bus("Hall".into());
    assert_eq!(new[0].mix.routes, AuthoredRoutes::Explicit(expected));
    let mut inner = state.lock_inner();
    for comment in ["original bus", "note", "send", "first", "second"] {
        assert_eq!(
            inner.dsl_source.matches(&format!("// {comment}")).count(),
            1
        );
    }
    assert_eq!(inner.undo.applied_level(), 1);
    inner.undo_step().unwrap();
    assert_eq!(inner.dsl_source, source);
}

#[test]
fn new_bus_in_a_private_clip_keeps_detector_dependencies_aligned() {
    let text = SONG
        .replace("x | preset: p", "x | preset: p, routes: [room] // existing")
        .replace("sidechain1]", "sidechain1] // detector");
    let (_dir, state) = opened(&text);
    let mut edit = request(
        &state,
        json!({"kind":"retarget","index":0,"to":{"kind":"new_bus","name":"Hall"}}),
    );
    edit.scope = Scope::Occurrence;
    let doc = submit(&state, edit).unwrap();
    let AuthoredRoutes::Explicit(keys) = &doc.buses[1].mix.routes else {
        panic!()
    };
    assert_eq!(keys.len(), 2);
    assert_eq!(
        sends(&doc)[0].destination,
        RouteDestination::Bus("room".into())
    );
    let mut inner = state.lock_inner();
    assert_eq!(inner.dsl_source.matches("// detector").count(), 1);
    assert_eq!(inner.dsl_source.matches("// existing").count(), 1);
    inner.undo_step().unwrap();
    assert_eq!(inner.dsl_source, text);
}

#[test]
fn new_bus_refusals_leave_no_definition_or_detached_occurrence() {
    let (_dir, state) = opened(SONG);
    for (name, code) in [
        ("", "clip.bus_name"),
        (" ", "clip.bus_name"),
        ("a\nb", "clip.bus_name"),
        ("master", "clip.bus_name"),
        ("room", "clip.duplicate"),
    ] {
        let mut edit = request(
            &state,
            json!({"kind":"add","to":{"kind":"new_bus","name":name}}),
        );
        edit.scope = Scope::Occurrence;
        assert_eq!(submit(&state, edit).unwrap_err().code, code);
    }
    let make = |index| {
        request(
            &state,
            json!({"kind":"retarget","index":index,"to":{"kind":"new_bus","name":"Hall"}}),
        )
    };
    assert_eq!(submit(&state, make(7)).unwrap_err().code, "clip.target");
    let mut missing = make(0);
    missing.output_id = Some(OutputConfigurationId(999));
    assert_eq!(submit(&state, missing).unwrap_err().code, "clip.target");
    assert!(
        serde_json::from_value::<To>(json!({"kind":"new_bus","name":"Hall","bus_id":1})).is_err()
    );
    let inner = state.lock_inner();
    assert_eq!(inner.dsl_source, SONG);
    assert_eq!(inner.undo.applied_level(), 0);
    assert_eq!(inner.authored.as_ref().unwrap().project.clips.len(), 1);
}

const SIBLING_KEY: &str = r#"@preset p | source: builtin, plugin: "builtin.open_synth"
  effects:
    - receive | compression: ratio=4:1
@clip song
  - x | preset: p, routes: [clip(song).y.out(main).fx(receive).sidechain1] // key
    C4 q
  - y | preset: p
    E4 q
@track row
  clip: song [0 - 1]
  clip: song [1 - 2]
"#;

fn isolated_sends(project: &Project) -> &[Route] {
    let mix = score(project, 1).instruments[0].main_mix.as_ref().unwrap();
    let AuthoredRoutes::Explicit(routes) = &mix.routes else {
        panic!("expected explicit sends")
    };
    routes
}

#[test]
fn sibling_key_retarget_replaces_one_logical_send_even_when_the_receiver_is_copied() {
    for scope in [Scope::Occurrence, Scope::Linked] {
        let (_dir, state) = opened(SIBLING_KEY);
        let mut edit = request(
            &state,
            json!({"kind":"retarget","index":0,"to":{"kind":"new_bus","name":"Hall"}}),
        );
        edit.scope = scope;
        let doc = submit(&state, edit).unwrap();
        let hall = [route(RouteDestination::Bus("Hall".into()))];
        assert_eq!(doc.buses.len(), 1);
        match scope {
            Scope::Occurrence => {
                assert_eq!(isolated_sends(&doc), hall);
                // The other placement still keys both receiver instances.
                let original = sends(&doc);
                assert_eq!(original.len(), 2);
                for (r, clip) in original.iter().zip(&doc.clips) {
                    assert!(matches!(&r.destination, RouteDestination::Sidechain {
                        owner: SidechainOwner::Clip { clip: name, instrument, .. }, ..
                    } if name == &clip.name && instrument == "y"));
                }
            }
            Scope::Linked => {
                assert_eq!(doc.clips.len(), 1);
                assert_eq!(sends(&doc), hall);
            }
        }
        let mut inner = state.lock_inner();
        assert_eq!(inner.undo.applied_level(), 1);
        let edited = inner.dsl_source.clone();
        assert_eq!(edited.matches("// key").count(), 1);
        let reopened = Candidate::parse(edited.clone()).unwrap();
        assert!(reopened.document.playback_gap.is_none());
        let project = &reopened.document.project;
        assert_eq!(sends(project), sends(&doc));
        if matches!(scope, Scope::Occurrence) {
            assert_eq!(isolated_sends(project), hall);
        }
        inner.undo_step().unwrap();
        assert_eq!(inner.dsl_source, SIBLING_KEY);
        inner.redo_step().unwrap();
        assert_eq!(inner.dsl_source, edited);
    }
}

#[test]
fn sibling_key_edits_use_the_original_send_ordinal_and_preserve_other_keys() {
    let text = SIBLING_KEY.replace(
        "sidechain1]",
        "sidechain1: {name: first}, master, clip(song).y.out(main).fx(receive).sidechain1: {name: second, scope: all}]",
    );
    let (_dir, state) = opened(&text);
    let mut edit = request(&state, json!({"kind":"remove","index":2}));
    edit.scope = Scope::Occurrence;
    let doc = submit(&state, edit).unwrap();
    let mut expected = sends(&doc).to_vec();
    assert_eq!(expected.len(), 5);
    expected.remove(4);
    expected.remove(2);
    assert_eq!(isolated_sends(&doc), expected);
}

#[test]
fn sibling_key_rejects_an_index_created_only_during_isolation() {
    let (_dir, state) = opened(SIBLING_KEY);
    assert!(bus_options(&state, Scope::Occurrence, Some(0)).is_ok());
    assert_eq!(
        bus_options(&state, Scope::Occurrence, Some(1))
            .unwrap_err()
            .code,
        "clip.target",
    );
    let mut edit = request(
        &state,
        json!({"kind":"retarget","index":1,"to":{"kind":"new_bus","name":"Hall"}}),
    );
    edit.scope = Scope::Occurrence;
    assert_eq!(submit(&state, edit).unwrap_err().code, "clip.target");
    let inner = state.lock_inner();
    assert_eq!(inner.dsl_source, SIBLING_KEY);
    assert_eq!(inner.undo.applied_level(), 0);
    assert!(inner.authored.as_ref().unwrap().project.buses.is_empty());
}

fn bus_options(state: &AppState, scope: Scope, replace: Option<usize>) -> Result<Options, Issue> {
    let target = request(state, json!({"kind":"remove","index":0}));
    output_options(state, target, scope, replace)
}

fn output_options(
    state: &AppState,
    target: OutputEdit,
    scope: Scope,
    replace: Option<usize>,
) -> Result<Options, Issue> {
    tauri::async_runtime::block_on(options(state, options_request(target, scope, replace)))
}

fn options_request(target: OutputEdit, scope: Scope, replace: Option<usize>) -> OptionsRequest {
    OptionsRequest {
        base: target.base,
        scope,
        placement_id: target.placement_id,
        clip_id: target.clip_id,
        instrument_id: target.instrument_id,
        output_id: target.output_id,
        replace,
    }
}

fn verify_native_route_options(output: &str, unprepared_edit_error: &str) {
    use oc_dsl::authored::validation::{BusRouteTarget, RouteRefusal};

    let source = r#"@preset p | source: vst3, plugin: "test.fake.two_bus_unity"
  effects:
    out("Bus 2"):
      - receive | compression: ratio=4:1
@bus room
@bus back | routes: [clip(song).x.out("Bus 2").fx(receive).sidechain1]
@clip song
  - x | preset: p
    C4 q
  - x.OUTPUT | routes: []
@track row
  clip: song [0 - 1]
  clip: song [1 - 2]
"#
    .replace("OUTPUT", output);
    let (_dir, state) = opened(&source);
    let (port, room, back) = {
        let inner = state.lock_inner();
        let document = inner.authored.as_ref().unwrap();
        assert!(document.playback_gap.is_some());
        let project = &document.project;
        (
            score(project, 0).outputs[0].id,
            project.buses[0].id,
            project.buses[1].id,
        )
    };
    let request_for_port = |action| {
        let mut request = request(&state, action);
        request.output_id = Some(port);
        request
    };
    let choices = |scope| {
        let edit = request_for_port(json!({"kind":"remove","index":0}));
        output_options(&state, edit, scope, None).unwrap().choices
    };
    let unverified = choices(Scope::Linked);
    assert_eq!(unverified.len(), 3);
    assert!(
        unverified
            .iter()
            .all(|choice| choice.refusal == Some(RouteRefusal::NeedsOutputFacts))
    );
    assert!(state.lock_inner().route_facts.is_none());
    let to_back = || request_for_port(json!({"kind":"add","to":{"kind":"bus","bus_id":back}}));
    let error = tauri::async_runtime::block_on(apply(&state, to_back())).unwrap_err();
    assert_eq!(error.code, unprepared_edit_error);

    let capture = || {
        let inner = state.lock_inner();
        (
            inner.authored.as_ref().unwrap().project.clone(),
            RouteFactsRead::capture(&inner),
        )
    };
    let (project, unprepared) = capture();

    commands::plugin_host::prepare_clap_playback(&state).unwrap();
    let add_room = || request_for_port(json!({"kind":"add","to":{"kind":"bus","bus_id":room}}));
    let read = || options_request(add_room(), Scope::Linked, None);
    let stale = tauri::async_runtime::block_on(options_with(&state, read(), project, unprepared));
    assert_eq!(stale.unwrap_err().code, "clip.route_facts_stale");
    for scope in [Scope::Linked, Scope::Occurrence] {
        assert_eq!(
            choices(scope),
            [
                BusRouteOption {
                    to: BusRouteTarget::Master,
                    refusal: None,
                },
                BusRouteOption {
                    to: BusRouteTarget::Bus { bus_id: room },
                    refusal: None,
                },
                BusRouteOption {
                    to: BusRouteTarget::Bus { bus_id: back },
                    refusal: Some(RouteRefusal::Feedback),
                },
            ]
        );
    }

    let error = tauri::async_runtime::block_on(apply(&state, to_back())).unwrap_err();
    assert_eq!(error.code, "authored.routing_cycle");
    let (project, prepared) = capture();
    {
        let mut inner = state.lock_inner();
        inner.audio.sample_rate += 1;
    }
    let stale =
        tauri::async_runtime::block_on(options_with(&state, read(), project, prepared.clone()));
    assert_eq!(stale.unwrap_err().code, "clip.route_facts_stale");
    let stale = tauri::async_runtime::block_on(apply_with(&state, add_room(), prepared));
    assert_eq!(stale.unwrap_err().code, "clip.route_facts_stale");
    {
        let inner = state.lock_inner();
        assert_eq!(inner.dsl_source, source);
        assert_eq!(inner.undo.applied_level(), 0);
    }
    assert_eq!(choices(Scope::Linked), unverified);
}

#[test]
fn named_route_options_use_only_current_prepared_output_facts() {
    verify_native_route_options(r#""Bus 2""#, "authored.routing_cycle");
}

#[test]
fn numeric_route_options_need_facts_for_a_named_sidechain_receiver() {
    verify_native_route_options("out2", "authored.output_facts");
}

#[test]
fn route_options_classify_control_feedback_and_agree_with_submitted_routes() {
    use oc_dsl::authored::validation::{BusRouteTarget, RouteRefusal};

    let source = SONG.replace(
        "clip(song).x.out(main).fx(receive)",
        "clip(relay).r.out(main).fx(receive)",
    ) + "@clip relay
  - r | preset: p
    C4 q
" + "@control_source signal | from: clip(relay).r.out(main)
" + "@control_link drives | from: signal
  -> target: clip(song).x.mix.vol, formula: linear
";
    let (_dir, state) = opened(&source);
    let choices = bus_options(&state, Scope::Linked, None).unwrap();
    let (room, back) = {
        let inner = state.lock_inner();
        assert_eq!(choices.base, Base::capture(&inner));
        assert_eq!(inner.dsl_source, source);
        let buses = &inner.authored.as_ref().unwrap().project.buses;
        (buses[0].id, buses[1].id)
    };
    assert_eq!(
        choices.choices,
        [
            BusRouteOption {
                to: BusRouteTarget::Master,
                refusal: Some(RouteRefusal::Duplicate)
            },
            BusRouteOption {
                to: BusRouteTarget::Bus { bus_id: room },
                refusal: None
            },
            BusRouteOption {
                to: BusRouteTarget::Bus { bus_id: back },
                refusal: Some(RouteRefusal::Feedback)
            },
        ]
    );
    let refused = request(
        &state,
        json!({"kind":"add","to":{"kind":"bus","bus_id":back}}),
    );
    let error = tauri::async_runtime::block_on(apply(&state, refused)).unwrap_err();
    assert_eq!(error.code, "authored.routing_cycle");
    assert_eq!(state.lock_inner().dsl_source, source);
    let allowed = request(
        &state,
        json!({"kind":"retarget","index":0,"to":{"kind":"bus","bus_id":room}}),
    );
    let next = tauri::async_runtime::block_on(apply(&state, allowed)).unwrap();
    assert_eq!(
        sends(&next.authored.unwrap().project),
        [route(RouteDestination::Bus("room".into()))]
    );
}

#[test]
fn route_options_keep_the_retargeted_destination_and_reject_a_stale_base() {
    use oc_dsl::authored::validation::{BusRouteTarget, RouteRefusal};

    let (_dir, state) = opened(SONG);
    let before = request(&state, json!({"kind":"remove","index":0}));
    let retarget = bus_options(&state, Scope::Occurrence, Some(0)).unwrap();
    assert_eq!(
        retarget.choices[0],
        BusRouteOption {
            to: BusRouteTarget::Master,
            refusal: None
        }
    );
    assert_eq!(
        retarget.choices.last().unwrap().refusal,
        Some(RouteRefusal::Feedback)
    );
    assert_eq!(state.lock_inner().dsl_source, SONG);
    let remove = request(&state, json!({"kind":"remove","index":0}));
    submit(&state, remove).unwrap();
    let stale = OptionsRequest {
        base: before.base,
        scope: before.scope,
        placement_id: before.placement_id,
        clip_id: before.clip_id,
        instrument_id: before.instrument_id,
        output_id: before.output_id,
        replace: None,
    };
    assert_eq!(
        tauri::async_runtime::block_on(options(&state, stale))
            .unwrap_err()
            .code,
        "clip.stale"
    );
}
