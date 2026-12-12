//! Presets consume native values. Patch automation consumes normalized
//! positions. A bare number in the authored document is always native.
use super::*;
use oc_device_schema::synth::{self, SynthDspNormalization, SynthNumericDomain, SynthValueKind};
use score::ParamValue;

pub(super) struct PatchControl<'a> {
    name: &'a str,
    domain: SynthNumericDomain,
    mapping: Option<SynthDspNormalization>,
    pub discrete: bool,
}

impl<'a> PatchControl<'a> {
    pub fn new(name: &'a str) -> Result<Self> {
        let bad = || gap(name, PlaybackGap::ParameterValue);
        let domain = synth::numeric_domain(name).ok_or_else(bad)?;
        let kind = synth::find_param(name)
            .map(|param| param.kind)
            .or_else(|| synth::find_family_field(name).map(|(_, field)| field.kind))
            .ok_or_else(bad)?;
        Ok(Self {
            name,
            domain,
            mapping: synth::dsp_normalization(name),
            discrete: matches!(kind, SynthValueKind::Enum | SynthValueKind::Bool),
        })
    }

    pub fn native_percent(&self, percent: f64) -> Result<f64> {
        if (0.0..=100.0).contains(&percent)
            && let Some(native) = self.domain.denormalize_linear(percent / 100.)
        {
            return Ok(native);
        }
        Err(gap(self.name, PlaybackGap::ParameterValue))
    }

    pub fn point(&self, value: &ParamValue) -> Result<ParamValue> {
        let bad = || gap(self.name, PlaybackGap::ParameterValue);
        let native = match value {
            ParamValue::Percentage(p) => self.native_percent(*p)?,
            ParamValue::Bool(b) => f64::from(u8::from(*b)),
            v => v.as_f64().ok_or_else(bad)?,
        };
        if !(self.domain.min..=self.domain.max).contains(&native) {
            return Err(bad());
        }
        let normalized = if let Some(mapping) = self.mapping {
            mapping.normalize(native)
        } else if self.discrete || (self.domain.min == 0. && self.domain.max == 1.) {
            self.domain.normalize_linear(native)
        } else {
            None
        }
        .ok_or_else(bad)?;
        // Use an unambiguous receiver position even when the authored
        // physical value also lies between zero and one.
        Ok(ParamValue::Percentage(normalized * 100.))
    }
}
