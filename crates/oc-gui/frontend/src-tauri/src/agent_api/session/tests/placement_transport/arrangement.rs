use super::*;

#[test]
fn exact_arrangement_move_dry_run_refusal_and_history() {
    let source = concat!(
        "@ocp \"0.1.0\"\n",
        "@clip Line | length: 4q\n",
        "@track A\n  clip: Line [0q - 4q], name: first // keep A\n",
        "@track B\n  clip: Line [0q - 4q], name: second // keep B\n"
    );
    for surface in [Surface::Standalone, Surface::Attached, Surface::Panel] {
        let dir = tempfile::tempdir().unwrap();
        let (_history, rig) = surface.rig(dir.path(), source);
        let revision = rig.revision();
        let args = |unique, dry_run| {
            json!({
                "op":"batch", "selector":"project", "dry_run":dry_run,
                "changes":[{"op":"move_range", "selector":"project.range(1q,3q)", "at":"9q", "make_unique":unique}]
            })
        };
        if matches!(surface, Surface::Standalone | Surface::Attached) {
            let mut denied = args(false, false);
            let page = surface.invoke(
                &rig,
                "refused-arrange-base",
                ToolId::ClipQuery,
                json!({"op":"overview","selector":"project","limit":1}),
            );
            denied["document_start"] = page["document_start"].clone();
            denied["expected_revision"] = page["revision"].clone();
            denied["expected_content_epoch"] = page["content_epoch"].clone();
            let reply = rig.call("refused-arrange", ToolId::ClipEdit.name(), denied);
            assert_eq!(reply["ok"], false, "{reply}");
            assert!(reply.to_string().contains("clip.make_unique"), "{reply}");
        }
        let dry = surface.edit(&rig, "dry-arrange", args(true, true));
        assert_eq!(dry["created_count"], 4);
        assert_eq!(rig.source(), source);
        assert_eq!(rig.revision(), revision);
        assert_eq!(rig.state().lock_inner().undo.total_levels(), 0);
        let done = surface.edit(&rig, "arrange", args(true, false));
        assert_eq!(done["created_count"], 4);
        assert_eq!(rig.revision(), revision + 1);
        assert_eq!(rig.state().lock_inner().undo.total_levels(), 1);
        let result = rig.source();
        for comment in ["// keep A", "// keep B"] {
            assert_eq!(result.matches(comment).count(), 1);
        }
        assert_eq!(
            oc_dsl::authored::parse(&result).unwrap().tracks[0]
                .placements
                .len(),
            3
        );
        if matches!(surface, Surface::Standalone | Surface::Attached) {
            assert_eq!(
                rig.call(
                    "undo-arrange",
                    "undo",
                    json!({"expected_revision":rig.revision()})
                )["ok"],
                true
            );
            assert_eq!(rig.source(), source);
            assert_eq!(
                rig.call(
                    "redo-arrange",
                    "redo",
                    json!({"expected_revision":rig.revision()})
                )["ok"],
                true
            );
            assert_eq!(rig.source(), result);
        }
    }
}
