//! Controller-event conversion and resolution.
//!
//! Authored controller events stay typed on the clip containers. This module is
//! the single DSL place that turns a percentage into seven bits, resolves a bend
//! against a preset's range, and projects one authored event onto the existing
//! typed [`ChannelCommand`] shape for later engine consumption.

use crate::ast::{ControllerEvent, ControllerKind, NoteEvent, PitchBendValue};
use crate::performance::ChannelCommand;
use oc_device_schema::midi::{
    BEND_RANGE_MAX_SEMITONES, BEND_RANGE_MIN_SEMITONES, DEFAULT_CHANNEL, PITCH_BEND_MAX,
    PITCH_BEND_MIN, SEVEN_BIT_MAX, SEVEN_BIT_MIN,
};

/// Why a controller value could not be converted.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ControlValueError {
    /// Percentage is non-finite or outside 0%..=100%.
    PercentOutsideRange,
    /// A channel pitch lane carries musical intervals exclusively.
    MissingPitchUnit,
    /// Bend amount is not finite.
    NonFiniteBend,
    /// Bend range is outside the supported positive semitone domain.
    BendRangeOutsideRange,
    /// Bend amount exceeds the resolved range or raw 14-bit domain.
    BendOutsideRange,
    /// Poly-pressure note is outside the seven-bit MIDI note domain.
    PitchOutsideMidi,
}

impl std::fmt::Display for ControlValueError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::PercentOutsideRange => formatter.write_str("percentage is outside 0%..=100%"),
            Self::MissingPitchUnit => formatter.write_str("write a pitch interval with st or ct"),
            Self::NonFiniteBend => formatter.write_str("bend semitones must be finite"),
            Self::BendRangeOutsideRange => write!(
                formatter,
                "bend range must be above {} and at most {BEND_RANGE_MAX_SEMITONES} semitones",
                BEND_RANGE_MIN_SEMITONES
            ),
            Self::BendOutsideRange => formatter.write_str("bend value is outside its range"),
            Self::PitchOutsideMidi => formatter.write_str("pitch is outside MIDI 0..=127"),
        }
    }
}

impl std::error::Error for ControlValueError {}

/// Musical pitch displacement, independent of a receiver's wheel sensitivity.
/// The automation AST stores this as an explicit cent value.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct BendInterval(f64);

impl BendInterval {
    pub fn from_cents(cents: f64) -> Self {
        Self(cents)
    }

    pub fn from_semitones(semitones: f64) -> Self {
        Self(semitones * 100.0)
    }

    pub fn from_wire(wheel: i16, range: f64) -> Self {
        Self::from_semitones(raw_bend_to_semitones(wheel, range))
    }

    pub fn from_point(value: &crate::ast::ParamValue) -> Result<Self, ControlValueError> {
        match value {
            crate::ast::ParamValue::Cents(cents) => Ok(Self::from_cents(*cents)),
            _ => Err(ControlValueError::MissingPitchUnit),
        }
    }

    pub fn point(self) -> crate::ast::ParamValue {
        crate::ast::ParamValue::Cents(self.0)
    }

    pub fn semitones(self) -> f64 {
        self.0 / 100.0
    }

    pub fn validate(self, range: f64) -> Result<(), ControlValueError> {
        check_bend_range(self.semitones(), range)
    }

    pub fn to_wire(self, range: f64) -> Result<i16, ControlValueError> {
        semitones_to_raw_bend(self.semitones(), range)
    }
}

/// Convert a controller percentage to its 7-bit value, rounding once.
///
/// `%` is a fraction of 127: `50%` is 63.5, which rounds to 64.
pub fn percent_to_7bit(percent: f64) -> Result<u8, ControlValueError> {
    if !percent.is_finite() || !(0.0..=100.0).contains(&percent) {
        return Err(ControlValueError::PercentOutsideRange);
    }
    let scaled = (percent * f64::from(SEVEN_BIT_MAX) / 100.0).round();
    if !(f64::from(SEVEN_BIT_MIN)..=f64::from(SEVEN_BIT_MAX)).contains(&scaled) {
        return Err(ControlValueError::PercentOutsideRange);
    }
    Ok(scaled as u8)
}

/// Convert authored bend semitones to raw signed 14-bit using `range`.
///
/// Mirrors the MIDI wire convention: positive full scale saturates at 8191.
pub fn semitones_to_raw_bend(semitones: f64, range: f64) -> Result<i16, ControlValueError> {
    check_bend_range(semitones, range)?;
    Ok(oc_device_schema::midi::semitones_to_pitch_bend(
        semitones, range,
    ))
}

fn check_bend_range(semitones: f64, range: f64) -> Result<(), ControlValueError> {
    if !semitones.is_finite() {
        return Err(ControlValueError::NonFiniteBend);
    }
    if !range.is_finite() || range <= BEND_RANGE_MIN_SEMITONES || range > BEND_RANGE_MAX_SEMITONES {
        return Err(ControlValueError::BendRangeOutsideRange);
    }
    if semitones.abs() > range + 1e-9 {
        return Err(ControlValueError::BendOutsideRange);
    }
    Ok(())
}

/// Convert a raw signed 14-bit bend to semitones for `range`.
pub fn raw_bend_to_semitones(raw: i16, range: f64) -> f64 {
    oc_device_schema::midi::pitch_bend_to_semitones(raw, range)
}

impl NoteEvent {
    /// Resolved 1-based MIDI channel shared by this note's on and off.
    pub fn resolved_channel(&self, inherited: Option<u8>) -> u8 {
        self.channel.or(inherited).unwrap_or(DEFAULT_CHANNEL)
    }
}

/// Which channel events the clip adapter owns. The MIDI lane fallback
/// must preserve that stream, including exact timing and entry chase.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum ControlReceiver {
    Unavailable,
    Pedal,
    OpenSynth,
}

impl ControlReceiver {
    pub fn schedules(self, control: &ControllerKind) -> bool {
        match control {
            // Keep unsupported half-pedal values on the checked path so
            // they fail instead of falling through to a binary lane.
            ControllerKind::ControlChange { controller: 64, .. } => self != Self::Unavailable,
            _ => self == Self::OpenSynth && control.held_control().is_some(),
        }
    }
}

/// Channel state whose latest value can be chased at placement entry.
/// Note-specific expression, raw wheel streams and channel mode commands
/// require different lifetime and ownership rules.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum HeldControl {
    Sustain,
    ModWheel,
    Timbre,
    Pressure,
}

impl HeldControl {
    /// Nearest seven-bit representation of the receiver's initial state.
    pub fn initial(self) -> u8 {
        match self {
            Self::Timbre => oc_device_schema::midi::SEVEN_BIT_CENTER,
            _ => 0,
        }
    }

    /// Channel pressure has its own status byte, not a CC number.
    pub fn cc_number(self) -> Option<u8> {
        match self {
            Self::Sustain => Some(64),
            Self::ModWheel => Some(1),
            Self::Timbre => Some(74),
            Self::Pressure => None,
        }
    }

    pub fn message(self, value: u8) -> ControllerKind {
        match self.cc_number() {
            Some(controller) => ControllerKind::ControlChange { controller, value },
            None => ControllerKind::ChannelPressure { pressure: value },
        }
    }
}

impl ControllerKind {
    pub fn held_control(&self) -> Option<(HeldControl, u8)> {
        let (kind, value) = match *self {
            Self::ControlChange {
                controller: 1,
                value,
            } => (HeldControl::ModWheel, value),
            Self::ControlChange {
                controller: 74,
                value,
            } => (HeldControl::Timbre, value),
            Self::ChannelPressure { pressure } => (HeldControl::Pressure, pressure),
            _ => (HeldControl::Sustain, self.binary_sustain()?),
        };
        (value <= SEVEN_BIT_MAX).then_some((kind, value))
    }

    /// Sustain values with a lossless mapping to a binary pedal receiver.
    /// Half-pedal and selective holds need their own capability checks.
    pub fn binary_sustain(&self) -> Option<u8> {
        match self {
            Self::ControlChange {
                controller: 64,
                value,
            } if matches!(*value, SEVEN_BIT_MIN | SEVEN_BIT_MAX) => Some(*value),
            _ => None,
        }
    }
}

impl ControllerEvent {
    /// Resolved 1-based MIDI channel for this controller event.
    pub fn resolved_channel(&self, inherited: Option<u8>) -> u8 {
        self.channel.or(inherited).unwrap_or(DEFAULT_CHANNEL)
    }

    /// Project this typed event onto the typed wire command shape.
    ///
    /// `bend_range_semitones` resolves a semitone bend; a raw bend must already
    /// lie inside the signed 14-bit domain.
    pub fn to_channel_command(
        &self,
        bend_range_semitones: f64,
    ) -> Result<ChannelCommand, ControlValueError> {
        Ok(match &self.kind {
            ControllerKind::ControlChange { controller, value } => ChannelCommand::ControlChange {
                controller: *controller,
                value: *value,
            },
            ControllerKind::PitchBend { value } => ChannelCommand::PitchBend {
                value: match value {
                    PitchBendValue::Semitones { semitones } => {
                        semitones_to_raw_bend(*semitones, bend_range_semitones)?
                    }
                    PitchBendValue::Raw { value } => {
                        if !(*value >= PITCH_BEND_MIN && *value <= PITCH_BEND_MAX) {
                            return Err(ControlValueError::BendOutsideRange);
                        }
                        *value
                    }
                },
            },
            ControllerKind::ChannelPressure { pressure } => ChannelCommand::ChannelPressure {
                pressure: *pressure,
            },
            ControllerKind::PolyPressure { note, pressure } => ChannelCommand::PolyPressure {
                note: note
                    .checked_to_midi()
                    .ok_or(ControlValueError::PitchOutsideMidi)?,
                pressure: *pressure,
            },
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ast::*;

    #[test]
    fn percent_rounds_once_and_matches_numeric_control_values() {
        assert_eq!(percent_to_7bit(0.0), Ok(0));
        assert_eq!(percent_to_7bit(50.0), Ok(64));
        assert_eq!(percent_to_7bit(80.0), Ok(102));
        assert_eq!(percent_to_7bit(40.0), Ok(51));
        assert_eq!(percent_to_7bit(100.0), Ok(127));
        assert_eq!(
            percent_to_7bit(100.1),
            Err(ControlValueError::PercentOutsideRange)
        );
        assert_eq!(
            percent_to_7bit(-1.0),
            Err(ControlValueError::PercentOutsideRange)
        );
        assert_eq!(
            percent_to_7bit(f64::NAN),
            Err(ControlValueError::PercentOutsideRange)
        );
    }

    #[test]
    fn semitone_bend_converts_against_the_range() {
        assert_eq!(semitones_to_raw_bend(-2.0, 2.0), Ok(-8192));
        assert_eq!(semitones_to_raw_bend(2.0, 2.0), Ok(8191));
        assert_eq!(semitones_to_raw_bend(0.0, 2.0), Ok(0));
        assert_eq!(semitones_to_raw_bend(-12.0, 12.0), Ok(-8192));
        assert_eq!(
            semitones_to_raw_bend(2.1, 2.0),
            Err(ControlValueError::BendOutsideRange)
        );
        assert_eq!(
            semitones_to_raw_bend(1.0, 0.0),
            Err(ControlValueError::BendRangeOutsideRange)
        );
        assert_eq!(raw_bend_to_semitones(4096, 2.0), 1.0);
    }

    #[test]
    fn typed_event_projects_to_the_typed_command_shape() {
        let event = ControllerEvent {
            start_beat: 0.0,
            position: None,
            channel: Some(3),
            kind: ControllerKind::PitchBend {
                value: PitchBendValue::Semitones { semitones: -2.0 },
            },
        };
        assert_eq!(event.resolved_channel(None), 3);
        assert_eq!(
            event.to_channel_command(2.0),
            Ok(ChannelCommand::PitchBend { value: -8192 })
        );
        let poly = ControllerEvent {
            start_beat: 0.0,
            position: None,
            channel: None,
            kind: ControllerKind::PolyPressure {
                note: Pitch::from_text("C4").unwrap(),
                pressure: 51,
            },
        };
        assert_eq!(poly.resolved_channel(Some(2)), 2);
        assert_eq!(
            poly.to_channel_command(2.0),
            Ok(ChannelCommand::PolyPressure {
                note: 60,
                pressure: 51
            })
        );
    }
}
