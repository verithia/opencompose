//! Live IDs can diverge from parser ordinals once declarations have been added.
use super::*;
use oc_dsl::authored;

const SOURCE: &str = r#"@ocp "0.1.0"
// Keep these settings
@preset keys | source: builtin, plugin: "builtin.open_synth" // original
@clip melody
  - voice | preset: keys
    @0 C4 q // event
@track Main
  clip: melody [0 - 4] // unrelated
"#;

fn manage(surface: Surface) -> Vec<String> {
    let dir = tempfile::tempdir().unwrap();
    let (_rig_history, rig) = surface.rig(dir.path(), SOURCE);
    let preset = |index: usize| {
        rig.state()
            .lock_inner()
            .authored
            .as_ref()
            .unwrap()
            .project
            .presets[index]
            .id
    };
    let original = preset(0);
    let mut states = Vec::new();
    let declaration =
        |name: &str| format!(r#"@preset {name} | source: builtin, plugin: "builtin.open_synth""#);
    for step in 0..4 {
        let (action, changes) = match step {
            0 => (
                json!({"kind":"create","name":"Spare","source":"builtin"}),
                json!([{"op":"insert","dsl":declaration("Spare")}]),
            ),
            1 => (
                json!({"kind":"duplicate","name":"Copy","preset_id":original}),
                json!([{"op":"insert","dsl":declaration("Copy")}]),
            ),
            2 => (
                json!({"kind":"delete","preset_id":preset(2)}),
                json!([{"op":"remove","selector":"preset(Copy)"}]),
            ),
            _ => (
                json!({"kind":"rename","preset_id":original,"name":"Lead"}),
                json!([
                    {"op":"replace","selector":"preset(keys)","dsl":declaration("Lead")},
                    {"op":"replace","selector":"clip(melody).instrument(voice)","dsl":"- voice | preset: Lead\n    @0 C4 q"}
                ]),
            ),
        };
        let revision = rig.revision();
        if matches!(surface, Surface::Desktop) {
            let base = crate::commands::DocumentBase::capture(&rig.state().lock_inner());
            tauri::async_runtime::block_on(crate::commands::clip_manage_preset(
                serde_json::from_value(json!({"base":base,"action":action})).unwrap(),
                rig.app.state::<AppState>(),
            ))
            .unwrap();
        } else {
            surface.edit(
                &rig,
                &format!("manage-{step}"),
                json!({"op":"batch","selector":"project","changes":changes}),
            );
        }
        assert_eq!(rig.revision(), revision + 1);
        assert_eq!(preset(0), original, "{surface:?} {step}");
        let text = rig.source();
        for comment in [
            "// Keep these settings",
            "// original",
            "// event",
            "// unrelated",
        ] {
            assert_eq!(
                text.matches(comment).count(),
                1,
                "{surface:?} {step} {text}"
            );
        }
        let parsed = authored::parse(&text).unwrap();
        let canonical = authored::serialize(&parsed);
        assert_eq!(
            canonical,
            authored::serialize(&rig.state().lock_inner().authored.as_ref().unwrap().project)
        );
        states.push(canonical);
    }
    assert_eq!(states[0], states[2]);
    assert!(states[3].contains("preset: Lead"));
    states
}

#[test]
fn preset_lifecycle_keeps_live_references_and_unedited_comments() {
    let expected = manage(Surface::Desktop);
    for surface in [Surface::Panel, Surface::Standalone, Surface::Attached] {
        assert_eq!(manage(surface), expected, "{surface:?}");
    }
}
