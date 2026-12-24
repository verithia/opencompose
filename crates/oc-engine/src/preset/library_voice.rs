//! Freeze the source voice and its editable overrides before collecting samples.

use std::collections::{BTreeMap, HashSet};
use std::path::Path;

use crate::dsp::schema::synth::{self, SynthValueKind};
use oc_dsl::ast::ParamValue;
use oc_synth::synth::{
    LFO_SHAPE_POINTS, PROJECT_ASSET_KEYS, SynthFx, SynthFxType, SynthPatch,
    anchor_project_patch_assets, load_project_patch,
};

use super::synth_value::physical_number;
use super::{SoundPreset, validate_synth_value};

pub(super) fn capture(
    preset: &mut SoundPreset,
    project_dir: Option<&Path>,
) -> Result<SynthPatch, String> {
    validate_controls(&preset.params)?;
    let (mut resources, mut overrides): (Vec<_>, Vec<_>) = std::mem::take(&mut preset.params)
        .into_iter()
        .partition(|(key, _)| PROJECT_ASSET_KEYS.contains(&key.as_str()));
    anchor_project_patch_assets(&mut resources, project_dir)?;
    let mut base = load_project_patch(&resources, None)?;
    base.validate_state()?;
    for module in &mut base.fx {
        materialize_module(module);
    }

    // The runtime applies the authored overrides once to the saved base. In
    // particular, a partial LFO array must read the original breakpoint order.
    let mut resolved = base.clone();
    resolved.apply_params(Some(&overrides));
    resolved.validate_state()?;
    if overrides.iter().any(|(key, _)| key.starts_with("fx.")) {
        let source_slots = validate_rack(&overrides, &resolved.fx)?;
        write_rack(&mut overrides, &resolved.fx, &source_slots);
        base.fx.clear();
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
        validate_synth_value(key, value)?;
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

fn validate_rack(params: &[(String, ParamValue)], rack: &[SynthFx]) -> Result<Vec<usize>, String> {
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
        if !controls
            .iter()
            .any(|(field, value)| *field == "type" && matches_type(value) == Some(module.fx_type))
        {
            return Err(format!("Invalid OpenSynth FX type in slot {slot}"));
        }
        let schema = &synth::synth_catalog().fx_types[module.fx_type.index()];
        for (field, value) in controls {
            let valid = match (field, value) {
                ("type", _) => matches_type(value) == Some(module.fx_type),
                ("enabled", ParamValue::Bool(_)) => true,
                ("enabled", ParamValue::Number(value)) => *value == 0.0 || *value == 1.0,
                _ => match schema
                    .params
                    .iter()
                    .find(|parameter| parameter.key == field)
                {
                    Some(parameter) => physical_number(value, parameter.unit, parameter.kind)
                        .is_some_and(|number| {
                            (parameter.min..=parameter.max).contains(&number)
                                && (parameter.kind != SynthValueKind::Enum
                                    || parameter
                                        .options
                                        .iter()
                                        .any(|option| option.id as f64 == number))
                        }),
                    None => {
                        (value.as_f64().is_some_and(f64::is_finite)
                            || matches!(value, ParamValue::Bool(_)))
                            && module
                                .fx_type
                                .default_params()
                                .iter()
                                .any(|(name, _)| *name == field)
                    }
                },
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
