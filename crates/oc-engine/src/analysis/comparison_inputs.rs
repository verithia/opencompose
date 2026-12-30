//! Pair admission for offline A/B analysis and matched listening.

use std::fs::File;
use std::io::{Read, Seek};
use std::path::Path;

use super::{
    AudioBuffer, CompareOptions, ComparisonAlignment, ComparisonCancellation, ComparisonShape,
    LevelMetrics, PreparedComparisonWav, SingleMeasurementValidity, check_comparison_budget,
    check_comparison_input, check_listening_pair_budget, comparison_plan,
    level_window_measurement_validity_cancellable, prepare_comparison_wav_frames,
    prepare_comparison_wav_reader,
};
use crate::audio_clip;

/// Source times in seconds. Each file has its own frame clock.
#[derive(Clone, Copy)]
pub struct ComparisonWindow {
    pub reference_start: f64,
    pub candidate_start: f64,
    pub duration: f64,
}

/// Listening converts the excerpts independently and has no alignment stage.
pub enum ComparisonMode {
    Metrics(CompareOptions),
    ListeningOnly,
}

/// Decoded samples and the actual source position after rounding.
pub struct ComparisonInput {
    pub buffer: AudioBuffer,
    pub start_s: f64,
    pub decoded_to_stereo: bool,
}

/// A pair admitted together before comparison or listening.
pub struct ComparisonPair {
    pub reference: ComparisonInput,
    pub candidate: ComparisonInput,
}

/// An already verified source. Its path is a decoder hint and diagnostic label.
pub struct OpenedComparisonSource<'a> {
    pub path: &'a Path,
    pub file: File,
}

/// A render artifact opened by the caller, with its verified native geometry.
pub struct ProjectClockWav<'a> {
    pub path: &'a Path,
    pub file: File,
    pub sample_rate: u32,
    pub frames: usize,
    pub channels: u16,
}

/// Admit a verified span before reading the render artifacts to check their digests.
pub fn check_project_clock_comparison_budget(
    sample_rate: u32,
    frames: usize,
    channels: u16,
    stems: bool,
) -> Result<(), String> {
    let shape = ComparisonShape {
        sample_rate,
        frames,
        channels: usize::from(channels),
    };
    comparison_plan(
        shape,
        shape,
        CompareOptions {
            stems,
            allow_mismatch: false,
        },
        ComparisonAlignment::ProjectClock,
    )
    .map(|_| ())
}

fn stage_project_clock_wav(
    input: ProjectClockWav<'_>,
    frames: std::ops::Range<usize>,
) -> Result<PreparedComparisonWav<'_, impl Read + Seek>, String> {
    let reader = crate::wav::open_file_reader(input.file)
        .map_err(|error| format!("{}: {error}", input.path.display()))?;
    let spec = reader.spec();
    if spec.sample_format != hound::SampleFormat::Float || spec.bits_per_sample != 32 {
        return Err("project-clock comparison requires a 32-bit float WAV".into());
    }
    if spec.sample_rate != input.sample_rate
        || spec.channels != input.channels
        || reader.duration() as usize != input.frames
    {
        return Err("project-clock WAV does not match its declared native geometry".into());
    }
    prepare_comparison_wav_frames(input.path, reader, frames)
}

/// Read two complete native spans, bounding both inputs before decoding PCM.
pub fn read_project_clock_pair_cancellable(
    reference: ProjectClockWav<'_>,
    candidate: ProjectClockWav<'_>,
    stems: bool,
    cancel: ComparisonCancellation<'_>,
) -> Result<ComparisonPair, String> {
    let reference_error = |error: String| format!("comparison reference failed: {error}");
    let candidate_error = |error: String| format!("comparison candidate failed: {error}");
    cancel.check()?;
    let reference_frames = reference.frames;
    let reference =
        stage_project_clock_wav(reference, 0..reference_frames).map_err(reference_error)?;
    cancel.check()?;
    let candidate_frames = candidate.frames;
    let candidate =
        stage_project_clock_wav(candidate, 0..candidate_frames).map_err(candidate_error)?;
    comparison_plan(
        reference.shape(),
        candidate.shape(),
        CompareOptions {
            stems,
            allow_mismatch: false,
        },
        ComparisonAlignment::ProjectClock,
    )
    .map_err(|error| format!("comparison failed: {error}"))?;
    Ok(ComparisonPair {
        reference: Pending::Wav(reference)
            .finish(cancel)
            .map_err(reference_error)?,
        candidate: Pending::Wav(candidate)
            .finish(cancel)
            .map_err(candidate_error)?,
    })
}

/// Native level evidence for one verified project-clock artifact window.
pub fn measure_project_clock_window(
    input: ProjectClockWav<'_>,
    frames: std::ops::Range<usize>,
    cancel: ComparisonCancellation<'_>,
) -> Result<(LevelMetrics, SingleMeasurementValidity), String> {
    cancel.check()?;
    let (buffer, _) = stage_project_clock_wav(input, frames)?.decode_cancellable(cancel)?;
    level_window_measurement_validity_cancellable(&buffer, cancel).map_err(str::to_owned)
}

enum Pending<'a, R> {
    Wav(PreparedComparisonWav<'a, R>),
    Media(ComparisonInput),
}

impl<R: Read + Seek> Pending<'_, R> {
    fn shape(&self) -> ComparisonShape {
        match self {
            Self::Wav(wav) => wav.shape(),
            Self::Media(input) => (&input.buffer).into(),
        }
    }

    fn finish(self, cancel: ComparisonCancellation<'_>) -> Result<ComparisonInput, String> {
        cancel.check()?;
        match self {
            Self::Wav(wav) => {
                let (buffer, start_s) = wav.decode_cancellable(cancel)?;
                Ok(ComparisonInput {
                    buffer,
                    start_s,
                    decoded_to_stereo: false,
                })
            }
            Self::Media(input) => Ok(input),
        }
    }
}

struct ComparisonMedia<'a> {
    path: &'a Path,
    opened: Option<File>,
}

fn stage_wav<'a>(
    input: &mut ComparisonMedia<'a>,
    window: Option<(f64, f64)>,
) -> Result<Option<PreparedComparisonWav<'a, impl Read + Seek + use<>>>, String> {
    let path = input.path;
    if path
        .extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("wav"))
    {
        let file = input
            .opened
            .take()
            .map_or_else(|| File::open(path), Ok)
            .map_err(|error| format!("{}: {error}", path.display()))?;
        let reader = crate::wav::open_file_reader(file)
            .map_err(|error| format!("{}: {error}", path.display()))?;
        return prepare_comparison_wav_reader(path, reader, window).map(Some);
    }
    Ok(None)
}

fn prepare<'a, R: Read + Seek>(
    wav: Option<PreparedComparisonWav<'a, R>>,
    input: ComparisonMedia<'_>,
    window: Option<(f64, f64)>,
    other: Option<ComparisonShape>,
    cancel: ComparisonCancellation<'_>,
) -> Result<Pending<'a, R>, String> {
    cancel.check()?;
    if let Some(wav) = wav {
        return Ok(Pending::Wav(wav));
    }
    let (buffer, start_s) = if let Some((start, duration)) = window {
        decode_window(input, start, duration, other, cancel)?
    } else {
        (decode_stream(input.path, other, cancel)?, 0.0)
    };
    Ok(Pending::Media(ComparisonInput {
        buffer,
        start_s,
        decoded_to_stereo: true,
    }))
}

fn decode_window(
    input: ComparisonMedia<'_>,
    start: f64,
    duration: f64,
    other: Option<ComparisonShape>,
    cancel: ComparisonCancellation<'_>,
) -> Result<(AudioBuffer, f64), String> {
    let mut channels = vec![Vec::new(), Vec::new()];
    let extent = audio_clip::visit_passage(
        input.path,
        input.opened,
        start,
        duration,
        || cancel.check().map_err(Into::into),
        |event| {
            match event {
                audio_clip::PassageEvent::Start { rate, frames, .. } => {
                    admit_pcm(
                        ComparisonShape {
                            sample_rate: rate,
                            channels: 2,
                            frames,
                        },
                        other,
                    )?;
                    for channel in &mut channels {
                        channel
                            .try_reserve_exact(frames)
                            .map_err(|_| "Cannot reserve comparison PCM")?;
                    }
                }
                audio_clip::PassageEvent::Samples(block) => append_stereo(&mut channels, block),
            }
            Ok(())
        },
    )?;
    let rate = f64::from(extent.sample_rate);
    require_complete_passage(
        channels[0].len(),
        extent.requested_frames,
        extent.source_frames,
        rate,
    )?;
    Ok((
        AudioBuffer {
            sample_rate: extent.sample_rate,
            channels,
        },
        extent.first_frame as f64 / rate,
    ))
}

fn admit_pcm(shape: ComparisonShape, other: Option<ComparisonShape>) -> Result<(), String> {
    match other {
        Some(peer) => check_listening_pair_budget(peer, shape),
        None => check_comparison_input(shape),
    }
}

impl AudioBuffer {
    /// Convert the decoder's interleaved stereo to analysis channels.
    pub fn from_decoded_stereo(audio: &audio_clip::DecodedAudio) -> Self {
        let mut channels = vec![
            Vec::with_capacity(audio.frames()),
            Vec::with_capacity(audio.frames()),
        ];
        append_stereo(&mut channels, &audio.samples);
        Self {
            sample_rate: audio.sample_rate,
            channels,
        }
    }

    /// Analysis requires the full requested interval, even for a short final packet.
    pub fn from_passage(passage: audio_clip::DecodedPassage) -> Result<(Self, f64), String> {
        let rate = f64::from(passage.audio.sample_rate);
        require_complete_passage(
            passage.audio.frames(),
            passage.requested_frames,
            passage.source_frames,
            rate,
        )?;
        Ok((
            Self::from_decoded_stereo(&passage.audio),
            passage.first_frame as f64 / rate,
        ))
    }
}

pub(super) fn require_complete_passage(
    actual: usize,
    requested: usize,
    source_frames: Option<usize>,
    rate: f64,
) -> Result<(), String> {
    if actual != requested {
        let total = source_frames.ok_or("Incomplete audio passage")?;
        return Err(format!(
            "Audio passage exceeds the source duration of {:.6} s",
            total as f64 / rate
        ));
    }
    Ok(())
}

fn append_stereo(channels: &mut [Vec<f64>], samples: &[f32]) {
    for frame in samples.chunks_exact(2) {
        channels[0].push(f64::from(frame[0]));
        channels[1].push(f64::from(frame[1]));
    }
}

// Packet counts may be estimates. Charge each block before retaining its
// samples, without holding a second interleaved copy of the entire stream.
fn decode_stream(
    path: &Path,
    other: Option<ComparisonShape>,
    cancel: ComparisonCancellation<'_>,
) -> Result<AudioBuffer, String> {
    let mut channels = vec![Vec::new(), Vec::new()];
    let max_frames = super::comparison_budget::remaining_stereo_frames(other);
    let mut first_rate = None;
    let sample_rate = audio_clip::visit_native_packets(
        path,
        || cancel.check().map_err(Into::into),
        |block, rate| {
            if *first_rate.get_or_insert(rate) != rate {
                return Err("Comparison stream changes sample rate".into());
            }
            let frames = channels[0]
                .len()
                .checked_add(block.len() / 2)
                .ok_or("Comparison frame count overflow")?;
            let shape = ComparisonShape {
                sample_rate: rate,
                channels: 2,
                frames,
            };
            admit_pcm(shape, other)?;
            if frames > channels[0].capacity() {
                // Bound geometric growth at the remaining joint allowance.
                let capacity = frames.next_power_of_two().min(max_frames);
                for channel in &mut channels {
                    channel
                        .try_reserve_exact(capacity - channel.len())
                        .map_err(|_| "Cannot reserve comparison PCM")?;
                }
            }
            append_stereo(&mut channels, block);
            Ok(())
        },
    )?;
    // The next input can use the entire remaining budget.
    for channel in &mut channels {
        channel.shrink_to_fit();
    }
    Ok(AudioBuffer {
        sample_rate,
        channels,
    })
}

/// Admit the requested ranges before reading WAV payloads. Compressed sources
/// charge their actual decoded frames because the header can be an estimate.
pub fn read_comparison_pair(
    reference: &Path,
    candidate: &Path,
    window: Option<ComparisonWindow>,
    mode: ComparisonMode,
) -> Result<ComparisonPair, String> {
    read_comparison_pair_cancellable(
        reference,
        candidate,
        window,
        mode,
        ComparisonCancellation::default(),
    )
}

/// Admit and read a comparison pair on a worker that can be cancelled.
pub fn read_comparison_pair_cancellable(
    reference: &Path,
    candidate: &Path,
    window: Option<ComparisonWindow>,
    mode: ComparisonMode,
    cancel: ComparisonCancellation<'_>,
) -> Result<ComparisonPair, String> {
    read_pair(
        ComparisonMedia {
            path: reference,
            opened: None,
        },
        ComparisonMedia {
            path: candidate,
            opened: None,
        },
        window,
        mode,
        cancel,
    )
}

/// Read a listening window from both already verified handles. Use their
/// paths only as format hints and for diagnostic labels.
pub fn read_open_listening_pair_cancellable(
    reference: OpenedComparisonSource<'_>,
    candidate: OpenedComparisonSource<'_>,
    window: ComparisonWindow,
    cancel: ComparisonCancellation<'_>,
) -> Result<ComparisonPair, String> {
    read_pair(
        ComparisonMedia {
            path: reference.path,
            opened: Some(reference.file),
        },
        ComparisonMedia {
            path: candidate.path,
            opened: Some(candidate.file),
        },
        Some(window),
        ComparisonMode::ListeningOnly,
        cancel,
    )
}

fn read_pair(
    mut reference: ComparisonMedia<'_>,
    mut candidate: ComparisonMedia<'_>,
    window: Option<ComparisonWindow>,
    mode: ComparisonMode,
    cancel: ComparisonCancellation<'_>,
) -> Result<ComparisonPair, String> {
    cancel.check()?;
    let reference_error = |error: String| format!("comparison reference failed: {error}");
    let candidate_error = |error: String| format!("comparison candidate failed: {error}");
    let reference_window = window.map(|w| (w.reference_start, w.duration));
    let candidate_window = window.map(|w| (w.candidate_start, w.duration));
    let reference_wav = stage_wav(&mut reference, reference_window).map_err(reference_error)?;
    cancel.check()?;
    let candidate_wav = stage_wav(&mut candidate, candidate_window).map_err(candidate_error)?;
    let candidate_shape = candidate_wav.as_ref().map(PreparedComparisonWav::shape);
    let reference = prepare(
        reference_wav,
        reference,
        reference_window,
        candidate_shape,
        cancel,
    )
    .map_err(reference_error)?;
    let candidate = prepare(
        candidate_wav,
        candidate,
        candidate_window,
        Some(reference.shape()),
        cancel,
    )
    .map_err(candidate_error)?;
    cancel.check()?;
    match mode {
        ComparisonMode::Metrics(options) => {
            check_comparison_budget(reference.shape(), candidate.shape(), options)
        }
        ComparisonMode::ListeningOnly => {
            check_listening_pair_budget(reference.shape(), candidate.shape())
        }
    }
    .map_err(|error| format!("comparison failed: {error}"))?;
    Ok(ComparisonPair {
        reference: reference.finish(cancel).map_err(reference_error)?,
        candidate: candidate.finish(cancel).map_err(candidate_error)?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn blind_comparison_reads_the_verified_handles_without_reopening_the_names() {
        let folder = tempfile::tempdir().unwrap();
        let samples: Vec<_> = (0..48_000)
            .map(|frame| 0.2 * (std::f32::consts::TAU * 220.0 * frame as f32 / 48_000.0).sin())
            .collect();
        let wav = folder.path().join("retained.wav");
        std::fs::write(&wav, crate::wav::mono_wav_bytes(&samples, 48_000).unwrap()).unwrap();
        let verified = File::open(&wav).unwrap();
        let hidden = folder.path().join("unlinked-from-retained-name.wav");
        std::fs::rename(&wav, hidden).unwrap();
        std::fs::write(&wav, b"replacement").unwrap();
        let compressed =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/sf3-tone-22050.ogg");
        let opened_media = File::open(compressed).unwrap();
        let path_hint = folder.path().join("missing.ogg");
        let pair = read_open_listening_pair_cancellable(
            OpenedComparisonSource {
                path: &wav,
                file: verified,
            },
            OpenedComparisonSource {
                path: &path_hint,
                file: opened_media,
            },
            ComparisonWindow {
                reference_start: 0.0,
                candidate_start: 0.0,
                duration: 0.01,
            },
            ComparisonCancellation::default(),
        )
        .unwrap();
        assert_eq!(pair.reference.buffer.channels.len(), 1);
        assert_eq!(pair.reference.buffer.frames(), 480);
        assert_eq!(pair.candidate.buffer.sample_rate, 22_050);
        assert_eq!(pair.candidate.buffer.frames(), 221);
    }

    #[test]
    fn comparison_cancellation_stops_compressed_scan_during_lead_in() {
        use std::cell::Cell;

        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/sf3-tone-22050.ogg");
        let decoded = audio_clip::decode(&path).unwrap();
        let duration = decoded.frames() as f64 / f64::from(decoded.sample_rate);
        let started = Cell::new(false);
        let error = audio_clip::visit_passage(
            &path,
            None,
            duration * 0.75,
            duration * 0.1,
            || {
                ComparisonCancellation::new(&|| started.get())
                    .check()
                    .map_err(Into::into)
            },
            |event| {
                match event {
                    audio_clip::PassageEvent::Start { .. } => started.set(true),
                    audio_clip::PassageEvent::Samples(_) => panic!("cancelled during lead-in"),
                }
                Ok(())
            },
        )
        .err()
        .unwrap();
        assert!(started.get());
        assert_eq!(error, "Audio comparison cancelled");
    }

    #[test]
    fn unequal_rate_comparison_excerpts_match_direct_decoded_pcm() {
        let directory = tempfile::tempdir().unwrap();
        let compressed =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/sf3-tone-22050.ogg");
        let wav = directory.path().join("candidate.wav");
        let candidate_rate = 16_001;
        let mut writer = hound::WavWriter::create(
            &wav,
            hound::WavSpec {
                channels: 1,
                sample_rate: candidate_rate,
                bits_per_sample: 32,
                sample_format: hound::SampleFormat::Float,
            },
        )
        .unwrap();
        for index in 0..candidate_rate {
            writer
                .write_sample((index as f32 * 0.05).sin() * 0.1)
                .unwrap();
        }
        writer.finalize().unwrap();

        let media = audio_clip::decode(&compressed).unwrap();
        let duration = media.frames() as f64 / f64::from(media.sample_rate) / 3.0;
        let window = ComparisonWindow {
            reference_start: duration / 2.0,
            candidate_start: 0.151_234,
            duration,
        };
        let old_reference =
            audio_clip::decode_passage(&compressed, window.reference_start, duration).unwrap();
        let (reference, reference_start) = AudioBuffer::from_passage(old_reference).unwrap();
        let (candidate, candidate_start) =
            super::super::read_wav_window(&wav, window.candidate_start, duration).unwrap();
        let options = CompareOptions {
            allow_mismatch: true,
            ..CompareOptions::default()
        };
        let pair = read_comparison_pair(
            &compressed,
            &wav,
            Some(window),
            ComparisonMode::Metrics(options),
        )
        .unwrap();
        assert_eq!(pair.reference.start_s, reference_start);
        assert_eq!(pair.candidate.start_s, candidate_start);
        assert_eq!(pair.reference.buffer.channels, reference.channels);
        assert_eq!(pair.candidate.buffer.channels, candidate.channels);
        let report = |reference, candidate| {
            serde_json::to_value(
                super::super::compare_buffers("left", reference, "right", candidate, options)
                    .unwrap(),
            )
            .unwrap()
        };
        assert_eq!(
            report(&pair.reference.buffer, &pair.candidate.buffer),
            report(&reference, &candidate)
        );

        let incomplete = ComparisonWindow {
            reference_start: 2.5 * duration,
            candidate_start: 0.0,
            duration,
        };
        let error = read_comparison_pair(
            &compressed,
            &wav,
            Some(incomplete),
            ComparisonMode::ListeningOnly,
        )
        .err()
        .unwrap();
        assert!(
            error.contains("Audio passage exceeds the source duration"),
            "{error}"
        );
    }

    #[test]
    fn comparison_stages_candidate_wav_before_decoding_reference_media() {
        let directory = tempfile::tempdir().unwrap();
        let reference = directory.path().join("broken.ogg");
        std::fs::write(&reference, b"invalid media").unwrap();
        let candidate = directory.path().join("wide.wav");
        hound::WavWriter::create(
            &candidate,
            hound::WavSpec {
                channels: 3,
                sample_rate: 48_000,
                bits_per_sample: 16,
                sample_format: hound::SampleFormat::Int,
            },
        )
        .unwrap()
        .finalize()
        .unwrap();
        let error =
            read_comparison_pair(&reference, &candidate, None, ComparisonMode::ListeningOnly)
                .err()
                .unwrap();
        assert_eq!(
            error,
            "comparison candidate failed: only mono and stereo files are supported"
        );
    }
}
