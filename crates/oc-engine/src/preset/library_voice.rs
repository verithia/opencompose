//! Freeze the source voice and its editable overrides before collecting samples.

use std::collections::HashSet;
use std::path::Path;

use crate::dsp::schema::synth;
use oc_dsl::ast::ParamValue;
use oc_synth::synth::{
    LFO_SHAPE_POINTS, PROJECT_ASSET_KEYS, ResolvedFxRack, SynthFx, SynthPatch,
    anchor_project_patch_assets, is_project_asset_key, load_project_patch_assets,
};

use super::synth_value::validate_fx_param;
use super::{SoundPreset, validate_synth_value_in_context};

pub(super) fn capture(
    preset: &mut SoundPreset,
    project_dir: Option<&Path>,
) -> Result<SynthPatch, String> {
    validate_controls(&preset.params)?;
    let (mut resources, mut overrides): (Vec<_>, Vec<_>) = std::mem::take(&mut preset.params)
        .into_iter()
        .partition(|(key, _)| is_project_asset_key(key));
    anchor_project_patch_assets(&mut resources, project_dir)?;
    let mut base = load_project_patch_assets(&resources, None)?;
    base.validate_state()?;
    for module in &mut base.fx {
        materialize_module(module);
    }

    // Pass `fx.<slot>.ir_file` entries into rack resolution alongside non-asset
    // overrides so `resolve_fx_params` enforces the exact same slot-presence
    // and Conv-only IR contract as playback.
    let mut rack_inputs = overrides.clone();
    for (key, value) in &resources {
        if !PROJECT_ASSET_KEYS.contains(&key.as_str()) {
            rack_inputs.push((key.clone(), value.clone()));
        }
    }

    // The runtime applies the authored overrides once to the saved base. In
    // particular, a partial LFO array must read the original breakpoint order.
    let resolved_rack = base.resolve_fx_params(&rack_inputs)?;
    let mut resolved = base.clone();
    resolved.try_apply_project_params(&rack_inputs)?;
    resolved.validate_state()?;
    if let Some(rack) = resolved_rack {
        validate_resolved_rack_overrides(&overrides, &rack)?;
        write_rack(&mut overrides, &rack);
        // Preserve non-parameter module state (embedded Conv impulses, rack
        // filter full-range cutoff / slope metadata) at compacted slot indices
        // so the frozen library state file stays self-contained.
        if rack.requires_base_fx_preservation() {
            base.fx = rack.into_modules();
        } else {
            base.fx.clear();
        }
    }
    preset.params = overrides;
    Ok(base)
}

fn validate_controls(params: &[(String, ParamValue)]) -> Result<(), String> {
    let mut seen = HashSet::new();
    for (key, value) in params {
        if !oc_dsl::parser::is_parameter_key(key) || !seen.insert(key.as_str()) {
            return Err(format!("Invalid or duplicate OpenSynth parameter '{key}'"));
        }
        validate_synth_value_in_context(key, value, params)?;
        if oc_synth::synth::is_array_param(key)
            && !matches!(value, ParamValue::Array(values) if !values.is_empty()
                && values.len() <= LFO_SHAPE_POINTS
                && values.iter().all(|value| (0.0..=1.0).contains(value)))
        {
            return Err(format!("Invalid OpenSynth shape points for '{key}'"));
        }
        if key == "fx.count" && !matches!(value, ParamValue::Number(count) if count.fract() == 0.0)
        {
            return Err("OpenSynth FX count must be a whole number".into());
        }
    }
    Ok(())
}

/// A stored native module may supply just its overrides. Include the actual
/// DSP defaults so reading it does not depend on the current module palette.
fn materialize_module(module: &mut SynthFx) {
    let mut settings = SynthFx::new(module.fx_type);
    for (name, value) in std::mem::take(&mut module.params) {
        if settings.param(&name).is_some() {
            settings.set_param(&name, value);
        } else {
            settings.params.push((name, value));
        }
    }
    module.params = settings.params;
}

/// Verify that every authored `fx.<slot>.<field>` override targeting an active
/// resolved slot conforms to that slot's concrete schema.
fn validate_resolved_rack_overrides(
    overrides: &[(String, ParamValue)],
    rack: &ResolvedFxRack,
) -> Result<(), String> {
    for slot in &rack.slots {
        let schema = &synth::synth_catalog().fx_types[slot.module.fx_type.index()];
        for (key, value) in overrides {
            let Some((key_slot, field)) = synth::parse_fx_key(key) else {
                continue;
            };
            if key_slot != slot.source_slot || matches!(field, "type" | "enabled") {
                continue;
            }
            validate_fx_param(schema, field, value)
                .map_err(|_| format!("Invalid OpenSynth FX parameter '{key}'"))?;
        }
    }
    Ok(())
}

fn write_rack(params: &mut Vec<(String, ParamValue)>, rack: &ResolvedFxRack) {
    let mut captured = vec![(
        "fx.count".into(),
        ParamValue::Number(rack.slots.len() as f64),
    )];
    for (index, resolved_slot) in rack.slots.iter().enumerate() {
        let slot = index + 1;
        let module = &resolved_slot.module;
        let source_slot = resolved_slot.source_slot;
        captured.extend([
            (
                format!("fx.{slot}.type"),
                ParamValue::Number(module.fx_type.index() as f64),
            ),
            (
                format!("fx.{slot}.enabled"),
                ParamValue::Number(f64::from(u8::from(module.enabled))),
            ),
        ]);
        for (name, value) in &module.params {
            let written_value = params
                .iter()
                .rev()
                .find(|(key, written)| {
                    synth::parse_fx_key(key) == Some((source_slot, name.as_str()))
                        && written.as_f64() == Some(*value)
                })
                .map_or(ParamValue::Number(*value), |(_, written)| written.clone());
            captured.push((format!("fx.{slot}.{name}"), written_value));
        }
    }
    params.retain(|(key, _)| !key.starts_with("fx."));
    params.extend(captured);
}
