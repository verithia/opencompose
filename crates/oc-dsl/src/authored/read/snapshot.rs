use super::*;
use crate::authored::session::Check;

pub(in crate::authored) fn check_local(p: &Position) -> Check {
    position(p, None)
}
// Check the spelling in the same domain and at the same point on the
// incremental clock as the text reader. Position equality also equates some
// legacy 4/4 coordinates, which is too permissive for checking a snapshot.
fn position(p: &Position, reader: Option<&Reader>) -> Check {
    let bad = "inconsistent position spelling";
    if p.bar == 0 || p.beat == 0 || p.subdivision != 0 {
        return Err(bad);
    }
    let parsed = if let Some(r) = reader {
        position::parse_position_cached(
            &write::project_time(p),
            PositionContext::Project,
            Some(&r.clock),
            Some(&r.timeline.clock),
            &mut vec![],
        )
    } else {
        position::parse_position(&p.canonical_clip_text(), PositionContext::Clip, None)
    }
    .map_err(|_| bad)?;
    if (p.bar, p.beat, p.subdivision, p.exact())
        != (parsed.bar, parsed.beat, parsed.subdivision, parsed.exact())
    {
        return Err(bad);
    }
    Ok(())
}

impl Project {
    pub(in crate::authored) fn check_clock(&self) -> Check {
        let mut r = Reader::default();
        let clock = &self.clock;
        if let Some(bpm) = clock.tempo {
            r.clock.tempo = bpm;
        }
        if let Some(meter) = clock.time_signature {
            r.clock.time_signature = meter;
        }
        if clock.tempo.is_none() && !clock.tempo_map.is_empty()
            || clock.time_signature.is_none() && !clock.time_sig_map.is_empty()
        {
            return Err("missing base clock");
        }
        r.timeline = ClockBuilder::base(&r.clock).map_err(|_| "invalid base clock")?;
        for point in &clock.time_sig_map {
            position(&point.position, Some(&r))?;
            r.timeline
                .meter(point)
                .map_err(|_| "invalid meter change")?;
            r.clock.time_sig_map.push(point.clone());
        }
        for point in &clock.tempo_map {
            position(&point.position, Some(&r))?;
            if point.offset_quarters != 0.0 {
                return Err("unexpected tempo offset");
            }
            r.timeline
                .tempo(point)
                .map_err(|_| "invalid tempo change")?;
            r.clock.tempo_map.push(point.clone());
        }
        for p in clock
            .key_map
            .iter()
            .map(|p| &p.position)
            .chain(self.markers.iter().map(|m| &m.position))
        {
            position(p, Some(&r))?;
        }
        for range in self.sections.iter().map(|s| &s.pass).chain(
            self.tracks
                .iter()
                .flat_map(|t| t.placements.iter().map(|p| &p.pass)),
        ) {
            position(&range.start, Some(&r))?;
            position(&range.end, Some(&r))?;
            if !r.pass_length(range, "").is_ok_and(|q| q.is_positive()) {
                return Err("invalid range");
            }
        }
        Ok(())
    }
}
