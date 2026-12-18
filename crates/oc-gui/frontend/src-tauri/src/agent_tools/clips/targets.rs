//! Resolve a live typed ID through the parser's declaration map for the
//! exact same source. An operation can allocate IDs out of source order.
use super::{Candidate, ClipDocument, Issue};
use oc_dsl::authored::{
    self, ClipContent, ClipDefinition, Line, OutputSelector, PlacedContent, Project,
};
use serde::{Serialize, Serializer, ser::SerializeSeq};
use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    ops::Range,
    sync::Arc,
};

#[derive(Serialize)]
pub(super) struct Hit {
    pub kind: &'static str,
    pub id: u64,
    pub path: String,
    pub name: String,
    pub affected_placements: usize,
}

#[cfg(test)]
thread_local! {
    pub(super) static INDEX_BUILDS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    pub(crate) static WALKS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    pub(crate) static BEFORE_WALK: std::cell::Cell<Option<Box<dyn FnOnce()>>> = const { std::cell::Cell::new(None) };
    static LOCATE_FALLBACKS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// Stream each target to the serializer, stopping as soon as its output is full.
pub(super) struct TargetList<'a>(pub &'a Project);

impl Serialize for TargetList<'_> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut seq = serializer.serialize_seq(None)?;
        visit(self.0, |hit| seq.serialize_element(&hit))?;
        seq.end()
    }
}

pub(super) fn visit<E>(
    project: &Project,
    mut emit: impl FnMut(Hit) -> Result<(), E>,
) -> Result<(), E> {
    #[cfg(test)]
    {
        WALKS.set(WALKS.get() + 1);
        if let Some(signal) = BEFORE_WALK.take() {
            signal();
        }
    }
    visit_details(project, |kind, id, name, count, _, _| {
        emit(Hit {
            kind,
            id,
            path: format!("{kind}:{id}"),
            name: name.into(),
            affected_placements: count.owner,
        })
    })
}

pub(super) struct Count {
    owner: usize,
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

pub(super) fn direct_uses(kind: &str, parent: Option<(&str, u64)>, count: Count) -> Option<usize> {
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
pub(super) fn visit_details<E>(
    project: &Project,
    mut add: impl FnMut(
        &'static str,
        u64,
        &str,
        Count,
        Option<(&'static str, u64)>,
        Option<&'static str>,
    ) -> Result<(), E>,
) -> Result<(), E> {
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
    let mut presets = BTreeMap::<_, PresetUses>::new();
    for clip in project.definitions() {
        let count = uses.get(&clip.id).copied().unwrap_or_default();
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
        if let ClipContent::Instrument(body) = &clip.content {
            // Two parts sharing one preset still affect each placement once.
            let mut extra = BTreeMap::<_, Vec<_>>::new();
            for out in &body.outputs {
                extra
                    .entry(out.instrument)
                    .or_default()
                    .push(port(&out.selector));
            }
            let mut selected = BTreeMap::<_, BTreeSet<_>>::new();
            for part in &body.instruments {
                add(
                    "instrument",
                    part.id.0,
                    &part.name,
                    count.into(),
                    Some(("clip", clip.id.0)),
                    None,
                )?;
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
    for track in &project.tracks {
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
    for preset in &project.presets {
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
    for bus in &project.buses {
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
        for effect in &master.effects {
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
pub(super) struct IndexedTarget {
    pub kind: &'static str,
    pub id: u64,
    pub name: Arc<str>,
    pub affected_placements: Option<usize>,
    pub parent: Option<(&'static str, u64)>,
    pub clip_kind: Option<&'static str>,
}

/// Immutable metadata built beside the candidate's normal playback projection.
#[derive(Clone, Debug, Default)]
pub(crate) struct TargetIndex(Arc<[IndexedTarget]>);

impl TargetIndex {
    pub(crate) fn new(project: &Project) -> Self {
        #[cfg(test)]
        INDEX_BUILDS.set(INDEX_BUILDS.get() + 1);
        oc_dsl::probe::record(oc_dsl::probe::Stage::DocumentIndex);
        let mut labels = HashMap::<Arc<str>, ()>::new();
        let mut rows = Vec::new();
        let Ok(()) = visit_details(project, |kind, id, name, count, parent, clip_kind| {
            let label = match labels.get_key_value(name) {
                Some((label, ())) => Arc::clone(label),
                None => {
                    let label: Arc<str> = name.into();
                    labels.insert(Arc::clone(&label), ());
                    label
                }
            };
            rows.push(IndexedTarget {
                kind,
                id,
                name: label,
                affected_placements: direct_uses(kind, parent, count),
                parent,
                clip_kind,
            });
            Ok::<(), std::convert::Infallible>(())
        });
        Self(rows.into())
    }

    pub(super) fn rows(&self) -> &[IndexedTarget] {
        &self.0
    }
}

fn block(mut lines: &[Line<'_>], start: usize) -> Option<Range<usize>> {
    loop {
        let at = lines.partition_point(|line| line.span.start() <= start);
        let line = lines.get(at.checked_sub(1)?)?;
        if line.span.start() == start {
            return Some(block_bytes(line));
        }
        lines = &line.children;
    }
}

fn block_bytes(line: &Line<'_>) -> Range<usize> {
    let mut tail = line;
    while let Some(child) = tail.children.last() {
        tail = child;
    }
    line.span.start()..tail.span.end()
}

pub(super) struct Region {
    pub bytes: Range<usize>,
    pub owner: Option<Hit>,
}

fn source_start(document: &authored::Document<'_>, id: u64) -> Option<usize> {
    let index = usize::try_from(id).ok()?.checked_sub(1)?;
    Some(document.lines.get(index)?.start())
}

pub(super) fn locate(
    project: &Project,
    source: &str,
    path: &str,
    readback: Option<&authored::OwnedEditSession>,
) -> Result<Region, Issue> {
    locate_region(project, source, path, readback, Lookup::Extract)
}

/// Replacements only need the owner identity and bytes. Skip counting clip
/// references, which can occur on any track in the project.
pub(super) fn locate_for_edit(
    project: &Project,
    source: &str,
    path: &str,
    readback: Option<&authored::OwnedEditSession>,
) -> Result<Region, Issue> {
    locate_region(project, source, path, readback, Lookup::Edit)
}

enum Lookup {
    Extract,
    Edit,
}

fn locate_region(
    project: &Project,
    source: &str,
    path: &str,
    readback: Option<&authored::OwnedEditSession>,
    lookup: Lookup,
) -> Result<Region, Issue> {
    if path == "project" {
        return Ok(Region {
            bytes: 0..source.len(),
            owner: None,
        });
    }
    let missing = || {
        Issue::refusal(
            "clip.target",
            "Read project_get and use the current typed ID.",
        )
    };
    let key = target_key(path);
    let readback = readback.filter(|r| std::ptr::eq(r.text(), source) || r.text() == source);
    if let Some(reader) = readback {
        let (kind, id) = key.ok_or_else(missing)?;
        if matches!(kind, "track" | "placement" | "clip" | "instrument") {
            let target = TargetSlot::find(project, kind, id).ok_or_else(missing)?;
            if let Some(region) = target.region(project, reader, path, lookup) {
                return Ok(region);
            }
        }
    }
    #[cfg(test)]
    LOCATE_FALLBACKS.set(LOCATE_FALLBACKS.get() + 1);
    let parsed = match readback.and_then(|snapshot| snapshot.document(source)) {
        Some(parsed) => parsed,
        None => authored::parse_document(source)?,
    };
    let (kind, id) = key.ok_or_else(missing)?;
    let mut ordinal = 0;
    let owner = visit_details(
        project,
        |candidate_kind, candidate_id, name, count, _, _| {
            if candidate_kind == kind && candidate_id == id {
                return Err(Hit {
                    kind: candidate_kind,
                    id,
                    path: path.into(),
                    name: name.into(),
                    affected_placements: count.owner,
                });
            }
            ordinal += 1;
            Ok(())
        },
    )
    .err()
    .ok_or_else(missing)?;
    let start = visit_details(&parsed.project, |local_kind, local_id, name, _, _, _| {
        if ordinal == 0 {
            return Err(if owner.kind == local_kind && owner.name == name {
                source_start(&parsed, local_id)
            } else {
                None
            });
        }
        ordinal -= 1;
        Ok(())
    })
    .err()
    .flatten()
    .ok_or_else(missing)?;
    let bytes = block(&parsed.source.blocks, start).ok_or_else(missing)?;
    Ok(Region {
        bytes,
        owner: Some(owner),
    })
}

fn target_key(path: &str) -> Option<(&str, u64)> {
    let (kind, id) = path.split_once(':')?;
    // Accept the exact decimal spelling emitted by the target list.
    if (id.len() > 1 && id.starts_with('0')) || !id.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    Some((kind, id.parse().ok()?))
}

#[derive(Clone, Copy)]
enum ClipSlot {
    Shared(usize),
    Inline(usize, usize),
}

fn clip_slots(project: &Project) -> impl Iterator<Item = (ClipSlot, &ClipDefinition)> {
    let shared = project
        .clips
        .iter()
        .enumerate()
        .map(|(i, c)| (ClipSlot::Shared(i), &**c));
    let inline =
        project.tracks.iter().enumerate().flat_map(|(row, track)| {
            track.placements.iter().enumerate().filter_map(
                move |(slot, placement)| match &placement.content {
                    PlacedContent::Inline(clip) => Some((ClipSlot::Inline(row, slot), &**clip)),
                    PlacedContent::Shared(_) => None,
                },
            )
        });
    shared.chain(inline)
}

impl ClipSlot {
    fn definition(self, project: &Project) -> Option<&ClipDefinition> {
        match self {
            Self::Shared(i) => Some(project.clips.get(i)?),
            Self::Inline(row, slot) => {
                match &project.tracks.get(row)?.placements.get(slot)?.content {
                    PlacedContent::Inline(clip) => Some(clip),
                    PlacedContent::Shared(_) => None,
                }
            }
        }
    }

    fn subtree(self, reader: &authored::OwnedEditSession) -> Option<Line<'_>> {
        match self {
            Self::Shared(i) => reader.clip_block(i),
            Self::Inline(row, _) => reader.track_block(row),
        }
    }
}

#[derive(Clone, Copy)]
enum TargetSlot {
    Track(usize),
    Placement(usize, usize),
    Clip(ClipSlot),
    Instrument(ClipSlot, usize),
}

impl TargetSlot {
    fn find(project: &Project, kind: &str, id: u64) -> Option<Self> {
        match kind {
            "track" => project
                .tracks
                .iter()
                .position(|track| track.id.0 == id)
                .map(Self::Track),
            "placement" => {
                let (row, slot) = project.placement_slot(authored::PlacementId(id))?;
                Some(Self::Placement(row, slot))
            }
            "clip" => clip_slots(project)
                .find_map(|(slot, clip)| (clip.id.0 == id).then_some(Self::Clip(slot))),
            "instrument" => clip_slots(project).find_map(|(slot, clip)| {
                let ClipContent::Instrument(body) = &clip.content else {
                    return None;
                };
                let index = body.instruments.iter().position(|part| part.id.0 == id)?;
                Some(Self::Instrument(slot, index))
            }),
            _ => None,
        }
    }

    fn region(
        self,
        project: &Project,
        reader: &authored::OwnedEditSession,
        path: &str,
        lookup: Lookup,
    ) -> Option<Region> {
        let parsed = reader.project();
        let (kind, id, name, affected_placements, bytes) = match self {
            Self::Track(row) => {
                let track = project.tracks.get(row)?;
                let local = parsed.tracks.get(row)?;
                if local.name != track.name {
                    return None;
                }
                let bytes = block_bytes(&reader.track_block(row)?);
                (
                    "track",
                    track.id.0,
                    track.name.as_str(),
                    track.placements.len(),
                    bytes,
                )
            }
            Self::Placement(row, slot) => {
                let placement = project.tracks.get(row)?.placements.get(slot)?;
                let local = parsed.tracks.get(row)?.placements.get(slot)?;
                if local.name != placement.name {
                    return None;
                }
                let header = reader.placement_header(row, slot)?;
                let bytes = match local.content {
                    PlacedContent::Shared(_) => block_bytes(&header),
                    PlacedContent::Inline(_) => {
                        let row = reader.track_block(row)?;
                        block(std::slice::from_ref(&row), header.span.start())?
                    }
                };
                (
                    "placement",
                    placement.id.0,
                    placement.name.as_deref().unwrap_or(""),
                    1,
                    bytes,
                )
            }
            Self::Clip(slot) | Self::Instrument(slot, _) => {
                let clip = slot.definition(project)?;
                let local = slot.definition(parsed)?;
                if local.name != clip.name {
                    return None;
                }
                let (kind, id, name, local_id) = if let Self::Instrument(_, index) = self {
                    let ClipContent::Instrument(body) = &clip.content else {
                        return None;
                    };
                    let ClipContent::Instrument(local) = &local.content else {
                        return None;
                    };
                    let part = body.instruments.get(index)?;
                    let parsed = local.instruments.get(index)?;
                    if part.name != parsed.name {
                        return None;
                    }
                    ("instrument", part.id.0, part.name.as_str(), parsed.id.0)
                } else {
                    ("clip", clip.id.0, clip.name.as_str(), local.id.0)
                };
                let root = slot.subtree(reader)?;
                let start = reader.line_span(local_id)?.start();
                let bytes = block(std::slice::from_ref(&root), start)?;
                let count = match lookup {
                    Lookup::Extract => clip_uses(project, clip.id),
                    Lookup::Edit => 0,
                };
                (kind, id, name, count, bytes)
            }
        };
        Some(Region {
            bytes,
            owner: Some(Hit {
                kind,
                id,
                path: path.into(),
                name: name.into(),
                affected_placements,
            }),
        })
    }
}

fn clip_uses(project: &Project, id: authored::ClipId) -> usize {
    project
        .tracks
        .iter()
        .flat_map(|track| &track.placements)
        .filter(|placement| match &placement.content {
            PlacedContent::Shared(reference) => reference.id == Some(id),
            PlacedContent::Inline(clip) => clip.id == id,
        })
        .count()
}

pub(crate) fn replacement(
    project: &Project,
    source: &str,
    path: &str,
    text: &str,
) -> Result<Candidate, Issue> {
    if path == "project" {
        return Candidate::parse_edit(text.into(), project);
    }
    let region = locate(project, source, path, None)?;
    let (patch, owner, start) = replace_region(source, region, text)?;
    Candidate::parse_edit_with_anchor(patch.render(source), project, |parsed| {
        replacement_anchor(parsed, &owner, start)
    })
}

pub(super) fn replacement_in_session(
    document: &ClipDocument,
    source: &str,
    path: &str,
    text: &str,
) -> Result<Candidate, Issue> {
    if path == "project" {
        return Candidate::parse_edit(text.into(), &document.project);
    }
    let readback = document.session.as_ref().and_then(|s| s.readback(source));
    let region = locate_for_edit(&document.project, source, path, readback)?;
    let (patch, owner, start) = replace_region(source, region, text)?;
    Candidate::parse_edit_in_session(
        patch,
        document,
        source,
        |reader, decl| local_anchor(reader, decl, &owner, start),
        |parsed| replacement_anchor(parsed, &owner, start).map(Some),
    )
}

fn replace_region(
    source: &str,
    region: Region,
    text: &str,
) -> Result<(crate::state::clip_document::SourcePatch, Hit, usize), Issue> {
    let owner = region.owner.unwrap();
    let start = region.bytes.start;
    let prefix = &source[..start];
    let indent = prefix.rsplit_once('\n').map_or(prefix, |(_, tail)| tail);
    let text = text.trim();
    if text.is_empty()
        || text.lines().skip(1).any(|s| {
            !s.trim().is_empty()
                && (!s.starts_with(indent) || !s[indent.len()..].starts_with([' ', '\t']))
        })
    {
        return Err(Issue::refusal(
            "clip.scope",
            "Replace one declaration with its indented children. Use project for structural edits.",
        ));
    }
    let patch = crate::state::clip_document::SourcePatch::new(
        source,
        vec![(region.bytes, text.to_owned())],
    )
    .ok_or_else(|| Issue::refusal("clip.scope", "Replacement exceeds the source limit."))?;
    Ok((patch, owner, start))
}

// Parser IDs and session IDs differ. Match by the replacement's exact
// first byte within the one declaration reparsed by this splice.
fn local_anchor(
    reader: &authored::OwnedEditSession,
    decl: authored::EditOwner,
    owner: &Hit,
    start: usize,
) -> Option<authored::IdentityAnchor> {
    use authored::EditOwner;
    let matches = |id| {
        reader
            .line_span(id)
            .is_some_and(|span| span.start() == start)
    };
    let project = reader.project();
    let replacement = match (decl, owner.kind) {
        (EditOwner::Clip(i), "clip") => project.clips.get(i)?.id.0,
        (EditOwner::Track(i), "track") => project.tracks.get(i)?.id.0,
        (EditOwner::Track(i), "placement") => {
            project
                .tracks
                .get(i)?
                .placements
                .iter()
                .find(|v| matches(v.id.0))?
                .id
                .0
        }
        (EditOwner::Clip(i), "instrument") => {
            let ClipContent::Instrument(content) = &project.clips.get(i)?.content else {
                return None;
            };
            content.instruments.iter().find(|v| matches(v.id.0))?.id.0
        }
        _ => return None,
    };
    if !matches(replacement) {
        return None;
    }
    anchor_for(owner, replacement).ok()
}

fn replacement_anchor(
    parsed: &authored::Document<'_>,
    owner: &Hit,
    start: usize,
) -> Result<authored::IdentityAnchor, Issue> {
    let replacement = visit_details(&parsed.project, |kind, id, _, _, _, _| {
        if kind == owner.kind && source_start(parsed, id) == Some(start) {
            return Err(id);
        }
        Ok(())
    })
    .err()
    .ok_or_else(|| {
        Issue::refusal(
            "clip.scope",
            "The replacement must keep the same kind of owner.",
        )
    })?;
    anchor_for(owner, replacement)
}

fn anchor_for(owner: &Hit, replacement: u64) -> Result<authored::IdentityAnchor, Issue> {
    let anchor = match owner.kind {
        "clip" => authored::IdentityAnchor::Clip(
            authored::ClipId(owner.id),
            authored::ClipId(replacement),
        ),
        "track" => authored::IdentityAnchor::Track(
            authored::TrackId(owner.id),
            authored::TrackId(replacement),
        ),
        "placement" => authored::IdentityAnchor::Placement(
            authored::PlacementId(owner.id),
            authored::PlacementId(replacement),
        ),
        "instrument" => authored::IdentityAnchor::Instrument(
            authored::InstrumentId(owner.id),
            authored::InstrumentId(replacement),
        ),
        "preset" => authored::IdentityAnchor::Preset(
            authored::PresetId(owner.id),
            authored::PresetId(replacement),
        ),
        "bus" => {
            authored::IdentityAnchor::Bus(authored::BusId(owner.id), authored::BusId(replacement))
        }
        "effect" => authored::IdentityAnchor::Effect(
            authored::EffectId(owner.id),
            authored::EffectId(replacement),
        ),
        _ => {
            return Err(Issue::refusal(
                "clip.scope",
                "The replacement needs a supported owner.",
            ));
        }
    };
    Ok(anchor)
}

#[test]
fn target_lookup_keeps_live_ids_and_exact_paths() {
    let source = "@clip c | length: 1q\n@track Keys\n  clip: c [0 - 1]\n";
    let mut live = authored::parse(source).unwrap();
    let track = authored::TrackId(700);
    live.tracks[0].make_mut().id = track;
    let region = locate(&live, source, "track:700", None).unwrap();
    assert_eq!(&source[region.bytes], "@track Keys\n  clip: c [0 - 1]");
    let owner = region.owner.unwrap();
    assert_eq!(owner.id, track.0);
    assert_eq!(owner.path, "track:700");
    assert_eq!(owner.affected_placements, 1);
    for path in ["track:0700", "track:+700", "clip:700", "track:701"] {
        assert_eq!(
            locate(&live, source, path, None).err().unwrap().code,
            "clip.target"
        );
    }
}

#[test]
fn indexed_targets_keep_exact_subtree_boundaries_and_live_id_counts() {
    let source = concat!(
        "// Preamble 🎼\r\n",
        "@track unrelated\r\n  clip: shared [0 - 1]\r\n",
        "@track Keys // row\r\n",
        "  clip: shared [0 - 1], name: first // standalone use\r\n",
        "  @pattern \"Inside 🎹\" [1 - 2], name: second // inline\r\n",
        "    - \"Inline part\" | preset: p // instrument\r\n",
        "      D4 q // tail\r\n",
        "@clip shared // standalone\r\n  - voice | preset: p\r\n    C4 q // tail\r\n",
        "@preset p | source: builtin\r\n",
    );
    let reader = authored::OwnedEditSession::open(source, Default::default()).unwrap();
    let mut live = reader.project().clone();
    let clip = live.clips[0].make_mut();
    clip.id = authored::ClipId(700);
    let ClipContent::Instrument(body) = &mut clip.content else {
        panic!("expected instruments");
    };
    body.instruments[0].id = authored::InstrumentId(701);
    for track in &mut live.tracks {
        let placement = &mut track.make_mut().placements[0];
        let PlacedContent::Shared(reference) = &mut placement.content else {
            panic!("expected shared clip");
        };
        reference.id = Some(authored::ClipId(700));
    }
    let track = live.tracks[1].make_mut();
    track.id = authored::TrackId(702);
    track.placements[0].id = authored::PlacementId(703);
    track.placements[1].id = authored::PlacementId(704);
    let PlacedContent::Inline(clip) = &mut track.placements[1].content else {
        panic!("expected inline clip");
    };
    let clip = clip.make_mut();
    clip.id = authored::ClipId(705);
    let ClipContent::Instrument(body) = &mut clip.content else {
        panic!("expected instruments");
    };
    body.instruments[0].id = authored::InstrumentId(706);

    let target_clip = "@pattern \"Inside 🎹\" [1 - 2], name: second // inline\r\n    - \"Inline part\" | preset: p // instrument\r\n      D4 q";
    let track_text = format!(
        "@track Keys // row\r\n  clip: shared [0 - 1], name: first // standalone use\r\n  {target_clip}"
    );
    for (path, count, text) in [
        ("track:702", 2, track_text.as_str()),
        ("placement:703", 1, "clip: shared [0 - 1], name: first"),
        ("placement:704", 1, target_clip),
        ("clip:705", 1, target_clip),
        (
            "instrument:706",
            1,
            "- \"Inline part\" | preset: p // instrument\r\n      D4 q",
        ),
        (
            "clip:700",
            2,
            "@clip shared // standalone\r\n  - voice | preset: p\r\n    C4 q",
        ),
        ("instrument:701", 2, "- voice | preset: p\r\n    C4 q"),
    ] {
        let old = locate(&live, source, path, None).unwrap();
        let fallbacks = LOCATE_FALLBACKS.get();
        let extracted = locate(&live, source, path, Some(&reader)).unwrap();
        let edited = locate_for_edit(&live, source, path, Some(&reader)).unwrap();
        assert_eq!(LOCATE_FALLBACKS.get(), fallbacks);
        assert_eq!(extracted.bytes, old.bytes);
        assert_eq!(edited.bytes, extracted.bytes);
        assert_eq!(&source[extracted.bytes], text);
        let owner = extracted.owner.unwrap();
        let edited_owner = edited.owner.unwrap();
        assert_eq!(owner.affected_placements, count);
        assert_eq!(
            serde_json::to_value(owner).unwrap(),
            serde_json::to_value(old.owner.unwrap()).unwrap()
        );
        assert_eq!(edited_owner.path, path);
        assert_eq!(edited_owner.id, target_key(path).unwrap().1);
    }
    let fallbacks = LOCATE_FALLBACKS.get();
    for path in ["clip:0700", "track:+702", "placement:700", "instrument:707"] {
        assert_eq!(
            locate(&live, source, path, Some(&reader))
                .err()
                .unwrap()
                .code,
            "clip.target"
        );
    }
    assert_eq!(LOCATE_FALLBACKS.get(), fallbacks);
    let changed = source.replace("Preamble", "Detached");
    assert_eq!(changed.len(), source.len());
    let detached = locate(&live, &changed, "track:702", Some(&reader)).unwrap();
    assert_eq!(LOCATE_FALLBACKS.get(), fallbacks + 1);
    assert_eq!(&changed[detached.bytes], track_text);
}

#[test]
fn agent_splices_share_the_editor_receipt_for_a_track_and_an_instrument() {
    use crate::state::clip_document::EditSource;
    use crate::{commands, state::AppState};
    let dir = tempfile::tempdir().unwrap();
    let state = AppState::new();
    let mut inner = state.lock_inner();
    inner.audio.set_automatic_preload(false);
    let text = format!(
        "// {}\n@preset p | source: builtin, plugin: \"builtin.open_synth\"\n@clip c\n  - v | preset: p\n    C4 q\n@track row\n  clip: c [0 - 1]\n",
        "🎹".repeat(4096)
    );
    commands::install_clip_project(
        &mut inner,
        dir.path().join("Local.ocp"),
        Candidate::parse(text).unwrap(),
        true,
    )
    .unwrap();
    let current = inner.authored.as_ref().unwrap();
    let source = EditSource::capture(&inner);
    let p = &current.project;
    let ClipContent::Instrument(content) = &p.clips[0].content else {
        panic!("instrument fixture")
    };
    let row = &p.tracks[0];
    let reader = current.session.as_ref().unwrap().readback(&source).unwrap();
    assert!(std::ptr::eq(reader.text(), &*source));
    for (key, replacement) in [
        (
            format!("instrument:{}", content.instruments[0].id.0),
            "- v | preset: p\n    D4 q",
        ),
        (
            format!("clip:{}", p.clips[0].id.0),
            "@clip c\n  - v | preset: p\n    D4 q",
        ),
        (
            format!("placement:{}", row.placements[0].id.0),
            "clip: c [1 - 2]",
        ),
        (
            format!("track:{}", row.id.0),
            "@track row\n  clip: c [1 - 2]",
        ),
    ] {
        let work = oc_dsl::probe::scope();
        let next = replacement_in_session(current, &source, &key, replacement).unwrap();
        assert!(
            next.document.local_edit_from(current).is_some(),
            "{key} {:?}",
            work.counts()
        );
        assert!(work.parsed_bytes() < 512, "{key} {}", work.parsed_bytes());
        assert_eq!(work.counts().renders, 0, "{key}");
        assert_eq!(work.counts().identity_walks, 0, "{key}");
        let cold = super::targets::replacement(p, &source, &key, replacement).unwrap();
        assert_eq!(next.source, cold.source);
        assert_eq!(next.document.project, cold.document.project);
        assert_eq!(next.score, cold.score);
    }
}
