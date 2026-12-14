//! Continue a native sampler-only mix from its last audible frame. Keep the
//! decoded instruments, routing delays and effect state, never a partial
//! source buffer masquerading as a full track. Other programs use the normal
//! scratch renderer, including its whole-program width witnesses.

mod media;

use super::*;
use crate::block_workers::{BlockWorkers, DisjointSlice};
use crate::graph::BlockSources;
use oc_dsl::ast::EffectType;
use oc_synth::sampler::{SamplePool, Sampler, patch_from_params_in};
use std::fmt::Write;

// At most 64 MiB of interleaved history. Scratch grows with the block size,
// never the length of the program. Bound the decoded assets independently.
const MAX_FRAMES: usize = 8 * 1024 * 1024;
const MAX_ASSET_BYTES: usize = 256 * 1024 * 1024;
const BLOCK: usize = 32_768;
const MAX_SFZ_BYTES: usize = 16 * 1024 * 1024;

pub(super) fn eligible(project: &Project, rate: u32) -> bool {
    let effects = project
        .buses
        .iter()
        .flat_map(|bus| &bus.effects)
        .chain(project.master.iter().flat_map(|master| &master.effects));
    (1..=96_000).contains(&rate)
        && (1..=64).contains(&project.tracks.len())
        && project.buses.len() <= 32
        && project.sections.is_empty()
        && project.patterns.is_empty()
        // A tempo-synced delay reads one transport tempo per graph call.
        && project.properties.tempo_map.is_empty()
        && project.properties.control_sources.is_empty()
        && project.properties.control_links.is_empty()
        && project.presets.iter().all(|preset| {
            preset.source.as_deref() == Some("builtin")
                && preset.plugin.as_deref() == Some(oc_synth::sampler::PLUGIN_ID)
                && preset.extends.is_none()
                && preset.file.is_none()
                && preset.patch.is_none()
                && preset.effects.is_empty()
        })
        && project.tracks.iter().all(|track| {
            track.preset.is_some()
                && !track.instrument.is_midi_only()
                && track.performance.is_none()
                && track.engine.is_none()
                && track.input_routes.is_empty()
                && track.gain_automation.is_empty()
                && track.effects.is_empty()
                && track.clips.is_empty()
                && track.patterns.is_empty()
                && track.inline_patterns.is_empty()
                && !crate::source_lanes::shared_output(project, track)
                && track.mix.sends.iter().all(|send| send.source.is_none())
        })
        && project
            .buses
            .iter()
            .all(|bus| bus.automation.is_empty() && bus.input_routes.is_empty())
        && project
            .master
            .iter()
            .all(|master| master.automation.is_empty() && master.input_routes.is_empty())
        && effects.enumerate().all(|(index, effect)| {
            index < 64
                && effect.sidechain_source.is_none()
                && matches!(
                    effect.effect_type,
                    EffectType::Gain
                        | EffectType::Eq
                        | EffectType::DynamicEq
                        | EffectType::Compression
                        | EffectType::Reverb
                        | EffectType::Delay
                        | EffectType::Limiter
                )
        })
        && write!(&mut bounded::MetadataBudget(16 * 1024 * 1024), "{project:?}").is_ok()
}

struct Lane {
    params: Vec<(String, ParamValue)>,
    events: Vec<MidiEvent>,
    sampler: Option<Sampler>,
    symmetric: bool,
    files: Box<[u32]>,
}

struct SourceJob<'a> {
    sampler: &'a mut Sampler,
    events: Vec<&'a MidiEvent>,
    check_width: bool,
    ambiguous: bool,
}

impl SourceJob<'_> {
    fn render(&mut self, buffer: &mut [f32], start: u64, rate: u32) {
        self.sampler
            .render_event_window(&self.events, start, buffer, rate);
        // Check before the track job applies the fader. A mono prefix can
        // require a different pan law if a future note is stereo.
        self.ambiguous = self.check_width
            && !is_silent(buffer)
            && SourceWidth::of_buffer(buffer) != SourceWidth::Stereo;
    }
}

/// Each track owns exactly one instrument, so its track job can render
/// straight into the mix buffer. Independent buses need not wait for all
/// the instruments, and the master still gathers in the graph's order.
struct SamplerBlock<'block, 'lane> {
    jobs: DisjointSlice<'block, Option<SourceJob<'lane>>>,
    start: u64,
    rate: u32,
    cancel: Option<&'block crate::render_cancel::CancelToken>,
}

impl BlockSources for SamplerBlock<'_, '_> {
    fn source_tracks(&self) -> &[usize] {
        &[]
    }

    unsafe fn render(&self, _: usize) {
        unreachable!("samplers render in their track jobs")
    }

    unsafe fn mix_track(&self, track: usize, buffer: &mut [f32]) {
        if crate::render_cancel::stopped(self.cancel) {
            return;
        }
        // SAFETY: the graph runs each track exactly once. Each slot owns
        // its exclusive sampler reference until the dispatch joins.
        if let Some(job) = unsafe { self.jobs.get(track) } {
            job.render(buffer, self.start, self.rate);
        }
    }

    unsafe fn aux(&self, _: usize, _: usize) -> Option<&[f32]> {
        None
    }
}

pub(in crate::render_cache) struct SamplerPrefix {
    project: Project,
    root: Option<PathBuf>,
    stamps: HashMap<PathBuf, (u64, std::time::SystemTime)>,
    sources: HashMap<PathBuf, String>,
    lanes: Vec<Lane>,
    // AudioEffect is Send. Keep RenderCache Sync without sharing live DSP.
    graph: Mutex<AudioGraph>,
    rate: u32,
    latency: u64,
    last_event: u64,
    media: media::Media,
    pool: SamplePool,
    state_bytes: usize,
    audio: Vec<f32>,
}

impl SamplerPrefix {
    pub(in crate::render_cache) fn prepare(
        cache: &RenderCache,
        requested: &Project,
        expanded: &Project,
        sources: &Project,
        events: &[MidiEvent],
    ) -> Result<Option<Self>, String> {
        let _stage = crate::stage_log::stage("sampler window prepare");
        if events.is_empty() || events.len() > 100_000 {
            return Ok(None);
        }
        let mut lanes = Vec::new();
        for track in &sources.tracks {
            let Some(preset) = sources
                .presets
                .iter()
                .find(|preset| Some(&preset.name) == track.preset.as_ref())
            else {
                return Ok(None);
            };
            if preset.plugin.as_deref() != Some(oc_synth::sampler::PLUGIN_ID) {
                return Ok(None);
            }
            let params =
                crate::preset::builtin_track_params_untrimmed(sources, Some(preset), track);
            lanes.push(Lane {
                params,
                events: Vec::new(),
                sampler: None,
                symmetric: false,
                files: Box::default(),
            });
        }
        for event in events {
            lanes[event.track_index].events.push(event.clone());
        }
        let graph = cache.graph_for(expanded, cache.sample_rate, None)?;
        let latency = u64::from(graph.master_chain.latency_samples());
        if latency > u64::from(cache.sample_rate)
            || graph.has_track_inputs()
            || graph
                .track_chains
                .iter()
                .any(|chain| !chain.effects.is_empty())
        {
            return Ok(None);
        }
        Ok(Some(Self {
            project: requested.clone(),
            root: cache.resource_root.clone(),
            stamps: cache.native_state_stamps.clone(),
            sources: HashMap::new(),
            lanes,
            graph: Mutex::new(graph),
            rate: cache.sample_rate,
            latency,
            last_event: events
                .iter()
                .map(|event| event.time_samples)
                .max()
                .unwrap_or(0),
            media: media::Media::default(),
            pool: SamplePool::default(),
            state_bytes: 0,
            audio: Vec::new(),
        }))
    }

    pub(super) fn matches(&self, project: &Project, cache: &RenderCache, rate: u32) -> bool {
        let _stage = crate::stage_log::stage("sampler window identity");
        let stopped = || crate::render_cancel::stopped(cache.cancel.as_ref());
        if self.rate != rate
            || self.root != cache.resource_root
            || stopped()
            || !bounded::same_project(&self.project, project)
            || !self.media.current(&stopped)
            || !self
                .stamps
                .iter()
                .all(|(path, stamp)| !stopped() && native_state_stamp(path).as_ref() == Ok(stamp))
        {
            return false;
        }
        // Re-resolve searches in case a missing or higher-priority sample
        // appeared. Identical instruments share both the parse and the read.
        let mut sources = HashMap::new();
        let mut checked = Vec::<&Lane>::new();
        for lane in self.lanes.iter().filter(|lane| lane.sampler.is_some()) {
            if stopped() {
                return false;
            }
            if let Some(previous) = checked.iter().find(|prior| prior.params == lane.params) {
                if previous.files != lane.files {
                    return false;
                }
                continue;
            }
            let Ok(patch) = patch_from_params_in(&lane.params, self.root.as_deref(), &mut sources)
            else {
                return false;
            };
            if sources.values().map(String::len).sum::<usize>() > MAX_SFZ_BYTES
                || !patch
                    .regions
                    .iter()
                    .map(|r| self.media.index(&r.sample))
                    .eq(lane.files.iter().copied().map(Some))
            {
                return false;
            }
            checked.push(lane);
        }
        // File length, timestamp and sample paths can all survive an opcode edit.
        sources == self.sources
    }

    pub(super) fn covers(&self, end: u64) -> bool {
        (self.audio.len() / 2) as u64 >= end.saturating_add(self.latency)
    }

    pub(in crate::render_cache) fn extend(
        &mut self,
        cache: &RenderCache,
        end: u64,
        workers: crate::render_parallel::RenderWorkerOptions,
    ) -> Result<bool, String> {
        let target = end.saturating_add(self.latency);
        // Tail and padding policy remain owned by the ordinary renderer.
        if target > self.last_event || target > MAX_FRAMES as u64 {
            return Ok(false);
        }
        let cancel = cache.cancel.as_ref();
        let graph = self.graph.get_mut().expect("exclusively owned sampler mix");
        let mut start = (self.audio.len() / 2) as u64;
        // Power-of-two growth keeps an oddly sized first window from
        // doubling capacity beyond the history limit.
        let required = target as usize * 2;
        if required > self.audio.capacity() {
            self.audio
                .reserve_exact(required.next_power_of_two() - self.audio.len());
        }
        if start >= target {
            return if crate::render_cancel::stopped(cancel) {
                Err(crate::render_cancel::cancelled())
            } else {
                Ok(true)
            };
        }
        // A request owns its workers and scratch. A hit needs neither, and
        // the cached DSP state never keeps a thread alive between requests.
        let mut source_workers = None;
        let parallelism = workers.workers().min(self.lanes.len());
        let mut buffers = vec![Vec::new(); self.lanes.len()];
        let rate = self.rate;
        while start < target {
            if crate::render_cancel::stopped(cancel) {
                return Err(crate::render_cancel::cancelled());
            }
            let stop = target.min(start + BLOCK as u64);
            let samples = (stop - start) as usize * 2;
            let mut jobs = Vec::with_capacity(self.lanes.len());
            jobs.resize_with(self.lanes.len(), || None);
            let mut active_count = 0;
            for (index, (lane, buffer)) in self.lanes.iter_mut().zip(&mut buffers).enumerate() {
                buffer.clear();
                if crate::render_cancel::stopped(cancel) {
                    return Err(crate::render_cancel::cancelled());
                }
                let first = lane
                    .events
                    .partition_point(|event| event.time_samples < start);
                let last = lane
                    .events
                    .partition_point(|event| event.time_samples < stop);
                let events = &lane.events[first..last];
                if lane.sampler.is_none() {
                    if !events.iter().any(|event| {
                        matches!(
                            event.event,
                            MidiMessage::NoteOn { .. }
                                | MidiMessage::NoteOff { .. }
                                | MidiMessage::NativeVoice(_)
                        )
                    }) {
                        continue;
                    }
                    let _stage = crate::stage_log::stage("sampler window load");
                    let patch = patch_from_params_in(
                        &lane.params,
                        self.root.as_deref(),
                        &mut self.sources,
                    )?;
                    if patch.regions.len() > 4096
                        || self.sources.values().map(String::len).sum::<usize>() > MAX_SFZ_BYTES
                    {
                        return Ok(false);
                    }
                    let available = MAX_ASSET_BYTES
                        .saturating_sub(self.state_bytes + self.pool.resident_bytes());
                    let mut remaining = available;
                    let Some(files) = self.media.register(
                        patch.regions.iter().map(|region| region.sample.as_path()),
                        &mut remaining,
                        &|| crate::render_cancel::stopped(cancel),
                    ) else {
                        if crate::render_cancel::stopped(cancel) {
                            return Err(crate::render_cancel::cancelled());
                        }
                        return Ok(false);
                    };
                    lane.files = files;
                    self.state_bytes += available - remaining;
                    let Some(mut sampler) =
                        Sampler::try_from_patch_in(&patch, &mut self.pool, remaining, &|| {
                            crate::render_cancel::stopped(cancel)
                        })?
                    else {
                        if crate::render_cancel::stopped(cancel) {
                            return Err(crate::render_cancel::cancelled());
                        }
                        return Ok(false);
                    };
                    self.state_bytes += sampler.state_bytes();
                    lane.symmetric =
                        sampler.channel_symmetry() == oc_audio::ChannelSymmetry::DualMono;
                    for event in &lane.events[..first] {
                        sampler.send_midi(&event.event);
                    }
                    lane.sampler = Some(sampler);
                }
                let sampler = lane.sampler.as_mut().expect("active sampler");
                let active = !events.is_empty() || sampler.is_active();
                // With fixed track gains and no inserts or control sources,
                // only a routing delay can contribute during a voice-free gap.
                if !active && !graph.has_track_route_delay(index) {
                    continue;
                }
                buffer.resize(samples, 0.0);
                if active {
                    active_count += 1;
                    jobs[index] = Some(SourceJob {
                        sampler,
                        events: events.iter().collect(),
                        check_width: !lane.symmetric
                            && graph.track_widths()[index] == SourceWidth::Mono,
                        ambiguous: false,
                    });
                }
            }
            if source_workers.is_none()
                && parallelism > 1
                && (active_count > 1 || graph.bus_chains.len() > 1)
            {
                source_workers = Some(
                    BlockWorkers::offline(parallelism, "range-sampler")
                        .map_err(|error| error.to_string())?,
                );
            }
            let transport = project_transport(&self.project, start, self.rate);
            let offset = self.audio.len();
            let scheduled = if let Some(pool) = source_workers.as_mut() {
                let _stage = crate::stage_log::stage("sampler window scheduled mix");
                self.audio.resize(offset + samples, 0.0);
                graph
                    .process_offline_with_sources(
                        &mut buffers,
                        Some(&transport),
                        &mut self.audio[offset..],
                        pool,
                        &SamplerBlock {
                            jobs: DisjointSlice::new(&mut jobs),
                            start,
                            rate,
                            cancel,
                        },
                    )
                    .map_err(|error| error.to_string())?
            } else {
                false
            };
            if !scheduled {
                self.audio.truncate(offset);
                let _stage = crate::stage_log::stage("sampler window serial mix");
                for (job, buffer) in jobs.iter_mut().zip(&mut buffers) {
                    if let Some(job) = job {
                        if crate::render_cancel::stopped(cancel) {
                            return Err(crate::render_cancel::cancelled());
                        }
                        job.render(buffer, start, rate);
                    }
                }
                // The serial mixer takes its span from the longest input
                // even when the entire block precedes the first note.
                if buffers.iter().all(Vec::is_empty) {
                    buffers[0].resize(samples, 0.0);
                }
                self.audio.extend(graph.mix_processed_in_pool(
                    &mut buffers,
                    Some(transport),
                    None,
                    &HashMap::new(),
                    1,
                    source_workers.as_mut(),
                ));
            }
            crate::processing_failure::graph(graph, cancel).map_err(|error| error.to_string())?;
            if jobs.iter().flatten().any(|job| job.ambiguous) {
                return Ok(false);
            }
            start = stop;
            cache.report_progress(
                crate::render_cancel::RenderStage::Mixing,
                start as usize,
                target as usize,
            );
        }
        if crate::render_cancel::stopped(cancel) {
            return Err(crate::render_cancel::cancelled());
        }
        Ok(true)
    }

    pub(super) fn output(&self, pass: RangeRenderPass<'_>, cache_hit: bool) -> RangeRenderOutput {
        RangeRenderOutput {
            audio: slice_stereo_range(
                &self.audio,
                pass.request.start_sample + self.latency,
                pass.frames,
            ),
            stems: Vec::new(),
            sample_rate: self.rate,
            frames: pass.frames,
            tracks: (0..self.lanes.len()).collect(),
            cache_hit,
            window: None,
        }
    }
}
