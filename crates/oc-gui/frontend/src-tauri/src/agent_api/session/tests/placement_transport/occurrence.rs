use super::*;
use oc_dsl::{
    ast::Pitch,
    authored::{ClipContent, ClipDefinition, EventKind, InstrumentDefinition, PlacedContent},
};

fn voice(clip: &ClipDefinition) -> &InstrumentDefinition {
    let ClipContent::Instrument(score) = &clip.content else {
        panic!("expected an instrument definition");
    };
    &score.instruments[0]
}

#[test]
fn occurrence_note_edit_rebinds_the_copied_member_and_preserves_the_sibling() {
    let source =
        CLIPS.replace(", x2", ", name: edited") + "  clip: line [3:1 - 4:1], name: sibling\n";
    for surface in Surface::ALL {
        let dir = tempfile::tempdir().unwrap();
        let (_rig_history, rig) = surface.rig(dir.path(), &source);
        let (original, base, undo) = {
            let inner = rig.state().lock_inner();
            (
                inner.authored.as_ref().unwrap().project.clone(),
                crate::commands::DocumentBase::capture(&inner),
                inner.undo.applied_level(),
            )
        };
        let original_clip = &original.clips[0];
        let original_voice = voice(original_clip);
        let chord = original_voice.events[1].id;
        let selected = &original.tracks[0].placements[0];
        let receipt = if matches!(surface, Surface::Desktop) {
            let request = serde_json::from_value(json!({
                "scope":"occurrence","clip_id":original_clip.id,"placement_id":selected.id,
                "instrument_id":original_voice.id,
                "change":{"action":"update","event_id":chord,"member":1,"pitch":69}
            }))
            .unwrap();
            tauri::async_runtime::block_on(crate::commands::clip_notes(
                rig.app.state::<AppState>(),
                base,
                request,
            ))
            .unwrap();
            None
        } else {
            let selector = format!("placement({}).instrument(voice)", selected.id.0);
            let page = surface.invoke(
                &rig,
                "occurrence-before",
                ToolId::ClipQuery,
                json!({"op":"events","selector":selector,"limit":2}),
            );
            let event = &page["items"][1];
            assert_eq!(event["uses"], 2);
            assert_eq!(event["event_id"], json!(chord));
            let reply = surface.edit(&rig, "occurrence-note", json!({
                "op":"transform_notes","selector":selector,"make_unique":true,
                "event_base":page["event_base"],"document_start":page["document_start"],
                "expected_revision":page["revision"],"expected_content_epoch":page["content_epoch"],
                "changes":[{"op":"set_pitch","event_id":event["event_id"],"member":1,"pitch":69}]
            }));
            assert_eq!(reply["transform"]["changed_events"], 1);
            Some(reply)
        };
        assert_eq!(rig.revision(), base.revision + 1, "{surface:?}");
        let (copy, copied_event) = {
            let inner = rig.state().lock_inner();
            assert_eq!(inner.undo.applied_level(), undo + 1);
            let project = &inner.authored.as_ref().unwrap().project;
            let [retained, copied] = project.clips.as_slice() else {
                panic!("expected one copied definition");
            };
            assert_eq!(retained, original_clip);
            assert_ne!(copied.id, retained.id);
            assert_eq!(project.presets, original.presets);
            let placements = &project.tracks[0].placements;
            assert_eq!(placements.len(), 2);
            assert_eq!(placements[1], original.tracks[0].placements[1]);
            assert_eq!(placements[0].id, selected.id);
            assert_eq!(placements[0].pass, selected.pass);
            assert!(
                matches!(&placements[0].content, PlacedContent::Shared(reference)
                if reference.id == Some(copied.id) && reference.name == copied.name)
            );
            let copied_voice = voice(copied);
            assert_ne!(copied_voice.id, original_voice.id);
            assert_eq!(copied_voice.preset, original_voice.preset);
            assert_eq!(copied_voice.events.len(), original_voice.events.len());
            for (index, (prior, after)) in original_voice
                .events
                .iter()
                .zip(&copied_voice.events)
                .enumerate()
            {
                assert_ne!(after.id, prior.id);
                let mut expected = prior.clone();
                expected.id = after.id;
                if index == 1 {
                    let EventKind::Notes { pitches, .. } = &mut expected.kind else {
                        panic!("expected the selected chord");
                    };
                    pitches[1] = Pitch::from_midi(69).unwrap();
                }
                assert_eq!(after, &expected, "{surface:?} {index}");
            }
            (copied.id, copied_voice.events[1].id)
        };
        if let Some(receipt) = receipt {
            let transform = &receipt["transform"];
            assert_eq!(transform["original_clip"], json!(original_clip.id));
            assert_eq!(transform["clip"], json!(copy));
            assert_eq!(transform["placement"], json!(selected.id));
            let page = surface.invoke(
                &rig,
                "occurrence-after",
                ToolId::ClipQuery,
                json!({
                    "op":"events","selector":transform["readback_selector"],"limit":2
                }),
            );
            assert_eq!(page["items"][1]["event_id"], json!(copied_event));
            assert_eq!(page["items"][1]["uses"], 1);
        }
    }
}
