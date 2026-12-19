//! A mapped clip stores raw numeric inputs. Only the resolved effect knows
//! the unit and range of the values after the transfer.
use super::*;
use crate::automation;
use oc_device_schema::{ParamKind, effect_slot::SlotControl};

impl AutomationClip {
    pub(super) fn mapped_bounds(&self) -> Result<Option<(f64, f64)>, String> {
        let Some(mapping) = self.value_mapping else {
            return Ok(None);
        };
        if self.target.effect_selector().is_none()
            || !matches!(
                self.target.parameter_identity(),
                Some(ParameterIdentity::SchemaPath(_))
            )
            || self.target.selects_non_main_output()
            || self.mode.unwrap_or_default() != LaneMode::Envelope
            || self.lfo.is_some()
            || self.amount.is_some()
        {
            return Err("mapping requires an envelope on a continuous effect parameter".into());
        }
        for p in &self.points {
            if p.playback_curve().is_err()
                || p.tension
                    .is_some_and(|t| p.curve != Some(Curve::Smooth) || !(0.0..=1.0).contains(&t))
                || p.curvature.is_some_and(|k| {
                    p.curve != Some(Curve::Exponential)
                        || !oc_device_schema::automation_curves::valid_curvature(k)
                })
            {
                return Err("unsupported mapped automation segment".into());
            }
        }
        let inputs = self.points.iter().map(|p| match p.value {
            Value::Number(value) => Some(value),
            _ => None,
        });
        automation::mapped_input_bounds(mapping, inputs, None).map(Some)
    }
}

pub(super) fn check_receiver(
    effect: &EffectType,
    parameter: &str,
    bounds: (f64, f64),
) -> Result<(), String> {
    let id = effect.device_id();
    if parameter != SlotControl::WET_ID
        && !id
            .and_then(oc_device_schema::find_device)
            .and_then(|device| device.param(parameter))
            .is_some_and(|p| p.kind == ParamKind::Continuous && p.steps.is_none())
    {
        return Err("mapping requires a continuous effect parameter with a known range".into());
    }
    automation::validate_mapped_bounds(parameter, id, Some(bounds))
}
