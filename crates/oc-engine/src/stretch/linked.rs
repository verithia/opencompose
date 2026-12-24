//! Baking a varispeed clip, the way a tape machine plays it.
//!
//! Varispeed moves a clip's length and its pitch together. Changing one while
//! keeping the other is exactly what the stretcher exists for, so a varispeed
//! clip is not stretched at all: its media is resampled, section by section.
//! One section covers the whole clip until the clip carries warp markers; with
//! markers there is one section per interval, each resampled to the length its
//! markers ask for, which is what keeps every anchor on its beat at any speed.
//!
//! A section may then take the clip's own transposition, and, when the clip
//! preserves formants, a shift opposite to both the section's tape shift and
//! the explicit transposition so the voice keeps its size while the pitch moves.
//! Compensation beyond [`MAX_FORMANT_SEMITONES`] is
//! refused before any audio is allocated instead of being clamped silently.
//!
//! [`StretchPlan::sections`] is the single owner of what the sections are, so
//! the lengths validation accepts and the lengths the bake emits cannot drift.

use super::{MAX_RATIO, MIN_RATIO, StretchPlan, splice_head, stretched_frames};
use crate::clip_pcm::ClipCancellation;
use crate::resample::{ResampleQuality, resample_cancellable, resample_read_window};
use oc_dsl::ast::MAX_FORMANT_SEMITONES;
use std::ops::Range;

/// One span of the media, paired with the frames it has to produce.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct LinkedSection {
    source: Range<usize>,
    output: usize,
}

impl StretchPlan {
    /// The sections a varispeed bake reads, in order.
    ///
    /// Without warp markers the clip is one section at the plan's ratio. With
    /// markers, `warp` already holds each interval's cumulative input and output
    /// boundary, including the trailing boundary `warp_boundaries` appends for
    /// the media after the last marker.
    pub(super) fn sections(&self, frames: usize) -> impl Iterator<Item = LinkedSection> + '_ {
        let boundaries = if self.warp.is_empty() {
            vec![(frames, stretched_frames(frames, self.ratio))]
        } else {
            self.warp.clone()
        };
        let mut previous = (0, 0);
        boundaries.into_iter().map(move |(source_end, output_end)| {
            let section = LinkedSection {
                source: previous.0..source_end,
                output: output_end - previous.1,
            };
            previous = (source_end, output_end);
            section
        })
    }

    /// Formant shift one section needs, in cents.
    ///
    /// A section that reads `source` frames and writes `output` frames has moved
    /// the pitch by the tape shift. The explicit pitch step then moves that
    /// envelope again by its actual resampling ratio. Cancel both on top of the
    /// clip's requested formant displacement.
    fn section_formants(&self, section: &LinkedSection) -> f32 {
        if !self.preserve_formants || section.source.is_empty() || section.output == 0 {
            return self.formant_cents;
        }
        let ratio = section.source.len() as f64 / section.output as f64 * self.pitch_ratio;
        self.formant_cents - (1200.0 * ratio.log2()) as f32
    }

    /// Check the same combined correction the section renderer applies.
    pub(super) fn validate_formants(&self, frames: usize) -> Result<(), String> {
        let limit = MAX_FORMANT_SEMITONES as f32 * 100.0 + 0.1;
        for section in self.sections(frames) {
            if self.section_formants(&section).abs() > limit {
                return Err(format!(
                    "formant compensation at the selected speed and pitch exceeds \
                     ±{MAX_FORMANT_SEMITONES} semitones"
                ));
            }
        }
        Ok(())
    }

    /// Resample the media section by section, applying pitch and formants.
    ///
    /// The resampler reads the frames before and after a block, because both the
    /// pitch step and the formant shift need that context. The frames a block
    /// reads past its own end are kept and cross-faded into the head of the next
    /// block, which covers the same span of output, so no sample is lost and the
    /// seam is a ramp rather than a step.
    pub(super) fn bake_varispeed(
        &self,
        frames: usize,
        sample_rate: u32,
        quality: ResampleQuality,
        cancellation: ClipCancellation<'_>,
        mut read: impl FnMut(Range<usize>) -> Result<Vec<f32>, String>,
        mut emit: impl FnMut(&[f32]) -> Result<(), String>,
    ) -> Result<(), String> {
        const BLOCK_FRAMES: usize = 48_000 * 4;
        const OVERLAP_FRAMES: usize = 1024;
        if !(MIN_RATIO..=MAX_RATIO).contains(&self.ratio) {
            return Err(format!(
                "Varispeed ratio must be between {MIN_RATIO} and {MAX_RATIO}"
            ));
        }
        if frames == 0 {
            return Ok(());
        }
        let mut last_frame = None;
        for section in self.sections(frames) {
            let source_rate =
                u32::try_from(section.source.len()).map_err(|_| "Varispeed clip is too long")?;
            let output_rate =
                u32::try_from(section.output).map_err(|_| "Varispeed clip is too long")?;
            let formants = self.section_formants(&section);
            let needs_context = self.pitch_rate != 0 || formants != 0.0;
            let mut context = Vec::new();
            for start in (0..section.output).step_by(BLOCK_FRAMES) {
                cancellation.check()?;
                let end = (start + BLOCK_FRAMES).min(section.output);
                let read_end = if needs_context {
                    (end + OVERLAP_FRAMES).min(section.output)
                } else {
                    end
                };
                let mut block = resample_read_window(
                    section.source.len(),
                    source_rate,
                    output_rate,
                    quality,
                    start..read_end,
                    cancellation,
                    |window| {
                        read(section.source.start + window.start..section.source.start + window.end)
                    },
                )?;
                if self.pitch_rate != 0 {
                    let pitched = resample_cancellable(
                        &block,
                        sample_rate,
                        self.pitch_rate,
                        quality,
                        cancellation,
                    )?;
                    block = crate::phase_vocoder::stretch_cancellable(
                        &pitched,
                        self.pitch_ratio,
                        cancellation,
                    )?;
                    block.resize((read_end - start) * 2, 0.0);
                }
                if formants != 0.0 {
                    oc_dsp::vocal_shift::shift_stereo_formants_while(
                        &mut block,
                        sample_rate,
                        formants,
                        || !cancellation.is_cancelled(),
                    );
                }
                cancellation.check()?;
                let written = (end - start) * 2;
                if written == 0 {
                    continue;
                }
                if start == 0
                    && let Some(previous) = last_frame
                {
                    splice_head(&mut block, previous);
                }
                let overlap = context.len() / 2;
                for (frame, (head, earlier)) in block
                    .chunks_exact_mut(2)
                    .zip(context.chunks_exact(2))
                    .enumerate()
                {
                    let blend = frame as f32 / overlap as f32;
                    for channel in 0..2 {
                        head[channel] = earlier[channel] * (1.0 - blend) + head[channel] * blend;
                    }
                }
                emit(&block[..written])?;
                last_frame = Some([block[written - 2], block[written - 1]]);
                context.clear();
                context.extend_from_slice(&block[written..]);
            }
        }
        Ok(())
    }
}
