//! Resolve a live typed ID through the parser's declaration map for the
//! exact same source. An operation can allocate IDs out of source order.
use super::{Candidate, Issue};
use oc_dsl::authored::{self, ClipContent, Line, OutputSelector, PlacedContent, Project};
use serde::Serialize;
use std::{
    collections::{BTreeMap, BTreeSet},
    ops::Range,
};

#[derive(Serialize)]
pub(super) struct Hit {
    pub kind: &'static str,
    pub id: u64,
    pub path: String,
    pub name: String,
    pub affected_placements: usize,
}

pub(super) fn targets(project: &Project) -> Vec<Hit> {
    let mut hits = Vec::new();
    visit(project, |kind, id, name, count, _| {
        hits.push(Hit {
            kind,
            id,
            path: format!("{kind}:{id}"),
            name: name.into(),
            // Full snapshots keep the integer count of uses of the owner.
            affected_placements: count.owner,
        });
    });
    hits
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
pub(super) fn visit(
    project: &Project,
    mut add: impl FnMut(&'static str, u64, &str, Count, Option<(&'static str, u64)>),
) {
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
        );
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
                );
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
        );
        for placement in &track.placements {
            add(
                "placement",
                placement.id.0,
                placement.name.as_deref().unwrap_or(""),
                1.into(),
                Some(("track", track.id.0)),
            );
        }
    }
    for preset in &project.presets {
        let uses = presets.remove(&preset.name).unwrap_or_default();
        add("preset", preset.id.0, &preset.name, uses.total.into(), None);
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
                );
            }
        }
    }
    for bus in &project.buses {
        add("bus", bus.id.0, &bus.name, 0.into(), None);
        for effect in &bus.effects {
            add(
                "effect",
                effect.id.0,
                effect.label.as_deref().unwrap_or(""),
                0.into(),
                Some(("bus", bus.id.0)),
            );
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
            );
        }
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
    let candidate = Candidate::parse_edit(updated, project)?;
    let parsed = authored::parse_document(&candidate.source)?;
    if !targets(&parsed.project)
        .iter()
        .any(|hit| hit.kind == owner.kind && parsed.lines[hit.id as usize - 1].start() == start)
    {
        return Err(Issue::refusal(
            "clip.scope",
            "The replacement must keep the same kind of owner.",
        ));
    }
    Ok(candidate)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{agent_tools::clips, state::AppState, tool_registry::ToolId};
    use serde_json::{Value, json};

    #[test]
    fn search_does_not_report_unused_buses_or_overrun_the_panel() {
        let state = AppState::new();
        let mut text = String::from("@project Search\n");
        for i in 0..50 {
            text.push_str(&format!("@bus room{i}{}\n", "a".repeat(160)));
        }
        state.lock_inner().authored = Some(Candidate::parse(text).unwrap().document);
        let hits = clips::dispatch(
            &state,
            ToolId::ProjectSearch,
            &json!({"query":"room","limit":50,"kinds":["bus"]}),
            "agent",
        )
        .unwrap();
        assert_eq!(
            hits["results"][0].get("affected_placements"),
            Some(&Value::Null)
        );
        assert_eq!(hits["truncated"], true);
        assert!(hits.to_string().len() <= crate::ai::agent_loop::wire::MAX_SENT_CHARS);
    }
}
