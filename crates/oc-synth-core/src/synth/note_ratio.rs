//! A retained note-rooted oscillator pitch ratio with an additive Hz offset.

use serde::{Deserialize, Serialize};

/// Source-backed pitch mode for a wavetable oscillator.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NoteRatioPitch {
    ratio: f64,
    hz_offset: f64,
}

impl NoteRatioPitch {
    /// Maximum magnitude of the oscillator offset in Hz.
    pub const MAX_HZ_OFFSET: f64 = 1000.0;

    /// Retain a positive frequency multiplier and a signed offset in Hz.
    pub fn new(ratio: f64, hz_offset: f64) -> Option<Self> {
        let pitch = Self { ratio, hz_offset };
        pitch.is_valid().then_some(pitch)
    }

    pub(super) fn is_valid(self) -> bool {
        (0.25..=64.0).contains(&self.ratio)
            && (-Self::MAX_HZ_OFFSET..=Self::MAX_HZ_OFFSET).contains(&self.hz_offset)
    }

    pub(super) fn frequency(self, note_hz: f64, modulation_hz: f64, sample_rate: f64) -> f64 {
        let offset =
            (self.hz_offset + modulation_hz).clamp(-Self::MAX_HZ_OFFSET, Self::MAX_HZ_OFFSET);
        // The wavetable readout takes a nonnegative frequency. Folding
        // through zero keeps pitch continuous as the signed sum crosses it.
        (note_hz * self.ratio + offset).abs().min(sample_rate * 0.5)
    }
}

pub(super) fn no_note_ratio_pitch(values: &[Option<NoteRatioPitch>; 3]) -> bool {
    values.iter().all(Option::is_none)
}
