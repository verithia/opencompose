//! A carried clock is a bar splice for meter and an exact musical splice for
//! tempo. The downstream segment starts with the clock at the old join.
use super::*;

pub(super) struct Ripple {
    pub start: Rational,
    pub end: Rational,
    pub delta: Rational,
    pub clock: Option<ProjectClockSpec>,
}

fn bar_at(clock: &Clock, position: Rational) -> Result<u32> {
    let (bar, beat, residual) = clock
        .0
        .exact_meters()
        .bar_beat_floor(position)
        .map_err(WindowError::Clock)?;
    if beat != 1 || !residual.is_zero() {
        return Err(EditError::Arrangement(
            "Whole-bar edits require every boundary to be the first beat of a bar.",
        ));
    }
    Ok(bar)
}

fn end_bar(start: u32, count: u32) -> Result<u32> {
    start.checked_add(count).ok_or(EditError::Limit)
}

impl Ripple {
    pub(super) fn plan(
        project: &Project,
        old: &Clock,
        range: ArrangementRange,
        at: Option<Rational>,
        carry_clock: bool,
    ) -> Result<Self> {
        range.check()?;
        let source_start = bar_at(old, range.start)?;
        let source_end = bar_at(old, range.end)?;
        let count = source_end - source_start;
        let length = range.end.checked_sub(range.start)?;
        let (start, end, delta, insertion, removed, resumed) = if let Some(at) = at {
            let bar = bar_at(old, at)?;
            let following = end_bar(bar, count)?;
            let inserted = if carry_clock {
                length
            } else {
                old.at(&Position::new(following, 1, 0))?.checked_sub(at)?
            };
            (at, at, inserted, bar, bar, following)
        } else {
            (
                range.start,
                range.end,
                Rational::zero().checked_sub(length)?,
                source_start,
                source_end,
                source_start,
            )
        };
        let clock = if carry_clock {
            let change = ClockSplice {
                source: range,
                source_bars: source_start..source_end,
                start,
                end,
                join: end.checked_add(delta)?,
                insertion,
                removed,
                resumed,
                delta,
            };
            let clock = change.apply(project, old)?;
            let mut properties = project.properties();
            properties.tempo = clock.tempo.unwrap_or_default();
            properties.time_signature = clock.time_signature.unwrap_or(properties.time_signature);
            properties.tempo_map.clone_from(&clock.tempo_map);
            properties.time_sig_map.clone_from(&clock.time_sig_map);
            // Supply the same scalar defaults that the authored reader uses.
            if clock.tempo.is_none() {
                properties.tempo = crate::ast::ProjectProperties::default().tempo;
            }
            let next = Clock::new(&properties)?;
            if bar_at(&next, change.join)? != resumed {
                return Err(EditError::Arrangement(
                    "The meter map cannot represent the new join.",
                ));
            }
            (clock != project.clock).then_some(clock)
        } else {
            None
        };
        Ok(Self {
            start,
            end,
            delta,
            clock,
        })
    }
}

struct ClockSplice {
    source: ArrangementRange,
    source_bars: std::ops::Range<u32>,
    start: Rational,
    end: Rational,
    join: Rational,
    insertion: u32,
    removed: u32,
    resumed: u32,
    delta: Rational,
}

impl ClockSplice {
    fn apply(&self, project: &Project, old: &Clock) -> Result<ProjectClockSpec> {
        let mut spec = project.clock.clone();
        let mut properties = project.properties();
        let mut meters = BTreeMap::new();
        for point in &spec.time_sig_map {
            let bar = point.position.bar;
            if bar < self.insertion {
                meters.insert(bar, point.clone());
            } else if bar > self.removed || (bar == self.removed && self.start == self.end) {
                let mapped = end_bar(self.resumed, bar - self.removed)?;
                meters.insert(
                    mapped,
                    TimeSigPoint {
                        position: Position::new(mapped, 1, 0),
                        ..point.clone()
                    },
                );
            }
            if self.start == self.end && self.source_bars.start < bar && bar < self.source_bars.end
            {
                let mapped = end_bar(self.insertion, bar - self.source_bars.start)?;
                meters.insert(
                    mapped,
                    TimeSigPoint {
                        position: Position::new(mapped, 1, 0),
                        ..point.clone()
                    },
                );
            }
        }
        if self.start == self.end {
            add_meter(
                &mut meters,
                self.insertion,
                old.0
                    .meter_at_bar(self.source_bars.start)
                    .map_err(WindowError::Clock)?,
                properties.time_signature,
            );
        }
        add_meter(
            &mut meters,
            self.resumed,
            old.0
                .meter_at_bar(self.removed)
                .map_err(WindowError::Clock)?,
            properties.time_signature,
        );
        spec.time_sig_map = meters.into_values().collect();
        if !spec.time_sig_map.is_empty() {
            spec.time_signature = Some(properties.time_signature);
        }
        properties.time_sig_map.clone_from(&spec.time_sig_map);
        let meter_map = crate::position::ExactMeterMap::from_properties(Some(&properties));
        let mut tempos = BTreeMap::new();
        // The parser uses a zero residual field and places the exact residual
        // in Position. Reject a typed-only residual rather than rounding it.
        for point in &spec.tempo_map {
            if point.offset_quarters != 0.0 {
                return Err(EditError::Arrangement(
                    "The tempo point needs an exact authored position.",
                ));
            }
            let quarter = old.at(&point.position)?;
            if quarter < self.start {
                tempos.insert(quarter, point.clone());
            } else if quarter > self.end || (quarter == self.end && self.start == self.end) {
                let mapped = quarter.checked_add(self.delta)?;
                tempos.insert(mapped, tempo_point(&meter_map, mapped, point.bpm)?);
            }
            if self.start == self.end && self.source.start < quarter && quarter < self.source.end {
                let mapped = self
                    .start
                    .checked_add(quarter.checked_sub(self.source.start)?)?;
                tempos.insert(mapped, tempo_point(&meter_map, mapped, point.bpm)?);
            }
        }
        let tempo = |at: Rational| {
            old.0
                .tempo_at_quarter(at.to_f64())
                .map_err(WindowError::Clock)
        };
        if self.start == self.end {
            add_tempo(
                &mut tempos,
                &meter_map,
                self.start,
                tempo(self.source.start)?,
                properties.tempo,
            )?;
        }
        add_tempo(
            &mut tempos,
            &meter_map,
            self.join,
            tempo(self.end)?,
            properties.tempo,
        )?;
        spec.tempo_map = tempos.into_values().collect();
        if !spec.tempo_map.is_empty() {
            spec.tempo = Some(properties.tempo);
        }
        Ok(spec)
    }
}

fn add_meter(
    points: &mut BTreeMap<u32, TimeSigPoint>,
    bar: u32,
    signature: TimeSignature,
    base: TimeSignature,
) {
    let before = points
        .range(..bar)
        .next_back()
        .map_or(base, |(_, p)| TimeSignature {
            numerator: p.numerator,
            denominator: p.denominator,
        });
    if signature != before {
        points.entry(bar).or_insert_with(|| TimeSigPoint {
            position: Position::new(bar, 1, 0),
            numerator: signature.numerator,
            denominator: signature.denominator,
        });
    }
}

fn tempo_point(
    map: &crate::position::ExactMeterMap,
    quarter: Rational,
    bpm: f64,
) -> Result<TempoPoint> {
    let (bar, beat, residual) = map.bar_beat_floor(quarter).map_err(WindowError::Clock)?;
    Ok(TempoPoint {
        position: if residual.is_zero() {
            Position::new(bar, beat, 0)
        } else {
            Position::anchored_quarters(bar, beat, residual)
        },
        offset_quarters: 0.0,
        bpm,
    })
}

fn add_tempo(
    points: &mut BTreeMap<Rational, TempoPoint>,
    map: &crate::position::ExactMeterMap,
    quarter: Rational,
    bpm: f64,
    base: f64,
) -> Result<()> {
    let before = points
        .range(..quarter)
        .next_back()
        .map_or(base, |(_, p)| p.bpm);
    if bpm != before && !points.contains_key(&quarter) {
        points.insert(quarter, tempo_point(map, quarter, bpm)?);
    }
    Ok(())
}

pub(super) fn bar_span(clock: &Clock, start: Rational, end: Rational) -> Result<Rational> {
    let coordinate = |quarter| -> Result<Rational> {
        let meter = clock.0.exact_meters();
        let (bar, _, _) = meter.bar_beat_floor(quarter).map_err(WindowError::Clock)?;
        let start = meter
            .anchor_quarters(bar, 1, 0)
            .map_err(WindowError::Clock)?;
        let signature = meter.meter_at_bar(bar).ok_or(EditError::Invalid)?;
        let length = Rational::new(
            4 * i128::from(signature.numerator),
            i128::from(signature.denominator),
        )?;
        Ok(Rational::from_i128(i128::from(bar))
            .checked_add(quarter.checked_sub(start)?.checked_div(length)?)?)
    };
    Ok(coordinate(end)?.checked_sub(coordinate(start)?)?)
}
