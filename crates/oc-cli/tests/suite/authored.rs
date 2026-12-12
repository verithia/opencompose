//! Editable projects use a single public language at every CLI boundary.
use oc_dsl::authored::{self, DiagnosticKind, Project};
use std::{fs, path::Path, process::Output};

const SOURCE: &str = r#"@project "🌊"
  tempo: 120
@preset piano
  source: soundfont
  program: 0
@track keys
  @pattern line [1:1 - 2:1]
    - part | preset: piano, channel: 1
      C4 q v=95
"#;

fn run(root: &Path, args: &[&str], ok: bool) -> Output {
    let result = crate::ocp().current_dir(root).args(args).output().unwrap();
    assert_eq!(
        result.status.code(),
        Some(if ok { 0 } else { 1 }),
        "{args:?}: {}",
        String::from_utf8_lossy(&result.stderr)
    );
    result
}

#[test]
fn canonical_text_and_typed_json_keep_the_same_clip_project() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let path = root.join("song.ocp");
    fs::write(&path, SOURCE).unwrap();
    let project = authored::parse(SOURCE).unwrap();
    let canonical = authored::serialize(&project);
    assert!(
        canonical.contains("@clip line")
            && !canonical.contains("@pattern")
            && !canonical.contains("channel:")
    );
    let check = run(root, &["check", "song.ocp", "--json"], true);
    let result: serde_json::Value = serde_json::from_slice(&check.stdout).unwrap();
    assert_eq!(result["valid"], true);
    run(root, &["validate", "song.ocp"], true);
    run(root, &["fmt", "song.ocp", "--write"], true);
    assert_eq!(fs::read_to_string(&path).unwrap(), canonical);
    assert_eq!(
        run(root, &["fmt", "song.ocp"], true).stdout,
        canonical.as_bytes()
    );
    for args in [
        &["parse", "song.ocp", "--json"][..],
        &["export", "song.ocp", "--format", "json"],
    ] {
        let json = run(root, args, true).stdout;
        assert_eq!(serde_json::from_slice::<Project>(&json).unwrap(), project);
        fs::write(root.join("state.json"), json).unwrap();
        assert_eq!(
            run(root, &["compile-project", "state.json"], true).stdout,
            canonical.as_bytes()
        );
    }
    fs::write(
        root.join("state.json"),
        serde_json::to_vec(&project.lower().unwrap()).unwrap(),
    )
    .unwrap();
    assert!(
        run(root, &["compile-project", "state.json"], false)
            .stdout
            .is_empty()
    );
}

#[test]
fn unrecognized_score_text_never_retries_or_overwrites_the_document() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let path = root.join("song.ocp");
    let legacy = "@project\n  tempo: 120\n@track keys | instrument: piano/acoustic_grand\n  @phrase line [1:1 - 2:1]\n    C4 q mf\n";
    assert!(oc_dsl::parse(legacy).is_ok());
    fs::write(&path, legacy).unwrap();
    for args in [
        &["parse", "song.ocp", "--json"][..],
        &["fmt", "song.ocp", "--write"],
        &["render", "song.ocp", "--output", "song.wav"],
        &[
            "export",
            "song.ocp",
            "--format",
            "json",
            "--output",
            "song.json",
        ],
    ] {
        run(root, args, false);
        assert_eq!(fs::read_to_string(&path).unwrap(), legacy);
        assert!(!root.join("song.wav").exists() && !root.join("song.json").exists());
    }
}

fn removed(token: &str) {
    let text = if token.starts_with('@') {
        format!("{token} old")
    } else {
        format!("@track \"🌊\" | {token}: old")
    };
    let error = authored::parse(&text).unwrap_err();
    let DiagnosticKind::Removed {
        spelling,
        replacement,
    } = &error.kind
    else {
        panic!("{text} {error:?}")
    };
    assert_eq!(spelling, token);
    assert!(!replacement.is_empty());
    let temp = tempfile::tempdir().unwrap();
    fs::write(temp.path().join("old.ocp"), &text).unwrap();
    let output = run(temp.path(), &["check", "old.ocp", "--json"], false);
    let result: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(result["valid"], false);
    let diagnostic = &result["diagnostics"][0];
    assert_eq!(diagnostic["severity"], "error");
    assert_eq!(diagnostic["message"], error.kind.to_string());
    assert_eq!(diagnostic["start"], error.span.start());
    assert_eq!(diagnostic["end"], error.span.end());
}
macro_rules! removed_cases {
    ($($name:ident => $token:literal),+ $(,)?)=>{$(
        #[test] fn $name(){removed($token);}
    )+};
}
removed_cases! {
    audio_clip=>"@audio_clip",vocal_tune=>"@vocal_tune",vocal_harmony=>"@vocal_harmony",
    top_automation=>"@automation",top_gain=>"@gain_automation",automation=>"automation",
    gain=>"gain_automation",playlist_rows=>"playlist_rows",playlist_lane=>"playlist_lane",
    preset=>"preset",instrument=>"instrument",engine=>"engine",engine_params=>"engine_params",
    channel=>"channel",ch=>"ch",port=>"port",pair=>"pair",output=>"output",effects=>"effects",
    mix=>"mix",vol=>"vol",volume=>"volume",pan=>"pan",route=>"route",routes=>"routes",
    send=>"send",performance=>"performance",events=>"events",hits=>"hits",repeat=>"repeat",
    id=>"id",extends=>"extends",patch=>"patch",solo=>"solo",muted=>"muted",transpose=>"transpose",
    offset=>"offset",loop_length=>"loop",trim=>"trim",fade_in=>"fade_in",fade_out=>"fade_out",
    take=>"take",take_group=>"take_group",stereo_offset=>"stereo_offset",crossfade=>"crossfade",
}

#[test]
fn hosted_parameter_identity_and_empty_routes_survive_readback() {
    let temp = tempfile::tempdir().unwrap();
    let text = r##"@preset keys | source: vst3, plugin: "device"
  params: {"Cutoff"#41: 0.2, "Cutoff"#42: 0.8}
@clip keys | length: 1q
  - part | preset: keys, routes: []
    C4 q
@track row
  clip: keys [1:1 - 2:1]
"##;
    let parsed = authored::parse(text).unwrap();
    fs::write(temp.path().join("typed.ocp"), text).unwrap();
    let body = run(temp.path(), &["parse", "typed.ocp", "--json"], true).stdout;
    let reopened: Project = serde_json::from_slice(&body).unwrap();
    assert_eq!(reopened, parsed);
    assert_ne!(
        reopened.presets[0].params[0].0,
        reopened.presets[0].params[1].0
    );
    fs::write(temp.path().join("typed.json"), body).unwrap();
    let canonical = run(temp.path(), &["compile-project", "typed.json"], true).stdout;
    assert_eq!(canonical, authored::serialize(&parsed).as_bytes());
    assert!(String::from_utf8(canonical).unwrap().contains("routes: []"));
}

#[test]
fn authored_validity_is_separate_from_playback_preflight() {
    let temp = tempfile::tempdir().unwrap();
    let controller = SOURCE.replace("C4 q v=95", "@0 C4 q v=95\n      @1 cc1 64");
    let missing = "@track tape\n  @clip take [1:1 - 2:1] | sample: \"absent.wav\"\n";
    for source in [controller.as_str(), missing] {
        fs::write(temp.path().join("valid.ocp"), source).unwrap();
        let authored = run(temp.path(), &["check", "valid.ocp", "--json"], true);
        let checked: serde_json::Value = serde_json::from_slice(&authored.stdout).unwrap();
        assert_eq!(checked["valid"], true);
        let playback = run(temp.path(), &["validate", "valid.ocp", "--json"], false);
        let report: serde_json::Value = serde_json::from_slice(&playback.stdout).unwrap();
        assert_eq!(report["valid"], false);
        assert!(
            report["diagnostics"]
                .as_array()
                .unwrap()
                .iter()
                .any(|d| d["severity"] == "error" && d["category"] == "playback")
        );
    }
}
