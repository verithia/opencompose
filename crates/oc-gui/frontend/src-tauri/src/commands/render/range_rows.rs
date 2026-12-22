//! Range tools address rows in the document. Select before lowering so that
//! shared samples, repeated placements and detector-only paths stay distinct.
use super::{RangeFilter, RangeRequest};
use oc_dsl::{
    ast::Project as Score,
    authored::{
        Project,
        lowering::{
            ScorePurpose,
            contributions::{ContributionMap, Performance},
        },
        validation::Capabilities,
    },
};
use oc_engine::render_cache::RangeRenderOutput;
use std::{collections::BTreeMap, path::Path, sync::Arc};

pub(super) struct RangeRows {
    indices: Vec<usize>,
    projected: bool,
    cacheable: bool,
    // One entry per physical source, excluding detector-only inputs.
    owners: Vec<Option<usize>>,
    names: BTreeMap<usize, String>,
}

fn filter_authored_target(
    project: &Project,
    clip_id: Option<u64>,
    placement_id: Option<u64>,
    instrument_id: Option<u64>,
    output_id: Option<u64>,
) -> Result<Project, String> {
    use oc_dsl::authored::{ClipContent, PlacedContent};
    let mut filtered = project.clone();
    let mut matched = false;
    for track in &mut filtered.tracks {
        let row = track.make_mut();
        for placement in &mut row.placements {
            let p_clip_id = match &placement.content {
                PlacedContent::Inline(c) => Some(c.id.0),
                PlacedContent::Shared(r) => r.id.map(|id| id.0),
            };
            let matches_placement = placement_id.is_none_or(|id| placement.id.0 == id);
            let matches_clip = clip_id.is_none_or(|id| p_clip_id == Some(id));
            let clip_def = match &placement.content {
                PlacedContent::Inline(c) => Some(c.as_ref()),
                PlacedContent::Shared(r) => {
                    r.id.and_then(|cid| project.clips.iter().find(|c| c.id == cid))
                        .map(|c| c.as_ref())
                }
            };
            let matches_inst = instrument_id.is_none_or(|id| {
                clip_def.is_some_and(|c| match &c.content {
                    ClipContent::Instrument(body) => {
                        body.instruments.iter().any(|inst| inst.id.0 == id)
                    }
                    _ => false,
                })
            });
            let matches_output = output_id.is_none_or(|id| {
                clip_def.is_some_and(|c| match &c.content {
                    ClipContent::Instrument(body) => body.outputs.iter().any(|out| out.id.0 == id),
                    _ => false,
                })
            });
            let is_automation =
                clip_def.is_some_and(|c| matches!(c.content, ClipContent::Automation(_)));
            if is_automation {
                // Keep active automation lanes alive so the targeted voice
                // hears its authored automation curves.
                continue;
            }
            if matches_placement && matches_clip && matches_inst && matches_output {
                matched = true;
            } else {
                placement.muted = true;
            }
        }
    }
    if !matched {
        return Err("No matching clip, placement, instrument, or output found to isolate".into());
    }
    if let Some(target_inst) = instrument_id {
        for clip in &mut filtered.clips {
            if let ClipContent::Instrument(body) = &mut clip.make_mut().content {
                if body.instruments.iter().any(|i| i.id.0 == target_inst) {
                    body.instruments.retain(|i| i.id.0 == target_inst);
                    body.outputs.retain(|o| o.instrument.0 == target_inst);
                }
            }
        }
        for track in &mut filtered.tracks {
            for placement in &mut track.make_mut().placements {
                if let PlacedContent::Inline(clip) = &mut placement.content
                    && let ClipContent::Instrument(body) = &mut clip.make_mut().content
                    && body.instruments.iter().any(|i| i.id.0 == target_inst)
                {
                    body.instruments.retain(|i| i.id.0 == target_inst);
                    body.outputs.retain(|o| o.instrument.0 == target_inst);
                }
            }
        }
    }
    if let Some(target_out) = output_id {
        let narrow_outputs = |clip: &mut oc_dsl::authored::ClipDefinition| {
            if let ClipContent::Instrument(body) = &mut clip.content
                && let Some(owner_inst) = body
                    .outputs
                    .iter()
                    .find(|o| o.id.0 == target_out)
                    .map(|o| o.instrument)
            {
                body.instruments.retain(|i| i.id == owner_inst);
                body.outputs.retain(|o| o.id.0 == target_out);
                for inst in &mut body.instruments {
                    inst.main_mix = None;
                }
            }
        };
        for clip in &mut filtered.clips {
            narrow_outputs(clip.make_mut());
        }
        for track in &mut filtered.tracks {
            for placement in &mut track.make_mut().placements {
                if let PlacedContent::Inline(clip) = &mut placement.content {
                    narrow_outputs(clip.make_mut());
                }
            }
        }
    }
    Ok(filtered)
}

impl RangeRows {
    pub(super) fn lower(
        project: &Project,
        request: &RangeRequest,
        filter: Option<&RangeFilter>,
        sample_rate: u32,
        root: Option<&Path>,
        full_facts: impl FnOnce() -> Result<Arc<Capabilities>, String>,
    ) -> Result<(Score, Self), String> {
        let exclude_tracks = filter.and_then(|f| f.exclude_tracks.as_ref());
        let dry = filter.is_some_and(|f| f.dry);
        if request.tracks.is_some() && exclude_tracks.is_some() {
            return Err("provide tracks or exclude_tracks, not both".into());
        }
        let mut indices = match (&request.tracks, exclude_tracks) {
            (Some(rows), _) if rows.is_empty() => {
                return Err("track subset must not be empty".into());
            }
            (Some(rows), _) => rows.clone(),
            (None, Some(excluded)) => {
                if let Some(index) = excluded.iter().find(|&&i| i >= project.tracks.len()) {
                    return Err(format!("track {index} out of range"));
                }
                let kept: Vec<usize> = (0..project.tracks.len())
                    .filter(|i| !excluded.contains(i))
                    .collect();
                if kept.is_empty() {
                    return Err("exclude_tracks removed every track".into());
                }
                kept
            }
            (None, None) => (0..project.tracks.len()).collect(),
        };
        indices.sort_unstable();
        indices.dedup();
        if let Some(index) = indices.last().filter(|&&i| i >= project.tracks.len()) {
            return Err(format!("track {index} out of range"));
        }
        let targeted = filter.is_some_and(RangeFilter::is_targeted);
        let scoped_project;
        let active_project = if let Some(filter) = filter.filter(|f| f.is_targeted()) {
            scoped_project = filter_authored_target(
                project,
                filter.clip_id,
                filter.placement_id,
                filter.instrument_id,
                filter.output_id,
            )?;
            &scoped_project
        } else {
            project
        };
        let mut rows = Self {
            projected: indices.len() != active_project.tracks.len(),
            cacheable: !targeted && !dry,
            indices,
            owners: Vec::new(),
            names: BTreeMap::new(),
        };
        let mut score = if rows.projected {
            let ids: Vec<_> = rows
                .indices
                .iter()
                .map(|&i| active_project.tracks[i].id)
                .collect();
            let selection =
                oc_engine::authored_routes::row_preview(active_project, &ids, sample_rate, root)?;
            let score = if request.stems {
                let (_, export) = selection
                    .lower_with_contributions()
                    .map_err(|e| e.to_string())?;
                if let Some(export) = export {
                    rows.index_sources(active_project, &export.contributions)?;
                    Some(export.score)
                } else {
                    None
                }
            } else {
                selection.lower().map_err(|e| e.to_string())?.1
            };
            // A muted selection owns the project clock but no audio sources.
            score.unwrap_or_else(|| Score {
                properties: active_project.properties(),
                ..crate::state::default_project()
            })
        } else if request.stems {
            let export = active_project
                .lower_with_contributions_and_capabilities(full_facts()?.as_ref())
                .map_err(|error| error.to_string())?;
            rows.index_sources(active_project, &export.contributions)?;
            export.score
        } else {
            active_project
                .lower_with_capabilities(ScorePurpose::Playback, full_facts()?.as_ref())
                .map_err(|error| error.to_string())?
        };
        if dry {
            for track in &mut score.tracks {
                track.effects.clear();
            }
            for bus in &mut score.buses {
                bus.effects.clear();
            }
            if let Some(master) = &mut score.master {
                master.effects.clear();
            }
        }
        Ok((score, rows))
    }

    pub(super) fn cache_key(&self) -> Option<&[usize]> {
        (self.cacheable && self.projected).then_some(&self.indices)
    }

    fn index_sources(&mut self, project: &Project, map: &ContributionMap) -> Result<(), String> {
        let rows: BTreeMap<_, _> = project
            .tracks
            .iter()
            .enumerate()
            .map(|(index, row)| (row.id, index))
            .collect();
        let owner = |id| {
            map.placements()
                .get(&id)
                .and_then(|p| rows.get(&p.row))
                .copied()
                .ok_or("Missing track for a rendered placement")
        };
        for source in map.sources() {
            let index = match &source.performance {
                Performance::Instrument { placement, .. } => owner(*placement)?,
                Performance::Sample { clips } => {
                    let mut occurrences = clips.iter().map(|clip| owner(clip.placement));
                    let row = occurrences.next().ok_or("Missing sample placement")??;
                    for next in occurrences {
                        if next? != row {
                            return Err("This sample is shared across rows. Try selecting a single row, or disable stems if its detector uses the same sample.".into());
                        }
                    }
                    row
                }
            };
            let selected = self.indices.binary_search(&index).is_ok();
            self.owners.push(selected.then_some(index));
            if selected {
                self.names
                    .entry(index)
                    .or_insert_with(|| project.tracks[index].name.clone());
            }
        }
        Ok(())
    }

    pub(super) fn publish(self, output: &mut RangeRenderOutput) -> Result<(), String> {
        output.tracks = self.indices;
        let mut grouped = BTreeMap::<usize, Vec<f32>>::new();
        for (slot, _, samples) in output.stems.drain(..) {
            let Some(&Some(index)) = self.owners.get(slot) else {
                if slot >= self.owners.len() {
                    return Err("Missing source for a rendered stem".into());
                }
                continue;
            };
            match grouped.entry(index) {
                std::collections::btree_map::Entry::Vacant(entry) => {
                    entry.insert(samples);
                }
                std::collections::btree_map::Entry::Occupied(mut entry) => {
                    if entry.get().len() != samples.len() {
                        return Err("Mismatched frame counts in row stems".into());
                    }
                    for (out, value) in entry.get_mut().iter_mut().zip(samples) {
                        *out += value;
                    }
                }
            }
        }
        output.stems = grouped
            .into_iter()
            .map(|(index, samples)| (index, self.names[&index].clone(), samples))
            .collect();
        Ok(())
    }
}
