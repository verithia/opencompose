//! Apply the shared swing grid before validating authored note ownership.
use super::*;
use crate::{timing::swing_offset_quarters, units::MAX_PARSE_DENOMINATOR};

#[derive(Clone, Copy)]
pub(in crate::authored) struct Grid {
    percent: f64,
    subdivision: score::SwingSubdivision,
}

impl Grid {
    pub(super) fn from_properties(properties: &score::ProjectProperties) -> Option<Self> {
        let percent = properties.swing?;
        // Leave invalid values in the score for its normal validation.
        (percent != 50.0 && (0.0..=100.0).contains(&percent)).then_some(Self {
            percent,
            subdivision: properties.swing_subdivision,
        })
    }

    pub(super) fn shift(
        self,
        instance: &Instance,
        event: &InstrumentEvent,
        start: Rational,
        end: Option<Rational>,
        window: Window,
        controller_ordered: bool,
    ) -> Result<(Rational, Option<Rational>)> {
        let performance = match &event.kind {
            EventKind::Notes { performance, .. } | EventKind::Hits { performance, .. } => {
                performance
            }
            _ => return Ok((start, end)),
        };
        let shift = swing_offset_quarters(start.to_f64(), Some(self.percent), self.subdivision);
        if shift == 0.0 {
            return Ok((start, end));
        }
        if controller_ordered || performance.articulation.is_some() {
            return Err(gap(instance.label(), PlaybackGap::SwingPerformance));
        }
        let shift = Rational::from_f64_bounded(shift, MAX_PARSE_DENOMINATOR)
            .ok_or(LowerError::InvalidProject)?;
        let start = start.checked_add(shift)?;
        let end = end.ok_or(LowerError::InvalidProject)?.checked_add(shift)?;
        if start < window.start || start >= window.end {
            return Err(gap(instance.label(), PlaybackGap::SwingWindow));
        }
        Ok((start, Some(end)))
    }
}
