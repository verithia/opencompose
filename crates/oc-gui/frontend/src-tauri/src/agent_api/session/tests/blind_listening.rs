use super::*;
use base64::Engine as _;

fn retain(rig: &Rig, name: &str, hz: f32, level: f32) -> Value {
    let rate = 48_000;
    let wav: Vec<_> = (0..rate * 2)
        .flat_map(|frame| {
            let phase = std::f32::consts::TAU * hz * frame as f32 / rate as f32;
            [phase.sin() * level, phase.sin() * level * 0.75]
        })
        .collect();
    let path = rig.binding.workspace.join(name);
    oc_engine::wav::write_stereo_f32_wav(&path, &wav, rate).unwrap();
    let result = rig.call(name, "audio_reference_attach", json!({"path": name}));
    assert_eq!(result["ok"], true, "{result}");
    result["result"]["source_render"].clone()
}

fn decoded_hz(pair: &Value, clip: &str) -> f64 {
    let wav = base64::engine::general_purpose::STANDARD
        .decode(pair[clip]["base64"].as_str().unwrap())
        .unwrap();
    let mut reader = hound::WavReader::new(std::io::Cursor::new(wav)).unwrap();
    assert_eq!(reader.spec().sample_rate, 16_000);
    assert_eq!(reader.spec().channels, 1);
    assert_eq!(reader.spec().bits_per_sample, 16);
    assert_eq!(reader.duration(), 12_000);
    let samples = reader
        .samples::<i16>()
        .collect::<std::result::Result<Vec<_>, _>>()
        .unwrap();
    let crossings = samples
        .windows(2)
        .filter(|window| window[0] <= 0 && window[1] > 0)
        .count();
    crossings as f64 / 0.75
}

#[test]
fn terminal_blind_comparison_anonymizes_wav_delivery_and_reveals_after_judgment() {
    for attached in [false, true] {
        let temp = tempfile::tempdir().unwrap();
        let mut rig = Rig::new(temp.path(), true, None);
        if attached {
            rig.as_desktop();
        }
        let reference = retain(&rig, "Quiet-reference.wav", 220.0, 0.075);
        let candidate = retain(&rig, "Loud-candidate.wav", 440.0, 0.4);
        let prepare = json!({"blind":{"op":"prepare","reference":reference,"candidate":candidate,
            "reference_start":0.25,"candidate_start":0.5,"duration":0.75,"clip_sample_rate":16000}});
        let request = rig.call("blind-prepare", "audio_compare", prepare.clone());
        assert_eq!(request["ok"], true, "{request}");
        let pair = &request["result"]["blind"];
        assert_eq!(pair["status"], "awaiting_judgment");
        assert_eq!(pair["match_verified"], true);
        assert_eq!(pair["delivered_format"]["nyquist_hz"], 8000.0);
        for secret in [
            "Quiet-reference.wav",
            "Loud-candidate.wav",
            "source_role",
            "source_reference",
            "gain_db",
            "measured_lufs",
            "score",
            reference.as_str().unwrap(),
            candidate.as_str().unwrap(),
        ] {
            assert!(
                !pair.to_string().contains(secret),
                "The anonymous pair exposed {secret}"
            );
        }
        assert_eq!(
            rig.call("blind-prepare", "audio_compare", prepare)["code"],
            "result_expired"
        );

        let id = &pair["pair_id"];
        let replay = json!({"blind":{"op":"replay","pair_id":id}});
        let repeat = rig.call("blind-replay", "audio_compare", replay.clone());
        assert_eq!(repeat["ok"], true, "{repeat}");
        for clip in ["a_audio", "b_audio"] {
            assert_eq!(repeat["result"]["blind"][clip], pair[clip]);
        }
        let (a, b) = (decoded_hz(pair, "a_audio"), decoded_hz(pair, "b_audio"));
        assert!((a.min(b) - 220.0).abs() < 3.0 && (a.max(b) - 440.0).abs() < 3.0);
        let judge = json!({"blind":{"op":"judge","pair_id":id,"preference":"a"}});
        let other_dir = tempfile::tempdir().unwrap();
        let other = Rig::new(other_dir.path(), true, None);
        assert_eq!(
            other.call("blind-other", "audio_compare", judge.clone())["tool_code"],
            "blind_listening.unavailable"
        );
        let reply = rig.call("blind-judge", "audio_compare", judge.clone());
        assert_eq!(reply["ok"], true, "{reply}");
        let judgment = &reply["result"]["blind"];
        assert_eq!(judgment["status"], "revealed");
        assert_eq!(judgment["preference"], "a");
        for (side, hz) in [("a", a), ("b", b)] {
            let heard = &judgment[side];
            let (role, source, frame) = if hz < 330.0 {
                ("reference", &reference, 12_000)
            } else {
                ("candidate", &candidate, 24_000)
            };
            assert_eq!(heard["source_role"], role);
            assert_eq!(&heard["source_reference"], source);
            assert_eq!(heard["source_start_frame"], frame);
            assert_eq!(heard["source_end_frame_exclusive"], frame + 36_000);
            assert_eq!(heard["source_nyquist_hz"], 24_000.0);
            assert_eq!(heard["delivered_band_ceiling_hz"], 8000.0);
            assert_eq!(heard["delivery_channel_support"], "left_right_fold");
            assert!(heard["gain_db"].as_f64().unwrap() <= 0.0);
        }
        let delta = judgment["a"]["measured_lufs"].as_f64().unwrap()
            - judgment["b"]["measured_lufs"].as_f64().unwrap();
        assert!(delta.abs() < 0.1, "{judgment}");
        assert_eq!(judgment["processing"]["alignment_shift_frames"], 0);
        assert_eq!(
            rig.call("blind-consumed", "audio_compare", replay)["tool_code"],
            "blind_listening.unavailable"
        );
        assert_eq!(
            rig.call("blind-consumed-judge", "audio_compare", judge)["tool_code"],
            "blind_listening.unavailable"
        );

        let (session, _) = rig.host.store.find(&rig.binding.session).unwrap();
        let mut dirs = vec![session];
        while let Some(dir) = dirs.pop() {
            for entry in fs::read_dir(dir).unwrap() {
                let entry = entry.unwrap();
                if entry.file_type().unwrap().is_dir() {
                    dirs.push(entry.path());
                } else {
                    let bytes = fs::read(entry.path()).unwrap();
                    for clip in ["a_audio", "b_audio"] {
                        let audio = pair[clip]["base64"].as_str().unwrap().as_bytes();
                        assert!(!bytes.windows(256).any(|window| window == &audio[128..384]));
                    }
                }
            }
        }
    }
}

#[test]
fn terminal_blind_comparison_rejects_unretained_tampered_silent_and_incomplete_sources() {
    let temp = tempfile::tempdir().unwrap();
    let rig = Rig::new(temp.path(), true, None);
    let tone = retain(&rig, "Tone.wav", 220.0, 0.2);
    let silence = retain(&rig, "Silence.wav", 220.0, 0.0);
    let args = |candidate: &Value, start: f64| {
        json!({"blind":{
            "op":"prepare","reference":tone,"candidate":candidate,"candidate_start":start,"duration":0.75
        }})
    };
    let outside = json!(rig.binding.workspace.join("Tone.wav"));
    for (label, candidate, start, error) in [
        (
            "arbitrary",
            &outside,
            0.0,
            "blind_listening.source_unavailable",
        ),
        ("silence", &silence, 0.0, "blind_listening.unmeasurable"),
        ("incomplete", &tone, 1.75, "blind_listening.window"),
    ] {
        let refusal = rig.call(label, "audio_compare", args(candidate, start));
        assert_eq!(refusal["tool_code"], error, "{refusal}");
        assert!(refusal["result"].is_null(), "{refusal}");
    }
    let prepared = rig.call("blind-valid", "audio_compare", args(&tone, 0.0));
    assert_eq!(prepared["ok"], true, "{prepared}");
    fs::write(tone.as_str().unwrap(), b"tampered").unwrap();
    let refused = rig.call(
        "blind-tampered",
        "audio_compare",
        json!({"blind":{
            "op":"judge", "pair_id":prepared["result"]["blind"]["pair_id"], "preference":"tie"
        }}),
    );
    assert_eq!(
        refused["tool_code"], "blind_listening.source_unavailable",
        "{refused}"
    );
    assert!(refused["result"].is_null());
}
