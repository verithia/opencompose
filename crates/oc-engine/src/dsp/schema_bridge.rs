//! Bridges the DSL's effect types and typed parameter values onto the pure
//! device schema in `oc-dsp`. Keeping this here lets `oc-dsp` stay free of any
//! dependency on the language crate.

use oc_dsl::ast::{EffectType, ParamValue};
use oc_dsp::schema::{DeviceSchema, ParamKind, ParamSchema, ParamUnit, find_device};

/// Schema for an effect device, if the catalog declares one.
pub fn device_for_effect(effect: &EffectType) -> Option<&'static DeviceSchema> {
    effect.device_id().and_then(find_device)
}

/// Resolve a named parameter of `device` and convert `value` into the device
/// unit, validating the range. Returns the numeric value in that unit.
pub fn validate_param(device: &DeviceSchema, id: &str, value: &ParamValue) -> Result<f64, String> {
    let param = device.param(id).ok_or_else(|| {
        let expected = device
            .params
            .iter()
            .map(|param| param.id)
            .collect::<Vec<_>>()
            .join(", ");
        format!(
            "effect '{}' has no parameter '{id}'; expected one of: {expected}",
            device.id
        )
    })?;
    let number = match param.kind {
        ParamKind::Bool => bool_value(value),
        ParamKind::Enum => enum_value(device.id, param, value),
        ParamKind::Continuous => param_value_in_unit(param, value),
    }
    .ok_or_else(|| {
        let expected = if param.kind == ParamKind::Enum {
            param.options.join(", ")
        } else {
            param.unit.as_str().to_string()
        };
        format!(
            "effect '{}' parameter '{}' expects {}; got {value:?}",
            device.id, param.id, expected
        )
    })?;
    if !number.is_finite() || number < param.min || number > param.max {
        return Err(format!(
            "effect '{}' parameter '{}' = {number} is outside {}..{}",
            device.id, param.id, param.min, param.max
        ));
    }
    Ok(number)
}

fn bool_value(value: &ParamValue) -> Option<f64> {
    match value {
        ParamValue::Bool(enabled) => Some(if *enabled { 1.0 } else { 0.0 }),
        ParamValue::Number(number) if *number == 0.0 || *number == 1.0 => Some(*number),
        _ => None,
    }
}

fn enum_value(device_id: &str, param: &ParamSchema, value: &ParamValue) -> Option<f64> {
    if device_id == "limiter" && param.id == "oversampling" {
        return match value {
            ParamValue::Number(number) => match *number {
                0.0 | 4.0 => Some(0.0),
                1.0 | 8.0 => Some(1.0),
                2.0 | 16.0 => Some(2.0),
                _ => None,
            },
            ParamValue::String(text) => match text.trim().to_ascii_lowercase().as_str() {
                "4x" | "4" => Some(0.0),
                "8x" | "8" => Some(1.0),
                "16x" | "16" => Some(2.0),
                _ => None,
            },
            _ => None,
        };
    }
    match value {
        ParamValue::Number(number) if number.is_finite() && number.fract() == 0.0 => Some(*number),
        ParamValue::String(text) => {
            let wanted = oc_dsp::schema::normalize_choice(text);
            param
                .options
                .iter()
                .position(|option| oc_dsp::schema::normalize_choice(option) == wanted)
                .map(|index| index as f64)
        }
        _ => None,
    }
}

fn param_value_in_unit(param: &ParamSchema, value: &ParamValue) -> Option<f64> {
    match (param.unit, value) {
        (_, ParamValue::Number(number)) => Some(*number),
        (ParamUnit::Hz, ParamValue::Frequency(hz)) => Some(*hz),
        (ParamUnit::Db, ParamValue::Db(db)) => Some(*db),
        (ParamUnit::Ms, ParamValue::Time(seconds)) => Some(*seconds * 1000.0),
        (ParamUnit::Percent, ParamValue::Percentage(percent)) => Some(*percent),
        (ParamUnit::Fraction, ParamValue::Percentage(percent)) => Some(*percent / 100.0),
        (ParamUnit::Seconds, ParamValue::Time(seconds)) => Some(*seconds),
        (ParamUnit::Cents, ParamValue::Cents(cents)) => Some(*cents),
        (ParamUnit::Ratio, ParamValue::String(text)) => parse_ratio(text),
        (ParamUnit::Octaves, ParamValue::String(text)) => param.unit.parse_suffixed_number(text),
        _ => None,
    }
}

fn parse_ratio(text: &str) -> Option<f64> {
    let (numerator, denominator) = text.split_once(':')?;
    let numerator = numerator.trim().parse::<f64>().ok()?;
    let denominator = denominator.trim().parse::<f64>().ok()?;
    (numerator.is_finite() && denominator.is_finite() && numerator > 0.0 && denominator > 0.0)
        .then_some(numerator / denominator)
}

/// Validate either a numeric device control, an insert slot control
/// (`slot/wet`, `slot/enabled`), or an inline typed asset.
pub fn validate_static_value(
    device: &DeviceSchema,
    id: &str,
    value: &ParamValue,
) -> Result<(), String> {
    if let Some(slot_control) = oc_dsp::schema::effect_slot::SlotControl::from_id(id) {
        return match slot_control {
            oc_dsp::schema::effect_slot::SlotControl::Wet => {
                let wet = match value {
                    ParamValue::Number(n) if n.is_finite() => Some(*n),
                    ParamValue::Percentage(p) if p.is_finite() => Some(*p / 100.0),
                    _ => None,
                };
                match wet {
                    Some(v)
                        if (oc_dsp::schema::effect_slot::SlotControl::WET_MIN
                            ..=oc_dsp::schema::effect_slot::SlotControl::WET_MAX)
                            .contains(&v) =>
                    {
                        Ok(())
                    }
                    _ => Err(
                        "slot/wet expects a fraction in 0..=1 or percentage in 0%..=100%".into(),
                    ),
                }
            }
            oc_dsp::schema::effect_slot::SlotControl::Enabled => {
                if bool_value(value).is_some() {
                    Ok(())
                } else {
                    Err("slot/enabled expects a boolean or 0/1 toggle".into())
                }
            }
        };
    }
    if device.id == "transfer-shaper" && id == "curve_file" {
        return match value {
            ParamValue::String(path) if !path.trim().is_empty() => Ok(()),
            _ => Err("curve_file expects a file path".into()),
        };
    }
    if device.id == "transfer-shaper" && id == "curve" {
        let ParamValue::String(text) = value else {
            return Err("curve expects inline JSON text".into());
        };
        oc_dsp::schema::transfer_curve::TransferCurve::decode(text)
            .map(|_| ())
            .map_err(|e| e.to_string())
    } else {
        validate_param(device, id, value).map(|_| ())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use oc_dsp::schema::find_device;

    #[test]
    fn dynamic_eq_bandwidth_accepts_bare_and_octave_values() {
        let device = find_device("dynamic-eq").unwrap();
        for value in [
            ParamValue::Number(1.25),
            ParamValue::String("1.25oct".into()),
        ] {
            assert_eq!(validate_param(device, "band1_width", &value).unwrap(), 1.25);
            let effect = super::super::try_create_effect(
                &EffectType::DynamicEq,
                &[("band1_width".into(), value)],
                44_100,
            )
            .unwrap();
            assert_eq!(effect.get_param("band1_width"), Some(1.25));
        }
        for value in ["1.25st", "-0.1oct", "8.1oct", "NaNoct"] {
            assert!(
                validate_param(device, "band1_width", &ParamValue::String(value.into())).is_err()
            );
        }
    }

    #[test]
    fn every_dsp_effect_has_a_schema_with_parameters() {
        for effect in [
            EffectType::Gain,
            EffectType::Eq,
            EffectType::Compression,
            EffectType::DeEsser,
            EffectType::BreathSplit,
            EffectType::Plosive,
            EffectType::Multiband,
            EffectType::Leveler,
            EffectType::Opto,
            EffectType::Fet,
            EffectType::Iron,
            EffectType::PassiveEq,
            EffectType::Doubler,
            EffectType::Exciter,
            EffectType::DuckedSend,
            EffectType::Resonance,
            EffectType::Tuner,
            EffectType::Limiter,
            EffectType::Reverb,
            EffectType::ReverbFdn,
            EffectType::Delay,
            EffectType::Chorus,
            EffectType::Saturator,
            EffectType::DynamicEq,
            EffectType::Distortion,
            EffectType::Flanger,
            EffectType::Phaser,
            EffectType::Gate,
            EffectType::StereoWidth,
        ] {
            let device = device_for_effect(&effect)
                .unwrap_or_else(|| panic!("{effect:?} has no device schema"));
            assert!(!device.params.is_empty(), "{effect:?} has no parameters");
        }
        assert!(device_for_effect(&EffectType::Plugin("x".into())).is_none());
    }

    #[test]
    fn every_device_id_round_trips_through_its_effect_type() {
        for device in oc_dsp::schema::DEVICES {
            let effect = EffectType::builtin_from_name(device.id)
                .unwrap_or_else(|| panic!("{} has no effect type", device.id));
            assert_eq!(
                device_for_effect(&effect).map(|schema| schema.id),
                Some(device.id)
            );
        }
    }

    #[test]
    fn out_of_range_parameters_are_rejected() {
        let compression = find_device("compression").unwrap();
        assert!(validate_param(compression, "threshold", &ParamValue::Db(-6.0)).is_ok());
        assert!(validate_param(compression, "threshold", &ParamValue::Db(-100.0)).is_err());
        assert!(validate_param(compression, "attack", &ParamValue::Percentage(20.0)).is_err());
        let reverb = find_device("reverb").unwrap();
        assert!(validate_param(reverb, "mix", &ParamValue::Percentage(150.0)).is_err());
        assert!(validate_param(reverb, "mix", &ParamValue::Percentage(50.0)).is_ok());
        let ratio =
            validate_param(compression, "ratio", &ParamValue::String("2:1".into())).unwrap();
        assert!((ratio - 2.0).abs() < 1e-9);
        assert!(validate_param(compression, "ratio", &ParamValue::String("2:0".into())).is_err());
    }

    #[test]
    fn compression_controls_validate() {
        let compression = find_device("compression").unwrap();
        assert!(validate_param(compression, "range", &ParamValue::Db(6.0)).is_ok());
        assert!(validate_param(compression, "range", &ParamValue::Db(61.0)).is_err());
        assert!(validate_param(compression, "stereo_link", &ParamValue::Percentage(50.0)).is_ok());
        assert!(
            validate_param(compression, "stereo_link", &ParamValue::Percentage(150.0)).is_err()
        );
        assert!(validate_param(compression, "hold", &ParamValue::Time(0.5)).is_ok());
        assert!(validate_param(compression, "hold", &ParamValue::Time(1.0)).is_err());
        assert!(validate_param(compression, "ratio_plain", &ParamValue::Number(0.6)).is_ok());
        assert!(validate_param(compression, "ratio_plain", &ParamValue::Number(1.5)).is_err());
        assert!(validate_param(compression, "attack_plain", &ParamValue::Number(0.3)).is_ok());
        assert!(validate_param(compression, "release_plain", &ParamValue::Number(0.4)).is_ok());
        assert!(validate_param(compression, "knee", &ParamValue::Db(72.0)).is_ok());
        assert!(validate_param(compression, "knee", &ParamValue::Db(80.0)).is_err());
        assert_eq!(compression.param("knee").unwrap().max, 72.0);
        assert_eq!(compression.param("ratio").unwrap().max, 100.0);
    }

    #[test]
    fn unknown_parameters_are_rejected() {
        let compression = find_device("compression").unwrap();
        assert!(validate_param(compression, "typo", &ParamValue::Number(1.0)).is_err());
        let eq = find_device("eq").unwrap();
        assert!(eq.param("freq").is_some());
        assert!(validate_param(eq, "freq", &ParamValue::Frequency(1_000.0)).is_ok());
    }

    #[test]
    fn deesser_and_multiband_enum_parameters_validate() {
        let deesser = find_device("de-esser").unwrap();
        assert_eq!(
            validate_param(
                deesser,
                "band_processing",
                &ParamValue::String("Split Band".into())
            )
            .unwrap(),
            1.0
        );
        assert_eq!(
            validate_param(
                deesser,
                "band_processing",
                &ParamValue::String("wide_band".into())
            )
            .unwrap(),
            0.0
        );
        assert!(validate_param(deesser, "stereo_link", &ParamValue::Percentage(50.0)).is_ok());
        assert_eq!(
            validate_param(
                deesser,
                "threshold_mode",
                &ParamValue::String("Relative".into())
            )
            .unwrap(),
            1.0
        );
        assert_eq!(
            validate_param(deesser, "detector", &ParamValue::String("In-band".into())).unwrap(),
            1.0
        );
        assert_eq!(
            validate_param(
                deesser,
                "sibilance_band",
                &ParamValue::String("7 kHz".into())
            )
            .unwrap(),
            3.0
        );
        assert!(
            validate_param(
                deesser,
                "sibilance_band",
                &ParamValue::String("4 kHz".into())
            )
            .is_err()
        );
        assert!(validate_param(deesser, "relative_threshold", &ParamValue::Db(-60.0)).is_err());
        assert!(validate_param(deesser, "stereo_link", &ParamValue::Percentage(150.0)).is_err());

        let multiband = find_device("multiband").unwrap();
        assert_eq!(
            validate_param(
                multiband,
                "band_count",
                &ParamValue::String("4 bands".into())
            )
            .unwrap(),
            2.0
        );
        assert_eq!(
            validate_param(multiband, "band1_ratio", &ParamValue::String("4:1".into())).unwrap(),
            4.0
        );
        assert!(
            validate_param(multiband, "band1_ratio", &ParamValue::String("4:0".into())).is_err()
        );
        assert!(validate_param(multiband, "band1_threshold", &ParamValue::Db(-24.0)).is_ok());
        assert!(validate_param(multiband, "band1_threshold", &ParamValue::Db(6.0)).is_err());
        assert_eq!(
            validate_param(multiband, "slope", &ParamValue::String("48 dB/oct".into())).unwrap(),
            4.0
        );
        assert_eq!(
            validate_param(multiband, "slope", &ParamValue::String("48dB/oct".into())).unwrap(),
            4.0
        );
        assert_eq!(
            validate_param(
                multiband,
                "phase_mode",
                &ParamValue::String("Linear".into())
            )
            .unwrap(),
            2.0
        );
        assert_eq!(
            validate_param(multiband, "band2_range", &ParamValue::Db(-6.0)).unwrap(),
            -6.0
        );
        assert!(validate_param(multiband, "band2_range", &ParamValue::Db(-61.0)).is_err());
        assert_eq!(
            validate_param(multiband, "band2_enabled", &ParamValue::Bool(false)).unwrap(),
            0.0
        );
        assert_eq!(
            validate_param(multiband, "detector", &ParamValue::String("peak".into())).unwrap(),
            0.0
        );
        assert_eq!(
            validate_param(
                multiband,
                "detector",
                &ParamValue::String("Programme".into())
            )
            .unwrap(),
            1.0
        );
        assert!(
            validate_param(multiband, "detector", &ParamValue::String("rms".into())).is_err(),
            "an option outside the schema must be refused"
        );
    }

    #[test]
    fn boolean_and_enum_parameters_validate() {
        let device = find_device("dynamic-eq").unwrap();
        assert_eq!(
            validate_param(device, "band2_enabled", &ParamValue::Bool(true)).unwrap(),
            1.0
        );
        assert_eq!(
            validate_param(device, "band2_enabled", &ParamValue::Number(0.0)).unwrap(),
            0.0
        );
        assert!(validate_param(device, "band2_enabled", &ParamValue::Number(2.0)).is_err());

        assert_eq!(
            validate_param(device, "band2_type", &ParamValue::String("Low Cut".into())).unwrap(),
            3.0
        );
        assert_eq!(
            validate_param(
                device,
                "band2_type",
                &ParamValue::String("low_shelf".into())
            )
            .unwrap(),
            1.0
        );
        assert_eq!(
            validate_param(device, "band2_type", &ParamValue::Number(5.0)).unwrap(),
            5.0
        );
        assert!(
            validate_param(device, "band2_type", &ParamValue::String("wobble".into())).is_err()
        );
        assert!(validate_param(device, "band2_type", &ParamValue::Number(7.0)).is_err());

        // Every band shares the same surface, so ids cannot silently drift.
        for band in 1..=6 {
            for field in ["enabled", "type", "freq", "threshold", "release"] {
                let id = format!("band{band}_{field}");
                assert!(device.param(&id).is_some(), "missing schema id {id}");
            }
        }
    }

    #[test]
    fn slot_controls_limiter_oversampling_and_doubler_detune_validate_consistently() {
        let limiter = find_device("limiter").unwrap();
        assert!(validate_static_value(limiter, "slot/wet", &ParamValue::Number(0.5)).is_ok());
        assert!(validate_static_value(limiter, "slot/wet", &ParamValue::Percentage(50.0)).is_ok());
        assert!(validate_static_value(limiter, "slot/wet", &ParamValue::Number(1.5)).is_err());
        assert!(validate_static_value(limiter, "slot/enabled", &ParamValue::Bool(true)).is_ok());
        assert_eq!(
            validate_param(limiter, "oversampling", &ParamValue::String("8".into())).unwrap(),
            1.0
        );
        assert_eq!(
            validate_param(limiter, "oversampling", &ParamValue::Number(16.0)).unwrap(),
            2.0
        );
        let doubler = find_device("doubler").unwrap();
        assert_eq!(
            validate_param(doubler, "detune", &ParamValue::Cents(12.5)).unwrap(),
            12.5
        );
    }
}
