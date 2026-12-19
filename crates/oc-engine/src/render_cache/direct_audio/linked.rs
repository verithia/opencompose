//! Independent tape reads for the direct, history-free audio pass only.
//! A native crop runs before rate conversion. The second converter's rates
//! are the *complete* project-rate and baked frame counts, just as in a bake.
//! Keep both sinc filters and both rounding steps even for a very short seek.
use crate::audio_clip::{self, SourceClock};
use crate::clip_lane::PlacementMix;
use crate::clip_pcm::{ClipCancellation, ClipPcm, PlacementSource};
use crate::derived_cache::tape::{Selection, Span};
use crate::derived_cache::{DerivedCache, StretchKey};
use crate::media_cache::{DirectSource, MediaCache, MediaEntry, MediaKey};
use crate::resample::{self, ResampleQuality};
use crate::stretch::StretchPlan;
use oc_dsl::ast::{AudioClip, Project, StretchMode};
use std::cell::RefCell;
use std::ops::Range;
use std::path::Path;
use std::sync::{Arc, Mutex, Weak};

mod blocks;

const BLOCK: usize = 16_384;

fn eligible(clip: &AudioClip) -> bool {
    clip.stretch_mode == StretchMode::Varispeed
        && !clip.bypass_processing
        && clip.pitch == 0.0
        && !clip.preserve_formants
        && clip.formant == 0.0
        && clip.warp_markers.is_empty()
        && (clip.tempo_follow || clip.stretch != 1.0)
}

fn independent_windows(clip: &AudioClip) -> bool {
    eligible(clip) || blocks::eligible(clip)
}

struct TapeSource<'a> {
    native: ClipPcm,
    native_rate: u32,
    project_frames: usize,
    key: &'a MediaKey,
    owner: Weak<MediaEntry>,
    resident: bool,
}

enum WholeSourceReason {
    Container,
    Transform,
}

impl WholeSourceReason {
    fn record(self) {
        let (counter, reason) = match self {
            Self::Container => (
                "media.direct.fallback_container",
                "container has no qualified PCM range",
            ),
            Self::Transform => (
                "media.direct.fallback_transform",
                "transform has no independent native window",
            ),
        };
        log::trace!(target: "oc_engine::media", "Direct clip uses ordinary whole-source preparation: {reason}");
        if let Some(counter) = oc_diag::perf_counter(counter) {
            counter.add(1);
        }
    }
}

pub(super) struct Reader<'a> {
    windows: RefCell<Windows>,
    shared: &'a Shared,
    media: &'a MediaCache,
    derived: &'a DerivedCache,
    project: &'a Project,
    rate: u32,
    root: Option<&'a Path>,
    cancel: ClipCancellation<'a>,
}

impl<'a> Reader<'a> {
    pub(super) fn new(
        project: &'a Project,
        rate: u32,
        root: Option<&'a Path>,
        cancel: ClipCancellation<'a>,
        shared: &'a Shared,
    ) -> Self {
        Self {
            windows: Default::default(),
            shared,
            media: crate::media_cache::shared(),
            derived: crate::derived_cache::shared(),
            project,
            rate,
            root,
            cancel,
        }
    }

    /// A placement beginning after the requested window still needs source
    /// validation. An unprocessed source needs no playback PCM until a later
    /// render or width witness actually overlaps it.
    pub(super) fn try_skip_future(&self, clip: &AudioClip) -> Result<bool, String> {
        if independent_windows(clip) {
            // Independent transformed windows already skipped disjoint media.
            return Ok(true);
        }
        // Without tempo-follow or warp, the plan doesn't depend on the
        // source length. Use a nonempty length so an empty-media bypass
        // cannot qualify a clip that needs whole-source processing.
        if clip.tempo_follow
            || !clip.warp_markers.is_empty()
            || !crate::stretch::resolve(self.project, clip, self.rate, 1)
                .is_ok_and(|plan| plan.is_bypass())
        {
            return Ok(false);
        }
        self.cancel.check()?;
        let frames = audio_clip::validate_disjoint_media(
            self.media,
            clip,
            self.rate,
            self.root,
            self.cancel,
        )?;
        // The ranged mix can reject lengths outside its tape frame domain.
        // Let it make the same decision as an overlapping mix.
        if u32::try_from(frames).is_err() {
            return Ok(false);
        }
        let offset = (clip.offset_seconds * f64::from(self.rate)).round() as usize;
        if offset < frames {
            audio_clip::stereo_offset_frames(clip, self.rate)?;
        }
        Ok(true)
    }

    pub(super) fn mix(
        &self,
        buffer: &mut [f32],
        start: u64,
        clip: &AudioClip,
    ) -> Result<(), String> {
        if clip.muted {
            return Ok(());
        }
        let transformed = independent_windows(clip);
        if transformed {
            let (from, length) = audio_clip::range_frames(self.project, clip, self.rate)
                .map_err(|error| format!("audio clip '{}': {error}", clip.name))?;
            if from >= start.saturating_add((buffer.len() / 2) as u64)
                || from.saturating_add(length) <= start
            {
                return Ok(());
            }
        }
        self.cancel.check()?;
        audio_clip::validate_mix(clip)?;
        let path = audio_clip::media_path(clip, self.root)?;
        let source = self
            .media
            .direct_source(&path, self.rate, clip, self.cancel)
            .map_err(|error| {
                error.context(format!(
                    "audio clip '{}': cannot decode {}",
                    clip.name,
                    path.display()
                ))
            })?;
        match source {
            DirectSource::PreferCache => {}
            DirectSource::WholeSource => WholeSourceReason::Container.record(),
            DirectSource::Ranged {
                key,
                native,
                native_rate,
                project_frames,
            } => {
                let plan = crate::stretch::resolve(self.project, clip, self.rate, project_frames)?;
                if (plan.is_bypass() || (eligible(clip) && plan.is_linked()))
                    && self.mix_tape(
                        clip,
                        start,
                        buffer,
                        &plan,
                        TapeSource {
                            native,
                            native_rate,
                            project_frames,
                            key: &key,
                            owner: Weak::new(),
                            resident: false,
                        },
                        self.derived.tape_generation(),
                    )?
                {
                    return Ok(());
                }
                WholeSourceReason::Transform.record();
            }
        }
        if transformed && self.try_mix(clip, start, buffer)? {
            return Ok(());
        }
        let (_, audio, clock) = audio_clip::clip_playback_pcm_with_cancel(
            self.media,
            self.derived,
            self.project,
            clip,
            self.rate,
            self.root,
            self.cancel,
        )?;
        let offset = (clip.offset_seconds * f64::from(self.rate)).round() as usize;
        if offset >= audio.frames() {
            return Ok(());
        }
        PlacementMix::new(self.project, clip, self.rate, audio, clock)?.mix_cancellable(
            start,
            buffer,
            self.cancel,
        )
    }

    /// A refusal to optimize happens before any sample is mixed. Actual
    /// preparation, cancellation and read failures propagate to the caller.
    fn try_mix(&self, clip: &AudioClip, start: u64, buffer: &mut [f32]) -> Result<bool, String> {
        self.cancel.check()?;
        audio_clip::validate_mix(clip)?;
        let path = audio_clip::media_path(clip, self.root)?;
        let generation = self.derived.tape_generation();
        let source = self
            .media
            .clip_playback_source(&path, self.rate, clip, self.cancel)
            .map_err(|error| {
                error.context(format!(
                    "audio clip '{}': cannot decode {}",
                    clip.name,
                    path.display()
                ))
            })?;
        let plan = crate::stretch::resolve(self.project, clip, self.rate, source.frames)?;
        if !plan.is_linked() {
            return self.mix_blocks(clip, start, buffer, source, plan, generation);
        }
        let (native, native_rate) = source.native_view();
        self.mix_tape(
            clip,
            start,
            buffer,
            &plan,
            TapeSource {
                native,
                native_rate,
                project_frames: source.frames,
                key: source.key(),
                owner: source.weak_owner(),
                resident: source.resident,
            },
            generation,
        )
    }

    fn mix_tape(
        &self,
        clip: &AudioClip,
        start: u64,
        buffer: &mut [f32],
        plan: &StretchPlan,
        source: TapeSource<'_>,
        generation: u64,
    ) -> Result<bool, String> {
        if plan.pitch_rate != 0
            || plan.preserve_formants
            || plan.formant_cents != 0.0
            || !plan.warp.is_empty()
        {
            return Ok(false);
        }
        let (input, output) = crate::stretch::varispeed_rates(source.project_frames, plan.ratio)?;
        // Let the normal cache amortize short, resident one-shot sounds
        // across repeated placements. Avoid requiring scratch disk to do so.
        if output as usize <= BLOCK
            && source.resident
            && (output as usize).saturating_mul(8) <= self.derived.memory_cap()
        {
            return Ok(false);
        }
        let TapeSource {
            native,
            native_rate,
            key,
            owner,
            ..
        } = source;
        // Keep both halos bounded even for extreme input rate metadata.
        if native_rate == 0 || native_rate > self.rate.saturating_mul(64) {
            return Ok(false);
        }
        let offset = (clip.offset_seconds * f64::from(self.rate)).round() as usize;
        if offset >= output as usize {
            return Ok(true);
        }
        let quality = resample::render_quality(self.project);
        let key = StretchKey::for_clip(key, self.rate, plan, quality, clip);
        let baked = (!plan.is_bypass())
            .then(|| self.derived.lookup(&key))
            .flatten();
        self.windows.borrow_mut().select(Selection {
            generation,
            key,
            owner,
        });
        let tape = Tape {
            derived: self.derived,
            native,
            native_rate,
            rate: self.rate,
            input,
            output,
            quality,
            baked,
            windows: &self.windows,
            shared: self.shared,
            cancel: self.cancel,
        };
        let clock = SourceClock::from_plan(plan, self.rate, clip, source.project_frames);
        PlacementMix::new(self.project, clip, self.rate, tape, clock)?.mix_into(start, buffer)?;
        self.cancel.check()?;
        Ok(true)
    }
}

struct Slot {
    selection: Arc<Selection>,
    range: Range<usize>,
    samples: Arc<Mutex<Option<Arc<Vec<f32>>>>>,
}

struct CacheQueue<'a> {
    slots: &'a Mutex<std::collections::VecDeque<Slot>>,
    capacity: usize,
}

// One bounded scratch table per direct pass, shared by its track readers.
// Never persists across requests. Only an exact duplicate waits for a worker.
// Reads, cancellation and conversion happen outside the table lock.
pub(super) struct Shared {
    capacity: usize,
    slots: Mutex<std::collections::VecDeque<Slot>>,
    block_capacity: usize,
    block_slots: Mutex<std::collections::VecDeque<Slot>>,
}

impl Shared {
    pub(super) fn new(tracks: usize, budget: usize) -> Self {
        // At most 64 full stereo tape blocks and never more than 1/16 of
        // the configured derived RAM budget, even when caches are disabled.
        let capacity = if tracks > 1 {
            (budget / 16 / (BLOCK * 8)).min(64)
        } else {
            0
        };
        // Musical blocks use the stretcher's larger DSP block; keep their
        // separate budget honest rather than counting them as tape blocks.
        let block_capacity = if tracks > 1 {
            (budget / 16 / ((crate::stretch::BLOCK_FRAMES + crate::stretch::OVERLAP_FRAMES) * 8))
                .min(64)
        } else {
            0
        };
        Self {
            capacity,
            slots: Mutex::default(),
            block_capacity,
            block_slots: Mutex::default(),
        }
    }

    fn read(
        &self,
        key: &Arc<Selection>,
        range: Range<usize>,
        tape: &Tape<'_>,
    ) -> Result<Arc<Vec<f32>>, String> {
        let cancel = tape.cancel;
        self.read_or(
            CacheQueue {
                slots: &self.slots,
                capacity: self.capacity,
            },
            key,
            range,
            cancel,
            BLOCK * 2,
            |range| tape.read(range),
        )
    }

    /// Share complete processed blocks across clips of one source and
    /// transformation. The selection carries the source owner, generation and
    /// full stretch identity; the absolute range keeps different blocks apart.
    fn read_block(
        &self,
        key: &Arc<Selection>,
        range: Range<usize>,
        cancel: ClipCancellation<'_>,
        produce: impl FnOnce() -> Result<Vec<f32>, String>,
    ) -> Result<Arc<Vec<f32>>, String> {
        self.read_or(
            CacheQueue {
                slots: &self.block_slots,
                capacity: self.block_capacity,
            },
            key,
            range,
            cancel,
            usize::MAX,
            |_| produce(),
        )
    }

    fn read_or(
        &self,
        cache: CacheQueue<'_>,
        key: &Arc<Selection>,
        range: Range<usize>,
        cancel: ClipCancellation<'_>,
        cache_limit: usize,
        produce: impl FnOnce(Range<usize>) -> Result<Vec<f32>, String>,
    ) -> Result<Arc<Vec<f32>>, String> {
        if cache.capacity == 0 {
            return produce(range).map(Arc::new);
        }
        let pending = {
            let mut slots = cache.slots.lock().unwrap_or_else(|e| e.into_inner());
            let slot = if let Some(i) = slots
                .iter()
                .position(|s| s.range == range && s.selection.matches(key))
            {
                slots.remove(i).ok_or("Missing shared slot")?
            } else {
                if slots.len() == cache.capacity {
                    slots.pop_front();
                }
                Slot {
                    selection: key.clone(),
                    range: range.clone(),
                    samples: Default::default(),
                }
            };
            let pending = slot.samples.clone();
            slots.push_back(slot);
            pending
        };
        let mut samples = cancel.lock(&pending)?;
        cancel.check()?;
        if let Some(samples) = samples.as_ref() {
            return Ok(samples.clone());
        }
        let data = Arc::new(produce(range)?);
        cancel.check()?;
        if data.capacity() <= cache_limit {
            *samples = Some(data.clone());
        }
        Ok(data)
    }
}

// Chopped placements often refer to overlapping parts of one tape.
// Keep a local overlap index even when cross-track reuse is disabled.
// Eight spans cost at most 1 MiB per active worker. Read no extra frames.
const SPANS: usize = 8;

#[derive(Default)]
struct Windows {
    key: Option<Arc<Selection>>,
    spans: std::collections::VecDeque<Span>,
}

impl Windows {
    fn select(&mut self, key: Selection) {
        if self
            .key
            .as_ref()
            .is_none_or(|current| !current.matches(&key))
        {
            self.spans.clear();
            self.key = Some(Arc::new(key));
        }
    }

    fn covered_or_read(
        &mut self,
        first: usize,
        mut end: usize,
        tape: &Tape<'_>,
    ) -> Result<&[f32], String> {
        // Never read past the next cached boundary. A retained span
        // may cover more than requested, so slice it before placement.
        if let Some(i) = self
            .spans
            .iter()
            .position(|span| span.range.contains(&first))
        {
            return Ok(self.spans[i].slice(first, end));
        }
        for span in &self.spans {
            if span.range.start > first {
                end = end.min(span.range.start);
            }
        }
        let key = self.key.as_ref().ok_or("Missing tape selection")?;
        let read = |range| {
            let data = tape.shared.read(key, range, tape)?;
            tape.cancel.check()?;
            Ok::<_, String>(data)
        };
        let span = if tape.native.is_resident() {
            tape.derived.read_tape(key, first..end, read)?
        } else {
            Span {
                range: first..end,
                samples: read(first..end)?,
            }
        };
        if self.spans.len() == SPANS {
            self.spans.pop_front();
        }
        self.spans.push_back(span);
        self.spans
            .back()
            .map(|s| s.slice(first, end))
            .ok_or_else(|| "Empty tape history".into())
    }
}

struct Tape<'a> {
    derived: &'a DerivedCache,
    native: ClipPcm,
    native_rate: u32,
    rate: u32,
    input: u32,
    output: u32,
    quality: ResampleQuality,
    baked: Option<Arc<Vec<f32>>>,
    windows: &'a RefCell<Windows>,
    shared: &'a Shared,
    cancel: ClipCancellation<'a>,
}

impl Tape<'_> {
    fn read(&self, frames: Range<usize>) -> Result<Vec<f32>, String> {
        #[cfg(test)]
        tests::READS.with(|reads| reads.set(reads.get() + frames.len()));
        if self.native_rate == self.rate {
            return resample::resample_pcm_window(
                &self.native,
                self.input,
                self.output,
                self.quality,
                frames,
                self.cancel,
            );
        }
        resample::resample_read_window(
            self.input as usize,
            self.input,
            self.output,
            self.quality,
            frames,
            self.cancel,
            |range| {
                resample::resample_pcm_window(
                    &self.native,
                    self.native_rate,
                    self.rate,
                    self.quality,
                    range,
                    self.cancel,
                )
            },
        )
    }
}

impl PlacementSource for Tape<'_> {
    fn frames(&self) -> usize {
        self.output as usize
    }

    fn visit(
        &self,
        source: usize,
        frames: usize,
        mut visit: impl FnMut(usize, &[f32]),
    ) -> Result<(), String> {
        // At the fastest allowed speed a project-rate span is up to four
        // times longer. Shrink the block for high-rate native spools too.
        let block = ((BLOCK as u64 * u64::from(self.rate)) / u64::from(self.native_rate))
            .clamp(1, BLOCK as u64) as usize;
        for offset in (0..frames).step_by(block) {
            self.cancel.check()?;
            let first = source + offset;
            let end = first + (frames - offset).min(block);
            if let Some(baked) = &self.baked {
                let samples = baked
                    .get(first * 2..end * 2)
                    .ok_or("Invalid cached tape extent")?;
                visit(offset, samples);
                continue;
            }
            let mut windows = self.windows.borrow_mut();
            let mut pos = first;
            while pos < end {
                self.cancel.check()?;
                let data = windows.covered_or_read(pos, end, self)?;
                visit(pos - source, data);
                pos += data.len() / 2;
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests;
