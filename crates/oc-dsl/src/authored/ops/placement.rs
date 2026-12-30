use super::*;

mod arrangement;
mod isolation;
mod takes;
pub use arrangement::{
    ArrangementEdit, ArrangementPlan, ArrangementRange, PlacementClipboard, RangeTransfer,
    SelectionAction, SelectionPlan, TransferKind,
};
pub use isolation::{IsolatedPlacement, PlacementIsolation};
pub use takes::TakeRegion;

pub(super) fn affected(
    p: &Project,
    id: PlacementId,
    operation: GroupOperation,
    scope: Scope,
) -> Result<BTreeSet<PlacementId>> {
    p.locate(id)?;
    let mut result = BTreeSet::from([id]);
    if scope == Scope::Linked {
        expand_linked(p, &mut result, operation);
    }
    Ok(result)
}

fn expand_linked(p: &Project, result: &mut BTreeSet<PlacementId>, operation: GroupOperation) {
    let mut adjacent = BTreeMap::<PlacementId, Vec<usize>>::new();
    for (index, g) in p
        .placement_groups
        .iter()
        .enumerate()
        .filter(|(_, g)| g.linked_operations.contains(&operation))
    {
        for member in &g.members {
            adjacent.entry(*member).or_default().push(index)
        }
    }
    let mut queue: Vec<_> = result.iter().copied().collect();
    let mut visited = BTreeSet::new();
    while let Some(id) = queue.pop() {
        for index in adjacent.remove(&id).unwrap_or_default() {
            if visited.insert(index) {
                for member in &p.placement_groups[index].members {
                    if result.insert(*member) {
                        queue.push(*member)
                    }
                }
            }
        }
    }
}

#[derive(Clone, Copy)]
pub(super) enum Change {
    Move(TrackId),
    Resize,
    Trim,
}

impl Project {
    fn placement_edit_ids(&self, proof: &SessionProof, floor: u64) -> Result<(Ids, bool)> {
        let base = proof.editor_base_ids(self, None);
        let watermark = match base {
            Some(ids) => ids.max(self.identity_high_water),
            None => proof.last_id_for(self).ok_or(EditError::Invalid)?,
        };
        Ok((
            Ids {
                last: watermark.max(floor),
                copies: CopyBudget(crate::source_map::SourceLimits::default().max_source_bytes()),
            },
            base.is_some(),
        ))
    }
}

fn position(q: Rational) -> Result<Position> {
    if q.is_negative() {
        return Err(EditError::Invalid);
    }
    Ok(Position::from_quarters(q))
}

impl Clock {
    fn elapsed_length(&self, start: Rational, end: Rational) -> Result<ExactDecimal> {
        let elapsed = self.seconds(end)? - self.seconds(start)?;
        // Resolve the integrated clock before rounding to the source precision.
        ExactDecimal::new((elapsed * 1_000_000.0).round() as i128, 6).ok_or(EditError::Invalid)
    }

    fn shift_offset(
        &self,
        p: &Placement,
        start: Rational,
        retained: Rational,
    ) -> Result<ClipOffset> {
        let offset = match p.offset {
            Some(ClipOffset::Seconds(value)) => {
                let adjusted = value.checked_add(self.elapsed_length(start, retained)?)?;
                if adjusted.is_negative() {
                    return Err(EditError::Invalid);
                }
                ClipOffset::Seconds(adjusted)
            }
            _ => {
                let origin = self.origin(start, p.offset)?;
                let adjusted = retained.checked_sub(origin)?;
                if adjusted.is_negative() {
                    return Err(EditError::Invalid);
                }
                ClipOffset::Quarters(adjusted)
            }
        };
        Ok(offset)
    }
}

fn loop_phase(distance: Rational, period: Rational) -> Result<Rational> {
    let ratio = distance.checked_div(period)?;
    let passes = Rational::from_i128(ratio.numerator().div_euclid(ratio.denominator()));
    Ok(distance.checked_sub(period.checked_mul(passes)?)?)
}

fn split_windows(
    clock: &Clock,
    original: &Placement,
    at: &Position,
    right_name: Option<String>,
    ids: &mut Ids,
) -> Result<(Placement, Placement)> {
    let (start, period, total) = clock.span(original)?;
    let split = clock.at(at)?;
    let length = split.checked_sub(start)?;
    let remaining = total.checked_sub(length)?;
    if !length.is_positive() || !remaining.is_positive() {
        return Err(EditError::Invalid);
    }
    if original.fades.crossfade.is_some() {
        return Err(EditError::LoopWindow);
    }
    let phase = loop_phase(length, period)?;
    ids.reserve(original)?;
    let mut left = original.clone();
    let mut right = left.clone();
    right.id = PlacementId(ids.next()?);
    right.name = right_name;
    right.pass.start = at.clone();
    if phase.is_zero() {
        right.pass.end = position(split.checked_add(period)?)?;
        right.loop_length = (remaining != period).then_some(PlaybackLength::Quarters(remaining));
    } else {
        // A partial first pass followed by a wrap needs a third window.
        // A single right placement cannot express two different offsets.
        if remaining > period.checked_sub(phase)? {
            return Err(EditError::LoopWindow);
        }
        right.offset = Some(clock.shift_offset(&left, split.checked_sub(phase)?, split)?);
        right.pass.end = position(split.checked_add(remaining)?)?;
        right.loop_length = None;
    }
    if length <= period {
        left.pass.end = at.clone();
        left.loop_length = None;
    } else {
        left.loop_length = Some(PlaybackLength::Quarters(length));
    }
    left.fades.fade_out = None;
    left.fades.fade_out_curve = None;
    right.fades.fade_in = None;
    right.fades.fade_in_curve = None;
    Ok((left, right))
}

fn shift_delta(clock: &Clock, p: &Placement, change: Change, at: &Position) -> Result<Rational> {
    let anchor = if matches!(change, Change::Resize) {
        &p.pass.end
    } else {
        &p.pass.start
    };
    Ok(clock.at(at)?.checked_sub(clock.at(anchor)?)?)
}

fn shift_placement(
    clock: &Clock,
    p: &mut Placement,
    change: Change,
    target: Option<&Position>,
    delta: Rational,
) -> Result<()> {
    let (start, period, _) = clock.span(p)?;
    let end = start.checked_add(period)?;
    let adjusted = match target {
        Some(at) => at.clone(),
        None if matches!(change, Change::Resize) => position(end.checked_add(delta)?)?,
        None => position(start.checked_add(delta)?)?,
    };
    match change {
        Change::Move(_) => {
            p.pass.start = adjusted;
            p.pass.end = position(end.checked_add(delta)?)?;
        }
        Change::Resize => p.pass.end = adjusted,
        Change::Trim => {
            p.offset = Some(clock.shift_offset(p, start, start.checked_add(delta)?)?);
            p.pass.start = adjusted;
        }
    }
    clock.span(p)?;
    Ok(())
}

fn move_row(
    project: &mut Project,
    row: usize,
    slot: usize,
    change: Change,
) -> Result<(usize, usize)> {
    if let Change::Move(to) = change
        && project.tracks[row].id != to
    {
        let destination = project
            .tracks
            .iter()
            .position(|t| t.id == to)
            .ok_or(EditError::Target)?;
        let placement = project.tracks[row].make_mut().placements.remove(slot);
        let placements = &mut project.tracks[destination].make_mut().placements;
        let slot = placements.len();
        placements.push(placement);
        return Ok((destination, slot));
    }
    Ok((row, slot))
}

impl Candidate {
    pub(super) fn shift(
        &mut self,
        id: PlacementId,
        change: Change,
        at: &Position,
        scope: Scope,
    ) -> Result<()> {
        let (row, slot) = self.snapshot.project.locate(id)?;
        if scope == Scope::Single {
            return self.shift_single(row, slot, change, at).map(|_| ());
        }
        let project = &mut self.snapshot.project;
        let clock = &self.clock;
        let delta = shift_delta(clock, &project.tracks[row].placements[slot], change, at)?;
        let operation = if matches!(change, Change::Move(_)) {
            GroupOperation::Move
        } else {
            GroupOperation::Range
        };
        let affected = affected(project, id, operation, scope)?;
        // Copy only the rows that hold an affected placement.
        for p in project
            .tracks
            .iter_mut()
            .filter(|t| t.placements.iter().any(|p| affected.contains(&p.id)))
            .flat_map(|t| &mut t.make_mut().placements)
            .filter(|p| affected.contains(&p.id))
        {
            let target = (p.id == id).then_some(at);
            shift_placement(clock, p, change, target, delta)?;
        }
        move_row(project, row, slot, change).map(|_| ())
    }

    pub(super) fn shift_single(
        &mut self,
        row: usize,
        slot: usize,
        change: Change,
        at: &Position,
    ) -> Result<(usize, usize)> {
        let project = &mut self.snapshot.project;
        let track = &mut project.tracks[row];
        let delta = shift_delta(&self.clock, &track.placements[slot], change, at)?;
        shift_placement(
            &self.clock,
            &mut track.make_mut().placements[slot],
            change,
            Some(at),
            delta,
        )?;
        move_row(project, row, slot, change)
    }

    pub(super) fn trim_boundary(&mut self, id: PlacementId, boundary: &Boundary) -> Result<()> {
        let (row, slot) = self.snapshot.project.locate(id)?;
        self.trim_boundary_at(row, slot, boundary)
    }

    pub(super) fn trim_boundary_at(
        &mut self,
        row: usize,
        slot: usize,
        boundary: &Boundary,
    ) -> Result<()> {
        let p = &mut self.snapshot.project.tracks[row].make_mut().placements[slot];
        let clock = &self.clock;
        trim_boundary(clock, p, boundary)
    }

    pub(super) fn repeat(&mut self, id: PlacementId, total: Repeat) -> Result<()> {
        let p = self.snapshot.project.placed_mut(id)?;
        p.loop_length = match total {
            Repeat::Once => None,
            Repeat::Length(length) => Some(length),
            Repeat::Count(count) => {
                let (_, period, _) = self.clock.span(p)?;
                if count == 0 || i128::from(count) > crate::units::MAX_COEFFICIENT {
                    return Err(EditError::Invalid);
                }
                Some(PlaybackLength::Quarters(
                    period.checked_mul(Rational::from_i128(i128::from(count)))?,
                ))
            }
        };
        self.clock.span(p)?;
        Ok(())
    }

    pub(super) fn split(
        &mut self,
        id: PlacementId,
        at: &Position,
        right_name: Option<String>,
    ) -> Result<()> {
        let (row, slot) = self.snapshot.project.locate(id)?;
        self.split_at(row, slot, at, right_name)
    }

    pub(super) fn split_at(
        &mut self,
        t: usize,
        i: usize,
        at: &Position,
        right_name: Option<String>,
    ) -> Result<()> {
        let doc = &mut self.snapshot.project;
        let original = &doc.tracks[t].placements[i];
        if let Some(name) = original.name.as_ref() {
            let mut conflict = None;
            doc.visit_routes(|r| {
                if matches!(&r.scope,Some(RouteScope::Placement(n)) if n==name) {
                    conflict = Some(Dependency::Sidechain {
                        destination: r.destination.clone(),
                        scope: r.scope.clone().unwrap_or_default(),
                        name: r.name.clone(),
                    });
                }
            });
            if let Some(dep) = conflict {
                return Err(EditError::Dependency(Box::new(dep)));
            }
        }
        let (left, right) = split_windows(&self.clock, original, at, right_name, &mut self.ids)?;
        doc.tracks[t]
            .make_mut()
            .placements
            .splice(i..=i, [left, right]);
        Ok(())
    }

    pub(super) fn duplicate_at(
        &mut self,
        row: usize,
        i: usize,
        delta: Rational,
    ) -> Result<PlacementId> {
        let doc = &mut self.snapshot.project;
        self.ids.reserve(&doc.tracks[row].placements[i])?;
        let mut copy = doc.tracks[row].placements[i].clone();
        copy.id = PlacementId(self.ids.next()?);
        if let Some(s) = &mut copy.name {
            *s = format!("{s}_{}", copy.id.0)
        }
        for end in [&mut copy.pass.start, &mut copy.pass.end] {
            *end = position(self.clock.at(end)?.checked_add(delta)?)?;
        }
        let new_id = copy.id;
        doc.tracks[row].make_mut().placements.push(copy);
        Ok(new_id)
    }

    pub(super) fn duplicate(
        &mut self,
        id: PlacementId,
        delta: Rational,
        scope: Scope,
    ) -> Result<()> {
        let set = affected(&self.snapshot.project, id, GroupOperation::Duplicate, scope)?;
        let mut copies = BTreeMap::new();
        for id in &set {
            let (row, i) = self.snapshot.project.locate(*id)?;
            copies.insert(*id, self.duplicate_at(row, i, delta)?);
        }
        if scope == Scope::Linked {
            let doc = &mut self.snapshot.project;
            let mut groups = vec![];
            for g in &doc.placement_groups {
                if g.linked_operations.contains(&GroupOperation::Duplicate)
                    && g.members.iter().any(|id| set.contains(id))
                {
                    self.ids.reserve(g)?;
                    let mut group = g.clone();
                    group.id = GroupId(self.ids.next()?);
                    group.name = format!("{}_{}", group.name, group.id.0);
                    group.members = group.members.iter().map(|id| copies[id]).collect();
                    groups.push(group)
                }
            }
            doc.placement_groups.extend(groups)
        }
        self.snapshot.selection = copies.into_values().collect();
        Ok(())
    }
}

fn trim_boundary(clock: &Clock, p: &mut Placement, boundary: &Boundary) -> Result<()> {
    let (start, period, total) = clock.span(p)?;
    let end = start.checked_add(total)?;
    let original_loop = p.loop_length;
    let loop_length = |length, from, to| -> Result<PlaybackLength> {
        Ok(match original_loop {
            Some(PlaybackLength::Seconds(_)) => {
                PlaybackLength::Seconds(clock.elapsed_length(from, to)?)
            }
            _ => PlaybackLength::Quarters(length),
        })
    };
    match boundary {
        Boundary::End(at) => {
            let target = clock.at(at)?;
            if target == end {
                return Ok(());
            }
            let length = target.checked_sub(start)?;
            if !length.is_positive() {
                return Err(EditError::Invalid);
            }
            if p.loop_length.is_some() {
                p.loop_length = Some(loop_length(length, start, target)?);
            } else {
                p.pass.end = at.clone();
            }
        }
        Boundary::Start(at) => {
            let target = clock.at(at)?;
            if target == start {
                return Ok(());
            }
            let remaining = end.checked_sub(target)?;
            if target.is_negative() || !remaining.is_positive() {
                return Err(EditError::Invalid);
            }
            if p.loop_length.is_none() {
                p.offset = Some(clock.shift_offset(p, start, target)?);
            } else {
                let phase = loop_phase(target.checked_sub(start)?, period)?;
                if phase.is_zero() {
                    p.loop_length = Some(loop_length(remaining, target, end)?);
                    p.pass.end = position(target.checked_add(period)?)?;
                } else {
                    // The first partial pass cannot share its shifted offset with a wrap.
                    if remaining > period.checked_sub(phase)? || p.fades.crossfade.is_some() {
                        return Err(EditError::LoopWindow);
                    }
                    p.offset = Some(clock.shift_offset(p, target.checked_sub(phase)?, target)?);
                    p.pass.end = position(end)?;
                    p.loop_length = None;
                }
            }
            p.pass.start = at.clone();
        }
    }
    clock.span(p)?;
    Ok(())
}
