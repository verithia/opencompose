use super::*;
use std::f64::consts::TAU;

const RATE: u32 = 48_000;

fn tone(rate: u32, frames: usize, hz: f64, gain: f64, phase: f64) -> Vec<f64> {
    (0..frames)
        .map(|frame| gain * (TAU * hz * frame as f64 / f64::from(rate) + phase).sin())
        .collect()
}

fn noise(frames: usize, mut seed: u32) -> Vec<f64> {
    (0..frames)
        .map(|_| {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            f64::from(seed as i32) / f64::from(i32::MAX) * 0.25
        })
        .collect()
}

fn report(rate: u32, channels: Vec<Vec<f64>>) -> StereoEvidence {
    analyze_pcm(StereoInput {
        buffer: &AudioBuffer {
            sample_rate: rate,
            channels,
        },
        first_frame: 120,
        channel_origin: ChannelOrigin::PcmInput,
    })
    .unwrap()
}

fn close(actual: f64, expected: f64, tolerance: f64) {
    assert!(
        (actual - expected).abs() <= tolerance,
        "{actual} vs {expected}"
    );
}

#[test]
fn stereo_evidence_swap_reverses_signed_level_and_nonzero_phase() {
    let lead = 0.73_f64;
    let left = tone(RATE, 48_000, 61.523_437_5, 0.8, lead);
    let right = tone(RATE, 48_000, 61.523_437_5, 0.2, 0.0);
    let normal = report(RATE, vec![left.clone(), right.clone()]);
    let swapped = report(RATE, vec![right, left]);
    let normal = &normal.frames[0].measurements.low_25_120_hz;
    let swapped = &swapped.frames[0].measurements.low_25_120_hz;
    close(normal.ild_db.value().unwrap(), 12.0412, 0.05);
    close(swapped.ild_db.value().unwrap(), -12.0412, 0.05);
    let left_phase = normal.phase.value.as_ref().unwrap();
    let right_phase = swapped.phase.value.as_ref().unwrap();
    close(left_phase.sin, lead.sin(), 1e-4);
    close(left_phase.cos, lead.cos(), 1e-4);
    close(right_phase.sin, -left_phase.sin, 1e-12);
    close(right_phase.cos, left_phase.cos, 1e-12);
    close(normal.coherence.value().unwrap(), 1.0, 1e-5);
    close(
        swapped.coherence.value().unwrap(),
        normal.coherence.value().unwrap(),
        1e-12,
    );
    close(
        normal.mid_dbfs.value().unwrap(),
        swapped.mid_dbfs.value().unwrap(),
        1e-12,
    );
    close(
        normal.side_dbfs.value().unwrap(),
        swapped.side_dbfs.value().unwrap(),
        1e-12,
    );
}

#[test]
fn stereo_evidence_fold_distinguishes_dual_mono_inversion_and_floor() {
    let left = noise(RATE as usize, 4);
    let dual = report(RATE, vec![left.clone(), left.clone()]);
    let inverted = report(RATE, vec![left.clone(), left.iter().map(|x| -x).collect()]);
    let one_sided = report(RATE, vec![left, vec![0.0; RATE as usize]]);
    let quiet = report(RATE, vec![vec![0.0; RATE as usize]; 2]);
    assert!(matches!(
        dual.source.channel_content,
        ChannelContent::DualMono
    ));
    let dual = &dual.frames[0].measurements.broadband;
    assert_eq!(dual.ild_db.value(), Some(0.0));
    assert_eq!(dual.mono_fold_loss_db.value(), Some(0.0));
    assert_eq!(dual.side_dbfs.upper_bound_db, Some(NEG_INF_DB));
    let inverted = &inverted.frames[0].measurements.broadband;
    assert_eq!(inverted.ild_db.value(), Some(0.0));
    close(inverted.phase.value.as_ref().unwrap().cos, -1.0, 1e-12);
    close(inverted.coherence.value().unwrap(), 1.0, 1e-12);
    assert_eq!(inverted.mid_dbfs.upper_bound_db, Some(NEG_INF_DB));
    assert_eq!(inverted.mono_fold_loss_db.value(), None);
    close(
        inverted.mono_fold_loss_db.lower_bound_db.unwrap(),
        inverted.side_dbfs.value().unwrap() - NEG_INF_DB,
        1e-10,
    );
    let one_sided = &one_sided.frames[0].measurements.broadband;
    assert!(one_sided.ild_db.lower_bound_db.unwrap() > 60.0);
    assert_eq!(one_sided.phase.reason, Some(Reason::BelowFloor));
    close(
        one_sided.mono_fold_loss_db.value().unwrap(),
        10.0 * 2.0_f64.log10(),
        1e-10,
    );
    let quiet = &quiet.frames[0].measurements.broadband;
    assert_eq!(quiet.ild_db.reason(), Some(Reason::BelowFloor));
    assert_eq!(quiet.mono_fold_loss_db.reason(), Some(Reason::BelowFloor));
    assert!(quiet.mono_fold_loss_db.lower_bound_db.is_none());
}

#[test]
fn stereo_evidence_equal_mono_folds_retain_different_side_energy() {
    let quantize = |sample: f64| (sample * 256.0).round() / 256.0;
    let mid = noise(RATE as usize, 4).into_iter().map(quantize);
    let side = noise(RATE as usize, 41).into_iter().map(quantize);
    let pair = |gain: f64| {
        let (left, right) = mid
            .clone()
            .zip(side.clone())
            .map(|(mid, side)| {
                let left = mid + gain * side;
                let right = mid - gain * side;
                // The fixture uses binary-exact values, so its mono folds are identical.
                assert_eq!((left + right) * 0.5, mid);
                (left, right)
            })
            .unzip();
        report(RATE, vec![left, right])
    };
    let narrow = pair(0.25);
    let wide = pair(1.0);
    for result in [&narrow, &wide] {
        assert!(matches!(
            result.source.channel_content,
            ChannelContent::StereoPair
        ));
    }
    let narrow = &narrow.frames[0].measurements.broadband;
    let wide = &wide.frames[0].measurements.broadband;
    close(
        wide.mid_dbfs.value().unwrap(),
        narrow.mid_dbfs.value().unwrap(),
        1e-10,
    );
    close(
        wide.side_dbfs.value().unwrap() - narrow.side_dbfs.value().unwrap(),
        20.0 * 4.0_f64.log10(),
        1e-10,
    );
    assert!(wide.mono_fold_loss_db.value().unwrap() > narrow.mono_fold_loss_db.value().unwrap());
}

#[test]
fn stereo_evidence_coherence_is_pooled_and_incomplete_context_is_explicit() {
    let left = noise(RATE as usize, 1);
    let right = noise(RATE as usize, 9);
    let varying = report(RATE, vec![left.clone(), right]);
    let identical = report(RATE, vec![left.clone(), left]);
    let independent = &varying.frames[0].measurements.low_25_120_hz;
    let coherent = &identical.frames[0].measurements.low_25_120_hz;
    assert!(
        independent.coherence.value().unwrap() < 0.25,
        "{independent:?}"
    );
    assert_eq!(independent.phase.reason, Some(Reason::LowCoherence));
    close(coherent.coherence.value().unwrap(), 1.0, 1e-12);
    assert_eq!(varying.window.analysis_frame_count, 4);
    assert_eq!(varying.window.hop_frames, 8_192);
    assert_eq!(varying.group_start_hop_frames, 24_576);
    assert_eq!(varying.unmeasured_tail_frames, 7_040);
    let first = &varying.frames[0];
    assert_eq!(first.complete_windows, 3);
    assert!(first.context_complete);
    assert_eq!(first.span.as_ref().unwrap().start_frame, 120);
    assert_eq!(first.span.as_ref().unwrap().end_frame_exclusive, 32_888);
    assert_eq!(first.center_frame, Some(16_503.5));
    let last = &varying.frames[1];
    assert_eq!(last.complete_windows, 1);
    assert!(!last.context_complete);
    assert!(last.measurements.broadband.ild_db.value().is_some());
    assert_eq!(
        last.measurements.broadband.coherence.reason(),
        Some(Reason::InsufficientFrames)
    );
    let short = report(RATE, vec![vec![0.1; 16_383]; 2]);
    assert_eq!(short.window.analysis_frame_count, 0);
    assert!(short.frames[0].span.is_none());
    assert_eq!(
        short.frames[0].measurements.broadband.ild_db.reason(),
        Some(Reason::InsufficientFrames)
    );
}

#[test]
fn stereo_evidence_preserves_common_bands_and_marks_partial_octaves() {
    for rate in [44_100, 48_000] {
        let left: Vec<_> = tone(rate, rate as usize, 60.0, 0.4, 0.0)
            .into_iter()
            .zip(tone(rate, rate as usize, 14_000.0, 0.4, 0.0))
            .map(|(low, high)| low + high)
            .collect();
        let right: Vec<_> = left.iter().map(|x| x * 0.25).collect();
        let result = report(rate, vec![left, right]);
        assert_eq!(result.source.sample_rate_hz, rate);
        assert!(result.source.source_bandwidth_hz.is_none());
        let bands = &result.bands;
        assert_eq!(bands.low_25_120_hz.observed_hz, Some([25.0, 120.0]));
        assert_eq!(bands.high_12_16_khz.observed_hz, Some([12_000.0, 16_000.0]));
        let readings = &result.frames[0].measurements;
        close(
            readings.low_25_120_hz.ild_db.value().unwrap(),
            12.0412,
            0.05,
        );
        close(
            readings.high_12_16_khz.ild_db.value().unwrap(),
            12.0412,
            0.05,
        );
        let octave = bands.octave_16_khz;
        if rate == 44_100 {
            assert_eq!(octave.observed_hz, Some([octave.nominal_hz[0], 22_050.0]));
            assert!(octave.coverage > 0.0 && octave.coverage < 1.0);
            assert_eq!(
                readings.octave_16_khz.ild_db.reason(),
                Some(Reason::PartialBand)
            );
        } else {
            assert_eq!(octave.coverage, 1.0);
            assert_eq!(octave.observed_hz, Some(octave.nominal_hz));
            close(
                readings.octave_16_khz.ild_db.value().unwrap(),
                12.0412,
                0.05,
            );
        }
    }
    let low_rate = report(8_000, vec![vec![0.1; 8_000]; 2]);
    assert_eq!(low_rate.bands.high_12_16_khz.coverage, 0.0);
    assert_eq!(low_rate.bands.high_12_16_khz.observed_hz, None);
    assert_eq!(
        low_rate.frames[0]
            .measurements
            .high_12_16_khz
            .ild_db
            .reason(),
        Some(Reason::OutOfBand)
    );
}

#[test]
fn stereo_evidence_time_local_power_tracks_a_pan_change() {
    let signal = noise(96_000, 41);
    let left: Vec<_> = signal
        .iter()
        .enumerate()
        .map(|(index, x)| if index < 48_000 { *x } else { x * 0.25 })
        .collect();
    let right: Vec<_> = signal
        .iter()
        .enumerate()
        .map(|(index, x)| if index < 48_000 { x * 0.25 } else { *x })
        .collect();
    let result = report(RATE, vec![left, right]);
    let frame = |index: usize| &result.frames[index].measurements.broadband;
    close(frame(0).ild_db.value().unwrap(), 12.0412, 0.05);
    close(frame(2).ild_db.value().unwrap(), -12.0412, 0.05);
}

#[test]
fn stereo_evidence_channel_provenance_distinguishes_mono_and_decoded_pairs() {
    let signal = noise(RATE as usize, 41);
    let mono = report(RATE, vec![signal.clone()]);
    assert!(matches!(mono.source.channel_content, ChannelContent::Mono));
    assert_eq!(mono.source.source_channels, Some(1));
    assert_eq!(
        mono.frames[0].measurements.broadband.ild_db.reason(),
        Some(Reason::MissingChannel)
    );
    let pair = AudioBuffer {
        sample_rate: RATE,
        channels: vec![signal.clone(), signal],
    };
    let decoded = |channel_origin| {
        analyze_pcm(StereoInput {
            buffer: &pair,
            first_frame: 0,
            channel_origin,
        })
        .unwrap()
    };
    let duplicate = decoded(ChannelOrigin::DecodedMonoDuplicated);
    assert!(matches!(
        duplicate.source.channel_content,
        ChannelContent::DuplicatedMono
    ));
    assert_eq!(duplicate.source.source_channels, Some(1));
    assert_eq!(duplicate.source.pcm_channels, 2);
    assert_eq!(
        duplicate.frames[0].measurements.broadband.ild_db.reason(),
        Some(Reason::MissingChannel)
    );
    let unknown = decoded(ChannelOrigin::DecodedToStereo);
    assert_eq!(unknown.source.source_channels, None);
    assert!(matches!(
        unknown.source.channel_content,
        ChannelContent::Undetermined
    ));
    assert_eq!(
        unknown.frames[0].measurements.broadband.ild_db.reason(),
        Some(Reason::Unavailable)
    );
}

#[test]
fn stereo_evidence_native_wav_distinguishes_mono_from_dual_mono() {
    let directory = tempfile::tempdir().unwrap();
    let mono = directory.path().join("mono.wav");
    let dual = directory.path().join("dual.wav");
    let samples: Vec<_> = noise(RATE as usize, 24)
        .into_iter()
        .map(|sample| sample as f32)
        .collect();
    let spec = hound::WavSpec {
        channels: 1,
        sample_rate: RATE,
        bits_per_sample: 32,
        sample_format: hound::SampleFormat::Float,
    };
    let mut writer = hound::WavWriter::create(&mono, spec).unwrap();
    for sample in &samples {
        writer.write_sample(*sample).unwrap();
    }
    writer.finalize().unwrap();
    let interleaved: Vec<_> = samples
        .into_iter()
        .flat_map(|sample| [sample, sample])
        .collect();
    crate::wav::write_stereo_f32_wav(&dual, &interleaved, RATE).unwrap();

    let passage = StereoPassage {
        start_s: 0.0,
        duration_s: 1.0,
    };
    let mono = analyze_file(&mono, passage, &|| false).unwrap();
    assert_eq!(mono.source.channel_origin, ChannelOrigin::PcmInput);
    assert_eq!(mono.source.pcm_channels, 1);
    assert_eq!(mono.source.source_channels, Some(1));
    assert!(matches!(mono.source.channel_content, ChannelContent::Mono));
    assert_eq!(
        mono.frames[0].measurements.broadband.ild_db.reason(),
        Some(Reason::MissingChannel)
    );

    let dual = analyze_file(&dual, passage, &|| false).unwrap();
    assert_eq!(dual.source.channel_origin, ChannelOrigin::PcmInput);
    assert_eq!(dual.source.pcm_channels, 2);
    assert_eq!(dual.source.source_channels, Some(2));
    assert!(matches!(
        dual.source.channel_content,
        ChannelContent::DualMono
    ));
    let broadband = &dual.frames[0].measurements.broadband;
    assert_eq!(broadband.ild_db.value(), Some(0.0));
    assert_eq!(broadband.mono_fold_loss_db.value(), Some(0.0));
}

#[test]
fn stereo_evidence_native_decode_preserves_mono_and_stereo() {
    use crate::encode::{EncodeSpec, encode_to_file};
    use oc_dsl::ast::ExportContainer;

    let directory = tempfile::tempdir().unwrap();
    let wav = directory.path().join("ratio.wav");
    let flac = directory.path().join("ratio.flac");
    let rate = 44_100;
    let samples: Vec<_> = tone(rate, rate as usize * 2, 14_000.0, 0.5, 0.0)
        .into_iter()
        .flat_map(|sample| [sample as f32, (sample * 0.25) as f32])
        .collect();
    crate::wav::write_stereo_f32_wav(&wav, &samples, rate).unwrap();
    encode_to_file(
        &flac,
        &EncodeSpec {
            container: ExportContainer::Flac,
            wav: Default::default(),
            flac: Default::default(),
            mp3: Default::default(),
            sample_rate: rate,
            channels: 2,
        },
        &samples,
    )
    .unwrap();
    let passage = StereoPassage {
        start_s: 0.115_111,
        duration_s: 0.8,
    };
    for (path, origin) in [
        (&wav, ChannelOrigin::PcmInput),
        (&flac, ChannelOrigin::DecodedNative),
    ] {
        let result = analyze_file(path, passage, &|| false).unwrap();
        assert_eq!(result.source.channel_origin, origin);
        assert_eq!(result.source.sample_rate_hz, rate);
        assert_eq!(result.source.source_channels, Some(2));
        assert!(matches!(
            result.source.channel_content,
            ChannelContent::StereoPair
        ));
        assert_eq!(result.passage.start_frame, 5_076);
        assert_eq!(result.passage.end_frame_exclusive, 40_356);
        close(
            result.frames[0]
                .measurements
                .high_12_16_khz
                .ild_db
                .value()
                .unwrap(),
            12.0412,
            0.05,
        );
    }
    use flacenc::{component::BitRepr, error::Verify, source::MemSource};
    let mono_flac = directory.path().join("mono.flac");
    let config = flacenc::config::Encoder::default().into_verified().unwrap();
    // Whole blocks keep the stream info and frame numbering in fixed-block mode.
    let mono_samples: Vec<_> = samples
        .chunks_exact(2)
        .take(config.block_size * 4)
        .map(|frame| (frame[0] * 30_000.0) as i32)
        .collect();
    let source = MemSource::from_samples(&mono_samples, 1, 16, rate as usize);
    let stream = flacenc::encode_with_fixed_block_size(&config, source, config.block_size).unwrap();
    let mut sink = flacenc::bitsink::ByteSink::new();
    stream.write(&mut sink).unwrap();
    std::fs::write(&mono_flac, sink.as_slice()).unwrap();
    let mono = analyze_file(
        &mono_flac,
        StereoPassage {
            start_s: 0.0,
            duration_s: 0.04,
        },
        &|| false,
    )
    .unwrap();
    assert_eq!(mono.source.channel_origin, ChannelOrigin::DecodedNative);
    assert_eq!(mono.source.pcm_channels, 1);
    assert_eq!(mono.source.source_channels, Some(1));
    assert!(matches!(mono.source.channel_content, ChannelContent::Mono));
    let error = analyze_file(
        &flac,
        StereoPassage {
            start_s: 1.9,
            duration_s: 1.0,
        },
        &|| false,
    )
    .unwrap_err();
    assert!(error.contains("exceeds the source duration"), "{error}");
}

#[test]
fn focused_power_keeps_native_highs_and_bass_and_marks_missing_channels() {
    let query = |rate: u32, duration: f64, hz, gain, band| {
        let buffer = AudioBuffer {
            sample_rate: rate,
            channels: vec![tone(
                rate,
                (duration * f64::from(rate)) as usize,
                hz,
                gain,
                0.0,
            )],
        };
        focused::measure_band(
            StereoInput {
                buffer: &buffer,
                first_frame: 11,
                channel_origin: ChannelOrigin::PcmInput,
            },
            band,
            ComparisonCancellation::default(),
        )
        .unwrap()
    };
    for (hz, band, duration) in [
        (45.0, [30.0, 60.0], 5.9),
        (16_000.0, [14_000.0, 18_000.0], 0.04),
    ] {
        let loud = query(RATE, duration, hz, 0.5, band);
        let quiet = query(RATE, duration, hz, 0.25, band);
        assert_eq!(loud.stereo.side_dbfs.reason(), Some(Reason::MissingChannel));
        let power = loud.channel_mean_dbfs.value().unwrap();
        close(power, -9.0309, 0.01);
        close(
            power - quiet.channel_mean_dbfs.value().unwrap(),
            6.0206,
            0.001,
        );
        assert_eq!(
            loud.extra_window_start_frame.unwrap() + loud.window.window_frames,
            loud.passage.end_frame_exclusive
        );
    }
    for (band, reason) in [
        ([14_000.0, 18_000.0], Reason::OutOfBand),
        ([7_000.0, 9_000.0], Reason::PartialBand),
        ([0.0, 1.0], Reason::InsufficientFrames),
    ] {
        let result = query(16_000, 0.04, 50.0, 0.5, band);
        assert_eq!(result.channel_mean_dbfs.reason(), Some(reason));
        assert!(result.channel_mean_dbfs.value().is_none());
    }
}

#[test]
fn focused_query_validates_before_opening_media() {
    let path = Path::new("absent.wav");
    let passage = StereoPassage {
        start_s: 0.0,
        duration_s: 1.0,
    };
    for hz in [[-1.0, 1.0], [0.0, f64::NAN], [60.0, 30.0], [1.0, 1.0]] {
        assert!(
            analyze_band(path, passage, hz, &|| false)
                .unwrap_err()
                .contains("Band limits")
        );
    }
    assert_eq!(
        analyze_band(path, passage, [30.0, 60.0], &|| true).unwrap_err(),
        CANCELLED
    );
}
