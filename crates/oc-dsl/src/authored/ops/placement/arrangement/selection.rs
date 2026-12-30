//! Whole-placement operations. Clipboard entries retain shared references and
//! musical offsets, never a project, a rendered stem or an editor snapshot.
use super::*;

#[derive(Debug)]
pub struct PlacementClipboard {
    items: Vec<(usize, Placement, PlacementSpan)>,
    groups: Vec<PlacementGroup>,
    track: TrackId,
    start: Rational,
    end: Rational,
}

pub enum SelectionAction<'a> {
    Copy,
    Cut,
    Delete,
    Paste {
        board: &'a PlacementClipboard,
        at: Position,
        to: Option<TrackId>,
    },
    Duplicate,
    Group,
    Ungroup,
    Move {
        anchor: PlacementId,
        start: Option<Position>,
        to: TrackId,
    },
    Trim {
        anchor: PlacementId,
        boundary: Boundary,
    },
    Split(Position),
}

pub struct SelectionPlan {
    pub edit: Option<ArrangementPlan>,
    pub clipboard: Option<PlacementClipboard>,
    pub selected: Vec<PlacementId>,
}

impl Project {
    /// Expand explicit picks once, using only links for the requested action.
    /// Lookup uses the session's placement index and every slot is checked here.
    pub fn plan_selection(
        &self,
        proof: &SessionProof,
        picks: &[PlacementId],
        scope: Scope,
        action: SelectionAction<'_>,
        locate: impl Fn(PlacementId) -> Option<(usize, usize)>,
    ) -> Result<SelectionPlan> {
        use SelectionAction::*;
        if picks.len() > MAX_PLACEMENT_CHANGES {
            return Err(EditError::Limit);
        }
        let clock = self.prepared_clock().ok_or(EditError::Invalid)?.0;
        let mut selected: BTreeSet<_> = picks.iter().copied().collect();
        if selected.is_empty() != matches!(action, Paste { .. }) {
            return Err(EditError::Target);
        }
        if scope == Scope::Linked {
            let operation = match action {
                Move { .. } => GroupOperation::Move,
                Trim { .. } => GroupOperation::Range,
                Duplicate => GroupOperation::Duplicate,
                _ => GroupOperation::Selection,
            };
            expand_linked(self, &mut selected, operation);
        }
        if selected.len() > MAX_PLACEMENT_CHANGES {
            return Err(EditError::Limit);
        }
        let mut slots = BTreeMap::new();
        for &id in &selected {
            let (row, slot) = locate(id).ok_or(EditError::Target)?;
            let p = self
                .tracks
                .get(row)
                .and_then(|t| t.placements.get(slot))
                .filter(|p| p.id == id)
                .ok_or(EditError::Target)?;
            slots.insert((row, slot), p);
        }
        let (mut ids, _) = self.placement_edit_ids(proof, 0)?;
        let mut clipboard = None;
        if matches!(action, Copy | Cut | Duplicate) {
            let row = slots.first_key_value().ok_or(EditError::Target)?.0.0;
            let mut items = Vec::new();
            for (&(i, _), &p) in &slots {
                if p.take_group.is_some()
                    || p.take.is_some()
                    || !matches!(p.content, PlacedContent::Shared(_))
                {
                    return Err(dependency(Dependency::Placement(p.id)));
                }
                ids.reserve(p)?;
                items.push((i - row, p.clone(), clock.placement_span(p)?));
            }
            let mut groups = Vec::new();
            for g in &self.placement_groups {
                if !g.members.is_empty()
                    && g.members.iter().all(|id| selected.contains(id))
                    && (!matches!(action, Duplicate)
                        || g.linked_operations.contains(&GroupOperation::Duplicate))
                {
                    ids.reserve(g)?;
                    groups.push(g.clone());
                }
            }
            clipboard = Some(PlacementClipboard {
                start: items
                    .iter()
                    .map(|i| i.2.start)
                    .min()
                    .ok_or(EditError::Target)?,
                end: items
                    .iter()
                    .map(|i| i.2.end)
                    .max()
                    .ok_or(EditError::Target)?,
                items,
                groups,
                track: self.tracks[row].id,
            });
            if matches!(action, Copy) {
                return Ok(SelectionPlan {
                    edit: None,
                    clipboard,
                    selected: picks.to_vec(),
                });
            }
        }
        let mut plan = ArrangementPlan {
            project: self.clone(),
            placements: Vec::new(),
            additions: Vec::new(),
            cuts: false,
            durations: Vec::new(),
        };
        let mut output = picks.to_vec();
        let track = |id| {
            self.tracks
                .iter()
                .position(|t| t.id == id)
                .ok_or(EditError::Target)
        };
        let anchor_slot = |id| {
            let key = locate(id).ok_or(EditError::Target)?;
            Ok::<_, EditError>((
                key.0,
                *slots
                    .get(&key)
                    .filter(|p| p.id == id)
                    .ok_or(EditError::Target)?,
            ))
        };
        match action {
            Copy => unreachable!(),
            Paste { board, at, to } => {
                output = board.insert(
                    &mut plan,
                    &mut ids,
                    track(to.unwrap_or(board.track))?,
                    clock.at(&at)?,
                )?;
            }
            Duplicate => {
                let board = clipboard.take().ok_or(EditError::Target)?;
                output = board.insert(&mut plan, &mut ids, track(board.track)?, board.end)?;
            }
            Delete | Cut => {
                let mut names = BTreeSet::new();
                for (&(row, slot), p) in &slots {
                    if p.take_group.is_some() || p.take.is_some() {
                        return Err(dependency(Dependency::Placement(p.id)));
                    }
                    if let Some(name) = &p.name {
                        names.insert(name.as_str());
                    }
                    plan.placements.push(ArrangementPlacementChange {
                        row,
                        slot,
                        pieces: Vec::new(),
                    });
                }
                protect_detectors(self, &names)?;
                for g in &self.placement_groups {
                    if g.members.iter().any(|id| selected.contains(id))
                        && !g.members.iter().all(|id| selected.contains(id))
                    {
                        return Err(dependency(Dependency::Group(g.id)));
                    }
                }
                plan.project
                    .placement_groups
                    .retain(|g| !g.members.iter().any(|id| selected.contains(id)));
                output.clear();
            }
            Group => {
                if slots.len() < 2
                    || self.placement_groups.iter().any(|g| {
                        g.members.len() == selected.len()
                            && g.members.iter().all(|id| selected.contains(id))
                    })
                {
                    return Err(EditError::Arrangement(
                        "Select at least two placements that do not already form a group.",
                    ));
                }
                let mut names = Allocations {
                    ids: &mut ids,
                    names: BTreeSet::new(),
                };
                if slots.values().any(|p| p.name.is_none()) {
                    names.names = placement_names(self);
                }
                for (&(row, slot), &before) in &slots {
                    let mut p = before.clone();
                    if before.name.is_none() {
                        p.name = Some(names.name("part", p.id.0));
                    }
                    plan.placements.push(ArrangementPlacementChange {
                        row,
                        slot,
                        pieces: vec![(row, p)],
                    });
                }
                names.names = self
                    .placement_groups
                    .iter()
                    .map(|g| g.name.clone())
                    .collect();
                let id = names.next_id()?;
                plan.project.placement_groups.push(PlacementGroup {
                    id: GroupId(id),
                    name: names.name("group", id),
                    members: slots.values().map(|p| p.id).collect(),
                    linked_operations: BTreeSet::from([
                        GroupOperation::Selection,
                        GroupOperation::Move,
                        GroupOperation::Duplicate,
                    ]),
                });
            }
            Ungroup => {
                plan.project.placement_groups.retain(|g| {
                    !g.members.iter().all(|id| selected.contains(id)) || g.members.is_empty()
                });
                if plan.project.placement_groups.len() == self.placement_groups.len() {
                    return Err(EditError::Target);
                }
            }
            Move { anchor, start, to } => {
                let (from, p) = anchor_slot(anchor)?;
                let shift = track(to)? as isize - from as isize;
                // A vertical drag has no new time. Keep the stored expressions
                // on every member, including exact offsets and loop periods.
                let start = start.as_ref().unwrap_or(&p.pass.start);
                let delta = shift_delta(&clock, p, Change::Move(to), start)?;
                for (&(row, slot), &before) in &slots {
                    let target = row
                        .checked_add_signed(shift)
                        .filter(|r| *r < self.tracks.len())
                        .ok_or(EditError::Target)?;
                    if row != target && before.take_group.is_some() {
                        return Err(dependency(Dependency::Placement(before.id)));
                    }
                    let mut p = before.clone();
                    if !delta.is_zero() {
                        shift_placement(
                            &clock,
                            &mut p,
                            Change::Move(to),
                            (before.id == anchor).then_some(start),
                            delta,
                        )?;
                    }
                    plan.placements.push(ArrangementPlacementChange {
                        row,
                        slot,
                        pieces: vec![(target, p)],
                    });
                }
            }
            Trim { anchor, boundary } => {
                let (_, p) = anchor_slot(anchor)?;
                let span = clock.placement_span(p)?;
                let delta = match &boundary {
                    Boundary::Start(at) => clock.at(at)?.checked_sub(span.start)?,
                    Boundary::End(at) => clock.at(at)?.checked_sub(span.end)?,
                };
                for (&(row, slot), &before) in &slots {
                    let mut p = before.clone();
                    let window = clock.placement_span(before)?;
                    let edge = match boundary {
                        Boundary::Start(_) => {
                            Boundary::Start(position(window.start.checked_add(delta)?)?)
                        }
                        Boundary::End(_) => {
                            Boundary::End(position(window.end.checked_add(delta)?)?)
                        }
                    };
                    trim_boundary(
                        &clock,
                        &mut p,
                        if before.id == anchor {
                            &boundary
                        } else {
                            &edge
                        },
                    )?;
                    plan.placements.push(ArrangementPlacementChange {
                        row,
                        slot,
                        pieces: vec![(row, p)],
                    });
                }
            }
            Split(at) => {
                let q = clock.at(&at)?;
                for (&(row, slot), &p) in &slots {
                    let window = clock.placement_span(p)?;
                    if q <= window.start || q >= window.end {
                        continue;
                    }
                    if p.take_group.is_some() {
                        return Err(dependency(Dependency::Placement(p.id)));
                    }
                    let (left, right) = split_windows(&clock, p, &at, None, &mut ids)?;
                    plan.placements.push(ArrangementPlacementChange {
                        row,
                        slot,
                        pieces: vec![(row, left), (row, right)],
                    });
                }
                if plan.placements.is_empty() {
                    return Err(EditError::Target);
                }
            }
        }
        install_rows(&mut plan.project, &plan.placements)?;
        plan.project.identity_high_water = ids.last;
        Ok(SelectionPlan {
            edit: Some(plan),
            clipboard,
            selected: output,
        })
    }
}

impl PlacementClipboard {
    fn insert(
        &self,
        plan: &mut ArrangementPlan,
        ids: &mut Ids,
        first: usize,
        at: Rational,
    ) -> Result<Vec<PlacementId>> {
        let mut names = Allocations {
            ids,
            names: if self.items.iter().any(|(_, p, _)| p.name.is_some()) {
                placement_names(&plan.project)
            } else {
                BTreeSet::new()
            },
        };
        let symbols: BTreeMap<_, _> = plan
            .project
            .clips
            .iter()
            .map(|c| (c.id, c.name.as_str()))
            .collect();
        let mut mapping = BTreeMap::new();
        let mut result = Vec::new();
        let delta = at.checked_sub(self.start)?;
        for (offset, old, span) in &self.items {
            let row = first.checked_add(*offset).ok_or(EditError::Target)?;
            let target = plan.project.tracks.get_mut(row).ok_or(EditError::Target)?;
            names.ids.reserve(old)?;
            let mut p = old.clone();
            let PlacedContent::Shared(reference) = &mut p.content else {
                return Err(EditError::Invalid);
            };
            let name = symbols
                .get(&reference.id.ok_or(EditError::Target)?)
                .ok_or(EditError::Target)?;
            reference.name = (*name).to_owned();
            let id = names.next_id()?;
            p.id = PlacementId(id);
            mapping.insert(old.id, p.id);
            p.name = old.name.as_ref().map(|s| {
                if names.names.insert(s.clone()) {
                    s.clone()
                } else {
                    names.name(s, id)
                }
            });
            let start = span.start.checked_add(delta)?;
            p.pass = ProjectRange {
                start: position(start)?,
                end: position(start.checked_add(span.period)?)?,
            };
            result.push(p.id);
            target.make_mut().placements.push(p.clone());
            plan.additions.push((row, p));
        }
        names.names = plan
            .project
            .placement_groups
            .iter()
            .map(|g| g.name.clone())
            .collect();
        for old in &self.groups {
            let id = names.next_id()?;
            let mut group = old.clone();
            group.id = GroupId(id);
            if !names.names.insert(group.name.clone()) {
                group.name = names.name(&group.name, id);
            }
            for member in &mut group.members {
                *member = *mapping.get(member).ok_or(EditError::Target)?;
            }
            plan.project.placement_groups.push(group);
        }
        Ok(result)
    }
}
