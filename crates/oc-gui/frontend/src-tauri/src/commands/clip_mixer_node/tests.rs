use super::*;
use oc_dsl::authored::Level;
use serde_json::{Value, json};

const SOURCE: &str = r#"@bus drum | pan: 0.25, routes: [room: {level: -2dB}, room.fx(duck).sidechain1: {level: -6dB, tap: pre}, master] // source
@bus room // receiver
  effects:
    - duck | compression: ratio=4:1
@clip hit | sample: "media/hit.wav"

@track samples
  clip: hit [0 - 4] // hit
"#;

fn request(node: Value, change: Value) -> MixerNodeEdit {
    serde_json::from_value(json!({
        "base":{"document_start":1,"revision":0,"content_epoch":0,"save_epoch":0},
        "node":node,"change":change
    }))
    .unwrap()
}

#[test]
fn addressed_sidechain_level_changes_without_changing_main_inputs_or_node_gain() {
    let text = SOURCE.replace('\n', "\r\n");
    let project = Candidate::parse(text.clone()).unwrap().document.project;
    let old = project.buses.clone();
    let input = |index| json!({"kind":"input","source":{"kind":"bus","bus_id":old[0].id},"index":index,"db":-8.5});
    let room = json!({"kind":"bus","bus_id":old[1].id});
    assert!(
        stage(
            project.clone(),
            &text,
            request(room.clone(), input(2)),
            &Capabilities::default()
        )
        .is_err()
    );
    let gain = request(room, input(1));
    let next = stage(project, &text, gain, &Capabilities::default())
        .unwrap()
        .unwrap();
    let updated = &next.document.project.buses;
    assert_eq!(updated[0].id, old[0].id);
    assert_eq!(updated[0].mix.pan, old[0].mix.pan);
    assert_eq!(updated[0].mix.gain, old[0].mix.gain);
    assert_eq!(updated[1], old[1]);
    let old_sends = old[0].mix.routes.effective();
    let new_sends = updated[0].mix.routes.effective();
    assert_eq!(old_sends[0], new_sends[0]);
    assert_eq!(old_sends[2], new_sends[2]);
    assert_eq!(new_sends[1].destination, old_sends[1].destination);
    assert_eq!(new_sends[1].tap, old_sends[1].tap);
    assert_eq!(new_sends[1].level, Some(Level::Db(-8.5)));
    assert!(
        next.source
            .contains("// source\r\n@bus room // receiver\r\n")
    );
}

#[test]
fn implicit_bus_and_sample_sends_materialize_only_when_changed() {
    let project = Candidate::parse(SOURCE.into()).unwrap().document.project;
    let bus = project.buses[1].id;
    let clip = project.definitions().next().unwrap().id;
    let master = json!({"kind":"master"});
    let input = |source, db| {
        request(
            master.clone(),
            json!({"kind":"input","source":source,"index":0,"db":db}),
        )
    };
    let bus_source = json!({"kind":"bus","bus_id":bus});
    assert!(
        stage(
            project.clone(),
            SOURCE,
            input(bus_source.clone(), 0),
            &Capabilities::default()
        )
        .unwrap()
        .is_none()
    );
    let next = stage(
        project,
        SOURCE,
        input(bus_source, -4),
        &Capabilities::default(),
    )
    .unwrap()
    .unwrap();
    let source = next.source;
    assert!(source.contains("    - duck | compression: ratio=4:1\n  routes: [master: -4dB]\n"));
    let next = stage(
        next.document.project,
        &source,
        input(json!({"kind":"sample","clip_id":clip}), -2),
        &Capabilities::default(),
    )
    .unwrap()
    .unwrap();
    assert!(
        next.source
            .contains("| sample: \"media/hit.wav\"\n  routes: [master: -2dB]\n")
    );
    let clip = next.document.project.definitions().next().unwrap();
    let ClipContent::Sample(sample) = &clip.content else {
        panic!("expected a sample");
    };
    assert_eq!(
        sample.mix.routes.effective()[0].level,
        Some(Level::Db(-2.0))
    );
}

#[test]
fn node_gain_leaves_route_levels_and_unrelated_source_spelling_alone() {
    let text = format!("{SOURCE}\n@master | volume: -2dB, loudness: -14LUFS // master\n");
    let project = Candidate::parse(text.clone()).unwrap().document.project;
    let next = stage(
        project,
        &text,
        request(json!({"kind":"master"}), json!({"kind":"gain","db":-4.5})),
        &Capabilities::default(),
    )
    .unwrap()
    .unwrap();
    assert_eq!(next.source, text.replace("volume: -2dB", "volume: -4.5dB"));
    assert_eq!(
        next.document.project.master.unwrap().gain,
        Some(Level::Db(-4.5))
    );
}

#[test]
fn editing_one_sidechain_stream_undoes_redoes_and_reopens() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("Routing.ocp");
    let (source, _) = SOURCE.split_once("@track").unwrap();
    let state = AppState::new();
    let edited = {
        let mut inner = state.lock_inner();
        inner.audio.set_automatic_preload(false);
        let opened = crate::commands::install_clip_project(
            &mut inner,
            path.clone(),
            Candidate::parse(source.to_owned()).unwrap(),
            true,
        )
        .unwrap();
        let project = opened.authored.unwrap().project;
        let request: MixerNodeEdit = serde_json::from_value(json!({
            "base":{
                "document_start":opened.document_start,"revision":opened.revision,
                "content_epoch":opened.content_epoch,"save_epoch":opened.save_epoch
            },
            "node":{"kind":"bus","bus_id":project.buses[1].id},
            "change":{"kind":"input","source":{"kind":"bus","bus_id":project.buses[0].id},"index":1,"db":-9}
        }))
        .unwrap();
        let base = request.base;
        let current = inner.authored.as_ref().unwrap();
        let previous = current.session.as_ref().unwrap();
        let next = stage_reusing(
            project,
            Some(previous),
            source,
            request,
            &Capabilities::default(),
        )
        .unwrap();
        assert!(matches!(
            next.as_ref().unwrap().document.local_edit_from(current),
            Some((oc_dsl::authored::EditOwner::Bus(0), _))
        ));
        base.publish(&mut inner, next, "Edit input send level")
            .unwrap();
        assert_eq!(inner.undo.total_levels(), 1);
        let published = inner.dsl_source.clone();
        assert_ne!(published, source);
        let scope = oc_dsl::probe::scope();
        inner.undo_step().unwrap();
        assert_eq!(inner.dsl_source, source);
        inner.redo_step().unwrap();
        assert_eq!(inner.dsl_source, published);
        assert_eq!(scope.counts().renders, 0);
        assert_eq!(scope.counts().validations, 0);
        assert_eq!(scope.counts().identity_walks, 0);
        published
    };
    crate::commands::save_file_inner(None, &state).unwrap();
    drop(state);

    let reopened = AppState::new();
    let mut inner = reopened.lock_inner();
    inner.audio.set_automatic_preload(false);
    let disk = std::fs::read_to_string(&path).unwrap();
    assert_eq!(disk, format!("@ocp \"0.1.0\"\n{edited}"));
    crate::commands::install_clip_project(&mut inner, path, Candidate::parse(disk).unwrap(), false)
        .unwrap();
    let sends = inner.authored.as_ref().unwrap().project.buses[0]
        .mix
        .routes
        .effective();
    assert_eq!(sends[0].level, Some(Level::Db(-2.0)));
    assert_eq!(sends[1].level, Some(Level::Db(-9.0)));
    inner.undo_step().unwrap();
    assert_eq!(inner.dsl_source, format!("@ocp \"0.1.0\"\n{source}"));
}

const SONG: &str = r#"@preset p | source: builtin, plugin: "builtin.open_synth"
  effects:
    - duck | compression: ratio=4:1
@bus room
@bus feed | routes: [clip(song).x.out(main).fx(duck).sidechain1: {level: -9dB, scope: placement(a)}, master] // scoped
@clip song
  - x | preset: p, routes: [room: {level: -3dB}] // sends
    @0 C4 q // keep
@clip hit | sample: "media/hit.wav"

@track row
  clip: song [0 - 1], name: a
  clip: song [1 - 2], name: b
  clip: hit [2 - 3]
"#;

fn opened(source: &str, path: &std::path::Path) -> AppState {
    install(source, path, true)
}

fn install(source: &str, path: &std::path::Path, new: bool) -> AppState {
    let state = AppState::new();
    let mut inner = state.lock_inner();
    inner.audio.set_automatic_preload(false);
    crate::commands::install_clip_project(
        &mut inner,
        path.to_owned(),
        Candidate::parse(source.into()).unwrap(),
        new,
    )
    .unwrap();
    drop(inner);
    state
}

/// Submit through the command's own entry point at the current revision.
fn submit(state: &AppState, node: Value, change: Value) -> Result<Project, Issue> {
    let request = {
        let inner = state.lock_inner();
        serde_json::from_value(json!({
            "base": Base::capture(&inner), "node": node, "change": change,
        }))
        .unwrap()
    };
    tauri::async_runtime::block_on(apply(state, request))?;
    Ok(state
        .lock_inner()
        .authored
        .as_ref()
        .unwrap()
        .project
        .clone())
}

fn instrument(project: &Project) -> Value {
    let clip = &project.clips[0];
    let ClipContent::Instrument(score) = &clip.content else {
        panic!("expected an instrument clip")
    };
    json!({"kind":"instrument","clip_id":clip.id,"instrument_id":score.instruments[0].id,"output_id":null})
}

fn main_mix(project: &Project) -> &OutputMix {
    let ClipContent::Instrument(score) = &project.clips[0].content else {
        panic!("expected an instrument clip")
    };
    score.instruments[0].main_mix.as_ref().unwrap()
}

#[test]
fn instrument_faders_share_one_command_through_undo_redo_and_reopen() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("Mixer.ocp");
    let state = opened(SONG, &path);
    let project = state
        .lock_inner()
        .authored
        .as_ref()
        .unwrap()
        .project
        .clone();
    let source = instrument(&project);
    let room = json!({"kind":"bus","bus_id":project.buses[0].id});
    let feed = json!({"kind":"bus","bus_id":project.buses[1].id});
    let input = |index, db| json!({"kind":"input","source":source.clone(),"index":index,"db":db});

    // The instrument's send at ordinal 0 feeds room, so feed cannot address it.
    let refused = submit(&state, feed.clone(), input(0, -5.0)).unwrap_err();
    assert_eq!(refused.code, "clip.target");
    let refused = submit(&state, room.clone(), input(0, 13.0)).unwrap_err();
    assert_eq!(refused.code, "clip.level_range");
    assert_eq!(state.lock_inner().undo.total_levels(), 0);

    let gain = submit(&state, source.clone(), json!({"kind":"gain","db":-4.5})).unwrap();
    assert_eq!(main_mix(&gain).gain, Some(Level::Db(-4.5)));
    let send = submit(&state, room.clone(), input(0, -6.0)).unwrap();
    assert_eq!(
        main_mix(&send).routes.effective()[0].level,
        Some(Level::Db(-6.0))
    );
    // A placement-scoped sidechain edited from its receiving output keeps
    // its scope and leaves the bus's main send alone.
    let scoped_input = json!({"kind":"input","source":feed,"index":0,"db":-7.5});
    assert_eq!(
        submit(&state, room, scoped_input.clone()).unwrap_err().code,
        "clip.target"
    );
    let scoped = submit(&state, source.clone(), scoped_input).unwrap();
    let sends = scoped.buses[1].mix.routes.effective();
    let before = project.buses[1].mix.routes.effective();
    assert_eq!(sends[0].level, Some(Level::Db(-7.5)));
    assert_eq!(sends[0].scope, before[0].scope);
    assert_eq!(sends[1], before[1]);
    assert_eq!(scoped.tracks[0].placements.len(), 3);
    assert_eq!(scoped.clips.len(), project.clips.len());

    let edited = {
        let mut inner = state.lock_inner();
        assert_eq!(inner.undo.total_levels(), 3);
        let edited = inner.dsl_source.clone();
        for comment in ["C4 q // keep", "// sends", "// scoped"] {
            assert!(edited.contains(comment), "{comment}");
        }
        for _ in 0..3 {
            inner.undo_step().unwrap();
        }
        assert_eq!(inner.dsl_source, SONG);
        for _ in 0..3 {
            inner.redo_step().unwrap();
        }
        assert_eq!(inner.dsl_source, edited);
        edited
    };
    crate::commands::save_file_inner(None, &state).unwrap();
    drop(state);
    let disk = std::fs::read_to_string(&path).unwrap();
    assert_eq!(disk, format!("@ocp \"0.1.0\"\n{edited}"));
    let reopened = install(&disk, &path, false);
    let project = reopened
        .lock_inner()
        .authored
        .as_ref()
        .unwrap()
        .project
        .clone();
    assert_eq!(main_mix(&project).gain, Some(Level::Db(-4.5)));
    assert_eq!(
        main_mix(&project).routes.effective()[0].level,
        Some(Level::Db(-6.0))
    );
    assert_eq!(
        project.buses[1].mix.routes.effective()[0].level,
        Some(Level::Db(-7.5))
    );
}

#[test]
fn single_use_instrument_and_sample_outputs_have_their_own_faders() {
    let text = format!("{SONG}  clip: lead [3 - 4]\n@clip lead\n  - y | preset: p\n    @0 D4 q\n");
    let directory = tempfile::tempdir().unwrap();
    let state = opened(&text, &directory.path().join("Inline.ocp"));
    let project = state
        .lock_inner()
        .authored
        .as_ref()
        .unwrap()
        .project
        .clone();
    let mut lead = None;
    let mut sample = None;
    for clip in project.definitions() {
        match &clip.content {
            ClipContent::Instrument(score) if clip.name == "lead" => {
                lead = Some((clip.id, score.instruments[0].id));
            }
            ClipContent::Sample(_) => sample = Some(clip.id),
            _ => {}
        }
    }
    let (clip, part) = lead.unwrap();
    let node = json!({"kind":"instrument","clip_id":clip,"instrument_id":part,"output_id":null});
    let project = submit(&state, node, json!({"kind":"gain","db":-2.0})).unwrap();
    let lead = project.definitions().find(|c| c.id == clip).unwrap();
    let ClipContent::Instrument(score) = &lead.content else {
        panic!("expected the lead instrument")
    };
    let mix = score.instruments[0].main_mix.as_ref().unwrap();
    assert_eq!(mix.gain, Some(Level::Db(-2.0)));

    let sample = sample.unwrap();
    let node = json!({"kind":"sample","clip_id":sample});
    let project = submit(&state, node.clone(), json!({"kind":"gain","db":-6.0})).unwrap();
    let hit = project.definitions().find(|c| c.id == sample).unwrap();
    let ClipContent::Sample(hit) = &hit.content else {
        panic!("expected the sample")
    };
    assert_eq!(hit.mix.gain, Some(Level::Db(-6.0)));
    assert_eq!(
        hit.gain, None,
        "the output fader leaves the clip's own gain alone"
    );
    let source = state.lock_inner().dsl_source.clone();
    assert!(source.contains("vol: -6dB"), "{source}");
    let input =
        json!({"kind":"input","source":{"kind":"sample","clip_id":sample},"index":0,"db":0});
    assert_eq!(submit(&state, node, input).unwrap_err().code, "clip.target");
}

#[test]
fn mixer_edits_only_the_qualified_receiver_with_current_output_facts() {
    use crate::state::clip_document::RouteFactsStamp;
    use oc_dsl::authored::routing::NativeOutputPort;
    use std::sync::Arc;

    let source = r#"@preset p | source: vst3, plugin: "instrument"
  effects:
    out(2):
      - duck | compression: ratio=4:1
@clip drums
  - i | preset: p
    @0 C4 q
  - i.Snare
@clip other
  - i | preset: p
    @0 C4 q
  - i.Snare
@bus key | routes: [clip(drums).i.out(out2).fx1.sidechain1]
@track row
  clip: drums [0 - 1]
"#;
    let directory = tempfile::tempdir().unwrap();
    let state = AppState::new();
    let mut inner = state.lock_inner();
    inner.audio.set_automatic_preload(false);
    crate::commands::install_clip_project(
        &mut inner,
        directory.path().join("Ports.ocp"),
        Candidate::parse(source.into()).unwrap(),
        true,
    )
    .unwrap();
    let project = inner.authored.as_ref().unwrap().project.clone();
    let make_request = |entry: usize| {
        let clip = &project.clips[entry];
        let ClipContent::Instrument(score) = &clip.content else {
            panic!("expected an instrument");
        };
        request(
            json!({"kind":"instrument", "clip_id":clip.id,
                "instrument_id":score.instruments[0].id, "output_id":score.outputs[0].id}),
            json!({"kind":"input","source":{"kind":"bus","bus_id":project.buses[0].id},
                "index":0,"db":-6.0}),
        )
    };
    let apply = |inner: &crate::state::AppStateInner, entry| {
        let facts = RouteFactsRead::capture(inner);
        stage(
            project.clone(),
            source,
            make_request(entry),
            facts.capabilities(),
        )
    };
    assert!(apply(&inner, 0).is_err());

    let mut capabilities = Capabilities::default();
    capabilities.native_outputs.insert(
        project.presets[0].id,
        vec![
            NativeOutputPort::declared(1, None),
            NativeOutputPort::declared(2, Some("Snare".into())),
        ],
    );
    let rate = inner.audio.sample_rate;
    RouteFactsStamp::capture(&inner).publish(&mut inner, rate, &Arc::new(capabilities));
    assert!(apply(&inner, 1).is_err());
    let next = apply(&inner, 0).unwrap().unwrap();
    assert_eq!(
        next.document.project.buses[0].mix.routes.effective()[0].level,
        Some(Level::Db(-6.0))
    );
    assert_eq!(
        next.document.project.buses[0].mix.routes.effective()[0].destination,
        project.buses[0].mix.routes.effective()[0].destination
    );

    inner.audio.sample_rate += 1;
    assert!(apply(&inner, 0).is_err());
}

#[tokio::test]
async fn clip_manage_bus_creates_mutes_deletes_and_refuses_in_use_bus() {
    let dir = tempfile::tempdir().unwrap();
    let state = opened(SOURCE, &dir.path().join("BusManage.ocp"));

    // Create a new bus.
    let base = Base::capture(&state.lock_inner());
    let req: ManageBusRequest = serde_json::from_value(json!({
        "base": base,
        "action": { "kind": "create", "name": "fx_return" }
    }))
    .unwrap();
    clip_manage_bus_inner(&state, req)
        .await
        .expect("create bus");
    let fx_bus_id = state
        .lock_inner()
        .authored
        .as_ref()
        .unwrap()
        .project
        .buses
        .iter()
        .find(|b| b.name == "fx_return")
        .expect("fx_return exists")
        .id;

    // Duplicate bus name is refused.
    let base = Base::capture(&state.lock_inner());
    let dup: ManageBusRequest = serde_json::from_value(json!({
        "base": base,
        "action": { "kind": "create", "name": "fx_return" }
    }))
    .unwrap();
    let err = clip_manage_bus_inner(&state, dup).await.unwrap_err();
    assert_eq!(err.code, "clip.bus_exists");

    // Mute and unmute the bus.
    let base = Base::capture(&state.lock_inner());
    let mute: ManageBusRequest = serde_json::from_value(json!({
        "base": base,
        "action": { "kind": "set_mute", "bus_id": fx_bus_id, "muted": true }
    }))
    .unwrap();
    clip_manage_bus_inner(&state, mute).await.expect("mute bus");
    assert!(
        state
            .lock_inner()
            .authored
            .as_ref()
            .unwrap()
            .project
            .buses
            .iter()
            .find(|b| b.id == fx_bus_id)
            .unwrap()
            .muted
    );

    // Deleting a bus that other buses route to is refused cleanly with `clip.bus_in_use`.
    let room_id = state
        .lock_inner()
        .authored
        .as_ref()
        .unwrap()
        .project
        .buses
        .iter()
        .find(|b| b.name == "room")
        .unwrap()
        .id;
    let base = Base::capture(&state.lock_inner());
    let del_in_use: ManageBusRequest = serde_json::from_value(json!({
        "base": base,
        "action": { "kind": "delete", "bus_id": room_id }
    }))
    .unwrap();
    let err = clip_manage_bus_inner(&state, del_in_use).await.unwrap_err();
    assert_eq!(err.code, "clip.bus_in_use");

    // Deleting the unused bus succeeds.
    let base = Base::capture(&state.lock_inner());
    let del_unused: ManageBusRequest = serde_json::from_value(json!({
        "base": base,
        "action": { "kind": "delete", "bus_id": fx_bus_id }
    }))
    .unwrap();
    clip_manage_bus_inner(&state, del_unused)
        .await
        .expect("delete unused bus");
    assert!(
        !state
            .lock_inner()
            .authored
            .as_ref()
            .unwrap()
            .project
            .buses
            .iter()
            .any(|b| b.id == fx_bus_id)
    );
}

#[tokio::test]
async fn bus_lifecycle_preserves_source_spelling_and_line_endings() {
    let dir = tempfile::tempdir().unwrap();
    let source = "// Project heading\r\n@bus \"A | B\"  | pan: -0, routes: [master]\r\n\r\n// End";
    let state = opened(source, &dir.path().join("Source.ocp"));
    let submit = |action| {
        let base = Base::capture(&state.lock_inner());
        let request = serde_json::from_value(json!({"base":base,"action":action})).unwrap();
        clip_manage_bus_inner(&state, request)
    };
    submit(json!({"kind":"create","name":"Spare"}))
        .await
        .unwrap();
    let created = format!("{source}\r\n@bus Spare\r\n");
    let id = {
        let inner = state.lock_inner();
        assert_eq!(inner.dsl_source, created);
        inner.authored.as_ref().unwrap().project.buses[1].id
    };
    submit(json!({"kind":"set_mute","bus_id":id,"muted":true}))
        .await
        .unwrap();
    assert_eq!(
        state.lock_inner().dsl_source,
        format!("{source}\r\n@bus Spare | mute\r\n")
    );
    submit(json!({"kind":"delete","bus_id":id})).await.unwrap();
    let mut inner = state.lock_inner();
    assert_eq!(inner.dsl_source, format!("{source}\r\n"));
    inner.undo_step().unwrap();
    inner.undo_step().unwrap();
    assert_eq!(inner.dsl_source, created);
    inner.undo_step().unwrap();
    assert_eq!(inner.dsl_source, source);
}

#[tokio::test]
async fn bus_unmute_splices_only_the_flag_in_headers_and_fields() {
    for (before, after) in [
        ("@bus Spare | mute // flag", "@bus Spare // flag"),
        (
            "@bus \"A | B\"  | mute, pan: -0, routes: [master] // flag",
            "@bus \"A | B\"  | pan: -0, routes: [master] // flag",
        ),
        (
            "@bus Spare | pan: -0 , mute, routes: [master] // flag",
            "@bus Spare | pan: -0, routes: [master] // flag",
        ),
        (
            "@bus Spare\n  pan: -0, mute // flag\n  routes: [master]",
            "@bus Spare\n  pan: -0 // flag\n  routes: [master]",
        ),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let source = format!("// Before\n{before}\n\n// End\n");
        let state = opened(&source, &dir.path().join("Mute.ocp"));
        let (base, id) = {
            let inner = state.lock_inner();
            (
                Base::capture(&inner),
                inner.authored.as_ref().unwrap().project.buses[0].id,
            )
        };
        let req = serde_json::from_value(json!({
            "base":base,
            "action":{"kind":"set_mute","bus_id":id,"muted":false}
        }))
        .unwrap();
        clip_manage_bus_inner(&state, req).await.unwrap();
        let inner = state.lock_inner();
        assert_eq!(inner.dsl_source, format!("// Before\n{after}\n\n// End\n"));
        let bus = &inner.authored.as_ref().unwrap().project.buses[0];
        assert_eq!(bus.id, id);
        assert!(!bus.muted);
    }
}
