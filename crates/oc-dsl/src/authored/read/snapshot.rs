use super::*;
use crate::authored::session::Check;

/// Clip time is independent of the project clock. Repeated spellings can
/// share one parse within a validation pass, even across different clips.
#[derive(Default)]
pub(in crate::authored) struct LocalPositions<'a>(HashMap<&'a str, &'a Position>);

impl<'a> LocalPositions<'a> {
    pub(in crate::authored) fn check(&mut self, p: &'a Position) -> Check {
        let Some(token) = p.authored_text() else {
            return position(p, None);
        };
        if let Some(checked) = self.0.get(token) {
            return consistent(p, checked);
        }
        position(p, None)?;
        if self.0.len() < CACHED_POSITIONS {
            self.0.insert(token, p);
        }
        Ok(())
    }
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
        let generated;
        let token = match p.authored_text() {
            Some(text) => text,
            None => {
                generated = p.canonical_clip_text();
                &generated
            }
        };
        position::parse_position(token, PositionContext::Clip, None)
    }
    .map_err(|_| bad)?;
    consistent(p, &parsed)
}

fn consistent(p: &Position, parsed: &Position) -> Check {
    if (p.bar, p.beat, p.subdivision, p.exact())
        != (parsed.bar, parsed.beat, parsed.subdivision, parsed.exact())
    {
        return Err("inconsistent position spelling");
    }
    Ok(())
}

impl Project {
    pub(in crate::authored) fn check_clock(&self) -> Check {
        let r = self.checked_clock_reader()?;
        let clock = &self.clock;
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
            check_pass(&r, range)?;
        }
        Ok(())
    }

    /// A local edit can change several passes under the same clock. Build
    /// the clock only if a pass changes and share it across those checks.
    pub(in crate::authored) fn placement_pass_checker(&self) -> impl FnMut(&ProjectRange) -> Check {
        let mut reader = None;
        move |range| {
            let clock = reader.get_or_insert_with(|| self.checked_clock_reader());
            check_pass(clock.as_ref().map_err(|&error| error)?, range)
        }
    }

    fn checked_clock_reader(&self) -> Result<Reader, &'static str> {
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
        Ok(r)
    }
}

fn check_pass(reader: &Reader, range: &ProjectRange) -> Check {
    position(&range.start, Some(reader))?;
    position(&range.end, Some(reader))?;
    reader
        .pass_length(range, "")
        .is_ok_and(|q| q.is_positive())
        .then_some(())
        .ok_or("invalid range")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn repeated_spelling_never_masks_a_forged_position() {
        let text = "@clip melody\n  - lead | preset: p\n    @1q C4\n    @1q D4\n@clip lane | automation: master.vol\n  @1q 50%";
        let project = parse(text).unwrap();
        project.check_session().unwrap();
        let wire = serde_json::to_value(project).unwrap();
        for location in [
            "/clips/0/content/Instrument/instruments/0/events/1/position",
            "/clips/1/content/Automation/points/0/position",
        ] {
            for (field, value) in [
                ("/bar", 2),
                ("/beat", 3),
                ("/subdivision", 1),
                ("/exact/musical/num", 4),
            ] {
                let mut changed = wire.clone();
                *changed.pointer_mut(&format!("{location}{field}")).unwrap() =
                    serde_json::json!(value);
                assert!(
                    serde_json::from_value::<Project>(changed).is_err(),
                    "{location}{field}"
                );
            }
        }
    }

    #[test]
    fn unique_positions_do_not_grow_the_cache_with_the_score() {
        let positions: Vec<_> = (0..1024)
            .map(|n| {
                position::parse_position(&format!("{n}q"), PositionContext::Clip, None).unwrap()
            })
            .collect();
        let mut cache = LocalPositions::default();
        for p in &positions {
            cache.check(p).unwrap();
        }
        assert_eq!(cache.0.len(), CACHED_POSITIONS);
    }
}
