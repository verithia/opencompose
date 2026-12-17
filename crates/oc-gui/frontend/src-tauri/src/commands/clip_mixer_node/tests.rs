use super::*;
use oc_dsl::authored::Level;
use serde_json::{Value, json};

const SOURCE: &str = r#"@bus drum | pan: 0.25, routes: [room: {level: -2dB}, room.fx(duck).sidechain1: {level: -6dB, tap: pre}, master] // source
@bus room // receiver
  effects:
    - duck | compression: ratio=4:1
@track samples
  @clip hit [0 - 4] | sample: "media/hit.wav" // hit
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
fn implicit_bus_and_inline_sample_sends_materialize_only_when_changed() {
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
            .contains("| sample: \"media/hit.wav\" // hit\n    routes: [master: -2dB]\n")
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
        let next = stage(project, source, request, &Capabilities::default()).unwrap();
        let published = base
            .publish(&mut inner, next, "Edit input send level")
            .unwrap();
        assert_eq!(inner.undo.total_levels(), 1);
        assert_ne!(published.dsl_source, source);
        inner.undo_step().unwrap();
        assert_eq!(inner.dsl_source, source);
        inner.redo_step().unwrap();
        assert_eq!(inner.dsl_source, published.dsl_source);
        published.dsl_source
    };
    crate::commands::save_file_inner(None, &state).unwrap();
    drop(state);

    let reopened = AppState::new();
    let mut inner = reopened.lock_inner();
    inner.audio.set_automatic_preload(false);
    let disk = std::fs::read_to_string(&path).unwrap();
    assert_eq!(disk, edited);
    crate::commands::install_clip_project(&mut inner, path, Candidate::parse(disk).unwrap(), false)
        .unwrap();
    let sends = inner.authored.as_ref().unwrap().project.buses[0]
        .mix
        .routes
        .effective();
    assert_eq!(sends[0].level, Some(Level::Db(-2.0)));
    assert_eq!(sends[1].level, Some(Level::Db(-9.0)));
    inner.undo_step().unwrap();
    assert_eq!(inner.dsl_source, source);
}
