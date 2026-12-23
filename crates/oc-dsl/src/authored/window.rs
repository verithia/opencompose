//! Shared pass coordinates for placement edits and offline preparation.
use super::*;
use crate::{
    ast::ProjectProperties,
    timing::ProjectClock,
    units::{MAX_PARSE_DENOMINATOR, UnitError},
};

#[derive(Debug, PartialEq, thiserror::Error)]
pub enum WindowError {
    #[error("invalid project clock: {0}")]
    Clock(String),
    #[error("invalid or unrepresentable placement window")]
    Range,
    #[error(transparent)]
    Units(#[from] UnitError),
}
type Result<T> = std::result::Result<T, WindowError>;

impl Project {
    /// The authored timeline and export settings, including defaults, for
    /// position parsing even when the full project cannot yet play.
    pub fn properties(&self) -> ProjectProperties {
        let c = &self.clock;
        let defaults = ProjectProperties::default();
        ProjectProperties {
            tempo: c.tempo.unwrap_or(defaults.tempo),
            time_signature: c.time_signature.unwrap_or(defaults.time_signature),
            key: c.key,
            swing: c.swing,
            swing_subdivision: c.swing_subdivision.unwrap_or_default(),
            tempo_map: c.tempo_map.clone(),
            time_sig_map: c.time_sig_map.clone(),
            key_map: c.key_map.clone(),
            export: self.export,
            automation_normalization: Some(crate::ast::WIDE_AUTOMATION_NORMALIZATION),
            ..defaults
        }
    }

    /// Prepare the project clock once for resolving many placement windows
    /// without rebuilding meter and tempo tables per placement.
    pub fn prepared_clock(&self) -> Option<PreparedClock> {
        Clock::new(&self.properties()).ok().map(PreparedClock)
    }

    /// Resolve a placement's musical `[start, end)` quarter-note window using
    /// the project clock, matching the validator's exact window calculation.
    pub fn placement_window(&self, placement: &Placement) -> Option<(Rational, Rational)> {
        self.prepared_clock()?.placement_window(placement)
    }
}

/// Prepared timeline clock for bulk resolution of authored placement windows
/// and elapsed-time coordinates.
pub struct PreparedClock(Clock);

impl PreparedClock {
    /// Resolve a placement's musical `[start, end)` quarter-note window,
    /// including `loop:` repeats, fractional last passes, and time-unit loops.
    pub fn placement_window(&self, placement: &Placement) -> Option<(Rational, Rational)> {
        let (start, _period, total) = self.0.span(placement).ok()?;
        let end = start.checked_add(total).ok()?;
        Some((start, end))
    }

    /// Convert an exact musical quarter-note position to elapsed seconds.
    pub fn seconds_at(&self, quarter: Rational) -> Option<f64> {
        self.0.seconds(quarter).ok()
    }

    /// Underlying `ProjectClock` for bar/beat and reverse time conversions.
    pub fn project_clock(&self) -> &ProjectClock {
        &self.0.0
    }
}

pub(super) struct Clock(pub ProjectClock);
#[derive(Clone, Copy, Debug)]
pub(super) struct Window {
    pub start: Rational,
    pub end: Rational,
    pub origin: Rational,
}
impl Clock {
    pub fn new(properties: &ProjectProperties) -> Result<Self> {
        ProjectClock::new(properties)
            .map(Self)
            .map_err(WindowError::Clock)
    }
    fn rational(q: f64) -> Result<Rational> {
        Rational::from_f64_bounded(q, MAX_PARSE_DENOMINATOR).ok_or(WindowError::Range)
    }
    pub fn at(&self, pos: &Position) -> Result<Rational> {
        if pos.time_terms().is_some() {
            Self::rational(self.0.quarter_notes_at(pos).map_err(WindowError::Clock)?)
        } else {
            pos.resolve_with_map(self.0.exact_meters())
                .map_err(WindowError::Clock)
        }
    }
    pub fn seconds(&self, q: Rational) -> Result<f64> {
        self.0
            .seconds_at_musical_quarter(q.to_f64())
            .map_err(WindowError::Clock)
    }
    fn elapsed(&self, start: Rational, t: f64) -> Result<Rational> {
        Self::rational(
            self.0
                .musical_quarter_at_seconds(self.seconds(start)? + t)
                .map_err(WindowError::Clock)?,
        )
    }
    pub fn local(&self, origin: Rational, pos: &Position) -> Result<Rational> {
        let base = origin.checked_add(
            pos.resolve_with_map(self.0.exact_meters())
                .map_err(WindowError::Clock)?,
        )?;
        match pos.time_terms() {
            Some(t) => self.elapsed(base, t.to_f64()),
            None => Ok(base),
        }
    }
    pub fn origin(&self, start: Rational, offset: Option<ClipOffset>) -> Result<Rational> {
        match offset {
            None => Ok(start),
            Some(ClipOffset::Quarters(q)) => Ok(start.checked_sub(q)?),
            Some(ClipOffset::Seconds(t)) => self.elapsed(start, -t.to_f64()),
        }
    }
    pub fn span(&self, p: &Placement) -> Result<(Rational, Rational, Rational)> {
        let start = self.at(&p.pass.start)?;
        let period = self.at(&p.pass.end)?.checked_sub(start)?;
        let total = match p.loop_length {
            None => period,
            Some(PlaybackLength::Quarters(q)) => q,
            Some(PlaybackLength::Seconds(t)) => {
                self.elapsed(start, t.to_f64())?.checked_sub(start)?
            }
        };
        if start.is_negative() || !period.is_positive() || !total.is_positive() {
            return Err(WindowError::Range);
        }
        Ok((start, period, total))
    }
}
