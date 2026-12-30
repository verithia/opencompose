//! Track-subset windows: post-track-FX snapshots and bounded graph passes.
//!
//! A `tracks` window is a slice of the same timeline, so it has to reproduce
//! every track, bus and master effect from frame 0. What it does not have to do
//! is re-synthesise the other tracks or re-run their chains: a warm cache keeps
//! the selected tracks' post-FX buffers as snapshots, and the graph pass stops
//! at the window end plus the master chain's latency.

use super::cache::ScopedRenderError;
use super::*;

pub(in crate::render_cache) mod bounded;
mod dependencies;
pub(in crate::render_cache) mod mono_proof;
pub(in crate::render_cache) mod sampler;
pub(super) mod width;
use bounded::BoundedRange;
use width::{cold_track_width_is_final, cold_window_matches_full, has_unisolated_clap};

/// Only a static, direct audio-clip fader can discard its earlier mix.
/// A send, latency offset, control feed or insert can carry history into
/// the requested samples. Clip fades and offsets run on the source pass.
fn direct_clips(project: &Project) -> bool {
    let properties = &project.properties;
    project.sections.is_empty()
        && project.presets.is_empty()
        && project.patterns.is_empty()
        && project.buses.is_empty()
        && properties.control_sources.is_empty()
        && properties.control_links.is_empty()
        && properties.vocal_tunes.is_empty()
        && properties.vocal_harmonies.is_empty()
        && project.master.iter().all(|master| {
            master.effects.is_empty()
                && master.input_routes.is_empty()
                && master.gain_automation.is_empty()
                && master.automation.is_empty()
        })
        && !project.tracks.is_empty()
        && project.tracks.iter().all(|track| {
            track.instrument.category == "audio"
                && track.instrument.name == "clip"
                && track.preset.is_none()
                && track.performance.is_none()
                && track.engine.is_none()
                && track.engine_params.is_none()
                && track.phrases.is_empty()
                && track.patterns.is_empty()
                && track.inline_patterns.is_empty()
                && !track.clips.is_empty()
                && track
                    .clips
                    .iter()
                    .all(|clip| clip.as_audio().is_some_and(|c| c.track == track.name))
                && track.effects.is_empty()
                && track.input_routes.is_empty()
                && track.gain_automation.is_empty()
                && track.output_pair.is_none()
                && track.mix.sends.is_empty()
                && track.mix.output.is_none()
                && track.mix.control_gain.is_none()
                && track.mix.latency_offset == 0
        })
}

/// Track buffers a window mixes instead of re-running their chains.
pub(super) struct WindowMix<'a> {
    /// Widths the cached full mix classified, so the pan law cannot depend on
    /// how much of a track the window happens to cover.
    pub(super) widths: Vec<SourceWidth>,
    /// Post-track-FX buffers keyed by track index; these skip the chain.
    pub(super) post_fx: &'a HashMap<usize, Vec<f32>>,
    /// Keep freshly processed buffers for the next window on the same tracks.
    pub(super) capture: bool,
}

impl RenderCache {
    /// Store one track's post-FX buffer, evicting least-recently-used tracks
    /// until it fits the byte budget. A buffer larger than the budget is dropped.
    pub(super) fn remember_post_fx_snapshot(&mut self, track: usize, samples: Vec<f32>) {
        if self.post_fx_budget_bytes == 0 || samples.is_empty() {
            return;
        }
        let bytes = samples.len() * std::mem::size_of::<f32>();
        if bytes > self.post_fx_budget_bytes {
            return;
        }
        if self.post_fx_snapshots.len() <= track {
            self.post_fx_snapshots.resize_with(track + 1, || None);
        }
        self.forget_post_fx_snapshot(track);
        while self.post_fx_bytes + bytes > self.post_fx_budget_bytes {
            let victim = self
                .post_fx_snapshots
                .iter()
                .enumerate()
                .filter_map(|(index, slot)| slot.as_ref().map(|snapshot| (index, snapshot.used)))
                .min_by_key(|(_, used)| *used)
                .map(|(index, _)| index);
            let Some(victim) = victim else { break };
            self.forget_post_fx_snapshot(victim);
        }
        self.post_fx_clock = self.post_fx_clock.wrapping_add(1);
        self.post_fx_snapshots[track] = Some(PostFxSnapshot {
            frames: samples.len() / 2,
            samples,
            used: self.post_fx_clock,
        });
        self.post_fx_bytes += bytes;
    }

    /// Drop one track's snapshot.
    pub(super) fn forget_post_fx_snapshot(&mut self, track: usize) {
        if let Some(slot) = self.post_fx_snapshots.get_mut(track)
            && let Some(previous) = slot.take()
        {
            self.post_fx_bytes = self
                .post_fx_bytes
                .saturating_sub(previous.samples.len() * std::mem::size_of::<f32>());
        }
    }

    /// Drop every snapshot (a full re-render invalidates all of them).
    pub(super) fn clear_post_fx_snapshots(&mut self) {
        self.post_fx_snapshots.clear();
        self.post_fx_bytes = 0;
    }

    /// Evict down to the current budget; `0` keeps nothing.
    pub(super) fn trim_post_fx_snapshots(&mut self) {
        while self.post_fx_bytes > self.post_fx_budget_bytes {
            let victim = self
                .post_fx_snapshots
                .iter()
                .enumerate()
                .filter_map(|(index, slot)| slot.as_ref().map(|snapshot| (index, snapshot.used)))
                .min_by_key(|(_, used)| *used)
                .map(|(index, _)| index);
            let Some(victim) = victim else { break };
            self.forget_post_fx_snapshot(victim);
        }
    }

    /// A track-subset window against a clean cache: reuse post-FX snapshots
    /// where they cover the window, otherwise re-run only the selected tracks'
    /// chains, and stop the graph pass at the window end.
    pub(super) fn render_subset_window(
        &mut self,
        project: &Project,
        sample_rate: u32,
        selected: &[usize],
        pass: RangeRenderPass<'_>,
    ) -> Result<RangeRenderOutput, String> {
        let RangeRenderPass {
            request,
            frames,
            workers,
            ..
        } = pass;
        let start = request.start_sample;
        let horizon = self.render_horizon_samples;
        // A window past the rendered timeline is silence; never re-mix for it.
        if start >= horizon as u64 && !request.stems {
            return Ok(RangeRenderOutput {
                audio: vec![0.0; frames * 2],
                stems: Vec::new(),
                sample_rate,
                frames,
                tracks: selected.to_vec(),
                // The clean cached horizon answered; nothing was rendered.
                cache_hit: true,
                audition_start: None,
                window: Some(RangeWindowPath::Silent),
            });
        }
        let mix_end = usize::try_from(request.end_sample.min(horizon as u64))
            .map_err(|_| "range length exceeds platform size".to_string())?;
        let graph = self.graph_for(project, sample_rate, Some(selected))?;
        let needed = usize::try_from(self.range_origin.head_trim(&graph))
            .ok()
            .and_then(|head| mix_end.checked_add(head))
            .ok_or("window with master latency exceeds platform size")?;

        // A track whose chain reads another track's signal only has a valid
        // snapshot when that source is selected too; otherwise recompute.
        let sources: Vec<Vec<usize>> = (0..project.tracks.len())
            .map(|index| {
                graph
                    .track_sidechain_sources(index)
                    .filter_map(|source| {
                        project.tracks.iter().position(|track| track.name == source)
                    })
                    .collect()
            })
            .collect();
        let mut post_fx = HashMap::new();
        for &index in selected {
            let Some(covered) = self.post_fx_snapshot_frames(index) else {
                continue;
            };
            if covered < needed {
                continue;
            }
            if sources
                .get(index)
                .is_some_and(|sources| sources.iter().any(|source| !selected.contains(source)))
            {
                continue;
            }
            if let Some(snapshot) = self.post_fx_snapshots.get_mut(index).and_then(Option::take) {
                self.post_fx_bytes = self
                    .post_fx_bytes
                    .saturating_sub(snapshot.samples.len() * std::mem::size_of::<f32>());
                post_fx.insert(index, snapshot.samples);
            }
        }
        let from_snapshots = post_fx.len() == selected.len();
        let window = WindowMix {
            widths: self.full_mix_widths.clone(),
            post_fx: &post_fx,
            capture: true,
        };
        let mut capture = request.stems.then(|| crate::graph::StemCapture {
            pre_fader_tracks: self.pre_fader_capture(),
            ..Default::default()
        });
        // The cached track buffers are the timeline from frame 0, so this pass
        // reads automation and clocks from the project start, not the window.
        let mixed = self.mix_graph(
            project,
            GraphMixOptions {
                purpose: GraphMixPurpose::Audio,
                sample_rate,
                total_samples: mix_end,
                tail_end: mix_end,
                timeline_start: 0,
                selection: Some(selected),
                window: Some(&window),
                workers,
            },
            &mut capture,
            graph,
        );
        // Restore snapshots only after the whole graph succeeded. A failed
        // source/insert/master must not repopulate the invalidated cache.
        let master = mixed?.master;
        for (index, samples) in post_fx {
            self.remember_post_fx_snapshot(index, samples);
        }
        let audio = slice_stereo_range(&master, start, frames);
        let mut stems = Vec::new();
        if let Some(capture) = capture {
            for (index, (name, buffer)) in capture.tracks.into_iter().enumerate() {
                stems.push((index, name, slice_stereo_range(&buffer, start, frames)));
            }
        }
        Ok(RangeRenderOutput {
            audio,
            stems,
            sample_rate,
            frames,
            tracks: selected.to_vec(),
            // The timeline came from the clean cached render: snapshots or the
            // cached source buffers. Only a cold cache re-synthesises sources.
            cache_hit: true,
            audition_start: None,
            window: Some(if from_snapshots {
                RangeWindowPath::Snapshot
            } else {
                RangeWindowPath::Recomputed
            }),
        })
    }

    /// An isolated tap never supplies a cacheable master or full stem set.
    pub(crate) fn render_track_taps(
        &mut self,
        project: &Project,
        soundfont: &Path,
        sample_rate: u32,
        plugins: &mut HashMap<String, ClapInstance>,
        tracks: &[usize],
        frames: std::ops::Range<u64>,
    ) -> Result<Vec<f32>, String> {
        let mut selected = tracks.to_vec();
        selected.sort_unstable();
        selected.dedup();
        let request = RangeRenderRequest {
            start_sample: frames.start,
            end_sample: frames.end,
            tracks: Some(selected),
            stems: false,
        };
        let count = super::cache::validate_range(project, &request)?;
        let tracks = request.tracks.as_deref().unwrap_or_default();
        let (_, mut sum) = self.render_selection_scratch(
            project,
            soundfont,
            sample_rate,
            plugins,
            ScratchRenderPass {
                timeline: None,
                purpose: ScratchPurpose::TrackTaps(TrackTaps {
                    tracks,
                    start: frames.start,
                    frames: count,
                }),
                selected: tracks,
                stems: false,
                window_end: None,
                control_only: &[],
                workers: self.worker_options.unwrap_or_default(),
            },
        )?;
        // Empty projects and requests past the end return silence.
        sum.resize(count * 2, 0.0);
        Ok(sum)
    }

    /// No clean full render: render only the selected tracks into a scratch
    /// cache and leave the caller's cache untouched. A window-bounded render is
    /// used when it provably matches the whole-program one; otherwise the
    /// selection is rendered over the whole program, which is still cheaper
    /// than rendering every track.
    pub(super) fn render_cold_subset(
        &mut self,
        project: &Project,
        soundfont_path: &Path,
        sample_rate: u32,
        plugin_instances: &mut HashMap<String, ClapInstance>,
        selected: &[usize],
        pass: RangeRenderPass<'_>,
    ) -> Result<RangeRenderOutput, String> {
        let RangeRenderPass {
            request,
            frames,
            workers,
            ..
        } = pass;
        let guard = (f64::from(sample_rate) * COLD_WINDOW_GUARD_SECONDS).round() as u64;
        // Control feeds must be synthesised so the duck matches the full mix;
        // their own output is masked out of the pass.
        let control_only: Vec<usize> = project
            .properties
            .control_sources
            .iter()
            .filter_map(|source| {
                project
                    .tracks
                    .iter()
                    .position(|track| track.name == source.source_track)
            })
            .filter(|index| !selected.contains(index))
            .collect();
        let mut render_selection = selected.to_vec();
        render_selection.extend(control_only.iter().copied());
        let bounded_end =
            guarded_window_end(project, sample_rate, &render_selection, request.end_sample)?;
        let (first, master) = self.render_selection_scratch(
            project,
            soundfont_path,
            sample_rate,
            plugin_instances,
            ScratchRenderPass {
                timeline: None,
                purpose: ScratchPurpose::Audio,
                selected: &render_selection,
                stems: request.stems,
                window_end: bounded_end,
                control_only: &control_only,
                workers,
            },
        )?;
        // A bounded render is exact when no track's pan-law class can still
        // change past the window: a track classified stereo here is stereo in
        // the full render, and a silent one adds nothing to this window. The
        // guard must also cover the master chain's latency. A control feed that
        // is outside the window selection forces the whole program, because the
        // follower's state at the window start depends on the audio before it.
        let exact = bounded_end.is_none()
            || cold_window_matches_full(&first, project, selected, guard, &control_only);
        let (mut scratch, master) = if exact {
            (first, master)
        } else {
            self.render_selection_scratch(
                project,
                soundfont_path,
                sample_rate,
                plugin_instances,
                ScratchRenderPass {
                    timeline: None,
                    purpose: ScratchPurpose::Audio,
                    selected: &render_selection,
                    stems: request.stems,
                    window_end: None,
                    control_only: &control_only,
                    workers,
                },
            )?
        };
        let mut stems = Vec::new();
        if request.stems
            && let Some(capture) = scratch.stem_capture.as_ref()
        {
            for (index, (name, buffer)) in capture.tracks.iter().enumerate() {
                stems.push((
                    index,
                    name.clone(),
                    slice_stereo_range(buffer, request.start_sample, frames),
                ));
            }
        }
        let output = RangeRenderOutput {
            audio: slice_stereo_range(&master, request.start_sample, frames),
            stems,
            sample_rate,
            frames,
            tracks: selected.to_vec(),
            cache_hit: false,
            audition_start: None,
            window: Some(RangeWindowPath::Cold),
        };
        scratch.master_buffer = Some(master);
        self.remember_bounded_prefix(
            project,
            soundfont_path,
            0..request.end_sample,
            false,
            Some(selected.to_vec()),
            scratch,
        );
        Ok(output)
    }

    /// Try a cold full mix through the requested end without publishing a
    /// partial timeline as a clean full cache. Ambiguous widths or insufficient
    /// latency guard leave the caller on its ordinary full-render path.
    pub(super) fn try_cold_full_window(
        &mut self,
        project: &Project,
        timeline: &Project,
        soundfont_path: &Path,
        sample_rate: u32,
        plugin_instances: &mut HashMap<String, ClapInstance>,
        pass: RangeRenderPass<'_>,
    ) -> Result<Option<RangeRenderOutput>, String> {
        // Capture consumers can inspect bus and master taps through the cache,
        // so a partial scratch pass cannot replace their full-timeline capture.
        if pass.request.stems || pass.request.tracks.is_some() || self.stem_capture.is_some() {
            return Ok(None);
        }
        let content_end =
            authored_content_end_sample(project, sample_rate, pass.request.end_sample)?;
        let terminal = pass.request.end_sample >= content_end;
        let plugin_free = plugin_instances.is_empty();
        let direct = !self.eager_audition && plugin_free && direct_clips(project);
        if self.eager_audition
            && (!master::native_master(timeline, false) || !self.can_spool_mix(timeline))
        {
            log::debug!("Eager audition refused by native spool eligibility");
            return Ok(None);
        }
        // A complete render from zero still builds the reusable master.
        if terminal && !self.eager_audition && (pass.request.start_sample == 0 || !plugin_free) {
            return Ok(None);
        }
        let (start, end) = if direct {
            let last = crate::audio_clip::project_end_frame(project, sample_rate)?;
            if terminal && last > pass.request.end_sample {
                return Ok(None);
            }
            let end = pass.request.end_sample.min(last);
            (pass.request.start_sample.min(end), end)
        } else {
            (0, pass.request.end_sample)
        };
        let audition =
            pass.audition && plugin_free && (self.eager_audition || pass.request.start_sample > 0);
        let mut candidate = !direct && plugin_free;
        if let Some(BoundedRange::Sampler(mut prefix)) = self.bounded_range.take()
            && candidate
            && prefix.matches(project, self, sample_rate)
        {
            let hit = prefix.covers(pass.request.end_sample);
            if prefix.extend(self, pass.request.end_sample, pass.workers)? {
                let output = prefix.output(pass, hit);
                self.bounded_range = Some(BoundedRange::Sampler(prefix));
                return Ok(Some(output));
            }
            // A failed width or residency proof cannot improve on replay.
            candidate = false;
        }
        let sampler = !self.eager_audition
            && candidate
            && (!terminal || pass.request.end_sample <= sampler::MAX_FRAMES as u64)
            && sampler::eligible(project, sample_rate);
        // At the authored boundary a native origin mix can prove that its
        // requested frames and master lookahead fit within the source horizon.
        // Listening beyond the last placement can still use a bounded mix.
        // It must use the ordinary source horizon and let the graph drain
        // effects from silence, without extending instrument output.
        let terminal_prefix = terminal
            && candidate
            && !sampler
            && ((end == content_end && spill::exact_prefix(project))
                || (audition && usize::try_from(end).is_ok() && self.can_spool_mix(project)))
            && master::native_master(project, true);
        let sampler_only = terminal && !direct && !terminal_prefix;
        if sampler_only && !sampler {
            return Ok(None);
        }
        let selected: Vec<_> = (0..project.tracks.len()).collect();
        if has_unisolated_clap(project, &selected)? {
            return Ok(None);
        }
        let guard = (f64::from(sample_rate) * COLD_WINDOW_GUARD_SECONDS).round() as u64;
        let window_end = end.saturating_add(guard);
        // If the latency guard already reaches the last authored event, a
        // spilled pass can finish the tails once and serve adjacent slices.
        if !direct
            && !sampler
            && !terminal_prefix
            && !audition
            && window_end >= content_end
            && self.can_spool_mix(project)
            && usize::try_from(content_end).ok().is_some_and(|frames| {
                let mut check = self.mix_pcm_budget;
                check.stereo(frames, 2).is_ok()
                    && check
                        .stereo(crate::render_memory::BLOCK_FRAMES, project.tracks.len() + 2)
                        .is_ok()
            })
            && usize::try_from(end).ok().is_some_and(|frames| {
                let mut check = self.mix_pcm_budget;
                check.stereo(frames, project.tracks.len()).is_err()
            })
        {
            return Ok(None);
        }
        if direct && window_end - start > (isize::MAX as usize / size_of::<[f32; 2]>()) as u64 {
            return Err("clip range length exceeds platform size".into());
        }
        let rendered = self.render_selection_scratch(
            project,
            soundfont_path,
            sample_rate,
            plugin_instances,
            ScratchRenderPass {
                timeline: Some(timeline),
                purpose: if direct {
                    ScratchPurpose::DirectClips { start }
                } else if sampler {
                    ScratchPurpose::Sampler {
                        end: pass.request.end_sample,
                    }
                } else {
                    ScratchPurpose::Prefix {
                        audition,
                        start: pass.request.start_sample,
                        end,
                        terminal: terminal_prefix,
                    }
                },
                selected: &selected,
                stems: false,
                window_end: (!sampler_only).then_some(window_end),
                control_only: &[],
                workers: pass.workers,
            },
        );
        let Some((mut scratch, master)) =
            self.cold_full_scratch_result(project, plugin_free, rendered)?
        else {
            return Ok(None);
        };
        if let Some(BoundedRange::Sampler(prefix)) = scratch.bounded_range.take() {
            let output = prefix.output(pass, false);
            self.bounded_range = Some(BoundedRange::Sampler(prefix));
            return Ok(Some(output));
        }
        if sampler_only || u64::from(scratch.master_latency_samples) > guard {
            return Ok(None);
        }
        if direct {
            // Refuse unexpected latency or tails instead of padding real audio.
            if scratch.master_latency_samples != 0
                || (master.len() / 2) as u64 != window_end - start
            {
                return Ok(None);
            }
            #[cfg(test)]
            {
                self.counters.direct_clip_mix_frames += master.len() / 2;
                self.counters.width_probe_frames += scratch.counters.width_probe_frames;
            }
            self.direct_widths = std::mem::take(&mut scratch.direct_widths);
        } else {
            let ambiguous: Vec<_> = selected
                .iter()
                .copied()
                .filter(|&index| !cold_track_width_is_final(&scratch, project, index))
                .collect();
            if !ambiguous.is_empty() {
                if self.eager_audition {
                    log::debug!(
                        "Eager audition refused by source width admission for tracks {ambiguous:?}"
                    );
                    return Ok(None);
                }
                let widths = self.resolve_mono_widths(
                    project,
                    soundfont_path,
                    sample_rate,
                    plugin_instances,
                    &scratch,
                    &ambiguous,
                    pass.workers,
                );
                if self.cold_full_scratch_result(project, plugin_free, widths)? != Some(true) {
                    return Ok(None);
                }
            }
        }
        #[cfg(any(test, feature = "test-support"))]
        {
            self.counters.source_renders += scratch.counters.source_renders;
        }
        let origin = scratch.spilled_window_start.unwrap_or(start);
        if let Some(media) = scratch.ready_foreground_media.take() {
            self.ready_foreground_media = Some(media);
        }
        let output = RangeRenderOutput {
            audio: slice_stereo_range(
                &master,
                pass.request.start_sample.saturating_sub(origin),
                pass.frames,
            ),
            stems: Vec::new(),
            sample_rate,
            frames: pass.frames,
            tracks: selected,
            cache_hit: false,
            window: None,
            audition_start: scratch.audition_plan.as_ref().map(|plan| plan.start),
        };
        // Cache either the full prefix (origin == 0) or a bounded exact-range
        // master slice (origin > 0) so repeated and overlapping requests reuse
        // the rendered audio without repeating the prefix mix.
        if !direct {
            scratch.prefix_width_inputs = None;
            scratch.master_buffer = Some(master);
            self.remember_bounded_prefix(
                project,
                soundfont_path,
                origin..pass.request.end_sample,
                terminal_prefix,
                None,
                scratch,
            );
        }
        Ok(Some(output))
    }

    fn cold_full_scratch_result<T>(
        &self,
        project: &Project,
        plugin_free: bool,
        result: Result<T, ScopedRenderError>,
    ) -> Result<Option<T>, String> {
        match result {
            Ok(rendered) => Ok(Some(rendered)),
            Err(ScopedRenderError::UnprovenPrefix) => Ok(None),
            // The full pass can spill eligible sources and graph blocks.
            Err(ScopedRenderError::PcmBudget(_))
                if plugin_free && (spill::eligible(project) || self.can_spool_mix(project)) =>
            {
                if crate::render_cancel::stopped(self.cancel.as_ref()) {
                    return Err(crate::render_cancel::cancelled());
                }
                if self.eager_audition {
                    log::debug!("Eager audition refused by PCM admission");
                }
                Ok(None)
            }
            Err(error) => Err(error.into()),
        }
    }

    /// Render only `selected` in a fresh cache; `window_end` bounds the program
    /// (a window), `None` keeps the whole program.
    pub(super) fn render_selection_scratch(
        &mut self,
        project: &Project,
        soundfont_path: &Path,
        sample_rate: u32,
        plugin_instances: &mut HashMap<String, ClapInstance>,
        pass: ScratchRenderPass<'_>,
    ) -> Result<(RenderCache, Vec<f32>), ScopedRenderError> {
        let ScratchRenderPass {
            timeline,
            purpose,
            selected,
            stems,
            window_end,
            control_only,
            workers,
            ..
        } = pass;
        let mut scratch = RenderCache::new();
        #[cfg(test)]
        {
            // Isolate the external host boundary in scratch passes too.
            scratch.vst2_tail_probe = self.vst2_tail_probe;
            scratch.vst2_group_renderer = self.vst2_group_renderer;
            scratch.vst2_group_preparer = self.vst2_group_preparer;
        }
        scratch.sample_rate = sample_rate;
        scratch.set_worker_options(workers);
        scratch.cancel = self.cancel.clone();
        scratch.control_only = control_only.to_vec();
        scratch.set_resource_root(self.resource_root.clone());
        scratch.set_pre_roll_seconds(self.pre_roll_seconds)?;
        if matches!(
            purpose,
            ScratchPurpose::StemWindow(_)
                | ScratchPurpose::Sampler { .. }
                | ScratchPurpose::TrackTaps(_)
                | ScratchPurpose::Prefix { terminal: true, .. }
        ) {
            // The parent has already validated the export or print floor.
            scratch.update_minimum_duration(self.minimum_duration_seconds);
        }
        scratch.set_pattern_previews(false);
        scratch.set_post_fx_snapshot_budget(0);
        scratch.mix_pcm_budget = self.mix_pcm_budget;
        scratch.range_origin = self.range_origin;
        scratch.eager_audition = self.eager_audition;
        scratch.eager_media.clone_from(&self.eager_media);
        if matches!(
            purpose,
            ScratchPurpose::Prefix { .. } | ScratchPurpose::DirectClips { .. }
        ) {
            scratch
                .capture_foreground_media
                .clone_from(&self.capture_foreground_media);
        }
        scratch.eager_trims.clone_from(&self.eager_trims);
        // Taps stop before routing. Direct clips publish width separately.
        // Both can transfer source buffers to the graph.
        scratch.consume_source_buffers = matches!(
            purpose,
            ScratchPurpose::DirectClips { .. } | ScratchPurpose::TrackTaps(_)
        );
        if stems {
            // A pre-fader request keeps its tap point on the scratch pass.
            if self.pre_fader_capture() {
                scratch.capture_track_pre_fader();
            } else {
                scratch.capture_stems(true);
            }
        }
        let window = window_end.map(|end| RangeRenderRequest {
            start_sample: match purpose {
                ScratchPurpose::DirectClips { start } => start,
                _ => 0,
            },
            end_sample: end,
            tracks: Some(selected.to_vec()),
            stems,
        });
        let scope = match purpose {
            ScratchPurpose::StemWindow(request) => {
                scratch
                    .track_clip_fingerprints
                    .clone_from(&self.track_clip_fingerprints);
                scratch.configure_stem_window(
                    request,
                    selected,
                    project.tracks.len(),
                    self.range_clock.is_some(),
                )?;
                if selected.len() == project.tracks.len() {
                    RenderScope::Full
                } else {
                    RenderScope::Tracks(selected)
                }
            }
            ScratchPurpose::TrackTaps(taps) => RenderScope::TrackTaps(taps),
            ScratchPurpose::TrackWidths { reference, inputs } => {
                if window.is_some() {
                    return Err("track-width pass cannot be a truncated window".into());
                }
                scratch.width_reference = Some(WidthReference::new(reference, inputs, selected));
                RenderScope::TrackWidths(selected)
            }
            ScratchPurpose::Sampler { end } => RenderScope::SamplerWindow(window.as_ref(), end),
            ScratchPurpose::DirectClips { .. } => RenderScope::DirectClips(
                window.as_ref().expect("direct clips require a window"),
                &self.direct_widths,
            ),
            ScratchPurpose::Prefix {
                audition,
                start,
                end,
                terminal,
            } => {
                // Retain the full 0..end stereo prefix whenever it fits in the
                // bounded master cache so earlier, repeated, and overlapping
                // requests are instant hits. A terminal audition is still
                // a partial render even if it includes the last authored note.
                let retain_start = if !self.eager_audition
                    && usize::try_from(end).ok().is_some_and(|frames| {
                        let mut check = self.mix_pcm_budget;
                        frames
                            .checked_mul(2 * size_of::<f32>())
                            .is_some_and(|bytes| bytes <= bounded::PREFIX_MASTER_BUDGET)
                            && check.stereo(frames, 1).is_ok()
                            && check
                                .stereo(crate::render_memory::BLOCK_FRAMES, selected.len() + 2)
                                .is_ok()
                    }) {
                    0
                } else {
                    start
                };
                if let (Ok(win_start), Ok(win_end)) =
                    (usize::try_from(retain_start), usize::try_from(end))
                {
                    scratch.spill_retain_window = Some(win_start..win_end);
                }
                RenderScope::Prefix {
                    audition: audition.then_some(start),
                    window: window
                        .as_ref()
                        .expect("a full mix prefix has a bounded window"),
                    end,
                    terminal,
                }
            }
            ScratchPurpose::Audio => match &window {
                Some(request) => RenderScope::Window(request),
                None => RenderScope::Tracks(selected),
            },
        };
        scratch.progress = self.progress.take();
        let rendered = scratch.render_scoped(
            project,
            soundfont_path,
            sample_rate,
            plugin_instances,
            RenderPass {
                timeline,
                scope,
                target: RenderTarget::Scratch,
                workers,
            },
        );
        // The callback belongs to the caller even when preparation or
        // cancellation refuses the scratch pass.
        self.progress = scratch.progress.take();
        let master = match rendered {
            Ok(master) => master,
            // An empty project is a valid silent range, not a render error.
            Err(ScopedRenderError::Empty) => Vec::new(),
            Err(error) => {
                #[cfg(any(test, feature = "test-support"))]
                {
                    self.counters.source_renders += scratch.counters.source_renders;
                }
                return Err(error);
            }
        };
        Ok((scratch, master))
    }
}

/// Keep the full horizon for tails and non-isolated plug-ins. A pre-fader
/// tap can stop here. A routed mix also has to prove its pan law.
pub(super) fn guarded_window_end(
    project: &Project,
    sample_rate: u32,
    selected: &[usize],
    end: u64,
) -> Result<Option<u64>, String> {
    let guard = (f64::from(sample_rate) * COLD_WINDOW_GUARD_SECONDS).round() as u64;
    Ok(
        (end < authored_content_end_sample(project, sample_rate, end)?
            && !has_unisolated_clap(project, selected)?)
        .then(|| end.saturating_add(guard)),
    )
}

/// Reuse the project clock's metadata horizon without sizing a prefix from a
/// possibly distant request offset. Requests in source/effect tails use the
/// full selected program so no tail is replaced by assumed silence.
fn authored_content_end_sample(
    project: &Project,
    sample_rate: u32,
    requested_end: u64,
) -> Result<u64, String> {
    let clock = oc_dsl::timing::ProjectClock::new(&project.properties)?;
    // A score made entirely of absolute notes can have either no phrase
    // ranges or ranges that include long final rests. A later onset proves
    // a prefix is inside the source program in both cases. Leave gates,
    // releases, silence and padding to the full-render horizon owner.
    let absolute = project.sections.is_empty()
        && project.patterns.is_empty()
        && project.tracks.iter().all(|track| {
            track.performance.is_none()
                && track.clips.is_empty()
                && track.patterns.is_empty()
                && track.inline_patterns.is_empty()
                && track.phrases.iter().all(|phrase| {
                    phrase
                        .time_range
                        .as_ref()
                        .is_none_or(|range| clock.quarter_notes_at(&range.start) == Ok(0.0))
                        && phrase
                            .events
                            .iter()
                            .all(|event| event.explicit_position && event.position.is_none())
                })
        });
    if absolute {
        let onset = project
            .tracks
            .iter()
            .flat_map(|track| &track.phrases)
            .flat_map(|phrase| &phrase.events)
            .filter(|event| !event.muted && !event.modifiers.iter().any(|(key, _)| key == "rest"))
            .map(|event| event.start_beat)
            .fold(0.0, f64::max);
        let sample = clock.sample_at_quarter(onset, sample_rate)?;
        if requested_end < sample {
            return Ok(sample);
        }
    }
    // A held final note can extend far beyond its onset. Retain the
    // arrangement owner's original horizon for that case.
    clock.sample_at_quarter(
        oc_dsl::arrangement::content_end_quarter(project)?,
        sample_rate,
    )
}

/// A track is silent for these purposes when its pre-FX buffer never leaves 0.
fn is_silent(buffer: &[f32]) -> bool {
    buffer.iter().all(|sample| *sample == 0.0)
}

/// Cold windows render a guard past the window end so the master chain's
/// latency cannot pull future source into the window.
const COLD_WINDOW_GUARD_SECONDS: f64 = 1.0;
pub(super) const EAGER_HISTORY_SECONDS: u64 = 12;

/// The compact SoundFont worker can measure the remaining dry lane without
/// retaining the suffix PCM. Charge its additional replay during admission.
pub(super) fn eager_soundfont_suffix_frames(rate: u32) -> u64 {
    u64::from(rate) * 18
}

#[cfg(test)]
mod worker_snapshot_tests {
    use super::*;

    #[test]
    fn cold_subset_preserves_graph_indices_without_allocating_unselected_timelines() {
        let mut project = oc_dsl::parse(
            r#"@project
  tempo: 120
@preset tone
  source: builtin
  plugin: "builtin.test_tone"
@track lead | preset: tone, instrument: synth/lead_square
  @phrase body [1:1 - 2:1]
    C4 q
"#,
        )
        .unwrap();
        let mut cache = RenderCache::new();
        let mut plugins = HashMap::new();
        let font = Path::new("");
        let full = cache
            .render_full(&project, font, 8000, &mut plugins)
            .unwrap();
        let lead = project.tracks[0].clone();
        for i in 1..24 {
            let mut copy = lead.clone();
            copy.name = format!("pad{i}");
            project.tracks.push(copy);
        }
        // Too small for dense timelines even at the early window.
        cache.mix_pcm_budget = crate::render_memory::PcmBudget::with_limit(1024 * 1024);
        for window_end in [Some(8000), None] {
            let (scratch, audio) = cache
                .render_selection_scratch(
                    &project,
                    font,
                    8000,
                    &mut plugins,
                    ScratchRenderPass {
                        timeline: None,
                        purpose: ScratchPurpose::Audio,
                        selected: &[23],
                        stems: false,
                        window_end,
                        control_only: &[],
                        workers: Default::default(),
                    },
                )
                .unwrap();
            assert_eq!(&audio[..8000], &full[..8000]);
            assert!(audio.iter().any(|value| *value != 0.0));
            assert!(
                scratch.track_buffers[..23]
                    .iter()
                    .all(|slot| slot.as_ref().is_some_and(Vec::is_empty))
            );
        }
    }

    #[test]
    fn scratch_pass_retains_request_workers_and_cancellation() {
        let project = oc_dsl::parse(
            r#"@project
  tempo: 120
@preset tone
  source: builtin
  plugin: "builtin.test_tone"
@track lead | preset: tone, instrument: synth/lead_square
  @phrase body [1:1 - 2:1]
    C4 q
"#,
        )
        .unwrap();
        let inherited = crate::render_parallel::RenderWorkerOptions::from_pin(Some("1"), || 8);
        let requested = crate::render_parallel::RenderWorkerOptions::from_pin(Some("3"), || 8);
        let mut cache = RenderCache::new();
        cache.set_worker_options(inherited);
        for window_end in [Some(2400), None] {
            let (scratch, audio) = cache
                .render_selection_scratch(
                    &project,
                    Path::new(""),
                    12_000,
                    &mut HashMap::new(),
                    ScratchRenderPass {
                        timeline: None,
                        purpose: ScratchPurpose::Audio,
                        selected: &[0],
                        stems: false,
                        window_end,
                        control_only: &[],
                        workers: requested,
                    },
                )
                .unwrap();
            assert!(scratch.master_buffer().is_none());
            assert_eq!(scratch.worker_options, Some(requested));
            assert_eq!(cache.worker_options, Some(inherited));
            assert!(audio.iter().any(|sample| *sample != 0.0));
        }
        let token = crate::render_cancel::CancelToken::new();
        token.cancel();
        cache.set_cancel_token(token);
        let result = cache.render_selection_scratch(
            &project,
            Path::new(""),
            12_000,
            &mut HashMap::new(),
            ScratchRenderPass {
                timeline: None,
                purpose: ScratchPurpose::Audio,
                selected: &[0],
                stems: false,
                window_end: Some(2400),
                control_only: &[],
                workers: requested,
            },
        );
        assert!(matches!(result, Err(ScopedRenderError::Cancelled)));
    }

    #[test]
    fn sparse_prefix_keeps_active_sends_and_idle_branch_latency() {
        let source = r#"@project
  tempo: 120
@preset tone | source: builtin, plugin: "builtin.test_tone"
  params: {frequency: 200, amplitude: 0.25}
@bus active
  routes: [sum]
  effects:
    - chorus: rate=0.4, depth=3, mix=30%
@bus later
  routes: [sum]
  effects:
    - saturator: drive=10%, mix=30%
    - delay: time_l=50ms, time_r=80ms, feedback=25%, mix=20%
@bus sum
  routes: [master]
  effects:
    - phaser: rate=0.2, depth=50%, mix=25%
@clip early
  - i | preset: tone, routes: [active]
    @0q C4 q

@clip late
  - i | preset: tone, routes: [later]
    @0q F4 q

@track notes
  clip: early [0q - 4q]
  clip: late [8q - 12q]
"#;
        let moving = r#"@master
  effects:
    - multiband: phase_mode=linear, crossover_1=160Hz
@clip sweep | automation: master.fx1.crossover_1
  @0 160Hz
  @2 380Hz
@track control
  clip: sweep [0 - 2]
"#;
        for extra in ["", moving] {
            let score = oc_dsl::authored::parse(&format!("{source}{extra}"))
                .unwrap()
                .lower()
                .unwrap();
            assert!(spill::exact_prefix(&score));
            assert_eq!(spill::eligible(&score), extra.is_empty());
            check_origin_prefix(&score);
        }
    }

    fn check_origin_prefix(score: &Project) {
        let rate = 8_000;
        let workers = |n| crate::render_parallel::RenderWorkerOptions::from_pin(Some(n), || 4);
        let mut reference = RenderCache::new();
        reference.set_worker_options(workers("1"));
        let mut plugins = HashMap::new();
        let font = Path::new("");
        let full = reference
            .render_full(score, font, rate, &mut plugins)
            .unwrap();
        let selected: Vec<_> = (0..score.tracks.len()).collect();
        let (prefix, master) = RenderCache::new()
            .render_selection_scratch(
                score,
                font,
                rate,
                &mut plugins,
                ScratchRenderPass {
                    timeline: None,
                    purpose: ScratchPurpose::Prefix {
                        audition: false,
                        start: 0,
                        end: 8_000,
                        terminal: false,
                    },
                    selected: &selected,
                    stems: false,
                    window_end: Some(16_000),
                    control_only: &[],
                    workers: workers("4"),
                },
            )
            .unwrap();
        assert!(prefix.track_buffers.iter().flatten().any(Vec::is_empty));
        assert!(master[..16_000].iter().any(|&sample| sample != 0.0));
        assert!(full[64_000..].iter().any(|&sample| sample != 0.0));
        assert!(
            master[..16_000]
                .iter()
                .zip(&full)
                .all(|(a, b)| a.to_bits() == b.to_bits())
        );
    }

    fn four_tone_tracks(phrase: &str) -> Project {
        let mut score = String::from(
            "@project\n  tempo: 120\n@preset tone | source: builtin, plugin: \"builtin.test_tone\"\n",
        );
        for track in 0..4 {
            score.push_str(&format!(
                "@track tone{track} | preset: tone, instrument: synth/lead\n{phrase}"
            ));
        }
        oc_dsl::parse(&score).unwrap()
    }

    #[test]
    fn cold_scratch_reuses_the_resolved_timeline() {
        let project = oc_dsl::parse(
            "@project\n@preset tone | source: builtin, plugin: \"builtin.test_tone\"\n@preset child\n  extends: tone\n@track t | preset: child, instrument: synth/lead\n  @phrase early [1:1 - 2:1]\n    C4 w\n",
        )
        .unwrap();
        let timeline = render_timeline(&project).unwrap();
        let render = |timeline| {
            let work = oc_dsl::probe::Scope::new();
            let (_, pcm) = RenderCache::new()
                .render_selection_scratch(
                    &project,
                    Path::new(""),
                    8000,
                    &mut HashMap::new(),
                    ScratchRenderPass {
                        timeline,
                        purpose: ScratchPurpose::Audio,
                        selected: &[0],
                        stems: false,
                        window_end: Some(8000),
                        control_only: &[],
                        workers: crate::render_parallel::RenderWorkerOptions::from_pin(
                            Some("1"),
                            || 1,
                        ),
                    },
                )
                .unwrap();
            (pcm, work.work(oc_dsl::probe::Stage::PresetResolution))
        };
        let (unprepared, unprepared_passes) = render(None);
        let (prepared, prepared_passes) = render(Some(timeline.as_ref()));
        assert!(prepared.iter().any(|sample| *sample != 0.0));
        assert!(
            prepared
                .iter()
                .map(|v| v.to_bits())
                .eq(unprepared.iter().map(|v| v.to_bits()))
        );
        if oc_dsl::probe::ENABLED {
            assert_eq!(unprepared_passes, prepared_passes + 1);
        }
    }

    #[test]
    fn a_cold_full_range_can_slice_the_mix_spill() {
        let project = four_tone_tracks(
            "  @phrase part [1:1 - 5:1]\n    C4 w\n    D4 w\n    E4 w\n    F4 w\n",
        );
        let soundfont = Path::new("");
        let rate = 8_000;
        let mut plugins = HashMap::new();
        let workers = crate::render_parallel::RenderWorkerOptions::from_pin(Some("1"), || 1);
        let mut reference = RenderCache::new();
        reference.set_worker_options(workers);
        let full = reference
            .render_full(&project, soundfont, rate, &mut plugins)
            .unwrap();

        let mut cache = RenderCache::new();
        cache.set_worker_options(workers);
        cache.mix_pcm_budget = crate::render_memory::PcmBudget::with_limit(1200 * 1024);
        let request = RangeRenderRequest {
            start_sample: 500,
            end_sample: 16_000,
            tracks: None,
            stems: false,
        };
        let output = cache
            .render_range(&project, soundfont, rate, &mut plugins, request)
            .unwrap();
        assert_eq!(output.audio, full[1_000..32_000]);
        assert!(output.audio.iter().any(|sample| *sample != 0.0));
        assert!(cache.is_dirty());
        assert!(cache.master_buffer().is_none());
    }

    #[test]
    fn a_cold_full_range_can_spill_when_the_width_witness_exceeds_its_budget() {
        let mut project = four_tone_tracks(
            "  @phrase early [1:1 - 2:1]\n    C4 w\n  @phrase late [10:1 - 11:1]\n    E4 w\n",
        );
        let mut insert =
            oc_dsl::parse("@project\n@preset x\n  effects:\n    - chorus: mix=0%\n").unwrap();
        project.presets[0]
            .effects
            .append(&mut insert.presets[0].effects);
        assert!(spill::eligible(&project));
        let soundfont = Path::new("");
        let rate = 8_000;
        let mut plugins = HashMap::new();
        let workers = crate::render_parallel::RenderWorkerOptions::from_pin(Some("1"), || 1);
        let mut reference = RenderCache::new();
        reference.set_worker_options(workers);
        let full = reference
            .render_full(&project, soundfont, rate, &mut plugins)
            .unwrap();

        let mut cache = RenderCache::new();
        cache.set_worker_options(workers);
        cache.mix_pcm_budget = crate::render_memory::PcmBudget::with_limit(3 * 1024 * 1024);
        let request = RangeRenderRequest {
            start_sample: 500,
            end_sample: 4_000,
            tracks: None,
            stems: false,
        };
        let selected = [0, 1, 2, 3];
        let (prefix, _) = cache
            .render_selection_scratch(
                &project,
                soundfont,
                rate,
                &mut plugins,
                ScratchRenderPass {
                    timeline: None,
                    purpose: ScratchPurpose::Audio,
                    selected: &selected,
                    stems: false,
                    window_end: Some(12_000),
                    control_only: &[],
                    workers,
                },
            )
            .unwrap();
        for index in selected {
            assert!(!cold_track_width_is_final(&prefix, &project, index));
        }
        assert!(matches!(
            cache.resolve_mono_widths(
                &project,
                soundfont,
                rate,
                &mut plugins,
                &prefix,
                &selected,
                workers,
            ),
            Err(ScopedRenderError::PcmBudget(_))
        ));
        drop(prefix);
        let output = cache
            .render_range(&project, soundfont, rate, &mut plugins, request)
            .unwrap();
        assert_eq!(output.audio, full[1_000..8_000]);
        assert!(output.audio.iter().any(|sample| *sample != 0.0));
        assert!(cache.master_buffer().is_none());
    }

    #[test]
    fn a_cold_full_range_releases_oversized_source_preparation_to_the_full_pass() {
        let mut score = String::from(
            "@project\n  tempo: 120\n@kit drums\n  pad kick | note: C2\n  pad snare | note: D2, pan: 50%\n",
        );
        for track in 0..4 {
            score.push_str(&format!(
                "@track drums{track} | instrument: drumkit, preset: drums\n  @phrase early [1:1 - 2:1]\n    C2 w\n  @phrase late [271:1 - 272:1]\n    D2 w\n",
            ));
        }
        // The centre kick alone cannot prove the width once the panned snare plays.
        let project = oc_dsl::parse(&score).unwrap();
        let sample_rate = 48_000;
        let frames = 500 * sample_rate;
        let request = RangeRenderRequest {
            start_sample: 0,
            end_sample: u64::from(frames),
            tracks: None,
            stems: false,
        };
        let mut cache = RenderCache::new();
        let workers = crate::render_parallel::RenderWorkerOptions::default();
        let selected: Vec<_> = (0..project.tracks.len()).collect();
        let scratch = cache.render_selection_scratch(
            &project,
            Path::new(""),
            sample_rate,
            &mut HashMap::new(),
            ScratchRenderPass {
                timeline: None,
                purpose: ScratchPurpose::Audio,
                selected: &selected,
                stems: false,
                window_end: Some(u64::from(frames + sample_rate)),
                control_only: &[],
                workers,
            },
        );
        assert!(matches!(scratch, Err(ScopedRenderError::PcmBudget(_))));

        let prefix = cache.try_cold_full_window(
            &project,
            &project,
            Path::new(""),
            sample_rate,
            &mut HashMap::new(),
            RangeRenderPass {
                audition: false,
                request: &request,
                frames: frames as usize,
                workers,
            },
        );
        assert!(matches!(prefix, Ok(None)));
        assert!(cache.master_buffer().is_none());
    }

    #[test]
    fn late_window_on_mixed_audio_clip_sidechain_project_spills_and_matches_full_export() {
        let dir = tempfile::tempdir().unwrap();
        let wav_path = dir.path().join("bed.wav");
        let rate = 8_000u32;
        let wav_samples: Vec<f32> = (0..(rate as usize * 3))
            .flat_map(|i| {
                let t = i as f32 / rate as f32;
                let l = (t * 220.0 * std::f32::consts::TAU).sin() * 0.25;
                let r = (t * 223.0 * std::f32::consts::TAU).sin() * 0.20;
                [l, r]
            })
            .collect();
        crate::wav::write_stereo_f32_wav(&wav_path, &wav_samples, rate).unwrap();

        let source = r#"@project
  tempo: 120
@preset synth | source: builtin, plugin: "builtin.open_synth"
  params: {osc.a.waveform: 0, osc.a.unison: 1, osc.a.detune: 0, osc.a.level: 1, osc.b.level: 0, osc.c.level: 0, amp.attack: 0.005s, amp.sustain: 1, amp.release: 0.05s, filter.cutoff: 5000Hz, output.loudness_trim_db: 0}
@bus sum
  effects:
    - duck | compression: threshold=-36dB, ratio=8:1, attack=0.5ms, release=120ms, knee=0dB, makeup=0dB, mix=100%
    - tail | reverb: mix=35%, decay=0.8s
@clip melody
  - v | preset: synth, routes: [sum]
    @0 A4 w
    @4 A4 w
    @8 A4 w

@clip pump
  - k | preset: synth, routes: [bus(sum).fx(duck).sidechain1: 100%]
    @0 D3 q
    @1 rest q
    @2 D3 q
    @3 rest q
    @4 D3 q
    @5 rest q
    @6 D3 q
    @7 rest q
    @8 D3 q
    @9 rest q
    @10 D3 q
    @11 rest q

@clip loop | sample: "bed.wav", routes: [sum]

@track lead
  clip: melody [0 - 12]
@track key
  clip: pump [0 - 12]
@track bed
  clip: loop [0 - 6]
"#;
        let authored = oc_dsl::authored::parse(source).unwrap();
        let project = authored.lower().unwrap();
        assert!(!spill::eligible(&project));
        assert!(!project.audio_clips().is_empty());

        let soundfont = Path::new("unused.sf2");
        let mut plugins = HashMap::new();
        let workers = crate::render_parallel::RenderWorkerOptions::from_pin(Some("1"), || 1);

        let mut reference = RenderCache::new();
        reference.set_resource_root(Some(dir.path().to_path_buf()));
        reference.set_worker_options(workers);
        let full = reference
            .render_full(&project, soundfont, rate, &mut plugins)
            .unwrap();

        // Force mix-stage spill on the cold late window while keeping the
        // budget large enough for block-streamed graph scratch + window output.
        let mut cache = RenderCache::new();
        cache.set_resource_root(Some(dir.path().to_path_buf()));
        cache.set_worker_options(workers);
        assert!(cache.can_spool_mix(&project));
        cache.mix_pcm_budget = crate::render_memory::PcmBudget::with_limit(2 * 1024 * 1024);

        let start = u64::from(rate) * 2;
        let end = u64::from(rate) * 3;
        let output = cache
            .render_range(
                &project,
                soundfont,
                rate,
                &mut plugins,
                RangeRenderRequest {
                    start_sample: start,
                    end_sample: end,
                    tracks: None,
                    stems: false,
                },
            )
            .unwrap();
        let expected = slice_stereo_range(&full, start, (end - start) as usize);
        assert_eq!(output.audio.len(), expected.len());
        assert!(output.audio.iter().any(|&s| s.abs() > 1e-4));
        let max_diff = output
            .audio
            .iter()
            .zip(&expected)
            .map(|(a, b)| (a - b).abs())
            .fold(0.0f32, f32::max);
        assert!(
            max_diff <= 1e-6,
            "late spilled window diverged from full export: max_diff={max_diff}"
        );
        // A partial prefix must not publish as the full master buffer, while
        // retaining its bounded master prefix so repeated and overlapping
        // auditions hit the cache without re-rendering.
        assert!(cache.master_buffer().is_none());
        assert!(cache.has_bounded_range());
        let repeat = cache
            .render_range(
                &project,
                soundfont,
                rate,
                &mut plugins,
                RangeRenderRequest {
                    start_sample: start,
                    end_sample: end,
                    tracks: None,
                    stems: false,
                },
            )
            .unwrap();
        assert!(repeat.cache_hit);
        assert_eq!(repeat.audio, output.audio);

        // Extending past the cached prefix misses cleanly and still matches full export.
        let later_end = u64::from(rate) * 4;
        let extended = cache
            .render_range(
                &project,
                soundfont,
                rate,
                &mut plugins,
                RangeRenderRequest {
                    start_sample: start,
                    end_sample: later_end,
                    tracks: None,
                    stems: false,
                },
            )
            .unwrap();
        assert!(!extended.cache_hit);
        assert_eq!(
            extended.audio,
            slice_stereo_range(&full, start, (later_end - start) as usize)
        );

        // Admission budget stays intact: an impossibly small budget still fails cleanly.
        let mut tiny = RenderCache::new();
        tiny.set_resource_root(Some(dir.path().to_path_buf()));
        tiny.set_worker_options(workers);
        tiny.mix_pcm_budget = crate::render_memory::PcmBudget::with_limit(1024);
        let err = tiny
            .render_range(
                &project,
                soundfont,
                rate,
                &mut plugins,
                RangeRenderRequest {
                    start_sample: start,
                    end_sample: end,
                    tracks: None,
                    stems: false,
                },
            )
            .unwrap_err();
        assert!(
            err.contains("PCM buffer budget"),
            "expected PCM budget refusal, got: {err}"
        );
    }

    #[test]
    fn crossing_halfway_keeps_a_proven_source_on_the_prefix_path() {
        let mut project = four_tone_tracks(
            "  @phrase body [1:1 - 5:1]\n    C4 w\n    D4 w\n    E4 w\n    F4 w\n",
        );
        project.presets[0].plugin = Some(oc_synth::synth::PLUGIN_ID.into());
        let mut cache = RenderCache::new();
        cache.mix_pcm_budget = crate::render_memory::PcmBudget::with_limit(1_000_000);
        let request = RangeRenderRequest {
            start_sample: 33_000,
            end_sample: 35_000,
            tracks: None,
            stems: false,
        };
        let rate = 8000;
        let soundfont = Path::new("unused.sf2");
        let mut plugins = HashMap::new();
        let full = RenderCache::new()
            .render_full(&project, soundfont, rate, &mut plugins)
            .unwrap();
        for repeated in [false, true] {
            let prefix = cache
                .render_range(&project, soundfont, rate, &mut plugins, request.clone())
                .unwrap();
            assert_eq!(prefix.cache_hit, repeated);
            assert_eq!(prefix.audio, slice_stereo_range(&full, 33_000, 2000));
            assert!(cache.has_bounded_range());
            assert!(cache.master_buffer().is_none());
            assert_eq!(cache.render_counters().instrument_tail_passes, 0);
        }
    }

    #[test]
    fn spilled_late_audition_builds_master_once_and_serves_adjacent_requests_from_cache() {
        use std::sync::{Arc, Mutex};
        let mut src = String::from(
            "@project \"Late spilled master reuse\"\n  tempo: 120\n\
             @preset tone | source: builtin, plugin: \"builtin.test_tone\"\n  params: {frequency: 220, amplitude: 0.02}\n\
             @master\n  effects:\n    - reverb: decay=0.4s, mix=20%\n",
        );
        for i in 0..20 {
            src.push_str(&format!(
                "@clip c{i}\n  - v | preset: tone\n    @0 C4 w\n    @4 E4 w\n@track t{i}\n  clip: c{i} [0 - 8]\n"
            ));
        }
        let project = oc_dsl::authored::parse(&src).unwrap().lower().unwrap();
        let rate = 8_000u32;
        let soundfont = Path::new("unused.sf2");
        let mut plugins = HashMap::new();
        let workers = crate::render_parallel::RenderWorkerOptions::from_pin(Some("1"), || 1);

        let mut reference = RenderCache::new();
        reference.set_worker_options(workers);
        let full = reference
            .render_full(&project, soundfont, rate, &mut plugins)
            .unwrap();

        // 20 tracks * 25_600 frames * 8 bytes = 4.096 MB > 2.5 MB budget,
        // while the 4s full stereo master (32_000 * 8 = 256 KB) plus spilled
        // block scratch (21 * 8192 * 8 = 1.38 MB) fits cleanly.
        let mut cache = RenderCache::new();
        cache.set_worker_options(workers);
        cache.mix_pcm_budget = crate::render_memory::PcmBudget::with_limit(2_500_000);
        let mix_passes = Arc::new(Mutex::new(0usize));
        let counter = Arc::clone(&mix_passes);
        cache.set_progress(Box::new(move |event| {
            if event.stage == crate::render_cancel::RenderStage::Mixing && event.fraction == 0.0 {
                *counter.lock().unwrap() += 1;
            }
        }));

        // At 3.2 seconds the guard already reaches the end of the song.
        let first = cache
            .render_range(
                &project,
                soundfont,
                rate,
                &mut plugins,
                RangeRenderRequest {
                    start_sample: 24_000,
                    end_sample: 25_600,
                    tracks: None,
                    stems: false,
                },
            )
            .unwrap();
        assert!(!first.cache_hit);
        assert_eq!(first.audio, slice_stereo_range(&full, 24_000, 1_600));
        assert!(
            cache.master_only() || cache.has_bounded_range(),
            "spilled full master should be retained for subsequent auditions"
        );
        assert_eq!(*mix_passes.lock().unwrap(), 1);

        assert!(cache.retains_range_audio());
        let prepared = cache.render_counters().instrument_tail_passes;
        assert!(prepared > 0);
        // Adjacent extended audition (3.0s..4.0s) hits the cached master with zero re-renders.
        let extended = cache
            .render_range(
                &project,
                soundfont,
                rate,
                &mut plugins,
                RangeRenderRequest {
                    start_sample: 24_000,
                    end_sample: 32_000,
                    tracks: None,
                    stems: false,
                },
            )
            .unwrap();
        assert!(extended.cache_hit);
        assert_eq!(extended.audio, slice_stereo_range(&full, 24_000, 8_000));
        assert_eq!(cache.render_counters().instrument_tail_passes, prepared);
        assert_eq!(*mix_passes.lock().unwrap(), 1);
    }
}
