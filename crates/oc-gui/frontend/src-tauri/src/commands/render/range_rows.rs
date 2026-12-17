//! Range tools address rows in the document. Select before lowering so that
//! shared samples, repeated placements and detector-only paths stay distinct.
use super::RangeRequest;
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
    // One entry per physical source, excluding detector-only inputs.
    owners: Vec<Option<usize>>,
    names: BTreeMap<usize, String>,
}

impl RangeRows {
    pub(super) fn lower(
        project: &Project,
        request: &RangeRequest,
        sample_rate: u32,
        root: Option<&Path>,
        full_facts: impl FnOnce() -> Result<Arc<Capabilities>, String>,
    ) -> Result<(Score, Self), String> {
        let mut indices = match &request.tracks {
            Some(rows) if rows.is_empty() => return Err("track subset must not be empty".into()),
            Some(rows) => rows.clone(),
            None => (0..project.tracks.len()).collect(),
        };
        indices.sort_unstable();
        indices.dedup();
        if let Some(index) = indices.last().filter(|&&i| i >= project.tracks.len()) {
            return Err(format!("track {index} out of range"));
        }
        let mut rows = Self {
            projected: indices.len() != project.tracks.len(),
            indices,
            owners: Vec::new(),
            names: BTreeMap::new(),
        };
        let score = if rows.projected {
            let ids: Vec<_> = rows.indices.iter().map(|&i| project.tracks[i].id).collect();
            let selection =
                oc_engine::authored_routes::row_preview(project, &ids, sample_rate, root)?;
            let score = if request.stems {
                let (_, export) = selection
                    .lower_with_contributions()
                    .map_err(|e| e.to_string())?;
                if let Some(export) = export {
                    rows.index_sources(project, &export.contributions)?;
                    Some(export.score)
                } else {
                    None
                }
            } else {
                selection.lower().map_err(|e| e.to_string())?.1
            };
            // A muted selection owns the project clock but no audio sources.
            score.unwrap_or_else(|| Score {
                properties: project.properties(),
                ..crate::state::default_project()
            })
        } else if request.stems {
            let export = project
                .lower_with_contributions_and_capabilities(full_facts()?.as_ref())
                .map_err(|error| error.to_string())?;
            rows.index_sources(project, &export.contributions)?;
            export.score
        } else {
            project
                .lower_with_capabilities(ScorePurpose::Playback, full_facts()?.as_ref())
                .map_err(|error| error.to_string())?
        };
        Ok((score, rows))
    }

    pub(super) fn cache_key(&self) -> Option<&[usize]> {
        self.projected.then_some(&self.indices)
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
