//! Resolve a declared OpenSynth key without rewriting the authored document.
//! The physical value contract is independent of playback and DSP mapping.
use super::*;
use crate::controller::BendInterval;
use oc_device_schema::synth::{self, SynthNumericDomain, SynthUnit, SynthValueKind};

impl PresetSource {
    pub(super) fn is_open_synth(&self) -> bool {
        matches!(self, Self::Device { kind: DeviceKind::Builtin, plugin, .. }
            if plugin.as_deref().is_none_or(|id| id == synth::SYNTH_PLUGIN_ID))
    }
}

/// Normalize only identities confirmed by the catalogue. Multiple concrete
/// IDs can share one description (for example env3 and env4).
pub(super) fn bind(key: &mut String) -> bool {
    if let Some(param) = synth::find_param(key) {
        // Oscillator A uses the original global unison controls. The
        // catalogue lists those spellings as IDs on the same descriptor.
        let shared_unison = matches!(
            param.canonical(),
            "osc.a.unison" | "osc.a.detune" | "osc.a.width"
        );
        if shared_unison || param.aliases.contains(&key.as_str()) {
            *key = param.canonical().to_owned();
        }
        return true;
    }
    let Some(family) = synth::find_family(key) else {
        return false;
    };
    let start = family.prefix.len();
    let digits = key[start..].split('.').next().unwrap_or_default();
    if digits.starts_with('0') && digits.len() > 1 {
        // A zero-based family still needs one digit for its first slot.
        let keep = digits.trim_start_matches('0').len().max(1);
        key.replace_range(start..start + digits.len() - keep, "");
    }
    true
}

pub(super) struct SynthControl {
    pub domain: SynthNumericDomain,
    unit: SynthUnit,
    kind: SynthValueKind,
}

impl SynthControl {
    pub fn new(name: &str) -> Option<Self> {
        let (unit, kind, min, max, default) = synth::find_param(name)
            .map(|param| (param.unit, param.kind, param.min, param.max, param.default))
            .or_else(|| {
                synth::find_family_field(name)
                    .map(|(_, field)| (field.unit, field.kind, field.min, field.max, field.default))
            })?;
        let domain = match synth::numeric_domain(name) {
            Some(domain) => domain,
            None if kind == SynthValueKind::Array => SynthNumericDomain { min, max, default },
            None => return None,
        };
        Some(Self { domain, unit, kind })
    }

    pub fn discrete(&self) -> bool {
        matches!(self.kind, SynthValueKind::Enum | SynthValueKind::Bool)
    }

    pub fn accepts_assignment(&self, value: &Value) -> bool {
        if self.kind == SynthValueKind::Array {
            return matches!(
                value,
                Value::Array(items)
                    if !items.is_empty()
                        && items.len() <= 256
                        && items.iter().all(|n| n.is_finite()
                            && (self.domain.min..=self.domain.max).contains(n))
            );
        }
        // The loader owns textual enum spellings, including imported patches.
        (self.kind == SynthValueKind::Enum && matches!(value, Value::Text(_) | Value::Symbol(_)))
            || self.native(value).is_some()
    }

    // The general score adapter converts both pitch spellings to cents.
    // Keep the authored dimension until we know the patch's storage unit.
    pub fn native(&self, value: &Value) -> Option<f64> {
        let native = match (self.unit, value) {
            (_, Value::Number(n)) => *n,
            (_, Value::Level(Level::Percent(n))) if (0.0..=100.0).contains(n) => {
                self.domain.denormalize_linear(*n / 100.)?
            }
            (_, Value::Bool(b)) if self.kind == SynthValueKind::Bool => f64::from(u8::from(*b)),
            (SynthUnit::Hz, Value::Hertz(n))
            | (SynthUnit::Db, Value::Level(Level::Db(n)))
            | (SynthUnit::Semitones, Value::Semitones(n))
            | (SynthUnit::Cents, Value::Cents(n)) => *n,
            (SynthUnit::Hz, Value::Kilohertz(n)) => *n * 1000.,
            (SynthUnit::Seconds, Value::Seconds(t)) => t.to_f64(),
            (SynthUnit::Ms, Value::Seconds(t)) => t.to_f64() * 1000.,
            (SynthUnit::Cents, Value::Semitones(n)) => {
                BendInterval::from_semitones(*n).point().as_f64()?
            }
            (SynthUnit::Semitones, Value::Cents(n)) => BendInterval::from_cents(*n).semitones(),
            _ => return None,
        };
        (self.domain.min..=self.domain.max)
            .contains(&native)
            .then_some(native)
    }
}
