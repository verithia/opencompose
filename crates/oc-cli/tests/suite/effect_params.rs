//! `ocp validate` refuses an effect value the renderer refuses.

use std::path::PathBuf;

fn temp_dir(name: &str) -> PathBuf {
    oc_test_support::temp_dir("opencompose-cli-effect", name)
}

fn run(args: &[&str]) -> std::process::Output {
    crate::ocp().args(args).output().unwrap()
}

/// The value a capability run wrote (`eq: high_gain=+2dB@8kHz`) is a retired
/// shorthand's shape on a current control. Validation and render must both
/// refuse it, and the message must name the value and one spelling the device
/// accepts.
#[test]
fn validate_and_render_both_refuse_a_typed_effect_value_and_name_it() {
    let dir = temp_dir("typed-value");
    let project = dir.join("project.ocp");
    let fixture = r#"@project "Typed effect"
  tempo: 120
@track lead | instrument: synth/melody
  effects:
    - eq: high_gain=+2dB@8kHz
  @phrase riff [1:1 - 2:1]
    C4 q mf
"#;
    let score = oc_dsl::parse(fixture).unwrap();
    let refusals = oc_engine::graph::validate_effect_parameters(&score, 48000, Some(&dir));
    let stderr = refusals.join("\n");
    std::fs::write(&project, crate::snapshot(fixture)).unwrap();

    assert!(stderr.contains("high_gain=+2dB@8kHz"), "{stderr}");
    assert!(stderr.contains("high_gain=0dB"), "{stderr}");

    let output = dir.join("out.wav");
    let rendered = run(&[
        "render",
        project.to_str().unwrap(),
        "--output",
        output.to_str().unwrap(),
        "--sample-rate",
        "48000",
    ]);
    assert!(!rendered.status.success());
    let stderr = String::from_utf8_lossy(&rendered.stderr);
    assert!(stderr.contains("high_gain=+2dB@8kHz"), "{stderr}");
    assert!(stderr.contains("high_gain=0dB"), "{stderr}");
    assert!(!output.exists());
    let authored = r#"@preset piano
  source: builtin
  plugin: "builtin.open_synth"
  effects:
    - eq: high_gain=+2dB@8kHz
@track lead
  @clip riff [1:1 - 2:1]
    - keys | preset: piano
      C4 q mf
"#;
    std::fs::write(&project, authored).unwrap();
    let document = oc_dsl::authored::parse(authored).unwrap();
    let gap = document.lower().unwrap_err();
    assert!(
        matches!(
            gap,
            oc_dsl::authored::lowering::LowerError::NotYetPlayable {
                form: oc_dsl::error::PlaybackGap::ParameterValue,
                ..
            }
        ),
        "{gap:?}"
    );
    std::fs::write(&output, b"existing output").unwrap();
    for args in [
        &["validate", project.to_str().unwrap()][..],
        &[
            "render",
            project.to_str().unwrap(),
            "--output",
            output.to_str().unwrap(),
        ],
    ] {
        let refused = run(args);
        let error = String::from_utf8_lossy(&refused.stderr);
        assert!(!refused.status.success());
        assert!(error.contains(&gap.to_string()), "{error}");
        assert_eq!(std::fs::read(&output).unwrap(), b"existing output");
    }
    std::fs::write(&project, authored.replace("+2dB@8kHz", "0dB")).unwrap();
    let valid = run(&["validate", project.to_str().unwrap()]);
    assert!(
        valid.status.success(),
        "{}",
        String::from_utf8_lossy(&valid.stderr)
    );
    let _ = std::fs::remove_dir_all(dir);
}
