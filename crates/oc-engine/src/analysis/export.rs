//! Measure the stereo mix as published, with only one interpolation window
//! and the meter's 100 ms energy readings retained across codec packets.
use super::*;
use crate::encode::EncodeSpec;
use oc_dsl::ast::ExportContainer;

/// Measure the written export and its true peak, or return no reading for
/// an empty WAV. The pre-quantization reading belongs to the encoder.
pub fn measure_export(
    path: &Path,
    spec: &EncodeSpec,
    report: &crate::encode::EncodeReport,
) -> Result<Option<(LevelMetrics, f64)>, String> {
    crate::encode::validate_sample_rate(spec.sample_rate)?;
    let mut meter = MixMeter::new(spec.sample_rate);
    match spec.container {
        ExportContainer::Wav => {
            let mut reader = crate::wav::open_reader(path).map_err(|error| error.to_string())?;
            let format = reader.spec();
            if format.sample_rate != spec.sample_rate || format.channels != 2 {
                return Err("Expected the exported stereo mix at its declared sample rate".into());
            }
            let frames = reader.duration() as usize;
            if frames != report.frames {
                return Err("Written WAV length differs from the mix".into());
            }
            let mut left = 0.;
            visit_wav_samples(path, &mut reader, 0..frames, |channel, sample| {
                if channel == 0 {
                    left = sample;
                } else {
                    meter.push([left, sample]);
                }
            })?;
        }
        ExportContainer::Flac | ExportContainer::Mp3 => {
            // Layer III can leave up to one frame of padding after gapless trim.
            let margin = if spec.container == ExportContainer::Mp3 {
                1152
            } else {
                0
            };
            let frames = crate::audio_clip::visit_export_packets(
                path,
                spec.sample_rate,
                report.frames.saturating_add(margin),
                |block| {
                    for frame in block.chunks_exact(2) {
                        meter.push([f64::from(frame[0]), f64::from(frame[1])]);
                    }
                },
            )?;
            if report.frames.abs_diff(frames) > margin {
                return Err("Written audio length differs from the mix".into());
            }
        }
    }
    Ok(meter.finish())
}

const HISTORY: usize = 2 * RESAMPLE_HALF + 1;

struct MixMeter {
    rate: u32,
    input: usize,
    output: usize,
    tail: [[f64; 2]; HISTORY],
    filters: [KWeight; 2],
    loudness: Loudness,
    detector: TruePeakDetector,
    peak: f64,
    true_peak: f64,
    squares: f64,
}

impl MixMeter {
    fn new(rate: u32) -> Self {
        Self {
            rate,
            input: 0,
            output: 0,
            tail: [[0.; 2]; HISTORY],
            filters: Default::default(),
            loudness: Default::default(),
            detector: TruePeakDetector::new(),
            peak: 0.,
            true_peak: 0.,
            squares: 0.,
        }
    }

    fn push(&mut self, frame: [f64; 2]) {
        self.true_peak = self
            .true_peak
            .max(self.detector.peak(frame[0] as f32, frame[1] as f32));
        for sample in frame {
            self.peak = self.peak.max(sample.abs());
            self.squares += sample * sample;
        }
        self.tail[self.input % HISTORY] = frame;
        self.input += 1;
        if self.rate == METER_RATE {
            self.weight(frame);
        } else {
            self.advance(false);
        }
    }

    fn weight(&mut self, [l, r]: [f64; 2]) {
        let l = self.filters[0].process(l);
        let r = self.filters[1].process(r);
        self.loudness.push(l * l + r * r);
        self.output += 1;
    }

    fn advance(&mut self, eof: bool) {
        let ratio = f64::from(METER_RATE) / f64::from(self.rate);
        let end = (self.input as f64 * ratio).round() as usize;
        while self.output < end {
            let pos = self.output as f64 / ratio;
            if !eof && pos as usize + RESAMPLE_HALF >= self.input {
                break;
            }
            let frame = std::array::from_fn(|channel| {
                interpolated(pos, self.rate, METER_RATE, self.input, |i| {
                    self.tail[i % HISTORY][channel]
                })
            });
            self.weight(frame);
        }
    }

    fn finish(mut self) -> Option<(LevelMetrics, f64)> {
        if self.input == 0 {
            return None;
        }
        self.advance(true);
        let true_peak = finish_true_peak(self.true_peak, || self.detector.peak(0.0, 0.0));
        let rms = (self.squares / (2 * self.input) as f64).sqrt();
        Some((
            LevelMetrics {
                peak_dbfs: db(self.peak),
                rms_dbfs: db(rms),
                crest_db: db(self.peak) - db(rms),
                integrated_lufs: self.loudness.integrated(),
                short_term_max_lufs: self.loudness.short_term_max(),
            },
            db(true_peak),
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use oc_dsl::ast::SampleFormat;

    #[test]
    fn report_matches_file_meter_across_resampler_and_gate_boundaries() {
        for rate in [8_000, 44_100, 48_000, 96_000] {
            let mut stream = MixMeter::new(rate);
            let mut audio = AudioBuffer {
                sample_rate: rate,
                channels: vec![Vec::new(), Vec::new()],
            };
            for i in 0..rate * 4 / 10 + 7 {
                let x = (f64::from(i) * 0.13).sin();
                let frame = [0.45 * x, -0.21 * x];
                stream.push(frame);
                audio.channels[0].push(frame[0]);
                audio.channels[1].push(frame[1]);
            }
            let (result, _) = stream.finish().unwrap();
            let expected = level_metrics(&audio);
            assert!((result.rms_dbfs - expected.rms_dbfs).abs() < 1e-9);
            assert_eq!(result.peak_dbfs, expected.peak_dbfs);
            assert_eq!(result.integrated_lufs, expected.integrated_lufs);
        }
    }

    #[test]
    fn export_true_peak_drains_without_adding_frames_or_loudness() {
        let directory = tempfile::tempdir().unwrap();
        let project = oc_dsl::parse("@project").unwrap();
        let mut spec = EncodeSpec::for_project(&project, 48_000);
        spec.wav.dither = false;
        for depth in [SampleFormat::F32, SampleFormat::I24] {
            spec.wav.depth = depth;
            for frames in [2, 4 * HOP_FRAMES - 1, 4 * HOP_FRAMES] {
                let path = directory
                    .path()
                    .join(format!("tail-{depth:?}-{frames}.wav"));
                let mut samples = vec![0.0; frames * 2];
                samples[frames * 2 - 4..].copy_from_slice(&[0.94, 0.0, 0.94, 0.0]);
                let expected = measure_stereo_interleaved(&samples, spec.sample_rate);
                let report = crate::encode::encode_to_file(&path, &spec, &samples).unwrap();
                assert_eq!(report.frames, frames);
                assert!((report.pre_clamp_true_peak_dbfs - 1.40).abs() < 0.02);
                let (level, true_peak) = measure_export(&path, &spec, &report).unwrap().unwrap();
                assert!((true_peak - report.pre_clamp_true_peak_dbfs).abs() < 1e-5);
                assert!((level.peak_dbfs - expected.peak_dbfs).abs() < 1e-5);
                assert!((level.rms_dbfs - expected.rms_dbfs).abs() < 1e-5);
                assert_eq!(level.integrated_lufs.is_some(), frames == 4 * HOP_FRAMES);
                if let Some(expected) = expected.integrated_lufs {
                    assert!((level.integrated_lufs.unwrap() - expected).abs() < 1e-5);
                }
                assert_eq!(level.short_term_max_lufs, None);
            }
        }
    }

    #[test]
    fn stream_meter_keeps_quiet_blocks_below_the_absolute_gate() {
        let rate = 48_000;
        let mut stream = MixMeter::new(rate);
        let mut interleaved = Vec::new();
        // A dual-mono 1 kHz sine at amplitude 0.5 reads about -6.01 LUFS.
        let amplitude = |target: f64| 0.5 * 10.0_f64.powf((target + 6.01) / 20.0);
        for target in [-68.0, -75.0] {
            let amplitude = amplitude(target);
            for frame in 0..6 * rate {
                let sample =
                    ((f64::from(frame) * std::f64::consts::TAU / 48.0).sin() * amplitude) as f32;
                interleaved.extend([sample; 2]);
                stream.push([f64::from(sample); 2]);
            }
        }
        let expected = measure_stereo_interleaved(&interleaved, rate);
        let (measured, _) = stream.finish().unwrap();
        let integrated = measured.integrated_lufs.unwrap();
        assert_eq!(Some(integrated), expected.integrated_lufs);
        assert!((integrated - -68.0).abs() < 0.1, "{integrated} LUFS");

        let mut silence = MixMeter::new(rate);
        for _ in 0..=4 * HOP_FRAMES {
            silence.push([0.0; 2]);
        }
        let (level, true_peak) = silence.finish().unwrap();
        assert_eq!(true_peak, NEG_INF_DB);
        assert_eq!(level.integrated_lufs, None);
    }
}
