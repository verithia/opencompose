//! Unit domains available without loading a plugin. A physical native
//! parameter needs host metadata to establish its particular range.
use super::*;
use crate::address::MixControl;
use synth_control::SynthControl;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub enum ValueDomain {
    Pan,
    Level,
    Hosted,
    Synth,
    DynamicEqWidth,
    DynamicEqWidthWithQ,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub enum ValueSubject {
    Automation {
        target: Address,
        point: PointId,
    },
    Assignment {
        device: Device,
        parameter: ParameterIdentity,
    },
}

pub(super) enum ValueRule {
    Pan,
    Level,
    Hosted,
    Synth(SynthControl),
}

impl ValueRule {
    pub(super) fn target(address: &Address) -> Option<Self> {
        match address.mix_control() {
            Some(MixControl::Pan) => Some(Self::Pan),
            Some(MixControl::Vol | MixControl::To { .. }) => Some(Self::Level),
            None if matches!(address, Address::MasterMix { .. }) => Some(Self::Level),
            None if address
                .parameter_identity()
                .is_some_and(ParameterIdentity::is_hosted) =>
            {
                Some(Self::Hosted)
            }
            None => None,
        }
    }

    pub(super) fn domain(&self) -> ValueDomain {
        match self {
            Self::Pan => ValueDomain::Pan,
            Self::Level => ValueDomain::Level,
            Self::Hosted => ValueDomain::Hosted,
            Self::Synth(_) => ValueDomain::Synth,
        }
    }

    pub(super) fn accepts(&self, value: &Value) -> bool {
        match (self, value) {
            (Self::Synth(control), _) => control.native(value).is_some(),
            (Self::Pan, Value::Number(n)) => super::super::valid_pan(*n),
            (Self::Level, Value::Level(Level::Percent(n))) => n.is_finite() && *n >= 0.,
            (Self::Level | Self::Hosted, Value::Level(Level::Silence)) => true,
            (Self::Level | Self::Hosted, Value::Level(Level::Db(n))) => n.is_finite(),
            (Self::Hosted, Value::Number(n)) => (0.0..=1.0).contains(n),
            (Self::Hosted, Value::Level(Level::Percent(n))) => (0.0..=100.0).contains(n),
            (
                Self::Hosted,
                Value::Hertz(n)
                | Value::Kilohertz(n)
                | Value::Semitones(n)
                | Value::Cents(n)
                | Value::TruePeak(n),
            ) => n.is_finite(),
            (
                Self::Hosted,
                Value::Seconds(_) | Value::Bool(_) | Value::Symbol(_) | Value::Text(_),
            ) => true,
            (Self::Hosted, Value::Ratio(a, b)) => {
                a.is_finite() && b.is_finite() && *a > 0. && *b > 0.
            }
            _ => false,
        }
    }
}

impl ValueDomain {
    pub(super) fn hint(self) -> &'static str {
        match self {
            Self::DynamicEqWidth => {
                "Use a width from 0 to 8 octaves on a bell, notch or band-pass filter. Zero selects Q."
            }
            Self::DynamicEqWidthWithQ => {
                "Omit the explicit Q on this band or set its width to zero."
            }
            Self::Synth => {
                "Use the declared synth parameter unit and range or a percentage from 0 to 100."
            }
            Self::Pan => "Set pan to a bare number between -1 and 1.",
            Self::Level => "Use dB, -inf or a nonnegative percentage for a level.",
            Self::Hosted => {
                "Use a normalized value from 0 to 1, 0% to 100%, or a supported physical unit."
            }
        }
    }
}

impl Effect {
    /// Check only authored assignments. An internal score can retain a
    /// fallback Q alongside an active width. Both validation and direct
    /// lowering must check the fields before that distinction is lost.
    pub(in crate::authored) fn invalid_eq_widths(
        &self,
    ) -> impl Iterator<Item = (usize, ValueDomain)> + '_ {
        matches!(self.device, EffectType::DynamicEq)
            .then_some(self)
            .into_iter()
            .flat_map(width_errors)
    }
}

fn width_errors(effect: &Effect) -> impl Iterator<Item = (usize, ValueDomain)> + '_ {
    let schema = oc_device_schema::find_device("dynamic-eq").expect("built-in Dynamic EQ");
    let fields: HashMap<_, _> = effect
        .attributes
        .iter()
        .filter_map(|(parameter, value)| {
            let ParameterIdentity::SchemaPath(path) = parameter else {
                return None;
            };
            let [name] = path.parts() else { return None };
            Some((name.as_str(), value))
        })
        .collect();
    effect
        .attributes
        .iter()
        .enumerate()
        .filter_map(move |(i, (parameter, value))| {
            let ParameterIdentity::SchemaPath(path) = parameter else {
                return None;
            };
            let [name] = path.parts() else { return None };
            let band = name.strip_suffix("_width")?;
            let width = schema.param(name).and_then(|param| {
                match value {
                    Value::Number(n) => Some(*n),
                    Value::Text(text) | Value::Symbol(text) => {
                        param.unit.parse_suffixed_number(text)
                    }
                    _ => None,
                }
                .filter(|n| (param.min..=param.max).contains(n))
            });
            let supported = match fields.get(format!("{band}_type").as_str()) {
                None => true, // Default bell.
                Some(Value::Text(label) | Value::Symbol(label)) => {
                    oc_device_schema::dynamic_eq_band_code(label)
                        .is_some_and(oc_device_schema::dynamic_eq_supports_width)
                }
                _ => false,
            };
            let domain = match width {
                Some(0.0) => return None,
                Some(_) if fields.contains_key(format!("{band}_q").as_str()) => {
                    ValueDomain::DynamicEqWidthWithQ
                }
                Some(_) if supported => return None,
                _ => ValueDomain::DynamicEqWidth,
            };
            Some((i, domain))
        })
}

pub(super) fn dynamic_eq_widths(effect: &Effect, site: Site, r: &mut Report) -> Check {
    let device = Device::Effect(effect.id);
    let mut spans = None;
    for (i, domain) in effect.invalid_eq_widths() {
        let parameter = &effect.attributes[i].0;
        let at = spans
            .get_or_insert_with(|| r.assignments(device).unwrap_or_default())
            .get(i)
            .map(|&(_, value)| value);
        r.issue(
            site.at(at),
            FindingKind::InvalidValue {
                domain,
                subject: ValueSubject::Assignment {
                    device,
                    parameter: parameter.clone(),
                },
            },
        )?;
    }
    Ok(())
}
