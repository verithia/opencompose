//! Read-only snapshot input uses the same rendering and relative media owner as DSL text.

#[test]
fn project_snapshot_render_stems_and_bounce_preserve_text_audio_and_resource_roots() {
    let root = oc_audio::private_fs::test_root().join("cli-project-snapshot");
    std::fs::create_dir_all(&root).unwrap();
    let mut writer = hound::WavWriter::create(
        root.join("voice.wav"),
        hound::WavSpec {
            channels: 1,
            sample_rate: 48_000,
            bits_per_sample: 32,
            sample_format: hound::SampleFormat::Float,
        },
    )
    .unwrap();
    for _ in 0..24_000 {
        writer.write_sample(0.25_f32).unwrap();
    }
    writer.finalize().unwrap();
    let text = "@project \"Snapshot input\"\n  tempo: 120\n@clip voice | sample: \"voice.wav\"\n\n@track tape\n  clip: voice [1:1 - 1:2]\n";
    std::fs::write(root.join("source.ocp"), text).unwrap();
    let project = oc_dsl::authored::parse(text).unwrap().lower().unwrap();
    std::fs::write(
        root.join("snapshot.ocpc"),
        oc_dsl::diff::compressed::encode_project(&project).unwrap(),
    )
    .unwrap();

    for command in ["render", "stems", "bounce"] {
        let mut rendered = Vec::new();
        for (label, input) in [("text", "source.ocp"), ("binary", "snapshot.ocpc")] {
            let output = root.join(format!("{command}-{label}.wav"));
            let mut child = crate::ocp();
            child.env(
                "OPENCOMPOSE_CONFIG_DIR",
                root.join(format!("profile-{command}-{label}")),
            );
            child
                .arg(if command == "bounce" {
                    "bounce"
                } else {
                    "render"
                })
                .arg(root.join(input))
                .arg("--output")
                .arg(&output);
            if command == "bounce" {
                child.args([
                    "--track",
                    if label == "binary" {
                        "clip.voice.sample"
                    } else {
                        "tape"
                    },
                    "--from",
                    "1:1",
                    "--to",
                    "1:2",
                ]);
            } else {
                child.args(["--sample-rate", "48000", "--sample-format", "f32"]);
                if command == "stems" {
                    child
                        .arg("--stems")
                        .arg(root.join(format!("stems-{label}")));
                }
            }
            let result = child.output().unwrap();
            assert!(
                result.status.success(),
                "{command}/{label}: {}",
                String::from_utf8_lossy(&result.stderr)
            );
            let mut reader = hound::WavReader::open(&output).unwrap();
            assert!(
                reader
                    .samples::<f32>()
                    .any(|sample| sample.unwrap().abs() > 0.1)
            );
            rendered.push(std::fs::read(output).unwrap());
        }
        assert_eq!(rendered[0], rendered[1], "{command} output differs");
    }
}

#[test]
fn project_snapshot_invalid_payload_leaves_existing_output_unchanged() {
    let root = oc_audio::private_fs::test_root().join("cli-invalid-project-snapshot");
    std::fs::create_dir_all(&root).unwrap();
    let input = root.join("invalid.ocpc");
    let output = root.join("out.wav");
    std::fs::write(&input, b"OCPC\x01\xff\xff\xff\xff").unwrap();
    std::fs::write(&output, b"existing output").unwrap();
    let result = crate::ocp()
        .env("OPENCOMPOSE_CONFIG_DIR", root.join("profile"))
        .arg("render")
        .arg(input)
        .arg("--output")
        .arg(&output)
        .output()
        .unwrap();
    assert!(!result.status.success());
    assert!(String::from_utf8_lossy(&result.stderr).contains("decoded size exceeds"));
    assert_eq!(std::fs::read(output).unwrap(), b"existing output");
}

#[test]
fn bounce_sums_the_row_once_and_keeps_shared_samples_on_their_own_rows() {
    let root = oc_audio::private_fs::test_root().join("row-bounce");
    std::fs::create_dir_all(&root).unwrap();
    let mut writer = hound::WavWriter::create(
        root.join("tone.wav"),
        hound::WavSpec {
            channels: 1,
            sample_rate: 48000,
            bits_per_sample: 32,
            sample_format: hound::SampleFormat::Float,
        },
    )
    .unwrap();
    for i in 0..24000 {
        writer
            .write_sample(0.25 * (std::f32::consts::TAU * (i % 100) as f32 / 100.0).sin())
            .unwrap();
    }
    writer.finalize().unwrap();
    let source = r#"@project "Layers"
  tempo: 120
@clip common | sample: "tone.wav"
@clip double | sample: "tone.wav"

@clip alone | sample: "tone.wav"

@track Neighbor
  clip: common [1 - 2]
@track "Two layers"
  clip: common [0 - 1]
  clip: double [0 - 1]
  clip: common [2 - 3]
@track Reference
  clip: alone [0 - 1]
@master | vol: -30dB
"#;
    let input = root.join("source.ocp");
    std::fs::write(&input, source).unwrap();
    let mixed = bounce(&root, "Two layers", "mix.wav");
    let single = bounce(&root, "Reference", "single.wav");
    assert_eq!(mixed.len(), 3 * 48000);
    assert!(single.iter().any(|x| x.abs() > 0.1));
    for (i, sample) in single.iter().enumerate().take(48000) {
        assert!((mixed[i] - 2.0 * sample).abs() < 1e-6);
        assert_eq!(mixed[48000 + i], 0.0);
        assert!((mixed[96000 + i] - sample).abs() < 1e-6);
    }
    assert_eq!(std::fs::read_to_string(input).unwrap(), source);
}

fn bounce(root: &std::path::Path, name: &str, file: &str) -> Vec<f32> {
    bounce_span(root, name, file, "1:1", "1:4")
}

fn bounce_span(root: &std::path::Path, name: &str, file: &str, from: &str, to: &str) -> Vec<f32> {
    let input = root.join("source.ocp");
    let output = root.join(file);
    let result = crate::ocp()
        .arg("bounce")
        .arg(&input)
        .args([
            "--track",
            name,
            "--from",
            from,
            "--to",
            to,
            "--sample-rate",
            "48000",
            "-o",
        ])
        .arg(&output)
        .output()
        .unwrap();
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    hound::WavReader::open(output)
        .unwrap()
        .into_samples::<f32>()
        .collect::<Result<Vec<_>, _>>()
        .unwrap()
}

#[test]
fn bounce_keeps_both_parts_of_a_shared_instrument_clip_and_skips_other_rows() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let source = r#"@project "Chords"
  tempo: 120
@preset tone
  source: builtin
  plugin: "builtin.open_synth"
@clip chord
  - Low | preset: tone
    @0 C4 q mf
  - High | preset: tone
    @0 G4 q mf
@clip low
  - Low | preset: tone
    @0 C4 q mf

@clip high
  - High | preset: tone
    @0 G4 q mf

@track Duo
  clip: chord [0 - 1]
@track Elsewhere
  clip: chord [2 - 3]
@track Low
  clip: low [0 - 1]
@track High
  clip: high [0 - 1]
@track Muted | mute
  clip: chord [0 - 1]
"#;
    std::fs::write(root.join("source.ocp"), source).unwrap();
    let duo = bounce(root, "Duo", "duo.wav");
    let low = bounce(root, "Low", "low.wav");
    let high = bounce(root, "High", "high.wav");
    assert!(low.iter().any(|x| x.abs() > 0.01));
    assert!(high.iter().any(|x| x.abs() > 0.01));
    for ((a, b), c) in low.iter().zip(&high).zip(&duo) {
        assert!((a + b - c).abs() < 1e-6);
    }
    for name in ["Muted", "Absent"] {
        let path = root.join("untouched.wav");
        std::fs::write(&path, b"untouched").unwrap();
        let result = crate::ocp()
            .current_dir(root)
            .args([
                "bounce",
                "source.ocp",
                "--track",
                name,
                "--from",
                "1:1",
                "--to",
                "1:4",
                "-o",
                "untouched.wav",
            ])
            .output()
            .unwrap();
        assert!(!result.status.success());
        assert_eq!(std::fs::read(&path).unwrap(), b"untouched");
    }
}

#[test]
fn bounce_retains_main_port_gain_but_excludes_the_mix_after_it() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let text = r#"@project
  tempo: 120
@preset voice | source: builtin, plugin: "builtin.open_synth"
  effects:
    - gain: factor=0.25
@bus room
  effects:
    - gain: factor=0.1
@master | vol: -12dB
@clip chord
  - Voice | preset: voice, pan: 0.5, vol: -6dB, routes: [room]
    @0 C4 q mf
@track Music
  clip: chord [0 - 1]
"#;
    let file = root.join("source.ocp");
    std::fs::write(&file, text).unwrap();
    let quiet = bounce(root, "Music", "quarter.wav");
    std::fs::write(
        &file,
        text.replace("factor=0.25", "factor=1")
            .replace("pan: 0.5, vol: -6dB, routes: [room]", "routes: [master]"),
    )
    .unwrap();
    let loud = bounce(root, "Music", "whole.wav");
    assert_eq!(loud.len(), quiet.len());
    assert!(loud.iter().any(|x| x.abs() > 0.01));
    assert!(
        loud.iter()
            .zip(quiet)
            .all(|(a, b)| (0.25 * a - b).abs() < 1e-6)
    );
}

#[test]
fn bounce_isolates_placement_gaps_and_missing_samples_outside_the_selected_row() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let input = root.join("source.ocp");
    let selected = r#"@ocp "0.1.0"
@project "Scoped bounce"
  tempo: 120
@preset p | source: builtin, plugin: "builtin.open_synth"
@clip held
  - v | preset: p
    @0 D4 4q v=80
@track "A"
  clip: held [0 - 4], name: first
"#;
    std::fs::write(&input, selected).unwrap();
    let reference = bounce_span(root, "A", "reference.wav", "1:1", "2:1");
    assert!(reference.iter().any(|sample| sample.abs() > 0.01));
    assert_eq!(reference.len(), 96_000 * 2);
    let unrelated = r#"@preset bank | source: builtin, plugin: "builtin.sampler"
  params: {sampler.sfz_file: "bank.sfz"}
@clip sampler
  - s | preset: bank
    @0 D4 q
@track "B"
  clip: held [16 - 20], name: second, fade_in: 1s
  clip: sampler [20 - 24]
"#;
    std::fs::write(root.join("bank.sfz"), "<region> key=62 sample=absent.wav").unwrap();
    std::fs::write(&input, format!("{selected}{unrelated}")).unwrap();
    assert_eq!(
        bounce_span(root, "A", "scoped.wav", "1:1", "2:1"),
        reference
    );
    let excerpt = bounce_span(root, "A", "excerpt.wav", "1:2", "2:1");
    assert_eq!(excerpt, reference[24_000 * 2..]);

    let output = root.join("failed.wav");
    let failure = crate::ocp()
        .arg("bounce")
        .arg(&input)
        .args(["--track", "B", "--from", "5:1", "--to", "6:1", "-o"])
        .arg(&output)
        .output()
        .unwrap();
    assert!(!failure.status.success());
    let error = String::from_utf8(failure.stderr).unwrap();
    assert!(
        error.contains("second") && error.contains("fade_in"),
        "{error}"
    );
    assert!(!output.exists());

    std::fs::write(
        &input,
        format!("{selected}{}", unrelated.replace(", fade_in: 1s", "")),
    )
    .unwrap();
    let failure = crate::ocp()
        .arg("bounce")
        .arg(&input)
        .args(["--track", "B", "--from", "6:1", "--to", "7:1", "-o"])
        .arg(&output)
        .output()
        .unwrap();
    assert!(!failure.status.success());
    let error = String::from_utf8(failure.stderr).unwrap();
    assert!(error.contains("absent.wav"), "{error}");
    assert!(!output.exists());
}
