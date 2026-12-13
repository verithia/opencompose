//! Resolve a live typed ID through the parser's declaration map for the
//! exact same source. An operation can allocate IDs out of source order.
use super::{Candidate, Issue};
use oc_dsl::authored::{self, ClipContent, Line, PlacedContent, Project};
use serde::Serialize;
use std::{collections::BTreeMap, ops::Range};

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
    visit(project, |kind, id, name, affected_placements, _| {
        hits.push(Hit {
            kind,
            id,
            path: format!("{kind}:{id}"),
            name: name.into(),
            affected_placements,
        });
    });
    hits
}

pub(super) fn direct_uses(kind: &str, parent: Option<(&str, u64)>, count: usize) -> Option<usize> {
    let routed = kind == "bus" || matches!(parent, Some(("bus" | "master", _)));
    (!routed).then_some(count)
}

/// Walk declaration order without copying unrelated names or entire subtrees.
pub(super) fn visit(
    project: &Project,
    mut add: impl FnMut(&'static str, u64, &str, usize, Option<(&'static str, u64)>),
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
    let mut presets = BTreeMap::new();
    for clip in project.definitions() {
        let count = uses.get(&clip.id).copied().unwrap_or_default();
        add(
            "clip",
            clip.id.0,
            &clip.name,
            count,
            inline.get(&clip.id).copied(),
        );
        if let ClipContent::Instrument(body) = &clip.content {
            // Two parts sharing one preset still affect each placement once.
            let mut seen = std::collections::BTreeSet::new();
            for part in &body.instruments {
                add(
                    "instrument",
                    part.id.0,
                    &part.name,
                    count,
                    Some(("clip", clip.id.0)),
                );
                if seen.insert(&part.preset) {
                    *presets.entry(&part.preset).or_insert(0usize) += count;
                }
            }
        }
    }
    for track in &project.tracks {
        add(
            "track",
            track.id.0,
            &track.name,
            track.placements.len(),
            None,
        );
        for placement in &track.placements {
            add(
                "placement",
                placement.id.0,
                placement.name.as_deref().unwrap_or(""),
                1,
                Some(("track", track.id.0)),
            );
        }
    }
    for preset in &project.presets {
        let count = presets.get(&preset.name).copied().unwrap_or_default();
        add("preset", preset.id.0, &preset.name, count, None);
        for effect in preset.effects.iter().flat_map(|out| &out.chain) {
            add(
                "effect",
                effect.id.0,
                effect.label.as_deref().unwrap_or(""),
                count,
                Some(("preset", preset.id.0)),
            );
        }
    }
    for bus in &project.buses {
        add("bus", bus.id.0, &bus.name, 0, None);
        for effect in &bus.effects {
            add(
                "effect",
                effect.id.0,
                effect.label.as_deref().unwrap_or(""),
                0,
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
                0,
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
