//! Freeze the source voice and its editable overrides before collecting samples.

use std::collections::{BTreeMap, HashSet};
use std::path::Path;

use crate::dsp::schema::synth;
use oc_dsl::ast::ParamValue;
use oc_synth::synth::{
    LFO_SHAPE_POINTS, SynthFx, SynthFxType, SynthPatch, anchor_project_patch_assets,
    is_project_asset_key, load_project_patch,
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
    let mut base = load_project_patch(&resources, None)?;
    base.validate_state()?;
    for module in &mut base.fx {
        materialize_module(module);
    }

    // The runtime applies the authored overrides once to the saved base. In
    // particular, a partial LFO array must read the original breakpoint order.
    let mut resolved = base.clone();
    resolved.try_apply_project_params(&overrides)?;
    resolved.validate_state()?;
    if overrides.iter().any(|(key, _)| key.starts_with("fx.")) {
        let source_slots = validate_rack(&overrides, &base.fx, &resolved.fx)?;
        write_rack(&mut overrides, &resolved.fx, &source_slots);
        // Preserve embedded custom convolution impulses at their compacted slot
        // indices so the frozen library state file stays self-contained.
        if resolved.fx.iter().any(|module| module.impulse.is_some()) {
            base.fx = resolved.fx.clone();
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

fn validate_rack(
    params: &[(String, ParamValue)],
    base_rack: &[SynthFx],
    rack: &[SynthFx],
) -> Result<Vec<usize>, String> {
    let mut slots = BTreeMap::<usize, Vec<(&str, &ParamValue)>>::new();
    for (key, value) in params {
        let Some(suffix) = key.strip_prefix("fx.").filter(|suffix| *suffix != "count") else {
            continue;
        };
        let (slot, field) = suffix
            .split_once('.')
            .and_then(|(slot, field)| Some((slot.parse::<usize>().ok()?, field)))
            .ok_or_else(|| format!("Invalid OpenSynth FX parameter '{key}'"))?;
        slots.entry(slot).or_default().push((field, value));
    }
    let inherited_mode = !base_rack.is_empty()
        && slots
            .values()
            .all(|controls| !controls.iter().any(|(field, _)| *field == "type"));
    if inherited_mode {
        for (&slot, controls) in &slots {
            let Some(module) = slot.checked_sub(1).and_then(|index| rack.get(index)) else {
                return Err(format!("Invalid OpenSynth FX slot {slot}"));
            };
            let schema = &synth::synth_catalog().fx_types[module.fx_type.index()];
            for (field, value) in controls {
                let valid = match (*field, value) {
                    ("enabled", ParamValue::Bool(_)) => true,
                    ("enabled", ParamValue::Number(value)) => *value == 0.0 || *value == 1.0,
                    _ => validate_fx_param(schema, field, value).is_ok(),
                };
                if !valid {
                    return Err(format!(
                        "Invalid OpenSynth FX parameter 'fx.{slot}.{field}'"
                    ));
                }
            }
        }
        return Ok((1..=rack.len()).collect());
    }
    if slots.len() != rack.len() {
        return Err("An OpenSynth FX slot has settings without an active module type".into());
    }
    let source_slots = slots.keys().copied().collect();
    for ((slot, controls), module) in slots.into_iter().zip(rack) {
        let matches_type = |value: &ParamValue| match value {
            ParamValue::Number(index) if index.fract() == 0.0 => SynthFxType::from_index(*index),
            ParamValue::String(label) => SynthFxType::from_label(label).or_else(|| {
                label
                    .parse::<f64>()
                    .ok()
                    .filter(|index| index.fract() == 0.0)
                    .and_then(SynthFxType::from_index)
            }),
            _ => None,
        };
        let has_inline_type = controls
            .iter()
            .any(|(field, value)| *field == "type" && matches_type(value) == Some(module.fx_type));
        let inherited_matches = slot
            .checked_sub(1)
            .and_then(|index| base_rack.get(index))
            .is_some_and(|base| base.fx_type == module.fx_type);
        if !has_inline_type && !inherited_matches {
            return Err(format!("Invalid OpenSynth FX type in slot {slot}"));
        }
        let schema = &synth::synth_catalog().fx_types[module.fx_type.index()];
        for (field, value) in controls {
            let valid = match (field, value) {
                ("type", _) => matches_type(value) == Some(module.fx_type),
                ("enabled", ParamValue::Bool(_)) => true,
                ("enabled", ParamValue::Number(value)) => *value == 0.0 || *value == 1.0,
                _ => validate_fx_param(schema, field, value).is_ok(),
            };
            if !valid {
                return Err(format!(
                    "Invalid OpenSynth FX parameter 'fx.{slot}.{field}'"
                ));
            }
        }
    }
    Ok(source_slots)
}

fn write_rack(params: &mut Vec<(String, ParamValue)>, rack: &[SynthFx], source_slots: &[usize]) {
    let mut captured = vec![("fx.count".into(), ParamValue::Number(rack.len() as f64))];
    for (index, (module, source_slot)) in rack.iter().zip(source_slots).enumerate() {
        let slot = index + 1;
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
            let source_key = format!("fx.{source_slot}.{name}");
            let written_value = params
                .iter()
                .find(|(key, written)| key == &source_key && written.as_f64() == Some(*value))
                .map_or(ParamValue::Number(*value), |(_, written)| written.clone());
            captured.push((format!("fx.{slot}.{name}"), written_value));
        }
    }
    params.retain(|(key, _)| !key.starts_with("fx."));
    params.extend(captured);
}
