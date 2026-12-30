use super::*;
use oc_host::{PluginFormat, encode_plugin_state, encode_plugin_state_versioned};
use std::fmt::Write;

const INSTRUMENT: &str = "org.example.voice";
const INSERT: &str = "org.example.insert";
const SOURCE: &str = "source/hosted.ocp";

fn provision(root: &Path, params_and_effects: &str) -> PathBuf {
    let source = root.join("source");
    fs::create_dir_all(&source).unwrap();
    fs::write(
        root.join(SOURCE),
        format!("@preset Hosted | source: clap, plugin: \"{INSTRUMENT}\"\n{params_and_effects}"),
    )
    .unwrap();
    source
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().fold(String::new(), |mut result, byte| {
        write!(result, "{byte:02x}").unwrap();
        result
    })
}

fn copied_preset(copy: &PreparedCopy) -> PresetDefinition {
    let [DeclarationChange::Insert { dsl, .. }] = copy.changes.as_slice() else {
        panic!("Expected one preset insertion.");
    };
    authored::parse(dsl).unwrap().presets[0].as_ref().clone()
}

fn text<'a>(params: &'a [(oc_dsl::address::ParameterIdentity, Value)], key: &str) -> &'a str {
    params
        .iter()
        .find_map(|(param, value)| match value {
            Value::Text(value) if param.canonical_text() == key => Some(value.as_str()),
            _ => None,
        })
        .unwrap()
}

#[test]
fn copies_hosted_state_files_and_preserves_inline_state_in_each_chain() {
    with_projects(|root, document, media, inner| {
        let voice = encode_plugin_state(PluginFormat::Clap, INSTRUMENT, b"voice state");
        let voice_hex = hex(&voice);
        let insert = encode_plugin_state(PluginFormat::Vst3, INSERT, b"insert state");
        let source = provision(
            root,
            &format!(
                r#"  params: {{clap_state_file: "voice.bin", state_hex: "{voice_hex}"}}
  effects:
    - plugin("vst3.{INSERT}"): plugin_state_file="insert.bin"
    out(2):
      - plugin("vst3.{INSERT}"): vst3_state_hex="12 FF"
"#
            ),
        );
        fs::write(source.join("voice.bin"), &voice).unwrap();
        fs::write(source.join("insert.bin"), &insert).unwrap();

        let dry = prepare_copy(
            root,
            document,
            media,
            SOURCE,
            "Hosted",
            true,
            CopyOptions::default(),
        )
        .unwrap();
        assert!(dry.plugin_dependencies_unverified);
        assert_eq!(dry.asset_count, 2);
        assert!(dry.media.is_none());
        assert!(!root.join("media").exists());

        let copy = prepare_copy(
            root,
            document,
            media,
            SOURCE,
            "Hosted",
            false,
            CopyOptions::default(),
        )
        .unwrap();
        assert!(copy.plugin_dependencies_unverified);
        assert_eq!(copy.asset_count, 2);
        let preset = copied_preset(&copy);
        let voice_path = text(&preset.params, "clap_state_file");
        assert_eq!(text(&preset.params, "state_hex"), voice_hex);
        let insert_path = text(&preset.effects[0].chain[0].attributes, "plugin_state_file");
        assert_eq!(
            text(&preset.effects[1].chain[0].attributes, "vst3_state_hex"),
            "12 FF"
        );
        assert!(voice_path.starts_with("media/preset-copy-"));
        assert!(insert_path.starts_with("media/preset-copy-"));
        let staged = copy.media.unwrap();
        staged.check_publication(inner).unwrap();
        fs::remove_dir_all(source).unwrap();
        assert_eq!(fs::read(root.join(voice_path)).unwrap(), voice);
        assert_eq!(fs::read(root.join(insert_path)).unwrap(), insert);
        drop(staged);
        assert!(!root.join("media").exists());
        assert_eq!(inner.dsl_source.as_str(), DESTINATION);
    });
}

#[test]
fn invalid_or_unsupported_hosted_state_leaves_the_document_and_package_unchanged() {
    with_projects(|root, document, media, inner| {
        let params = "  params: {state_file: \"voice.bin\"}\n";
        let source = provision(root, params);
        let voice = encode_plugin_state(PluginFormat::Clap, INSTRUMENT, b"voice state");
        let mut broken = voice.clone();
        *broken.last_mut().unwrap() ^= 0xff;
        let assert_refusal = |code| {
            for dry_run in [false, true] {
                let failure = prepare_copy(
                    root,
                    document,
                    media,
                    SOURCE,
                    "Hosted",
                    dry_run,
                    CopyOptions::default(),
                )
                .err()
                .unwrap();
                assert_eq!(failure.code, code);
                assert!(!root.join("media").exists());
                assert_eq!(inner.dsl_source.as_str(), DESTINATION);
            }
        };
        assert_refusal("clip.external_asset");
        for bytes in [
            broken,
            encode_plugin_state(PluginFormat::Clap, "org.other.voice", b"state"),
            encode_plugin_state(PluginFormat::Vst3, INSTRUMENT, b"state"),
            encode_plugin_state_versioned(
                PluginFormat::Clap,
                INSTRUMENT,
                oc_host::supported_plugin_state_version() + 1,
                b"state",
            ),
            b"OCPSTATE\x01".to_vec(),
            b"OCPSTATE\x02opaque".to_vec(),
            Vec::new(),
        ] {
            fs::write(source.join("voice.bin"), bytes).unwrap();
            assert_refusal("clip.external_plugin_state");
        }
        fs::File::create(source.join("voice.bin"))
            .unwrap()
            .set_len(oc_host::plugin_state_io::MAX_PLUGIN_STATE_BYTES as u64 + 1)
            .unwrap();
        assert_refusal("clip.external_asset");
        fs::write(source.join("voice.bin"), voice).unwrap();
        for (line, code) in [
            (
                "    - plugin(\"vst3.org.example.insert\"): state_hex=\"💥\"",
                "clip.external_plugin_state",
            ),
            (
                "    - plugin(\"vst3.org.example.insert\"): clap_state_hex=\"12 FF\"",
                "clip.external_plugin_state",
            ),
            (
                "    - plugin(\"org.example.insert\"): state_hex=\"12 FF\"",
                "clip.external_asset_unsupported",
            ),
            (
                "    - plugin(\"vst3.org.example.insert\"): serum_file=\"patch\"",
                "clip.external_asset_unsupported",
            ),
            (
                "    - plugin(\"vst3./outside/insert.vst3\"):",
                "clip.external_asset_unsupported",
            ),
            (
                "    - plugin(\"vst3.org.example.insert\"): state_file=\"../secret.bin\"",
                "clip.external_asset",
            ),
        ] {
            provision(root, &format!("{params}  effects:\n{line}\n"));
            assert_refusal(code);
        }
    });
}

#[cfg(unix)]
#[test]
fn state_sidecars_cannot_follow_a_symlink_outside_the_workspace() {
    use std::os::unix::fs::symlink;

    with_projects(|root, document, media, _| {
        let isolated = tempfile::tempdir().unwrap();
        let outside = isolated.path().join("outside.bin");
        let bytes = encode_plugin_state(PluginFormat::Clap, INSTRUMENT, b"outside state");
        fs::write(&outside, bytes).unwrap();
        let source = provision(root, "  params: {state_file: \"voice.bin\"}\n");
        symlink(outside, source.join("voice.bin")).unwrap();
        let failure = prepare_copy(
            root,
            document,
            media,
            SOURCE,
            "Hosted",
            false,
            CopyOptions::default(),
        )
        .err()
        .unwrap();
        assert_eq!(failure.code, "clip.external_asset");
        assert!(!root.join("media").exists());
    });
}
