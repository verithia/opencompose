//! Authored positions: one bounded expression grammar for project labels,
//! clip-local event positions and original-file time.
//!
//! The parser evaluates musical terms into exact rationals and elapsed time
//! into exact decimals. Conversion to seconds or quarter floats happens only at
//! the scheduling boundary.

use std::fmt;

use serde::{Deserialize, Serialize};

use crate::ast::{ProjectProperties, TimeSignature};
use crate::units::{
    ExactDecimal, LengthValue, MAX_COEFFICIENT, MAX_DENOMINATOR, MAX_PARSE_DENOMINATOR,
    MAX_POSITION_TERMS, Rational, UnitError, UnitKind, canonical_ordinal, dotted,
    near_miss_suggestion, parse_unit,
};
use crate::warning::{ParseWarning, ParseWarningKind, WarningHit, finish_warnings};

const MAX_DECIMAL_PLACES: u32 = 4;
const DECIMAL_MUSICAL_HINT: &str = "write `a/bq` or a time term";
const UNIT_DENOMINATOR_HINT: &str = "write `a/bq` with a denominator up to 128, or a time term";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "json-schema", derive(schemars::JsonSchema))]
/// Where an authored position is read.
pub enum PositionContext {
    /// Project time: bars and beats are allowed, time terms follow the project clock.
    Project,
    /// Clip content: no bar:beat; time terms follow the placement's tempo.
    Clip,
    /// Original-file time (sample envelope and tune notes): seconds/ms only.
    SourceTime,
}

#[derive(Clone, Debug, PartialEq, Eq)]
/// A located position failure; callers add the document line and column.
pub struct PositionError {
    /// Byte offset inside the parsed position token or range body.
    pub offset: usize,
    /// Player-facing sentence, including any quoted rewrite hint.
    pub message: String,
}

impl PositionError {
    fn new(offset: usize, message: impl Into<String>) -> Self {
        Self {
            offset,
            message: message.into(),
        }
    }
}

impl fmt::Display for PositionError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for PositionError {}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "json-schema", derive(schemars::JsonSchema))]
/// Exact components of an authored expression that the legacy bar/beat fields
/// alone cannot represent.
pub struct PositionExact {
    /// Signed musical residual in quarters; for an anchored position this is
    /// added to the bar/beat anchor, otherwise it is the whole musical part.
    pub musical: Rational,
    /// Signed elapsed-time part in seconds.
    pub time: ExactDecimal,
    /// The bar/beat fields are an anchor rather than a legacy resolved position.
    pub anchored: bool,
    /// At least one musical term (or a lone bare number) was authored.
    pub has_musical: bool,
    /// At least one elapsed-time term was authored.
    pub has_time: bool,
}

#[derive(Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "json-schema", derive(schemars::JsonSchema))]
/// One authored position expression, resolved exactly or held as a legacy
/// resolved bar/beat for JSON and engine-created values.
///
/// `bar`, `beat` and `subdivision` keep the legacy resolved shape so existing
/// readers continue to compile. New expressions carry `exact` and optionally
/// the authored spelling; `BarBeat` remains an alias of this type.
pub struct Position {
    pub bar: u32,
    pub beat: u32,
    pub subdivision: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exact: Option<Box<PositionExact>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub authored: Option<Box<str>>,
}

impl fmt::Debug for Position {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Position")
            .field("bar", &self.bar)
            .field("beat", &self.beat)
            .field("subdivision", &self.subdivision)
            .field("exact", &self.exact)
            .field("authored", &self.authored)
            .finish()
    }
}

impl PartialEq for Position {
    fn eq(&self, other: &Self) -> bool {
        if self.bar == other.bar
            && self.beat == other.beat
            && self.subdivision == other.subdivision
            && self.exact == other.exact
        {
            return true;
        }
        if self.exact.is_none() && other.exact.is_none() {
            return false;
        }
        self.default_meter_key() == other.default_meter_key()
    }
}

impl Position {
    /// Compare exact authored coordinates, including the spelling that two
    /// musically equivalent positions can represent differently.
    pub fn same_spelling(&self, other: &Self) -> bool {
        self.bar == other.bar
            && self.beat == other.beat
            && self.subdivision == other.subdivision
            && self.exact == other.exact
            && self.authored == other.authored
    }

    /// A meter-independent key used to compare legacy resolved subdivisions
    /// with an equivalent authored expression after a canonical round trip.
    /// Both sides use the default 4/4 meter; equal expressions share their
    /// bar/beat/residual exactly, while project-meter semantics are resolved
    /// by [`Self::resolve_musical_exact`].
    fn default_meter_key(&self) -> (Rational, crate::units::ExactDecimal) {
        let meters = ExactMeterMap::from_properties(None);
        match self.exact.as_deref() {
            None => {
                let quarters = meters
                    .anchor_quarters(self.bar, self.beat, self.subdivision)
                    .unwrap_or_else(|_| Rational::zero());
                (quarters, ExactDecimal::zero())
            }
            Some(exact) => {
                let quarters = if exact.anchored {
                    meters
                        .anchor_quarters(self.bar, self.beat, 0)
                        .ok()
                        .and_then(|anchor| anchor.checked_add(exact.musical).ok())
                        .unwrap_or(exact.musical)
                } else {
                    exact.musical
                };
                (quarters, exact.time)
            }
        }
    }
}

impl Position {
    /// A legacy resolved bar/beat position with a 0..3 subdivision.
    pub fn new(bar: u32, beat: u32, subdivision: u32) -> Self {
        Self {
            bar,
            beat,
            subdivision,
            exact: None,
            authored: None,
        }
    }

    /// An exact project bar/beat anchor plus a signed quarter residual.
    pub fn anchored_quarters(bar: u32, beat: u32, residual: Rational) -> Self {
        Self {
            bar,
            beat,
            subdivision: 0,
            exact: Some(Box::new(PositionExact {
                musical: residual,
                time: ExactDecimal::zero(),
                anchored: true,
                has_musical: true,
                has_time: false,
            })),
            authored: None,
        }
    }

    /// An exact project bar/beat anchor plus an elapsed-time offset.
    pub fn anchored_time_offset(bar: u32, beat: u32, time: ExactDecimal) -> Self {
        Self {
            bar,
            beat,
            subdivision: 0,
            exact: Some(Box::new(PositionExact {
                musical: Rational::zero(),
                time,
                anchored: true,
                has_musical: true,
                has_time: true,
            })),
            authored: None,
        }
    }

    /// An exact clip-local quarter position (GUI-generated, no authored text).
    pub fn from_quarters(quarters: Rational) -> Self {
        Self {
            bar: 1,
            beat: 1,
            subdivision: 0,
            exact: Some(Box::new(PositionExact {
                musical: quarters,
                time: ExactDecimal::zero(),
                anchored: false,
                has_musical: true,
                has_time: false,
            })),
            authored: None,
        }
    }

    /// An exact elapsed-time position (GUI-generated, no authored text).
    pub fn from_seconds(seconds: ExactDecimal) -> Self {
        Self {
            bar: 1,
            beat: 1,
            subdivision: 0,
            exact: Some(Box::new(PositionExact {
                musical: Rational::zero(),
                time: seconds,
                anchored: false,
                has_musical: false,
                has_time: true,
            })),
            authored: None,
        }
    }

    /// Whether this is the legacy resolved bar/beat shape.
    pub fn is_legacy(&self) -> bool {
        self.exact.is_none()
    }

    /// The authored spelling, when the value came from text.
    pub fn authored_text(&self) -> Option<&str> {
        self.authored.as_deref()
    }

    /// Exact components when present.
    pub fn exact(&self) -> Option<PositionExact> {
        self.exact.as_deref().copied()
    }

    /// Whether this position is anchored to project bar/beat notation.
    pub fn is_anchored(&self) -> bool {
        self.exact.as_deref().is_none_or(|exact| exact.anchored)
    }

    /// Convert to a resolved notated bar/beat position for MIDI wire and
    /// readers that consume the legacy shape. Residuals that do not fit the
    /// 0..3 subdivision are refused instead of rounded.
    pub fn to_resolved_bar_beat(
        &self,
        properties: Option<&ProjectProperties>,
    ) -> Result<Self, String> {
        if self.is_legacy() {
            return Ok(self.clone());
        }
        let meters = ExactMeterMap::from_properties(properties);
        let quarters = self.resolve_musical_exact(properties)?;
        let (bar, beat, residual) = meters.bar_beat_floor(quarters)?;
        if residual.is_zero() {
            return Ok(Self::new(bar, beat, 0));
        }
        let signature = meters
            .meter_at_bar(bar)
            .ok_or("bars and beats are 1-based")?;
        let denominator = i128::from(signature.denominator.max(1));
        let beat_quarters = Rational::new(4, denominator).map_err(|error| error.to_string())?;
        let subdivision = residual
            .checked_mul(Rational::from_i128(4))
            .and_then(|value| value.checked_div(beat_quarters))
            .map_err(|error| error.to_string())?;
        if subdivision.denominator() != 1 || !(0..4).contains(&subdivision.numerator()) {
            return Err("position is not representable on the notated subdivision grid".into());
        }
        Ok(Self::new(bar, beat, subdivision.numerator() as u32))
    }

    /// Resolve the musical component to exact quarter notes relative to the
    /// project origin. `properties` supplies the meter map; absent means 4/4.
    pub fn resolve_musical_exact(
        &self,
        properties: Option<&ProjectProperties>,
    ) -> Result<Rational, String> {
        self.resolve_with_map(&ExactMeterMap::from_properties(properties))
    }
    pub(crate) fn resolve_with_map(&self, meters: &ExactMeterMap) -> Result<Rational, String> {
        match self.exact.as_deref() {
            None => meters.anchor_quarters(self.bar, self.beat, self.subdivision),
            Some(exact) if exact.anchored => {
                let anchor = meters.anchor_quarters(self.bar, self.beat, 0)?;
                anchor
                    .checked_add(exact.musical)
                    .map_err(|error| error.to_string())
            }
            Some(exact) => Ok(exact.musical),
        }
    }

    /// Resolve the time-only component; empty for a purely musical position.
    pub fn time_terms(&self) -> Option<ExactDecimal> {
        let exact = self.exact.as_deref()?;
        exact.has_time.then_some(exact.time)
    }

    /// Resolve an exact clip-local quarter coordinate using the placement tempo.
    pub fn resolve_clip_quarters(
        &self,
        _properties: Option<&ProjectProperties>,
        bpm: Rational,
    ) -> Result<Rational, String> {
        let exact = self
            .exact
            .as_deref()
            .ok_or_else(|| "a legacy bar:beat cannot be used as clip content".to_string())?;
        if exact.anchored {
            return Err("bar:beat is project time, not clip content".into());
        }
        let mut quarters = exact.musical;
        if exact.has_time {
            if bpm.is_zero() || bpm.is_negative() {
                return Err("placement tempo must be positive".into());
            }
            let seconds = exact
                .time
                .to_rational()
                .map_err(|error| error.to_string())?;
            let converted = seconds
                .checked_mul(bpm)
                .and_then(|value| value.checked_div(Rational::from_i128(60)))
                .map_err(|error| error.to_string())?;
            quarters = quarters
                .checked_add(converted)
                .map_err(|error| error.to_string())?;
        }
        if quarters.is_negative() {
            return Err("position must not be negative".into());
        }
        Ok(quarters)
    }

    /// Exact elapsed seconds for a clip-local position at `bpm`.
    pub fn resolve_clip_seconds(
        &self,
        properties: Option<&ProjectProperties>,
        bpm: Rational,
    ) -> Result<Rational, String> {
        let quarters = self.resolve_clip_quarters(properties, bpm)?;
        quarters
            .checked_mul(Rational::from_i128(60))
            .and_then(|value| value.checked_div(bpm))
            .map_err(|error| error.to_string())
    }

    /// Canonical spelling for a context; authored text wins when present.
    pub fn canonical_text(
        &self,
        context: PositionContext,
        properties: Option<&ProjectProperties>,
    ) -> String {
        if let Some(authored) = &self.authored {
            return authored.to_string();
        }
        let Some(exact) = self.exact.as_deref() else {
            if self.subdivision == 0 {
                return format!("{}:{}", self.bar, self.beat);
            }
            let meters = ExactMeterMap::from_properties(properties);
            if let Ok(quarters) = meters.anchor_quarters(self.bar, self.beat, self.subdivision) {
                return format_project_quarters(quarters, ExactDecimal::zero(), false, &meters);
            }
            return format!("{}:{}", self.bar, self.beat);
        };
        let exact = *exact;
        match context {
            PositionContext::SourceTime => format_time_terms(exact.time),
            PositionContext::Clip => {
                if exact.anchored {
                    let meters = ExactMeterMap::from_properties(properties);
                    let anchor = meters
                        .anchor_quarters(self.bar, self.beat, 0)
                        .unwrap_or_else(|_| Rational::zero());
                    let quarters = anchor.checked_add(exact.musical).unwrap_or(exact.musical);
                    return format_project_quarters(quarters, exact.time, exact.has_time, &meters);
                }
                format_clip_parts(exact.musical, exact.time, exact.has_time)
            }
            PositionContext::Project => {
                let meters = ExactMeterMap::from_properties(properties);
                if exact.anchored {
                    let residual = exact.musical;
                    let mut text = format!("{}:{}", self.bar, self.beat);
                    if !residual.is_zero() {
                        append_residual(&mut text, residual);
                    }
                    if exact.has_time {
                        append_time(&mut text, exact.time);
                    }
                    return text;
                }
                if !exact.has_musical && exact.has_time {
                    return format_time_terms(exact.time);
                }
                let quarters = exact.musical;
                format_project_quarters(quarters, exact.time, exact.has_time, &meters)
            }
        }
    }

    /// Canonical clip-local spelling (no leading `@`).
    pub fn canonical_clip_text(&self) -> String {
        self.canonical_text(PositionContext::Clip, None)
    }

    /// Canonical project spelling (no leading `@`).
    pub fn canonical_project_text(&self, properties: Option<&ProjectProperties>) -> String {
        self.canonical_text(PositionContext::Project, properties)
    }

    /// Parse one position expression (`@` is not included).
    pub fn parse(
        input: &str,
        context: PositionContext,
        properties: Option<&ProjectProperties>,
    ) -> Result<Self, PositionError> {
        parse_position(input, context, properties)
    }
}

#[derive(Clone, Debug)]
struct MeterSpan {
    bar: u32,
    start: Rational,
    signature: TimeSignature,
}

#[derive(Clone, Debug)]
/// Exact meter map built from a project's base meter and meter map.
pub struct ExactMeterMap {
    spans: Vec<MeterSpan>,
}

#[cfg(test)]
thread_local! {
    static REBUILT_METER_ROWS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

impl ExactMeterMap {
    /// Whether a position names a bar start: the anchor has no residual or
    /// elapsed-time term, so a meter change can advance the bar map.
    pub fn is_bar_start(position: &Position) -> bool {
        if position.bar == 0 || position.beat != 1 || position.subdivision != 0 {
            return false;
        }
        match position.exact() {
            None => true,
            Some(exact) => exact.anchored && !exact.has_time && exact.musical.is_zero(),
        }
    }

    /// Build from project properties. Malformed map points stay readable; the
    /// validator reports those separately.
    pub fn from_properties(properties: Option<&ProjectProperties>) -> Self {
        let base = properties
            .map(|p| p.time_signature)
            .unwrap_or(TimeSignature {
                numerator: 4,
                denominator: 4,
            });
        let mut spans = vec![MeterSpan {
            bar: 1,
            start: Rational::zero(),
            signature: base,
        }];
        if let Some(properties) = properties {
            #[cfg(test)]
            REBUILT_METER_ROWS.set(REBUILT_METER_ROWS.get() + properties.time_sig_map.len());
            for point in &properties.time_sig_map {
                let signature = TimeSignature {
                    numerator: point.numerator,
                    denominator: point.denominator,
                };
                if !Self::is_bar_start(&point.position) {
                    continue;
                }
                let previous = spans
                    .iter()
                    .rev()
                    .find(|span| span.bar < point.position.bar)
                    .cloned();
                let Some(previous) = previous else {
                    if point.position.bar == 1 {
                        spans[0].signature = signature;
                    }
                    continue;
                };
                let bar_length = match bar_quarters(previous.signature) {
                    Ok(value) => value,
                    Err(_) => continue,
                };
                let bars = Rational::from_i128(i128::from(point.position.bar - previous.bar));
                let Some(start) = bars
                    .checked_mul(bar_length)
                    .ok()
                    .and_then(|delta| previous.start.checked_add(delta).ok())
                else {
                    continue;
                };
                spans.push(MeterSpan {
                    bar: point.position.bar,
                    start,
                    signature,
                });
            }
        }
        if !spans.is_sorted_by_key(|span| span.bar) {
            spans.sort_by_key(|span| span.bar);
        }
        Self { spans }
    }
    pub(crate) fn append_change(
        &mut self,
        bar: u32,
        signature: TimeSignature,
    ) -> Result<(), String> {
        let start = self.anchor_quarters(bar, 1, 0)?;
        if bar == 1 {
            self.spans[0].signature = signature;
        } else {
            self.spans.push(MeterSpan {
                bar,
                start,
                signature,
            });
        }
        Ok(())
    }

    /// Build from explicit `(bar, quarter-start, signature)` spans.
    pub fn from_spans(spans: Vec<(u32, Rational, TimeSignature)>) -> Self {
        let mut sorted = spans;
        sorted.sort_by_key(|entry| entry.0);
        let spans = if sorted.is_empty() {
            vec![MeterSpan {
                bar: 1,
                start: Rational::zero(),
                signature: TimeSignature {
                    numerator: 4,
                    denominator: 4,
                },
            }]
        } else {
            sorted
                .into_iter()
                .map(|(bar, start, signature)| MeterSpan {
                    bar,
                    start,
                    signature,
                })
                .collect()
        };
        Self { spans }
    }

    /// Whether the map has a valid span for this bar.
    fn span_at(&self, bar: u32) -> Option<&MeterSpan> {
        if bar == 0 {
            return None;
        }
        let n = self.spans.partition_point(|span| span.bar <= bar);
        self.spans.get(n.checked_sub(1)?)
    }

    /// Exact quarter position of a legacy/anchored bar, beat and 0..3
    /// subdivision in the meter in effect at that bar.
    pub fn anchor_quarters(
        &self,
        bar: u32,
        beat: u32,
        subdivision: u32,
    ) -> Result<Rational, String> {
        let span = self
            .span_at(bar)
            .ok_or_else(|| "bars and beats are 1-based".to_string())?;
        if beat == 0 {
            return Err(format!(
                "beat 0 is invalid in meter {}/{}; beats are 1-based",
                span.signature.numerator, span.signature.denominator
            ));
        }
        if beat > u32::from(span.signature.numerator) {
            return Err(format!(
                "beat {beat} exceeds the numerator {} of meter {}/{} at bar {bar}",
                span.signature.numerator, span.signature.numerator, span.signature.denominator
            ));
        }
        if subdivision >= 4 {
            return Err(
                "beat position is outside its notated beat; write the remainder as a unit term"
                    .into(),
            );
        }
        let denominator = i128::from(span.signature.denominator.max(1));
        let beat_quarters = Rational::new(4, denominator).map_err(|error| error.to_string())?;
        let bar_length = bar_quarters(span.signature).map_err(|error| error.to_string())?;
        let bars = Rational::from_i128(i128::from(bar - span.bar));
        let beat_offset = Rational::from_i128(i128::from(beat - 1)).checked_add(
            Rational::new(i128::from(subdivision), 4).map_err(|error| error.to_string())?,
        );
        let beat_offset = beat_offset.map_err(|error| error.to_string())?;
        let result = bars
            .checked_mul(bar_length)
            .and_then(|value| value.checked_add(span.start))
            .and_then(|value| {
                beat_offset
                    .checked_mul(beat_quarters)
                    .and_then(|offset| value.checked_add(offset))
            })
            .map_err(|error| error.to_string())?;
        Ok(result)
    }

    /// Meter in effect at a one-indexed bar.
    pub fn meter_at_bar(&self, bar: u32) -> Option<TimeSignature> {
        self.span_at(bar).map(|span| span.signature)
    }

    /// Convert an exact quarter position to the notated bar and beat floor
    /// (subdivision always zero) plus the nonnegative residual.
    pub fn bar_beat_floor(&self, quarter: Rational) -> Result<(u32, u32, Rational), String> {
        if quarter.is_negative() {
            return Err("position must not be negative".into());
        }
        let mut chosen = &self.spans[0];
        for span in &self.spans {
            if span.start <= quarter {
                chosen = span;
            } else {
                break;
            }
        }
        let length = bar_quarters(chosen.signature).map_err(|error| error.to_string())?;
        let relative = quarter
            .checked_sub(chosen.start)
            .map_err(|error| error.to_string())?;
        let bars = floor_div(relative, length)?;
        let bar = chosen
            .bar
            .checked_add(u32::try_from(bars).map_err(|_| "bar overflow")?)
            .ok_or("bar overflow")?;
        let after_bars = relative
            .checked_sub(
                Rational::from_i128(bars)
                    .checked_mul(length)
                    .map_err(|error| error.to_string())?,
            )
            .map_err(|error| error.to_string())?;
        let denominator = i128::from(chosen.signature.denominator.max(1));
        let beat_quarters = Rational::new(4, denominator).map_err(|error| error.to_string())?;
        let beat_index = floor_div(after_bars, beat_quarters)?;
        let beat = u32::try_from(beat_index + 1).map_err(|_| "beat overflow")?;
        if beat > u32::from(chosen.signature.numerator) {
            return Err("bar subdivision overflows its meter".into());
        }
        let residual = after_bars
            .checked_sub(
                Rational::from_i128(beat_index)
                    .checked_mul(beat_quarters)
                    .map_err(|error| error.to_string())?,
            )
            .map_err(|error| error.to_string())?;
        Ok((bar, beat, residual))
    }
}

fn floor_div(value: Rational, unit: Rational) -> Result<i128, String> {
    let quotient = value.checked_div(unit).map_err(|error| error.to_string())?;
    let mut floor = quotient.numerator() / quotient.denominator();
    if quotient.is_negative() && quotient.numerator() % quotient.denominator() != 0 {
        floor -= 1;
    }
    Ok(floor)
}

fn bar_quarters(signature: TimeSignature) -> Result<Rational, UnitError> {
    Rational::new(
        i128::from(signature.numerator) * 4,
        i128::from(signature.denominator.max(1)),
    )
}

fn format_clip_parts(musical: Rational, time: ExactDecimal, has_time: bool) -> String {
    if !has_time {
        return format_clip_quarters(musical);
    }
    if musical.is_zero() && !time.is_negative() {
        return format_time_terms(time);
    }
    let mut text = format_musical_unit_term(musical);
    append_time(&mut text, time);
    text
}

fn format_clip_quarters(quarters: Rational) -> String {
    if let Some(decimal) = quarters.decimal_text_with_limit(4) {
        return decimal;
    }
    format!("{}/{}q", quarters.numerator(), quarters.denominator())
}

fn format_musical_unit_term(quarters: Rational) -> String {
    let magnitude = if quarters.is_negative() {
        quarters.abs().unwrap_or(quarters)
    } else {
        quarters
    };
    let sign = if quarters.is_negative() { "-" } else { "" };
    if magnitude.denominator() == 1 {
        format!("{sign}{}q", magnitude.numerator())
    } else {
        format!(
            "{sign}{}/{}q",
            magnitude.numerator(),
            magnitude.denominator()
        )
    }
}

fn append_residual(text: &mut String, residual: Rational) {
    text.push_str(&format_quarter_residual(residual));
}

/// Canonical signed residual term for a quarter offset: largest exact unit,
/// else the exact `a/bq` fraction.
pub(crate) fn format_quarter_residual(residual: Rational) -> String {
    if residual.is_zero() {
        return String::new();
    }
    let negative = residual.is_negative();
    let magnitude = residual.abs().unwrap_or(residual);
    let (unit, count) = largest_exact_unit(magnitude);
    let sign = if negative { '-' } else { '+' };
    if count == 1 {
        format!("{sign}{unit}")
    } else {
        format!("{sign}{count}*{unit}")
    }
}

fn append_time(text: &mut String, time: ExactDecimal) {
    if time.is_zero() && !time.is_negative() {
        return;
    }
    let negative = time.is_negative();
    let magnitude = if negative {
        time.checked_neg().unwrap_or(time)
    } else {
        time
    };
    let sign = if negative { '-' } else { '+' };
    text.push(sign);
    text.push_str(&format_time_magnitude(magnitude));
}

fn format_time_terms(time: ExactDecimal) -> String {
    if time.is_negative() {
        let magnitude = time.checked_neg().unwrap_or(time);
        return format!("-{}", format_time_magnitude(magnitude));
    }
    format_time_magnitude(time)
}

fn format_time_magnitude(time: ExactDecimal) -> String {
    let seconds = time.to_plain_string();
    // Whole milliseconds below one second read naturally as milliseconds.
    if let Ok(rational) = time.to_rational()
        && let Ok(millis) = rational.checked_mul(Rational::from_i128(1000))
        && millis.denominator() == 1
        && millis.is_positive()
        && millis.numerator() < 1000
    {
        return format!("{}ms", millis.numerator());
    }
    format!("{seconds}s")
}

fn largest_exact_unit(residual: Rational) -> (String, i128) {
    // Prefer w/h/q where they divide exactly, then ordinals by decreasing value.
    let mut best: Option<(Rational, String, i128)> = None;
    let candidates: [(i128, i128, &str); 3] = [(4, 1, "w"), (2, 1, "h"), (1, 1, "q")];
    for (num, den, name) in candidates {
        if let Ok(unit) = Rational::new(num, den)
            && let Ok(quotient) = residual.checked_div(unit)
            && quotient.denominator() == 1
            && quotient.numerator() > 0
        {
            let count = quotient.numerator();
            let better = best
                .as_ref()
                .map(|(best_unit, _, _)| unit > *best_unit)
                .unwrap_or(true);
            if better {
                best = Some((unit, name.to_string(), count));
            }
        }
    }
    for n in 1..=MAX_DENOMINATOR as u32 {
        if let Ok(unit) = Rational::new(4, i128::from(n))
            && let Ok(quotient) = residual.checked_div(unit)
            && quotient.denominator() == 1
            && quotient.numerator() > 0
        {
            let count = quotient.numerator();
            let better = best
                .as_ref()
                .map(|(best_unit, _, _)| unit > *best_unit)
                .unwrap_or(true);
            if better {
                best = Some((unit, canonical_ordinal(n), count));
            }
        }
    }
    if let Some((_, name, count)) = best {
        return (name, count);
    }
    // No single unit divides the residual exactly; keep the exact quarter fraction.
    (
        format!("{}/{}q", residual.numerator(), residual.denominator()),
        1,
    )
}

fn format_project_quarters(
    quarters: Rational,
    time: ExactDecimal,
    has_time: bool,
    meters: &ExactMeterMap,
) -> String {
    let mut text = if let Ok((bar, beat, residual)) = meters.bar_beat_floor(quarters) {
        let mut base = format!("{bar}:{beat}");
        if !residual.is_zero() {
            append_residual(&mut base, residual);
        }
        base
    } else {
        format_clip_quarters(quarters)
    };
    if has_time {
        append_time(&mut text, time);
    }
    text
}

#[derive(Clone, Debug)]
struct ParsedTerm {
    musical: Rational,
    time: ExactDecimal,
    has_musical: bool,
    has_time: bool,
    /// Replacement spelling when the authored form needed normalization.
    normalized: Option<String>,
    start: usize,
    end: usize,
}

fn scan_number(text: &str, start: usize) -> Result<(Rational, usize, bool), PositionError> {
    let bytes = text.as_bytes();
    let mut index = start;
    if index >= bytes.len() || !bytes[index].is_ascii_digit() {
        return Err(PositionError::new(start, "expected a number"));
    }
    while index < bytes.len() && bytes[index].is_ascii_digit() {
        index += 1;
    }
    let mut decimal = false;
    if index < bytes.len() && bytes[index] == b'.' {
        decimal = true;
        index += 1;
        if index >= bytes.len() || !bytes[index].is_ascii_digit() {
            return Err(PositionError::new(index, "expected digits after `.`"));
        }
        while index < bytes.len() && bytes[index].is_ascii_digit() {
            index += 1;
        }
    }
    let slice = &text[start..index];
    let value =
        Rational::parse_decimal(slice).map_err(|error| PositionError::new(start, error.message))?;
    Ok((value, index, decimal))
}

struct ParsedExpression {
    musical: Rational,
    time: ExactDecimal,
    has_musical: bool,
    has_time: bool,
    authored: String,
}

fn decimal_scale(text: &str) -> Option<u32> {
    let (_, fraction) = text.split_once('.')?;
    Some(fraction.len() as u32)
}

fn check_hard_bounds(value: Rational, decimal: bool, offset: usize) -> Result<(), PositionError> {
    let coefficient_too_large = if decimal {
        value > Rational::from_i128(MAX_COEFFICIENT)
    } else {
        value.numerator().abs() > MAX_COEFFICIENT
    };
    if coefficient_too_large {
        return Err(PositionError::new(
            offset,
            format!("coefficients are limited to {MAX_COEFFICIENT}"),
        ));
    }
    if value.denominator() > MAX_PARSE_DENOMINATOR {
        return Err(PositionError::new(
            offset,
            format!("denominators are limited to {MAX_PARSE_DENOMINATOR}"),
        ));
    }
    Ok(())
}

fn warn_decimal_coefficient(
    coefficient: Rational,
    resolved_quarters: Rational,
    text: &str,
    start: usize,
    end: usize,
    kind: ParseWarningKind,
    warnings: &mut Vec<WarningHit>,
) {
    let places = decimal_scale(text).unwrap_or(0);
    if coefficient.denominator() <= MAX_DENOMINATOR && places <= MAX_DECIMAL_PLACES {
        return;
    }
    let hint = if resolved_quarters.denominator() > MAX_DENOMINATOR {
        wide_denominator_decimal_hint(resolved_quarters)
    } else if coefficient.denominator() > MAX_DENOMINATOR {
        let exact = format_quarter_fraction(resolved_quarters);
        format!("write exact `{exact}` (`a/bq`) or a time term")
    } else {
        DECIMAL_MUSICAL_HINT.to_string()
    };
    warnings.push(WarningHit::new(
        start,
        end.saturating_sub(start),
        kind,
        hint,
    ));
}

fn format_quarter_fraction(value: Rational) -> String {
    if value.denominator() == 1 {
        format!("{}q", value.numerator())
    } else {
        format!("{}/{}q", value.numerator(), value.denominator())
    }
}

/// Explain when an exact reduced fraction exceeds the authoring denominator
/// limit of 128 and offer a nearby grid fraction with its signed offset as an
/// explicit choice rather than suggesting a rewrite that still warns.
fn wide_denominator_decimal_hint(resolved_quarters: Rational) -> String {
    let target = resolved_quarters.to_f64();
    let mut best_num = target.round() as i128;
    let mut best_den = 1_i128;
    let mut best_err = (best_num as f64 - target).abs();
    for den in 1..=MAX_DENOMINATOR {
        let num = (target * den as f64).round() as i128;
        let err = (num as f64 / den as f64 - target).abs();
        if err + 1e-15 < best_err {
            best_err = err;
            best_num = num;
            best_den = den;
        }
    }
    let exact = format_quarter_fraction(resolved_quarters);
    if !resolved_quarters.is_zero() && best_num == 0 {
        return format!(
            "exact `{exact}` still warns (denominator > {MAX_DENOMINATOR}); use a time term, or choose a supported `a/bq` grid"
        );
    }
    let nearest = Rational::new(best_num, best_den).expect("bounded denominator");
    let grid = format_quarter_fraction(nearest);
    let delta = nearest.to_f64() - target;
    let sign = if delta >= 0.0 { "+" } else { "-" };
    let abs_delta = delta.abs();
    let delta_text = if abs_delta >= 1e-5 {
        format!("{sign}{abs_delta:.5}q")
    } else {
        format!("{sign}{abs_delta:.7}q")
    };
    format!(
        "exact `{exact}` still warns (denominator > {MAX_DENOMINATOR}); use a time term, or choose a nearby grid `a/bq` such as `{grid}` ({delta_text})"
    )
}

fn warn_unit_denominator(
    start: usize,
    end: usize,
    manual_only: bool,
    warnings: &mut Vec<WarningHit>,
) {
    let mut hit = WarningHit::new(
        start,
        end.saturating_sub(start),
        ParseWarningKind::UnitDenominator,
        UNIT_DENOMINATOR_HINT,
    );
    if manual_only {
        hit = hit.manual_only();
    }
    warnings.push(hit);
}

fn validate_anchor_bounds(
    bar: u32,
    beat: u32,
    bar_offset: usize,
    beat_offset: usize,
    properties: Option<&ProjectProperties>,
    meters: &ExactMeterMap,
) -> Result<(), PositionError> {
    let base = properties
        .map(|properties| properties.time_signature)
        .unwrap_or(TimeSignature {
            numerator: 4,
            denominator: 4,
        });
    if bar == 0 {
        return Err(PositionError::new(
            bar_offset,
            format!(
                "bar 0 is invalid in meter {}/{}; bars are 1-based",
                base.numerator, base.denominator
            ),
        ));
    }
    let signature = meters.meter_at_bar(bar).ok_or_else(|| {
        PositionError::new(
            bar_offset,
            format!(
                "bar {bar} is invalid in meter {}/{}; bars are 1-based",
                base.numerator, base.denominator
            ),
        )
    })?;
    if beat == 0 {
        return Err(PositionError::new(
            beat_offset,
            format!(
                "beat 0 is invalid in meter {}/{}; beats are 1-based",
                signature.numerator, signature.denominator
            ),
        ));
    }
    if beat > u32::from(signature.numerator) {
        return Err(PositionError::new(
            beat_offset,
            format!(
                "beat {beat} exceeds the numerator {} of meter {}/{} at bar {bar}",
                signature.numerator, signature.numerator, signature.denominator
            ),
        ));
    }
    Ok(())
}

fn parse_position_terms(
    text: &str,
    start: usize,
    context: PositionContext,
    anchor: Option<(u32, u32)>,
    warnings: &mut Vec<WarningHit>,
) -> Result<ParsedExpression, PositionError> {
    let mut cursor = start;
    let mut musical = Rational::zero();
    let mut time = ExactDecimal::zero();
    let mut has_musical = false;
    let mut has_time = false;
    if anchor.is_some() {
        has_musical = true;
    }
    let mut terms_seen = 0_usize;
    let mut normalized_edits: Vec<(usize, usize, String)> = Vec::new();

    while cursor < text.len() {
        let operator = text.as_bytes()[cursor];
        let sign: i128;
        if operator == b'+' {
            sign = 1;
            cursor += 1;
        } else if operator == b'-' {
            sign = -1;
            cursor += 1;
        } else if anchor.is_some() || terms_seen > 0 {
            return Err(PositionError::new(
                cursor,
                format!("expected `+` or `-` before `{}`", &text[cursor..]),
            ));
        } else {
            sign = 1;
        }
        if cursor >= text.len() {
            return Err(PositionError::new(
                cursor,
                "expected a term after the operator",
            ));
        }
        terms_seen += 1;
        if terms_seen > MAX_POSITION_TERMS {
            return Err(PositionError::new(
                cursor,
                format!("a position has at most {MAX_POSITION_TERMS} terms"),
            ));
        }
        let term = parse_one_term(text, cursor, context, warnings)?;
        if let Some(normalized) = &term.normalized {
            normalized_edits.push((term.start, term.end, normalized.clone()));
        }
        if term.has_musical {
            has_musical = true;
            let signed = if sign < 0 {
                term.musical
                    .checked_neg()
                    .map_err(|error| PositionError::new(term.start, error.message))?
            } else {
                term.musical
            };
            musical = musical
                .checked_add(signed)
                .map_err(|error| PositionError::new(term.start, error.message))?;
        }
        if term.has_time {
            has_time = true;
            let signed = if sign < 0 {
                term.time
                    .checked_neg()
                    .map_err(|error| PositionError::new(term.start, error.message))?
            } else {
                term.time
            };
            time = time
                .checked_add(signed)
                .map_err(|error| PositionError::new(term.start, error.message))?;
        }
        cursor = term.end;
        if cursor < text.len() && text.as_bytes()[cursor] != b'+' && text.as_bytes()[cursor] != b'-'
        {
            return Err(PositionError::new(
                cursor,
                format!("unexpected `{}` in position", &text[cursor..]),
            ));
        }
    }
    if terms_seen == 0 {
        return Err(PositionError::new(start, "expected a position expression"));
    }

    // Apply normalizations (currently the unreadable `3/8th` rewrite).
    let mut authored = text.to_string();
    for (term_start, term_end, replacement) in normalized_edits.into_iter().rev() {
        if term_start >= start && term_end <= authored.len() {
            authored.replace_range(term_start..term_end, &replacement);
        }
    }

    // Negative results are refused before the value reaches the clock. An
    // anchored residual may be negative while the resolved anchor is positive;
    // the caller checks the combined value.
    if anchor.is_none()
        && ((!has_time && musical.is_negative()) || (!has_musical && time.is_negative()))
    {
        return Err(PositionError::new(start, "a position must not be negative"));
    }
    Ok(ParsedExpression {
        musical,
        time,
        has_musical,
        has_time,
        authored,
    })
}

fn parse_one_term(
    text: &str,
    start: usize,
    context: PositionContext,
    warnings: &mut Vec<WarningHit>,
) -> Result<ParsedTerm, PositionError> {
    let bytes = text.as_bytes();
    let cursor = start;

    // Multiple digits/multiplier forms.
    if cursor < bytes.len() && bytes[cursor].is_ascii_digit() {
        // Legacy unreadable form: `3/8th` -> (3 / 8) * 8th = 3/16q.
        if let Some(legacy) = parse_legacy_divided_ordinal(text, cursor)? {
            let mut term = legacy.term;
            term.start = start;
            term.end = legacy.end;
            term.normalized = Some(format_term_canonical(term.musical));
            return validate_term_context(term, context);
        }
        let (number, after_number, decimal) = scan_number(text, cursor)?;
        if after_number < bytes.len() && bytes[after_number] == b'*' {
            if decimal || number.denominator() != 1 || number.numerator() > MAX_COEFFICIENT {
                return Err(PositionError::new(
                    cursor,
                    format!("coefficient must be a whole number up to {MAX_COEFFICIENT}"),
                ));
            }
            let unit_start = after_number + 1;
            let (unit, end, dots, canonical_unit, raw_unit) =
                parse_unit_and_modifiers(text, unit_start)?;
            let value = apply_unit_coefficient(unit, number, dots, &raw_unit, cursor)?;
            let normalized = if canonical_unit != raw_unit || value.normalize_rewrite.is_some() {
                Some(format_term_after_coefficient(
                    number.numerator(),
                    &canonical_unit,
                    dots,
                    &value.parsed,
                ))
            } else {
                None
            };
            let term = ParsedTerm {
                musical: value.parsed.0,
                time: value.parsed.1,
                has_musical: value.has_musical,
                has_time: value.has_time,
                normalized,
                start,
                end,
            };
            return validate_term_context(term, context);
        }
        if after_number < bytes.len() && bytes[after_number] == b'/' {
            // Could be a rational coefficient `16/3q`, legacy `3/8th`,
            // division by a unit `3/q`, or a bare fraction `1/4`.
            let slash = after_number;
            let den_cursor = slash + 1;
            if den_cursor >= bytes.len() || !bytes[den_cursor].is_ascii_digit() {
                return Err(PositionError::new(
                    slash,
                    "dividing by a unit is refused; write a fractional coefficient like `16/3q`",
                ));
            }
            let (den, after_den, den_decimal) = scan_number(text, den_cursor)?;
            if den.is_zero() {
                return Err(PositionError::new(den_cursor, "division by zero"));
            }
            if den_decimal || den.denominator() != 1 || den.numerator() < 0 {
                return Err(PositionError::new(
                    den_cursor,
                    "a denominator must be a positive whole number",
                ));
            }
            if den.numerator() > MAX_PARSE_DENOMINATOR {
                return Err(PositionError::new(
                    den_cursor,
                    format!("denominators are limited to {MAX_PARSE_DENOMINATOR}"),
                ));
            }
            if after_den == text.len() || matches!(bytes[after_den], b'+' | b'-') {
                // A bare fraction in the position slot.
                let hint = if start == 0
                    && after_den == text.len()
                    && number.numerator() == 1
                    && den.numerator() == 4
                {
                    "write `16th` or `1/4q`".to_string()
                } else {
                    let replacement = fraction_to_unit_hint(number, den);
                    match replacement {
                        Some(unit) => format!("write `{unit}`"),
                        None => "write the unit after the denominator, like `1/4q`".to_string(),
                    }
                };
                return Err(PositionError::new(
                    start,
                    format!("a bare fraction is not a position; {hint}"),
                ));
            }
            // Read the unit after the denominator.
            let unit_start = after_den;
            if !bytes[unit_start].is_ascii_digit() && !bytes[unit_start].is_ascii_alphabetic() {
                return Err(PositionError::new(
                    unit_start,
                    format!("unexpected `{}` after denominator", &text[unit_start..]),
                ));
            }
            // Distinguish `3/8th` (unit is ordinal) from `16/3q` (letter unit).
            if bytes[unit_start].is_ascii_digit() {
                // Legacy `3/8th`: denominator here is actually the ordinal unit prefix.
                let legacy = parse_legacy_divided_ordinal(text, cursor)?
                    .ok_or_else(|| PositionError::new(unit_start, "invalid unit after `/`"))?;
                let mut term = legacy.term;
                term.start = start;
                term.end = legacy.end;
                term.normalized = Some(format_term_canonical(term.musical));
                return validate_term_context(term, context);
            }
            let (unit, end, dots, canonical_unit, raw_unit) =
                parse_unit_and_modifiers(text, unit_start)?;
            if den_decimal || den.numerator() > MAX_COEFFICIENT {
                return Err(PositionError::new(
                    den_cursor,
                    format!("coefficients are limited to {MAX_COEFFICIENT}"),
                ));
            }
            let coefficient = Rational::new(number.numerator(), den.numerator())
                .map_err(|error| PositionError::new(start, error.message))?;
            check_hard_bounds(coefficient, false, start)?;
            if coefficient.denominator() > MAX_DENOMINATOR {
                warn_unit_denominator(start, end, coefficient.numerator().abs() != 1, warnings);
            }
            let value = apply_unit_coefficient(unit, coefficient, dots, &raw_unit, cursor)?;
            let normalized = if canonical_unit != raw_unit || value.normalize_rewrite.is_some() {
                Some(format_term_after_rational(
                    number.numerator(),
                    den.numerator(),
                    &canonical_unit,
                    dots,
                    &value.parsed,
                ))
            } else {
                None
            };
            let term = ParsedTerm {
                musical: value.parsed.0,
                time: value.parsed.1,
                has_musical: value.has_musical,
                has_time: value.has_time,
                normalized,
                start,
                end,
            };
            return validate_term_context(term, context);
        }
        // Direct coefficient without `*` or `/`: `2w`, `1.5s`, or an ordinal unit.
        if after_number < bytes.len() && bytes[after_number].is_ascii_alphabetic() {
            let suffix_start = after_number;
            let suffix_end = suffix_start
                + bytes[suffix_start..]
                    .iter()
                    .take_while(|byte| byte.is_ascii_alphabetic())
                    .count();
            let suffix = &text[suffix_start..suffix_end];
            let is_ordinal_suffix =
                suffix.len() >= 2 && matches!(&suffix[..2], "st" | "nd" | "rd" | "th");
            if !decimal && is_ordinal_suffix {
                // Whole token starts with an ordinal unit such as `16th`;
                // any following `t` or `N:M` is a duration tuplet modifier.
                let unit_end = suffix_start + 2;
                let unit_text = &text[cursor..unit_end];
                let unit = parse_unit(unit_text)
                    .map_err(|error| PositionError::new(cursor, error.message))?;
                let canonical = ordinal_parts(unit_text)
                    .map(|(n, _)| canonical_ordinal(n))
                    .unwrap_or_else(|| unit_text.to_string());
                let (end, dots) = unit_dots(bytes, unit_end)?;
                reject_tuplet_or_tie(text, end)?;
                let parsed = apply_unit(unit, dots, text, cursor)?;
                let normalized = (canonical != unit_text)
                    .then(|| format!("{canonical}{}", ".".repeat(usize::from(dots))));
                let term = ParsedTerm {
                    musical: parsed.0,
                    time: parsed.1,
                    has_musical: matches!(unit, UnitKind::Musical(_)),
                    has_time: !matches!(unit, UnitKind::Musical(_)),
                    normalized,
                    start,
                    end,
                };
                return validate_term_context(term, context);
            }
            // Coefficient directly before a unit: `2w`, `1.5s`.
            check_hard_bounds(number, decimal, cursor)?;
            let (unit, end, dots, canonical_unit, raw_unit) =
                parse_unit_and_modifiers(text, suffix_start)?;
            let value = apply_unit_coefficient(unit, number, dots, &raw_unit, cursor)?;
            if decimal && matches!(unit, UnitKind::Musical(_)) {
                warn_decimal_coefficient(
                    number,
                    value.parsed.0,
                    &text[cursor..after_number],
                    start,
                    end,
                    ParseWarningKind::DecimalCoefficient,
                    warnings,
                );
            }
            let normalized = if canonical_unit != raw_unit || value.normalize_rewrite.is_some() {
                Some(format_term_after_rational(
                    number.numerator(),
                    number.denominator(),
                    &canonical_unit,
                    dots,
                    &value.parsed,
                ))
            } else {
                None
            };
            let term = ParsedTerm {
                musical: value.parsed.0,
                time: value.parsed.1,
                has_musical: value.has_musical,
                has_time: value.has_time,
                normalized,
                start,
                end,
            };
            return validate_term_context(term, context);
        }
        // Bare lone number handled by caller; ending here means a lone number
        // appears inside a sum.
        if after_number >= text.len() || matches!(bytes[after_number], b'+' | b'-') {
            return Err(PositionError::new(
                after_number.min(text.len()),
                format!(
                    "a bare number stands alone in a position; write `{}q{}`",
                    number.numerator(),
                    &text[after_number..]
                ),
            ));
        }
        if after_number < bytes.len() && bytes[after_number] == b'.' {
            // Handled by scan_number; unreachable for valid decimal.
        }
        if after_number < bytes.len() && bytes[after_number] == b':' {
            // Decimal beat or third component encountered inside a term.
            return Err(PositionError::new(
                after_number,
                "no third component or decimal beat; write a unit term like `1:2+8th`",
            ));
        }
        return Err(PositionError::new(
            after_number,
            format!("unexpected `{}` after number", &text[after_number..]),
        ));
    }

    // Unit-first term: `q`, `12th`, `w/3`, `8th.`
    if bytes[cursor].is_ascii_alphabetic() || bytes[cursor].is_ascii_digit() {
        let (unit, end, dots, canonical_unit, raw_unit) = parse_unit_and_modifiers(text, cursor)?;
        if end < bytes.len() && bytes[end] == b'/' {
            let slash = end;
            let divisor_start = slash + 1;
            if divisor_start >= bytes.len() || !bytes[divisor_start].is_ascii_digit() {
                return Err(PositionError::new(
                    slash,
                    "`UNIT/INT` needs a positive whole divisor",
                ));
            }
            let (divisor, after_divisor, decimal) = scan_number(text, divisor_start)?;
            if divisor.is_zero() {
                return Err(PositionError::new(divisor_start, "division by zero"));
            }
            if decimal || divisor.denominator() != 1 || divisor.numerator() < 0 {
                return Err(PositionError::new(
                    divisor_start,
                    "a divisor must be a positive whole number",
                ));
            }
            if divisor.numerator() > MAX_PARSE_DENOMINATOR {
                return Err(PositionError::new(
                    divisor_start,
                    format!("denominators are limited to {MAX_PARSE_DENOMINATOR}"),
                ));
            }
            if divisor.numerator() > MAX_DENOMINATOR {
                warn_unit_denominator(start, after_divisor, false, warnings);
            }
            if after_divisor < bytes.len() && bytes[after_divisor] == b'/' {
                return Err(PositionError::new(
                    after_divisor,
                    "dividing by a unit is refused",
                ));
            }
            let quotient = Rational::new(1, divisor.numerator())
                .map_err(|error| PositionError::new(divisor_start, error.message))?;
            let value = apply_unit_coefficient(unit, quotient, dots, &raw_unit, cursor)?;
            let normalized = (canonical_unit != raw_unit).then(|| {
                format!(
                    "{}{}/{}",
                    canonical_unit,
                    ".".repeat(usize::from(dots)),
                    divisor.numerator()
                )
            });
            let term = ParsedTerm {
                musical: value.parsed.0,
                time: value.parsed.1,
                has_musical: value.has_musical,
                has_time: value.has_time,
                normalized,
                start,
                end: after_divisor,
            };
            return validate_term_context(term, context);
        }
        reject_tuplet_or_tie(text, end)?;
        let parsed = apply_unit(unit, dots, text, cursor)?;
        let normalized = (canonical_unit != raw_unit)
            .then(|| format!("{}{}", canonical_unit, ".".repeat(usize::from(dots))));
        let term = ParsedTerm {
            musical: parsed.0,
            time: parsed.1,
            has_musical: matches!(unit, UnitKind::Musical(_)),
            has_time: !matches!(unit, UnitKind::Musical(_)),
            normalized,
            start,
            end,
        };
        return validate_term_context(term, context);
    }

    Err(PositionError::new(
        cursor,
        format!("unexpected `{}` in position", &text[cursor..]),
    ))
}

struct CoefficientValue {
    parsed: (Rational, ExactDecimal),
    has_musical: bool,
    has_time: bool,
    normalize_rewrite: Option<()>,
}

fn apply_unit_coefficient(
    unit: UnitKind,
    coefficient: Rational,
    dots: u8,
    raw_unit: &str,
    offset: usize,
) -> Result<CoefficientValue, PositionError> {
    match unit {
        UnitKind::Musical(value) => {
            let base = value
                .checked_mul(coefficient)
                .map_err(|error| PositionError::new(offset, error.message))?;
            let value =
                dotted(base, dots).map_err(|error| PositionError::new(offset, error.message))?;
            Ok(CoefficientValue {
                parsed: (value, ExactDecimal::zero()),
                has_musical: true,
                has_time: false,
                normalize_rewrite: None,
            })
        }
        UnitKind::Seconds | UnitKind::Milliseconds => {
            if dots > 0 {
                return Err(PositionError::new(
                    offset,
                    "dots apply to musical units only, not seconds",
                ));
            }
            let seconds = if raw_unit == "ms" {
                coefficient
                    .checked_div(Rational::from_i128(1000))
                    .map_err(|error| PositionError::new(offset, error.message))?
            } else {
                coefficient
            };
            let decimal = seconds.to_exact_decimal().ok_or_else(|| {
                PositionError::new(offset, "elapsed time must be an exact decimal")
            })?;
            Ok(CoefficientValue {
                parsed: (Rational::zero(), decimal),
                has_musical: false,
                has_time: true,
                normalize_rewrite: None,
            })
        }
    }
}

fn apply_unit(
    unit: UnitKind,
    dots: u8,
    _text: &str,
    offset: usize,
) -> Result<(Rational, ExactDecimal), PositionError> {
    match unit {
        UnitKind::Musical(value) => Ok((
            dotted(value, dots).map_err(|error| PositionError::new(offset, error.message))?,
            ExactDecimal::zero(),
        )),
        UnitKind::Seconds | UnitKind::Milliseconds => {
            if dots > 0 {
                return Err(PositionError::new(
                    offset,
                    "dots apply to musical units only, not seconds",
                ));
            }
            let decimal = if matches!(unit, UnitKind::Milliseconds) {
                ExactDecimal::parse_decimal("0.001")
                    .map_err(|error| PositionError::new(offset, error.message))?
            } else {
                ExactDecimal::parse_decimal("1")
                    .map_err(|error| PositionError::new(offset, error.message))?
            };
            Ok((Rational::zero(), decimal))
        }
    }
}

fn unit_dots(bytes: &[u8], start: usize) -> Result<(usize, u8), PositionError> {
    let mut end = start;
    while bytes.get(end) == Some(&b'.') {
        if end - start == 2 {
            return Err(PositionError::new(end, "a unit has at most two dots"));
        }
        end += 1;
    }
    Ok((end, (end - start) as u8))
}

fn parse_unit_and_modifiers(
    text: &str,
    start: usize,
) -> Result<(UnitKind, usize, u8, String, String), PositionError> {
    let bytes = text.as_bytes();
    let mut end = start;
    if bytes.get(start).is_some_and(u8::is_ascii_alphabetic) {
        let alpha_end = start
            + bytes[start..]
                .iter()
                .take_while(|byte| byte.is_ascii_alphabetic())
                .count();
        if text[start..alpha_end].starts_with("ms") {
            end = start + 2;
        } else if matches!(bytes[start], b'w' | b'h' | b'q' | b's') {
            end = start + 1;
        } else {
            end = alpha_end;
        }
    } else if bytes.get(start).is_some_and(u8::is_ascii_digit) {
        while end < bytes.len() && bytes[end].is_ascii_digit() {
            end += 1;
        }
        let suffix_end = end + 2;
        while end < bytes.len() && end < suffix_end && bytes[end].is_ascii_alphabetic() {
            end += 1;
        }
    }
    if end == start {
        return Err(PositionError::new(start, "expected a unit"));
    }
    let raw = text[start..end].to_string();
    // Fraction of whole note? `3/8th` handled before this point.
    if let Some(suggestion) = near_miss_suggestion(&raw) {
        return Err(PositionError::new(
            start,
            format!("unknown unit `{raw}`; write `{suggestion}`"),
        ));
    }
    if raw.eq_ignore_ascii_case("bpm") {
        let count = text[..start]
            .bytes()
            .rev()
            .take_while(|byte| byte.is_ascii_digit())
            .count();
        let hint = &text[start.saturating_sub(count)..start];
        let hint = if hint.is_empty() { "96" } else { hint };
        return Err(PositionError::new(
            start,
            format!("tempo is a bare number; write `{hint}`"),
        ));
    }
    let unit = parse_unit(&raw).map_err(|error| PositionError::new(start, error.message))?;
    let (cursor, dots) = unit_dots(bytes, end)?;
    if dots > 0 && !matches!(unit, UnitKind::Musical(_)) {
        return Err(PositionError::new(
            end,
            "dots apply to musical units only, not seconds",
        ));
    }
    // Canonicalize ordinal spelling for authored preservation.
    let canonical = if let Some(kind) = ordinal_parts(&raw) {
        canonical_ordinal(kind.0)
    } else {
        raw.clone()
    };
    Ok((unit, cursor, dots, canonical, raw))
}

fn ordinal_parts(token: &str) -> Option<(u32, &str)> {
    let digits = token
        .bytes()
        .take_while(|byte| byte.is_ascii_digit())
        .count();
    if digits == 0 || digits == token.len() {
        return None;
    }
    let n = token[..digits].parse::<u32>().ok()?;
    Some((n, &token[digits..]))
}

fn reject_tuplet_or_tie(text: &str, offset: usize) -> Result<(), PositionError> {
    let bytes = text.as_bytes();
    let mut cursor = offset;
    while cursor < bytes.len() && bytes[cursor].is_ascii_digit() {
        cursor += 1;
    }
    if let Some(byte) = bytes.get(cursor)
        && (*byte == b':' || *byte == b'~')
    {
        return Err(PositionError::new(
            cursor,
            "tuplets and ties belong in the event duration slot, not a position",
        ));
    }
    if bytes.get(offset) == Some(&b't') {
        return Err(PositionError::new(
            offset,
            "tuplets and ties belong in the event duration slot, not a position",
        ));
    }
    if cursor > offset && cursor < bytes.len() && bytes[cursor].is_ascii_alphabetic() {
        // e.g. `q3` without a colon is just an unknown form.
        return Err(PositionError::new(
            offset,
            format!("unexpected `{}` in position", &text[offset..]),
        ));
    }
    Ok(())
}

fn parse_legacy_divided_ordinal(
    text: &str,
    start: usize,
) -> Result<Option<LegacyOrdinal>, PositionError> {
    let bytes = text.as_bytes();
    let mut cursor = start;
    while cursor < bytes.len() && bytes[cursor].is_ascii_digit() {
        cursor += 1;
    }
    if cursor == start || bytes.get(cursor) != Some(&b'/') {
        return Ok(None);
    }
    let slash = cursor;
    cursor += 1;
    if cursor >= bytes.len() || !bytes[cursor].is_ascii_digit() {
        return Ok(None);
    }
    let ordinal_start = cursor;
    while cursor < bytes.len() && bytes[cursor].is_ascii_digit() {
        cursor += 1;
    }
    let suffix_start = cursor;
    while cursor < bytes.len() && bytes[cursor].is_ascii_alphabetic() {
        cursor += 1;
    }
    if suffix_start == cursor {
        return Ok(None);
    }
    let suffix = &text[suffix_start..cursor];
    if !matches!(suffix, "st" | "nd" | "rd" | "th") {
        return Ok(None);
    }
    let numerator = text[start..slash]
        .parse::<i128>()
        .map_err(|_| PositionError::new(start, "invalid numerator"))?;
    let n = text[ordinal_start..suffix_start]
        .parse::<u32>()
        .map_err(|_| PositionError::new(ordinal_start, "invalid ordinal unit"))?;
    if n == 0 || n > MAX_DENOMINATOR as u32 {
        return Err(PositionError::new(
            ordinal_start,
            format!("ordinal unit must be 1..={MAX_DENOMINATOR}"),
        ));
    }
    if suffix != crate::units::ordinal_suffix(n) && suffix != "th" {
        let canonical = canonical_ordinal(n);
        return Err(PositionError::new(
            suffix_start,
            format!(
                "unknown unit `{}{}`; write `{canonical}`",
                &text[ordinal_start..suffix_start],
                suffix
            ),
        ));
    }
    if numerator > MAX_COEFFICIENT {
        return Err(PositionError::new(
            start,
            format!("coefficient is limited to {MAX_COEFFICIENT}"),
        ));
    }
    let unit_kind = parse_unit(&text[ordinal_start..suffix_start + suffix.len()])
        .map_err(|error| PositionError::new(ordinal_start, error.message))?;
    let UnitKind::Musical(unit_value) = unit_kind else {
        return Err(PositionError::new(
            ordinal_start,
            "time units cannot divide an ordinal",
        ));
    };
    // `3/8th` = (3 / 8) * 8th = 3/16q.
    let coefficient = Rational::new(numerator, i128::from(n))
        .map_err(|error| PositionError::new(start, error.message))?;
    let value = unit_value
        .checked_mul(coefficient)
        .map_err(|error| PositionError::new(start, error.message))?;
    let term = ParsedTerm {
        musical: value,
        time: ExactDecimal::zero(),
        has_musical: true,
        has_time: false,
        normalized: None,
        start,
        end: cursor,
    };
    Ok(Some(LegacyOrdinal { term, end: cursor }))
}

struct LegacyOrdinal {
    term: ParsedTerm,
    end: usize,
}

fn format_term_canonical(quarters: Rational) -> String {
    if quarters.denominator() == 1 {
        format!("{}q", quarters.numerator())
    } else {
        format!("{}/{}q", quarters.numerator(), quarters.denominator())
    }
}

fn format_term_after_coefficient(
    coefficient: i128,
    unit: &str,
    dots: u8,
    parsed: &(Rational, ExactDecimal),
) -> String {
    if parsed.0.is_zero() && !parsed.1.is_zero() {
        return format!("{}{}", parsed.1.to_plain_string(), unit);
    }
    format!("{coefficient}*{}{}", unit, ".".repeat(usize::from(dots)))
}

fn format_term_after_rational(
    numerator: i128,
    denominator: i128,
    unit: &str,
    dots: u8,
    parsed: &(Rational, ExactDecimal),
) -> String {
    if parsed.0.is_zero() && !parsed.1.is_zero() {
        return format!("{}{}", parsed.1.to_plain_string(), unit);
    }
    if denominator == 1 {
        format!("{numerator}{}{}", unit, ".".repeat(usize::from(dots)))
    } else {
        format!(
            "{numerator}/{denominator}{}{}",
            unit,
            ".".repeat(usize::from(dots))
        )
    }
}

fn fraction_to_unit_hint(numerator: Rational, denominator: Rational) -> Option<String> {
    if numerator.denominator() != 1 || denominator.denominator() != 1 {
        return None;
    }
    let n = numerator.numerator();
    let d = denominator.numerator();
    if n <= 0 || d <= 0 {
        return None;
    }
    // A whole-note fraction `n/d` maps to the ordinal unit whose count equals
    // the denominator.
    if n == 1 && d <= MAX_DENOMINATOR {
        return Some(canonical_ordinal(d as u32));
    }
    None
}

fn validate_term_context(
    term: ParsedTerm,
    context: PositionContext,
) -> Result<ParsedTerm, PositionError> {
    if context == PositionContext::SourceTime && term.has_musical {
        return Err(PositionError::new(
            term.start,
            "source-time positions take seconds or milliseconds only",
        ));
    }
    Ok(term)
}

/// Parse one position expression (no leading `@`, no brackets).
pub fn parse_position(
    input: &str,
    context: PositionContext,
    properties: Option<&ProjectProperties>,
) -> Result<Position, PositionError> {
    let mut warnings = Vec::new();
    parse_position_inner(input, context, properties, &mut warnings)
}

/// Parse one position and return its non-fatal authoring warnings.
pub fn parse_position_with_warnings(
    input: &str,
    context: PositionContext,
    properties: Option<&ProjectProperties>,
) -> Result<(Position, Vec<ParseWarning>), PositionError> {
    let mut warnings = Vec::new();
    let position = parse_position_inner(input, context, properties, &mut warnings)?;
    Ok((position, finish_warnings(input, warnings)))
}

pub(crate) fn parse_position_inner(
    input: &str,
    context: PositionContext,
    properties: Option<&ProjectProperties>,
    warnings: &mut Vec<WarningHit>,
) -> Result<Position, PositionError> {
    parse_position_cached(input, context, properties, None, warnings)
}
pub(crate) fn parse_position_cached(
    input: &str,
    context: PositionContext,
    properties: Option<&ProjectProperties>,
    clock: Option<&crate::timing::ProjectClock>,
    warnings: &mut Vec<WarningHit>,
) -> Result<Position, PositionError> {
    if input.is_empty() {
        return Err(PositionError::new(0, "expected a position"));
    }
    for (offset, ch) in input.char_indices() {
        if ch == '(' || ch == ')' {
            return Err(PositionError::new(
                offset,
                "parentheses are not allowed in positions; write `16/3q` or `5q+12th`",
            ));
        }
        if ch.is_whitespace() {
            return Err(PositionError::new(
                offset,
                "a position expression contains no spaces; a range separates its ends with ` - `",
            ));
        }
        if !ch.is_ascii() {
            return Err(PositionError::new(
                offset,
                "a position uses ASCII digits, units and operators",
            ));
        }
    }

    let bytes = input.as_bytes();

    // Anchor: leading integer, colon, integer.
    let leading_digits = bytes
        .iter()
        .take_while(|byte| byte.is_ascii_digit())
        .count();
    if leading_digits > 0 && bytes.get(leading_digits) == Some(&b':') {
        let bar_text = &input[..leading_digits];
        let mut beat_cursor = leading_digits + 1;
        if beat_cursor >= bytes.len() || !bytes[beat_cursor].is_ascii_digit() {
            return Err(PositionError::new(
                beat_cursor,
                "bar:beat needs an integer beat",
            ));
        }
        while beat_cursor < bytes.len() && bytes[beat_cursor].is_ascii_digit() {
            beat_cursor += 1;
        }
        let beat_text = &input[leading_digits + 1..beat_cursor];
        let bar = bar_text
            .parse::<u32>()
            .map_err(|_| PositionError::new(0, "bar number is too large"))?;
        let beat = beat_text
            .parse::<u32>()
            .map_err(|_| PositionError::new(leading_digits + 1, "beat number is too large"))?;
        let map;
        let meters = match clock {
            Some(clock) => clock.exact_meters(),
            None => {
                map = ExactMeterMap::from_properties(properties);
                &map
            }
        };
        validate_anchor_bounds(bar, beat, 0, leading_digits + 1, properties, meters)?;
        if bytes.get(beat_cursor) == Some(&b':') {
            let third = &input[beat_cursor + 1..];
            let suggestion = if third.is_empty() || third.bytes().all(|byte| byte == b'0') {
                format!("{bar}:{beat}")
            } else if let Ok(value) = third.parse::<u64>() {
                format!("{bar}:{beat}+{value}*16th")
            } else {
                format!("{bar}:{beat}+{third}*16th")
            };
            return Err(PositionError::new(
                beat_cursor,
                format!("no third component; write `{suggestion}`"),
            ));
        }
        if bytes.get(beat_cursor) == Some(&b'.') {
            let fraction = &input[beat_cursor..];
            let hint = decimal_beat_hint(bar_text, beat_text, fraction, properties);
            return Err(PositionError::new(
                beat_cursor,
                format!("no decimal beat; write `{hint}`"),
            ));
        }
        let has_terms = beat_cursor < input.len();
        if !has_terms && context == PositionContext::Project {
            return Ok(Position::new(bar, beat, 0));
        }
        let (residual_musical, time, has_time, authored) = if has_terms {
            let parsed = parse_position_terms(
                input,
                beat_cursor,
                PositionContext::Project,
                Some((bar, beat)),
                warnings,
            )?;
            (
                parsed.musical,
                parsed.time,
                parsed.has_time,
                Some(parsed.authored),
            )
        } else {
            (Rational::zero(), ExactDecimal::zero(), false, None)
        };
        let anchor_quarters = meters
            .anchor_quarters(bar, beat, 0)
            .map_err(|message| PositionError::new(leading_digits, message))?;
        let total_musical = anchor_quarters
            .checked_add(residual_musical)
            .map_err(|error| PositionError::new(0, error.message))?;
        if !has_time && total_musical.is_negative() {
            return Err(PositionError::new(0, "a position must not be negative"));
        }
        if has_time && total_musical.is_zero() && time.is_negative() {
            return Err(PositionError::new(0, "a position must not be negative"));
        }
        if context == PositionContext::Clip || context == PositionContext::SourceTime {
            let hint = clip_position_hint(total_musical, time, has_time);
            let message = if context == PositionContext::SourceTime {
                "source-time positions take seconds or milliseconds only".to_string()
            } else {
                format!("bar:beat is project time; inside a clip write `@{hint}`")
            };
            return Err(PositionError::new(leading_digits, message));
        }
        let position = Position {
            bar,
            beat,
            subdivision: 0,
            exact: Some(Box::new(PositionExact {
                musical: residual_musical,
                time,
                anchored: true,
                has_musical: true,
                has_time,
            })),
            authored: authored.map(String::into_boxed_str),
        };
        if has_time {
            validate_time_position(&position, properties, clock)?;
        }
        return Ok(position);
    }

    // Lone bare number: whole expression is quarters.
    if leading_digits > 0 {
        let (number, after, decimal) = scan_number(input, 0)?;
        if after == input.len() {
            if context == PositionContext::SourceTime {
                return Err(PositionError::new(
                    0,
                    format!(
                        "source-time positions take seconds or milliseconds; write `{}s`",
                        input
                    ),
                ));
            }
            if number.is_negative() {
                return Err(PositionError::new(0, "a position must not be negative"));
            }
            check_hard_bounds(number, decimal, 0)?;
            if decimal {
                warn_decimal_coefficient(
                    number,
                    number,
                    &input[..after],
                    0,
                    after,
                    ParseWarningKind::BareDecimal,
                    warnings,
                );
            }
            return Ok(Position {
                bar: 1,
                beat: 1,
                subdivision: 0,
                exact: Some(Box::new(PositionExact {
                    musical: number,
                    time: ExactDecimal::zero(),
                    anchored: false,
                    has_musical: true,
                    has_time: false,
                })),
                authored: Some(input.to_string().into_boxed_str()),
            });
        }
    }

    // A bare fraction `1/4` in the lone position slot gets the spec hint.
    if leading_digits > 0
        && bytes.get(leading_digits) == Some(&b'/')
        && input[leading_digits + 1..]
            .bytes()
            .all(|byte| byte.is_ascii_digit())
        && leading_digits + 1 < bytes.len()
    {
        if input[leading_digits + 1..].bytes().all(|byte| byte == b'0') {
            return Err(PositionError::new(leading_digits, "division by zero"));
        }
        if input == "1/4" {
            return Err(PositionError::new(
                0,
                "a bare fraction is not a position; write `16th` or `1/4q`",
            ));
        }
        return Err(PositionError::new(
            0,
            "a bare fraction is not a position; write the unit after the denominator, like `16/3q`",
        ));
    }

    // Mixed bare number plus unit terms: give the rewrite hint.
    if leading_digits > 0 {
        let (number, after, _decimal) = scan_number(input, 0)?;
        if after < input.len() && matches!(bytes[after], b'+' | b'-') {
            let rest = &input[after..];
            let hint = if let Some(fraction) = rest.strip_prefix("+1/8") {
                let _ = fraction;
                format!("{number}q+8th")
            } else {
                format!("{number}q{rest}")
            };
            let _ = number;
            return Err(PositionError::new(
                after,
                format!("a bare number stands alone in a position; write `{hint}`"),
            ));
        }
    }

    // A bare whole-note fraction inside an additive expression: suggest the
    // unit spelling with the surrounding prefix kept.
    if let Some((offset, replacement)) = bare_fraction_in_sum(input) {
        let rewritten = format!(
            "{}{}{}",
            &input[..offset],
            replacement.0,
            &input[replacement.1..]
        );
        return Err(PositionError::new(
            offset,
            format!("a bare fraction is not a position; write `{rewritten}`"),
        ));
    }

    let parsed = parse_position_terms(input, 0, context, None, warnings)?;
    let (musical, time, has_musical, has_time, authored) = (
        parsed.musical,
        parsed.time,
        parsed.has_musical,
        parsed.has_time,
        parsed.authored,
    );
    if !has_time && musical.is_negative() {
        return Err(PositionError::new(0, "a position must not be negative"));
    }
    if !has_musical && time.is_negative() {
        return Err(PositionError::new(0, "a position must not be negative"));
    }
    let position = Position {
        bar: 1,
        beat: 1,
        subdivision: 0,
        exact: Some(Box::new(PositionExact {
            musical,
            time,
            anchored: false,
            has_musical,
            has_time,
        })),
        authored: Some(authored.into_boxed_str()),
    };
    if has_time && has_musical && context != PositionContext::Clip {
        validate_time_position(&position, properties, clock)?;
    }
    Ok(position)
}

/// Refuse a mixed musical/time position whose resolved elapsed time is
/// negative. Clip-local placement tempo is not known here, so clip products
/// validate when they resolve against the placement tempo.
fn validate_time_position(
    position: &Position,
    properties: Option<&ProjectProperties>,
    clock: Option<&crate::timing::ProjectClock>,
) -> Result<(), PositionError> {
    if let Some(clock) = clock
        && properties.is_some_and(|p| !p.tempo_map.is_empty())
    {
        return clock
            .quarter_notes_at(position)
            .map(|_| ())
            .map_err(|message| PositionError::new(0, message));
    }
    if let Some(properties) = properties
        && !properties.tempo_map.is_empty()
    {
        let clock = crate::timing::ProjectClock::new(properties)
            .map_err(|message| PositionError::new(0, message))?;
        clock
            .quarter_notes_at(position)
            .map_err(|message| PositionError::new(0, message))?;
        return Ok(());
    }
    let Some(exact) = position.exact() else {
        return Ok(());
    };
    let musical = if exact.anchored {
        let map;
        let anchor = match clock {
            Some(clock) => clock.exact_meters(),
            None => {
                map = ExactMeterMap::from_properties(properties);
                &map
            }
        }
        .anchor_quarters(position.bar, position.beat, 0)
        .map_err(|message| PositionError::new(0, message))?;
        anchor
            .checked_add(exact.musical)
            .map_err(|error| PositionError::new(0, error.message))?
    } else {
        exact.musical
    };
    let tempo = project_tempo_rational(properties);
    let seconds = musical_to_seconds(musical, tempo)
        .map_err(|error| PositionError::new(0, error.message))?
        .checked_add(
            exact
                .time
                .to_rational()
                .map_err(|error| PositionError::new(0, error.message))?,
        )
        .map_err(|error| PositionError::new(0, error.message))?;
    if seconds.is_negative() {
        return Err(PositionError::new(0, "a position must not be negative"));
    }
    Ok(())
}

/// Find `+1/D` or `-1/D` in an additive position expression and return the
/// offset of the fraction plus the replacement span and unit spelling.
fn bare_fraction_in_sum(input: &str) -> Option<(usize, (String, usize))> {
    let bytes = input.as_bytes();
    let mut index = 0;
    while index < bytes.len() {
        if matches!(bytes[index], b'+' | b'-') {
            let sign = index;
            let mut cursor = index + 1;
            let num_start = cursor;
            while cursor < bytes.len() && bytes[cursor].is_ascii_digit() {
                cursor += 1;
            }
            if cursor > num_start && bytes.get(cursor) == Some(&b'/') {
                let numerator = &input[num_start..cursor];
                cursor += 1;
                let den_start = cursor;
                while cursor < bytes.len() && bytes[cursor].is_ascii_digit() {
                    cursor += 1;
                }
                if cursor > den_start
                    && (cursor == bytes.len() || matches!(bytes[cursor], b'+' | b'-'))
                {
                    let denominator = &input[den_start..cursor];
                    if numerator == "1"
                        && let Ok(d) = denominator.parse::<u32>()
                        && (1..=128).contains(&d)
                    {
                        return Some((sign + 1, (canonical_ordinal(d), cursor)));
                    }
                }
            }
        }
        index += 1;
    }
    None
}

fn format_position_quarter_hint(quarters: Rational) -> String {
    if let Some(decimal) = quarters.decimal_text_with_limit(4) {
        decimal
    } else {
        format!("{}/{}q", quarters.numerator(), quarters.denominator())
    }
}

fn clip_position_hint(musical: Rational, time: ExactDecimal, has_time: bool) -> String {
    if !has_time {
        return format_position_quarter_hint(musical);
    }
    if musical.is_zero() {
        return format_time_terms(time);
    }
    let musical_text = {
        let text = format_position_quarter_hint(musical);
        if text.ends_with('q') {
            text
        } else {
            format!("{text}q")
        }
    };
    if time.is_zero() {
        return musical_text;
    }
    if time.is_negative() {
        format!(
            "{musical_text}-{}",
            format_time_magnitude(time.checked_neg().unwrap_or(time))
        )
    } else {
        format!("{musical_text}+{}", format_time_magnitude(time))
    }
}

fn decimal_beat_hint(
    bar: &str,
    beat: &str,
    fraction: &str,
    properties: Option<&ProjectProperties>,
) -> String {
    let fraction = fraction.trim_start_matches('.');
    let digits = fraction
        .bytes()
        .take_while(|byte| byte.is_ascii_digit())
        .count();
    let fraction_text = if digits == fraction.len() && digits > 0 {
        format!("0.{fraction}")
    } else {
        "0.5".to_string()
    };
    let value = Rational::parse_decimal(&fraction_text)
        .unwrap_or_else(|_| Rational::new(1, 2).unwrap_or_else(|_| Rational::zero()));
    // A decimal part of a notated beat: convert to quarters via the bar meter.
    let bar_num = bar.parse::<u32>().unwrap_or(1);
    let beat_num = beat.parse::<u32>().unwrap_or(1);
    let meters = ExactMeterMap::from_properties(properties);
    let signature = meters.meter_at_bar(bar_num).unwrap_or(TimeSignature {
        numerator: 4,
        denominator: 4,
    });
    let beat_quarters = Rational::new(4, i128::from(signature.denominator.max(1)))
        .unwrap_or_else(|_| Rational::from_i128(1));
    let quarters = value
        .checked_mul(beat_quarters)
        .unwrap_or_else(|_| Rational::zero());
    let suffix = format_residual_unit_clip(quarters);
    format!("{bar_num}:{beat_num}{suffix}")
}

fn format_residual_unit_clip(quarters: Rational) -> String {
    if quarters.is_zero() {
        return String::new();
    }
    let (unit, count) = largest_exact_unit(quarters);
    if count == 1 {
        format!("+{unit}")
    } else {
        format!("+{count}*{unit}")
    }
}

fn musical_to_seconds(quarters: Rational, bpm: Rational) -> Result<Rational, UnitError> {
    quarters
        .checked_mul(Rational::from_i128(60))
        .and_then(|value| value.checked_div(bpm))
}

fn project_tempo_rational(properties: Option<&ProjectProperties>) -> Rational {
    let tempo = properties
        .map(|properties| properties.tempo)
        .unwrap_or(120.0);
    let text = format!("{tempo}");
    Rational::parse_decimal(&text).unwrap_or_else(|_| Rational::from_i128(120))
}

/// Parse the body of `[<expr> - <expr>]` (brackets excluded).
pub fn parse_position_range(
    body: &str,
    properties: Option<&ProjectProperties>,
) -> Result<(Position, Position), PositionError> {
    let mut warnings = Vec::new();
    parse_position_range_inner(body, properties, &mut warnings)
}

/// Parse a position range and return its non-fatal authoring warnings.
pub fn parse_position_range_with_warnings(
    body: &str,
    properties: Option<&ProjectProperties>,
) -> Result<((Position, Position), Vec<ParseWarning>), PositionError> {
    let mut warnings = Vec::new();
    let range = parse_position_range_inner(body, properties, &mut warnings)?;
    Ok((range, finish_warnings(body, warnings)))
}

pub(crate) fn parse_position_range_inner(
    body: &str,
    properties: Option<&ProjectProperties>,
    warnings: &mut Vec<WarningHit>,
) -> Result<(Position, Position), PositionError> {
    parse_position_range_cached(body, properties, None, warnings)
}
pub(crate) fn parse_position_range_cached(
    body: &str,
    properties: Option<&ProjectProperties>,
    clock: Option<&crate::timing::ProjectClock>,
    warnings: &mut Vec<WarningHit>,
) -> Result<(Position, Position), PositionError> {
    if body.is_empty() {
        return Err(PositionError::new(0, "expected a range"));
    }
    let separator = " - ";
    let positions: Vec<(usize, &str)> = body
        .match_indices(separator)
        .filter(|(index, _)| {
            // `1:1 - 8th` inside an expression is an error either way; count it
            // as a separator only if it splits two nonempty sides.
            *index > 0
        })
        .collect();
    if positions.len() > 1 {
        let (second, _) = positions[1];
        return Err(PositionError::new(
            second,
            "a position expression contains no spaces; a range separates its ends with ` - `",
        ));
    }
    let single = positions.is_empty();
    let (start_text, end_text, end_offset) = if let Some((index, _)) = positions.first() {
        let start = &body[..*index];
        let end_start = index + separator.len();
        let end = &body[end_start..];
        if start.is_empty() || end.is_empty() {
            return Err(PositionError::new(
                *index,
                "a range needs both a start and an end",
            ));
        }
        (start, end, end_start)
    } else {
        if let Some((offset, _)) = body.char_indices().find(|(_, ch)| ch.is_whitespace()) {
            return Err(PositionError::new(
                offset,
                "a position expression contains no spaces; a range separates its ends with ` - `",
            ));
        }
        // With no separator both ends name the same single position.
        (body, body, 0)
    };
    if let Some((offset, _)) = start_text.char_indices().find(|(_, ch)| ch.is_whitespace()) {
        return Err(PositionError::new(
            offset,
            "a position expression contains no spaces; a range separates its ends with ` - `",
        ));
    }
    if let Some((offset, _)) = end_text.char_indices().find(|(_, ch)| ch.is_whitespace()) {
        return Err(PositionError::new(
            end_offset + offset,
            "a position expression contains no spaces; a range separates its ends with ` - `",
        ));
    }
    let mut start_warnings = Vec::new();
    let start = parse_position_cached(
        start_text,
        PositionContext::Project,
        properties,
        clock,
        &mut start_warnings,
    )
    .map_err(|error| PositionError {
        offset: error.offset,
        message: error.message,
    })?;
    warnings.extend(start_warnings);
    if single {
        return Ok((start.clone(), start));
    }
    let mut end_warnings = Vec::new();
    let end = parse_position_cached(
        end_text,
        PositionContext::Project,
        properties,
        clock,
        &mut end_warnings,
    )
    .map_err(|error| PositionError {
        offset: end_offset + error.offset,
        message: error.message,
    })?;
    for mut hit in end_warnings {
        hit.offset += end_offset;
        warnings.push(hit);
    }
    Ok((start, end))
}

/// Parse a source-time position expression (`s`/`ms` only).
pub fn parse_source_time(input: &str) -> Result<Position, PositionError> {
    parse_position(input, PositionContext::SourceTime, None)
}

/// Parse a duration in the event duration slot, including whole-note fractions,
/// tuplets and ties. Position expressions reject those two modifiers.
pub fn parse_event_duration(token: &str) -> Result<LengthValue, PositionError> {
    parse_duration_recording(token, |_| {})
}

/// Parse an event duration and return its non-fatal authoring warnings.
pub fn parse_event_duration_with_warnings(
    token: &str,
) -> Result<(LengthValue, Vec<ParseWarning>), PositionError> {
    let mut warnings = crate::warning::AuthoringWarnings::default();
    let length = parse_duration_recording(token, |hit| {
        if !hit.manual_only {
            warnings.record(0, hit)
        }
    })?;
    Ok((length, warnings.finish(token)))
}

pub(crate) fn parse_event_duration_inner(
    token: &str,
    warnings: &mut Vec<WarningHit>,
) -> Result<LengthValue, PositionError> {
    parse_duration_recording(token, |hit| warnings.push(hit))
}

pub(crate) fn parse_duration_recording(
    token: &str,
    mut record: impl FnMut(WarningHit),
) -> Result<LengthValue, PositionError> {
    // Drain after each atom so ties never accumulate an unbounded vector.
    let mut warnings = Vec::new();
    let mut cursor = 0_usize;
    let mut total = Rational::zero();
    let mut authored = token.to_string();
    let mut edits: Vec<(usize, usize, String)> = Vec::new();
    let mut first = true;
    while cursor < token.len() {
        if !first {
            if token.as_bytes()[cursor] != b'~' {
                return Err(PositionError::new(
                    cursor,
                    "expected `~` between tied durations",
                ));
            }
            cursor += 1;
            if cursor >= token.len() {
                return Err(PositionError::new(cursor, "expected a duration after `~`"));
            }
        }
        first = false;
        let start = cursor;
        if token.as_bytes()[cursor].is_ascii_digit() {
            // Bare fraction of a whole note in the event duration slot.
            let (numerator, after_num, decimal) = scan_number(token, cursor)?;
            if !decimal
                && after_num < token.len()
                && token.as_bytes()[after_num] == b'/'
                && token[after_num + 1..]
                    .bytes()
                    .all(|byte| byte.is_ascii_digit())
                && after_num + 1 < token.len()
            {
                let denominator = Rational::parse_integer(&token[after_num + 1..])
                    .map_err(|error| PositionError::new(after_num + 1, error.message))?;
                if denominator.is_zero() {
                    return Err(PositionError::new(after_num + 1, "division by zero"));
                }
                if denominator.numerator() > MAX_PARSE_DENOMINATOR {
                    return Err(PositionError::new(
                        after_num + 1,
                        format!("denominators are limited to {MAX_PARSE_DENOMINATOR}"),
                    ));
                }
                if numerator.numerator().abs() > MAX_COEFFICIENT {
                    return Err(PositionError::new(
                        start,
                        format!("coefficients are limited to {MAX_COEFFICIENT}"),
                    ));
                }
                if denominator.numerator() > MAX_DENOMINATOR {
                    warn_unit_denominator(
                        start,
                        token.len(),
                        numerator.numerator().abs() != 1,
                        &mut warnings,
                    );
                    warnings.drain(..).for_each(&mut record);
                }
                let whole_fraction = numerator
                    .checked_div(denominator)
                    .map_err(|error| PositionError::new(start, error.message))?;
                let quarters = whole_fraction
                    .checked_mul(Rational::from_i128(4))
                    .map_err(|error| PositionError::new(start, error.message))?;
                total = total
                    .checked_add(quarters)
                    .map_err(|error| PositionError::new(start, error.message))?;
                cursor = token.len();
                continue;
            }
            if after_num == token.len() {
                return Err(PositionError::new(
                    start,
                    "a bare integer is not a duration; write `w` or `4q`",
                ));
            }
        }
        let term = parse_duration_atom(token, cursor, &mut warnings)?;
        if !warnings.is_empty() {
            warnings.drain(..).for_each(&mut record);
        }
        if let Some(normalized) = &term.normalized {
            edits.push((term.start, term.end, normalized.clone()));
        }
        total = total
            .checked_add(term.quarters)
            .map_err(|error| PositionError::new(term.start, error.message))?;
        cursor = term.end;
        if cursor < token.len() && token.as_bytes()[cursor] != b'~' {
            return Err(PositionError::new(
                cursor,
                format!("unexpected `{}` in duration", &token[cursor..]),
            ));
        }
    }
    if total.is_zero() {
        return Err(PositionError::new(0, "a duration must be positive"));
    }
    for (start, end, replacement) in edits.into_iter().rev() {
        if start < end && end <= authored.len() {
            authored.replace_range(start..end, &replacement);
        }
    }
    Ok(LengthValue::new(total, Some(authored)))
}

struct DurationAtom {
    quarters: Rational,
    normalized: Option<String>,
    start: usize,
    end: usize,
}

fn parse_duration_atom(
    token: &str,
    start: usize,
    warnings: &mut Vec<WarningHit>,
) -> Result<DurationAtom, PositionError> {
    let bytes = token.as_bytes();
    let mut cursor = start;
    let mut unit_denominator_warning: Option<bool> = None;
    if let Some(legacy) = parse_legacy_divided_ordinal(token, start)? {
        let normalized = format_term_canonical(legacy.term.musical);
        return Ok(DurationAtom {
            quarters: legacy.term.musical,
            normalized: Some(normalized),
            start,
            end: legacy.end,
        });
    }
    let mut coefficient = Rational::from_i128(1);
    let mut decimal_warning: Option<(Rational, usize, usize)> = None;
    if bytes.get(cursor).is_some_and(u8::is_ascii_digit) {
        let (number, after, decimal) = scan_number(token, cursor)?;
        if bytes.get(after) == Some(&b'*') {
            if decimal || number.denominator() != 1 || number.numerator() > MAX_COEFFICIENT {
                return Err(PositionError::new(
                    cursor,
                    format!("coefficient is limited to {MAX_COEFFICIENT}"),
                ));
            }
            coefficient = number;
            cursor = after + 1;
        } else if bytes.get(after) == Some(&b'/') {
            // Rational coefficient `16/3q` or legacy handled above.
            let den_cursor = after + 1;
            if den_cursor >= bytes.len() || !bytes[den_cursor].is_ascii_digit() {
                return Err(PositionError::new(
                    after,
                    "dividing by a unit is refused; write a fractional coefficient like `16/3q`",
                ));
            }
            let (den, after_den, den_decimal) = scan_number(token, den_cursor)?;
            if den_decimal || den.denominator() != 1 || den.numerator() <= 0 {
                return Err(PositionError::new(
                    den_cursor,
                    "a denominator must be a positive whole number",
                ));
            }
            if den.numerator() > MAX_PARSE_DENOMINATOR {
                return Err(PositionError::new(
                    den_cursor,
                    format!("denominators are limited to {MAX_PARSE_DENOMINATOR}"),
                ));
            }
            if bytes.get(after_den).is_some_and(u8::is_ascii_digit) {
                let legacy = parse_legacy_divided_ordinal(token, start)?
                    .ok_or_else(|| PositionError::new(after_den, "invalid unit after `/`"))?;
                let normalized = format_term_canonical(legacy.term.musical);
                return Ok(DurationAtom {
                    quarters: legacy.term.musical,
                    normalized: Some(normalized),
                    start,
                    end: legacy.end,
                });
            }
            coefficient = Rational::new(number.numerator(), den.numerator())
                .map_err(|error| PositionError::new(cursor, error.message))?;
            check_hard_bounds(coefficient, false, cursor)?;
            if coefficient.denominator() > MAX_DENOMINATOR {
                unit_denominator_warning = Some(coefficient.numerator().abs() != 1);
            }
            cursor = after_den;
        } else if after < bytes.len() && bytes[after].is_ascii_alphabetic() {
            let suffix_start = after;
            let suffix_len = bytes[suffix_start..]
                .iter()
                .take_while(|byte| byte.is_ascii_alphabetic())
                .count();
            let suffix = &token[suffix_start..suffix_start + suffix_len];
            if !decimal && suffix_len >= 2 && matches!(&suffix[..2], "st" | "nd" | "rd" | "th") {
                // Ordinal unit token like `16th`; coefficient is part of unit.
                coefficient = Rational::from_i128(1);
                cursor = start;
            } else {
                coefficient = number;
                check_hard_bounds(number, decimal, start)?;
                if decimal {
                    decimal_warning = Some((number, start, after));
                }
                cursor = after;
            }
        } else if after == token.len() || bytes[after] == b'~' {
            return Err(PositionError::new(
                start,
                "a bare integer is not a duration; write `w` or `4q`",
            ));
        } else {
            return Err(PositionError::new(
                after,
                format!("unexpected `{}` in duration", &token[after..]),
            ));
        }
    }
    if cursor >= bytes.len() {
        return Err(PositionError::new(cursor, "missing duration unit"));
    }
    let (unit, mut end, dots, canonical_unit, raw_unit) = parse_unit_and_modifiers(token, cursor)?;
    let UnitKind::Musical(unit_value) = unit else {
        return Err(PositionError::new(
            cursor,
            "event durations use musical units only; write time in positions, fades or offsets",
        ));
    };
    // `UNIT/INT` divides the dotted unit.
    if bytes.get(end) == Some(&b'/') {
        let slash = end;
        let divisor_start = slash + 1;
        if divisor_start >= bytes.len() || !bytes[divisor_start].is_ascii_digit() {
            return Err(PositionError::new(
                slash,
                "`UNIT/INT` needs a positive whole divisor",
            ));
        }
        let digits = bytes[divisor_start..]
            .iter()
            .take_while(|byte| byte.is_ascii_digit())
            .count();
        let divisor_text = &token[divisor_start..divisor_start + digits];
        let divisor = divisor_text
            .parse::<i128>()
            .map_err(|_| PositionError::new(divisor_start, "invalid divisor"))?;
        if divisor == 0 {
            return Err(PositionError::new(divisor_start, "division by zero"));
        }
        if divisor > MAX_PARSE_DENOMINATOR {
            return Err(PositionError::new(
                divisor_start,
                format!("denominators are limited to {MAX_PARSE_DENOMINATOR}"),
            ));
        }
        let end = divisor_start + digits;
        if bytes.get(end) == Some(&b'/') {
            return Err(PositionError::new(end, "dividing by a unit is refused"));
        }
        let quotient = unit_value
            .checked_mul(coefficient)
            .and_then(|value| dotted(value, dots))
            .and_then(|value| value.checked_div(Rational::from_i128(divisor)))
            .map_err(|error| PositionError::new(start, error.message))?;
        if let Some((number, coeff_start, coeff_end)) = decimal_warning {
            warn_decimal_coefficient(
                number,
                quotient,
                &token[coeff_start..coeff_end],
                start,
                end,
                ParseWarningKind::DecimalCoefficient,
                warnings,
            );
        }
        if let Some(manual_only) = unit_denominator_warning {
            warn_unit_denominator(start, end, manual_only, warnings);
        }
        if divisor > MAX_DENOMINATOR {
            warn_unit_denominator(start, end, false, warnings);
        }
        let normalized = (canonical_unit != raw_unit).then(|| {
            format!(
                "{}{}{}/{divisor_text}",
                &token[start..cursor],
                canonical_unit,
                ".".repeat(usize::from(dots))
            )
        });
        return Ok(DurationAtom {
            quarters: quotient,
            normalized,
            start,
            end,
        });
    }
    let base = unit_value
        .checked_mul(coefficient)
        .and_then(|value| dotted(value, dots))
        .map_err(|error| PositionError::new(start, error.message))?;
    let mut quarters = base;
    // Only the unit is normalized. The prefix can be a decimal, a fraction
    // or an explicit multiplier, and dots belong to the base of the tuplet.
    let mut normalized = (canonical_unit != raw_unit).then(|| {
        format!(
            "{}{}{}",
            &token[start..cursor],
            canonical_unit,
            ".".repeat(usize::from(dots))
        )
    });
    // Tuplet `q3:2` or `qt`.
    if let Some(byte) = bytes.get(end) {
        if *byte == b':' {
            return Err(PositionError::new(
                end,
                "a tuplet is written `q5:4` or `q3:2` after a unit",
            ));
        }
        if *byte == b't' {
            let triplet =
                Rational::new(2, 3).map_err(|error| PositionError::new(end, error.message))?;
            quarters = quarters
                .checked_mul(triplet)
                .map_err(|error| PositionError::new(end, error.message))?;
            end += 1;
            if let Some(spelling) = &mut normalized {
                spelling.push('t');
            }
        } else if byte.is_ascii_digit() {
            // `q3:2`
            let colon_start = end;
            let mut n_end = end;
            while n_end < bytes.len() && bytes[n_end].is_ascii_digit() {
                n_end += 1;
            }
            if bytes.get(n_end) == Some(&b':') {
                let m_start = n_end + 1;
                let mut m_end = m_start;
                while m_end < bytes.len() && bytes[m_end].is_ascii_digit() {
                    m_end += 1;
                }
                if m_end > m_start {
                    let n = token[colon_start..n_end]
                        .parse::<i128>()
                        .map_err(|_| PositionError::new(colon_start, "invalid tuplet"))?;
                    let m = token[m_start..m_end]
                        .parse::<i128>()
                        .map_err(|_| PositionError::new(m_start, "invalid tuplet"))?;
                    if n <= 0 || m <= 0 {
                        return Err(PositionError::new(
                            colon_start,
                            "tuplet terms must be positive",
                        ));
                    }
                    quarters = quarters
                        .checked_mul(
                            Rational::new(m, n)
                                .map_err(|error| PositionError::new(colon_start, error.message))?,
                        )
                        .map_err(|error| PositionError::new(colon_start, error.message))?;
                    normalized = Some(format!(
                        "{}{}:{}",
                        normalized.as_deref().unwrap_or(&token[start..end]),
                        n,
                        m
                    ));
                    end = m_end;
                } else {
                    return Err(PositionError::new(n_end, "invalid tuplet"));
                }
            }
        }
    }
    if let Some(manual_only) = unit_denominator_warning {
        warn_unit_denominator(start, end, manual_only, warnings);
    }
    if let Some((number, coeff_start, coeff_end)) = decimal_warning {
        warn_decimal_coefficient(
            number,
            quarters,
            &token[coeff_start..coeff_end],
            start,
            end,
            ParseWarningKind::DecimalCoefficient,
            warnings,
        );
    }
    Ok(DurationAtom {
        quarters,
        normalized,
        start,
        end,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn props(tempo: f64, numerator: u8, denominator: u8) -> ProjectProperties {
        let mut properties = ProjectProperties {
            tempo,
            ..Default::default()
        };
        properties.time_signature = TimeSignature {
            numerator,
            denominator,
        };
        properties
    }

    fn quarters(text: &str) -> Rational {
        let position = parse_position(text, PositionContext::Project, None).unwrap();
        position.resolve_musical_exact(None).unwrap()
    }

    #[test]
    fn the_four_position_forms_evaluate_exactly() {
        assert_eq!(quarters("5"), Rational::from_i128(5));
        assert_eq!(quarters("5q"), Rational::from_i128(5));
        assert_eq!(
            quarters("5q+3*8th"),
            Rational::new(13, 2).unwrap(),
            "6.5 quarters"
        );
        assert_eq!(quarters("16/3q"), Rational::new(16, 3).unwrap());
        assert_eq!(quarters("w/3"), Rational::new(4, 3).unwrap());
        let anchored = parse_position("17:3+8th", PositionContext::Project, None).unwrap();
        assert_eq!(
            anchored.resolve_musical_exact(None).unwrap(),
            Rational::new(133, 2).unwrap()
        );
        let elapsed = parse_position("2.5s", PositionContext::Project, None).unwrap();
        assert_eq!(elapsed.time_terms().unwrap().to_plain_string(), "2.5");
    }

    #[test]
    fn meter_changes_bar_beat_meaning() {
        let four = props(120.0, 4, 4);
        let six = props(120.0, 6, 8);
        let position = parse_position("2:1", PositionContext::Project, Some(&four)).unwrap();
        assert_eq!(
            position.resolve_musical_exact(Some(&four)).unwrap(),
            Rational::from_i128(4)
        );
        assert_eq!(
            position.resolve_musical_exact(Some(&six)).unwrap(),
            Rational::from_i128(3)
        );
        let beat = parse_position("1:2", PositionContext::Project, Some(&four)).unwrap();
        assert_eq!(
            beat.resolve_musical_exact(Some(&four)).unwrap(),
            Rational::from_i128(1)
        );
        assert_eq!(
            beat.resolve_musical_exact(Some(&six)).unwrap(),
            Rational::new(1, 2).unwrap()
        );
    }

    #[test]
    fn rejected_forms_carry_the_quoted_hints() {
        let cases = [
            ("5+8th", "5q+8th"),
            ("5q+1/8", "8th"),
            ("1/4", "16th"),
            ("1/4", "1/4q"),
            ("(5+1/3)q", "16/3q"),
            ("1:2:3", "1:2+3*16th"),
            ("1:2.5", "1:2+8th"),
            ("q3:2", "duration slot"),
            ("q~8th", "duration slot"),
            ("96bpm", "96"),
            ("1:2:0", "1:2"),
        ];
        for (input, hint) in cases {
            let error = parse_position(input, PositionContext::Project, None)
                .expect_err(input)
                .to_string();
            assert!(error.contains(hint), "{input}: {error} missing {hint}");
        }
        for (input, canonical) in [("32th", "32nd"), ("2th", "2nd"), ("21th", "21st")] {
            let position = parse_position(input, PositionContext::Project, None)
                .unwrap_or_else(|error| panic!("{input}: {error}"));
            assert_eq!(position.authored_text(), Some(canonical));
            let duration = parse_event_duration(input)
                .unwrap_or_else(|error| panic!("duration {input}: {error}"));
            assert_eq!(duration.authored.as_deref(), Some(canonical));
        }
        for input in ["0.005q", "0.00001q", "1.2345q"] {
            let (_, warnings) = parse_position_with_warnings(input, PositionContext::Project, None)
                .unwrap_or_else(|error| panic!("{input}: {error}"));
            assert_eq!(warnings.len(), 1, "{input}: {warnings:?}");
            assert!(warnings[0].hint.contains("a/bq"), "{input}: {warnings:?}");
        }
        let (_, warnings) = parse_position_with_warnings("1.23456", PositionContext::Project, None)
            .expect("lone decimal parses with warning");
        assert_eq!(warnings.len(), 1);
        assert_eq!(warnings[0].kind, ParseWarningKind::BareDecimal);
        let hard = parse_position("1/1000001q", PositionContext::Project, None)
            .expect_err("hard denominator limit")
            .to_string();
        assert!(hard.contains("1000000"), "{hard}");
        assert_eq!(
            parse_position("0.25q", PositionContext::Project, None)
                .unwrap()
                .resolve_musical_exact(None)
                .unwrap(),
            Rational::new(1, 4).unwrap()
        );
        assert_eq!(
            parse_position("1.5q", PositionContext::Project, None)
                .unwrap()
                .resolve_musical_exact(None)
                .unwrap(),
            Rational::new(3, 2).unwrap()
        );
        assert_eq!(
            parse_position("5.25", PositionContext::Project, None)
                .unwrap()
                .resolve_musical_exact(None)
                .unwrap(),
            Rational::new(21, 4).unwrap()
        );
        assert!(parse_position("0.00001s", PositionContext::Project, None).is_ok());
        assert!(
            parse_position("1:7", PositionContext::Project, Some(&props(120.0, 6, 8)))
                .unwrap_err()
                .to_string()
                .contains("6/8")
        );
        assert!(
            parse_position("1:5", PositionContext::Project, None)
                .unwrap_err()
                .to_string()
                .contains("4/4")
        );
        assert!(
            parse_position("0:1", PositionContext::Project, None)
                .unwrap_err()
                .to_string()
                .contains("4/4")
        );
        assert!(
            parse_position("1:0", PositionContext::Project, None)
                .unwrap_err()
                .to_string()
                .contains("4/4")
        );
        assert_eq!(
            parse_event_duration("1.5q").unwrap().quarters,
            Rational::new(3, 2).unwrap()
        );
        let (length, warnings) = parse_event_duration_with_warnings("0.005q").unwrap();
        assert_eq!(length.quarters, Rational::new(1, 200).unwrap());
        assert_eq!(warnings.len(), 1);
        assert!(warnings[0].hint.contains("a/bq"));
        let (length, warnings) = parse_event_duration_with_warnings("1.23456q").unwrap();
        assert_eq!(length.quarters, Rational::new(3858, 3125).unwrap());
        assert_eq!(warnings.len(), 1);
        let db = parse_position("3db", PositionContext::Project, None)
            .unwrap_err()
            .to_string();
        assert!(db.contains("dB"), "{db}");
        let clip =
            parse_position("2:1", PositionContext::Clip, Some(&props(120.0, 6, 8))).unwrap_err();
        assert!(clip.to_string().contains("@3"), "{}", clip.message);
        assert!(parse_position("1q", PositionContext::SourceTime, None).is_err());
        assert!(parse_source_time("2.5s").is_ok());
    }

    #[test]
    fn bounds_and_division_are_refused() {
        for input in [
            "1q/0q",
            "0/0q",
            "1/1000001q",
            "10000001q",
            "q+q+q+q+q+q+q+q+q",
            "1:1+1q+1q+1q+1q+1q+1q+1q+1q+1q",
        ] {
            assert!(
                parse_position(input, PositionContext::Project, None).is_err(),
                "{input} should be refused"
            );
        }
        assert!(parse_position("1/129q", PositionContext::Project, None).is_ok());
        let (_, warnings) =
            parse_position_with_warnings("1/129q", PositionContext::Project, None).unwrap();
        assert_eq!(warnings.len(), 1);
        assert_eq!(warnings[0].kind, ParseWarningKind::UnitDenominator);
        assert!(parse_event_duration("1/129").is_ok());
        let (length, warnings) = parse_event_duration_with_warnings("1/129").unwrap();
        assert_eq!(length.quarters, Rational::new(4, 129).unwrap());
        assert_eq!(warnings.len(), 1);
        assert!(parse_event_duration("10000001q").is_err());
        assert_eq!(
            parse_event_duration("3/8th").unwrap().quarters,
            Rational::new(3, 16).unwrap()
        );
        assert_eq!(
            parse_event_duration("q3:2").unwrap().quarters,
            Rational::new(2, 3).unwrap()
        );
        assert_eq!(
            parse_event_duration("q~8th").unwrap().quarters,
            Rational::new(3, 2).unwrap()
        );
        assert_eq!(
            parse_event_duration("12th").unwrap().quarters,
            Rational::new(1, 3).unwrap()
        );
        assert!(
            parse_event_duration("1")
                .unwrap_err()
                .to_string()
                .contains("write `w` or `4q`")
        );
    }

    #[test]
    fn ranges_use_a_spaced_separator_and_refuse_inner_spaces() {
        let (start, end) = parse_position_range("17:1-8th - 18:1", None).unwrap();
        assert_eq!(
            start.resolve_musical_exact(None).unwrap(),
            Rational::new(127, 2).unwrap()
        );
        assert_eq!(
            end.resolve_musical_exact(None).unwrap(),
            Rational::from_i128(68)
        );
        let error = parse_position_range("17:1 - 8th - 18:1", None).unwrap_err();
        assert!(error.message.contains("contains no spaces"), "{error}");
    }

    #[test]
    fn clip_time_terms_use_the_placement_tempo() {
        let position = parse_position("4q+20ms", PositionContext::Clip, None).unwrap();
        let fast = position
            .resolve_clip_seconds(None, Rational::from_i128(120))
            .unwrap();
        let slow = position
            .resolve_clip_seconds(None, Rational::from_i128(60))
            .unwrap();
        assert_eq!(fast, Rational::new(202, 100).unwrap());
        assert_eq!(slow, Rational::new(402, 100).unwrap());
        let at120 = position
            .resolve_clip_quarters(None, Rational::from_i128(120))
            .unwrap();
        let at60 = position
            .resolve_clip_quarters(None, Rational::from_i128(60))
            .unwrap();
        assert_eq!(at120, Rational::new(101, 25).unwrap());
        assert_eq!(at60, Rational::new(201, 50).unwrap());
    }

    #[test]
    fn wide_denominator_decimal_warning_does_not_suggest_another_warning() {
        // 0.014 reduces to 7/500 (> 128), so suggesting bare `a/bq` would lead
        // straight into `authored.unit_denominator`.
        let (_, warnings) =
            parse_position_with_warnings("0.014", PositionContext::Clip, None).unwrap();
        assert_eq!(warnings.len(), 1);
        assert_eq!(warnings[0].kind, ParseWarningKind::BareDecimal);
        assert!(warnings[0].hint.contains("7/500q"), "{}", warnings[0].hint);
        assert!(
            warnings[0].hint.contains("still warns"),
            "{}",
            warnings[0].hint
        );
        assert!(
            warnings[0].hint.contains("1/71q"),
            "nearest supported grid fraction should be offered: {}",
            warnings[0].hint
        );
        // The offered grid approximation parses with zero warnings.
        let (_, grid_warnings) =
            parse_position_with_warnings("1/71q", PositionContext::Clip, None).unwrap();
        assert!(grid_warnings.is_empty(), "{grid_warnings:?}");

        // The exact fraction itself warns under authored validation with a
        // non-circular denominator hint.
        let exact_doc = "@project \"T\"\n  tempo: 120\n@preset p | source: builtin, plugin: \"builtin.open_synth\"\n@track T\n  @clip C [0 - 4]\n    - I | preset: p\n      @7/500q C4 q\n";
        let parsed = crate::authored::parse_document(exact_doc).expect("parses");
        let findings = parsed.project.validate();
        assert!(findings.is_empty(), "no semantic errors: {findings:?}");
        assert_eq!(parsed.warnings.len(), 1);
        assert_eq!(
            parsed.warnings[0].kind.authored_code(),
            "authored.unit_denominator"
        );
        assert!(
            parsed.warnings[0].hint.contains("up to 128"),
            "{}",
            parsed.warnings[0].hint
        );

        // A high-decimal-place value whose reduced denominator fits <= 128
        // keeps the clean exact-fraction hint.
        let (_, clean_warnings) =
            parse_position_with_warnings("0.12500q", PositionContext::Clip, None).unwrap();
        assert_eq!(clean_warnings.len(), 1);
        assert_eq!(clean_warnings[0].hint, DECIMAL_MUSICAL_HINT);
    }

    #[test]
    fn decimal_unit_warnings_preserve_unit_dots_and_safe_rounding() {
        // Table of explicit-unit and dotted terms: exact rational and span must
        // reflect the resolved musical duration of the warned term, never the
        // bare coefficient.
        for (input, expected_q, flagged, exact_token, expect_still_warns) in [
            (
                "0.014",
                Rational::new(7, 500).unwrap(),
                "0.014",
                "7/500q",
                true,
            ),
            (
                "0.014q",
                Rational::new(7, 500).unwrap(),
                "0.014q",
                "7/500q",
                true,
            ),
            (
                "0.014h",
                Rational::new(7, 250).unwrap(),
                "0.014h",
                "7/250q",
                true,
            ),
            (
                "0.014w",
                Rational::new(7, 125).unwrap(),
                "0.014w",
                "7/125q",
                false,
            ),
            (
                "0.014h.",
                Rational::new(21, 500).unwrap(),
                "0.014h.",
                "21/500q",
                true,
            ),
            (
                "1q+0.014h",
                Rational::new(257, 250).unwrap(),
                "0.014h",
                "7/250q",
                true,
            ),
        ] {
            let (pos, warnings) =
                parse_position_with_warnings(input, PositionContext::Clip, None).unwrap();
            assert_eq!(pos.exact().unwrap().musical, expected_q, "{input}");
            assert_eq!(warnings.len(), 1, "{input}: {warnings:?}");
            let w = &warnings[0];
            assert_eq!(w.span.text(input), Some(flagged), "{input}");
            assert!(
                w.hint.contains(exact_token),
                "{input}: expected `{exact_token}` in {:?}",
                w.hint
            );
            assert_eq!(
                w.hint.contains("still warns"),
                expect_still_warns,
                "{input}: {:?}",
                w.hint
            );
            // Reparsing the exact token in the same context reproduces the
            // exact term duration.
            let (reparsed, reparse_warnings) =
                parse_position_with_warnings(exact_token, PositionContext::Clip, None).unwrap();
            let expected_term = if input == "1q+0.014h" {
                Rational::new(7, 250).unwrap()
            } else {
                expected_q
            };
            assert_eq!(reparsed.exact().unwrap().musical, expected_term, "{input}");
            if !expect_still_warns {
                assert!(reparse_warnings.is_empty(), "{input}: {reparse_warnings:?}");
            }
            // Any offered grid approximation parses with zero warnings.
            if let Some(after) = w.hint.split("such as `").nth(1)
                && let Some(grid) = after.split('`').next()
            {
                let (grid_pos, grid_warnings) =
                    parse_position_with_warnings(grid, PositionContext::Clip, None).unwrap();
                assert!(
                    grid_warnings.is_empty(),
                    "{input} grid {grid}: {grid_warnings:?}"
                );
                assert!(
                    !grid_pos.exact().unwrap().musical.is_zero(),
                    "{input} grid must stay nonzero"
                );
            }
        }

        // Seconds stay in time domain with no musical-fraction warning.
        let (_, sec_warnings) =
            parse_position_with_warnings("0.014s", PositionContext::Clip, None).unwrap();
        assert!(sec_warnings.is_empty(), "{sec_warnings:?}");

        // Boundary denominators 127, 128 clean; 129 warns under authored parsing.
        for (den, should_warn) in [(127, false), (128, false), (129, true)] {
            let doc = format!(
                "@project \"B\"\n  tempo: 120\n@preset p | source: builtin, plugin: \"builtin.open_synth\"\n@track T\n  @clip C [0 - 4]\n    - I | preset: p\n      @1/{den}q C4 q\n"
            );
            let parsed = crate::authored::parse_document(&doc).unwrap();
            assert_eq!(
                parsed
                    .warnings
                    .iter()
                    .any(|w| w.kind == ParseWarningKind::UnitDenominator),
                should_warn,
                "den={den}: {:?}",
                parsed.warnings
            );
        }

        // Note gates and durations preserve unit/dots and withhold 0q for tiny
        // positive durations.
        let (gate_w, gate_w_warnings) = parse_event_duration_with_warnings("0.014w").unwrap();
        assert_eq!(gate_w.quarters, Rational::new(7, 125).unwrap());
        assert!(gate_w_warnings[0].hint.contains("7/125q"));
        assert!(!gate_w_warnings[0].hint.contains("still warns"));

        let (gate_h, gate_h_warnings) = parse_event_duration_with_warnings("0.014h").unwrap();
        assert_eq!(gate_h.quarters, Rational::new(7, 250).unwrap());
        assert!(gate_h_warnings[0].hint.contains("7/250q"));
        assert!(gate_h_warnings[0].hint.contains("still warns"));

        let (tiny_gate, tiny_warnings) = parse_event_duration_with_warnings("0.001q").unwrap();
        assert_eq!(tiny_gate.quarters, Rational::new(1, 1000).unwrap());
        assert_eq!(tiny_warnings.len(), 1);
        assert!(tiny_warnings[0].hint.contains("1/1000q"));
        assert!(
            !tiny_warnings[0].hint.contains("`0q`"),
            "tiny positive gate must never suggest 0q: {}",
            tiny_warnings[0].hint
        );

        // Both positive and negative signed deltas are formatted with the right sign.
        let (_, pos_delta) =
            parse_position_with_warnings("0.014q", PositionContext::Clip, None).unwrap();
        assert!(
            pos_delta[0].hint.contains("(+0.00008q)"),
            "{}",
            pos_delta[0].hint
        );
        let (_, neg_delta) =
            parse_position_with_warnings("0.015q", PositionContext::Clip, None).unwrap();
        assert!(neg_delta[0].hint.contains("(-"), "{}", neg_delta[0].hint);

        let unicode_doc = "@project \"测试\"\n  tempo: 120\n// keep leading comment\n@preset p | source: builtin, plugin: \"builtin.open_synth\"\n@track \"主唱\"\n  @clip \"乐段\" [0.014h - 4] | step: 0.014w\n    - \"音色\" | preset: p\n      @0.014h C4 0.014w // keep inline comment\n";
        let parsed = crate::authored::parse_document(unicode_doc).unwrap();
        assert_eq!(parsed.warnings.len(), 4, "{:?}", parsed.warnings);
        assert_eq!(parsed.warnings[0].span.text(unicode_doc), Some("0.014h"));
        assert!(parsed.warnings[0].hint.contains("7/250q"));
        assert_eq!(parsed.warnings[1].span.text(unicode_doc), Some("0.014w"));
        assert!(parsed.warnings[1].hint.contains("7/125q"));
        assert_eq!(parsed.warnings[2].span.text(unicode_doc), Some("0.014h"));
        assert!(parsed.warnings[2].hint.contains("7/250q"));
        assert_eq!(parsed.warnings[3].span.text(unicode_doc), Some("0.014w"));
        assert!(parsed.warnings[3].hint.contains("7/125q"));

        // Unsupported grammar stays rejected in clip position context.
        assert!(parse_position_with_warnings("0.014q/2", PositionContext::Clip, None).is_err());

        // Divided, double-dotted, tuplet, and tied durations resolve their full
        // musical value before computing exact/grid suggestions.
        for (input, expected_q, exact_token, expect_still_warns) in [
            ("0.014q/2", Rational::new(7, 1000).unwrap(), "7/1000q", true),
            ("0.014w/2", Rational::new(7, 250).unwrap(), "7/250q", true),
            ("0.014w/1", Rational::new(7, 125).unwrap(), "7/125q", false),
            ("0.014w..", Rational::new(49, 500).unwrap(), "49/500q", true),
            ("0.014wt", Rational::new(14, 375).unwrap(), "14/375q", true),
            (
                "0.014w3:2",
                Rational::new(14, 375).unwrap(),
                "14/375q",
                true,
            ),
            (
                "0.014q.",
                Rational::new(21, 1000).unwrap(),
                "21/1000q",
                true,
            ),
            (
                "0.014h..",
                Rational::new(49, 1000).unwrap(),
                "49/1000q",
                true,
            ),
        ] {
            let (dur, dur_warnings) = parse_event_duration_with_warnings(input).unwrap();
            assert_eq!(dur.quarters, expected_q, "{input}");
            assert_eq!(dur_warnings.len(), 1, "{input}: {dur_warnings:?}");
            assert_eq!(dur_warnings[0].span.text(input), Some(input), "{input}");
            assert!(
                dur_warnings[0].hint.contains(exact_token),
                "{input}: {:?}",
                dur_warnings[0].hint
            );
            assert_eq!(
                dur_warnings[0].hint.contains("still warns"),
                expect_still_warns,
                "{input}: {:?}",
                dur_warnings[0].hint
            );
            let (reparsed, _) = parse_event_duration_with_warnings(exact_token).unwrap();
            assert_eq!(reparsed.quarters, expected_q, "{input}");
        }

        // Valid clean unit division stays warning-free.
        let (clean_div, clean_div_warnings) = parse_event_duration_with_warnings("q./3").unwrap();
        assert_eq!(clean_div.quarters, Rational::new(1, 2).unwrap());
        assert!(clean_div_warnings.is_empty(), "{clean_div_warnings:?}");

        // Tied duration warns each flagged atom with its own exact resolved value
        // and span; replacing each span in-place preserves the exact sum.
        let tied = "0.014w~0.014h";
        let (tied_dur, tied_warnings) = parse_event_duration_with_warnings(tied).unwrap();
        assert_eq!(tied_dur.quarters, Rational::new(21, 250).unwrap());
        assert_eq!(tied_warnings.len(), 2, "{tied_warnings:?}");
        assert_eq!(tied_warnings[0].span.text(tied), Some("0.014w"));
        assert!(tied_warnings[0].hint.contains("7/125q"));
        assert_eq!(tied_warnings[1].span.text(tied), Some("0.014h"));
        assert!(tied_warnings[1].hint.contains("7/250q"));
        let replaced_tied = format!(
            "{}7/125q{}7/250q{}",
            &tied[..tied_warnings[0].span.start()],
            &tied[tied_warnings[0].span.end()..tied_warnings[1].span.start()],
            &tied[tied_warnings[1].span.end()..],
        );
        let (reparsed_tied, _) = parse_event_duration_with_warnings(&replaced_tied).unwrap();
        assert_eq!(reparsed_tied.quarters, tied_dur.quarters);

        // Mixed expressions (including subtraction, bar:beat anchor, and two
        // warned terms) preserve prefixes and resolve each flagged term.
        let expr = "1w-0.014h";
        let (sub_pos, sub_warnings) =
            parse_position_with_warnings(expr, PositionContext::Clip, None).unwrap();
        assert_eq!(sub_warnings.len(), 1);
        assert_eq!(sub_warnings[0].span.text(expr), Some("0.014h"));
        assert!(sub_warnings[0].hint.contains("7/250q"));
        let replaced_sub = format!(
            "{}7/250q{}",
            &expr[..sub_warnings[0].span.start()],
            &expr[sub_warnings[0].span.end()..],
        );
        let (reparsed_sub, _) =
            parse_position_with_warnings(&replaced_sub, PositionContext::Clip, None).unwrap();
        assert_eq!(
            reparsed_sub.exact().unwrap().musical,
            sub_pos.exact().unwrap().musical
        );

        let anchored_expr = "2:1+0.014w";
        let (anc_pos, anc_warnings) =
            parse_position_with_warnings(anchored_expr, PositionContext::Project, None).unwrap();
        assert_eq!(anc_warnings.len(), 1);
        assert_eq!(anc_warnings[0].span.text(anchored_expr), Some("0.014w"));
        assert!(anc_warnings[0].hint.contains("7/125q"));
        assert!(!anc_warnings[0].hint.contains("still warns"));
        let replaced_anc = format!(
            "{}7/125q{}",
            &anchored_expr[..anc_warnings[0].span.start()],
            &anchored_expr[anc_warnings[0].span.end()..],
        );
        let (reparsed_anc, reparsed_anc_warnings) =
            parse_position_with_warnings(&replaced_anc, PositionContext::Project, None).unwrap();
        assert!(reparsed_anc_warnings.is_empty());
        assert_eq!(
            reparsed_anc.exact().unwrap().musical,
            anc_pos.exact().unwrap().musical
        );

        // Range parser reports resolved hints for both endpoints.
        let (_, range_warnings) =
            parse_position_range_with_warnings("0.014h - 0.014w", None).unwrap();
        assert_eq!(range_warnings.len(), 2, "{range_warnings:?}");
        assert!(range_warnings[0].hint.contains("7/250q"));
        assert!(range_warnings[1].hint.contains("7/125q"));

        // Near-integer, close-fraction, and very small positive positions/gates:
        // verify reported signed delta matches actual (grid - exact) shift and
        // tiny positive values never suggest 0q.
        for (input, expect_grid) in [
            ("0.999q", Some("1q")),
            ("1.001q", Some("1q")),
            ("0.004q", Some("1/128q")),
            ("0.001w", Some("1/128q")),
            ("0.003q", None),
            ("0.001h", None),
        ] {
            let (pos, warnings) =
                parse_position_with_warnings(input, PositionContext::Clip, None).unwrap();
            assert_eq!(warnings.len(), 1, "{input}: {warnings:?}");
            let hint = &warnings[0].hint;
            match expect_grid {
                Some(expected_grid) => {
                    assert!(
                        hint.contains(&format!("`{expected_grid}`")),
                        "{input}: expected `{expected_grid}` in {hint:?}"
                    );
                    let (grid_pos, grid_warnings) =
                        parse_position_with_warnings(expected_grid, PositionContext::Clip, None)
                            .unwrap();
                    assert!(grid_warnings.is_empty(), "{input}: {grid_warnings:?}");
                    let delta_str = hint
                        .rsplit('(')
                        .next()
                        .unwrap()
                        .trim_end_matches("q)")
                        .trim_end_matches(')');
                    let reported_delta: f64 = delta_str.parse().unwrap();
                    let actual_delta = grid_pos.exact().unwrap().musical.to_f64()
                        - pos.exact().unwrap().musical.to_f64();
                    assert!(
                        (reported_delta - actual_delta).abs() <= 1e-5,
                        "{input}: reported {reported_delta} vs actual {actual_delta} in {hint:?}"
                    );
                    assert_eq!(
                        reported_delta.is_sign_positive(),
                        actual_delta >= 0.0,
                        "{input}: sign mismatch in {hint:?}"
                    );
                }
                None => {
                    assert!(
                        !hint.contains("such as `") && !hint.contains("`0q`"),
                        "{input}: tiny positive value must withhold 0q: {hint:?}"
                    );
                }
            }
        }
    }
}

#[cfg(test)]
#[test]
fn authored_meter_history_has_bounded_rebuild_cost() {
    use std::fmt::Write;
    for count in [100, 800] {
        let mut input = String::from("@project\n  time_signature: 4/4\n");
        for n in 2..=count + 1 {
            let signature = if n % 2 == 0 { "3/4" } else { "4/4" };
            writeln!(input, "    @{n}:1 {signature}").unwrap();
        }
        for n in 1..=count {
            writeln!(input, "@marker m{n} @{n}:3+8th").unwrap();
        }
        input.push_str("@track t\n  clip: c [2:1 - 4:1], loop: x2\n");
        REBUILT_METER_ROWS.set(0);
        let p = crate::authored::parse(&input).unwrap();
        assert_eq!(
            p.tracks[0].placements[0].loop_length,
            Some(crate::authored::PlaybackLength::Quarters(
                crate::units::Rational::new(14, 1).unwrap()
            ))
        );
        let work = REBUILT_METER_ROWS.get();
        assert!(work <= 2 * count, "rebuilt {work} rows for {count} changes");
        input.push_str("@marker bad @2:4\n");
        assert!(crate::authored::parse(&input).is_err());
    }
}
