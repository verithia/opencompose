//! Stretch planning for audio clips.
//! Runs at load or offline render time, outside the audio callback.

use oc_dsl::ast::{AUDIO_CLIP_STRETCH_RATIO, AudioClip, MAX_PITCH_SEMITONES, Project, StretchMode};

use crate::clip_pcm::ClipCancellation;
use crate::resample::ResampleQuality;

mod linked;
mod rate;
pub use rate::{check_transposition_changes, check_transposition_changes_for_tracks};

/// Bumped whenever the stretch DSP changes, so old derived entries are ignored.
pub const ALGO_VERSION: u32 = 12;
/// Accepted ratios. Outside this range the render refuses instead of allocating.
pub const MIN_RATIO: f64 = *AUDIO_CLIP_STRETCH_RATIO.start();
/// Largest accepted stretch ratio.
pub const MAX_RATIO: f64 = *AUDIO_CLIP_STRETCH_RATIO.end();
/// Slowest accepted playback speed: the reciprocal of [`MAX_RATIO`].
///
/// Speed is how fast the media plays and the ratio is how long the output lasts,
/// so one is the other's reciprocal and the bounds mirror each other.
pub const MIN_SPEED: f64 = 1.0 / MAX_RATIO;
/// Fastest accepted playback speed: the reciprocal of [`MIN_RATIO`].
pub const MAX_SPEED: f64 = 1.0 / MIN_RATIO;

/// Effective processing for one clip: the ratio, the algorithm and the pitch step.
#[derive(Debug, Clone, PartialEq)]
pub struct StretchPlan {
    /// Output duration over the duration of the stretcher's input.
    ///
    /// With a pitch step that input is already resampled, so the output still
    /// lasts `media × stretch`.
    pub ratio: f64,
    pub mode: StretchMode,
    /// Playback-speed resample rate; zero when the clip is not transposed.
    pub pitch_rate: u32,
    /// Actual pitch multiplier of the resample step; 1.0 without a transposition.
    pub pitch_ratio: f64,
    pub formant_cents: f32,
    /// Whether each varispeed section compensates for formant movement from
    /// its tape speed and the explicit pitch step.
    pub preserve_formants: bool,
    /// Cumulative boundaries after pitch resampling, paired with output frames.
    pub warp: Vec<(usize, usize)>,
}

pub(crate) const BLOCK_FRAMES: usize = 48_000 * 4;
pub(crate) const OVERLAP_FRAMES: usize = 1024;

/// The integer boundaries used by the disk bake, before placement trim.
/// A window must use the ratio of the whole segment, including its rounding.
pub(crate) struct SpoolSegment {
    pub source: std::ops::Range<usize>,
    pub output: usize,
}

impl SpoolSegment {
    pub fn block(
        &self,
        plan: &StretchPlan,
        start: usize,
        target_rate: u32,
        cancellation: ClipCancellation<'_>,
        read: impl FnOnce(std::ops::Range<usize>) -> Result<Vec<f32>, String>,
    ) -> Result<Vec<f32>, String> {
        cancellation.check()?;
        let ratio = self.output as f64 / self.source.len() as f64;
        let source_at = |frame: usize| {
            self.source.start + ((frame as f64 / ratio).round() as usize).min(self.source.len())
        };
        let end = (start + BLOCK_FRAMES).min(self.output);
        let padded_end = (end + OVERLAP_FRAMES).min(self.output);
        let input_start = source_at(start);
        let input_end = source_at(padded_end)
            .max(input_start + 1)
            .min(self.source.end);
        let input = read(input_start..input_end)?;
        let mut block = render_cancellable(
            &input,
            ratio.clamp(MIN_RATIO, MAX_RATIO),
            plan.mode,
            cancellation,
        )?;
        block.resize((padded_end - start) * 2, 0.0);
        oc_dsp::vocal_shift::shift_stereo_formants_while(
            &mut block,
            target_rate,
            plan.formant_cents,
            || !cancellation.is_cancelled(),
        );
        cancellation.check()?;
        Ok(block)
    }
}

pub(crate) fn blend_overlap(block: &mut [f32], tail: &[f32]) {
    let overlap = tail.len() / 2;
    for (frame, (head, earlier)) in block
        .chunks_exact_mut(2)
        .zip(tail.chunks_exact(2))
        .enumerate()
    {
        let weight = frame as f32 / overlap as f32;
        for ch in 0..2 {
            head[ch] = earlier[ch] * (1.0 - weight) + head[ch] * weight;
        }
    }
}

impl StretchPlan {
    /// A plan without a pitch step; the ratio goes straight to the stretcher.
    pub fn stretched(ratio: f64, mode: StretchMode) -> Self {
        Self {
            ratio,
            mode,
            pitch_rate: 0,
            pitch_ratio: 1.0,
            formant_cents: 0.0,
            preserve_formants: false,
            warp: Vec::new(),
        }
    }

    /// A plan that passes media through unchanged.
    pub fn bypass() -> Self {
        Self::stretched(1.0, StretchMode::Off)
    }

    /// A bypass plan must read the decoded media unchanged.
    pub fn is_bypass(&self) -> bool {
        self.warp.is_empty()
            && self.formant_cents == 0.0
            && !self.preserve_formants
            && self.pitch_rate == 0
            && (self.ratio == 1.0 || self.mode == StretchMode::Off)
    }

    /// Whether the plan plays like tape, so its sections are resampled.
    pub fn is_linked(&self) -> bool {
        self.mode == StretchMode::Varispeed
    }

    /// Frames the stretcher sees: the media after the playback-speed resample.
    ///
    /// A varispeed plan reads the media itself in every section, so neither the
    /// pitch step nor the warp boundaries convert its frames.
    pub fn pitched_frames(&self, media_frames: usize, target_rate: u32) -> usize {
        if self.pitch_rate == 0 || self.is_linked() {
            return media_frames;
        }
        crate::resample::converted_frames(media_frames, target_rate, self.pitch_rate)
    }

    /// Output frame count after pitch, stretch and warp.
    pub fn output_frames(&self, media_frames: usize, target_rate: u32) -> usize {
        self.warp.last().map_or_else(
            || stretched_frames(self.pitched_frames(media_frames, target_rate), self.ratio),
            |&(_, end)| end,
        )
    }

    fn stretch_samples(
        &self,
        samples: &[f32],
        cancellation: ClipCancellation<'_>,
    ) -> Result<Vec<f32>, String> {
        let Some(&(_, total_frames)) = self.warp.last() else {
            return render_cancellable(samples, self.ratio, self.mode, cancellation);
        };
        let mut output = Vec::with_capacity(total_frames * 2);
        let (mut from, mut out_from) = (0, 0);
        for &(to, out_to) in &self.warp {
            let ratio = (out_to - out_from) as f64 / (to - from) as f64;
            let mut segment = render_cancellable(
                &samples[from * 2..to * 2],
                ratio.clamp(MIN_RATIO, MAX_RATIO),
                self.mode,
                cancellation,
            )?;
            segment.resize((out_to - out_from) * 2, 0.0);
            // Fade the boundary discontinuity without moving the anchored
            // transient or changing the number of frames on either side.
            if output.len() >= 2 {
                splice_head(
                    &mut segment,
                    [output[output.len() - 2], output[output.len() - 1]],
                );
            }
            output.extend(segment);
            (from, out_from) = (to, out_to);
        }
        Ok(output)
    }

    /// Bake a disk-backed variant without keeping the full pitched or derived
    /// buffer in memory. Authored warp boundaries remain fixed. Long segments
    /// use overlapping windows, with independent DSP state in each window.
    pub(crate) fn bake_blocks(
        &self,
        samples: &crate::clip_pcm::ClipPcm,
        target_rate: u32,
        quality: ResampleQuality,
        cancellation: ClipCancellation<'_>,
        mut emit: impl FnMut(&[f32]) -> Result<(), String>,
    ) -> Result<(), String> {
        cancellation.check()?;

        if self.is_linked() {
            return self.bake_varispeed(
                samples.frames(),
                target_rate,
                quality,
                cancellation,
                |range| samples.window(range),
                emit,
            );
        }

        let pitch_rate = if self.pitch_rate == 0 {
            target_rate
        } else {
            self.pitch_rate
        };
        let input_frames = self.pitched_frames(samples.frames(), target_rate);
        let output_frames = self.output_frames(samples.frames(), target_rate);
        if input_frames <= BLOCK_FRAMES && output_frames <= BLOCK_FRAMES {
            return emit(&self.bake_cancellable(
                &samples.materialize()?,
                target_rate,
                quality,
                cancellation,
            )?);
        }
        let single = [(input_frames, output_frames)];
        let boundaries = if self.warp.is_empty() {
            single.as_slice()
        } else {
            &self.warp
        };
        let mut source_start = 0;
        let mut output_start = 0;
        let mut previous = None;
        for &(source_end, output_end) in boundaries {
            let segment = SpoolSegment {
                source: source_start..source_end,
                output: output_end - output_start,
            };
            let mut tail = Vec::new();
            for start in (0..segment.output).step_by(BLOCK_FRAMES) {
                let end = (start + BLOCK_FRAMES).min(segment.output);
                let mut block =
                    segment.block(self, start, target_rate, cancellation, |frames| {
                        crate::resample::resample_pcm_window(
                            samples,
                            target_rate,
                            pitch_rate,
                            quality,
                            frames,
                            cancellation,
                        )
                    })?;
                if start == 0
                    && let Some(previous) = previous
                {
                    splice_head(&mut block, previous);
                }
                blend_overlap(&mut block, &tail);
                let written = (end - start) * 2;
                emit(&block[..written])?;
                previous = Some([block[written - 2], block[written - 1]]);
                tail.clear();
                tail.extend_from_slice(&block[written..]);
            }
            source_start = source_end;
            output_start = output_end;
        }
        Ok(())
    }

    /// Bake the variant: optional playback-speed resample, then the stretcher.
    ///
    /// A plan without pitch calls the stretcher on the input, unchanged.
    pub fn bake(
        &self,
        samples: &[f32],
        target_rate: u32,
        quality: ResampleQuality,
    ) -> Result<Vec<f32>, String> {
        self.bake_cancellable(samples, target_rate, quality, ClipCancellation::default())
    }

    pub(crate) fn bake_cancellable(
        &self,
        samples: &[f32],
        target_rate: u32,
        quality: ResampleQuality,
        cancellation: ClipCancellation<'_>,
    ) -> Result<Vec<f32>, String> {
        cancellation.check()?;
        if self.is_linked() {
            if self.pitch_rate == 0
                && self.formant_cents == 0.0
                && !self.preserve_formants
                && self.warp.is_empty()
            {
                return resample_varispeed(samples, self.ratio, quality, cancellation);
            }
            let frames = samples.len() / 2;
            let mut output = Vec::with_capacity(self.output_frames(frames, target_rate) * 2);
            self.bake_varispeed(
                frames,
                target_rate,
                quality,
                cancellation,
                |range| Ok(samples[range.start * 2..range.end * 2].to_vec()),
                |block| {
                    output.extend_from_slice(block);
                    Ok(())
                },
            )?;
            return Ok(output);
        }
        let mut output = if self.pitch_rate == 0 {
            self.stretch_samples(samples, cancellation)?
        } else {
            let pitched = crate::resample::resample_cancellable(
                samples,
                target_rate,
                self.pitch_rate,
                quality,
                cancellation,
            )?;
            self.stretch_samples(&pitched, cancellation)?
        };
        cancellation.check()?;
        oc_dsp::vocal_shift::shift_stereo_formants_while(
            &mut output,
            target_rate,
            self.formant_cents,
            || !cancellation.is_cancelled(),
        );
        cancellation.check()?;
        Ok(output)
    }
}

/// Resolve the effective processing for a clip whose project-rate media is
/// `media_frames` long.
///
/// Tempo-follow fits the whole media to the clip range; otherwise the explicit
/// `stretch` is used. A pitch is a playback-speed resample by `2^(pitch/12)` and
/// the stretch is scaled by the same factor, so the duration does not move. A
/// mode of `off` or a ratio of exactly 1.0 without pitch is a bypass.
pub fn resolve(
    project: &Project,
    clip: &AudioClip,
    sample_rate: u32,
    media_frames: usize,
) -> Result<StretchPlan, String> {
    resolve_with_range(clip, sample_rate, media_frames, || {
        crate::audio_clip::range_frames(project, clip, sample_rate).map(|(_, length)| length as f64)
    })
}

/// Authored sample passes already bake tempo following into the stretch
/// factor. Only a score-level tempo-follow clip needs its time range.
pub(crate) fn resolve_with_range(
    clip: &AudioClip,
    sample_rate: u32,
    media_frames: usize,
    range_frames: impl FnOnce() -> Result<f64, String>,
) -> Result<StretchPlan, String> {
    if !clip.pitch.is_finite() || clip.pitch.abs() > MAX_PITCH_SEMITONES {
        return Err(format!(
            "audio clip '{}': pitch {} is outside -{MAX_PITCH_SEMITONES}..={MAX_PITCH_SEMITONES} \
             semitones",
            clip.name, clip.pitch
        ));
    }
    if clip.pitch != 0.0 && clip.stretch_mode == StretchMode::Off {
        return Err(format!(
            "audio clip '{}': pitch needs a stretch mode other than off",
            clip.name
        ));
    }
    if clip.stretch_mode == StretchMode::Off
        && (clip.formant != 0.0 || !clip.warp_markers.is_empty())
    {
        return Err(format!(
            "audio clip '{}': formants and warp markers need stretch processing",
            clip.name
        ));
    }
    if clip.tempo_follow && !clip.warp_markers.is_empty() {
        return Err(format!(
            "audio clip '{}': warp markers need tempo follow off",
            clip.name
        ));
    }
    if clip.bypass_processing || clip.stretch_mode == StretchMode::Off || media_frames == 0 {
        return Ok(StretchPlan::bypass());
    }
    let stretch = if clip.tempo_follow {
        range_frames().map_err(|error| format!("audio clip '{}': {error}", clip.name))?
            / media_frames as f64
    } else {
        clip.stretch
    };
    let mut plan = rate::plan(clip, sample_rate, stretch)?;
    if !clip.warp_markers.is_empty() {
        plan.warp = warp_boundaries(clip, &plan, sample_rate, media_frames)?;
    }
    if plan.is_linked() {
        plan.validate_formants(media_frames)
            .map_err(|error| format!("audio clip '{}': {error}", clip.name))?;
    }
    if plan.is_bypass() {
        return Ok(StretchPlan::bypass());
    }
    Ok(plan)
}

/// Check warp anchors against the original file before projecting a crop.
pub(crate) fn validate_source_anchors(
    clip: &AudioClip,
    native_rate: u32,
    native_frames: usize,
) -> Result<(), String> {
    let exceeds_source = |marker: &oc_dsl::ast::AudioWarpMarker| {
        marker.source_seconds > (native_frames as f64 + 0.5) / f64::from(native_rate)
    };
    if !clip.bypass_processing && clip.warp_markers.iter().any(exceeds_source) {
        return Err(format!(
            "audio clip '{}': warp marker exceeds the source length",
            clip.name
        ));
    }
    Ok(())
}

/// Read the authored forward grid at each crop boundary before mirroring.
/// Retain anchors outside the crop for interpolation. The final segment has
/// the ordinary speed/tempo slope when there is no anchor to its right.
fn cropped_grid(
    clip: &AudioClip,
    duration: f64,
) -> std::borrow::Cow<'_, [oc_dsl::ast::AudioWarpMarker]> {
    use oc_dsl::ast::AudioWarpMarker;
    let points = &clip.warp_markers;
    let Some(slice) = clip.source_slice else {
        return points.as_slice().into();
    };
    let (a, b) = slice
        .range
        .map_or((0.0, duration), |r| (r.start.to_f64(), r.end.to_f64()));
    let at = |t: f64| {
        let i = points.partition_point(|p| p.source_seconds < t);
        let (x, y) = i.checked_sub(1).map_or((0., 0.), |j| {
            (points[j].source_seconds, points[j].target_seconds)
        });
        let slope = points.get(i).map_or(clip.stretch, |p| {
            (p.target_seconds - y) / (p.source_seconds - x)
        });
        y + (t - x) * slope
    };
    let (start, end) = (at(a), at(b));
    let mut grid = Vec::with_capacity(points.len() + 1);
    for p in points
        .iter()
        .filter(|p| a < p.source_seconds && p.source_seconds < b)
    {
        let (source_seconds, target_seconds) = if slice.reverse {
            (b - p.source_seconds, end - p.target_seconds)
        } else {
            (p.source_seconds - a, p.target_seconds - start)
        };
        grid.push(AudioWarpMarker {
            source_seconds,
            target_seconds,
        });
    }
    if slice.reverse {
        grid.reverse();
    }
    grid.push(AudioWarpMarker {
        source_seconds: duration,
        target_seconds: end - start,
    });
    grid.into()
}

fn warp_boundaries(
    clip: &AudioClip,
    plan: &StretchPlan,
    sample_rate: u32,
    media_frames: usize,
) -> Result<Vec<(usize, usize)>, String> {
    let error = |detail: &str| format!("audio clip '{}': {detail}", clip.name);
    let rate = f64::from(sample_rate);
    let input_end = plan.pitched_frames(media_frames, sample_rate);
    // A linked plan's boundaries are in media frames, so its pitch step must not
    // divide them: the step happens inside each section, after this split.
    let boundary_pitch_ratio = if plan.is_linked() {
        1.0
    } else {
        plan.pitch_ratio
    };
    if clip.source_slice.is_some_and(|slice| slice.range.is_none()) {
        validate_source_anchors(clip, sample_rate, media_frames)?;
    }
    let grid = cropped_grid(clip, media_frames as f64 / rate);
    let mut boundaries = Vec::with_capacity(grid.len() + 1);
    let (mut from, mut out_from) = (0, 0);
    for marker in grid.iter() {
        if marker.source_seconds > media_frames as f64 / rate + 0.5 / rate {
            return Err(error("warp marker exceeds the source length"));
        }
        // A linked plan's boundaries are in media frames, so its pitch step must not
        // divide them: the step happens inside each section, after this split.
        let to =
            ((marker.source_seconds * rate / boundary_pitch_ratio).round() as usize).min(input_end);
        let out_to = (marker.target_seconds * rate).round() as usize;
        if to <= from || out_to <= out_from {
            return Err(error("warp anchors must be at least one frame apart"));
        }
        let ratio = (out_to - out_from) as f64 / (to - from) as f64;
        if !(MIN_RATIO..=MAX_RATIO).contains(&ratio) {
            return Err(error(
                "warp segment ratio must be within 0.25 to 4 after pitch",
            ));
        }
        boundaries.push((to, out_to));
        (from, out_from) = (to, out_to);
    }
    if from < input_end {
        boundaries.push((
            input_end,
            out_from + stretched_frames(input_end - from, plan.ratio),
        ));
    }
    Ok(boundaries)
}

/// Bake one stretched variant with the algorithm `mode` selects.
///
/// `Off` returns the input unchanged; the cache is never reached for it.
pub fn render(samples: &[f32], ratio: f64, mode: StretchMode) -> Result<Vec<f32>, String> {
    render_cancellable(samples, ratio, mode, ClipCancellation::default())
}

fn render_cancellable(
    samples: &[f32],
    ratio: f64,
    mode: StretchMode,
    cancellation: ClipCancellation<'_>,
) -> Result<Vec<f32>, String> {
    cancellation.check()?;
    match mode {
        StretchMode::Percussive => wsola_cancellable(samples, ratio, cancellation),
        StretchMode::Musical => {
            crate::phase_vocoder::stretch_cancellable(samples, ratio, cancellation)
        }
        StretchMode::Varispeed => resample_varispeed(
            samples,
            ratio,
            ResampleQuality::DEFAULT_RENDER,
            cancellation,
        ),
        StretchMode::Off => Ok(samples.to_vec()),
    }
}

pub(crate) fn varispeed_rates(frames: usize, ratio: f64) -> Result<(u32, u32), String> {
    if !(MIN_RATIO..=MAX_RATIO).contains(&ratio) {
        return Err(format!(
            "Varispeed ratio must be between {MIN_RATIO} and {MAX_RATIO}"
        ));
    }
    // The sinc converter uses only the quotient. Frame counts keep its end
    // exact even when the requested speed has no integer-Hz conversion rate.
    let count =
        |frames| u32::try_from(frames).map_err(|_| "Varispeed clip is too long".to_string());
    Ok((count(frames)?, count(stretched_frames(frames, ratio))?))
}

fn resample_varispeed(
    samples: &[f32],
    ratio: f64,
    quality: ResampleQuality,
    cancellation: ClipCancellation<'_>,
) -> Result<Vec<f32>, String> {
    if samples.is_empty() {
        return Ok(Vec::new());
    }
    let (input, output) = varispeed_rates(samples.len() / 2, ratio)?;
    crate::resample::resample_cancellable(samples, input, output, quality, cancellation)
}

/// Output frame count for a plan: `round(input × ratio)`, at least one frame.
pub fn stretched_frames(media_frames: usize, ratio: f64) -> usize {
    scaled_frame(media_frames, ratio).max(1)
}

fn scaled_frame(frame: usize, ratio: f64) -> usize {
    (frame as f64 * ratio).round() as usize
}

/// WSOLA synthesis window: 40 ms at the 48 kHz project rate.
const WINDOW: usize = 1920;
/// WSOLA synthesis hop: 20 ms, half the window, so Hann windows sum to one.
const HOP: usize = 960;
/// Similarity search half-width: ±10 ms.
const SEARCH: isize = 480;
/// Correlation decimation for the coarse search; the best lag is refined at 1×.
const DECIMATION: usize = 4;
/// Transient detector hop and window.
const ONSET_HOP: usize = 64;
const ONSET_WINDOW: usize = 256;
/// Mean-sample distance that distinguishes separate transients.
const ONSET_GAP: usize = 32;
/// Samples of linear fade at a segment splice.
const SPLICE_FADE: usize = 32;

fn splice_head(segment: &mut [f32], previous: [f32; 2]) {
    let fade = SPLICE_FADE.min(segment.len() / 2);
    if fade == 0 {
        return;
    }
    for ch in 0..2 {
        let delta = previous[ch] - segment[ch];
        for frame in 0..fade {
            segment[frame * 2 + ch] += delta * (1.0 - frame as f32 / fade as f32);
        }
    }
}

/// Transient-anchored WSOLA time-stretch of interleaved stereo.
///
/// Output length is `round(input × ratio)`; pitch is unchanged. The signal is
/// cut at detected transients so each attack is copied once at its stretched
/// time instead of being faded across overlapping windows. Sample counts follow
/// the 48 kHz project rate.
pub fn wsola(samples: &[f32], ratio: f64) -> Result<Vec<f32>, String> {
    wsola_cancellable(samples, ratio, ClipCancellation::default())
}

fn wsola_cancellable(
    samples: &[f32],
    ratio: f64,
    cancellation: ClipCancellation<'_>,
) -> Result<Vec<f32>, String> {
    if !samples.len().is_multiple_of(2) {
        return Err("stretch input must be interleaved stereo".into());
    }
    if !ratio.is_finite() || !(MIN_RATIO..=MAX_RATIO).contains(&ratio) {
        return Err(format!(
            "stretch ratio {ratio:.4} is outside {MIN_RATIO}..={MAX_RATIO}"
        ));
    }
    let frames = samples.len() / 2;
    if frames == 0 || ratio == 1.0 {
        return Ok(samples.to_vec());
    }
    let anchors = detect_transients(samples.as_chunks::<2>().0, cancellation)?;
    let out_frames = stretched_frames(frames, ratio);
    let mut output = vec![0.0_f32; out_frames * 2];
    for (index, &start) in anchors.iter().enumerate() {
        cancellation.check()?;
        let end = anchors.get(index + 1).copied().unwrap_or(frames);
        let out_start = scaled_frame(start, ratio);
        let out_end = match anchors.get(index + 1) {
            Some(&next) => scaled_frame(next, ratio),
            None => out_frames,
        };
        if out_end <= out_start || end <= start {
            continue;
        }
        let last = anchors.get(index + 1).is_none();
        stretch_segment(
            samples,
            (start, end),
            &mut output[out_start * 2..out_end * 2],
            ratio,
            last,
            cancellation,
        )?;
    }
    Ok(output)
}

/// Cut points: sample zero plus every energy rise above −20 dB of the peak.
fn detect_transients(
    stereo: &[[f32; 2]],
    cancellation: ClipCancellation<'_>,
) -> Result<Vec<usize>, String> {
    let mut anchors = vec![0];
    if stereo.len() < ONSET_WINDOW {
        return Ok(anchors);
    }
    let mut energy = Vec::with_capacity(stereo.len().div_ceil(ONSET_HOP));
    for start in (0..stereo.len()).step_by(ONSET_HOP) {
        if start.is_multiple_of(4096) {
            cancellation.check()?;
        }
        energy.push(
            stereo[start..(start + ONSET_WINDOW).min(stereo.len())]
                .iter()
                .flatten()
                .map(|sample| f64::from(*sample).powi(2))
                .sum(),
        );
    }
    let peak_energy = energy.iter().copied().fold(0.0_f64, f64::max);
    let peak_amplitude = stereo
        .iter()
        .flatten()
        .fold(0.0_f32, |max, sample| max.max(sample.abs()));
    if peak_energy <= 0.0 || peak_amplitude <= 0.0 {
        return Ok(anchors);
    }
    let energy_floor = peak_energy * 0.01;
    let amplitude_floor = peak_amplitude * 0.05;
    for index in 1..energy.len() {
        if energy[index] <= energy_floor || energy[index - 1] > energy_floor {
            continue;
        }
        let window_start = (index - 1) * ONSET_HOP;
        let window_end = (index * ONSET_HOP + ONSET_WINDOW).min(stereo.len());
        let candidate = (window_start..window_end)
            .find(|&frame| stereo[frame].iter().any(|s| s.abs() > amplitude_floor))
            .unwrap_or(window_start);
        if candidate > anchors.last().copied().unwrap_or(0) + ONSET_GAP {
            anchors.push(candidate);
        }
    }
    Ok(anchors)
}

/// Stretch one transient-bounded segment into `output` (already sliced).
fn stretch_segment(
    samples: &[f32],
    range: (usize, usize),
    output: &mut [f32],
    ratio: f64,
    is_last: bool,
    cancellation: ClipCancellation<'_>,
) -> Result<(), String> {
    let out_frames = output.len() / 2;
    let frames = range.1 - range.0;
    if out_frames == 0 || frames == 0 {
        return Ok(());
    }
    let window = WINDOW.min(frames);
    let hop = if window == WINDOW {
        HOP
    } else {
        (window / 2).max(1)
    };
    let search = SEARCH.min(window as isize);
    // The final segment normalises its tail; inner segments splice into the next attack.
    let mut weights = is_last.then(|| vec![0.0_f32; out_frames]);
    let head = hop.min(out_frames).min(frames);
    for frame in 0..head {
        let source = (range.0 + frame) * 2;
        output[frame * 2] = samples[source];
        output[frame * 2 + 1] = samples[source + 1];
    }
    if let Some(weights) = weights.as_mut() {
        weights[..head].fill(1.0);
    }
    // Frame zero continues from the flat head; only its tail is overlap-added.
    for offset in hop..window.min(out_frames) {
        // Offsets count from this attack, even when the output slice
        // starts deep into the source. The window fits inside this segment.
        let source = (range.0 + offset) * 2;
        let (left, right) = (samples[source], samples[source + 1]);
        let weight = hann(offset, window);
        output[offset * 2] += weight * left;
        output[offset * 2 + 1] += weight * right;
        if let Some(weights) = weights.as_mut() {
            weights[offset] += weight;
        }
    }
    let overlap = window - hop;
    let analysis_hop = hop as f64 / ratio;
    let mut previous = range.0 as f64;
    let mut frame = 1;
    while frame * hop < out_frames {
        cancellation.check()?;
        // Correlate against the previous grain, but anchor the next search to
        // the segment clock. Accumulating its phase corrections can exhaust
        // the source before the output reaches an authored warp boundary.
        let nominal = (range.0 as f64 + frame as f64 * analysis_hop).round() as isize;
        let target = previous.round() as isize + hop as isize;
        let mut position = best_position(
            samples.as_chunks::<2>().0,
            range,
            nominal,
            target,
            overlap.max(1),
            search,
        )
        .max(range.0 as isize);
        let destination_start = frame * hop;
        let remaining = (out_frames - destination_start).min(window);
        let last_full_grain = range.1 - remaining;
        // Use a complete grain when one fits beyond the transient head.
        // A very short segment may only fit by replaying its attack.
        if last_full_grain >= range.0 + head {
            position = position.min(last_full_grain as isize);
        }
        previous = position as f64;
        for offset in 0..remaining {
            let destination = destination_start + offset;
            let source = position + offset as isize;
            if !in_range(range, source) {
                continue;
            }
            let weight = hann(offset, window);
            let (left, right) = sample_pair(samples, range, source);
            output[destination * 2] += weight * left;
            output[destination * 2 + 1] += weight * right;
            if let Some(weights) = weights.as_mut() {
                weights[destination] += weight;
            }
        }
        frame += 1;
    }
    if let Some(weights) = weights {
        for (frame, weight) in weights.iter().enumerate() {
            let weight = weight.min(1.0);
            if weight >= 0.05 {
                let gain = 1.0 / weight;
                output[frame * 2] *= gain;
                output[frame * 2 + 1] *= gain;
            }
        }
    } else {
        let fade = SPLICE_FADE.min(out_frames / 4);
        for index in 0..fade {
            let gain = index as f32 / fade as f32;
            let destination = (out_frames - 1 - index) * 2;
            output[destination] *= gain;
            output[destination + 1] *= gain;
        }
    }
    Ok(())
}

fn in_range(range: (usize, usize), index: isize) -> bool {
    index >= range.0 as isize && index < range.1 as isize
}

fn hann(index: usize, size: usize) -> f32 {
    (0.5 - 0.5 * (std::f64::consts::TAU * index as f64 / size as f64).cos()) as f32
}

fn sample_pair(samples: &[f32], range: (usize, usize), index: isize) -> (f32, f32) {
    if index < range.0 as isize || index >= range.1 as isize {
        return (0.0, 0.0);
    }
    let offset = index as usize * 2;
    (samples[offset], samples[offset + 1])
}

/// Normalised cross-correlation of a candidate window with the target tail.
///
/// Only samples inside the segment are compared: zero padding at the segment
/// end must not become evidence that shifts the last frames forward.
fn similarity(
    stereo: &[[f32; 2]],
    range: (usize, usize),
    candidate: isize,
    target: isize,
    length: usize,
    stride: usize,
) -> f32 {
    let mut dot = 0.0_f64;
    let mut candidate_energy = 0.0_f64;
    let mut target_energy = 0.0_f64;
    let mut compared = 0;
    let mut offset = 0;
    while offset < length {
        let candidate_index = candidate + offset as isize;
        let target_index = target + offset as isize;
        if in_range(range, candidate_index) && in_range(range, target_index) {
            // One lag for both channels. Downmixing first loses side-only attacks.
            let candidate_pair = stereo[candidate_index as usize];
            let target_pair = stereo[target_index as usize];
            for (a, b) in candidate_pair.into_iter().zip(target_pair) {
                let (a, b) = (f64::from(a), f64::from(b));
                dot += a * b;
                candidate_energy += a * a;
                target_energy += b * b;
            }
            compared += 1;
        }
        offset += stride;
    }
    if compared * stride < length / 2 || candidate_energy < 1e-12 || target_energy < 1e-12 {
        return 0.0;
    }
    (dot / (candidate_energy.sqrt() * target_energy.sqrt())) as f32
}

/// Coarse decimated search then one-sample refinement; zero lag wins ties.
fn best_position(
    stereo: &[[f32; 2]],
    range: (usize, usize),
    nominal: isize,
    target: isize,
    length: usize,
    search: isize,
) -> isize {
    let mut best_delta = 0;
    let mut best_score = similarity(stereo, range, nominal, target, length, DECIMATION);
    let mut delta = -search;
    while delta <= search {
        if delta != 0 {
            let score = similarity(stereo, range, nominal + delta, target, length, DECIMATION);
            if score > best_score + 1e-6 {
                best_score = score;
                best_delta = delta;
            }
        }
        delta += DECIMATION as isize;
    }
    let mut refined = best_delta;
    let mut refined_score = similarity(stereo, range, nominal + best_delta, target, length, 1);
    for delta in best_delta - (DECIMATION as isize - 1)..=best_delta + (DECIMATION as isize - 1) {
        if delta == best_delta || delta < -search || delta > search {
            continue;
        }
        let score = similarity(stereo, range, nominal + delta, target, length, 1);
        if score > refined_score + 1e-6 {
            refined_score = score;
            refined = delta;
        }
    }
    (nominal + refined).max(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn check_stereo_stretch(mode: StretchMode) {
        // Identical timing evidence in the mid and side channels. An onset
        // projection that sums the channels loses the entire second signal.
        let mut mono = vec![0.0_f32; 24_000];
        for at in [2093, 8547, 16253] {
            for (i, sample) in mono[at..at + 3500].iter_mut().enumerate() {
                *sample = (i as f32 * 0.121).cos() * (-0.0007 * i as f32).exp();
            }
        }
        let render = |sign: f32| {
            let samples: Vec<_> = mono.iter().flat_map(|&x| [x, sign * x]).collect();
            super::render(&samples, 1.37, mode).unwrap()
        };
        let mid = render(1.0);
        let side = render(-1.0);
        assert_eq!(side.len(), 32_880 * 2);
        assert!(side.iter().any(|v| v.abs() > 0.5));
        for (i, (a, b)) in mid.chunks_exact(2).zip(side.chunks_exact(2)).enumerate() {
            assert!(
                (a[0] - b[0]).abs() < 1e-4 && (a[1] + b[1]).abs() < 1e-4,
                "frame {i} {a:?} {b:?}"
            );
        }
    }

    #[test]
    fn a_late_attack_has_the_same_overlap_as_the_first_grain() {
        let attack = 4 * WINDOW;
        let mut input = vec![0.0; attack * 2];
        input.extend((0..4 * WINDOW).flat_map(|_| [0.75, -0.5]));
        for ratio in [0.78, 1.31] {
            let output = wsola(&input, ratio).unwrap();
            let start = scaled_frame(attack, ratio);
            for pair in output[start * 2..(start + WINDOW) * 2].chunks_exact(2) {
                assert!((pair[0] - 0.75).abs() < 1e-5 && (pair[1] + 0.5).abs() < 1e-5);
            }
        }
    }

    #[test]
    fn opposite_polarity_preserves_percussive_timing() {
        check_stereo_stretch(StretchMode::Percussive);
    }

    #[test]
    fn opposite_polarity_preserves_musical_timing() {
        check_stereo_stretch(StretchMode::Musical);
    }

    fn make_project(tempo: f64, stretch: f64, mode: StretchMode, tempo_follow: bool) -> Project {
        let text = format!(
            r#"@project "Stretch plan"
  tempo: {tempo}
@audio_clip hit [1:1 - 3:1] | track: tape
  file: "hit.wav"
  stretch: {stretch}
  mode: {}
  tempo_follow: {tempo_follow}
@track tape | instrument: audio/clip
"#,
            mode.as_str()
        );
        oc_dsl::parse(&text).unwrap()
    }

    /// Magnitude of the component at `hz`, windowed so a neighbouring tone
    /// does not leak into the answer.
    fn level(samples: &[f32], rate: u32, hz: f64) -> f64 {
        let frames = samples.len() / 2;
        let (mut re, mut im) = (0.0, 0.0);
        for frame in 0..frames {
            let phase = std::f64::consts::TAU * hz * frame as f64 / f64::from(rate);
            let window = 0.5 - 0.5 * (std::f64::consts::TAU * frame as f64 / frames as f64).cos();
            let sample = f64::from(samples[frame * 2]) * window;
            re += sample * phase.cos();
            im += sample * phase.sin();
        }
        (re * re + im * im).sqrt()
    }

    /// A harmonic series shaped by one band, the way a voice has a formant.
    /// Two sine tones cannot show a formant shift: an envelope moves the level
    /// of the harmonics under it, it does not move a tone on its own.
    fn voiced_source(rate: u32, frames: usize, formant_hz: f64) -> Vec<f32> {
        let mut source = Vec::with_capacity(frames * 2);
        for frame in 0..frames {
            let time = frame as f64 / f64::from(rate);
            let mut sample = 0.0;
            for harmonic in 1..=60 {
                let hz = 100.0 * f64::from(harmonic);
                let envelope = (-((hz - formant_hz) / 500.0).powi(2)).exp();
                sample += envelope * (std::f64::consts::TAU * hz * time).sin();
            }
            let sample = (sample * 0.1) as f32;
            source.extend_from_slice(&[sample, sample]);
        }
        source
    }

    /// Energy-weighted mean frequency: where the loudest bands sit.
    fn centroid(samples: &[f32], rate: u32) -> f64 {
        let (mut weighted, mut total) = (0.0, 0.0);
        let mut hz = 100.0;
        while hz <= 12_000.0 {
            let energy = level(samples, rate, hz);
            weighted += hz * energy;
            total += energy;
            hz += 100.0;
        }
        weighted / total
    }

    #[test]
    fn varispeed_formants_hold_while_the_pitch_follows_the_speed() {
        let rate = 48_000;
        let frames = 48_000;
        let source = voiced_source(rate, frames, 3_000.0);
        let render = |preserve: bool| {
            let mut project = make_project(120.0, 0.7, StretchMode::Varispeed, false);
            project.audio_clip_mut(0).unwrap().preserve_formants = preserve;
            let plan = resolve(&project, project.audio_clip(0).unwrap(), rate, frames).unwrap();
            let baked = plan
                .bake(&source, rate, ResampleQuality::DEFAULT_RENDER)
                .unwrap();
            (plan, baked)
        };

        let (kept_plan, kept) = render(true);
        let (moved_plan, moved) = render(false);
        assert!(kept_plan.preserve_formants);
        assert!(!moved_plan.preserve_formants);
        // Tape speed is length: seven tenths of the media, whichever formant
        // setting applies.
        assert_eq!(kept.len(), 33_600 * 2);
        assert_eq!(moved.len(), 33_600 * 2);

        let (kept_band, moved_band) = (centroid(&kept, rate), centroid(&moved, rate));
        // The speed alone takes the 3 kHz band to 3 / 0.7 = 4.3 kHz.
        assert!(
            (4_000.0..4_600.0).contains(&moved_band),
            "the tape shift moves the band up: {moved_band:.0} Hz"
        );
        // Preserving formants cancels that movement and leaves the band near
        // where the voice put it.
        assert!(
            (2_700.0..3_600.0).contains(&kept_band),
            "the band stays where the voice left it: {kept_band:.0} Hz"
        );
    }

    #[test]
    fn varispeed_compensates_explicit_pitch_at_unity_and_across_warp_sections() {
        let rate = 48_000;
        let frames = 96_000;
        let band_hz = 3_000.0;
        let source = voiced_source(rate, frames, band_hz);
        let pitch_probe: Vec<_> = (0..frames)
            .flat_map(|frame| {
                let phase = std::f64::consts::TAU * 440.0 * frame as f64 / f64::from(rate);
                [phase.sin() as f32; 2]
            })
            .collect();
        let fft = rustfft::FftPlanner::<f64>::new().plan_fft_forward(16_384);
        for (stretch, pitch, formant, warped) in [
            (1.0, 7.0, 0.0, false),
            (0.62, -5.2, 1.0, false),
            (0.95, 4.0, 2.5, true),
        ] {
            let mut project = make_project(120.0, stretch, StretchMode::Varispeed, false);
            let clip = project.audio_clip_mut(0).unwrap();
            clip.pitch = pitch;
            clip.formant = formant;
            clip.preserve_formants = true;
            if warped {
                clip.warp_markers.push(oc_dsl::ast::AudioWarpMarker {
                    source_seconds: 1.0,
                    target_seconds: 1.25,
                });
            }
            let plan = resolve(&project, project.audio_clip(0).unwrap(), rate, frames).unwrap();
            let rendered = plan
                .bake(&source, rate, ResampleQuality::DEFAULT_RENDER)
                .unwrap();
            let pitched = plan
                .bake(&pitch_probe, rate, ResampleQuality::DEFAULT_RENDER)
                .unwrap();
            let expected: Vec<_> = if warped {
                assert_eq!(plan.warp, [(48_000, 60_000), (96_000, 105_600)]);
                vec![(0, 60_000, 48_000), (60_000, 105_600, 48_000)]
            } else {
                vec![(0, (frames as f64 * stretch).round() as usize, frames)]
            };
            assert_eq!(rendered.len() / 2, expected.last().unwrap().1);
            for (start, end, input_frames) in expected {
                let middle = (start + end) / 2;
                let f0 = 440.0 * plan.pitch_ratio * input_frames as f64 / (end - start) as f64;
                let cycles = (middle - 6_000..middle + 6_000)
                    .filter(|&frame| pitched[frame * 2] <= 0.0 && pitched[frame * 2 + 2] > 0.0)
                    .count();
                let measured_pitch = cycles as f64 * 4.0;
                assert!(
                    (measured_pitch - f0).abs() < 12.0,
                    "expected {f0:.1} Hz, measured {measured_pitch:.1} Hz"
                );
                let mut spectrum: Vec<_> = (0..fft.len())
                    .map(|offset| {
                        let phase = std::f64::consts::TAU * offset as f64 / fft.len() as f64;
                        let sample = f64::from(rendered[(middle - fft.len() / 2 + offset) * 2]);
                        rustfft::num_complex::Complex::new(sample * (0.5 - 0.5 * phase.cos()), 0.0)
                    })
                    .collect();
                fft.process(&mut spectrum);
                let (energy, moment) = spectrum[..fft.len() / 2].iter().enumerate().fold(
                    (0.0, 0.0),
                    |(energy, moment), (bin, value)| {
                        let power = value.norm_sqr();
                        (energy + power, moment + power * bin as f64)
                    },
                );
                let band = moment / energy * f64::from(rate) / fft.len() as f64;
                let expected_band = band_hz * 2.0_f64.powf(formant / 12.0);
                assert!(
                    (band - expected_band).abs() < 0.18 * expected_band,
                    "stretch {stretch}, pitch {pitch}, formant {formant}, section {start}..{end}: {band:.0} Hz, expected {expected_band:.0} Hz"
                );
            }
        }
    }

    #[test]
    fn a_speed_past_the_formant_limit_is_refused_before_it_allocates() {
        let rate = 48_000;
        let frames = 48_000;
        let mut project = make_project(120.0, 4.0, StretchMode::Varispeed, false);
        project.audio_clip_mut(0).unwrap().preserve_formants = true;
        let error = resolve(&project, project.audio_clip(0).unwrap(), rate, frames).unwrap_err();
        assert!(
            error.contains("±12 semitones"),
            "the refusal names the limit: {error}"
        );

        // The same speed keeps the formants where the tape puts them when the
        // clip does not ask for compensation.
        project.audio_clip_mut(0).unwrap().preserve_formants = false;
        resolve(&project, project.audio_clip(0).unwrap(), rate, frames).unwrap();

        let mut project = make_project(120.0, 0.65, StretchMode::Varispeed, false);
        let clip = project.audio_clip_mut(0).unwrap();
        clip.pitch = 7.0;
        clip.preserve_formants = true;
        let error = resolve(&project, project.audio_clip(0).unwrap(), rate, frames).unwrap_err();
        assert!(error.contains("±12 semitones"), "{error}");
        project.audio_clip_mut(0).unwrap().formant = 3.0;
        resolve(&project, project.audio_clip(0).unwrap(), rate, frames).unwrap();
    }

    #[test]
    fn the_formant_limit_is_the_shift_the_effect_can_reach() {
        assert_eq!(
            oc_dsl::ast::MAX_FORMANT_SEMITONES as f32 * 100.0,
            oc_dsp::vocal_shift::MAX_FORMANT_CENTS
        );
    }

    #[test]
    fn varispeed_keeps_warp_timing_and_adds_manual_pitch() {
        let rate = 48_000;
        let frames = 48_000;
        let source: Vec<_> = (0..frames)
            .flat_map(|frame| {
                let signal =
                    (std::f64::consts::TAU * 440.0 * frame as f64 / f64::from(rate)).sin() as f32;
                [signal, signal]
            })
            .collect();
        let mut project = make_project(120.0, 1.0, StretchMode::Varispeed, false);
        let clip = project.audio_clip_mut(0).unwrap();
        clip.pitch = 12.0;
        clip.warp_markers.push(oc_dsl::ast::AudioWarpMarker {
            source_seconds: 0.5,
            target_seconds: 1.0,
        });
        oc_dsl::validate(&project).unwrap();
        let plan = resolve(&project, project.audio_clip(0).unwrap(), rate, frames).unwrap();
        assert_eq!(plan.warp[0], (24_000, 48_000));
        let rendered = plan
            .bake(&source, rate, ResampleQuality::DEFAULT_RENDER)
            .unwrap();
        assert_eq!(rendered.len(), 72_000 * 2);
        let measure = |start: usize| {
            (start..start + 12_000)
                .filter(|&frame| rendered[2 * frame] <= 0.0 && rendered[2 * frame + 2] > 0.0)
                .count()
        };
        assert!(measure(12_000).abs_diff(110) <= 2);
        assert!(measure(54_000).abs_diff(220) <= 2);

        // Streaming and one-shot baking are the same audio, so a cached bake can
        // stand in for a playback one.
        let pcm = crate::clip_pcm::ClipPcm::Resident(std::sync::Arc::new(source));
        let mut streamed = Vec::new();
        plan.bake_blocks(
            &pcm,
            rate,
            ResampleQuality::DEFAULT_RENDER,
            Default::default(),
            |block| {
                streamed.extend_from_slice(block);
                Ok(())
            },
        )
        .unwrap();
        assert_eq!(rendered, streamed);
    }

    #[test]
    fn varispeed_links_pitch_and_duration_across_bake_blocks() {
        use std::sync::Arc;
        let project = make_project(120.0, 2.0, StretchMode::Varispeed, false);
        let rate = 48_000;
        let input_frames = 100_000;
        let source: Vec<_> = (0..input_frames)
            .flat_map(|i| {
                let value =
                    (std::f64::consts::TAU * 440.0 * i as f64 / f64::from(rate)).sin() as f32;
                [value, value]
            })
            .collect();
        let clip = project.audio_clip(0).unwrap();
        let plan = resolve(&project, clip, rate, input_frames).unwrap();
        assert_eq!(plan.output_frames(input_frames, rate), 2 * input_frames);
        let whole = plan
            .bake(&source, rate, ResampleQuality::DEFAULT_RENDER)
            .unwrap();
        assert_eq!(whole.len(), 2 * plan.output_frames(input_frames, rate));
        let crossings = whole
            .chunks_exact(2)
            .skip(48_000)
            .take(48_000)
            .map(|frame| frame[0])
            .zip(whole.chunks_exact(2).skip(48_001).map(|frame| frame[0]))
            .filter(|(a, b)| *a <= 0.0 && *b > 0.0)
            .count();
        assert_eq!(crossings, 220);
        let pcm = crate::clip_pcm::ClipPcm::Resident(Arc::new(source));
        let mut start = 0;
        let mut blocks = 0;
        plan.bake_blocks(
            &pcm,
            rate,
            ResampleQuality::DEFAULT_RENDER,
            Default::default(),
            |block| {
                assert_eq!(block, &whole[start..start + block.len()]);
                start += block.len();
                blocks += 1;
                Ok(())
            },
        )
        .unwrap();
        assert_eq!(blocks, 2);
        assert_eq!(start, whole.len());
    }

    #[test]
    fn spooled_bake_stops_before_the_next_output_block() {
        use std::sync::Arc;
        use std::sync::atomic::{AtomicBool, Ordering};

        let source = crate::clip_pcm::ClipPcm::Resident(Arc::new(vec![0.1; 400_000]));
        let plan = StretchPlan::bypass();
        let cancelled = AtomicBool::new(false);
        let mut blocks = 0;
        let result = plan.bake_blocks(
            &source,
            48_000,
            ResampleQuality::PRESERVED,
            ClipCancellation::new(&cancelled, &|| false),
            |_| {
                blocks += 1;
                cancelled.store(true, Ordering::Relaxed);
                Ok(())
            },
        );
        assert!(result.is_err());
        assert_eq!(blocks, 1);
    }

    #[test]
    fn explicit_ratio_is_used_as_written() {
        let project = make_project(120.0, 1.25, StretchMode::Percussive, false);
        let resolved = resolve(&project, project.audio_clip(0).unwrap(), 48_000, 96_000).unwrap();
        assert_eq!(resolved.ratio, 1.25);
        assert_eq!(resolved.mode, StretchMode::Percussive);
        assert!(!resolved.is_bypass());
    }

    #[test]
    fn tempo_follow_fits_the_range_to_the_media() {
        // [1:1 - 3:1] is four seconds at 120 BPM; two seconds of media needs 2.0.
        let project = make_project(120.0, 1.0, StretchMode::Musical, true);
        let resolved = resolve(&project, project.audio_clip(0).unwrap(), 48_000, 96_000).unwrap();
        assert_eq!(resolved.ratio, 2.0);

        let slow = make_project(60.0, 1.0, StretchMode::Musical, true);
        let resolved = resolve(&slow, slow.audio_clip(0).unwrap(), 48_000, 96_000).unwrap();
        assert_eq!(resolved.ratio, 4.0);
    }

    #[test]
    fn ratio_one_and_mode_off_are_bypasses() {
        let unity = make_project(120.0, 1.0, StretchMode::Musical, false);
        assert!(
            resolve(&unity, unity.audio_clip(0).unwrap(), 48_000, 96_000)
                .unwrap()
                .is_bypass()
        );
        let off = make_project(120.0, 1.75, StretchMode::Off, false);
        let resolved = resolve(&off, off.audio_clip(0).unwrap(), 48_000, 96_000).unwrap();
        assert!(resolved.is_bypass());
        assert_eq!(resolved.ratio, 1.0);
    }

    #[test]
    fn out_of_range_ratios_are_refused_with_the_clip_name() {
        for value in [0.1, 4.5, f64::NAN] {
            let mut project = make_project(120.0, 1.5, StretchMode::Musical, false);
            project.audio_clip_mut(0).unwrap().stretch = value;
            let error =
                resolve(&project, project.audio_clip(0).unwrap(), 48_000, 96_000).unwrap_err();
            assert!(error.contains("audio clip 'hit'"), "{error}");
            assert!(error.contains("outside"), "{error}");
        }
    }

    #[test]
    fn tempo_follow_outside_the_range_is_refused() {
        // Eight seconds of media in the four-second range needs 0.5.
        let project = make_project(120.0, 1.0, StretchMode::Musical, true);
        let resolved = resolve(&project, project.audio_clip(0).unwrap(), 48_000, 384_000).unwrap();
        assert_eq!(resolved.ratio, 0.5);

        // Thirty-two seconds of media needs 0.125.
        let error =
            resolve(&project, project.audio_clip(0).unwrap(), 48_000, 1_536_000).unwrap_err();
        assert!(error.contains("outside"), "{error}");
    }

    #[test]
    fn pitch_composes_with_the_stretch_ratio_and_the_duration_holds() {
        let project = make_project(120.0, 1.25, StretchMode::Musical, false);
        let mut planned = project.clone();
        planned.audio_clip_mut(0).unwrap().pitch = 12.0;
        let plan = resolve(&planned, planned.audio_clip(0).unwrap(), 48_000, 96_000).unwrap();
        assert_eq!(plan.pitch_rate, 24_000);
        assert_eq!(plan.pitch_ratio, 2.0);
        assert_eq!(plan.ratio, 2.5);
        assert_eq!(plan.pitched_frames(96_000, 48_000), 48_000);
        assert!(!plan.is_bypass());

        // Two seconds of media stay two seconds of clip at every transposition.
        let tone = tone(2.0, 440.0);
        for semitones in [12.0, -12.0, 5.0, 0.5] {
            let mut project = project.clone();
            project.audio_clip_mut(0).unwrap().pitch = semitones;
            project.audio_clip_mut(0).unwrap().stretch = 1.0;
            let plan = resolve(
                &project,
                project.audio_clip(0).unwrap(),
                48_000,
                tone.len() / 2,
            )
            .unwrap();
            let baked = plan
                .bake(&tone, 48_000, ResampleQuality::DEFAULT_RENDER)
                .unwrap();
            let expected =
                stretched_frames(plan.pitched_frames(tone.len() / 2, 48_000), plan.ratio);
            assert_eq!(baked.len() / 2, expected, "{semitones}");
            assert_eq!(baked.len() / 2, tone.len() / 2, "{semitones}");
        }
    }

    #[test]
    fn pitch_zero_keeps_the_plan_a_bypass_and_bakes_the_same_samples() {
        let project = make_project(120.0, 1.5, StretchMode::Percussive, false);
        let plan = resolve(&project, project.audio_clip(0).unwrap(), 48_000, 96_000).unwrap();
        assert_eq!(plan.pitch_rate, 0);
        assert_eq!(plan.pitch_ratio, 1.0);
        assert_eq!(plan.ratio, 1.5);

        let input = click_train(20_000, 3_000);
        let baked = plan
            .bake(&input, 48_000, ResampleQuality::DEFAULT_RENDER)
            .unwrap();
        assert_eq!(baked, render(&input, 1.5, StretchMode::Percussive).unwrap());

        let unity = make_project(120.0, 1.0, StretchMode::Musical, false);
        let plan = resolve(&unity, unity.audio_clip(0).unwrap(), 48_000, 96_000).unwrap();
        assert!(plan.is_bypass());
    }

    #[test]
    fn pitch_outside_the_range_is_refused_with_the_clip_name() {
        for value in [24.5, -24.5, f64::NAN, f64::INFINITY] {
            let mut project = make_project(120.0, 1.0, StretchMode::Musical, false);
            project.audio_clip_mut(0).unwrap().pitch = value;
            let error =
                resolve(&project, project.audio_clip(0).unwrap(), 48_000, 96_000).unwrap_err();
            assert!(error.contains("audio clip 'hit'"), "{error}");
            assert!(error.contains("pitch"), "{error}");
            assert!(error.contains("-24..=24"), "{error}");
        }
    }

    #[test]
    fn pitch_with_mode_off_is_refused() {
        let mut project = make_project(120.0, 1.0, StretchMode::Off, false);
        project.audio_clip_mut(0).unwrap().pitch = 12.0;
        let error = resolve(&project, project.audio_clip(0).unwrap(), 48_000, 96_000).unwrap_err();
        assert!(error.contains("audio clip 'hit'"), "{error}");
        assert!(error.contains("stretch mode other than off"), "{error}");
    }

    #[test]
    fn a_pitch_that_pushes_the_ratio_over_the_bound_is_refused() {
        let mut project = make_project(120.0, 4.0, StretchMode::Musical, false);
        project.audio_clip_mut(0).unwrap().pitch = 12.0;
        let error = resolve(&project, project.audio_clip(0).unwrap(), 48_000, 96_000).unwrap_err();
        assert!(error.contains("outside 0.25..=4"), "{error}");
    }

    #[test]
    fn stretched_length_rounds_to_the_nearest_frame() {
        assert_eq!(stretched_frames(96_000, 2.0), 192_000);
        assert_eq!(stretched_frames(96_001, 0.5), 48_001);
        assert_eq!(stretched_frames(3, 1.25), 4);
        assert_eq!(stretched_frames(0, 2.0), 1);
    }

    fn tone(seconds: f64, frequency: f64) -> Vec<f32> {
        let frames = (seconds * 48_000.0).round() as usize;
        let mut samples = vec![0.0_f32; frames * 2];
        for frame in 0..frames {
            let value =
                (std::f64::consts::TAU * frequency * frame as f64 / 48_000.0).sin() as f32 * 0.4;
            samples[frame * 2] = value;
            samples[frame * 2 + 1] = value;
        }
        samples
    }

    fn click_train(frames: usize, spacing: usize) -> Vec<f32> {
        let mut samples = vec![0.0_f32; frames * 2];
        for frame in (0..frames).step_by(spacing) {
            samples[frame * 2] = 1.0;
            samples[frame * 2 + 1] = 1.0;
        }
        samples
    }

    /// Rising edges of the left channel above 10% of the peak.
    fn click_positions(samples: &[f32]) -> Vec<usize> {
        let peak = samples
            .iter()
            .fold(0.0_f32, |max, sample| max.max(sample.abs()));
        if peak <= 0.0 {
            return Vec::new();
        }
        let mut positions = Vec::new();
        let mut frame = 0;
        while frame < samples.len() / 2 {
            if samples[frame * 2].abs() > peak * 0.1 {
                positions.push(frame);
                while frame < samples.len() / 2 && samples[frame * 2].abs() > peak * 0.01 {
                    frame += 1;
                }
            }
            frame += 1;
        }
        positions
    }

    #[test]
    fn unity_returns_the_input_and_silence_stays_zero() {
        let input = click_train(4096, 512);
        assert_eq!(wsola(&input, 1.0).unwrap(), input);
        let silence = vec![0.0_f32; 8192];
        let stretched = wsola(&silence, 2.0).unwrap();
        assert!(stretched.iter().all(|sample| *sample == 0.0));
    }

    #[test]
    fn output_length_rounds_to_the_ratio() {
        let frames = 10_000;
        let input = vec![0.25_f32; frames * 2];
        for ratio in [0.5, 0.75, 1.25, 1.5, 2.0, 3.0] {
            let output = wsola(&input, ratio).unwrap();
            assert_eq!(output.len() / 2, stretched_frames(frames, ratio), "{ratio}");
        }
    }

    #[test]
    fn dc_offset_is_preserved_without_oscillation() {
        let input = vec![0.25_f32; 48_000 * 2];
        let output = wsola(&input, 1.25).unwrap();
        // The last window runs out of source and fades; check the steady state.
        for (index, sample) in output
            .iter()
            .enumerate()
            .take(output.len() - 1_000)
            .skip(200)
        {
            assert!(
                (sample - 0.25).abs() < 1e-3,
                "DC deviated to {sample} at {index} of {}",
                output.len()
            );
        }
    }

    #[test]
    fn a_sustained_ramp_stays_present_across_a_percussive_warp_boundary() {
        let input = (0..144_000)
            .flat_map(|frame| {
                let level = frame as f32 * 1e-6;
                [level, level * 0.5]
            })
            .collect::<Vec<_>>();
        let mut plan = StretchPlan::stretched(1.25, StretchMode::Percussive);
        let anchor = 12_000;
        plan.warp = vec![(9_600, anchor), (144_000, 180_000)];
        let output = plan
            .stretch_samples(&input, ClipCancellation::default())
            .unwrap();
        assert_eq!(output.len(), 180_000 * 2);
        let seam = &output[(anchor - 240) * 2..(anchor + 240) * 2];
        for (offset, frame) in seam.chunks_exact(2).enumerate() {
            assert!(
                frame[0] > 0.004,
                "the warp cut a sustained signal to {} at frame {}",
                frame[0],
                anchor - 240 + offset
            );
            assert_eq!(frame[1], frame[0] * 0.5);
        }
        let jump = (output[anchor * 2] - output[(anchor - 1) * 2]).abs();
        assert!(jump < 1e-6, "splice step {jump}");
    }

    #[test]
    fn click_train_keeps_one_hit_per_onset_at_two_to_one() {
        let input = click_train(50_000, 4_800);
        let output = wsola(&input, 2.0).unwrap();
        let positions = click_positions(&output);
        assert_eq!(positions.len(), 11, "smear or double hits: {positions:?}");
        for (index, position) in positions.iter().enumerate() {
            let expected = index * 9_600;
            assert!(
                (*position as i64 - expected as i64).abs() <= 96,
                "onset {index} at {position}, expected {expected}"
            );
        }
    }

    #[test]
    fn hard_left_signal_keeps_the_right_channel_silent() {
        let mut input = vec![0.0_f32; 48_000 * 2];
        for frame in 0..48_000 {
            input[frame * 2] =
                (std::f32::consts::TAU * 440.0 * frame as f32 / 48_000.0).sin() * 0.5;
        }
        let output = wsola(&input, 1.5).unwrap();
        assert!(
            output
                .iter()
                .skip(1)
                .step_by(2)
                .all(|sample| *sample == 0.0)
        );
    }

    #[test]
    fn short_input_keeps_its_length_and_attack() {
        let mut input = vec![0.0_f32; 100 * 2];
        input[0] = 1.0;
        input[1] = 1.0;
        let output = wsola(&input, 2.0).unwrap();
        assert_eq!(output.len() / 2, 200);
        assert_eq!(output[0], 1.0);
        assert_eq!(output[1], 1.0);
    }

    #[test]
    fn invalid_ratios_and_layouts_are_refused() {
        assert!(wsola(&[0.0; 8], 5.0).is_err());
        assert!(wsola(&[0.0; 8], f64::NAN).is_err());
        assert!(wsola(&[0.0; 7], 2.0).is_err());
    }

    #[test]
    fn stretching_is_deterministic() {
        let input = click_train(20_000, 3_000);
        let first = wsola(&input, 1.5).unwrap();
        let second = wsola(&input, 1.5).unwrap();
        assert_eq!(first, second);
    }
}
