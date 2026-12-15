//! Temporarily separate an independent native master from a sampler prefix.
//! The graph still performs every sum, tap, delay and bus in its usual order.
//! Its placeholder master has no effects and a unity fader.

use super::*;

pub(crate) struct SamplerMaster {
    chain: EffectChain,
    gain: f32,
    ramp: GainRamp,
    rate: u32,
}

impl AudioGraph {
    /// Only for the offline sampler whitelist. No external processor, live
    /// input, detector or capture is allowed to cross this block boundary.
    pub(crate) fn take_sampler_master(
        &mut self,
        frames: usize,
    ) -> Result<Option<SamplerMaster>, String> {
        if self.master_chain.effects.is_empty()
            || self.master_chain.has_sidechain()
            || self.master_chain.has_control_inputs()
            || self.live_controls.is_some()
            || self.preset_macros.is_some()
            || self.spectrum.is_some()
        {
            return Ok(None);
        }
        self.master_chain
            .prepare_block(frames)
            .map_err(PreparationError::DevicePreparation)
            .map_err(|error| error.to_string())?;
        self.master_chain.set_streaming_idle_gate(false);
        Ok(Some(SamplerMaster {
            chain: std::mem::take(&mut self.master_chain),
            gain: std::mem::replace(&mut self.master_gain, 1.0),
            ramp: std::mem::take(&mut self.ramps.master),
            rate: self.sample_rate,
        }))
    }
}

impl SamplerMaster {
    pub(crate) fn process(
        &mut self,
        output: &mut [f32],
        transport: &PluginTransport,
        cancel: Option<&crate::render_cancel::CancelToken>,
    ) -> Result<(), String> {
        let empty = HashMap::new();
        self.chain
            .try_process_with_inputs(output, &empty, &empty, self.rate, Some(transport))
            .map_err(|error| error.to_string())?;
        AudioGraph::apply_master_gain(
            output,
            &mut self.ramp,
            self.gain,
            gain_ramp::ramp_frames(self.rate),
        );
        crate::processing_failure::chain(&self.chain, cancel).map_err(|error| error.to_string())
    }

    pub(crate) fn restore(self, graph: &mut AudioGraph) {
        graph.master_chain = self.chain;
        graph.master_gain = self.gain;
        graph.ramps.master = self.ramp;
    }
}
