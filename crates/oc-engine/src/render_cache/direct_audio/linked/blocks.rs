//! Independent disk bake blocks and exact continuous musical windows.
//! Each path preserves its own history, overlap and cache identity.
use super::*;
use crate::media_cache::PlaybackSource;
use crate::stretch::{BLOCK_FRAMES, OVERLAP_FRAMES, SpoolSegment, StretchPlan, blend_overlap};

pub(super) fn eligible(clip: &AudioClip) -> bool {
    matches!(
        clip.stretch_mode,
        StretchMode::Musical | StretchMode::Percussive
    ) && !clip.bypass_processing
        && clip.warp_markers.is_empty()
        && !clip.preserve_formants
        && clip.formant == 0.0
        && (clip.stretch != 1.0 || clip.tempo_follow || clip.pitch != 0.0)
}

impl Reader<'_> {
    pub(super) fn mix_blocks(
        &self,
        clip: &AudioClip,
        start: u64,
        buffer: &mut [f32],
        source: PlaybackSource,
        plan: StretchPlan,
        generation: u64,
    ) -> Result<bool, String> {
        let output = plan.output_frames(source.frames, self.rate);
        let bytes = output.saturating_mul(8);
        if !eligible(clip) || plan.is_bypass() || output <= BLOCK_FRAMES {
            return Ok(false);
        }
        if source.resident && bytes <= self.derived.memory_cap() {
            return self.mix_continuous(clip, start, buffer, source, plan, generation);
        }
        let (native, native_rate) = source.native_view();
        // Bound the extra native-rate read behind the pitch resampler.
        if native_rate == 0 || native_rate > self.rate.saturating_mul(2) {
            return Ok(false);
        }
        let quality = resample::render_quality(self.project);
        let key = StretchKey::for_clip(source.key(), self.rate, &plan, quality, clip);
        if !self.derived.block_spool_missing(&key, bytes) {
            return Ok(false);
        }
        let offset = (clip.offset_seconds * f64::from(self.rate)).round() as usize;
        if offset >= output {
            return Ok(true);
        }
        let selection = {
            let mut windows = self.windows.borrow_mut();
            windows.select(Selection {
                generation,
                key,
                owner: source.weak_owner(),
            });
            windows
                .key
                .clone()
                .ok_or("Missing musical block selection")?
        };
        let segment = SpoolSegment {
            source: 0..plan.pitched_frames(source.frames, self.rate),
            output,
        };
        let media = Blocks {
            segment,
            plan: &plan,
            native,
            native_rate,
            rate: self.rate,
            project_frames: source.frames,
            quality,
            windows: &self.windows,
            selection,
            shared: self.shared,
            cancel: self.cancel,
        };
        let clock = SourceClock::from_plan(&plan, self.rate, clip, source.frames);
        PlacementMix::new(self.project, clip, self.rate, media, clock)?.mix_into(start, buffer)?;
        self.cancel.check()?;
        Ok(true)
    }

    fn mix_continuous(
        &self,
        clip: &AudioClip,
        start: u64,
        buffer: &mut [f32],
        source: PlaybackSource,
        plan: StretchPlan,
        generation: u64,
    ) -> Result<bool, String> {
        let output = plan.output_frames(source.frames, self.rate);
        // One contiguous read. Keep small repeated chops, full renders and
        // multi-read effects on the complete derived cache. Bound both the
        // onset scan and the temporary output even with a large cache.
        if plan.mode != StretchMode::Musical
            || plan.pitch_rate != 0
            || clip.loop_seconds != 0.0
            || clip.stereo_offset_seconds != 0.0
            || buffer.len() / 2 > output / 2
            || source.frames > (2 << 20)
            || audio_clip::range_frames(self.project, clip, self.rate)?.1 < BLOCK as u64
        {
            return Ok(false);
        }
        let quality = resample::render_quality(self.project);
        let key = StretchKey::for_clip(source.key(), self.rate, &plan, quality, clip);
        if !self.derived.resident_bake_missing(&key) {
            return Ok(false);
        }
        let selection = {
            let mut windows = self.windows.borrow_mut();
            windows.select(Selection {
                generation,
                key,
                owner: source.weak_owner(),
            });
            windows.key.clone().ok_or("Missing musical selection")?
        };
        let (_, samples) = self
            .media
            .convert_source(source, quality, self.cancel)
            .map_err(|error| {
                error.context(format!(
                    "audio clip '{}': cannot decode {}",
                    clip.name,
                    selection.key.media.path.display()
                ))
            })?;
        let media = Continuous {
            output,
            ratio: plan.ratio,
            samples: samples.bake_input(self.cancel)?,
            selection,
            derived: self.derived,
            cancel: self.cancel,
        };
        let clock = SourceClock::from_plan(&plan, self.rate, clip, samples.frames());
        PlacementMix::new(self.project, clip, self.rate, media, clock)?.mix_into(start, buffer)?;
        self.cancel.check()?;
        Ok(true)
    }

    // A nonzero mono window usually needs a stereo witness elsewhere on the
    // track. For one repeated musical source we can prove the entire sum mono
    // from the project-rate input. Both sides run the same FFT, phase update
    // and splice with shared anchors. Placement trims never separate them.
    pub(in crate::render_cache::direct_audio) fn proves_musical_mono(
        &self,
        bounds: &[(u64, u64, &AudioClip)],
        start: u64,
        after: u64,
    ) -> Result<bool, String> {
        let Some(selection) = self.windows.borrow().key.clone() else {
            return Ok(false);
        };
        let Some(&(_, _, first)) = bounds.iter().find(|&&(a, b, _)| a < start || b > after) else {
            return Ok(false);
        };
        if selection.key.mode != StretchMode::Musical {
            return Ok(false);
        }
        for &(_, _, clip) in bounds {
            self.cancel.check()?;
            if clip.file != first.file
                || clip.source_slice.is_some()
                || clip.stretch_mode != StretchMode::Musical
                || clip.stretch != first.stretch
                || !eligible(clip)
                || clip.tempo_follow
                || clip.pitch != 0.0
                || clip.loop_seconds != 0.0
                || clip.stereo_offset_seconds != 0.0
                || clip.gain_db != 0.0
                || !clip.gain_envelope.is_empty()
                || clip.fade_in_seconds != 0.0
                || clip.fade_out_seconds != 0.0
                || clip.crossfade_seconds != 0.0
                || audio_clip::validate_mix(clip).is_err()
            {
                return Ok(false);
            }
        }
        // Revalidate the sole path and current owner. All placements have
        // identical rate and transform inputs independent of their lengths.
        let path = audio_clip::media_path(first, self.root)?;
        let context = |error: crate::clip_pcm::ClipPreparationError| {
            error.context(format!(
                "audio clip '{}': cannot decode {}",
                first.name,
                path.display()
            ))
        };
        let source = self
            .media
            .playback_source(&path, self.rate, None, self.cancel)
            .map_err(context)?;
        let plan = crate::stretch::resolve(self.project, first, self.rate, source.frames)?;
        let quality = resample::render_quality(self.project);
        let key = StretchKey::for_clip(source.key(), self.rate, &plan, quality, first);
        if !source.resident
            || source.frames > (2 << 20)
            || plan
                .output_frames(source.frames, self.rate)
                .saturating_mul(8)
                > self.derived.memory_cap()
            || !selection.matches(&Selection {
                generation: self.derived.tape_generation(),
                key,
                owner: source.weak_owner(),
            })
            || !self.derived.resident_bake_missing(&selection.key)
        {
            return Ok(false);
        }
        let (_, ClipPcm::Resident(samples)) = self
            .media
            .convert_source(source, quality, self.cancel)
            .map_err(context)?
        else {
            return Ok(false);
        };
        // Once per track, never per placement. Signed zero affects phase.
        // Limit magnitudes so neither synthesis nor overlapping sums can overflow.
        for block in samples.chunks(BLOCK * 2) {
            self.cancel.check()?;
            if !block
                .chunks_exact(2)
                .all(|p| p[0].to_bits() == p[1].to_bits() && p[0].abs() <= 4.0)
            {
                return Ok(false);
            }
        }
        Ok(true)
    }
}

struct Continuous<'a> {
    output: usize,
    ratio: f64,
    samples: Arc<Vec<f32>>,
    selection: Arc<Selection>,
    derived: &'a DerivedCache,
    cancel: ClipCancellation<'a>,
}

impl PlacementSource for Continuous<'_> {
    fn frames(&self) -> usize {
        self.output
    }

    fn visit(
        &self,
        source: usize,
        frames: usize,
        mut visit: impl FnMut(usize, &[f32]),
    ) -> Result<(), String> {
        let end = source
            .checked_add(frames)
            .filter(|&n| n <= self.output)
            .ok_or("Invalid musical window")?;
        let render = |range| {
            crate::phase_vocoder::continuous_window(&self.samples, self.ratio, range, self.cancel)
        };
        let mut scratch = None;
        let mut pos = source;
        while pos < end {
            self.cancel.check()?;
            let span = self.derived.read_tape(&self.selection, pos..end, |gap| {
                // A fragmented history must never repeat whole-source onset
                // analysis for each hole. Publish only the missing intervals.
                let samples = if gap == (source..end) {
                    render(gap)?
                } else {
                    let all = scratch
                        .get_or_insert_with(|| render(source..end))
                        .as_ref()
                        .map_err(Clone::clone)?;
                    all[(gap.start - source) * 2..(gap.end - source) * 2].to_vec()
                };
                self.cancel.check()?;
                Ok(Arc::new(samples))
            })?;
            let data = span.slice(pos, end);
            visit(pos - source, data);
            pos += data.len() / 2;
        }
        Ok(())
    }
}

struct Blocks<'a> {
    segment: SpoolSegment,
    plan: &'a StretchPlan,
    native: ClipPcm,
    native_rate: u32,
    rate: u32,
    project_frames: usize,
    quality: ResampleQuality,
    windows: &'a RefCell<Windows>,
    selection: Arc<Selection>,
    shared: &'a Shared,
    cancel: ClipCancellation<'a>,
}

impl Blocks<'_> {
    fn read(&self, frames: Range<usize>) -> Result<Vec<f32>, String> {
        let pitch = if self.plan.pitch_rate == 0 {
            self.rate
        } else {
            self.plan.pitch_rate
        };
        // Preserve both absolute sinc clocks, halos and intermediate f32 rounding.
        let read = |range| {
            resample::resample_read_window(
                self.project_frames,
                self.rate,
                pitch,
                self.quality,
                range,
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
        };
        // Split long reads, never the DSP block. At +24 semitones each
        // pitched frame may require four project frames, then twice as
        // many native frames. Keep cancellation between bounded reads.
        let chunk = if self.plan.pitch_ratio > 1.5 {
            BLOCK
        } else {
            4 * BLOCK
        };
        if frames.len() <= chunk {
            return read(frames);
        }
        let mut input = Vec::with_capacity(frames.len() * 2);
        for first in (frames.start..frames.end).step_by(chunk) {
            self.cancel.check()?;
            input.extend(read(first..frames.end.min(first + chunk))?);
        }
        Ok(input)
    }

    // Two padded blocks per track reader (under 3 MiB), never a partial disk
    // bake or a cross-request hit. Windows::select binds both to the decode.
    fn block(&self, start: usize) -> Result<Arc<Vec<f32>>, String> {
        self.cancel.check()?;
        let mut windows = self.windows.borrow_mut();
        if let Some(span) = windows.spans.iter().find(|s| s.range.start == start) {
            return Ok(span.samples.clone());
        }
        let end = (start + BLOCK_FRAMES).min(self.segment.output);
        let padded_end = (end + OVERLAP_FRAMES).min(self.segment.output);
        let samples =
            self.shared
                .read_block(&self.selection, start..padded_end, self.cancel, || {
                    #[cfg(test)]
                    super::tests::BLOCK_READS.with(|reads| reads.set(reads.get() + 1));
                    self.segment
                        .block(self.plan, start, self.rate, self.cancel, |range| {
                            self.read(range)
                        })
                })?;
        self.cancel.check()?;
        if windows.spans.len() == 2 {
            windows.spans.pop_front();
        }
        windows.spans.push_back(Span {
            range: start..start + samples.len() / 2,
            samples: samples.clone(),
        });
        Ok(samples)
    }
}

impl PlacementSource for Blocks<'_> {
    fn frames(&self) -> usize {
        self.segment.output
    }

    fn visit(
        &self,
        source: usize,
        frames: usize,
        mut visit: impl FnMut(usize, &[f32]),
    ) -> Result<(), String> {
        let end = source
            .checked_add(frames)
            .filter(|&n| n <= self.frames())
            .ok_or("Invalid stretch window")?;
        let mut pos = source;
        while pos < end {
            let start = pos / BLOCK_FRAMES * BLOCK_FRAMES;
            let block = self.block(start)?;
            let until = end.min(start + BLOCK_FRAMES);
            if start > 0 && pos - start < OVERLAP_FRAMES {
                // The predecessor's *padding* follows its entire written block.
                // Its own faded head cannot reach this padding. The final short
                // block uses the actual tail length, never the requested length.
                let earlier = self.block(start - BLOCK_FRAMES)?;
                let tail = &earlier[BLOCK_FRAMES * 2..];
                let mut head = block[..tail.len()].to_vec();
                blend_overlap(&mut head, tail);
                let next = until.min(start + tail.len() / 2);
                visit(pos - source, &head[(pos - start) * 2..(next - start) * 2]);
                pos = next;
            }
            while pos < until {
                self.cancel.check()?;
                let next = until.min(pos + BLOCK);
                visit(pos - source, &block[(pos - start) * 2..(next - start) * 2]);
                pos = next;
            }
        }
        Ok(())
    }
}
