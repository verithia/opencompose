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

/// One dry interval on the absolute source clock. Stateful instruments
/// advance to the interval. Independent voices can restart at a partition.
#[derive(Clone)]
pub(in crate::render_cache) struct DryWindow {
    pub range: Range<usize>,
    pub history: DryHistory,
}

#[derive(Clone)]
pub(in crate::render_cache) enum DryHistory {
    /// Upper bound from the effective patch, including damping and the
    /// last tick of a floating-point release.
    Independent {
        release_frames: u64,
    },
    /// Recoverable at a phrase boundary. A linked phrase may span many gates,
    /// so polyphonic partition costs cannot bound its replay.
    MonoPhrase,
    Sequential,
    /// A note-only native instrument that needs its original phase or voice
    /// history. The renderer skips idle clock spans and retains only the
    /// requested interval.
    SequentialNotes {
        first_note: u64,
    },
    /// The worker sees the original stereo width even after cropping.
    SoundFont(OnceLock<SourceWidth>),
}

impl DryWindow {
    pub(in crate::render_cache) fn recoverable(&self) -> bool {
        matches!(
            self.history,
            DryHistory::Independent { .. } | DryHistory::MonoPhrase
        )
    }
}

pub(in crate::render_cache) struct Program<'a> {
    pub(in crate::render_cache) project: &'a Project,
    pub(in crate::render_cache) targets: &'a [usize],
    pub(in crate::render_cache) proofs: &'a SourceProofPlan,
    pub(in crate::render_cache) synth_assets: Option<&'a source_horizon::SynthAssets>,
    pub(in crate::render_cache) prefix_end: Option<u64>,
    pub(in crate::render_cache) export_end: usize,
    pub(in crate::render_cache) pool: Arc<Mutex<oc_synth::sampler::SamplePool>>,
    /// Only independent dry programs may return compact, non-origin PCM.
    pub(in crate::render_cache) source_windows: Option<Vec<Option<DryWindow>>>,
    /// Resident spool capacity charged to each batch, in stereo frames.
    pub(in crate::render_cache) spool_frames: usize,
    pub(in crate::render_cache) prove_dependencies: bool,
    /// Oscillator work shared by all batches of one speculative render.
    pub(in crate::render_cache) eager_work_budget: Option<Mutex<f64>>,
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
            export_end: usize::MAX,
            source_windows: None,
            spool_frames: 0,
            prove_dependencies: false,
            eager_work_budget: None,
            pool: Arc::default(),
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

    pub(in crate::render_cache) fn with_sample_pool(
        mut self,
        pool: Arc<Mutex<oc_synth::sampler::SamplePool>>,
    ) -> Self {
        self.pool = pool;
        self
    }

    pub(in crate::render_cache) fn single_lane(&self, track: usize) -> Option<usize> {
        self.direct[track]
    }

    pub(super) fn is_unprocessed(&self, lane: usize) -> bool {
        self.chains[lane].effects.is_empty() && self.performance[lane].is_none()
    }

    pub(super) fn lane(&self, lane: usize) -> &[MidiEvent] {
        &self.by_lane[lane]
    }

    pub(in crate::render_cache) fn window(&self, lane: usize) -> Option<&DryWindow> {
        self.source_windows.as_ref()?[lane].as_ref()
    }

    /// Planning and execution use the same reservation. Independent synth and
    /// SoundFont lanes retain only the requested frames. Sequential sources
    /// can fall back to replay up to the input deadline. Keep both the source
    /// and its destination charged even when the buffers can move in place.
    pub(in crate::render_cache) fn retained_frames(
        &self,
        track: usize,
        full: usize,
        cost: usize,
    ) -> usize {
        if cost == full.saturating_mul(2)
            && let Some(lane) = self.single_lane(track)
            && let Some(window) = self.window(lane)
        {
            let frames = match window.history {
                DryHistory::Sequential if !window.range.is_empty() => window.range.end,
                _ => window.range.len(),
            };
            return 2 * frames.min(full);
        }
        cost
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
        let events = interpret::try_interpret_source_at(lanes.tracks(), &settings, None).unwrap();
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
