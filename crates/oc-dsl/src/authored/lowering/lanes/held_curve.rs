use super::{Clock, Curve, ParamValue, Rational, Window, point, score};
use crate::automation::{TimeCurve, TimePoint};

type Anchor = (Rational, score::AutomationPoint);

// The lowered lane extends beyond its placement to hold the terminal value.
// Drop future anchors so the extension cannot play more of the source curve.
pub(super) fn clip_points(clock: &Clock, window: Window, points: &mut Vec<Anchor>) -> Option<()> {
    let negative = points.partition_point(|(at, _)| at.is_negative());
    if negative != 0 {
        let head = points.partition_point(|(at, _)| *at < window.start);
        let left = points.get(head.checked_sub(1)?)?;
        let right = points.get(head);
        let replacement = if left.0.is_negative() && right.is_none_or(|p| p.0 != window.start) {
            Some(at_boundary(clock, left, right, window.start)?)
        } else {
            None
        };
        points.drain(..negative);
        if let Some(anchor) = replacement {
            points.insert(0, anchor);
        }
    }
    let end = points.partition_point(|(at, _)| *at <= window.end);
    if let Some(right) = points.get(end) {
        let terminal = match end.checked_sub(1).and_then(|i| points.get(i)) {
            Some(left) if left.0 == window.end => None,
            Some(left) => Some(at_boundary(clock, left, Some(right), window.end)?),
            None => Some((window.end, point(window.end, right.1.value.clone()))),
        };
        points.truncate(end);
        points.extend(terminal);
    }
    Some(())
}

fn at_boundary(
    clock: &Clock,
    left: &Anchor,
    right: Option<&Anchor>,
    at: Rational,
) -> Option<Anchor> {
    let value = left.1.value.as_f64()?;
    let (curve, value) = match right {
        _ if left.1.curve == Curve::Stairs => (Curve::Stairs, value),
        None => (Curve::Linear, value),
        Some(right) if right.1.value.as_f64()? == value => (Curve::Linear, value),
        Some(right) if left.1.curve == Curve::Linear => {
            let time_point = |(quarter, anchor): &Anchor| -> Option<TimePoint> {
                Some(TimePoint {
                    seconds: clock.seconds(*quarter).ok()?,
                    value: anchor.value.as_f64()?,
                    curve: anchor.curve,
                    tension: 0.0,
                    curvature: 0.0,
                })
            };
            let value = TimeCurve::eval_segment(
                &time_point(left)?,
                &time_point(right)?,
                clock.seconds(at).ok()?,
            );
            (Curve::Linear, value)
        }
        // Moving a nonlinear endpoint changes the whole adjacent segment.
        Some(_) => return None,
    };
    let mut anchor = point(at, ParamValue::Number(value));
    anchor.curve = curve;
    Some((at, anchor))
}
