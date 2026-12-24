//! Shared checks for the physical values a score writes to OpenSynth.

use crate::dsp::schema::synth::{self, SynthUnit, SynthValueKind};
use oc_dsl::ast::ParamValue;

/// Parameter names the patch loader would silently ignore.
pub fn unknown_synth_params(params: &[(String, Option<String>)]) -> Vec<String> {
    let mut probe = oc_synth::synth::SynthPatch::default();
    let mut unknown = std::collections::BTreeSet::new();
    for (key, _) in params {
        let asset_key = oc_synth::synth::PROJECT_ASSET_KEYS.contains(&key.as_str());
        let trim_key = key == oc_synth::synth::LOUDNESS_TRIM_PARAM;
        if !asset_key
            && !trim_key
            && !oc_synth::synth::is_array_param(key)
            && !probe.set_param(key, 0.0)
        {
            unknown.insert(key.clone());
        }
    }
    unknown.into_iter().collect()
}

/// Validate controls before mutation; recognized state and assets keep their
/// loader-specific validation. Unsupported names are refused.
pub fn validate_synth_value(key: &str, value: &ParamValue) -> Result<(), String> {
    use SynthUnit as U;
    use SynthValueKind as K;
    if key == oc_synth::synth::LOUDNESS_TRIM_PARAM {
        return match value {
            ParamValue::Number(db) | ParamValue::Db(db)
                if db.is_finite() && (10.0_f64.powf(db / 20.0)).is_normal() =>
            {
                Ok(())
            }
            _ => Err(format!(
                "Invalid OpenSynth parameter '{key}': expected a finite gain in dB"
            )),
        };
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
    let expected = if matches!(unit, U::Percent | U::Fraction) {
        format!("unitless linear value in {min}..{max} (not dB or a percent suffix)")
    } else {
        format!("{:?} value in {min}..{max}", unit)
    };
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
        return if synth::synth_catalog()
            .fx_types
            .iter()
            .any(|fx| fx.id == label)
        {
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
pub(super) fn physical_number(
    value: &ParamValue,
    unit: SynthUnit,
    kind: SynthValueKind,
) -> Option<f64> {
    use ParamValue::{Bool, Cents, Db, Frequency, Number, Time};
    match (unit, value) {
        (_, Number(n))
        | (SynthUnit::Db, Db(n))
        | (SynthUnit::Hz, Frequency(n))
        | (SynthUnit::Cents, Cents(n))
        | (SynthUnit::Seconds, Time(n)) => Some(*n),
        (_, Bool(flag)) if kind == SynthValueKind::Bool => Some(f64::from(u8::from(*flag))),
        // The score loader does not scale percentages for a synth parameter.
        _ => None,
    }
}
