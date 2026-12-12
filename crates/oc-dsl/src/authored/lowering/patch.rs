//! Presets consume native values. Patch automation consumes normalized
//! positions. A bare number in the authored document is always native.
use super::*;
use crate::controller::BendInterval;
use oc_device_schema::synth::{
    self, SynthDspNormalization, SynthNumericDomain, SynthUnit, SynthValueKind,
};
use score::ParamValue;

pub(super) struct PatchControl<'a> {
    name: &'a str,
    domain: SynthNumericDomain,
    mapping: Option<SynthDspNormalization>,
    unit: SynthUnit,
    kind: SynthValueKind,
}

impl<'a> PatchControl<'a> {
    pub fn new(name: &'a str) -> Result<Self> {
        let bad = || gap(name, PlaybackGap::ParameterValue);
        let domain = synth::numeric_domain(name).ok_or_else(bad)?;
        let (unit, kind) = synth::find_param(name)
            .map(|param| (param.unit, param.kind))
            .or_else(|| synth::find_family_field(name).map(|(_, field)| (field.unit, field.kind)))
            .ok_or_else(bad)?;
        Ok(Self {
            name,
            domain,
            mapping: synth::dsp_normalization(name),
            unit,
            kind,
        })
    }

    pub fn discrete(&self) -> bool {
        matches!(self.kind, SynthValueKind::Enum | SynthValueKind::Bool)
    }

    // The general score adapter converts both pitch spellings to cents.
    // Keep the authored dimension until we know the patch's storage unit.
    pub fn native(&self, value: &Value) -> Result<f64> {
        let bad = || gap(self.name, PlaybackGap::ParameterValue);
        let native = match (self.unit, value) {
            (_, Value::Number(n)) => *n,
            (_, Value::Level(Level::Percent(n))) if (0.0..=100.0).contains(n) => {
                self.domain.denormalize_linear(*n / 100.).ok_or_else(bad)?
            }
            (_, Value::Bool(b)) if self.kind == SynthValueKind::Bool => f64::from(u8::from(*b)),
            (SynthUnit::Hz, Value::Hertz(n))
            | (SynthUnit::Db, Value::Level(Level::Db(n)))
            | (SynthUnit::Semitones, Value::Semitones(n))
            | (SynthUnit::Cents, Value::Cents(n)) => *n,
            (SynthUnit::Hz, Value::Kilohertz(n)) => *n * 1000.,
            (SynthUnit::Seconds, Value::Seconds(t)) => t.to_f64(),
            (SynthUnit::Ms, Value::Seconds(t)) => t.to_f64() * 1000.,
            (SynthUnit::Cents, Value::Semitones(n)) => BendInterval::from_semitones(*n)
                .point()
                .as_f64()
                .ok_or_else(bad)?,
            (SynthUnit::Semitones, Value::Cents(n)) => BendInterval::from_cents(*n).semitones(),
            _ => return Err(bad()),
        };
        (self.domain.min..=self.domain.max)
            .contains(&native)
            .then_some(native)
            .ok_or_else(bad)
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
        } else if self.discrete() || (self.domain.min == 0. && self.domain.max == 1.) {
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
