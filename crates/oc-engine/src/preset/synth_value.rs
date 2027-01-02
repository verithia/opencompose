//! Shared checks for the physical values a score writes to OpenSynth.

use crate::dsp::schema::synth::{self, FxParamSpec, FxTypeSpec, SynthUnit, SynthValueKind};
use oc_dsl::ast::ParamValue;

/// Parameter names the patch loader would silently ignore.
pub fn unknown_synth_params(params: &[(String, Option<String>)]) -> Vec<String> {
    let mut probe = oc_synth::synth::SynthPatch::default();
    let mut unknown = std::collections::BTreeSet::new();
    for (key, _) in params {
        let asset_key = oc_synth::synth::is_project_asset_key(key);
        if !asset_key && !oc_synth::synth::is_array_param(key) && !probe.set_param(key, 0.0) {
            unknown.insert(key.clone());
        }
    }
    unknown.into_iter().collect()
}

fn expected_range_message(unit: SynthUnit, min: f64, max: f64) -> String {
    match unit {
        SynthUnit::Fraction => {
            format!("unitless linear value in {min}..{max} (not dB or a percent suffix)")
        }
        SynthUnit::Percent => {
            format!("percent value in {min}..{max} (bare number or % suffix)")
        }
        _ => format!("{unit:?} value in {min}..{max}"),
    }
}

fn validate_fx_spec_value(
    key: &str,
    spec: &FxParamSpec,
    value: &ParamValue,
) -> Result<f64, String> {
    if spec.kind == SynthValueKind::String {
        return match value {
            ParamValue::String(_) => Ok(0.0),
            _ => Err(format!(
                "Invalid OpenSynth FX parameter '{key}': expected a string file path; received {value:?}."
            )),
        };
    }
    let expected = expected_range_message(spec.unit, spec.min, spec.max);
    let error = || {
        format!(
            "Invalid OpenSynth FX parameter '{key}': expected {expected}; received {value:?}. Use devices_catalog with instrument builtin.open_synth and group 'fx' for the authoritative schema."
        )
    };
    let number = match (spec.unit, value) {
        (unit, ParamValue::Percentage(percent))
            if unit != SynthUnit::Percent && (0.0..=100.0).contains(percent) =>
        {
            spec.min + (*percent / 100.0) * (spec.max - spec.min)
        }
        (SynthUnit::Semitones, ParamValue::Cents(cents)) if cents.is_finite() => *cents / 100.0,
        (_, ParamValue::String(label)) if !spec.options.is_empty() => {
            let trimmed = label.trim();
            trimmed
                .parse::<f64>()
                .ok()
                .or_else(|| synth::match_enum_label(spec.options, trimmed).map(|id| id as f64))
                .ok_or_else(error)?
        }
        _ => physical_number(value, spec.unit, spec.kind).ok_or_else(error)?,
    };
    if !number.is_finite() || number < spec.min || number > spec.max {
        return Err(error());
    }
    if spec.kind == SynthValueKind::Bool && number != 0.0 && number != 1.0 {
        return Err(error());
    }
    if spec.kind == SynthValueKind::Enum {
        if number.fract() != 0.0 {
            return Err(error());
        }
        if !spec.options.iter().any(|o| o.id as f64 == number) {
            return Err(error());
        }
    }
    Ok(number)
}

/// Validate one FX parameter value against the concrete FX module schema.
///
/// Raw source-format `kParam*` keys are admitted only when `allow_raw_imported`
/// is true (an inherited slot on a source-backed patch); native presets refuse
/// unknown fields.
pub fn validate_fx_param(
    fx: &FxTypeSpec,
    field: &str,
    value: &ParamValue,
    allow_raw_imported: bool,
) -> Result<f64, String> {
    if let Some(spec) = fx.params.iter().find(|param| param.key == field) {
        return validate_fx_spec_value(&format!("{}.{field}", fx.id), spec, value);
    }
    if allow_raw_imported && synth::is_raw_imported_fx_field(field) {
        let number = match value {
            ParamValue::Number(n) if n.is_finite() => Some(*n),
            ParamValue::Bool(flag) => Some(f64::from(u8::from(*flag))),
            _ => None,
        };
        if let Some(number) = number {
            return Ok(number);
        }
        return Err(format!(
            "Invalid OpenSynth FX parameter '{}.{field}': expected a finite number",
            fx.id
        ));
    }
    let valid: Vec<_> = fx.params.iter().map(|param| param.key).collect();
    Err(format!(
        "Unknown OpenSynth FX parameter '{field}' for module '{}'. Valid parameters: {}",
        fx.id,
        valid.join(", ")
    ))
}

fn resolve_fx_type_value(value: &ParamValue) -> Option<&'static FxTypeSpec> {
    match value {
        ParamValue::String(label) => synth::find_fx_type(label),
        ParamValue::Number(index) if index.is_finite() && index.fract() == 0.0 && *index >= 0.0 => {
            synth::synth_catalog().fx_types.get(*index as usize)
        }
        _ => None,
    }
}

/// Validate one OpenSynth control with the preset's effective parameters in scope
/// so `fx.N.<field>` checks against the active module type in slot `N`.
pub fn validate_synth_value_in_context(
    key: &str,
    value: &ParamValue,
    effective_params: &[(String, ParamValue)],
) -> Result<(), String> {
    let has_external_base = effective_params
        .iter()
        .any(|(name, _)| matches!(name.as_str(), "open_synth_state_file" | "serum_file"));
    if let Some((slot, field)) = synth::parse_fx_key(key)
        && !matches!(field, "type" | "enabled")
        && let Some((_, type_value)) = effective_params
            .iter()
            .rev()
            .find(|(name, _)| synth::parse_fx_key(name) == Some((slot, "type")))
        && let Some(fx_spec) = resolve_fx_type_value(type_value)
    {
        validate_fx_param(fx_spec, field, value, has_external_base).map(|_| ())?;
        return Ok(());
    }
    if let Some((_, field)) = synth::parse_fx_key(key)
        && !matches!(field, "type" | "enabled")
        && synth::is_raw_imported_fx_field(field)
        && !has_external_base
    {
        return Err(format!(
            "Unknown OpenSynth FX parameter '{key}'. Raw source fields require a linked or state-backed patch."
        ));
    }
    validate_synth_value(key, value)
}

/// Validate controls before mutation; recognized state and assets keep their
/// loader-specific validation. Unsupported names are refused.
pub fn validate_synth_value(key: &str, value: &ParamValue) -> Result<(), String> {
    use SynthValueKind as K;
    if key.starts_with("fx.") && key != "fx.count" {
        let Some((_, field)) = synth::parse_fx_key(key) else {
            return Err(format!(
                "Unknown OpenSynth parameter '{key}'. FX slots use fx.1.<field> through fx.16.<field>."
            ));
        };
        if !matches!(field, "type" | "enabled") {
            let specs: Vec<_> = synth::fx_param_specs(field).collect();
            if specs.is_empty() {
                if synth::is_raw_imported_fx_field(field) {
                    return match value {
                        ParamValue::Number(n) if n.is_finite() => Ok(()),
                        ParamValue::Bool(_) => Ok(()),
                        _ => Err(format!(
                            "Invalid OpenSynth parameter '{key}': expected a finite number"
                        )),
                    };
                }
                return Err(format!(
                    "Unknown OpenSynth FX parameter '{key}'. Use devices_catalog with instrument builtin.open_synth and group 'fx' for supported FX parameters."
                ));
            }
            let mut last_error = None;
            for (_, spec) in specs {
                match validate_fx_spec_value(key, spec, value) {
                    Ok(_) => return Ok(()),
                    Err(error) => last_error = Some(error),
                }
            }
            return Err(last_error.unwrap_or_else(|| {
                format!("Invalid OpenSynth FX parameter '{key}': received {value:?}")
            }));
        }
    }
    let (unit, kind, min, max, enum_id) = if let Some(p) = synth::find_param(key) {
        (p.unit, p.kind, p.min, p.max, p.enum_id)
    } else if let Some((_, p)) = synth::find_family_field(key) {
        (p.unit, p.kind, p.min, p.max, p.enum_id)
    } else {
        return if unknown_synth_params(&[(key.to_string(), None)]).is_empty() {
            Ok(())
        } else {
            Err(format!(
                "Unknown OpenSynth parameter '{key}'. Use devices_catalog with instrument builtin.open_synth for supported parameter names."
            ))
        };
    };
    let expected = expected_range_message(unit, min, max);
    let error = || {
        format!(
            "Invalid OpenSynth parameter '{key}': expected {expected}; received {value:?}. Use devices_catalog with instrument builtin.open_synth and prefix '{key}' for the authoritative schema."
        )
    };
    match kind {
        K::String => {
            return if matches!(value, ParamValue::String(_)) {
                Ok(())
            } else {
                Err(error())
            };
        }
        K::Array => {
            return if matches!(value, ParamValue::Array(v) if v.iter().all(|n| n.is_finite())) {
                Ok(())
            } else {
                Err(error())
            };
        }
        _ => {}
    }
    // Synth FX type names are explicitly accepted by the loader, unlike
    // arbitrary enum labels on ordinary numeric controls.
    if key.starts_with("fx.")
        && key.ends_with(".type")
        && let ParamValue::String(label) = value
    {
        return if synth::find_fx_type(label).is_some() {
            Ok(())
        } else {
            Err(error())
        };
    }
    let number = physical_number(value, unit, kind).ok_or_else(error)?;
    if !number.is_finite() || number < min || number > max {
        return Err(error());
    }
    if kind == K::Bool && number != 0.0 && number != 1.0 {
        return Err(error());
    }
    if kind == K::Enum {
        if number.fract() != 0.0 {
            return Err(error());
        }
        if let Some(options) = enum_id.and_then(synth::find_enum)
            && !options.options.iter().any(|o| o.id as f64 == number)
        {
            return Err(error());
        }
    }
    Ok(())
}

/// The score loader receives unit-bearing values in their physical units.
/// Millisecond controls accept `ParamValue::Time(seconds)` and convert to ms.
pub(super) fn physical_number(
    value: &ParamValue,
    unit: SynthUnit,
    kind: SynthValueKind,
) -> Option<f64> {
    use ParamValue::{Bool, Cents, Db, Frequency, Number, Percentage, Time};
    match (unit, value) {
        (_, Number(n))
        | (SynthUnit::Db, Db(n))
        | (SynthUnit::Hz, Frequency(n))
        | (SynthUnit::Cents, Cents(n))
        | (SynthUnit::Seconds, Time(n))
        | (SynthUnit::Percent, Percentage(n)) => Some(*n),
        (SynthUnit::Ms, Time(seconds)) => Some(*seconds * 1000.0),
        (SynthUnit::Semitones, Cents(cents)) if cents.is_finite() => Some(*cents / 100.0),
        (_, Bool(flag)) if kind == SynthValueKind::Bool => Some(f64::from(u8::from(*flag))),
        // `SynthUnit::Fraction` stays unitless linear; `%` is rejected there.
        _ => None,
    }
}
