//! Compare every sample playback field at its shared definition. A missing
//! tempo means preserve it, while an explicit null clears the authored value.
use super::*;

const SOURCE: &str = r#"@ocp "0.1.0"
@project "Window"
  tempo: 120
  export: {container: wav, wav: {depth: i24, dither: true}, sample_rate: 48000}
@clip hit | sample: "beat.wav" // path
  source_tempo: 120
  gain: 0dB // base
@track Hits
  clip: hit [1:1 - 5:1], name: a, x2
  clip: hit [9:1 - 13:1], name: b
"#;

fn sample_states(surface: Surface) -> Vec<String> {
    let dir = tempfile::tempdir().unwrap();
    let input = dir.path().join("beat.wav");
    let bytes = oc_engine::wav::mono_wav_bytes(&vec![0.125; 24000], 48000).unwrap();
    fs::write(&input, &bytes).unwrap();
    let (_rig_history, rig) = surface.rig(dir.path(), SOURCE);
    let mut states = Vec::new();
    for (index, changes) in [
        json!({"gain_db":-6,"reverse":true,"invert":true}),
        json!({"speed":1.25,"stretch":1.15,"keep_pitch":false}),
        json!({"pitch_st":1.5,"formant":1.2,"preserve_formants":true}),
        json!({"source_tempo":110,"tempo_follow":true}),
        json!({"bypass_processing":true}),
        json!({"source_tempo":null,"tempo_follow":false,"bypass_processing":false}),
    ]
    .into_iter()
    .enumerate()
    {
        let revision = rig.revision();
        if matches!(surface, Surface::Desktop) {
            let request = {
                let inner = rig.state().lock_inner();
                let base = crate::commands::DocumentBase::capture(&inner);
                let id = inner.authored.as_ref().unwrap().project.clips[0].id;
                serde_json::from_value(
                    json!({"base":base,"clip_id":id,"scope":"definition","changes":changes}),
                )
                .unwrap()
            };
            tauri::async_runtime::block_on(crate::commands::clip_sample_settings(
                request,
                rig.app.state::<AppState>(),
            ))
            .unwrap();
        } else {
            surface.edit(
                &rig,
                &format!("edit-{index}"),
                json!({"op":"batch","selector":"project",
                "changes":[{"op":"sample_settings","selector":"clip(hit)","changes":changes}]}),
            );
        }
        assert_eq!(rig.revision(), revision + 1, "{surface:?} {index}");
        let text = rig.source();
        assert_eq!(
            text.split_once("@track").unwrap().1,
            SOURCE.split_once("@track").unwrap().1
        );
        assert!(text.contains("// path") && text.contains("// base"));
        assert_eq!(text.contains("source_tempo:"), index != 5);
        states.push(text);
    }
    assert_eq!(fs::read(input).unwrap(), bytes);
    states
}

#[test]
fn sample_settings_agree_across_surfaces() {
    let expected = sample_states(Surface::Standalone);
    for surface in [Surface::Attached, Surface::Panel, Surface::Desktop] {
        assert_eq!(sample_states(surface), expected, "{surface:?}");
    }
}
