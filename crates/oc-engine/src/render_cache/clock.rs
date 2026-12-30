//! Timing of an explicit offline graph capture. All frame counts are native.

use super::clock_dependencies::CaptureDependencies;
use super::*;
use crate::graph::StageCapture;
pub use crate::graph::StageTap;
use serde::{Deserialize, Serialize};

/// Maximum number of explicit signal requests in a single synchronized capture.
pub const MAX_EXPLICIT_TAPS: usize = 16;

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
    bus_trim_frames: Vec<u32>,
    pub(super) output_frames: usize,
    start_frame: u64,
    pub(super) stages: Vec<StageTap>,
    pub(super) dependencies: Option<CaptureDependencies>,
}

impl RangeClock {
    pub(super) fn for_source_batch(dependencies: CaptureDependencies) -> Self {
        Self {
            dependencies: Some(dependencies),
            ..Default::default()
        }
    }

    pub(super) fn for_track_window(&self) -> Self {
        Self {
            start_frame: self.start_frame,
            output_frames: self.output_frames,
            dependencies: self.dependencies.as_ref().map(|_| Default::default()),
            ..Default::default()
        }
    }

    pub(super) fn capture(
        &mut self,
        graph: &AudioGraph,
        layout: &mut MixLayout,
        timeline_start: u64,
        program: usize,
        buses: &[String],
    ) -> Result<(), String> {
        let pre_master = graph.pre_master_latency_samples();
        self.timing = RangeClockTiming {
            graph_start_frame: timeline_start,
            program_end_frame: timeline_start + program as u64,
            tail_frames: layout
                .output_total
                .saturating_sub(program + pre_master as usize) as u64,
            pre_master_alignment_frames: pre_master,
            master_insert_latency_frames: layout.head_trim as u32,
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
        self.bus_trim_frames = buses
            .iter()
            .map(|name| graph.bus_output_latency(name))
            .collect();
        if let Some(&latency) = self.bus_trim_frames.iter().max() {
            // An internal bus can carry more latency than the master path.
            // Flush that bus through the same project-frame end without
            // extending the published master or changing its reference.
            let bus_total = layout
                .output_total
                .saturating_sub(pre_master as usize)
                .checked_add(latency as usize)
                .ok_or("bus PDC render length overflow")?;
            layout.render_total = layout.render_total.max(bus_total);
        }
        Ok(())
    }

    pub(super) fn prepare_stages(
        &self,
        graph: &AudioGraph,
        layout: &mut MixLayout,
    ) -> Result<Vec<StageCapture>, String> {
        if !self.stages.is_empty() && self.timing.graph_start_frame != 0 {
            return Err(
                "A synchronized stage requires graph history from the project origin".into(),
            );
        }
        let covered = self
            .captured_end_frame()
            .saturating_sub(self.start_frame)
            .min(self.output_frames as u64) as usize;
        self.stages
            .iter()
            .map(|tap| {
                let trim = graph
                    .stage_latency(tap)
                    .ok_or("The graph does not process the requested synchronized stage")?;
                let end = self
                    .start_frame
                    .saturating_add(covered as u64)
                    .saturating_add(u64::from(trim));
                if covered != 0 {
                    layout.render_total = layout.render_total.max(
                        usize::try_from(end).map_err(|_| "Synchronized stage frame overflow")?,
                    );
                }
                Ok(StageCapture::new(
                    tap.clone(),
                    trim,
                    self.start_frame.saturating_add(u64::from(trim)),
                    covered,
                    self.output_frames,
                ))
            })
            .collect()
    }

    pub(super) fn captured_end_frame(&self) -> u64 {
        self.timing.program_end_frame + self.timing.tail_frames
    }
}

/// Master, shared timing, track timing, and requested post-FX bus taps.
pub type SynchronizedRangeWithBuses = (
    RangeRenderOutput,
    RangeClockTiming,
    Vec<RangeTrackTiming>,
    Vec<(String, Vec<f32>)>,
);

/// A stage observed from the same processing pass as the other range taps.
pub struct RangeStageOutput {
    pub tap: StageTap,
    pub samples: Vec<f32>,
    /// Leading frames removed from this exact graph stage for project alignment.
    pub trim_frames: Option<u32>,
}

impl RenderCache {
    pub(super) fn proving_dependencies(&self) -> bool {
        self.range_clock
            .as_ref()
            .is_some_and(|clock| clock.dependencies.is_some())
    }

    /// Capture the master and pre-routing track taps on the same project clock.
    pub fn render_synchronized_range(
        &mut self,
        project: &Project,
        soundfont: &Path,
        sample_rate: u32,
        instances: &mut HashMap<String, ClapInstance>,
        request: RangeRenderRequest,
    ) -> Result<(RangeRenderOutput, RangeClockTiming, Vec<RangeTrackTiming>), String> {
        let (output, timing, tracks, _) = self.render_synchronized_range_with_buses(
            project,
            soundfont,
            sample_rate,
            instances,
            request,
            &[],
        )?;
        Ok((output, timing, tracks))
    }

    /// Capture the requested bus returns in order from the same full-graph render.
    /// Each tap follows bus inserts and the return fader, before route fan-out.
    /// Names refer to buses in the rendered score. PCM uses the project frame origin.
    /// A bus-only request still uses the complete graph and compensation clock.
    /// Leave `stems` off to avoid retaining the individual track buffers.
    pub fn render_synchronized_range_with_buses(
        &mut self,
        project: &Project,
        soundfont: &Path,
        sample_rate: u32,
        instances: &mut HashMap<String, ClapInstance>,
        request: RangeRenderRequest,
        buses: &[String],
    ) -> Result<SynchronizedRangeWithBuses, String> {
        self.capture_synchronized_range(
            project,
            soundfont,
            sample_rate,
            instances,
            request,
            buses,
            &[],
            false,
        )
        .map(|(capture, _, _)| capture)
    }

    /// Capture repeatability facts for the tapped signals alongside native PCM.
    pub fn render_synchronized_range_with_dependencies(
        &mut self,
        project: &Project,
        soundfont: &Path,
        sample_rate: u32,
        instances: &mut HashMap<String, ClapInstance>,
        request: RangeRenderRequest,
        buses: &[String],
    ) -> Result<(SynchronizedRangeWithBuses, RangeDependencies), String> {
        let (capture, dependencies, _) = self.render_synchronized_range_with_stages(
            project,
            soundfont,
            sample_rate,
            instances,
            request,
            buses,
            &[],
        )?;
        Ok((capture, dependencies))
    }

    /// Observe individual source and insert stages without changing the graph.
    #[allow(clippy::too_many_arguments)]
    pub fn render_synchronized_range_with_stages(
        &mut self,
        project: &Project,
        soundfont: &Path,
        sample_rate: u32,
        instances: &mut HashMap<String, ClapInstance>,
        request: RangeRenderRequest,
        buses: &[String],
        stages: &[StageTap],
    ) -> Result<
        (
            SynchronizedRangeWithBuses,
            RangeDependencies,
            Vec<RangeStageOutput>,
        ),
        String,
    > {
        let (capture, dependencies, stages) = self.capture_synchronized_range(
            project,
            soundfont,
            sample_rate,
            instances,
            request,
            buses,
            stages,
            true,
        )?;
        Ok((
            capture,
            dependencies.ok_or("Missing synchronized dependency evidence")?,
            stages,
        ))
    }

    #[allow(clippy::too_many_arguments)]
    fn capture_synchronized_range(
        &mut self,
        project: &Project,
        soundfont: &Path,
        sample_rate: u32,
        instances: &mut HashMap<String, ClapInstance>,
        request: RangeRenderRequest,
        buses: &[String],
        stages: &[StageTap],
        prove_dependencies: bool,
    ) -> Result<
        (
            SynchronizedRangeWithBuses,
            Option<RangeDependencies>,
            Vec<RangeStageOutput>,
        ),
        String,
    > {
        if request.tracks.is_some() || (!prove_dependencies && !request.stems && buses.is_empty()) {
            return Err(
                "A synchronized range requires the full graph and a track or bus tap".into(),
            );
        }
        if buses.len().saturating_add(stages.len()) > MAX_EXPLICIT_TAPS {
            return Err("A synchronized range accepts at most 16 explicit taps".into());
        }
        for (index, tap) in stages.iter().enumerate() {
            tap.validate(project)?;
            if stages[..index].contains(tap) {
                return Err("A synchronized stage was requested twice".into());
            }
        }
        if buses
            .iter()
            .enumerate()
            .any(|(index, name)| buses[..index].contains(name))
        {
            return Err("A synchronized range requires distinct bus names".into());
        }
        crate::graph::StemCaptureSelection::validate_buses(project, buses)?;
        self.capture_range_taps(request.stems, buses.to_vec());
        let start = request.start_sample;
        self.range_clock = Some(RangeClock {
            dependencies: prove_dependencies.then(CaptureDependencies::default),
            start_frame: start,
            stages: stages.to_vec(),
            ..Default::default()
        });
        let result = self.render_range(project, soundfont, sample_rate, instances, request);
        let clock = self
            .range_clock
            .take()
            .expect("synchronized capture is installed");
        let capture = self.stem_capture.take();
        self.capture_stems(false);
        let result = result?;
        let covered = clock
            .captured_end_frame()
            .saturating_sub(start)
            .min(result.frames as u64) as usize;
        let mut returned = Vec::with_capacity(buses.len());
        let mut capture = capture.unwrap_or_default();
        if !buses.is_empty() {
            let mut signals: HashMap<_, _> = capture.buses.drain(..).collect();
            for (index, name) in buses.iter().enumerate() {
                let mut samples = vec![0.0; result.frames * 2];
                if let Some(&trim) = clock.bus_trim_frames.get(index) {
                    let signal = signals
                        .remove(name)
                        .ok_or_else(|| format!("bus '{name}' produced no returned signal"))?;
                    copy_stereo_range(
                        &signal,
                        start.saturating_add(u64::from(trim)),
                        &mut samples[..covered * 2],
                    );
                } else if covered != 0 {
                    return Err(format!("bus '{name}' has no synchronized clock"));
                }
                returned.push((name.clone(), samples));
            }
        }
        let mut stage_buffers: HashMap<_, _> = capture
            .stages
            .drain(..)
            .map(|stage| (stage.tap.clone(), stage))
            .collect();
        let outputs = stages
            .iter()
            .map(|tap| {
                let (trim_frames, samples) = match stage_buffers.remove(tap) {
                    Some(stage) if stage.samples.len() == result.frames * 2 => {
                        (Some(stage.trim_frames), stage.samples)
                    }
                    _ if covered == 0 => (None, vec![0.0; result.frames * 2]),
                    _ => {
                        return Err(
                            "The synchronized graph did not return a requested stage".to_owned()
                        );
                    }
                };
                Ok(RangeStageOutput {
                    tap: tap.clone(),
                    samples,
                    trim_frames,
                })
            })
            .collect::<Result<Vec<_>, _>>()?;
        let dependencies = clock
            .dependencies
            .map(|dependencies| {
                dependencies.finish(clock.tracks.len(), buses, stages, self.cancel.as_ref())
            })
            .transpose()?;
        Ok((
            (result, clock.timing, clock.tracks, returned),
            dependencies,
            outputs,
        ))
    }
}
