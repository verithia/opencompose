//! Streaming audio-clip lanes: preloaded placements mixed into their track.
//! The producer admits resident or pre-read disk-backed blocks before mixing.

mod playback;
mod vocal;
pub use playback::PlaybackLane;

use std::cell::Cell;
use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant};

use oc_dsl::ast::{AudioClip, Project};

use crate::clip_pcm::{
    ClipCancellation, ClipPcm, ClipPreparationError, PcmPlacement, PlacementSource, PlaybackPin,
};
use crate::derived_cache::{DerivedCache, StretchKey};
use crate::media_cache::{MediaCache, MediaKey};
use crate::stretch;

/// One clip pinned to the media version read when the project was loaded.
pub struct ClipLane {
    audio: PlacementMix<ClipPcm>,
    /// Project track index whose buffer receives this clip.
    track: usize,
    playback_pin: Option<Arc<PlaybackPin>>,
    media: Option<MediaKey>,
    vocal_reference: Option<vocal::ReferenceMedia>,
}

impl ClipLane {
    /// Prepare one placement over already decoded (and possibly baked) media.
    pub(crate) fn from_samples(
        project: &Project,
        clip: &AudioClip,
        track: usize,
        sample_rate: u32,
        media: MediaKey,
        samples: ClipPcm,
        clock: crate::audio_clip::SourceClock,
    ) -> Result<Self, String> {
        Ok(Self {
            audio: PlacementMix::new(project, clip, sample_rate, samples, clock)?,
            track,
            playback_pin: None,
            media: Some(media),
            vocal_reference: None,
        })
    }

    /// A muted clip's lane: it keeps its index and name but mixes nothing.
    pub(crate) fn muted(clip: &AudioClip, track: usize) -> Self {
        Self {
            audio: PlacementMix {
                name: clip.name.clone(),
                start: 0,
                frames: 0,
                placement: PcmPlacement::default(),
                stereo_offset: [0; 2],
                gain: 1.0,
                fades: Default::default(),
                points: Default::default(),
                clock: crate::audio_clip::SourceClock::bypass(1),
                samples: ClipPcm::Resident(Arc::new(Vec::new())),
                muted: true,
            },
            track,
            playback_pin: None,
            media: None,
            vocal_reference: None,
        }
    }

    /// First absolute frame this clip can write.
    pub fn start_frame(&self) -> u64 {
        self.audio.start
    }

    /// Playable length in frames, after offset and media-end clipping.
    pub fn length_frames(&self) -> usize {
        self.audio.frames
    }

    /// Project track index whose buffer receives this clip.
    pub fn track(&self) -> usize {
        self.track
    }

    /// Add the clip's contribution to a chunk starting at `chunk_start`.
    ///
    /// The destination is interleaved stereo. This may read from disk.
    /// Live graph jobs use [PlaybackLane::mix_into] after admission.
    pub fn mix_into(&self, chunk_start: u64, output: &mut [f32]) -> Result<(), String> {
        self.audio.mix_into(chunk_start, output)
    }
}

/// The same placement and gain law for prepared PCM and direct offline reads.
/// Only the source differs. Playback lanes always use pinned PCM.
pub(crate) struct PlacementMix<S> {
    name: String,
    /// Absolute start frame and playable length at the project rate.
    start: u64,
    frames: usize,
    /// Trim, loop and direction of the read over the project-rate media.
    placement: PcmPlacement,
    stereo_offset: [usize; 2],
    gain: f32,
    fades: crate::audio_clip::ClipFades,
    /// Optional point envelope in original-file seconds.
    points: crate::audio_clip::ClipGainEnvelope,
    /// Conversion from processed frames back to original-file seconds.
    clock: crate::audio_clip::SourceClock,
    samples: S,
    /// A muted take keeps its identity here but contributes no samples.
    muted: bool,
}

impl<S: PlacementSource> PlacementMix<S> {
    pub(crate) fn new(
        project: &Project,
        clip: &AudioClip,
        sample_rate: u32,
        samples: S,
        clock: crate::audio_clip::SourceClock,
    ) -> Result<Self, String> {
        let (start, length) = crate::audio_clip::range_frames(project, clip, sample_rate)
            .map_err(|error| format!("audio clip '{}': {error}", clip.name))?;
        crate::audio_clip::validate_mix(clip)?;
        let media_frames = samples.frames();
        let offset = (clip.offset_seconds * f64::from(sample_rate)).round() as usize;
        let loop_frames = crate::audio_clip::loop_frames(clip, sample_rate, media_frames, offset);
        // A looped lane fills the clip's length; a single pass stops at the media end.
        let playable = if loop_frames > 0 {
            length
        } else {
            length.min(media_frames.saturating_sub(offset) as u64)
        };
        Ok(Self {
            name: clip.name.clone(),
            start,
            frames: playable as usize,
            placement: PcmPlacement {
                offset,
                loop_frames,
                frames: playable as usize,
                reverse: clip.reverse,
            },
            stereo_offset: crate::audio_clip::stereo_offset_frames(clip, sample_rate)?,
            gain: 10.0_f32.powf(clip.gain_db as f32 / 20.0) * if clip.invert { -1.0 } else { 1.0 },
            fades: crate::audio_clip::ClipFades::new(clip, sample_rate),
            points: crate::audio_clip::ClipGainEnvelope::new(clip),
            clock,
            samples,
            muted: false,
        })
    }

    /// Poll by destination frames as well as source reads. A delayed
    /// channel can traverse many entire loops without reading any PCM.
    #[cfg(feature = "plugin-host")]
    pub(crate) fn mix_cancellable(
        &self,
        start: u64,
        buffer: &mut [f32],
        cancel: ClipCancellation<'_>,
    ) -> Result<(), String> {
        const CHUNK: usize = 16_384;
        let end = self.start.saturating_add(self.frames as u64);
        let index =
            |frame: u64| frame.saturating_sub(start).min((buffer.len() / 2) as u64) as usize;
        let first = index(self.start);
        let last = index(end);
        for frame in (first..last).step_by(CHUNK) {
            cancel.check()?;
            let next = last.min(frame + CHUNK);
            self.mix_into(start + frame as u64, &mut buffer[frame * 2..next * 2])?;
        }
        Ok(())
    }

    pub(crate) fn mix_into(&self, chunk_start: u64, output: &mut [f32]) -> Result<(), String> {
        if self.muted || self.frames == 0 || !output.len().is_multiple_of(2) {
            return Ok(());
        }
        let chunk_end = chunk_start.saturating_add((output.len() / 2) as u64);
        let first = self.start.max(chunk_start);
        let last = self.start.saturating_add(self.frames as u64).min(chunk_end);
        if first >= last {
            return Ok(());
        }
        let range = (first - self.start) as usize..(last - self.start) as usize;
        let placement = self.placement;
        let fixed = self
            .points
            .fixed_gain(self.gain, self.fades, self.frames, range.clone());
        let envelope = |frame| {
            fixed.unwrap_or_else(|| {
                crate::audio_clip::clip_gain(
                    self.gain,
                    self.fades,
                    frame,
                    self.frames,
                    &self.points,
                    || crate::audio_clip::original_file_seconds(frame, placement, &self.clock),
                )
            })
        };
        let destination = |frame| ((self.start + frame as u64 - chunk_start) as usize) * 2;
        let error = |error| format!("Audio clip '{}': {error}", self.name);
        if self.stereo_offset == [0; 2] {
            return self
                .samples
                .visit_placement(self.placement, range, 0, |start, block| {
                    if let Some(gain) = fixed
                        && let Some(samples) = block.forward_samples()
                    {
                        let first = destination(start);
                        oc_dsp::simd::accumulate_channel_gains(
                            &mut output[first..first + samples.len()],
                            samples,
                            gain,
                            gain,
                        );
                        return;
                    }
                    for (index, sample) in block.frames().enumerate() {
                        let frame = start + index;
                        let gain = envelope(frame);
                        let target = destination(frame);
                        output[target] += sample[0] * gain;
                        output[target + 1] += sample[1] * gain;
                    }
                })
                .map_err(error);
        }
        for (channel, delay) in self.stereo_offset.into_iter().enumerate() {
            self.samples
                .visit_placement(self.placement, range.clone(), delay, |start, block| {
                    for (index, sample) in block.frames().enumerate() {
                        let frame = start + index;
                        output[destination(frame) + channel] += sample[channel] * envelope(frame);
                    }
                })
                .map_err(error)?;
        }
        Ok(())
    }
}

/// Every clip lane for one loaded project, in document order.
#[derive(Default)]
pub struct ClipLanes {
    lanes: Vec<PlaybackLane>,
    windows: playback::PlaybackWindows,
    loading: Option<PendingClips>,
    track_mask: Option<Arc<[bool]>>,
}

struct PendingClips {
    ranges: Vec<Option<(u64, u64)>>,
    failures: Vec<(usize, u64, u64, String)>,
    receiver: mpsc::Receiver<(usize, Result<ClipLane, String>)>,
    cursor: Arc<AtomicU64>,
    demanded_clip: Arc<AtomicUsize>,
    cancelled: Arc<AtomicBool>,
    track_admission: Arc<[AtomicBool]>,
    worker: std::thread::Thread,
}

struct ClipJob {
    index: usize,
    track: usize,
    start: u64,
    end: u64,
    clip: AudioClip,
    retry_at: Instant,
    retry_until: Option<Instant>,
}

const NO_CLIP_DEMAND: usize = usize::MAX;

fn clip_priority(cursor: u64, start: u64, end: u64, index: usize) -> (bool, u64, usize) {
    (end <= cursor, start.saturating_sub(cursor), index)
}

impl Drop for PendingClips {
    fn drop(&mut self) {
        self.cancelled.store(true, Ordering::Relaxed);
        self.worker.unpark();
    }
}

impl ClipLanes {
    #[cfg(feature = "plugin-host")]
    pub(crate) fn from_resident_lane(lane: ClipLane) -> Self {
        Self::with_lanes(vec![lane], None, None)
    }

    /// Resolve and preload every clip through the shared media caches.
    pub fn load(project: &Project, sample_rate: u32, root: Option<&Path>) -> Result<Self, String> {
        Self::load_with_caches(
            crate::media_cache::shared(),
            crate::derived_cache::shared(),
            project,
            sample_rate,
            root,
        )
    }

    /// Preload every clip. If unique processed variants exceed the memory
    /// budget, spill them to bounded temporary storage on the render worker.
    pub fn load_with_caches(
        cache: &MediaCache,
        derived: &DerivedCache,
        project: &Project,
        sample_rate: u32,
        root: Option<&Path>,
    ) -> Result<Self, String> {
        let lanes = Self::load_selection(
            cache,
            derived,
            project,
            sample_rate,
            root,
            &project.audio_clips(),
            ClipCancellation::default(),
        )?;
        Ok(Self::with_lanes(lanes, None, None))
    }

    /// Prepare media independently of the render worker. Chunks must pass
    /// `ready_for` before processing so pending media cannot advance DSP.
    pub fn load_progressively(
        project: &Project,
        sample_rate: u32,
        root: Option<&Path>,
        cursor: u64,
    ) -> Result<Self, String> {
        Self::load_progressively_for_tracks(project, sample_rate, root, cursor, None)
    }

    /// Begin media preparation with an audition's contributing tracks.
    pub fn load_progressively_for_tracks(
        project: &Project,
        sample_rate: u32,
        root: Option<&Path>,
        cursor: u64,
        track_mask: Option<Arc<[bool]>>,
    ) -> Result<Self, String> {
        let root = root.map(Path::to_path_buf);
        Self::load_progressively_using(
            project,
            sample_rate,
            cursor,
            track_mask,
            move |project, clip, cancellation| {
                Self::load_selection(
                    crate::media_cache::shared(),
                    crate::derived_cache::shared(),
                    project,
                    sample_rate,
                    root.as_deref(),
                    &[clip],
                    cancellation,
                )
                .map(|mut lanes| lanes.remove(0))
            },
        )
    }

    fn load_progressively_using(
        project: &Project,
        sample_rate: u32,
        cursor: u64,
        track_mask: Option<Arc<[bool]>>,
        mut prepare: impl FnMut(
            &Project,
            &AudioClip,
            ClipCancellation<'_>,
        ) -> Result<ClipLane, ClipPreparationError>
        + Send
        + 'static,
    ) -> Result<Self, String> {
        let clips = project.audio_clips();
        let mut ranges = Vec::with_capacity(clips.len());
        let mut lanes = Vec::with_capacity(clips.len());
        let mut jobs = Vec::new();
        let queued_at = Instant::now();
        for (index, clip) in clips.into_iter().enumerate() {
            let track = Self::destination(project, clip)?;
            lanes.push(ClipLane::muted(clip, track));
            let range = if clip.muted {
                None
            } else {
                let (start, len) = crate::audio_clip::range_frames(project, clip, sample_rate)
                    .map_err(|error| format!("audio clip '{}': {error}", clip.name))?;
                let end = start.saturating_add(len);
                jobs.push(ClipJob {
                    index,
                    track,
                    start,
                    end,
                    clip: clip.clone(),
                    retry_at: queued_at,
                    retry_until: None,
                });
                Some((start, end))
            };
            ranges.push(range);
        }
        if jobs.is_empty() {
            return Ok(Self::with_lanes(lanes, None, track_mask));
        }

        let (sender, receiver) = mpsc::channel();
        let cursor = Arc::new(AtomicU64::new(cursor));
        let demanded_clip = Arc::new(AtomicUsize::new(NO_CLIP_DEMAND));
        let cancelled = Arc::new(AtomicBool::new(false));
        let track_admission: Arc<[AtomicBool]> = (0..project.tracks.len())
            .map(|track| AtomicBool::new(track_is_included(track_mask.as_deref(), track)))
            .collect();
        let worker_state = (
            Arc::clone(&cursor),
            Arc::clone(&demanded_clip),
            Arc::clone(&cancelled),
            Arc::clone(&track_admission),
        );
        let project = project.clone();
        let worker = std::thread::Builder::new()
            .name("clip-media".into())
            .spawn(move || {
                let (cursor, demanded_clip, cancelled, track_admission) = worker_state;
                while !jobs.is_empty() && !cancelled.load(Ordering::Relaxed) {
                    let demand = demanded_clip.load(Ordering::Relaxed);
                    let cursor = cursor.load(Ordering::Relaxed);
                    let now = Instant::now();
                    let next = jobs
                        .iter()
                        .enumerate()
                        .filter(|(_, job)| {
                            job.retry_at <= now
                                && track_admission[job.track].load(Ordering::Acquire)
                        })
                        .min_by_key(|(_, job)| {
                            (
                                job.index != demand,
                                clip_priority(cursor, job.start, job.end, job.index),
                            )
                        })
                        .map(|(position, _)| position);
                    let Some(next) = next else {
                        if jobs
                            .iter()
                            .any(|job| track_admission[job.track].load(Ordering::Acquire))
                        {
                            std::thread::park_timeout(Duration::from_millis(20));
                        } else {
                            std::thread::park();
                        }
                        continue;
                    };
                    let mut job = jobs.swap_remove(next);
                    let interrupted = Cell::new(false);
                    let preempted = || {
                        if interrupted.get() {
                            return true;
                        }
                        let next_demand = demanded_clip.load(Ordering::Relaxed);
                        // A scratch retry that is cooling down can still yield to work
                        // on another clip. An unchanged demand cannot interrupt it.
                        let should_yield = !track_admission[job.track].load(Ordering::Acquire)
                            || (next_demand != demand
                                && next_demand != NO_CLIP_DEMAND
                                && next_demand != job.index
                                && jobs.iter().any(|queued| {
                                    queued.index == next_demand && queued.retry_at <= Instant::now()
                                }));
                        interrupted.set(should_yield);
                        should_yield
                    };
                    let result = prepare(
                        &project,
                        &job.clip,
                        ClipCancellation::new(&cancelled, &preempted),
                    );
                    if cancelled.load(Ordering::Relaxed) {
                        break;
                    }
                    if result.is_err() && interrupted.get() {
                        jobs.push(job);
                        continue;
                    }
                    if result.as_ref().is_err_and(|error| error.scratch_busy) {
                        let now = Instant::now();
                        let until = *job.retry_until.get_or_insert(now + Duration::from_secs(2));
                        if now < until {
                            job.retry_at = (now + Duration::from_millis(100)).min(until);
                            jobs.push(job);
                            continue;
                        }
                    }
                    if sender
                        .send((job.index, result.map_err(String::from)))
                        .is_err()
                    {
                        break;
                    }
                }
            })
            .map_err(|error| format!("Could not start audio clip preparation: {error}"))?;
        let loading = PendingClips {
            ranges,
            failures: Vec::new(),
            receiver,
            cursor,
            demanded_clip,
            cancelled,
            track_admission,
            worker: worker.thread().clone(),
        };
        Ok(Self::with_lanes(lanes, Some(loading), track_mask))
    }

    /// Change the playback mask without discarding reusable clip media.
    pub fn set_track_mask(&mut self, mask: Option<Arc<[bool]>>, cursor: u64) {
        if self.track_mask != mask {
            self.windows.supersede();
        }
        self.track_mask = mask;
        if let Some(loading) = &self.loading {
            loading.cursor.store(cursor, Ordering::Relaxed);
            loading
                .demanded_clip
                .store(NO_CLIP_DEMAND, Ordering::Relaxed);
            for (track, admitted) in loading.track_admission.iter().enumerate() {
                admitted.store(self.track_included(track), Ordering::Release);
            }
            loading.worker.unpark();
        }
    }

    /// Whether a track may contribute clip PCM to the scheduled block.
    pub fn track_included(&self, track: usize) -> bool {
        track_is_included(self.track_mask.as_deref(), track)
    }

    /// Install completed lanes and check whether this half-open DSP range
    /// can render. Failed media is reported when its range is reached.
    pub fn ready_for(&mut self, start: u64, end: u64) -> Result<bool, String> {
        self.prepare_range(start, end, false)
    }

    /// Advance seek history with failed clips silent. A pending clip still
    /// blocks, and a failed clip remains an error during audible playback.
    pub fn ready_for_seek_history(&mut self, start: u64, end: u64) -> Result<bool, String> {
        self.prepare_range(start, end, true)
    }

    fn prepare_range(&mut self, start: u64, end: u64, seek_history: bool) -> Result<bool, String> {
        if !self.install_ready(start, end, seek_history)? {
            return Ok(false);
        }
        self.windows
            .ready(&mut self.lanes, start..end, self.track_mask.as_deref())
    }

    fn install_ready(&mut self, start: u64, end: u64, seek_history: bool) -> Result<bool, String> {
        let Some(loading) = &mut self.loading else {
            return Ok(true);
        };
        loop {
            match loading.receiver.try_recv() {
                Ok((index, lane)) => {
                    let Some((start, end)) = loading.ranges[index].take() else {
                        continue;
                    };
                    match lane {
                        Ok(lane) => {
                            self.windows.register(index, &lane);
                            self.lanes[index] = lane.into();
                        }
                        Err(error) => loading.failures.push((index, start, end, error)),
                    }
                }
                Err(mpsc::TryRecvError::Empty) => break,
                Err(mpsc::TryRecvError::Disconnected) => {
                    for (index, range) in loading.ranges.iter_mut().enumerate() {
                        if let Some((start, end)) = range.take() {
                            let name = &self.lanes[index].lane.audio.name;
                            loading.failures.push((
                                index,
                                start,
                                end,
                                format!(
                                    "Audio clip '{name}': media preparation ended unexpectedly"
                                ),
                            ));
                        }
                    }
                    if loading.failures.is_empty() {
                        self.loading = None;
                        return Ok(true);
                    }
                    break;
                }
            }
        }
        let intersects = |(from, to)| start < to && from < end;
        let included = |index: usize| {
            track_is_included(self.track_mask.as_deref(), self.lanes[index].lane.track)
        };
        if !seek_history
            && let Some((_, _, _, error)) = loading
                .failures
                .iter()
                .find(|(index, from, to, _)| included(*index) && intersects((*from, *to)))
        {
            return Err(error.clone());
        }
        let demand = loading
            .ranges
            .iter()
            .enumerate()
            .filter_map(|(index, range)| range.map(|(from, to)| (index, from, to)))
            .filter(|&(index, from, to)| included(index) && intersects((from, to)))
            .min_by_key(|&(index, from, to)| clip_priority(start, from, to, index))
            .map_or(NO_CLIP_DEMAND, |(index, _, _)| index);
        loading.cursor.store(start, Ordering::Relaxed);
        if loading.demanded_clip.swap(demand, Ordering::Relaxed) != demand {
            loading.worker.unpark();
        }
        Ok(demand == NO_CLIP_DEMAND)
    }

    pub(crate) fn destination(project: &Project, clip: &AudioClip) -> Result<usize, String> {
        project
            .tracks
            .iter()
            .position(|track| track.name == clip.track)
            .ok_or_else(|| {
                format!(
                    "audio clip '{}': unknown destination track '{}'",
                    clip.name, clip.track
                )
            })
    }

    fn load_selection(
        cache: &MediaCache,
        derived: &DerivedCache,
        project: &Project,
        sample_rate: u32,
        root: Option<&Path>,
        clips: &[&AudioClip],
        cancellation: ClipCancellation<'_>,
    ) -> Result<Vec<ClipLane>, ClipPreparationError> {
        let quality = crate::resample::live_quality(project);
        struct Pinned {
            samples: ClipPcm,
            pin: Option<Arc<PlaybackPin>>,
        }
        struct PreparedSource {
            source_frames: usize,
            media: MediaKey,
            plan: stretch::StretchPlan,
            source: Option<Pinned>,
        }
        let inspect = |clip: &AudioClip| {
            let path = crate::audio_clip::media_path(clip, root)?;
            cache
                .clip_playback_source(&path, sample_rate, clip, cancellation)
                .map_err(|error| {
                    error.context(format!(
                        "audio clip '{}': cannot decode {}",
                        clip.name,
                        path.display()
                    ))
                })
        };
        let mut prepared = Vec::with_capacity(clips.len());
        let mut required = 0_usize;
        let mut requires_disk = 0_usize;
        let mut unique_variants = HashSet::new();
        for clip in clips {
            cancellation.check()?;
            let track = Self::destination(project, clip)?;
            // Muted clips and dedicated vocal bakes need no stretch plan.
            if clip.muted || vocal::is_bound(project, clip) {
                prepared.push((track, None));
                continue;
            }
            let source = inspect(clip)?;
            let source_frames = source.frames;
            let plan = stretch::resolve(project, clip, sample_rate, source_frames)?;
            if plan.is_bypass() {
                let (media, samples) = cache
                    .convert_source(source, quality, cancellation)
                    .map_err(|error| error.context(format!("Audio clip '{}'", clip.name)))?;
                let pin = cache
                    .pin_playback(&samples, cancellation)
                    .map_err(|error| error.context(format!("Audio clip '{}'", clip.name)))?;
                prepared.push((
                    track,
                    Some(PreparedSource {
                        source_frames,
                        media,
                        plan,
                        source: Some(Pinned {
                            samples: samples.pinned(pin.as_deref()),
                            pin,
                        }),
                    }),
                ));
                continue;
            }
            // Only the source identity and plan survive preflight. Holding
            // every converted input here would defeat the source cache limits.
            let media = source.key().clone();
            if unique_variants.insert(StretchKey::for_clip(
                &media,
                sample_rate,
                &plan,
                quality,
                clip,
            )) {
                let frames = plan.output_frames(source.frames, sample_rate);
                let bytes = frames.saturating_mul(2 * size_of::<f32>());
                if source.resident {
                    required = required.saturating_add(bytes);
                } else {
                    requires_disk = requires_disk.saturating_add(bytes);
                }
            }
            prepared.push((
                track,
                Some(PreparedSource {
                    source_frames,
                    media,
                    plan,
                    source: None,
                }),
            ));
        }
        let spill_resident = required > derived.memory_cap();
        let disk_bytes = requires_disk.saturating_add(if spill_resident { required } else { 0 });
        let spool_dir = if disk_bytes > 0 {
            Some(derived.spool_dir(disk_bytes).ok_or_else(|| format!(
                "audio clips need {:.1} MiB of spooled media, above the available disk capacity for the {:.1} MiB derived-media budget",
                disk_bytes as f64 / (1024.0 * 1024.0),
                derived.memory_cap() as f64 / (1024.0 * 1024.0)
            ))?)
        } else {
            None
        };
        let mut spooled: HashMap<StretchKey, ClipPcm> = HashMap::new();
        let mut lanes = Vec::with_capacity(clips.len());
        for (&clip, (track, source)) in clips.iter().zip(prepared) {
            cancellation.check()?;
            let PreparedSource {
                source_frames,
                media,
                plan,
                source,
            } = match source {
                None if clip.muted => {
                    lanes.push(ClipLane::muted(clip, track));
                    continue;
                }
                None => {
                    lanes.push(vocal::prepare(
                        cache,
                        derived,
                        project,
                        clip,
                        track,
                        sample_rate,
                        root,
                        cancellation,
                    )?);
                    continue;
                }
                Some(source) => source,
            };
            let Pinned { samples, pin } = if let Some(input) = source {
                input
            } else {
                let source = inspect(clip)?;
                if source.key() != &media {
                    return Err(format!(
                        "Audio clip '{}': media changed during preparation",
                        clip.name
                    )
                    .into());
                }
                let key = StretchKey::for_clip(&media, sample_rate, &plan, quality, clip);
                let resident = source.resident && !spill_resident;
                let input = || {
                    cache
                        .convert_source(source, quality, cancellation)
                        .map(|(_, pcm)| pcm)
                        .map_err(|error| error.context(format!("Audio clip '{}'", clip.name)))
                };
                let samples = if resident {
                    ClipPcm::Resident(derived.stretch_cancellable(
                        key,
                        &input()?,
                        &plan,
                        quality,
                        cancellation,
                    )?)
                } else {
                    let dir = spool_dir.ok_or("Missing clip spool directory")?;
                    match spooled.entry(key) {
                        std::collections::hash_map::Entry::Occupied(entry) => entry.get().clone(),
                        std::collections::hash_map::Entry::Vacant(entry) => {
                            let (_, pcm) = derived
                                .spool_stretch(
                                    dir,
                                    entry.key().clone(),
                                    &input()?,
                                    &plan,
                                    quality,
                                    cancellation,
                                )
                                .map_err(|error| {
                                    error.context(format!("Audio clip '{}'", clip.name))
                                })?;
                            entry.insert(pcm).clone()
                        }
                    }
                };
                let pin = derived
                    .pin_playback(&samples, cancellation)
                    .map_err(|error| error.context(format!("Audio clip '{}'", clip.name)))?;
                Pinned {
                    samples: samples.pinned(pin.as_deref()),
                    pin,
                }
            };
            let clock =
                crate::audio_clip::SourceClock::from_plan(&plan, sample_rate, clip, source_frames);
            let mut lane =
                ClipLane::from_samples(project, clip, track, sample_rate, media, samples, clock)?;
            lane.playback_pin = pin;
            lanes.push(lane);
        }
        Ok(lanes)
    }

    /// Whether no clip lanes are loaded.
    pub fn is_empty(&self) -> bool {
        self.lanes.is_empty()
    }

    /// Number of clip lanes.
    pub fn len(&self) -> usize {
        self.lanes.len()
    }

    /// Lane at an index.
    pub fn get(&self, index: usize) -> Option<&ClipLane> {
        self.lanes.get(index).map(|slot| slot.lane.as_ref())
    }

    /// Whether loaded clip evidence still identifies the requested media files.
    pub fn prepared_media_is_current(&self, project: &Project, root: Option<&Path>) -> bool {
        let clips = project.audio_clips();
        clips.len() == self.lanes.len()
            && clips.iter().zip(&self.lanes).all(|(clip, lane)| {
                lane.lane
                    .vocal_reference
                    .as_ref()
                    .is_none_or(vocal::ReferenceMedia::current)
                    && lane.lane.media.as_ref().is_none_or(|prepared| {
                        crate::audio_clip::media_path(clip, root)
                            .and_then(|path| crate::media_cache::media_key(&path))
                            .is_ok_and(|current| current == *prepared)
                    })
            })
    }

    /// `(clip name, media version)` for diagnostics and reload logging.
    pub fn identities(&self) -> Vec<(String, MediaKey)> {
        self.lanes
            .iter()
            .filter_map(|lane| {
                lane.lane
                    .media
                    .clone()
                    .map(|media| (lane.lane.audio.name.clone(), media))
            })
            .collect()
    }

    /// Mix every lane into its track buffer for the chunk at `chunk_start`.
    pub fn mix_into(&self, chunk_start: u64, track_buffers: &mut [Vec<f32>]) -> Result<(), String> {
        for slot in &self.lanes {
            let lane = &slot.lane;
            if self.track_included(lane.track)
                && let Some(buffer) = track_buffers.get_mut(lane.track)
            {
                lane.mix_into(chunk_start, buffer)?;
            }
        }
        Ok(())
    }
}

fn track_is_included(mask: Option<&[bool]>, track: usize) -> bool {
    mask.is_none_or(|included| included.get(track).copied().unwrap_or(false))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::clip_pcm::ScratchDisk;

    #[test]
    fn fixed_gain_chunks_match_point_interpolation_bit_for_bit() {
        use oc_dsl::ast::{ClipGainInterpolation, GainEnvelopePoint};
        let project = oc_dsl::parse(
            r#"@project "Loop"
  tempo: 120
@audio_clip hit [1:1 - 2:1] | track: tape
  file: "sample.wav"
@track tape | instrument: audio/clip
"#,
        )
        .unwrap();
        let pcm = ClipPcm::Resident(Arc::new(
            (0..512).map(|i| (i as f32 * 0.31).sin()).collect(),
        ));
        let lane = |clip: &AudioClip| {
            ClipLane::from_samples(
                &project,
                clip,
                0,
                1000,
                MediaKey {
                    version: None,
                    path: "sample.wav".into(),
                    mtime: (1, 0),
                    size: 2048,
                },
                pcm.clone(),
                crate::audio_clip::SourceClock::bypass(1000),
            )
            .unwrap()
        };
        for (reverse, delay) in [(false, 0.0), (true, 0.0), (false, -0.003)] {
            for interpolation in [
                ClipGainInterpolation::Decibels,
                ClipGainInterpolation::LinearAmplitude,
            ] {
                for single in [false, true] {
                    let mut clip = project.audio_clip(0).unwrap().clone();
                    clip.gain_db = -4.0;
                    clip.invert = true;
                    clip.reverse = reverse;
                    clip.stereo_offset_seconds = delay;
                    clip.offset_seconds = 0.007;
                    clip.loop_seconds = 0.107;
                    clip.gain_envelope_interpolation = interpolation;
                    let point = |position| GainEnvelopePoint {
                        position,
                        gain_db: if single { -5.0 } else { 0.0 },
                        authored_position: None,
                    };
                    if single {
                        clip.gain_envelope.push(point(0.0));
                    }
                    let fixed = lane(&clip);
                    // Two identical points force the ordinary interpolating path.
                    clip.gain_envelope = vec![point(0.0), point(1.0)];
                    let curve = lane(&clip);
                    for (start, frames) in [(0, 2000), (101, 537), (1987, 24)] {
                        let mut actual = vec![0.13; frames * 2];
                        let mut expected = actual.clone();
                        fixed.mix_into(start, &mut actual).unwrap();
                        curve.mix_into(start, &mut expected).unwrap();
                        assert!(actual.iter().any(|&v| v != 0.13));
                        for (a, b) in actual.iter().zip(expected) {
                            assert_eq!(a.to_bits(), b.to_bits());
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn track_mask_prioritizes_audible_media_and_retains_masked_failures() {
        let project = oc_dsl::parse(
            r#"@project
@track masked | instrument: audio/clip
@track active | instrument: audio/clip
@audio_clip masked [1:1 - 2:1] | track: masked
  file: "missing.wav"
@audio_clip active [1:1 - 2:1] | track: active
  file: "kept.wav"
"#,
        )
        .unwrap();
        let (sent, attempts) = mpsc::channel();
        let mask = Arc::from([false, true]);
        let mut lanes = ClipLanes::load_progressively_using(
            &project,
            8_000,
            0,
            Some(Arc::clone(&mask)),
            move |project, clip, _| {
                sent.send(clip.name.clone()).unwrap();
                if clip.name == "masked" {
                    Err("masked media failed".into())
                } else {
                    Ok(ClipLane::muted(
                        clip,
                        ClipLanes::destination(project, clip).unwrap(),
                    ))
                }
            },
        )
        .unwrap();
        let timeout = Duration::from_secs(5);
        assert_eq!(attempts.recv_timeout(timeout).unwrap(), "active");
        let settle = |lanes: &mut ClipLanes| {
            let deadline = Instant::now() + timeout;
            loop {
                match lanes.ready_for(0, 128) {
                    Ok(false) => {
                        assert!(Instant::now() < deadline, "clip media did not settle");
                        std::thread::yield_now();
                    }
                    result => return result,
                }
            }
        };
        assert!(settle(&mut lanes).unwrap());
        assert!(attempts.try_recv().is_err());
        lanes.set_track_mask(None, 0);
        assert_eq!(attempts.recv_timeout(timeout).unwrap(), "masked");
        assert_eq!(settle(&mut lanes).unwrap_err(), "masked media failed");
        lanes.set_track_mask(Some(mask), 0);
        assert!(lanes.ready_for(0, 128).unwrap());
        lanes.set_track_mask(None, 0);
        assert_eq!(lanes.ready_for(0, 128).unwrap_err(), "masked media failed");
    }

    #[test]
    fn dropping_graph_cancels_in_flight_preparation_and_skips_queued_clips() {
        let project = oc_dsl::parse(
            r#"@project "Cancellation"
  tempo: 120
@audio_clip first [1:1 - 2:1] | track: tape
  file: "clip.wav"
@audio_clip later [2:1 - 3:1] | track: tape
  file: "clip.wav"
@track tape | instrument: audio/clip
"#,
        )
        .unwrap();
        let (started, attempts) = mpsc::channel();
        let gate = Arc::new(std::sync::Mutex::new(()));
        let owner = gate.clone();
        let _held = owner.lock().unwrap();
        let (finished, outcome) = mpsc::channel();
        let timeout = Duration::from_secs(5);
        let graph = ClipLanes::load_progressively_using(
            &project,
            8000,
            0,
            None,
            move |_, clip, cancellation| {
                started.send(clip.name.clone()).unwrap();
                let result = cancellation.lock(&gate);
                finished.send(result.is_err()).unwrap();
                drop(result?);
                Err("Unexpected preparation after cancellation".into())
            },
        )
        .unwrap();
        assert_eq!(attempts.recv_timeout(timeout).unwrap(), "first");
        drop(graph);
        assert!(outcome.recv_timeout(timeout).unwrap());
        assert_eq!(
            attempts.recv_timeout(timeout),
            Err(mpsc::RecvTimeoutError::Disconnected)
        );
    }

    #[test]
    fn seeking_prioritizes_the_pending_clip_and_requeues_interrupted_work() {
        let project = oc_dsl::parse(
            r#"@project "Seek"
  tempo: 120
@audio_clip first [1:1 - 2:1] | track: tape
  file: "first.wav"
@audio_clip middle [2:1 - 2:4] | track: tape
  file: "middle.wav"
@audio_clip target [3:1 - 4:1] | track: tape
  file: "target.wav"
@track tape | instrument: audio/clip
"#,
        )
        .unwrap();
        let (started, attempts) = mpsc::channel();
        let gate = Arc::new(std::sync::Mutex::new(()));
        let owner = Arc::clone(&gate);
        let held = owner.lock().unwrap();
        let timeout = Duration::from_secs(5);
        let mut lanes = ClipLanes::load_progressively_using(
            &project,
            8000,
            0,
            None,
            move |_, clip, cancellation| {
                started.send(clip.name.clone()).unwrap();
                let _held = (clip.name == "first")
                    .then(|| cancellation.lock(&gate))
                    .transpose()?;
                Ok(ClipLane::muted(clip, 0))
            },
        )
        .unwrap();
        assert_eq!(attempts.recv_timeout(timeout).unwrap(), "first");
        assert!(!lanes.ready_for(0, 1).unwrap());

        // The seek lands just before the target. The first DSP block still
        // needs that clip, even though the playhead itself is outside it.
        assert!(!lanes.ready_for(31_999, 32_002).unwrap());
        assert_eq!(attempts.recv_timeout(timeout).unwrap(), "target");
        let started = Instant::now();
        while !lanes.ready_for(31_999, 32_002).unwrap() {
            assert!(
                started.elapsed() < timeout,
                "the seek target stayed blocked"
            );
            std::thread::sleep(Duration::from_millis(1));
        }

        assert!(!lanes.ready_for(0, 1).unwrap());
        loop {
            let name = attempts.recv_timeout(timeout).unwrap();
            if name == "first" {
                break;
            }
            assert_eq!(name, "middle");
        }
        drop(held);
        let started = Instant::now();
        while !lanes.ready_for(0, 1).unwrap() {
            assert!(
                started.elapsed() < timeout,
                "the interrupted clip did not retry"
            );
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    #[test]
    fn progressive_preparation_retries_scratch_contention_and_loads_other_clips_first() {
        let root = tempfile::tempdir().unwrap();
        let mut wav = hound::WavWriter::create(
            root.path().join("clip.wav"),
            hound::WavSpec {
                channels: 2,
                sample_rate: 8000,
                bits_per_sample: 16,
                sample_format: hound::SampleFormat::Int,
            },
        )
        .unwrap();
        for _ in 0..800 {
            wav.write_sample(4096_i16).unwrap();
        }
        wav.finalize().unwrap();
        let project = oc_dsl::parse(
            r#"@project "Retry"
  tempo: 120
@audio_clip first [1:1 - 2:1] | track: tape
  file: "clip.wav"
@audio_clip later [2:1 - 3:1] | track: tape
  file: "clip.wav"
@audio_clip missing [3:1 - 4:1] | track: tape
  file: "missing.wav"
@track tape | instrument: audio/clip
"#,
        )
        .unwrap();
        let scratch = Arc::new(ScratchDisk::new(32));
        let blocked = scratch.reserve(32).unwrap();
        let too_large = scratch.reserve(33).err().unwrap();
        assert!(!too_large.scratch_busy);
        let (sender, attempted) = mpsc::channel();
        let cache = MediaCache::new(None, 1 << 20, 0);
        let derived = DerivedCache::new(None, 1 << 20, 0);
        let mut lanes = ClipLanes::load_progressively_using(
            &project,
            8000,
            0,
            None,
            move |project, clip, cancellation| {
                sender.send(clip.name.clone()).unwrap();
                let _lease = if clip.name == "first" {
                    Some(scratch.reserve(16)?)
                } else {
                    None
                };
                ClipLanes::load_selection(
                    &cache,
                    &derived,
                    project,
                    8000,
                    Some(root.path()),
                    &[clip],
                    cancellation,
                )
                .map(|mut lanes| lanes.remove(0))
            },
        )
        .unwrap();
        let timeout = Duration::from_secs(5);
        assert_eq!(attempted.recv_timeout(timeout).unwrap(), "first");
        loop {
            let name = attempted.recv_timeout(timeout).unwrap();
            if name == "later" {
                break;
            }
            assert_eq!(name, "first");
        }
        loop {
            let name = attempted.recv_timeout(timeout).unwrap();
            if name == "missing" {
                break;
            }
            assert_eq!(name, "first");
        }
        assert!(!lanes.ready_for(0, 1).unwrap());
        drop(blocked);

        let start = Instant::now();
        while !lanes.ready_for(0, 1).unwrap() {
            assert!(
                start.elapsed() < timeout,
                "retry did not publish the opening clip"
            );
            std::thread::sleep(Duration::from_millis(1));
        }
        assert!(lanes.ready_for(16_000, 16_001).unwrap());
        let missing = lanes.ready_for(32_000, 32_001).unwrap_err();
        assert!(missing.contains("missing.wav"), "{missing}");
        assert!(
            attempted.try_iter().all(|name| name == "first"),
            "permanent errors should not be retried"
        );
        let mut tracks = vec![vec![0.0; 16]];
        lanes.mix_into(0, &mut tracks).unwrap();
        assert!(tracks[0].iter().all(|sample| *sample != 0.0));
    }
}
