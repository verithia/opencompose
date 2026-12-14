//! Conservative bounds before extending source PCM, allocating delay lines
//! and preparing the one-shot graph. Device internals and assets are separate.
use super::*;

const OVERFLOW: &str = "contribution PCM size overflow";

impl Capture {
    pub(crate) fn admit(&self, frames: usize) -> Result<usize, String> {
        self.admit_with_delays(frames, 0)
    }

    fn admit_with_delays(&self, frames: usize, delay_frames: usize) -> Result<usize, String> {
        let frames = frames.max(self.source_frames);
        let mut planes = frames
            .checked_mul(self.estimated_planes)
            .and_then(|n| n.checked_add(delay_frames))
            .ok_or(OVERFLOW)?;
        if self.program_frames.is_some_and(|program| frames > program) {
            // A source or auxiliary Vec may keep twice its original capacity
            // after a short tail, alignment shift or graph padding resize.
            planes = planes
                .checked_add(frames.checked_mul(self.source_planes).ok_or(OVERFLOW)?)
                .ok_or(OVERFLOW)?;
        }
        if let Some(rate) = self.normalization_rate {
            // Stereo f32 frames and mono f64 samples both occupy eight bytes.
            // Retain the graph estimate while allowing for original, previous
            // and current limiter passes (including lookahead growth), two
            // f64 input channels and the meter's 48 kHz filters/window sums.
            let meter = u64::try_from(frames)
                .ok()
                .and_then(|n| n.checked_mul(48_000))
                .and_then(|n| n.checked_div(u64::from(rate)))
                .and_then(|n| n.checked_add(1))
                .and_then(|n| usize::try_from(n).ok())
                .ok_or(OVERFLOW)?;
            planes = planes
                .checked_add(frames.checked_mul(8).ok_or(OVERFLOW)?)
                .and_then(|n| n.checked_add(meter.checked_mul(6)?))
                .ok_or(OVERFLOW)?;
        }
        let bytes = planes.checked_mul(2 * size_of::<f32>()).ok_or(OVERFLOW)?;
        if bytes > self.budget || bytes > isize::MAX as usize {
            return Err(format!(
                "contribution PCM estimate {bytes} exceeds budget {}",
                self.budget
            ));
        }
        Ok(bytes)
    }

    pub(crate) fn admit_sources(
        &mut self,
        frames: usize,
        lanes: usize,
        extensions: &[u64],
        alignment: &[u32],
    ) -> Result<(), String> {
        // Authored sources are already split by lowering. An additional
        // split would make the number of simultaneous planes uncertain.
        if lanes > self.direct.len() {
            return Err("unexpected contribution source split".into());
        }
        let extension =
            usize::try_from(extensions.iter().copied().max().unwrap_or(0)).map_err(|_| OVERFLOW)?;
        let shift = alignment.iter().copied().max().unwrap_or(0) as usize;
        let end = frames
            .checked_add(extension)
            .and_then(|n| n.checked_add(shift))
            .ok_or(OVERFLOW)?;
        self.program_frames.get_or_insert(frames);
        self.admit(end)?;
        self.source_frames = self.source_frames.max(end);
        Ok(())
    }

    pub(crate) fn graph(
        &self,
        project: &Project,
        sample_rate: u32,
        source_latencies: &[u32],
        root: Option<&Path>,
    ) -> Result<AudioGraph, String> {
        AudioGraph::build_project(
            project,
            sample_rate,
            source_latencies,
            true,
            GraphLiveInputs::default(),
            root,
            &|graph| self.admit_graph(graph, self.source_frames),
        )
    }

    pub(super) fn admit_graph(&self, graph: &AudioGraph, frames: usize) -> Result<(), String> {
        // A path through the acyclic mixer visits a chain at most once.
        // A detector aligns to max(main, key), so at most one of its two
        // delay lines is nonempty. Bound every line by the longest possible
        // path before the first set_frames, even for an extreme host report.
        let mut latency = graph.source_latencies.iter().copied().max().unwrap_or(0) as usize;
        let mut lines = graph.routing.len();
        for route in &graph.routing {
            lines = lines
                .checked_add(route.sends.len())
                .and_then(|n| n.checked_add(route.aux_sends.len()))
                .ok_or(OVERFLOW)?;
        }
        for bus in graph.bus_chains.values() {
            lines = lines.checked_add(bus.routes.len().max(1)).ok_or(OVERFLOW)?;
        }
        for chain in graph
            .track_chains
            .iter()
            .chain(graph.bus_chains.values().map(|bus| &bus.chain))
            .chain(std::iter::once(&graph.master_chain))
        {
            latency = latency
                .checked_add(chain.latency_samples() as usize)
                .ok_or(OVERFLOW)?;
            lines = lines
                .checked_add(chain.sidechain_sources().count())
                .ok_or(OVERFLOW)?;
        }
        self.admit_with_delays(frames, latency.checked_mul(lines).ok_or(OVERFLOW)?)?;
        Ok(())
    }
}
