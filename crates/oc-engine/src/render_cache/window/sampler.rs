//! Continue a native sampler-only mix from its last audible frame. Keep the
//! decoded instruments, routing delays and effect state, never a partial
//! source buffer masquerading as a full track. Other programs use the normal
//! scratch renderer, including its whole-program width witnesses.

mod media;

use super::*;
use crate::block_workers::{BlockWorkers, DisjointSlice};
use crate::graph::BlockSources;
use crate::render_memory::PcmBudget;
use oc_synth::sampler::{SamplePool, Sampler, patch_from_params_in};
use std::fmt::Write;

// At most 64 MiB of interleaved history. Scratch grows with the block size,
// never the length of the program. Bound the decoded assets independently.
pub(super) const MAX_FRAMES: usize = 8 * 1024 * 1024;
const MAX_ASSET_BYTES: usize = 256 * 1024 * 1024;
const BLOCK: usize = 32_768;
// Simultaneous lane buffers plus routing scratch, independent of the retained
// history and decoded media. Reject excessive fanout before building the graph.
const BLOCK_PCM_BYTES: usize = 64 * 1024 * 1024;
const MAX_SFZ_BYTES: usize = 16 * 1024 * 1024;

pub(in crate::render_cache) fn eligible(project: &Project, rate: u32) -> bool {
    let effects = project
        .buses
        .iter()
        .flat_map(|bus| &bus.effects)
        .chain(project.master.iter().flat_map(|master| &master.effects));
    (1..=96_000).contains(&rate)
        && !project.tracks.is_empty()
        && PcmBudget::with_limit(BLOCK_PCM_BYTES)
            .stereo(BLOCK, project.tracks.len())
            .is_ok()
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
            index < 64 && crate::render_cache::spill::partition_invariant(effect, true)
        })
        && write!(&mut bounded::MetadataBudget(16 * 1024 * 1024), "{project:?}").is_ok()
}

struct Lane {
    params: Vec<(String, ParamValue)>,
    events: Vec<MidiEvent>,
    sampler: Option<Sampler>,
    release_fits: bool,
    symmetric: bool,
    files: Box<[u32]>,
}

fn opens_sampler(event: &MidiEvent) -> bool {
    matches!(
        event.event,
        MidiMessage::NoteOn { .. } | MidiMessage::NoteOff { .. } | MidiMessage::NativeVoice(_)
    )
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

struct Span {
    start: u64,
    target: u64,
    guaranteed: u64,
    prove_end: bool,
}

type MasterBlock<'a> = (&'a mut [f32], PluginTransport);

fn fits_sampler_block(graph: &AudioGraph, lanes: usize) -> bool {
    let mut scratch = PcmBudget::with_limit(BLOCK_PCM_BYTES);
    scratch.stereo(BLOCK, lanes).is_ok()
        && graph.admit_offline_pcm(&mut scratch, BLOCK, None).is_ok()
        && crate::render_cache::cache::permits_offline_flow(graph, scratch, BLOCK)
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
                release_fits: false,
                symmetric: false,
                files: Box::default(),
            });
        }
        for event in events {
            lanes[event.track_index].events.push(event.clone());
        }
        let mut graph = cache.graph_for(expanded, cache.sample_rate, None)?;
        if !fits_sampler_block(&graph, lanes.len()) {
            return Ok(None);
        }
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
        // Later extensions can grow to a whole block. Reserve once so an
        // odd-sized first request cannot double the routing buffers.
        graph.prepare(BLOCK).map_err(|error| error.to_string())?;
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

    #[cfg(test)]
    pub(in crate::render_cache) fn append_master_probe(&mut self, probe: Box<dyn AudioEffect>) {
        self.graph
            .get_mut()
            .unwrap()
            .master_chain
            .effects
            .push(probe);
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
        // source_horizon::render_horizon always includes the fallback tail
        // after the last event. Continue actual voices, sends and effects
        // through that lower bound, including the latency needed to read the
        // master. Never infer silence or use an assumed longer release.
        let tail = u64::from(self.rate) * u64::from(DEFAULT_RENDER_TAIL_SECONDS);
        let Some(guaranteed) = self.last_event.checked_add(tail) else {
            return Ok(false);
        };
        if target > MAX_FRAMES as u64 {
            return Ok(false);
        }
        let cancel = cache.cancel.as_ref();
        let graph = self.graph.get_mut().expect("exclusively owned sampler mix");
        // Only the full pass knows whether a requested suffix is padding.
        // For the sampler-only graph we can prove its exact horizon when
        // every declared source release fits the default tail and the graph
        // adds no tail or routing latency. The master still needs a flush.
        let prove_end = target > guaranteed;
        let target = if prove_end {
            if cache.minimum_duration_seconds != 0.0
                || graph.pre_master_latency_samples() != 0
                || graph.max_effect_tail_samples() != 0
            {
                return Ok(false);
            }
            for lane in &self.lanes {
                if crate::render_cancel::stopped(cancel) {
                    return Err(crate::render_cancel::cancelled());
                }
                // Warm lanes have already passed the prefix identity check.
                // Every pending voice event precedes the cutoff, so the load
                // below can prove its release before we flush. Even a silent
                // lane can lengthen the ordinary render. Decline if it would
                // never load, avoiding an extra sidecar read.
                let eligible = if lane.sampler.is_some() {
                    lane.release_fits
                } else {
                    lane.events.iter().any(opens_sampler)
                };
                if !eligible {
                    return Ok(false);
                }
            }
            target.min(guaranteed.saturating_add(self.latency))
        } else {
            target
        };
        let start = (self.audio.len() / 2) as u64;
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
        if crate::render_cancel::stopped(cancel) {
            return Err(crate::render_cancel::cancelled());
        }
        let span = Span {
            start,
            target,
            guaranteed,
            prove_end,
        };
        // The caller may change media at progress boundaries, so do not
        // advance the producer past a callback. Short extensions keep their
        // existing worker pool. Reserve one configured worker for the master.
        if workers.workers() >= 3
            && target - start >= 2 * BLOCK as u64
            && cache.progress.is_none()
            && let Some(mut master) = graph.take_sampler_master(BLOCK)?
        {
            let result = std::thread::scope(|scope| {
                let (send, receive) = std::sync::mpsc::sync_channel::<MasterBlock<'_>>(0);
                let master = &mut master;
                let worker = std::thread::Builder::new()
                    .name("range-master".into())
                    .spawn_scoped(scope, move || -> Result<(), String> {
                        for (output, transport) in receive {
                            if crate::render_cancel::stopped(cancel) {
                                return Err(crate::render_cancel::cancelled());
                            }
                            let began = std::time::Instant::now();
                            master.process(output, &transport, cancel)?;
                            crate::stage_log::push_worker("sampler window master", began);
                        }
                        Ok(())
                    })
                    .map_err(|error| error.to_string())?;
                // Ownership of the only sender ends on every exit, even a
                // declined width proof. Join before consulting either result.
                let mixed = self.mix_blocks(cache, span, workers.workers() - 1, Some(send));
                worker
                    .join()
                    .map_err(|_| "Sampler master worker panicked".to_string())??;
                mixed
            });
            master.restore(self.graph.get_mut().expect("exclusively owned sampler mix"));
            if crate::render_cancel::stopped(cancel) {
                return Err(crate::render_cancel::cancelled());
            }
            return result;
        }
        self.mix_blocks(cache, span, workers.workers(), None)
    }

    fn mix_blocks<'a>(
        &'a mut self,
        cache: &RenderCache,
        span: Span,
        workers: usize,
        send: Option<std::sync::mpsc::SyncSender<MasterBlock<'a>>>,
    ) -> Result<bool, String> {
        let Span {
            mut start,
            target,
            guaranteed,
            prove_end,
        } = span;
        let graph = self.graph.get_mut().expect("exclusively owned sampler mix");
        let cancel = cache.cancel.as_ref();
        // Capacity was admitted above. Each handoff transfers exclusive
        // access to disjoint stereo frames, without another history buffer.
        self.audio.resize(target as usize * 2, 0.0);
        let mut remaining = &mut self.audio[start as usize * 2..];
        // A request owns its workers and scratch. A hit needs neither, and
        // the cached DSP state never keeps a thread alive between requests.
        let mut source_workers = None;
        let parallelism = workers.min(self.lanes.len());
        let mut buffers = vec![Vec::new(); self.lanes.len()];
        let rate = self.rate;
        while start < target {
            if crate::render_cancel::stopped(cancel) {
                return Err(crate::render_cancel::cancelled());
            }
            let flushing = start >= guaranteed;
            let limit = if flushing {
                target
            } else {
                target.min(guaranteed)
            };
            let stop = limit.min(start + BLOCK as u64);
            let samples = (stop - start) as usize * 2;
            let mut jobs = Vec::with_capacity(self.lanes.len());
            jobs.resize_with(self.lanes.len(), || None);
            let mut active_count = 0;
            for (index, (lane, buffer)) in self.lanes.iter_mut().zip(&mut buffers).enumerate() {
                buffer.clear();
                if crate::render_cancel::stopped(cancel) {
                    return Err(crate::render_cancel::cancelled());
                }
                if flushing {
                    // The complete renderer pads track inputs with silence
                    // while running the master's remaining lookahead.
                    buffer.resize(samples, 0.0);
                    continue;
                }
                let first = lane
                    .events
                    .partition_point(|event| event.time_samples < start);
                let last = lane
                    .events
                    .partition_point(|event| event.time_samples < stop);
                let events = &lane.events[first..last];
                if lane.sampler.is_none() {
                    if !events.iter().any(opens_sampler) {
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
                    // Certify the exact patch that supplies the voice. A
                    // separate file read can observe a different release.
                    lane.release_fits =
                        patch.max_release_seconds() <= f64::from(DEFAULT_RENDER_TAIL_SECONDS);
                    if prove_end && !lane.release_fits {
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
                if !active && graph.track_route_delay_frames(index) == 0 {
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
            let output = remaining
                .split_off_mut(..samples)
                .expect("block within sampler extension");
            let scheduled = if let Some(pool) = source_workers.as_mut() {
                let _stage = crate::stage_log::stage("sampler window scheduled mix");
                graph
                    .process_offline_with_sources(
                        &mut buffers,
                        Some(&transport),
                        output,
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
                output.copy_from_slice(graph.mix_processed_in_pool(
                    &mut buffers,
                    Some(transport.clone()),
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
            if let Some(send) = &send {
                send.send((output, transport))
                    .map_err(|_| "Sampler master worker stopped".to_string())?;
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

#[test]
fn sampler_windows_account_for_parallel_bus_scratch() {
    use std::fmt::Write;
    let mut score = String::from("@project\n");
    for index in 0..32 {
        writeln!(score, "@bus b{index}").unwrap();
    }
    for index in 0..220 {
        writeln!(
            score,
            "@track t{index} | instrument: audio/clip\n  mix: | send(b{}: 50%)",
            index % 32
        )
        .unwrap();
    }
    let project = oc_dsl::parse(&score).unwrap();
    let graph = AudioGraph::try_from_project_with_source_latencies(&project, 8000, &[]).unwrap();
    let mut scratch = PcmBudget::with_limit(BLOCK_PCM_BYTES);
    scratch.stereo(BLOCK, project.tracks.len()).unwrap();
    graph.admit_offline_pcm(&mut scratch, BLOCK, None).unwrap();
    assert!(!fits_sampler_block(&graph, project.tracks.len()));
}
