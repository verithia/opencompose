//! `ocp level` bakes a track leveler into the project's own gain lane.

use std::path::{Path, PathBuf};
use std::process::Output;

const RATE: u32 = 48_000;

fn temp_dir(name: &str) -> PathBuf {
    oc_test_support::temp_dir("opencompose-level-bake", name)
}

/// A 20 s take that falls 10 dB, so the leveler has something to ride.
fn fading_take(seconds: f64) -> Vec<f32> {
    let frames = (f64::from(RATE) * seconds) as usize;
    let mut samples = Vec::with_capacity(frames * 2);
    for index in 0..frames {
        let time = index as f64 / f64::from(RATE);
        let amplitude = 0.5 * 10f64.powf(-10.0 * time / seconds / 20.0);
        let value = (amplitude * (std::f64::consts::TAU * 220.0 * time).sin()) as f32;
        samples.push(value);
        samples.push(value);
    }
    samples
}

const AUTHORED: &str =
    "@clip take | sample: \"take.wav\"\n\n@track vocal\n  clip: take [1:1 - 11:1]\n";

const PROJECT: &str = r#"@project "Leveler bake CLI"
  tempo: 120
@audio_clip take [1:1 - 11:1] | track: vocal
  file: "take.wav"
@track vocal | instrument: audio/clip
  mix: | vol: 0dB
  effects:
    - leveler: target=-18dB, speed=4, window=800ms, range=18, gate=-45dB, gate_release=1200ms
"#;

fn run(args: &[&str], dir: &Path) -> Output {
    crate::ocp()
        .args(args)
        .current_dir(dir)
        .env("OCP_MEDIA_CACHE_DIR", dir.join("media"))
        .env("OCP_DERIVED_CACHE_DIR", dir.join("derived"))
        .output()
        .unwrap()
}

#[test]
fn engine_bakes_the_lane_on_a_mixer_track() {
    let dir = temp_dir("bake");
    oc_engine::wav::write_stereo_wav(dir.join("take.wav"), &fading_take(20.0), RATE).unwrap();
    let mut score = oc_dsl::parse(PROJECT).unwrap();
    oc_engine::leveler_bake::bake(
        &mut score,
        "vocal",
        RATE,
        Some(&dir),
        Path::new(""),
        &mut Default::default(),
    )
    .unwrap();
    let text = oc_dsl::serialize(&score);
    assert!(text.contains("gain_automation: linear ppq=4800"));
    assert!(!text.contains("leveler:"));
    let parsed = oc_dsl::parse(&text).unwrap();
    oc_dsl::validate(&parsed).unwrap();
    assert_eq!(oc_dsl::serialize(&parsed), text);
    let lane = &parsed.tracks[0].gain_automation[0];
    assert!(
        lane.points.len() > 1,
        "the lane kept {} point(s)",
        lane.points.len()
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn cli_refuses_post_insert_gain_writes_before_output() {
    let dir = temp_dir("write");
    let path = dir.join("project.ocp");
    std::fs::write(&path, AUTHORED).unwrap();
    for args in [&["--write"][..], &["--output", "output.ocp"]] {
        let mut command = vec!["level", "project.ocp", "--track", "vocal"];
        command.extend_from_slice(args);
        let refusal = run(&command, &dir);
        assert!(!refusal.status.success());
        assert!(String::from_utf8_lossy(&refusal.stderr).contains("post-insert"));
        assert!(!dir.join("output.ocp").exists());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), AUTHORED);
    }
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn cli_refuses_an_unknown_track() {
    let dir = temp_dir("refuse");
    oc_engine::wav::write_stereo_wav(dir.join("take.wav"), &fading_take(20.0), RATE).unwrap();
    let project = dir.join("project.ocp");
    std::fs::write(&project, AUTHORED).unwrap();

    let result = run(
        &[
            "level",
            project.to_str().unwrap(),
            "--track",
            "lead",
            "--write",
        ],
        &dir,
    );
    assert!(!result.status.success(), "an unknown track was accepted");
    let stderr = String::from_utf8_lossy(&result.stderr);
    assert!(stderr.contains("lead"), "{stderr}");
    assert!(stderr.contains("not found"), "{stderr}");
    assert_eq!(
        std::fs::read_to_string(&project).unwrap(),
        AUTHORED,
        "a refusal changed the project"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn inspect_an_authored_main_insert_without_writing() {
    let dir = tempfile::tempdir().unwrap();
    let source = r#"@project "Read-only leveler"
  tempo: 120
@preset tone
  source: builtin
  plugin: "builtin.open_synth"
  effects:
    - leveler: target=-18dB, speed=4, range=18
@clip line
  - keys | preset: tone
    @0 C4 w mf
    @4 G4 w f

@track lead
  clip: line [1:1 - 3:1]
"#;
    let path = dir.path().join("inspect.ocp");
    std::fs::write(&path, source).unwrap();
    let report = run(
        &["level", "inspect.ocp", "--track", "lead", "--json"],
        dir.path(),
    );
    assert!(
        report.status.success(),
        "{}",
        String::from_utf8_lossy(&report.stderr)
    );
    let json: serde_json::Value = serde_json::from_slice(&report.stdout).unwrap();
    assert_eq!(json["track"], "lead");
    assert!(json["control_ticks"].as_u64().unwrap() > 0);
    assert_eq!(std::fs::read_to_string(path).unwrap(), source);
}

#[test]
fn level_inspection_requires_a_unique_playlist_row() {
    let temp = tempfile::tempdir().unwrap();
    let source = "@track vocal\n@track vocal\n";
    let project = oc_dsl::authored::parse(source).unwrap();
    assert_eq!(project.tracks.len(), 2);
    std::fs::write(temp.path().join("song.ocp"), source).unwrap();
    let result = run(&["level", "song.ocp", "--track", "vocal"], temp.path());
    assert!(!result.status.success());
    let error = String::from_utf8_lossy(&result.stderr);
    assert!(
        error.contains("Ambiguous playlist track 'vocal'"),
        "{error}"
    );
}
