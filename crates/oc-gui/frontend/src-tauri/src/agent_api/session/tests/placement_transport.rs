//! One arrangement across the desktop command, panel dispatch and both
//! terminal bindings. Exercise the same document with fresh IDs per edit.
use super::*;
use crate::edit_history::journal;
use crate::{commands::clip_operation::ClipOperation, tool_registry::arguments::ToolArguments};

#[derive(Clone, Copy, Debug)]
enum Surface {
    Standalone,
    Attached,
    Panel,
    Desktop,
}

impl Surface {
    const ALL: [Self; 4] = [Self::Standalone, Self::Attached, Self::Panel, Self::Desktop];

    fn rig(self, dir: &std::path::Path, source: &str) -> (journal::TestRootGuard, Rig) {
        // Each client starts from identical bytes. Sharing the thread's journal
        // would let fingerprint recovery import the previous client's undo stack.
        // Keep this root through saves and any reopen of this same workspace.
        let history = journal::test_root(dir.join("history"));
        fs::write(dir.join("Two voices Ω.ocp"), source).unwrap();
        let mut rig = Rig::new(dir, true, None);
        if matches!(self, Self::Attached) {
            rig.as_desktop();
        }
        assert_eq!(rig.state().lock_inner().undo.total_levels(), 0, "{self:?}");
        (history, rig)
    }

    // Only use tools exposed by that client. Panel proposals and desktop
    // commands have separate entry points, not backend aliases.
    fn invoke(self, rig: &Rig, id: &str, tool: ToolId, args: Value) -> Value {
        match self {
            Self::Desktop => panic!("invoke the desktop command directly"),
            Self::Panel => {
                assert_eq!(tool.metadata().panel, crate::tool_registry::Panel::Enabled);
                assert_eq!(
                    tool.metadata().handler,
                    crate::tool_registry::Handler::Backend
                );
                let reply =
                    crate::agent_tools::clips::dispatch(rig.state(), tool, &args, "agent").unwrap();
                if tool.effects().document_write {
                    assert_eq!(reply["ok"], true, "{id} {reply}");
                } else {
                    assert_ne!(reply["ok"], false, "{id} {reply}");
                    assert!(
                        reply["document_start"].is_u64()
                            || reply["base"]["document_start"].is_u64(),
                        "{id} {reply}"
                    );
                }
                reply
            }
            Self::Standalone | Self::Attached => {
                let reply = rig.call(id, tool.name(), args.clone());
                assert_eq!(reply["ok"], true, "{self:?} {id} {reply}");
                if tool.effects().document_write {
                    assert_eq!(
                        reply["changed"],
                        args["dry_run"] != true,
                        "{self:?} {id} {reply}"
                    );
                    assert_eq!(rig.call(id, tool.name(), args), reply);
                }
                reply["result"].clone()
            }
        }
    }

    fn edit(self, rig: &Rig, id: &str, mut args: Value) -> Value {
        let page = self.invoke(
            rig,
            &format!("base-{id}"),
            ToolId::ClipQuery,
            json!({"op":"overview","selector":"project","limit":1}),
        );
        let fields = args.as_object_mut().unwrap();
        for (key, from) in [
            ("document_start", "document_start"),
            ("expected_revision", "revision"),
            ("expected_content_epoch", "content_epoch"),
        ] {
            fields.entry(key).or_insert_with(|| page[from].clone());
        }
        self.invoke(rig, id, ToolId::ClipEdit, args)
    }
}

#[test]
fn placement_move_to_its_own_position_preserves_exact_source_revision_and_undo() {
    let source =
        "@clip line | length: 4q\n@track Keys\n  clip: line [1:1 - 2:1], name: intro // keep\n";
    let dir = tempfile::tempdir().unwrap();
    let (_history, rig) = Surface::Standalone.rig(dir.path(), source);
    let (revision, epoch, track_id, placement_id) = {
        let inner = rig.state().lock_inner();
        let track = &inner.authored.as_ref().unwrap().project.tracks[0];
        (
            inner.revision,
            inner.content_epoch,
            track.id.0,
            track.placements[0].id.0,
        )
    };
    let move_to = |request_id, start| {
        rig.call(
            request_id,
            "clip_operation",
            json!({
                "action":"move", "track_id":track_id, "placement_id":placement_id,
                "start":start, "expected_revision":revision, "expected_content_epoch":epoch,
            }),
        )
    };
    for (id, start) in [("same-position", "1:1"), ("same-quarter", "0")] {
        let result = move_to(id, start);
        assert_eq!(result["ok"], true, "{result}");
        assert_eq!(result["changed"], false, "{result}");
        assert_eq!(result["revision"], revision);
    }
    let inner = rig.state().lock_inner();
    assert_eq!(inner.content_epoch, epoch);
    assert_eq!(inner.undo.total_levels(), 0);
    assert_eq!(inner.dsl_source.as_str(), source);
    assert_eq!(fs::read_to_string(&rig.binding.project).unwrap(), source);
}

fn apply(rig: &Rig, surface: Surface, index: usize, args: Value) {
    if matches!(surface, Surface::Desktop) {
        let action = ClipOperation::decode(&args).unwrap();
        tauri::async_runtime::block_on(crate::commands::clip_operation(
            action,
            rig.app.state::<AppState>(),
        ))
        .unwrap();
        return;
    }
    let receipt = surface.invoke(
        rig,
        &format!("placement-{index}"),
        ToolId::ClipOperation,
        args.clone(),
    );
    let inner = rig.state().lock_inner();
    let project = &inner.authored.as_ref().unwrap().project;
    let placements = &project.tracks[0].placements;
    assert_eq!(receipt["placement_id"], args["placement_id"]);
    let target = match index {
        0 => placements.last().unwrap().id,
        1 => placements[1].id,
        _ => placements[0].id,
    };
    if index <= 1 {
        assert_eq!(receipt["created_placements"], json!([target]));
    }
    if index == 5 {
        assert_eq!(
            receipt["created_clip_id"],
            json!(project.clips.last().unwrap().id)
        );
    }
    assert_eq!(
        receipt["readback_selector"],
        format!("placement({})", target.0)
    );
}

fn trace(surface: Surface) -> Vec<String> {
    let dir = tempfile::tempdir().unwrap();
    let original = placement_comments_fixture(dir.path());
    let (_rig_history, rig) = surface.rig(dir.path(), &original);
    let mut states = vec![original];
    let edits = [
        json!({"action":"duplicate"}),
        json!({"action":"split","position":"2:1","name":"right"}),
        json!({"action":"trim","edge":"start","position":"1:2"}),
        json!({"action":"trim","edge":"end","position":"1:4"}),
        json!({"action":"move","start":"5:1"}),
        json!({"action":"make_unique","name":"solo"}),
        json!({"action":"mute"}),
        json!({"action":"unmute"}),
    ];
    let mut independent = false;
    for (index, edit) in edits.into_iter().enumerate() {
        independent |= edit["action"] == "make_unique";
        let revision = rig.revision();
        let mut args = placement_move(&rig, "1:1")["args"].take();
        if edit["action"] != "move" {
            args.as_object_mut().unwrap().remove("track_id");
            args.as_object_mut().unwrap().remove("start");
        }
        args.as_object_mut()
            .unwrap()
            .extend(edit.as_object().unwrap().clone());
        apply(&rig, surface, index, args);
        assert_eq!(rig.revision(), revision + 1, "{surface:?} {index}");
        let next = rig.source();
        assert_placement_comments(&next, independent);
        assert_ne!(&next, states.last().unwrap());
        states.push(next);
        if index == 0 {
            let inner = rig.state().lock_inner();
            let project = &inner.authored.as_ref().unwrap().project;
            let placements = &project.tracks[0].placements;
            let end = project.placement_window(&placements[0]).unwrap().1;
            assert_eq!(project.placement_window(&placements[1]).unwrap().0, end);
        }
    }
    assert_eq!(states[6], states[8]);
    if matches!(surface, Surface::Standalone | Surface::Attached) {
        for (index, expected) in states.iter().rev().skip(1).enumerate() {
            let reply = rig.call(
                &format!("undo-{index}"),
                "undo",
                json!({"expected_revision":rig.revision()}),
            );
            assert_eq!(reply["ok"], true, "{surface:?} {index} {reply}");
            assert_eq!(&rig.source(), expected);
        }
        for (index, expected) in states.iter().skip(1).enumerate() {
            let reply = rig.call(
                &format!("redo-{index}"),
                "redo",
                json!({"expected_revision":rig.revision()}),
            );
            assert_eq!(reply["ok"], true, "{surface:?} {index} {reply}");
            assert_eq!(&rig.source(), expected);
        }
    }
    states
}

#[test]
fn placement_transport_agrees_after_every_gesture() {
    let expected = trace(Surface::Standalone);
    for surface in [Surface::Attached, Surface::Panel, Surface::Desktop] {
        assert_eq!(trace(surface), expected, "{surface:?}");
    }
}

fn insertion_order(surface: Surface) -> Vec<Vec<String>> {
    let dir = tempfile::tempdir().unwrap();
    let original = placement_comments_fixture(dir.path())
        .replace("@track Keys", "// Keys introduction\n@track Keys")
        + "  // Keys tail\n";
    let (_rig_history, rig) = surface.rig(dir.path(), &original);
    let anchor = placement_move(&rig, "1:1")["args"]["track_id"]
        .as_u64()
        .unwrap();
    let path = format!("track:{anchor}");
    let mut trace = Vec::new();
    for (where_, name) in [("before", "Left"), ("after", "Right"), ("end", "End")] {
        let revision = rig.revision();
        if matches!(surface, Surface::Desktop) {
            let base = crate::commands::DocumentBase::capture(&rig.state().lock_inner());
            let position = if where_ == "end" {
                json!({"kind":"end"})
            } else {
                json!({"kind":where_,"track":anchor})
            };
            let request = serde_json::from_value(
                json!({"base":base,"source":{"kind":"track","label":name,"position":position}}),
            )
            .unwrap();
            tauri::async_runtime::block_on(crate::commands::clip_create(
                request,
                rig.app.state::<AppState>(),
            ))
            .unwrap();
        } else {
            let read = surface.invoke(
                &rig,
                &format!("read-{name}"),
                ToolId::ProjectExtract,
                json!({"path":path}),
            );
            let mut args = json!({"expected_revision":revision,"base":read["base"],"dsl":format!("@track {name}")});
            if where_ != "end" {
                args[where_] = json!(path);
            }
            let result = surface.invoke(&rig, name, ToolId::ProjectInsert, args.clone());
            if !matches!(surface, Surface::Panel) {
                args["expected_revision"] = json!(rig.revision());
                args["dsl"] = json!("@track Rejected");
                let stale = rig.call(&format!("stale-{name}"), "project_insert", args);
                assert_eq!(stale["ok"], false, "{stale}");
            }
            let created = result["created"].as_array().unwrap();
            assert_eq!(created.len(), 1);
            assert_eq!(created[0]["name"], name);
        }
        assert_eq!(rig.revision(), revision + 1);
        let source = rig.source();
        assert!(
            source.contains(&original[original.find("// Keys introduction").unwrap()..]),
            "{surface:?} {source}"
        );
        let inner = rig.state().lock_inner();
        let tracks = &inner.authored.as_ref().unwrap().project.tracks;
        assert_eq!(
            tracks.iter().find(|t| t.name == "Keys").unwrap().id.0,
            anchor
        );
        trace.push(tracks.iter().map(|t| t.name.clone()).collect());
    }
    trace
}

#[test]
fn track_insertion_keeps_the_anchor_across_surfaces() {
    for surface in [
        Surface::Standalone,
        Surface::Attached,
        Surface::Panel,
        Surface::Desktop,
    ] {
        assert_eq!(
            insertion_order(surface),
            vec![
                vec!["Left", "Keys"],
                vec!["Left", "Keys", "Right"],
                vec!["Left", "Keys", "Right", "End"]
            ],
            "{surface:?}"
        );
    }
}

mod arrangement;
mod clock;
mod create;
mod effects;
mod events;
mod hosted;
mod labels;
mod linked;
mod manage;
mod occurrence;
mod patches;
mod plan;
mod preset_actions;
mod routes;
mod sample;
mod sources;
