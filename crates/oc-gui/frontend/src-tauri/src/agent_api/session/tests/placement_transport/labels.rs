//! An atomic rename must update both uses without changing the shared ID.
use super::*;
use oc_dsl::authored;

const SOURCE: &str = r#"@ocp "0.1.0"
@preset keys | source: builtin, plugin: "builtin.open_synth"
@clip line
  - voice | preset: keys
    @0 C4 q // event
@track Keys
  clip: line [0 - 4], name: first // one
@track Return
  clip: line [4 - 8], name: second // two
"#;

fn trace_labels(surface: Surface) -> Vec<String> {
    let dir = tempfile::tempdir().unwrap();
    let (_rig_history, rig) = surface.rig(dir.path(), SOURCE);
    let ids = || {
        let inner = rig.state().lock_inner();
        let p = &inner.authored.as_ref().unwrap().project;
        (
            p.clips[0].id,
            p.tracks[0].id,
            p.tracks[0].placements[0].id,
            p.tracks[1].id,
            p.tracks[1].placements[0].id,
        )
    };
    let initial = ids();
    let (clip, row, first, _, second) = initial;
    let mut states = Vec::new();
    let track = format!("track:{}", row.0);
    let placement = format!("placement:{}", first.0);
    let definition = format!("clip:{}", clip.0);
    let sibling = format!("placement:{}", second.0);
    for (i, (edit, regions, from, to)) in [
        (
            json!({"action":"track_name","id":row,"name":"Piano"}),
            vec![(&track, "track(Keys)")],
            "@track Keys",
            "@track Piano",
        ),
        (
            json!({"action":"track_color","id":row,"color":"#bb7722"}),
            vec![(&track, "track(Piano)")],
            "@track Piano",
            r##"@track Piano | color: "#bb7722""##,
        ),
        (
            json!({"action":"track_mute","id":row,"muted":true}),
            vec![(&track, "track(Piano)")],
            r##"color: "#bb7722""##,
            r##"color: "#bb7722", mute"##,
        ),
        (
            json!({"action":"placement_name","id":first,"name":"A"}),
            vec![(&placement, "placement(first)")],
            "name: first",
            "name: A",
        ),
        (
            json!({"action":"placement_mute","id":first,"muted":true}),
            vec![(&placement, "placement(A)")],
            "name: A",
            "name: A, mute",
        ),
        (
            json!({"action":"clip_color","id":clip,"color":"#4477aa"}),
            vec![(&definition, "clip(line)")],
            "@clip line",
            r##"@clip line | color: "#4477aa""##,
        ),
        (
            json!({"action":"clip_name","id":clip,"name":"Chords"}),
            vec![
                (&definition, "clip(line)"),
                (&placement, "placement(A)"),
                (&sibling, "placement(second)"),
            ],
            "line",
            "Chords",
        ),
    ]
    .into_iter()
    .enumerate()
    {
        let revision = rig.revision();
        if matches!(surface, Surface::Desktop) {
            let base = crate::commands::DocumentBase::capture(&rig.state().lock_inner());
            tauri::async_runtime::block_on(crate::commands::clip_label(
                base,
                serde_json::from_value(edit).unwrap(),
                rig.app.state::<AppState>(),
            ))
            .unwrap();
        } else {
            let changes = regions
                .iter()
                .enumerate()
                .map(|(n, (path, selector))| {
                    let result = surface.invoke(
                        &rig,
                        &format!("extract-{i}-{n}"),
                        ToolId::ProjectExtract,
                        json!({"path":path}),
                    );
                    let old = result["dsl_text"].as_str().unwrap();
                    assert!(old.contains(from), "{surface:?} {old}");
                    json!({"op":"replace","selector":selector,"dsl":old.replacen(from,to,1)})
                })
                .collect::<Vec<_>>();
            surface.edit(
                &rig,
                &format!("label-{i}"),
                json!({"op":"batch","selector":"project","changes":changes}),
            );
        }
        assert_eq!(rig.revision(), revision + 1);
        assert_eq!(ids(), initial, "{surface:?} {i}");
        let text = rig.source();
        assert_eq!(text.matches("//").count(), 3, "{surface:?} {text}");
        let parsed = authored::parse(&text).unwrap();
        let canonical = authored::serialize(&parsed);
        let inner = rig.state().lock_inner();
        assert_eq!(
            canonical,
            authored::serialize(&inner.authored.as_ref().unwrap().project)
        );
        assert_eq!(parsed.tracks[0].muted, i >= 2);
        assert!(!parsed.tracks[1].muted);
        assert!(!parsed.tracks[1].placements[0].muted);
        assert_eq!(parsed.tracks[0].placements[0].muted, i >= 4);
        states.push(canonical);
    }
    states
}

#[test]
fn track_clip_and_placement_labels_preserve_bindings_across_surfaces() {
    let baseline = trace_labels(Surface::Desktop);
    for surface in [Surface::Panel, Surface::Standalone, Surface::Attached] {
        assert_eq!(trace_labels(surface), baseline, "{surface:?}");
    }
}
