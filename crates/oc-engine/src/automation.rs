//! Lane-value conversion shared by the renderer and the editor read-out.
//!
//! A lane stores DSL values, but a device takes its own unit and a patch or
//! hosted plugin takes a normalized 0..1 position. Both the automated effect
//! wrapper and the GUI's `automation_value_at` command convert through these
//! functions, so a knob and the audio read the same number for the same point.

use oc_dsl::ast::{AutomationLane, Effect, ParamValue, Project, Track};
use oc_dsp::schema::DeviceSchema;

use crate::dsp::{device_for_effect, validate_param};

/// How a patch lane's points map onto an instrument's normalized domain.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PatchNormalization {
    /// The track plays `builtin.open_synth`, so a unit is the patch unit.
    pub builtin: bool,
}

/// The patch-lane normalization rule for one track.
pub fn patch_normalization(project: &Project, track: &Track) -> PatchNormalization {
    let builtin = track
        .preset
        .as_deref()
        .and_then(|name| project.presets.iter().find(|preset| preset.name == name))
        .is_some_and(|preset| preset.plugin.as_deref() == Some("builtin.open_synth"));
    PatchNormalization { builtin }
}

/// Convert one authored point into the unit the device receives.
///
/// A built-in device validates against its schema; a hosted plugin takes the
/// numeric value as its own normalized parameter.
pub fn point_value(
    parameter: &str,
    value: &ParamValue,
    device: Option<&DeviceSchema>,
) -> Result<f64, String> {
    if let Some(control) = oc_dsp::schema::effect_slot::SlotControl::from_id(parameter) {
        return oc_dsl::automation::slot_point_value(control, value);
    }
    match device {
        Some(device) => validate_param(device, parameter, value),
        None => plugin_value(parameter, value),
    }
}

/// Convert one effect-lane point into the unit the effect receives.
pub fn effect_point_value(
    effect: &Effect,
    parameter: &str,
    value: &ParamValue,
) -> Result<f64, String> {
    point_value(parameter, value, device_for_effect(&effect.effect_type))
}

/// Convert a point for effect-curve evaluation. Mapped lanes carry raw numeric
/// inputs, with recipient bounds applied to the mapped output instead.
pub fn effect_curve_point_value(
    lane: &AutomationLane,
    parameter: &str,
    value: &ParamValue,
    device: Option<&DeviceSchema>,
) -> Result<f64, String> {
    if lane.value_mapping.is_none() {
        return point_value(parameter, value, device);
    }
    match value {
        ParamValue::Number(value) if value.is_finite() => Ok(*value),
        _ => Err("mapped automation requires finite numeric anchors".into()),
    }
}

/// Convert one patch or hosted-plugin lane point into normalized 0..1.
///
/// Returns `None` when the point carries no numeric value, which is the same
/// point the interpreter skips.
pub fn patch_point_value(
    normalization: PatchNormalization,
    param: &str,
    value: &ParamValue,
) -> Option<f64> {
    crate::interpret::lane_param_value_to_normalized(param, value, normalization.builtin)
}

fn plugin_value(parameter: &str, value: &ParamValue) -> Result<f64, String> {
    match value {
        ParamValue::Bool(on) => Ok(if *on { 1.0 } else { 0.0 }),
        ParamValue::String(_) | ParamValue::Array(_) => Err(format!(
            "plugin effect parameter '{parameter}' needs a numeric automation value; got {value:?}"
        )),
        _ => value.as_f64().ok_or_else(|| {
            format!("plugin effect parameter '{parameter}' needs a numeric automation value")
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn synth_lane_values_preserve_full_range_aliases_and_physical_units() {
        let project = oc_dsl::parse(
            "@project\n@preset synth\n  plugin: \"builtin.open_synth\"\n@track lead | instrument: synth/lead_saw, preset: synth\n",
        )
        .unwrap();
        let context = patch_normalization(&project, &project.tracks[0]);
        for alias in ["osc.waveform", "waveform", "osc.a.waveform"] {
            assert_eq!(
                patch_point_value(context, alias, &ParamValue::Number(1.0)),
                Some(1.0)
            );
        }
        assert_eq!(
            patch_point_value(context, "osc.a.detune", &ParamValue::Cents(50.0)),
            Some(0.5)
        );
    }
}
