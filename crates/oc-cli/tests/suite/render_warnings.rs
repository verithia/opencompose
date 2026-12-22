//! Exercise the CLI warning drains with two lookahead inserts and a direct track.
use std::{fs, path::Path};

// At 8 kHz the inserts delay their returns by 16 frames. The tones peak
// together above full scale, so encoding the float mix also emits a warning.
const TRIO: &str = r#"@project "trio🎹\u2028🎶"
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
@track "first🎹\u2029🎶"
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

const USER_BUS_LATENCY: &str = r#"@project "trio🎹\u2028🎶"
  tempo: 120
@preset low | source: builtin, plugin: "builtin.test_tone"
  params: {frequency: 200, amplitude: 0.65}
@bus glue
  effects:
    - limiter: lookahead=2ms
@track "first🎹\u2029🎶"
  @clip a [1:1 - 1:2]
    - bass | preset: low, routes: [glue]
      C3 q
"#;

const INPUT: &str = "in\u{2028}.ocp";
const OUTPUT: &str = "out\u{2029}.wav";

fn run_with(root: &Path, source: &str, args: &[&str], expected_code: i32) -> String {
    fs::write(root.join(INPUT), source).unwrap();
    let output = crate::ocp()
        .current_dir(root)
        .env("OPENCOMPOSE_CONFIG_DIR", root.join("profile"))
        .env_remove("OCP_SOUNDFONT")
        .env_remove("OCP_RENDER_STAGES")
        .args(args)
        .args(["--sample-rate", "8000", "-o", OUTPUT])
        .output()
        .unwrap();
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert_eq!(output.status.code(), Some(expected_code), "{stderr:?}");
    let stdout = String::from_utf8(output.stdout).unwrap();
    for text in [&stdout, &stderr] {
        assert!(
            !text
                .chars()
                .any(|ch| ch != '\n' && (ch.is_control() || matches!(ch, '\u{2028}' | '\u{2029}'))),
            "{text:?}"
        );
    }
    if args[0] == "render" {
        assert!(stdout.contains(r"in\u{2028}.ocp"), "{stdout:?}");
        assert!(stdout.contains(r"trio🎹\u{2028}🎶"), "{stdout:?}");
        let count = if expected_code == 0 { 2 } else { 1 };
        assert_eq!(
            stdout.matches(r"out\u{2029}.wav").count(),
            count,
            "{stdout:?}"
        );
    } else {
        assert!(stdout.contains(r"first🎹\u{2029}🎶"), "{stdout:?}");
        assert!(stdout.contains(r"out\u{2029}.wav"), "{stdout:?}");
    }
    if cfg!(unix) && expected_code == 0 && args.contains(&"--stems") {
        assert!(stdout.contains(r"set\u{1b}[31m\nmore"), "{stdout:?}");
    }
    stderr
}

fn run(root: &Path, args: &[&str], expected_code: i32) -> String {
    run_with(root, TRIO, args, expected_code)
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
    // Internal lowered stage buses for preset inserts do not emit spurious
    // latency warnings; parallel paths align at the master reference.
    let dir = tempfile::tempdir().unwrap();
    let stderr = run(dir.path(), &["render", INPUT, "--sample-format", "f32"], 0);
    assert!(
        !stderr.contains("latency compensation"),
        "internal stage buses must not emit latency warnings: {stderr:?}"
    );

    let dir = tempfile::tempdir().unwrap();
    let stderr = run_with(
        dir.path(),
        USER_BUS_LATENCY,
        &["render", INPUT, "--sample-format", "f32"],
        0,
    );
    assert_latency(&stderr, "clip.a.bass", "glue");

    let dir = tempfile::tempdir().unwrap();
    let stderr = run_with(
        dir.path(),
        USER_BUS_LATENCY,
        &[
            "bounce",
            INPUT,
            "--track",
            "first🎹\u{2029}🎶",
            "--from",
            "1:1",
            "--to",
            "1:2",
        ],
        0,
    );
    assert_latency(&stderr, "clip.a.bass", "glue");
}

#[test]
fn stem_render_reports_latency_even_if_publication_fails() {
    let dir = tempfile::tempdir().unwrap();
    let blocked = dir.path().join("stems");
    fs::write(&blocked, b"occupied").unwrap();
    let stderr = run_with(
        dir.path(),
        USER_BUS_LATENCY,
        &["render", INPUT, "--stems", "stems"],
        1,
    );
    assert_latency(&stderr, "clip.a.bass", "glue");
    assert_eq!(fs::read(blocked).unwrap(), b"occupied");
    assert!(!dir.path().join(OUTPUT).exists());
}

fn samples(path: &Path) -> Vec<f32> {
    let mut wav = hound::WavReader::open(path).unwrap();
    assert_eq!(wav.spec().channels, 2);
    assert_eq!(wav.spec().sample_rate, 8000);
    wav.samples().map(Result::unwrap).collect()
}

#[test]
fn repeated_disconnected_inserts_share_a_selectable_bus_stem_and_stay_out_of_the_mix() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    fs::write(
        root.join("song.ocp"),
        r#"@project "Bus tap"
  tempo: 120
@preset tone | source: builtin, plugin: "builtin.test_tone"
  params: {frequency: 200, amplitude: 0.25}
  effects:
    - limiter: lookahead=2ms
@clip a
  - first | preset: tone, routes: []
    C4 q
@track row
  clip: a [0q - 1q]
  @clip b [1q - 2q]
    - second | preset: tone
      E4 q
  clip: a [2q - 3q]
"#,
    )
    .unwrap();
    let output = crate::ocp()
        .current_dir(root)
        .env("OPENCOMPOSE_CONFIG_DIR", root.join("profile"))
        .env_remove("OCP_SOUNDFONT")
        .args([
            "render",
            "song.ocp",
            "--stems",
            "buses",
            "--no-track-stems",
            "--stem-bus",
            "\x1fstage.0",
            "--sample-rate",
            "8000",
            "--sample-format",
            "f32",
            "-o",
            "mix.wav",
        ])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stems = root.join("buses");
    let manifest: serde_json::Value =
        serde_json::from_slice(&fs::read(stems.join("stems.json")).unwrap()).unwrap();
    let entries = manifest["stems"].as_array().unwrap();
    assert_eq!(entries.len(), 1);
    let first = entries
        .iter()
        .find(|entry| entry["name"] == "\x1fstage.0")
        .unwrap();
    assert_eq!(first["role"], "bus");
    assert_eq!(first["file"], "bus-tap-bus-stage-0.wav");
    assert_eq!(first["mix_sum_member"], false);
    let tap = samples(&stems.join(first["file"].as_str().unwrap()));
    let mix = samples(&root.join("mix.wav"));
    // Stereo at 8 kHz, well inside each half-second gate.
    assert!(tap[1600..6400].iter().any(|v| v.abs() > 0.01));
    assert!(tap[9600..14400].iter().all(|v| v.abs() < 1e-6));
    assert!(mix[1600..6400].iter().all(|v| v.abs() < 1e-6));
    assert!(mix[9600..14400].iter().any(|v| v.abs() > 0.01));
    assert!(tap[17600..22400].iter().any(|v| v.abs() > 0.01));
    assert!(mix[17600..22400].iter().all(|v| v.abs() < 1e-6));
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
        &["render", INPUT, "--stems", folder, "--sample-format", "f32"],
        0,
    );
    assert!(
        !stderr.contains("latency compensation"),
        "internal stage buses must not emit latency warnings: {stderr:?}"
    );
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
    let mix = samples(&root.join(OUTPUT));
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

fn check_legacy_shorthand(args: &[&str]) {
    let mut project = oc_dsl::parse(
        r#"@project
  tempo: 120
@preset tone
  source: builtin
  plugin: "builtin.test_tone"
@track lead | preset: tone, instrument: synth/lead_square
  effects:
    - reverb: type=hall
  @phrase note [1:1 - 1:2]
    C4 q mf
"#,
    )
    .unwrap();
    project.tracks[0].effects[0].params[0].1 =
        oc_dsl::ast::ParamValue::String("🎹\u{2028}room\r\n\x1b[31m".into());
    let dir = tempfile::tempdir().unwrap();
    fs::write(
        dir.path().join("tone.ocpc"),
        oc_dsl::diff::compressed::encode_project(&project).unwrap(),
    )
    .unwrap();
    let output = crate::ocp()
        .current_dir(dir.path())
        .env("OPENCOMPOSE_CONFIG_DIR", dir.path().join("profile"))
        .env_remove("OCP_SOUNDFONT")
        .args(args)
        .args(["--sample-rate", "8000", "-o", "tone.wav"])
        .output()
        .unwrap();
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert!(output.status.success(), "{stderr:?}");
    assert!(
        stderr.contains(r"type=🎹\u{2028}room\r\n\u{1b}[31m"),
        "{stderr:?}"
    );
    assert!(!stderr.contains(['\u{2028}', '\r', '\x1b']), "{stderr:?}");
}

#[test]
fn render_escapes_legacy_shorthand() {
    check_legacy_shorthand(&["render", "tone.ocpc"]);
}

#[test]
fn bounce_escapes_legacy_shorthand() {
    check_legacy_shorthand(&[
        "bounce",
        "tone.ocpc",
        "--track",
        "lead",
        "--from",
        "1:1",
        "--to",
        "1:2",
    ]);
}
