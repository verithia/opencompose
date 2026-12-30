//! Compare desktop instrument-source admission and authored placement.
use super::*;
use oc_dsl::{
    authored::{ClipContent, PlacedContent},
    units::Rational,
};
use oc_host::{FolderOrigin, InventorySnapshot, PluginFolder};
use std::{path::Path, process::Command};

const ARRANGEMENT: &str =
    "@ocp \"0.1.0\"\n@project \"Instrument Sources\"\n  tempo: 120\n// Keep session notes\n";
const KIT: &str = r#"@kit "Drum Kit"
  pad kick | note: 36
  pad rim | note: 37
  pad snare | note: 38
  pad clap | note: 39
  pad tom | note: 41
  pad hat_closed | note: 42
  pad hat_open | note: 46"#;
const PLUGIN: &str =
    r#"@preset "Silent CLAP Fixture" | source: clap, plugin: "test.fixture.clap.silent""#;

fn create(
    rig: &Rig,
    source: Value,
) -> std::result::Result<Value, crate::state::clip_document::Issue> {
    let base = crate::commands::DocumentBase::capture(&rig.state().lock_inner());
    let request = serde_json::from_value(json!({
        "base":base,"start":"2q","duration":"3q","source":{"kind":"instrument","source":source},
    }))
    .unwrap();
    tauri::async_runtime::block_on(crate::commands::clip_create(
        request,
        rig.app.state::<AppState>(),
    ))
    .map(|reply| json!(reply))
}

fn placement_trace(rig: &Rig, surface: Surface, name: &str, preset: &str, source: Value) -> String {
    let revision = rig.revision();
    let undo = rig.state().lock_inner().undo.applied_level();
    let receipt = if matches!(surface, Surface::Desktop) {
        Some(create(rig, source).unwrap())
    } else {
        let dsl = format!(
            r#"{preset}
@clip "MIDI Clip" | length: 3q
  - "{name}" | preset: "{name}"
@track Track
  clip: "MIDI Clip" [2 - 5]"#
        );
        surface.edit(
            rig,
            "place-instrument-source",
            json!({
                "op":"batch","selector":"project",
                "changes":[{"op":"insert","dsl":dsl}],
            }),
        );
        None
    };
    assert_eq!(rig.revision(), revision + 1, "{surface:?}");
    assert!(rig.source().starts_with(ARRANGEMENT), "{surface:?}");
    let mut inner = rig.state().lock_inner();
    assert_eq!(inner.undo.applied_level(), undo + 1, "{surface:?}");
    let document = inner.authored.as_ref().unwrap();
    assert!(document.playback_gap.is_none(), "{surface:?}");
    let project = &document.project;
    let [preset] = project.presets.as_slice() else {
        panic!("expected one preset");
    };
    assert_eq!(preset.name, name);
    let [clip] = project.clips.as_slice() else {
        panic!("expected one clip");
    };
    let ClipContent::Instrument(score) = &clip.content else {
        panic!("expected instrument content");
    };
    let [part] = score.instruments.as_slice() else {
        panic!("expected one instrument");
    };
    assert_eq!(part.preset, name);
    assert!(part.events.is_empty());
    let [row] = project.tracks.as_slice() else {
        panic!("expected one row");
    };
    let [placement] = row.placements.as_slice() else {
        panic!("expected one placement");
    };
    let PlacedContent::Shared(reference) = &placement.content else {
        panic!("expected a reusable clip");
    };
    assert_eq!(reference.id, Some(clip.id));
    assert_eq!(
        project.placement_window(placement).unwrap(),
        (Rational::new(2, 1).unwrap(), Rational::new(5, 1).unwrap()),
    );
    if let Some(receipt) = receipt {
        assert_eq!(receipt["track_id"], json!(row.id));
        assert_eq!(receipt["placement_id"], json!(placement.id));
    }
    let canonical = oc_dsl::authored::serialize(project);
    let edited = inner.dsl_source.to_string();
    inner.undo_step().unwrap();
    assert_eq!(inner.dsl_source, ARRANGEMENT, "{surface:?}");
    inner.redo_step().unwrap();
    assert_eq!(inner.dsl_source, edited, "{surface:?}");
    canonical
}

#[test]
fn factory_kit_placement_matches_an_authored_seven_pad_kit() {
    let mut expected = None;
    for surface in Surface::ALL {
        let dir = tempfile::tempdir().unwrap();
        let (_rig_history, rig) = surface.rig(dir.path(), ARRANGEMENT);
        let actual = placement_trace(&rig, surface, "Drum Kit", KIT, json!({"kind":"kit"}));
        assert_eq!(
            expected.get_or_insert_with(|| actual.clone()),
            &actual,
            "{surface:?}"
        );
    }
}

fn picker(rig: &Rig) -> Value {
    let sources = tauri::async_runtime::block_on(crate::commands::clip_instrument_sources(
        rig.app.state::<AppState>(),
    ))
    .unwrap();
    let picker = json!(sources);
    assert_eq!(picker["plugin_inventory"], "ready");
    assert_eq!(
        picker["plugins"],
        json!([{
            "format":"Clap","id":"test.fixture.clap.silent","name":"Silent CLAP Fixture","vendor":"OpenCompose",
        }])
    );
    assert_eq!(
        picker["inventory_stamp"],
        json!(oc_host::published_scan_generation())
    );
    picker
}

fn plugin_placement(root: &Path) {
    let native = oc_host::test_support::clap_module_fixture().expect("native CLAP test fixture");
    let path = root.join("fixture.clap");
    fs::copy(native, &path).unwrap();
    let plugins = oc_host::clap_host::scan_clap_bundle(&path);
    assert_eq!(plugins.len(), 1, "scan the native test instrument");
    let inventory = InventorySnapshot::from_legacy(
        plugins,
        &[PluginFolder {
            path: root.to_str().unwrap().into(),
            origin: FolderOrigin::Environment,
        }],
    );
    let publish = || {
        oc_host::install_plugin_inventory_snapshot(
            inventory.clone(),
            oc_host::published_scan_generation(),
        )
        .unwrap();
    };
    publish();
    let dir = tempfile::tempdir_in(root).unwrap();
    let (_desktop_history, desktop) = Surface::Desktop.rig(dir.path(), ARRANGEMENT);
    let source = |picker: Value| {
        let plugin = &picker["plugins"][0];
        json!({
            "kind":"plugin","format":plugin["format"],"plugin_id":plugin["id"],
            "inventory_stamp":picker["inventory_stamp"],
        })
    };
    let stale = source(picker(&desktop));
    publish();
    let current = source(picker(&desktop));
    assert_ne!(current["inventory_stamp"], stale["inventory_stamp"]);
    let revision = desktop.revision();
    let undo = desktop.state().lock_inner().undo.applied_level();
    let rejected = create(&desktop, stale).expect_err("stale inventory");
    assert_eq!(rejected.code, "clip.instrument_source_stale");
    assert_eq!(desktop.revision(), revision);
    assert_eq!(desktop.source(), ARRANGEMENT);
    assert_eq!(desktop.state().lock_inner().undo.applied_level(), undo);
    let expected = placement_trace(
        &desktop,
        Surface::Desktop,
        "Silent CLAP Fixture",
        PLUGIN,
        current,
    );
    for surface in [Surface::Standalone, Surface::Attached, Surface::Panel] {
        let dir = tempfile::tempdir_in(root).unwrap();
        let (_rig_history, rig) = surface.rig(dir.path(), ARRANGEMENT);
        assert_eq!(
            placement_trace(&rig, surface, "Silent CLAP Fixture", PLUGIN, Value::Null),
            expected,
            "{surface:?}",
        );
    }
}

#[test]
fn hosted_plugin_placement_uses_the_current_published_inventory() {
    // The fixture replaces the process-wide published inventory. A fresh
    // harness process keeps its publication and cache isolated from other cases.
    const CHILD: &str = "OC_TEST_PLUGIN_PLACEMENT_ROOT";
    if let Some(root) = std::env::var_os(CHILD) {
        plugin_placement(Path::new(&root));
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let name = concat!(
        module_path!(),
        "::hosted_plugin_placement_uses_the_current_published_inventory"
    );
    let (_, name) = name.split_once("::").unwrap();
    let output = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", name, "--nocapture"])
        .env(CHILD, dir.path())
        .env("OPENCOMPOSE_CONFIG_DIR", dir.path().join("config"))
        .env(oc_host::TEST_PLUGIN_ROOT, dir.path())
        .env_remove("OCP_TEST_PLUGINS")
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        output.status.success() && stdout.contains("1 passed;"),
        "{stdout}\n{stderr}"
    );
}
