//! The standalone tool path stages private siblings and commits one checked edit.
use super::*;
use base64::Engine as _;

const SOURCE: &str = r#"@ocp "0.1.0"
@project "Trial"
  tempo: 120
@preset tone | source: builtin, plugin: "builtin.open_synth"
  params: {osc.a.waveform: 0, osc.a.unison: 1, osc.a.detune: 0, osc.a.level: 1, osc.b.level: 0, osc.c.level: 0, sub.level: 0, noise.level: 0, amp.attack: 0.005s, amp.sustain: 1, amp.release: 0.005s, filter.cutoff: 6000Hz, output.loudness_trim_db: 0}
@clip line | length: 4q
  - voice | preset: tone
    @0q C4 h
@track Keys
  clip: line [1:1 - 2:1]
"#;

fn rig(directory: &std::path::Path, source: &str) -> Rig {
    let file = "Trial.ocp";
    fs::write(directory.join(file), source).unwrap();
    let rig = Rig::with_project(directory, true, None, file);
    rig.state().lock_inner().audio.sample_rate = 24_000;
    rig
}

fn alternatives(rig: &Rig, id: &str) -> Value {
    let document = rig.call(&format!("{id}-base"), "project_dsl", json!({}));
    let replace = |pitch: &str| {
        json!({"op":"replace","selector":"clip(line).instrument(voice).range(0q,1q)",
        "dsl":format!("@0q {pitch} h")})
    };
    let prepare = rig.call(
        id,
        "trial_prepare",
        json!({
            "base": document["result"]["base"],
            "a": [replace("G4")],
            "b": [replace("C5"), {"op":"insert","dsl":"@marker chosen @1:2\n"}],
        }),
    );
    assert_eq!(prepare["ok"], true, "{prepare}");
    assert_eq!(prepare["changed"], false);
    prepare["result"]["trial_id"].clone()
}

fn measured_frequency(result: &Value, side: &str) -> f64 {
    let block = &result["listening"][side];
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(block["base64"].as_str().unwrap())
        .unwrap();
    let mut wav = hound::WavReader::new(std::io::Cursor::new(bytes)).unwrap();
    let rate = wav.spec().sample_rate as f64;
    let channels = usize::from(wav.spec().channels);
    let mono: Vec<_> = wav
        .samples::<i16>()
        .step_by(channels)
        .map(|sample| sample.unwrap())
        .collect();
    let crossings: Vec<_> = mono
        .windows(2)
        .enumerate()
        .filter_map(|(i, frame)| (frame[0] <= 0 && frame[1] > 0).then_some(i))
        .collect();
    assert!(
        crossings.len() > 1,
        "{} {side} has no audible periodic signal",
        result["tap"]
    );
    let duration = (crossings.last().unwrap() - crossings[0]) as f64 / rate;
    (crossings.len() - 1) as f64 / duration
}

#[test]
fn trial_siblings_compare_audio_and_adopt_as_one_undo() {
    let dir = tempfile::tempdir().unwrap();
    let rig = rig(dir.path(), SOURCE);
    let before = rig.source();
    let revision = rig.revision();
    let history = || rig.state().lock_inner().undo.applied_level();
    let trial_id = alternatives(&rig, "prepare");
    let adopt = || json!({"trial_id":trial_id,"candidate":"b","expected_revision":revision});
    let unverified = rig.call("adopt-too-soon", "trial_adopt", adopt());
    assert_eq!(
        unverified["tool_code"], "trial.compare_required",
        "{unverified}"
    );
    assert_eq!(history(), 0);
    let compare_args = json!({"trial_id":trial_id,"tap":"track(Keys)","start":0.125,"end":0.625});
    let compared = rig.call("compare", "trial_compare", compare_args.clone());
    assert_eq!(compared["ok"], true, "{compared}");
    let audio = &compared["result"];
    assert_eq!(audio["span"]["start_frame"], 3000, "{audio}");
    assert_eq!(audio["span"]["end_frame_exclusive"], 15000);
    assert!((measured_frequency(audio, "reference_audio") - 392.0).abs() < 3.0);
    assert!((measured_frequency(audio, "candidate_audio") - 523.25).abs() < 3.0);
    assert_eq!(rig.source(), before);
    assert_eq!(rig.revision(), revision);
    assert_eq!(history(), 0);
    assert_eq!(fs::read_to_string(&rig.binding.project).unwrap(), SOURCE);

    rig.host
        .store
        .set_permission(&rig.binding.session, SessionPermission::RequireApproval)
        .unwrap();
    assert_eq!(
        rig.call("denied-adopt", "trial_adopt", adopt())["code"],
        "approval_required"
    );
    assert_eq!(history(), 0);
    rig.host
        .store
        .set_permission(&rig.binding.session, SessionPermission::Write)
        .unwrap();
    let result = rig.call("adopt", "trial_adopt", adopt());
    assert_eq!(result["ok"], true, "{result}");
    assert_eq!(result["result"]["candidate"], "b");
    assert_eq!(rig.revision(), revision + 1);
    assert_eq!(history(), 1);
    let adopted = rig.call(
        "adopted-note",
        "query",
        json!({"op":"events","selector":"clip(line).instrument(voice)"}),
    );
    let events = adopted["result"]["items"].as_array().unwrap();
    assert_eq!(events.len(), 1);
    let line = events[0]["dsl"].as_str().unwrap();
    assert!(line.split_whitespace().any(|token| token == "C5"), "{line}");
    assert!(rig.source().contains("@marker chosen"));
    assert!(!line.contains("G4"));
    assert_eq!(rig.call("adopt", "trial_adopt", adopt()), result);
    assert_eq!(
        rig.call("compare", "trial_compare", compare_args)["code"],
        "result_expired"
    );
    assert_eq!(
        rig.call(
            "undo-trial",
            "undo",
            json!({"expected_revision":rig.revision()})
        )["ok"],
        true
    );
    assert_eq!(rig.source(), before);
    assert_eq!(history(), 0);
}

#[test]
fn trial_discards_private_audio_and_refuses_stale_parent_or_media() {
    let dir = tempfile::tempdir().unwrap();
    let source = format!(
        "{SOURCE}@clip media | sample: \"linked.wav\"\n@track Linked\n  clip: media [1:1 - 2:1]\n"
    );
    let media = dir.path().join("linked.wav");
    let write = |freq: f64| {
        let samples: Vec<_> = (0..24_000)
            .flat_map(|i| {
                let sample =
                    ((i as f64 / 24_000.0 * freq * std::f64::consts::TAU).sin() * 0.01) as f32;
                [sample; 2]
            })
            .collect();
        oc_engine::wav::write_stereo_f32_wav(&media, &samples, 24_000).unwrap();
    };
    write(173.0);
    let rig = rig(dir.path(), &source);
    let original = rig.source();
    let revision = rig.revision();
    let first = alternatives(&rig, "media-prepare");
    let compare = |id: &str, trial: &Value| {
        rig.call(
            id,
            "trial_compare",
            json!({"trial_id":trial,"start":0.0,"end":0.5}),
        )
    };
    let result = compare("media-compare", &first);
    assert_eq!(result["ok"], true, "{result}");
    write(227.0);
    let adopt = rig.call(
        "changed-media",
        "trial_adopt",
        json!({"trial_id":first,"candidate":"b","expected_revision":revision}),
    );
    assert_eq!(adopt["tool_code"], "trial.media_changed", "{adopt}");
    let discarded = rig.call("media-discard", "trial_discard", json!({"trial_id":first}));
    assert_eq!(discarded["result"]["discarded"], true, "{discarded}");
    assert_eq!(compare("media-compare", &first)["code"], "result_expired");
    assert_eq!(
        compare("after-discard", &first)["tool_code"],
        "trial.unavailable"
    );
    let workspace_wavs = fs::read_dir(dir.path())
        .unwrap()
        .filter_map(|entry| entry.ok())
        .filter(|entry| entry.path().extension().is_some_and(|ext| ext == "wav"))
        .count();
    assert_eq!(workspace_wavs, 1);
    assert_eq!(rig.source(), original);
    assert_eq!(rig.revision(), revision);
    assert_eq!(rig.state().lock_inner().undo.applied_level(), 0);

    let second = alternatives(&rig, "stale-prepare");
    assert_eq!(compare("stale-compare", &second)["ok"], true);
    let changed = original.replace("C4 h", "D4 h");
    assert_eq!(rig.send(json!({"action":"invoke","id":"intervening-edit","calls":[edit(&original,&changed,revision)]}))["ok"], true);
    assert_eq!(compare("changed-base", &second)["tool_code"], "trial.stale");
    assert_eq!(
        rig.call(
            "stale-adopt",
            "trial_adopt",
            json!({"trial_id":second,"candidate":"b","expected_revision":rig.revision()})
        )["tool_code"],
        "trial.stale"
    );
    assert_eq!(rig.source(), changed);
    assert_eq!(rig.state().lock_inner().undo.applied_level(), 1);
}

#[test]
fn trial_bus_and_detector_use_distinct_verified_taps() {
    let dir = tempfile::tempdir().unwrap();
    let source = SOURCE
        .replace(
            "@clip line",
            "@bus room\n  effects:\n    - duck | compression: threshold=-20dB, ratio=2:1\n@clip line",
        )
        .replace(
            "- voice | preset: tone",
            "- voice | preset: tone, routes: [room, bus(room).fx(duck).sidechain1]",
        );
    let rig = rig(dir.path(), &source);
    let trial_id = alternatives(&rig, "explicit-taps");
    let compare = |id, tap| {
        let response = rig.call(
            id,
            "trial_compare",
            json!({
                "trial_id":trial_id,"tap":tap,"start":0.125,"end":0.625,
            }),
        );
        assert_eq!(response["ok"], true, "{response}");
        let result = response["result"].clone();
        assert_eq!(result["tap"], tap);
        assert!((measured_frequency(&result, "reference_audio") - 392.0).abs() < 3.0);
        assert!((measured_frequency(&result, "candidate_audio") - 523.25).abs() < 3.0);
        result
    };
    let bus = compare("explicit-bus", "bus(room)");
    let detector = compare(
        "explicit-detector",
        "detector(bus(room).fx(duck).sidechain1)",
    );
    assert!(bus["tap_owner"].is_u64());
    assert!(detector["tap_owner"].is_u64());
    assert_ne!(bus["tap_owner"], detector["tap_owner"]);
    assert_eq!(rig.source(), source);
    assert_eq!(rig.state().lock_inner().undo.applied_level(), 0);
}

#[test]
fn trial_refuses_unverifiable_device_state_before_listening() {
    let dir = tempfile::tempdir().unwrap();
    let rig = rig(dir.path(), SOURCE);
    let base = rig.call("opaque-base", "project_dsl", json!({}));
    let reply = rig.call(
        "opaque-preset",
        "trial_prepare",
        json!({
            "base":base["result"]["base"],
            "a":[{"op":"transform_notes","selector":"clip(line).instrument(voice)",
                "changes":[{"op":"transpose","semitones":2}]}],
            "b":[{"op":"replace","selector":"preset(tone)",
                "dsl":"@preset tone | source: vst3, plugin: \"org.opencompose.test.opaque\""}],
        }),
    );
    assert_eq!(reply["tool_code"], "trial.unverifiable", "{reply}");
    assert!(reply["result"]["trial_id"].is_null());
    assert_eq!(rig.state().native_jobs.active(), 0);
    assert_eq!(rig.source(), SOURCE);
    assert_eq!(rig.state().lock_inner().undo.applied_level(), 0);
}

#[test]
fn trial_listener_bytes_stay_out_of_the_terminal_session_store() {
    let dir = tempfile::tempdir().unwrap();
    let rig = rig(dir.path(), SOURCE);
    let trial_id = alternatives(&rig, "transient-prepare");
    let args = json!({"trial_id":trial_id,"start":0.125,"end":0.625});
    let reply = rig.call("transient-listen", "trial_compare", args.clone());
    assert_eq!(reply["ok"], true, "{reply}");
    let listening = &reply["result"]["listening"];
    let unique_prefix = |side: &str| {
        // Start after the common WAV header so the two checks exercise
        // the actual candidate audio rather than container bytes.
        &listening[side]["base64"].as_str().unwrap().as_bytes()[128..384]
    };
    assert_ne!(
        unique_prefix("reference_audio"),
        unique_prefix("candidate_audio")
    );
    let (session, _) = rig.host.store.find(&rig.binding.session).unwrap();
    let terminal = session.join("terminal");
    assert!(terminal.join("ledger.json").is_file());
    let mut directories = vec![session];
    let mut saw_expired = false;
    while let Some(directory) = directories.pop() {
        for entry in fs::read_dir(directory).unwrap() {
            let entry = entry.unwrap();
            if entry.file_type().unwrap().is_dir() {
                directories.push(entry.path());
                continue;
            }
            let bytes = fs::read(entry.path()).unwrap();
            for payload in [
                b"\"base64\"".as_slice(),
                unique_prefix("reference_audio"),
                unique_prefix("candidate_audio"),
            ] {
                assert!(
                    !bytes.windows(payload.len()).any(|chunk| chunk == payload),
                    "Trial listening data persisted in {}",
                    entry.path().display()
                );
            }
            saw_expired |= entry.path().parent() == Some(terminal.as_path())
                && serde_json::from_slice::<Value>(&bytes).is_ok_and(|record| {
                    record["tools"] == json!(["trial_compare"])
                        && record["reply"]["code"] == "result_expired"
                        && record.get("cache").is_none()
                });
        }
    }
    assert!(
        saw_expired,
        "The receipt should retain only an expired-result marker"
    );
    let replay = rig.call("transient-listen", "trial_compare", args);
    assert_eq!(replay["code"], "result_expired", "{replay}");
    assert!(replay["result"]["listening"].is_null());
}
