//! Shared MIDI channel, seven-bit value and pitch-bend domains.
//!
//! Public channel fields use 1–16; MIDI wire messages use 0–15. Every boundary
//! converts through this module exactly once, and pitch-bend conversions have a
//! single implementation shared by the DSL, engine and host.

/// Lowest public MIDI channel number.
pub const CHANNEL_MIN: u8 = 1;
/// Highest public MIDI channel number.
pub const CHANNEL_MAX: u8 = 16;
/// Lowest zero-based MIDI wire channel.
pub const WIRE_CHANNEL_MIN: u8 = 0;
/// Highest zero-based MIDI wire channel.
pub const WIRE_CHANNEL_MAX: u8 = 15;
/// Default public instrument channel.
pub const DEFAULT_CHANNEL: u8 = 1;
/// Public MIDI channel assigned to drum instruments by default.
pub const DRUM_CHANNEL: u8 = 10;
/// Zero-based wire channel for [`DRUM_CHANNEL`].
pub const DRUM_WIRE_CHANNEL: u8 = 9;
/// Lowest seven-bit MIDI value.
pub const SEVEN_BIT_MIN: u8 = 0;
/// Highest seven-bit MIDI value.
pub const SEVEN_BIT_MAX: u8 = 127;
/// Neutral position of a bipolar seven-bit control such as CC74.
pub const SEVEN_BIT_CENTER: u8 = 64;

/// Map both sides of the neutral detent independently. A single division
/// by 127 would turn a reset to 64 into positive modulation.
pub fn centered_control_fraction(value: u8) -> f64 {
    let value = value.min(SEVEN_BIT_MAX);
    if value <= SEVEN_BIT_CENTER {
        0.5 * f64::from(value) / f64::from(SEVEN_BIT_CENTER)
    } else {
        0.5 + 0.5 * f64::from(value - SEVEN_BIT_CENTER)
            / f64::from(SEVEN_BIT_MAX - SEVEN_BIT_CENTER)
    }
}

/// Lowest signed 14-bit pitch-bend value.
pub const PITCH_BEND_MIN: i16 = -8192;
/// Highest signed 14-bit pitch-bend value.
pub const PITCH_BEND_MAX: i16 = 8191;
/// Smallest accepted pitch-bend range in semitones.
pub const BEND_RANGE_MIN_SEMITONES: f64 = 0.0;
/// Largest accepted pitch-bend range in semitones.
pub const BEND_RANGE_MAX_SEMITONES: f64 = 96.0;
/// Default MPE pitch-bend range in semitones.
pub const MPE_BEND_RANGE_DEFAULT_SEMITONES: f64 = 48.0;
/// Standard MIDI pitch-bend sensitivity when a preset omits `bend_range:`.
pub const DEFAULT_BEND_RANGE_SEMITONES: f64 = 2.0;

/// Whether a value is a public 1–16 MIDI channel.
pub const fn is_channel(channel: u8) -> bool {
    channel >= CHANNEL_MIN && channel <= CHANNEL_MAX
}

/// Whether a value is a zero-based 0–15 MIDI wire channel.
pub const fn is_wire_channel(channel: u8) -> bool {
    channel <= WIRE_CHANNEL_MAX
}

/// Whether a value is inside the seven-bit MIDI domain.
pub const fn is_seven_bit(value: u8) -> bool {
    value <= SEVEN_BIT_MAX
}

/// Whether a value is a signed 14-bit pitch-bend value.
pub const fn is_pitch_bend(value: i16) -> bool {
    value >= PITCH_BEND_MIN && value <= PITCH_BEND_MAX
}

/// Convert a public 1–16 channel to its zero-based 0–15 wire value.
pub const fn channel_to_wire(channel: u8) -> Option<u8> {
    if is_channel(channel) {
        Some(channel - CHANNEL_MIN + WIRE_CHANNEL_MIN)
    } else {
        None
    }
}

/// Convert a zero-based 0–15 wire channel to its public 1–16 value.
pub const fn wire_to_channel(channel: u8) -> Option<u8> {
    if is_wire_channel(channel) {
        Some(channel - WIRE_CHANNEL_MIN + CHANNEL_MIN)
    } else {
        None
    }
}

/// Convert authored bend semitones to the signed 14-bit wire value.
pub fn semitones_to_pitch_bend(semitones: f64, range_semitones: f64) -> i16 {
    if !semitones.is_finite() || !range_semitones.is_finite() || range_semitones <= 0.0 {
        return 0;
    }
    (semitones / range_semitones * 8192.0)
        .round()
        .clamp(f64::from(PITCH_BEND_MIN), f64::from(PITCH_BEND_MAX)) as i16
}

/// Convert a signed 14-bit bend value to semitones for `range_semitones`.
pub fn pitch_bend_to_semitones(raw: i16, range_semitones: f64) -> f64 {
    f64::from(raw) / 8192.0 * range_semitones
}

/// Convert a bend in cents to the signed 14-bit wire value.
pub fn cents_to_pitch_bend(cents: f64, range_semitones: f64) -> i16 {
    let full_scale_cents = range_semitones.clamp(0.01, BEND_RANGE_MAX_SEMITONES) * 100.0;
    if !cents.is_finite() || !full_scale_cents.is_finite() || full_scale_cents <= 0.0 {
        return 0;
    }
    (cents / full_scale_cents * 8192.0)
        .round()
        .clamp(f64::from(PITCH_BEND_MIN), f64::from(PITCH_BEND_MAX)) as i16
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn centered_control_has_exact_endpoints_and_neutral() {
        assert_eq!(centered_control_fraction(0), 0.0);
        assert_eq!(centered_control_fraction(64), 0.5);
        assert_eq!(centered_control_fraction(127), 1.0);
        assert_eq!(centered_control_fraction(255), 1.0);
        assert!((1..=127).all(|v| centered_control_fraction(v - 1) < centered_control_fraction(v)));
    }

    #[test]
    fn public_and_wire_channels_convert_exactly_once() {
        assert_eq!(channel_to_wire(1), Some(0));
        assert_eq!(channel_to_wire(16), Some(15));
        assert_eq!(channel_to_wire(0), None);
        assert_eq!(channel_to_wire(17), None);
        assert_eq!(wire_to_channel(0), Some(1));
        assert_eq!(wire_to_channel(15), Some(16));
        assert_eq!(wire_to_channel(16), None);
        assert_eq!(DRUM_CHANNEL, 10);
        assert_eq!(channel_to_wire(DRUM_CHANNEL), Some(DRUM_WIRE_CHANNEL));
    }

    #[test]
    fn pitch_bend_conversions_share_one_formula() {
        assert_eq!(semitones_to_pitch_bend(-2.0, 2.0), PITCH_BEND_MIN);
        assert_eq!(semitones_to_pitch_bend(2.0, 2.0), PITCH_BEND_MAX);
        assert_eq!(semitones_to_pitch_bend(0.0, 2.0), 0);
        assert_eq!(pitch_bend_to_semitones(4096, 2.0), 1.0);
        assert_eq!(cents_to_pitch_bend(100.0, 2.0), 4096);
    }
}
