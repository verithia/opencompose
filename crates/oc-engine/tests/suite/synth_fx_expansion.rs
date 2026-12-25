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
