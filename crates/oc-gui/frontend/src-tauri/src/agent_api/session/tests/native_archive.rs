use super::*;
use base64::Engine as _;

#[test]
fn native_artifacts_use_bound_transport_and_do_not_archive_pcm_pages() {
    let folder = tempfile::tempdir().unwrap();
    let rig = Rig::new(folder.path(), true, None);
    let workspace = &rig.binding.workspace;
    let (mix, digest) =
        crate::ai::sessions::native_audio::tests::capture(workspace, rig.revision(), 0);
    let retained = rig
        .host
        .store
        .retain_render_set(
            &rig.binding.session,
            workspace,
            &mix,
            &digest,
            &std::sync::atomic::AtomicBool::new(false),
        )
        .unwrap();
    let reference = &retained["native_reference"];
    let before = rig.host.store.original(&rig.binding.session).unwrap().0;
    let pin = rig.send(json!({"action":"pin_native_audio","references":[reference]}));
    assert_eq!(pin["ok"], true, "{pin}");
    let request = json!({"action":"native_audio","id":"native-page","reference":reference,
        "start_frame":1,"frame_count":1});
    let page = rig.send(request.clone());
    assert_eq!(page["ok"], true, "{page}");
    assert_eq!(page["start_frame"], 1);
    assert_eq!(page["end_frame_exclusive"], 2);
    assert_eq!(page["next_frame"], 2);
    assert_eq!(page["audio"]["sample_rate"], 48_000);
    assert_eq!(page["audio"]["channels"], 2);
    assert!(page.get("source_render").is_none());
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(page["audio"]["base64"].as_str().unwrap())
        .unwrap();
    let mut wav = hound::WavReader::new(std::io::Cursor::new(bytes)).unwrap();
    assert_eq!(
        wav.samples::<f32>()
            .collect::<std::result::Result<Vec<_>, _>>()
            .unwrap(),
        [1.125, -0.875]
    );
    let release = rig.send(json!({"action":"release_native_audio","references":[reference]}));
    assert_eq!(release["ok"], true, "{release}");
    assert_eq!(rig.send(request)["code"], "archive");
    assert_eq!(
        rig.host.store.original(&rig.binding.session).unwrap().0,
        before
    );
}

#[test]
fn named_output_taps_use_the_selected_instruments_verified_layout() {
    oc_host::application_main::ApplicationMainExecutor::ensure_test_executor()
        .expect("test application executor");
    let folder = tempfile::tempdir().unwrap();
    let source = r#"@ocp "0.1.0"
@project "Ports"
  tempo: 120
@preset kit | source: vst3, plugin: "test.fake.two_bus"
  effects:
    out(2):
      - gain: factor=0.25
@clip loop1
  - part | preset: kit
    @0 C4 q
  - part.out2
@track Kits
  clip: loop1 [0 - 1], name: hit
"#;
    fs::write(folder.path().join("ports.ocp"), source).unwrap();
    let rig = Rig::with_project(folder.path(), true, None, "ports.ocp");
    let tap = |id: &str, port: &str| {
        let selector = format!("placement(hit).instrument(part).out({port}).tap(fx1)");
        let result = rig.call(id, "audition_range", json!({"selector":selector}));
        if result["ok"] != true {
            let expected = match id {
                "inactive" => "no such active output",
                "absent" => "unknown output port 'Bus 3'",
                _ => panic!("{id}: {result}"),
            };
            assert!(
                result["message"]
                    .as_str()
                    .is_some_and(|s| s.contains(expected)),
                "{result}"
            );
            assert_eq!(result["stage"], "render", "{result}");
            assert!(result["result"]["native_reference"].is_null());
            return None;
        }
        let receipt = &result["result"];
        assert_eq!(receipt["clock"]["signal_selector"], selector);
        let audio = rig.send(json!({"action":"native_audio","id":format!("read-{id}"),
            "reference":receipt["native_reference"],"start_frame":0,"frame_count":128}));
        assert_eq!(audio["clock"], receipt["clock"]);
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(audio["audio"]["base64"].as_str().unwrap())
            .unwrap();
        let mut wav = hound::WavReader::new(std::io::Cursor::new(bytes)).unwrap();
        Some(
            wav.samples::<f32>()
                .collect::<std::result::Result<Vec<_>, _>>()
                .unwrap(),
        )
    };
    let named = tap("by-name", r#""Bus 2""#).unwrap();
    assert_eq!(named, tap("numbered", "out2").unwrap());
    assert_eq!(named.len(), 256);
    // The fake port emits (2, 2.5) with 1/8 headroom, then FX1 applies 1/4.
    for [left, right] in named.as_chunks::<2>().0 {
        assert!(
            (*left - 0.0625).abs() < 1e-6 && (*right - 0.078125).abs() < 1e-6,
            "{left} {right}"
        );
    }
    assert!(tap("inactive", r#""Bus 1""#).is_none());
    assert!(tap("absent", r#""Bus 3""#).is_none());
    assert_eq!(rig.source(), source);
}
