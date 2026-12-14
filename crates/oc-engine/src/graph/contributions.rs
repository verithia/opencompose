//! Optional, one-shot offline contribution taps. Nothing here owns devices or
//! participates in streaming. All coordinates refer to the paired score.
use super::*;
use crate::render_cancel::CancelToken;
use oc_dsl::authored::{
    BusId, ClipId, TrackId,
    lowering::contributions::{ContributionMap, EdgeId, MixOwner, Stage, Target},
};
use std::collections::BTreeMap;

mod budget;
mod plan;

/// A shared output remains indivisible for its whole active lifetime.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub enum ContributionOwner {
    Row(TrackId),
    Shared(Arc<[TrackId]>),
    Bus(BusId),
}

/// One additive stereo plane on the pre-master timeline. The graph can
/// coalesce equal sends into a single physical route. Keep all their IDs.
#[derive(Debug)]
pub struct Contribution {
    pub owner: ContributionOwner,
    pub edges: Vec<EdgeId>,
    pub samples: Vec<f32>,
}

/// A verified, immutable offline pass. All planes contain interleaved
/// stereo samples with the same frame count as the finished mix.
#[derive(Debug)]
pub struct ContributionRender {
    sample_rate: u32,
    mix: Vec<f32>,
    pre_master: Vec<f32>,
    contributors: Vec<Contribution>,
    peak_error: f64,
    peak_bound: f64,
    map: ContributionMap,
}

impl ContributionRender {
    pub fn sample_rate(&self) -> u32 {
        self.sample_rate
    }

    /// The ordinary finished mix, after master processing and export gain.
    pub fn mix(&self) -> &[f32] {
        &self.mix
    }

    /// Bit-exact sum of the terminal routes in graph order, before master DSP.
    pub fn pre_master(&self) -> &[f32] {
        &self.pre_master
    }

    /// Add in this order to reconstruct `pre_master` within the checked bound.
    pub fn contributors(&self) -> &[Contribution] {
        &self.contributors
    }

    /// Maximum absolute error when adding the grouped f32 planes in order.
    pub fn peak_error(&self) -> f64 {
        self.peak_error
    }

    /// Largest sample-specific forward error bound, in linear amplitude.
    pub fn peak_bound(&self) -> f64 {
        self.peak_bound
    }

    pub fn map(&self) -> &ContributionMap {
        &self.map
    }
}

#[derive(Clone, Copy)]
enum Terminal {
    Owner(usize),
    Helper,
    Sink,
}

struct MasterSum {
    name: String,
    // Physical helper inputs coalesce only at equal source, tap and pan.
    inputs: HashMap<(usize, bool, u64), (usize, f64)>,
    // Indexed after auxiliary output separation and send coalescing.
    sends: HashMap<(usize, usize), Option<(usize, usize)>>,
    replay: Vec<f32>,
    checked: bool,
}

pub(crate) struct Capture {
    planes: Vec<Contribution>,
    direct: Vec<Option<usize>>,
    buses: HashMap<String, BTreeMap<usize, Terminal>>,
    helper: Option<MasterSum>,
    budget: usize,
    estimated_planes: usize,
    source_frames: usize,
    source_planes: usize,
    program_frames: Option<usize>,
    normalization_rate: Option<u32>,
    cancel: Option<CancelToken>,
    reference: Vec<f32>,
    magnitude: Vec<f64>,
    terms: usize,
    error: Option<&'static str>,
    verified: bool,
}

const BLOCK: usize = 8192;

impl Capture {
    pub(super) fn worker_failed(&mut self) {
        let failure = "Contribution bus worker panicked";
        self.error = Some(failure);
        crate::render_warnings::offline_failure(failure.into());
    }

    fn stopped(&self) -> bool {
        self.error.is_some() || crate::render_cancel::stopped(self.cancel.as_ref())
    }

    /// Apply the same send gains after the envelope. A fresh offline graph
    /// starts with settled gains and empty PDC lines, so a delay is exactly
    /// a stereo offset. The real send and delay state are never modified.
    pub(super) fn send(
        &mut self,
        key: (usize, usize),
        source: &[f32],
        pan: (f32, f32),
        amount: f32,
    ) {
        let Some(helper) = &mut self.helper else {
            return;
        };
        let Some(binding) = helper.sends.get_mut(&key) else {
            return;
        };
        let Some((owner, shift)) = binding.take() else {
            self.error = Some("duplicate master helper contribution");
            return;
        };
        let length = source.len().min(helper.replay.len().saturating_sub(shift));
        let mut scratch = [0.0; BLOCK];
        let mut ramp = GainRamp::settled(amount);
        self.terms += 1;
        for (i, input) in source[..length].chunks(BLOCK).enumerate() {
            if crate::render_cancel::stopped(self.cancel.as_ref()) {
                return;
            }
            let start = shift + i * BLOCK;
            let range = start..start + input.len();
            let block = &mut scratch[..input.len()];
            block.fill(0.0);
            mix_send(input, block, pan, &mut ramp, None);
            sum_buffer(&mut helper.replay[range.clone()], block, 1.0);
            sum_buffer(&mut self.planes[owner].samples[range.clone()], block, 1.0);
            add_magnitude(&mut self.magnitude[range], block);
        }
    }

    pub(super) fn direct(&mut self, track: usize, samples: &[f32]) {
        if let Some(owner) = self.direct.get_mut(track).and_then(Option::take) {
            self.terminal(Terminal::Owner(owner), samples);
        } else {
            self.error = Some("unbound direct contribution");
        }
    }

    pub(super) fn bus(&mut self, name: &str, route: usize, samples: &[f32]) {
        match self.buses.get_mut(name).and_then(|b| b.remove(&route)) {
            Some(binding) => self.terminal(binding, samples),
            None => self.error = Some("unbound terminal bus contribution"),
        }
    }

    fn terminal(&mut self, binding: Terminal, samples: &[f32]) {
        if samples.len() < self.reference.len() {
            self.error = Some("short terminal contribution");
            return;
        }
        self.terms += 1;
        for (i, input) in samples[..self.reference.len()].chunks(BLOCK).enumerate() {
            if self.stopped() {
                return;
            }
            let start = i * BLOCK;
            let range = start..start + input.len();
            match binding {
                Terminal::Owner(owner) => {
                    sum_buffer(&mut self.planes[owner].samples[range.clone()], input, 1.0);
                    add_magnitude(&mut self.magnitude[range.clone()], input);
                }
                Terminal::Helper => {
                    let Some(helper) = &mut self.helper else {
                        self.error = Some("missing master helper");
                        return;
                    };
                    if !identical(&helper.replay[range.clone()], input) {
                        self.error =
                            Some("master helper inputs do not reconstruct its delayed output");
                        return;
                    }
                    helper.checked = true;
                }
                Terminal::Sink => {
                    if input.iter().any(|s| *s != 0.0) {
                        self.error = Some("audible contribution sink");
                        return;
                    }
                }
            }
            // Match the graph's actual summation order, including the rounded
            // helper output exactly once, independently of plane grouping.
            sum_buffer(&mut self.reference[range], input, 1.0);
        }
    }

    pub(super) fn verify(&mut self, pre_master: &[f32]) {
        if self.stopped() {
            return;
        }
        // Silence and exact cancellation can conceal skipped routing. Every
        // live physical edge must have consumed its own binding exactly once.
        if self.direct.iter().any(Option::is_some)
            || self.buses.values().any(|routes| !routes.is_empty())
            || self
                .helper
                .as_ref()
                .is_some_and(|h| !h.checked || h.sends.values().any(Option::is_some))
        {
            self.error = Some("missing contribution tap");
            return;
        }
        for (i, block) in self.reference.chunks(BLOCK).enumerate() {
            if self.stopped() {
                return;
            }
            let start = i * BLOCK;
            if !pre_master
                .get(start..start + block.len())
                .is_some_and(|actual| identical(block, actual))
            {
                self.error = Some("terminal contributions do not reconstruct pre-master audio");
                return;
            }
        }
        self.verified = true;
    }

    pub(crate) fn check(&self) -> Result<(), String> {
        if let Some(error) = self.error {
            return Err(error.into());
        }
        if !self.verified {
            return Err("incomplete contribution pass".into());
        }
        Ok(())
    }

    pub(crate) fn finish(
        self,
        mix: Vec<f32>,
        sample_rate: u32,
        map: ContributionMap,
    ) -> Result<ContributionRender, String> {
        self.check()?;
        if self.reference.len() != mix.len() {
            return Err("incomplete contribution pass".into());
        }
        // Each addition tree has depth at most n. Bound their difference
        // by twice gamma(n) times the sum of absolute physical inputs.
        let n = (self.terms + self.planes.len()) as f64;
        let nu = n * f64::from(f32::EPSILON) / 2.0;
        if nu >= 1.0 {
            return Err("too many terminals for f32 conservation".into());
        }
        let scale = 2.0 * nu / (1.0 - nu);
        let mut peak_error = 0.0_f64;
        let mut peak_bound = 0.0_f64;
        let mut scratch = [0.0; BLOCK];
        for (i, reference) in self.reference.chunks(BLOCK).enumerate() {
            if crate::render_cancel::stopped(self.cancel.as_ref()) {
                return Err(crate::render_cancel::cancelled());
            }
            let start = i * BLOCK;
            let range = start..start + reference.len();
            let sum = &mut scratch[..reference.len()];
            sum.fill(0.0);
            for plane in &self.planes {
                if crate::render_cancel::stopped(self.cancel.as_ref()) {
                    return Err(crate::render_cancel::cancelled());
                }
                sum_buffer(sum, &plane.samples[range.clone()], 1.0);
            }
            for (j, (&sample, &expected)) in sum.iter().zip(reference).enumerate() {
                let error = (f64::from(sample) - f64::from(expected)).abs();
                let bound = scale * self.magnitude[start + j];
                if !mix[start + j].is_finite()
                    || !error.is_finite()
                    || !bound.is_finite()
                    || error > bound
                {
                    return Err("grouped contributions exceed the f32 reconstruction bound".into());
                }
                peak_error = peak_error.max(error);
                peak_bound = peak_bound.max(bound);
            }
        }
        Ok(ContributionRender {
            sample_rate,
            mix,
            pre_master: self.reference,
            contributors: self.planes,
            peak_error,
            peak_bound,
            map,
        })
    }
}

fn identical(a: &[f32], b: &[f32]) -> bool {
    a.len() == b.len() && a.iter().zip(b).all(|(a, b)| a.to_bits() == b.to_bits())
}

fn add_magnitude(target: &mut [f64], samples: &[f32]) {
    for (x, y) in target.iter_mut().zip(samples) {
        *x += f64::from(y.abs());
    }
}

#[cfg(test)]
mod tests;
