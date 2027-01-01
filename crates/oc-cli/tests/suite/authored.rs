//! Editable projects use a single public language at every CLI boundary.
use oc_dsl::authored::{self, DiagnosticKind, Project};
use std::{fs, path::Path, process::Output};

const SOURCE: &str = r#"@project "🌊"
  tempo: 120
@preset piano
  source: soundfont
  program: 0
@clip line
  - part | preset: piano, channel: 1
    @0 C4 q v=95
@track keys
  clip: line [1:1 - 2:1]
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

fn write_test_sample(path: &Path, frames: usize) {
    let spec = hound::WavSpec {
        channels: 1,
        sample_rate: 44_100,
        bits_per_sample: 16,
        sample_format: hound::SampleFormat::Int,
    };
    let mut writer = hound::WavWriter::create(path, spec).unwrap();
    for index in 0..frames {
        writer
            .write_sample(if index % 8 < 4 { 8192_i16 } else { -8192_i16 })
            .unwrap();
    }
    writer.finalize().unwrap();
}

#[test]
fn playback_sampler_coverage_keeps_sparse_projects_valid() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let source = r#"@project "🌊"
  tempo: 120
@preset Keys | source: builtin, plugin: "builtin.sampler"
  params: {sampler.sfz_file: "keys.sfz"}
@clip phrase
  - mapped | preset: Keys
    @0 F4 0.5q v=96
  - high | preset: Keys
    @0 [F4 F5] 0.5q v=96
    @2 F5 0.5q v=96
@track Keys
  clip: phrase [0 - 4]
"#;
    fs::write(root.join("song.ocp"), source).unwrap();
    fs::write(
        root.join("keys.sfz"),
        "<region> key=65 sample=present.wav\n",
    )
    .unwrap();
    write_test_sample(&root.join("present.wav"), 64);
    let check = run(root, &["check", "--json", "song.ocp"], true);
    let check: serde_json::Value = serde_json::from_slice(&check.stdout).unwrap();
    assert_eq!(check["diagnostics"], serde_json::json!([]));
    assert!(check.get("sampler_coverage").is_none());

    let result = run(
        root,
        &["validate", "--json", "--sampler-offset", "1", "song.ocp"],
        true,
    );
    let result: serde_json::Value = serde_json::from_slice(&result.stdout).unwrap();
    assert_eq!(result["valid"], true);
    let warnings = result["diagnostics"].as_array().unwrap();
    assert_eq!(warnings.len(), 1, "{result}");
    let warning = &warnings[0];
    assert_eq!(warning["instrument"], "phrase.high");
    assert_eq!(warning["code"], "sampler.unmapped_note");
    assert_eq!(warning["severity"], "warning");
    assert_eq!(warning["reason"]["kind"], "missing_key");
    assert_eq!(warning["first"]["member"], 1);
    assert_eq!(warning["note"], 77);
    assert_eq!(warning["velocity"], 96);
    assert_eq!(warning["count"], 2);
    assert_eq!(warning["entirely_unmapped"], false);
    let start = warning["start"].as_u64().unwrap() as usize;
    let end = warning["end"].as_u64().unwrap() as usize;
    assert!(source[start..end].contains("[F4 F5]"));
    let page = &result["sampler_coverage"]["page"];
    assert_eq!(page["offset"], 1);
    assert_eq!(page["total"], 2);
    assert_eq!(page["occurrences"][0]["count"], 1);
    assert_eq!(page["occurrences"][0]["first"]["time_samples"], 48_000);

    fs::remove_file(root.join("present.wav")).unwrap();
    let result = run(root, &["validate", "--json", "song.ocp"], false);
    let result: serde_json::Value = serde_json::from_slice(&result.stdout).unwrap();
    assert_eq!(result["valid"], false);
    assert_eq!(result["diagnostics"][0]["code"], "sampler.missing_sample");
    assert_eq!(result["diagnostics"][0]["sample"], "present.wav");
}

#[test]
fn playback_sampler_rejects_invalid_assets_before_publishing_a_render() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let source = r#"@project "Sample sources"
  tempo: 120
@preset Keys | source: builtin, plugin: "builtin.sampler"
  params: {sampler.sfz_file: "keys.sfz"}
@clip phrase
  - mapped | preset: Keys
    @0 C4 q v=96
    @2 C4 q v=96
@track Keys
  clip: phrase [0 - 4]
"#;
    fs::write(root.join("song.ocp"), source).unwrap();
    fs::write(
        root.join("keys.sfz"),
        "<global> sample=present.wav
<region> key=60 seq_position=1
<region> key=60 seq_position=2 sample=fault.wav
",
    )
    .unwrap();
    write_test_sample(&root.join("present.wav"), 4_410);
    let fault = root.join("fault.wav");
    let render_args = [
        "render",
        "song.ocp",
        "-o",
        "mix.wav",
        "--no-dither",
        "--no-loudness-normalisation",
        "--tail-seconds",
        "0",
        "--sample-format",
        "i16",
    ];
    for case in ["malformed", "empty", "directory"] {
        match case {
            "malformed" => fs::write(&fault, b"not audio").unwrap(),
            "empty" => write_test_sample(&fault, 0),
            "directory" => fs::create_dir(&fault).unwrap(),
            _ => unreachable!(),
        }
        run(root, &["check", "--json", "song.ocp"], true);
        let result = run(root, &["validate", "--json", "song.ocp"], false);
        let result: serde_json::Value = serde_json::from_slice(&result.stdout).unwrap();
        let diagnostics = result["diagnostics"].as_array().unwrap();
        assert!(
            diagnostics.iter().any(|diagnostic| {
                diagnostic["severity"] == "error"
                    && diagnostic["message"].as_str().is_some_and(|message| {
                        message.contains("Track 'Keys', preset 'Keys'")
                            && message.contains("fault.wav")
                    })
            }),
            "{result}"
        );
        let failed = run(root, &render_args, false);
        assert!(String::from_utf8_lossy(&failed.stderr).contains("fault.wav"));
        assert!(!root.join("mix.wav").exists());
        if case == "directory" {
            fs::remove_dir(&fault).unwrap();
        } else {
            fs::remove_file(&fault).unwrap();
        }
    }

    let mut partial = render_args.to_vec();
    partial.push("--allow-partial");
    assert!(String::from_utf8_lossy(&run(root, &partial, true).stderr).contains("Partial export"));
    let audio = hound::WavReader::open(root.join("mix.wav")).unwrap();
    let rate = audio.spec().sample_rate as usize;
    let samples: Vec<_> = audio
        .into_samples::<i32>()
        .collect::<Result<_, _>>()
        .unwrap();
    assert!(samples[..rate / 5].iter().all(|sample| *sample == 0));
    assert!(
        samples[rate * 2..rate * 2 + rate / 5]
            .iter()
            .any(|sample| *sample != 0)
    );
}

#[test]
fn playback_sampler_import_reports_project_preset_and_content_directory() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let source = r#"@project "Imported source"
@preset Keys | source: builtin, plugin: "builtin.open_synth"
  params: {serum_file: "oscillator.SerumPreset", serum_root: "missing-content"}
@clip phrase
  - mapped | preset: Keys
    @0 C4 q v=96
@track Keys
  clip: phrase [0 - 4]
"#;
    fs::write(root.join("song.ocp"), source).unwrap();
    for missing in ["oscillator.SerumPreset", "missing-content"] {
        run(root, &["check", "--json", "song.ocp"], true);
        let result = run(root, &["validate", "--json", "song.ocp"], false);
        let result: serde_json::Value = serde_json::from_slice(&result.stdout).unwrap();
        let findings = result["diagnostics"].as_array().unwrap();
        assert!(
            findings.iter().any(|finding| {
                finding["severity"] == "error"
                    && finding["message"].as_str().is_some_and(|message| {
                        message.contains("Track 'Keys', preset 'Keys'") && message.contains(missing)
                    })
            }),
            "{result}"
        );
        let failed = run(root, &["render", "song.ocp", "-o", "mix.wav"], false);
        assert!(String::from_utf8_lossy(&failed.stderr).contains(missing));
        assert!(!root.join("mix.wav").exists());
        if missing == "oscillator.SerumPreset" {
            fs::write(root.join(missing), b"placeholder").unwrap();
        }
    }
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
            && canonical.contains("clip: line [")
            && canonical.contains("@0 C4 1q v=95")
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
    assert_eq!(diagnostic["code"], error.code());
    assert_eq!(diagnostic["hint"], error.hint());
    assert_eq!(diagnostic["message"], error.kind.to_string());
    assert_eq!(diagnostic["start"], error.span.start());
    assert_eq!(diagnostic["end"], error.span.end());
}

#[test]
fn removed_directives_report_json_and_exit_unsuccessfully() {
    removed("@audio_clip");
}

#[test]
fn removed_track_fields_report_byte_offsets_after_unicode() {
    removed("channel");
}

#[test]
fn hosted_parameter_identity_and_empty_routes_survive_readback() {
    let temp = tempfile::tempdir().unwrap();
    let text = r##"@preset keys | source: vst3, plugin: "device"
  params: {"Cutoff"#41: 0.2, "Cutoff"#42: 0.8}
@clip keys | length: 1q
  - part | preset: keys, routes: []
    @0 C4 q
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
    let controller = SOURCE.replace("@0 C4 q v=95", "@0 C4 q v=95\n    @1 cc1 64");
    let missing = "@clip take | sample: \"absent.wav\"\n\n@track tape\n  clip: take [1:1 - 2:1]\n";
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

#[test]
fn playback_preflight_checks_overlapping_keys_when_reconnected() {
    let temp = tempfile::tempdir().unwrap();
    let held = SOURCE.replace("@0 C4 q v=95", "@0 C4 h\n    @1 C4 h");
    for (routes, playable) in [("[]", true), ("[master]", false)] {
        let source = held.replace("channel: 1", &format!("channel: 1, routes: {routes}"));
        fs::write(temp.path().join("held.ocp"), source).unwrap();
        run(temp.path(), &["check", "held.ocp"], true);
        run(temp.path(), &["validate", "held.ocp"], playable);
    }
}

#[test]
fn overlapping_writers_are_reported_before_playback_and_before_any_publication() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let source = "@project \"🎼\"\r\n@bus b\r\n@clip up | automation: bus(b).vol\r\n  @1 40%\r\n@clip down | automation: bus(b).vol\r\n  @1 30%\r\n@track row\r\n  clip: up [0 - 1], x2, name: first\r\n  clip: down [1 - 3], name: second\r\n";
    let document = authored::parse_document(source).unwrap();
    let findings = authored::validate(&document);
    let finding = findings
        .iter()
        .find(|f| f.code() == "authored.automation_overlap")
        .unwrap();
    fs::write(root.join("source.ocp"), source).unwrap();
    fs::write(
        root.join("source.json"),
        serde_json::to_vec(&document.project).unwrap(),
    )
    .unwrap();
    for command in ["check", "validate"] {
        let failed = run(root, &[command, "source.ocp", "--json"], false);
        let report: serde_json::Value = serde_json::from_slice(&failed.stdout).unwrap();
        assert_eq!(report["valid"], false);
        let values = report["diagnostics"].as_array().unwrap();
        assert_eq!(values.len(), findings.len());
        let d = values
            .iter()
            .find(|item| item["code"] == finding.code())
            .unwrap();
        assert_eq!(d["severity"], "error");
        assert_eq!(d["category"], "automation");
        assert_eq!(d["hint"], finding.hint());
        assert_eq!(d["start"], finding.span.unwrap().start());
        assert_eq!(d["end"], finding.span.unwrap().end());
        assert_eq!(d["related"][0]["start"], finding.related[0].start());
        assert_eq!(d["related"][0]["end"], finding.related[0].end());
    }
    fs::write(root.join("existing"), b"previous").unwrap();
    for args in [
        &["fmt", "source.ocp", "--write"][..],
        &["compile-project", "source.json"],
        &[
            "export",
            "source.ocp",
            "--format",
            "json",
            "--output",
            "existing",
        ],
        &["midi", "export", "source.ocp", "--out", "existing"],
        &["render", "source.ocp", "--output", "existing"],
        &["randomize", "source.ocp", "--output", "variants"],
    ] {
        let failed = run(root, args, false);
        let error = String::from_utf8_lossy(&failed.stderr);
        assert!(error.contains(finding.code()), "{args:?} {error}");
        assert!(failed.stdout.is_empty());
        assert_eq!(fs::read(root.join("existing")).unwrap(), b"previous");
        assert_eq!(fs::read_to_string(root.join("source.ocp")).unwrap(), source);
        assert!(!root.join("variants").exists());
    }
    fs::write(root.join("source.ocp"), source.replace(", x2", "")).unwrap();
    run(root, &["fmt", "source.ocp", "--write"], true);
}

#[test]
fn precision_and_semantic_warnings_are_nonfatal_and_keep_their_source_spans() {
    let temp = tempfile::tempdir().unwrap();
    let source = "@clip a | automation: master.vol, hold\n  @0.005q 40%\n@clip b | automation: master.vol\n  @1 30%\n@track t\n  clip: a [0 - 1]\n  clip: b [2 - 3]\n";
    let document = authored::parse_document(source).unwrap();
    let warnings = authored::validate(&document);
    assert_eq!(document.warnings.len(), 1);
    assert_eq!(warnings.len(), 1);
    fs::write(temp.path().join("song.ocp"), source).unwrap();
    let result = run(temp.path(), &["check", "song.ocp", "--json"], true);
    let report: serde_json::Value = serde_json::from_slice(&result.stdout).unwrap();
    assert_eq!(report["valid"], true);
    let diagnostics = report["diagnostics"].as_array().unwrap();
    assert_eq!(diagnostics.len(), 2);
    assert!(diagnostics.iter().all(|d| d["severity"] == "warning"));
    assert_eq!(diagnostics[0]["hint"], document.warnings[0].hint);
    assert_eq!(diagnostics[0]["start"], document.warnings[0].span.start());
    assert_eq!(diagnostics[1]["code"], warnings[0].code());
    assert_eq!(diagnostics[1]["start"], warnings[0].span.unwrap().start());
    assert_eq!(diagnostics[1]["hint"], warnings[0].hint());
}

#[test]
fn malformed_bytes_and_read_failures_have_structured_reports() {
    let temp = tempfile::tempdir().unwrap();
    fs::write(temp.path().join("bytes.ocp"), b"@ocp \xff").unwrap();
    for command in ["check", "validate"] {
        for (file, code, category) in [
            ("bytes.ocp", "authored.invalid_utf8", "syntax"),
            ("missing.ocp", "project.read", "io"),
        ] {
            let result = run(temp.path(), &[command, file, "--json"], false);
            let report: serde_json::Value = serde_json::from_slice(&result.stdout).unwrap();
            assert_eq!(report["valid"], false);
            let diagnostic = &report["diagnostics"][0];
            assert_eq!(diagnostic["severity"], "error");
            assert_eq!(diagnostic["category"], category);
            assert_eq!(diagnostic["code"], code);
            if file == "bytes.ocp" {
                assert_eq!(diagnostic["start"], 5);
                assert_eq!(diagnostic["end"], 5);
                assert_eq!(diagnostic["kind"], "InvalidUtf8");
            }
        }
    }
}

#[test]
fn syntax_diagnostic_retains_the_entry_and_supplied_channel() {
    let dir = tempfile::tempdir().unwrap();
    let source = "@clip line\n  - keys | preset: p, ch: 17\n    @0 C4 q\n";
    let error = authored::parse(source).unwrap_err();
    fs::write(dir.path().join("channel.ocp"), source).unwrap();
    let output = run(dir.path(), &["check", "channel.ocp", "--json"], false);
    let result: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    let diagnostic = &result["diagnostics"][0];
    assert_eq!(diagnostic["kind"], serde_json::json!(error.kind));
    assert_eq!(diagnostic["subject"], serde_json::json!(error.subject));
    assert_eq!(diagnostic["subject"]["entry"], "keys");
    assert_eq!(diagnostic["subject"]["supplied"], "17");
}

#[test]
fn canonical_precision_summary_is_located_and_keeps_semantic_warnings() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("song.ocp");
    let mut notes = "    @0 C4 q129:1\n".repeat(authored::MAX_DIAGNOSTICS);
    notes.push_str("    @2 C4 q129:1\n");
    let source =
        format!("@preset p | source: builtin\n@clip c | length: 2q\n  - lead | preset: p\n{notes}");
    fs::write(&path, source).unwrap();
    run(dir.path(), &["fmt", "song.ocp", "--write"], true);
    let saved = fs::read_to_string(&path).unwrap();
    let cap = authored::MAX_AUTHORING_WARNINGS;
    let start = saved.match_indices("1/129q").nth(cap - 1).unwrap().0;
    let result = run(dir.path(), &["check", "song.ocp", "--json"], true);
    let report: serde_json::Value = serde_json::from_slice(&result.stdout).unwrap();
    assert_eq!(report["valid"], true);
    let diagnostics = report["diagnostics"].as_array().unwrap();
    assert_eq!(diagnostics.len(), cap + 1);
    assert_eq!(diagnostics[cap]["code"], "authored.short_length");
    let summary = &diagnostics[cap - 1];
    assert_eq!(summary["severity"], "warning");
    assert_eq!(summary["code"], "authored.omitted_warnings");
    assert_eq!(summary["start"], start);
    assert_eq!(summary["end"], start + "1/129q".len());
    let count = authored::MAX_DIAGNOSTICS + 2 - cap;
    assert_eq!(
        summary["message"],
        format!("{count} additional authoring warnings omitted.")
    );
    assert_eq!(
        run(dir.path(), &["fmt", "song.ocp"], true).stdout,
        saved.as_bytes()
    );
}

#[test]
fn canonical_line_overflow_keeps_the_input_file_unchanged() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("large.ocp");
    let body = "a:1,".repeat(12_000);
    let source = format!(
        "@preset p | source: builtin\n@clip c\n  - i | preset: p\n    @0 C4 q expression={{{body}z:2}}"
    );
    fs::write(&path, &source).unwrap();
    run(dir.path(), &["check", "large.ocp"], true);
    let result = run(dir.path(), &["fmt", "large.ocp", "--write"], false);
    assert!(String::from_utf8_lossy(&result.stderr).contains("source limit exceeded"));
    assert!(result.stdout.is_empty());
    assert_eq!(fs::read_to_string(&path).unwrap(), source);
}

#[test]
fn formatting_cannot_let_new_precision_hints_displace_semantic_warnings() {
    use std::fmt::Write;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("song.ocp");
    let clips = authored::MAX_DIAGNOSTICS - authored::MAX_AUTHORING_WARNINGS + 1;
    let mut text = String::from("@preset p | source: builtin\n");
    for i in 0..clips {
        writeln!(
            text,
            "@clip c{i} | length: q\n  - lead | preset: p\n    @0 C4 q129:1\n    @1 D4 2q"
        )
        .unwrap();
    }
    fs::write(&path, text).unwrap();
    run(dir.path(), &["check", "song.ocp", "--json"], true);
    run(dir.path(), &["fmt", "song.ocp", "--write"], true);
    let result = run(dir.path(), &["check", "song.ocp", "--json"], true);
    let report: serde_json::Value = serde_json::from_slice(&result.stdout).unwrap();
    let diagnostics = report["diagnostics"].as_array().unwrap();
    assert_eq!(diagnostics.len(), authored::MAX_DIAGNOSTICS);
    let count = |code: &str| diagnostics.iter().filter(|d| d["code"] == code).count();
    assert_eq!(count("authored.short_length"), clips);
    assert_eq!(count("authored.omitted_warnings"), 1);
    assert_eq!(
        count("authored.unit_denominator"),
        authored::MAX_DIAGNOSTICS - clips - 1
    );
    let saved = fs::read_to_string(&path).unwrap();
    assert_eq!(
        run(dir.path(), &["fmt", "song.ocp"], true).stdout,
        saved.as_bytes()
    );
}

#[test]
fn playback_checks_active_builtin_identity_and_renders_the_selected_waveform() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let write = |id: &str, waveform: &str| {
        let project = SOURCE.replace(
            "source: soundfont\n  program: 0",
            &format!(
                r#"source: builtin
  plugin: "{id}"
  params: {{osc.a.waveform: {waveform}, output.loudness_trim_db: 0}}"#
            ),
        );
        fs::write(root.join("tone.ocp"), project).unwrap();
    };
    write("builtin.unavailable", "0");
    run(root, &["check", "--json", "tone.ocp"], true);
    let failure = run(root, &["validate", "--json", "tone.ocp"], false);
    let report = String::from_utf8(failure.stdout).unwrap();
    assert!(
        report.contains("builtin.unavailable") && report.contains("piano"),
        "{report}"
    );

    let synth = "builtin.open_synth";
    write(synth, "granular");
    run(root, &["check", "--json", "tone.ocp"], true);
    let failure = run(root, &["validate", "--json", "tone.ocp"], false);
    assert!(String::from_utf8_lossy(&failure.stdout).contains("granular"));
    let render = |waveform: &str| {
        write(synth, waveform);
        let file = format!("{waveform}.wav");
        run(
            root,
            &[
                "render",
                "tone.ocp",
                "-o",
                &file,
                "--sample-format",
                "i16",
                "--no-dither",
                "--no-loudness-normalisation",
                "--tail-seconds",
                "0",
            ],
            true,
        );
        hound::WavReader::open(root.join(file))
            .unwrap()
            .into_samples::<i16>()
            .collect::<Result<Vec<_>, _>>()
            .unwrap()
    };
    let sine = render("sine");
    assert!(sine.iter().any(|s| *s != 0));
    assert_eq!(sine, render("0"));
    assert!(sine != render("saw"));
}
