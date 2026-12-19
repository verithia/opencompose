//! Inspect the score fields where musical equality erases wire differences.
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
    a.gain_db.to_bits() == b.gain_db.to_bits()
        && range(&a.time_range, &b.time_range)
        && a.gain_envelope.iter().zip(&b.gain_envelope).all(|(a, b)| {
            a.gain_db.to_bits() == b.gain_db.to_bits()
                && coordinate(
                    a.authored_position.as_deref(),
                    b.authored_position.as_deref(),
                )
        })
}

fn event_positions<T>(a: &[T], b: &[T], position: impl Fn(&T) -> Option<&Position>) -> bool {
    std::ptr::eq(a, b)
        || a.iter()
            .zip(b)
            .all(|(a, b)| coordinate(position(a), position(b)))
}

fn controllers(a: &[ControllerEvent], b: &[ControllerEvent]) -> bool {
    event_positions(a, b, |event| event.position.as_deref())
}

fn notes(a: &[NoteEvent], b: &[NoteEvent]) -> bool {
    event_positions(a, b, |event| event.position.as_deref())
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
        && a.volume_db.to_bits() == b.volume_db.to_bits()
        && a.route_entries.iter().zip(&b.route_entries).all(|(a, b)| {
            a.pan.to_bits() == b.pan.to_bits()
                && a.level.amount.to_bits() == b.level.amount.to_bits()
                && a.level.percent.map(f64::to_bits) == b.level.percent.map(f64::to_bits)
        })
        && gain(&a.gain_automation, &b.gain_automation)
        && a.automation
            .iter()
            .zip(&b.automation)
            .all(|(a, b)| lane(a, b))
}

// The slot's typed equality already checks route counts and all other fields.
fn mix(a: &MixState, b: &MixState) -> bool {
    a.volume_db.to_bits() == b.volume_db.to_bits()
        && a.pan.to_bits() == b.pan.to_bits()
        && a.sends.iter().zip(&b.sends).all(|(a, b)| {
            a.amount.to_bits() == b.amount.to_bits() && a.pan.to_bits() == b.pan.to_bits()
        })
}

pub(super) fn track(a: &Track, b: &Track) -> bool {
    mix(&a.mix, &b.mix)
        && a.phrases.iter().zip(&b.phrases).all(|(a, b)| {
            optional(a.time_range.as_ref(), b.time_range.as_ref(), range)
                && notes(&a.events, &b.events)
                && controllers(&a.controllers, &b.controllers)
        })
        && a.patterns.iter().zip(&b.patterns).all(|(a, b)| {
            optional(a.time_range.as_ref(), b.time_range.as_ref(), range)
                && controllers(&a.controllers, &b.controllers)
        })
        && a.inline_patterns
            .iter()
            .zip(&b.inline_patterns)
            .all(|(a, b)| pattern(a, b))
        && a.pattern_clips()
            .zip(b.pattern_clips())
            .all(|(a, b)| range(&a.time_range, &b.time_range))
        && a.automation().zip(b.automation()).all(|(a, b)| lane(a, b))
        && gain(&a.gain_automation, &b.gain_automation)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shared_event_positions_need_no_coordinate_comparison() {
        let a = EventList::from(vec![Position::new(1, 1, 0)]);
        let b = a.clone();
        assert!(event_positions(&a, &b, |_| {
            panic!("comparing coordinates in shared event storage");
        }));
    }

    #[test]
    fn detached_phrase_events_compare_authored_spelling() {
        let project = oc_dsl::parse(concat!(
            "@project\n",
            "@track lead | instrument: synth/lead\n",
            "  @phrase p [1:1 - 2:1]\n",
            "    @0 C4 q\n",
            "    @1 cc64 127\n",
        ))
        .unwrap();
        let original = &project.tracks[0];
        assert!(track(original, &original.clone()));

        let mut note_spelling = original.clone();
        note_spelling.phrases[0].events[0]
            .position
            .as_mut()
            .unwrap()
            .authored = Some("0q".into());
        assert_eq!(original, &note_spelling);
        assert!(!track(original, &note_spelling));

        let mut controller_spelling = original.clone();
        controller_spelling.phrases[0].controllers[0]
            .position
            .as_mut()
            .unwrap()
            .authored = Some("1q".into());
        assert_eq!(original, &controller_spelling);
        assert!(!track(original, &controller_spelling));
    }
}
