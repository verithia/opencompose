use super::*;
use crate::resample::{ResampleQuality, resample};
use oc_dsp::biquad::{BiquadFilter, FilterType};
use std::{f64::consts::TAU, path::Path};

const NATIVE_RATE: u32 = 48_000;
const PRE_ROLL_FRAMES: usize = NATIVE_RATE as usize / 2;

fn three_tones() -> Vec<f32> {
    (0..NATIVE_RATE * 2)
        .flat_map(|frame| {
            let time = f64::from(frame) / f64::from(NATIVE_RATE);
            let sample = [40.0, 1_000.0, 16_000.0]
                .into_iter()
                .map(|hz| 0.1 * (TAU * hz * time).sin())
                .sum::<f64>() as f32;
            [sample, sample * 0.75]
        })
        .collect()
}

fn active_window(samples: &[f32]) -> &[f32] {
    // Give the filtered and unfiltered variants the same pre-roll and frame span.
    &samples[PRE_ROLL_FRAMES * 2..]
}

fn native_wav(path: &Path, samples: &[f32]) -> AudioBuffer {
    crate::wav::write_stereo_f32_wav(path, samples, NATIVE_RATE).unwrap();
    read_wav(path).unwrap()
}

fn compare(reference: &AudioBuffer, candidate: &AudioBuffer) -> CompareReport {
    compare_project_clock_buffers_cancellable(
        "reference.wav",
        reference,
        "candidate.wav",
        candidate,
        false,
        ComparisonCancellation::default(),
    )
    .unwrap()
}

fn band_delta(report: &CompareReport, center: f64) -> &BandDelta {
    report
        .measurement_validity
        .metrics
        .third_octave
        .octave
        .bands
        .iter()
        .find(|band| band.center_hz == Some(center))
        .unwrap()
}

fn close(value: f64, expected: f64, tolerance: f64) {
    assert!(
        (value - expected).abs() <= tolerance,
        "{value} vs {expected}"
    );
}

#[test]
fn native_evidence_high_shelf_is_outside_a_16_khz_listening_copy() {
    let directory = tempfile::tempdir().unwrap();
    let dry = three_tones();
    let mut wet = dry.clone();
    // The shelf is halfway to its 12 dB plateau at its 16 kHz corner.
    BiquadFilter::new(FilterType::HighShelf, 16_000.0, 0.707, 12.0, NATIVE_RATE)
        .process_stereo(&mut wet);
    let dry_path = directory.path().join("dry.wav");
    let reference = native_wav(&dry_path, active_window(&dry));
    let candidate = native_wav(&directory.path().join("shelf.wav"), active_window(&wet));
    let native = compare(&reference, &candidate);
    let validity = &native.measurement_validity;
    assert_eq!(native.alignment.applied_shift_samples, 0);
    assert_eq!(validity.aligned_pcm_frames, reference.frames());
    for source in [&validity.reference, &validity.candidate] {
        assert_eq!(source.sample_rate_hz, NATIVE_RATE);
        assert_eq!(source.source_channels, Some(2));
        assert_eq!(source.nyquist_ceiling_hz, 24_000.0);
    }
    let high = band_delta(&native, 16_000.0);
    assert_eq!(high.candidate_coverage.coverage, 1.0);
    assert_eq!(high.reference_coverage.coverage, 1.0);
    assert!(
        high.candidate_coverage
            .observed_hz
            .unwrap()
            .into_iter()
            .all(|edge| (14_000.0..=18_000.0).contains(&edge))
    );
    close(high.delta.value().unwrap(), 6.0, 0.12);
    close(band_delta(&native, 40.0).delta.value().unwrap(), 0.0, 0.12);

    let fold: Vec<_> = active_window(&wet)
        .chunks_exact(2)
        .map(|frame| (frame[0] + frame[1]) * 0.5)
        .collect();
    let reduced = resample(&fold, NATIVE_RATE, 16_000, ResampleQuality::DEFAULT_RENDER).unwrap();
    let delivery = directory.path().join("listening.wav");
    std::fs::write(
        &delivery,
        crate::wav::mono_wav_bytes(&reduced, 16_000).unwrap(),
    )
    .unwrap();
    let report = analyze_wav(&delivery).unwrap();
    let measured = &report.measurement_validity;
    assert_eq!(measured.source.sample_rate_hz, 16_000);
    assert_eq!(measured.source.source_channels, Some(1));
    assert_eq!(measured.source.nyquist_ceiling_hz, 8_000.0);
    assert_eq!(
        measured
            .metrics
            .stereo
            .as_ref()
            .unwrap()
            .correlation
            .reason(),
        Some(Reason::MissingChannel)
    );
    let octave = measured.metrics.octave.as_ref().unwrap();
    assert!(octave.support.window.analysis_frame_count > 0);
    let high = octave
        .bands
        .iter()
        .find(|band| band.center_hz == 16_000.0)
        .unwrap();
    assert_eq!(high.coverage.coverage, 0.0);
    assert_eq!(high.reading.reason(), Some(Reason::OutOfBand));
    assert_eq!(high.reading.value(), None);

    let mixed = compare_wavs(
        &dry_path,
        &delivery,
        CompareOptions {
            allow_mismatch: true,
            ..CompareOptions::default()
        },
    )
    .unwrap();
    let measured = &mixed.measurement_validity;
    assert_eq!(measured.candidate.sample_rate_hz, 16_000);
    assert_eq!(measured.candidate.comparison_sample_rate_hz, NATIVE_RATE);
    assert_eq!(measured.candidate.nyquist_ceiling_hz, 8_000.0);
    let high = band_delta(&mixed, 16_000.0);
    assert_eq!(high.reference_coverage.coverage, 1.0);
    assert_eq!(high.candidate_coverage.coverage, 0.0);
    assert_eq!(high.delta.reason(), Some(Reason::OutOfBand));
    assert_eq!(high.delta.value(), None);
    assert!(band_delta(&mixed, 40.0).delta.value().is_some());
}

#[test]
fn native_evidence_40_hz_peaking_eq_and_unchanged_control() {
    let directory = tempfile::tempdir().unwrap();
    let dry = three_tones();
    let mut wet = dry.clone();
    BiquadFilter::new(FilterType::Peak, 40.0, 1.4, 6.0, NATIVE_RATE).process_stereo(&mut wet);
    let reference = native_wav(&directory.path().join("dry.wav"), active_window(&dry));
    let candidate = native_wav(&directory.path().join("bass.wav"), active_window(&wet));
    let native = compare(&reference, &candidate);
    let bass = band_delta(&native, 40.0);
    assert_eq!(bass.reference_coverage.coverage, 1.0);
    assert_eq!(bass.candidate_coverage.coverage, 1.0);
    assert!(
        bass.candidate_coverage
            .observed_hz
            .unwrap()
            .into_iter()
            .all(|edge| (30.0..=60.0).contains(&edge))
    );
    close(bass.delta.value().unwrap(), 6.0, 0.12);
    close(
        band_delta(&native, 1_000.0).delta.value().unwrap(),
        0.0,
        0.12,
    );
    close(
        band_delta(&native, 16_000.0).delta.value().unwrap(),
        0.0,
        0.12,
    );

    let unchanged = compare(&reference, &reference);
    assert_eq!(unchanged.alignment.measured_lag_samples, Some(0));
    assert_eq!(unchanged.alignment.applied_shift_samples, 0);
    assert_eq!(unchanged.sample.max_abs_difference, 0.0);
    for center in [40.0, 1_000.0, 16_000.0] {
        assert_eq!(band_delta(&unchanged, center).delta.value(), Some(0.0));
    }
}

#[test]
fn native_evidence_short_impulse_reports_signed_delay_and_silence_has_no_lag() {
    let directory = tempfile::tempdir().unwrap();
    let frames = 24_000;
    let mut samples = vec![0.0; frames * 2];
    let mut delayed = samples.clone();
    let at = 5_000 * 2;
    let shift = 240 * 2;
    samples[at..at + 2].copy_from_slice(&[0.8, -0.8]);
    delayed[at + shift..at + shift + 2].copy_from_slice(&[0.8, -0.8]);
    let reference = native_wav(&directory.path().join("attack.wav"), &samples);
    let candidate = native_wav(&directory.path().join("delayed.wav"), &delayed);
    for (left, right, sign) in [(&reference, &candidate, 1), (&candidate, &reference, -1)] {
        let report = compare(left, right);
        assert_eq!(report.alignment.measured_lag_samples, Some(sign * 240));
        assert_eq!(report.alignment.measured_lag_ms, Some(sign as f64 * 5.0));
        assert_eq!(report.alignment.applied_shift_samples, 0);
        assert_eq!(report.alignment.applied_shift_ms, 0.0);
        assert_eq!(report.measurement_validity.aligned_pcm_frames, frames);
        close(report.sample.max_abs_difference, 0.8, 1e-6);
    }

    samples.fill(0.0);
    let silence = native_wav(&directory.path().join("silence.wav"), &samples);
    let report = compare(&silence, &silence);
    assert_eq!(report.alignment.measured_lag_samples, None);
    let lag = &report
        .measurement_validity
        .metrics
        .alignment
        .measured_lag_samples;
    assert_eq!(lag.value(), None);
    assert_eq!(lag.reason(), Some(Reason::BelowFloor));
    assert_eq!(report.alignment.applied_shift_samples, 0);
    assert_eq!(band_delta(&report, 16_000.0).delta.value(), None);
}
