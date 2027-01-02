//! Project-parameter ABI for the expanded synth FX rack.

use oc_dsl::ast::ParamValue;
use oc_synth::synth::{SynthFxType, SynthPatch};

fn number(value: f64) -> ParamValue {
    ParamValue::Number(value)
}

fn text(value: &str) -> ParamValue {
    ParamValue::String(value.into())
}

#[test]
fn new_effects_round_trip_through_project_params() {
    let params = vec![
        ("fx.count".to_string(), number(4.0)),
        ("fx.1.type".to_string(), text("distortion")),
        ("fx.1.drive".to_string(), number(0.75)),
        ("fx.1.tone".to_string(), number(0.4)),
        ("fx.1.level".to_string(), number(0.6)),
        ("fx.1.mix".to_string(), number(0.9)),
        ("fx.2.type".to_string(), number(7.0)),
        ("fx.2.rate".to_string(), number(1.5)),
        ("fx.2.depth".to_string(), number(0.8)),
        ("fx.2.feedback".to_string(), number(0.4)),
        ("fx.2.mix".to_string(), number(0.5)),
        ("fx.3.type".to_string(), text("flanger")),
        ("fx.3.rate".to_string(), number(0.2)),
        ("fx.3.depth".to_string(), number(0.6)),
        ("fx.3.feedback".to_string(), number(0.7)),
        ("fx.3.mix".to_string(), number(0.45)),
        ("fx.4.type".to_string(), text("filter")),
        ("fx.4.cutoff".to_string(), number(8_000.0)),
        ("fx.4.resonance".to_string(), number(0.5)),
        ("fx.4.mode".to_string(), number(2.0)),
        ("fx.4.mix".to_string(), number(1.0)),
    ];
    let mut patch = SynthPatch::default();
    patch.apply_params(Some(&params));

    assert_eq!(patch.fx.len(), 4);
    assert_eq!(patch.fx[0].fx_type, SynthFxType::Distortion);
    assert_eq!(patch.fx[0].param("drive"), Some(0.75));
    assert_eq!(patch.fx[0].param("mix"), Some(0.9));
    assert_eq!(patch.fx[1].fx_type, SynthFxType::Phaser);
    assert_eq!(patch.fx[1].param("rate"), Some(1.5));
    assert_eq!(patch.fx[1].param("feedback"), Some(0.4));
    assert_eq!(patch.fx[2].fx_type, SynthFxType::Flanger);
    assert_eq!(patch.fx[2].param("depth"), Some(0.6));
    assert_eq!(patch.fx[2].param("mix"), Some(0.45));
    assert_eq!(patch.fx[3].fx_type, SynthFxType::Filter);
    assert_eq!(patch.fx[3].param("cutoff"), Some(8_000.0));
    assert_eq!(patch.fx[3].param("mode"), Some(2.0));

    let json = serde_json::to_vec(&patch).expect("serialize patch");
    let restored: SynthPatch = serde_json::from_slice(&json).expect("deserialize patch");
    assert_eq!(
        serde_json::to_value(&patch).unwrap(),
        serde_json::to_value(&restored).unwrap()
    );
}

#[test]
fn full_render_and_exact_ranges_retain_serial_synth_delay_tails() {
    use oc_engine::render_cache::{RangeRenderRequest, RenderCache};
    use std::collections::HashMap;
    use std::path::Path;

    const RATE: u32 = 48_000;
    let source = |rack: &str| {
        format!(
            r#"@project "Rack tail"
  tempo: 120

@preset signal | source: builtin, plugin: "builtin.open_synth"
  params: {{osc.a.waveform: 0, osc.a.level: 0.5, osc.b.level: 0, osc.c.level: 0, amp.attack: 0.005s, amp.sustain: 1, amp.release: 0.005s, output.loudness_trim_db: 0, {rack}}}

@track tone | preset: signal, instrument: synth/virtual_analog
  mix: | pan_law: balance
  @phrase test [1:1 - 1:2]
    C4 q ff
"#
        )
    };
    let delayed = oc_dsl::parse(&source(concat!(
        r#"fx.1.type: "delay", fx.1.time: 1.2, fx.1.feedback: 0, fx.1.mix: 1, "#,
        r#"fx.2.type: "delay", fx.2.time: 1.2, fx.2.feedback: 0, fx.2.mix: 1"#,
    )))
    .unwrap();
    let disabled = oc_dsl::parse(&source(concat!(
        r#"fx.1.type: "parallel", fx.1.enabled: 0, fx.1.count1: 2, "#,
        r#"fx.2.type: "delay", fx.2.time: 1.2, fx.2.feedback: 0, fx.2.mix: 1, "#,
        r#"fx.3.type: "delay", fx.3.time: 1.2, fx.3.feedback: 0, fx.3.mix: 1"#,
    )))
    .unwrap();
    let soundfont = Path::new("");
    let mut instances = HashMap::new();
    // The two wet paths start at 2.525 s including their algorithmic latency.
    // Probe beyond the previous note-off plus two-second source margin.
    let request = RangeRenderRequest {
        start_sample: 132_000,
        end_sample: 134_400,
        tracks: None,
        stems: false,
    };
    let samples = request.start_sample as usize * 2..request.end_sample as usize * 2;

    let mut reference = RenderCache::new();
    reference.set_pattern_previews(false);
    reference.set_minimum_duration(3.5).unwrap();
    let reference = &reference
        .render_full(&delayed, soundfont, RATE, &mut instances)
        .unwrap()[samples.clone()];
    assert!(reference.iter().map(|sample| sample * sample).sum::<f32>() > 0.01);

    let mut warm = RenderCache::new();
    warm.set_pattern_previews(false);
    let full = warm
        .render_full(&delayed, soundfont, RATE, &mut instances)
        .unwrap();
    assert_eq!(&full[samples], reference);
    let mut cold = RenderCache::new();
    cold.set_pattern_previews(false);
    for cache in [&mut warm, &mut cold] {
        let range = cache
            .render_range(&delayed, soundfont, RATE, &mut instances, request.clone())
            .unwrap();
        assert_eq!(range.frames, 2_400);
        assert_eq!(range.audio.as_slice(), reference);
    }

    let mut without_echo = RenderCache::new();
    without_echo.set_pattern_previews(false);
    let range = without_echo
        .render_range(&disabled, soundfont, RATE, &mut instances, request)
        .unwrap();
    assert_eq!(range.frames, 2_400);
    assert!(range.audio.iter().all(|&sample| sample == 0.0));
}

#[test]
fn authored_delay_time_with_seconds_millis_and_bare_value_render_identical_pcm() {
    use oc_engine::render_cache::RenderCache;
    use std::collections::HashMap;
    use std::path::Path;

    const RATE: u32 = 48_000;
    let render_authored = |time_literal: &str| {
        let source = format!(
            r#"@ocp "0.1.0"

@project "Delay Units Parity"
  tempo: 120
  time_signature: 4/4

@preset Tone | source: builtin, plugin: "builtin.open_synth"
  params: {{osc.a.waveform: 1, osc.a.level: 0.7, amp.attack: 0.01s, amp.decay: 0.2s, amp.sustain: 0.5, amp.release: 0.1s, fx.count: 1, fx.1.type: delay, fx.1.mix: 0.35, fx.1.time: {time_literal}, output.gain: 0.2}}

@clip Note
  - tone | preset: Tone
    @0 C4 q mf

@track "Synth"
  clip: Note [1:1 - 2:1]
"#
        );
        let parsed = oc_dsl::authored::parse_document(&source).expect("parse authored document");
        let findings = oc_dsl::authored::validate(&parsed);
        assert!(
            findings.is_empty(),
            "authored document must pass check cleanly: {findings:?}"
        );
        let checked = oc_dsl::authored::lowering::Checked::new(parsed.project)
            .expect("authored document must pass check");
        let lowered = checked
            .prepare_playback()
            .1
            .expect("authored document must lower cleanly");
        let mut cache = RenderCache::new();
        cache.set_pattern_previews(false);
        cache.set_minimum_duration(1.5).unwrap();
        let mut instances = HashMap::new();
        cache
            .render_full(&lowered, Path::new(""), RATE, &mut instances)
            .expect("render authored project")
    };

    let bare = render_authored("0.375");
    let seconds = render_authored("0.375s");
    let millis = render_authored("375ms");
    assert!(
        bare.iter().map(|s| s * s).sum::<f32>() > 1e-4,
        "rendered delay signal must be audible"
    );
    assert_eq!(
        seconds, bare,
        "fx.1.time: 0.375s must produce bit-identical PCM to bare 0.375"
    );
    assert_eq!(
        millis, bare,
        "fx.1.time: 375ms must produce bit-identical PCM to bare 0.375"
    );

    // The exact same parity must hold when the Delay rack slot is inherited
    // from a portable OpenSynth state file (`open_synth_state_file`).
    let dir = oc_test_support::temp_dir("opencompose-fx-units", "file-backed");
    std::fs::create_dir_all(&dir).unwrap();
    let state_patch = oc_synth::synth::load_project_patch(
        &[
            (
                "osc.a.waveform".into(),
                oc_dsl::ast::ParamValue::Number(1.0),
            ),
            ("osc.a.level".into(), oc_dsl::ast::ParamValue::Number(0.7)),
            ("amp.attack".into(), oc_dsl::ast::ParamValue::Number(0.01)),
            ("amp.decay".into(), oc_dsl::ast::ParamValue::Number(0.2)),
            ("amp.sustain".into(), oc_dsl::ast::ParamValue::Number(0.5)),
            ("amp.release".into(), oc_dsl::ast::ParamValue::Number(0.1)),
            ("fx.count".into(), oc_dsl::ast::ParamValue::Number(1.0)),
            (
                "fx.1.type".into(),
                oc_dsl::ast::ParamValue::String("delay".into()),
            ),
            ("fx.1.mix".into(), oc_dsl::ast::ParamValue::Number(0.35)),
            ("fx.1.time".into(), oc_dsl::ast::ParamValue::Number(0.25)),
            ("output.gain".into(), oc_dsl::ast::ParamValue::Number(0.2)),
        ],
        Some(&dir),
    )
    .expect("build portable delay patch");
    let portable = oc_synth::synth::document::PatchDocument {
        version: oc_synth::synth::document::PatchDocument::PORTABLE_VERSION,
        name: "Delay State".into(),
        author: "Test".into(),
        category: "Test".into(),
        use_policy: "Test".into(),
        patch: state_patch,
    };
    let state_file = dir.join("delay.json");
    std::fs::write(&state_file, portable.to_json().unwrap()).unwrap();
    let state_literal = state_file.display().to_string();

    let render_file_backed = |time_literal: &str| {
        let source = format!(
            r#"@ocp "0.1.0"

@project "File-backed Delay Units Parity"
  tempo: 120
  time_signature: 4/4

@preset Tone | source: builtin, plugin: "builtin.open_synth"
  params: {{open_synth_state_file: "{state_literal}", fx.1.time: {time_literal}}}

@clip Note
  - tone | preset: Tone
    @0 C4 q mf

@track "Synth"
  clip: Note [1:1 - 2:1]
"#
        );
        let parsed = oc_dsl::authored::parse_document(&source).expect("parse authored document");
        let findings = oc_dsl::authored::validate(&parsed);
        assert!(findings.is_empty(), "unexpected findings: {findings:?}");
        let checked = oc_dsl::authored::lowering::Checked::new(parsed.project)
            .expect("authored document must pass check");
        let lowered = checked
            .prepare_playback()
            .1
            .expect("file-backed authored document must lower cleanly");
        let mut cache = RenderCache::new();
        cache.set_pattern_previews(false);
        cache.set_minimum_duration(1.5).unwrap();
        let mut instances = HashMap::new();
        cache
            .render_full(&lowered, Path::new(""), RATE, &mut instances)
            .expect("render file-backed authored project")
    };

    let fb_bare = render_file_backed("0.375");
    let fb_seconds = render_file_backed("0.375s");
    let fb_millis = render_file_backed("375ms");
    let _ = std::fs::remove_dir_all(&dir);
    assert_eq!(
        fb_seconds, fb_bare,
        "file-backed fx.1.time: 0.375s must produce bit-identical PCM to bare 0.375"
    );
    assert_eq!(
        fb_millis, fb_bare,
        "file-backed fx.1.time: 375ms must produce bit-identical PCM to bare 0.375"
    );
    assert_eq!(
        fb_seconds, bare,
        "file-backed fx.1.time: 0.375s must match inline delay PCM bit-for-bit"
    );
}
