//! Core-only native isolation tests.
//!
//! This integration binary links only `oc-synth-core` (with zero dependency on
//! `oc-synth-import`), proving that collected portable `PatchDocument` voices
//! preserve explicit readout, peak-response, extended-gain-range, modulation,
//! convolution impulse and inherited-rack behaviors without any format adapter.

use oc_dsl::ast::ParamValue;
use oc_synth_core::synth::document::PatchDocument;
use oc_synth_core::synth::fx::{
    ConvolutionImpulse, FilterPeakResponse, RackFilterCutoff, RackFilterSlope, SynthFx, SynthFxType,
};
use oc_synth_core::synth::{
    CustomWavetable, ModDestination, ModRoute, ModSource, OpenSynth, SynthPatch, Waveform,
    WavetableReadout,
};
use std::sync::Arc;

fn render_note(patch: SynthPatch) -> Vec<[f32; 2]> {
    let mut synth = OpenSynth::try_new_with_tempo(patch, 120.0).expect("native synth constructs");
    synth.prepare_live_parameters(48_000);
    synth.note_on(0, 60, 100);
    let mut out = Vec::with_capacity(2_400);
    for frame in 0..2_400 {
        if frame == 1_200 {
            synth.note_off(0, 60);
        }
        out.push(synth.next_stereo(48_000));
    }
    out
}

#[test]
fn portable_native_document_renders_identically_without_importer_crate() {
    let frame_size = 256;
    let samples: Vec<f64> = (0..frame_size)
        .map(|i| {
            let phase = i as f64 / frame_size as f64;
            0.7 * (std::f64::consts::TAU * phase).sin()
                + 0.3 * (std::f64::consts::TAU * 3.0 * phase).sin()
        })
        .collect();
    let table =
        CustomWavetable::from_frames(samples, frame_size, 1, WavetableReadout::PolyphaseAligned)
            .expect("valid polyphase-aligned wavetable");
    assert_eq!(table.readout(), WavetableReadout::PolyphaseAligned);

    let mut filter = SynthFx::new(SynthFxType::Filter);
    filter.filter_cutoff = RackFilterCutoff::FullRange;
    filter.filter_slope = Some(RackFilterSlope::Db24);
    filter.filter_peak_response = Some(FilterPeakResponse::TptResonant);
    filter.set_param("mode", 4.0);
    filter.set_param("cutoff", 1_100.0);
    filter.set_param("resonance", 0.55);

    let mut comp = SynthFx::new(SynthFxType::Compressor);
    comp.set_param("extended_gain_range", 1.0);
    comp.set_param("makeup", 18.0);
    comp.set_param("limiter", 0.0);

    let mut conv = SynthFx::new(SynthFxType::Conv);
    conv.impulse = Some(Arc::new(
        ConvolutionImpulse::new(48_000, vec![0.8, 0.25, 0.05], vec![0.8, -0.25, 0.05])
            .expect("valid synthetic impulse"),
    ));
    conv.set_param("mix", 0.35);

    let patch = SynthPatch {
        oscillator_a_waveform: Waveform::Wavetable,
        oscillator_a_level: 0.65,
        custom_wavetable: Some(table),
        oscillator_b_waveform: Waveform::Saw,
        oscillator_b_level: 0.25,
        oscillator_b_semitones: -12.0,
        filter_cutoff: 1_800.0,
        filter_resonance: 0.35,
        macros: [0.6, 0.0, 0.0, 0.0],
        mod_routes: vec![ModRoute {
            source: ModSource::Macro1,
            destination: ModDestination::FilterCutoff,
            amount: 0.25,
            ..ModRoute::default()
        }],
        fx: vec![filter, comp, conv],
        ..SynthPatch::default()
    };

    let doc = PatchDocument {
        version: PatchDocument::PORTABLE_VERSION,
        name: "Core Isolation".into(),
        author: "test".into(),
        category: "Lead".into(),
        use_policy: "test".into(),
        patch: patch.clone(),
    };
    let json = doc.to_json().expect("portable patch serializes");
    let json_text = std::str::from_utf8(&json).expect("portable json is UTF-8");
    assert!(
        json_text.contains("PolyphaseAligned") && json_text.contains("TptResonant"),
        "portable document must record explicit native behavior enums"
    );

    let reloaded = PatchDocument::from_json(&json).expect("portable patch deserializes");
    let audio_before = render_note(patch);
    let audio_after = render_note(reloaded.patch.clone());
    assert_eq!(audio_before, audio_after);
    assert!(
        audio_after
            .iter()
            .flat_map(|f| f.iter())
            .any(|s| s.abs() > 1e-3),
        "isolated native patch must render audible audio"
    );

    // Editing one parameter via the single resolver must keep all non-parameter
    // rack metadata (explicit peak response, slope, impulse) and return the
    // authoritative resolved rack in one pass.
    let mut edited = reloaded.patch;
    let rack = edited
        .try_apply_project_params_with_fx_rack(&[
            ("filter.cutoff".into(), ParamValue::Number(2_400.0)),
            ("fx.1.resonance".into(), ParamValue::Number(0.45)),
        ])
        .expect("single-pass override succeeds")
        .expect("rack resolution returned");
    assert_eq!(rack.slots.len(), 3);
    assert_eq!(
        rack.slots[0].module.filter_peak_response,
        Some(FilterPeakResponse::TptResonant)
    );
    assert!(rack.slots[2].module.impulse.is_some());
    assert!(rack.requires_base_fx_preservation());
}

#[test]
fn inherited_two_slot_rack_replaces_slot_one_without_leaking_or_dropping_slot_two() {
    let mut delay = SynthFx::new(SynthFxType::Delay);
    delay.set_param("time", 0.37);
    delay.set_param("feedback", 0.62);
    delay.set_param("mix", 0.48);

    let mut comp = SynthFx::new(SynthFxType::Compressor);
    comp.set_param("threshold", -22.0);
    comp.set_param("ratio", 6.0);
    comp.set_param("makeup", 4.0);
    comp.set_param("limiter", 0.0);

    let mut base = SynthPatch {
        fx: vec![delay, comp],
        ..SynthPatch::default()
    };

    // Override only slot 1's type to Reverb; slot 2 must survive intact and
    // zero Delay parameters may leak into Reverb.
    let overrides = vec![
        ("fx.1.type".into(), ParamValue::String("reverb".into())),
        ("fx.1.size".into(), ParamValue::Number(0.72)),
    ];
    let rack = base
        .try_apply_project_params_with_fx_rack(&overrides)
        .expect("slot 1 replacement succeeds")
        .expect("resolved rack returned");

    assert_eq!(rack.slots.len(), 2);
    assert_eq!(rack.slots[0].source_slot, 1);
    assert!(!rack.slots[0].inherited);
    assert_eq!(rack.slots[0].module.fx_type, SynthFxType::Reverb);
    assert_eq!(rack.slots[0].module.param("size"), Some(0.72));
    assert_eq!(rack.slots[0].module.param("time"), None);
    assert_eq!(rack.slots[0].module.param("feedback"), Some(0.5)); // Reverb's default, not Delay's 0.62

    assert_eq!(rack.slots[1].source_slot, 2);
    assert!(rack.slots[1].inherited);
    assert_eq!(rack.slots[1].module.fx_type, SynthFxType::Compressor);
    assert_eq!(rack.slots[1].module.param("threshold"), Some(-22.0));
    assert_eq!(rack.slots[1].module.param("ratio"), Some(6.0));
    assert_eq!(rack.slots[1].module.param("makeup"), Some(4.0));

    // Native non-inherited slots refuse raw source-format `kParam*` keys.
    let err = SynthPatch::default()
        .try_apply_project_params(&[
            ("fx.1.type".into(), ParamValue::String("reverb".into())),
            ("fx.1.kParamMystery".into(), ParamValue::Number(0.5)),
        ])
        .unwrap_err();
    assert!(
        err.contains("is not defined on FX type 'reverb'"),
        "unexpected error: {err}"
    );
}
