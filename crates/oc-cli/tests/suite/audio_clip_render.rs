//! `ocp render` / `ocp validate` with sample clips.

use std::path::{Path, PathBuf};

fn temp_dir(name: &str) -> PathBuf {
    oc_test_support::temp_dir("opencompose-cli-audio", name)
}

fn run(args: &[&str]) -> std::process::Output {
    crate::ocp().args(args).output().unwrap()
}

fn path(path: &Path) -> &str {
    path.to_str().unwrap()
}

fn write_constant_wav(path: &Path, sample_rate: u32, frames: usize, value: f32) {
    let mut writer = hound::WavWriter::create(
        path,
        hound::WavSpec {
            channels: 1,
            sample_rate,
            bits_per_sample: 32,
            sample_format: hound::SampleFormat::Float,
        },
    )
    .unwrap();
    for _ in 0..frames {
        writer.write_sample(value).unwrap();
    }
    writer.finalize().unwrap();
}

#[test]
fn cli_render_vocoder_reads_the_routed_modulator_without_mixing_it() {
    let scratch = tempfile::tempdir().unwrap();
    let root = scratch.path();
    let carrier = root.join("carrier.wav");
    let key = root.join("key.wav");
    let silent = root.join("silence.wav");
    for (file, frequency) in [(&carrier, 660.0_f64), (&key, 770.0)] {
        let mut writer = hound::WavWriter::create(
            file,
            hound::WavSpec {
                channels: 1,
                sample_rate: 48_000,
                bits_per_sample: 32,
                sample_format: hound::SampleFormat::Float,
            },
        )
        .unwrap();
        for frame in 0..48_000 {
            let radians = std::f64::consts::TAU * frequency * f64::from(frame) / 48_000.0;
            writer.write_sample((0.4 * radians.sin()) as f32).unwrap();
        }
        writer.finalize().unwrap();
    }
    write_constant_wav(&silent, 48_000, 48_000, 0.0);
    let project = root.join("project.ocp");
    let output = root.join("out.wav");
    let peak = |key_file: &str, route: &str| {
        std::fs::write(
            &project,
            crate::snapshot(&format!(
                r#"@project
  tempo: 120
@track carrier | instrument: audio/clip
  effects:
    - vocoder: bands=24, mix=100%{route}
@track voice | instrument: audio/clip
  mix: | output: sink
@bus sink
  effects:
    - gain: factor=0
@audio_clip source [1:1 - 1:3] | track: carrier
  file: "carrier.wav"
@audio_clip modulation [1:1 - 1:3] | track: voice
  file: "{key_file}"
"#,
            )),
        )
        .unwrap();
        let render = run(&[
            "render",
            path(&project),
            "--output",
            path(&output),
            "--sample-rate",
            "48000",
            "--sample-format",
            "f32",
            "--no-dither",
            "--no-loudness-normalisation",
            "--pre-roll",
            "0",
        ]);
        assert!(
            render.status.success(),
            "{}",
            String::from_utf8_lossy(&render.stderr)
        );
        let mut reader = hound::WavReader::open(&output).unwrap();
        reader
            .samples::<f32>()
            .map(|x| x.unwrap().abs())
            .fold(0.0, f32::max)
    };
    assert!(peak("key.wav", ", sidechain=voice") > 0.01);
    assert!(peak("key.wav", "") > 0.01);
    assert!(peak("silence.wav", ", sidechain=voice") < 1e-9);
}

fn project_text(file: &str) -> String {
    format!(
        r#"@project "Audio CLI"
  tempo: 120
@clip hit | sample: "{file}", gain: -6dB

@track tape
  clip: hit [2:1 - 3:1]
"#
    )
}

#[test]
fn cli_render_places_audio_clip_at_the_right_sample_and_gain() {
    let dir = temp_dir("render");
    let media = dir.join("hit.wav");
    write_constant_wav(&media, 48_000, 48_000, 0.5);
    let project = dir.join("project.ocp");
    std::fs::write(&project, project_text("hit.wav")).unwrap();
    let output = dir.join("out.wav");

    let rendered = run(&[
        "render",
        path(&project),
        "--output",
        path(&output),
        "--sample-rate",
        "48000",
    ]);
    assert!(
        rendered.status.success(),
        "{}",
        String::from_utf8_lossy(&rendered.stderr)
    );
    let mut reader = hound::WavReader::open(&output).unwrap();
    assert_eq!(reader.spec().sample_rate, 48_000);
    assert_eq!(reader.spec().channels, 2);
    let samples = reader
        .samples::<i16>()
        .map(|sample| sample.unwrap() as f32 / 32767.0)
        .collect::<Vec<_>>();
    let start = 2 * 48_000 * 2;
    assert!(samples[..start].iter().all(|sample| sample.abs() < 1e-4));
    // Constant-power center pan plus -6 dB clip gain.
    let expected = 0.5 * 10.0_f32.powf(-6.0 / 20.0) * std::f32::consts::FRAC_1_SQRT_2;
    for frame in 0..1000 {
        assert!((samples[start + frame * 2] - expected).abs() < 2.0 / 32767.0);
        assert!((samples[start + frame * 2 + 1] - expected).abs() < 2.0 / 32767.0);
    }
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn cli_validate_and_render_name_missing_audio_clips() {
    let dir = temp_dir("missing");
    let project = dir.join("project.ocp");
    std::fs::write(&project, project_text("missing.wav")).unwrap();

    let validated = run(&["validate", path(&project)]);
    assert!(!validated.status.success());
    let stderr = String::from_utf8_lossy(&validated.stderr);
    assert!(stderr.contains("audio clip 'hit'"), "{stderr}");
    assert!(stderr.contains("missing.wav"), "{stderr}");

    let output = dir.join("out.wav");
    let rendered = run(&[
        "render",
        path(&project),
        "--output",
        path(&output),
        "--sample-rate",
        "48000",
    ]);
    assert!(!rendered.status.success());
    let stderr = String::from_utf8_lossy(&rendered.stderr);
    assert!(stderr.contains("audio clip 'hit'"), "{stderr}");
    assert!(stderr.contains("missing.wav"), "{stderr}");
    std::fs::remove_dir_all(dir).unwrap();
}

fn stretch_project_text(file: &str, stretch: f64) -> String {
    format!(
        r#"@project "Audio CLI stretch"
  tempo: 120
@clip hit | sample: "{file}", stretch: {stretch}
@track tape
  clip: hit [2:1 - 3:1]
"#
    )
}

#[test]
fn cli_render_bakes_a_two_to_one_stretch_into_the_range() {
    let dir = temp_dir("stretch");
    let media = dir.join("hit.wav");
    write_constant_wav(&media, 48_000, 48_000, 0.25);
    let project = dir.join("project.ocp");
    std::fs::write(&project, stretch_project_text("hit.wav", 2.0)).unwrap();
    let output = dir.join("out.wav");

    let rendered = run(&[
        "render",
        path(&project),
        "--output",
        path(&output),
        "--sample-rate",
        "48000",
    ]);
    assert!(
        rendered.status.success(),
        "{}",
        String::from_utf8_lossy(&rendered.stderr)
    );
    let mut reader = hound::WavReader::open(&output).unwrap();
    let samples = reader
        .samples::<i16>()
        .map(|sample| sample.unwrap() as f32 / 32767.0)
        .collect::<Vec<_>>();
    let start = 2 * 48_000 * 2;
    let end = 4 * 48_000 * 2;
    assert!(samples[..start].iter().all(|sample| sample.abs() < 1e-4));
    // The one-second media now fills the two-second range.
    for frame in [start + 1_000, end - 1_000] {
        assert!(
            samples[frame].abs() > 0.05,
            "stretched clip is silent at {frame}"
        );
    }
    assert!(samples[end..].iter().all(|sample| sample.abs() < 1e-4));
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn cli_validate_refuses_an_out_of_range_stretch_ratio() {
    let dir = temp_dir("stretch-range");
    let media = dir.join("hit.wav");
    write_constant_wav(&media, 48_000, 48_000, 0.25);
    let project = dir.join("project.ocp");
    // The authored ratio is invalid before opening media. Report the name
    // the user sees, even when the recording is unavailable.
    std::fs::write(&project, stretch_project_text("missing.wav", 5.0)).unwrap();
    let validated = run(&["validate", path(&project)]);
    assert!(!validated.status.success());
    let stderr = String::from_utf8_lossy(&validated.stderr);
    assert!(
        stderr.contains("project.preflight: cannot play hit"),
        "{stderr}"
    );
    assert!(
        stderr.contains("stretch ratio 5.0000 is outside 0.25..=4"),
        "{stderr}"
    );

    // With pitch compensation the final ratio depends on the render rate.
    // Keep the original runtime validation covered with real media.
    let pitched =
        stretch_project_text("hit.wav", 3.0).replace("stretch: 3", "stretch: 3, pitch: 12st");
    std::fs::write(&project, pitched).unwrap();
    let validated = run(&["validate", path(&project)]);
    assert!(!validated.status.success());
    let stderr = String::from_utf8_lossy(&validated.stderr);
    let key = oc_dsl::authored::lowering::instance_key("hit", "sample");
    assert!(stderr.contains(&format!("audio clip '{key}.")), "{stderr}");
    assert!(stderr.contains("outside"), "{stderr}");
    std::fs::remove_dir_all(dir).unwrap();
}

fn write_tone_wav(path: &Path, sample_rate: u32, frames: usize, frequency: f64) {
    let mut writer = hound::WavWriter::create(
        path,
        hound::WavSpec {
            channels: 1,
            sample_rate,
            bits_per_sample: 32,
            sample_format: hound::SampleFormat::Float,
        },
    )
    .unwrap();
    for frame in 0..frames {
        let value = (2.0 * std::f64::consts::PI * frequency * frame as f64 / f64::from(sample_rate))
            .sin() as f32
            * 0.5;
        writer.write_sample(value).unwrap();
    }
    writer.finalize().unwrap();
}

fn resample_project_text(file: &str, export: Option<u8>) -> String {
    let export = export
        .map(|step| format!("  export: {{resample: {step}}}\n"))
        .unwrap_or_default();
    format!(
        r#"@project "Audio CLI resample"
  tempo: 120
{export}@clip hit | sample: "{file}", gain: -6dB
@track tape
  clip: hit [2:1 - 3:1]
"#
    )
}

fn render_bytes(project: &Path, output: &Path, quality: Option<u8>) -> Vec<u8> {
    let mut args = vec![
        "render".to_string(),
        path(project).to_string(),
        "--output".to_string(),
        path(output).to_string(),
        "--sample-rate".to_string(),
        "48000".to_string(),
    ];
    if let Some(step) = quality {
        args.push("--resample-quality".to_string());
        args.push(step.to_string());
    }
    let rendered = run(&args.iter().map(String::as_str).collect::<Vec<_>>());
    assert!(
        rendered.status.success(),
        "{}",
        String::from_utf8_lossy(&rendered.stderr)
    );
    std::fs::read(output).unwrap()
}

#[test]
fn cli_resample_quality_flag_and_project_setting_agree() {
    let dir = temp_dir("resample-quality");
    let media = dir.join("tone.wav");
    // A near-Nyquist tone: the rung decides how much imaging reaches the band.
    write_tone_wav(&media, 44_100, 44_100, 15_000.0);
    let project = dir.join("project.ocp");
    std::fs::write(&project, resample_project_text("tone.wav", None)).unwrap();
    let fast = render_bytes(&project, &dir.join("fast.wav"), Some(0));
    let best = render_bytes(&project, &dir.join("best.wav"), Some(7));
    assert_eq!(
        fast.len(),
        best.len(),
        "the rung must not change the length"
    );
    assert_ne!(fast, best, "different rungs must render different audio");

    let project_with_setting = dir.join("setting.ocp");
    std::fs::write(
        &project_with_setting,
        resample_project_text("tone.wav", Some(0)),
    )
    .unwrap();
    let from_setting = render_bytes(&project_with_setting, &dir.join("setting.wav"), None);
    assert_eq!(
        from_setting, fast,
        "the project setting must select the rung"
    );
    let overridden = render_bytes(&project_with_setting, &dir.join("override.wav"), Some(7));
    assert_eq!(
        overridden, best,
        "the flag must override the project setting"
    );
    std::fs::remove_dir_all(dir).unwrap();
}
