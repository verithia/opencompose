//! Joint admission for the offline comparison pipeline.

use super::{
    ALIGN_BANDS, ALIGN_FFT, ALIGN_HOP, AudioBuffer, CompareOptions, ComparisonAlignment, DTW_HOP,
    DTW_N_FFT, METER_RATE, alignment_lag_frames, complete_frames, project_clock_lag,
};

const MIB: usize = 1024 * 1024;
const MAX_DECODED_BYTES: usize = 192 * MIB;
const MAX_RESAMPLED_BYTES: usize = 96 * MIB;
const MAX_PCM_WORKING_BYTES: usize = 512 * MIB;
const MAX_METER_SAMPLES: usize = 24 * MIB;
const MAX_DTW_CELLS: usize = 4 * MIB;
const MAX_ALIGNMENT_BAND_FRAMES: usize = 96 * MIB;

#[derive(Clone, Copy)]
pub(super) struct ComparisonShape {
    pub sample_rate: u32,
    pub channels: usize,
    pub frames: usize,
}

impl From<&AudioBuffer> for ComparisonShape {
    fn from(buffer: &AudioBuffer) -> Self {
        Self {
            sample_rate: buffer.sample_rate,
            channels: buffer.channel_count(),
            frames: buffer.frames(),
        }
    }
}

impl ComparisonShape {
    fn bytes(self) -> Option<usize> {
        self.frames
            .checked_mul(self.channels)?
            .checked_mul(size_of::<f64>())
    }
}

pub(super) fn check_comparison_input(input: ComparisonShape) -> Result<(), String> {
    if !(1..=2).contains(&input.channels) {
        return Err("only mono and stereo files are supported".into());
    }
    if !(1..=crate::encode::MAX_SAMPLE_RATE).contains(&input.sample_rate) {
        return Err(format!(
            "comparison sample rate must be between 1 and {} Hz",
            crate::encode::MAX_SAMPLE_RATE
        ));
    }
    input
        .bytes()
        .filter(|&bytes| bytes <= MAX_DECODED_BYTES)
        .ok_or("comparison input exceeds the decoded PCM budget")?;
    Ok(())
}

pub(super) fn remaining_stereo_frames(other: Option<ComparisonShape>) -> usize {
    let accounted = other.map_or(0, |shape| shape.bytes().unwrap_or(usize::MAX));
    MAX_DECODED_BYTES.saturating_sub(accounted) / (2 * size_of::<f64>())
}

fn decoded_bytes(reference: ComparisonShape, candidate: ComparisonShape) -> Result<usize, String> {
    check_comparison_input(reference)?;
    check_comparison_input(candidate)?;
    reference
        .bytes()
        .and_then(|bytes| bytes.checked_add(candidate.bytes()?))
        .filter(|&bytes| bytes <= MAX_DECODED_BYTES)
        .ok_or_else(|| "comparison pair exceeds the decoded PCM budget".into())
}

pub(super) fn check_listening_pair_budget(
    reference: ComparisonShape,
    candidate: ComparisonShape,
) -> Result<(), String> {
    decoded_bytes(reference, candidate).map(|_| ())
}

pub(super) struct ComparisonPlan {
    pub candidate_frames: usize,
}

pub(super) fn comparison_plan(
    reference: ComparisonShape,
    candidate: ComparisonShape,
    options: CompareOptions,
    alignment: ComparisonAlignment,
) -> Result<ComparisonPlan, String> {
    let decoded = decoded_bytes(reference, candidate)?;
    if alignment == ComparisonAlignment::ProjectClock
        && (reference.sample_rate != candidate.sample_rate
            || reference.frames != candidate.frames
            || reference.channels != candidate.channels)
    {
        return Err(
            "project-clock comparison requires equal native rates, frame counts and channel counts"
                .into(),
        );
    }
    if !options.allow_mismatch {
        if reference.sample_rate != candidate.sample_rate {
            return Err(format!(
                "sample-rate mismatch: reference {} Hz, candidate {} Hz; resample first or set allow_mismatch",
                reference.sample_rate, candidate.sample_rate
            ));
        }
        if reference.frames != candidate.frames {
            return Err(format!(
                "length mismatch: reference {:.6} s ({} frames), candidate {:.6} s ({} frames); trim first or set allow_mismatch",
                reference.frames as f64 / f64::from(reference.sample_rate),
                reference.frames,
                candidate.frames as f64 / f64::from(candidate.sample_rate),
                candidate.frames
            ));
        }
    }

    let mut converted = candidate;
    let mut resampled = 0;
    if candidate.sample_rate != reference.sample_rate {
        converted.sample_rate = reference.sample_rate;
        converted.frames = if candidate.frames == 0 {
            0
        } else {
            let ratio = f64::from(reference.sample_rate) / f64::from(candidate.sample_rate);
            (candidate.frames as f64 * ratio).round().max(1.0) as usize
        };
        resampled = converted
            .bytes()
            .filter(|&bytes| bytes <= MAX_RESAMPLED_BYTES)
            .ok_or("comparison candidate exceeds the resampled PCM budget")?;
    }

    let overlap = reference.frames.min(converted.frames);
    if overlap < 1024 {
        return Err("aligned overlap is shorter than one analysis window".into());
    }

    // Loudness interpolates at the meter rate even when input PCM fits.
    let meter_samples = |shape: ComparisonShape| {
        let ratio = f64::from(METER_RATE) / f64::from(shape.sample_rate);
        ((shape.frames as f64 * ratio).round() as usize).checked_mul(shape.channels)
    };
    meter_samples(reference)
        .and_then(|samples| samples.checked_add(meter_samples(converted)?))
        .filter(|&samples| samples <= MAX_METER_SAMPLES)
        .ok_or("comparison exceeds the loudness sample budget; select a shorter excerpt")?;

    if alignment == ComparisonAlignment::Reference {
        // Alignment can only shorten the overlap. The DTW frame count and band
        // width are monotonic in that length.
        let features = complete_frames(overlap, DTW_N_FFT, DTW_HOP);
        if features >= 2 {
            let duration = overlap as f64 / f64::from(reference.sample_rate);
            let band = dtw_band_frames(
                dtw_band_seconds(duration, options.stems),
                reference.sample_rate,
            );
            dtw_layout(features, features, band)?;
        }
        let mel_frames = complete_frames(overlap, ALIGN_FFT, ALIGN_HOP);
        if mel_frames >= 8 {
            let lags =
                alignment_lag_frames(reference.sample_rate, options.stems).min(mel_frames - 8);
            mel_frames
                .checked_mul(2 * lags + 1)
                .and_then(|frames| frames.checked_mul(ALIGN_BANDS))
                .filter(|&cells| cells <= MAX_ALIGNMENT_BAND_FRAMES)
                .ok_or("comparison exceeds the alignment work budget; select a shorter excerpt")?;
        }
    }

    // The overlap retains a copy of each cropped channel. Reserve scratch
    // for both mono channels or the envelope power, sums and outputs.
    let working_bytes = || {
        let crop = overlap
            .checked_mul(reference.channels.checked_add(converted.channels)?)?
            .checked_mul(size_of::<f64>())?;
        let envelope_hop = (f64::from(reference.sample_rate) / 100.0).round().max(1.0) as usize;
        let scratch = overlap
            .checked_mul(2)?
            .checked_add(1)?
            .checked_add(overlap.div_ceil(envelope_hop).checked_mul(4)?)?
            .checked_mul(size_of::<f64>())?;
        let metrics = decoded
            .checked_add(resampled)?
            .checked_add(crop)?
            .checked_add(scratch.max(super::body_fft::working_bytes(overlap)?))?;
        if alignment == ComparisonAlignment::ProjectClock {
            let lag_scratch =
                project_clock_lag::working_bytes(reference.sample_rate, overlap, options.stems)?;
            Some(metrics.max(decoded.checked_add(lag_scratch)?))
        } else {
            Some(metrics)
        }
    };
    working_bytes()
        .filter(|&bytes| bytes <= MAX_PCM_WORKING_BYTES)
        .ok_or("comparison exceeds the working memory budget; select a shorter excerpt")?;

    Ok(ComparisonPlan {
        candidate_frames: converted.frames,
    })
}

pub(super) fn dtw_band_seconds(duration: f64, stems: bool) -> f64 {
    if stems {
        (0.03 * duration).clamp(0.10, 0.40)
    } else {
        (0.05 * duration).clamp(0.25, 1.50)
    }
}

pub(super) fn dtw_band_frames(band_s: f64, rate: u32) -> usize {
    let hop_s = DTW_HOP as f64 / f64::from(rate);
    ((band_s / hop_s).round() as usize).max(2)
}

pub(super) struct DtwLayout {
    pub band: usize,
    pub width: usize,
    pub cells: usize,
}

pub(super) fn dtw_layout(n: usize, m: usize, band: usize) -> Result<DtwLayout, &'static str> {
    let layout = || {
        let band = band.max(n.abs_diff(m).checked_add(2)?);
        let width = band.checked_mul(2)?.checked_add(1)?;
        let cells = n.checked_mul(width)?;
        (cells <= MAX_DTW_CELLS).then_some(DtwLayout { band, width, cells })
    };
    layout().ok_or("comparison exceeds the DTW cell budget; select a shorter excerpt")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::analysis::{
        ComparisonMode, ComparisonWindow, compare_buffers, compare_wavs, prepare_comparison_wav,
        read_comparison_pair, read_wav_window,
    };
    use std::io::{Seek, SeekFrom, Write};
    use std::path::Path;

    fn wav_header(path: &Path, rate: u32, channels: u16, frames: u32) -> std::fs::File {
        let mut file = std::fs::File::create(path).unwrap();
        let block_align = channels * 4;
        let bytes = frames * u32::from(block_align);
        file.write_all(b"RIFF").unwrap();
        file.write_all(&(36 + bytes).to_le_bytes()).unwrap();
        file.write_all(b"WAVEfmt ").unwrap();
        file.write_all(&16u32.to_le_bytes()).unwrap();
        file.write_all(&3u16.to_le_bytes()).unwrap();
        file.write_all(&channels.to_le_bytes()).unwrap();
        file.write_all(&rate.to_le_bytes()).unwrap();
        file.write_all(&(rate * u32::from(block_align)).to_le_bytes())
            .unwrap();
        file.write_all(&block_align.to_le_bytes()).unwrap();
        file.write_all(&32u16.to_le_bytes()).unwrap();
        file.write_all(b"data").unwrap();
        file.write_all(&bytes.to_le_bytes()).unwrap();
        file
    }

    #[test]
    fn comparison_cancellation_stops_an_active_wav_reader_before_the_missing_payload() {
        use crate::analysis::{ComparisonCancellation, read_comparison_pair_cancellable};
        use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("truncated.wav");
        let mut wav = wav_header(&path, 48_000, 1, 24_000);
        wav.write_all(&vec![0; 12_288 * size_of::<f32>()]).unwrap();
        drop(wav);

        let flag = AtomicBool::new(false);
        let checks = AtomicUsize::new(0);
        let checkpoint = || {
            if checks.fetch_add(1, Ordering::Relaxed) == 9 {
                flag.store(true, Ordering::Release);
            }
            flag.load(Ordering::Acquire)
        };
        let compare = |cancel| {
            read_comparison_pair_cancellable(
                &path,
                &path,
                None,
                ComparisonMode::ListeningOnly,
                cancel,
            )
        };
        let error = compare(ComparisonCancellation::new(&checkpoint))
            .err()
            .unwrap();
        assert!(error.contains("Audio comparison cancelled"), "{error}");
        assert!(flag.load(Ordering::Acquire));
        let error = compare(ComparisonCancellation::default()).err().unwrap();
        assert!(!error.contains("cancelled"), "{error}");
    }

    #[test]
    fn comparison_cancellation_keeps_admission_ahead_of_an_unreadable_payload() {
        use crate::analysis::{ComparisonCancellation, read_comparison_pair_cancellable};

        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("oversized.wav");
        let frames = (MAX_DECODED_BYTES / (size_of::<f64>() * 2) + 1) as u32;
        wav_header(&path, 48_000, 1, frames);
        let compare = |stop| {
            read_comparison_pair_cancellable(
                &path,
                &path,
                None,
                ComparisonMode::ListeningOnly,
                ComparisonCancellation::new(stop),
            )
            .err()
            .unwrap()
        };
        let needed = compare(&|| false);
        assert!(
            needed.contains("pair exceeds the decoded PCM budget"),
            "{needed}"
        );
        assert_eq!(compare(&|| true), "Audio comparison cancelled");
    }

    #[test]
    fn comparison_rejects_joint_header_claims_before_either_payload() {
        let directory = tempfile::tempdir().unwrap();
        let left = directory.path().join("left.wav");
        let right = directory.path().join("right.wav");
        let frames = (MAX_DECODED_BYTES / (size_of::<f64>() * 2) + 1) as u32;
        wav_header(&left, 48_000, 1, frames);
        wav_header(&right, 48_000, 1, frames);
        assert!(
            prepare_comparison_wav(&left, None)
                .unwrap()
                .decode()
                .is_err()
        );
        let error = compare_wavs(&left, &right, CompareOptions::default()).unwrap_err();
        assert!(
            error.contains("pair exceeds the decoded PCM budget"),
            "{error}"
        );
    }

    #[test]
    fn comparison_rejects_extreme_resampling_before_payload() {
        let directory = tempfile::tempdir().unwrap();
        let left = directory.path().join("left.wav");
        let right = directory.path().join("right.wav");
        wav_header(&left, 192_000, 2, 2048);
        wav_header(&right, 1, 2, 100);
        let error = compare_wavs(
            &left,
            &right,
            CompareOptions {
                allow_mismatch: true,
                ..CompareOptions::default()
            },
        )
        .unwrap_err();
        assert!(error.contains("resampled PCM budget"), "{error}");
    }

    #[test]
    fn comparison_rejects_wide_dtw_before_payload() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("dtw.wav");
        wav_header(&path, 192_000, 1, 9_000_000);
        let error = compare_wavs(&path, &path, CompareOptions::default()).unwrap_err();
        assert!(error.contains("DTW cell budget"), "{error}");
    }

    #[test]
    fn comparison_rejects_body_fft_expansion_before_payload() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("body.wav");
        wav_header(&path, 48_000, 2, 2_200_003);
        let error = compare_wavs(&path, &path, CompareOptions::default()).unwrap_err();
        assert!(error.contains("working memory budget"), "{error}");
    }

    #[test]
    fn awkward_length_body_fft_preserves_the_peak_of_an_exact_bin() {
        let frames = 3001;
        let source = AudioBuffer {
            sample_rate: 48_000,
            channels: vec![
                (0..frames)
                    .map(|frame| (std::f64::consts::TAU * 5.0 * frame as f64 / frames as f64).sin())
                    .collect(),
            ],
        };
        assert!(!crate::analysis::body_fft::smooth_fft_len(frames));
        let mut fft = crate::analysis::BodyFft::new(frames).unwrap();
        let expected_peak = source.channels[0]
            .iter()
            .fold(0.0_f64, |peak, sample| peak.max(sample.abs()))
            * 0.5;
        let peak = fft
            .band_peak(
                &source,
                &crate::analysis::BodyFft::band_bins(source.sample_rate, frames, [20.0, 120.0]),
                Default::default(),
            )
            .unwrap();
        assert!(
            (peak - expected_peak).abs() < 1e-12,
            "{peak} vs {expected_peak}"
        );
        assert!(
            fft.band_peak(
                &source,
                &crate::analysis::BodyFft::band_bins(source.sample_rate, frames, [120.0, 2000.0]),
                Default::default()
            )
            .unwrap()
                < 1e-12
        );
    }

    #[test]
    fn comparison_bounds_meter_work_and_admits_standard_windows() {
        let slow = ComparisonShape {
            sample_rate: 1,
            channels: 1,
            frames: 1024,
        };
        assert_eq!(
            comparison_plan(
                slow,
                slow,
                CompareOptions::default(),
                ComparisonAlignment::Reference
            )
            .err()
            .as_deref(),
            Some("comparison exceeds the loudness sample budget; select a shorter excerpt"),
        );

        for sample_rate in [44_100, 48_000] {
            let standard = ComparisonShape {
                sample_rate,
                channels: 2,
                frames: 30 * sample_rate as usize,
            };
            assert!(
                comparison_plan(
                    standard,
                    standard,
                    CompareOptions::default(),
                    ComparisonAlignment::Reference
                )
                .is_ok()
            );
        }
    }

    #[test]
    fn comparison_admits_late_window_and_matches_direct_pcm_report() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("late.wav");
        let rate = 48_000;
        let frames = 24_000;
        let offset = 30_000_000;
        let mut file = wav_header(&path, rate, 1, offset + frames);
        file.seek(SeekFrom::Start(44 + 4 * u64::from(offset)))
            .unwrap();
        for frame in 0..frames {
            let sample = (frame as f32 * 0.057).sin() * 0.25;
            file.write_all(&sample.to_le_bytes()).unwrap();
        }
        drop(file);
        let start = f64::from(offset) / f64::from(rate);
        let options = CompareOptions::default();
        let pair = read_comparison_pair(
            &path,
            &path,
            Some(ComparisonWindow {
                reference_start: start,
                candidate_start: start,
                duration: 0.5,
            }),
            ComparisonMode::Metrics(options),
        )
        .unwrap();
        let (direct, direct_start) = read_wav_window(&path, start, 0.5).unwrap();
        assert_eq!(pair.reference.start_s, start);
        assert_eq!(pair.reference.start_s, direct_start);
        assert_eq!(pair.reference.buffer.channels, direct.channels);
        let report = compare_buffers(
            "left",
            &pair.reference.buffer,
            "right",
            &pair.candidate.buffer,
            options,
        )
        .unwrap();
        let direct = compare_buffers("left", &direct, "right", &direct, options).unwrap();
        assert_eq!(
            serde_json::to_value(report).unwrap(),
            serde_json::to_value(direct).unwrap()
        );
    }
}
