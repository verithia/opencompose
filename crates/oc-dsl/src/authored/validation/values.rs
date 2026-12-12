//! Unit domains available without loading a plugin. A physical native
//! parameter needs host metadata to establish its particular range.
use super::*;
use crate::address::MixControl;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub enum ValueDomain {
    Pan,
    Level,
    Hosted,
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

impl ValueDomain {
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

    pub(super) fn accepts(self, value: &Value) -> bool {
        match (self, value) {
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

    pub(super) fn hint(self) -> &'static str {
        match self {
            Self::Pan => "Set pan to a bare number between -1 and 1.",
            Self::Level => "Use dB, -inf or a nonnegative percentage for a level.",
            Self::Hosted => {
                "Use a normalized value from 0 to 1, 0% to 100%, or a supported physical unit."
            }
        }
    }
}
