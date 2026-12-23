//! Preserve editor identities across a source reparse using semantic handles.
mod local;
mod references;
mod visit;

use super::*;
pub(super) use local::unique_tracks;
pub use local::{reconcile_local, reconcile_local_checked};
use std::collections::HashMap;
use visit::{for_each_clip_id, for_each_clip_ref, for_each_id, for_each_ref};

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum IdentityError {
    #[error(
        "Cannot preserve identity of ambiguous {owner} at index {index}; label duplicate effects or edit the specific target path"
    )]
    Ambiguous { owner: &'static str, index: usize },
    #[error("This source edit would retarget an unchanged {owner} reference")]
    ReferenceRebound { owner: &'static str },
    #[error("Invalid document identity: {0}")]
    InvalidSession(&'static str),
}

/// Typed declaration identities established by a checked source splice.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IdentityAnchor {
    Clip(ClipId, ClipId),
    Track(TrackId, TrackId),
    Placement(PlacementId, PlacementId),
    Instrument(InstrumentId, InstrumentId),
    Preset(PresetId, PresetId),
    Bus(BusId, BusId),
    Effect(EffectId, EffectId),
}

impl IdentityAnchor {
    fn pair(self) -> (u64, u64) {
        match self {
            Self::Clip(old, new) => (old.0, new.0),
            Self::Track(old, new) => (old.0, new.0),
            Self::Placement(old, new) => (old.0, new.0),
            Self::Instrument(old, new) => (old.0, new.0),
            Self::Preset(old, new) => (old.0, new.0),
            Self::Bus(old, new) => (old.0, new.0),
            Self::Effect(old, new) => (old.0, new.0),
        }
    }

    fn identifies(self, project: &Project, id: u64) -> bool {
        match self {
            Self::Clip(..) => project.definitions().any(|clip| clip.id.0 == id),
            Self::Track(..) => project.tracks.iter().any(|track| track.id.0 == id),
            Self::Placement(..) => project
                .tracks
                .iter()
                .flat_map(|track| &track.placements)
                .any(|placement| placement.id.0 == id),
            Self::Instrument(..) => project.definitions().any(|clip| match &clip.content {
                ClipContent::Instrument(content) => {
                    content.instruments.iter().any(|part| part.id.0 == id)
                }
                _ => false,
            }),
            Self::Preset(..) => project.presets.iter().any(|preset| preset.id.0 == id),
            Self::Bus(..) => project.buses.iter().any(|bus| bus.id.0 == id),
            Self::Effect(..) => project
                .presets
                .iter()
                .flat_map(|preset| &preset.effects)
                .flat_map(|group| &group.chain)
                .chain(project.buses.iter().flat_map(|bus| &bus.effects))
                .chain(project.master.iter().flat_map(|master| &master.effects))
                .any(|effect| effect.id.0 == id),
        }
    }
}

pub(super) fn is_zero(value: &u64) -> bool {
    *value == 0
}

/// Match a fresh parse to a checked session snapshot and assign new identities
/// above the allocation history of both snapshots.
pub fn reconcile(previous: &Project, parsed: &Project) -> Result<Project, IdentityError> {
    reconcile_with_anchor(previous, parsed, None)
}

/// Preserve the pair established by a scoped editor before matching its children.
pub fn reconcile_with_anchor(
    previous: &Project,
    parsed: &Project,
    anchor: Option<IdentityAnchor>,
) -> Result<Project, IdentityError> {
    let parsed_max = parsed
        .checked_last_id()
        .map_err(IdentityError::InvalidSession)?;
    reconcile_at(previous, parsed, anchor, parsed_max).map(|(checked, _)| checked.into_project())
}

impl OwnedEditSession {
    /// Use the dense count of a cold parse to allocate live identities.
    /// Recycled reader slots never reserve permanent editor identities.
    pub fn reconcile_with_anchor(
        &self,
        previous: &Project,
        anchor: Option<IdentityAnchor>,
    ) -> Result<Project, IdentityError> {
        self.reconcile_checked_with_anchor(previous, anchor)
            .map(|(checked, _)| checked.into_project())
    }

    /// Keep the reconciled identity walk and the canonical text used to
    /// verify that allocating identities preserves the source semantics.
    pub fn reconcile_checked_with_anchor(
        &self,
        previous: &Project,
        anchor: Option<IdentityAnchor>,
    ) -> Result<(lowering::Checked, String), IdentityError> {
        self.project()
            .check_session()
            .map_err(IdentityError::InvalidSession)?;
        reconcile_at(previous, self.project(), anchor, self.object_count() as u64)
    }
}

pub(super) fn reindex_clip(
    clip: &mut ClipDefinition,
    map: impl Fn(u64) -> Option<u64>,
) -> Option<()> {
    let mut valid = true;
    let mut apply = |id: &mut u64| match map(*id) {
        Some(next) => *id = next,
        None => valid = false,
    };
    for_each_clip_id(clip, &mut apply);
    for_each_clip_ref(clip, &mut apply);
    valid.then_some(())
}

fn reconcile_at(
    previous: &Project,
    parsed: &Project,
    anchor: Option<IdentityAnchor>,
    parsed_max: u64,
) -> Result<(lowering::Checked, String), IdentityError> {
    let mut high_water = previous
        .checked_last_id()
        .map_err(IdentityError::InvalidSession)?
        .max(parsed_max);
    let pair = anchor.map(IdentityAnchor::pair);
    if let (Some(anchor), Some((old, new))) = (anchor, pair)
        && (!anchor.identifies(previous, old) || !anchor.identifies(parsed, new))
    {
        return Err(IdentityError::InvalidSession(
            "the source splice identifies a different owner kind",
        ));
    }
    let mut ids = IdMap {
        ids: HashMap::new(),
        anchor: pair,
    };
    ids.project(previous, parsed)?;
    if let Some((old, new)) = ids.anchor
        && ids.ids.get(&new) != Some(&old)
    {
        return Err(IdentityError::InvalidSession(
            "the source splice no longer identifies its owner",
        ));
    }

    let mut next = parsed.clone();
    ids.allocate(&mut high_water, |visit| for_each_id(&mut next, visit))?;
    for_each_ref(&mut next, &mut |id| {
        if let Some(final_id) = ids.ids.get(id) {
            *id = *final_id;
        }
    });
    next.identity_high_water = high_water;
    let last_id = next.walk_ids().map_err(IdentityError::InvalidSession)?;
    let canonical = serialize(&next);
    if canonical != serialize(parsed) {
        return Err(IdentityError::InvalidSession(
            "identity map changed source semantics",
        ));
    }
    references::check(previous, &next)?;
    Ok((lowering::Checked::from_walk(next, last_id), canonical))
}

struct IdMap {
    ids: HashMap<u64, u64>,
    anchor: Option<(u64, u64)>,
}

impl IdMap {
    fn keep(&mut self, old: u64, new: u64) {
        self.ids.insert(new, old);
    }

    fn allocate(
        &mut self,
        high_water: &mut u64,
        visit: impl FnOnce(&mut dyn FnMut(&mut u64)),
    ) -> Result<(), IdentityError> {
        let mut overflow = false;
        visit(&mut |id| {
            let final_id = self.ids.entry(*id).or_insert_with(|| {
                if let Some(next) = high_water.checked_add(1) {
                    *high_water = next;
                    next
                } else {
                    overflow = true;
                    0
                }
            });
            *id = *final_id;
        });
        if overflow {
            return Err(IdentityError::InvalidSession("identity overflow"));
        }
        Ok(())
    }

    fn project(&mut self, old: &Project, new: &Project) -> Result<(), IdentityError> {
        for (old, new) in named_pairs(
            &old.clips,
            &new.clips,
            self.anchor,
            |clip| &clip.name,
            |clip| clip.id.0,
        ) {
            self.clip(old, new)?;
        }
        self.named_placements(
            old.tracks.iter().flat_map(|row| &row.placements),
            new.tracks.iter().flat_map(|row| &row.placements),
        )?;
        for (old, new) in named_pairs(
            &old.tracks,
            &new.tracks,
            self.anchor,
            |row| &row.name,
            |row| row.id.0,
        ) {
            self.track(old, new)?;
        }
        for (old, new) in by_name(&old.placement_groups, &new.placement_groups, |group| {
            &group.name
        }) {
            self.keep(old.id.0, new.id.0);
        }
        for (old, new) in named_pairs(
            &old.presets,
            &new.presets,
            self.anchor,
            |preset| &preset.name,
            |preset| preset.id.0,
        ) {
            self.keep(old.id.0, new.id.0);
            let chains: HashMap<_, _> = old
                .effects
                .iter()
                .map(|group| (&group.selector, &group.chain))
                .collect();
            for group in &new.effects {
                if let Some(old) = chains.get(&group.selector) {
                    self.effects(old, &group.chain, "preset effect")?;
                }
            }
        }
        for (old, new) in named_pairs(
            &old.buses,
            &new.buses,
            self.anchor,
            |bus| &bus.name,
            |bus| bus.id.0,
        ) {
            self.keep(old.id.0, new.id.0);
            self.effects(&old.effects, &new.effects, "bus effect")?;
        }
        if let (Some(old), Some(new)) = (&old.master, &new.master) {
            self.effects(&old.effects, &new.effects, "master effect")?;
        }
        Ok(())
    }

    fn named_placements<'a>(
        &mut self,
        old: impl Iterator<Item = &'a Placement> + Clone,
        new: impl Iterator<Item = &'a Placement> + Clone,
    ) -> Result<(), IdentityError> {
        if let Some((old_id, new_id)) = self.anchor
            && let Some(old) = old.clone().find(|placement| placement.id.0 == old_id)
            && let Some(new) = new.clone().find(|placement| placement.id.0 == new_id)
        {
            self.placement(old, new)?;
        }
        let old_named: HashMap<_, _> = old
            .filter(|p| self.anchor.is_none_or(|(old, _)| p.id.0 != old))
            .filter_map(|p| p.name.as_deref().map(|name| (name, p)))
            .collect();
        for new in new {
            if self.anchor.is_none_or(|(_, parsed)| new.id.0 != parsed)
                && let Some(old) = new.name.as_deref().and_then(|name| old_named.get(name))
            {
                self.placement(old, new)?;
            }
        }
        Ok(())
    }

    fn track(&mut self, old: &TrackRow, new: &TrackRow) -> Result<(), IdentityError> {
        self.keep(old.id.0, new.id.0);
        let first: Vec<_> = old
            .placements
            .iter()
            .filter(|p| p.name.is_none() && self.anchor.is_none_or(|(old, _)| p.id.0 != old))
            .collect();
        let second: Vec<_> = new
            .placements
            .iter()
            .filter(|p| p.name.is_none() && self.anchor.is_none_or(|(_, new)| p.id.0 != new))
            .collect();
        let mut matched = Matches::new(&first, &second);
        matched.handles(|p| match &p.content {
            PlacedContent::Inline(clip) => Some(clip.name.clone()),
            PlacedContent::Shared(_) => None,
        });
        matched.content_best_effort(|p| key(&placement_key(p)));
        matched.local_pair_if_unique();
        for (old, new) in matched.pairs() {
            self.placement(old, new)?;
        }
        Ok(())
    }

    fn placement(&mut self, old: &Placement, new: &Placement) -> Result<(), IdentityError> {
        self.keep(old.id.0, new.id.0);
        if let (PlacedContent::Inline(old), PlacedContent::Inline(new)) =
            (&old.content, &new.content)
            && (old.name == new.name || self.anchor == Some((old.id.0, new.id.0)))
        {
            self.clip(old, new)?;
        }
        Ok(())
    }

    fn clip(&mut self, old: &ClipDefinition, new: &ClipDefinition) -> Result<(), IdentityError> {
        self.keep(old.id.0, new.id.0);
        match (&old.content, &new.content) {
            (ClipContent::Instrument(old), ClipContent::Instrument(new)) => {
                for (old, new) in named_pairs(
                    &old.instruments,
                    &new.instruments,
                    self.anchor,
                    |part| &part.name,
                    |part| part.id.0,
                ) {
                    self.keep(old.id.0, new.id.0);
                    let mut matched = Matches::new(&old.events, &new.events);
                    matched.handles(|event| event.position.as_ref().and_then(key));
                    matched.content_best_effort(|event| {
                        let mut event = event.clone();
                        event.id = EventId(0);
                        key(&event)
                    });
                    matched.local_pair_if_unique();
                    for (old, new) in matched.pairs() {
                        self.keep(old.id.0, new.id.0);
                    }
                }
                let outputs: HashMap<_, _> = old
                    .outputs
                    .iter()
                    .map(|output| ((output.instrument.0, &output.selector), output.id))
                    .collect();
                for output in &new.outputs {
                    if let Some(&instrument) = self.ids.get(&output.instrument.0)
                        && let Some(old) = outputs.get(&(instrument, &output.selector))
                    {
                        self.keep(old.0, output.id.0);
                    }
                }
            }
            (ClipContent::Automation(old), ClipContent::Automation(new)) => {
                let mut matched = Matches::new(&old.points, &new.points);
                matched.handles(|point| point.position.as_ref().and_then(key));
                matched.content_best_effort(|point| {
                    let mut point = point.clone();
                    point.id = PointId(0);
                    key(&point)
                });
                matched.local_pair_if_unique();
                for (old, new) in matched.pairs() {
                    self.keep(old.id.0, new.id.0);
                }
            }
            _ => {}
        }
        Ok(())
    }

    fn effects(
        &mut self,
        old: &[Effect],
        new: &[Effect],
        owner: &'static str,
    ) -> Result<(), IdentityError> {
        let mut matched = Matches::new(old, new);
        if let Some((old_id, new_id)) = self.anchor
            && let Some(old) = old.iter().position(|effect| effect.id.0 == old_id)
            && let Some(new) = new.iter().position(|effect| effect.id.0 == new_id)
        {
            matched.pair(old, new);
        }
        matched.handles(|effect| effect.label.clone());
        matched.content(owner, |effect| {
            let mut effect = effect.clone();
            effect.id = EffectId(0);
            key(&effect)
        })?;
        // Pair a remaining unique compatible device kind within this chain
        // when unambiguous, so inserting a new effect alongside editing an
        // existing unnamed effect preserves the existing handle while duplicate
        // kinds still fail in `local_pair`.
        matched.handles(|effect| key(&effect.device));
        matched.local_pair(owner)?;
        for (old, new) in matched.pairs() {
            self.keep(old.id.0, new.id.0);
        }
        Ok(())
    }
}

fn key(value: &impl Serialize) -> Option<String> {
    serde_json::to_string(value).ok()
}

fn placement_key(placement: &Placement) -> Placement {
    let mut normalized = placement.clone();
    normalized.id = PlacementId(0);
    match &mut normalized.content {
        PlacedContent::Shared(reference) => reference.id = None,
        PlacedContent::Inline(clip) => {
            let mut ids = HashMap::new();
            let mut next = 0;
            let clip = clip.make_mut();
            for_each_clip_id(clip, &mut |id| {
                next += 1;
                ids.insert(*id, next);
                *id = next;
            });
            for_each_clip_ref(clip, &mut |id| *id = ids[id]);
        }
    }
    normalized
}

fn by_name<'a, T>(
    old: &'a [T],
    new: &'a [T],
    name: impl Fn(&T) -> &String + 'a,
) -> impl Iterator<Item = (&'a T, &'a T)> {
    let old: HashMap<_, _> = old.iter().map(|item| (name(item), item)).collect();
    new.iter()
        .filter_map(move |item| old.get(name(item)).map(|&old| (old, item)))
}

fn named_pairs<'a, T>(
    old: &'a [T],
    new: &'a [T],
    anchor: Option<(u64, u64)>,
    name: impl Fn(&T) -> &String + 'a,
    id: impl Fn(&T) -> u64 + 'a,
) -> impl Iterator<Item = (&'a T, &'a T)> {
    let anchored = anchor.and_then(|(old_id, new_id)| {
        old.iter()
            .find(|item| id(item) == old_id)
            .zip(new.iter().find(|item| id(item) == new_id))
    });
    let old: HashMap<_, _> = old
        .iter()
        .filter(|item| anchored.is_none_or(|(old, _)| id(item) != id(old)))
        .map(|item| (name(item), item))
        .collect();
    anchored.into_iter().chain(
        new.iter()
            .filter(move |item| anchored.is_none_or(|(_, new)| id(item) != id(new)))
            .filter_map(move |item| old.get(name(item)).map(|&old| (old, item))),
    )
}

struct Matches<'a, T> {
    old: &'a [T],
    new: &'a [T],
    old_used: Vec<bool>,
    new_used: Vec<bool>,
    pairs: Vec<(usize, usize)>,
}

impl<'a, T> Matches<'a, T> {
    fn new(old: &'a [T], new: &'a [T]) -> Self {
        Self {
            old,
            new,
            old_used: vec![false; old.len()],
            new_used: vec![false; new.len()],
            pairs: Vec::new(),
        }
    }

    fn pair(&mut self, old: usize, new: usize) {
        self.old_used[old] = true;
        self.new_used[new] = true;
        self.pairs.push((old, new));
    }

    fn handles(&mut self, key: impl Fn(&T) -> Option<String>) {
        let old = keyed(self.old, &self.old_used, &key);
        for (key, indices) in keyed(self.new, &self.new_used, &key) {
            if let ([new], Some([old])) = (indices.as_slice(), old.get(&key).map(Vec::as_slice)) {
                self.pair(*old, *new);
            }
        }
    }

    fn content(
        &mut self,
        owner: &'static str,
        key: impl Fn(&T) -> Option<String>,
    ) -> Result<(), IdentityError> {
        let old = keyed(self.old, &self.old_used, &key);
        for (key, new) in keyed(self.new, &self.new_used, &key) {
            let Some(old) = old.get(&key) else { continue };
            if old.len() != new.len() {
                return Err(IdentityError::Ambiguous {
                    owner,
                    index: old[0],
                });
            }
            for (&old, new) in old.iter().zip(new) {
                self.pair(old, new);
            }
        }
        Ok(())
    }

    /// Pair equal-content items in source order without failing when items are
    /// added or removed; unpaired new items allocate fresh monotonic IDs.
    fn content_best_effort(&mut self, key: impl Fn(&T) -> Option<String>) {
        let old = keyed(self.old, &self.old_used, &key);
        for (key, new) in keyed(self.new, &self.new_used, &key) {
            let Some(old) = old.get(&key) else { continue };
            for (&old, new) in old.iter().zip(new) {
                self.pair(old, new);
            }
        }
    }

    /// Pair the sole remaining unmatched old/new item if unambiguous; leave
    /// multiple unmatched items unpaired so they receive fresh IDs.
    fn local_pair_if_unique(&mut self) {
        let mut old = self.old_used.iter().enumerate().filter(|(_, used)| !**used);
        let mut new = self.new_used.iter().enumerate().filter(|(_, used)| !**used);
        if let (Some((first, _)), Some((second, _))) = (old.next(), new.next())
            && old.next().is_none()
            && new.next().is_none()
        {
            self.pair(first, second);
        }
    }

    fn local_pair(&mut self, owner: &'static str) -> Result<(), IdentityError> {
        let mut old = self.old_used.iter().enumerate().filter(|(_, used)| !**used);
        let mut new = self.new_used.iter().enumerate().filter(|(_, used)| !**used);
        if let (Some((first, _)), Some((second, _))) = (old.next(), new.next()) {
            if old.next().is_some() || new.next().is_some() {
                return Err(IdentityError::Ambiguous {
                    owner,
                    index: first,
                });
            }
            self.pair(first, second);
        }
        Ok(())
    }

    fn pairs(self) -> impl Iterator<Item = (&'a T, &'a T)> {
        self.pairs
            .into_iter()
            .map(move |(old, new)| (&self.old[old], &self.new[new]))
    }
}

fn keyed<T>(
    items: &[T],
    used: &[bool],
    key: &impl Fn(&T) -> Option<String>,
) -> std::collections::BTreeMap<String, Vec<usize>> {
    let mut result = std::collections::BTreeMap::<_, Vec<_>>::new();
    for (index, item) in items.iter().enumerate() {
        if !used[index]
            && let Some(key) = key(item)
        {
            result.entry(key).or_default().push(index);
        }
    }
    result
}
