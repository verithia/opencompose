//! One interpreted lane timeline shared by every admitted PCM batch.
use super::*;
use crate::graph::EffectChain;
use crate::render_cache::window::mono_proof::SourceProofPlan;
use oc_synth::performance::ScheduledCommand;
use std::sync::Mutex;

#[derive(Default)]
pub(in crate::render_cache) struct Inputs {
    pub(in crate::render_cache) chains: Vec<EffectChain>,
    pub(in crate::render_cache) performance: Vec<Option<Vec<ScheduledCommand>>>,
    pub(in crate::render_cache) events: Vec<MidiEvent>,
}

pub(in crate::render_cache) struct Program<'a> {
    pub(in crate::render_cache) project: &'a Project,
    pub(in crate::render_cache) targets: &'a [usize],
    pub(in crate::render_cache) proofs: &'a SourceProofPlan,
    pub(in crate::render_cache) synth_assets: Option<&'a source_horizon::SynthAssets>,
    pub(in crate::render_cache) prefix_end: Option<u64>,
    pub(in crate::render_cache) pool: Mutex<oc_synth::sampler::SamplePool>,
    by_lane: Vec<Vec<MidiEvent>>,
    direct: Vec<Option<usize>>,
    chains: Vec<EffectChain>,
    performance: Vec<Option<Vec<ScheduledCommand>>>,
}

impl<'a> Program<'a> {
    pub(in crate::render_cache) fn new(
        project: &'a Project,
        targets: &'a [usize],
        inputs: Inputs,
        proofs: &'a SourceProofPlan,
        tracks: usize,
    ) -> Self {
        let mut by_lane = vec![Vec::new(); targets.len()];
        for event in inputs.events {
            by_lane[event.track_index].push(event);
        }
        let mut direct = vec![None; tracks];
        let mut seen = vec![false; tracks];
        for (lane, &track) in targets.iter().enumerate() {
            direct[track] = (!seen[track]).then_some(lane);
            seen[track] = true;
        }
        Self {
            project,
            targets,
            by_lane,
            direct,
            proofs,
            synth_assets: None,
            prefix_end: None,
            pool: Mutex::default(),
            chains: inputs.chains,
            performance: inputs.performance,
        }
    }

    pub(in crate::render_cache) fn with_synth_assets(
        mut self,
        assets: &'a source_horizon::SynthAssets,
    ) -> Self {
        self.synth_assets = Some(assets);
        self
    }

    pub(in crate::render_cache) fn with_prefix_end(mut self, end: Option<u64>) -> Self {
        self.prefix_end = end;
        self
    }

    pub(super) fn single_lane(&self, track: usize) -> Option<usize> {
        self.direct[track]
    }

    pub(super) fn is_unprocessed(&self, lane: usize) -> bool {
        self.chains[lane].effects.is_empty() && self.performance[lane].is_none()
    }

    pub(super) fn lane(&self, lane: usize) -> &[MidiEvent] {
        &self.by_lane[lane]
    }

    /// Batch planning assigns each target exactly once. Move every insert,
    /// performance command and event with its owner, keeping lane indices
    /// stable for grouped plug-ins.
    pub(in crate::render_cache) fn take_batch(&mut self, tracks: &[usize]) -> Inputs {
        let mut selected = vec![false; self.direct.len()];
        for &track in tracks {
            selected[track] = true;
        }
        let mut inputs = Inputs {
            chains: Vec::with_capacity(self.targets.len()),
            performance: Vec::with_capacity(self.targets.len()),
            events: Vec::new(),
        };
        for (lane, &track) in self.targets.iter().enumerate() {
            if selected[track] {
                inputs.chains.push(std::mem::take(&mut self.chains[lane]));
                inputs.performance.push(self.performance[lane].take());
                inputs.events.append(&mut self.by_lane[lane]);
            } else {
                inputs.chains.push(EffectChain::new());
                inputs.performance.push(None);
            }
        }
        inputs
    }
}

#[cfg(test)]
pub(super) struct Fixture<'a> {
    lanes: crate::source_lanes::LanePlan<'a>,
    inputs: Option<Inputs>,
    proofs: SourceProofPlan,
    tracks: usize,
}

#[cfg(test)]
impl<'a> Fixture<'a> {
    pub(super) fn new(project: &'a Project, sample_rate: u32) -> Self {
        let lanes = crate::source_lanes::plan(project).unwrap();
        let settings = InterpretSettings {
            sample_rate,
            ..Default::default()
        };
        let events = interpret::try_interpret_render_at(
            &note_source_project(lanes.tracks()),
            &settings,
            None,
        )
        .unwrap();
        let proofs = SourceProofPlan::new(lanes.tracks(), vec![None; lanes.targets.len()], None);
        let chains = lanes
            .tracks()
            .tracks
            .iter()
            .map(|lane| {
                crate::source_lanes::effect_chain_with_resources(project, lane, sample_rate, None)
                    .unwrap()
            })
            .collect();
        let performance =
            prepare_performance_tracks(lanes.tracks(), sample_rate, &HashMap::new()).unwrap();
        let inputs = Some(Inputs {
            chains,
            performance,
            events,
        });
        Self {
            lanes,
            inputs,
            proofs,
            tracks: project.tracks.len(),
        }
    }
    pub(super) fn program(&mut self) -> Program<'_> {
        Program::new(
            self.lanes.tracks(),
            &self.lanes.targets,
            self.inputs.take().unwrap(),
            &self.proofs,
            self.tracks,
        )
    }
}
