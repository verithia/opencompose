//! Unit domains available without loading a plugin. A physical native
//! parameter needs host metadata to establish its particular range.
use super::*;
use crate::address::{CanonicalParameter, CanonicalPoint, MixControl};
use oc_device_schema::{ParamSchema, effect_slot::SlotControl};
use synth_control::{Advisory, SynthControl};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub enum ValueDomain {
    Pan,
    Level,
    Hosted,
    NormalizedHosted,
    Synth,
    DynamicEqWidth,
    DynamicEqWidthWithQ,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub enum ValueSubject {
    Automation {
        target: Address,
        point: PointId,
        #[serde(skip_serializing_if = "Option::is_none")]
        canonical_key: Option<String>,
    },
    Assignment {
        device: Device,
        parameter: ParameterIdentity,
        name: String,
        key: String,
    },
}

impl std::fmt::Display for ValueSubject {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Automation {
                target,
                canonical_key,
                ..
            } => {
                write!(f, "automation target {target}")?;
                if let Some(key) = canonical_key {
                    write!(f, " (parameter '{key}')")?;
                }
                Ok(())
            }
            Self::Assignment {
                device, name, key, ..
            } => {
                let kind = match device {
                    Device::Preset(_) => "preset",
                    Device::Effect(_) => "effect",
                };
                write!(f, "{kind} '{name}' parameter '{key}'")
            }
        }
    }
}

pub(super) enum ValueRule {
    Pan,
    Level,
    Hosted,
    NormalizedHosted,
    Synth {
        control: SynthControl,
        declares_patch: bool,
    },
    Effect(&'static ParamSchema),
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

    pub(super) fn invalid_point(
        &self,
        target: &Address,
        point: PointId,
        resolved: &CanonicalPoint,
    ) -> FindingKind {
        let domain = match self {
            Self::Effect(param) => return invalid_control(&target.to_string(), param),
            Self::Pan => ValueDomain::Pan,
            Self::Level => ValueDomain::Level,
            Self::Hosted => ValueDomain::Hosted,
            Self::NormalizedHosted => ValueDomain::NormalizedHosted,
            Self::Synth { .. } => ValueDomain::Synth,
        };
        let canonical_key = match (self, resolved) {
            (
                Self::Synth { .. },
                CanonicalPoint::InstrumentParameter {
                    parameter: CanonicalParameter::Schema(key),
                },
            ) if target
                .parameter_identity()
                .is_some_and(|p| p.canonical_text() != *key) =>
            {
                Some(key.clone())
            }
            _ => None,
        };
        FindingKind::InvalidValue {
            domain,
            subject: ValueSubject::Automation {
                target: target.clone(),
                point,
                canonical_key,
            },
            expected: match self {
                Self::Synth { control, .. } => control.expectation(),
                _ => domain.expectation().to_owned(),
            },
        }
    }

    pub(super) fn synth_advisory(
        &self,
        target: &CanonicalPoint,
        value: &Value,
    ) -> Option<FindingKind> {
        let Self::Synth {
            control,
            declares_patch,
        } = self
        else {
            return None;
        };
        let CanonicalPoint::InstrumentParameter {
            parameter: CanonicalParameter::Schema(key),
        } = target
        else {
            return None;
        };
        control
            .advisory(value, *declares_patch)
            .map(|advisory| advisory.finding(key))
    }

    pub(super) fn accepts(&self, value: &Value) -> bool {
        match (self, value) {
            (Self::Effect(param), _) => value
                .scalar()
                .is_some_and(|v| v.control_value(param).is_some()),
            (Self::Synth { control, .. }, _) => control.native(value).is_some(),
            (Self::Pan, Value::Number(n)) => super::super::valid_pan(*n),
            (Self::Level, Value::Level(Level::Percent(n))) => n.is_finite() && *n >= 0.,
            (Self::Level | Self::Hosted, Value::Level(Level::Silence)) => true,
            (Self::Level | Self::Hosted, Value::Level(Level::Db(n))) => n.is_finite(),
            (Self::NormalizedHosted, _) => {
                super::super::hosted_receiver::normalized_automation_value(value).is_some()
            }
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

impl Advisory {
    pub(super) fn finding(self, key: &str) -> FindingKind {
        match self {
            Self::NoOp(choice) => FindingKind::UnsupportedSynthControl {
                control: match choice {
                    Some(label) => format!("selection '{label}' for '{key}'"),
                    None => format!("parameter '{key}'"),
                },
            },
            Self::MissingSource(waveform) => FindingKind::MissingSynthSource {
                parameter: key.to_owned(),
                waveform,
            },
        }
    }
}

fn invalid_control(effect: &str, param: &ParamSchema) -> FindingKind {
    let unit = param.unit.as_str();
    FindingKind::InvalidEffectValue {
        effect: effect.into(),
        parameter: param.id.into(),
        expected: format!("{}{unit} to {}{unit}", param.min, param.max),
    }
}

pub(super) fn invalid_insert(effect: &Effect, key: &str, value: &Value) -> Option<FindingKind> {
    if key == "bypass" || key == SlotControl::WET_ID {
        return None;
    }
    let controls = effect.device.scalar_controls()?;
    let label = effect
        .label
        .as_deref()
        .unwrap_or_else(|| effect.device.lane_name());
    match controls.param(key) {
        Some(param) => {
            let native = value.scalar().and_then(|v| v.insert_value(param));
            native.is_none().then(|| invalid_control(label, param))
        }
        None => Some(FindingKind::InvalidEffectValue {
            effect: label.into(),
            parameter: key.into(),
            expected: "a declared device control".into(),
        }),
    }
}

impl ValueDomain {
    pub(super) fn expectation(self) -> &'static str {
        match self {
            Self::Pan => "a bare number from -1 to 1",
            Self::Level => "dB, -inf, or a nonnegative percentage",
            Self::Hosted => {
                "a normalized number from 0 to 1, 0% to 100%, or a supported physical unit"
            }
            Self::NormalizedHosted => "a normalized number from 0 to 1 or 0% to 100%",
            Self::Synth => "the declared synth parameter unit and range",
            Self::DynamicEqWidth => {
                "a width from 0 to 8 octaves on a bell, notch, or band-pass filter"
            }
            Self::DynamicEqWidthWithQ => "a zero width when an explicit Q is set",
        }
    }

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
            Self::NormalizedHosted => "Use a normalized number from 0 to 1 or 0% to 100%.",
            Self::Pan => "Set pan to a bare number between -1 and 1.",
            Self::Level => "Use dB, -inf or a nonnegative percentage for a level.",
            Self::Hosted => {
                "Use a normalized value from 0 to 1, 0% to 100%, or a supported physical unit."
            }
        }
    }
}

impl Effect {
    /// Validate the authored controls before lowering effect parameters.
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
            let kind = match fields.get(format!("{band}_type").as_str()) {
                None => Some(0),
                Some(Value::Text(label) | Value::Symbol(label)) => {
                    oc_device_schema::dynamic_eq_band_code(label)
                }
                _ => None,
            };
            use oc_device_schema::DynamicEqWidthError;
            let domain = match (width, kind) {
                (Some(0.0), _) => return None,
                (Some(width), Some(kind)) => match oc_device_schema::validate_dynamic_eq_width(
                    kind,
                    width,
                    fields.contains_key(format!("{band}_q").as_str()),
                ) {
                    Ok(()) => return None,
                    Err(DynamicEqWidthError::ExplicitQ) => ValueDomain::DynamicEqWidthWithQ,
                    Err(DynamicEqWidthError::UnsupportedShape) => ValueDomain::DynamicEqWidth,
                },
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
                    name: effect
                        .label
                        .as_deref()
                        .unwrap_or_else(|| effect.device.lane_name())
                        .into(),
                    key: parameter.canonical_text(),
                },
                expected: domain.expectation().into(),
            },
        )?;
    }
    Ok(())
}
