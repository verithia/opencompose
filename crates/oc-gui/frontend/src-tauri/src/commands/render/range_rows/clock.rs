//! Stable authored identities for the physical taps retained by a range.

use crate::render_clock::{
    AttributionLimit, MAX_OUTPUTS, MAX_ROWS, RenderOutput, RenderSource, RenderTap, RenderValidity,
};
use oc_dsl::authored::{
    Project,
    lowering::contributions::{ContributionMap, MixOwner, Performance, Routing, Stage, Target},
};
use oc_engine::render_cache::RangeTrackTiming;

pub(super) struct RowClock {
    rows: Vec<RenderSource>,
    slots: Vec<Option<(usize, usize)>>,
}

impl RowClock {
    pub(super) fn new(
        project: &Project,
        map: &ContributionMap,
        owners: &[Option<usize>],
    ) -> Result<Self, String> {
        if project.tracks.len() > MAX_ROWS || map.sources().len() > MAX_OUTPUTS {
            return Err("The synchronized capture exceeds its row or output limit".into());
        }
        let mut rows = project
            .tracks
            .iter()
            .enumerate()
            .map(|(index, row)| RenderSource {
                tap: RenderTap::VisibleRowTrackOutputs,
                validity: if row.muted {
                    RenderValidity::Muted
                } else {
                    RenderValidity::Absent
                },
                track_index: Some(index),
                bus: None,
                detector: None,
                stage: None,
                owner_id: Some(row.id.0),
                outputs: Vec::new(),
                attribution_limits: Vec::new(),
                mix_sum_member: false,
            })
            .collect::<Vec<_>>();
        let mut slots = Vec::with_capacity(owners.len());
        let mut id_count = 0;
        for (source, owner) in map.sources().iter().zip(owners) {
            let Some(row_index) = *owner else {
                slots.push(None);
                continue;
            };
            let row = &mut rows[row_index];
            let (placement_ids, instrument_id, preset_id) = match &source.performance {
                Performance::Instrument {
                    placement,
                    id,
                    preset,
                    ..
                } => (vec![placement.0], Some(id.0), Some(preset.0)),
                Performance::Sample { clips } => {
                    let mut placements = std::collections::BTreeSet::new();
                    for clip in clips {
                        placements.insert(clip.placement.0);
                        if placements.len() + id_count > MAX_OUTPUTS {
                            return Err(
                                "The synchronized capture exceeds its placement limit".into()
                            );
                        }
                    }
                    (placements.into_iter().collect(), None, None)
                }
            };
            id_count += placement_ids.len();
            if id_count > MAX_OUTPUTS {
                return Err("The synchronized capture exceeds its placement limit".into());
            }
            let output = RenderOutput {
                clip_id: source.clip.0,
                placement_ids,
                instrument_id,
                preset_id,
                output_id: None,
                port: instrument_id.map(|_| 1),
                captured: source.main.is_some(),
                timing: None,
            };
            if matches!(source.main, None | Some(Routing::Disconnected)) {
                add_limit(row, AttributionLimit::Disconnected);
            }
            slots.push(Some((row_index, row.outputs.len())));
            row.outputs.push(output);
        }
        for stage in map.stages() {
            let Stage::Input {
                owner:
                    MixOwner::Additional {
                        source,
                        output,
                        port,
                    },
                ..
            } = *stage
            else {
                continue;
            };
            let Some((row_index, slot)) = slots.get(source).copied().flatten() else {
                continue;
            };
            let row = &mut rows[row_index];
            let main = &row.outputs[slot];
            id_count += main.placement_ids.len();
            if id_count > MAX_OUTPUTS {
                return Err("The synchronized capture exceeds its output limit".into());
            }
            row.outputs.push(RenderOutput {
                output_id: Some(output.0),
                port: Some(port),
                captured: false,
                ..main.clone()
            });
            add_limit(row, AttributionLimit::AdditionalOutput);
        }
        for edge in map.edges() {
            let source = match map.owner(edge) {
                Some(MixOwner::Main(source) | MixOwner::Additional { source, .. }) => source,
                _ => continue,
            };
            let Some((row, _)) = slots.get(source).copied().flatten() else {
                continue;
            };
            if let Target::Bus(bus) = edge.target {
                let limit = match map.stages().get(bus) {
                    Some(Stage::Detector { .. }) => AttributionLimit::DetectorFeed,
                    Some(Stage::Sink) => continue,
                    _ => AttributionLimit::BusOrSend,
                };
                add_limit(&mut rows[row], limit);
            }
        }
        for row in &mut rows {
            if row.outputs.len() > 1 {
                add_limit(row, AttributionLimit::MultipleOutputs);
            }
            row.attribution_limits.sort_unstable();
        }
        Ok(Self { rows, slots })
    }

    pub(super) fn captures(&self, slot: usize) -> bool {
        self.slots[slot].is_some_and(|(row, output)| self.rows[row].outputs[output].captured)
    }

    pub(super) fn dependencies(
        &self,
        tracks: &[oc_engine::render_cache::TapDependencies],
    ) -> Vec<oc_engine::render_cache::TapDependencies> {
        use oc_engine::render_cache::{DependencyIssue, TapDependencies};
        let mut rows = vec![TapDependencies::new(); self.rows.len()];
        for (index, slot) in self.slots.iter().enumerate() {
            if let Some((row, _)) = *slot
                && self.captures(index)
            {
                if let Some(proof) = tracks.get(index) {
                    rows[row].include(proof);
                } else {
                    rows[row].issue(DependencyIssue::GraphUnavailable);
                }
            }
        }
        rows
    }

    pub(super) fn sources(&self, timing: &[RangeTrackTiming]) -> Vec<RenderSource> {
        let mut rows = self.rows.clone();
        for (index, slot) in self.slots.iter().enumerate() {
            if let Some((row, output)) = *slot
                && self.captures(index)
            {
                rows[row].outputs[output].timing = timing.get(index).copied();
            }
        }
        rows
    }
}

fn add_limit(row: &mut RenderSource, limit: AttributionLimit) {
    if !row.attribution_limits.contains(&limit) {
        row.attribution_limits.push(limit);
    }
}
