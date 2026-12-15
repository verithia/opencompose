//! Resolve a live typed ID through the parser's declaration map for the
//! exact same source. An operation can allocate IDs out of source order.
use super::{Candidate, Issue};
use oc_dsl::authored::{self, ClipContent, Line, PlacedContent, Project};
use serde::{Serialize, Serializer, ser::SerializeSeq};
use std::{collections::BTreeMap, ops::Range};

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
    pub(crate) static WALKS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    pub(crate) static BEFORE_WALK: std::cell::Cell<Option<Box<dyn FnOnce()>>> = const { std::cell::Cell::new(None) };
}

pub(super) fn targets(project: &Project) -> Vec<Hit> {
    let mut hits = Vec::new();
    let Ok(()) = visit(project, |hit| {
        hits.push(hit);
        Ok::<(), std::convert::Infallible>(())
    });
    hits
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
    let mut uses = BTreeMap::new();
    for placement in project.tracks.iter().flat_map(|t| &t.placements) {
        let id = match &placement.content {
            PlacedContent::Shared(r) => r.id,
            PlacedContent::Inline(c) => Some(c.id),
        };
        if let Some(id) = id {
            *uses.entry(id).or_insert(0usize) += 1;
        }
    }
    let mut add = |kind, id, name: &str, affected_placements| {
        emit(Hit {
            kind,
            id,
            path: format!("{kind}:{id}"),
            name: name.into(),
            affected_placements,
        })
    };
    let mut presets = BTreeMap::new();
    for clip in project.definitions() {
        let count = uses.get(&clip.id).copied().unwrap_or_default();
        add("clip", clip.id.0, &clip.name, count)?;
        if let ClipContent::Instrument(body) = &clip.content {
            for part in &body.instruments {
                add("instrument", part.id.0, &part.name, count)?;
                *presets.entry(&part.preset).or_insert(0usize) += count;
            }
        }
    }
    for track in &project.tracks {
        add("track", track.id.0, &track.name, track.placements.len())?;
        for placement in &track.placements {
            add(
                "placement",
                placement.id.0,
                placement.name.as_deref().unwrap_or(""),
                1,
            )?;
        }
    }
    for preset in &project.presets {
        let count = presets.get(&preset.name).copied().unwrap_or_default();
        add("preset", preset.id.0, &preset.name, count)?;
        for effect in preset.effects.iter().flat_map(|out| &out.chain) {
            add(
                "effect",
                effect.id.0,
                effect.label.as_deref().unwrap_or(""),
                count,
            )?;
        }
    }
    for bus in &project.buses {
        add("bus", bus.id.0, &bus.name, 0)?;
        for effect in &bus.effects {
            add(
                "effect",
                effect.id.0,
                effect.label.as_deref().unwrap_or(""),
                0,
            )?;
        }
    }
    if let Some(master) = &project.master {
        for effect in &master.effects {
            add(
                "effect",
                effect.id.0,
                effect.label.as_deref().unwrap_or(""),
                0,
            )?;
        }
    }
    Ok(())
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

pub(super) fn locate(project: &Project, source: &str, path: &str) -> Result<Region, Issue> {
    if path == "project" {
        return Ok(Region {
            bytes: 0..source.len(),
            owner: None,
        });
    }
    let parsed = authored::parse_document(source)?;
    let missing = || {
        Issue::refusal(
            "clip.target",
            "Read project_get and use the current typed ID.",
        )
    };
    let (owner, local) = targets(project)
        .into_iter()
        .zip(targets(&parsed.project))
        .find(|(owner, _)| owner.path == path)
        .ok_or_else(missing)?;
    if owner.kind != local.kind || owner.name != local.name {
        return Err(missing());
    }
    let span = parsed
        .lines
        .get(local.id as usize - 1)
        .ok_or_else(missing)?;
    let bytes = block(&parsed.source.blocks, span.start()).ok_or_else(missing)?;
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
    let region = locate(project, source, path)?;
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
    let parsed = authored::parse_document(&updated)?;
    let replacement = targets(&parsed.project)
        .into_iter()
        .find(|hit| hit.kind == owner.kind && parsed.lines[hit.id as usize - 1].start() == start)
        .ok_or_else(|| {
            Issue::refusal(
                "clip.scope",
                "The replacement must keep the same kind of owner.",
            )
        })?;
    let anchor = match owner.kind {
        "clip" => authored::IdentityAnchor::Clip(
            authored::ClipId(owner.id),
            authored::ClipId(replacement.id),
        ),
        "track" => authored::IdentityAnchor::Track(
            authored::TrackId(owner.id),
            authored::TrackId(replacement.id),
        ),
        "placement" => authored::IdentityAnchor::Placement(
            authored::PlacementId(owner.id),
            authored::PlacementId(replacement.id),
        ),
        "instrument" => authored::IdentityAnchor::Instrument(
            authored::InstrumentId(owner.id),
            authored::InstrumentId(replacement.id),
        ),
        "preset" => authored::IdentityAnchor::Preset(
            authored::PresetId(owner.id),
            authored::PresetId(replacement.id),
        ),
        "bus" => authored::IdentityAnchor::Bus(
            authored::BusId(owner.id),
            authored::BusId(replacement.id),
        ),
        "effect" => authored::IdentityAnchor::Effect(
            authored::EffectId(owner.id),
            authored::EffectId(replacement.id),
        ),
        _ => {
            return Err(Issue::refusal(
                "clip.scope",
                "The replacement needs a supported owner.",
            ));
        }
    };
    Candidate::parse_edit_with_anchor(updated, project, Some(anchor))
}
