//! Range-only stem capture on the offline graph's block path.
//!
//! Source batches own their width witnesses, latency and DSP history. Retain
//! only the intersection of each processed tap with the requested clock span.
//! These buffers never enter the whole-timeline cache.
use super::*;
use crate::graph::StemCapture;
use crate::render_memory::PcmBudget;
use clock::RangeClock;
use std::ops::Range;

pub(super) struct StemWindow {
    pub(super) span: Range<usize>,
    selected: Vec<bool>,
    tracks: Vec<(usize, String, Vec<f32>)>,
}

impl StemWindow {
    pub(super) fn frames(&self) -> usize {
        self.span.len()
    }

    pub(super) fn includes(&self, index: usize) -> bool {
        self.selected[index]
    }

    // A later note can change the width and hence the pan law. Ask the
    // source planner for proven live spans across the complete program.
    pub(super) fn source_demand(&self, frames: u64) -> Vec<Range<u64>> {
        self.selected
            .iter()
            .map(|&keep| 0..if keep { frames } else { 0 })
            .collect()
    }

    pub(super) fn tap_end(&self, clock: Option<&RangeClock>) -> usize {
        let Some(clock) = clock else {
            return self.span.end;
        };
        let end = self.span.end.min(clock.captured_end_frame() as usize);
        let trim = clock
            .tracks
            .iter()
            .map(|track| track.tap_trim_frames)
            .max()
            .unwrap_or_default();
        end.saturating_add(trim as usize)
    }

    pub(super) fn admit(&self, memory: &mut PcmBudget) -> Result<(), String> {
        memory.stereo(self.span.len(), self.selected.len())
    }

    // Allocate after block admission, even if the requested audio falls
    // entirely beyond the last block. Such taps return named silence.
    pub(super) fn prepare(&mut self, project: &Project) -> Result<(), String> {
        let samples = self.frames() * 2;
        for (i, track) in project.tracks.iter().enumerate() {
            let mut audio = Vec::new();
            audio
                .try_reserve_exact(samples)
                .map_err(|_| "Cannot allocate stem window")?;
            audio.resize(samples, 0.0);
            self.tracks.push((i, track.name.clone(), audio));
        }
        Ok(())
    }

    pub(super) fn push(
        &mut self,
        block: Range<usize>,
        capture: &StemCapture,
        clock: Option<&RangeClock>,
    ) -> Result<(), String> {
        if capture.tracks.len() != self.selected.len() {
            return Err("Incomplete track capture".into());
        }
        let limit = clock.map_or(self.span.end, |c| {
            self.span.end.min(c.captured_end_frame() as usize)
        });
        for ((index, _, dst), (_, src)) in self.tracks.iter_mut().zip(&capture.tracks) {
            let trim = match clock {
                Some(c) => {
                    c.tracks
                        .get(*index)
                        .ok_or("Missing clock for a track tap")?
                        .tap_trim_frames as usize
                }
                None => 0,
            };
            let origin = self.span.start.saturating_add(trim);
            let start = block.start.max(origin);
            let end = block.end.min(limit.saturating_add(trim));
            if start < end {
                let input = src
                    .get((start - block.start) * 2..(end - block.start) * 2)
                    .ok_or("Incomplete stem block")?;
                dst[(start - origin) * 2..(end - origin) * 2].copy_from_slice(input);
            }
        }
        Ok(())
    }
}

impl RenderCache {
    pub(super) fn configure_stem_window(
        &mut self,
        request: &RangeRenderRequest,
        selected: &[usize],
        count: usize,
        clock: Option<&RangeClock>,
    ) -> Result<(), String> {
        let end =
            usize::try_from(request.end_sample).map_err(|_| "Stem window exceeds platform size")?;
        let mut mask = vec![false; count];
        for &index in selected {
            mask[index] = true;
        }
        self.stem_window = Some(StemWindow {
            span: request.start_sample as usize..end,
            selected: mask,
            tracks: Vec::new(),
        });
        self.range_clock = clock.map(RangeClock::for_track_window);
        self.capture_export_stems();
        if let Some(taps) = &mut self.stem_capture {
            taps.selection.buses = Some(Vec::new());
        }
        Ok(())
    }

    pub(super) fn render_stem_window(
        &mut self,
        project: &Project,
        timeline: &Project,
        soundfont: &Path,
        rate: u32,
        selected: &[usize],
        pass: RangeRenderPass<'_>,
    ) -> Result<RangeRenderOutput, String> {
        let (mut scratch, mut audio) = self.render_selection_scratch(
            project,
            soundfont,
            rate,
            &mut HashMap::new(),
            ScratchRenderPass {
                timeline: Some(timeline),
                selected,
                purpose: ScratchPurpose::StemWindow(pass.request),
                stems: false,
                window_end: None,
                control_only: &[],
                workers: pass.workers,
            },
        )?;
        let tracks = std::mem::take(
            &mut scratch
                .stem_window
                .as_mut()
                .ok_or("Missing stem window")?
                .tracks,
        );
        audio.resize(pass.frames * 2, 0.0);
        self.range_clock = scratch.range_clock.take();
        // Only the ordinary clock can answer a later plain mix. Keep one
        // exact interval under the existing prefix and dependency guards.
        // A complete master, when present, already covers that interval.
        let mut memory = self.mix_pcm_budget;
        let subset = selected.len() != timeline.tracks.len();
        if self.range_clock.is_none()
            && !self.has_master_audio()
            && audio.len() <= window::bounded::PREFIX_MASTER_BUDGET / size_of::<f32>()
            && memory.stereo(pass.frames, tracks.len() + 2).is_ok()
        {
            scratch.master_buffer = Some(audio.clone());
            self.remember_bounded_prefix(
                project,
                soundfont,
                pass.request.start_sample..pass.request.end_sample,
                false,
                subset.then(|| selected.to_vec()),
                scratch,
            );
        }
        Ok(RangeRenderOutput {
            audio,
            stems: tracks,
            sample_rate: rate,
            frames: pass.frames,
            tracks: selected.to_vec(),
            cache_hit: false,
            audition_start: None,
            window: subset.then_some(RangeWindowPath::Cold),
        })
    }
}
