//! Presets consume native values. Patch automation consumes normalized
//! positions. A bare number in the authored document is always native.
use super::super::synth_control::SynthControl;
use super::*;
use oc_device_schema::synth::{self, SynthDspNormalization};
use score::ParamValue;

pub(super) struct PatchControl<'a> {
    name: &'a str,
    control: SynthControl,
    mapping: Option<SynthDspNormalization>,
}

impl<'a> PatchControl<'a> {
    pub fn new(name: &'a str) -> Result<Self> {
        Ok(Self {
            name,
            control: SynthControl::new(name)
                .ok_or_else(|| gap(name, PlaybackGap::ParameterValue))?,
            mapping: synth::dsp_normalization(name),
        })
    }

    pub fn discrete(&self) -> bool {
        self.control.discrete()
    }

    pub fn native(&self, value: &Value) -> Result<f64> {
        self.control
            .native(value)
            .ok_or_else(|| gap(self.name, PlaybackGap::ParameterValue))
    }

    pub fn point(&self, native: f64) -> Result<ParamValue> {
        let bad = || gap(self.name, PlaybackGap::ParameterValue);
        let normalized = if let Some(mapping) = self.mapping {
            // A static patch can store rates below the automation floor.
            // Check resets as well as written points before normalization clamps.
            let (min, max) = mapping.normalization_domain().ok_or_else(bad)?;
            if !(min..=max).contains(&native) {
                return Err(bad());
            }
            mapping.normalize(native)
        } else if self.discrete()
            || (self.control.domain.min == 0. && self.control.domain.max == 1.)
        {
            self.control.domain.normalize_linear(native)
        } else {
            None
        }
        .ok_or_else(bad)?;
        // Use an unambiguous receiver position even when the authored
        // physical value also lies between zero and one.
        Ok(ParamValue::Percentage(normalized * 100.))
    }
}
