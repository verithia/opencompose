//! Exercise the CLI warning drains with two lookahead inserts and a direct track.
use std::{fs, path::Path};

// At 8 kHz the inserts delay their returns by 16 frames. The tones peak
// together above full scale, so encoding the float mix also emits a warning.
const TRIO: &str = r#"@project "trio"
  tempo: 120
@preset low | source: builtin, plugin: "builtin.test_tone"
  params: {frequency: 200, amplitude: 0.65}
  effects:
    - limiter: lookahead=2ms
@preset high | source: builtin, plugin: "builtin.test_tone"
  params: {frequency: 1000, amplitude: 0.65}
  effects:
    - limiter: lookahead=2ms
@preset dry | source: builtin, plugin: "builtin.test_tone"
  params: {frequency: 1800, amplitude: 0.65}
@track first
  @clip a [1:1 - 1:2]
    - bass | preset: low
      C3 q
@track second
  @clip b [1:1 - 1:2]
    - pad | preset: high
      E4 q
@track third
  @clip c [1:1 - 1:2]
    - pluck | preset: dry
      G4 q
"#;

fn run(root: &Path, args: &[&str], expected_code: i32) -> String {
    fs::write(root.join("trio.ocp"), TRIO).unwrap();
    let output = crate::ocp()
        .current_dir(root)
        .env("OPENCOMPOSE_CONFIG_DIR", root.join("profile"))
        .env_remove("OCP_SOUNDFONT")
        .env_remove("OCP_RENDER_STAGES")
        .args(args)
        .args(["--sample-rate", "8000", "-o", "out.wav"])
        .output()
        .unwrap();
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert_eq!(output.status.code(), Some(expected_code), "{stderr:?}");
    assert!(
        !stderr
            .split('\n')
            .any(|line| line.contains(char::is_control)),
        "{stderr:?}"
    );
    stderr
}

fn assert_latency(stderr: &str, source: &str, stage: &str) {
    assert!(
        stderr
            .lines()
            .any(|line| line.contains(source) && line.contains(stage) && line.contains("-16")),
        "{stderr:?}"
    );
}

#[test]
fn render_and_bounce_escape_generated_stage_names() {
    let dir = tempfile::tempdir().unwrap();
    let stderr = run(
        dir.path(),
        &["render", "trio.ocp", "--sample-format", "f32"],
        0,
    );
    assert_latency(&stderr, "clip.a.bass", r"\u{1f}stage.0");
    assert_latency(&stderr, "clip.b.pad", r"\u{1f}stage.1");

    let dir = tempfile::tempdir().unwrap();
    let stderr = run(
        dir.path(),
        &[
            "bounce", "trio.ocp", "--track", "first", "--from", "1:1", "--to", "1:2",
        ],
        0,
    );
    assert_latency(&stderr, "clip.a.bass", r"\u{1f}stage.0");
}

#[test]
fn stem_render_reports_latency_even_if_publication_fails() {
    let dir = tempfile::tempdir().unwrap();
    let blocked = dir.path().join("stems");
    fs::write(&blocked, b"occupied").unwrap();
    let stderr = run(dir.path(), &["render", "trio.ocp", "--stems", "stems"], 1);
    assert_latency(&stderr, "clip.a.bass", r"\u{1f}stage.0");
    assert_eq!(fs::read(blocked).unwrap(), b"occupied");
    assert!(!dir.path().join("out.wav").exists());
}

fn samples(path: &Path) -> Vec<f32> {
    let mut wav = hound::WavReader::open(path).unwrap();
    assert_eq!(wav.spec().channels, 2);
    assert_eq!(wav.spec().sample_rate, 8000);
    wav.samples().map(Result::unwrap).collect()
}

#[test]
fn stem_export_escapes_encoder_paths_and_preserves_the_three_mix_contributors() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let folder = if cfg!(unix) {
        "set\x1b[31m\nmore/stems"
    } else {
        "set/stems"
    };
    let stderr = run(
        root,
        &[
            "render",
            "trio.ocp",
            "--stems",
            folder,
            "--sample-format",
            "f32",
        ],
        0,
    );
    assert_latency(&stderr, "clip.a.bass", r"\u{1f}stage.0");
    assert!(stderr.contains("trio-mix.wav"), "{stderr:?}");
    if cfg!(unix) {
        assert!(stderr.contains(r"set\u{1b}[31m\nmore"), "{stderr:?}");
    }

    let stems = root.join(folder);
    let manifest: serde_json::Value =
        serde_json::from_slice(&fs::read(stems.join("stems.json")).unwrap()).unwrap();
    assert_eq!(manifest["dithered"], false);
    let entries = manifest["stems"].as_array().unwrap();
    assert_eq!(entries.len(), 5);
    let mix = samples(&root.join("out.wav"));
    assert_eq!(mix, samples(&stems.join("trio-mix.wav")));
    let mut sum = vec![0.0; mix.len()];
    for (name, role, output, contributes, file) in [
        (
            "clip.a.bass",
            "track",
            "\x1fstage.0",
            false,
            "trio-clip-a-bass.wav",
        ),
        (
            "clip.b.pad",
            "track",
            "\x1fstage.1",
            false,
            "trio-clip-b-pad.wav",
        ),
        (
            "clip.c.pluck",
            "track",
            "master",
            true,
            "trio-clip-c-pluck.wav",
        ),
        ("\x1fstage.0", "bus", "master", true, "trio-bus-stage-0.wav"),
        ("\x1fstage.1", "bus", "master", true, "trio-bus-stage-1.wav"),
    ] {
        let entry = entries.iter().find(|s| s["name"] == name).unwrap();
        assert_eq!(entry["role"], role);
        assert_eq!(entry["output"], output);
        assert_eq!(entry["mix_sum_member"], contributes);
        assert_eq!(entry["file"], file);
        let pcm = samples(&stems.join(file));
        assert_eq!(pcm.len(), mix.len());
        assert!(pcm.iter().any(|value| value.abs() > 0.01), "{name:?}");
        if contributes {
            assert!(pcm[..32].iter().all(|value| *value == 0.0));
            for (sample, value) in sum.iter_mut().zip(pcm) {
                *sample += value;
            }
        }
    }
    assert!(
        mix.iter()
            .zip(sum)
            .all(|(sample, total)| (sample - total).abs() < 1e-6)
    );
}
