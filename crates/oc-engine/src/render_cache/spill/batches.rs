//! Admit shared instrument outputs together before retaining any source PCM.

use crate::render_cache::helpers::shared_plugin_groups;
use crate::render_memory::PcmBudget;
use oc_dsl::ast::Project;

pub(in crate::render_cache) fn plan(
    lanes: &Project,
    targets: &[usize],
    costs: &[usize],
) -> Result<Vec<Vec<usize>>, String> {
    plan_with_budget(lanes, targets, costs, PcmBudget::default())
}

/// A row bounce retains one output while every batch is in flight.
pub(in crate::render_cache) fn plan_with_budget(
    lanes: &Project,
    targets: &[usize],
    costs: &[usize],
    reserved: PcmBudget,
) -> Result<Vec<Vec<usize>>, String> {
    if lanes.tracks.len() != targets.len() || targets.iter().any(|&track| track >= costs.len()) {
        return Err("Invalid offline spill source targets".into());
    }

    let mut parents: Vec<_> = (0..costs.len()).collect();
    // CLAP owners are keyed by preset for the whole request. Keep every
    // use of an owner in source order even when another multi-output group
    // couples a later use to an earlier destination.
    let mut owners = std::collections::HashMap::new();
    for group in shared_plugin_groups(lanes) {
        let preset = lanes.tracks[group[0]].preset.as_deref();
        let mut first = targets[group[0]];
        if let Some(name) = preset
            && lanes.presets.iter().any(|p| {
                p.name == name
                    && p.source.as_deref() == Some("clap")
                    && p.plugin
                        .as_deref()
                        .is_some_and(|id| !id.starts_with("builtin."))
            })
        {
            first = *owners.entry(name).or_insert(first);
        }
        for &lane in &group {
            let left = root(&mut parents, first);
            let right = root(&mut parents, targets[lane]);
            parents[left.max(right)] = left.min(right);
        }
    }
    // A source track can belong to several groups through its lowered lanes.
    // Order the connected units by their first track and keep members ordered.
    let mut units = vec![Vec::new(); costs.len()];
    for track in 0..costs.len() {
        units[root(&mut parents, track)].push(track);
    }

    let mut batches = Vec::new();
    let mut batch = Vec::new();
    let mut budget = reserved;
    for unit in units.into_iter().filter(|unit| !unit.is_empty()) {
        let frames = unit
            .iter()
            .try_fold(0usize, |total, &track| total.checked_add(costs[track]))
            .ok_or("Shared offline spill source length overflow")?;
        if let Err(error) = budget.stereo(frames, 1) {
            if batch.is_empty() {
                return Err(error);
            }
            finish_batch(&mut batches, &mut batch);
            budget = reserved;
            budget.stereo(frames, 1)?;
        }
        batch.extend(unit);
    }
    if !batch.is_empty() {
        finish_batch(&mut batches, &mut batch);
    }
    Ok(batches)
}

fn root(parents: &mut [usize], mut track: usize) -> usize {
    while parents[track] != track {
        parents[track] = parents[parents[track]];
        track = parents[track];
    }
    track
}

fn finish_batch(batches: &mut Vec<Vec<usize>>, batch: &mut Vec<usize>) {
    batch.sort_unstable();
    batches.push(std::mem::take(batch));
}

#[cfg(test)]
mod tests {
    use super::*;

    const HALF_BUDGET: usize = 64 * 1024 * 1024;

    fn lanes() -> Project {
        oc_dsl::parse(
            r#"@project
@preset shared
  source: vst3
  plugin: "example.multi"
@preset au_shared
  source: au
  plugin: "Apple: DLSMusicDevice"
@preset independent
  source: vst3
  plugin: "example.multi"
@track lead | preset: shared, instrument: keys/piano
  engine_params: {plugin_output_pair: 1}
@track separate_a | preset: independent, instrument: keys/piano
@track aux | preset: shared, instrument: keys/piano
  engine_params: {plugin_output_pair: 2}
@track au_lead | preset: au_shared, instrument: keys/piano
  engine_params: {plugin_output_pair: 1}
@track separate_b | preset: independent, instrument: keys/piano
@track au_aux | preset: au_shared, instrument: keys/piano
  engine_params: {plugin_output_pair: 2}
"#,
        )
        .unwrap()
    }

    #[test]
    fn spill_batches_keep_noncontiguous_shared_vst3_and_au_outputs_together() {
        let lanes = lanes();
        let costs = [
            HALF_BUDGET / 2,
            HALF_BUDGET,
            HALF_BUDGET / 2,
            HALF_BUDGET,
            HALF_BUDGET,
        ];
        // The VST3 and AU share no instance, but two of their lanes feed the
        // same track. All three destinations must be rendered as one unit.
        assert_eq!(
            plan(&lanes, &[0, 1, 2, 2, 4, 3], &costs).unwrap(),
            [vec![0, 2, 3], vec![1, 4]]
        );
    }

    #[test]
    fn independent_clap_lanes_keep_their_request_owner_in_order() {
        let mut project = lanes();
        let preset = project
            .presets
            .iter_mut()
            .find(|p| p.name == "independent")
            .unwrap();
        preset.source = Some("clap".into());
        let costs = [0, HALF_BUDGET, 0, HALF_BUDGET, HALF_BUDGET, 0];
        let batches = plan(&project, &[0, 1, 2, 3, 4, 5], &costs).unwrap();
        assert_eq!(batches, [vec![0, 1, 2, 4], vec![3, 5]]);
    }

    #[test]
    fn spill_batches_refuse_oversize_groups_and_invalid_targets() {
        let lanes = lanes();
        let targets = [0, 1, 2, 2, 4, 3];
        let shared = [HALF_BUDGET, 0, HALF_BUDGET, 1, 0];
        assert!(
            plan(&lanes, &targets, &shared)
                .unwrap_err()
                .contains("PCM buffer budget")
        );
        assert!(plan(&lanes, &targets[..5], &shared).is_err());
        assert!(plan(&lanes, &[0, 1, 2, 2, 4, 5], &shared).is_err());
    }

    #[test]
    fn spill_batches_preserve_order_without_shared_outputs() {
        let lanes = lanes();
        let costs = [HALF_BUDGET + 1; 6];
        let mut independent = lanes;
        for lane in &mut independent.tracks {
            lane.engine_params = None;
        }
        assert_eq!(
            plan(&independent, &[0, 1, 2, 3, 4, 5], &costs).unwrap(),
            [vec![0], vec![1], vec![2], vec![3], vec![4], vec![5]]
        );
    }
}
