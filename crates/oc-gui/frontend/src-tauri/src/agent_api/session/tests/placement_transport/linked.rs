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

#[test]
fn agent_copied_preset_resolves_all_regions_after_the_original_is_gone() {
    for surface in [Surface::Standalone, Surface::Attached, Surface::Panel] {
        let dir = tempfile::tempdir().unwrap();
        let library = dir.path().join("library");
        fs::create_dir_all(library.join("tones")).unwrap();
        fs::write(
            library.join("keys.ocp"),
            r#"@ocp "0.1.0"
@preset Borrowed | source: sample, file: "keys.sfz"
"#,
        )
        .unwrap();
        fs::write(library.join("keys.sfz"),
            "<control> default_path=tones/\n<region> sample=first.wav key=60\n<region> sample=second.wav key=62\n").unwrap();
        let wav = [0.125, 0.25]
            .map(|level| oc_engine::wav::mono_wav_bytes(&vec![level; 480], 48000).unwrap());
        fs::write(library.join("tones/first.wav"), &wav[0]).unwrap();
        fs::write(library.join("tones/second.wav"), &wav[1]).unwrap();
        let (_history, rig) = surface.rig(dir.path(), CLIPS);
        let original = rig.source();
        let reply = surface.edit(
            &rig,
            "copy-keys",
            json!({
                "op":"batch","selector":"project","changes":[
                    {"op":"copy_preset","source_project":"library/keys.ocp","preset":"Borrowed"}
                ]
            }),
        );
        let edited = rig.source();
        assert!(!edited.contains("library/"));
        assert_eq!(
            reply["copied_preset"],
            json!({"name":"Borrowed","asset_count":3})
        );
        assert_eq!(rig.state().lock_inner().undo.applied_level(), 1);
        fs::remove_dir_all(library).unwrap();
        surface.invoke(
            &rig,
            "undo-copy",
            ToolId::Undo,
            json!({"expected_revision":rig.revision()}),
        );
        assert_eq!(rig.source(), original);
        surface.invoke(
            &rig,
            "redo-copy",
            ToolId::Redo,
            json!({"expected_revision":rig.revision()}),
        );
        assert_eq!(rig.source(), edited);
        if !matches!(surface, Surface::Standalone) {
            crate::commands::save_document(None, rig.state(), None).unwrap();
        }
        drop(rig);
        let reopened = Rig::new(dir.path(), true, None);
        assert_eq!(reopened.source(), edited);
        let inner = reopened.state().lock_inner();
        let presets = &inner.authored.as_ref().unwrap().project.presets;
        let preset = presets.iter().find(|p| p.name == "Borrowed").unwrap();
        let PresetSource::Device {
            file: Some(path), ..
        } = &preset.source
        else {
            panic!("expected sampler")
        };
        assert!(std::path::Path::new(path).is_relative());
        let patch = oc_synth::sampler::patch_from_sfz_file(&dir.path().join(path), &[]).unwrap();
        assert_eq!(patch.regions.len(), 2);
        for (region, bytes) in patch.regions.iter().zip(wav) {
            assert_eq!(fs::read(&region.sample).unwrap(), bytes);
        }
    }
}

#[test]
fn copying_a_preset_requires_edits_and_a_dry_run_creates_no_media() {
    for writable in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let _history = journal::test_root(dir.path().join("history"));
        fs::write(dir.path().join("Two voices Ω.ocp"), CLIPS).unwrap();
        fs::write(
            dir.path().join("other.ocp"),
            r#"@ocp "0.1.0"
@preset Sound | source: sample, file: "click.wav"
"#,
        )
        .unwrap();
        fs::write(
            dir.path().join("click.wav"),
            oc_engine::wav::mono_wav_bytes(&[0.0; 96], 48000).unwrap(),
        )
        .unwrap();
        let mut rig = Rig::new(dir.path(), true, None);
        rig.host.edits = writable;
        let base = Surface::Standalone.invoke(
            &rig,
            "base",
            ToolId::ClipQuery,
            json!({"op":"overview","selector":"project"}),
        );
        let response = rig.call(
            "attempt-copy",
            "edit",
            json!({
                "op":"batch","selector":"project","document_start":base["document_start"],
                "expected_revision":base["revision"],"expected_content_epoch":base["content_epoch"],
                "changes":[{"op":"copy_preset","source_project":"other.ocp","preset":"Sound"}],
                "dry_run":writable
            }),
        );
        assert_eq!(response["ok"], writable, "{response}");
        if writable {
            assert_eq!(
                response["result"]["copied_preset"]["asset_count"], 1,
                "{response}"
            );
        }
        assert_eq!(rig.source(), CLIPS);
        assert_eq!(rig.state().lock_inner().undo.applied_level(), 0);
        assert!(!dir.path().join("media").exists());
    }
}

#[test]
fn copying_hosted_state_reports_unverified_dependencies_without_loading_the_plugin() {
    for surface in [Surface::Standalone, Surface::Attached, Surface::Panel] {
        let dir = tempfile::tempdir().unwrap();
        let library = dir.path().join("library");
        fs::create_dir(&library).unwrap();
        let state = oc_host::encode_plugin_state(
            oc_host::PluginFormat::Clap,
            "org.example.voice",
            b"voice state",
        );
        fs::write(library.join("voice.bin"), &state).unwrap();
        fs::write(
            library.join("voice.ocp"),
            r#"@ocp "0.1.0"
@preset Hosted | source: clap, plugin: "org.example.voice"
  params: {clap_state_file: "voice.bin"}
"#,
        )
        .unwrap();
        let (_history, rig) = surface.rig(dir.path(), CLIPS);
        for dry in [true, false] {
            let reply = surface.edit(
                &rig,
                if dry { "check-hosted" } else { "copy-hosted" },
                json!({
                    "op":"batch","selector":"project","dry_run":dry,"changes":[
                        {"op":"copy_preset","source_project":"library/voice.ocp","preset":"Hosted"}
                    ]
                }),
            );
            assert_eq!(
                reply["copied_preset"],
                json!({"name":"Hosted","asset_count":1,"plugin_dependencies_unverified":true})
            );
            if dry {
                assert_eq!(rig.source(), CLIPS);
                assert!(!dir.path().join("media").exists());
            }
        }
        fs::remove_dir_all(library).unwrap();
        let edited = rig.source();
        let (_, suffix) = edited.split_once("clap_state_file:").unwrap();
        let relative = suffix.split('"').nth(1).unwrap();
        assert!(std::path::Path::new(relative).is_relative());
        assert_eq!(fs::read(dir.path().join(relative)).unwrap(), state);
    }
}
