//! A static audio-only seek has no graph history. The width used by
//! each track's pan law still depends on its sum over the full timeline.
use super::*;
use crate::render_cancel::{self, CancelToken};
use oc_dsl::ast::AudioClip;

pub(super) struct Pass<'a> {
    pub project: &'a Project,
    pub start: u64,
    pub frames: usize,
    pub sample_rate: u32,
    pub root: Option<&'a Path>,
    pub cancel: Option<&'a CancelToken>,
}

// Reuse one width probe (up to 8 MiB) across all tracks.
const WIDTH_BLOCK: usize = 1 << 20;

impl Pass<'_> {
    pub(super) fn track(
        &self,
        index: usize,
        clips: &[&AudioClip],
        prefix: &mut Vec<f32>,
    ) -> Result<(Vec<f32>, SourceWidth), String> {
        let start = self.start;
        let after = start.saturating_add(self.frames as u64);
        let mut samples = vec![0.0; self.frames * 2];
        let cancellation = self
            .cancel
            .map(|c| crate::clip_pcm::ClipCancellation::new(c.atomic(), &|| false))
            .unwrap_or_default();
        let mix = |output: &mut [f32], start, clip: &AudioClip| {
            crate::audio_clip::mix_direct_clip(
                output,
                start,
                self.project,
                clip,
                self.sample_rate,
                self.root,
                cancellation,
            )
        };
        let mut bounds = Vec::with_capacity(clips.len());
        let mut last = start;
        for &clip in clips {
            if clip.muted {
                continue;
            }
            if render_cancel::stopped(self.cancel) {
                return Err(render_cancel::cancelled());
            }
            let (from, frames) =
                crate::audio_clip::range_frames(self.project, clip, self.sample_rate)
                    .map_err(|error| format!("audio clip '{}': {error}", clip.name))?;
            let end = from.saturating_add(frames);
            last = last.max(end);
            bounds.push((from, end, clip));
            if from < after {
                mix(&mut samples, self.start, clip)?;
            }
        }
        // A stereo sum already proves the track is stereo. For a silent
        // sum either pan law gives silence. Only audible dual-mono material
        // can depend on a witness elsewhere in the track.
        if render_cancel::stopped(self.cancel) {
            return Err(render_cancel::cancelled());
        }
        let mut width = if self.project.tracks[index].mix.stereo_balance {
            SourceWidth::Stereo
        } else {
            SourceWidth::of_buffer(&samples)
        };
        if width == SourceWidth::Mono && samples.iter().any(|&s| s != 0.0) {
            // The direct graph has no inserts, routes or tails. Check both
            // sides with the same clip reader, in original mix
            // order. A clip in isolation is insufficient: the difference
            // between its channels can cancel against another clip.
            'sides: for (mut cursor, stop) in [(0, self.start), (after, last)] {
                while cursor < stop {
                    if render_cancel::stopped(self.cancel) {
                        return Err(render_cancel::cancelled());
                    }
                    // Do not traverse empty bars one audio block at a time.
                    let Some(next) = bounds
                        .iter()
                        .filter(|&&(from, end, _)| from < stop && end > cursor)
                        .map(|&(from, _, _)| from.max(cursor))
                        .min()
                    else {
                        break;
                    };
                    let frames = (stop - next).min(WIDTH_BLOCK as u64) as usize;
                    cursor = next + frames as u64;
                    if prefix.capacity() < frames * 2 {
                        prefix.reserve_exact(frames * 2 - prefix.len());
                    }
                    prefix.resize(frames * 2, 0.0);
                    prefix.fill(0.0);
                    for &(from, end, clip) in &bounds {
                        if from < cursor && end > next {
                            if render_cancel::stopped(self.cancel) {
                                return Err(render_cancel::cancelled());
                            }
                            mix(prefix, next, clip)?;
                        }
                    }
                    width = SourceWidth::of_buffer(prefix);
                    if width == SourceWidth::Stereo {
                        break 'sides;
                    }
                }
            }
        }
        Ok((samples, width))
    }
}
