//! Stage a non-destructive take choice. The caller resolves the track and
//! overlapping placements against one session and publishes all lines together.
use super::*;

pub struct TakeRegion<'a> {
    pub group: &'a str,
    pub take: u32,
    pub start: Rational,
    pub end: Rational,
    pub trim_db: Option<f64>,
    pub crossfade_ms: u32,
}

impl Project {
    /// Return only changed placement rows. New fragments keep the take,
    /// original clip reference and processed source offset. A crossfade
    /// consumes time inside the selection and never moves the outer boundaries.
    pub fn plan_take_region(
        &self,
        row: usize,
        overlaps: impl Iterator<Item = (usize, DefinitionSlot)>,
        clock: &PreparedClock,
        proof: &SessionProof,
        region: TakeRegion<'_>,
    ) -> Result<Vec<(usize, Vec<Placement>)>> {
        let track = self.tracks.get(row).ok_or(EditError::Target)?;
        let TakeRegion {
            group,
            take,
            start,
            end,
            trim_db,
            crossfade_ms,
        } = region;
        if group.trim().is_empty()
            || take == 0
            || start >= end
            || trim_db.is_some_and(|v| !v.is_finite())
        {
            return Err(EditError::Invalid);
        }
        let mut selected = Vec::new();
        let mut rows = Vec::new();
        let mut members = BTreeSet::new();
        for (slot, definition) in overlaps {
            let p = track.placements.get(slot).ok_or(EditError::Target)?;
            if p.take_group.as_deref() != Some(group) {
                continue;
            }
            let clip = definition.get(self).ok_or(EditError::Target)?;
            if !matches!(&p.content, PlacedContent::Shared(r) if r.id == Some(clip.id) && r.name == clip.name)
                || !matches!(clip.content, ClipContent::Sample(_))
                || p.take.is_none_or(|n| n == 0)
                || p.loop_length.is_some()
                || p.fades.crossfade.is_some()
                || isolation::has_detector_send(&clip.content)
            {
                return Err(EditError::Take(
                    "Use non-looped sample takes without detector sends or explicit crossfade fields.",
                ));
            }
            let span = clock.placement_span(p)?;
            if span.end <= start || span.start >= end || !members.insert(p.id) {
                return Err(EditError::Target);
            }
            if members.len() > 256 {
                return Err(EditError::Limit);
            }
            if p.take == Some(take) {
                selected.push((span.start.max(start), span.end.min(end)));
            }
            rows.push((slot, p, span));
        }
        selected.sort_unstable();
        let mut cursor = start;
        for &(a, b) in &selected {
            if a != cursor {
                return Err(EditError::Take(
                    "The requested take has a gap or overlapping passes in this range.",
                ));
            }
            cursor = b;
        }
        if cursor != end {
            return Err(EditError::Take(
                "The requested take must cover the whole range.",
            ));
        }
        if self
            .placement_groups
            .iter()
            .any(|g| g.members.iter().any(|id| members.contains(id)))
        {
            return Err(EditError::Take(
                "Ungroup linked take placements before comping.",
            ));
        }
        let fade = if crossfade_ms > 0 {
            let mut active = rows.iter().filter(|(_, p, _)| !p.muted);
            let Some((_, old, span)) = active.next() else {
                return Err(EditError::Take("Crossfades need an audible take."));
            };
            if active.next().is_some()
                || old.take == Some(take)
                || span.start >= start
                || span.end <= end
                || selected.len() != 1
            {
                return Err(EditError::Take(
                    "Crossfade inside a single audible pass into one alternate pass, or choose a hard cut.",
                ));
            }
            let seconds = f64::from(crossfade_ms) / 1000.;
            let left = clock.0.elapsed(start, seconds)?;
            let right = clock.0.elapsed(end, -seconds)?;
            if !(start < left && left < right && right < end) {
                return Err(EditError::Take(
                    "Shorten the crossfade so both fades fit inside the selection.",
                ));
            }
            Some((left, right))
        } else {
            None
        };
        let (mut ids, _) = self.placement_edit_ids(proof, 0)?;
        let mut result = Vec::new();
        for (slot, p, span) in rows {
            let chosen = p.take == Some(take);
            if !chosen && p.muted
                || chosen && !p.muted && trim_db.is_none_or(|v| p.trim == Some(Level::Db(v)))
            {
                continue;
            }
            let (a, b) = if !chosen && let Some(pair) = fade {
                pair
            } else {
                (start.max(span.start), end.min(span.end))
            };
            if (a > span.start || b < span.end || fade.is_some())
                && p.fades != BoundaryFades::default()
            {
                return Err(EditError::Take(
                    "This cut would change existing fades. Choose a whole fragment or edit its fades first.",
                ));
            }
            let mut pieces = Vec::with_capacity(3);
            let mut middle = if span.start < a {
                let (mut before, rest) = split_windows(&clock.0, p, &position(a)?, None, &mut ids)?;
                if fade.is_some() && !chosen {
                    before.fades.fade_out = Some(ClipOffset::Quarters(a.checked_sub(start)?));
                }
                pieces.push(before);
                rest
            } else {
                p.clone()
            };
            let after = if b < span.end {
                let (body, mut after) =
                    split_windows(&clock.0, &middle, &position(b)?, None, &mut ids)?;
                middle = body;
                if fade.is_some() && !chosen {
                    after.fades.fade_in = Some(ClipOffset::Quarters(end.checked_sub(b)?));
                }
                Some(after)
            } else {
                None
            };
            middle.muted = !chosen;
            if chosen {
                if let Some(db) = trim_db {
                    middle.trim = Some(Level::Db(db));
                }
                if let Some((left, right)) = fade {
                    middle.fades.fade_in = Some(ClipOffset::Quarters(left.checked_sub(start)?));
                    middle.fades.fade_out = Some(ClipOffset::Quarters(end.checked_sub(right)?));
                }
            }
            pieces.push(middle);
            pieces.extend(after);
            result.push((slot, pieces));
        }
        Ok(result)
    }
}
