//! Controller-event conversion and resolution.
//!
//! Authored controller events stay typed on the clip containers. This module is
//! the single place that turns a percentage into seven bits, resolves a bend
//! against a preset's range, and projects one authored event onto the existing
//! typed [`ChannelCommand`] shape for later engine consumption.

use crate::ast::{ControllerEvent, ControllerKind, NoteEvent, PitchBendValue};
use crate::performance::ChannelCommand;

/// Standard MIDI pitch-bend sensitivity when a preset omits `bend_range:`.
pub const DEFAULT_BEND_RANGE_SEMITONES: f64 = 2.0;
/// Lowest raw signed 14-bit pitch-bend value.
pub const RAW_BEND_MIN: i16 = -8192;
/// Highest raw signed 14-bit pitch-bend value.
pub const RAW_BEND_MAX: i16 = 8191;
/// Largest pitch-bend range accepted for a preset, matching the engine clamp.
pub const MAX_BEND_RANGE_SEMITONES: f64 = 96.0;

/// Convert a controller percentage to its 7-bit value, rounding once.
///
/// `%` is a fraction of 127: `50%` is 63.5, which rounds to 64.
pub fn percent_to_7bit(percent: f64) -> Result<u8, String> {
    if !percent.is_finite() || !(0.0..=100.0).contains(&percent) {
        return Err(format!("percentage {percent} is outside 0%..=100%"));
    }
    let scaled = (percent * 127.0 / 100.0).round();
    if !(0.0..=127.0).contains(&scaled) {
        return Err(format!("percentage {percent}% is outside 0..=127"));
    }
    Ok(scaled as u8)
}

/// Convert authored bend semitones to raw signed 14-bit using `range`.
///
/// Mirrors the MIDI wire convention: positive full scale saturates at 8191.
pub fn semitones_to_raw_bend(semitones: f64, range: f64) -> Result<i16, String> {
    if !semitones.is_finite() {
        return Err("bend semitones must be finite".into());
    }
    if !range.is_finite() || range <= 0.0 || range > MAX_BEND_RANGE_SEMITONES {
        return Err(format!(
            "bend range {range} must be above 0 and at most {MAX_BEND_RANGE_SEMITONES} semitones"
        ));
    }
    if semitones.abs() > range + 1e-9 {
        return Err(format!(
            "bend {semitones}st is outside the preset's {range}st range"
        ));
    }
    let raw = (semitones / range * 8192.0)
        .round()
        .clamp(f64::from(RAW_BEND_MIN), f64::from(RAW_BEND_MAX));
    Ok(raw as i16)
}

/// Convert a raw signed 14-bit bend to semitones for `range`.
pub fn raw_bend_to_semitones(raw: i16, range: f64) -> f64 {
    f64::from(raw) / 8192.0 * range
}

impl NoteEvent {
    /// Resolved 1-based MIDI channel shared by this note's on and off.
    pub fn resolved_channel(&self, inherited: Option<u8>) -> u8 {
        self.channel.or(inherited).unwrap_or(1)
    }
}

impl ControllerEvent {
    /// Resolved 1-based MIDI channel for this controller event.
    pub fn resolved_channel(&self, inherited: Option<u8>) -> u8 {
        self.channel.or(inherited).unwrap_or(1)
    }

    /// Project this typed event onto the typed wire command shape.
    ///
    /// `bend_range_semitones` resolves a semitone bend; a raw bend ignores it.
    pub fn to_channel_command(&self, bend_range_semitones: f64) -> Result<ChannelCommand, String> {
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
                    PitchBendValue::Raw { value } => *value,
                },
            },
            ControllerKind::ChannelPressure { pressure } => ChannelCommand::ChannelPressure {
                pressure: *pressure,
            },
            ControllerKind::PolyPressure { note, pressure } => ChannelCommand::PolyPressure {
                note: note
                    .checked_to_midi()
                    .ok_or_else(|| format!("pitch {} is outside MIDI 0..=127", note.to_text()))?,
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
        assert!(percent_to_7bit(100.1).is_err());
        assert!(percent_to_7bit(-1.0).is_err());
        assert!(percent_to_7bit(f64::NAN).is_err());
    }

    #[test]
    fn semitone_bend_converts_against_the_range() {
        assert_eq!(semitones_to_raw_bend(-2.0, 2.0), Ok(-8192));
        assert_eq!(semitones_to_raw_bend(2.0, 2.0), Ok(8191));
        assert_eq!(semitones_to_raw_bend(0.0, 2.0), Ok(0));
        assert_eq!(semitones_to_raw_bend(-12.0, 12.0), Ok(-8192));
        assert!(semitones_to_raw_bend(2.1, 2.0).is_err());
        assert!(semitones_to_raw_bend(1.0, 0.0).is_err());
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
            modifiers: Vec::new(),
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
            modifiers: Vec::new(),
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
