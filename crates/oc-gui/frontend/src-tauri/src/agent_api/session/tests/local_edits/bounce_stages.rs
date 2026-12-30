use super::*;
use oc_dsl::authored;

const SOURCE: &str = r#"@ocp "0.1.0"
@project
  tempo: 120
  export: {container: wav, sample_rate: 48000}
@preset keys | source: builtin, plugin: "builtin.sampler"
  params: {sampler.sample_file: "keys.wav"}
  effects:
    - input_gain | gain: factor=0.5
    - tone_shaping | eq: mid_freq=440Hz, mid_gain=8dB, q=1.2
    - output_gain | gain: factor=0.7
@bus room | vol: -5dB
  effects:
    - gain: factor=0.65
@bus bed
  effects:
    - duck | compression: threshold=-32dB, ratio=8:1, attack=0.1ms, release=35ms, knee=0dB, makeup=0dB, mix=100%
@clip line | length: 2q
  - keys | preset: keys, pan: 0.25, vol: -4dB, routes: [room: -3dB, bed.fx(duck).sidechain1: -3dB, master: {tap: pre, level: -12dB}]
    @0 C4 8th v=100
@clip texture | sample: "texture.wav", routes: [bed]
@track Keys
  clip: line [1 - 3], name: first, trim: -3dB
  clip: line [5 - 7], name: second
@track Texture
  clip: texture [0 - 8]
"#;

fn setup(root: &std::path::Path, source: &str) -> Rig {
    fs::write(root.join("Two voices Ω.ocp"), source).unwrap();
    for (name, frames, hz, amplitude) in [
        ("keys.wav", 16000, 440.0, 0.65),
        ("texture.wav", 192000, 110.0, 0.12),
    ] {
        let radians = std::f32::consts::TAU * hz / 48000.0;
        let pcm = (0..frames)
            .map(|frame| (frame as f32 * radians).sin() * amplitude)
            .collect::<Vec<_>>();
        fs::write(
            root.join(name),
            oc_engine::wav::mono_wav_bytes(&pcm, 48000).unwrap(),
        )
        .unwrap();
    }
    // Audition uses the device rate. Compare it with the print at the same clock.
    let rig = Rig::new(root, true, None);
    rig.state().lock_inner().audio.sample_rate = 48_000;
    rig
}

fn bounce_args(rig: &Rig, selector: &str) -> Value {
    let reply = rig.call(
        "inspect",
        "query",
        json!({"op":"overview","selector":"project"}),
    );
    let page = &reply["result"];
    json!({"op":"batch","selector":"project","document_start":page["document_start"],
        "expected_revision":rig.revision(),"expected_content_epoch":page["content_epoch"],
        "changes":[{"op":"bounce","selector":selector,"cut_exactly":true}]})
}

fn pcm(path: &std::path::Path) -> Vec<f32> {
    let mut wav = hound::WavReader::open(path).unwrap();
    assert_eq!(wav.spec().sample_rate, 48000);
    assert_eq!(wav.spec().channels, 2);
    wav.samples::<f32>().collect::<hound::Result<_>>().unwrap()
}

fn capture(rig: &Rig, root: &std::path::Path, id: &str, selector: &str) -> Vec<f32> {
    let name = format!("{id}.wav");
    let result = rig.call(
        id,
        "render_range",
        json!({
            "selector":selector,"path":name,"float_wav":true
        }),
    );
    assert_eq!(result["ok"], true, "{result}");
    pcm(&root.join(name))
}

fn assert_pcm(expected: &[f32], actual: &[f32]) {
    assert_eq!(expected.len(), actual.len());
    let worst = expected
        .iter()
        .zip(actual)
        .map(|(a, b)| (a - b).abs())
        .fold(0.0_f32, f32::max);
    assert!(worst < 1e-6, "peak error {worst}");
}

#[test]
fn earlier_bounce_keeps_the_remaining_eq_returns_detector_and_fader_live() {
    let source_with_dry = SOURCE.replace(
        "room: -3dB, bed.",
        "room: -3dB, room: {tap: pre_fx, level: -15dB, name: dry}, bed.",
    );
    for (source, point, remaining) in [(source_with_dry.as_str(), "source", 3), (SOURCE, "fx1", 2)]
    {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let rig = setup(root, source);
        let selector = format!("placement(first).tap({point})");
        let mut args = bounce_args(&rig, &selector);
        let revision = rig.revision();
        args["dry_run"] = json!(true);
        let preview = rig.call("preview", "edit", args.clone());
        let plan = &preview["result"]["print"];
        assert_eq!(preview["ok"], true, "{preview}");
        assert_eq!(plan["tap"], point);
        assert_eq!(plan["remaining_inserts"], remaining);
        assert_eq!(plan["includes_port_inserts"], point == "fx1");
        assert_eq!(plan["frames"], 48000);
        assert!(!root.join("media").exists());
        assert_eq!(rig.source(), source);

        let original_mix = capture(&rig, root, "before", "project.range(0,8)");
        let tap = capture(&rig, root, "tap", &selector);
        let post_fx = capture(&rig, root, "wet", "placement(first).tap(post_fx)");
        assert!(tap.iter().any(|sample| sample.abs() > 0.05));
        assert!(tap.iter().zip(&post_fx).any(|(a, b)| (a - b).abs() > 0.01));
        args["dry_run"] = json!(false);
        let done = rig.call("bounce", "edit", args.clone());
        assert_eq!(done["changed"], true, "{done}");
        assert_eq!(rig.call("bounce", "edit", args), done);
        assert_eq!(rig.revision(), revision + 1);
        let receipt = &done["result"]["print"];
        assert_eq!(receipt["insert_bus"], plan["insert_bus"]);
        let path = root.join(receipt["file"].as_str().unwrap());
        assert_pcm(&tap, &pcm(&path));
        let wav = fs::read(&path).unwrap();
        let edited = rig.source();
        let project = oc_dsl::authored::parse(&edited).unwrap();
        let bus = project
            .buses
            .iter()
            .find(|bus| bus.name == receipt["insert_bus"].as_str().unwrap())
            .unwrap();
        let original = oc_dsl::authored::parse(source).unwrap();
        let authored::ClipContent::Instrument(line) =
            &original.definitions().next().unwrap().content
        else {
            panic!("expected the instrument clip");
        };
        assert_eq!(Some(&bus.mix), line.instruments[0].main_mix.as_ref());
        assert_eq!(bus.effects.len(), remaining);
        assert_eq!(
            bus.effects[remaining - 2].label.as_deref(),
            Some("tone_shaping")
        );
        assert_eq!(
            bus.effects[remaining - 1].label.as_deref(),
            Some("output_gain")
        );
        assert!(project.tracks[0].placements[0].muted);
        assert!(!project.tracks[0].placements[1].muted);
        assert!(edited.contains("clip: line [5 - 7], name: second\n"));
        assert_pcm(
            &original_mix,
            &capture(&rig, root, "after", "project.range(0,8)"),
        );

        let original_media = fs::read(root.join("keys.wav")).unwrap();
        let undo = rig.call("undo", "undo", json!({"expected_revision":rig.revision()}));
        assert_eq!(undo["ok"], true, "{undo}");
        assert_eq!(rig.source(), source);
        assert_eq!(fs::read(&path).unwrap(), wav);
        assert_eq!(fs::read(root.join("keys.wav")).unwrap(), original_media);
        let redo = rig.call("redo", "redo", json!({"expected_revision":rig.revision()}));
        assert_eq!(redo["ok"], true, "{redo}");
        assert_eq!(rig.source(), edited);
        assert_eq!(fs::read(&path).unwrap(), wav);
    }
}

#[test]
fn earlier_bounce_refuses_a_cut_that_would_replace_a_dry_send() {
    let source = SOURCE.replace("room: -3dB, bed.", "room: {tap: pre_fx, level: -3dB}, bed.");
    let dir = tempfile::tempdir().unwrap();
    let rig = setup(dir.path(), &source);
    let revision = rig.revision();
    for (id, point, cause) in [
        ("dry-branch", "fx1", "pre-FX send needs the dry signal"),
        ("bad-slot", "fx4", "output has no such insert"),
    ] {
        let args = bounce_args(&rig, &format!("placement(first).tap({point})"));
        let denied = rig.call(id, "edit", args);
        assert_eq!(denied["tool_code"], "clip.print", "{denied}");
        assert!(denied.to_string().contains(cause), "{denied}");
        assert_eq!(rig.revision(), revision);
        assert_eq!(rig.source(), source);
        assert!(!dir.path().join("media").exists());
        assert!(!rig.state().lock_inner().undo.can_undo());
    }
}
