//! Inline and shared clip declarations and the placements that use them.

use oc_dsl::authored::{self, ClipContent, OutputSelector, PlacedContent, Project, TrackRow};
use oc_dsl::authored::{
    InstrumentId,
    preview::{
        IncomingSourceSlot, IncomingTarget, MAX_PREVIEW_ITEMS, Node, PreviewError, RouteRef,
        visit_incoming,
    },
};
use std::{
    collections::{BTreeMap, BTreeSet, HashMap, VecDeque},
    sync::{Arc, Mutex, OnceLock},
};

#[derive(Debug, Default)]
pub(crate) struct Cache {
    pub(super) targets: OnceLock<TargetIndex>,
    incoming: Mutex<VecDeque<RoutePage>>,
}

type Inputs = Arc<[(IncomingSourceSlot, RouteRef)]>;

#[derive(Debug)]
struct RoutePage {
    receiver: (Node, Option<InstrumentId>),
    facts: (u32, u64),
    inputs: Inputs,
}

impl Cache {
    /// Keep a small set of receiver views on this document. Their coordinates
    /// borrow the source on each page; names and route text remain on the owner.
    pub(crate) fn incoming(
        &self,
        project: &Project,
        facts: &super::RouteFactsRead,
        receiver: IncomingTarget<'_>,
    ) -> Result<Inputs, PreviewError> {
        let mut pages = self
            .incoming
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let key = receiver.key();
        let epoch = facts.read_epoch();
        if let Some(index) = pages
            .iter()
            .position(|page| page.receiver == key && page.facts == epoch)
        {
            let page = pages.remove(index).unwrap();
            let inputs = Arc::clone(&page.inputs);
            pages.push_back(page);
            return Ok(inputs);
        }
        #[cfg(test)]
        ROUTE_WALKS.set(ROUTE_WALKS.get() + 1);
        let mut inputs = Vec::new();
        visit_incoming(project, facts.capabilities(), receiver, |source, route| {
            inputs.push((source, route));
        })?;
        let inputs: Inputs = inputs.into();
        let mut count = pages.iter().map(|page| page.inputs.len()).sum::<usize>();
        while pages.len() >= 2 || count + inputs.len() > MAX_PREVIEW_ITEMS {
            count -= pages.pop_front().unwrap().inputs.len();
        }
        pages.push_back(RoutePage {
            receiver: key,
            facts: epoch,
            inputs: Arc::clone(&inputs),
        });
        Ok(inputs)
    }
}

#[cfg(test)]
thread_local! {
    pub(crate) static INDEX_BUILDS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    pub(crate) static CLIP_USE_SCANS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    pub(crate) static DETAIL_WALKS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    pub(crate) static BEFORE_INDEX_BUILD: std::cell::Cell<Option<Box<dyn FnOnce()>>> = const { std::cell::Cell::new(None) };
    pub(crate) static ROUTE_WALKS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

pub(crate) struct Count {
    pub(crate) owner: usize,
    selected: Option<usize>,
}

impl From<usize> for Count {
    fn from(owner: usize) -> Self {
        Self {
            owner,
            selected: Some(owner),
        }
    }
}

fn direct_uses(kind: &str, parent: Option<(&str, u64)>, count: Count) -> Option<usize> {
    let routed = kind == "bus" || matches!(parent, Some(("bus" | "master", _)));
    if routed { None } else { count.selected }
}

#[derive(Default)]
struct PortUses {
    selected: usize,
    also_named: usize,
}

#[derive(Default)]
struct PresetUses {
    total: usize,
    named: usize,
    ports: BTreeMap<u32, PortUses>,
}

fn port(selector: &OutputSelector) -> Option<u32> {
    match selector {
        OutputSelector::Main => Some(1),
        OutputSelector::Output(index) => Some(*index),
        OutputSelector::Port(_) => None,
    }
}

impl PresetUses {
    fn record(&mut self, placements: usize, mut outputs: BTreeSet<Option<u32>>) {
        self.total += placements;
        let named = if outputs.remove(&None) { placements } else { 0 };
        self.named += named;
        for index in outputs.into_iter().flatten() {
            let uses = self.ports.entry(index).or_default();
            uses.selected += placements;
            uses.also_named += named;
        }
    }

    fn selected(&self, selector: &OutputSelector) -> Option<usize> {
        if self.total == 0 {
            return Some(0);
        }
        let index = port(selector)?;
        let uses = self.ports.get(&index);
        // Named extra ports cannot select main. For any other port the
        // device map matters only if it could add another placement.
        if index != 1 && self.named > uses.map_or(0, |u| u.also_named) {
            return None;
        }
        Some(uses.map_or(0, |u| u.selected))
    }
}

/// Walk declaration order without copying unrelated names or entire subtrees.
pub(crate) fn visit_details<E>(
    project: &Project,
    add: impl FnMut(
        &'static str,
        u64,
        &str,
        Count,
        Option<(&'static str, u64)>,
        Option<&'static str>,
    ) -> Result<(), E>,
) -> Result<(), E> {
    visit_added_details(project, 0, add)
}

// Reconciliation gives every new declaration an ID above the old watermark.
// For top-level insertions the old owners keep all their children. Count
// references only when a newly reported clip or preset needs those counts.
pub(crate) fn visit_added_details<E>(
    project: &Project,
    floor: u64,
    mut add: impl FnMut(
        &'static str,
        u64,
        &str,
        Count,
        Option<(&'static str, u64)>,
        Option<&'static str>,
    ) -> Result<(), E>,
) -> Result<(), E> {
    #[cfg(test)]
    DETAIL_WALKS.set(DETAIL_WALKS.get() + 1);
    let count_presets = floor == 0 || project.presets.iter().any(|p| p.id.0 > floor);
    let mut presets = BTreeMap::<_, PresetUses>::new();
    if count_presets || project.definitions().any(|c| c.id.0 > floor) {
        let mut uses = BTreeMap::new();
        let mut inline = BTreeMap::new();
        for placement in project.tracks.iter().flat_map(|t| &t.placements) {
            let id = match &placement.content {
                PlacedContent::Shared(r) => r.id,
                PlacedContent::Inline(c) => {
                    inline.insert(c.id, ("placement", placement.id.0));
                    Some(c.id)
                }
            };
            if let Some(id) = id {
                *uses.entry(id).or_insert(0usize) += 1;
            }
        }
        for clip in project
            .definitions()
            .filter(|c| count_presets || c.id.0 > floor)
        {
            let count = uses.get(&clip.id).copied().unwrap_or_default();
            if clip.id.0 > floor {
                add(
                    "clip",
                    clip.id.0,
                    &clip.name,
                    count.into(),
                    inline.get(&clip.id).copied(),
                    Some(match clip.content {
                        ClipContent::Instrument(_) => "instrument",
                        ClipContent::Sample(_) => "sample",
                        ClipContent::Automation(_) => "automation",
                    }),
                )?;
            }
            if let ClipContent::Instrument(body) = &clip.content {
                // Two parts sharing one preset still affect each placement once.
                let mut extra = BTreeMap::<_, Vec<_>>::new();
                if count_presets {
                    for out in &body.outputs {
                        extra
                            .entry(out.instrument)
                            .or_default()
                            .push(port(&out.selector));
                    }
                }
                let mut selected = BTreeMap::<_, BTreeSet<_>>::new();
                for part in &body.instruments {
                    if part.id.0 > floor {
                        add(
                            "instrument",
                            part.id.0,
                            &part.name,
                            count.into(),
                            Some(("clip", clip.id.0)),
                            None,
                        )?;
                    }
                    if !count_presets {
                        continue;
                    }
                    let ports = selected.entry(&part.preset).or_default();
                    if part.main_mix.is_some() || !extra.contains_key(&part.id) {
                        ports.insert(Some(1));
                    }
                    ports.extend(extra.remove(&part.id).unwrap_or_default());
                }
                for (preset, ports) in selected {
                    presets.entry(preset).or_default().record(count, ports);
                }
            }
        }
    }
    for track in project.tracks.iter().filter(|item| item.id.0 > floor) {
        add(
            "track",
            track.id.0,
            &track.name,
            track.placements.len().into(),
            None,
            None,
        )?;
        for placement in &track.placements {
            add(
                "placement",
                placement.id.0,
                placement.name.as_deref().unwrap_or(""),
                1.into(),
                Some(("track", track.id.0)),
                None,
            )?;
        }
    }
    for preset in project.presets.iter().filter(|item| item.id.0 > floor) {
        let uses = presets.remove(&preset.name).unwrap_or_default();
        add(
            "preset",
            preset.id.0,
            &preset.name,
            uses.total.into(),
            None,
            None,
        )?;
        for output in &preset.effects {
            let selected = uses.selected(&output.selector);
            for effect in &output.chain {
                add(
                    "effect",
                    effect.id.0,
                    effect.label.as_deref().unwrap_or(""),
                    Count {
                        owner: uses.total,
                        selected,
                    },
                    Some(("preset", preset.id.0)),
                    None,
                )?;
            }
        }
    }
    for bus in project.buses.iter().filter(|item| item.id.0 > floor) {
        add("bus", bus.id.0, &bus.name, 0.into(), None, None)?;
        for effect in &bus.effects {
            add(
                "effect",
                effect.id.0,
                effect.label.as_deref().unwrap_or(""),
                0.into(),
                Some(("bus", bus.id.0)),
                None,
            )?;
        }
    }
    if let Some(master) = &project.master {
        for effect in master.effects.iter().filter(|fx| fx.id.0 > floor) {
            add(
                "effect",
                effect.id.0,
                effect.label.as_deref().unwrap_or(""),
                0.into(),
                Some(("master", 0)),
                None,
            )?;
        }
    }
    Ok(())
}

/// One compact searchable row, without source, playback state or events.
#[derive(Debug)]
pub(crate) struct IndexedTarget {
    pub kind: &'static str,
    pub id: u64,
    pub name: Arc<str>,
    pub affected_placements: Option<usize>,
    pub parent: Option<(&'static str, u64)>,
    pub clip_kind: Option<&'static str>,
}

pub(crate) fn declaration_path(kind: &str, id: u64) -> String {
    format!("{kind}:{id}")
}

/// Only the project and its cache are needed for index creation off the lock.
pub(crate) struct TargetInput {
    project: Option<Project>,
    cache: Arc<Cache>,
}

impl TargetInput {
    pub(crate) fn capture(document: &super::ClipDocument) -> Self {
        Self {
            project: document
                .inspection
                .targets
                .get()
                .is_none()
                .then(|| document.project.clone()),
            cache: Arc::clone(&document.inspection),
        }
    }

    pub(crate) fn index(&self) -> Option<&TargetIndex> {
        match self.project.as_ref() {
            Some(project) => Some(self.cache.targets.get_or_init(|| TargetIndex::new(project))),
            None => self.cache.targets.get(),
        }
    }
}

/// Immutable declaration metadata for repeated reads of one clip document.
#[derive(Debug, Default)]
pub(crate) struct TargetIndex {
    rows: Vec<IndexedTarget>,
    // Preset declaration order gives extraction the same ordinal as its
    // source slot. Preset effect rows keep their separate selected count.
    preset_owner_uses: Vec<(u64, usize)>,
}

impl TargetIndex {
    pub(super) fn new(project: &Project) -> Self {
        #[cfg(test)]
        {
            INDEX_BUILDS.set(INDEX_BUILDS.get() + 1);
            if let Some(check) = BEFORE_INDEX_BUILD.take() {
                check();
            }
        }
        oc_dsl::probe::record(oc_dsl::probe::Stage::DocumentIndex);
        let mut labels = HashMap::<Arc<str>, ()>::new();
        let mut targets = Self::default();
        let Ok(()) = visit_details(project, |kind, id, name, count, parent, clip_kind| {
            if kind == "preset" {
                targets.preset_owner_uses.push((id, count.owner));
            }
            let label = match labels.get_key_value(name) {
                Some((label, ())) => Arc::clone(label),
                None => {
                    let label: Arc<str> = name.into();
                    labels.insert(Arc::clone(&label), ());
                    label
                }
            };
            targets.rows.push(IndexedTarget {
                kind,
                id,
                name: label,
                affected_placements: direct_uses(kind, parent, count),
                parent,
                clip_kind,
            });
            Ok::<(), std::convert::Infallible>(())
        });
        targets
    }

    pub(crate) fn rows(&self) -> &[IndexedTarget] {
        &self.rows
    }

    pub(crate) fn preset_owner_uses(&self, slot: usize, id: authored::PresetId) -> Option<usize> {
        let &(owner, count) = self.preset_owner_uses.get(slot)?;
        (owner == id.0).then_some(count)
    }
}

pub(crate) fn clip_uses(project: &Project, id: authored::ClipId) -> usize {
    #[cfg(test)]
    CLIP_USE_SCANS.set(CLIP_USE_SCANS.get() + 1);
    clip_uses_in_rows(project.tracks.iter().map(|track| track.as_ref()), id)
}

pub(super) fn clip_uses_in_rows<'a>(
    tracks: impl IntoIterator<Item = &'a TrackRow>,
    id: authored::ClipId,
) -> usize {
    tracks
        .into_iter()
        .flat_map(|track| &track.placements)
        .filter(|placement| match &placement.content {
            PlacedContent::Shared(reference) => reference.id == Some(id),
            PlacedContent::Inline(clip) => clip.id == id,
        })
        .count()
}
