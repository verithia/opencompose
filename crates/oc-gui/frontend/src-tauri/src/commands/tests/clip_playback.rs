//! A playback edit names at most one resize, and each resize keeps the media
//! the clip shows while moving its end.
use oc_dsl::ast;
use oc_dsl::timing::ProjectClock;

use super::core::audio_clip_slip_project;
use crate::commands::arrangement::*;

const RATE: u32 = 48_000;

fn clip(inner: &crate::state::AppStateInner) -> &ast::AudioClip {
    inner.project.audio_clip(0).unwrap()
}

fn range_seconds(inner: &crate::state::AppStateInner) -> (f64, f64) {
    ProjectClock::new(&inner.project.properties)
        .unwrap()
        .audio_clip_range_seconds(clip(inner))
        .unwrap()
}

#[test]
fn a_playback_edit_names_at_most_one_resize() {
    let end = ast::BarBeat::new(2, 1, 0);
    let one = |playback: AudioClipPlayback| ResizeIntent::try_from(&playback);
    assert_eq!(one(AudioClipPlayback::default()), Ok(ResizeIntent::Keep));
    assert_eq!(
        one(AudioClipPlayback {
            speed: Some(2.0),
            ..Default::default()
        }),
        Ok(ResizeIntent::Speed(2.0))
    );
    assert_eq!(
        one(AudioClipPlayback {
            fit_crop: Some(true),
            stretch_to: Some(end.clone()),
            ..Default::default()
        }),
        Ok(ResizeIntent::Fit(Some(end.clone())))
    );
    assert_eq!(
        one(AudioClipPlayback {
            tempo_follow: Some(true),
            stretch_to: Some(end.clone()),
            ..Default::default()
        }),
        Ok(ResizeIntent::End(end.clone()))
    );
    for playback in [
        AudioClipPlayback {
            speed: Some(2.0),
            stretch: Some(0.5),
            ..Default::default()
        },
        AudioClipPlayback {
            speed: Some(2.0),
            stretch_to: Some(end),
            ..Default::default()
        },
        AudioClipPlayback {
            fit_crop: Some(true),
            stretch: Some(0.5),
            ..Default::default()
        },
        AudioClipPlayback {
            speed: Some(2.0),
            tempo_follow: Some(true),
            ..Default::default()
        },
        AudioClipPlayback {
            fit_crop: Some(true),
            tempo_follow: Some(true),
            ..Default::default()
        },
    ] {
        assert!(one(playback).is_err());
    }
}

#[test]
fn two_resizes_in_one_edit_leave_the_clip_and_history_alone() {
    let (_dir, mut inner) = audio_clip_slip_project();
    let original = clip(&inner).clone();
    let error = set_audio_clip_playback_inner(
        &mut inner,
        0,
        AudioClipPlayback {
            speed: Some(2.0),
            stretch: Some(0.5),
            pitch: Some(3.0),
            ..Default::default()
        },
    )
    .unwrap_err();
    assert!(error.contains("Choose one of"), "{error}");
    assert_eq!(clip(&inner), &original);
    assert!(inner.undo.undo_entries().is_empty());
}

#[test]
fn a_speed_keeps_the_media_and_moves_the_end() {
    let (dir, mut inner) = audio_clip_slip_project();
    let edited = inner.project.audio_clip_mut(0).unwrap();
    edited.stretch_mode = ast::StretchMode::Varispeed;
    edited.offset_seconds = 1.0;
    let (start, end) = range_seconds(&inner);
    set_audio_clip_playback_inner(
        &mut inner,
        0,
        AudioClipPlayback {
            speed: Some(2.0),
            ..Default::default()
        },
    )
    .unwrap();
    let resized = clip(&inner);
    assert_eq!(resized.stretch, 0.5);
    assert_eq!(resized.offset_seconds, 0.5);
    let (new_start, new_end) = range_seconds(&inner);
    assert_eq!(new_start, start);
    assert!(
        (new_end - start - (end - start) / 2.0).abs() < 1e-9,
        "{new_end}"
    );
    assert_eq!(inner.undo.undo_entries()[0].tag, "stretch audio clip");

    // The media is a ramp of one millionth per frame, so the value heard names
    // the media frame: a quarter second in, tape at double speed has played
    // half a second of media past the one-second offset.
    let saved = oc_dsl::parse(&inner.dsl_source).unwrap();
    let mut pcm = vec![0.0_f32; 4 * RATE as usize * 2];
    oc_engine::audio_clip::mix_into_track(
        &mut pcm,
        &saved,
        saved.audio_clip(0).unwrap(),
        RATE,
        Some(dir.path()),
    )
    .unwrap();
    let at = (start * f64::from(RATE)) as usize + RATE as usize / 4;
    let heard = f64::from(pcm[at * 2]);
    assert!(
        (heard - 1.5 * f64::from(RATE) * 1e-6).abs() < 2e-3,
        "{heard}"
    );
}

#[test]
fn fit_crop_stretches_the_selected_region_into_the_clip() {
    let (_dir, mut inner) = audio_clip_slip_project();
    let edited = inner.project.audio_clip_mut(0).unwrap();
    edited.offset_seconds = 1.0;
    edited.loop_seconds = 1.0;
    let (start, end) = range_seconds(&inner);
    set_audio_clip_playback_inner(
        &mut inner,
        0,
        AudioClipPlayback {
            fit_crop: Some(true),
            ..Default::default()
        },
    )
    .unwrap();
    // One second of loop fills the whole placement, which keeps its range.
    let fitted = clip(&inner);
    let length = end - start;
    assert!((fitted.stretch - length).abs() < 1e-9, "{}", fitted.stretch);
    assert!((fitted.loop_seconds - length).abs() < 1e-9);
    assert!((fitted.offset_seconds - length).abs() < 1e-9);
    assert_eq!(range_seconds(&inner), (start, end));
    assert_eq!(inner.undo.undo_entries()[0].tag, "fit cropped audio");

    // Naming an end fits the same region into that end instead.
    let end_at = ast::BarBeat::new(2, 1, 0);
    let (_dir, mut inner) = audio_clip_slip_project();
    let edited = inner.project.audio_clip_mut(0).unwrap();
    edited.offset_seconds = 1.0;
    edited.loop_seconds = 1.0;
    set_audio_clip_playback_inner(
        &mut inner,
        0,
        AudioClipPlayback {
            fit_crop: Some(true),
            stretch_to: Some(end_at.clone()),
            ..Default::default()
        },
    )
    .unwrap();
    let (start, end) = range_seconds(&inner);
    assert_eq!(clip(&inner).time_range.end, end_at);
    assert!((clip(&inner).stretch - (end - start)).abs() < 1e-9);
}

#[test]
fn reversing_a_clip_changes_its_direction_and_nothing_else() {
    let (_dir, mut inner) = audio_clip_slip_project();
    let edited = inner.project.audio_clip_mut(0).unwrap();
    edited.offset_seconds = 1.0;
    edited.loop_seconds = 1.5;
    let mut expected = clip(&inner).clone();
    expected.reverse = true;
    set_audio_clip_playback_inner(
        &mut inner,
        0,
        AudioClipPlayback {
            reverse: Some(true),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(clip(&inner), &expected);
    assert!(
        oc_dsl::parse(&inner.dsl_source)
            .unwrap()
            .audio_clip(0)
            .unwrap()
            .reverse
    );
    assert_eq!(inner.undo.undo_entries()[0].tag, "reverse audio clip");
}

#[test]
fn a_bypassed_clip_keeps_its_ratio_until_processing_returns() {
    let (_dir, mut inner) = audio_clip_slip_project();
    inner.project.audio_clip_mut(0).unwrap().bypass_processing = true;
    let original = clip(&inner).clone();
    // Restating the ratio is not a resize, so the panel can send it.
    set_audio_clip_playback_inner(
        &mut inner,
        0,
        AudioClipPlayback {
            stretch: Some(original.stretch),
            ..Default::default()
        },
    )
    .unwrap();
    assert!(inner.undo.undo_entries().is_empty());
    let error = set_audio_clip_playback_inner(
        &mut inner,
        0,
        AudioClipPlayback {
            speed: Some(2.0),
            ..Default::default()
        },
    )
    .unwrap_err();
    assert!(error.contains("Enable clip processing"), "{error}");
    assert_eq!(clip(&inner), &original);
    assert!(inner.undo.undo_entries().is_empty());
}

#[test]
fn varispeed_takes_pitch_and_preserved_formants_in_one_edit() {
    let (_dir, mut inner) = audio_clip_slip_project();
    set_audio_clip_playback_inner(
        &mut inner,
        0,
        AudioClipPlayback {
            stretch_mode: Some(ast::StretchMode::Varispeed),
            speed: Some(1.25),
            pitch: Some(-2.0),
            preserve_formants: Some(true),
            ..Default::default()
        },
    )
    .unwrap();
    let saved = oc_dsl::parse(&inner.dsl_source).unwrap();
    let clip = saved.audio_clip(0).unwrap();
    assert_eq!(clip.stretch_mode, ast::StretchMode::Varispeed);
    assert_eq!(clip.stretch, 0.8);
    assert_eq!(clip.pitch, -2.0);
    assert!(clip.preserve_formants);
}
