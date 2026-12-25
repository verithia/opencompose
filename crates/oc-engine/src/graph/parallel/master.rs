//! Offline master inserts form a grid of dependencies. A cell consumes the
//! previous insert's output for this block and the same insert's state from
//! the preceding block. A diagonal of the grid can run on the existing pool.

use super::*;
use crate::render_cancel::{self, CancelToken};

const MAX_BLOCKS: usize = 64;

/// Only transport and offsets are queued. PCM stays in the admitted output.
pub(crate) struct MasterBatch {
    blocks: Vec<(usize, PluginTransport)>,
    next_diagonal: usize,
}

pub(super) struct ConcurrentFlow<'a> {
    pub jobs: usize,
    pub run: &'a (dyn Fn() + Sync),
}

impl MasterBatch {
    pub(super) fn push(&mut self, start: usize, transport: &PluginTransport) {
        debug_assert!(self.blocks.len() < MAX_BLOCKS);
        self.blocks.push((start, transport.clone()));
    }

    pub(crate) fn full(&self) -> bool {
        self.blocks.len() == MAX_BLOCKS
    }

    /// Reserve at most one batch when the output is disposable warm-up.
    pub(crate) fn capacity_frames(&self, frames: usize, block_frames: usize) -> usize {
        frames
            .div_ceil(block_frames)
            .min(MAX_BLOCKS - self.blocks.len())
            * block_frames
    }

    pub(super) fn has_pending(&self) -> bool {
        self.next_diagonal < self.blocks.len()
    }

    /// While filling, the next input block is not available until the
    /// current flow joins. During drain there are no more input blocks.
    pub(super) fn advance(
        &mut self,
        chain: &mut EffectChain,
        output: &mut [f32],
        rate: u32,
        workers: &mut BlockWorkers,
        flow: ConcurrentFlow<'_>,
    ) -> Result<(), crate::block_workers::BlockWorkError> {
        let diagonal = self.next_diagonal;
        let count = self.blocks.len();
        let first = (diagonal + 1).saturating_sub(count);
        let last = chain.effects.len().min(diagonal + 1);
        let oldest = diagonal + 1 - last;
        let end = output.len();
        let mut tail = &mut output[self.blocks[oldest].0..];
        let mut audio: [&mut [f32]; MAX_BLOCKS] = std::array::from_fn(|_| &mut [][..]);
        for (i, pcm) in audio.iter_mut().enumerate().take(last - first) {
            let block = oldest + i;
            let samples = self.blocks.get(block + 1).map_or(end, |b| b.0) - self.blocks[block].0;
            (*pcm, tail) = tail.split_at_mut(samples);
        }
        let audition = chain.audition.as_ref();
        let effects = DisjointSlice::new(&mut chain.effects);
        let blocks = DisjointSlice::new(&mut audio[..last - first]);
        let clocks = &self.blocks;
        let cells = last - first;
        workers.dispatch(cells + flow.jobs, &|job| {
            // Start one flow runner alongside the first insert, even when
            // the chain alone could occupy the whole pool.
            let lead = usize::from(flow.jobs > 0);
            if job < lead || job >= cells + lead {
                (flow.run)();
                return;
            }
            let insert = first + (job - lead);
            let block = diagonal - insert;
            // SAFETY: within one dispatch each index in either slice is
            // unique. The dispatch joins before either index is reused.
            let (fx, pcm) = unsafe { (effects.get(insert), blocks.get(block - oldest)) };
            let transport = &clocks[block].1;
            if let Some(audition) = audition {
                effect_blocks::process_audition_effect(
                    fx.as_mut(),
                    pcm,
                    EffectInputs {
                        key: None,
                        control: None,
                    },
                    rate,
                    Some(transport),
                    transport.sample_pos,
                    &audition.windows[insert],
                );
            } else {
                process_effect_aligned(fx.as_mut(), pcm, None, rate, Some(transport));
            }
        })?;
        self.next_diagonal += 1;
        Ok(())
    }

    pub(crate) fn finish(
        &mut self,
        graph: &mut AudioGraph,
        output: &mut [f32],
        workers: &mut BlockWorkers,
        cancel: Option<&CancelToken>,
    ) -> Result<(), String> {
        if self.blocks.is_empty() {
            return Ok(());
        }
        let _timer = crate::stage_log::stage("master drain and fader");
        let rate = graph.sample_rate;
        while self.next_diagonal < self.blocks.len() + graph.master_chain.effects.len() - 1 {
            if render_cancel::stopped(cancel) {
                return Err(render_cancel::cancelled());
            }
            self.advance(
                &mut graph.master_chain,
                output,
                rate,
                workers,
                ConcurrentFlow {
                    jobs: 0,
                    run: &|| {},
                },
            )
            .map_err(|error| error.to_string())?;
        }
        let ramp_frames = gain_ramp::ramp_frames(rate);
        let end = output.len();
        for (index, (offset, _)) in self.blocks.iter().enumerate() {
            let stop = self.blocks.get(index + 1).map_or(end, |b| b.0);
            let block = &mut output[*offset..stop];
            AudioGraph::apply_master_gain(
                block,
                &mut graph.ramps.master,
                graph.master_gain,
                ramp_frames,
            );
        }
        self.blocks.clear();
        self.next_diagonal = 0;
        Ok(())
    }
}

impl AudioGraph {
    /// Eligibility requires a self-contained, offline chain. Side inputs,
    /// metering and live control snapshots belong to their original block.
    /// The offline caller has already ruled out captures and hosted inserts.
    pub(crate) fn offline_master_batch(&self) -> Option<MasterBatch> {
        let chain = &self.master_chain;
        (chain.effects.len() >= 2
            && chain.effects.len() <= MAX_BLOCKS
            && chain.ramps.is_empty()
            && !chain.has_sidechain()
            && !chain.has_control_inputs()
            && self.live_controls.is_none()
            && self.preset_macros.is_none()
            && self.spectrum_target.is_none())
        .then(|| MasterBatch {
            blocks: Vec::with_capacity(MAX_BLOCKS),
            next_diagonal: 0,
        })
    }
}
