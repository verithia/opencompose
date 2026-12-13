//! `ocp clip align` writes the correction into the project and render follows it.

use std::path::{Path, PathBuf};

const RATE: u32 = 48_000;

fn temp_dir(name: &str) -> PathBuf {
    oc_test_support::temp_dir("opencompose-clip-align", name)
}

fn reference_times() -> Vec<f64> {
    (0..12).map(|index| 0.1 + index as f64 * 0.25).collect()
}

fn click_train(onset_seconds: &[f64], duration_seconds: f64) -> Vec<f32> {
    let frames = (duration_seconds * f64::from(RATE)).ceil() as usize;
    let mut samples = vec![0.0_f32; frames * 2];
    for &at in onset_seconds {
        let frame = (at * f64::from(RATE)).round() as usize;
        if frame < frames {
            samples[frame * 2] = 0.9;
            samples[frame * 2 + 1] = 0.9;
        }
    }
    samples
}

fn write_wav(path: &Path, samples: &[f32]) {
    let mut writer = hound::WavWriter::create(
        path,
        hound::WavSpec {
            channels: 1,
            sample_rate: RATE,
            bits_per_sample: 32,
            sample_format: hound::SampleFormat::Float,
        },
    )
    .unwrap();
    for frame in samples.chunks_exact(2) {
        writer.write_sample(frame[0]).unwrap();
    }
    writer.finalize().unwrap();
}

fn project_text() -> &'static str {
    r#"@project "Comping CLI"
  tempo: 120
@clip ref | sample: "ref.wav"
@clip take | sample: "take.wav"
@track ref | mute
  clip: ref [1:1 - 5:1]
@track take
  clip: take [1:1 - 5:1]
"#
}

fn run(args: &[&str]) -> std::process::Output {
    crate::ocp().args(args).output().unwrap()
}

#[test]
fn cli_align_writes_a_shift_and_the_render_matches_the_reference() {
    let dir = temp_dir("shift");
    let times = reference_times();
    let reference = click_train(&times, 3.2);
    let shifted: Vec<f64> = times.iter().map(|at| at + 0.030).collect();
    let take = click_train(&shifted, 3.25);
    write_wav(&dir.join("ref.wav"), &reference);
    write_wav(&dir.join("take.wav"), &take);
    let project = dir.join("project.ocp");
    std::fs::write(&project, project_text()).unwrap();
    let before = std::fs::read(&project).unwrap();

    let dry = run(&[
        "clip",
        "align",
        project.to_str().unwrap(),
        "ref",
        "take",
        "--sample-rate",
        "48000",
        "--dry-run",
    ]);
    assert!(
        dry.status.success(),
        "{}",
        String::from_utf8_lossy(&dry.stderr)
    );
    assert_eq!(
        std::fs::read(&project).unwrap(),
        before,
        "--dry-run must not write"
    );

    let aligned = run(&[
        "clip",
        "align",
        project.to_str().unwrap(),
        "ref",
        "take",
        "--sample-rate",
        "48000",
    ]);
    assert!(
        aligned.status.success(),
        "{}",
        String::from_utf8_lossy(&aligned.stderr)
    );
    let text = std::fs::read_to_string(&project).unwrap();
    let repeated = run(&[
        "clip",
        "align",
        project.to_str().unwrap(),
        "ref",
        "take",
        "--sample-rate",
        "48000",
    ]);
    assert!(
        repeated.status.success(),
        "{}",
        String::from_utf8_lossy(&repeated.stderr)
    );
    assert_eq!(std::fs::read_to_string(&project).unwrap(), text);
    let parsed = oc_dsl::authored::parse(&text).unwrap().lower().unwrap();
    let take_clip = parsed
        .audio_clips()
        .into_iter()
        .find(|clip| clip.track == "clip.take.sample")
        .unwrap();
    assert!((take_clip.offset_seconds - 0.030).abs() < 1e-6);
    assert_eq!(take_clip.stretch, 1.0);

    let output = dir.join("out.wav");
    let rendered = run(&[
        "render",
        project.to_str().unwrap(),
        "--output",
        output.to_str().unwrap(),
        "--sample-rate",
        "48000",
    ]);
    assert!(
        rendered.status.success(),
        "{}",
        String::from_utf8_lossy(&rendered.stderr)
    );
    let mut reader = hound::WavReader::open(&output).unwrap();
    let samples: Vec<f32> = reader
        .samples::<i16>()
        .map(|sample| sample.unwrap() as f32 / 32768.0)
        .collect();
    let detected = oc_engine::align::detect_onsets(&samples, RATE);
    assert_eq!(detected.len(), times.len(), "detected {detected:?}");
    for (expected, actual) in times.iter().zip(&detected) {
        let expected_frame = (expected * f64::from(RATE)).round() as i64;
        let error = *actual as i64 - expected_frame;
        assert!(
            error.abs() <= (2.0 * f64::from(RATE) / 1000.0) as i64,
            "onset at {actual}, expected {expected_frame} ({error} frames)"
        );
    }
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn cli_align_refuses_transformed_authored_samples_before_reading_raw_media() {
    let dir = temp_dir("source-transform");
    let project = dir.join("project.ocp");
    for (name, transform) in [
        ("ref", "source_range: [1s - 2s]"),
        ("take", "reverse: true"),
        ("take", "speed: 2, stretch: 2"),
        ("take", "keep_pitch: false"),
    ] {
        let file = format!("\"{name}.wav\"");
        let source = project_text().replace(&file, &format!("{file}, {transform}"));
        std::fs::write(&project, &source).unwrap();
        let result = run(&["clip", "align", project.to_str().unwrap(), "ref", "take"]);
        assert!(!result.status.success());
        let error = String::from_utf8_lossy(&result.stderr);
        assert!(
            error.contains(&format!("Cannot align sample '{name}'")),
            "{error}"
        );
        assert!(
            error.contains("alignment measures the original file"),
            "{error}"
        );
        assert_eq!(std::fs::read_to_string(&project).unwrap(), source);
    }
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn cli_align_refuses_an_out_of_range_correction_and_leaves_the_project_alone() {
    let dir = temp_dir("range");
    let times = reference_times();
    write_wav(&dir.join("ref.wav"), &click_train(&times, 3.2));
    let fast: Vec<f64> = times.iter().map(|at| at * 0.2).collect();
    write_wav(&dir.join("take.wav"), &click_train(&fast, 0.75));
    let project = dir.join("project.ocp");
    std::fs::write(&project, project_text()).unwrap();
    let before = std::fs::read(&project).unwrap();

    let failed = run(&[
        "clip",
        "align",
        project.to_str().unwrap(),
        "ref",
        "take",
        "--sample-rate",
        "48000",
    ]);
    assert!(!failed.status.success());
    let stderr = String::from_utf8_lossy(&failed.stderr);
    assert!(stderr.contains("outside 0.25..=4"), "{stderr}");
    assert!(stderr.contains("take 'take'"), "{stderr}");
    assert_eq!(std::fs::read(&project).unwrap(), before);
    std::fs::remove_dir_all(dir).unwrap();
}

fn correlation(reference: &[f32], rendered: &[f32]) -> f64 {
    let frames = (reference.len() / 2).min(rendered.len() / 2);
    let mut dot = 0.0_f64;
    let mut reference_energy = 0.0_f64;
    let mut rendered_energy = 0.0_f64;
    for frame in 0..frames {
        for channel in 0..2 {
            let a = f64::from(reference[frame * 2 + channel]);
            let b = f64::from(rendered[frame * 2 + channel]);
            dot += a * b;
            reference_energy += a * a;
            rendered_energy += b * b;
        }
    }
    dot / (reference_energy.sqrt() * rendered_energy.sqrt())
}

fn rendered_samples(path: &Path) -> Vec<f32> {
    let mut reader = hound::WavReader::open(path).unwrap();
    reader
        .samples::<i16>()
        .map(|sample| sample.unwrap() as f32 / 32768.0)
        .collect()
}

#[test]
fn cli_align_invert_flips_an_out_of_phase_take() {
    let dir = temp_dir("invert");
    let times = reference_times();
    let reference = click_train(&times, 3.2);
    let shifted: Vec<f64> = times.iter().map(|at| at + 0.030).collect();
    let mut take = click_train(&shifted, 3.25);
    for sample in &mut take {
        *sample = -*sample;
    }
    write_wav(&dir.join("ref.wav"), &reference);
    write_wav(&dir.join("take.wav"), &take);
    let project = dir.join("project.ocp");
    std::fs::write(&project, project_text()).unwrap();

    let plain = run(&[
        "clip",
        "align",
        project.to_str().unwrap(),
        "ref",
        "take",
        "--sample-rate",
        "48000",
    ]);
    assert!(
        plain.status.success(),
        "{}",
        String::from_utf8_lossy(&plain.stderr)
    );
    let stdout = String::from_utf8_lossy(&plain.stdout);
    assert!(stdout.contains("correlation -1.000"), "{stdout}");
    let plain_text = std::fs::read_to_string(&project).unwrap();
    let plain_project = oc_dsl::authored::parse(&plain_text)
        .unwrap()
        .lower()
        .unwrap();
    assert!(!plain_project.audio_clip(0).unwrap().invert);

    let plain_output = dir.join("plain.wav");
    let rendered = run(&[
        "render",
        project.to_str().unwrap(),
        "--output",
        plain_output.to_str().unwrap(),
        "--sample-rate",
        "48000",
    ]);
    assert!(
        rendered.status.success(),
        "{}",
        String::from_utf8_lossy(&rendered.stderr)
    );
    let raw_correlation = correlation(&reference, &rendered_samples(&plain_output));
    assert!(raw_correlation < -0.99, "{raw_correlation}");

    let aligned = run(&[
        "clip",
        "align",
        project.to_str().unwrap(),
        "ref",
        "take",
        "--sample-rate",
        "48000",
        "--invert",
    ]);
    assert!(
        aligned.status.success(),
        "{}",
        String::from_utf8_lossy(&aligned.stderr)
    );
    let text = std::fs::read_to_string(&project).unwrap();
    let parsed = oc_dsl::authored::parse(&text).unwrap().lower().unwrap();
    assert!(parsed.audio_clip(0).unwrap().invert, "{text}");

    let output = dir.join("inverted.wav");
    let rendered = run(&[
        "render",
        project.to_str().unwrap(),
        "--output",
        output.to_str().unwrap(),
        "--sample-rate",
        "48000",
    ]);
    assert!(
        rendered.status.success(),
        "{}",
        String::from_utf8_lossy(&rendered.stderr)
    );
    let flipped_correlation = correlation(&reference, &rendered_samples(&output));
    assert!(flipped_correlation > 0.99, "{flipped_correlation}");
    eprintln!("cli polarity: raw {raw_correlation:.3}, flipped {flipped_correlation:.3}");
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn align_does_not_write_an_offset_that_invalidates_a_pending_tune() {
    let dir = tempfile::tempdir().unwrap();
    let times = reference_times();
    let shifted = times.iter().map(|t| t + 0.030).collect::<Vec<_>>();
    write_wav(&dir.path().join("ref.wav"), &click_train(&times, 3.2));
    write_wav(&dir.path().join("take.wav"), &click_train(&shifted, 3.25));
    let project = dir.path().join("project.ocp");
    let text = project_text().replace(
        "sample: \"take.wav\"",
        "sample: \"take.wav\"\n  tune: | amount: 0%",
    );
    std::fs::write(&project, &text).unwrap();
    let validate = || run(&["validate", project.to_str().unwrap()]);
    let before = validate();
    assert!(
        before.status.success(),
        "{}",
        String::from_utf8_lossy(&before.stderr)
    );
    for flag in [&[][..], &["--dry-run"]] {
        let mut args = vec![
            "clip",
            "align",
            project.to_str().unwrap(),
            "ref",
            "take",
            "--sample-rate",
            "48000",
        ];
        args.extend_from_slice(flag);
        let result = run(&args);
        let reason = String::from_utf8_lossy(&result.stderr);
        assert!(!result.status.success());
        assert!(reason.contains("source window"), "{reason}");
        assert_eq!(std::fs::read_to_string(&project).unwrap(), text);
        assert!(validate().status.success());
    }
}

#[test]
fn alignment_refuses_a_shifted_reference_before_writing() {
    let temp = tempfile::tempdir().unwrap();
    let times = (0..12)
        .map(|i| 0.1 + f64::from(i) * 0.25)
        .collect::<Vec<_>>();
    for file in ["ref.wav", "take.wav"] {
        write_wav(&temp.path().join(file), &click_train(&times, 3.2));
    }
    let path = temp.path().join("source.ocp");
    let text = project_text().replace(
        "clip: ref [1:1 - 5:1]",
        "clip: ref [1:1 - 5:1], offset: 0.03s",
    );
    oc_dsl::authored::parse(&text).unwrap();
    std::fs::write(&path, &text).unwrap();
    let result = run(&[
        "clip",
        "align",
        path.to_str().unwrap(),
        "ref",
        "take",
        "--sample-rate",
        "48000",
    ]);
    assert!(!result.status.success());
    assert_eq!(std::fs::read_to_string(&path).unwrap(), text);
}

#[test]
fn realignment_replaces_the_last_correction_and_clears_identity() {
    let dir = tempfile::tempdir().unwrap();
    let project = dir.path().join("song.ocp");
    let times = reference_times();
    write_wav(&dir.path().join("ref.wav"), &click_train(&times, 3.2));
    std::fs::write(&project, project_text()).unwrap();
    for (index, offset) in [0.03, 0.04, 0.0].into_iter().enumerate() {
        let onsets = times.iter().map(|t| t + offset).collect::<Vec<_>>();
        // Change the actual take and file size between analyses.
        write_wav(
            &dir.path().join("take.wav"),
            &click_train(&onsets, 3.25 + index as f64 * 0.01),
        );
        let result = run(&[
            "clip",
            "align",
            project.to_str().unwrap(),
            "ref",
            "take",
            "--sample-rate",
            "48000",
        ]);
        assert!(
            result.status.success(),
            "{}",
            String::from_utf8_lossy(&result.stderr)
        );
        let text = std::fs::read_to_string(&project).unwrap();
        let score = oc_dsl::authored::parse(&text).unwrap().lower().unwrap();
        let take = score
            .audio_clips()
            .into_iter()
            .find(|clip| clip.track == "clip.take.sample")
            .unwrap();
        assert!((take.offset_seconds - offset).abs() < 1e-6, "{text}");
        assert_eq!(take.stretch, 1.0);
        if offset == 0.0 {
            assert!(!text.contains("offset:"), "{text}");
        }
    }
}
