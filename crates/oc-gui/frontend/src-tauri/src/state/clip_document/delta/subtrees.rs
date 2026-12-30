//! Structural changes to the authored owners and their ordered children.
use super::{INVALID, Result, check_watermark};
use oc_dsl::{
    address::Address,
    authored::*,
    position::Position,
    source_map::SourceLimits,
    units::{ExactDecimal, Rational},
};
use serde::{Deserialize, Serialize};
use std::{collections::HashMap, hash::Hash};

mod rewind;
pub(super) use rewind::RewindPlan;

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
enum ListEdit<T, P = T> {
    Edit {
        len: usize,
        edits: Vec<(usize, P)>,
    },
    Splice {
        len: usize,
        start: usize,
        remove: usize,
        insert: Vec<T>,
    },
    Changes {
        len: usize,
        edits: Vec<(usize, P)>,
        splices: Vec<Splice<T>>,
    },
    Layout {
        len: usize,
        edits: Vec<(usize, P)>,
        runs: Vec<ListRun<T>>,
    },
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
enum ListRun<T> {
    Keep { start: usize, count: usize },
    Insert(Vec<T>),
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Splice<T> {
    start: usize,
    remove: usize,
    insert: Vec<T>,
}

fn list<T: Clone, P>(
    old: &[T],
    new: &[T],
    same: impl Fn(&T, &T) -> bool,
    edit: impl Fn(&T, &T) -> P,
) -> Option<ListEdit<T, P>> {
    if old.len() == new.len() {
        let edits: Vec<_> = old
            .iter()
            .zip(new)
            .enumerate()
            .filter(|(_, (a, b))| !same(a, b))
            .map(|(i, (a, b))| (i, edit(a, b)))
            .collect();
        return (!edits.is_empty()).then_some(ListEdit::Edit {
            len: old.len(),
            edits,
        });
    }
    let start = old.iter().zip(new).take_while(|(a, b)| same(a, b)).count();
    let tail = old[start..]
        .iter()
        .rev()
        .zip(new[start..].iter().rev())
        .take_while(|(a, b)| same(a, b))
        .count();
    Some(ListEdit::Splice {
        len: old.len(),
        start,
        remove: old.len() - start - tail,
        insert: new[start..new.len() - tail].to_vec(),
    })
}

fn items<T: Clone>(old: &[T], new: &[T], same: impl Fn(&T, &T) -> bool) -> Option<ListEdit<T>> {
    list(old, new, same, |_, value| value.clone())
}

fn keyed<T: Clone, K: Eq + Hash, P>(
    old: &[T],
    new: &[T],
    key: impl Fn(&T) -> K,
    same: impl Fn(&T, &T) -> bool,
    edit: impl Fn(&T, &T) -> P,
) -> Option<ListEdit<T, P>> {
    let mut edits = Vec::new();
    let mut prefix = 0;
    for (a, b) in old.iter().zip(new) {
        if key(a) != key(b) {
            break;
        }
        if !same(a, b) {
            edits.push((prefix, edit(a, b)));
        }
        prefix += 1;
    }
    if prefix == old.len() && prefix == new.len() {
        return (!edits.is_empty()).then_some(ListEdit::Edit {
            len: old.len(),
            edits,
        });
    }
    let suffix = old[prefix..]
        .iter()
        .rev()
        .zip(new[prefix..].iter().rev())
        .take_while(|(a, b)| key(a) == key(b))
        .count();
    let (old_end, new_end) = (old.len() - suffix, new.len() - suffix);
    // Identify retained children independently of order, so moving one owner
    // never stores a second copy of the owner or its siblings.
    let mut positions: HashMap<_, _> = (prefix..old_end).map(|i| (key(&old[i]), i)).collect();
    let mut runs = Vec::new();
    if prefix != 0 {
        runs.push(ListRun::Keep {
            start: 0,
            count: prefix,
        });
    }
    for (at, child) in new.iter().enumerate().skip(prefix) {
        let before = if at >= new_end {
            Some(old_end + (at - new_end))
        } else {
            positions.remove(&key(child))
        };
        match before {
            Some(index) => {
                if !same(&old[index], child) {
                    edits.push((index, edit(&old[index], child)));
                }
                match runs.last_mut() {
                    Some(ListRun::Keep { start, count }) if *start + *count == index => *count += 1,
                    _ => runs.push(ListRun::Keep {
                        start: index,
                        count: 1,
                    }),
                }
            }
            None => match runs.last_mut() {
                Some(ListRun::Insert(children)) => children.push(child.clone()),
                _ => runs.push(ListRun::Insert(vec![child.clone()])),
            },
        }
    }
    if edits.is_empty() && prefix + suffix == old.len().min(new.len()) {
        let insert = runs.into_iter().find_map(|run| match run {
            ListRun::Insert(children) => Some(children),
            ListRun::Keep { .. } => None,
        });
        return Some(ListEdit::Splice {
            len: old.len(),
            start: prefix,
            remove: old_end - prefix,
            insert: insert.unwrap_or_default(),
        });
    }
    edits.sort_unstable_by_key(|(index, _)| *index);
    Some(ListEdit::Layout {
        len: old.len(),
        edits,
        runs,
    })
}

fn keyed_items<T: Clone, K: Eq + Hash>(
    old: &[T],
    new: &[T],
    key: impl Fn(&T) -> K,
    same: impl Fn(&T, &T) -> bool,
) -> Option<ListEdit<T>> {
    keyed(old, new, key, same, |_, value| value.clone())
}

fn replace<T>(old: &mut T, new: T) -> Result<()> {
    *old = new;
    Ok(())
}

fn apply_edits<T, P>(
    list: &mut [T],
    edits: Vec<(usize, P)>,
    apply: impl Fn(&mut T, P) -> Result<()>,
) -> Result<()> {
    let mut start = 0;
    for (index, patch) in edits {
        if index < start {
            return Err(INVALID.into());
        }
        apply(list.get_mut(index).ok_or(INVALID)?, patch)?;
        start = index + 1;
    }
    Ok(())
}

fn apply_list<T, P>(
    edit: Option<ListEdit<T, P>>,
    list: &mut Vec<T>,
    apply: impl Fn(&mut T, P) -> Result<()>,
) -> Result<()> {
    match edit {
        None => {}
        Some(ListEdit::Edit { len, edits }) => {
            if len != list.len() {
                return Err(INVALID.into());
            }
            apply_edits(list, edits, apply)?;
        }
        Some(ListEdit::Splice {
            len,
            start,
            remove,
            insert,
        }) => {
            let end = start.checked_add(remove).ok_or(INVALID)?;
            let target = len
                .checked_sub(remove)
                .and_then(|n| n.checked_add(insert.len()))
                .ok_or(INVALID)?;
            if len != list.len() || end > len || target > SourceLimits::default().max_parse_nodes {
                return Err(INVALID.into());
            }
            list.splice(start..end, insert);
        }
        Some(ListEdit::Changes {
            len,
            edits,
            splices,
        }) => {
            if len != list.len() || splices.is_empty() {
                return Err(INVALID.into());
            }
            let mut end = 0;
            let mut last_start = None;
            let mut target = len;
            let mut changed = edits.iter().map(|(index, _)| *index).peekable();
            for splice in &splices {
                if splice.start < end || last_start == Some(splice.start) {
                    return Err(INVALID.into());
                }
                end = splice.start.checked_add(splice.remove).ok_or(INVALID)?;
                while changed.peek().is_some_and(|&index| index < splice.start) {
                    changed.next();
                }
                if end > len || changed.peek().is_some_and(|&index| index < end) {
                    return Err(INVALID.into());
                }
                target = target
                    .checked_sub(splice.remove)
                    .and_then(|size| size.checked_add(splice.insert.len()))
                    .ok_or(INVALID)?;
                last_start = Some(splice.start);
            }
            if target > SourceLimits::default().max_parse_nodes {
                return Err(INVALID.into());
            }
            apply_edits(list, edits, apply)?;
            let mut original = std::mem::take(list).into_iter();
            let mut reordered = Vec::with_capacity(target);
            let mut cursor = 0;
            for splice in splices {
                reordered.extend(original.by_ref().take(splice.start - cursor));
                reordered.extend(splice.insert);
                if splice.remove > 0 {
                    original.nth(splice.remove - 1);
                }
                cursor = splice.start + splice.remove;
            }
            reordered.extend(original);
            *list = reordered;
        }
        Some(ListEdit::Layout { len, edits, runs }) => {
            if len != list.len() {
                return Err(INVALID.into());
            }
            apply_layout(list, edits, runs, apply)?;
        }
    }
    Ok(())
}

fn apply_layout<T, P>(
    list: &mut Vec<T>,
    edits: Vec<(usize, P)>,
    runs: Vec<ListRun<T>>,
    apply: impl Fn(&mut T, P) -> Result<()>,
) -> Result<()> {
    let mut targets = vec![usize::MAX; list.len()];
    let mut length = 0usize;
    for run in &runs {
        match run {
            ListRun::Keep { start, count } => {
                if *count == 0 {
                    return Err(INVALID.into());
                }
                let end = start.checked_add(*count).ok_or(INVALID)?;
                let slots = targets.get_mut(*start..end).ok_or(INVALID)?;
                for (offset, slot) in slots.iter_mut().enumerate() {
                    if *slot != usize::MAX {
                        return Err(INVALID.into());
                    }
                    *slot = length + offset;
                }
                length += count;
            }
            ListRun::Insert(children) => {
                if children.is_empty() {
                    return Err(INVALID.into());
                }
                length += children.len();
            }
        }
        if length > SourceLimits::default().max_parse_nodes {
            return Err(INVALID.into());
        }
    }
    if edits
        .iter()
        .any(|(i, _)| targets.get(*i).is_none_or(|target| *target == usize::MAX))
    {
        return Err(INVALID.into());
    }
    apply_edits(list, edits, apply)?;
    let mut retained = targets.iter().map(|&target| target != usize::MAX);
    list.retain(|_| retained.next().expect("unchanged old length"));
    targets.retain(|&target| target != usize::MAX);
    let mut cursor = 0;
    for run in runs {
        match run {
            ListRun::Keep { count, .. } => cursor += count,
            ListRun::Insert(children) => {
                let end = cursor + children.len();
                targets.extend(cursor..end);
                list.extend(children);
                cursor = end;
            }
        }
    }
    for index in 0..list.len() {
        while targets[index] != index {
            let target = targets[index];
            list.swap(index, target);
            targets.swap(index, target);
        }
    }
    Ok(())
}

pub(crate) fn same_position(a: &Position, b: &Position) -> bool {
    a.same_spelling(b)
}
fn at(a: &Option<Position>, b: &Option<Position>) -> bool {
    match (a, b) {
        (Some(a), Some(b)) => same_position(a, b),
        (None, None) => true,
        _ => false,
    }
}
fn event(a: &InstrumentEvent, b: &InstrumentEvent) -> bool {
    a == b && at(&a.position, &b.position)
}
#[cfg(test)]
thread_local! {
    static POINT_COMPARISONS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[cfg(test)]
pub(super) fn take_point_comparisons() -> usize {
    POINT_COMPARISONS.replace(0)
}

fn point(a: &AutomationPoint, b: &AutomationPoint) -> bool {
    #[cfg(test)]
    POINT_COMPARISONS.set(POINT_COMPARISONS.get() + 1);
    a.id == b.id && a.same_canonical_fields(b)
}
fn same_items<T>(a: &[T], b: &[T], same: impl Fn(&T, &T) -> bool) -> bool {
    a.len() == b.len() && a.iter().zip(b).all(|(a, b)| same(a, b))
}
fn part(a: &InstrumentDefinition, b: &InstrumentDefinition) -> bool {
    a.same_header(b) && same_items(&a.events, &b.events, event)
}
pub(crate) fn same_clip(a: &ClipDefinition, b: &ClipDefinition) -> bool {
    a.same_header(b) && same_clip_content(&a.content, &b.content)
}
fn same_clip_content(a: &ClipContent, b: &ClipContent) -> bool {
    match (a, b) {
        (ClipContent::Instrument(a), ClipContent::Instrument(b)) => {
            a.step == b.step
                && same_items(
                    &a.outputs,
                    &b.outputs,
                    ExplicitOutputConfiguration::same_spelling,
                )
                && same_items(&a.instruments, &b.instruments, part)
        }
        (ClipContent::Automation(a), ClipContent::Automation(b)) => {
            same_automation_header(a, b) && same_items(&a.points, &b.points, point)
        }
        (ClipContent::Sample(a), ClipContent::Sample(b)) => a.same_spelling(b),
        _ => a == b,
    }
}
#[cfg(test)]
thread_local! {
    static INLINE_BODY_COMPARISONS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[cfg(test)]
pub(super) fn take_inline_body_comparisons() -> usize {
    INLINE_BODY_COMPARISONS.replace(0)
}

fn same_inline_clip(a: &Shared<ClipDefinition>, b: &Shared<ClipDefinition>) -> bool {
    if Shared::ptr_eq(a, b) {
        return true;
    }
    #[cfg(test)]
    INLINE_BODY_COMPARISONS.set(INLINE_BODY_COMPARISONS.get() + 1);
    same_clip(a, b)
}

pub(crate) fn same_placement(a: &Placement, b: &Placement) -> bool {
    same_placement_header(a, b)
        && match (&a.content, &b.content) {
            (PlacedContent::Inline(a), PlacedContent::Inline(b)) => same_inline_clip(a, b),
            _ => a.content == b.content,
        }
}
fn track(a: &TrackRow, b: &TrackRow) -> bool {
    a.same_header(b) && same_items(&a.placements, &b.placements, same_placement)
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct RowHeader {
    id: TrackId,
    name: String,
    color: Option<String>,
    muted: bool,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct TrackEdit {
    header: Option<RowHeader>,
    placements: Option<ListEdit<Placement, PlacementEdit>>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
enum DeclarationEdit {
    BusMix {
        index: usize,
        mix: OutputMix,
    },
    Track {
        row: usize,
        edit: TrackEdit,
    },
    Clip {
        index: usize,
        edit: ClipEdit,
    },
    Tracks {
        first: usize,
        second: usize,
        edits: Box<[TrackEdit; 2]>,
        first_source_edits: usize,
    },
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct LocalEdit {
    revision: u64,
    identity_high_water: u64,
    declaration: DeclarationEdit,
}

pub(super) enum EditedDeclaration {
    Bus(usize, Shared<Bus>),
    Track(usize, Shared<TrackRow>),
    Clip(usize, Shared<ClipDefinition>),
    Tracks(usize, usize, [Shared<TrackRow>; 2]),
}

impl EditedDeclaration {
    pub(super) fn owner(&self) -> EditOwner {
        match *self {
            Self::Bus(index, _) => EditOwner::Bus(index),
            Self::Track(row, _) => EditOwner::Track(row),
            Self::Clip(slot, _) => EditOwner::Clip(slot),
            Self::Tracks(first, second, _) => EditOwner::Tracks(first, second),
        }
    }

    pub(super) fn track(&self, row: usize) -> Option<&TrackRow> {
        match self {
            Self::Track(index, track) if *index == row => Some(track),
            Self::Tracks(first, _, [a, _]) if *first == row => Some(a),
            Self::Tracks(_, second, [_, b]) if *second == row => Some(b),
            _ => None,
        }
    }
}

pub(super) struct StagedEdit {
    revision: u64,
    identity_high_water: u64,
    pub(super) declaration: EditedDeclaration,
}

impl StagedEdit {
    pub(super) fn apply(self, project: &mut Project) {
        match self.declaration {
            EditedDeclaration::Bus(index, bus) => project.buses[index] = bus,
            EditedDeclaration::Track(row, track) => project.tracks[row] = track,
            EditedDeclaration::Clip(index, clip) => project.clips[index] = clip,
            EditedDeclaration::Tracks(first, second, [a, b]) => {
                project.tracks[first] = a;
                project.tracks[second] = b;
            }
        }
        project.revision = self.revision;
        project.identity_high_water = self.identity_high_water;
    }
}

impl LocalEdit {
    #[cfg(test)]
    pub(super) fn between(a: &Project, b: &Project, owner: EditOwner) -> Option<Self> {
        Self::between_with_split(a, b, owner, None)
    }

    pub(super) fn between_with_split(
        a: &Project,
        b: &Project,
        owner: EditOwner,
        first_source_edits: Option<usize>,
    ) -> Option<Self> {
        let declaration = match owner {
            EditOwner::Bus(index) => DeclarationEdit::BusMix {
                index,
                mix: b.buses.get(index)?.mix.clone(),
            },
            EditOwner::Track(row) => DeclarationEdit::Track {
                row,
                edit: TrackEdit::between(a.tracks.get(row)?, b.tracks.get(row)?),
            },
            EditOwner::Clip(index) => DeclarationEdit::Clip {
                index,
                edit: ClipEdit::between(a.clips.get(index)?, b.clips.get(index)?),
            },
            EditOwner::Tracks(first, second) if first < second => {
                let edit = |row: usize| {
                    Some(TrackEdit::between(
                        &**a.tracks.get(row)?,
                        &**b.tracks.get(row)?,
                    ))
                };
                DeclarationEdit::Tracks {
                    first,
                    second,
                    edits: Box::new([edit(first)?, edit(second)?]),
                    first_source_edits: first_source_edits?,
                }
            }
            EditOwner::Tracks(..) => return None,
        };
        Some(Self {
            revision: b.revision,
            identity_high_water: b.identity_high_water,
            declaration,
        })
    }

    pub(super) fn owner(&self) -> EditOwner {
        match self.declaration {
            DeclarationEdit::BusMix { index, .. } => EditOwner::Bus(index),
            DeclarationEdit::Track { row, .. } => EditOwner::Track(row),
            DeclarationEdit::Clip { index, .. } => EditOwner::Clip(index),
            DeclarationEdit::Tracks { first, second, .. } => EditOwner::Tracks(first, second),
        }
    }

    pub(super) fn single_placement(&self) -> Option<(usize, usize)> {
        let DeclarationEdit::Track {
            row,
            edit:
                TrackEdit {
                    header: None,
                    placements: Some(ListEdit::Edit { edits, .. }),
                },
        } = &self.declaration
        else {
            return None;
        };
        let [(slot, _)] = edits.as_slice() else {
            return None;
        };
        Some((*row, *slot))
    }

    pub(super) fn first_source_edits(&self) -> Option<usize> {
        match self.declaration {
            DeclarationEdit::Tracks {
                first_source_edits, ..
            } => Some(first_source_edits),
            _ => None,
        }
    }

    pub(super) fn validate_watermark(&self) -> Result<()> {
        check_watermark(self.identity_high_water)
    }

    pub(super) fn stage(self, project: &Project) -> Result<StagedEdit> {
        let track = |row: usize, edit: TrackEdit| {
            let mut track = project.tracks.get(row).ok_or(INVALID)?.clone();
            TrackEdit::apply(track.make_mut(), edit)?;
            Ok::<_, String>(track)
        };
        let declaration = match self.declaration {
            DeclarationEdit::BusMix { index, mix } => {
                let mut bus = project.buses.get(index).ok_or(INVALID)?.clone();
                bus.make_mut().mix = mix;
                EditedDeclaration::Bus(index, bus)
            }
            DeclarationEdit::Track { row, edit } => {
                EditedDeclaration::Track(row, track(row, edit)?)
            }
            DeclarationEdit::Clip { index, edit } => {
                let mut clip = project.clips.get(index).ok_or(INVALID)?.clone();
                ClipEdit::apply(clip.make_mut(), edit)?;
                EditedDeclaration::Clip(index, clip)
            }
            DeclarationEdit::Tracks {
                first,
                second,
                edits,
                ..
            } if first < second => {
                let [a, b] = *edits;
                EditedDeclaration::Tracks(first, second, [track(first, a)?, track(second, b)?])
            }
            DeclarationEdit::Tracks { .. } => return Err(INVALID.into()),
        };
        Ok(StagedEdit {
            revision: self.revision,
            identity_high_water: self.identity_high_water,
            declaration,
        })
    }
}
impl TrackEdit {
    fn between(a: &TrackRow, b: &TrackRow) -> Self {
        let header = (!a.same_header(b)).then(|| RowHeader {
            id: b.id,
            name: b.name.clone(),
            color: b.color.clone(),
            muted: b.muted,
        });
        Self {
            header,
            placements: keyed(
                &a.placements,
                &b.placements,
                |placement| placement.id,
                same_placement,
                PlacementEdit::between,
            ),
        }
    }
    fn apply(row: &mut TrackRow, patch: Self) -> Result<()> {
        if let Some(header) = patch.header {
            row.id = header.id;
            row.name = header.name;
            row.color = header.color;
            row.muted = header.muted;
        }
        apply_list(patch.placements, &mut row.placements, PlacementEdit::apply)
    }
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct PlacementHeader {
    id: PlacementId,
    name: Option<String>,
    pass: ProjectRange,
    offset: Option<ClipOffset>,
    loop_length: Option<PlaybackLength>,
    fades: BoundaryFades,
    trim: Option<Level>,
    take_group: Option<String>,
    take: Option<u32>,
    stereo_offset: Option<ExactDecimal>,
    muted: bool,
}
fn same_placement_header(a: &Placement, b: &Placement) -> bool {
    a.same_metadata_except_pass_and_mute(b) && a.pass.same_spelling(&b.pass) && a.muted == b.muted
}
impl PlacementHeader {
    fn between(a: &Placement, b: &Placement) -> Option<Self> {
        (!same_placement_header(a, b)).then(|| Self {
            id: b.id,
            name: b.name.clone(),
            pass: b.pass.clone(),
            offset: b.offset,
            loop_length: b.loop_length,
            fades: b.fades.clone(),
            trim: b.trim,
            take_group: b.take_group.clone(),
            take: b.take,
            stereo_offset: b.stereo_offset,
            muted: b.muted,
        })
    }
    fn apply(self, target: &mut Placement) {
        target.id = self.id;
        target.name = self.name;
        target.pass = self.pass;
        target.offset = self.offset;
        target.loop_length = self.loop_length;
        target.fades = self.fades;
        target.trim = self.trim;
        target.take_group = self.take_group;
        target.take = self.take;
        target.stereo_offset = self.stereo_offset;
        target.muted = self.muted;
    }
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
enum PlacementBody {
    Replace(PlacedContent),
    Inline(ClipEdit),
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
enum PlacementEdit {
    Replace(Placement),
    Inline(ClipEdit),
    Mute(bool),
    Fields {
        header: Option<PlacementHeader>,
        body: Option<PlacementBody>,
    },
}
impl PlacementEdit {
    fn between(a: &Placement, b: &Placement) -> Self {
        let body = match (&a.content, &b.content) {
            (PlacedContent::Inline(a), PlacedContent::Inline(b)) => {
                (!same_inline_clip(a, b)).then(|| PlacementBody::Inline(ClipEdit::between(a, b)))
            }
            (a, b) => (a != b).then(|| PlacementBody::Replace(b.clone())),
        };
        Self::Fields {
            header: PlacementHeader::between(a, b),
            body,
        }
    }
    fn apply(placement: &mut Placement, patch: Self) -> Result<()> {
        match patch {
            Self::Replace(next) => *placement = next,
            Self::Mute(muted) => placement.muted = muted,
            Self::Inline(edit) => Self::apply_inline(placement, edit)?,
            Self::Fields { header, body } => {
                if let Some(header) = header {
                    header.apply(placement);
                }
                match body {
                    Some(PlacementBody::Inline(edit)) => Self::apply_inline(placement, edit)?,
                    Some(PlacementBody::Replace(next)) => placement.content = next,
                    None => {}
                }
            }
        }
        Ok(())
    }
    fn apply_inline(placement: &mut Placement, edit: ClipEdit) -> Result<()> {
        let PlacedContent::Inline(clip) = &mut placement.content else {
            return Err(INVALID.into());
        };
        ClipEdit::apply(clip.make_mut(), edit)
    }
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct ClipHeader {
    id: ClipId,
    name: String,
    color: Option<String>,
    authored_length: Option<Rational>,
}
impl ClipHeader {
    fn between(a: &ClipDefinition, b: &ClipDefinition) -> Option<Self> {
        (!a.same_header(b)).then(|| Self {
            id: b.id,
            name: b.name.clone(),
            color: b.color.clone(),
            authored_length: b.authored_length,
        })
    }
    fn apply(self, target: &mut ClipDefinition) {
        target.id = self.id;
        target.name = self.name;
        target.color = self.color;
        target.authored_length = self.authored_length;
    }
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct AutomationHeader {
    target: Address,
    receiver: Option<HostedReceiver>,
    value_mapping: Option<oc_dsl::ast::AutomationValueMapping>,
    step: StepMode,
    smoothing: Option<ExactDecimal>,
    hold: bool,
    mode: Option<oc_dsl::ast::LaneMode>,
    lfo: Option<Lfo>,
    amount: Option<Value>,
}
fn same_automation_header(a: &AutomationClip, b: &AutomationClip) -> bool {
    a.target == b.target
        && a.receiver == b.receiver
        && a.value_mapping == b.value_mapping
        && a.step == b.step
        && a.smoothing == b.smoothing
        && a.hold == b.hold
        && a.mode == b.mode
        && a.lfo == b.lfo
        && a.amount == b.amount
}
impl AutomationHeader {
    fn between(a: &AutomationClip, b: &AutomationClip) -> Option<Self> {
        (!same_automation_header(a, b)).then(|| Self {
            target: b.target.clone(),
            receiver: b.receiver.clone(),
            value_mapping: b.value_mapping,
            step: b.step,
            smoothing: b.smoothing,
            hold: b.hold,
            mode: b.mode,
            lfo: b.lfo,
            amount: b.amount.clone(),
        })
    }
    fn apply(self, target: &mut AutomationClip) {
        target.target = self.target;
        target.receiver = self.receiver;
        target.value_mapping = self.value_mapping;
        target.step = self.step;
        target.smoothing = self.smoothing;
        target.hold = self.hold;
        target.mode = self.mode;
        target.lfo = self.lfo;
        target.amount = self.amount;
    }
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
enum ClipEdit {
    Replace(Box<ClipDefinition>),
    Instrument {
        step: StepMode,
        parts: Option<ListEdit<InstrumentDefinition, PartEdit>>,
        outputs: Option<ListEdit<ExplicitOutputConfiguration>>,
    },
    Automation(Option<ListEdit<AutomationPoint>>),
    Fields {
        header: Option<ClipHeader>,
        body: Option<Box<ClipBody>>,
    },
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
enum ClipBody {
    Replace(ClipContent),
    Instrument {
        step: StepMode,
        parts: Option<ListEdit<InstrumentDefinition, PartEdit>>,
        outputs: Option<ListEdit<ExplicitOutputConfiguration>>,
    },
    Automation {
        header: Option<Box<AutomationHeader>>,
        points: Option<ListEdit<AutomationPoint>>,
    },
}

impl ClipEdit {
    fn between(a: &ClipDefinition, b: &ClipDefinition) -> Self {
        let body = match (&a.content, &b.content) {
            (ClipContent::Automation(a), ClipContent::Automation(b)) => {
                let header = AutomationHeader::between(a, b).map(Box::new);
                let points = keyed_items(&a.points, &b.points, |point| point.id, point);
                (header.is_some() || points.is_some())
                    .then_some(ClipBody::Automation { header, points })
            }
            (a, b) if same_clip_content(a, b) => None,
            (ClipContent::Instrument(a), ClipContent::Instrument(b)) => {
                Some(ClipBody::Instrument {
                    step: b.step,
                    parts: keyed(
                        &a.instruments,
                        &b.instruments,
                        |part| part.id,
                        part,
                        PartEdit::between,
                    ),
                    outputs: keyed_items(
                        &a.outputs,
                        &b.outputs,
                        |output| output.id,
                        ExplicitOutputConfiguration::same_spelling,
                    ),
                })
            }
            (_, b) => Some(ClipBody::Replace(b.clone())),
        };
        Self::Fields {
            header: ClipHeader::between(a, b),
            body: body.map(Box::new),
        }
    }
    fn apply(clip: &mut ClipDefinition, patch: Self) -> Result<()> {
        let body = match patch {
            Self::Replace(next) => return replace(clip, *next),
            Self::Instrument {
                step,
                parts,
                outputs,
            } => ClipBody::Instrument {
                step,
                parts,
                outputs,
            },
            Self::Automation(points) => ClipBody::Automation {
                header: None,
                points,
            },
            Self::Fields { header, body } => {
                if let Some(header) = header {
                    header.apply(clip);
                }
                let Some(body) = body else {
                    return Ok(());
                };
                *body
            }
        };
        match body {
            ClipBody::Replace(next) => clip.content = next,
            ClipBody::Instrument {
                step,
                parts,
                outputs,
            } => {
                let ClipContent::Instrument(body) = &mut clip.content else {
                    return Err(INVALID.into());
                };
                body.step = step;
                apply_list(parts, &mut body.instruments, PartEdit::apply)?;
                apply_list(outputs, &mut body.outputs, replace)?;
            }
            ClipBody::Automation { header, points } => {
                let ClipContent::Automation(body) = &mut clip.content else {
                    return Err(INVALID.into());
                };
                if let Some(header) = header {
                    header.apply(body);
                }
                apply_list(points, &mut body.points, replace)?;
            }
        }
        Ok(())
    }
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct PartHeader {
    id: InstrumentId,
    name: String,
    preset: String,
    midi_channel: Option<MidiChannel>,
    transpose: Option<Interval>,
    main_mix: Option<OutputMix>,
}
impl PartHeader {
    fn between(a: &InstrumentDefinition, b: &InstrumentDefinition) -> Option<Self> {
        (!a.same_header(b)).then(|| Self {
            id: b.id,
            name: b.name.clone(),
            preset: b.preset.clone(),
            midi_channel: b.midi_channel,
            transpose: b.transpose,
            main_mix: b.main_mix.clone(),
        })
    }
    fn apply(self, target: &mut InstrumentDefinition) {
        target.id = self.id;
        target.name = self.name;
        target.preset = self.preset;
        target.midi_channel = self.midi_channel;
        target.transpose = self.transpose;
        target.main_mix = self.main_mix;
    }
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
enum PartEdit {
    Replace(Box<InstrumentDefinition>),
    Events(Option<ListEdit<InstrumentEvent>>),
    Fields {
        header: Option<PartHeader>,
        events: Option<ListEdit<InstrumentEvent>>,
    },
}
impl PartEdit {
    fn between(a: &InstrumentDefinition, b: &InstrumentDefinition) -> Self {
        Self::Fields {
            header: PartHeader::between(a, b),
            events: keyed_items(&a.events, &b.events, |event| event.id, event),
        }
    }
    fn apply(part: &mut InstrumentDefinition, patch: Self) -> Result<()> {
        let events = match patch {
            Self::Replace(next) => return replace(part, *next),
            Self::Events(events) => events,
            Self::Fields { header, events } => {
                if let Some(header) = header {
                    header.apply(part);
                }
                events
            }
        };
        apply_list(events, &mut part.events, replace)
    }
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct ValueEdit<T> {
    value: T,
}
fn field<T: Clone>(old: &T, new: &T, same: impl Fn(&T, &T) -> bool) -> Option<ValueEdit<T>> {
    (!same(old, new)).then(|| ValueEdit { value: new.clone() })
}
fn apply_field<T>(field: Option<ValueEdit<T>>, target: &mut T) {
    if let Some(field) = field {
        *target = field.value;
    }
}

#[derive(Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct ProjectEdit {
    revision: u64,
    identity_high_water: u64,
    version: Option<ValueEdit<Option<String>>>,
    name: Option<ValueEdit<Option<String>>>,
    clock: Option<ValueEdit<ProjectClockSpec>>,
    export: Option<ValueEdit<Option<oc_dsl::ast::ExportSettings>>>,
    sections: Option<ListEdit<Section>>,
    markers: Option<ListEdit<Marker>>,
    clips: Option<ListEdit<Shared<ClipDefinition>, ClipEdit>>,
    tracks: Option<ListEdit<Shared<TrackRow>, TrackEdit>>,
    groups: Option<ListEdit<PlacementGroup>>,
    presets: Option<ListEdit<Shared<PresetDefinition>>>,
    buses: Option<ListEdit<Shared<Bus>>>,
    master: Option<ValueEdit<Option<Master>>>,
    controls: Option<ValueEdit<ControlDefinitions>>,
    lengths: Option<ValueEdit<LengthSpellings>>,
}

// Read changed declarations directly, before the two deltas are compressed.
// A Keep run or a change to notes, a track or a bus has no new sample path.
pub(super) trait SampleChanges {
    fn visit_samples(&self, visit: &mut dyn FnMut(&str));
}

fn sample(content: &ClipContent, visit: &mut dyn FnMut(&str)) {
    if let ClipContent::Sample(s) = content {
        visit(&s.sample);
    }
}

impl SampleChanges for ClipEdit {
    fn visit_samples(&self, visit: &mut dyn FnMut(&str)) {
        match self {
            Self::Replace(c) => sample(&c.content, visit),
            Self::Fields { body, .. } => {
                if let Some(ClipBody::Replace(content)) = body.as_deref() {
                    sample(content, visit);
                }
            }
            Self::Instrument { .. } | Self::Automation(_) => {}
        }
    }
}

impl SampleChanges for LocalEdit {
    fn visit_samples(&self, visit: &mut dyn FnMut(&str)) {
        if let DeclarationEdit::Clip { edit, .. } = &self.declaration {
            edit.visit_samples(visit);
        }
    }
}

impl SampleChanges for Shared<PresetDefinition> {
    fn visit_samples(&self, visit: &mut dyn FnMut(&str)) {
        oc_dsl::media::visit_preset_samples(self, visit);
    }
}

impl SampleChanges for Shared<ClipDefinition> {
    fn visit_samples(&self, visit: &mut dyn FnMut(&str)) {
        sample(&self.content, visit);
    }
}

impl<T: SampleChanges, P: SampleChanges> SampleChanges for ListEdit<T, P> {
    fn visit_samples(&self, visit: &mut dyn FnMut(&str)) {
        if let Self::Edit { edits, .. } | Self::Changes { edits, .. } | Self::Layout { edits, .. } =
            self
        {
            for (_, edit) in edits {
                edit.visit_samples(visit);
            }
        }
        let mut inserted = |items: &[T]| {
            for item in items {
                item.visit_samples(visit);
            }
        };
        match self {
            Self::Edit { .. } => {}
            Self::Splice { insert, .. } => inserted(insert),
            Self::Changes { splices, .. } => {
                for splice in splices {
                    inserted(&splice.insert);
                }
            }
            Self::Layout { runs, .. } => {
                for run in runs {
                    if let ListRun::Insert(items) = run {
                        inserted(items);
                    }
                }
            }
        }
    }
}

impl SampleChanges for ProjectEdit {
    fn visit_samples(&self, visit: &mut dyn FnMut(&str)) {
        if let Some(clips) = &self.clips {
            clips.visit_samples(visit);
        }
        if let Some(presets) = &self.presets {
            presets.visit_samples(visit);
        }
    }
}

impl ProjectEdit {
    pub(super) fn between_isolation(
        a: &Project,
        b: &Project,
        row: usize,
        first: usize,
    ) -> Option<Self> {
        let old = a.clips.get(first..)?;
        let new = b.clips.get(first..)?;
        if !(old.is_empty() ^ new.is_empty())
            || old.len().max(new.len()) > 2
            || a.tracks.len() != b.tracks.len()
            || a.length_spellings != b.length_spellings
        {
            return None;
        }
        let track = TrackEdit::between(a.tracks.get(row)?, b.tracks.get(row)?);
        if track.header.is_some() || track.placements.is_none() {
            return None;
        }
        Some(Self {
            revision: b.revision,
            identity_high_water: b.identity_high_water,
            tracks: Some(ListEdit::Edit {
                len: a.tracks.len(),
                edits: vec![(row, track)],
            }),
            clips: Some(ListEdit::Splice {
                len: a.clips.len(),
                start: first,
                remove: old.len(),
                insert: new.to_vec(),
            }),
            ..Self::default()
        })
    }

    pub(super) fn isolation_shape(
        &self,
        row: usize,
        first: usize,
        before: usize,
        after: usize,
    ) -> bool {
        if self.version.is_some()
            || self.name.is_some()
            || self.clock.is_some()
            || self.export.is_some()
            || self.sections.is_some()
            || self.markers.is_some()
            || self.groups.is_some()
            || self.presets.is_some()
            || self.buses.is_some()
            || self.master.is_some()
            || self.controls.is_some()
            || self.lengths.is_some()
        {
            return false;
        }
        let Some(ListEdit::Edit { edits, .. }) = &self.tracks else {
            return false;
        };
        let [(at, edit)] = edits.as_slice() else {
            return false;
        };
        if *at != row || edit.header.is_some() || edit.placements.is_none() {
            return false;
        }
        matches!(&self.clips, Some(ListEdit::Splice { len, start, remove, insert })
            if *start == first && *len == first.saturating_add(before)
                && *remove == before && insert.len() == after)
    }

    pub(super) fn between(a: &Project, b: &Project) -> Self {
        Self {
            revision: b.revision,
            identity_high_water: b.identity_high_water,
            version: field(&a.version, &b.version, PartialEq::eq),
            name: field(&a.name, &b.name, PartialEq::eq),
            clock: field(&a.clock, &b.clock, |a, b| {
                a == b
                    && a.tempo_map
                        .iter()
                        .zip(&b.tempo_map)
                        .all(|(a, b)| same_position(&a.position, &b.position))
                    && a.time_sig_map
                        .iter()
                        .zip(&b.time_sig_map)
                        .all(|(a, b)| same_position(&a.position, &b.position))
                    && a.key_map
                        .iter()
                        .zip(&b.key_map)
                        .all(|(a, b)| same_position(&a.position, &b.position))
            }),
            export: field(&a.export, &b.export, PartialEq::eq),
            sections: items(&a.sections, &b.sections, |a, b| {
                a == b && a.pass.same_spelling(&b.pass)
            }),
            markers: items(&a.markers, &b.markers, |a, b| {
                a == b && same_position(&a.position, &b.position)
            }),
            clips: keyed(
                &a.clips,
                &b.clips,
                |clip| clip.id,
                |a, b| Shared::ptr_eq(a, b) || same_clip(a, b),
                |a, b| ClipEdit::between(a, b),
            ),
            tracks: keyed(
                &a.tracks,
                &b.tracks,
                |track| track.id,
                |a, b| Shared::ptr_eq(a, b) || track(a, b),
                |a, b| TrackEdit::between(a, b),
            ),
            groups: keyed_items(
                &a.placement_groups,
                &b.placement_groups,
                |group| group.id,
                PartialEq::eq,
            ),
            presets: keyed_items(&a.presets, &b.presets, |preset| preset.id, PartialEq::eq),
            buses: keyed_items(&a.buses, &b.buses, |bus| bus.id, PartialEq::eq),
            master: field(&a.master, &b.master, PartialEq::eq),
            controls: field(&a.controls, &b.controls, PartialEq::eq),
            lengths: field(&a.length_spellings, &b.length_spellings, PartialEq::eq),
        }
    }
    pub(super) fn validate_watermark(&self) -> Result<()> {
        check_watermark(self.identity_high_water)
    }

    pub(super) fn apply(self, project: &mut Project) -> Result<()> {
        project.revision = self.revision;
        project.identity_high_water = self.identity_high_water;
        apply_field(self.version, &mut project.version);
        apply_field(self.name, &mut project.name);
        apply_field(self.clock, &mut project.clock);
        apply_field(self.export, &mut project.export);
        apply_list(self.sections, &mut project.sections, replace)?;
        apply_list(self.markers, &mut project.markers, replace)?;
        apply_list(self.clips, &mut project.clips, |clip, edit| {
            ClipEdit::apply(clip.make_mut(), edit)
        })?;
        apply_list(self.tracks, &mut project.tracks, |row, edit| {
            TrackEdit::apply(row.make_mut(), edit)
        })?;
        apply_list(self.groups, &mut project.placement_groups, replace)?;
        apply_list(self.presets, &mut project.presets, replace)?;
        apply_list(self.buses, &mut project.buses, replace)?;
        apply_field(self.master, &mut project.master);
        apply_field(self.controls, &mut project.controls);
        apply_field(self.lengths, &mut project.length_spellings);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_moved_owner_retains_its_payload_and_every_other_owner() {
        let old: Vec<_> = (0..64)
            .map(|id| (id, "large unrelated subtree".repeat(512)))
            .collect();
        let mut new = old.clone();
        new.rotate_right(1);
        for (before, after) in [(&old, &new), (&new, &old)] {
            let edit = keyed_items(before, after, |item| item.0, PartialEq::eq);
            let bytes = serde_json::to_vec(&edit).unwrap();
            assert!(bytes.len() < 160, "{} bytes for a single move", bytes.len());
            let mut restored = before.clone();
            apply_list(
                serde_json::from_slice(&bytes).unwrap(),
                &mut restored,
                replace,
            )
            .unwrap();
            assert_eq!(&restored, after);
        }
    }

    #[test]
    fn a_layout_combines_moves_insertions_removals_and_field_edits() {
        let old = vec![
            (0, "prefix"),
            (1, "one"),
            (2, "two"),
            (3, "three"),
            (4, "four"),
            (6, "suffix"),
        ];
        let new = vec![
            (0, "edited prefix"),
            (4, "four"),
            (1, "updated"),
            (5, "new"),
            (2, "two"),
            (6, "suffix"),
        ];
        for (before, after) in [(&old, &new), (&new, &old)] {
            let edit = keyed_items(before, after, |item| item.0, PartialEq::eq);
            let mut restored = before.clone();
            apply_list(edit, &mut restored, replace).unwrap();
            assert_eq!(&restored, after);
        }
    }

    #[test]
    fn a_layout_refuses_overlapping_references_before_moving_children() {
        let mut children = vec![1, 2, 3];
        let edit = ListEdit::Layout {
            len: 3,
            edits: vec![(0, 4)],
            runs: vec![
                ListRun::Keep { start: 0, count: 2 },
                ListRun::Keep { start: 1, count: 2 },
            ],
        };
        assert!(apply_list(Some(edit), &mut children, replace).is_err());
        assert_eq!(children, [1, 2, 3]);
    }
}
