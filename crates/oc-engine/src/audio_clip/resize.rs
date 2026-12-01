//! Resizing an audio clip: what a new speed or length does to its stored fields.
//!
//! A clip's fields live in two clocks. `offset_seconds`, `loop_seconds` and the
//! warp targets are positions in the processed media and the fades are lengths
//! of the placement, so a resize that moves the placement moves everything with
//! it, or the clip would land on another part of the file.
//!
//! Every way of asking for a different speed is that one edit with a different
//! answer to "how long should it take": [`Resize::Ratio`] keeps the placement
//! and lets the media move underneath it, [`Resize::Speed`] keeps the media that
//! fills the placement, [`Resize::Length`] stretches the whole placement, and
//! [`Resize::Fit`] stretches the cropped region itself.

use std::path::Path;

use oc_dsl::ast::{AudioClip, Project, StretchMode};

use crate::stretch::{MAX_RATIO, MAX_SPEED, MIN_RATIO, MIN_SPEED};

/// What a resize asks for. Lengths are in project seconds.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Resize {
    /// Set the duration ratio, keeping the placement length.
    Ratio(f64),
    /// Play the media at this speed; the placement follows the media it shows.
    Speed(f64),
    /// Stretch everything the placement shows to this length.
    Length(f64),
    /// Stretch the region the offset and loop select to this length.
    Fit(f64),
}

/// The clip as it plays now, in seconds.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Geometry {
    /// Placement length.
    pub length: f64,
    /// Processed length of the whole media at [`Self::ratio`].
    pub content: f64,
    /// Ratio the clip renders at, including one derived from tempo follow.
    pub ratio: f64,
}

impl Geometry {
    /// Measure a clip against its decoded media.
    pub fn of(project: &Project, clip: &AudioClip, root: Option<&Path>) -> Result<Self, String> {
        let clock = oc_dsl::timing::ProjectClock::new(&project.properties)?;
        let (start, end) = clock.audio_clip_range_seconds(clip)?;
        let content = super::content_seconds(project, clip, root)?;
        let ratio = if clip.tempo_follow {
            content / super::source_seconds(clip, root)?
        } else {
            clip.stretch
        };
        Ok(Self {
            length: end - start,
            content,
            ratio,
        })
    }
}

/// A clip after a resize, and the placement length the edit produced.
#[derive(Debug, Clone, PartialEq)]
pub struct Resized {
    pub clip: AudioClip,
    /// Placement length in project seconds.
    pub length: f64,
}

/// Work out a resize without touching the clip.
///
/// A ratio or a length outside the stretcher's range is refused rather than
/// clamped, so the result always plays as asked.
pub fn plan(clip: &AudioClip, now: Geometry, resize: Resize) -> Result<Resized, String> {
    if clip.bypass_processing || clip.stretch_mode == StretchMode::Off {
        return Err("Enable clip processing before changing speed.".into());
    }
    if !in_ratio_range(now.ratio) || !finite_length(now.length) {
        return Err("The clip's current length cannot be resized.".into());
    }
    // A loop repeats instead of running out, so it fills the placement and is
    // the whole region a fit sees; otherwise the media left after the offset
    // ends the clip early when it is shorter than the placement.
    let (filled, cropped) = if clip.loop_seconds > 0.0 {
        (now.length, now.length.min(clip.loop_seconds))
    } else {
        let filled = now.length.min((now.content - clip.offset_seconds).max(0.0));
        (filled, filled)
    };
    let (ratio, length) = match resize {
        Resize::Ratio(ratio) => (ratio, now.length),
        Resize::Speed(speed) => {
            if !(MIN_SPEED..=MAX_SPEED).contains(&speed) {
                return Err(format!(
                    "Clip speed must be between {MIN_SPEED} and {MAX_SPEED}."
                ));
            }
            let ratio = 1.0 / speed;
            (ratio, filled * ratio / now.ratio)
        }
        Resize::Length(length) => {
            if !finite_length(length) {
                return Err("A clip needs a length after its start.".into());
            }
            (now.ratio * length / now.length, length)
        }
        Resize::Fit(length) => {
            if !finite_length(length) {
                return Err("A clip needs a length after its start.".into());
            }
            if cropped <= 0.0 {
                return Err("Fit needs media the clip shows.".into());
            }
            (now.ratio * length / cropped, length)
        }
    };
    if !in_ratio_range(ratio) {
        return Err(format!(
            "Clip duration ratio must be between {MIN_RATIO} and {MAX_RATIO}."
        ));
    }
    let mut clip = clip.clone();
    // A stated ratio keeps the slot, so every position in it stays where the
    // author put it and the media moves underneath. Every other resize moves
    // the slot: media positions follow the ratio and the fades follow the slot.
    let (media, placement) = match resize {
        Resize::Ratio(_) => (1.0, 1.0),
        _ => (ratio / now.ratio, length / now.length),
    };
    for marker in &mut clip.warp_markers {
        marker.target_seconds *= media;
    }
    clip.offset_seconds *= media;
    clip.loop_seconds *= media;
    clip.fade_in_seconds *= placement;
    clip.fade_out_seconds *= placement;
    clip.crossfade_seconds *= placement;
    // A clip that fits its whole media to its placement keeps doing so at a new
    // length, which derives the same ratio; every other resize states a ratio,
    // which following the tempo would overwrite.
    let following = clip.tempo_follow && matches!(resize, Resize::Length(_));
    if !following {
        clip.stretch = ratio;
    }
    clip.tempo_follow = following;
    Ok(Resized { clip, length })
}

fn in_ratio_range(ratio: f64) -> bool {
    (MIN_RATIO..=MAX_RATIO).contains(&ratio)
}

fn finite_length(seconds: f64) -> bool {
    seconds.is_finite() && seconds > 0.0
}

#[cfg(test)]
mod tests {
    use oc_dsl::ast::{AudioWarpMarker, BarBeat, StretchMode, TimeRange};

    use super::*;

    fn clip() -> AudioClip {
        AudioClip {
            name: "lead".into(),
            track: "vocal".into(),
            playlist_lane: None,
            file: "take.wav".into(),
            time_range: TimeRange {
                start: BarBeat {
                    bar: 1,
                    beat: 1,
                    subdivision: 0,
                },
                end: BarBeat {
                    bar: 1,
                    beat: 3,
                    subdivision: 0,
                },
            },
            placement: Default::default(),
            offset_seconds: 0.0,
            stereo_offset_seconds: 0.0,
            gain_db: 0.0,
            fade_in_seconds: 0.25,
            fade_out_seconds: 0.5,
            fade_curves: Default::default(),
            invert: false,
            reverse: false,
            crossfade_seconds: 0.125,
            stretch: 1.0,
            stretch_mode: StretchMode::Musical,
            tempo_follow: false,
            pitch: 0.0,
            formant: 0.0,
            bypass_processing: false,
            preserve_formants: false,
            warp_markers: vec![AudioWarpMarker {
                source_seconds: 1.0,
                target_seconds: 2.0,
            }],
            loop_seconds: 0.0,
            take_group: None,
            take: None,
            muted: false,
            gain_envelope: Vec::new(),
            gain_envelope_interpolation: Default::default(),
        }
    }

    fn now(length: f64, content: f64) -> Geometry {
        Geometry {
            length,
            content,
            ratio: 1.0,
        }
    }

    #[test]
    fn a_speed_keeps_the_media_and_moves_media_positions_with_the_ratio() {
        // Four seconds of a five-second file at ratio 1, played twice as fast.
        let mut clip = clip();
        clip.offset_seconds = 0.5;
        let resized = plan(&clip, now(4.0, 5.0), Resize::Speed(2.0)).unwrap();
        assert_eq!(resized.clip.stretch, 0.5);
        assert_eq!(resized.length, 2.0);
        // Media positions halve, so the same frames are selected.
        assert_eq!(resized.clip.offset_seconds, 0.25);
        assert_eq!(resized.clip.warp_markers[0].target_seconds, 1.0);
        // Fades are lengths of the placement, which also halved.
        assert_eq!(resized.clip.fade_in_seconds, 0.125);
        assert_eq!(resized.clip.fade_out_seconds, 0.25);
        assert_eq!(resized.clip.crossfade_seconds, 0.0625);
    }

    #[test]
    fn a_speed_ends_where_the_media_ends() {
        // A placement longer than the file falls silent after it, so the
        // resized clip ends with the media instead of keeping the silence.
        let clip = clip();
        let resized = plan(&clip, now(8.0, 5.0), Resize::Speed(2.0)).unwrap();
        assert_eq!(resized.length, 2.5);
        assert_eq!(resized.clip.stretch, 0.5);
    }

    #[test]
    fn a_speed_keeps_a_loop_repeating_through_the_placement() {
        let mut clip = clip();
        clip.loop_seconds = 0.75;
        let resized = plan(&clip, now(4.0, 5.0), Resize::Speed(2.0)).unwrap();
        assert_eq!(resized.length, 2.0);
        assert_eq!(resized.clip.loop_seconds, 0.375);
    }

    #[test]
    fn a_speed_starts_from_the_ratio_the_clip_renders_at() {
        // A tempo-following clip renders at its derived ratio, not its stored
        // one; media positions are in that ratio's seconds.
        let mut clip = clip();
        clip.tempo_follow = true;
        clip.stretch = 1.0;
        clip.offset_seconds = 1.0;
        let geometry = Geometry {
            length: 4.0,
            content: 8.0,
            ratio: 2.0,
        };
        let resized = plan(&clip, geometry, Resize::Speed(1.0)).unwrap();
        assert!(!resized.clip.tempo_follow);
        assert_eq!(resized.clip.stretch, 1.0);
        assert_eq!(resized.length, 2.0);
        assert_eq!(resized.clip.offset_seconds, 0.5);
    }

    #[test]
    fn a_length_keeps_a_clip_fitting_its_whole_media() {
        let mut clip = clip();
        clip.tempo_follow = true;
        clip.warp_markers.clear();
        let geometry = Geometry {
            length: 4.0,
            content: 4.0,
            ratio: 0.8,
        };
        let resized = plan(&clip, geometry, Resize::Length(2.0)).unwrap();
        assert!(resized.clip.tempo_follow);
        assert_eq!(resized.clip.stretch, clip.stretch);
        assert_eq!(resized.length, 2.0);
        assert_eq!(resized.clip.fade_out_seconds, 0.25);
    }

    #[test]
    fn a_ratio_keeps_the_slot_and_moves_the_media_under_it() {
        // Faster inside the same four seconds: the anchors and the crop stay
        // where the author put them and the media plays ahead of them.
        let mut clip = clip();
        clip.offset_seconds = 1.0;
        let resized = plan(&clip, now(4.0, 5.0), Resize::Ratio(2.0)).unwrap();
        assert_eq!(resized.clip.stretch, 2.0);
        assert_eq!(resized.length, 4.0);
        assert_eq!(resized.clip.offset_seconds, 1.0);
        assert_eq!(resized.clip.warp_markers[0].target_seconds, 2.0);
        assert_eq!(resized.clip.fade_in_seconds, 0.25);
    }

    #[test]
    fn a_length_stretches_everything_the_placement_shows() {
        let clip = clip();
        let resized = plan(&clip, now(4.0, 9.0), Resize::Length(6.0)).unwrap();
        assert_eq!(resized.clip.stretch, 1.5);
        assert_eq!(resized.length, 6.0);
        assert_eq!(resized.clip.fade_out_seconds, 0.75);
    }

    #[test]
    fn a_fit_stretches_the_cropped_region_into_the_length() {
        // A loop of two processed seconds at ratio 2 inside a four-second
        // placement, fit to three seconds: those two seconds become three, so
        // the ratio grows by 3/2 from the one the clip renders at.
        let mut clip = clip();
        clip.stretch = 2.0;
        clip.offset_seconds = 1.0;
        clip.loop_seconds = 2.0;
        let geometry = Geometry {
            length: 4.0,
            content: 18.0,
            ratio: 2.0,
        };
        let resized = plan(&clip, geometry, Resize::Fit(3.0)).unwrap();
        assert_eq!(resized.clip.stretch, 3.0);
        assert_eq!(resized.length, 3.0);
        assert_eq!(resized.clip.offset_seconds, 1.5);
        assert_eq!(resized.clip.loop_seconds, 3.0);
        // The fades follow the placement, which went from four seconds to three.
        assert_eq!(resized.clip.fade_out_seconds, 0.375);
    }

    #[test]
    fn a_fit_into_the_length_the_crop_already_takes_changes_nothing() {
        let mut clip = clip();
        clip.offset_seconds = 1.0;
        clip.loop_seconds = 2.0;
        let resized = plan(&clip, now(2.0, 9.0), Resize::Fit(2.0)).unwrap();
        assert_eq!(resized.clip, clip);
        assert_eq!(resized.length, 2.0);
    }

    #[test]
    fn a_resize_that_keeps_the_ratio_keeps_every_field() {
        let mut clip = clip();
        clip.offset_seconds = 1.5;
        clip.loop_seconds = 0.75;
        let resized = plan(&clip, now(4.0, 5.0), Resize::Speed(1.0)).unwrap();
        assert_eq!(resized.clip, clip);
        assert_eq!(resized.length, 4.0);
    }

    #[test]
    fn a_speed_past_the_range_is_refused_rather_than_clamped() {
        let clip = clip();
        for speed in [0.0, -1.0, f64::NAN, MIN_SPEED - 0.01, MAX_SPEED + 0.01] {
            let error = plan(&clip, now(4.0, 5.0), Resize::Speed(speed)).unwrap_err();
            assert!(
                error.contains("Clip speed must be between"),
                "speed {speed}: {error}"
            );
        }
        for speed in [MIN_SPEED, MAX_SPEED] {
            assert!(plan(&clip, now(4.0, 5.0), Resize::Speed(speed)).is_ok());
        }
    }

    #[test]
    fn a_resize_past_the_ratio_range_names_the_ratio() {
        let clip = clip();
        for resize in [
            Resize::Ratio(MAX_RATIO + 0.01),
            Resize::Ratio(f64::NAN),
            Resize::Length(4.0 * MAX_RATIO + 0.01),
            Resize::Fit(4.0 * MAX_RATIO + 0.01),
        ] {
            let error = plan(&clip, now(4.0, 5.0), resize).unwrap_err();
            assert!(
                error.contains("Clip duration ratio must be between"),
                "{resize:?}: {error}"
            );
        }
    }

    #[test]
    fn a_length_needs_to_end_after_the_start() {
        let clip = clip();
        for resize in [
            Resize::Length(0.0),
            Resize::Fit(-1.0),
            Resize::Length(f64::INFINITY),
        ] {
            let error = plan(&clip, now(4.0, 5.0), resize).unwrap_err();
            assert!(error.contains("needs a length"), "{resize:?}: {error}");
        }
    }

    #[test]
    fn a_fit_of_a_clip_that_shows_nothing_is_refused() {
        let mut clip = clip();
        clip.offset_seconds = 5.0;
        let error = plan(&clip, now(4.0, 5.0), Resize::Fit(2.0)).unwrap_err();
        assert!(error.contains("Fit needs media the clip shows"), "{error}");
    }

    #[test]
    fn a_resize_needs_processing_to_mean_anything() {
        let mut clip = clip();
        clip.stretch_mode = StretchMode::Off;
        let error = plan(&clip, now(4.0, 5.0), Resize::Speed(2.0)).unwrap_err();
        assert!(error.contains("Enable clip processing"), "{error}");
        let mut clip = self::clip();
        clip.bypass_processing = true;
        let error = plan(&clip, now(4.0, 5.0), Resize::Speed(2.0)).unwrap_err();
        assert!(error.contains("Enable clip processing"), "{error}");
    }
}
