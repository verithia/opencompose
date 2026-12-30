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
pub struct PreparedClock(pub(super) Clock);

impl PreparedClock {
    /// Resolve a placement's musical `[start, end)` quarter-note window,
    /// including `loop:` repeats, fractional last passes, and time-unit loops.
    pub fn placement_window(&self, placement: &Placement) -> Option<(Rational, Rational)> {
        let span = self.placement_span(placement).ok()?;
        Some((span.start, span.end))
    }

    /// Resolve the project origin, repeat period, and exclusive end once.
    pub fn placement_span(&self, placement: &Placement) -> Result<PlacementSpan> {
        self.0.placement_span(placement)
    }

    /// Resolve a single repeat without expanding its predecessors.
    pub fn pass_window(
        &self,
        placement: &Placement,
        span: PlacementSpan,
        pass: u32,
    ) -> Result<PlacementPass> {
        let index = pass.checked_sub(1).ok_or(WindowError::Range)?;
        let start = span
            .start
            .checked_add(span.period.checked_mul(Rational::from_i128(index.into()))?)?;
        if start >= span.end {
            return Err(WindowError::Range);
        }
        self.0.pass_at(placement, start, span.period, span.end)
    }

    /// The authored project coordinate used for placement endpoints.
    pub fn project_position(&self, position: &Position) -> Result<Rational> {
        self.0.at(position)
    }

    /// Resolve a written clip position at the source origin of a particular pass.
    pub fn local_position(&self, origin: Rational, position: &Position) -> Result<Rational> {
        self.0.local(origin, position)
    }

    /// Resolve an event and advance its authored sequence cursor.
    pub fn event_time(
        &self,
        origin: Rational,
        step: StepMode,
        cursor: &mut Rational,
        event: &InstrumentEvent,
    ) -> Result<(Rational, Option<Rational>)> {
        event_time(&self.0, origin, step, cursor, event)
    }

    /// Resolve an automation point and advance its authored sequence cursor.
    pub fn point_time(
        &self,
        origin: Rational,
        step: StepMode,
        cursor: &mut Rational,
        point: &AutomationPoint,
    ) -> Result<Rational> {
        let start = match &point.position {
            Some(position) => self.local_position(origin, position)?,
            None => *cursor,
        };
        *cursor = super::resolve::advance(step, start, start)?;
        Ok(start)
    }

    /// Convert an exact musical quarter-note position to elapsed seconds.
    pub fn seconds_at(&self, quarter: Rational) -> Option<f64> {
        self.0.seconds(quarter).ok()
    }

    /// Convert a processed clip duration to a project endpoint. The virtual
    /// origin already includes the placement offset in the correct clock.
    pub fn processed_end(&self, pass: PlacementPass, duration: f64) -> Result<Position> {
        let end = self.0.elapsed(pass.origin, duration)?;
        if end <= pass.start {
            return Err(WindowError::Range);
        }
        Ok(Position::from_quarters(end))
    }

    /// Underlying `ProjectClock` for bar/beat and reverse time conversions.
    pub fn project_clock(&self) -> &ProjectClock {
        &self.0.0
    }
}

#[derive(Clone, Copy, Debug)]
pub struct PlacementSpan {
    pub start: Rational,
    pub period: Rational,
    pub end: Rational,
}

impl PlacementSpan {
    /// Count repeats, including a partial final pass.
    pub fn pass_count(self) -> Result<u32> {
        Self::pass_number(
            self.end.checked_sub(self.start)?.checked_div(self.period)?,
            true,
        )
    }

    /// Inclusive one-based pass bounds for the half-open project window.
    pub fn intersecting_passes(
        self,
        start: Rational,
        end: Rational,
    ) -> Result<Option<std::ops::RangeInclusive<u32>>> {
        let start = start.max(self.start);
        let end = end.min(self.end);
        if start >= end {
            return Ok(None);
        }
        let first = start.checked_sub(self.start)?.checked_div(self.period)?;
        let last = end.checked_sub(self.start)?.checked_div(self.period)?;
        Ok(Some(
            Self::pass_number(first, false)?..=Self::pass_number(last, true)?,
        ))
    }

    fn pass_number(index: Rational, at_end: bool) -> Result<u32> {
        let numerator = index.numerator();
        let denominator = index.denominator();
        let floor = numerator / denominator;
        let pass = if !at_end || numerator % denominator != 0 {
            floor.checked_add(1).ok_or(WindowError::Range)?
        } else {
            floor
        };
        u32::try_from(pass).map_err(|_| WindowError::Range)
    }
}

#[derive(Clone, Copy, Debug)]
pub struct PlacementPass {
    pub start: Rational,
    pub end: Rational,
    /// Virtual project coordinate at which this pass maps to clip zero.
    pub origin: Rational,
}

pub(super) struct Clock(pub ProjectClock);
pub(super) type Window = PlacementPass;
impl Clock {
    pub(super) fn placement_span(&self, placement: &Placement) -> Result<PlacementSpan> {
        let (start, period, total) = self.span(placement)?;
        Ok(PlacementSpan {
            start,
            period,
            end: start.checked_add(total)?,
        })
    }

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
    pub(super) fn elapsed(&self, start: Rational, t: f64) -> Result<Rational> {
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

    pub fn pass_at(
        &self,
        placement: &Placement,
        start: Rational,
        period: Rational,
        end: Rational,
    ) -> Result<PlacementPass> {
        Ok(PlacementPass {
            start,
            end: start.checked_add(period)?.min(end),
            origin: self.origin(start, placement.offset)?,
        })
    }
}

// Retain the same sequential cursor for scheduling and authored matching,
// including rests, fixed steps and events outside the retained window.
pub(super) fn event_time(
    clock: &Clock,
    origin: Rational,
    step: StepMode,
    cursor: &mut Rational,
    event: &InstrumentEvent,
) -> Result<(Rational, Option<Rational>)> {
    let start = match &event.position {
        Some(position) => clock.local(origin, position)?,
        None => *cursor,
    };
    let end = event.duration().map(|q| start.checked_add(q)).transpose()?;
    *cursor = super::resolve::advance(step, start, end.unwrap_or(start))?;
    Ok((start, end))
}
