//! Resolve a live typed ID through the parser's declaration map for the
//! exact same source. An operation can allocate IDs out of source order.
use super::{Candidate, ClipDocument, Issue};
use oc_dsl::authored::{self, ClipContent, Line, OutputSelector, PlacedContent, Project};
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

fn block(lines: &[Line<'_>], start: usize) -> Option<Range<usize>> {
    for line in lines {
        if line.span.start() == start {
            let mut tail = line;
            while let Some(child) = tail.children.last() {
                tail = child;
            }
            return Some(start..tail.span.end());
        }
        if let Some(found) = block(&line.children, start) {
            return Some(found);
        }
    }
    None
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
    if path == "project" {
        return Ok(Region {
            bytes: 0..source.len(),
            owner: None,
        });
    }
    let parsed = match readback.and_then(|snapshot| snapshot.document(source)) {
        Some(parsed) => parsed,
        None => authored::parse_document(source)?,
    };
    let missing = || {
        Issue::refusal(
            "clip.target",
            "Read project_get and use the current typed ID.",
        )
    };
    let (kind, id) = path.split_once(':').ok_or_else(missing)?;
    // Accept the exact decimal spelling emitted by the target list.
    if (id.len() > 1 && id.starts_with('0')) || !id.bytes().all(|b| b.is_ascii_digit()) {
        return Err(missing());
    }
    let id = id.parse::<u64>().map_err(|_| missing())?;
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
    let (updated, owner, start) = replace_region(source, region, text)?;
    Candidate::parse_edit_with_anchor(updated, project, |parsed| {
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
    let region = locate(&document.project, source, path, readback)?;
    let (updated, owner, start) = replace_region(source, region, text)?;
    Candidate::parse_edit_in_session(updated, document, source, |parsed| {
        replacement_anchor(parsed, &owner, start)
    })
}

fn replace_region(source: &str, region: Region, text: &str) -> Result<(String, Hit, usize), Issue> {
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
    let mut updated = source.to_owned();
    updated.replace_range(region.bytes, text);
    Ok((updated, owner, start))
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
