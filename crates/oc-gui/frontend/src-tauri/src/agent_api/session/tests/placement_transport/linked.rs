//! Shared definition edits and preset authoring with project-local media.
use super::*;
use oc_dsl::authored::{self, ClipContent, EventKind, PresetSource};

fn linked_note(surface: Surface) -> String {
    let dir = tempfile::tempdir().unwrap();
    let source =
        CLIPS.replace("@0 C4 q", "@0 C4 q // lead") + "  clip: line [3:1 - 4:1], name: sibling\n";
    let (_rig_history, rig) = surface.rig(dir.path(), &source);
    let (base, original, undo) = {
        let inner = rig.state().lock_inner();
        (
            crate::commands::DocumentBase::capture(&inner),
            inner.authored.as_ref().unwrap().project.clone(),
            inner.undo.applied_level(),
        )
    };
    let clip = &original.clips[0];
    let ClipContent::Instrument(score) = &clip.content else {
        panic!("expected an instrument definition");
    };
    let instrument = &score.instruments[0];
    let chord = instrument.events[1].id;
    let placements = &original.tracks[0].placements;

    if matches!(surface, Surface::Desktop) {
        tauri::async_runtime::block_on(crate::commands::clip_notes(
            rig.app.state::<AppState>(),
            base,
            serde_json::from_value(json!({
                "scope":"linked","placement_id":placements[0].id,"clip_id":clip.id,
                "instrument_id":instrument.id,
                "change":{"action":"update","event_id":chord,"member":1,"pitch":69}
            }))
            .unwrap(),
        ))
        .unwrap();
    } else {
        let query = |id: &str, selector: &str| {
            surface.invoke(
                &rig,
                id,
                ToolId::ClipQuery,
                json!({"op":"events","selector":selector,"limit":2}),
            )
        };
        let selector = "clip(line).instrument(voice)";
        let page = query("linked-before", selector);
        let row = &page["items"][1];
        assert_eq!(row["event_id"], json!(chord));
        assert_eq!(row["uses"], 2);
        let result = surface.edit(
            &rig,
            "linked-note",
            json!({
                "op":"transform_notes","selector":selector,
                "event_base":page["event_base"],"document_start":page["document_start"],
                "expected_revision":page["revision"],"expected_content_epoch":page["content_epoch"],
                "changes":[{"op":"set_pitch","event_id":row["event_id"],"member":1,"pitch":69}]
            }),
        );
        assert_eq!(result["transform"]["clip"], json!(clip.id));
        assert_eq!(result["transform"]["changed_events"], 1);
        for (index, (placement, pass)) in [
            (placements[0].id, 1),
            (placements[0].id, 2),
            (placements[1].id, 1),
        ]
        .into_iter()
        .enumerate()
        {
            let selector = format!("placement({}).pass({pass}).instrument(voice)", placement.0);
            let after = query(&format!("linked-placement-{index}"), &selector);
            let row = &after["items"][1];
            assert_eq!(row["event_id"], json!(chord));
            assert_eq!(row["uses"], 2);
            assert!(row["dsl"].as_str().unwrap().contains("[E4 A4]"), "{row}");
        }
    }

    let inner = rig.state().lock_inner();
    assert_eq!(inner.revision, base.revision + 1);
    assert_eq!(inner.undo.applied_level(), undo + 1);
    let project = &inner.authored.as_ref().unwrap().project;
    assert_eq!(project.tracks, original.tracks);
    assert_eq!(project.presets, original.presets);
    assert_eq!(project.clips.len(), 1);
    let mut expected = clip.clone();
    let ClipContent::Instrument(score) = &mut expected.make_mut().content else {
        unreachable!();
    };
    let EventKind::Notes { pitches, .. } = &mut score.instruments[0].events[1].kind else {
        unreachable!();
    };
    pitches[1] = oc_dsl::ast::Pitch::from_midi(69).unwrap();
    assert_eq!(project.clips[0], expected);
    assert_eq!(inner.dsl_source.matches("// lead").count(), 1);
    authored::serialize(project)
}

#[test]
fn linked_note_edit_keeps_every_placement_bound_to_the_edited_definition() {
    let expected = linked_note(Surface::Desktop);
    for surface in [Surface::Panel, Surface::Standalone, Surface::Attached] {
        assert_eq!(linked_note(surface), expected, "{surface:?}");
    }
}

const LOCAL_SFZ: &str = "media/imported/local/keys.sfz";
const SFZ_DECLARATION: &str =
    "@preset ExternalKeys | source: sample, file: \"media/imported/local/keys.sfz\"";

#[test]
fn agent_preset_authoring_with_project_local_sfz_saves_and_reopens() {
    for surface in [Surface::Panel, Surface::Standalone, Surface::Attached] {
        let dir = tempfile::tempdir().unwrap();
        let sfz = dir.path().join(LOCAL_SFZ);
        let wav = sfz.parent().unwrap().join("tones/key.wav");
        let sfz_bytes = b"<region> sample=tones/key.wav key=60\n";
        let wav_bytes = oc_engine::wav::mono_wav_bytes(&vec![0.125; 4800], 48000).unwrap();
        fs::create_dir_all(wav.parent().unwrap()).unwrap();
        fs::write(&sfz, sfz_bytes).unwrap();
        fs::write(&wav, &wav_bytes).unwrap();
        let (_rig_history, rig) = surface.rig(dir.path(), CLIPS);
        // Local media is provisioned by the fixture. The edit only authors
        // the preset and its instrument binding in one publication.
        let source = rig.source();
        let revision = rig.revision();
        let undo = rig.state().lock_inner().undo.applied_level();
        let changes = json!([
            {"op":"insert","dsl":SFZ_DECLARATION},
            {"op":"replace","selector":"clip(line).instrument(voice)",
             "dsl":"- voice | preset: ExternalKeys\n    @0 C4 q\n    @2 [E4 G4] h mf"}
        ]);
        let refused = json!({
            "op":"batch","selector":"project","changes":[
                changes[0], {"op":"remove","selector":"clip(missing)"}
            ]
        });
        let page = surface.invoke(
            &rig,
            "local-preset-base",
            ToolId::ClipQuery,
            json!({"op":"overview","selector":"project","limit":1}),
        );
        let mut refused = refused;
        refused["document_start"] = page["document_start"].clone();
        refused["expected_revision"] = page["revision"].clone();
        refused["expected_content_epoch"] = page["content_epoch"].clone();
        let failure = match surface {
            Surface::Panel => crate::agent_tools::clips::dispatch(
                rig.state(),
                ToolId::ClipEdit,
                &refused,
                "agent",
            )
            .unwrap(),
            _ => rig.call("local-preset-rejected", "clip_edit", refused),
        };
        assert_eq!(failure["ok"], false, "{surface:?} {failure}");
        assert_eq!(rig.source(), source);
        assert_eq!(rig.revision(), revision);
        assert_eq!(rig.state().lock_inner().undo.applied_level(), undo);
        assert_eq!(fs::read_to_string(&rig.binding.project).unwrap(), source);
        assert_eq!(fs::read(&sfz).unwrap(), sfz_bytes);
        assert_eq!(fs::read(&wav).unwrap(), wav_bytes);

        surface.edit(
            &rig,
            "local-preset-commit",
            json!({"op":"batch","selector":"project","changes":changes}),
        );
        assert_eq!(rig.revision(), revision + 1);
        assert_eq!(rig.state().lock_inner().undo.applied_level(), undo + 1);
        let edited = rig.source();
        let outside = tempfile::tempdir().unwrap();
        let escape = outside.path().join("unauthorized.ocp");
        if matches!(surface, Surface::Panel) {
            assert!(matches!(
                ToolId::ProjectSave.metadata().panel,
                crate::tool_registry::Panel::Excluded(_)
            ));
        } else {
            let denied = rig.call(
                "local-preset-save-outside",
                "project_save",
                json!({"path":escape,"expected_revision":rig.revision()}),
            );
            assert_eq!(denied["ok"], false, "{surface:?} {denied}");
            assert_eq!(denied["code"], "unavailable", "{surface:?} {denied}");
            assert!(!escape.exists());
        }
        if !matches!(surface, Surface::Standalone) {
            crate::commands::save_document(None, rig.state(), None).unwrap();
        }
        assert_eq!(fs::read_to_string(&rig.binding.project).unwrap(), edited);
        drop(rig);
        let reopened = Rig::new(dir.path(), true, None);
        assert_eq!(reopened.source(), edited);
        assert_eq!(fs::read(&sfz).unwrap(), sfz_bytes);
        assert_eq!(fs::read(&wav).unwrap(), wav_bytes);
        let inner = reopened.state().lock_inner();
        let document = inner.authored.as_ref().unwrap();
        assert!(document.playback_gap.is_none());
        let project = &document.project;
        assert!(matches!(
            &project.presets[1].source,
            PresetSource::Device { file: Some(path), .. } if path == LOCAL_SFZ
        ));
        let ClipContent::Instrument(score) = &project.clips[0].content else {
            panic!("expected a playable instrument");
        };
        assert_eq!(score.instruments[0].preset, "ExternalKeys");
        assert_eq!(score.instruments[0].events.len(), 2);
        project.lower().unwrap();
    }
}
