//! Incremental render driver and mixing.

use super::*;
use crate::block_workers::BlockWorkers;
use crate::render_memory::PcmBudget;

/// Resident and block mixers report one admitted interval per pass. Track
/// counts are evaluated only when the caller opted into diagnostics.
#[cfg(feature = "perf-log")]
pub(super) fn report_mix_work(frames: usize, inputs: impl FnOnce() -> usize) {
    if oc_diag::perf_enabled() {
        oc_diag::counter_in("render.cache.mix_inputs", "tracks").add(inputs() as u64);
        oc_diag::counter_in("render.cache.mix_frames", "frames").add(frames as u64);
    }
}

pub(super) fn permits_offline_flow(graph: &AudioGraph, budget: PcmBudget, frames: usize) -> bool {
    fits_offline_flow(
        budget,
        frames,
        graph
            .routing
            .iter()
            .filter(|route| route.sends.iter().any(|send| send.pre_fader))
            .count(),
        graph.bus_chains.len(),
    )
}

/// A full-span schedule retains an additional tap per pre-fader source
/// and at most one routing scratch buffer per bus. Decline it before
/// preparing the graph when that storage exceeds 128 MiB or the remaining
/// whole-span PCM budget.
fn fits_offline_flow(
    mut budget: PcmBudget,
    frames: usize,
    pre_fader_tracks: usize,
    buses: usize,
) -> bool {
    const MAX_EXTRA_BYTES: usize = 128 * 1024 * 1024;
    let Some(buffers) = pre_fader_tracks.checked_add(buses) else {
        return false;
    };
    PcmBudget::with_limit(MAX_EXTRA_BYTES)
        .stereo(frames, buffers)
        .is_ok()
        && budget.stereo(frames, buffers).is_ok()
}

#[derive(Debug, thiserror::Error)]
pub(super) enum ScopedRenderError {
    #[error("{}", crate::render_cancel::CANCELLED_MESSAGE)]
    Cancelled,
    #[error("No events to render")]
    Empty,
    #[error("Requested prefix exceeds the proven source lookahead")]
    UnprovenPrefix,
    #[error("{0}")]
    PcmBudget(String),
    #[error("{0}")]
    Message(String),
}

impl From<String> for ScopedRenderError {
    fn from(message: String) -> Self {
        Self::Message(message)
    }
}

impl From<&str> for ScopedRenderError {
    fn from(message: &str) -> Self {
        Self::Message(message.into())
    }
}

impl From<ScopedRenderError> for String {
    fn from(error: ScopedRenderError) -> Self {
        error.to_string()
    }
}

/// A scoped render either leaves its master in the cache or hands it to
/// the caller. Range reads only copy the requested frames in either case.
pub(super) enum RenderedMaster {
    Cached,
    Reused,
    Owned(Vec<f32>),
}

// A spill releases the previous PCM while building a replacement. Publish
// new identities only after the pass has actually retained its master.
#[derive(Default)]
struct PreparedInputs {
    state_files: VstStateFiles,
    synth_assets: source_horizon::SynthAssets,
    master: Option<Box<master::MasterIdentity>>,
    sample_pool: Arc<Mutex<oc_synth::sampler::SamplePool>>,
}

impl RenderCache {
    /// Incrementally render only dirty tracks, then remix.
    /// `plugin_instances`: live CLAP plugin instances keyed by preset name.
    /// Tracks with CLAP presets are rendered through their plugin instance.
    /// Other tracks are rendered through the SoundFont player.
    pub fn render_incremental(
        &mut self,
        project: &Project,
        soundfont_path: &Path,
        sample_rate: u32,
        plugin_instances: &mut HashMap<String, ClapInstance>,
    ) -> Result<Vec<f32>, String> {
        let _timer = oc_diag::perf_counter("cache.incremental.ms").map(oc_diag::Timer::start);
        self.render_scoped(
            project,
            soundfont_path,
            sample_rate,
            plugin_instances,
            RenderPass {
                timeline: None,
                scope: RenderScope::Full,
                target: RenderTarget::Cache,
                workers: self.worker_options.unwrap_or_default(),
            },
        )
        .map_err(Into::into)
    }

    /// Re-hash every track's clips, including each clip's media stamp, and mark
    /// the tracks whose identity changed. A changed clip invalidates its track
    /// even when no caller set a dirty flag, so a replaced media file re-renders
    /// and its cached post-FX snapshot is dropped.
    pub(super) fn refresh_clip_fingerprints(&mut self, project: &Project, sample_rate: u32) {
        // A range can return a cached master or post-insert snapshot without
        // entering the full renderer. Invalidate before either reuse decision.
        let clock = helpers::source_clock_fingerprint(project);
        if let Some(previous) = self.source_clock
            && (self.sample_rate != sample_rate || previous != clock)
        {
            self.discard_cached_pcm();
        }
        self.source_clock = Some(clock);
        self.sample_rate = sample_rate;

        let count = project.tracks.len();
        if self.track_clip_fingerprints.len() < count {
            self.track_clip_fingerprints.resize(count, 0);
        }
        if self.track_dirty.len() < count {
            self.track_dirty.resize(count, true);
        }
        let root = self.resource_root.clone();
        let clips = clips_by_track(project);
        let mut media = ClipMediaVersions::new(root.as_deref());
        let eager_media = self.eager_media.clone();
        let empty_stamps = NativeStateStamps::new();
        if self.eager_audition {
            media =
                media.with_ready_stamps(eager_media.as_ref().map_or(&empty_stamps, |m| &m.stamps));
        }
        for (index, track) in project.tracks.iter().enumerate() {
            let fingerprint = fingerprint_with_media(
                project,
                track,
                sample_rate,
                clips.get(track.name.as_str()).map_or(&[], Vec::as_slice),
                &mut media,
            );
            if self.track_clip_fingerprints[index] != fingerprint {
                self.track_clip_fingerprints[index] = fingerprint;
                self.mark_track_dirty(index);
            }
        }
    }

    pub(super) fn render_scoped(
        &mut self,
        project: &Project,
        soundfont_path: &Path,
        sample_rate: u32,
        plugin_instances: &mut HashMap<String, ClapInstance>,
        pass: RenderPass<'_>,
    ) -> Result<Vec<f32>, ScopedRenderError> {
        match self.render_scoped_master(
            project,
            soundfont_path,
            sample_rate,
            plugin_instances,
            pass,
        )? {
            RenderedMaster::Cached | RenderedMaster::Reused => {
                Ok(self.master_buffer.clone().unwrap_or_default())
            }
            RenderedMaster::Owned(master) => Ok(master),
        }
    }

    fn render_scoped_master(
        &mut self,
        project: &Project,
        soundfont_path: &Path,
        sample_rate: u32,
        plugin_instances: &mut HashMap<String, ClapInstance>,
        pass: RenderPass<'_>,
    ) -> Result<RenderedMaster, ScopedRenderError> {
        self.admit_project_version(project)?;
        // Retained live CLAP owners may have failed since the last successful
        // render. A clean master is not permission to bypass their authority.
        for instance in plugin_instances.values() {
            if let Err(error) = crate::processing_failure::effect(instance, self.cancel.as_ref()) {
                self.discard_cached_pcm();
                return Err(error.to_string().into());
            }
        }
        let prefix = matches!(pass.scope, RenderScope::Prefix { .. });
        let mut inputs = PreparedInputs::default();
        if self.eager_audition {
            inputs.sample_pool = self.eager_media.as_ref().map_or_else(
                || Arc::new(Mutex::new(oc_synth::sampler::SamplePool::ready_kit_pool())),
                |media| Arc::clone(&media.kits),
            );
        }
        let result = self.render_scoped_inner(
            project,
            soundfont_path,
            sample_rate,
            plugin_instances,
            pass,
            &mut inputs,
        );
        if result.is_err() {
            self.discard_cached_pcm();
        } else {
            self.vst_state_files = inputs.state_files;
            if !matches!(result, Ok(RenderedMaster::Reused)) {
                self.remember_ready_media(project, sample_rate, &inputs.sample_pool);
            }
            if prefix || matches!(result, Ok(RenderedMaster::Cached | RenderedMaster::Reused)) {
                self.master_identity = inputs.master;
            }
        }
        result
    }

    // No horizon means no reusable source buffers. Leave track_dirty
    // untouched so a subset or a mixer edit always rebuilds its inputs.
    pub(super) fn master_only(&self) -> bool {
        !self.mix_dirty && self.render_horizon_samples == 0 && self.master_buffer.is_some()
    }

    pub(super) fn retain_spilled_master(
        &mut self,
        master: Vec<f32>,
        target: RenderTarget,
    ) -> RenderedMaster {
        let mut budget = self.mix_pcm_budget;
        if matches!(target, RenderTarget::Cache)
            && !self.consume_source_buffers
            && self.stem_block_sink.is_none()
            && self.stem_capture.is_none()
            && budget.stereo(master.len() / 2, 2).is_ok()
        {
            self.master_buffer = Some(master);
            self.mix_dirty = false;
            RenderedMaster::Cached
        } else {
            RenderedMaster::Owned(master)
        }
    }

    pub(super) fn discard_cached_pcm(&mut self) {
        self.render_horizon_samples = 0;
        self.duration_seconds = 0.0;
        self.mark_all_dirty();
        self.master_buffer = None;
        self.master_identity = None;
        self.spilled_window_start = None;
        self.track_buffers
            .iter_mut()
            .for_each(|buffer| *buffer = None);
        self.aux_buffers.clear();
        self.pattern_buffers.clear();
        self.pattern_dirty
            .values_mut()
            .for_each(|dirty| *dirty = true);
        if let Some(capture) = &mut self.stem_capture {
            clear_failed_capture(capture);
        }
    }

    fn admit_project_version(&mut self, project: &Project) -> Result<(), String> {
        oc_dsl::version::resolve(project.ocp_version.as_deref())
            .map(drop)
            .inspect_err(|_| self.discard_cached_pcm())
            .map_err(|error| error.to_string())
    }

    fn render_scoped_inner(
        &mut self,
        project: &Project,
        soundfont_path: &Path,
        sample_rate: u32,
        plugin_instances: &mut HashMap<String, ClapInstance>,
        pass: RenderPass<'_>,
        inputs: &mut PreparedInputs,
    ) -> Result<RenderedMaster, ScopedRenderError> {
        let state_files = &mut inputs.state_files;
        let RenderPass {
            timeline,
            mut scope,
            target,
            workers: worker_options,
        } = pass;
        let requested_project = project;
        let authored_presets = &project.presets;
        let fingerprints_ready = scope.is_full() && timeline.is_some();
        let timeline = match timeline {
            Some(prepared) => std::borrow::Cow::Borrowed(prepared),
            None => render_timeline(project)?,
        };
        let project = timeline.as_ref();
        let clock = oc_dsl::timing::ProjectClock::new(&project.properties)?;
        // Clone the flag once: every loop below can then poll it without
        // borrowing the cache field it is also mutating.
        let cancel = self.cancel.clone();
        if crate::render_cancel::stopped(cancel.as_ref()) {
            return Err(ScopedRenderError::Cancelled);
        }
        // A pattern's preset overrides the preset of every track that hosts it,
        // for that pattern's clips only. Each placement becomes an independent
        // source lane with its own instrument and inserts, and a track's
        // lanes are summed before its effects. The layout is part of the cache
        // identity: a changed split makes every cached source buffer stale.
        let planned;
        let (batch, inputs_batch) = match &mut scope {
            RenderScope::SourceBatch {
                program, inputs, ..
            } => (Some(*program), Some(std::mem::take(inputs))),
            _ => (None, None),
        };
        let (lane_project, targets) = if let Some(program) = batch {
            (program.project, program.targets)
        } else {
            planned = crate::source_lanes::plan(project)?;
            (planned.tracks(), planned.targets.as_slice())
        };
        // The outer full pass prepared the request owners. Reapplying their
        // state between batches would reset prior MIDI and controller history.
        if batch.is_none() && !self.eager_audition {
            super::clap_prepare::prepare_clap_render_owners(
                lane_project,
                plugin_instances,
                self.resource_root.as_deref(),
            )?;
        }
        let num_tracks = project.tracks.len();
        let num_lanes = targets.len();
        if self.lane_targets != targets {
            self.lane_targets = targets.to_vec();
            self.mark_all_dirty();
            self.aux_buffers.clear();
        }
        let cache_master = scope.is_full()
            && matches!(target, RenderTarget::Cache)
            && !self.consume_source_buffers
            && self.stem_capture.is_none()
            && self.stem_block_sink.is_none()
            && plugin_instances.is_empty();
        let cache_prefix = matches!(scope, RenderScope::Prefix { .. })
            && plugin_instances.is_empty()
            && master::native_master(project, true);
        // The outer spill pass validated the same lanes and owns their
        // dependencies. A PCM batch has no independently reusable output.
        let mut sampler_files = None;
        if batch.is_none() && self.eager_audition {
            self.native_state_stamps = self
                .eager_media
                .as_ref()
                .map_or_else(NativeStateStamps::new, |media| media.stamps.clone());
        } else if batch.is_none() {
            let (stamps, files) = self.native_resources(
                project,
                lane_project,
                authored_presets,
                soundfont_path,
                cache_master || cache_prefix,
            )?;
            sampler_files = files;
            if stamps != self.native_state_stamps || (cache_master && sampler_files.is_none()) {
                self.mark_all_dirty();
                self.native_state_stamps = stamps;
            }
        }
        if cache_prefix && let Some(files) = sampler_files.take() {
            inputs.master = master::MasterIdentity::admit(requested_project, soundfont_path, files);
        }
        // A range already refreshed the exact played timeline before choosing
        // a full or subset request. Direct renders need the same validation.
        if !fingerprints_ready && batch.is_none() {
            self.refresh_clip_fingerprints(project, sample_rate);
        }
        if scope.is_full()
            && self.reuse_native_master(
                requested_project,
                project,
                soundfont_path,
                sampler_files,
                &mut inputs.master,
            )
        {
            if crate::render_cancel::stopped(cancel.as_ref()) {
                return Err(ScopedRenderError::Cancelled);
            }
            return Ok(RenderedMaster::Reused);
        }
        let (mut source_chains, scheduled) = if let Some(inputs) = inputs_batch {
            (inputs.chains, Some((inputs.performance, inputs.events)))
        } else {
            let chains = lane_project
                .tracks
                .iter()
                .map(|lane| {
                    crate::source_lanes::effect_chain_with_resources(
                        project,
                        lane,
                        sample_rate,
                        self.resource_root.as_deref(),
                    )
                })
                .collect::<Result<Vec<_>, _>>()?;
            (chains, None)
        };
        self.track_source_tails = vec![0; num_tracks];
        for (lane, chain) in source_chains.iter().enumerate() {
            let target = targets[lane];
            self.track_source_tails[target] =
                self.track_source_tails[target].max(chain.tail_samples());
        }
        let progress_total = num_tracks.max(1);
        let mut progress_done = 0usize;
        // Every source batch borrows the outer pass's validated project and
        // live owners. Revalidate on a new request, never per PCM partition.
        if batch.is_none() {
            crate::render::validate_gain_project(project)?;
            // A clean source buffer must not hide an invalid instrument edit.
            for track in &lane_project.tracks {
                if let Some(preset) = track
                    .preset
                    .as_deref()
                    .and_then(|name| lane_project.presets.iter().find(|p| p.name == name))
                    && (preset.source.as_deref() == Some("builtin")
                        || preset
                            .plugin
                            .as_deref()
                            .is_some_and(|id| id.starts_with("builtin.")))
                {
                    validate_builtin_plugin_id(
                        preset.plugin.as_deref().unwrap_or("builtin.test_tone"),
                    )
                    .map_err(|error| {
                        format!(
                            "Preset '{}' on track '{}': {error}",
                            preset.name, track.name
                        )
                    })?;
                }
            }

            // Never substitute a different instrument when the caller failed to
            // instantiate a declared CLAP preset. Check before discovery or audio
            // allocation so this failure is deterministic even without a registry.
            for track in &lane_project.tracks {
                if let Some(preset) = lane_project
                    .presets
                    .iter()
                    .find(|p| Some(&p.name) == track.preset.as_ref())
                    && preset.source.as_deref() == Some("clap")
                    && !plugin_instances.contains_key(&preset.name)
                {
                    return Err(format!(
                        "CLAP preset '{}' has no loaded instance; refusing SoundFont fallback",
                        preset.name
                    )
                    .into());
                }
            }
            if let Some(error) = oc_host::plugin_preset_render_error(lane_project) {
                return Err(error.into());
            }
            validate_aux_sends(lane_project)?;
        }

        // Resize track arrays if project changed
        while self.track_buffers.len() < num_tracks {
            self.track_buffers.push(None);
            self.track_dirty.push(true);
            self.track_source_latencies.push(0);
        }
        // Trim if tracks were removed
        self.track_buffers.truncate(num_tracks);
        self.track_dirty.truncate(num_tracks);
        self.track_source_latencies.truncate(num_tracks);
        self.track_clip_fingerprints.truncate(num_tracks);
        self.track_ramp_fingerprints.truncate(num_tracks);
        self.aux_pairs.truncate(num_tracks);
        self.aux_buffers.retain(|(track, _), _| *track < num_tracks);

        // A changed hairpin changes the sampler's layer mix, so its track must
        // re-render even when no caller cleared a dirty flag.
        while self.track_ramp_fingerprints.len() < num_tracks {
            self.track_ramp_fingerprints.push(0);
        }
        for (index, track) in project.tracks.iter().enumerate() {
            let fingerprint = track_ramp_fingerprint(project, track, &clock)?;
            if self.track_ramp_fingerprints[index] != fingerprint {
                self.track_ramp_fingerprints[index] = fingerprint;
                self.mark_track_dirty(index);
            }
        }

        // A changed aux-output request needs a fresh capture from that plugin.
        let aux_pairs = aux_pairs_by_track(project);
        for (index, (previous, current)) in self.aux_pairs.iter().zip(&aux_pairs).enumerate() {
            if previous != current {
                self.track_dirty[index] = true;
            }
        }
        for index in self.aux_pairs.len()..aux_pairs.len() {
            self.track_dirty[index] = true;
        }
        self.aux_pairs = aux_pairs;

        // Build reverse map: pattern name → track indices that use it via clips
        self.pattern_to_tracks.clear();
        for (i, track) in project.tracks.iter().enumerate() {
            for clip in track.pattern_clips() {
                self.pattern_to_tracks
                    .entry(clip.pattern.clone())
                    .or_default()
                    .push(i);
            }
        }

        // Determine total duration from all events
        let interpret_start = std::time::Instant::now();
        let settings = InterpretSettings {
            sample_rate,
            ..Default::default()
        };
        // Only the checked render interpreter may separate the native and
        // legacy representations. Batches consume its original decisions.
        let (mut performance, mut all_events) = if let Some(prepared) = scheduled {
            prepared
        } else {
            let performance =
                prepare_performance_tracks(lane_project, sample_rate, plugin_instances)?;
            let events = interpret::try_interpret_source_at(
                lane_project,
                &settings,
                self.resource_root.as_deref(),
            )?;
            (performance, events)
        };
        // Reuse the regular preparation, validation and MIDI timeline before
        // the ordinary scratch renderer truncates its input and adds tails.
        if let RenderScope::SamplerWindow(_, end) = scope
            && targets.iter().copied().eq(0..num_tracks)
            && source_chains.iter().all(|chain| chain.effects.is_empty())
            && let Some(mut prefix) = super::window::sampler::SamplerPrefix::prepare(
                self,
                requested_project,
                project,
                lane_project,
                &all_events,
            )?
            && prefix.extend(self, end, worker_options)?
        {
            self.bounded_range = Some(super::window::bounded::BoundedRange::Sampler(Box::new(
                prefix,
            )));
            return Ok(RenderedMaster::Owned(Vec::new()));
        }
        // Eligible origin mixes need only the future source frames consumed by
        // master latency compensation. Keep the same graph for the mix, then
        // finish its input delays when the instruments report their latency.
        let mut prefix_graph = None;
        let mut tap_sources;
        let tap_request;
        let mut requested_taps = None;
        let prefix_request;
        let scope = if let RenderScope::Prefix {
            audition,
            window,
            end,
            terminal,
        } = scope
            && window.start_sample == 0
            && (!terminal || cache_prefix)
            && (spill::exact_prefix(project)
                || (audition.is_some() && cache_prefix && self.can_spool_mix(project)))
        {
            let graph = self.graph_for(project, sample_rate, None)?;
            let lead = u64::from(
                self.range_origin
                    .lead_in(graph.pre_master_latency_samples()),
            );
            let needed = end.saturating_add(self.range_origin.head_trim(&graph));
            // Source inserts run outside the mixer. Never assume an unknown
            // processor starts from silence, or guess its latency from a tail.
            if let Some(start) = audition
                && cache_prefix
                && self.can_spool_mix(project)
                && self.spill_retain_window.is_some()
                && source_chains.iter().all(|chain| chain.effects.is_empty())
                && let Some(plan) =
                    graph.audition_plan(start.saturating_add(lead), end.saturating_add(lead))
                && plan.end == needed
                && plan.end <= window.end_sample
            {
                self.spill_retain_window = Some((start as usize)..(end as usize));
                self.audition_plan = Some(plan);
            }
            if self.eager_audition {
                let Some(plan) = &self.audition_plan else {
                    log::debug!("Eager audition refused by graph demand admission");
                    return Err(ScopedRenderError::UnprovenPrefix);
                };
                let output_frames = end - audition.expect("admitted eager audition start");
                let history_frames = (plan.end - plan.start).saturating_sub(output_frames);
                let limit = u64::from(sample_rate) * window::EAGER_HISTORY_SECONDS;
                if history_frames > limit {
                    log::debug!(
                        "Eager audition refused by graph replay limit ({history_frames} > {limit} frames)"
                    );
                    return Err(ScopedRenderError::UnprovenPrefix);
                }
            }
            if self.audition_plan.is_none() && !spill::exact_prefix(project) {
                return Err(ScopedRenderError::UnprovenPrefix);
            }
            if terminal && self.audition_plan.is_none() {
                // The content boundary can include muted clips or authored
                // rests. Check the played program's minimum horizon before
                // truncating events or spending work on any source PCM.
                let last_event = all_events
                    .iter()
                    .filter(|event| performance[event.track_index].is_none())
                    .map(|event| event.time_samples)
                    .chain(
                        performance
                            .iter()
                            .flatten()
                            .filter_map(|commands| commands.last().map(|event| event.sample)),
                    )
                    .max();
                let audio_end = crate::audio_clip::project_end_frame(project, sample_rate)?;
                let arrangement_end =
                    oc_dsl::arrangement::playback_floor_sample(project, sample_rate)?;
                let horizon = source_horizon::render_horizon(source_horizon::SourceHorizon {
                    ends: &[last_event.unwrap_or(0)],
                    tails: &[0],
                    audio_end,
                    fallback_tail: u64::from(sample_rate) * u64::from(DEFAULT_RENDER_TAIL_SECONDS),
                    minimum_end: ((self.minimum_duration_seconds * f64::from(sample_rate)).ceil()
                        as u64)
                        .max(arrangement_end),
                })?;
                // The full scope can be empty even when a minimum duration
                // is set. Do not let the prefix synthesize its own horizon.
                if needed > horizon
                    || needed > window.end_sample
                    || (last_event.is_none() && audio_end == 0 && arrangement_end == 0)
                {
                    return Err(ScopedRenderError::UnprovenPrefix);
                }
            }
            self.prefix_width_inputs = Some(WidthInputs::new(&graph));
            prefix_graph = Some(graph);
            if terminal && self.audition_plan.is_some() {
                // Only the mix is windowed. Use the same event admission,
                // instrument tails and source horizon as an entire project.
                // This is a scratch render, never a reusable full master.
                RenderScope::Full
            } else {
                prefix_request = RangeRenderRequest {
                    end_sample: needed.min(window.end_sample),
                    ..window.clone()
                };
                RenderScope::Window(&prefix_request)
            }
        } else if matches!(scope, RenderScope::Prefix { terminal: true, .. })
            || self.eager_audition && matches!(scope, RenderScope::Prefix { .. })
        {
            if self.eager_audition {
                log::debug!("Eager audition refused by native prefix admission");
            }
            return Err(ScopedRenderError::UnprovenPrefix);
        } else if let RenderScope::TrackTaps(taps) = scope {
            let graph = self.graph_for(project, sample_rate, None)?;
            tap_sources = taps.tracks.to_vec();
            if graph.has_track_inputs() {
                tap_sources.extend(graph.control_source_tracks());
                tap_sources.extend(graph.sidechain_source_tracks());
                tap_sources.sort_unstable();
                tap_sources.dedup();
            }
            expand_shared_output_groups(project, &mut tap_sources);
            prefix_graph = Some(graph);
            requested_taps = Some(taps);
            if let Some(end) = super::window::guarded_window_end(
                project,
                sample_rate,
                &tap_sources,
                taps.start + taps.frames as u64,
            )? {
                tap_request = RangeRenderRequest {
                    start_sample: 0,
                    end_sample: end,
                    tracks: Some(tap_sources),
                    stems: false,
                };
                RenderScope::Window(&tap_request)
            } else {
                RenderScope::Tracks(&tap_sources)
            }
        } else {
            scope
        };
        self.prefix_source_end = scope
            .window()
            .filter(|_| cache_prefix)
            .map(|window| window.end_sample);
        // Source batches keep the origin prefix's lookahead boundary. The
        // SoundFont job can still consume the complete lane for width evidence.
        let prefix_end = prefix_graph
            .as_ref()
            .and(scope.window())
            .map(|window| window.end_sample)
            .or_else(|| batch.and_then(|program| program.prefix_end));
        // Certify the whole authored source program before a window truncates
        // its events. The actual prepared instrument owns the proof.
        let prepared;
        let source_proof_plan = if let Some(program) = batch {
            program.proofs
        } else {
            let mut programs = if scope.window().is_some() || self.audition_plan.is_some() {
                super::window::mono_proof::source_programs(&all_events, num_lanes)
            } else {
                vec![None; num_lanes]
            };
            for (program, performance) in programs.iter_mut().zip(&performance) {
                if performance.is_some() {
                    *program = None;
                }
            }
            prepared = super::window::mono_proof::SourceProofPlan::new(
                lane_project,
                programs,
                self.resource_root.as_deref(),
            );
            &prepared
        };
        // Remove ALL generated defaults for explicit performance tracks.
        all_events.retain(|event| performance[event.track_index].is_none());
        if let Some(tracks) = scope.tracks() {
            for (lane, slot) in performance.iter_mut().enumerate() {
                if !tracks.contains(&targets[lane]) {
                    *slot = None;
                }
            }
        }
        if let Some(scope) = scope.window() {
            let (start, end) = (scope.start_sample, scope.end_sample);
            for commands in performance.iter_mut().flatten() {
                commands.retain(|command| command.sample >= start && command.sample < end);
                for command in commands.iter_mut() {
                    command.sample -= start;
                }
            }
            // Origin windows retain the future events until source selection.
            // A short SoundFont lane can certify its complete output in one job.
            if prefix_graph.is_none() || requested_taps.is_some() {
                all_events.retain(|event| event.time_samples >= start && event.time_samples < end);
                for event in &mut all_events {
                    event.time_samples -= start;
                }
            }
        }
        // A window shifts its events to frame 0, so anything that reads the
        // timeline (automation, tempo clocks, plugin transport) must be told
        // where the window starts.
        let timeline_start = scope.window().map_or(0, |window| window.start_sample);
        let performance_end = performance
            .iter()
            .flatten()
            .flat_map(|events| events.iter())
            .map(|event| event.sample)
            .max();
        if batch.is_none() {
            crate::stage_log::push("interpret", interpret_start);
        }
        let mut audio_end = 0;
        if batch.is_none() {
            audio_end = crate::audio_clip::project_end_frame(project, sample_rate)?;
            for track in &lane_project.tracks {
                let preset = lane_project
                    .presets
                    .iter()
                    .find(|p| Some(&p.name) == track.preset.as_ref());
                if preset.and_then(|p| p.plugin.as_deref())
                    == Some(oc_synth::audio_region::PLUGIN_ID)
                {
                    let (document, _) = oc_synth::audio_region::load_document(
                        &crate::preset::builtin_track_params_untrimmed(lane_project, preset, track),
                        self.resource_root.as_deref(),
                    )?;
                    audio_end = audio_end.max(document.end_frame(sample_rate)?);
                }
            }
        }
        let arrangement_end =
            if scope.window().is_some() || matches!(scope, RenderScope::SourceBatch { .. }) {
                // Explicit windows and spill batches already own their frame count.
                0
            } else {
                oc_dsl::arrangement::playback_floor_sample(project, sample_rate)?
            };
        if all_events.is_empty()
            && audio_end == 0
            && performance_end.is_none()
            && arrangement_end == 0
            && scope.is_full()
        {
            self.render_horizon_samples = 0;
            return Err(ScopedRenderError::Empty);
        }
        let mut export_end = u64::MAX;
        let total_frames = if let RenderScope::SourceBatch { frames, .. } = scope {
            frames
        } else if let Some(scope) = scope.window() {
            scope.end_sample - scope.start_sample
        } else {
            let mut ends = vec![0; num_lanes];
            let mut active_lanes = vec![false; num_lanes];
            for event in &all_events {
                let end = ends
                    .get_mut(event.track_index)
                    .ok_or("instrument horizon event lane out of range")?;
                *end = (*end).max(event.time_samples);
                active_lanes[event.track_index] = true;
            }
            for (lane, (end, commands)) in ends.iter_mut().zip(&performance).enumerate() {
                if let Some(last) = commands.as_ref().and_then(|commands| commands.last()) {
                    *end = (*end).max(last.sample);
                    active_lanes[lane] = true;
                }
            }
            if let Some(tracks) = scope.tracks() {
                let mut selected = vec![false; num_tracks];
                for &track in tracks {
                    selected[track] = true;
                }
                for (active, &target) in active_lanes.iter_mut().zip(targets) {
                    *active &= selected[target];
                }
            }
            #[cfg(test)]
            {
                self.counters.instrument_tail_passes += 1;
            }
            let timing_evidence = self
                .range_clock
                .as_mut()
                .and_then(|clock| clock.dependencies.as_mut())
                .map(|dependencies| {
                    dependencies.prepare_timing(num_tracks);
                    source_horizon::SourceTimingEvidence {
                        dependencies,
                        targets,
                        cancel: cancel.as_ref(),
                    }
                });
            let tails = instrument_tails_by_lane(
                state_files,
                lane_project,
                authored_presets,
                plugin_instances,
                sample_rate,
                self.resource_root.as_deref(),
                InstrumentTailProbes {
                    vst3: self.vst3_tail_probe,
                    vst2: self.vst2_tail_probe,
                    synth: Some(source_horizon::SynthHorizonContext {
                        assets: &mut inputs.synth_assets,
                        active_lanes: &active_lanes,
                        kit_pool: (self.capture_foreground_media.is_some() || self.eager_audition)
                            .then_some(inputs.sample_pool.as_ref()),
                        evidence: timing_evidence,
                    }),
                },
            )?;
            // Tail probes have admitted the same state files required by
            // the source pass. Invalidate every shared output and post-FX
            // snapshot even when the new state declares an identical tail.
            if *state_files != self.vst_state_files {
                self.mark_all_dirty();
            }
            let horizon = source_horizon::SourceHorizon {
                ends: &ends,
                tails: &tails,
                audio_end,
                fallback_tail: u64::from(sample_rate) * u64::from(DEFAULT_RENDER_TAIL_SECONDS),
                minimum_end: ((self.minimum_duration_seconds * f64::from(sample_rate)).ceil()
                    as u64)
                    .max(arrangement_end),
            };
            if let Some(limit) = self.export_tail_frames {
                // Source release and downstream effects share a single budget.
                export_end = horizon.program_end().saturating_add(limit);
            }
            source_horizon::render_horizon(horizon)?.min(export_end)
        };
        let (total_frames, prefix_end) = if let Some(plan) = &mut self.audition_plan {
            // A terminal audition still needs the same width evidence as a
            // prefix. Only the mixer can contribute beyond the source end.
            let frames = plan.limit_sources(total_frames);
            (frames, Some(frames))
        } else {
            (total_frames, prefix_end)
        };
        self.duration_seconds = total_frames as f64 / sample_rate as f64;
        let total_samples = usize::try_from(total_frames)
            .map_err(|_| "instrument tail render length exceeds platform size".to_string())?;

        let tail_end = if scope.window().is_some() || prefix_end.is_some() {
            // A guarded prefix already covers every frame this pass will read.
            total_samples
        } else if let Some(taps) = requested_taps {
            // An exact tap can reach into the tail beyond the source horizon.
            usize::try_from(taps.start.saturating_add(taps.frames as u64)).unwrap_or(usize::MAX)
        } else {
            usize::try_from(export_end).unwrap_or(usize::MAX)
        };

        // Source lanes and cached track PCM can coexist while their outputs
        // are folded. Include each independently captured auxiliary pair.
        let selected = scope.tracks();
        // A cold subset has no source history for unrelated tracks. Retain
        // their graph slots (routing and latency) but never allocate or
        // charge a whole silent timeline for each one. Only use the sparse
        // path when no omitted insert or control feed can generate audio.
        let retain_selection = requested_taps.is_some() || scope.retains_selected_sources_only();
        let sparse_subset = !retain_selection
            && matches!(scope, RenderScope::Window(_) | RenderScope::Tracks(_))
            && selected.is_some_and(|tracks| !tracks.is_empty() && tracks.len() < num_tracks)
            && self.stem_capture.is_none()
            && self.aux_pairs.iter().all(Vec::is_empty)
            && spill::eligible(project);
        let included = |track| selected.is_none_or(|tracks| tracks.contains(&track));
        let mut track_frames = vec![0usize; num_tracks];
        for (track, frames) in track_frames.iter_mut().enumerate() {
            if !(retain_selection || sparse_subset) || included(track) {
                *frames = total_samples;
            }
        }
        for (track, pairs) in self.aux_pairs.iter().enumerate() {
            if included(track) {
                track_frames[track] = total_samples
                    .checked_mul(pairs.len())
                    .and_then(|extra| track_frames[track].checked_add(extra))
                    .ok_or("Auxiliary output render length overflow")?;
            }
        }
        let mut extra_frames = Vec::with_capacity(num_lanes);
        for (&track, chain) in targets.iter().zip(&source_chains) {
            let extra = u64::from(chain.latency_samples())
                .checked_add(
                    bounded_tail_samples(chain.tail_samples(), sample_rate)
                        .min(tail_end.saturating_sub(total_samples) as u64),
                )
                .ok_or("Source insert render length overflow")?;
            // Direct clips decode straight into the already charged track
            // buffer. They have no separate instrument or insert lane PCM.
            if included(track) && !matches!(scope, RenderScope::DirectClips(..)) {
                let frames = total_frames
                    .checked_add(extra)
                    .and_then(|frames| usize::try_from(frames).ok())
                    .ok_or("Source insert render length exceeds platform size")?;
                track_frames[track] = track_frames[track]
                    .checked_add(frames)
                    .ok_or("Source PCM render length overflow")?;
            }
            extra_frames.push(extra);
        }
        let mut source_memory = if self.eager_audition {
            self.mix_pcm_budget
        } else {
            PcmBudget::default()
        };
        let synth_assets = batch
            .and_then(|program| program.synth_assets)
            .unwrap_or(&inputs.synth_assets);
        synth_assets
            .admit(&mut source_memory)
            .map_err(ScopedRenderError::PcmBudget)?;
        if let Some(program) = batch {
            for (track, cost) in track_frames.iter_mut().enumerate() {
                *cost = program.retained_frames(track, total_samples, *cost);
            }
            source_memory
                .stereo(program.spool_frames, 1)
                .map_err(ScopedRenderError::PcmBudget)?;
        }
        if matches!(scope, RenderScope::DirectClips(..)) {
            direct_audio::admit_width_probes(
                &mut source_memory,
                worker_options.workers(),
                num_tracks,
            )
            .map_err(ScopedRenderError::PcmBudget)?;
        }
        if let Some(taps) = requested_taps {
            source_memory
                .stereo(taps.frames, 1)
                .map_err(ScopedRenderError::PcmBudget)?;
        }
        let reserved = source_memory;
        let admission = track_frames
            .iter()
            .try_for_each(|&frames| source_memory.stereo(frames, 1));
        // The same bounded block mixer serves sparse seeks and PCM spill.
        let window_capture = self.stem_window.is_some();
        let prove_dependencies = self.proving_dependencies();
        if admission.is_err() || self.audition_plan.is_some() || window_capture {
            let spillable_prefix = self.spill_retain_window.is_some()
                && scope
                    .tracks()
                    .is_none_or(|tracks| tracks.len() == num_tracks);
            if (scope.is_full() || spillable_prefix || requested_taps.is_some() || window_capture)
                && (self.stem_capture.is_none() || self.stem_block_sink.is_some() || window_capture)
                && self.can_spool_mix(project)
            {
                // A source spill discards the stems and individual tracks. Only
                // the final stereo mix can serve another full-mix request.
                // Revalidate media, rates and state above before reusing it.
                if scope.is_full() && self.master_only() {
                    return Ok(RenderedMaster::Reused);
                }
                let mut program = spill::Program::new(
                    lane_project,
                    targets,
                    spill::Inputs {
                        events: all_events,
                        performance,
                        chains: source_chains,
                    },
                    source_proof_plan,
                    num_tracks,
                )
                .with_synth_assets(&inputs.synth_assets)
                .with_sample_pool(Arc::clone(&inputs.sample_pool))
                .with_prefix_end(prefix_end.filter(|_| requested_taps.is_none()));
                program.export_end = usize::try_from(export_end).unwrap_or(usize::MAX);
                program.prove_dependencies = prove_dependencies;
                if self.eager_audition {
                    let limit = u64::from(sample_rate) * window::EAGER_HISTORY_SECONDS * 64;
                    program.eager_work_budget = Some(std::sync::Mutex::new(limit as f64));
                }
                let mut mix = None;
                let batches = if requested_taps.is_some() {
                    let mut batches = spill::batches::plan_with_budget(
                        lane_project,
                        targets,
                        &track_frames,
                        reserved,
                    )
                    .map_err(ScopedRenderError::PcmBudget)?;
                    for batch in &mut batches {
                        batch.retain(|&i| included(i));
                    }
                    batches.retain(|batch| !batch.is_empty());
                    batches
                } else {
                    // Account for repeated sources before batching. They read
                    // the owner's spool spans and hold no additional lane PCM.
                    let graph = match prefix_graph.take() {
                        Some(graph) => graph,
                        None => self.graph_for(project, sample_rate, None)?,
                    };
                    let stem_demand = self
                        .stem_window
                        .as_ref()
                        .map(|w| w.source_demand(total_frames));
                    let mut prepared = spill::PreparedMix::new(
                        &mut program,
                        project,
                        graph,
                        total_samples,
                        self.audition_plan
                            .as_ref()
                            .map(|p| p.tracks.as_slice())
                            .or(stem_demand.as_deref()),
                        cancel.as_ref(),
                    )?;
                    if let Some(window) = &self.stem_window {
                        prepared.restrict_copies(window);
                    }
                    if self.eager_audition
                        && !prepared.admits_eager_sources(
                            project,
                            &program,
                            sample_rate,
                            total_frames,
                            self.spill_retain_window
                                .as_ref()
                                .map_or(0, |w| w.len() as u64),
                        )
                    {
                        return Err(ScopedRenderError::UnprovenPrefix);
                    }
                    let costs: Vec<_> = track_frames
                        .iter()
                        .enumerate()
                        .map(|(track, &frames)| {
                            let def = &project.tracks[track];
                            if self
                                .stem_window
                                .as_ref()
                                .is_some_and(|w| !w.includes(track))
                                || prepared.borrows_pcm(track)
                                || spill::is_direct_audio_clip_track(def)
                                || (!prove_dependencies
                                    && spill::is_direct_drumkit_track(project, def))
                            {
                                0
                            } else {
                                program.retained_frames(track, total_samples, frames)
                            }
                        })
                        .collect();
                    mix = Some(prepared);
                    if let Some(seek) = &self.audition_plan {
                        // Keep at most one quarter of the offline PCM allowance
                        // for the shared sparse spool. Reserve the same space
                        // in the admission plan and every executing batch.
                        let mut budget = reserved;
                        let limit = crate::render_memory::MAX_OFFLINE_PCM_BYTES
                            / (4 * size_of::<[f32; 2]>());
                        let capacity = seek.tracks.iter().fold(0usize, |sum, r| {
                            sum.saturating_add(r.end.saturating_sub(r.start) as usize)
                                .min(limit)
                        });
                        if budget.stereo(capacity, 1).is_ok()
                            && let Ok(batches) = spill::batches::plan_with_budget(
                                lane_project,
                                targets,
                                &costs,
                                budget,
                            )
                        {
                            program.spool_frames = capacity;
                            batches
                        } else {
                            spill::batches::plan_with_budget(
                                lane_project,
                                targets,
                                &costs,
                                reserved,
                            )
                            .map_err(ScopedRenderError::PcmBudget)?
                        }
                    } else {
                        spill::batches::plan(lane_project, targets, &costs)
                            .map_err(ScopedRenderError::PcmBudget)?
                    }
                };
                let plan = spill::Plan {
                    program,
                    mix,
                    frames: total_frames,
                    batches,
                    plugins: plugin_instances,
                    workers: worker_options,
                };
                if let Some(taps) = requested_taps {
                    let sum = self.render_batched_taps(
                        requested_project,
                        project,
                        soundfont_path,
                        plan,
                        taps,
                        prefix_graph.as_mut().ok_or("Missing track tap graph")?,
                    )?;
                    return Ok(RenderedMaster::Owned(sum));
                }
                let master =
                    self.render_spilled_mix(requested_project, project, soundfont_path, plan)?;
                if self.audition_plan.is_some()
                    && self.track_source_latencies.iter().any(|&v| v != 0)
                {
                    return Err(ScopedRenderError::UnprovenPrefix);
                }
                if scope.is_full() {
                    return Ok(self.retain_spilled_master(master, target));
                }
                return Ok(RenderedMaster::Owned(master));
            }
            return Err(admission.err().map_or(
                ScopedRenderError::UnprovenPrefix,
                ScopedRenderError::PcmBudget,
            ));
        }
        if scope.is_full() && self.pattern_previews {
            let preview_start = std::time::Instant::now();
            self.render_patterns(
                project,
                soundfont_path,
                sample_rate,
                project.properties.tempo,
            )?;
            crate::stage_log::push("pattern previews", preview_start);
        }

        // Split events by source lane. Interpretation runs over the lane
        // project, so its track index is already a lane index.
        let mut events_by_track: Vec<Vec<&MidiEvent>> = vec![Vec::new(); num_lanes];
        let mut future = if prefix_end.is_some() {
            vec![Vec::new(); num_lanes]
        } else {
            Vec::new()
        };
        for event in &all_events {
            if event.track_index < num_lanes {
                if prefix_end.is_some_and(|end| event.time_samples >= end) {
                    future[event.track_index].push(event);
                } else {
                    events_by_track[event.track_index].push(event);
                }
            }
        }
        if let Some(tracks) = scope.tracks() {
            for (lane, events) in events_by_track.iter_mut().enumerate() {
                if !tracks.contains(&targets[lane]) {
                    events.clear();
                }
            }
        }

        // Tracks referencing the same external preset share one stateful plugin
        // instance. If any member changes, every output pair from that instance
        // must be regenerated from the same transport/state trajectory. A
        // pattern preset forms its own lane, so the verdict is taken on lanes
        // and folded back onto the hosting track.
        let mut lane_dirty: Vec<bool> = targets
            .iter()
            .map(|&track| self.track_dirty[track])
            .collect();
        propagate_shared_plugin_dirty(lane_project, &mut lane_dirty);
        for (lane, &track) in targets.iter().enumerate() {
            if lane_dirty[lane] {
                self.track_dirty[track] = true;
            }
        }
        if let Some(tracks) = scope.tracks() {
            for index in 0..num_tracks {
                if tracks.contains(&index) {
                    self.track_dirty[index] = true;
                } else {
                    self.track_buffers[index] = if retain_selection {
                        None
                    } else if sparse_subset {
                        Some(Vec::new())
                    } else {
                        Some(vec![0.0; total_samples * 2])
                    };
                    self.track_source_latencies[index] = 0;
                    self.track_dirty[index] = false;
                }
            }
        }
        // The final decision lives on the target track after propagation
        // and subset selection. Read it while classifying the lanes.
        let dirty_count = self.track_dirty.iter().filter(|&&d| d).count();
        #[cfg(any(test, feature = "test-support", feature = "perf-log"))]
        let mut dirty_sources = 0usize;
        if dirty_count > 0 {
            log::info!(
                "Incremental render: {}/{} tracks dirty, duration={:.1}s, total_samples={}",
                dirty_count,
                num_tracks,
                self.duration_seconds,
                total_samples,
            );
        }
        let render_start = std::time::Instant::now();

        // Dirty tracks render into a fresh buffer; a clip-only or emptied track
        // must not accumulate on top of its previous render.
        for (index, dirty) in self.track_dirty.iter().enumerate() {
            if *dirty {
                self.track_buffers[index] = None;
                self.track_source_latencies[index] = 0;
            }
        }

        // Sources render per lane; a track's lanes are summed into its cached
        // buffer once every lane has rendered.
        let mut lane_buffers: Vec<Option<Vec<f32>>> = vec![None; num_lanes];
        let mut lane_symmetry = vec![oc_audio::ChannelSymmetry::Unknown; num_lanes];
        let mut lane_latencies: Vec<u32> = vec![0; num_lanes];
        let mut lane_aux: AuxOutputBuffers = HashMap::new();

        let audio = clips_by_track(project);
        // Collect which tracks need a SoundFont renderer vs CLAP vs builtin
        let mut soundfont_tracks: Vec<usize> = Vec::new();
        let mut clap_tracks: Vec<usize> = Vec::new();
        let mut vst3_tracks: Vec<usize> = Vec::new();
        let mut vst2_tracks: Vec<usize> = Vec::new();
        let mut au_tracks: Vec<usize> = Vec::new();
        let mut lv2_tracks: Vec<usize> = Vec::new();
        let mut builtin_tracks: Vec<usize> = Vec::new();

        let mut dependencies = self
            .range_clock
            .as_mut()
            .and_then(|clock| clock.dependencies.as_mut());
        if let Some(dependencies) = dependencies.as_deref_mut() {
            if batch.is_none() {
                dependencies.prepare_tracks(&self.track_dirty);
            }
            for (i, track) in lane_project.tracks.iter().enumerate() {
                if !source_chains[i].effects.is_empty()
                    && (batch.is_none() || self.track_dirty[targets[i]])
                {
                    dependencies
                        .source_inserts(targets[i], &crate::source_lanes::effects(project, track));
                }
            }
        }
        for (i, track) in lane_project.tracks.iter().enumerate() {
            if !self.track_dirty[targets[i]] {
                continue;
            }
            #[cfg(any(test, feature = "test-support", feature = "perf-log"))]
            {
                dirty_sources += 1;
            }

            let preset_name = track.preset.as_deref();
            let preset =
                preset_name.and_then(|n| lane_project.presets.iter().find(|p| p.name == n));
            let source = preset.and_then(|p| p.source.as_deref());
            let plugin_id = preset.and_then(|p| p.plugin.as_deref());

            let is_clap = source == Some("clap")
                && plugin_id
                    .map(|id| !id.starts_with("builtin."))
                    .unwrap_or(false);
            let is_vst3 = source == Some("vst3") || preset.is_some_and(is_sfizz_sample_preset);
            let is_vst2 = source == Some("vst2");
            let is_au = source == Some("au");
            let is_lv2 = source == Some("lv2")
                && plugin_id
                    .map(|id| !id.starts_with("builtin."))
                    .unwrap_or(false);
            let is_builtin = source == Some("builtin")
                || plugin_id
                    .map(|id| id.starts_with("builtin."))
                    .unwrap_or(false);
            let has_clap_instance = preset_name
                .map(|n| plugin_instances.contains_key(n))
                .unwrap_or(false);

            // A shared multi-output track may intentionally contain no MIDI:
            // it still captures a pair driven by another track in its group.
            if track.instrument.is_midi_only() {
                continue;
            }
            let has_audio_clips = audio
                .get(track.name.as_str())
                .is_some_and(|clips| clips.iter().any(|clip| !clip.muted));
            let has_musical_events = events_by_track[i]
                .iter()
                .any(|event| instrument_event(event));
            if !(has_musical_events
                || performance[i].is_some()
                || has_audio_clips
                || is_clap
                || is_vst3
                || is_vst2
                || is_au
                || is_lv2
                || plugin_id == Some(oc_synth::audio_region::PLUGIN_ID))
            {
                continue;
            }
            // Clip-only tracks need no instrument; the zero buffer is filled below.
            if !has_musical_events
                && performance[i].is_none()
                && has_audio_clips
                && !(is_clap
                    || is_vst3
                    || is_vst2
                    || is_au
                    || is_lv2
                    || plugin_id == Some(oc_synth::audio_region::PLUGIN_ID))
            {
                continue;
            }

            if let Some(dependencies) = dependencies.as_deref_mut() {
                dependencies.instrument(
                    targets[i],
                    is_clap || is_vst3 || is_vst2 || is_au || is_lv2,
                    is_builtin,
                    preset,
                    track,
                );
            }
            if is_clap && has_clap_instance {
                clap_tracks.push(i);
            } else if is_clap {
                return Err(format!(
                    "CLAP preset '{}' has no loaded instance; refusing SoundFont fallback",
                    preset_name.unwrap_or("")
                )
                .into());
            } else if is_vst3 {
                vst3_tracks.push(i);
            } else if is_vst2 {
                vst2_tracks.push(i);
            } else if is_au {
                au_tracks.push(i);
            } else if is_lv2 {
                lv2_tracks.push(i);
            } else if is_builtin {
                builtin_tracks.push(i);
            } else {
                soundfont_tracks.push(i);
            }
        }

        // Report the delta, never the lifetime total. A scratch pass
        // can contribute to a parent cache later.
        #[cfg(any(test, feature = "test-support"))]
        {
            if scope.is_full() {
                self.counters.full_render_calls += 1;
            }
            self.counters.source_renders += dirty_sources;
        }
        #[cfg(feature = "perf-log")]
        if oc_diag::perf_enabled() {
            let scheduled = soundfont_tracks.len()
                + clap_tracks.len()
                + vst3_tracks.len()
                + vst2_tracks.len()
                + au_tracks.len()
                + lv2_tracks.len()
                + builtin_tracks.len();
            oc_diag::counter_in("render.cache.source_renders", "sources").add(dirty_sources as u64);
            oc_diag::counter_in("render.cache.instrument_lanes", "lanes").add(scheduled as u64);
        }

        // Width witnesses never mix a master. Preserve the reference timeline
        // even when source symmetry proves the width before mixing.
        let prove_mono = if scope.widths_only() {
            let reference = self
                .width_reference
                .as_ref()
                .ok_or("missing width timeline reference")?;
            let selected = selected.unwrap_or_default();
            for index in 0..num_tracks {
                if !selected.contains(&index) {
                    self.track_source_latencies[index] =
                        reference.source_latencies.get(index).copied().unwrap_or(0);
                    self.track_source_tails[index] =
                        reference.source_tails.get(index).copied().unwrap_or(0);
                }
            }
            reference.preserves_mono
                && selected.iter().all(|&index| {
                    !audio.contains_key(project.tracks[index].name.as_str())
                        && self.aux_pairs[index].is_empty()
                })
        } else {
            false
        };

        // Build parallel render jobs for SoundFont tracks
        let mut font_groups = std::collections::BTreeMap::<PathBuf, Vec<usize>>::new();
        for i in soundfont_tracks {
            let preset = lane_project.tracks[i]
                .preset
                .as_ref()
                .and_then(|name| lane_project.presets.iter().find(|p| &p.name == name));
            let declared = preset.and_then(|p| p.file.as_deref());
            if self.eager_audition && declared.is_some() {
                return Err(ScopedRenderError::UnprovenPrefix);
            }
            let path = if let Some(file) = declared {
                let path = Path::new(file);
                if path.is_absolute() {
                    path.to_path_buf()
                } else {
                    self.resource_root
                        .as_deref()
                        .ok_or("Relative SoundFont requires project resource root")?
                        .join(path)
                }
            } else {
                soundfont_path.to_path_buf()
            };
            let track = &lane_project.tracks[i];
            if path.as_os_str().is_empty() {
                return Err(format!(
                    "Track '{}' needs a SoundFont: declare preset.file in the project or supply a legacy --soundfont fallback",
                    track.name
                ).into());
            }
            // A declared file that is not there is a project defect, not an I/O
            // accident: name the track, the preset and the path it wanted.
            if !self.eager_audition && !path.is_file() {
                return Err(match declared {
                    Some(file) => {
                        // A relative declaration only tells the reader where to
                        // look once it is resolved against the project root.
                        let looked_for = if path == Path::new(file) {
                            String::new()
                        } else {
                            format!(" (looked for '{}')", path.display())
                        };
                        format!(
                            "Track '{}' needs a SoundFont: preset '{}' names file '{}', which is not a readable file{looked_for}. Add that file, or use a built-in synth preset (source: builtin, plugin: \"builtin.open_synth\").",
                            track.name,
                            track.preset.as_deref().unwrap_or(""),
                            file,
                        )
                    }
                    None => format!(
                        "Track '{}' needs a SoundFont: the --soundfont fallback '{}' is not a readable file. Add that file, or use a built-in synth preset (source: builtin, plugin: \"builtin.open_synth\").",
                        track.name,
                        path.display()
                    ),
                }.into());
            }
            font_groups.entry(path).or_default().push(i);
        }
        for (font_path, soundfont_tracks) in font_groups {
            if crate::render_cancel::stopped(cancel.as_ref()) {
                return Err(ScopedRenderError::Cancelled);
            }
            let pool = if self.eager_audition {
                let font = self
                    .eager_media
                    .as_ref()
                    .and_then(|media| media.soundfont(&font_path))
                    .ok_or(ScopedRenderError::UnprovenPrefix)?;
                RenderPool::with_ready_font(font, sample_rate, worker_options)
            } else {
                RenderPool::with_options(font_path, sample_rate, worker_options)
            };
            let mut complete = Vec::with_capacity(soundfont_tracks.len());
            let jobs: Vec<_> = soundfont_tracks
                .iter()
                .map(|&i| {
                    let track = &lane_project.tracks[i];
                    let preset = track.preset.as_deref().and_then(|name| {
                        lane_project
                            .presets
                            .iter()
                            .find(|preset| preset.name == name)
                    });
                    let dynamic_layers = crate::preset::dynamic_layers_enabled(preset, track);
                    // A hairpin's layer crossfade reads the same timeline the
                    // gain clip does, shifted with a window's events.
                    let dynamic_ramps = if dynamic_layers {
                        crate::soundfont::dynamic_layer_ramps(
                            lane_project,
                            track,
                            &lane_project.properties,
                            sample_rate,
                            timeline_start,
                        )?
                    } else {
                        Vec::new()
                    };
                    let is_drum = oc_dsl::instruments::is_drum_instrument(&track.instrument);
                    let (output_gain_db, output_pan) = crate::soundfont::preset_output(preset);
                    // Scheduled command order also breaks equal-sample MIDI ties.
                    let mut events: Vec<_> = match &performance[i] {
                        Some(commands) => commands
                            .iter()
                            .map(|command| MidiEvent {
                                time_samples: command.sample,
                                track_index: i,
                                event: command.midi_message(),
                            })
                            .collect(),
                        None => events_by_track[i]
                            .iter()
                            .map(|event| (*event).clone())
                            .collect(),
                    };
                    let suffix = prefix_end
                        .filter(|_| performance[i].is_none())
                        .map(|_| future[i].as_slice());
                    let (track_duration, proof) = super::window::mono_proof::soundfont_span(
                        &mut events,
                        suffix,
                        total_samples,
                        sample_rate,
                        if self.eager_audition
                            && batch.and_then(|program| program.window(i)).is_some()
                        {
                            window::eager_soundfont_suffix_frames(sample_rate) as usize
                        } else {
                            total_samples
                        },
                    );
                    complete.push(proof.is_some());
                    let window = batch
                        .and_then(|program| program.window(i))
                        .map(|window| window.range.clone())
                        .or(proof);
                    let job = crate::render_parallel::TrackRenderJob {
                        track_index: i,
                        events,
                        total_duration_seconds: track_duration,
                        is_drum_track: is_drum,
                        dynamic_ramps,
                        dynamic_layers,
                        output_gain_db,
                        output_pan,
                    };
                    Ok((job, window))
                })
                .collect::<Result<Vec<_>, String>>()?;

            let source_start = std::time::Instant::now();
            let rendered = pool.render_track_windows_with_cancel(jobs, cancel.as_ref())?;
            crate::stage_log::push("soundfont tracks", source_start);
            log::info!(
                "Parallel render of {} SoundFont tracks took {:.2}s",
                soundfont_tracks.len(),
                render_start.elapsed().as_secs_f64()
            );

            for ((&lane, pcm), complete) in soundfont_tracks.iter().zip(rendered).zip(complete) {
                let mut buf = pcm.samples;
                if let Some(window) = batch.and_then(|program| program.window(lane)) {
                    let spill::DryHistory::SoundFont(witness) = &window.history else {
                        return Err("Unexpected SoundFont source window".into());
                    };
                    let width = if pcm.first_stereo.is_some_and(|first| first < total_samples) {
                        SourceWidth::Stereo
                    } else {
                        SourceWidth::Mono
                    };
                    witness
                        .set(width)
                        .map_err(|_| "Duplicate SoundFont width evidence")?;
                }
                // The worker inspects both channels beyond a retained prefix.
                // A stereo event there rules out a whole-lane mono proof.
                let mono = if complete {
                    pcm.first_stereo.is_none()
                } else {
                    prove_mono && SourceWidth::of_buffer(&buf) == SourceWidth::Mono
                };
                if mono {
                    lane_symmetry[lane] = oc_audio::ChannelSymmetry::DualMono;
                }
                buf.truncate(total_samples * 2);
                lane_buffers[lane] = Some(buf);
                lane_latencies[lane] = 0;
            }
            progress_done += soundfont_tracks.len();
            self.report_progress(
                crate::render_cancel::RenderStage::Rendering,
                progress_done,
                progress_total,
            );
        }
        // A zero-padded sum of complete dual-mono players remains dual
        // mono through inserts that certify equality. A stereo player can
        // become mono later, so it still takes the full post-insert path.
        // Other source types have no certificate at this point.
        if prove_mono {
            let proof = super::window::mono_proof::fold_sources(
                project,
                targets,
                &lane_symmetry,
                &source_chains,
            );
            if selected.is_some_and(|tracks| {
                tracks
                    .iter()
                    .all(|&track| proof[track] == oc_audio::ChannelSymmetry::DualMono)
            }) {
                if crate::render_cancel::stopped(cancel.as_ref()) {
                    return Err(ScopedRenderError::Cancelled);
                }
                for (lane, chain) in source_chains.iter().enumerate() {
                    let track = targets[lane];
                    if self.track_dirty[track] {
                        self.track_source_latencies[track] =
                            self.track_source_latencies[track].max(chain.latency_samples());
                    }
                }
                self.full_mix_widths = vec![SourceWidth::Mono; num_tracks];
                return Ok(RenderedMaster::Owned(Vec::new()));
            }
        }
        // Only SoundFont jobs have completed. Delay their padding until a
        // width pass has had the opportunity to finish on the short buffers.
        for (lane, buffer) in lane_buffers.iter_mut().enumerate() {
            let Some(buf) = buffer else { continue };
            let track = targets[lane];
            if let RenderScope::SourceBatch { program, graph, .. } = &scope
                && (program.window(lane).is_some()
                    || (program.single_lane(track) == Some(lane)
                        && source_chains[lane].effects.is_empty()
                        && graph.track_chains[track].effects.is_empty()
                        && !audio.contains_key(project.tracks[track].name.as_str())))
            {
                // A sparse consumer already supplies zero beyond a dry lane.
                // Inserts, other lanes and clips still need their padded input.
                continue;
            }
            buf.try_reserve_exact(total_samples * 2 - buf.len())
                .map_err(|_| "Cannot allocate SoundFont lane padding")?;
            buf.resize(total_samples * 2, 0.0);
        }

        // Render each shared CLAP instrument once and fan its requested output
        // pairs into the independently routable track buffers.
        for index in 0..num_tracks {
            if self.track_dirty[index] {
                self.aux_buffers.retain(|(track, _), _| *track != index);
            }
        }
        for group in group_tracks_by_preset(lane_project, &clap_tracks) {
            if crate::render_cancel::stopped(cancel.as_ref()) {
                return Err(ScopedRenderError::Cancelled);
            }
            progress_done = (progress_done + group.len()).min(progress_total);
            self.report_progress(
                crate::render_cancel::RenderStage::Rendering,
                progress_done,
                progress_total,
            );
            let first = group[0];
            let preset_name = lane_project.tracks[first].preset.as_deref().unwrap();
            let instance = plugin_instances.get_mut(preset_name).unwrap();
            // Keep authored GUI state separate from performance-induced state.
            // reset() alone does not reliably reset MIDI controller history.
            let mut offline = if performance[first].is_some() {
                Some(instance.fork_for_offline_render()?)
            } else {
                None
            };
            let instance = offline.as_mut().unwrap_or(instance);
            let ports = instance.output_ports();
            let pairs = resolve_group_pairs(
                lane_project,
                &group,
                "CLAP",
                preset_name,
                sample_rate,
                &ports,
                self.resource_root.as_deref(),
            )?;
            let event_groups: Vec<_> = group
                .iter()
                .map(|&i| events_by_track[i].as_slice())
                .collect();
            let aux_pairs: Vec<&[usize]> = group
                .iter()
                .map(|&i| self.aux_pairs[targets[i]].as_slice())
                .collect();
            let (buffers, aux_buffers) = render_tracks_via_clap(
                instance,
                &group,
                &event_groups,
                total_samples,
                sample_rate,
                project_transport(project, timeline_start, sample_rate),
                &pairs,
                &aux_pairs,
                performance[first].as_deref(),
                super::offline_warmup::WarmupOptions {
                    seconds: self.pre_roll_seconds,
                    cancel: cancel.as_ref(),
                },
            )?;
            let latency = instance.latency_samples();
            for (&lane, buffer) in group.iter().zip(buffers) {
                lane_latencies[lane] = latency;
                lane_buffers[lane] = Some(buffer);
            }
            for (key, buffer) in aux_buffers {
                lane_aux.insert(key, buffer);
            }
        }

        // Render each shared VST3 instrument once from its explicitly selected
        // bundle, then fan its real output pairs into track buffers.
        for group in group_tracks_by_preset(lane_project, &vst3_tracks) {
            if crate::render_cancel::stopped(cancel.as_ref()) {
                return Err(ScopedRenderError::Cancelled);
            }
            progress_done = (progress_done + group.len()).min(progress_total);
            self.report_progress(
                crate::render_cancel::RenderStage::Rendering,
                progress_done,
                progress_total,
            );
            let first = group[0];
            let preset_name = lane_project.tracks[first].preset.as_deref().unwrap();
            let preset = lane_project
                .presets
                .iter()
                .find(|p| p.name == preset_name)
                .ok_or_else(|| format!("Preset '{}' not found", preset_name))?;
            let mut request = super::vst3_tail::instrument_request(
                state_files,
                authored_presets,
                preset,
                &lane_project.tracks[first],
                sample_rate,
                self.resource_root.as_deref(),
            )?;
            for &index in group.iter().skip(1) {
                let other = super::vst3_tail::instrument_request(
                    state_files,
                    authored_presets,
                    preset,
                    &lane_project.tracks[index],
                    sample_rate,
                    self.resource_root.as_deref(),
                )?;
                request.merge_shared(other).map_err(|error|format!(
                    "VST3 shared preset '{}' has incompatible initialization on tracks '{}' and '{}': {error}",
                    preset_name,lane_project.tracks[first].name,lane_project.tracks[index].name))?;
            }
            let mut instance = request
                .execute()
                .map_err(|error| format!("VST3 instrument preset '{preset_name}': {error}"))?;
            let ports = instance.output_ports();
            let pairs = resolve_group_pairs(
                lane_project,
                &group,
                "VST3",
                preset_name,
                sample_rate,
                &ports,
                self.resource_root.as_deref(),
            )?;
            let profiles: Vec<_> = group
                .iter()
                .map(|&i| {
                    instrument_profile_for_track_at(
                        lane_project,
                        i,
                        sample_rate,
                        self.resource_root.as_deref(),
                    )
                })
                .collect();
            let event_groups: Vec<_> = group
                .iter()
                .map(|&i| events_by_track[i].as_slice())
                .collect();
            let aux_pairs: Vec<&[usize]> = group
                .iter()
                .map(|&i| self.aux_pairs[targets[i]].as_slice())
                .collect();
            let (buffers, aux_buffers) = render_tracks_via_vst3(
                &mut instance,
                &Vst3RenderGroup {
                    track_indices: &group,
                    event_groups: &event_groups,
                    profiles: &profiles,
                    pairs: &pairs,
                    aux_pairs: &aux_pairs,
                },
                Vst3GroupRenderOptions {
                    total_samples,
                    transport: project_transport(project, timeline_start, sample_rate),
                    performance: performance[first].as_deref(),
                    pre_roll_seconds: self.pre_roll_seconds,
                    cancel: cancel.as_ref(),
                },
            )?;
            let latency = instance.latency_samples();
            for (&lane, buffer) in group.iter().zip(buffers) {
                lane_latencies[lane] = latency;
                lane_buffers[lane] = Some(buffer);
            }
            for (key, buffer) in aux_buffers {
                lane_aux.insert(key, buffer);
            }
        }

        // Each bounded cohort finishes state preparation before any member
        // waits or renders, so asynchronous library loading overlaps safely.
        let vst2_groups = group_tracks_by_preset(lane_project, &vst2_tracks);
        for cohort in vst2_groups.chunks(super::vst2_batch::capacity(worker_options.workers())) {
            let mut prepared = Vec::with_capacity(cohort.len());
            for group in cohort {
                let result = (|| {
                    if crate::render_cancel::stopped(cancel.as_ref()) {
                        return Err(crate::render_cancel::cancelled());
                    }
                    progress_done = (progress_done + group.len()).min(progress_total);
                    self.report_progress(
                        crate::render_cancel::RenderStage::Rendering,
                        progress_done,
                        progress_total,
                    );
                    let first = group[0];
                    let preset_name = lane_project.tracks[first].preset.as_deref().unwrap();
                    let preset = lane_project
                        .presets
                        .iter()
                        .find(|p| p.name == preset_name)
                        .ok_or_else(|| format!("Preset '{}' not found", preset_name))?;
                    let plugin = super::vst2_group::prepare_plugin(
                        state_files,
                        authored_presets,
                        lane_project,
                        preset,
                        group,
                        sample_rate,
                        self.resource_root.as_deref(),
                    )?;
                    let aux_pairs: Vec<_> = group
                        .iter()
                        .map(|&index| self.aux_pairs[targets[index]].as_slice())
                        .collect();
                    let event_groups: Vec<_> = group
                        .iter()
                        .map(|&index| events_by_track[index].as_slice())
                        .collect();
                    let request = super::vst2_group::Vst2GroupRequest {
                        plugin,
                        preset,
                        project: lane_project,
                        tracks: group,
                        aux_pairs: &aux_pairs,
                        events: &event_groups,
                        performance: performance[first].as_deref(),
                        total_frames: total_samples,
                        transport: project_transport(project, timeline_start, sample_rate),
                        pre_roll_seconds: self.pre_roll_seconds,
                        cancel: cancel.as_ref(),
                    };
                    if let Some(prepare) = self.vst2_group_preparer {
                        prepare(request)
                    } else {
                        super::vst2_batch::PreparedGroup::completed((self.vst2_group_renderer)(
                            request,
                        )?)
                    }
                })();
                match result {
                    Ok(group) => prepared.push(group),
                    Err(error) => {
                        super::vst2_batch::discard(prepared)?;
                        return Err(error.into());
                    }
                }
            }
            let outputs = super::vst2_batch::render(prepared, cancel.as_ref())?;
            for (group, rendered) in cohort.iter().zip(outputs) {
                let latency = rendered.latency;
                for (&lane, buffer) in group.iter().zip(rendered.buffers) {
                    lane_latencies[lane] = latency;
                    lane_buffers[lane] = Some(buffer);
                }
                lane_aux.extend(rendered.aux);
            }
        }

        // AudioUnit instruments render in process on macOS. A unit that cannot
        // initialize keeps the scan-only path: its tracks stay silent and the
        // reason is reported instead of aborting the whole export.
        #[cfg(target_os = "macos")]
        for group in group_tracks_by_preset(lane_project, &au_tracks) {
            if crate::render_cancel::stopped(cancel.as_ref()) {
                return Err(ScopedRenderError::Cancelled);
            }
            progress_done = (progress_done + group.len()).min(progress_total);
            self.report_progress(
                crate::render_cancel::RenderStage::Rendering,
                progress_done,
                progress_total,
            );
            let first = group[0];
            let preset_name = lane_project.tracks[first].preset.as_deref().unwrap();
            let preset = lane_project
                .presets
                .iter()
                .find(|p| p.name == preset_name)
                .ok_or_else(|| format!("Preset '{}' not found", preset_name))?;
            let plugin_id = preset
                .plugin
                .as_deref()
                .ok_or_else(|| format!("AU preset '{}' has no plugin id", preset.name))?;
            require_main_pair_only(
                lane_project,
                &group,
                "AudioUnit",
                &preset.name,
                sample_rate,
                self.resource_root.as_deref(),
            )?;
            if let Some(pair) = group
                .iter()
                .flat_map(|&index| self.aux_pairs[targets[index]].iter())
                .find(|pair| **pair > 0)
            {
                return Err(format!(
                    "AudioUnit preset '{}' exposes only the main stereo pair; output pair {} was requested",
                    preset.name,
                    pair + 1
                ).into());
            }
            let mut instance = match AuInstance::load(plugin_id, sample_rate, 512) {
                Ok(instance) => instance,
                Err(error) if performance[first].is_some() => {
                    return Err(
                        format!("AudioUnit performance preset '{preset_name}': {error}").into(),
                    );
                }
                Err(error) => {
                    crate::render_warnings::push(format!(
                        "AU preset '{}' used by track '{}' cannot render in process: {error}. Its tracks render silence",
                        preset.name, lane_project.tracks[first].name
                    ));
                    continue;
                }
            };
            let context = PluginStateContext::new(PluginFormat::Au, Some(plugin_id), &preset.name);
            if let Err(error) = apply_au_preset_state_at(
                &mut instance,
                &preset.params,
                &context,
                self.resource_root.as_deref(),
            ) {
                if performance[first].is_some() {
                    return Err(
                        format!("AudioUnit performance preset '{preset_name}': {error}").into(),
                    );
                }
                crate::render_warnings::push(format!(
                    "AU preset '{}' keeps the unit's default state: {error}",
                    preset.name
                ));
            }
            apply_au_preset_params(&mut instance, &preset.params)?;
            if (!lane_project.properties.tempo_map.is_empty()
                || !lane_project.properties.time_sig_map.is_empty())
                && !instance.host_callbacks_installed()
            {
                crate::render_warnings::push(format!(
                    "AU component '{}' does not accept host tempo callbacks; its tempo-synced internals keep a constant context",
                    instance.component_name()
                ));
            }
            let event_groups: Vec<_> = group
                .iter()
                .map(|&index| events_by_track[index].as_slice())
                .collect();
            let buffers = render_tracks_via_au(
                &mut instance,
                &group,
                &event_groups,
                total_samples,
                project_transport(project, timeline_start, sample_rate),
                super::offline_warmup::WarmupOptions {
                    seconds: self.pre_roll_seconds,
                    cancel: cancel.as_ref(),
                },
                performance[first].as_deref(),
            )?;
            let latency = instance.latency_samples();
            for (&lane, buffer) in group.iter().zip(buffers) {
                lane_latencies[lane] = latency;
                lane_buffers[lane] = Some(buffer);
            }
        }

        // LV2 instruments are instantiated per track and are stereo only.
        for &lane in &lv2_tracks {
            if crate::render_cancel::stopped(cancel.as_ref()) {
                return Err(ScopedRenderError::Cancelled);
            }
            progress_done = (progress_done + 1).min(progress_total);
            self.report_progress(
                crate::render_cancel::RenderStage::Rendering,
                progress_done,
                progress_total,
            );
            let group = [lane];
            let preset_name = lane_project.tracks[lane].preset.as_deref().unwrap();
            let preset = lane_project
                .presets
                .iter()
                .find(|p| p.name == preset_name)
                .ok_or_else(|| format!("Preset '{}' not found", preset_name))?;
            let plugin_id = preset
                .plugin
                .as_deref()
                .ok_or_else(|| format!("LV2 preset '{}' has no plugin id", preset.name))?;
            require_main_pair_only(
                lane_project,
                &group,
                "LV2",
                &preset.name,
                sample_rate,
                self.resource_root.as_deref(),
            )?;
            if let Some(pair) = group
                .iter()
                .flat_map(|&index| self.aux_pairs[index].iter())
                .find(|pair| **pair > 0)
            {
                return Err(format!(
                    "LV2 preset '{}' exposes only the main stereo pair; output pair {} was requested",
                    preset.name,
                    pair + 1
                ).into());
            }
            let info = find_plugin_info(plugin_id, PluginFormat::Lv2).ok_or_else(|| {
                format!(
                    "LV2 plugin '{}' for preset '{}' was not found",
                    plugin_id, preset.name
                )
            })?;
            let mut instance = oc_host::lv2::Lv2Instance::load(
                std::path::Path::new(&info.path),
                &info.id,
                sample_rate,
                512,
            )
            .map_err(|error| format!("LV2 preset '{}': {error}", preset.name))?;
            let context =
                PluginStateContext::new(PluginFormat::Lv2, Some(info.id.as_str()), &preset.name);
            apply_lv2_preset_state_at(
                &mut instance,
                &preset.params,
                &context,
                self.resource_root.as_deref(),
            )?;
            apply_lv2_preset_params(&mut instance, &preset.params)?;
            let event_groups: Vec<_> = group
                .iter()
                .map(|&index| events_by_track[index].as_slice())
                .collect();
            let buffers = render_tracks_via_lv2(
                &mut instance,
                &group,
                &event_groups,
                total_samples,
                project_transport(project, timeline_start, sample_rate),
                super::offline_warmup::WarmupOptions {
                    seconds: self.pre_roll_seconds,
                    cancel: cancel.as_ref(),
                },
            )?;
            let latency = instance.latency_samples();
            for (&lane, buffer) in group.iter().zip(buffers) {
                lane_latencies[lane] = latency;
                lane_buffers[lane] = Some(buffer);
            }
        }

        #[cfg(not(target_os = "macos"))]
        {
            if !au_tracks.is_empty() {
                crate::render_warnings::push(
                    "AudioUnit hosting requires macOS; tracks that use an AU preset render silence",
                );
            }
        }

        // Built-in synth tracks are independent; render them on all cores.
        let clock = oc_dsl::timing::ProjectClock::new(&project.properties)?;
        if !builtin_tracks.is_empty() {
            if crate::render_cancel::stopped(cancel.as_ref()) {
                return Err(ScopedRenderError::Cancelled);
            }
            let mut dependencies = self
                .range_clock
                .as_mut()
                .and_then(|clock| clock.dependencies.as_mut());
            let jobs: Vec<BuiltinTrackJob> = builtin_tracks
                .iter()
                .map(|&i| {
                    let track = &lane_project.tracks[i];
                    let preset = track
                        .preset
                        .as_deref()
                        .and_then(|n| lane_project.presets.iter().find(|p| p.name == n));
                    let mut params =
                        source_proof_plan.parameters(i).cloned().unwrap_or_else(|| {
                            crate::preset::builtin_track_params_untrimmed(
                                lane_project,
                                preset,
                                track,
                            )
                        });
                    let synth_base = synth_assets.cached(&params);
                    if let Some(dependencies) = dependencies.as_deref_mut()
                        && preset.and_then(|preset| preset.plugin.as_deref())
                            == Some(oc_synth::synth::PLUGIN_ID)
                    {
                        dependencies.observe_synth_state(
                            targets[i],
                            &params,
                            params
                                .iter()
                                .any(|(name, _)| name == crate::loudness::TRIM_PARAM),
                            synth_base.and_then(|base| base.state.as_ref()),
                        );
                    }
                    // Only the normalization owner can authorize independent
                    // preparation. Asset-backed and hosted probes stay serial.
                    let trim_preset = if self.eager_audition {
                        if let Some(preset) = preset
                            && preset.plugin.as_deref() == Some(oc_synth::synth::PLUGIN_ID)
                            && !params
                                .iter()
                                .any(|(name, _)| name == crate::loudness::TRIM_PARAM)
                        {
                            let trim = self
                                .eager_trims
                                .as_ref()
                                .and_then(|trims| trims.get(preset))
                                .or_else(|| crate::loudness::ready_native_trim(preset))
                                .ok_or(ScopedRenderError::UnprovenPrefix)?;
                            if trim != 0.0 {
                                params.push((
                                    crate::loudness::TRIM_PARAM.into(),
                                    ParamValue::Number(trim),
                                ));
                            }
                        }
                        None
                    } else {
                        let parallel = preset
                            .filter(|preset| crate::loudness::can_prepare_in_parallel(preset))
                            .cloned();
                        if parallel.is_none()
                            && let Some(preset) = preset
                        {
                            crate::loudness::append_trim(
                                &mut params,
                                preset,
                                self.resource_root.as_deref(),
                            );
                        }
                        parallel
                    };
                    Ok(BuiltinTrackJob {
                        synth_base: synth_base.map(|base| base.patch.clone()),
                        full_program: source_proof_plan.program(i),
                        index: i,
                        preset_name: preset.map_or("", |p| p.name.as_str()).to_owned(),
                        plugin_id: preset
                            .and_then(|p| p.plugin.as_deref())
                            .unwrap_or("builtin.test_tone")
                            .to_string(),
                        params,
                        trim_preset,
                        events: events_by_track[i].iter().map(|e| (*e).clone()).collect(),
                        performance: performance[i].clone(),
                    })
                })
                .collect::<Result<_, ScopedRenderError>>()?;
            let source_start = std::time::Instant::now();
            let rendered = render_builtin_tracks_parallel(
                jobs,
                BuiltinRenderContext {
                    source_windows: batch.and_then(|program| program.source_windows.as_deref()),
                    sample_pool: batch.map(|program| program.pool.as_ref()).or_else(|| {
                        (self.capture_foreground_media.is_some() || self.eager_audition)
                            .then_some(inputs.sample_pool.as_ref())
                    }),
                    total_samples,
                    start_sample: scope.window().map_or(0, |scope| scope.start_sample),
                    sample_rate,
                    tempo: lane_project.properties.tempo,
                    resource_root: self.resource_root.as_deref(),
                    clock: &clock,
                    cancel: cancel.as_ref(),
                    worker_options,
                    eager_work_budget: batch.and_then(|program| program.eager_work_budget.as_ref()),
                    prove_samples: self
                        .range_clock
                        .as_ref()
                        .is_some_and(|clock| clock.dependencies.is_some()),
                },
            )?;
            crate::stage_log::push("builtin synth tracks", source_start);
            let proofs: Vec<_> = rendered
                .iter()
                .map(|result| (result.index, result.symmetry))
                .collect();
            source_proof_plan.propagate(&proofs, &mut lane_symmetry);
            for result in rendered {
                if let Some(dependencies) = self
                    .range_clock
                    .as_mut()
                    .and_then(|clock| clock.dependencies.as_mut())
                    && let Some(evidence) = result.sample_evidence
                {
                    dependencies.observe_instrument_samples(targets[result.index], evidence);
                }
                lane_buffers[result.index] = Some(result.audio);
                lane_latencies[result.index] = result.latency;
                lane_symmetry[result.index] = result.symmetry;
            }
            progress_done = (progress_done + builtin_tracks.len()).min(progress_total);
            self.report_progress(
                crate::render_cancel::RenderStage::Rendering,
                progress_done,
                progress_total,
            );
        }

        self.track_channel_symmetry = super::window::mono_proof::fold_sources(
            project,
            targets,
            &lane_symmetry,
            &source_chains,
        );

        // Source inserts precede the hosting mixer chain. Include their
        // latency in the lane's identity before aligning independent sources.
        let instrument_latencies = lane_latencies.clone();
        let source_insert_stage = crate::stage_log::stage("source insert chains");
        let source_transport = project_transport(project, timeline_start, sample_rate);
        crate::source_lanes::process_source_inserts(
            crate::source_lanes::SourceInsertLanes {
                chains: &mut source_chains,
                buffers: &mut lane_buffers,
                latencies: &mut lane_latencies,
                extra_frames: &extra_frames,
            },
            crate::source_lanes::SourceInsertOptions {
                sample_rate,
                transport: &source_transport,
                cancel: cancel.as_ref(),
                workers: worker_options,
            },
        )?;
        drop(source_insert_stage);
        let mut parent_latencies = vec![0u32; num_tracks];
        for (lane, &target) in targets.iter().enumerate() {
            parent_latencies[target] = parent_latencies[target].max(lane_latencies[lane]);
        }
        for (lane, buffer) in lane_buffers.iter_mut().enumerate() {
            if let Some(buffer) = buffer {
                crate::source_lanes::align(
                    buffer,
                    parent_latencies[targets[lane]] - lane_latencies[lane],
                )?;
            }
        }
        for ((lane, _), buffer) in &mut lane_aux {
            crate::source_lanes::align(
                buffer,
                parent_latencies[targets[*lane]].saturating_sub(instrument_latencies[*lane]),
            )?;
        }

        // Fold every track's lanes into the buffer the mixer reads. A lane that
        // rendered nothing contributes silence, not a missing track.
        let mut folded: Vec<Option<Vec<f32>>> = vec![None; num_tracks];
        for (lane, buffer) in lane_buffers.into_iter().enumerate() {
            let Some(samples) = buffer else { continue };
            match &mut folded[targets[lane]] {
                Some(existing) => {
                    if existing.len() < samples.len() {
                        existing.resize(samples.len(), 0.0);
                    }
                    for (out, sample) in existing.iter_mut().zip(&samples) {
                        *out += sample;
                    }
                }
                slot => *slot = Some(samples),
            }
        }
        for (track, buffer) in folded.into_iter().enumerate() {
            if !self.track_dirty[track] {
                continue;
            }
            self.track_buffers[track] = buffer;
            self.track_source_latencies[track] = targets
                .iter()
                .enumerate()
                .filter(|(_, target)| **target == track)
                .map(|(lane, _)| lane_latencies[lane])
                .max()
                .unwrap_or(0);
        }
        for ((lane, pair), buffer) in lane_aux {
            let track = targets[lane];
            if !self.track_dirty[track] {
                continue;
            }
            match self.aux_buffers.entry((track, pair)) {
                std::collections::hash_map::Entry::Occupied(mut entry) => {
                    let existing = entry.get_mut();
                    if existing.len() < buffer.len() {
                        existing.resize(buffer.len(), 0.0);
                    }
                    for (out, sample) in existing.iter_mut().zip(&buffer) {
                        *out += sample;
                    }
                }
                std::collections::hash_map::Entry::Vacant(entry) => {
                    entry.insert(buffer);
                }
            }
        }

        // Empty sources can stay sparse for a single prefix with no
        // input-generating track inserts or taps. Keep a span owner for
        // all-silent windows so the graph still advances its clock.
        let sparse = prefix_graph.is_some() && self.aux_buffers.is_empty();
        // Mark empty dirty tracks
        let clips_start = std::time::Instant::now();
        let empty = HashMap::new();
        let mut direct = None;
        if let RenderScope::DirectClips(_, prior) = scope {
            let window = direct.insert(WindowMix {
                widths: vec![SourceWidth::Mono; num_tracks],
                post_fx: &empty,
                capture: false,
            });
            let pass = direct_audio::Pass {
                prior,
                fingerprints: &self.track_clip_fingerprints,
                project,
                clips: &audio,
                start: timeline_start,
                frames: total_samples,
                skip: 0,
                sample_rate,
                root: self.resource_root.as_deref(),
                cancel: cancel.as_ref(),
            };
            let outputs = pass.render(worker_options.workers())?;
            self.direct_widths.clear();
            for (i, output) in outputs.into_iter().enumerate() {
                #[cfg(test)]
                {
                    self.counters.width_probe_frames += output.probe_frames;
                }
                self.direct_widths.push(output.evidence);
                window.widths[i] = output.width;
                self.track_buffers[i] = Some(output.samples);
                self.track_source_latencies[i] = 0;
                self.track_dirty[i] = false;
            }
        } else {
            for (i, dirty) in self.track_dirty.iter_mut().enumerate() {
                if !*dirty {
                    continue;
                }
                if crate::render_cancel::stopped(cancel.as_ref()) {
                    return Err(ScopedRenderError::Cancelled);
                }
                let clips: &[&oc_dsl::ast::AudioClip] = audio
                    .get(project.tracks[i].name.as_str())
                    .map_or(&[], Vec::as_slice);
                if self.eager_audition && !clips.is_empty() {
                    return Err(ScopedRenderError::UnprovenPrefix);
                }
                if self.track_buffers[i].is_none() {
                    let compact = batch.is_some_and(|program| {
                        program
                            .single_lane(i)
                            .and_then(|lane| program.window(lane))
                            .is_some_and(|window| window.range.is_empty())
                    });
                    self.track_buffers[i] =
                        Some(if clips.is_empty() && (compact || (sparse && i != 0)) {
                            Vec::new()
                        } else {
                            vec![0.0; total_samples * 2]
                        });
                    self.track_source_latencies[i] = 0;
                }
                let mut clip_buffer = None;
                for clip in clips {
                    {
                        let buffer =
                            clip_buffer.get_or_insert_with(|| vec![0.0; total_samples * 2]);
                        if let Some(dependencies) = self
                            .range_clock
                            .as_mut()
                            .and_then(|clock| clock.dependencies.as_mut())
                            && !clip.muted
                        {
                            // Synchronized captures run the full source pass before
                            // cropping. Report the same version the mixer consumed.
                            let key = crate::audio_clip::mix_into_track_observed(
                                crate::media_cache::shared(),
                                crate::derived_cache::shared(),
                                (timeline_start, buffer),
                                project,
                                clip,
                                sample_rate,
                                self.resource_root.as_deref(),
                                true,
                            )?;
                            dependencies.observe_clip(i, &clip.file, key);
                        } else if scope.window().is_some()
                            || matches!(scope, RenderScope::SourceBatch { .. })
                        {
                            crate::audio_clip::mix_into_track_window(
                                buffer,
                                timeline_start,
                                project,
                                clip,
                                sample_rate,
                                self.resource_root.as_deref(),
                            )?;
                        } else {
                            crate::audio_clip::mix_into_track(
                                buffer,
                                project,
                                clip,
                                sample_rate,
                                self.resource_root.as_deref(),
                            )?;
                        }
                    }
                }
                if let Some(mut clips) = clip_buffer {
                    crate::source_lanes::align(&mut clips, self.track_source_latencies[i])?;
                    if let Some(buffer) = self.track_buffers[i].as_mut() {
                        buffer.resize(buffer.len().max(clips.len()), 0.0);
                        for (out, sample) in buffer.iter_mut().zip(clips) {
                            *out += sample;
                        }
                    }
                }
                *dirty = false;
            }
        }
        crate::stage_log::push("audio clips", clips_start);
        if matches!(scope, RenderScope::SourceBatch { .. }) {
            return Ok(RenderedMaster::Owned(Vec::new()));
        }

        // Mix all track buffers through the audio graph
        if self.mix_dirty || dirty_count > 0 {
            if crate::render_cancel::stopped(cancel.as_ref()) {
                return Err(ScopedRenderError::Cancelled);
            }
            self.report_progress(crate::render_cancel::RenderStage::Mixing, 0, progress_total);
            if crate::render_cancel::stopped(cancel.as_ref()) {
                return Err(ScopedRenderError::Cancelled);
            }

            let mut capture = self.stem_capture.take();
            let mixed = self.mix_cached(
                project,
                GraphMixOptions {
                    purpose: if let Some(taps) = requested_taps {
                        GraphMixPurpose::TrackTaps(taps)
                    } else if scope.widths_only() {
                        GraphMixPurpose::TrackWidths
                    } else if sparse_subset {
                        GraphMixPurpose::SparseSubset
                    } else if sparse {
                        GraphMixPurpose::SparsePrefix
                    } else if scope.is_full() {
                        GraphMixPurpose::FullAudio
                    } else {
                        GraphMixPurpose::Audio
                    },
                    sample_rate,
                    total_samples,
                    tail_end,
                    timeline_start,
                    selection: if scope.widths_only() || requested_taps.is_some() {
                        scope.tracks()
                    } else {
                        None
                    },
                    window: direct.as_ref(),
                    workers: worker_options,
                },
                &mut capture,
                prefix_graph,
            );
            self.stem_capture = capture;
            let GraphMixOutput {
                master,
                layout,
                spilled,
            } = mixed?;
            if crate::render_cancel::stopped(cancel.as_ref()) {
                return Err(ScopedRenderError::Cancelled);
            }
            if scope.widths_only() || requested_taps.is_some() {
                // A width witness or a tap is not a master and cannot satisfy a
                // later full render or range lookup.
                self.master_buffer = None;
                self.render_horizon_samples = 0;
                self.mix_dirty = true;
                return Ok(RenderedMaster::Owned(master));
            }
            self.duration_seconds = layout.output_total as f64 / f64::from(sample_rate);
            if !spilled {
                self.render_horizon_samples = layout.output_total;
                self.mix_dirty = false;
            }
            let result = if !spilled
                && !self.consume_source_buffers
                && matches!(target, RenderTarget::Cache)
            {
                self.master_origins_match = layout.pre_master == 0;
                self.master_buffer = Some(master);
                RenderedMaster::Cached
            } else {
                RenderedMaster::Owned(master)
            };
            self.report_progress(
                crate::render_cancel::RenderStage::Mixing,
                progress_total,
                progress_total,
            );
            Ok(result)
        } else {
            Ok(RenderedMaster::Reused)
        }
    }

    /// Build the graph for one pass. `selection` zeroes the source latency of
    /// every track outside it so nothing off-selection can move the alignment.
    pub(super) fn graph_for(
        &self,
        project: &Project,
        sample_rate: u32,
        selection: Option<&[usize]>,
    ) -> Result<AudioGraph, String> {
        let latencies: Vec<u32> = self
            .track_source_latencies
            .iter()
            .enumerate()
            .map(|(index, latency)| {
                if selection.is_none_or(|tracks| tracks.contains(&index)) {
                    *latency
                } else {
                    0
                }
            })
            .collect();
        AudioGraph::try_from_view_with_live_inputs(
            crate::graph::GraphProject::streaming(project),
            sample_rate,
            &latencies,
            self.resource_root.as_deref(),
            Default::default(),
        )
    }

    /// Mix the cached track buffers through the graph.
    ///
    /// Source preparation above this point is whole-window offline work:
    /// decoding, media caches, source inserts and width evidence are not live
    /// block-source nodes. The prepared track inputs are submitted to the
    /// graph flow so the graph's track chains, routing, buses and master use
    /// the same DAG schedule as playback. Requests whose contract the block
    /// flow cannot carry use the explicit fallbacks in `mix_graph_inner`.
    fn mix_cached(
        &mut self,
        project: &Project,
        options: GraphMixOptions<'_>,
        stems: &mut Option<crate::graph::StemCapture>,
        prefix: Option<AudioGraph>,
    ) -> Result<GraphMixOutput, ScopedRenderError> {
        let graph = if let Some(mut graph) = prefix {
            graph
                .finish_source_latencies(&self.track_source_latencies)
                .map_err(|error| error.to_string())?;
            graph
        } else {
            self.graph_for(
                project,
                options.sample_rate,
                if options.purpose == GraphMixPurpose::TrackWidths {
                    None
                } else {
                    options.selection
                },
            )?
        };
        self.mix_graph_checked(project, options, stems, graph)
    }

    /// Route cached sources using the same immutable options as the source pass.
    /// Cache-level timeline state is left to the caller.
    pub(super) fn mix_graph(
        &mut self,
        project: &Project,
        options: GraphMixOptions<'_>,
        stems: &mut Option<crate::graph::StemCapture>,
        graph: AudioGraph,
    ) -> Result<GraphMixOutput, String> {
        self.mix_graph_checked(project, options, stems, graph)
            .map_err(Into::into)
    }

    fn mix_graph_checked(
        &mut self,
        project: &Project,
        options: GraphMixOptions<'_>,
        stems: &mut Option<crate::graph::StemCapture>,
        graph: AudioGraph,
    ) -> Result<GraphMixOutput, ScopedRenderError> {
        let result = self.mix_graph_inner(project, options, stems, graph);
        if result.is_err() {
            self.discard_cached_pcm();
            if let Some(capture) = stems {
                clear_failed_capture(capture);
            }
        }
        result
    }

    fn mix_graph_inner(
        &mut self,
        project: &Project,
        options: GraphMixOptions<'_>,
        stems: &mut Option<crate::graph::StemCapture>,
        mut graph: AudioGraph,
    ) -> Result<GraphMixOutput, ScopedRenderError> {
        let GraphMixOptions {
            purpose,
            sample_rate,
            total_samples,
            tail_end,
            timeline_start,
            selection,
            window,
            workers: worker_options,
        } = options;
        crate::processing_failure::graph(&graph, self.cancel.as_ref())
            .map_err(|error| error.to_string())?;
        let mix_start = std::time::Instant::now();
        let mut layout = MixLayout::through(
            &graph,
            sample_rate,
            total_samples,
            &self.track_source_tails,
            tail_end,
        )?;
        if let Some(clock) = &mut self.range_clock {
            let buses = stems
                .as_ref()
                .and_then(|capture| capture.selection.buses.as_deref())
                .unwrap_or_default();
            if let Some(dependencies) = clock.dependencies.as_mut() {
                dependencies.graph(&graph, project);
            }
            clock.capture(&graph, &mut layout, timeline_start, total_samples, buses)?;
            if let Some(capture) = stems {
                capture.stages = clock.prepare_stages(&graph, &mut layout)?;
            }
        }
        log::info!(
            target: "oc_engine::render_clock",
            "offline mix clock: timeline_start_frame={timeline_start} sample_rate={sample_rate} \
             program_frames={total_samples} pre_master_alignment_frames={} \
             master_insert_latency_frames={} output_frames={}",
            graph.pre_master_latency_samples(),
            layout.head_trim,
            layout.output_total,
        );
        // The synchronized clock records the untrimmed graph above. Apply
        // the common crop once, before choosing a resident or spilled mix.
        let origin = if self.range_clock.is_some() {
            RangeOrigin::Project
        } else {
            self.range_origin
        };
        layout.align(origin);
        self.master_latency_samples = layout.head_trim as u32;

        #[cfg(test)]
        if selection.is_some()
            && self.render_horizon_samples > 0
            && total_samples >= self.render_horizon_samples
        {
            self.counters.full_timeline_mix_passes += 1;
        }
        if let Some(window) = window {
            graph.set_track_widths(&window.widths);
        }
        let post_fx = window.map(|window| window.post_fx);
        // A control source reads its feed track even when the caller selected
        // only the destination, so a subset window keeps the full mix's duck.
        // A key reads its source's post-insert buffer the same way. Feed and
        // key tracks are processed but masked out of this pass's routing.
        let mut expanded: Option<Vec<usize>> = selection.map(|tracks| tracks.to_vec());
        let mut control_only = self.control_only.clone();
        if let Some(tracks) = expanded.as_mut() {
            for feed in graph
                .control_source_tracks()
                .into_iter()
                .chain(graph.sidechain_source_tracks())
            {
                if !tracks.contains(&feed) {
                    tracks.push(feed);
                    control_only.push(feed);
                }
            }
        }
        if !control_only.is_empty() {
            graph.set_control_only_tracks(&control_only);
        }
        let selection = expanded.as_deref();
        let cancel = self.cancel.clone();
        if crate::render_cancel::stopped(cancel.as_ref()) {
            return Err(ScopedRenderError::Cancelled);
        }
        let sparse_mix = matches!(
            purpose,
            GraphMixPurpose::SparsePrefix | GraphMixPurpose::SparseSubset
        );
        let sparse =
            |samples: &Option<Vec<f32>>| sparse_mix && samples.as_ref().is_some_and(Vec::is_empty);
        let admit = || -> Result<PcmBudget, String> {
            let mut mix_memory = self.mix_pcm_budget;
            let selected_tracks = selection.map_or_else(
                || self.track_buffers.iter().filter(|s| !sparse(s)).count(),
                <[usize]>::len,
            );
            mix_memory.stereo(layout.render_total, selected_tracks)?;
            if !self.consume_source_buffers {
                for samples in self.track_buffers.iter().flatten() {
                    mix_memory.mono(samples.capacity(), 1)?;
                }
            }
            if let GraphMixPurpose::TrackTaps(taps) = purpose {
                mix_memory.stereo(taps.frames, 1)?;
            } else if !purpose.ends_at_tracks() {
                mix_memory.stereo(layout.render_total, self.aux_buffers.len())?;
                if selection.is_some() {
                    for samples in self.aux_buffers.values() {
                        mix_memory.mono(samples.capacity(), 1)?;
                    }
                }
                graph.admit_offline_pcm(&mut mix_memory, layout.render_total, stems.as_ref())?;
                if let (Some(clock), Some(capture)) = (&self.range_clock, stems.as_ref()) {
                    // The full capture stays alive while building the result slices.
                    // A bus-only capture does not also allocate a slice per track.
                    let selection = &capture.selection;
                    let tracks = if selection.tracks {
                        project.tracks.len()
                    } else {
                        0
                    };
                    let buses = selection.buses.as_ref().map_or(0, Vec::len);
                    mix_memory.stereo(
                        clock.output_frames,
                        1 + tracks + buses + capture.stages.len(),
                    )?;
                }
            }
            Ok(mix_memory)
        };
        let mix_memory = match admit() {
            Ok(memory) => memory,
            Err(_)
                if (stems.is_none() || self.stem_block_sink.is_some())
                    && ((matches!(
                        purpose,
                        GraphMixPurpose::FullAudio
                            | GraphMixPurpose::Audio
                            | GraphMixPurpose::SparsePrefix
                    ) && self.can_spool_mix(project))
                        || (purpose == GraphMixPurpose::SparseSubset
                            && spill::eligible(project))) =>
            {
                let master =
                    self.spill_cached_mix(project, &layout, stems, graph, worker_options)?;
                return Ok(GraphMixOutput {
                    master,
                    layout,
                    spilled: true,
                });
            }
            Err(error) => return Err(ScopedRenderError::PcmBudget(error)),
        };
        let mut track_bufs: Vec<Vec<f32>> = Vec::with_capacity(self.track_buffers.len());
        for (index, buffer) in self.track_buffers.iter_mut().enumerate() {
            if crate::render_cancel::stopped(cancel.as_ref()) {
                return Err(ScopedRenderError::Cancelled);
            }
            let audible = selection.is_none_or(|tracks| tracks.contains(&index)) && !sparse(buffer);
            let mut samples = if !audible {
                // Leave the index empty: the routing pass skips it instead of
                // materializing and mixing a full-length zero buffer.
                Vec::new()
            } else if let Some(post_fx) = post_fx.and_then(|buffers| buffers.get(&index)) {
                post_fx.clone()
            } else if self.consume_source_buffers {
                buffer.take().unwrap_or_default()
            } else {
                buffer.clone().unwrap_or_default()
            };
            if audible {
                samples.resize(layout.render_stereo(), 0.0);
            }
            track_bufs.push(samples);
        }
        #[cfg(feature = "perf-log")]
        report_mix_work(layout.render_total, || {
            track_bufs
                .iter()
                .filter(|samples| !samples.is_empty())
                .count()
        });
        // The DAG consumes the working copies in place. Snapshot windows, stems
        // and auxiliary captures still require separate pre-routing buffers.
        // Hosted inserts need per-thread teardown and offline main-loop service.
        let workers = worker_options
            .workers()
            .min(track_bufs.len() + graph.bus_chains.len());
        let hosted = crate::graph::declares_hosted_inserts(project);
        let mut scheduled = None;
        // An origin prefix owns its entire mix from frame zero. Its empty
        // source slots are supported by the same offline DAG as a full mix.
        let can_schedule = matches!(
            purpose,
            GraphMixPurpose::FullAudio | GraphMixPurpose::SparsePrefix
        ) && selection.is_none()
            && window.is_none()
            && control_only.is_empty()
            && stems.is_none()
            && self.aux_buffers.is_empty()
            && !hosted
            && workers > 1;
        let whole_flow =
            can_schedule && permits_offline_flow(&graph, mix_memory, layout.render_total);
        if whole_flow && let Ok(mut pool) = BlockWorkers::offline(workers, "offline-cache") {
            let transport = project_transport(project, timeline_start, graph.sample_rate);
            // A failed job may have mutated its chain. Never retry that graph.
            scheduled = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                graph.take_offline_mix(
                    &mut track_bufs,
                    &transport,
                    layout.render_stereo(),
                    &mut pool,
                )
            }))
            .map_err(|_| "Render refused: an offline graph worker panicked")?
            .map_err(|error| error.to_string())?;
            if scheduled.is_none() {
                graph.set_block_sources(None);
            } else {
                #[cfg(test)]
                {
                    self.counters.offline_graph_dag += 1;
                }
            }
        }
        let fx_start = std::time::Instant::now();
        if scheduled.is_none() {
            // A window only processes the selected tracks: the rest stay empty and
            // are skipped by the routing pass. A muted key source still runs so its
            // tap carries the pre-mute signal.
            let fx_indices: Vec<usize> = (0..track_bufs.len())
                .filter(|&index| {
                    selection.is_none_or(|tracks| tracks.contains(&index))
                        && post_fx.is_none_or(|buffers| !buffers.contains_key(&index))
                        && (graph.routing.get(index).is_some_and(|route| !route.mute)
                            || graph.is_key_source(index))
                })
                .collect();
            if graph.has_track_inputs() {
                graph.process_track_effects_for(
                    &mut track_bufs,
                    Some(project_transport(
                        project,
                        timeline_start,
                        graph.sample_rate,
                    )),
                    &fx_indices,
                );
            } else {
                let sample_rate = graph.sample_rate;
                let transport = project_transport(project, timeline_start, sample_rate);
                let mut jobs: Vec<_> = track_bufs
                    .iter_mut()
                    .zip(&mut graph.track_chains)
                    .enumerate()
                    .filter(|(i, (_, chain))| {
                        !chain.effects.is_empty() && fx_indices.binary_search(i).is_ok()
                    })
                    .map(|(_, pair)| pair)
                    .collect();
                let group = jobs.len().div_ceil(workers.max(1)).max(1);
                std::thread::scope(|scope| {
                    let handles: Vec<_> = jobs
                        .chunks_mut(group)
                        .map(|chunk| {
                            let transport = &transport;
                            scope.spawn(move || {
                                for (buffer, chain) in chunk {
                                    chain.process_with_transport(
                                        buffer,
                                        sample_rate,
                                        Some(transport.clone()),
                                    );
                                    chain.end_processing();
                                }
                            })
                        })
                        .collect();
                    let mut failed = false;
                    for handle in handles {
                        while oc_host::application_main::offline_main_is_active()
                            && !handle.is_finished()
                        {
                            if let Err(error) = oc_host::application_main::service_offline_main() {
                                log::warn!("Plugin main service: {error}");
                            }
                            std::thread::sleep(std::time::Duration::from_millis(1));
                        }
                        failed |= handle.join().is_err();
                    }
                    if failed {
                        return Err("Render refused: a track effect worker panicked");
                    }
                    Ok(())
                })?;
            }
        }
        for chain in &mut graph.track_chains {
            chain.end_processing();
        }
        crate::processing_failure::graph(&graph, cancel.as_ref())
            .map_err(|error| error.to_string())?;
        if let Some(capture) = stems {
            for stage in &mut capture.stages {
                if let crate::graph::StageTap::TrackPreFader(index) = stage.tap {
                    stage.record(
                        track_bufs
                            .get(index)
                            .ok_or("Missing source lane for a synchronized stage")?,
                    );
                }
            }
        }
        crate::stage_log::push("track fx chains", fx_start);
        if crate::render_cancel::stopped(cancel.as_ref()) {
            return Err(ScopedRenderError::Cancelled);
        }

        for (symmetry, chain) in self
            .track_channel_symmetry
            .iter_mut()
            .zip(&graph.track_chains)
        {
            if !chain.preserves_channel_equality() {
                *symmetry = oc_audio::ChannelSymmetry::Unknown;
            }
        }
        if let GraphMixPurpose::TrackTaps(taps) = purpose {
            // Same tap point as StemCapture::pre_fader_tracks. No routing,
            // pan, bus buffers or per-track copies are needed for this output.
            let mut sum = vec![0.0; taps.frames * 2];
            for &index in taps.tracks {
                if !graph.routing[index].mute {
                    taps.add(&mut sum, &track_bufs[index]);
                }
            }
            return Ok(GraphMixOutput {
                master: sum,
                layout,
                spilled: false,
            });
        }
        if purpose == GraphMixPurpose::TrackWidths {
            graph.detect_track_widths(&track_bufs);
            self.full_mix_widths = graph.track_widths().to_vec();
            return Ok(GraphMixOutput {
                master: Vec::new(),
                layout,
                spilled: false,
            });
        }

        // A large routing graph can exceed the whole-span scratch cap even
        // though the track PCM fits. Feed the resident post-insert buffers
        // through the bounded graph without writing and reading a spool.
        if can_schedule
            && !whole_flow
            && purpose == GraphMixPurpose::SparsePrefix
            && self.spill_retain_window.is_some()
            && timeline_start == 0
            && let Some(inputs) = spill::MixInputs::resident(self, &layout, &graph, &track_bufs)
        {
            let master =
                self.mix_input_blocks(project, &layout, graph, inputs, stems, worker_options)?;
            crate::stage_log::push("mix + buses + master", mix_start);
            return Ok(GraphMixOutput {
                master,
                layout,
                spilled: false,
            });
        }

        // A window keeps what it just processed for the next window on the
        // same tracks, so a repeat request skips the chains entirely.
        if window.is_some_and(|window| window.capture) {
            for &index in selection.unwrap_or_default() {
                if post_fx.is_some_and(|buffers| buffers.contains_key(&index)) {
                    continue;
                }
                if let Some(samples) = track_bufs.get(index) {
                    self.remember_post_fx_snapshot(index, samples.clone());
                }
            }
        }

        // A subset pass mixes only the selected tracks' auxiliary output pairs.
        let mut selected_aux: Option<HashMap<(usize, usize), Vec<f32>>> = selection.map(|tracks| {
            self.aux_buffers
                .iter()
                .filter(|((track, _), _)| tracks.contains(track))
                .map(|(key, buffer)| (*key, buffer.clone()))
                .collect()
        });
        let aux_buffers: &HashMap<(usize, usize), Vec<f32>> = match selected_aux.as_mut() {
            Some(aux) => {
                for buffer in aux.values_mut() {
                    buffer.resize(layout.render_stereo(), 0.0);
                }
                aux
            }
            None => {
                for buffer in self.aux_buffers.values_mut() {
                    buffer.resize(layout.render_stereo(), 0.0);
                }
                &self.aux_buffers
            }
        };

        // Shared routing/PDC path used by offline and streaming renders.
        if crate::render_cancel::stopped(cancel.as_ref()) {
            return Err(ScopedRenderError::Cancelled);
        }
        let mut master_buf = if let Some(master) = scheduled {
            master
        } else {
            let mut pool = (sparse_mix && workers > 1 && graph.bus_chains.len() > 1)
                .then(|| BlockWorkers::offline(workers, "offline-buses").ok())
                .flatten();
            graph.mix_processed_once(
                &mut track_bufs,
                Some(project_transport(
                    project,
                    timeline_start,
                    graph.sample_rate,
                )),
                stems.as_mut(),
                aux_buffers,
                worker_options.workers(),
                pool.as_mut(),
            )
        };
        graph.end_mix_processing();
        crate::processing_failure::graph(&graph, cancel.as_ref())
            .map_err(|error| error.to_string())?;
        if stems.as_ref().is_some_and(|capture| {
            capture
                .stages
                .iter()
                .any(|stage| graph.stage_latency(&stage.tap) != Some(stage.trim_frames))
        }) {
            return Err("The graph stage latency changed during synchronized capture".into());
        }
        if crate::render_cancel::stopped(cancel.as_ref()) {
            return Err(ScopedRenderError::Cancelled);
        }

        // A full pass is the only one that classifies the pan law; a window
        // inherits those widths so its result cannot depend on its own bounds.
        if selection.is_none() {
            self.full_mix_widths = graph.track_widths().to_vec();
        }

        crate::stage_log::push("mix + buses + master", mix_start);
        // Master PDC: drop the chain latency from the head of the aligned
        // buffer; the extra input frames keep the program end intact.
        let master_shift = layout.head_trim * 2;
        if master_shift > 0 && master_buf.len() > master_shift {
            master_buf.copy_within(master_shift.., 0);
        }
        master_buf.truncate(layout.output_total * 2);

        log::info!(
            "Mix + effects took {:.2}s",
            mix_start.elapsed().as_secs_f64()
        );
        Ok(GraphMixOutput {
            master: master_buf,
            layout,
            spilled: false,
        })
    }

    /// Render a window. Without `tracks` it is an exact slice of the cached
    /// full render. A subset slices the same timeline with every other track
    /// muted, so it is a true slice and leaves the cached full mix valid.
    pub fn render_range(
        &mut self,
        project: &Project,
        soundfont_path: &Path,
        sample_rate: u32,
        plugin_instances: &mut HashMap<String, ClapInstance>,
        request: RangeRenderRequest,
    ) -> Result<RangeRenderOutput, String> {
        drop(self.take_ready_foreground_media());
        self.range_pass(
            project,
            soundfont_path,
            sample_rate,
            plugin_instances,
            request,
            false,
        )
    }

    /// Fast listening pass. A cold native mix may begin at a graph-proved
    /// warm-up point, with a decaying DSP residual. Use `render_range` for
    /// exports, comparisons that require exact samples, or effect stems.
    pub fn render_audition_range(
        &mut self,
        project: &Project,
        soundfont_path: &Path,
        sample_rate: u32,
        plugin_instances: &mut HashMap<String, ClapInstance>,
        request: RangeRenderRequest,
    ) -> Result<RangeRenderOutput, String> {
        self.ready_foreground_media = None;
        let rendered = self.range_pass(
            project,
            soundfont_path,
            sample_rate,
            plugin_instances,
            request,
            true,
        );
        self.capture_foreground_media = None;
        if rendered.is_err() {
            self.ready_foreground_media = None;
        }
        rendered
    }

    fn range_pass(
        &mut self,
        project: &Project,
        soundfont_path: &Path,
        sample_rate: u32,
        plugin_instances: &mut HashMap<String, ClapInstance>,
        request: RangeRenderRequest,
        audition: bool,
    ) -> Result<RangeRenderOutput, String> {
        self.admit_project_version(project)?;
        let buses = self
            .range_clock
            .as_ref()
            .and(self.stem_capture.as_ref())
            .and_then(|capture| capture.selection.buses.as_ref())
            .map_or(0, Vec::len);
        let stages = self
            .range_clock
            .as_ref()
            .map_or(0, |clock| clock.stages.len());
        let frames = validate_range_outputs(project, &request, buses + stages)?;
        if let Some(clock) = &mut self.range_clock {
            clock.output_frames = frames;
        }
        if self.eager_audition
            && (!audition
                || request.tracks.is_some()
                || request.stems
                || self.stem_capture.is_some()
                || !plugin_instances.is_empty())
        {
            return Err("request is ineligible for bounded audition preparation".into());
        }
        let pass = RangeRenderPass {
            audition,
            request: &request,
            frames,
            workers: self.worker_options.unwrap_or_default(),
        };
        match self.try_bounded_range(project, soundfont_path, sample_rate, plugin_instances, pass) {
            Ok(Some(output)) => return Ok(output),
            Ok(None) => {}
            Err(error) => {
                self.discard_cached_pcm();
                return Err(error);
            }
        }
        // Use the same timing, inherited presets and media stamps as the
        // source pass before checking either master or subset readiness.
        let timeline = render_timeline(project).inspect_err(|_| self.discard_cached_pcm())?;
        self.refresh_clip_fingerprints(&timeline, sample_rate);
        let mut selected = request.tracks.clone().unwrap_or_default();
        if request.tracks.is_some() {
            selected.sort_unstable();
            selected.dedup();
            expand_shared_output_groups(&timeline, &mut selected);
        }
        let ready = request.tracks.is_some()
            && self.render_horizon_samples > 0
            && self.master_buffer.is_some()
            && !self.is_dirty();
        let full = request.tracks.is_none() || selected.len() == timeline.tracks.len();
        // Explicit bus and stage observers share the resident pass.
        let track_taps_only = self.range_clock.is_some() && stages == 0 && buses == 0;
        if request.stems
            && (self.stem_capture.is_none() || track_taps_only)
            && (full || !ready)
            && plugin_instances.is_empty()
            && spill::independent_tracks(&timeline)
            && spill::native_sources(&timeline)
            && !crate::graph::declares_hosted_inserts(&timeline)
        {
            if full {
                selected = (0..timeline.tracks.len()).collect();
            }
            return self.render_stem_window(
                project,
                &timeline,
                soundfont_path,
                sample_rate,
                &selected,
                pass,
            );
        }
        if full {
            return self.render_full_window(
                project,
                &timeline,
                soundfont_path,
                sample_rate,
                plugin_instances,
                pass,
            );
        }
        if ready {
            if self.vst_state_files.current(self.cancel.as_ref()) {
                return self.render_subset_window(&timeline, sample_rate, &selected, pass);
            }
            self.mark_all_dirty();
        }
        // No clean full render to cut from: source only the selected tracks.
        self.render_cold_subset(
            project,
            soundfont_path,
            sample_rate,
            plugin_instances,
            &selected,
            pass,
        )
    }

    /// Full-mix window: use a proved cold prefix or refresh a complete cache.
    fn render_full_window(
        &mut self,
        project: &Project,
        timeline: &Project,
        soundfont_path: &Path,
        sample_rate: u32,
        plugin_instances: &mut HashMap<String, ClapInstance>,
        pass: RangeRenderPass<'_>,
    ) -> Result<RangeRenderOutput, String> {
        let RangeRenderPass {
            request,
            frames,
            workers,
            ..
        } = pass;
        if request.stems {
            self.capture_stems(true);
        }
        if !self.has_master_audio() {
            match self.try_cold_full_window(
                project,
                timeline,
                soundfont_path,
                sample_rate,
                plugin_instances,
                pass,
            ) {
                Ok(Some(output)) => return Ok(output),
                Ok(None) => {}
                Err(error) => {
                    self.discard_cached_pcm();
                    return Err(error);
                }
            }
        }
        if self.eager_audition {
            return Err("audition has no bounded preparation path".into());
        }
        let master = match self.render_scoped_master(
            project,
            soundfont_path,
            sample_rate,
            plugin_instances,
            RenderPass {
                timeline: Some(timeline),
                scope: RenderScope::Full,
                target: RenderTarget::Cache,
                workers,
            },
        ) {
            Ok(master) => master,
            // An empty project is a valid silent range, not a render error.
            Err(ScopedRenderError::Empty) => RenderedMaster::Owned(Vec::new()),
            Err(error) => return Err(error.into()),
        };
        let cache_hit = matches!(master, RenderedMaster::Reused);
        let master_start = request.start_sample;
        let (audio, owned_master) = match master {
            RenderedMaster::Cached | RenderedMaster::Reused => (
                slice_stereo_range(
                    self.master_buffer.as_deref().unwrap_or_default(),
                    master_start,
                    frames,
                ),
                None,
            ),
            RenderedMaster::Owned(master) => (
                slice_stereo_range(&master, master_start, frames),
                Some(master),
            ),
        };
        let mut stems = Vec::new();
        if request.stems
            && let Some(capture) = self.stem_capture.as_ref()
        {
            for (index, (name, buffer)) in capture.tracks.iter().enumerate() {
                let samples = if let Some(clock) = &self.range_clock {
                    let tap = clock
                        .tracks
                        .get(index)
                        .ok_or("Missing clock for a track tap")?;
                    let start = request
                        .start_sample
                        .saturating_add(u64::from(tap.tap_trim_frames));
                    let covered = (clock
                        .captured_end_frame()
                        .saturating_sub(request.start_sample))
                    .min(frames as u64) as usize;
                    let mut samples = vec![0.0; frames * 2];
                    copy_stereo_range(buffer, start, &mut samples[..covered * 2]);
                    samples
                } else {
                    slice_stereo_range(buffer, request.start_sample, frames)
                };
                stems.push((index, name.clone(), samples));
            }
        }
        if let Some(master) = owned_master
            && !master.is_empty()
            && !request.stems
            && self.stem_capture.is_none()
            && plugin_instances.is_empty()
        {
            let full_frames = (master.len() / 2) as u64;
            let mut holder = RenderCache::new();
            holder.range_origin = self.range_origin;
            holder.sample_rate = sample_rate;
            holder.native_state_stamps = self.native_state_stamps.clone();
            holder.master_buffer = Some(master);
            self.remember_bounded_prefix(
                project,
                soundfont_path,
                0..full_frames,
                false,
                None,
                holder,
            );
        }
        Ok(RangeRenderOutput {
            audio,
            stems,
            sample_rate,
            frames,
            tracks: (0..project.tracks.len()).collect(),
            cache_hit,
            audition_start: None,
            window: None,
        })
    }

    /// Window-only solo render for previews: starts from silence at
    /// `start_sample`, keeps only `tracks`, and invalidates the cache.
    /// Unlike `render_range` this is not a slice of the full-mix timeline.
    pub fn render_solo_window(
        &mut self,
        project: &Project,
        soundfont_path: &Path,
        sample_rate: u32,
        plugin_instances: &mut HashMap<String, ClapInstance>,
        request: RangeRenderRequest,
    ) -> Result<RangeRenderOutput, String> {
        let frames = validate_range(project, &request)?;
        let selected: Vec<usize> = request
            .tracks
            .clone()
            .map(|mut tracks| {
                tracks.sort_unstable();
                tracks.dedup();
                tracks
            })
            .unwrap_or_else(|| (0..project.tracks.len()).collect());
        self.mark_all_dirty();
        if request.stems {
            self.capture_stems(true);
        }
        let rendered = self.render_scoped(
            project,
            soundfont_path,
            sample_rate,
            plugin_instances,
            RenderPass {
                timeline: None,
                scope: RenderScope::Window(&request),
                target: RenderTarget::Cache,
                workers: self.worker_options.unwrap_or_default(),
            },
        );
        // Even a failed window can leave some clean tracks with short, shifted buffers.
        self.mark_all_dirty();
        let mut audio = rendered?;
        audio.truncate(frames * 2);
        audio.resize(frames * 2, 0.0);
        let mut stems = Vec::new();
        if request.stems
            && let Some(capture) = self.stem_capture.as_ref()
        {
            for (index, (name, buffer)) in capture.tracks.iter().enumerate() {
                let mut buffer = buffer.clone();
                buffer.truncate(frames * 2);
                buffer.resize(frames * 2, 0.0);
                stems.push((index, name.clone(), buffer));
            }
        }
        Ok(RangeRenderOutput {
            audio,
            stems,
            sample_rate,
            frames,
            tracks: selected,
            cache_hit: false,
            audition_start: None,
            window: None,
        })
    }

    /// Full render (mark all dirty first, then incremental).
    pub fn render_full(
        &mut self,
        project: &Project,
        soundfont_path: &Path,
        sample_rate: u32,
        plugin_instances: &mut HashMap<String, ClapInstance>,
    ) -> Result<Vec<f32>, String> {
        let _timer = oc_diag::perf_counter("cache.full.ms").map(oc_diag::Timer::start);
        self.mark_all_dirty();
        self.render_incremental(project, soundfont_path, sample_rate, plugin_instances)
    }
}

pub(super) fn validate_range(
    project: &Project,
    request: &RangeRenderRequest,
) -> Result<usize, String> {
    validate_range_outputs(project, request, 0)
}

fn validate_range_outputs(
    project: &Project,
    request: &RangeRenderRequest,
    buses: usize,
) -> Result<usize, String> {
    if request.end_sample <= request.start_sample {
        return Err("range end must be after range start".into());
    }
    let frames = usize::try_from(request.end_sample - request.start_sample)
        .map_err(|_| "range length exceeds platform size".to_string())?;
    if frames > isize::MAX as usize / size_of::<[f32; 2]>() {
        return Err("range length exceeds platform size".into());
    }
    if let Some(tracks) = &request.tracks {
        if tracks.is_empty() {
            return Err("track subset must not be empty".into());
        }
        if let Some(index) = tracks.iter().find(|index| **index >= project.tracks.len()) {
            return Err(format!("track {index} out of range"));
        }
    }
    let mut memory = PcmBudget::default();
    memory.stereo(frames, 1)?;
    if request.stems {
        memory.stereo(frames, project.tracks.len())?;
    }
    memory.stereo(frames, buses)?;
    Ok(frames)
}

/// Content hash of a track's hairpin spans; `0` when it carries no mark.
fn track_ramp_fingerprint(
    project: &oc_dsl::ast::Project,
    track: &oc_dsl::ast::Track,
    clock: &oc_dsl::timing::ProjectClock,
) -> Result<u64, String> {
    if !oc_dsl::dynamics::track_has_hairpins(project, track) {
        return Ok(0);
    }
    let mut hash = 0xcbf2_9ce4_8422_2325u64;
    let mut mix = |value: u64| {
        hash ^= value;
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    };
    for ramp in oc_dsl::dynamics::track_layer_ramps(project, track, clock)? {
        mix(ramp.start.to_bits());
        mix(ramp.end.to_bits());
        mix(u64::from(ramp.start_velocity));
        mix(u64::from(ramp.target_velocity));
    }
    Ok(hash)
}

fn clear_failed_capture(capture: &mut crate::graph::StemCapture) {
    capture.tracks.clear();
    capture.buses.clear();
    capture.stages.clear();
    capture.master_inputs.clear();
    capture.pre_master.clear();
}

#[cfg(test)]
#[test]
fn offline_admission_limits_extra_full_span_buffers_before_preparation() {
    let budget = PcmBudget::default();
    let ten_minutes = 600 * 48_000;
    assert!(fits_offline_flow(budget, ten_minutes, 0, 0));
    assert!(!fits_offline_flow(budget, ten_minutes, 64, 1));
    assert!(!fits_offline_flow(budget, ten_minutes, 0, 1));
    assert!(fits_offline_flow(budget, 48_000, 64, 16));
    assert!(!fits_offline_flow(budget, usize::MAX, 1, 1));
    assert!(!fits_offline_flow(budget, 1, usize::MAX, 1));

    let mut tight_budget = PcmBudget::with_limit(2 * 1024);
    tight_budget.stereo(128, 1).unwrap();
    assert!(fits_offline_flow(tight_budget, 128, 0, 1));
    assert!(!fits_offline_flow(tight_budget, 129, 0, 1));
}

#[cfg(test)]
#[test]
fn a_retained_master_stays_in_the_cache_for_cold_and_warm_range_reads() {
    let project = oc_dsl::parse(
        r#"@project
  tempo: 120
@preset tone
  source: builtin
  plugin: "builtin.test_tone"
  params: {frequency: 220, amplitude: 0.2, waveform: 0}
@track lead | preset: tone, instrument: synth/lead_square
  @phrase line [1:1 - 2:1]
    C4 q
"#,
    )
    .unwrap();
    let soundfont = Path::new("unused.sf2");
    let mut cache = RenderCache::new();
    let mut plugins = HashMap::new();
    let rate = 8_000;
    let mut allocation = None;
    for _ in 0..2 {
        let master = cache
            .render_scoped_master(
                &project,
                soundfont,
                rate,
                &mut plugins,
                RenderPass {
                    timeline: None,
                    scope: RenderScope::Full,
                    target: RenderTarget::Cache,
                    workers: Default::default(),
                },
            )
            .unwrap();
        assert_eq!(
            matches!(master, RenderedMaster::Reused),
            allocation.is_some()
        );
        assert!(!matches!(master, RenderedMaster::Owned(_)));
        let pcm = cache.master_buffer.as_ref().unwrap();
        let before = pcm.as_ptr();
        assert_eq!(*allocation.get_or_insert(before), before);

        let expected = pcm[200..600].to_vec();
        assert!(expected.iter().any(|&sample| sample != 0.0));
        let range = cache
            .render_range(
                &project,
                soundfont,
                rate,
                &mut plugins,
                RangeRenderRequest {
                    start_sample: 100,
                    end_sample: 300,
                    tracks: None,
                    stems: false,
                },
            )
            .unwrap();
        assert!(range.cache_hit);
        assert!(
            range
                .audio
                .iter()
                .zip(expected)
                .all(|(a, b)| a.to_bits() == b.to_bits())
        );
        assert_eq!(range.audio.len(), 400);
        assert_eq!(cache.master_buffer.as_ref().unwrap().as_ptr(), before);
    }
}
