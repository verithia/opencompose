use super::*;
use crate::block_source::prepare_project;
use crate::render_cache::streaming_vst2_request;

fn fixture() -> Project {
    oc_dsl::parse(
        r#"@project
@preset base
  source: vst2
  plugin: "test.instrument"
@preset child
  extends: base
@track keys | preset: child, instrument: synth/lead
"#,
    )
    .unwrap()
}

fn text(key: &str, value: &str) -> (String, ParamValue) {
    (key.to_owned(), ParamValue::String(value.to_owned()))
}

/// Materialize bytes through the streaming request without loading a plug-in.
fn bytes(project: &Project, root: Option<&Path>) -> Vec<u8> {
    let preset = &project.presets[1];
    let params =
        crate::preset::builtin_track_params_untrimmed(project, Some(preset), &project.tracks[0]);
    let context = oc_host::PluginStateContext::new(
        oc_host::PluginFormat::Vst2,
        Some("test.instrument"),
        &preset.name,
    );
    streaming_vst2_request(
        Path::new("unused").into(),
        &params,
        &context,
        root,
        48_000,
        4096,
    )
    .unwrap()
    .state
    .unwrap()
}

#[test]
fn relative_vst2_state_is_rooted_once_even_on_rebuild() {
    let mut project = fixture();
    project.presets[0]
        .params
        .push(text("VST2.State-File", "states/keys.bank"));
    assert!(
        prepare_project(&project, None)
            .unwrap_err()
            .contains("saved project directory")
    );
    let root = Path::new("session").join("song");
    let prepared = prepare_project(&project, Some(&root)).unwrap();
    let expected = std::env::current_dir()
        .unwrap()
        .join(&root)
        .join("states/keys.bank");
    let ParamValue::String(file) = &prepared.presets[1].params[0].1 else {
        panic!("expected a file")
    };
    assert!(Path::new(file).is_absolute());
    assert_eq!(Path::new(file), expected);
    let again = prepare_project(&prepared, Some(&root)).unwrap();
    assert_eq!(again.presets[1].params, prepared.presets[1].params);
    assert_eq!(
        project.presets[0].params[0],
        text("VST2.State-File", "states/keys.bank")
    );
    assert!(project.presets[1].params.is_empty());
}

#[test]
fn effective_file_beats_generic_aliases_and_first_same_alias_wins() {
    let mut project = fixture();
    project.presets[0].params = vec![
        text("state_file", "ignored"),
        text("plugin.state.file", "also ignored"),
    ];
    project.tracks[0].engine_params = Some(vec![
        text("vst2_state_file", "voice.bank"),
        text("vst2.state.file", "later"),
    ]);
    assert!(prepare_project(&project, None).is_err());
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("voice.bank"), [0x34, 0x56]).unwrap();
    let prepared = prepare_project(&project, Some(dir.path())).unwrap();
    assert_eq!(prepared.presets[1].params, project.presets[0].params);
    assert_eq!(
        prepared.tracks[0].engine_params.as_ref().unwrap()[1],
        text("vst2.state.file", "later")
    );
    // Neither an absent nor an unrelated second root may alter the prepared bytes.
    assert_eq!(bytes(&prepared, None), [0x34, 0x56]);
    assert_eq!(bytes(&prepared, Some(Path::new("elsewhere"))), [0x34, 0x56]);
    let absolute = prepare_project(&prepared, None).unwrap();
    assert_eq!(bytes(&absolute, None), [0x34, 0x56]);
}

#[test]
fn duplicate_legacy_names_root_the_first_playback_definition() {
    let mut project = fixture();
    project.presets[0].params = vec![text("vst2_state_file", "voice.bank")];
    project.presets.push(project.presets[1].clone());
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("voice.bank"), [0x34, 0x56]).unwrap();
    let prepared = prepare_project(&project, Some(dir.path())).unwrap();
    // The lane takes the first matching preset even for duplicate legacy names.
    assert_eq!(bytes(&prepared, Some(Path::new("elsewhere"))), [0x34, 0x56]);
}

#[test]
fn inline_state_shadows_inherited_files_only_on_its_own_lane() {
    let mut project = fixture();
    project.presets[0].params = vec![
        text("vst2_state_file", "unused.bank"),
        text("state_file", "unused.bin"),
    ];
    project.tracks[0].engine_params = Some(vec![text("state_hex", "0102")]);
    let prepared = prepare_project(&project, None).unwrap();
    assert_eq!(bytes(&prepared, None), [1, 2]);
    let mut other = project.tracks[0].clone();
    other.name = "other".into();
    other.engine_params = None;
    project.tracks.push(other);
    assert!(prepare_project(&project, None).is_err());
}

#[test]
fn standalone_presets_include_all_host_formats_but_skip_unrecognized_suffixes() {
    let mut project = fixture();
    project.tracks.clear();
    project.presets.truncate(1);
    project.presets[0].params = vec![text("vst2_state_file.dll", "ignored.bank")];
    assert!(prepare_project(&project, None).is_ok());
    for source in ["vst2", "vst3", "clap", "lv2", "au"] {
        project.presets[0].source = Some(source.into());
        project.presets[0].params = vec![text(&format!("{source}_state_file"), "voice.bank")];
        assert!(prepare_project(&project, None).is_err(), "{source}");
        let prepared = prepare_project(&project, Some(Path::new("song"))).unwrap();
        let ParamValue::String(file) = &prepared.presets[0].params[0].1 else {
            panic!("expected a file")
        };
        assert_eq!(
            Path::new(file),
            std::env::current_dir()
                .unwrap()
                .join("song")
                .join("voice.bank")
        );
    }
}

#[cfg(windows)]
#[test]
fn windows_absolute_and_drive_relative_state_are_distinct() {
    let mut project = fixture();
    for path in [r"C:\session\voice.bank", r"\\server\share\voice.bank"] {
        project.presets[0].params = vec![text("vst2_state_file", path)];
        let prepared = prepare_project(&project, None).unwrap();
        assert_eq!(prepared.presets[1].params, project.presets[0].params);
    }
    project.presets[0].params = vec![text("vst2_state_file", r"C:voice.bank")];
    assert!(prepare_project(&project, Some(Path::new(r"D:\session"))).is_err());
}

#[test]
fn hosted_state_on_a_pattern_override_uses_the_parent_track_parameters() {
    let mut project = oc_dsl::parse(
        r#"@project
@preset voice
  source: vst2
  plugin: "test.instrument"
  params: {vst2_state_file: "voice.bank"}
@pattern tune | preset: voice
  events:
    @0 C4 w mf
@track keys | instrument: synth/lead
  clip: tune [1:1 - 2:1]
"#,
    )
    .unwrap();
    assert!(prepare_project(&project, None).is_err());
    project.tracks[0].engine_params = Some(vec![text("plugin_state_hex", "aa")]);
    assert!(prepare_project(&project, None).is_ok());
}

#[test]
fn an_imported_vst3_resource_precedes_an_unused_relative_file() {
    let mut project = fixture();
    project.presets[0].source = Some("vst3".into());
    let dir = tempfile::tempdir().unwrap();
    let imported = dir.path().join("voice.preset");
    project.presets[0].params = vec![
        text("vst3_state_file", "ignored.bank"),
        text("serum_file", imported.to_str().unwrap()),
    ];
    assert!(prepare_project(&project, None).is_ok());
}

#[test]
fn imported_vst3_resource_requires_a_root_even_if_no_plain_file_was_declared() {
    let mut project = fixture();
    project.presets[0].source = Some("vst3".into());
    project.presets[0].params = vec![text("state_hex", "0102")];
    project.tracks[0].engine_params = Some(vec![
        text("Serum.File", "voice.preset"),
        text("serum_file", "ignored.preset"),
    ]);
    assert!(prepare_project(&project, None).is_err());
    let root = Path::new("song");
    let prepared = prepare_project(&project, Some(root)).unwrap();
    let params = prepared.tracks[0].engine_params.as_ref().unwrap();
    let ParamValue::String(file) = &params[0].1 else {
        panic!("expected a file")
    };
    assert_eq!(
        Path::new(file),
        std::env::current_dir()
            .unwrap()
            .join(root)
            .join("voice.preset")
    );
    assert_eq!(params[1], text("serum_file", "ignored.preset"));
    assert!(prepare_project(&prepared, None).is_ok());
}
