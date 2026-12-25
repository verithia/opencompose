//! Offline master inserts form a grid of dependencies. A cell consumes the
//! previous insert's output for this block and the same insert's state from
//! the preceding block. A diagonal of the grid can run on the existing pool.

use super::*;
use crate::render_cancel::{self, CancelToken};

const MAX_BLOCKS: usize = 64;

/// Only transport and offsets are queued. PCM stays in the admitted output.
pub(crate) struct MasterBatch {
    blocks: Vec<(usize, PluginTransport)>,
}

impl MasterBatch {
    pub(super) fn push(&mut self, start: usize, transport: &PluginTransport) {
        debug_assert!(self.blocks.len() < MAX_BLOCKS);
        self.blocks.push((start, transport.clone()));
    }

    pub(crate) fn full(&self) -> bool {
        self.blocks.len() == MAX_BLOCKS
    }

    pub(crate) fn finish(
        &mut self,
        graph: &mut AudioGraph,
        output: &mut [f32],
        workers: &mut BlockWorkers,
        cancel: Option<&CancelToken>,
    ) -> Result<(), String> {
        let Some(&(start, _)) = self.blocks.first() else {
            return Ok(());
        };
        let _timer = crate::stage_log::stage("master chain");
        let count = self.blocks.len();
        let end = output.len();
        let mut tail = &mut output[start..];
        let mut audio: [&mut [f32]; MAX_BLOCKS] = std::array::from_fn(|_| &mut [][..]);
        for (i, (offset, transport)) in self.blocks.iter().enumerate() {
            let samples = self.blocks.get(i + 1).map_or(end, |b| b.0) - offset;
            graph
                .master_chain
                .boundary
                .admit(samples, Some(transport))
                .map_err(|e| e.to_string())?;
            (audio[i], tail) = tail.split_at_mut(samples);
        }
        let rate = graph.sample_rate;
        let audition = graph.master_chain.audition.as_ref();
        let effects = DisjointSlice::new(&mut graph.master_chain.effects);
        let blocks = DisjointSlice::new(&mut audio[..count]);
        for diagonal in 0..count + effects.len() - 1 {
            if render_cancel::stopped(cancel) {
                return Err(render_cancel::cancelled());
            }
            let first = (diagonal + 1).saturating_sub(count);
            let last = effects.len().min(diagonal + 1);
            workers
                .dispatch(last - first, &|job| {
                    let insert = first + job;
                    let block = diagonal - insert;
                    // SAFETY: within one dispatch each index in either slice is
                    // unique. The dispatch joins before either index is reused.
                    let (fx, pcm) = unsafe { (effects.get(insert), blocks.get(block)) };
                    let transport = &self.blocks[block].1;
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
                })
                .map_err(|e| e.to_string())?;
        }
        let ramp_frames = gain_ramp::ramp_frames(rate);
        for block in &mut audio[..count] {
            AudioGraph::apply_master_gain(
                block,
                &mut graph.ramps.master,
                graph.master_gain,
                ramp_frames,
            );
        }
        self.blocks.clear();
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
        })
    }
}
