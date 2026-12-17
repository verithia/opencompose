//! Equal musical time does not imply identical editor coordinates. Inspect the
//! fields where the score's musical equality deliberately erases spelling.
use crate::state::clip_document::same_position;
use oc_dsl::{ast::*, position::Position};

fn optional<T>(a: Option<&T>, b: Option<&T>, same: fn(&T, &T) -> bool) -> bool {
    match (a, b) {
        (Some(a), Some(b)) => same(a, b),
        (None, None) => true,
        _ => false,
    }
}

fn coordinate(a: Option<&Position>, b: Option<&Position>) -> bool {
    optional(a, b, same_position)
}

fn range(a: &TimeRange, b: &TimeRange) -> bool {
    same_position(&a.start, &b.start) && same_position(&a.end, &b.end)
}

pub(super) fn audio(a: &AudioClip, b: &AudioClip) -> bool {
    range(&a.time_range, &b.time_range)
        && a.gain_envelope.iter().zip(&b.gain_envelope).all(|(a, b)| {
            coordinate(
                a.authored_position.as_deref(),
                b.authored_position.as_deref(),
            )
        })
}

fn controllers(a: &[ControllerEvent], b: &[ControllerEvent]) -> bool {
    a.iter()
        .zip(b)
        .all(|(a, b)| coordinate(a.position.as_deref(), b.position.as_deref()))
}

fn notes(a: &[NoteEvent], b: &[NoteEvent]) -> bool {
    a.iter()
        .zip(b)
        .all(|(a, b)| coordinate(a.position.as_deref(), b.position.as_deref()))
}

pub(super) fn pattern(a: &PatternDef, b: &PatternDef) -> bool {
    notes(&a.events, &b.events) && controllers(&a.controllers, &b.controllers)
}

fn points(a: &[AutomationPoint], b: &[AutomationPoint]) -> bool {
    a.iter()
        .zip(b)
        .all(|(a, b)| same_position(&a.position, &b.position))
}

fn lane(a: &AutomationLane, b: &AutomationLane) -> bool {
    optional(a.time_range.as_ref(), b.time_range.as_ref(), range) && points(&a.points, &b.points)
}

fn gain(a: &[GainAutomation], b: &[GainAutomation]) -> bool {
    a.iter()
        .zip(b)
        .all(|(a, b)| range(&a.time_range, &b.time_range) && points(&a.points, &b.points))
}

pub(super) fn bus(a: &Bus, b: &Bus) -> bool {
    a.routes_explicit == b.routes_explicit
        && gain(&a.gain_automation, &b.gain_automation)
        && a.automation
            .iter()
            .zip(&b.automation)
            .all(|(a, b)| lane(a, b))
}

pub(super) fn track(a: &Track, b: &Track) -> bool {
    a.phrases.iter().zip(&b.phrases).all(|(a, b)| {
        optional(a.time_range.as_ref(), b.time_range.as_ref(), range)
            && notes(&a.events, &b.events)
            && controllers(&a.controllers, &b.controllers)
    }) && a.patterns.iter().zip(&b.patterns).all(|(a, b)| {
        optional(a.time_range.as_ref(), b.time_range.as_ref(), range)
            && controllers(&a.controllers, &b.controllers)
    }) && a
        .inline_patterns
        .iter()
        .zip(&b.inline_patterns)
        .all(|(a, b)| pattern(a, b))
        && a.pattern_clips()
            .zip(b.pattern_clips())
            .all(|(a, b)| range(&a.time_range, &b.time_range))
        && a.automation().zip(b.automation()).all(|(a, b)| lane(a, b))
        && gain(&a.gain_automation, &b.gain_automation)
}
