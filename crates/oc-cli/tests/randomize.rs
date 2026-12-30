//! `ocp randomize` writes seeded, safe variations of a project preset.

use std::path::{Path, PathBuf};
use std::process::Output;

const PROJECT: &str = r#"@ocp "0.1.0"
@project "Randomize probe"
  tempo: 120
  time_signature: 4/4

@preset probe
  source: builtin
  plugin: "builtin.open_synth"
  params: { osc.a.waveform: 1, filter.cutoff: 800, filter.resonance: 0.2, amp.attack: 0.01, amp.sustain: 0.8, output.gain: 0.42 }

@clip figure
  - keys | preset: probe
    @0 C2 q mf

@track probe
  clip: figure [1:1 - 2:1]
"#;

fn temp_dir(name: &str) -> PathBuf {
    oc_test_support::temp_dir("opencompose-randomize", name)
}

fn run(args: &[&str]) -> Output {
    crate::ocp().args(args).output().unwrap()
}

fn path(path: &Path) -> &str {
    path.to_str().unwrap()
}

fn variants(dir: &Path) -> Vec<PathBuf> {
    let mut files: Vec<PathBuf> = std::fs::read_dir(dir)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| path.extension().is_some_and(|ext| ext == "ocp"))
        .collect();
    files.sort();
    files
}

#[test]
fn randomize_writes_seeded_variations_and_keeps_the_gain() {
    let dir = temp_dir("seeded");
    let project = dir.join("probe.ocp");
    std::fs::write(&project, PROJECT).unwrap();

    let first = dir.join("first");
    let output = run(&[
        "randomize",
        path(&project),
        "--count",
        "3",
        "--seed",
        "7",
        "--output",
        path(&first),
    ]);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let files = variants(&first);
    assert_eq!(files.len(), 3, "{files:?}");
    let bodies: Vec<String> = files
        .iter()
        .map(|file| std::fs::read_to_string(file).unwrap())
        .collect();
    for body in &bodies {
        assert!(body.contains("@preset probe"), "{body}");
        assert!(body.contains("output.gain: 0.42"), "{body}");
    }
    assert!(
        bodies[0] != bodies[1] || bodies[1] != bodies[2],
        "seeds should move the patch"
    );

    let second = dir.join("second");
    let again = run(&[
        "randomize",
        path(&project),
        "--count",
        "3",
        "--seed",
        "7",
        "--output",
        path(&second),
    ]);
    assert!(again.status.success());
    let repeated: Vec<String> = variants(&second)
        .iter()
        .map(|file| std::fs::read_to_string(file).unwrap())
        .collect();
    assert_eq!(
        bodies, repeated,
        "the same seed must rebuild the same files"
    );
}

#[test]
fn randomize_rejects_a_project_without_an_opensynth_preset() {
    let dir = temp_dir("no-preset");
    let project = dir.join("plain.ocp");
    std::fs::write(&project, "@project\n  tempo: 120\n").unwrap();
    let output = run(&[
        "randomize",
        path(&project),
        "--output",
        path(&dir.join("out")),
    ]);
    assert!(!output.status.success());
    assert!(
        String::from_utf8_lossy(&output.stderr).contains("no OpenSynth preset"),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn typed_patch_units_preserve_unchanged_parameters_and_refuse_unresolved_units() {
    let temp = tempfile::tempdir().unwrap();
    let source = temp.path().join("patch.ocp");
    let output = temp.path().join("variants");
    let text = PROJECT
        .replace("filter.cutoff: 800", "filter.cutoff: 800Hz")
        .replace("amp.attack: 0.01", "amp.attack: 10ms");
    std::fs::write(&source, &text).unwrap();
    let randomize = || run(&["randomize", path(&source), "--output", path(&output)]);
    let result = randomize();
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    let [file]: [PathBuf; 1] = variants(&output).try_into().unwrap();
    let before = std::fs::read_to_string(&file).unwrap();
    assert!(before.contains("output.gain: 0.42"));
    let bad = text.replace("filter.cutoff: 800Hz", "filter.cutoff: 1s");
    std::fs::write(&source, &bad).unwrap();
    assert!(!randomize().status.success());
    assert_eq!(std::fs::read_to_string(file).unwrap(), before);
    assert_eq!(std::fs::read_to_string(source).unwrap(), bad);
}

#[test]
fn randomize_protects_source_aliases_and_preflights_every_destination() {
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path();
    let input = dir.join("input.ocp");
    let first = dir.join("probe-000.ocp");
    let second = dir.join("probe-001.ocp");
    let randomize = |input: &Path| {
        run(&[
            "randomize",
            path(input),
            "--count",
            "2",
            "--output",
            path(dir),
        ])
    };
    let source = PROJECT.replace("filter.cutoff: 800", "filter.cutoff: 3000");
    std::fs::write(&first, &source).unwrap();
    std::fs::create_dir(&second).unwrap();
    let refused = randomize(&first);
    assert!(!refused.status.success());
    assert!(String::from_utf8_lossy(&refused.stderr).contains("would replace the input"));
    assert_eq!(std::fs::read_to_string(&first).unwrap(), source);
    std::fs::write(&input, &source).unwrap();
    std::fs::write(&first, b"existing variation").unwrap();
    assert!(!randomize(&input).status.success());
    assert_eq!(std::fs::read(&first).unwrap(), b"existing variation");
    std::fs::remove_dir(&second).unwrap();
    std::fs::hard_link(&input, &second).unwrap();
    assert!(!randomize(&input).status.success());
    assert_eq!(std::fs::read_to_string(&input).unwrap(), source);
    assert_eq!(std::fs::read_to_string(&second).unwrap(), source);
    assert_eq!(std::fs::read(&first).unwrap(), b"existing variation");
    std::fs::remove_file(&second).unwrap();
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(&input, &second).unwrap();
        assert!(!randomize(&input).status.success());
        assert_eq!(std::fs::read(&first).unwrap(), b"existing variation");
        assert!(second.is_symlink());
        std::fs::remove_file(&second).unwrap();
    }
    let result = randomize(&input);
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    for variant in [first, second] {
        oc_dsl::authored::parse(&std::fs::read_to_string(variant).unwrap()).unwrap();
    }
    assert_eq!(std::fs::read_to_string(input).unwrap(), source);
    assert_eq!(std::fs::read_dir(dir).unwrap().count(), 3);
}

#[test]
fn randomization_binds_aliases_but_retains_authored_key_spelling() {
    let temp = tempfile::tempdir().unwrap();
    let source = temp.path().join("alias.ocp");
    let variants_path = temp.path().join("variations");
    for cutoff in ["800Hz", "800"] {
        let text=PROJECT.replace("filter.cutoff: 800",&format!("cutoff: {cutoff}, osc.a.unison: 14, unison.detune: 12, stereo_width: 0.95, osc.b.unison: 13"));
        std::fs::write(&source, &text).unwrap();
        let result = run(&[
            "randomize",
            path(&source),
            "--count",
            "4",
            "--output",
            path(&variants_path),
        ]);
        assert!(
            result.status.success(),
            "{}",
            String::from_utf8_lossy(&result.stderr)
        );
        for file in variants(&variants_path) {
            let output = std::fs::read_to_string(&file).unwrap();
            let reopened = oc_dsl::authored::parse(&output).unwrap();
            assert!(output.contains("osc.a.unison: 8"), "{output}");
            assert!(output.contains("unison.detune: 12"), "{output}");
            assert!(output.contains("stereo_width: 0.9"), "{output}");
            assert!(output.contains("osc.b.unison: 13"), "{output}");
            assert!(
                output.contains("cutoff: ") && !output.contains("filter.cutoff:"),
                "{output}"
            );
            let mut identities = std::collections::HashSet::new();
            for (name, _) in &reopened.presets[0].params {
                assert!(
                    identities.insert(
                        oc_dsl::authored::synth_receiver_key(&name.canonical_text()).unwrap()
                    ),
                    "{output}"
                );
            }
        }
    }
}
