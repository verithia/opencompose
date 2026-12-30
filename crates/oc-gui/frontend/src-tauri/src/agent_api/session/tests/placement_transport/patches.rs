//! Compare the stored patch and lowered preset after equivalent desktop and DSL edits.
use super::*;
use crate::{commands, state::clip_document::Candidate};
use oc_dsl::authored;

const LEAD: &str = r#"@preset lead | source: builtin, plugin: "builtin.open_synth"
  params: {filter.cutoff: 2000Hz, osc.a.unison: 4}"#;
const BANK: &str = r#"@preset keys | source: soundfont, program: 1, file: "first.sf3""#;
const LINE: &str = r#"@clip line | length: 1q
  - voice | preset: lead
    @0q C4 q"#;
const ARRANGEMENT: &str = r#"@clip keys_line | length: 1q
  - keys | preset: keys
    @0q E4 q
@track Lead
  clip: line [0q - 1q]
@track Keys
  clip: keys_line [0q - 1q]
"#;

#[test]
fn preset_parameter_units_program_and_file_agree_with_scoped_source_edits() {
    for surface in Surface::ALL {
        let dir = tempfile::tempdir().unwrap();
        fs::copy(
            concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/resources/soundfonts/FluidR3Mono_GM.sf3"
            ),
            dir.path().join("first.sf3"),
        )
        .unwrap();
        write_test_font(&dir.path().join("second.sf2"));

        let source = |lead: &str, bank: &str| {
            format!("@ocp \"0.1.0\"\n{lead}\n{bank}\n{LINE}\n{ARRANGEMENT}")
        };
        let original = authored::serialize(&authored::parse(&source(LEAD, BANK)).unwrap());
        let (_rig_history, rig) = surface.rig(dir.path(), &original);
        let before = rig.revision();
        let ids: Vec<_> = rig
            .state()
            .lock_inner()
            .authored
            .as_ref()
            .unwrap()
            .project
            .presets
            .iter()
            .map(|preset| preset.id)
            .collect();
        let new_lead = LEAD.replace("2000Hz, osc.a.unison: 4", "4500Hz");
        let new_program = BANK.replace("program: 1", "program: 0");
        let new_file = new_program.replace("first.sf3", "second.sf2");
        for (index, (name, action, declaration, expected)) in [
            ("lead", json!({"kind":"set_params", "params":[["filter.cutoff","4.5kHz"], ["osc.a.unison",null]]}),
                new_lead.as_str(), source(&new_lead, BANK)),
            ("keys", json!({"kind":"set_program","program":0}), new_program.as_str(),
                source(&new_lead, &new_program)),
            ("keys", json!({"kind":"set_file","file":"second.sf2"}), new_file.as_str(),
                source(&new_lead, &new_file)),
        ].into_iter().enumerate() {
            if matches!(surface, Surface::Desktop) {
                let base = commands::DocumentBase::capture(&rig.state().lock_inner());
                let request = serde_json::from_value(json!({
                    "base":base, "preset_name":name, "action":action
                })).unwrap();
                tauri::async_runtime::block_on(commands::clip_edit_preset(
                    request, rig.app.state::<AppState>(),
                )).unwrap();
            } else {
                let reply = surface.edit(&rig, &format!("preset-{index}"), json!({
                    "op":"batch", "selector":"project", "changes":[{
                        "op":"replace", "selector":format!("preset({name})"), "dsl":declaration
                    }]
                }));
                assert_eq!(reply["declaration_count"], 1, "{surface:?} {reply}");
            }

            let expected = Candidate::parse(expected).unwrap();
            let inner = rig.state().lock_inner();
            let actual = inner.authored.as_ref().unwrap();
            assert_eq!(inner.revision, before + index as u64 + 1, "{surface:?}");
            assert!(actual.playback_gap.is_none(), "{surface:?} {:?}", actual.playback_gap);
            assert_eq!(inner.project.presets, expected.prepared_score().presets, "{surface:?}");
            assert_eq!(authored::serialize(&actual.project), authored::serialize(&expected.document.project), "{surface:?}");
            assert_eq!(actual.project.presets.iter().map(|preset| preset.id).collect::<Vec<_>>(), ids);
        }
    }
}

fn write_test_font(path: &std::path::Path) {
    fs::write(
        path,
        include_bytes!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../../oc-engine/tests/fixtures/minimal-test.sf2"
        )),
    )
    .unwrap();
}

#[test]
fn adding_an_advertised_soundfont_program_agrees_with_a_scoped_dsl_batch() {
    let arrangement = "@track Lead\n  clip: line [0q - 1q]\n";
    let original = format!("@ocp \"0.1.0\"\n{LEAD}\n{LINE}\n{arrangement}");
    let preset = "@preset TestPreset | source: soundfont, program: 0";
    let clip = format!("{LINE}\n  - TestPreset | preset: TestPreset");
    let expected = format!("@ocp \"0.1.0\"\n{LEAD}\n{preset}\n{clip}\n{arrangement}");
    let expected = Candidate::parse(expected).unwrap();

    for surface in Surface::ALL {
        let dir = tempfile::tempdir().unwrap();
        let font = dir.path().join("test.sf2");
        write_test_font(&font);
        let (_rig_history, rig) = surface.rig(dir.path(), &original);
        let revision = rig.revision();
        let (base, clip_id, placement_id) = {
            let inner = rig.state().lock_inner();
            let document = inner.authored.as_ref().unwrap();
            (
                commands::DocumentBase::capture(&inner),
                document.project.clips[0].id,
                document.project.tracks[0].placements[0].id,
            )
        };
        let request = || {
            serde_json::from_value(json!({
                "base":base, "clip_id":clip_id, "scope":"definition",
                "source":{"kind":"soundfont","program":0}
            }))
            .unwrap()
        };
        if matches!(surface, Surface::Desktop) {
            rig.state().lock_inner().audio.soundfont_path = None;
            let missing = tauri::async_runtime::block_on(commands::clip_add_instrument(
                request(),
                rig.app.state::<AppState>(),
            ))
            .unwrap_err();
            assert_eq!(missing.code, "clip.instrument");
            assert_eq!(rig.revision(), revision);
            assert_eq!(rig.source(), original);
        }
        rig.state().lock_inner().audio.soundfont_path = Some(font);
        if matches!(surface, Surface::Desktop) {
            let sources = tauri::async_runtime::block_on(commands::clip_instrument_sources(
                rig.app.state::<AppState>(),
            ))
            .unwrap();
            assert_eq!(
                json!(sources)["programs"],
                json!([{"program":0,"name":"TestPreset"}])
            );
            tauri::async_runtime::block_on(commands::clip_add_instrument(
                request(),
                rig.app.state::<AppState>(),
            ))
            .unwrap();
        } else {
            let reply = surface.edit(
                &rig,
                "add-font",
                json!({
                    "op":"batch", "selector":"project", "changes":[
                        {"op":"insert","dsl":preset},
                        {"op":"replace","selector":"clip(line)","dsl":clip}
                    ]
                }),
            );
            assert_eq!(reply["declaration_count"], 2, "{surface:?} {reply}");
        }
        let inner = rig.state().lock_inner();
        let actual = inner.authored.as_ref().unwrap();
        assert_eq!(inner.revision, revision + 1, "{surface:?}");
        assert_eq!(inner.undo.applied_level(), 1, "{surface:?}");
        assert_eq!(actual.project.clips[0].id, clip_id, "{surface:?}");
        assert!(
            actual.playback_gap.is_none(),
            "{surface:?} {:?}",
            actual.playback_gap
        );
        assert_eq!(actual.project.tracks[0].placements[0].id, placement_id);
        let parsed_id = expected.document.project.tracks[0].placements[0].id;
        let mut lowered = expected.prepared_score().presets.clone();
        for entry in ["voice", "TestPreset"] {
            let key = authored::lowering::performance_key("line", entry, parsed_id);
            let preset = lowered
                .iter_mut()
                .find(|preset| preset.name == key)
                .unwrap();
            preset.name = authored::lowering::performance_key("line", entry, placement_id);
        }
        assert_eq!(inner.project.presets, lowered, "{surface:?}");
        assert_eq!(
            authored::serialize(&actual.project),
            authored::serialize(&expected.document.project),
            "{surface:?}"
        );
    }
}
