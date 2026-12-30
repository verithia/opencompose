//! Prepare exact arrangement edits on the checked base. Placement windows
//! retain their shared content, and a partial pass and subsequent wraps get
//! separate references so each can keep its own source offset.
use super::*;
use crate::authored::PlacementSpan;

mod clock;
mod selection;
pub use selection::{PlacementClipboard, SelectionAction, SelectionPlan};
#[cfg(test)]
mod tests;

#[derive(Clone, Copy, Debug)]
pub struct ArrangementRange {
    pub start: Rational,
    pub end: Rational,
}

impl ArrangementRange {
    fn check(self) -> Result<()> {
        if self.start.is_negative() || self.end <= self.start {
            return Err(EditError::Invalid);
        }
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TransferKind {
    Move,
    Duplicate,
}

#[derive(Clone, Copy, Debug)]
pub struct RangeTransfer {
    pub kind: TransferKind,
    pub range: ArrangementRange,
    /// Absence selects all arrangement rows.
    pub row: Option<usize>,
    /// A destination row is allowed for a single-row source.
    pub to_row: Option<usize>,
    pub at: Rational,
    pub make_unique: bool,
}

#[derive(Clone, Copy, Debug)]
pub enum ArrangementEdit {
    Transfer(RangeTransfer),
    InsertBars {
        source: ArrangementRange,
        at: Rational,
        carry_clock: bool,
        make_unique: bool,
    },
    DeleteBars {
        range: ArrangementRange,
        carry_clock: bool,
        make_unique: bool,
    },
}

#[derive(Debug)]
pub struct ArrangementPlan {
    pub project: Project,
    pub placements: Vec<ArrangementPlacementChange>,
    pub additions: Vec<(usize, Placement)>,
    pub cuts: bool,
    pub durations: Vec<ArrangementDuration>,
}

#[derive(Debug)]
pub struct ArrangementPlacementChange {
    pub row: usize,
    pub slot: usize,
    /// In-row pieces replace the original slot. Pieces in another row are
    /// appended in source order. The first retained piece keeps the old ID.
    pub pieces: Vec<(usize, Placement)>,
}

#[derive(Debug)]
pub struct ArrangementDuration {
    pub source_seconds: f64,
    pub destination_seconds: f64,
    pub source_bars: Rational,
    pub destination_bars: Rational,
}

const MAX_VISITS: usize = 1_000_000;
const MAX_PLACEMENT_CHANGES: usize = 65_536;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Action {
    Transfer(TransferKind, Rational),
    Ripple,
    Delete,
}

#[derive(Clone, Copy)]
struct Piece {
    row: usize,
    range: ArrangementRange,
    delta: Rational,
}

struct Work {
    span: PlacementSpan,
    action: Action,
    pieces: Vec<Piece>,
    cut: bool,
    authorization: bool,
}

#[derive(Clone, Copy)]
struct GroupWork {
    action: Action,
    cut: bool,
}

impl Work {
    fn duplicate(&self) -> bool {
        matches!(self.action, Action::Transfer(TransferKind::Duplicate, _))
    }

    fn replaces_binding(&self) -> bool {
        self.cut || self.duplicate() || self.action == Action::Delete
    }
}

impl Project {
    /// Compute one unpublished candidate. All selected placement slots and
    /// clock coordinates refer to this base, including in a multi-row batch.
    /// The publisher checks the final source and graph before installation.
    pub fn plan_arrangement(
        &self,
        operations: &[ArrangementEdit],
        proof: &SessionProof,
    ) -> Result<ArrangementPlan> {
        let old = self.prepared_clock().ok_or(EditError::Invalid)?.0;
        let mut project = self.clone();
        let mut visits = MAX_VISITS;
        let mut work = BTreeMap::new();
        let mut durations = Vec::new();
        for op in operations {
            if let ArrangementEdit::Transfer(transfer) = op {
                let before = work.len();
                select_transfer(self, &old, *transfer, &mut visits, &mut work)?;
                if work.len() > before {
                    let ArrangementRange { start, end } = transfer.range;
                    let at = transfer.at;
                    let target_end = at.checked_add(end.checked_sub(start)?)?;
                    let source_seconds = old.seconds(end)? - old.seconds(start)?;
                    let destination_seconds = old.seconds(target_end)? - old.seconds(at)?;
                    let source_bars = clock::bar_span(&old, start, end)?;
                    let destination_bars = clock::bar_span(&old, at, target_end)?;
                    if source_bars != destination_bars
                        || (source_seconds - destination_seconds).abs() > 1e-9
                    {
                        durations.push(ArrangementDuration {
                            source_seconds,
                            destination_seconds,
                            source_bars,
                            destination_bars,
                        });
                    }
                }
                continue;
            }
            if operations.len() != 1 {
                return Err(EditError::Arrangement(
                    "Use a whole-bar insert or delete as a single arrangement operation.",
                ));
            }
            let (range, at, carry_clock, make_unique) = match *op {
                ArrangementEdit::InsertBars {
                    source,
                    at,
                    carry_clock,
                    make_unique,
                } => (source, Some(at), carry_clock, make_unique),
                ArrangementEdit::DeleteBars {
                    range,
                    carry_clock,
                    make_unique,
                } => (range, None, carry_clock, make_unique),
                ArrangementEdit::Transfer(_) => unreachable!("transfers are handled above"),
            };
            let ripple = clock::Ripple::plan(self, &old, range, at, carry_clock)?;
            select_ripple(self, &old, &ripple, make_unique, &mut visits, &mut work)?;
            if let Some(clock) = ripple.clock {
                project.clock = clock;
            }
        }
        let next_clock = project.prepared_clock().ok_or(EditError::Invalid)?.0;
        let (mut ids, _) = self.placement_edit_ids(proof, 0)?;
        let mut allocations = Allocations {
            ids: &mut ids,
            names: BTreeSet::new(),
        };
        let mut by_id = BTreeMap::new();
        let mut scoped_names = BTreeSet::new();
        for (&(row, slot), item) in &work {
            let p = &self.tracks[row].placements[slot];
            if item.cut && !item.duplicate() && !item.authorization {
                return Err(EditError::IsolationRequired);
            }
            if item.replaces_binding() {
                if let Some(name) = &p.name {
                    scoped_names.insert(name.as_str());
                }
                if p.take_group.is_some() || p.take.is_some() {
                    return Err(dependency(Dependency::Placement(p.id)));
                }
            }
            if (item.cut || item.duplicate()) && matches!(p.content, PlacedContent::Inline(_)) {
                return Err(EditError::Arrangement(
                    "A slice needs a shared clip definition. Extract the inline clip first.",
                ));
            }
            if item.pieces.iter().any(|piece| row != piece.row) && p.take_group.is_some() {
                return Err(dependency(Dependency::Placement(p.id)));
            }
            by_id.insert(
                p.id,
                GroupWork {
                    action: item.action,
                    cut: item.cut,
                },
            );
        }
        protect_detectors(self, &scoped_names)?;
        check_groups(self, &by_id)?;

        if work.values().any(|item| item.cut || item.duplicate()) {
            allocations.names = placement_names(self);
        }
        let mut placements = Vec::with_capacity(work.len());
        let mut copies = BTreeMap::new();
        let mut cuts = false;
        let samples = std::cell::LazyCell::new(|| {
            self.clips
                .iter()
                .filter(|clip| matches!(clip.content, ClipContent::Sample(_)))
                .map(|clip| clip.id)
                .collect::<BTreeSet<_>>()
        });
        for ((row, slot), item) in work {
            let original = &self.tracks[row].placements[slot];
            let sample = item.cut
                && matches!(&original.content, PlacedContent::Shared(reference)
                if reference.id.is_some_and(|id| samples.contains(&id)));
            cuts |= item.cut;
            let duplicate = item.duplicate();
            let mut pieces = Vec::new();
            if duplicate {
                pieces.push((row, original.clone()));
            }
            for piece in &item.pieces {
                if item.cut {
                    check_fades(&old, original, item.span, piece.range)?;
                }
                let windows = windows(&old, &next_clock, original, item.span, *piece, sample)?;
                for window in windows {
                    let use_original = pieces.is_empty();
                    allocations.ids.reserve(original)?;
                    let mut placement = original.clone();
                    if !use_original {
                        let id = allocations.next_id()?;
                        placement.id = PlacementId(id);
                        placement.name = original
                            .name
                            .as_deref()
                            .map(|name| allocations.name(name, id));
                        if duplicate {
                            copies.entry(original.id).or_insert(placement.id);
                        }
                    }
                    window.apply(&mut placement);
                    pieces.push((piece.row, placement));
                }
            }
            placements.push(ArrangementPlacementChange { row, slot, pieces });
        }
        update_groups(self, &mut project, &by_id, &copies, &mut allocations)?;
        project.identity_high_water = allocations.ids.last;
        install_rows(&mut project, &placements)?;
        Ok(ArrangementPlan {
            project,
            placements,
            additions: Vec::new(),
            cuts,
            durations,
        })
    }
}

fn dependency(cause: Dependency) -> EditError {
    EditError::Dependency(Box::new(cause))
}

fn placement_names(p: &Project) -> BTreeSet<String> {
    p.tracks
        .iter()
        .flat_map(|t| &t.placements)
        .filter_map(|p| p.name.clone())
        .collect()
}

fn protect_detectors(p: &Project, names: &BTreeSet<&str>) -> Result<()> {
    if names.is_empty() {
        return Ok(());
    }
    let mut blocked = None;
    p.visit_routes(|route| {
        if blocked.is_none()
            && let Some(RouteScope::Placement(name)) = &route.scope
            && names.contains(name.as_str())
        {
            blocked = Some(Dependency::Sidechain {
                destination: route.destination.clone(),
                scope: RouteScope::Placement(name.clone()),
                name: route.name.clone(),
            });
        }
    });
    blocked.map_or(Ok(()), |cause| Err(dependency(cause)))
}

fn check_groups(p: &Project, work: &BTreeMap<PlacementId, GroupWork>) -> Result<()> {
    for group in &p.placement_groups {
        if group
            .members
            .iter()
            .any(|id| work.get(id).is_some_and(|action| action.cut))
        {
            return Err(dependency(Dependency::Group(group.id)));
        }
        for action in group.members.iter().filter_map(|id| work.get(id).copied()) {
            let linked = match action.action {
                Action::Transfer(TransferKind::Move, _) => {
                    group.linked_operations.contains(&GroupOperation::Move)
                }
                Action::Transfer(TransferKind::Duplicate, _) => {
                    group.linked_operations.contains(&GroupOperation::Duplicate)
                }
                Action::Delete => true,
                Action::Ripple => false,
            };
            if linked
                && group.members.iter().any(|id| {
                    work.get(id)
                        .is_none_or(|member| member.action != action.action)
                })
            {
                return Err(dependency(Dependency::Group(group.id)));
            }
            // The group has a single requested action once all members match.
            if linked {
                break;
            }
        }
    }
    Ok(())
}

struct Allocations<'a> {
    ids: &'a mut Ids,
    names: BTreeSet<String>,
}

impl Allocations<'_> {
    fn next_id(&mut self) -> Result<u64> {
        self.ids.next().and_then(|id| {
            if id >= 1 << 53 {
                Err(EditError::Limit)
            } else {
                Ok(id)
            }
        })
    }

    fn name(&mut self, stem: &str, id: u64) -> String {
        let mut name = format!("{stem}_{id}");
        while !self.names.insert(name.clone()) {
            name.push('_');
        }
        name
    }
}

fn update_groups(
    base: &Project,
    next: &mut Project,
    work: &BTreeMap<PlacementId, GroupWork>,
    copies: &BTreeMap<PlacementId, PlacementId>,
    ids: &mut Allocations<'_>,
) -> Result<()> {
    next.placement_groups.retain(|group| {
        !group
            .members
            .iter()
            .any(|member| work.get(member).is_some_and(|w| w.action == Action::Delete))
    });
    if copies.is_empty() {
        return Ok(());
    }
    let mut names = Allocations {
        ids: ids.ids,
        names: base
            .placement_groups
            .iter()
            .map(|group| group.name.clone())
            .collect(),
    };
    for group in &base.placement_groups {
        if group.linked_operations.contains(&GroupOperation::Duplicate)
            && group.members.iter().any(|id| copies.contains_key(id))
        {
            names.ids.reserve(group)?;
            let id = names.next_id()?;
            next.placement_groups.push(PlacementGroup {
                id: GroupId(id),
                name: names.name(&group.name, id),
                members: group
                    .members
                    .iter()
                    .map(|p| copies.get(p).copied().ok_or(EditError::Invalid))
                    .collect::<Result<_>>()?,
                linked_operations: group.linked_operations.clone(),
            });
        }
    }
    Ok(())
}

fn install_rows(project: &mut Project, changes: &[ArrangementPlacementChange]) -> Result<()> {
    let mut append = BTreeMap::<usize, Vec<Placement>>::new();
    for edits in changes.chunk_by(|a, b| a.row == b.row) {
        let from = edits[0].row;
        let row = project
            .tracks
            .get_mut(from)
            .ok_or(EditError::Target)?
            .make_mut();
        let original = std::mem::take(&mut row.placements);
        row.placements.reserve(original.len());
        let mut pending = edits.iter().peekable();
        for (slot, item) in original.into_iter().enumerate() {
            if pending.peek().is_none_or(|next| next.slot != slot) {
                row.placements.push(item);
                continue;
            }
            let edit = pending.next().ok_or(EditError::Invalid)?;
            for (row_index, part) in &edit.pieces {
                if *row_index == from {
                    row.placements.push(part.clone());
                } else {
                    append.entry(*row_index).or_default().push(part.clone());
                }
            }
        }
    }
    for (row, pieces) in append {
        project
            .tracks
            .get_mut(row)
            .ok_or(EditError::Target)?
            .make_mut()
            .placements
            .extend(pieces);
    }
    Ok(())
}

fn scan(
    p: &Project,
    clock: &Clock,
    row: Option<usize>,
    visits: &mut usize,
    work: &mut BTreeMap<(usize, usize), Work>,
    mut select: impl FnMut(usize, PlacementSpan) -> Option<Work>,
) -> Result<()> {
    let (start, end) = if let Some(i) = row {
        let end = i
            .checked_add(1)
            .filter(|&i| i <= p.tracks.len())
            .ok_or(EditError::Target)?;
        (i, end)
    } else {
        (0, p.tracks.len())
    };
    for (row, track) in p.tracks[start..end].iter().enumerate() {
        let row = start + row;
        *visits = visits
            .checked_sub(1 + track.placements.len())
            .ok_or(EditError::Limit)?;
        for (slot, p) in track.placements.iter().enumerate() {
            let span = clock.placement_span(p)?;
            if let Some(selected) = select(row, span) {
                if work.len() == MAX_PLACEMENT_CHANGES {
                    return Err(EditError::Limit);
                }
                if work.insert((row, slot), selected).is_some() {
                    return Err(EditError::Arrangement(
                        "Two arrangement operations select the same original placement.",
                    ));
                }
            }
        }
    }
    Ok(())
}

fn select_transfer(
    p: &Project,
    clock: &Clock,
    transfer: RangeTransfer,
    visits: &mut usize,
    work: &mut BTreeMap<(usize, usize), Work>,
) -> Result<()> {
    let RangeTransfer {
        kind,
        range,
        row,
        to_row,
        at,
        make_unique,
    } = transfer;
    range.check()?;
    if at.is_negative() || to_row.is_some_and(|i| row.is_none() || i >= p.tracks.len()) {
        return Err(EditError::Target);
    }
    let delta = at.checked_sub(range.start)?;
    scan(p, clock, row, visits, work, |row, span| {
        let to = to_row.unwrap_or(row);
        let start = range.start.max(span.start);
        let end = range.end.min(span.end);
        if start >= end || (kind == TransferKind::Move && delta.is_zero() && to == row) {
            return None;
        }
        let mut pieces = Vec::new();
        if kind == TransferKind::Move {
            // Keep the original binding on a retained source piece where possible.
            push_piece(&mut pieces, row, span.start, start, Rational::zero());
            push_piece(&mut pieces, row, end, span.end, Rational::zero());
        }
        push_piece(&mut pieces, to, start, end, delta);
        Some(Work {
            span,
            action: Action::Transfer(kind, delta),
            pieces,
            cut: start != span.start || end != span.end,
            authorization: make_unique,
        })
    })
}

fn select_ripple(
    p: &Project,
    clock: &Clock,
    ripple: &clock::Ripple,
    make_unique: bool,
    visits: &mut usize,
    work: &mut BTreeMap<(usize, usize), Work>,
) -> Result<()> {
    scan(p, clock, None, visits, work, |row, span| {
        if span.end <= ripple.start {
            return None;
        }
        let mut pieces = Vec::new();
        push_piece(
            &mut pieces,
            row,
            span.start,
            span.end.min(ripple.start),
            Rational::zero(),
        );
        push_piece(
            &mut pieces,
            row,
            span.start.max(ripple.end),
            span.end,
            ripple.delta,
        );
        let action = if pieces.is_empty() {
            Action::Delete
        } else {
            Action::Ripple
        };
        let cut = pieces.len() > 1
            || pieces.first().is_some_and(|piece| {
                piece.range.start != span.start || piece.range.end != span.end
            });
        Some(Work {
            span,
            action,
            pieces,
            cut,
            authorization: make_unique,
        })
    })
}

fn push_piece(
    pieces: &mut Vec<Piece>,
    row: usize,
    start: Rational,
    end: Rational,
    delta: Rational,
) {
    if start < end {
        pieces.push(Piece {
            row,
            range: ArrangementRange { start, end },
            delta,
        });
    }
}

struct PlannedWindow {
    pass: ProjectRange,
    offset: Option<ClipOffset>,
    looping: Option<PlaybackLength>,
    entrance: bool,
    exit: bool,
}
impl PlannedWindow {
    fn apply(self, placement: &mut Placement) {
        placement.pass = self.pass;
        placement.offset = self.offset;
        placement.loop_length = self.looping;
        if !self.entrance {
            placement.fades.fade_in = None;
            placement.fades.fade_in_curve = None;
        }
        if !self.exit {
            placement.fades.fade_out = None;
            placement.fades.fade_out_curve = None;
        }
    }
}

fn windows(
    old: &Clock,
    next: &Clock,
    p: &Placement,
    span: PlacementSpan,
    piece: Piece,
    sample: bool,
) -> Result<Vec<PlannedWindow>> {
    let ArrangementRange { start, end } = piece.range;
    let delta = piece.delta;
    let at = |q: Rational, original: &Position| -> Result<Position> {
        let target = q.checked_add(delta)?;
        if next.at(original).is_ok_and(|q| q == target) {
            Ok(original.clone())
        } else {
            position(target)
        }
    };
    let finish = |quarter: Rational| -> Result<Position> { position(quarter.checked_add(delta)?) };
    let period_end = span.start.checked_add(span.period)?;
    if start == span.start && end == span.end {
        let pass = ProjectRange {
            start: at(start, &p.pass.start)?,
            end: at(period_end, &p.pass.end)?,
        };
        let desired = end.checked_sub(start)?;
        let looping = match p.loop_length {
            Some(PlaybackLength::Seconds(t)) => {
                let target_start = start.checked_add(delta)?;
                let target_end = end.checked_add(delta)?;
                if next
                    .elapsed(target_start, t.to_f64())
                    .is_ok_and(|at| at == target_end)
                {
                    p.loop_length
                } else {
                    Some(PlaybackLength::Quarters(desired))
                }
            }
            _ => p.loop_length,
        };
        return Ok(vec![PlannedWindow {
            pass,
            offset: p.offset,
            looping,
            entrance: true,
            exit: true,
        }]);
    }

    let mut result = Vec::new();
    let phase = loop_phase(start.checked_sub(span.start)?, span.period)?;
    let mut first_wrap = start;
    if !phase.is_zero() {
        let pass_start = start.checked_sub(phase)?;
        first_wrap = end.min(pass_start.checked_add(span.period)?);
        let offset = if sample && !matches!(p.offset, Some(ClipOffset::Seconds(_))) {
            let origin = old.origin(pass_start, p.offset)?;
            ClipOffset::Seconds(old.elapsed_length(origin, start)?)
        } else {
            old.shift_offset(p, pass_start, start)?
        };
        result.push(PlannedWindow {
            pass: ProjectRange {
                start: finish(start)?,
                end: finish(first_wrap)?,
            },
            offset: Some(offset),
            looping: None,
            entrance: false,
            exit: first_wrap == span.end,
        });
    }
    if first_wrap < end {
        let length = end.checked_sub(first_wrap)?;
        let pass_end = first_wrap.checked_add(span.period.min(length))?;
        result.push(PlannedWindow {
            pass: ProjectRange {
                start: at(first_wrap, &p.pass.start)?,
                end: at(pass_end, &p.pass.end)?,
            },
            offset: p.offset,
            looping: (length > span.period).then_some(PlaybackLength::Quarters(length)),
            entrance: first_wrap == span.start,
            exit: end == span.end,
        });
    }
    Ok(result)
}

fn check_fades(
    clock: &Clock,
    p: &Placement,
    span: PlacementSpan,
    range: ArrangementRange,
) -> Result<()> {
    if p.fades.crossfade.is_some() {
        return Err(EditError::LoopWindow);
    }
    for (fade, at, toward_end) in [
        (p.fades.fade_in, span.start, true),
        (p.fades.fade_out, span.end, false),
    ] {
        let Some(fade) = fade else { continue };
        let direction = if toward_end { 1 } else { -1 };
        let edge = match fade {
            ClipOffset::Quarters(q) => {
                at.checked_add(q.checked_mul(Rational::from_i128(direction))?)?
            }
            ClipOffset::Seconds(t) => clock.elapsed(at, t.to_f64() * direction as f64)?,
        };
        if [range.start, range.end]
            .into_iter()
            .any(|cut| at.min(edge) < cut && cut < at.max(edge))
        {
            return Err(EditError::Arrangement(
                "The cut crosses a placement fade. Choose a boundary outside the fade.",
            ));
        }
    }
    Ok(())
}
