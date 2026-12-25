//! Rate-dependent checks shared by structured clip edits and the renderer.
use super::{AUDIO_CLIP_STRETCH_RATIO, AudioClip, MAX_RATIO, MIN_RATIO, StretchMode, StretchPlan};

/// Check the transposition step at the active device rate without loading
/// media. The clip lowerer has already applied source tempo and speed.
/// Leave file lengths, warp sections and output-rate checks to preparation.
/// Unchanged failures in an opened document must not prevent repairing
/// a different sample. Index the previous inputs only on the error path.
pub fn check_transposition_changes(
    previous: &oc_dsl::ast::Project,
    next: &oc_dsl::ast::Project,
    sample_rate: u32,
) -> Result<(), String> {
    check_transposition_changes_for_tracks(previous, &next.tracks, sample_rate)
}

/// Check selected next tracks. The previous score still supplies unchanged
/// occurrence identities, including clips that moved to another track.
pub fn check_transposition_changes_for_tracks<'a>(
    previous: &oc_dsl::ast::Project,
    next: impl IntoIterator<Item = &'a oc_dsl::ast::Track>,
    sample_rate: u32,
) -> Result<(), String> {
    use std::collections::HashMap;
    let mut previous_clips = None;
    for clip in transposed(next) {
        if let Err(error) = plan(clip, sample_rate, clip.stretch) {
            let before = previous_clips.get_or_insert_with(|| {
                transposed(&previous.tracks)
                    .map(|c| (c.name.as_str(), c))
                    .collect::<HashMap<_, _>>()
            });
            // Lowering names each occurrence with its placement and pass IDs.
            if !before.get(clip.name.as_str()).is_some_and(|old| {
                old.pitch == clip.pitch
                    && old.stretch == clip.stretch
                    && old.formant == clip.formant
                    && old.preserve_formants == clip.preserve_formants
                    && old.stretch_mode == clip.stretch_mode
            }) {
                return Err(error);
            }
        }
    }
    Ok(())
}

fn transposed<'a>(
    tracks: impl IntoIterator<Item = &'a oc_dsl::ast::Track>,
) -> impl Iterator<Item = &'a AudioClip> {
    tracks
        .into_iter()
        .flat_map(|track| track.audio_clips())
        .filter(|clip| {
            clip.pitch != 0.0
                && !clip.bypass_processing
                && !clip.tempo_follow
                && !matches!(clip.stretch_mode, StretchMode::Off | StretchMode::Varispeed)
        })
}

pub(super) fn plan(
    clip: &AudioClip,
    sample_rate: u32,
    stretch: f64,
) -> Result<StretchPlan, String> {
    let (pitch_rate, pitch_ratio) = pitch_step(sample_rate, clip.pitch);
    // A varispeed plan's pitch step is not part of its ratio: the ratio is the
    // tape speed, and the pitch step is applied section by section afterwards.
    let linked = clip.stretch_mode == StretchMode::Varispeed;
    let ratio = if linked {
        stretch
    } else {
        stretch * pitch_ratio
    };
    if !AUDIO_CLIP_STRETCH_RATIO.contains(&ratio) {
        return Err(format!(
            "audio clip '{}': stretch ratio {ratio:.4} is outside {MIN_RATIO}..={MAX_RATIO}",
            clip.name
        ));
    }
    // A linked plan compensates each section's tape shift and pitch step, so only the
    // clip's stated displacement is bounded here; the sections are checked once
    // the plan knows its lengths. Any other plan corrects for its pitch step,
    // which is the same for every frame.
    let correction = clip.formant
        - if clip.preserve_formants && !linked {
            12.0 * pitch_ratio.log2()
        } else {
            0.0
        };
    let formant_cents = (correction * 100.0) as f32;
    let formant_limit = oc_dsp::vocal_shift::MAX_FORMANT_CENTS + 0.1;
    if !formant_cents.is_finite() || formant_cents.abs() > formant_limit {
        return Err(format!(
            "audio clip '{}': formant correction must be within ±{} semitones",
            clip.name,
            oc_dsl::ast::MAX_FORMANT_SEMITONES
        ));
    }
    Ok(StretchPlan {
        ratio,
        mode: clip.stretch_mode,
        pitch_rate,
        pitch_ratio,
        formant_cents,
        preserve_formants: linked && clip.preserve_formants,
        warp: Vec::new(),
    })
}

/// Resample rate and its actual multiplier for a transposition in semitones.
///
/// The rate is rounded to a whole number, so the multiplier is the ratio the
/// resampler really applies; `(0, 1.0)` means no pitch step.
fn pitch_step(sample_rate: u32, semitones: f64) -> (u32, f64) {
    if semitones == 0.0 || sample_rate == 0 {
        return (0, 1.0);
    }
    let nominal = 2.0_f64.powf(semitones / 12.0);
    let rate = (f64::from(sample_rate) / nominal).round().max(1.0) as u32;
    (rate, f64::from(sample_rate) / f64::from(rate))
}
