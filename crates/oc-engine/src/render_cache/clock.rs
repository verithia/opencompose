//! Timing of an explicit offline graph capture. All frame counts are native.

use super::*;
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RangeClockTiming {
    pub graph_start_frame: u64,
    pub program_end_frame: u64,
    pub tail_frames: u64,
    pub pre_master_alignment_frames: u32,
    pub master_insert_latency_frames: u32,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RangeTrackTiming {
    pub reported_latency_frames: u32,
    pub requested_offset_frames: i32,
    pub applied_offset_frames: i32,
    pub pdc_bypassed: bool,
    pub tap_trim_frames: u32,
    pub max_outgoing_route_delay_frames: u32,
}

#[derive(Default)]
pub(super) struct RangeClock {
    pub(super) timing: RangeClockTiming,
    pub(super) tracks: Vec<RangeTrackTiming>,
}

impl RangeClock {
    pub(super) fn capture(
        &mut self,
        graph: &AudioGraph,
        layout: &MixLayout,
        timeline_start: u64,
        program: usize,
    ) {
        let pre_master = graph.pre_master_latency_samples();
        self.timing = RangeClockTiming {
            graph_start_frame: timeline_start,
            program_end_frame: timeline_start + program as u64,
            tail_frames: layout
                .output_total
                .saturating_sub(program + pre_master as usize) as u64,
            pre_master_alignment_frames: pre_master,
            master_insert_latency_frames: layout.master_latency as u32,
        };
        self.tracks = graph
            .latency_readout()
            .iter()
            .enumerate()
            .map(|(index, track)| RangeTrackTiming {
                reported_latency_frames: track.reported_samples,
                requested_offset_frames: track.requested_offset_samples,
                applied_offset_frames: track.applied_offset_samples,
                pdc_bypassed: track.bypassed,
                // In project time, a direct path arrives at reported latency
                // plus its route delay, minus the shared master reference.
                // The tap uses the same origin while remaining before routing.
                tap_trim_frames: if track.bypassed {
                    pre_master
                } else {
                    track.effective_samples
                },
                max_outgoing_route_delay_frames: graph.track_route_delay_frames(index),
            })
            .collect();
    }

    pub(super) fn captured_end_frame(&self) -> u64 {
        self.timing.program_end_frame + self.timing.tail_frames
    }
}

impl RenderCache {
    /// Capture the master and pre-routing track taps on the same project clock.
    /// This full-graph pass uses a fresh capture, with the legacy stem and
    /// preview paths retaining their own tap positions and sample origins.
    pub fn render_synchronized_range(
        &mut self,
        project: &Project,
        soundfont: &Path,
        sample_rate: u32,
        instances: &mut HashMap<String, ClapInstance>,
        request: RangeRenderRequest,
    ) -> Result<(RangeRenderOutput, RangeClockTiming, Vec<RangeTrackTiming>), String> {
        if request.tracks.is_some() || !request.stems {
            return Err("A synchronized range requires the full graph and track stems".into());
        }
        self.capture_export_stems();
        if let Some(stems) = &mut self.stem_capture {
            stems.selection.buses = Some(Default::default());
        }
        self.range_clock = Some(RangeClock::default());
        let result = self.render_range(project, soundfont, sample_rate, instances, request);
        let clock = self
            .range_clock
            .take()
            .expect("synchronized capture is installed");
        self.capture_stems(false);
        Ok((result?, clock.timing, clock.tracks))
    }
}
