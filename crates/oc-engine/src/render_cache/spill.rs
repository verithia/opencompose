//! Run bounded graph blocks over either resident post-insert PCM or a source spool.

use super::*;
use crate::clip_pcm::{ClipPcm, PcmBuilder, ScratchDisk};
use crate::render_cancel::{self, RenderStage};
use crate::render_memory::{BLOCK_FRAMES, PcmBudget};
use crate::render_parallel::RenderWorkerOptions;
use oc_dsl::ast::{Effect, EffectType};
use std::ops::Range;
use std::sync::{Arc, OnceLock};

pub(super) mod batches;
mod program;
mod repeats;
pub(super) use program::{DryHistory, DryWindow, Inputs, Program};
#[cfg(test)]
mod hosted_tests;

const SPOOL_WRITE_FRAMES: usize = 1 << 17;
const DISK_BYTES: u64 = 16 * 1024 * 1024 * 1024;
const EAGER_KIT_VOICE_SECONDS: usize = 240;
const EAGER_CLIP_SECONDS: u64 = 256;

pub(crate) fn disk_pool() -> &'static ScratchDisk {
    static DISK: OnceLock<ScratchDisk> = OnceLock::new();
    DISK.get_or_init(|| ScratchDisk::for_pool(DISK_BYTES, "render"))
}

pub(super) struct PreparedMix {
    graph: AudioGraph,
    repeats: repeats::Repeats,
}

impl PreparedMix {
    pub(super) fn new(
        program: &mut Program<'_>,
        project: &Project,
        graph: AudioGraph,
        frames: usize,
        demand: Option<&[Range<u64>]>,
        cancel: Option<&render_cancel::CancelToken>,
    ) -> Result<Self, String> {
        let mut repeats = repeats::plan(program, project, &graph, frames, demand, cancel)?;
        program.source_windows = repeats.windows.take();
        Ok(Self { graph, repeats })
    }

    pub(super) fn restrict_copies(&mut self, window: &stem_window::StemWindow) {
        for (owner, copies) in self.repeats.copies.iter_mut().enumerate() {
            copies.retain(|&(dest, _)| {
                let keep = window.includes(owner) && window.includes(dest);
                self.repeats.borrowed[dest] = keep;
                keep
            });
        }
    }

    pub(super) fn borrows_pcm(&self, track: usize) -> bool {
        self.repeats.borrowed[track]
    }

    pub(super) fn admits_eager_sources(
        &self,
        project: &Project,
        program: &Program<'_>,
        rate: u32,
        frames: u64,
        requested_frames: u64,
    ) -> bool {
        let sf_suffix = window::eager_soundfont_suffix_frames(rate);
        let rate = u64::from(rate);
        let max_sequential = rate * window::EAGER_HISTORY_SECONDS;
        let mut replay_budget = max_sequential * 64;
        for (lane, &track) in program.targets.iter().enumerate() {
            if self.borrows_pcm(track)
                || is_direct_audio_clip_track(&project.tracks[track])
                || (program.single_lane(track).is_some()
                    && is_direct_drumkit_track(project, &project.tracks[track]))
            {
                continue;
            }
            let replay = match program.window(lane) {
                Some(window) if matches!(&window.history, DryHistory::SoundFont(_)) => {
                    // The SF player skips silence until the first attack. Its
                    // optional complete-width witness uses the same extra
                    // replay ceiling as the player admission.
                    let events = program.lane(lane);
                    let first = events.iter().find_map(|event| {
                        matches!(event.event, MidiMessage::NoteOn { velocity: 1.., .. })
                            .then_some(event.time_samples)
                    });
                    let end = events
                        .last()
                        .map_or(0, |last| last.time_samples)
                        .saturating_add(rate * 2)
                        .min(frames.saturating_add(sf_suffix));
                    end.saturating_sub(first.unwrap_or(end))
                }
                Some(window) if window.range.is_empty() || window.recoverable() => 0,
                Some(window) if matches!(&window.history, DryHistory::SequentialNotes { .. }) => {
                    let DryHistory::SequentialNotes { first_note } = window.history else {
                        unreachable!("matched sequential native notes");
                    };
                    // Absolute placement time includes the leading silence
                    // that the synth advances in idle blocks. Charge the
                    // active replay and reserve a fraction of the clock span.
                    (window.range.end as u64)
                        .saturating_sub(first_note)
                        .saturating_add(first_note.div_ceil(64))
                }
                window => {
                    let replay = window.map_or(frames, |window| window.range.end as u64);
                    // The per-source ceiling limits reconstruction before the
                    // requested output. Charge both to the aggregate budget.
                    let history = replay.saturating_sub(requested_frames);
                    if history > max_sequential {
                        log::debug!(
                            "Eager audition refused by sequential source replay limit for track {track}, lane {lane} ({history} > {max_sequential} history frames)"
                        );
                        return false;
                    }
                    replay
                }
            };
            let Some(remaining) = replay_budget.checked_sub(replay) else {
                log::debug!(
                    "Eager audition refused by aggregate source replay limit for track {track}, lane {lane}"
                );
                return false;
            };
            replay_budget = remaining;
        }
        true
    }
}

pub(super) struct Plan<'a> {
    pub(super) mix: Option<PreparedMix>,
    pub(super) program: Program<'a>,
    pub(super) frames: u64,
    pub(super) batches: Vec<Vec<usize>>,
    pub(super) plugins: &'a mut HashMap<String, ClapInstance>,
    pub(super) workers: RenderWorkerOptions,
}

/// Static, zero-preserving mixer inserts with partition-invariant processing.
/// A fresh origin mix can skip permanently unfed buses. Reached buses
/// process every block to drain tails. Track gain precedes width measurement.
pub(super) fn eligible(project: &Project) -> bool {
    mixer_supports(project, MixScope::Sparse)
}

/// At the origin the entire mixer runs from its initial state. The prepared
/// graph owns latency, including any reservation for automation. We can trim
/// source lookahead without promising that arbitrary spans can be skipped.
pub(super) fn exact_prefix(project: &Project) -> bool {
    mixer_supports(project, MixScope::Origin)
}

#[derive(Clone, Copy, PartialEq)]
enum MixScope {
    Sparse,
    Origin,
}

pub(super) fn native_sources(project: &Project) -> bool {
    project.presets.iter().all(|preset| {
        matches!(
            preset.source.as_deref(),
            None | Some("builtin" | "soundfont" | "sample")
        ) && !is_sfizz_sample_preset(preset)
    })
}

fn mixer_supports(project: &Project, scope: MixScope) -> bool {
    let fixed_tempo = project.properties.tempo_map.is_empty();
    let spill_effect = |effect: &Effect| {
        partition_invariant(effect, fixed_tempo)
            || (effect.sidechain_source.is_none()
                && (effect.effect_type == EffectType::StereoMatrix
                    || (scope == MixScope::Origin && effect.effect_type == EffectType::Multiband)))
    };
    independent_tracks(project)
        && native_sources(project)
        && project.buses.iter().all(|bus| {
            bus.effects.iter().all(spill_effect)
                && bus.input_routes.is_empty()
                && (scope == MixScope::Origin || bus.automation.is_empty())
        })
        && project.master.iter().all(|master| {
            master.effects.iter().all(spill_effect)
                && master.input_routes.is_empty()
                && (scope == MixScope::Origin || master.automation.is_empty())
        })
}

pub(super) fn partition_invariant(effect: &Effect, fixed_tempo: bool) -> bool {
    effect.sidechain_source.is_none()
        && match effect.effect_type {
            EffectType::Gain
            | EffectType::Eq
            | EffectType::DynamicEq
            | EffectType::Compression
            | EffectType::Chorus
            | EffectType::Phaser
            | EffectType::Reverb
            | EffectType::Saturator
            | EffectType::Limiter => true,
            // A tempo-synced delay chooses its tap lengths per call.
            EffectType::Delay => fixed_tempo,
            _ => false,
        }
}

fn admit_blocks(
    layout: &MixLayout,
    graph: &AudioGraph,
    tracks: usize,
    capture: Option<&crate::graph::StemCapture>,
    retained_master_frames: usize,
    memory: &mut PcmBudget,
) -> Result<usize, String> {
    let block = layout.render_total.clamp(1, BLOCK_FRAMES);
    memory.stereo(retained_master_frames, 1)?;
    memory.stereo(block, tracks + 1)?;
    graph.admit_offline_pcm(memory, block, capture)?;
    Ok(block)
}

fn capture_frames(block: Range<usize>, output_total: usize) -> Option<Range<usize>> {
    let end = block.end.min(output_total);
    (block.start < end).then_some(block.start..end)
}

// The first pass owns isolated source lanes and post-gain width detection.
// A pre-mixer insert with cross-track inputs or extra output pairs cannot be
// evaluated in isolated batches. Keep such projects on the resident path.
pub(super) fn independent_tracks(project: &Project) -> bool {
    project.properties.control_sources.is_empty()
        && project.properties.control_links.is_empty()
        && project.presets.iter().all(|preset| {
            preset
                .effects
                .iter()
                .all(|effect| effect.effect_type.device_id().is_some())
        })
        && project.tracks.iter().all(|track| {
            track.effects.is_empty()
                && track.input_routes.is_empty()
                && track.mix.sends.iter().all(|send| send.source.is_none())
        })
}

struct TrackPcm {
    /// Spans and file offsets stay in the source clock. A repeated placement
    /// owns only a time shift and a clipped timeline.
    spans: Arc<[StoredSpan]>,
    offset: usize,
    timeline: Range<usize>,
    width: SourceWidth,
}

#[derive(Clone)]
struct StoredSpan {
    file_frame: usize,
    timeline: Range<usize>,
}

/// Both storage modes feed the same graph, transport clock and master crop.
/// Spans in a spool use file offsets. A resident track is already contiguous.
pub(super) struct MixInputs<'a> {
    pcm: MixPcm<'a>,
    tracks: Vec<TrackPcm>,
}

enum MixPcm<'a> {
    Spool(ClipPcm),
    Resident {
        buffers: &'a [Vec<f32>],
        memory: PcmBudget,
        block_frames: usize,
    },
}

impl<'a> MixInputs<'a> {
    fn spooled(pcm: ClipPcm, tracks: Vec<TrackPcm>) -> Self {
        Self {
            pcm: MixPcm::Spool(pcm),
            tracks,
        }
    }

    /// Check block storage before taking the graph. If the extra staging
    /// buffers do not fit, the already admitted serial mix is still usable.
    pub(super) fn resident(
        cache: &RenderCache,
        layout: &MixLayout,
        graph: &AudioGraph,
        buffers: &'a [Vec<f32>],
    ) -> Option<Self> {
        let mut memory = cache.mix_pcm_budget;
        for samples in cache.track_buffers.iter().flatten().chain(buffers) {
            memory.mono(samples.capacity(), 1).ok()?;
        }
        let block_frames = admit_blocks(
            layout,
            graph,
            buffers.len(),
            None,
            layout.render_total,
            &mut memory,
        )
        .ok()?;
        if !super::cache::permits_offline_flow(graph, memory, block_frames) {
            return None;
        }
        let tracks = buffers
            .iter()
            .map(|samples| TrackPcm {
                timeline: 0..samples.len() / 2,
                width: SourceWidth::of_buffer(samples),
                spans: Arc::default(),
                offset: 0,
            })
            .collect();
        Some(Self {
            pcm: MixPcm::Resident {
                buffers,
                memory,
                block_frames,
            },
            tracks,
        })
    }

    fn read(
        &self,
        index: usize,
        frames: Range<usize>,
        buffer: &mut Vec<f32>,
    ) -> Result<(), String> {
        match &self.pcm {
            MixPcm::Spool(file) => self.tracks[index].read(file, frames, buffer),
            MixPcm::Resident { buffers, .. } => {
                let samples = &buffers[index];
                buffer.clear();
                if frames.start * 2 < samples.len() {
                    buffer.extend_from_slice(
                        &samples[frames.start * 2..(frames.end * 2).min(samples.len())],
                    );
                }
                // Empty feeds and route delays can extend beyond the source.
                buffer.resize(frames.len() * 2, 0.0);
                Ok(())
            }
        }
    }
}

fn source_feed_ranges(
    project: &Project,
    graph: &mut AudioGraph,
    tracks: &[TrackPcm],
    capture: Option<&crate::graph::StemCapture>,
) -> Vec<Range<usize>> {
    let spans = tracks.iter().map(|track| track.timeline.clone()).collect();
    // Master automation cannot wake an unrelated upstream insert. For
    // native origin mixes retain every non-static bus and its downstream
    // routes. Only permanently unfed, zero-preserving branches may sleep.
    let static_mix = eligible(project);
    let required = (!static_mix && capture.is_none() && exact_prefix(project)).then(|| {
        project
            .buses
            .iter()
            .filter(|bus| {
                !bus.automation.is_empty()
                    || bus
                        .effects
                        .iter()
                        .any(|fx| fx.effect_type == EffectType::Multiband)
            })
            .map(|bus| bus.name.as_str())
            .collect()
    });
    graph.plan_source_feeds(spans, static_mix, capture.is_some(), required.as_ref())
}

fn apply_track_gain(
    graph: &mut AudioGraph,
    project: &Project,
    index: usize,
    origin: usize,
    samples: &mut [f32],
    cancel: Option<&render_cancel::CancelToken>,
) -> Result<(), String> {
    if (graph.routing[index].mute && !graph.is_key_source(index))
        || graph.track_chains[index].effects.is_empty()
    {
        return Ok(());
    }
    let chain = &mut graph.track_chains[index];
    // Eligible track chains contain only gain envelopes. They preserve silence
    // and use the transport position, so padding is unnecessary before the
    // spool measures the post-gain pan width.
    for (block, samples) in samples.chunks_mut(BLOCK_FRAMES * 2).enumerate() {
        if render_cancel::stopped(cancel) {
            return Err(render_cancel::cancelled());
        }
        let transport = project_transport(
            project,
            (origin + block * BLOCK_FRAMES) as u64,
            graph.sample_rate,
        );
        chain.process_with_transport(samples, graph.sample_rate, Some(transport));
    }
    chain.end_processing();
    crate::processing_failure::chain(chain, cancel).map_err(|error| error.to_string())
}

impl TrackPcm {
    fn empty() -> Self {
        Self {
            spans: Arc::default(),
            offset: 0,
            timeline: 0..0,
            width: SourceWidth::Mono,
        }
    }

    fn from_parts(spans: Vec<StoredSpan>, width: SourceWidth) -> Self {
        let timeline = spans
            .first()
            .zip(spans.last())
            .map_or(0..0, |(first, last)| {
                first.timeline.start..last.timeline.end
            });
        Self {
            spans: spans.into(),
            offset: 0,
            timeline,
            width,
        }
    }

    fn append(
        spool: &mut PcmBuilder<'_>,
        file_frame: &mut usize,
        samples: &[f32],
        cancel: Option<&render_cancel::CancelToken>,
    ) -> Result<Self, String> {
        Self::append_at(spool, file_frame, 0, samples, cancel)
    }

    fn append_at(
        spool: &mut PcmBuilder<'_>,
        file_frame: &mut usize,
        timeline_offset: usize,
        samples: &[f32],
        cancel: Option<&render_cancel::CancelToken>,
    ) -> Result<Self, String> {
        let stereo = samples.as_chunks::<2>().0;
        let mut spans = Vec::new();
        let mut width = SourceWidth::Mono;
        let mut store = |local: Range<usize>| -> Result<(), String> {
            for block in stereo[local.clone()].chunks(SPOOL_WRITE_FRAMES) {
                if render_cancel::stopped(cancel) {
                    return Err(render_cancel::cancelled());
                }
                let pcm = block.as_flattened();
                spool.append(pcm)?;
                if width == SourceWidth::Mono {
                    width = SourceWidth::of_buffer(pcm);
                }
            }
            let len = local.len();
            spans.push(StoredSpan {
                file_frame: *file_frame,
                timeline: (local.start + timeline_offset)..(local.end + timeline_offset),
            });
            *file_frame += len;
            Ok(())
        };
        let mut current: Option<Range<usize>> = None;
        for (block, frames) in stereo.chunks(BLOCK_FRAMES).enumerate() {
            if render_cancel::stopped(cancel) {
                return Err(render_cancel::cancelled());
            }
            // Only +0 can be synthesized from the gap. Leave small gaps in
            // their runs so every interior omission saves at least one block.
            let nonzero = |frame: &[f32; 2]| (frame[0].to_bits() | frame[1].to_bits()) != 0;
            let Some(first) = frames.iter().position(nonzero) else {
                continue;
            };
            let last = frames.iter().rposition(nonzero).unwrap_or(first);
            let start = block * BLOCK_FRAMES + first;
            let end = block * BLOCK_FRAMES + last + 1;
            if let Some(span) = current.as_mut() {
                if start - span.end >= BLOCK_FRAMES {
                    store(span.clone())?;
                    span.start = start;
                }
                span.end = end;
            } else {
                current = Some(start..end);
            }
        }
        if let Some(timeline) = current {
            store(timeline)?;
        }
        Ok(Self::from_parts(spans, width))
    }

    fn read(
        &self,
        file: &ClipPcm,
        frames: Range<usize>,
        buffer: &mut Vec<f32>,
    ) -> Result<(), String> {
        buffer.resize(frames.len() * 2, 0.0);
        buffer.fill(0.0);
        let output_start = frames.start;
        let frames = frames
            .start
            .max(self.timeline.start)
            .saturating_sub(self.offset)
            ..frames
                .end
                .min(self.timeline.end)
                .saturating_sub(self.offset);
        if frames.is_empty() {
            return Ok(());
        }
        let first = self
            .spans
            .partition_point(|span| span.timeline.end <= frames.start);
        for span in self.spans[first..]
            .iter()
            .take_while(|span| span.timeline.start < frames.end)
        {
            let start = frames.start.max(span.timeline.start);
            let end = frames.end.min(span.timeline.end);
            file.visit(
                span.file_frame + (start - span.timeline.start),
                end - start,
                |at, pcm| {
                    let write = (start + self.offset - output_start + at) * 2;
                    buffer[write..write + pcm.len()].copy_from_slice(pcm);
                },
            )?;
        }
        Ok(())
    }
}

/// A pure audio-clip track with no instrument, phrases, effects, or track gain
/// automation can be spooled over its exact overlapping clip span instead of
/// allocating a full-timeline zero-filled track buffer.
pub(crate) fn is_direct_audio_clip_track(track: &oc_dsl::ast::Track) -> bool {
    track.preset.is_none()
        && track.phrases.is_empty()
        && track.patterns.is_empty()
        && track.inline_patterns.is_empty()
        && track.performance.is_none()
        && track.gain_automation.is_empty()
        && track.effects.is_empty()
        && track.input_routes.is_empty()
        && !track.clips.is_empty()
        && track.clips.iter().all(|c| c.as_audio().is_some())
}

/// A built-in drum-kit track without clips, patterns, performance commands, or
/// preset/track effects can stream active hit spans straight into the disk
/// spool while sharing one decoded `SamplePool` across every placement.
pub(super) fn is_direct_drumkit_track(project: &Project, track: &oc_dsl::ast::Track) -> bool {
    track.clips.is_empty()
        && track.patterns.is_empty()
        && track.inline_patterns.is_empty()
        && track.performance.is_none()
        && track.gain_automation.is_empty()
        && track.effects.is_empty()
        && track.input_routes.is_empty()
        && track.preset.as_deref().is_some_and(|name| {
            project.presets.iter().any(|preset| {
                preset.name == name
                    && preset.source.as_deref() == Some("builtin")
                    && preset.plugin.as_deref() == Some(oc_synth::drumkit::PLUGIN_ID)
                    && preset.effects.is_empty()
            })
        })
}

impl RenderCache {
    /// Unlike a sparse window, a full pass owns the complete mixer timeline.
    /// Its buses can retain state and exchange sidechains across every block.
    pub(super) fn can_spool_mix(&self, project: &Project) -> bool {
        independent_tracks(project) && self.aux_pairs.iter().all(Vec::is_empty)
    }

    fn source_scratch(&mut self, expanded: &Project) -> Result<RenderCache, String> {
        let mut scratch = RenderCache::new();
        scratch.set_pattern_previews(false);
        scratch.set_resource_root(self.resource_root.clone());
        scratch.set_pre_roll_seconds(self.pre_roll_seconds)?;
        scratch.cancel = self.cancel.clone();
        scratch.eager_audition = self.eager_audition;
        scratch.eager_media.clone_from(&self.eager_media);
        scratch.eager_trims.clone_from(&self.eager_trims);
        if self.eager_audition {
            scratch.mix_pcm_budget = self.mix_pcm_budget;
        }
        self.refresh_clip_fingerprints(expanded, self.sample_rate);
        scratch.sample_rate = self.sample_rate;
        scratch
            .track_clip_fingerprints
            .clone_from(&self.track_clip_fingerprints);

        Ok(scratch)
    }

    fn render_source_batch(
        &mut self,
        requested: &Project,
        expanded: &Project,
        soundfont: &Path,
        plan: &mut Plan<'_>,
        graph: &AudioGraph,
        batch: &[usize],
    ) -> Result<(), String> {
        let inputs = plan.program.take_batch(batch);
        self.render_scoped(
            requested,
            soundfont,
            self.sample_rate,
            plan.plugins,
            RenderPass {
                timeline: Some(expanded),
                scope: RenderScope::SourceBatch {
                    program: &plan.program,
                    inputs,
                    graph,
                    tracks: batch,
                    frames: plan.frames,
                },
                target: RenderTarget::Scratch,
                workers: plan.workers,
            },
        )?;
        Ok(())
    }

    /// The mix spill proof allows only independent sources and track gain
    /// envelopes. Run those envelopes before taking the pre-fader tap, then
    /// release each batch without a disk round trip.
    pub(super) fn render_batched_taps(
        &mut self,
        requested: &Project,
        expanded: &Project,
        soundfont: &Path,
        mut plan: Plan<'_>,
        taps: TrackTaps<'_>,
        graph: &mut AudioGraph,
    ) -> Result<Vec<f32>, String> {
        let mut scratch = self.source_scratch(expanded)?;
        let mut sum = vec![0.0; taps.frames * 2];
        for batch in std::mem::take(&mut plan.batches) {
            scratch
                .render_source_batch(requested, expanded, soundfont, &mut plan, graph, &batch)?;
            for index in batch {
                let mut samples = scratch.track_buffers[index]
                    .take()
                    .ok_or("Missing render source PCM")?;
                if taps.tracks.binary_search(&index).is_ok() && !graph.routing[index].mute {
                    apply_track_gain(
                        graph,
                        expanded,
                        index,
                        0,
                        &mut samples,
                        self.cancel.as_ref(),
                    )?;
                    taps.add(&mut sum, &samples);
                }
            }
        }
        Ok(sum)
    }

    pub(super) fn render_spilled_mix(
        &mut self,
        requested: &Project,
        expanded: &Project,
        soundfont: &Path,
        plan: Plan<'_>,
    ) -> Result<Vec<f32>, String> {
        self.render_spilled_mix_with_disk(requested, expanded, soundfont, plan, disk_pool())
    }

    fn render_spilled_mix_with_disk(
        &mut self,
        requested: &Project,
        expanded: &Project,
        soundfont: &Path,
        mut plan: Plan<'_>,
        disk: &ScratchDisk,
    ) -> Result<Vec<f32>, String> {
        let frames =
            usize::try_from(plan.frames).map_err(|_| "Render length exceeds platform size")?;
        let master_frames = self.spill_retain_window.as_ref().map_or(frames, |win| {
            win.end.min(frames).saturating_sub(win.start.min(frames))
        });
        if let Some(window) = &self.stem_window {
            let mut memory = self.mix_pcm_budget;
            window.admit(&mut memory)?;
            memory.stereo(window.frames(), 1)?;
        } else {
            PcmBudget::default().stereo(master_frames, 1)?;
        }
        let mut capture = self.stem_capture.take();
        // Free any previous timeline before preparing another source batch.
        // The spilled result has no resident source cache to reuse.
        self.discard_cached_pcm();
        let cancel = self.cancel.clone();
        let cancel = cancel.as_ref();
        let mut scratch = self.source_scratch(expanded)?;

        // The PCM builder owns its file and disk lease, including on refusal.
        // The process pool and volume checks also cover concurrent exports.
        let dir =
            tempfile::tempdir().map_err(|error| format!("Cannot stage render PCM: {error}"))?;
        let mut spool = PcmBuilder::bounded(dir.path(), plan.program.spool_frames, disk);
        let count = expanded.tracks.len();
        let mut tracks = Vec::with_capacity(count);
        tracks.resize_with(count, || None);
        self.track_source_latencies.resize(count, 0);
        self.track_channel_symmetry = vec![oc_audio::ChannelSymmetry::Unknown; count];
        let mut completed = 0;
        let mut file_frame = 0usize;
        // Source batches discover latency as they run. Track gain operates
        // before routing and does not need those latency results.
        let PreparedMix { mut graph, repeats } = match plan.mix.take() {
            Some(prepared) => prepared,
            None => PreparedMix::new(
                &mut plan.program,
                expanded,
                self.graph_for(expanded, self.sample_rate, None)?,
                frames,
                self.audition_plan.as_ref().map(|p| p.tracks.as_slice()),
                cancel,
            )?,
        };
        self.report_progress(RenderStage::Rendering, 0, count);
        let sparse_start = std::time::Instant::now();
        // Spool pure audio-clip tracks over their exact overlapping clip span
        // without allocating whole-timeline zero buffers or splitting batches.
        let mut remaining_clip_frames = u64::from(self.sample_rate) * EAGER_CLIP_SECONDS;
        for (index, track_def) in expanded.tracks.iter().enumerate() {
            if self
                .stem_window
                .as_ref()
                .is_some_and(|w| !w.includes(index))
            {
                tracks[index] = Some(TrackPcm::empty());
                continue;
            }
            if !is_direct_audio_clip_track(track_def) {
                continue;
            }
            if render_cancel::stopped(cancel) {
                return Err(render_cancel::cancelled());
            }
            let input = self
                .audition_plan
                .as_ref()
                .map_or(0..plan.frames, |seek| seek.tracks[index].clone());
            let mut min_start = frames;
            let mut max_end = 0usize;
            let mut has_future = false;
            let mut proven_mono = self.eager_audition;
            for clip in track_def.clips.iter().filter_map(|c| c.as_audio()) {
                if clip.muted {
                    continue;
                }
                let (c_start, c_len) =
                    crate::audio_clip::range_frames(expanded, clip, self.sample_rate)
                        .map_err(|error| format!("audio clip '{}': {error}", clip.name))?;
                let c_end = c_start.saturating_add(c_len);
                if c_end > input.end || c_start < input.start {
                    has_future = true;
                }
                if c_start < input.end && c_end > input.start {
                    let start = c_start.max(input.start);
                    let end = c_end.min(input.end);
                    if self.eager_audition {
                        remaining_clip_frames = remaining_clip_frames
                            .checked_sub(end - start)
                            .ok_or("Eager audition exceeds the audio-clip replay budget")?;
                    }
                    min_start = min_start.min(start as usize);
                    max_end = max_end.max(end as usize);
                }
            }
            let track = if min_start < max_end {
                let span_frames = max_end - min_start;
                let mut direct_budget = PcmBudget::default();
                direct_budget.stereo(plan.program.spool_frames, 1)?;
                direct_budget.stereo(span_frames, 1)?;
                let mut span_buf = vec![0.0f32; span_frames * 2];
                for clip in track_def.clips.iter().filter_map(|c| c.as_audio()) {
                    if self.eager_audition {
                        if render_cancel::stopped(cancel) {
                            return Err(render_cancel::cancelled());
                        }
                        let media = self
                            .eager_media
                            .as_ref()
                            .ok_or("Audio media is not prepared")?;
                        proven_mono &= media.mix_clip(
                            (min_start as u64, &mut span_buf),
                            expanded,
                            clip,
                            self.sample_rate,
                            cancel,
                        )?;
                    } else if let Some(dependencies) = self
                        .range_clock
                        .as_mut()
                        .and_then(|clock| clock.dependencies.as_mut())
                        && !clip.muted
                    {
                        let key = crate::audio_clip::mix_into_track_observed(
                            crate::media_cache::shared(),
                            crate::derived_cache::shared(),
                            (min_start as u64, &mut span_buf),
                            expanded,
                            clip,
                            self.sample_rate,
                            self.resource_root.as_deref(),
                            true,
                        )?;
                        dependencies.observe_clip(index, &clip.file, key);
                    } else {
                        crate::audio_clip::mix_into_track_window(
                            &mut span_buf,
                            min_start as u64,
                            expanded,
                            clip,
                            self.sample_rate,
                            self.resource_root.as_deref(),
                        )?;
                    }
                }
                TrackPcm::append_at(&mut spool, &mut file_frame, min_start, &span_buf, cancel)?
            } else {
                TrackPcm::empty()
            };
            self.track_source_latencies[index] = 0;
            if (!has_future || proven_mono) && track.width == SourceWidth::Mono {
                self.track_channel_symmetry[index] = oc_audio::ChannelSymmetry::DualMono;
            }
            tracks[index] = Some(track);
            completed += 1;
        }
        if completed > 0 {
            self.report_progress(RenderStage::Rendering, completed, count);
        }
        // Stream direct drum-kit tracks through one shared SamplePool in
        // bounded chunks instead of allocating whole-timeline zero buffers or
        // re-decoding kit samples per placement.
        let kit_indices: Vec<usize> = expanded
            .tracks
            .iter()
            .enumerate()
            .filter(|(index, track_def)| {
                !plan.program.prove_dependencies
                    && tracks[*index].is_none()
                    && plan.program.single_lane(*index).is_some()
                    && is_direct_drumkit_track(expanded, track_def)
            })
            .map(|(index, _)| index)
            .collect();
        if !kit_indices.is_empty() {
            let mut kit_pool = plan.program.pool.lock().unwrap_or_else(|e| e.into_inner());
            let eager = self.eager_audition;
            let mut remaining_voice_frames = (self.sample_rate as usize) * EAGER_KIT_VOICE_SECONDS;
            let mut before_render = |voice_frames: usize| {
                if render_cancel::stopped(cancel) {
                    return Err(render_cancel::cancelled());
                }
                if eager {
                    remaining_voice_frames = remaining_voice_frames
                        .checked_sub(voice_frames)
                        .ok_or("Eager audition exceeds the direct drum-kit voice budget")?;
                }
                Ok(())
            };
            for index in kit_indices {
                if render_cancel::stopped(cancel) {
                    return Err(render_cancel::cancelled());
                }
                let track_def = &expanded.tracks[index];
                let preset = track_def
                    .preset
                    .as_deref()
                    .and_then(|name| expanded.presets.iter().find(|p| p.name == name));
                let params =
                    crate::preset::builtin_track_params_untrimmed(expanded, preset, track_def);
                let lane = plan
                    .program
                    .single_lane(index)
                    .expect("one direct kit lane");
                let window = self.audition_plan.as_ref().map_or(0..frames, |seek| {
                    let input = &seek.tracks[index];
                    input.start as usize..input.end as usize
                });
                let window_events: Vec<_> = plan
                    .program
                    .lane(lane)
                    .iter()
                    .filter(|event| event.time_samples < plan.frames)
                    .collect();
                let mut spans = Vec::new();
                let mut width = SourceWidth::Mono;
                let mut render_with_context = |context: &oc_audio::ChannelSymmetryContext<'_>| {
                    oc_synth::drumkit::try_render_range_spans_controlled_in(
                        &params,
                        &window_events,
                        window.clone(),
                        self.sample_rate,
                        self.resource_root.as_deref(),
                        context,
                        &mut kit_pool,
                        &mut before_render,
                        |span_start, pcm| {
                            if render_cancel::stopped(cancel) {
                                return Err(render_cancel::cancelled());
                            }
                            let piece = TrackPcm::append_at(
                                &mut spool,
                                &mut file_frame,
                                span_start,
                                pcm,
                                cancel,
                            )?;
                            if width == SourceWidth::Mono {
                                width = piece.width;
                            }
                            spans.extend_from_slice(&piece.spans);
                            Ok(())
                        },
                    )
                };
                let (warnings, symmetry) = match plan.program.proofs.program(lane) {
                    Some(program) => program.with_context(render_with_context),
                    None => render_with_context(&oc_audio::ChannelSymmetryContext::default()),
                }?;
                for warning in warnings {
                    crate::render_warnings::push(warning);
                }
                super::builtin::finish_sample_preparation(&mut kit_pool);
                self.track_source_latencies[index] = 0;
                self.track_channel_symmetry[index] = symmetry;
                tracks[index] = Some(TrackPcm::from_parts(spans, width));
                completed += 1;
            }
            self.report_progress(RenderStage::Rendering, completed, count);
        }
        crate::stage_log::push("audio and kit spans", sparse_start);
        for batch in std::mem::take(&mut plan.batches) {
            let batch: Vec<usize> = batch
                .into_iter()
                .filter(|&index| tracks[index].is_none() && !repeats.borrowed[index])
                .collect();
            if batch.is_empty() {
                continue;
            }
            // Move the report through the source renderer so all batches
            // share the timing observations and media evidence budget.
            if let Some(dependencies) = self
                .range_clock
                .as_mut()
                .and_then(|clock| clock.dependencies.take())
            {
                scratch.range_clock = Some(clock::RangeClock::for_source_batch(dependencies));
            }
            let rendered = scratch
                .render_source_batch(requested, expanded, soundfont, &mut plan, &graph, &batch);
            if let (Some(clock), Some(batch_clock)) =
                (&mut self.range_clock, scratch.range_clock.take())
            {
                clock.dependencies = batch_clock.dependencies;
            }
            rendered?;
            let spool_start = std::time::Instant::now();
            for index in batch {
                let mut samples = scratch.track_buffers[index]
                    .take()
                    .ok_or("Missing render source PCM")?;
                let compact = plan
                    .program
                    .single_lane(index)
                    .and_then(|lane| plan.program.window(lane));
                let (origin, samples) = if let Some(window) = compact {
                    (window.range.start, samples.as_mut_slice())
                } else if let Some(seek) = &self.audition_plan {
                    let need = &seek.tracks[index];
                    let end = samples.len().min(need.end as usize * 2);
                    let start = end.min(need.start as usize * 2);
                    (start / 2, &mut samples[start..end])
                } else {
                    (0, samples.as_mut_slice())
                };
                apply_track_gain(&mut graph, expanded, index, origin, samples, cancel)?;
                // Preserve absolute addresses even when a shared instrument
                // returned only its live window.
                let mut track =
                    TrackPcm::append_at(&mut spool, &mut file_frame, origin, samples, cancel)?;
                // With track automation the dry stereo witness precedes gain.
                // Keep the measured post-gain width, just as for a sliced prefix.
                if expanded.tracks[index].gain_automation.is_empty()
                    && let Some(DryHistory::SoundFont(width)) = compact.map(|w| &w.history)
                {
                    track.width = *width.get().ok_or("Missing SoundFont width evidence")?;
                }
                let symmetry = scratch
                    .track_channel_symmetry
                    .get(index)
                    .copied()
                    .unwrap_or(oc_audio::ChannelSymmetry::Unknown);
                let latency = scratch.track_source_latencies[index];
                let copies = &repeats.copies[index];
                let stereo_at = if copies.is_empty() || track.width == SourceWidth::Mono {
                    None
                } else {
                    SourceWidth::first_difference(samples).map(|at| at + origin)
                };
                for &(destination, offset) in copies {
                    if render_cancel::stopped(cancel) {
                        return Err(render_cancel::cancelled());
                    }
                    tracks[destination] = Some(track.shifted(frames, offset, stereo_at));
                    self.track_source_latencies[destination] = latency;
                    self.track_channel_symmetry[destination] = symmetry;
                    completed += 1;
                }
                tracks[index] = Some(track);
                completed += 1;
                self.track_source_latencies[index] = latency;
                self.track_channel_symmetry[index] = symmetry;
            }
            crate::stage_log::push("store source spans", spool_start);
            self.report_progress(RenderStage::Rendering, completed, count);
        }
        let tracks = tracks
            .into_iter()
            .collect::<Option<Vec<_>>>()
            .ok_or("Incomplete render source batch")?;
        if self.eager_audition
            && self
                .track_source_latencies
                .iter()
                .any(|&latency| latency != 0)
        {
            return Err("Eager audition source latency differs from the admitted graph".into());
        }
        graph
            .finish_source_latencies(&self.track_source_latencies)
            .map_err(|error| error.to_string())?;
        let end = self
            .spill_retain_window
            .as_ref()
            .map_or(plan.program.export_end, |window| {
                window.end.min(plan.program.export_end)
            });
        let mut layout = if end != usize::MAX {
            MixLayout::through(
                &graph,
                self.sample_rate,
                frames,
                &self.track_source_tails,
                end,
            )?
        } else {
            MixLayout::new(&graph, self.sample_rate, frames, &self.track_source_tails)?
        };
        let origin = if let Some(clock) = &mut self.range_clock {
            if let Some(dependencies) = &mut clock.dependencies {
                dependencies.graph(&graph, expanded);
            }
            clock.capture(&graph, &mut layout, 0, frames, &[])?;
            RangeOrigin::Project
        } else {
            self.range_origin
        };
        layout.align(origin);
        if let Some(window) = &self.stem_window {
            self.spill_retain_window = Some(window.span.clone());
        }
        // The same dry span can feed several placements. Restrict each
        // consumer *after* shifting, before the graph adds route delays.
        let mut tracks = tracks;
        if let Some(plan) = &self.audition_plan {
            for (track, input) in tracks.iter_mut().zip(&plan.tracks) {
                track.timeline.start = track.timeline.start.max(input.start as usize);
                track.timeline.end = track.timeline.end.min(input.end as usize);
            }
        }
        // A synchronized evidence pass never publishes a reusable mix.
        // Seal its sources before mixing. CaptureDependencies::finish checks
        // the observed files after mixing and disqualifies affected taps if
        // a file changed, preserving the PCM already captured for listening.
        if self.proving_dependencies() && !self.render_states_current(&self.native_state_stamps) {
            return Err("Render source files changed during the spill pass".into());
        }
        let sources = MixInputs::spooled(spool.finish()?, tracks);
        let master = self.mix_input_blocks(
            expanded,
            &layout,
            graph,
            sources,
            &mut capture,
            plan.workers,
        )?;
        self.refresh_clip_fingerprints(expanded, self.sample_rate);
        if self.track_clip_fingerprints != scratch.track_clip_fingerprints {
            return Err("Render clip media changed during the spill pass".into());
        }
        self.master_origins_match = layout.pre_master == 0;
        self.duration_seconds = master.len() as f64 / (2.0 * f64::from(self.sample_rate));
        Ok(master)
    }

    pub(super) fn spill_cached_mix(
        &mut self,
        project: &Project,
        layout: &MixLayout,
        capture: &mut Option<crate::graph::StemCapture>,
        mut graph: AudioGraph,
        workers: RenderWorkerOptions,
    ) -> Result<Vec<f32>, String> {
        let dir =
            tempfile::tempdir().map_err(|error| format!("Cannot stage render PCM: {error}"))?;
        let mut spool = PcmBuilder::new(Some((dir.path(), 0, disk_pool())));
        let mut tracks = Vec::with_capacity(self.track_buffers.len());
        let mut file_frame = 0;
        for (index, samples) in self.track_buffers.iter_mut().enumerate() {
            let mut samples = samples.take().unwrap_or_default();
            apply_track_gain(
                &mut graph,
                project,
                index,
                0,
                &mut samples,
                self.cancel.as_ref(),
            )?;
            let track =
                TrackPcm::append(&mut spool, &mut file_frame, &samples, self.cancel.as_ref())?;
            tracks.push(track);
        }
        // A synchronized evidence pass never publishes a reusable mix.
        // Seal its sources before mixing. CaptureDependencies::finish checks
        // the observed files after mixing and disqualifies affected taps if
        // a file changed, preserving the PCM already captured for listening.
        if self.proving_dependencies() && !self.render_states_current(&self.native_state_stamps) {
            return Err("Render source files changed during the spill pass".into());
        }
        let sources = MixInputs::spooled(spool.finish()?, tracks);
        // The spool owns the source PCM during playback. Clear cache products
        // and keep the source slots dirty so the next request can refill them.
        self.discard_cached_pcm();
        self.mix_input_blocks(project, layout, graph, sources, capture, workers)
    }

    pub(super) fn mix_input_blocks(
        &mut self,
        project: &Project,
        layout: &MixLayout,
        mut graph: AudioGraph,
        sources: MixInputs<'_>,
        capture: &mut Option<crate::graph::StemCapture>,
        workers: RenderWorkerOptions,
    ) -> Result<Vec<f32>, String> {
        let tracks = &sources.tracks;
        let cancel = self.cancel.clone();
        let cancel = cancel.as_ref();
        let retained = self
            .spill_retain_window
            .as_ref()
            .filter(|_| matches!(sources.pcm, MixPcm::Spool(_)))
            .map(|win| {
                let start = win.start.min(layout.output_total);
                let end = win.end.min(layout.output_total).max(start);
                start..end
            });
        let (retain_start, retain_end) =
            retained.as_ref().map_or((0, layout.render_total), |win| {
                (win.start + layout.head_trim, win.end + layout.head_trim)
            });
        let loop_end = self.stem_window.as_ref().map_or(retain_end, |window| {
            // Track taps and the master can end at different graph frames.
            retain_end.max(
                window
                    .tap_end(self.range_clock.as_ref())
                    .min(layout.render_total),
            )
        });
        // Include any requested zero padding in both admission and allocation.
        let retained_master_frames = self.stem_window.as_ref().map_or_else(
            || {
                retained
                    .as_ref()
                    .map_or(layout.render_total, |win| win.len())
            },
            stem_window::StemWindow::frames,
        );
        let (memory, block_frames) = match &sources.pcm {
            MixPcm::Resident {
                memory,
                block_frames,
                ..
            } => {
                debug_assert!(capture.is_none());
                (*memory, *block_frames)
            }
            MixPcm::Spool(pcm) => {
                let mut memory = self.mix_pcm_budget;
                if let ClipPcm::Resident(samples) = pcm {
                    memory.mono(samples.capacity(), 1)?;
                }
                if let Some(window) = &self.stem_window {
                    window.admit(&mut memory)?;
                }
                let frames = admit_blocks(
                    layout,
                    &graph,
                    tracks.len(),
                    capture.as_ref(),
                    retained_master_frames,
                    &mut memory,
                )?;
                (memory, frames)
            }
        };
        let parallelism = workers.workers().min(tracks.len() + graph.bus_chains.len());
        // Only blocks intersecting the requested taps need the capture path.
        // The preceding blocks still advance the same graph and its keys.
        let tap_start = if let Some(window) = &mut self.stem_window {
            window.prepare(project)?;
            window.span.start
        } else {
            0
        };
        let mut pool = (parallelism > 1
            && (capture.is_none() || tap_start > 0)
            && !crate::graph::declares_hosted_inserts(project))
        .then(|| crate::block_workers::BlockWorkers::offline(parallelism, "spill-mix").ok())
        .flatten();
        let mut schedule =
            pool.is_some() && super::cache::permits_offline_flow(&graph, memory, block_frames);
        if schedule {
            graph.set_block_sources(Some(&[]));
        }
        let widths: Vec<_> = tracks.iter().map(|track| track.width).collect();
        graph.set_track_widths(&widths);
        graph
            .prepare(block_frames)
            .map_err(|error| error.to_string())?;
        let feeds = source_feed_ranges(project, &mut graph, tracks, capture.as_ref());
        let first = if let Some(plan) = &self.audition_plan {
            graph.seek_audition(plan.start);
            graph.set_audition_bus_windows(plan);
            plan.start as usize
        } else {
            0
        };
        #[cfg(feature = "perf-log")]
        super::cache::report_mix_work(loop_end.saturating_sub(first), || {
            feeds
                .iter()
                .filter(|feed| feed.start.max(first) < feed.end.min(loop_end))
                .count()
        });
        // The discarded prefix and retained output have separate storage.
        // Drain at their seam, so neither the master clock nor its fader
        // skips the prefix. A tight budget keeps the single-block crop.
        let mut master_batch = (schedule && capture.is_none())
            .then(|| graph.offline_master_batch())
            .flatten();
        let prefix = retain_start.saturating_sub(first);
        let mix_start = std::time::Instant::now();
        let mut buffers = vec![Vec::new(); tracks.len()];
        let mut master = Vec::new();
        master
            .try_reserve_exact(retained_master_frames * 2)
            .map_err(|_| "Cannot allocate render mix")?;
        let mut block_scratch = Vec::new();
        let batch_prefix = master_batch.as_ref().is_some_and(|batch| {
            if prefix <= block_frames {
                return false;
            }
            let frames = batch.capacity_frames(prefix, block_frames);
            let mut budget = memory;
            budget.stereo(frames - block_frames, 1).is_ok()
                && super::cache::permits_offline_flow(&graph, budget, block_frames)
                && block_scratch.try_reserve_exact(frames * 2).is_ok()
        });
        if schedule && prefix > 0 && !batch_prefix {
            block_scratch
                .try_reserve_exact(block_frames * 2)
                .map_err(|_| "Cannot allocate block scratch")?;
        }
        let aux = HashMap::new();
        let result = (|| -> Result<(), String> {
            for start in (first..loop_end).step_by(block_frames) {
                if render_cancel::stopped(cancel) {
                    return Err(render_cancel::cancelled());
                }
                let end = loop_end.min(start + block_frames);
                for (index, (buffer, feed)) in buffers.iter_mut().zip(&feeds).enumerate() {
                    if end <= feed.start || start >= feed.end {
                        buffer.clear();
                    } else {
                        sources.read(index, start..end, buffer)?;
                    }
                }
                let transport = project_transport(project, start as u64, self.sample_rate);
                let samples = (end - start) * 2;
                let keep_from = retain_start.clamp(start, end);
                let keep_to = retain_end.clamp(keep_from, end);
                let mut block_capture = capture.as_mut().filter(|_| end > tap_start);
                if block_capture.is_some() {
                    schedule = false;
                }
                if schedule && let Some(workers) = pool.as_mut() {
                    // A failed job may have changed DSP state. Only a declined
                    // schedule can safely fall back to the staged graph.
                    let (dest, batch) = if keep_from == start {
                        (&mut master, master_batch.as_mut())
                    } else if batch_prefix {
                        (&mut block_scratch, master_batch.as_mut())
                    } else {
                        block_scratch.clear();
                        (&mut block_scratch, None)
                    };
                    schedule = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        graph.append_post_insert_mix(
                            &mut buffers,
                            &transport,
                            samples,
                            workers,
                            dest,
                            batch,
                        )
                    }))
                    .map_err(|_| "Render refused: an offline graph worker panicked")?
                    .map_err(|error| error.to_string())?;
                    // On a declined block, drain its predecessors before the
                    // synchronous fallback advances the same master state.
                    let prefix_block = keep_from != start;
                    if let Some(batch) = master_batch.as_mut()
                        && (!schedule
                            || end == loop_end
                            || batch.full()
                            || (prefix_block && end >= retain_start))
                    {
                        batch.finish(&mut graph, dest, workers, cancel)?;
                        if prefix_block && end <= retain_start {
                            dest.clear();
                        }
                    }
                }
                #[cfg(test)]
                if schedule && start == 0 {
                    self.counters.offline_graph_dag += 1;
                }
                let rendered_block = if !schedule {
                    Some(graph.mix_processed_block(
                        &mut buffers,
                        samples,
                        Some(&transport),
                        block_capture.as_deref_mut(),
                        &aux,
                        pool.as_mut(),
                    ))
                } else if keep_from != start && keep_from < end {
                    Some(&block_scratch[block_scratch.len() - samples..])
                } else {
                    None
                };
                if let Some(block) = rendered_block {
                    if block.len() != samples {
                        return Err("The offline graph did not render a complete block".into());
                    }
                    master
                        .extend_from_slice(&block[(keep_from - start) * 2..(keep_to - start) * 2]);
                }
                if master.len() != end.min(retain_end).saturating_sub(retain_start) * 2 {
                    return Err("The offline graph did not render a complete block".into());
                }
                if let Some(capture) = block_capture
                    && let Some(frames) = capture_frames(
                        start..end,
                        if self.stem_window.is_some() {
                            layout.render_total
                        } else {
                            layout.output_total
                        },
                    )
                {
                    if let Some(window) = &mut self.stem_window {
                        window.push(frames, capture, self.range_clock.as_ref())?;
                    } else {
                        self.stem_block_sink
                            .as_mut()
                            .ok_or("Missing stem spool writer")?(
                            project,
                            frames,
                            layout.output_total,
                            capture,
                        )?;
                    }
                }
                self.report_progress(RenderStage::Mixing, end, loop_end);
            }
            Ok(())
        })();
        graph.end_mix_processing();
        result?;
        if render_cancel::stopped(cancel) {
            return Err(render_cancel::cancelled());
        }
        crate::stage_log::push("block mix", mix_start);
        crate::processing_failure::graph(&graph, cancel).map_err(|error| error.to_string())?;
        if !self.proving_dependencies() && !self.render_states_current(&self.native_state_stamps) {
            return Err("Render source files changed during the spill pass".into());
        }
        // The scratch mix can prove its pan law even after releasing source
        // PCM. An empty stored span proves every sample was zero. An absent
        // buffer by itself says nothing about the signal.
        self.spilled_silence = tracks
            .iter()
            .map(|track| track.timeline.is_empty())
            .collect();
        self.full_mix_widths = widths;
        self.master_latency_samples = layout.head_trim as u32;
        *capture = None;
        if let Some(win) = retained {
            self.spilled_window_start = (win.start > 0).then_some(win.start as u64);
        } else {
            master.copy_within(layout.head_trim * 2.., 0);
            master.truncate(layout.output_total * 2);
            self.spilled_window_start = None;
        }
        Ok(master)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};

    #[test]
    fn track_spool_omits_long_gaps_and_round_trips_signed_zero_at_file_offsets() {
        let dir = tempfile::tempdir().unwrap();
        let disk = ScratchDisk::for_pool(1024, "render-gap-test");
        let mut spool = PcmBuilder::new(Some((dir.path(), 0, &disk)));
        let mut file_frame = 0;
        TrackPcm::append(&mut spool, &mut file_frame, &[0.75, 0.75], None).unwrap();
        let isolated = BLOCK_FRAMES + 5;
        let stereo = isolated + BLOCK_FRAMES + 1;
        let mut input = vec![0.0; (stereo + 3) * 2];
        input[4..6].copy_from_slice(&[0.25, 0.25]);
        input[8] = -0.0;
        input[isolated * 2 + 1] = -0.0;
        input[stereo * 2..stereo * 2 + 2].copy_from_slice(&[0.5, 0.25]);
        let track = TrackPcm::append(&mut spool, &mut file_frame, &input, None).unwrap();
        let silent = TrackPcm::append(&mut spool, &mut file_frame, &[0.0; 8], None).unwrap();
        assert_eq!(track.timeline, 2..stereo + 1);
        assert_eq!(track.width, SourceWidth::Stereo);
        assert_eq!(track.spans.len(), 3);
        assert!(silent.timeline.is_empty());
        assert_eq!(silent.width, SourceWidth::Mono);
        assert_eq!(file_frame, 6);

        let pcm = spool.finish().unwrap();
        assert_eq!(pcm.frames(), 6);
        assert_eq!(disk.used(), 48);
        let mut output = Vec::new();
        for frames in [
            0..stereo + 3,
            5..isolated,
            isolated - 1..isolated + 2,
            stereo..stereo + 3,
        ] {
            let expected = &input[frames.start * 2..frames.end * 2];
            track.read(&pcm, frames, &mut output).unwrap();
            assert!(bits(&output).eq(bits(expected)));
        }
        silent.read(&pcm, 0..4, &mut output).unwrap();
        assert!(bits(&output).eq([0; 8]));
        drop(pcm);
        assert_eq!(disk.used(), 0);
    }

    #[test]
    fn offline_spill_feeds_only_stored_audio_and_the_route_delay() {
        const SCORE: &str = r#"@project
@bus sum
  routes: [master]
@track delayed | instrument: keys/piano
  mix: | output: sum
@track silent | instrument: keys/piano
  mix: | polarity: invert
@track pulse | instrument: keys/piano
  mix: | send(sum: {level: -6dB, tap: pre})
@track signed_zero | instrument: keys/piano
"#;
        const RATE: u32 = 8000;
        const DELAY: usize = 17;
        let score = oc_dsl::parse(SCORE).unwrap();
        let build = |project| {
            AudioGraph::from_project_with_source_latencies(project, RATE, &[DELAY as u32, 0, 0, 0])
        };
        let first = BLOCK_FRAMES * 2 - 1;
        let last = BLOCK_FRAMES * 4 - 1;
        let mut pulse = vec![0.0; (last + 1) * 2];
        for frame in [first, last] {
            pulse[frame * 2..frame * 2 + 2].fill(0.5);
        }
        let sources = || {
            let mut spool = PcmBuilder::new(None);
            let mut file_frame = 0;
            let tracks = [&[0.0, 0.0][..], &[0.0, 0.0], &pulse, &[-0.0, 0.0]]
                .into_iter()
                .map(|samples| {
                    TrackPcm::append(&mut spool, &mut file_frame, samples, None).unwrap()
                })
                .collect();
            MixInputs::spooled(spool.finish().unwrap(), tracks)
        };
        let mut graph = build(&score);
        let MixInputs { tracks, .. } = sources();
        assert!(eligible(&score));
        assert!((1..4).all(|index| graph.track_route_delay_frames(index) == DELAY as u32));
        assert_eq!(
            source_feed_ranges(&score, &mut graph, &tracks, None),
            [0..0, 0..0, first..last + 1 + DELAY, 0..1 + DELAY]
        );
        assert_eq!(
            source_feed_ranges(&score, &mut graph, &tracks, Some(&Default::default())),
            vec![0..usize::MAX; 4]
        );
        let automated = oc_dsl::parse(&format!(
            "{SCORE}@master\n  effects:\n    - multiband: phase_mode=linear\n"
        ))
        .unwrap();
        assert!(!eligible(&automated) && exact_prefix(&automated));
        assert_eq!(
            source_feed_ranges(&automated, &mut build(&automated), &tracks, None),
            [0..0, 0..0, 0..usize::MAX, 0..usize::MAX]
        );
        let keyed = oc_dsl::parse(&format!(
            "{SCORE}@master\n  effects:\n    - compression: sidechain=pulse\n"
        ))
        .unwrap();
        assert!(!eligible(&keyed));
        assert_eq!(
            source_feed_ranges(&keyed, &mut build(&keyed), &tracks, None),
            [0..0, 0..usize::MAX, 0..usize::MAX, 0..usize::MAX]
        );

        let mut no_delay = AudioGraph::from_project(&keyed, RATE);
        assert_eq!(
            source_feed_ranges(&keyed, &mut no_delay, &tracks, None),
            [0..0, 0..0, 0..usize::MAX, 0..1]
        );

        let layout = MixLayout::new(&graph, RATE, BLOCK_FRAMES * 6, &[]).unwrap();
        let render = |mut capture| {
            let mut cache = RenderCache::new();
            cache.sample_rate = RATE;
            cache.stem_block_sink = Some(Box::new(|_, _, _, _| Ok(())));
            cache
                .mix_input_blocks(
                    &score,
                    &layout,
                    build(&score),
                    sources(),
                    &mut capture,
                    Default::default(),
                )
                .unwrap()
        };
        let actual = render(None);
        assert!(bits(&actual).eq(bits(&render(Some(Default::default())))));
        let buffers = vec![vec![], vec![], pulse.clone(), vec![-0.0, 0.0]];
        let mut cache = RenderCache::new();
        cache.sample_rate = RATE;
        cache.mix_pcm_budget = PcmBudget::with_limit(1024);
        assert!(MixInputs::resident(&cache, &layout, &graph, &buffers).is_none());
        cache.mix_pcm_budget = PcmBudget::default();
        let inputs = MixInputs::resident(&cache, &layout, &graph, &buffers).unwrap();
        let workers = RenderWorkerOptions::from_pin(Some("4"), || 4);
        let resident = cache
            .mix_input_blocks(&score, &layout, build(&score), inputs, &mut None, workers)
            .unwrap();
        assert_eq!(cache.counters.offline_graph_dag, 1);
        assert!(bits(&actual).eq(bits(&resident)));
        for frame in [first, last] {
            let delayed = (frame + DELAY) * 2;
            assert!(
                actual[delayed] > 0.0,
                "the pulse drains into a padded block"
            );
        }
        assert!(bits(&actual[..(first + DELAY) * 2]).all(|sample| sample == 0));
    }

    #[test]
    fn offline_spill_batches_retained_master_blocks_after_the_latency_crop() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        struct CountMasterFrames(Arc<AtomicUsize>);

        impl crate::dsp::AudioEffect for CountMasterFrames {
            fn process(&mut self, block: &mut [f32], _: u32) {
                self.0.fetch_add(block.len() / 2, Ordering::Relaxed);
            }

            fn set_param(&mut self, _: &str, _: f64) {}

            fn get_param(&self, _: &str) -> Option<f64> {
                None
            }

            fn name(&self) -> &str {
                "Count master frames"
            }

            fn reset(&mut self) {}
        }

        const RATE: u32 = 8000;
        let score = oc_dsl::parse(
            r#"@project
@track signal | instrument: keys/piano
@track silent | instrument: keys/piano
@master
  vol: -3dB
  effects:
    - compression: threshold=-18dB, ratio=4:1, attack=5ms, release=110ms
    - limiter: ceiling=-2dB, lookahead=5ms
"#,
        )
        .unwrap();
        let frames = BLOCK_FRAMES * 9;
        let window = BLOCK_FRAMES + 5..BLOCK_FRAMES * 7 + 7;
        let mut signal = vec![0.0; frames * 2];
        for frame in (0..frames).step_by(17) {
            signal[frame * 2..frame * 2 + 2].copy_from_slice(&[0.75, -0.5]);
        }
        let sources = || {
            let mut spool = PcmBuilder::new(None);
            let mut file_frame = 0;
            let audible = TrackPcm::append(&mut spool, &mut file_frame, &signal, None).unwrap();
            let silent = TrackPcm::append(&mut spool, &mut file_frame, &[], None).unwrap();
            MixInputs::spooled(spool.finish().unwrap(), vec![audible, silent])
        };
        let build = || AudioGraph::from_project(&score, RATE);
        let layout = MixLayout::new(&build(), RATE, frames, &[]).unwrap();
        assert!((1..BLOCK_FRAMES - 7).contains(&layout.head_trim));

        let mut cache = RenderCache::new();
        cache.sample_rate = RATE;
        let reference = cache
            .mix_input_blocks(
                &score,
                &layout,
                build(),
                sources(),
                &mut None,
                RenderWorkerOptions::from_pin(Some("1"), || 1),
            )
            .unwrap();

        let mut graph = build();
        let master_frames = Arc::new(AtomicUsize::new(0));
        graph
            .master_chain
            .effects
            .push(Box::new(CountMasterFrames(Arc::clone(&master_frames))));
        let frames_at_progress = Arc::new(Mutex::new(Vec::new()));
        let observations = Arc::clone(&frames_at_progress);
        cache.spill_retain_window = Some(window.clone());
        cache.set_progress(Box::new(move |event| {
            if event.stage == RenderStage::Mixing {
                observations
                    .lock()
                    .unwrap()
                    .push(master_frames.load(Ordering::Relaxed));
            }
        }));
        let actual = cache
            .mix_input_blocks(
                &score,
                &layout,
                graph,
                sources(),
                &mut None,
                RenderWorkerOptions::from_pin(Some("4"), || 4),
            )
            .unwrap();
        assert_eq!(cache.counters.offline_graph_dag, 1);
        assert_eq!(
            *frames_at_progress.lock().unwrap(),
            [
                // The first crop is pending. The next block drains both.
                0,
                BLOCK_FRAMES * 2,
                BLOCK_FRAMES * 2,
                BLOCK_FRAMES * 2,
                BLOCK_FRAMES * 2,
                // Each new block advances the three-insert pipeline.
                BLOCK_FRAMES * 3,
                BLOCK_FRAMES * 4,
                window.end + layout.head_trim,
            ]
        );
        assert_eq!(cache.spilled_window_start, Some(window.start as u64));
        assert!(actual.iter().any(|sample| sample.abs() > 0.01));
        assert!(bits(&actual).eq(bits(&reference[window.start * 2..window.end * 2])));
    }

    fn fixture_batches(score: &Project, costs: &[usize]) -> Vec<Vec<usize>> {
        let lanes = crate::source_lanes::plan(score).unwrap();
        batches::plan(lanes.tracks(), &lanes.targets, costs).unwrap()
    }

    fn write_stereo_fixture(root: &Path) {
        let mut wav = hound::WavWriter::create(
            root.join("stereo.wav"),
            hound::WavSpec {
                channels: 2,
                sample_rate: 8000,
                bits_per_sample: 16,
                sample_format: hound::SampleFormat::Int,
            },
        )
        .unwrap();
        for index in 0..3000 {
            wav.write_sample(if index % 20 < 10 { 4000_i16 } else { -4000_i16 })
                .unwrap();
            wav.write_sample(2000_i16).unwrap();
        }
        wav.finalize().unwrap();
    }

    fn fixture(root: &Path) -> Project {
        write_stereo_fixture(root);
        let mut score = oc_dsl::authored::parse(
            r#"@project
  tempo: 120
@preset p | source: builtin, plugin: "builtin.test_tone"
  params: {frequency: 130, amplitude: 0.25}
@bus keys
@clip stereo | sample: "stereo.wav", routes: [keys]
@clip chord
  - i | preset: p, routes: [keys]
    @0q C4 q
    @2q E4 q

@track notes
  clip: chord [0q - 10q]
@track recorded
  clip: stereo [3q - 4q]
"#,
        )
        .unwrap()
        .lower()
        .unwrap();
        score.tracks[0].mix.pan = -0.4;
        score.tracks[1].mix.pan = 0.3;
        score.tracks[1].mix.latency_offset = 7;
        score
    }

    fn cache(root: &Path, score: &Project) -> RenderCache {
        let mut cache = RenderCache::new();
        cache.set_resource_root(Some(root.to_path_buf()));
        cache.set_pattern_previews(false);
        cache.sample_rate = 8000;
        cache.track_source_latencies = vec![0; score.tracks.len()];
        cache.track_source_tails = vec![0; score.tracks.len()];
        cache
    }

    fn bits(samples: &[f32]) -> impl Iterator<Item = u32> + '_ {
        samples.iter().map(|value| value.to_bits())
    }

    fn add_track_gain(score: &mut Project) {
        let mut gain = oc_dsl::parse(
            "@project\n@track level | instrument: synth/lead\n  gain_automation: linear [1:1 - 3:1] {1:1=0.2, 1:3=0.8, 2:3=0.4}\n",
        )
        .unwrap();
        score.tracks[0].gain_automation = std::mem::take(&mut gain.tracks[0].gain_automation);
    }

    #[test]
    fn short_soundfont_batch_leaves_dry_padding_to_the_spool() {
        let score = oc_dsl::parse(
            r#"@project
  tempo: 120
@preset piano | source: soundfont
  program: 0
@track dry | preset: piano, instrument: keys/piano
  @phrase early [1:1 - 2:1]
    C4 q
@track envelope | preset: piano, instrument: keys/piano
  gain_automation: linear [1:1 - 3:1] {1:1=0.2, 2:3=0.8}
  @phrase early [1:1 - 2:1]
    C4 q
"#,
        )
        .unwrap();
        let rate = 8_000;
        let seconds = 6;
        let frames = (rate * seconds) as usize;
        let root = Path::new(env!("CARGO_MANIFEST_DIR"));
        let font = root.join("tests/fixtures/minimal-test.sf2");
        let mut reference = cache(root, &score);
        reference.set_minimum_duration(f64::from(seconds)).unwrap();
        let expected_mix = reference
            .render_full(&score, &font, rate, &mut HashMap::new())
            .unwrap();
        let mut renderer = cache(root, &score);
        let graph = renderer.graph_for(&score, rate, None).unwrap();
        let mut program = program::Fixture::new(&score, rate);
        renderer
            .render_source_batch(
                &score,
                &score,
                &font,
                &mut Plan {
                    mix: None,
                    program: program.program(),
                    frames: frames as u64,
                    batches: Vec::new(),
                    plugins: &mut HashMap::new(),
                    workers: Default::default(),
                },
                &graph,
                &[0, 1],
            )
            .unwrap();
        let dry = renderer.track_buffers[0].as_deref().unwrap();
        assert!(dry.iter().any(|&sample| sample != 0.0));
        assert!(dry.len() < frames * 2);
        assert_eq!(
            renderer.track_buffers[1].as_ref().unwrap().len(),
            frames * 2
        );

        let mut program = program::Fixture::new(&score, rate);
        let spilled = renderer
            .render_spilled_mix(
                &score,
                &score,
                &font,
                Plan {
                    mix: None,
                    program: program.program(),
                    frames: frames as u64,
                    batches: vec![vec![0, 1]],
                    plugins: &mut HashMap::new(),
                    workers: Default::default(),
                },
            )
            .unwrap();
        assert!(bits(&spilled).eq(bits(&expected_mix)));
    }

    #[test]
    fn spilled_prefix_keeps_complete_soundfont_width_evidence() {
        let project = oc_dsl::parse(
            r#"@project
  tempo: 120
@preset piano | source: soundfont
  program: 0
@track first | preset: piano, instrument: keys/piano
  mix: | pan: -0.4
  @phrase early [1:1 - 2:1]
    C4 q
  @phrase late [2:4 - 3:1]
    E4 q
@track second | preset: piano, instrument: keys/piano
  mix: | pan: 0.4
  @phrase early [1:1 - 2:1]
    G4 q
  @phrase late [2:4 - 3:1]
    B4 q
"#,
        )
        .unwrap();
        let rate = 8_000;
        let frames = 25_000;
        let root = Path::new(env!("CARGO_MANIFEST_DIR"));
        let font = root.join("tests/fixtures/minimal-test.sf2");
        let mut reference = cache(root, &project);
        let full = reference
            .render_full(&project, &font, rate, &mut HashMap::new())
            .unwrap();
        let mut spilled = cache(root, &project);
        spilled.spill_retain_window = Some(0..frames as usize);
        let mut program = program::Fixture::new(&project, rate);
        let prefix = spilled
            .render_spilled_mix(
                &project,
                &project,
                &font,
                Plan {
                    mix: None,
                    program: program.program().with_prefix_end(Some(frames)),
                    frames,
                    batches: vec![vec![0], vec![1]],
                    plugins: &mut HashMap::new(),
                    workers: RenderWorkerOptions::from_pin(Some("1"), || 1),
                },
            )
            .unwrap();
        assert!(prefix.iter().any(|&sample| sample != 0.0));
        assert_eq!(prefix, &full[..frames as usize * 2]);
        assert_eq!(spilled.full_mix_widths, [SourceWidth::Mono; 2]);
        assert_eq!(
            spilled.track_channel_symmetry,
            [oc_audio::ChannelSymmetry::DualMono; 2]
        );
    }

    #[test]
    fn independent_tap_batches_match_the_resident_sum_before_pan_and_fader() {
        let dir = tempfile::tempdir().unwrap();
        let mut score = fixture(dir.path());
        add_track_gain(&mut score);
        let font = Path::new("unused.sf2");
        let tracks = [0, 1];
        let expected = cache(dir.path(), &score)
            .render_track_taps(
                &score,
                font,
                8000,
                &mut HashMap::new(),
                &tracks,
                3000..18000,
            )
            .unwrap();
        assert!(expected.iter().any(|x| x.abs() > 0.01));
        let actual = cache(dir.path(), &score)
            .render_batched_taps(
                &score,
                &score,
                font,
                Plan {
                    mix: None,
                    program: program::Fixture::new(&score, 8000).program(),
                    frames: 40000,
                    batches: vec![vec![0], vec![1]],
                    plugins: &mut HashMap::new(),
                    workers: Default::default(),
                },
                TrackTaps {
                    tracks: &tracks,
                    start: 3000,
                    frames: 15000,
                },
                &mut cache(dir.path(), &score)
                    .graph_for(&score, 8000, None)
                    .unwrap(),
            )
            .unwrap();
        assert!(bits(&actual).eq(bits(&expected)));
    }

    #[test]
    fn offline_spill_preserves_full_mix_with_stereo_balance_sends_and_source_offsets() {
        let dir = tempfile::tempdir().unwrap();
        let mut score = fixture(dir.path());
        add_track_gain(&mut score);
        let unused = Path::new("unused.sf2");
        let mut ordinary = cache(dir.path(), &score);
        ordinary.set_minimum_duration(5.0).unwrap();
        let reference = ordinary
            .render_full(&score, unused, 8000, &mut HashMap::new())
            .unwrap();
        let mut spilled = cache(dir.path(), &score);
        let costs = vec![100 * 1024 * 1024; score.tracks.len()];
        assert_eq!(fixture_batches(&score, &costs)[0], [0]);
        assert!(eligible(&score));
        let actual = spilled
            .render_spilled_mix(
                &score,
                &score,
                unused,
                Plan {
                    mix: None,
                    program: program::Fixture::new(&score, 8000).program(),
                    frames: 40000,
                    batches: fixture_batches(&score, &costs),
                    plugins: &mut HashMap::new(),
                    workers: Default::default(),
                },
            )
            .unwrap();
        assert_eq!(actual.len(), reference.len());
        if let Some((index, (left, right))) = actual
            .iter()
            .zip(&reference)
            .enumerate()
            .find(|(_, (left, right))| left != right)
        {
            panic!("spill differs at sample {index}: {left} != {right}");
        }
        assert!(spilled.master_buffer().is_none());
        assert!(spilled.is_dirty());
    }

    #[test]
    fn spilled_stereo_subset_keeps_its_width_without_replaying_the_song() {
        check_spilled_subset(false);
    }

    #[test]
    fn spilled_silent_prefix_does_not_replay_a_future_stereo_clip() {
        check_spilled_subset(true);
    }

    fn check_spilled_subset(starts_later: bool) {
        let dir = tempfile::tempdir().unwrap();
        let mut project = fixture(dir.path());
        if starts_later {
            let clip = project.audio_clips_mut().next().unwrap();
            clip.time_range.start = oc_dsl::ast::BarBeat::new(3, 2, 0);
            clip.time_range.end = oc_dsl::ast::BarBeat::new(3, 3, 0);
        }
        let mut scratch = cache(dir.path(), &project);
        let mut resident = cache(dir.path(), &project);
        scratch.mix_pcm_budget = PcmBudget::with_limit(1024 * 1024);
        let starts = Arc::new(Mutex::new(0));
        let counter = Arc::clone(&starts);
        scratch.set_progress(Box::new(move |event| {
            if event.stage == RenderStage::Mixing && event.fraction == 0.0 {
                *counter.lock().unwrap() += 1;
            }
        }));
        let range = |cache: &mut RenderCache| {
            cache
                .render_range(
                    &project,
                    Path::new("unused.sf2"),
                    8000,
                    &mut HashMap::new(),
                    RangeRenderRequest {
                        start_sample: 11900,
                        end_sample: 24000,
                        tracks: Some(vec![1]),
                        stems: false,
                    },
                )
                .unwrap()
                .audio
        };
        let expected = range(&mut resident);
        let actual = range(&mut scratch);
        assert_eq!(actual.iter().any(|sample| *sample != 0.0), !starts_later);
        assert!(bits(&actual).eq(bits(&expected)));
        assert_eq!(*starts.lock().unwrap(), 1);
    }

    #[test]
    fn offline_spill_subset_matches_resident_audio_and_preserves_a_master_only_cache() {
        let dir = tempfile::tempdir().unwrap();
        let score = fixture(dir.path());
        let unused = Path::new("unused.sf2");
        let mut resident = cache(dir.path(), &score);
        let mut bounded = cache(dir.path(), &score);
        let range = |cache: &mut RenderCache, tracks| {
            cache
                .render_range(
                    &score,
                    unused,
                    8000,
                    &mut HashMap::new(),
                    RangeRenderRequest {
                        start_sample: 11900,
                        end_sample: 40000,
                        tracks,
                        stems: false,
                    },
                )
                .unwrap()
        };
        let expected = range(&mut resident, Some(vec![1]));
        assert!(expected.audio.iter().any(|sample| *sample != 0.0));
        let master = resident
            .render_full(&score, unused, 8000, &mut HashMap::new())
            .unwrap();
        bounded
            .render_full(&score, unused, 8000, &mut HashMap::new())
            .unwrap();
        bounded.discard_cached_pcm();
        bounded.retain_spilled_master(master, RenderTarget::Cache);
        bounded.mix_pcm_budget = PcmBudget::with_limit(1024 * 1024);
        let actual = range(&mut bounded, Some(vec![1]));
        assert!(bits(&actual.audio).eq(bits(&expected.audio)));
        assert!(bounded.master_only());
        assert_eq!(bounded.cached_count(), 0);
        bounded.mark_track_dirty(1);
        assert!(!bounded.master_only());
    }

    #[test]
    fn offline_spill_routes_an_oversized_standalone_mix_and_invalidates_cached_sources() {
        let dir = tempfile::tempdir().unwrap();
        let mut score = fixture(dir.path());
        add_track_gain(&mut score);
        let unused = Path::new("unused.sf2");
        let mut cache = cache(dir.path(), &score);
        cache.set_minimum_duration(5.0).unwrap();
        let reference = cache
            .render_full(&score, unused, 8000, &mut HashMap::new())
            .unwrap();
        assert!(!cache.is_dirty());
        assert_eq!(cache.cached_count(), score.tracks.len());

        // Source preparation fits. The cached sources plus the whole-span
        // graph exceed the mix budget, while the master and block scratch fit.
        cache.mix_pcm_budget = PcmBudget::with_limit(1024 * 1024);
        let actual = cache
            .render_full(&score, unused, 8000, &mut HashMap::new())
            .unwrap();
        assert!(bits(&actual).eq(bits(&reference)));
        assert_eq!(cache.duration(), actual.len() as f64 / 16000.0);
        assert!(cache.is_dirty());
        assert!(cache.master_buffer().is_none());
        assert_eq!(cache.cached_count(), 0);

        cache.mix_pcm_budget = PcmBudget::default();
        let rebuilt = cache
            .render_incremental(&score, unused, 8000, &mut HashMap::new())
            .unwrap();
        assert!(bits(&rebuilt).eq(bits(&reference)));
        assert!(!cache.is_dirty());
        assert_eq!(cache.cached_count(), score.tracks.len());
    }

    #[test]
    fn offline_spill_refuses_oversized_in_memory_taps() {
        let dir = tempfile::tempdir().unwrap();
        let score = fixture(dir.path());
        let mut cache = cache(dir.path(), &score);
        cache.set_minimum_duration(5.0).unwrap();
        cache.mix_pcm_budget = PcmBudget::with_limit(1024 * 1024);
        cache.capture_selected_stems(crate::graph::StemCaptureSelection::default());
        let refused = cache.render_full(&score, Path::new("unused.sf2"), 8000, &mut HashMap::new());
        assert!(refused.is_err());
        assert!(cache.take_stems().is_none());
        assert!(cache.is_dirty());
        assert_eq!(cache.cached_count(), 0);
    }

    #[test]
    fn offline_spill_budgets_only_the_available_frames_of_a_short_render() {
        let project = oc_dsl::parse("@project").unwrap();
        let graph =
            AudioGraph::try_from_project_with_source_latencies(&project, 8000, &[]).unwrap();
        let tracks = 20_000;
        assert!(PcmBudget::default().stereo(BLOCK_FRAMES, tracks).is_err());
        let layout = MixLayout::new(&graph, 8000, 16, &[]).unwrap();
        assert_eq!(
            admit_blocks(
                &layout,
                &graph,
                tracks,
                None,
                layout.render_total,
                &mut PcmBudget::default()
            ),
            Ok(16)
        );
    }

    #[test]
    fn offline_spill_stops_the_taps_at_the_retained_end() {
        assert_eq!(capture_frames(0..8192, 9000), Some(0..8192));
        assert_eq!(capture_frames(8192..16384, 9000), Some(8192..9000));
        assert_eq!(capture_frames(9000..9110, 9000), None);
        assert_eq!(capture_frames(16384..16500, 9000), None);
    }

    #[test]
    fn offline_spill_keeps_a_downstream_echo_after_a_silent_block() {
        let dir = tempfile::tempdir().unwrap();
        write_stereo_fixture(dir.path());
        let score = oc_dsl::authored::parse(
            r#"@project
  tempo: 120
@bus source
  routes: [echo]
@bus unused
  routes: [echo, master]
  effects:
    - eq: mid_freq=650Hz, mid_gain=3dB, q=1.2
@bus echo
  routes: [master]
  effects:
    - delay: time_l=1950ms, time_r=1950ms, feedback=0%, mix=100%
@clip stereo | sample: "stereo.wav", routes: [source]
@track recorded
  clip: stereo [3q - 4q]
"#,
        )
        .unwrap()
        .lower()
        .unwrap();
        assert!(eligible(&score));
        let frames = BLOCK_FRAMES * 4;
        let block_samples = BLOCK_FRAMES * 2;
        let soundfont = Path::new("unused.sf2");
        let mut resident = cache(dir.path(), &score);
        resident
            .set_minimum_duration(frames as f64 / 8000.0)
            .unwrap();
        let expected = resident
            .render_full(&score, soundfont, 8000, &mut HashMap::new())
            .unwrap();
        // The clip starts at 1.5 s. Its first echo lands in the fourth
        // block, after a whole block with neither input nor echo.
        assert!(
            expected[2 * block_samples..3 * block_samples]
                .iter()
                .all(|sample| *sample == 0.0)
        );
        assert!(
            expected[3 * block_samples..4 * block_samples]
                .iter()
                .any(|sample| sample.abs() > 0.01)
        );

        let costs = vec![frames; score.tracks.len()];
        for (workers, end) in [(1, usize::MAX), (4, usize::MAX), (4, frames + 123)] {
            let workers = std::num::NonZeroUsize::new(workers).unwrap();
            let mut input = program::Fixture::new(&score, 8000);
            let mut program = input.program();
            program.export_end = end;
            let mut bounded = cache(dir.path(), &score);
            let actual = bounded
                .render_spilled_mix(
                    &score,
                    &score,
                    soundfont,
                    Plan {
                        mix: None,
                        program,
                        frames: frames as u64,
                        batches: fixture_batches(&score, &costs),
                        plugins: &mut HashMap::new(),
                        workers: RenderWorkerOptions::new(workers),
                    },
                )
                .unwrap();
            assert_eq!(
                bounded.render_counters().offline_graph_dag,
                usize::from(workers.get() > 1)
            );
            let retained = &expected[..expected.len().min(end.saturating_mul(2))];
            assert!(
                bits(&actual).eq(bits(retained)),
                "{workers} workers, end {end}"
            );
        }
    }

    #[test]
    fn changing_master_latency_keeps_spilled_workers_in_step() {
        let dir = tempfile::tempdir().unwrap();
        let mut score = fixture(dir.path());
        score.master = oc_dsl::parse(
            "@project\n@master\n  effects:\n    - limiter: lookahead=5ms\n  automation: fx1.lookahead {1:1=5ms, 1:2=20ms}\n"
        ).unwrap().master;
        assert!(!eligible(&score));
        let frames = BLOCK_FRAMES * 4;
        let render = |workers| {
            let mut bounded = cache(dir.path(), &score);
            bounded
                .render_spilled_mix(
                    &score,
                    &score,
                    Path::new("unused.sf2"),
                    Plan {
                        mix: None,
                        program: program::Fixture::new(&score, 8000).program(),
                        frames: frames as u64,
                        batches: fixture_batches(&score, &vec![frames; score.tracks.len()]),
                        plugins: &mut HashMap::new(),
                        workers: RenderWorkerOptions::new(
                            std::num::NonZeroUsize::new(workers).unwrap(),
                        ),
                    },
                )
                .unwrap()
        };
        let serial = render(1);
        assert!(serial.iter().any(|sample| sample.abs() > 0.0));
        assert!(bits(&serial).eq(bits(&render(4))));
    }

    #[test]
    fn offline_spill_preserves_static_bus_and_master_inserts_and_gain_envelopes() {
        let dir = tempfile::tempdir().unwrap();
        let mut score = fixture(dir.path());
        let mut dsp = oc_dsl::parse(
            r#"@project
  tempo: 120
@bus keys
  effects:
    - gain: factor=8
    - eq: mid_freq=650Hz, mid_gain=3dB, q=1.2
    - dynamic_eq: band1_enabled=true, band1_type=bell, band1_freq=330Hz, band1_q=1, band1_gain=2dB
    - compression: threshold=-18dB, ratio=4:1, attack=5ms, release=110ms, lookahead=4ms
    - delay: tempo_sync=true, quarters_l=2, quarters_r=1, feedback=25%, mix=32%
    - reverb: decay=0.9s, predelay=17ms, modulation=25%, mix=18%
    - chorus: rate=0.42, depth=3.5, mix=18%
    - phaser: rate=0.16, depth=55%, feedback=38%, mix=20%
    - saturator: drive=18%, mix=30%
    - stereo_matrix: left_from_left=80%, right_from_right=60%
    - limiter: lookahead=5ms
  gain_automation: linear [1:1 - 3:1] {1:1=0.8, 1:3=0.4, 2:3=0.6}
@master
  effects:
    - limiter: lookahead=20ms, ceiling=-6dB
  gain_automation: linear [1:1 - 3:1] {1:1=0.5, 1:3=0.8, 2:3=0.2}
"#,
        )
        .unwrap();
        let channel = score
            .buses
            .iter_mut()
            .find(|bus| bus.name == "keys")
            .unwrap();
        let effects = dsp.buses.remove(0);
        channel.effects = effects.effects;
        channel.gain_automation = effects.gain_automation;
        score.master = dsp.master;
        for track in &mut score.tracks {
            track.mix.latency_offset = 0;
        }
        assert!(eligible(&score));
        let mut changing_tempo = score.clone();
        changing_tempo
            .properties
            .tempo_map
            .push(oc_dsl::ast::TempoPoint {
                position: oc_dsl::ast::BarBeat::new(1, 2, 0),
                offset_quarters: 0.0,
                bpm: 60.0,
            });
        assert!(!eligible(&changing_tempo));
        for bus in &mut changing_tempo.buses {
            bus.effects
                .retain(|effect| effect.effect_type != EffectType::Delay);
        }
        assert!(eligible(&changing_tempo));
        let mut automated = score.clone();
        let lane = oc_dsl::parse("@project\n@master\n  effects:\n    - limiter\n  automation: fx1.lookahead {1:1=5ms, 1:2=20ms}\n")
            .unwrap().master.unwrap().automation.remove(0);
        automated.master.as_mut().unwrap().automation.push(lane);
        assert!(!eligible(&automated));

        let frames = BLOCK_FRAMES * 5;
        let selection = crate::graph::StemCaptureSelection {
            pre_master: true,
            ..Default::default()
        };
        let unused = Path::new("unused.sf2");
        let mut ordinary = cache(dir.path(), &score);
        ordinary
            .set_minimum_duration(frames as f64 / 8000.0)
            .unwrap();
        ordinary.capture_selected_stems(selection.clone());
        let expected_mix = ordinary
            .render_full(&score, unused, 8000, &mut HashMap::new())
            .unwrap();
        let expected = ordinary.take_stems().unwrap();
        let output_frames = expected_mix.len() / 2;
        assert!(ordinary.master_latency_samples > 0);
        assert!(expected.pre_master.len() / 2 > output_frames);

        let mut spilled = cache(dir.path(), &score);
        spilled.capture_selected_stems(selection);
        let next = Arc::new(Mutex::new(0));
        let progress = Arc::clone(&next);
        spilled.stem_block_sink = Some(Box::new(move |_, range, total, capture| {
            let mut next = progress.lock().unwrap();
            assert_eq!(total, output_frames);
            assert_eq!(*next, range.start);
            assert!(!range.is_empty());
            let span = range.start * 2..range.end * 2;
            for (actual, full) in [
                (&capture.tracks, &expected.tracks),
                (&capture.buses, &expected.buses),
            ] {
                assert_eq!(actual.len(), full.len());
                for ((name, block), (expected_name, expected)) in actual.iter().zip(full) {
                    assert_eq!(name, expected_name);
                    assert!(
                        bits(&block[..span.len()]).eq(bits(&expected[span.clone()])),
                        "Stem {name} differs over {range:?}"
                    );
                }
            }
            assert!(
                bits(&capture.pre_master[..span.len()]).eq(bits(&expected.pre_master[span])),
                "Pre-master differs over {range:?}"
            );
            *next = range.end;
            Ok(())
        }));
        let costs = vec![frames; score.tracks.len()];
        let actual = spilled
            .render_spilled_mix(
                &score,
                &score,
                unused,
                Plan {
                    mix: None,
                    program: program::Fixture::new(&score, 8000).program(),
                    frames: frames as u64,
                    batches: fixture_batches(&score, &costs),
                    plugins: &mut HashMap::new(),
                    workers: Default::default(),
                },
            )
            .unwrap();
        assert_eq!(*next.lock().unwrap(), output_frames);
        assert!(bits(&actual).eq(bits(&expected_mix)));
    }

    #[test]
    fn offline_spill_cancellation_releases_temporary_pcm() {
        let dir = tempfile::tempdir().unwrap();
        let score = fixture(dir.path());
        let mut cache = cache(dir.path(), &score);
        let token = render_cancel::CancelToken::new();
        let cancelled = token.clone();
        let disk = Arc::new(ScratchDisk::for_pool(1024 * 1024, "render-test"));
        let observed_disk = disk.clone();
        cache.set_cancel_token(token);
        cache.set_progress(Box::new(move |progress| {
            if progress.stage == RenderStage::Rendering && progress.fraction == 1.0 {
                assert!(observed_disk.used() > 0);
                cancelled.cancel();
            }
        }));
        let costs = vec![40000; score.tracks.len()];
        let result = cache.render_spilled_mix_with_disk(
            &score,
            &score,
            Path::new("unused.sf2"),
            Plan {
                mix: None,
                program: program::Fixture::new(&score, 8000).program(),
                frames: 40000,
                batches: fixture_batches(&score, &costs),
                plugins: &mut HashMap::new(),
                workers: Default::default(),
            },
            &disk,
        );
        assert_eq!(result.unwrap_err(), render_cancel::CANCELLED_MESSAGE);
        assert_eq!(disk.used(), 0);
        assert!(cache.master_buffer().is_none());
        assert!(cache.is_dirty());
    }
}
