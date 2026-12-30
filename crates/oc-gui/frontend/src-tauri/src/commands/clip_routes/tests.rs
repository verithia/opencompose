use super::*;
use crate::{commands, state::clip_document::Candidate};
use oc_device_schema::clip_controls::Accepts;
use oc_dsl::{
    address::RouteTap,
    authored::{ClipContent, Level, validation::BusRouteOption},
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
    @0 C4 q // retain the note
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
    let definition = project.placed_clip_slot(0, 0, None).unwrap();
    let ClipContent::Instrument(clip) = &definition.get(project).unwrap().content else {
        panic!("expected instrument clip");
    };
    let part = &clip.instruments[0];
    serde_json::from_value(json!({
        "base":Base::capture(&inner),
        "placement_id":project.tracks[0].placements[0].id,"clip_id":definition.id(),"instrument_id":part.id,
        "scope":"linked","action":action
    })).unwrap()
}

fn submit(state: &AppState, request: OutputEdit) -> Result<Project, Issue> {
    tauri::async_runtime::block_on(apply(state, request))?;
    let snapshot = crate::commands::snapshot(&state.lock_inner());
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
fn definition_route_options_and_edits_work_without_a_timeline_occurrence() {
    let source = SONG.split("@track").next().unwrap();
    let (_dir, state) = opened(source);
    let edit: OutputEdit = {
        let inner = state.lock_inner();
        let project = &inner.authored.as_ref().unwrap().project;
        serde_json::from_value(json!({
            "base":Base::capture(&inner), "clip_id":project.clips[0].id, "scope":"definition",
            "instrument_id":score(project, 0).instruments[0].id,
            "action":{"kind":"add", "to":{"kind":"bus", "bus_id":project.buses[0].id}}
        }))
        .unwrap()
    };
    let choices = tauri::async_runtime::block_on(options(
        &state,
        options_request(
            OutputEdit {
                action: Action::Gain { db: 0.0 },
                ..edit
            },
            Scope::Definition,
            None,
        ),
    ))
    .unwrap()
    .routes;
    assert!(
        choices
            .choices
            .iter()
            .any(|choice| choice.refusal.is_none())
    );
    let project = submit(&state, edit).unwrap();
    assert!(project.tracks.is_empty());
    assert_eq!(project.clips.len(), 1);
    assert_eq!(
        sends(&project)[1].destination,
        RouteDestination::Bus("room".into())
    );
    let mut inner = state.lock_inner();
    assert!(inner.dsl_source.contains("C4 q // retain the note"));
    assert_eq!(inner.undo.applied_level(), 1);
    inner.undo_step().unwrap();
    assert_eq!(inner.dsl_source, source);
}

#[test]
fn an_implicit_instrument_main_send_materializes_with_its_own_level() {
    let (_dir, state) = opened(SONG);
    let project = submit(
        &state,
        request(&state, json!({"kind":"level","index":0,"db":-3.0})),
    )
    .unwrap();
    let part = &score(&project, 0).instruments[0];
    assert!(part.main_mix.as_ref().unwrap().gain.is_none());
    assert_eq!(sends(&project)[0].destination, RouteDestination::Master);
    assert_eq!(sends(&project)[0].level, Some(Level::Db(-3.0)));
}

#[test]
fn authored_detector_targets_the_verified_insert_and_preserves_the_main_send() {
    let (_dir, state) = opened(SONG);
    let (bus, effect, unsupported) = {
        let inner = state.lock_inner();
        let room = &inner.authored.as_ref().unwrap().project.buses[0];
        (room.id, room.effects[1].id, room.effects[0].id)
    };
    let connect = |effect, input| {
        request(
            &state,
            json!({ "kind":"add", "to": {
                "kind":"detector", "receiver": { "kind":"bus","bus_id":bus,"effect_id":effect }, "input":input,
            }}),
        )
    };
    assert_eq!(
        submit(&state, connect(unsupported, 1)).unwrap_err().code,
        "clip.detector_input"
    );
    assert_eq!(
        submit(&state, connect(effect, 2)).unwrap_err().code,
        "clip.detector_input"
    );
    let linked = submit(&state, connect(effect, 1)).unwrap();
    assert_eq!(sends(&linked)[0].destination, RouteDestination::Master);
    assert_eq!(
        sends(&linked)[1].destination.canonical_text(),
        "bus(room).fx(duck).sidechain1"
    );
    let mut inner = state.lock_inner();
    assert_eq!(inner.undo.applied_level(), 1);
    inner.undo_step().unwrap();
    assert_eq!(inner.dsl_source, SONG);
}

#[test]
fn authored_master_detector_keeps_the_main_send_and_reopens() {
    let source = format!("{SONG}@master\n  effects:\n    - duck | compression: ratio=4:1\n");
    let (_dir, state) = opened(&source);
    let effect_id = state
        .lock_inner()
        .authored
        .as_ref()
        .unwrap()
        .project
        .master
        .as_ref()
        .unwrap()
        .effects[0]
        .id;
    let add = |input| {
        request(
            &state,
            json!({"kind":"add","to":{
                "kind":"detector","receiver":{"kind":"master","effect_id":effect_id},"input":input,
            }}),
        )
    };
    assert_eq!(
        submit(&state, add(2)).unwrap_err().code,
        "clip.detector_input"
    );
    let changed = submit(&state, add(1)).unwrap();
    assert_eq!(sends(&changed)[0].destination, RouteDestination::Master);
    assert_eq!(
        sends(&changed)[1].destination.canonical_text(),
        "master.fx(duck).sidechain1"
    );
    let mut inner = state.lock_inner();
    let reopened = Candidate::parse(inner.dsl_source.to_string()).unwrap();
    assert_eq!(sends(&reopened.document.project), sends(&changed));
    let key = reopened.prepared_score().master.as_ref().unwrap().effects[0]
        .sidechain_source
        .clone()
        .unwrap();
    // A performance feeds its insert and fader before sending to the key bus.
    assert_eq!(reopened.prepared_score().tracks.len(), 2);
    for track in &reopened.prepared_score().tracks {
        let mut seen = std::collections::HashSet::new();
        let mut pending: Vec<_> = track.mix.sends.iter().map(|s| s.target.as_str()).collect();
        pending.push(track.mix.output.as_deref().unwrap_or("master"));
        while let Some(bus) = pending.pop() {
            if seen.insert(bus)
                && bus != key
                && let Some(stage) = reopened
                    .prepared_score()
                    .buses
                    .iter()
                    .find(|b| b.name == bus && !b.mute)
            {
                pending.extend(stage.route_target_names());
            }
        }
        assert!(seen.contains(key.as_str()) && seen.contains("master"));
    }
    assert_eq!(inner.undo.applied_level(), 1);
    inner.undo_step().unwrap();
    assert_eq!(inner.dsl_source, source);
}

#[test]
fn authored_detector_targets_the_selected_numbered_or_named_output() {
    for (port, selection, address, prepared) in [
        ("2", "out2", "out2", false),
        ("\"Snare\"", "Snare", "Snare", true),
        ("\"Snare\"", "out2", "out2", true),
    ] {
        let source = format!(
            "{SONG}@preset aux | source: clap, plugin: \"instrument\"\n  effects:\n    out({port}):\n      - duck | compression: ratio=4:1\n@clip returns\n  - aux | preset: aux\n    @0 A4 q\n  - aux.{selection}\n@track return_row\n  clip: returns [0 - 1]\n"
        );
        let (_dir, state) = opened(&source);
        let (clip, instrument, output, preset, effect, other_effect) = {
            let inner = state.lock_inner();
            let project = &inner.authored.as_ref().unwrap().project;
            let preset = &project.presets[1];
            let receiver = score(project, 1);
            (
                project.clips[1].id,
                receiver.instruments[0].id,
                receiver.outputs[0].id,
                preset.id,
                preset.effects[0].chain[0].id,
                project.presets[0].effects[0].chain[0].id,
            )
        };
        if prepared {
            let mut caps = Capabilities::default();
            caps.native_outputs.insert(
                preset,
                vec![
                    oc_dsl::authored::routing::NativeOutputPort::declared(1, None),
                    oc_dsl::authored::routing::NativeOutputPort::declared(2, Some("Snare".into())),
                ],
            );
            let mut inner = state.lock_inner();
            let rate = inner.audio.sample_rate;
            crate::state::clip_document::RouteFactsStamp::capture(&inner).publish(
                &mut inner,
                rate,
                &std::sync::Arc::new(caps),
            );
        }
        let connect = |effect| {
            request(
                &state,
                json!({"kind":"add","to":{
                    "kind":"detector", "receiver":{
                        "kind":"clip", "clip_id":clip, "instrument_id":instrument,
                        "output_id":output, "preset_id":preset, "effect_id":effect,
                    }, "input":1,
                }}),
            )
        };
        let options = output_options(&state, connect(effect), Scope::Linked, None).unwrap();
        assert!(
            options
                .routes
                .detectors
                .iter()
                .any(|choice| choice.refusal.is_none()
                    && choice.receiver
                        == DetectorRouteReceiver::Clip {
                            clip_id: clip,
                            instrument_id: instrument,
                            output_id: Some(output),
                            preset_id: preset,
                            effect_id: effect,
                        })
        );
        assert_eq!(
            tauri::async_runtime::block_on(apply(&state, connect(other_effect)))
                .err()
                .unwrap()
                .code,
            "clip.target"
        );
        tauri::async_runtime::block_on(apply(&state, connect(effect))).unwrap();
        let changed = state
            .lock_inner()
            .authored
            .as_ref()
            .unwrap()
            .project
            .clone();
        assert_eq!(sends(&changed)[0].destination, RouteDestination::Master);
        assert_eq!(
            sends(&changed)[1].destination.canonical_text(),
            format!("clip(returns).aux.out({address}).fx(duck).sidechain1")
        );
        let mut inner = state.lock_inner();
        let reopened = Candidate::parse(inner.dsl_source.to_string()).unwrap();
        assert_eq!(sends(&reopened.document.project), sends(&changed));
        assert_eq!(inner.undo.applied_level(), 1);
        inner.undo_step().unwrap();
        assert_eq!(inner.dsl_source, source);
    }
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
fn changing_output_gain_does_not_create_an_explicit_send_and_undoes_independently() {
    let (_dir, state) = opened(SONG);
    let gain = |db| request(&state, json!({"kind":"gain","db":db}));
    let level = |db| request(&state, json!({"kind":"level","index":0,"db":db}));
    let no_change = submit(&state, level(0.0)).unwrap();
    assert!(score(&no_change, 0).instruments[0].main_mix.is_none());
    assert_eq!(state.lock_inner().undo.applied_level(), 0);

    let doc = submit(&state, gain(-2.375)).unwrap();
    let mix = score(&doc, 0).instruments[0].main_mix.as_ref().unwrap();
    assert_eq!(mix.gain, Some(Level::Db(-2.375)));
    assert_eq!(mix.routes, AuthoredRoutes::Omitted);
    let doc = submit(&state, level(-6.5)).unwrap();
    let mix = score(&doc, 0).instruments[0].main_mix.as_ref().unwrap();
    assert_eq!(mix.gain, Some(Level::Db(-2.375)));
    let mut master = route(RouteDestination::Master);
    master.level = Some(Level::Db(-6.5));
    assert_eq!(sends(&doc), [master]);

    let mut inner = state.lock_inner();
    assert_eq!(inner.undo.applied_level(), 2);
    inner.undo_step().unwrap();
    let project = &inner.authored.as_ref().unwrap().project;
    assert_eq!(
        score(project, 0).instruments[0]
            .main_mix
            .as_ref()
            .unwrap()
            .routes,
        AuthoredRoutes::Omitted
    );
    inner.undo_step().unwrap();
    assert_eq!(inner.dsl_source, SONG);
}

#[test]
fn linked_instrument_mix_and_secondary_output_level_refresh_only_their_clip() {
    let local = r#"@preset p | source: clap, plugin: "instrument"
@bus room
@clip song
  - x | preset: p, vol: -3dB, routes: [master] // main
    @0 C4 q // retain its spelling
  - x.out2 | routes: [room: {level: 60%, pan: -0, tap: pre, name: dry}] // send
@track row
  clip: song [0 - 1]
"#;
    let unrelated = format!(
        "@clip unrelated\n  - untouched | preset: p\n{}",
        (0..256)
            .map(|onset| format!("    @{onset} A4 q // unrelated\n"))
            .collect::<String>()
    );
    let source = format!("{local}{unrelated}").replace('\n', "\r\n");
    let (_dir, state) = opened(&source);
    let mut snapshots = vec![source.clone()];
    for change_port in [false, true] {
        let action = if change_port {
            json!({"kind":"level","index":0,"db":-5.5})
        } else {
            json!({"kind":"gain","db":-2.375})
        };
        let mut edit = request(&state, action);
        if change_port {
            edit.output_id = Some(
                score(&state.lock_inner().authored.as_ref().unwrap().project, 0).outputs[0].id,
            );
        }
        let work = oc_dsl::probe::scope();
        let project = submit(&state, edit).unwrap();
        assert_eq!(work.counts().identity_walks, 0);
        assert_eq!(work.counts().renders, 0);
        assert!(work.parsed_bytes() < unrelated.len(), "{:?}", work.counts());
        drop(work);

        let content = score(&project, 0);
        assert_eq!(
            content.instruments[0].main_mix.as_ref().unwrap().gain,
            Some(Level::Db(-2.375))
        );
        let AuthoredRoutes::Explicit(routes) = &content.outputs[0].mix.routes else {
            panic!("expected the authored send");
        };
        let send = &routes[0];
        assert_eq!(send.destination, RouteDestination::Bus("room".into()));
        assert_eq!(
            send.level,
            Some(if change_port {
                Level::Db(-5.5)
            } else {
                Level::Percent(60.0)
            })
        );
        assert_eq!(send.pan.map(f64::to_bits), Some((-0.0f64).to_bits()));
        assert_eq!(send.tap, Some(RouteTap::Pre));
        assert_eq!(send.name.as_deref(), Some("dry"));

        let inner = state.lock_inner();
        let edited = inner.dsl_source.to_string();
        assert!(edited.contains("C4 q // retain its spelling\r\n"));
        assert!(edited.contains("// main\r\n"));
        assert!(edited.contains("// send\r\n"));
        assert!(edited.ends_with(&unrelated.replace('\n', "\r\n")));
        assert!(!edited.replace("\r\n", "").contains('\n'));
        let cold = Candidate::parse(edited.clone()).unwrap();
        assert_eq!(&inner.project, cold.prepared_score());
        snapshots.push(edited);
    }

    let mut inner = state.lock_inner();
    for (undo, expected) in [
        (true, &snapshots[1]),
        (true, &snapshots[0]),
        (false, &snapshots[1]),
        (false, &snapshots[2]),
    ] {
        if undo {
            inner.undo_step().unwrap();
        } else {
            inner.redo_step().unwrap();
        }
        assert_eq!(inner.dsl_source.as_str(), expected.as_str());
    }
}

#[test]
fn single_use_instrument_gain_refreshes_only_its_placement() {
    let local = r#"@preset p | source: builtin, plugin: "builtin.open_synth"
@clip song
  - x | preset: p, vol: -3dB // keep the instrument
    @0 C4 q // keep the note

@track row
  clip: song [0 - 1]
"#;
    let unrelated = format!(
        "@clip unrelated\n  - untouched | preset: p\n{}",
        (0..256)
            .map(|onset| format!("    @{onset} A4 q // unrelated\n"))
            .collect::<String>()
    );
    let source = format!("{local}{unrelated}").replace('\n', "\r\n");
    let (_dir, state) = opened(&source);
    let expected = source.replace("vol: -3dB", "vol: -2.375dB");
    let edit = request(&state, json!({"kind":"gain","db":-2.375}));
    let work = oc_dsl::probe::scope();
    let project = submit(&state, edit).unwrap();
    assert_eq!(work.counts().identity_walks, 0);
    assert_eq!(work.counts().renders, 0);
    assert!(work.parsed_bytes() < unrelated.len(), "{:?}", work.counts());
    drop(work);

    let mut inner = state.lock_inner();
    assert_eq!(inner.dsl_source.as_str(), expected.as_str());
    let cold = Candidate::parse(expected.clone()).unwrap();
    assert_eq!(&inner.project, cold.prepared_score());
    let definition = project.placed_clip_slot(0, 0, None).unwrap();
    let ClipContent::Instrument(clip) = &definition.get(&project).unwrap().content else {
        panic!("expected instrument clip");
    };
    assert_eq!(
        clip.instruments[0].main_mix.as_ref().unwrap().gain,
        Some(Level::Db(-2.375))
    );
    inner.undo_step().unwrap();
    assert_eq!(inner.dsl_source, source);
    inner.redo_step().unwrap();
    assert_eq!(inner.dsl_source.as_str(), expected.as_str());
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
    @0 C4 q // untouched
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
    @0 C4 q // note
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
    let reopened = Candidate::parse(edited.to_string()).unwrap();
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
    @0 C4 q // note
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
    @0 C4 q
  - y | preset: p
    @0 E4 q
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
            Scope::Definition => unreachable!(),
        }
        let mut inner = state.lock_inner();
        assert_eq!(inner.undo.applied_level(), 1);
        let edited = inner.dsl_source.clone();
        assert_eq!(edited.matches("// key").count(), 1);
        let reopened = Candidate::parse(edited.to_string()).unwrap();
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

#[test]
fn occurrence_send_level_preserves_both_definition_wide_receivers_and_other_placements() {
    let source = SIBLING_KEY.replace(
        "sidechain1]",
        "sidechain1: {level: 60%, tap: pre, pan: 0.2, name: key}]",
    );
    let (_dir, state) = opened(&source);
    let edit = |index, db| {
        let mut edit = request(&state, json!({"kind":"level","index":index,"db":db}));
        edit.scope = Scope::Occurrence;
        edit
    };
    assert_eq!(
        submit(&state, edit(1, -4.0)).unwrap_err().code,
        "clip.target"
    );
    assert!(submit(&state, edit(0, 50.0)).is_err());
    assert_eq!(state.lock_inner().undo.applied_level(), 0);
    let doc = submit(&state, edit(0, -4.0)).unwrap();
    let mut expected = sends(&doc).to_vec();
    assert_eq!(expected.len(), 2);
    assert!(
        expected
            .iter()
            .all(|send| send.level == Some(Level::Percent(60.0)))
    );
    for send in &mut expected {
        send.level = Some(Level::Db(-4.0));
    }
    assert_eq!(isolated_sends(&doc), expected);
    let mut inner = state.lock_inner();
    assert_eq!(inner.undo.applied_level(), 1);
    let reopened = Candidate::parse(inner.dsl_source.to_string()).unwrap();
    assert_eq!(isolated_sends(&reopened.document.project), expected);
    inner.undo_step().unwrap();
    assert_eq!(inner.dsl_source, source);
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
    @0 C4 q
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
        output_options(&state, edit, scope, None)
            .unwrap()
            .routes
            .choices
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
        let document = inner.authored.as_ref().unwrap();
        (
            document.project.clone(),
            document.session.clone(),
            RouteFactsRead::capture(&inner),
        )
    };
    let (project, session, unprepared) = capture();

    commands::plugin_host::prepare_clap_playback(&state).unwrap();
    let add_room = || request_for_port(json!({"kind":"add","to":{"kind":"bus","bus_id":room}}));
    let read = || options_request(add_room(), Scope::Linked, None);
    let stale =
        tauri::async_runtime::block_on(options_with(&state, read(), project, session, unprepared));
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
    let (project, session, prepared) = capture();
    {
        let mut inner = state.lock_inner();
        inner.audio.sample_rate += 1;
    }
    let stale = tauri::async_runtime::block_on(options_with(
        &state,
        read(),
        project,
        session,
        prepared.clone(),
    ));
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
fn prepared_native_validation_covers_only_existing_mix_dependencies() {
    use crate::state::clip_document::RouteFactsStamp;
    use std::sync::Arc;

    let source = r#"@preset p | source: vst3, plugin: "test.fake.two_bus_unity"
@bus room
@clip song
  - x | preset: p, vol: -3dB
    @0 C4 q
  - x."Bus 2" | routes: [room]
@track row
  clip: song [0 - 1]
"#;
    let mut validations = Vec::new();
    for (send, inject, new_main) in [
        (false, false, false),
        (false, true, false),
        (true, false, false),
        (true, true, false),
        (false, false, true),
    ] {
        let text = if new_main {
            // Keep native facts, but give the unconfigured instrument no
            // auxiliary output. Its main output is implicit and editable.
            source.replace(", vol: -3dB", "").replace(
                r#"  - x."Bus 2""#,
                "  - aux | preset: p\n    @0 E4 q\n  - aux.\"Bus 2\"",
            )
        } else {
            source.into()
        };
        let (_dir, state) = opened(&text);
        commands::plugin_host::prepare_clap_playback(&state).unwrap();
        let output = {
            let mut inner = state.lock_inner();
            let facts = RouteFactsRead::capture(&inner);
            assert!(!facts.capabilities().native_outputs.is_empty());
            if inject {
                let rate = inner.audio.sample_rate;
                let caps = Arc::new(facts.capabilities().clone());
                RouteFactsStamp::capture(&inner).publish(&mut inner, rate, &caps);
            }
            score(&inner.authored.as_ref().unwrap().project, 0).outputs[0].id
        };
        let mut edit = request(
            &state,
            if send {
                json!({"kind":"level","index":0,"db":-5.5})
            } else {
                json!({"kind":"gain","db":-5.5})
            },
        );
        if send {
            edit.output_id = Some(output);
        }
        let work = oc_dsl::probe::scope();
        tauri::async_runtime::block_on(apply(&state, edit)).unwrap_or_else(|issue| {
            panic!("send={send}, injected={inject}, new_main={new_main}: {issue:?}")
        });
        validations.push(work.counts().validations);
        let inner = state.lock_inner();
        let clip = score(&inner.authored.as_ref().unwrap().project, 0);
        if send {
            assert_eq!(
                clip.outputs[0].mix.routes.effective()[0].level,
                Some(Level::Db(-5.5))
            );
        } else {
            assert_eq!(
                clip.instruments[0].main_mix.as_ref().unwrap().gain,
                Some(Level::Db(-5.5))
            );
        }
    }
    if oc_dsl::probe::ENABLED {
        assert_eq!(validations[1], validations[0] + 1, "{validations:?}");
        assert_eq!(validations[3], validations[2] + 1, "{validations:?}");
        assert!(validations[4] > 0, "{validations:?}");
    }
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
    ) + r#"@clip relay
  - r | preset: p
    @0 C4 q
"# + "@control_source signal | from: clip(relay).r.out(main)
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
        choices.routes.choices,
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
    tauri::async_runtime::block_on(apply(&state, allowed)).unwrap();
    let next = state
        .lock_inner()
        .authored
        .as_ref()
        .unwrap()
        .project
        .clone();
    assert_eq!(sends(&next), [route(RouteDestination::Bus("room".into()))]);
}

#[test]
fn route_options_keep_the_retargeted_destination_and_reject_a_stale_base() {
    use oc_dsl::authored::validation::{BusRouteTarget, RouteRefusal};

    let (_dir, state) = opened(SONG);
    let before = request(&state, json!({"kind":"remove","index":0}));
    let retarget = bus_options(&state, Scope::Occurrence, Some(0)).unwrap();
    assert_eq!(
        retarget.routes.choices[0],
        BusRouteOption {
            to: BusRouteTarget::Master,
            refusal: None
        }
    );
    assert_eq!(
        retarget.routes.choices.last().unwrap().refusal,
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

#[test]
fn output_gain_and_send_levels_follow_the_schema_ranges() {
    use oc_device_schema::clip_controls::{OUTPUT_GAIN_DB, SEND_LEVEL_DB};
    let (_dir, state) = opened(SONG);
    let gain = |db| request(&state, json!({"kind":"gain","db":db}));
    let level = |db| request(&state, json!({"kind":"level","index":0,"db":db}));
    let Accepts::Within { min, max } = OUTPUT_GAIN_DB.accepts else {
        panic!("output gain is bounded")
    };
    for db in [max + 0.5, min - 0.5] {
        assert_eq!(
            submit(&state, gain(db)).unwrap_err().code,
            "clip.level_range"
        );
    }
    let Accepts::Within { max: send_max, .. } = SEND_LEVEL_DB.accepts else {
        panic!("send level is bounded")
    };
    assert_eq!(
        submit(&state, level(send_max + 0.5)).unwrap_err().code,
        "clip.level_range"
    );
    assert_eq!(state.lock_inner().undo.applied_level(), 0);
    assert_eq!(state.lock_inner().dsl_source, SONG);
    let doc = submit(&state, gain(max)).unwrap();
    let mix = score(&doc, 0).instruments[0].main_mix.as_ref().unwrap();
    assert_eq!(mix.gain, Some(Level::Db(max)));
    let doc = submit(&state, level(min)).unwrap();
    assert_eq!(sends(&doc)[0].level, Some(Level::Db(min)));
}

#[test]
fn sample_clip_routes_retarget_add_new_bus_disconnect_and_preserve_metadata() {
    use oc_dsl::authored::validation::BusRouteTarget;

    let source = "@bus \"Master\"\n@bus room\n@clip take | sample: \"vox.wav\", volume: -3dB, pan: 0.25\n  gain: -6dB\n\n@track vox\n  clip: take [0 - 1] // keep comment\n";
    let (_dir, state) = opened(source);
    let sample_edit = |state: &AppState, action: Value| -> OutputEdit {
        let inner = state.lock_inner();
        let project = &inner.authored.as_ref().unwrap().project;
        let definition = project.placed_clip_slot(0, 0, None).unwrap();
        serde_json::from_value(json!({
            "base": Base::capture(&inner),
            "placement_id": project.tracks[0].placements[0].id,
            "clip_id": definition.id(),
            "scope": "occurrence",
            "action": action,
        }))
        .unwrap()
    };
    let sample_mix = |project: &Project| -> OutputMix {
        let ClipContent::Sample(sample) = &project
            .placed_clip_slot(0, 0, None)
            .unwrap()
            .get(project)
            .unwrap()
            .content
        else {
            panic!("expected inline sample");
        };
        sample.mix.clone()
    };

    // Options expose Master, bus "Master", and room.
    let opts = {
        let edit = sample_edit(&state, json!({"kind":"gain","db":0.0}));
        tauri::async_runtime::block_on(options(
            &state,
            OptionsRequest {
                base: edit.base,
                scope: Scope::Occurrence,
                placement_id: edit.placement_id,
                clip_id: edit.clip_id,
                instrument_id: None,
                output_id: None,
                replace: Some(0),
            },
        ))
        .unwrap()
        .routes
    };
    assert_eq!(opts.choices.len(), 3);
    assert_eq!(opts.choices[0].to, BusRouteTarget::Master);
    assert_eq!(opts.choices[0].refusal, None);

    // Replace implicit Master with room -> only room route authored; volume:, pan:, gain:, comment preserved.
    let room_id = state.lock_inner().authored.as_ref().unwrap().project.buses[1].id;
    let project = submit(
        &state,
        sample_edit(
            &state,
            json!({"kind":"retarget","index":0,"to":{"kind":"bus","bus_id":room_id}}),
        ),
    )
    .unwrap();
    assert_eq!(
        sample_mix(&project).routes,
        AuthoredRoutes::Explicit(vec![route(RouteDestination::Bus("room".into()))])
    );
    assert_eq!(sample_mix(&project).gain, Some(Level::Db(-3.0)));
    assert_eq!(sample_mix(&project).pan, Some(0.25));
    assert!(state.lock_inner().dsl_source.contains("volume: -3dB"));
    assert!(state.lock_inner().dsl_source.contains("// keep comment"));

    // Add parallel send to Master -> original room route remains.
    let project = submit(
        &state,
        sample_edit(&state, json!({"kind":"add","to":{"kind":"master"}})),
    )
    .unwrap();
    assert_eq!(
        sample_mix(&project).routes,
        AuthoredRoutes::Explicit(vec![
            route(RouteDestination::Bus("room".into())),
            route(RouteDestination::Master),
        ])
    );

    // Edit send level on index 0 -> only route level changes; then retarget index 0 to bus "Master" -> level preserved!
    let project = submit(
        &state,
        sample_edit(&state, json!({"kind":"level","index":0,"db":-9.0})),
    )
    .unwrap();
    let master_bus_id = project.buses[0].id;
    let project = submit(
        &state,
        sample_edit(
            &state,
            json!({"kind":"retarget","index":0,"to":{"kind":"bus","bus_id":master_bus_id}}),
        ),
    )
    .unwrap();
    let AuthoredRoutes::Explicit(routes) = sample_mix(&project).routes else {
        panic!("expected explicit routes");
    };
    assert_eq!(
        routes[0].destination,
        RouteDestination::Bus("Master".into())
    );
    assert_eq!(routes[0].level, Some(Level::Db(-9.0)));

    // Remove both sends -> explicit routes: [] (disconnected).
    submit(
        &state,
        sample_edit(&state, json!({"kind":"remove","index":1})),
    )
    .unwrap();
    let project = submit(
        &state,
        sample_edit(&state, json!({"kind":"remove","index":0})),
    )
    .unwrap();
    assert_eq!(
        sample_mix(&project).routes,
        AuthoredRoutes::Explicit(vec![])
    );
    assert!(state.lock_inner().dsl_source.contains("routes: []"));

    // Create new bus and reconnect in one edit; invalid bus name leaves history untouched.
    let level_before = state.lock_inner().undo.applied_level();
    let bad = submit(
        &state,
        sample_edit(
            &state,
            json!({"kind":"add","to":{"kind":"new_bus","name":"master"}}),
        ),
    )
    .unwrap_err();
    assert_eq!(bad.code, "clip.bus_name");
    assert_eq!(state.lock_inner().undo.applied_level(), level_before);

    let project = submit(
        &state,
        sample_edit(
            &state,
            json!({"kind":"add","to":{"kind":"new_bus","name":"plate"}}),
        ),
    )
    .unwrap();
    assert_eq!(state.lock_inner().undo.applied_level(), level_before + 1);
    assert!(project.buses.iter().any(|b| b.name == "plate"));
    assert_eq!(
        sample_mix(&project).routes,
        AuthoredRoutes::Explicit(vec![route(RouteDestination::Bus("plate".into()))])
    );

    // Effect actions are refused on sample targets.
    let fx_err = submit(
        &state,
        sample_edit(
            &state,
            json!({"kind":"append_effect","preset_id":1,"device":"gain"}),
        ),
    )
    .unwrap_err();
    assert_eq!(fx_err.code, "clip.target");

    // Reopening saved DSL yields an identical project.
    let reopened = oc_dsl::authored::parse(&state.lock_inner().dsl_source).unwrap();
    assert_eq!(sample_mix(&reopened), sample_mix(&project));
}

#[test]
fn sample_clip_gain_output_level_and_send_level_are_independent() {
    let source = concat!(
        "@bus room\n",
        "@clip loop | sample: \"loop.wav\", volume: -3dB, pan: -0.2, routes: [room: 50%]\n",
        "  gain: -6dB\n",
        "  bypass_processing: true\n",
        "@track drums\n",
        "  clip: loop [0 - 1]\n",
    );
    let (_dir, state) = opened(source);
    let edit_mix = |action: Value| -> OutputEdit {
        let inner = state.lock_inner();
        let project = &inner.authored.as_ref().unwrap().project;
        serde_json::from_value(json!({
            "base": Base::capture(&inner),
            "placement_id": project.tracks[0].placements[0].id,
            "clip_id": project.clips[0].id,
            "scope": "linked",
            "action": action,
        }))
        .unwrap()
    };

    // 1. Output level edit changes only `volume:` (preserving alias spelling), leaving source gain, pan, routes, bypass intact.
    let project = submit(&state, edit_mix(json!({"kind":"gain","db":-1.5}))).unwrap();
    let ClipContent::Sample(s) = &project.clips[0].content else {
        panic!();
    };
    assert_eq!(s.mix.gain, Some(Level::Db(-1.5)));
    assert_eq!(s.gain, Some(Level::Db(-6.0)));
    assert_eq!(s.mix.pan, Some(-0.2));
    assert_eq!(s.bypass_processing, Some(true));
    assert!(state.lock_inner().dsl_source.contains("volume: -1.5dB"));

    // 2. Send level edit changes only routes[0].level, leaving output gain, source gain, pan intact.
    let project = submit(
        &state,
        edit_mix(json!({"kind":"level","index":0,"db":-12.0})),
    )
    .unwrap();
    let ClipContent::Sample(s) = &project.clips[0].content else {
        panic!();
    };
    assert_eq!(s.mix.gain, Some(Level::Db(-1.5)));
    assert_eq!(s.gain, Some(Level::Db(-6.0)));
    assert_eq!(s.mix.pan, Some(-0.2));
    let AuthoredRoutes::Explicit(routes) = &s.mix.routes else {
        panic!();
    };
    assert_eq!(routes[0].level, Some(Level::Db(-12.0)));

    // Reopen saved DSL and verify identical sample state.
    let reopened = oc_dsl::authored::parse(&state.lock_inner().dsl_source).unwrap();
    let ClipContent::Sample(r) = &reopened.clips[0].content else {
        panic!();
    };
    assert_eq!(r.gain, s.gain);
    assert_eq!(r.mix, s.mix);
    assert_eq!(r.bypass_processing, s.bypass_processing);
}

#[test]
fn sample_clip_ownership_aliases_isolation_and_undo_redo() {
    let source = concat!(
        "@bus room\n",
        "@bus hall\n",
        "@clip vox | sample: \"vox.wav\"\n",
        "@clip unused | sample: \"unused.wav\"\n",
        "@track a\n",
        "  clip: vox [0 - 1], name: verse\n",
        "  clip: vox [1 - 2], name: chorus\n",
        "@track b\n",
        "  clip: vox [2 - 3], name: bridge\n",
    );
    let (_dir, state) = opened(source);
    let room_id = state.lock_inner().authored.as_ref().unwrap().project.buses[0].id;
    let hall_id = state.lock_inner().authored.as_ref().unwrap().project.buses[1].id;

    // 1. Unplaced definition opened from Resources edits without timeline occurrence.
    let def_edit: OutputEdit = {
        let inner = state.lock_inner();
        let project = &inner.authored.as_ref().unwrap().project;
        serde_json::from_value(json!({
            "base": Base::capture(&inner),
            "clip_id": project.clips[1].id,
            "scope": "definition",
            "action": {"kind": "retarget", "index": 0, "to": {"kind": "bus", "bus_id": room_id}},
        }))
        .unwrap()
    };
    let project = submit(&state, def_edit).unwrap();
    let ClipContent::Sample(unused) = &project.clips[1].content else {
        panic!();
    };
    assert_eq!(
        unused.mix.routes,
        AuthoredRoutes::Explicit(vec![route(RouteDestination::Bus("room".into()))])
    );

    // 2. Linked edit from alias `chorus` updates shared definition for all 3 placements.
    let linked_edit: OutputEdit = {
        let inner = state.lock_inner();
        let project = &inner.authored.as_ref().unwrap().project;
        serde_json::from_value(json!({
            "base": Base::capture(&inner),
            "placement_id": project.tracks[0].placements[1].id,
            "clip_id": project.clips[0].id,
            "scope": "linked",
            "action": {"kind": "retarget", "index": 0, "to": {"kind": "bus", "bus_id": room_id}},
        }))
        .unwrap()
    };
    let project = submit(&state, linked_edit).unwrap();
    assert_eq!(project.clips.len(), 2);

    // 3. No-op occurrence edit (retarget to same bus `room`) creates zero clone and zero undo entry.
    let level_before_noop = state.lock_inner().undo.applied_level();
    let noop: OutputEdit = {
        let inner = state.lock_inner();
        let project = &inner.authored.as_ref().unwrap().project;
        serde_json::from_value(json!({
            "base": Base::capture(&inner),
            "placement_id": project.tracks[0].placements[1].id,
            "clip_id": project.clips[0].id,
            "scope": "occurrence",
            "action": {"kind": "retarget", "index": 0, "to": {"kind": "bus", "bus_id": room_id}},
        }))
        .unwrap()
    };
    let project = submit(&state, noop).unwrap();
    assert_eq!(project.clips.len(), 2);
    assert_eq!(state.lock_inner().undo.applied_level(), level_before_noop);

    // 4. Real occurrence edit isolates ONLY `chorus`, preserves alias & media, leaves siblings on `room`.
    let isolate_edit: OutputEdit = {
        let inner = state.lock_inner();
        let project = &inner.authored.as_ref().unwrap().project;
        serde_json::from_value(json!({
            "base": Base::capture(&inner),
            "placement_id": project.tracks[0].placements[1].id,
            "clip_id": project.clips[0].id,
            "scope": "occurrence",
            "action": {"kind": "retarget", "index": 0, "to": {"kind": "bus", "bus_id": hall_id}},
        }))
        .unwrap()
    };
    let project = submit(&state, isolate_edit).unwrap();
    assert_eq!(project.clips.len(), 3);
    assert_eq!(
        project.tracks[0].placements[1].name.as_deref(),
        Some("chorus")
    );
    let ClipContent::Sample(original) = &project.clips[0].content else {
        panic!();
    };
    let ClipContent::Sample(isolated) = &project.clips[2].content else {
        panic!();
    };
    assert_eq!(isolated.sample, "vox.wav");
    assert_eq!(
        original.mix.routes,
        AuthoredRoutes::Explicit(vec![route(RouteDestination::Bus("room".into()))])
    );
    assert_eq!(
        isolated.mix.routes,
        AuthoredRoutes::Explicit(vec![route(RouteDestination::Bus("hall".into()))])
    );

    // 5. Undo once restores shared link and routes; redo restores isolated copy.
    {
        let mut inner = state.lock_inner();
        inner.undo_step().unwrap();
        let undone = &inner.authored.as_ref().unwrap().project;
        assert_eq!(undone.clips.len(), 2);
        inner.redo_step().unwrap();
        let redone = &inner.authored.as_ref().unwrap().project;
        assert_eq!(redone.clips.len(), 3);
    }
}

mod effects;
