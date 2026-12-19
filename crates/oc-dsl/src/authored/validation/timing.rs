//! Elapsed local terms can change order or cross the origin when a
//! placement moves across a tempo change.
use super::*;
use window::{Clock, WindowError};

pub(super) fn placement_window(
    clock: &Clock,
    placement: &Placement,
    song_end: Option<Rational>,
) -> Option<(Rational, Rational)> {
    let (start, period, total) = clock.span(placement).ok()?;
    let end = start.checked_add(total).ok()?;
    let extent = start.checked_add(period).ok()?.max(end);
    if song_end.is_some_and(|limit| extent > limit) {
        return None;
    }
    Some((start, end))
}

/// Every project clock is increasing. If neither component grows, the
/// later point cannot follow the earlier one at any tempo. Opposing changes
/// require the actual pass clock. A fixed step after a nonzero elapsed term
/// increases the point but does not commute with a tempo change, so retain
/// the explicit anchor as a lower bound until the next explicit position.
pub(super) fn unordered_point(lane: &AutomationClip) -> Option<PointId> {
    let mut previous: Option<(Rational, ExactDecimal)> = None;
    let mut next = Some(Rational::zero());
    for point in &lane.points {
        let (q, time) = match &point.position {
            Some(pos) => {
                let Some(exact) = pos.exact().filter(|e| !e.anchored) else {
                    return Some(point.id);
                };
                (exact.musical, exact.time)
            }
            None => match next {
                Some(q) => (q, ExactDecimal::zero()),
                None => continue,
            },
        };
        if (q.is_negative() && (time.is_negative() || time.is_zero()))
            || (q.is_zero() && time.is_negative())
            || previous.is_some_and(|(prev, elapsed)| {
                q <= prev && elapsed.checked_sub(time).is_ok_and(|d| !d.is_negative())
            })
        {
            return Some(point.id);
        }
        previous = Some((q, time));
        next = if time.is_zero() {
            let Ok(cursor) = resolve::advance(lane.step, q, q) else {
                return Some(point.id);
            };
            Some(cursor)
        } else {
            None
        };
    }
    None
}

pub(super) fn check_passes(
    clock: &Clock,
    constant: bool,
    clip: &ClipDefinition,
    p: &Placement,
    site: Site,
    r: &mut Report,
    warned: &mut HashSet<ClipId>,
) -> Check {
    let (mut start, period, total) = clock.span(p).map_err(|_| site.span)?;
    let end = start.checked_add(total).map_err(|_| site.span)?;
    while start < end {
        r.charge(1, site)?;
        let Ok(origin) = clock.origin(start, p.offset) else {
            r.issue(site, FindingKind::LocalPosition)?;
            break;
        };
        let result = extent(clock, origin, clip, r, site)?;
        let length = match result {
            Ok(q) => q,
            Err(at) => {
                r.related(
                    r.site(at, &clip.name),
                    FindingKind::LocalPosition,
                    site.span,
                )?;
                break;
            }
        };
        if !length.is_positive() && clip.authored_length.is_none() {
            r.related(
                r.site(clip.id.0, &clip.name),
                FindingKind::MissingExtent,
                site.span,
            )?;
            break;
        }
        if clip.authored_length.is_some_and(|q| q < length) && warned.insert(clip.id) {
            r.related(
                r.site(clip.id.0, &clip.name)
                    .at(r.field(clip.id.0, "length")),
                FindingKind::ShortLength,
                site.span,
            )?;
        }
        // With constant tempo each pass resolves to the same local times.
        if constant {
            break;
        }
        start = start.checked_add(period).map_err(|_| site.span)?;
    }
    Ok(())
}

fn extent(
    clock: &Clock,
    origin: Rational,
    clip: &ClipDefinition,
    r: &mut Report,
    site: Site,
) -> Check<Result<Rational, u64>> {
    let mut latest = origin;
    let at = |position: Option<&Position>, cursor: Rational| -> Result<Rational, WindowError> {
        let q = match position {
            Some(p) => clock.local(origin, p)?,
            None => cursor,
        };
        if q < origin {
            return Err(WindowError::Range);
        }
        Ok(q)
    };
    match &clip.content {
        ClipContent::Automation(a) => {
            r.charge(a.points.len(), site)?;
            let mut cursor = origin;
            for (i, p) in a.points.iter().enumerate() {
                let Ok(q) = at(p.position.as_ref(), cursor) else {
                    return Ok(Err(p.id.0));
                };
                if i > 0 && latest >= q {
                    return Ok(Err(p.id.0));
                }
                let Ok(next) = resolve::advance(a.step, q, q) else {
                    return Ok(Err(p.id.0));
                };
                latest = q;
                cursor = next;
            }
        }
        ClipContent::Instrument(c) => {
            r.charge(c.instruments.len(), site)?;
            for d in &c.instruments {
                r.charge(d.events.len(), site)?;
                let mut cursor = origin;
                for e in &d.events {
                    let Ok(q) = at(e.position.as_ref(), cursor) else {
                        return Ok(Err(e.id.0));
                    };
                    let end = match e.duration() {
                        Some(length) => {
                            let Ok(end) = q.checked_add(length) else {
                                return Ok(Err(e.id.0));
                            };
                            latest = latest.max(end);
                            end
                        }
                        None => q,
                    };
                    let Ok(next) = resolve::advance(c.step, q, end) else {
                        return Ok(Err(e.id.0));
                    };
                    cursor = next;
                }
            }
        }
        _ => {}
    }
    Ok(latest.checked_sub(origin).map_err(|_| clip.id.0))
}
