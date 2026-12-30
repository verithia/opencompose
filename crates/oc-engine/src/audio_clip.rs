//! Audio-clip media: symphonia decode, stereo downmix and band-limited resampling.
//! Runs on the offline/worker render path; the audio callback never calls this.

use crate::clip_pcm::{ClipPreparationError, PcmPlacement};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use oc_dsl::ast::{AudioClip, AudioFadeBezier, AudioFadeCurves, Project};
use symphonia::core::audio::{Channels, SampleBuffer};
use symphonia::core::codecs::{
    CODEC_TYPE_MP1, CODEC_TYPE_MP2, CODEC_TYPE_MP3, Decoder, DecoderOptions,
};
use symphonia::core::errors::Error as SymphoniaError;
use symphonia::core::formats::{FormatOptions, FormatReader, Packet};
use symphonia::core::io::{MediaSource, MediaSourceStream};
use symphonia::core::meta::MetadataOptions;
use symphonia::core::probe::Hint;

#[cfg(feature = "plugin-host")]
mod eager_container;
pub mod resize;
mod riff_vorbis;

/// Decoded stereo PCM at its native rate. Shared so cached entries are cloned cheaply.
pub struct DecodedAudio {
    pub sample_rate: u32,
    /// Interleaved left/right frames.
    pub samples: Arc<Vec<f32>>,
}

impl DecodedAudio {
    /// Stereo frame count.
    pub fn frames(&self) -> usize {
        self.samples.len() / 2
    }
}

/// Matches the existing audio-region media bound.
pub(crate) const MAX_CLIP_SECONDS: u64 = 30 * 60;
/// Maximum duration of a source passage or an inline audition.
pub const AUDITION_MAX_SECONDS: f64 = 30.0;
const MAX_PASSAGE_FRAMES: usize =
    AUDITION_MAX_SECONDS as usize * crate::encode::MAX_SAMPLE_RATE as usize;

/// Decode any symphonia-supported container to interleaved stereo at its native rate.
pub fn decode(path: &Path) -> Result<DecodedAudio, String> {
    let mut samples = Vec::new();
    let sample_rate = decode_packets(path, |block| {
        samples.extend_from_slice(block);
        Ok(())
    })?;
    Ok(DecodedAudio {
        sample_rate,
        samples: Arc::new(samples),
    })
}

/// Decode and downmix one packet at a time. The caller owns the PCM lifetime.
pub(crate) fn decode_packets(
    path: &Path,
    mut emit: impl FnMut(&[f32]) -> Result<(), ClipPreparationError>,
) -> Result<u32, ClipPreparationError> {
    visit_native_packets(path, || Ok(()), |block, _| emit(block))
}

/// Decode the stamped file opened by the media cache. The codec and the
/// stamp checks refer to one handle even when a pathname is replaced.
pub(crate) fn decode_stamped_packets(
    key: &crate::media_cache::MediaKey,
    checkpoint: impl Fn() -> Result<(), ClipPreparationError>,
    mut emit: impl FnMut(&[f32]) -> Result<(), ClipPreparationError>,
) -> Result<u32, ClipPreparationError> {
    use oc_audio::bounded_file::{FileStamp, open_regular_no_follow};

    checkpoint()?;
    let file =
        open_regular_no_follow(&key.path).map_err(|error| source_io("open", &key.path, error))?;
    let check = |file: &std::fs::File| -> Result<(), ClipPreparationError> {
        if FileStamp::read(file).ok() != key.version {
            return Err("Source audio changed while it was being prepared".into());
        }
        Ok(())
    };
    check(&file)?;
    let input = file.try_clone().map_err(|error| error.to_string())?;
    let decoded = decode_reader(
        PacketReader::from_format(probe_file(&key.path, input, true)?)?,
        DecodeLimit::Clip,
        checkpoint,
        |block, _, _| {
            emit(block)?;
            Ok(true)
        },
    )?;
    check(&file)?;
    Ok(decoded.sample_rate)
}

/// Expose the actual packet rate so bounded consumers can account for PCM
/// even when a container has no trustworthy frame count.
pub(crate) fn visit_native_packets(
    path: &Path,
    checkpoint: impl Fn() -> Result<(), ClipPreparationError>,
    mut emit: impl FnMut(&[f32], u32) -> Result<(), ClipPreparationError>,
) -> Result<u32, ClipPreparationError> {
    let progress = decode_until(path, checkpoint, |block, rate, _| {
        emit(block, rate)?;
        Ok(true)
    })?;
    Ok(progress.sample_rate)
}

/// A decoded window of an audio clip.
pub struct DecodedPassage {
    pub audio: DecodedAudio,
    pub first_frame: usize,
    pub requested_frames: usize,
    /// Source length when available. The packet-only readers report it on EOF.
    pub source_frames: Option<usize>,
}

/// Read a raw source window for audition. Reuse qualified PCM that playback or
/// waveform preparation already indexed. A cold source needs only its passage.
pub fn read_source_passage(
    path: &Path,
    start: f64,
    duration: f64,
) -> Result<DecodedPassage, String> {
    if !start.is_finite()
        || start < 0.0
        || !duration.is_finite()
        || duration <= 0.0
        || duration > AUDITION_MAX_SECONDS
    {
        return Err(format!(
            "Source audition needs a nonnegative start and a duration greater than 0 and at most {AUDITION_MAX_SECONDS} seconds"
        ));
    }
    if path
        .extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("wav"))
        && let Ok(mut reader) = crate::wav::open_reader(path)
        && matches!(reader.spec().channels, 1 | 2)
        && reader.spec().sample_rate > 0
    {
        return read_known_source_passage(
            path,
            start,
            duration,
            reader.spec().sample_rate,
            reader.duration() as usize,
            |frames| crate::wav::read_stereo_window(&mut reader, frames),
        );
    }
    if let Some(media) = crate::media_cache::ready_decoded(path) {
        return read_known_source_passage(
            path,
            start,
            duration,
            media.sample_rate(),
            media.frames(),
            |frames| media.read_window(frames),
        );
    }
    let (mut passage, progress) = decode_selected_passage(path, start, duration, 0)?;
    passage.source_frames = passage.source_frames.or(progress.declared_frames);
    Ok(passage)
}

fn read_known_source_passage(
    path: &Path,
    start: f64,
    duration: f64,
    sample_rate: u32,
    source_frames: usize,
    read: impl FnOnce(std::ops::Range<usize>) -> Result<Vec<f32>, String>,
) -> Result<DecodedPassage, String> {
    let rate = f64::from(sample_rate);
    let first_frame = (start * rate).round() as usize;
    if first_frame >= source_frames {
        return Err("Source audition starts at or beyond the end of the file".into());
    }
    let requested_frames = ((duration * rate).round() as usize).max(1);
    let count = requested_frames.min(source_frames - first_frame);
    if count > MAX_PASSAGE_FRAMES {
        return Err("Audio passage exceeds the sample budget".into());
    }
    let samples = read(first_frame..first_frame + count)?;
    if samples.iter().any(|sample| !sample.is_finite()) {
        return Err(format!("{}: non-finite sample", path.display()));
    }
    Ok(DecodedPassage {
        audio: DecodedAudio {
            sample_rate,
            samples: Arc::new(samples),
        },
        first_frame,
        requested_frames,
        source_frames: Some(source_frames),
    })
}

/// Decode in packet order so codec delay and gapless trimming match a full
/// decode. Discard the prefix and stop once the selected PCM has been read.
pub fn decode_passage(path: &Path, start: f64, duration: f64) -> Result<DecodedPassage, String> {
    decode_passage_with_lead(path, start, duration, 0)
}

/// Read the same passage with up to `lead_frames` of preceding context.
pub fn decode_passage_with_lead(
    path: &Path,
    start: f64,
    duration: f64,
    lead_frames: usize,
) -> Result<DecodedPassage, String> {
    decode_selected_passage(path, start, duration, lead_frames).map(|(passage, _)| passage)
}

fn decode_selected_passage(
    path: &Path,
    start: f64,
    duration: f64,
    lead_frames: usize,
) -> Result<(DecodedPassage, PacketDecode), String> {
    let mut samples = Vec::new();
    let (extent, progress) = visit_selected_passage(
        || PacketReader::open(path),
        start,
        duration,
        lead_frames,
        DecodeChannels::Stereo,
        || Ok(()),
        |event| {
            if let PassageEvent::Samples(block) = event {
                samples.extend_from_slice(block);
            }
            Ok(())
        },
    )?;
    Ok((
        DecodedPassage {
            audio: DecodedAudio {
                sample_rate: extent.sample_rate,
                samples: Arc::new(samples),
            },
            first_frame: extent.first_frame,
            requested_frames: extent.requested_frames,
            source_frames: extent.source_frames,
        },
        progress,
    ))
}

pub(crate) struct PassageExtent {
    pub(crate) sample_rate: u32,
    pub(crate) first_frame: usize,
    pub(crate) requested_frames: usize,
    pub(crate) source_frames: Option<usize>,
}

pub(crate) enum PassageEvent<'a> {
    Start {
        rate: u32,
        frames: usize,
        channels: usize,
    },
    Samples(&'a [f32]),
}

/// Visit a stereo passage without retaining interleaved PCM. The first
/// event lets consumers check the selection at the actual decoder rate.
pub(crate) fn visit_passage(
    path: &Path,
    file: Option<std::fs::File>,
    start: f64,
    duration: f64,
    checkpoint: impl Fn() -> Result<(), ClipPreparationError>,
    emit: impl FnMut(PassageEvent<'_>) -> Result<(), ClipPreparationError>,
) -> Result<PassageExtent, String> {
    visit_selected_passage(
        || match file {
            Some(mut file) => {
                use std::io::Seek as _;
                file.rewind()
                    .map_err(|error| source_io("rewind", path, error))?;
                PacketReader::from_format(probe_file(path, file, true)?)
            }
            None => PacketReader::open(path),
        },
        start,
        duration,
        0,
        DecodeChannels::Stereo,
        checkpoint,
        emit,
    )
    .map(|(extent, _)| extent)
}

/// Visit a bounded passage without upmixing mono or downmixing wider layouts.
pub(crate) fn visit_native_passage(
    path: &Path,
    start: f64,
    duration: f64,
    checkpoint: impl Fn() -> Result<(), ClipPreparationError>,
    emit: impl FnMut(PassageEvent<'_>) -> Result<(), ClipPreparationError>,
) -> Result<PassageExtent, String> {
    visit_selected_passage(
        || PacketReader::open(path),
        start,
        duration,
        0,
        DecodeChannels::NativeMonoStereo,
        checkpoint,
        emit,
    )
    .map(|(extent, _)| extent)
}

fn visit_selected_passage(
    open: impl FnOnce() -> Result<PacketReader, ClipPreparationError>,
    start: f64,
    duration: f64,
    lead_frames: usize,
    layout: DecodeChannels,
    checkpoint: impl Fn() -> Result<(), ClipPreparationError>,
    mut emit: impl FnMut(PassageEvent<'_>) -> Result<(), ClipPreparationError>,
) -> Result<(PassageExtent, PacketDecode), String> {
    if !((0.0..MAX_CLIP_SECONDS as f64).contains(&start)
        && 0.0 < duration
        && duration <= AUDITION_MAX_SECONDS)
    {
        return Err(format!(
            "Audio passage needs a start before 30 minutes and a duration greater than 0 and at most {AUDITION_MAX_SECONDS} seconds"
        ));
    }
    let mut selection = None;
    let mut selected_frames = 0;
    checkpoint()?;
    let progress =
        decode_reader_in_layout(open()?, DecodeLimit::Clip, layout, checkpoint, |packet| {
            let DecodedPacket {
                samples,
                rate,
                offset,
                channels,
            } = packet;
            let first_packet = selection.is_none();
            let (first_rate, first, count, lead) = *selection.get_or_insert_with(|| {
                let first = (start * f64::from(rate)).round() as usize;
                let count = (duration * f64::from(rate)).round() as usize;
                let count = match layout {
                    DecodeChannels::Stereo => count.max(1),
                    DecodeChannels::NativeMonoStereo => count,
                };
                let from = first.saturating_sub(lead_frames);
                (rate, from, count, first - from)
            });
            if count == 0 {
                return Err("Audio passage is too short or exceeds the sample budget".into());
            }
            if rate != first_rate || count > MAX_PASSAGE_FRAMES {
                return Err(
                    "Audio passage changes sample rate or exceeds the sample budget".into(),
                );
            }
            let requested = count
                .checked_add(lead)
                .ok_or("Audio passage length overflow")?;
            if first_packet {
                emit(PassageEvent::Start {
                    rate,
                    frames: requested,
                    channels,
                })?;
            }
            let end = first
                .checked_add(requested)
                .ok_or("Audio passage frame range overflow")?;
            let packet_end = offset
                .checked_add(samples.len() / channels)
                .ok_or("Audio passage packet range overflow")?;
            let from = first.max(offset);
            let to = end.min(packet_end);
            if from < to {
                emit(PassageEvent::Samples(
                    &samples[channels * (from - offset)..channels * (to - offset)],
                ))?;
                selected_frames += to - from;
            }
            Ok(packet_end <= end)
        })?;
    let (_, first_frame, count, lead) = selection.ok_or("No audio frames decoded")?;
    if selected_frames == 0 {
        return Err("Audio passage starts at or beyond the end of the file".into());
    }
    Ok((
        PassageExtent {
            sample_rate: progress.sample_rate,
            first_frame,
            requested_frames: count + lead,
            source_frames: progress.reached_eof.then_some(progress.decoded_frames),
        },
        progress,
    ))
}

/// The length a file's header declares, read without decoding a packet.
/// `None` when the file is unreadable or its container does not state a frame
/// count and rate, as a stream-style MP3 often does not.
pub fn probe_seconds(path: &Path) -> Option<f64> {
    let file = std::fs::File::open(path).ok()?;
    let format = probe_file(path, file, false).ok()?;
    declared_seconds(&*format)
}

/// Audio geometry available from the container without decoding PCM.
#[derive(Debug, Clone, Copy)]
pub struct ProbedAudio {
    pub sample_rate: u32,
    pub channels: u16,
    /// The container's reported length, when available.
    pub frames: Option<u64>,
}

/// Probe on an already-open file. For tagged MP3 the frame count accounts for
/// encoder delay and padding. Stream-style MP3 lengths can be estimates.
pub fn probe_audio(path: &Path, file: std::fs::File) -> Result<ProbedAudio, String> {
    probed_audio(&*probe_file(path, file, true)?)
}

/// Read the first tenth of a second from the pinned reference, retaining its
/// native format details. Audio shorter than that is allowed when it contains
/// valid samples and its declared extent fits.
pub fn validate_audio_prefix(path: &Path, file: std::fs::File) -> Result<ProbedAudio, String> {
    let format = probe_file(path, file, true)?;
    let mut info = probed_audio(&*format)?;
    let minimum = u64::from(info.sample_rate.div_ceil(10));
    let checked = info.frames.unwrap_or(minimum).min(minimum);
    let decoded = decode_reader(
        PacketReader::from_format(format)?,
        DecodeLimit::Clip,
        || Ok(()),
        |samples, rate, offset| {
            if rate != info.sample_rate || samples.iter().any(|sample| !sample.is_finite()) {
                return Err("invalid reference audio samples".into());
            }
            Ok(((offset + samples.len() / 2) as u64) < checked)
        },
    )?;
    if path
        .extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("wav"))
        && let Some(expected) = info.frames
        && (decoded.decoded_frames as u64) < expected.min(minimum)
    {
        return Err("Reference audio ended before its declared passage".into());
    }
    info.frames = decoded
        .reached_eof
        .then_some(decoded.decoded_frames as u64)
        .or(info.frames);
    Ok(info)
}

fn probed_audio(format: &dyn FormatReader) -> Result<ProbedAudio, String> {
    let params = &format.default_track().ok_or("No audio track")?.codec_params;
    Ok(ProbedAudio {
        sample_rate: params
            .sample_rate
            .filter(|rate| *rate > 0)
            .ok_or("Unknown audio rate")?,
        channels: params
            .channels
            .map(|channels| channels.count() as u16)
            .filter(|channels| *channels > 0)
            .ok_or("Unknown audio channel count")?,
        frames: params.n_frames,
    })
}

/// Measure a staged sample on the handle verified by its owner. The path
/// supplies only a format hint. For streams without a declared length, count
/// packets without allocating a whole-file PCM buffer or reopening the name.
pub fn file_duration(path: &Path, file: std::fs::File) -> Result<f64, String> {
    let format = probe_file(path, file, true)?;
    if let Some(seconds) = declared_seconds(&*format) {
        return Ok(seconds);
    }
    let result = decode_reader(
        PacketReader::from_format(format)?,
        DecodeLimit::Clip,
        || Ok(()),
        |_, _, _| Ok(true),
    )?;
    Ok(result.decoded_frames as f64 / f64::from(result.sample_rate))
}

fn probe_file(
    path: &Path,
    file: std::fs::File,
    enable_gapless: bool,
) -> Result<Box<dyn FormatReader>, String> {
    let (source, embedded_ogg) = riff_vorbis::open(file)
        .map_err(|error| format!("unsupported or invalid container: {error}"))?;
    probe_source(path, source, embedded_ogg, enable_gapless)
}

fn probe_source(
    path: &Path,
    source: Box<dyn MediaSource>,
    embedded_ogg: bool,
    enable_gapless: bool,
) -> Result<Box<dyn FormatReader>, String> {
    let stream = MediaSourceStream::new(source, Default::default());
    let mut hint = Hint::new();
    if embedded_ogg {
        hint.with_extension("ogg");
    } else if let Some(extension) = path.extension().and_then(|extension| extension.to_str()) {
        hint.with_extension(extension);
    }
    let probed = symphonia::default::get_probe()
        .format(
            &hint,
            stream,
            &FormatOptions {
                enable_gapless,
                ..Default::default()
            },
            &MetadataOptions::default(),
        )
        .map_err(|error| format!("unsupported or invalid container: {error}"))?;
    Ok(probed.format)
}

/// Decode a copied, bounded audition source through the production decoder.
#[cfg(feature = "plugin-host")]
pub(crate) fn decode_eager_sample(
    path: &Path,
    bytes: Vec<u8>,
    max_frames: usize,
    cancellation: crate::clip_pcm::ClipCancellation<'_>,
) -> Result<DecodedAudio, ClipPreparationError> {
    use symphonia::core::codecs::{
        CODEC_TYPE_FLAC, CODEC_TYPE_PCM_F32LE, CODEC_TYPE_PCM_F64LE, CODEC_TYPE_PCM_S16LE,
        CODEC_TYPE_PCM_S24LE, CODEC_TYPE_PCM_S32LE, CODEC_TYPE_PCM_U8,
    };
    cancellation.check()?;
    let extension = path.extension().ok_or("Unknown audition format")?;
    let flac = extension.eq_ignore_ascii_case("flac");
    let bytes = if flac {
        eager_container::flac(bytes)
    } else if extension.eq_ignore_ascii_case("wav") {
        eager_container::wav(bytes)
    } else {
        None
    }
    .ok_or("Unsupported or malformed audition container")?;
    cancellation.check()?;
    let format = probe_source(path, Box::new(std::io::Cursor::new(bytes)), false, true)?;
    let codec = format
        .default_track()
        .ok_or("No audio track")?
        .codec_params
        .codec;
    if (flac && codec != CODEC_TYPE_FLAC)
        || (!flac
            && !matches!(
                codec,
                CODEC_TYPE_PCM_U8
                    | CODEC_TYPE_PCM_S16LE
                    | CODEC_TYPE_PCM_S24LE
                    | CODEC_TYPE_PCM_S32LE
                    | CODEC_TYPE_PCM_F32LE
                    | CODEC_TYPE_PCM_F64LE
            ))
    {
        return Err("Unsupported audition encoding".into());
    }
    let info = probed_audio(&*format)?;
    let frames = info
        .frames
        .and_then(|frames| usize::try_from(frames).ok())
        .filter(|frames| *frames != 0 && *frames <= max_frames)
        .ok_or("Audition source exceeds its frame budget")?;
    if !(8_000..=192_000).contains(&info.sample_rate) || !matches!(info.channels, 1 | 2) {
        return Err("Unsupported audition sample rate or channel count".into());
    }
    let mut samples = Vec::with_capacity(frames * 2);
    let result = decode_reader(
        PacketReader::from_format(format)?,
        DecodeLimit::Export {
            rate: info.sample_rate,
            max_frames: frames,
        },
        || Ok(cancellation.check()?),
        |block, _, _| {
            if block.iter().any(|sample| !sample.is_finite()) {
                return Err("Invalid audition samples".into());
            }
            samples.extend_from_slice(block);
            Ok(true)
        },
    )?;
    if result.decoded_frames != frames {
        return Err("Audition source ended before its declared extent".into());
    }
    Ok(DecodedAudio {
        sample_rate: result.sample_rate,
        samples: Arc::new(samples),
    })
}

enum DecodeLimit {
    Clip,
    Export { rate: u32, max_frames: usize },
}

impl DecodeLimit {
    fn check(&self, frames: u64, sample_rate: u32) -> Result<(), ClipPreparationError> {
        match *self {
            Self::Clip => check_duration(frames, sample_rate),
            Self::Export { rate, max_frames }
                if rate != sample_rate || frames > max_frames as u64 =>
            {
                Err("Decoded mix exceeds the export frame count or changed sample rate".into())
            }
            _ => Ok(()),
        }
    }
}

/// A published mix can span many source clips. Its writer supplies the
/// admission bound, including any format-specific padding.
pub(crate) fn visit_export_packets(
    path: &Path,
    rate: u32,
    max_frames: usize,
    mut emit: impl FnMut(&[f32]),
) -> Result<usize, String> {
    let result = decode_reader(
        PacketReader::open(path)?,
        DecodeLimit::Export { rate, max_frames },
        || Ok(()),
        |block, _, _| {
            emit(block);
            Ok(true)
        },
    )?;
    Ok(result.decoded_frames)
}

fn declared_seconds(format: &dyn FormatReader) -> Option<f64> {
    let params = &format.default_track()?.codec_params;
    let frames = params.n_frames?;
    let rate = params.sample_rate.filter(|rate| *rate > 0)?;
    (frames > 0).then(|| frames as f64 / f64::from(rate))
}

struct PacketDecode {
    sample_rate: u32,
    decoded_frames: usize,
    reached_eof: bool,
    declared_frames: Option<usize>,
}

/// The packet callback returns whether more PCM is needed.
fn decode_until(
    path: &Path,
    checkpoint: impl Fn() -> Result<(), ClipPreparationError>,
    emit: impl FnMut(&[f32], u32, usize) -> Result<bool, ClipPreparationError>,
) -> Result<PacketDecode, ClipPreparationError> {
    checkpoint()?;
    decode_reader(
        PacketReader::open(path)?,
        DecodeLimit::Clip,
        checkpoint,
        emit,
    )
}

#[derive(Clone, Copy)]
enum DecodeChannels {
    Stereo,
    NativeMonoStereo,
}

struct DecodedPacket<'a> {
    samples: &'a [f32],
    rate: u32,
    offset: usize,
    channels: usize,
}

fn decode_reader(
    reader: PacketReader,
    limit: DecodeLimit,
    checkpoint: impl Fn() -> Result<(), ClipPreparationError>,
    mut emit: impl FnMut(&[f32], u32, usize) -> Result<bool, ClipPreparationError>,
) -> Result<PacketDecode, ClipPreparationError> {
    decode_reader_in_layout(
        reader,
        limit,
        DecodeChannels::Stereo,
        checkpoint,
        |packet| emit(packet.samples, packet.rate, packet.offset),
    )
}

fn decode_reader_in_layout(
    mut reader: PacketReader,
    limit: DecodeLimit,
    layout: DecodeChannels,
    checkpoint: impl Fn() -> Result<(), ClipPreparationError>,
    mut emit: impl FnMut(DecodedPacket<'_>) -> Result<bool, ClipPreparationError>,
) -> Result<PacketDecode, ClipPreparationError> {
    let codec_params = reader.decoder.codec_params().clone();
    let mut sample_rate = codec_params.sample_rate.unwrap_or(0);
    let mut stereo = Vec::new();
    let mut native_spec = None;
    let mut frames = 0_u64;
    let reached_eof = loop {
        let Some(packet) = reader.next(&checkpoint)? else {
            break true;
        };
        checkpoint()?;
        let decoded = match reader.decoder.decode(&packet) {
            Ok(decoded) => decoded,
            Err(SymphoniaError::DecodeError(message)) => {
                return Err(format!("malformed audio packet: {message}").into());
            }
            Err(error) => return Err(format!("decode error: {error}").into()),
        };
        let spec = *decoded.spec();
        if spec.rate == 0 || spec.channels.is_empty() {
            return Err("decoded stream has no sample rate or channels".into());
        }
        if matches!(layout, DecodeChannels::NativeMonoStereo) {
            if spec.rate > crate::encode::MAX_SAMPLE_RATE
                || (spec.channels.count() != 1
                    && spec.channels != (Channels::FRONT_LEFT | Channels::FRONT_RIGHT))
            {
                return Err(
                    "Native analysis needs a supported rate and mono or left/right stereo".into(),
                );
            }
            if *native_spec.get_or_insert((spec.rate, spec.channels)) != (spec.rate, spec.channels)
            {
                return Err("Native analysis stream changes sample rate or channel layout".into());
            }
        }
        sample_rate = spec.rate;
        let mut buffer = SampleBuffer::<f32>::new(decoded.capacity() as u64, spec);
        buffer.copy_interleaved_ref(decoded);
        let (samples, channels) = match layout {
            DecodeChannels::Stereo => {
                stereo.clear();
                downmix(&mut stereo, buffer.samples(), spec.channels)?;
                (stereo.as_slice(), 2)
            }
            DecodeChannels::NativeMonoStereo => (buffer.samples(), spec.channels.count()),
        };
        let offset = frames as usize;
        frames += (samples.len() / channels) as u64;
        limit.check(frames, sample_rate)?;
        checkpoint()?;
        if !emit(DecodedPacket {
            samples,
            channels,
            rate: sample_rate,
            offset,
        })? {
            break false;
        }
    };
    if frames == 0 || sample_rate == 0 {
        return Err("decoded no audio frames".into());
    }
    // The MPEG reader can estimate a length from bitrate. Require gapless
    // metadata before using its count, and accept only counts in PCM frames.
    let mpeg = matches!(
        codec_params.codec,
        CODEC_TYPE_MP1 | CODEC_TYPE_MP2 | CODEC_TYPE_MP3
    );
    let declared_frames = codec_params
        .n_frames
        .filter(|declared| {
            !reached_eof
                && *declared >= frames
                && codec_params.sample_rate == Some(sample_rate)
                && codec_params
                    .time_base
                    .is_some_and(|base| base.numer == 1 && base.denom == sample_rate)
                && (!mpeg || (codec_params.delay.is_some() && codec_params.padding.is_some()))
        })
        .and_then(|declared| usize::try_from(declared).ok());
    Ok(PacketDecode {
        sample_rate,
        decoded_frames: frames as usize,
        reached_eof,
        declared_frames,
    })
}

/// Decode and resample to the project rate in one step.
pub fn load(
    path: &Path,
    target_rate: u32,
    quality: crate::resample::ResampleQuality,
) -> Result<DecodedAudio, String> {
    let decoded = decode(path)?;
    if decoded.sample_rate == target_rate {
        return Ok(decoded);
    }
    let samples =
        crate::resample::resample(&decoded.samples, decoded.sample_rate, target_rate, quality)?;
    Ok(DecodedAudio {
        sample_rate: target_rate,
        samples: Arc::new(samples),
    })
}

/// Resolve a project-relative media path; absolute paths remain untouched.
pub fn resolve_path(file: &str, root: Option<&Path>) -> Result<PathBuf, String> {
    if file.trim().is_empty() {
        return Err("empty media path".into());
    }
    let path = Path::new(file);
    if path.is_absolute() {
        return Ok(path.to_path_buf());
    }
    let root =
        root.ok_or_else(|| format!("relative media path '{file}' requires the project directory"))?;
    Ok(root.join(path))
}

/// Legacy length and modification time for display. Cache owners use the
/// handle-derived version from [crate::media_cache::media_key].
///
/// `None` when the file cannot be resolved, is missing or unreadable. The stamp
/// leaves out the resolved absolute path, so moving a project does not change
/// it, and reading it never decodes the file.
pub fn media_stamp(file: &str, root: Option<&Path>) -> Option<(u64, std::time::SystemTime)> {
    let path = resolve_path(file, root).ok()?;
    let metadata = std::fs::metadata(&path).ok()?;
    let modified = metadata.modified().ok()?;
    Some((metadata.len(), modified))
}

/// Resolve one clip's media and refuse a file that is not on disk.
///
/// The refusal names the path that was tried, so a project separated from its
/// `media/` tree reports where the load looked.
pub(crate) fn media_path(clip: &AudioClip, root: Option<&Path>) -> Result<PathBuf, String> {
    let path = resolve_path(&clip.file, root)
        .map_err(|error| format!("audio clip '{}': {error}", clip.name))?;
    if !path.is_file() {
        return Err(format!(
            "audio clip '{}': file not found: {}",
            clip.name,
            path.display()
        ));
    }
    Ok(path)
}

/// Start frame and length in frames for a clip's musical range.
pub fn range_frames(
    project: &Project,
    clip: &AudioClip,
    sample_rate: u32,
) -> Result<(u64, u64), String> {
    let clock = oc_dsl::timing::ProjectClock::new(&project.properties)?;
    let (start, end) = clock.audio_clip_range_frames(clip, sample_rate)?;
    Ok((start, end - start))
}

/// Last frame touched by any audible audio clip, or zero when the project has
/// none. A muted clip extends nothing, exactly like a clip that is not there.
pub fn project_end_frame(project: &Project, sample_rate: u32) -> Result<u64, String> {
    let mut end = 0;
    for clip in project.audio_clips() {
        if clip.muted {
            continue;
        }
        let (start, length) = range_frames(project, clip, sample_rate)?;
        end = end.max(start.saturating_add(length));
    }
    Ok(end)
}

fn native_frames(
    clip: &AudioClip,
    entry: &crate::media_cache::MediaEntry,
) -> Result<usize, String> {
    selected_frames(clip, entry.sample_rate(), entry.frames())
}

fn selected_frames(clip: &AudioClip, rate: u32, frames: usize) -> Result<usize, String> {
    match clip.source_slice {
        None => Ok(frames),
        Some(slice) => crate::clip_pcm::SourceWindow::resolve(slice, rate, frames)
            .map(|window| window.frames())
            .map_err(|error| format!("audio clip '{}': {error}", clip.name)),
    }
}

/// Duration of the selected source before time processing.
pub fn source_seconds(clip: &AudioClip, root: Option<&Path>) -> Result<f64, String> {
    let path = media_path(clip, root)?;
    let entry = crate::media_cache::shared()
        .decoded(&path)
        .map_err(|error| {
            format!(
                "audio clip '{}': cannot decode {}: {error}",
                clip.name,
                path.display()
            )
        })?;
    Ok(native_frames(clip, &entry)? as f64 / f64::from(entry.sample_rate()))
}

/// Playable length of one clip's stretched media, in seconds.
///
/// This is the span a slip offset moves through: `offset + range` may not pass
/// it, or the tail of the clip would be silent. Decoding goes through the
/// shared cache, so a second call is cheap.
pub fn content_seconds(
    project: &Project,
    clip: &AudioClip,
    root: Option<&Path>,
) -> Result<f64, String> {
    let path = media_path(clip, root)?;
    let entry = crate::media_cache::shared()
        .decoded(&path)
        .map_err(|error| {
            format!(
                "audio clip '{}': cannot decode {}: {error}",
                clip.name,
                path.display()
            )
        })?;
    playback_seconds(clip, entry.sample_rate(), entry.frames(), || {
        range_frames(project, clip, entry.sample_rate()).map(|(_, len)| len as f64)
    })
}

/// Measure a lowered sample using the same crop and time processor as
/// playback. No new PCM is decoded for a dry run or a placement edit.
pub fn probe_content_seconds(clip: &AudioClip, root: Option<&Path>) -> Result<f64, String> {
    let path = resolve_path(&clip.file, root)?;
    let no_range = || Err("expected a lowered sample pass".to_owned());
    if let Some(entry) = crate::media_cache::ready_decoded(&path) {
        return playback_seconds(clip, entry.sample_rate(), entry.frames(), no_range);
    }
    let path = path
        .canonicalize()
        .map_err(|e| source_io("resolve", &path, e))?;
    let file = oc_audio::bounded_file::open_regular_no_follow(&path)
        .map_err(|e| source_io("open", &path, e))?;
    let info = probe_audio(&path, file)?;
    let frames = info
        .frames
        .and_then(|n| usize::try_from(n).ok())
        .filter(|n| *n > 0)
        .ok_or("missing sample frame count")?;
    playback_seconds(clip, info.sample_rate, frames, no_range)
}

fn playback_seconds(
    clip: &AudioClip,
    rate: u32,
    source_frames: usize,
    range: impl FnOnce() -> Result<f64, String>,
) -> Result<f64, String> {
    let frames = selected_frames(clip, rate, source_frames)?;
    crate::stretch::validate_source_anchors(clip, rate, source_frames)?;
    let plan = crate::stretch::resolve_with_range(clip, rate, frames, range)?;
    let output = if plan.is_bypass() {
        frames
    } else {
        plan.output_frames(frames, rate)
    };
    Ok(output as f64 / f64::from(rate))
}

/// Decode every audible clip once and confirm its media and stretch plan are
/// readable. A muted clip is skipped, like an absent one, so it may reference
/// media that is missing without failing a render.
pub fn validate(project: &Project, root: Option<&Path>) -> Result<(), String> {
    for clip in project.audio_clips() {
        if clip.muted {
            continue;
        }
        let path = media_path(clip, root)?;
        let entry = crate::media_cache::shared()
            .decoded(&path)
            .map_err(|error| {
                format!(
                    "audio clip '{}': cannot decode {}: {error}",
                    clip.name,
                    path.display()
                )
            })?;
        range_frames(project, clip, entry.sample_rate())
            .map_err(|error| format!("audio clip '{}': {error}", clip.name))?;
        // Retained settings must still be valid when processing is enabled again.
        let configured = clip.bypass_processing.then(|| {
            let mut configured = clip.clone();
            configured.bypass_processing = false;
            configured
        });
        let configured = configured.as_ref().unwrap_or(clip);
        crate::stretch::validate_source_anchors(configured, entry.sample_rate(), entry.frames())?;
        crate::stretch::resolve(
            project,
            configured,
            entry.sample_rate(),
            native_frames(clip, &entry)?,
        )?;
        validate_loop(project, configured, root)?;
    }
    Ok(())
}

/// Shortest loop the engine repeats: a shorter one is a stutter, not a loop.
pub const MIN_LOOP_SECONDS: f64 = 0.100;

/// Check a clip's loop against its media and its placement.
///
/// A loop region starts at the clip's offset, so it must end inside the media
/// and stay shorter than the clip; a loop over a clip shorter than the floor
/// would buzz on every frame.
fn validate_loop(project: &Project, clip: &AudioClip, root: Option<&Path>) -> Result<(), String> {
    if clip.loop_seconds <= 0.0 {
        return Ok(());
    }
    let content = content_seconds(project, clip, root)?;
    if content < MIN_LOOP_SECONDS {
        return Err(format!(
            "audio clip '{}': the media is {:.0} ms long, shorter than the {} ms a loop needs",
            clip.name,
            content * 1000.0,
            MIN_LOOP_SECONDS * 1000.0
        ));
    }
    if clip.loop_seconds < MIN_LOOP_SECONDS {
        return Err(format!(
            "audio clip '{}': a loop needs at least {} ms, not {:.0} ms",
            clip.name,
            MIN_LOOP_SECONDS * 1000.0,
            clip.loop_seconds * 1000.0
        ));
    }
    let clock = oc_dsl::timing::ProjectClock::new(&project.properties)?;
    let (start, end) = clock.audio_clip_range_seconds(clip)?;
    let clip_seconds = end - start;
    if clip.loop_seconds >= clip_seconds {
        return Err(format!(
            "audio clip '{}': the loop ({:.3} s) must be shorter than the clip ({:.3} s)",
            clip.name, clip.loop_seconds, clip_seconds
        ));
    }
    let region_end = clip.offset_seconds + clip.loop_seconds;
    if region_end > content + 1e-9 {
        return Err(format!(
            "audio clip '{}': the loop ends at {region_end:.3} s but the media ends at {content:.3} s",
            clip.name
        ));
    }
    Ok(())
}

/// Project-rate media for one clip, decoded and resampled through the cache.
pub fn resampled_media(
    cache: &crate::media_cache::MediaCache,
    clip: &AudioClip,
    sample_rate: u32,
    quality: crate::resample::ResampleQuality,
    root: Option<&Path>,
) -> Result<(crate::media_cache::MediaKey, Arc<Vec<f32>>), String> {
    let (key, pcm) = project_rate_pcm(cache, clip, sample_rate, quality, root, Default::default())?;
    Ok((key, pcm.materialize()?))
}

pub(crate) fn project_rate_pcm(
    cache: &crate::media_cache::MediaCache,
    clip: &AudioClip,
    sample_rate: u32,
    quality: crate::resample::ResampleQuality,
    root: Option<&Path>,
    cancellation: crate::clip_pcm::ClipCancellation<'_>,
) -> Result<(crate::media_cache::MediaKey, crate::clip_pcm::ClipPcm), ClipPreparationError> {
    let path = media_path(clip, root)?;
    cache
        .clip_playback_source(&path, sample_rate, clip, cancellation)
        .and_then(|source| cache.convert_source(source, quality, cancellation))
        .map_err(|error| {
            error.context(format!(
                "audio clip '{}': cannot decode {}",
                clip.name,
                path.display()
            ))
        })
}

pub(crate) fn clip_playback_pcm(
    cache: &crate::media_cache::MediaCache,
    derived: &crate::derived_cache::DerivedCache,
    project: &Project,
    clip: &AudioClip,
    sample_rate: u32,
    root: Option<&Path>,
) -> Result<
    (
        crate::derived_cache::StretchKey,
        crate::clip_pcm::ClipPcm,
        SourceClock,
    ),
    String,
> {
    clip_playback_pcm_with_cancel(
        cache,
        derived,
        project,
        clip,
        sample_rate,
        root,
        Default::default(),
    )
}

pub(crate) fn clip_playback_pcm_with_cancel(
    cache: &crate::media_cache::MediaCache,
    derived: &crate::derived_cache::DerivedCache,
    project: &Project,
    clip: &AudioClip,
    sample_rate: u32,
    root: Option<&Path>,
    cancellation: crate::clip_pcm::ClipCancellation<'_>,
) -> Result<
    (
        crate::derived_cache::StretchKey,
        crate::clip_pcm::ClipPcm,
        SourceClock,
    ),
    String,
> {
    use crate::clip_pcm::ClipPcm;

    let quality = crate::resample::render_quality(project);
    let (media, samples) = project_rate_pcm(cache, clip, sample_rate, quality, root, cancellation)?;
    let plan = crate::stretch::resolve(project, clip, sample_rate, samples.frames())?;
    let clock = SourceClock::from_plan(&plan, sample_rate, clip, samples.frames());
    let key = crate::derived_cache::StretchKey::for_clip(&media, sample_rate, &plan, quality, clip);
    if plan.is_bypass() {
        return Ok((key, samples, clock));
    }
    let bytes = plan
        .output_frames(samples.frames(), sample_rate)
        .saturating_mul(8);
    let pcm = match samples {
        _ if samples.is_resident() && bytes <= derived.memory_cap() => ClipPcm::Resident(
            derived.stretch_cancellable(key.clone(), &samples, &plan, quality, cancellation)?,
        ),
        _ => {
            let dir = derived.spool_dir(bytes).ok_or_else(|| {
                format!(
                    "audio clip '{}': insufficient disk capacity for processed media",
                    clip.name
                )
            })?;
            let (key, pcm) =
                derived.spool_stretch(dir, key, &samples, &plan, quality, cancellation)?;
            return Ok((key, pcm, clock));
        }
    };
    Ok((key, pcm, clock))
}

/// Mix one clip into an interleaved stereo track buffer, sample-accurate at its start.
pub fn mix_into_track(
    buffer: &mut [f32],
    project: &Project,
    clip: &AudioClip,
    sample_rate: u32,
    root: Option<&Path>,
) -> Result<(), String> {
    mix_into_track_with_caches(
        crate::media_cache::shared(),
        crate::derived_cache::shared(),
        buffer,
        project,
        clip,
        sample_rate,
        root,
    )
}

/// Mix only the clip's overlap with a bounded track buffer. Its source
/// offset, loop phase and envelopes stay relative to the original placement.
#[cfg(feature = "plugin-host")]
pub(crate) fn mix_into_track_window(
    buffer: &mut [f32],
    buffer_start: u64,
    project: &Project,
    clip: &AudioClip,
    sample_rate: u32,
    root: Option<&Path>,
) -> Result<(), String> {
    if clip.muted {
        return Ok(());
    }
    let (start, frames) = range_frames(project, clip, sample_rate)
        .map_err(|error| format!("audio clip '{}': {error}", clip.name))?;
    let end = buffer_start.saturating_add((buffer.len() / 2) as u64);
    if start >= end || start.saturating_add(frames) <= buffer_start {
        return Ok(());
    }
    mix_into_track_at(
        crate::media_cache::shared(),
        crate::derived_cache::shared(),
        (buffer_start, buffer),
        project,
        clip,
        sample_rate,
        root,
    )
}

/// Cached mix path: decoded and stretched media are shared across clips and reloads.
pub fn mix_into_track_with_caches(
    cache: &crate::media_cache::MediaCache,
    derived: &crate::derived_cache::DerivedCache,
    buffer: &mut [f32],
    project: &Project,
    clip: &AudioClip,
    sample_rate: u32,
    root: Option<&Path>,
) -> Result<(), String> {
    mix_into_track_at(
        cache,
        derived,
        (0, buffer),
        project,
        clip,
        sample_rate,
        root,
    )
}

pub(crate) fn validate_mix(clip: &AudioClip) -> Result<(), String> {
    if !clip.gain_db.is_finite()
        || !clip.offset_seconds.is_finite()
        || !clip.fade_in_seconds.is_finite()
        || !clip.fade_out_seconds.is_finite()
        || !clip.crossfade_seconds.is_finite()
        || clip.crossfade_seconds < 0.0
        || !clip.loop_seconds.is_finite()
        || clip.loop_seconds < 0.0
    {
        return Err(format!(
            "audio clip '{}': non-finite or negative gain, offset, fade, crossfade or loop",
            clip.name
        ));
    }
    Ok(())
}

pub(crate) fn mix_into_track_at(
    cache: &crate::media_cache::MediaCache,
    derived: &crate::derived_cache::DerivedCache,
    destination: (u64, &mut [f32]),
    project: &Project,
    clip: &AudioClip,
    sample_rate: u32,
    root: Option<&Path>,
) -> Result<(), String> {
    mix_into_track_observed(
        cache,
        derived,
        destination,
        project,
        clip,
        sample_rate,
        root,
        false,
    )
    .map(|_| ())
}

/// Return the qualified native media identity actually passed to the placement
/// mixer. Alternate processing paths without a qualified identity return none.
#[allow(clippy::too_many_arguments)]
pub(crate) fn mix_into_track_observed(
    cache: &crate::media_cache::MediaCache,
    derived: &crate::derived_cache::DerivedCache,
    destination: (u64, &mut [f32]),
    project: &Project,
    clip: &AudioClip,
    sample_rate: u32,
    root: Option<&Path>,
    retain_identity: bool,
) -> Result<Option<crate::media_cache::MediaKey>, String> {
    let (buffer_start, buffer) = destination;
    if !buffer.len().is_multiple_of(2) {
        return Err("audio clip target must be interleaved stereo".into());
    }
    if clip.muted {
        return Ok(None);
    }
    validate_mix(clip)?;
    // A stored tuning block moves the audible window through the same bake
    // `ocp vocal apply` writes, so a project renders tuned without applying it.
    let harmony = crate::vocal_harmony::harmony_for_clip(project, clip);
    let tuned = crate::vocal_tune::render_window_with_key(project, clip, sample_rate, root)?;
    let mut mono_source = false;
    let mut observed = None;
    match &tuned {
        Some((key, window)) => {
            if harmony.is_some() {
                mono_source = crate::vocal_harmony::is_mono(window);
            }
            let timing = key.window_timing(sample_rate);
            mix_window(
                (buffer_start, buffer),
                project,
                clip,
                sample_rate,
                window,
                0,
                &timing,
                None,
            )?;
        }
        None => {
            let (key, audio, clock) =
                clip_playback_pcm(cache, derived, project, clip, sample_rate, root)?;
            let media_frames = audio.frames();
            observed = retain_identity.then(|| key.media.clone());
            let offset = (clip.offset_seconds * f64::from(sample_rate)).round() as usize;
            if offset >= media_frames {
                return Ok(observed);
            }
            if harmony.is_some() {
                mono_source = true;
                audio.visit(0, media_frames, |_, block| {
                    mono_source &= crate::vocal_harmony::is_mono(block);
                })?;
            }
            crate::clip_lane::ClipLane::from_samples(
                project,
                clip,
                0,
                sample_rate,
                key.media,
                audio,
                clock,
            )?
            .mix_into(buffer_start, buffer)?;
        }
    }
    // The harmony is a second voice on the same track: it follows the tuned
    // lead and adds to the same buffer at its own level and pan.
    let Some(harmony) = harmony else {
        return Ok(observed);
    };
    let lead = tuned.as_ref().map(|(key, window)| (key, window.as_slice()));
    if let Some((key, window)) = crate::vocal_harmony::render_harmony_window_with_key(
        project,
        clip,
        sample_rate,
        root,
        lead,
    )? {
        let pan = crate::vocal_harmony::pan_gains(harmony.pan, mono_source);
        let timing = key.window_timing(sample_rate);
        mix_window(
            (buffer_start, buffer),
            project,
            clip,
            sample_rate,
            &window,
            0,
            &timing,
            Some(pan),
        )?;
    }
    Ok(None)
}

/// Add the audible overlap to a buffer with an absolute timeline origin.
///
/// `pan` is the extra per-channel balance of a second voice; `None` is unity.
#[allow(clippy::too_many_arguments)]
fn mix_window(
    destination: (u64, &mut [f32]),
    project: &Project,
    clip: &AudioClip,
    sample_rate: u32,
    audio: &[f32],
    offset: usize,
    timing: &WindowTiming,
    pan: Option<(f32, f32)>,
) -> Result<(), String> {
    let (start, length) = range_frames(project, clip, sample_rate)
        .map_err(|error| format!("audio clip '{}': {error}", clip.name))?;
    let (buffer_start, buffer) = destination;
    let length = usize::try_from(length).map_err(|_| "clip length overflow".to_string())?;
    let media_frames = audio.len() / 2;
    if offset >= media_frames {
        return Ok(());
    }
    let loop_frames = loop_frames(clip, sample_rate, media_frames, offset);
    // A looped clip fills its whole length; a single pass stops at the media end.
    let frames = if loop_frames > 0 {
        length
    } else {
        length.min(media_frames - offset)
    };
    let gain = 10.0_f32.powf(clip.gain_db as f32 / 20.0) * if clip.invert { -1.0 } else { 1.0 };
    let fades = ClipFades::new(clip, sample_rate);
    let points = ClipGainEnvelope::new(clip);
    let (left, right) = pan.unwrap_or((1.0, 1.0));

    let buffer_end = buffer_start.saturating_add((buffer.len() / 2) as u64);
    let first = buffer_start.saturating_sub(start).min(frames as u64) as usize;
    let last = buffer_end.saturating_sub(start).min(frames as u64) as usize;
    let fixed = points.fixed_gain(gain, fades, frames, first..last);
    for frame in first..last {
        let destination = (start + frame as u64 - buffer_start) as usize * 2;
        let local = if loop_frames > 0 {
            frame % loop_frames
        } else {
            frame
        };
        let envelope = fixed.unwrap_or_else(|| {
            clip_gain(gain, fades, frame, frames, &points, || {
                original_file_seconds(local, timing.placement, &timing.clock)
            })
        });
        let source = offset + local;
        buffer[destination] += audio[source * 2] * envelope * left;
        buffer[destination + 1] += audio[source * 2 + 1] * envelope * right;
    }
    Ok(())
}

/// Signed media offset quantized once at the output sample rate.
pub(crate) fn stereo_offset_frames(
    clip: &AudioClip,
    sample_rate: u32,
) -> Result<[usize; 2], String> {
    let seconds = clip.stereo_offset_seconds;
    if !seconds.is_finite() {
        return Err(format!(
            "audio clip '{}': non-finite stereo offset",
            clip.name
        ));
    }
    let frames = (seconds.abs() * f64::from(sample_rate)).round() as usize;
    Ok(if seconds.is_sign_negative() {
        [0, frames]
    } else {
        [frames, 0]
    })
}

/// Frames in the loop region, or zero for a single pass.
///
/// The region starts at the clip's offset and is clamped to the media that is
/// left, so a hand-written loop cannot read past the file.
pub(crate) fn loop_frames(
    clip: &AudioClip,
    sample_rate: u32,
    media_frames: usize,
    offset: usize,
) -> usize {
    if !clip.loop_seconds.is_finite() || clip.loop_seconds <= 0.0 {
        return 0;
    }
    let frames = (clip.loop_seconds * f64::from(sample_rate)).round() as usize;
    frames.min(media_frames.saturating_sub(offset))
}

#[derive(Clone, Copy, Default)]
pub(crate) struct ClipFades {
    fade_in: usize,
    fade_out: usize,
    crossfade: usize,
    curves: AudioFadeCurves,
}

impl ClipFades {
    pub(crate) fn new(clip: &AudioClip, sample_rate: u32) -> Self {
        let frames = |seconds: f64| (seconds * f64::from(sample_rate)).round() as usize;
        Self {
            fade_in: frames(clip.fade_in_seconds),
            fade_out: frames(clip.fade_out_seconds),
            crossfade: frames(clip.crossfade_seconds),
            curves: clip.fade_curves,
        }
    }
}

fn eased_gain(phase: f64, handles: AudioFadeBezier) -> f32 {
    oc_dsl::automation::bezier_progress(phase, handles) as f32
}

/// One frame of the clip envelope: gain, fades, the equal-power ends and
/// the optional point envelope.
/// The head and tail use a quarter-wave sine; coincident ends square to one.
pub(crate) fn clip_gain(
    gain: f32,
    fades: ClipFades,
    frame: usize,
    frames: usize,
    points: &ClipGainEnvelope,
    source_seconds: impl FnOnce() -> f64,
) -> f32 {
    let mut envelope = gain;
    if frame < fades.fade_in {
        envelope *= fades.curves.fade_in.map_or_else(
            || frame as f32 / fades.fade_in as f32,
            |handles| eased_gain(frame as f64 / fades.fade_in as f64, handles),
        );
    }
    let distance = frames - frame - 1;
    if distance < fades.fade_out {
        let span = fades.fade_out - 1;
        envelope *= fades.curves.fade_out.map_or_else(
            || distance as f32 / fades.fade_out as f32,
            |handles| {
                if distance == 0 {
                    0.0
                } else {
                    1.0 - eased_gain((span - distance) as f64 / span as f64, handles)
                }
            },
        );
    }
    if fades.crossfade > 0 {
        if frame < fades.crossfade {
            let phase = (frame as f32 + 0.5) / fades.crossfade as f32;
            envelope *= (phase * std::f32::consts::FRAC_PI_2).sin();
        }
        if distance < fades.crossfade {
            let phase = (distance as f32 + 0.5) / fades.crossfade as f32;
            envelope *= (phase * std::f32::consts::FRAC_PI_2).sin();
        }
    }
    // Fades use placement frames. Only interpolation between two or more
    // envelope points needs the inverse stretch, pitch and placement clock.
    envelope
        * points.factor(if points.points.len() > 1 {
            source_seconds()
        } else {
            0.0
        })
}

/// Converts processed-media frames back to original-file seconds.
///
/// The processed timeline has already gone through pitch and stretch/warp for
/// the clip; placement offset, loop and reverse are applied separately by
/// [`original_file_seconds`].
#[derive(Clone, Debug)]
pub(crate) struct SourceClock {
    // File position of cropped frame zero and direction of subsequent frames.
    origin: f64,
    reversed: bool,
    /// Output frames per stretcher-input frame.
    ratio: f64,
    /// Original-file frames per stretcher-input frame after the pitch step.
    pitch_factor: f64,
    /// Cumulative `(input_end, output_end)` warp boundaries, empty without warp.
    warp: Vec<(usize, usize)>,
    sample_rate: u32,
}

impl SourceClock {
    pub(crate) fn bypass(sample_rate: u32) -> Self {
        Self {
            origin: 0.0,
            reversed: false,
            ratio: 1.0,
            pitch_factor: 1.0,
            warp: Vec::new(),
            sample_rate,
        }
    }

    pub(crate) fn from_plan(
        plan: &crate::stretch::StretchPlan,
        sample_rate: u32,
        clip: &AudioClip,
        source_frames: usize,
    ) -> Self {
        let pitch_factor = if plan.is_linked() {
            1.0
        } else {
            plan.pitch_ratio
        };
        let reversed = clip.source_slice.is_some_and(|s| s.reverse);
        let start = clip
            .source_slice
            .and_then(|s| s.range)
            .map_or(0.0, |r| r.start.to_f64());
        let origin = if reversed {
            start + source_frames.saturating_sub(1) as f64 / f64::from(sample_rate.max(1))
        } else {
            start
        };
        Self {
            origin,
            reversed,
            ratio: plan.ratio,
            pitch_factor,
            warp: plan.warp.clone(),
            sample_rate,
        }
    }

    pub(crate) fn from_stretch_key(
        key: &crate::derived_cache::StretchKey,
        sample_rate: u32,
    ) -> Self {
        let pitch_factor = if key.mode == oc_dsl::ast::StretchMode::Varispeed || key.pitch_rate == 0
        {
            1.0
        } else {
            f64::from(sample_rate) / f64::from(key.pitch_rate)
        };
        Self {
            origin: 0.0,
            reversed: false,
            ratio: f64::from_bits(key.ratio_bits),
            pitch_factor,
            warp: key.warp.clone(),
            sample_rate,
        }
    }

    fn stretcher_input_frame(&self, processed_frame: f64) -> f64 {
        if self.warp.is_empty() {
            if self.ratio == 0.0 {
                return 0.0;
            }
            return processed_frame / self.ratio;
        }
        let mut previous_input = 0.0;
        let mut previous_output = 0.0;
        for &(input_end, output_end) in &self.warp {
            let input_end = input_end as f64;
            let output_end = output_end as f64;
            if processed_frame <= output_end {
                let span = output_end - previous_output;
                if span <= 0.0 {
                    return input_end;
                }
                let fraction = ((processed_frame - previous_output) / span).clamp(0.0, 1.0);
                return previous_input + fraction * (input_end - previous_input);
            }
            previous_input = input_end;
            previous_output = output_end;
        }
        previous_input
    }

    fn original_seconds(&self, processed_frame: f64) -> f64 {
        if self.sample_rate == 0 {
            return 0.0;
        }
        let elapsed = self.stretcher_input_frame(processed_frame) * self.pitch_factor
            / f64::from(self.sample_rate);
        if self.reversed {
            self.origin - elapsed
        } else {
            self.origin + elapsed
        }
    }
}

/// Placement metadata for one playback-order window whose local frame zero maps
/// through `placement` and whose processed frames map through `clock`.
#[derive(Clone, Debug)]
pub(crate) struct WindowTiming {
    pub(crate) clock: SourceClock,
    pub(crate) placement: PcmPlacement,
}

impl WindowTiming {
    /// A gain envelope can keep its source times when the window is printed
    /// from frame zero at the current sample rate.
    pub(crate) fn source_time_matches_baked_file(&self) -> bool {
        self.placement.offset == 0
            && !self.placement.reverse
            && self.clock.origin == 0.0
            && !self.clock.reversed
            && self.clock.ratio == 1.0
            && self.clock.pitch_factor == 1.0
            && self.clock.warp.is_empty()
    }
}

/// One conversion from a destination clip frame to original-file seconds.
pub(crate) fn original_file_seconds(
    destination_frame: usize,
    placement: PcmPlacement,
    clock: &SourceClock,
) -> f64 {
    let logical = if placement.loop_frames > 0 {
        destination_frame % placement.loop_frames
    } else {
        destination_frame
    };
    let slice = placement.slice_frames();
    let processed = if placement.reverse {
        placement.offset + slice.saturating_sub(1 + logical)
    } else {
        placement.offset + logical
    };
    clock.original_seconds(processed as f64)
}

/// Clip envelope prepared in its interpolation domain before mixing samples.
#[derive(Default)]
pub(crate) struct ClipGainEnvelope {
    points: Vec<(f64, f64)>,
    interpolation: oc_dsl::ast::ClipGainInterpolation,
}

impl ClipGainEnvelope {
    pub(crate) fn new(clip: &AudioClip) -> Self {
        let interpolation = clip.gain_envelope_interpolation;
        Self {
            points: clip
                .gain_envelope
                .iter()
                .map(|point| (point.position, interpolation.point_value(point.gain_db)))
                .collect(),
            interpolation,
        }
    }

    /// The fade intervals are relative to the entire placement, even when
    /// the mixer only requests an interior chunk. A single point holds both ways.
    pub(crate) fn fixed_gain(
        &self,
        gain: f32,
        fades: ClipFades,
        frames: usize,
        range: std::ops::Range<usize>,
    ) -> Option<f32> {
        if self.points.len() > 1
            || range.start < fades.fade_in.max(fades.crossfade)
            || range.end > frames.saturating_sub(fades.fade_out.max(fades.crossfade))
        {
            return None;
        }
        Some(gain * self.factor(0.0))
    }

    /// Evaluate the envelope at original-file seconds.
    fn factor(&self, source_seconds: f64) -> f32 {
        let Some(first) = self.points.first() else {
            return 1.0;
        };
        let value = if !source_seconds.is_finite() || source_seconds <= first.0 {
            first.1
        } else {
            let last = self.points.last().unwrap_or(first);
            let index = self.points.partition_point(|p| p.0 < source_seconds);
            if let Some(&(right, end)) = self.points.get(index) {
                let (left, start) = self.points[index - 1];
                start + (end - start) * ((source_seconds - left) / (right - left))
            } else {
                last.1
            }
        };
        match self.interpolation {
            oc_dsl::ast::ClipGainInterpolation::Decibels => 10.0_f32.powf(value as f32 / 20.0),
            oc_dsl::ast::ClipGainInterpolation::LinearAmplitude => value as f32,
        }
    }
}

fn downmix(output: &mut Vec<f32>, interleaved: &[f32], channels: Channels) -> Result<(), String> {
    let count = channels.count();
    if count == 0 {
        return Err("decoded stream has no channels".into());
    }
    let layout: Vec<Channels> = channels.iter().collect();
    output.reserve(interleaved.len() / count * 2);
    for frame in interleaved.chunks_exact(count) {
        if count == 1 {
            output.push(frame[0]);
            output.push(frame[0]);
            continue;
        }
        if count == 2 {
            output.push(frame[0]);
            output.push(frame[1]);
            continue;
        }
        let mut left = 0.0;
        let mut right = 0.0;
        for (index, sample) in frame.iter().enumerate() {
            let (left_weight, right_weight) = downmix_weights(layout[index]);
            left += sample * left_weight;
            right += sample * right_weight;
        }
        output.push(left);
        output.push(right);
    }
    Ok(())
}

fn downmix_weights(channel: Channels) -> (f32, f32) {
    const CENTER: f32 = 0.707_106_77;
    const LFE: f32 = 0.5;
    if channel.intersects(Channels::FRONT_LEFT) {
        (1.0, 0.0)
    } else if channel.intersects(Channels::FRONT_RIGHT) {
        (0.0, 1.0)
    } else if channel.intersects(Channels::LFE1 | Channels::LFE2) {
        (LFE, LFE)
    } else if channel
        .intersects(Channels::FRONT_CENTRE | Channels::REAR_CENTRE | Channels::TOP_CENTRE)
    {
        (CENTER, CENTER)
    } else if channel.intersects(
        Channels::REAR_LEFT
            | Channels::SIDE_LEFT
            | Channels::FRONT_LEFT_CENTRE
            | Channels::REAR_LEFT_CENTRE
            | Channels::TOP_FRONT_LEFT
            | Channels::TOP_REAR_LEFT
            | Channels::FRONT_LEFT_WIDE
            | Channels::FRONT_LEFT_HIGH,
    ) {
        (CENTER, 0.0)
    } else if channel.intersects(
        Channels::REAR_RIGHT
            | Channels::SIDE_RIGHT
            | Channels::FRONT_RIGHT_CENTRE
            | Channels::REAR_RIGHT_CENTRE
            | Channels::TOP_FRONT_RIGHT
            | Channels::TOP_REAR_RIGHT
            | Channels::FRONT_RIGHT_WIDE
            | Channels::FRONT_RIGHT_HIGH,
    ) {
        (0.0, CENTER)
    } else {
        (0.5, 0.5)
    }
}

pub(crate) fn source_io(action: &str, path: &Path, error: std::io::Error) -> String {
    match error.kind() {
        std::io::ErrorKind::PermissionDenied => {
            "Access to the source sample was denied. Check file and folder permissions.".into()
        }
        std::io::ErrorKind::NotFound => format!("file not found: {}", path.display()),
        _ => format!("cannot {action} {}: {error}", path.display()),
    }
}

struct PacketReader {
    format: Box<dyn FormatReader>,
    decoder: Box<dyn Decoder>,
    track_id: u32,
}

impl PacketReader {
    fn open(path: &Path) -> Result<Self, ClipPreparationError> {
        let file = std::fs::File::open(path).map_err(|e| source_io("open", path, e))?;
        Self::from_format(probe_file(path, file, true)?)
    }

    fn from_format(format: Box<dyn FormatReader>) -> Result<Self, ClipPreparationError> {
        let track = format
            .default_track()
            .ok_or_else(|| "container has no default audio track".to_string())?;
        let track_id = track.id;
        let codec_params = track.codec_params.clone();
        let decoder = symphonia::default::get_codecs()
            .make(&codec_params, &DecoderOptions::default())
            .map_err(|error| format!("unsupported codec: {error}"))?;

        Ok(Self {
            format,
            decoder,
            track_id,
        })
    }

    fn next(
        &mut self,
        checkpoint: &impl Fn() -> Result<(), ClipPreparationError>,
    ) -> Result<Option<Packet>, ClipPreparationError> {
        loop {
            checkpoint()?;
            match self.format.next_packet() {
                Ok(packet) if packet.track_id() == self.track_id => return Ok(Some(packet)),
                Ok(_) => continue,
                Err(SymphoniaError::IoError(error))
                    if error.kind() == std::io::ErrorKind::UnexpectedEof =>
                {
                    return Ok(None);
                }
                Err(error) => return Err(format!("read error: {error}").into()),
            }
        }
    }
}

fn check_duration(frames: u64, rate: u32) -> Result<(), ClipPreparationError> {
    if frames > u64::from(rate) * MAX_CLIP_SECONDS {
        return Err(format!("clip exceeds the {MAX_CLIP_SECONDS}s decode bound").into());
    }
    Ok(())
}

/// Validate a discarded prefix without materializing its samples. Ask the
/// real decoder to check its configuration, then read every packet, including
/// the last. For these packed codecs all sample bit patterns are legal and
/// a complete, untrimmed packet has exactly one frame per channel stride.
/// Any ambiguity goes through the normal decode path, never a header guess.
#[cfg(any(feature = "plugin-host", test))]
pub(crate) fn inspect_earlier_audio(
    path: &Path,
    cancellation: crate::clip_pcm::ClipCancellation<'_>,
) -> Result<Option<(u32, usize)>, ClipPreparationError> {
    use symphonia::core::codecs::{
        CODEC_TYPE_MP3, CODEC_TYPE_PCM_F32LE, CODEC_TYPE_PCM_S16LE, CODEC_TYPE_PCM_S24LE,
        CODEC_TYPE_VORBIS,
    };
    let mut reader = PacketReader::open(path)?;
    let width = match reader.decoder.codec_params().codec {
        CODEC_TYPE_PCM_S16LE => 2,
        CODEC_TYPE_PCM_S24LE => 3,
        CODEC_TYPE_PCM_F32LE => 4,
        // The container duration does not account for all trimming or
        // packet errors. Run the same decoder and downmix as playback,
        // discarding each packet before it enters a spool or peak cache.
        CODEC_TYPE_MP3 | CODEC_TYPE_VORBIS => {
            let result = decode_reader(
                reader,
                DecodeLimit::Clip,
                || cancellation.check().map_err(Into::into),
                |_, _, _| Ok(true),
            )?;
            return Ok(Some((result.sample_rate, result.decoded_frames)));
        }
        _ => return Ok(None),
    };
    let (spec, capacity) = {
        let buffer = reader.decoder.last_decoded();
        (*buffer.spec(), buffer.capacity())
    };
    if spec.rate == 0 || !matches!(spec.channels.count(), 1 | 2) {
        return Ok(None);
    }
    let stride = width * spec.channels.count();
    let mut frames = 0_u64;
    while let Some(packet) = reader.next(&|| cancellation.check().map_err(Into::into))? {
        cancellation.check()?;
        let bytes = packet.buf().len();
        let count = bytes / stride;
        if !bytes.is_multiple_of(stride)
            || count == 0
            || count > capacity
            || packet.dur() != count as u64
            || packet.trim_start() != 0
            || packet.trim_end() != 0
        {
            return Ok(None);
        }
        frames += count as u64;
        check_duration(frames, spec.rate)?;
    }
    if frames == 0 {
        return Err("decoded no audio frames".into());
    }
    Ok(Some((spec.rate, frames as usize)))
}

/// Check the same source, crop and stretch plan even when this placement
/// ends before an independent seek. No earlier audio can reach this mix.
#[cfg(feature = "plugin-host")]
pub(crate) fn validate_earlier_media(
    project: &Project,
    clip: &AudioClip,
    rate: u32,
    root: Option<&Path>,
    cancellation: crate::clip_pcm::ClipCancellation<'_>,
) -> Result<(), String> {
    let frames =
        validate_disjoint_media(crate::media_cache::shared(), clip, rate, root, cancellation)?;
    crate::stretch::resolve(project, clip, rate, frames)?;
    stereo_offset_frames(clip, rate)?;
    Ok(())
}

/// Check source length and placement input without requiring playback PCM.
#[cfg(feature = "plugin-host")]
pub(crate) fn validate_disjoint_media(
    media: &crate::media_cache::MediaCache,
    clip: &AudioClip,
    rate: u32,
    root: Option<&Path>,
    cancellation: crate::clip_pcm::ClipCancellation<'_>,
) -> Result<usize, String> {
    validate_mix(clip)?;
    let path = media_path(clip, root)?;
    media
        .earlier_clip_frames(&path, rate, clip, cancellation)
        .map_err(|error| {
            error
                .context(format!(
                    "audio clip '{}': cannot decode {}",
                    clip.name,
                    path.display()
                ))
                .into()
        })
}

#[cfg(test)]
mod tests {
    #[test]
    fn exported_mix_uses_writer_bounds_even_beyond_one_clip() {
        use super::{DecodeLimit, MAX_CLIP_SECONDS};
        let frames = 48_000 * MAX_CLIP_SECONDS + 1;
        let bound = DecodeLimit::Export {
            rate: 48_000,
            max_frames: frames as usize,
        };
        assert!(DecodeLimit::Clip.check(frames, 48_000).is_err());
        bound.check(frames, 48_000).unwrap();
        assert!(bound.check(frames + 1, 48_000).is_err());
        assert!(bound.check(1, 44_100).is_err());
    }

    #[test]
    fn shaped_fades_round_trip_and_use_amplitude_easing() {
        use super::{ClipFades, clip_gain};

        let text = r#"@project "Clip fades"
@audio_clip pulse [1:1 - 2:1] | track: tape
  file: "pulse.wav"
  fade_in: 10ms
  fade_out: 11ms
  fade_in_curve: bezier(0.3333333333333333, 0, 0.6666666666666666, 0.3333333333333333)
  fade_out_curve: bezier(0.3333333333333333, 0, 0.6666666666666666, 0.3333333333333333)
@track tape | instrument: audio/clip
"#;
        let project = oc_dsl::parse(text).unwrap();
        oc_dsl::validate(&project).unwrap();
        let serialized = oc_dsl::serializer::serialize(&project);
        assert_eq!(oc_dsl::parse(&serialized).unwrap(), project);
        let clip = project.audio_clip(0).unwrap();
        let fades = ClipFades::new(clip, 1_000);
        let gain = |frame| clip_gain(1.0, fades, frame, 100, &Default::default(), || 0.0);
        assert_eq!(gain(0), 0.0);
        assert!((gain(5) - 0.25).abs() < 1e-6);
        assert_eq!(gain(12), 1.0);
        assert_eq!(gain(89), 1.0);
        assert!((gain(94) - 0.75).abs() < 1e-6);
        assert_eq!(gain(99), 0.0);

        let mut invalid = project;
        invalid.audio_clip_mut(0).unwrap().fade_curves.fade_out = Some([0.0, 0.0, 1.2, 1.0]);
        assert!(oc_dsl::validate(&invalid).is_err());
    }

    #[test]
    fn authored_sample_reverses_the_crop_before_processing_each_pass_and_partial_tail() {
        use crate::{
            clip_lane::ClipLanes, derived_cache::DerivedCache, media_cache::MediaCache,
            resample::ResampleQuality,
        };
        const RATE: u32 = 48_000;
        let dir = tempfile::tempdir().unwrap();
        let root = Some(dir.path());
        let mut wav = hound::WavWriter::create(
            dir.path().join("hit.wav"),
            hound::WavSpec {
                channels: 2,
                sample_rate: RATE,
                bits_per_sample: 32,
                sample_format: hound::SampleFormat::Float,
            },
        )
        .unwrap();
        let raw: Vec<[f32; 2]> = (0..60_000)
            .map(|i| {
                let sample = i as f32 / 100_000.0;
                [sample, -sample]
            })
            .collect();
        for &sample in raw.as_flattened() {
            wav.write_sample(sample).unwrap();
        }
        wav.finalize().unwrap();
        let cache = MediaCache::new(None, 4 << 20, 0);
        let derived = DerivedCache::new(None, 4 << 20, 0);
        let quality = ResampleQuality::DEFAULT_RENDER;
        for (transform, reverse, start) in [
            ("", true, 6_000),
            (", speed: 2, keep_pitch: false, pitch: -3st", true, 6_000),
            (", speed: 2, keep_pitch: false, pitch: -3st", false, 6_000),
            (", speed: 2, keep_pitch: false, pitch: -3st", true, 0),
        ] {
            let range = if start == 0 {
                "[0s - 1s]"
            } else {
                "[125ms - 1125ms]"
            };
            let mut score = oc_dsl::authored::parse(&format!(
                "@project\n  tempo: 120\n@clip a | sample: \"hit.wav\", source_range: {range}, reverse: {reverse}{transform}\n@track row\n  clip: a [1q - 1.5q], offset: 125ms, loop: 0.75q"
            )).unwrap().lower().unwrap();
            score.properties.live_resample = Some(quality.step());
            assert_eq!(score.audio_clips().len(), 2);
            let clip = score.audio_clip(0).unwrap();
            let mut selected = raw[start..start + 48_000].to_vec();
            if reverse {
                selected.reverse();
            }
            let plan = crate::stretch::resolve(&score, clip, RATE, selected.len()).unwrap();
            if !transform.is_empty() {
                assert_eq!(plan.mode, oc_dsl::ast::StretchMode::Varispeed);
                assert_eq!((plan.ratio, clip.pitch), (0.5, -3.0));
            }
            let processed = if transform.is_empty() {
                selected.as_flattened().to_vec()
            } else {
                plan.bake(selected.as_flattened(), RATE, quality).unwrap()
            };
            let mut expected = vec![0.0; 43_000 * 2];
            expected[24_000 * 2..36_000 * 2].copy_from_slice(&processed[6_000 * 2..18_000 * 2]);
            expected[36_000 * 2..42_000 * 2].copy_from_slice(&processed[6_000 * 2..12_000 * 2]);
            let mut mixed = vec![0.0; expected.len()];
            for clip in score.audio_clips() {
                super::mix_into_track_with_caches(
                    &cache, &derived, &mut mixed, &score, clip, RATE, root,
                )
                .unwrap();
            }
            assert!(mixed == expected, "offline {transform} {reverse} {range}");
            let lanes = ClipLanes::load_with_caches(&cache, &derived, &score, RATE, root).unwrap();
            let mut seek = [vec![0.0; 5100 * 2]];
            lanes.mix_into(35_700, &mut seek).unwrap();
            assert!(
                seek[0] == expected[35_700 * 2..40_800 * 2],
                "live {transform} {reverse} {range}"
            );
        }
        let bypass = oc_dsl::authored::parse(
            "@project\n  tempo: 120\n@clip a | sample: \"hit.wav\", source_range: [125ms - 1125ms], reverse: true, speed: 2, keep_pitch: false, pitch: -3st, gain: -3dB, invert: true, bypass_processing: true\n@track row\n  clip: a [1q - 3q], offset: 125ms, trim: -6dB"
        ).unwrap().lower().unwrap();
        let clip = bypass.audio_clip(0).unwrap();
        let mut mixed = vec![0.0; 72_000 * 2];
        super::mix_into_track_with_caches(&cache, &derived, &mut mixed, &bypass, clip, RATE, root)
            .unwrap();
        let lanes = ClipLanes::load_with_caches(&cache, &derived, &bypass, RATE, root).unwrap();
        let mut live = [vec![0.0; mixed.len()]];
        lanes.mix_into(0, &mut live).unwrap();
        assert!(live[0] == mixed);
        let gain = 10.0_f32.powf(-6.0 / 20.0);
        for (frame, pair) in mixed.as_chunks::<2>().0.iter().enumerate() {
            let expected = if (24_000..66_000).contains(&frame) {
                raw[12_000 + frame - 24_000].map(|sample| sample * gain)
            } else {
                [0.0; 2]
            };
            assert_eq!(*pair, expected, "bypass frame {frame}");
        }
        assert_eq!(derived.stats().bakes, 3);
        let invalid = oc_dsl::authored::parse(
            "@clip a | sample: \"hit.wav\", source_range: [0s - 2s]\n\n@track row\n  clip: a [0q - 1q]",
        )
        .unwrap()
        .lower()
        .unwrap();
        assert!(
            super::validate(&invalid, root)
                .unwrap_err()
                .contains("source_range")
        );
        assert!(ClipLanes::load_with_caches(&cache, &derived, &invalid, RATE, root).is_err());
    }

    #[test]
    fn a_reversed_clip_plays_its_own_slice_backwards() {
        use super::mix_into_track;

        const RATE: u32 = 48_000;

        const FRAMES: usize = 28_000;

        let directory = tempfile::tempdir().unwrap();
        let media: Vec<f32> = (0..FRAMES).map(|frame| frame as f32 / 100_000.0).collect();
        let mut wav = hound::WavWriter::create(
            directory.path().join("hit.wav"),
            hound::WavSpec {
                channels: 2,
                sample_rate: RATE,
                bits_per_sample: 32,
                sample_format: hound::SampleFormat::Float,
            },
        )
        .unwrap();
        for &sample in &media {
            wav.write_sample(sample).unwrap();
            wav.write_sample(sample).unwrap();
        }
        wav.finalize().unwrap();

        let mix = |block: &str, mixed_frames: usize| {
            let project = oc_dsl::parse(&format!(
                "@project \"Test\"\n  tempo: 120\n\
                 @audio_clip hit [1:1 - 2:1] | track: tape\n  file: \"hit.wav\"\n  \
                 offset: 0.25s{block}\n\
                 @track tape | instrument: audio/clip\n"
            ))
            .unwrap();
            oc_dsl::validate(&project).unwrap();
            let mut mixed = vec![0.0_f32; mixed_frames * 2];
            mix_into_track(
                &mut mixed,
                &project,
                project.audio_clip(0).unwrap(),
                RATE,
                Some(directory.path()),
            )
            .unwrap();
            mixed
                .chunks_exact(2)
                .map(|pair| pair[0])
                .collect::<Vec<_>>()
        };
        // A single pass covers the rest of the media after the trim; a loop
        // repeats its own shorter slice.
        for (loop_prop, pass_frames) in [("", FRAMES - 12_000), ("\n  loop: 0.1s", 4_800)] {
            let forward = mix(loop_prop, pass_frames);
            let reverse = mix(&format!("{loop_prop}\n  reverse: true"), pass_frames);
            for frame in 0..pass_frames {
                let within = frame % pass_frames;
                assert_eq!(forward[frame], media[12_000 + within], "frame {frame}");
                assert_eq!(
                    reverse[frame],
                    media[12_000 + pass_frames - 1 - within],
                    "frame {frame}"
                );
            }
            let mut heard = forward.clone();
            let mut mirrored = reverse.clone();
            heard.sort_by(f32::total_cmp);
            mirrored.sort_by(f32::total_cmp);
            assert!(
                heard == mirrored,
                "reversing a clip must not change which frames it plays"
            );
        }
    }

    #[test]
    fn stereo_offset_precedes_trim_loop_and_clip_fade_with_reverse_even_after_seek() {
        use super::mix_into_track;

        const RATE: u32 = 48_000;
        let directory = tempfile::tempdir().unwrap();
        let media: Vec<f32> = (0..28_000).map(|i| (i % 671 + 1) as f32 / 1024.0).collect();
        let mut wav = hound::WavWriter::create(
            directory.path().join("hit.wav"),
            hound::WavSpec {
                channels: 2,
                sample_rate: RATE,
                bits_per_sample: 32,
                sample_format: hound::SampleFormat::Float,
            },
        )
        .unwrap();
        for &sample in &media {
            wav.write_sample(sample).unwrap();
        }
        wav.finalize().unwrap();

        for (seconds, delayed, trim, loop_frames, reverse) in [
            ("1ms", 0, 0, 0, false),
            ("-1ms", 1, 24, 4_800, false),
            ("1ms", 0, 72, 4_800, false),
            ("1ms", 0, 0, 0, true),
            ("-1ms", 1, 24, 4_800, true),
            ("1ms", 0, 72, 4_800, true),
        ] {
            let project = oc_dsl::parse(&format!(
                "@project \"Test\"\n  tempo: 120\n\
                 @audio_clip hit [1:1 - 2:1] | track: tape\n  file: \"hit.wav\"\n  \
                 stereo_offset: {seconds}\n  offset: {}s\n  loop: {}s\n  reverse: {reverse}\n  \
                 placement_end: -1.8s\n  fade_out: 2ms\n\
                 @track tape | instrument: audio/clip\n",
                trim as f64 / f64::from(RATE),
                loop_frames as f64 / f64::from(RATE),
            ))
            .unwrap();
            oc_dsl::validate(&project).unwrap();
            let reopened = oc_dsl::parse(&oc_dsl::serializer::serialize(&project)).unwrap();
            assert_eq!(project, reopened);
            let clip = reopened.audio_clip(0).unwrap();
            let mut mixed = vec![0.0; 9_600 * 2];
            mix_into_track(&mut mixed, &reopened, clip, RATE, Some(directory.path())).unwrap();

            let lane =
                crate::clip_lane::ClipLanes::load(&reopened, RATE, Some(directory.path())).unwrap();
            let mut tracks = [vec![0.0; 105 * 2]];
            lane.mix_into(9_500, &mut tracks).unwrap();
            assert_eq!(tracks[0][..200], mixed[19_000..]);
            assert_eq!(tracks[0][200..], [0.0; 10]);

            let (key, analysis_audio) = crate::vocal_analysis::clip_stereo_playback(
                &reopened,
                clip,
                RATE,
                Some(directory.path()),
            )
            .unwrap();
            let mut unshifted = clip.clone();
            unshifted.stereo_offset_seconds = 0.0;
            let (unshifted_key, _) = crate::vocal_analysis::clip_stereo_playback(
                &reopened,
                &unshifted,
                RATE,
                Some(directory.path()),
            )
            .unwrap();
            assert_ne!(key.hash(), unshifted_key.hash());
            let pass = if loop_frames == 0 { 9600 } else { loop_frames };
            assert_eq!(analysis_audio.len(), 2 * pass);
            let at_source = |frame: usize, channel| {
                // Mirror a single pass about its trimmed endpoints. A stereo
                // delay can reach beyond its far endpoint into adjacent media.
                let frame = if reverse {
                    trim + pass - 1 + trim - frame
                } else {
                    frame
                };
                media[frame * 2 + channel]
            };
            for (frame, pair) in mixed.chunks_exact(2).enumerate() {
                let source = trim
                    + if loop_frames == 0 {
                        frame
                    } else {
                        frame % loop_frames
                    };
                let fade = (((9_599 - frame) as f32) / 96.0).min(1.0);
                for (channel, &sample) in pair.iter().enumerate() {
                    let delay = if channel == delayed { 48 } else { 0 };
                    let expected = source
                        .checked_sub(delay)
                        .map_or(0.0, |source| at_source(source, channel) * fade);
                    assert_eq!(sample, expected, "frame {frame}, channel {channel}");
                    if frame < loop_frames || loop_frames == 0 {
                        let dry = source
                            .checked_sub(delay)
                            .map_or(0.0, |source| at_source(source, channel));
                        assert_eq!(analysis_audio[frame * 2 + channel], dry);
                    }
                }
            }
        }
    }

    #[test]
    fn compressed_passages_match_full_pcm_and_report_eof_only_when_reached() {
        for fixture in ["sf3-tone-22050.ogg", "sampler/tone.flac"] {
            let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("tests/fixtures")
                .join(fixture);
            let full = super::decode(&path).unwrap();
            let rate = f64::from(full.sample_rate);
            let first = full.frames() / 5;
            let count = full.frames() / 4;
            let middle =
                super::decode_passage(&path, first as f64 / rate, count as f64 / rate).unwrap();
            assert_eq!(middle.first_frame, first, "{fixture}");
            assert_eq!(middle.requested_frames, count, "{fixture}");
            assert_eq!(middle.source_frames, None, "{fixture}");
            assert_eq!(
                &*middle.audio.samples,
                &full.samples[first * 2..(first + count) * 2],
                "{fixture}"
            );

            let first = full.frames() - count;
            let with_lead = super::decode_passage_with_lead(
                &path,
                first as f64 / rate,
                count as f64 / rate,
                64,
            )
            .unwrap();
            assert_eq!(with_lead.first_frame, first - 64, "{fixture}");
            assert_eq!(with_lead.requested_frames, count + 64, "{fixture}");
            assert_eq!(
                &*with_lead.audio.samples,
                &full.samples[(first - 64) * 2..],
                "{fixture}"
            );
            let tail = super::decode_passage(&path, first as f64 / rate, 2.0 * count as f64 / rate)
                .unwrap();
            assert_eq!(tail.source_frames, Some(full.frames()), "{fixture}");
            assert_eq!(
                &*tail.audio.samples,
                &full.samples[first * 2..],
                "{fixture}"
            );
            assert!(super::decode_passage(&path, full.frames() as f64 / rate, 0.01).is_err());
        }
    }

    #[test]
    fn flac_passage_decodes_the_same_prefix_with_a_longer_suffix() {
        use crate::encode::{EncodeSpec, FlacOptions, encode_to_file};

        const RATE: u32 = 8_000;
        // Level zero produces packets of at most 1,152 frames.
        let spec = EncodeSpec {
            container: oc_dsl::ast::ExportContainer::Flac,
            wav: Default::default(),
            flac: FlacOptions {
                level: 0,
                ..Default::default()
            },
            mp3: Default::default(),
            sample_rate: RATE,
            channels: 2,
        };
        let dir = tempfile::tempdir().unwrap();
        let payload = [0.0, 0.125].repeat(8 * RATE as usize);
        let decode = |seconds: usize| {
            let path = dir.path().join(format!("{seconds}.flac"));
            let frames = seconds * RATE as usize;
            encode_to_file(&path, &spec, &payload[..frames * 2]).unwrap();
            let (passage, progress) = decode_selected_passage(&path, 0.25, 0.25, 0).unwrap();
            assert_eq!(progress.declared_frames, Some(frames));
            assert!(!progress.reached_eof);
            assert!(
                progress.decoded_frames <= passage.first_frame + passage.requested_frames + 1_152
            );
            assert_eq!(passage.audio.frames(), RATE as usize / 4);
            (
                passage.audio.samples.capacity(),
                passage.audio.samples,
                progress.decoded_frames,
            )
        };
        assert_eq!(decode(1), decode(8));
    }

    use super::*;
    use std::f64::consts::PI;

    use crate::resample::ResampleQuality;

    const RATE: u32 = 48_000;

    fn bypass_timing(offset: usize, frames: usize) -> WindowTiming {
        WindowTiming {
            clock: SourceClock::bypass(RATE),
            placement: PcmPlacement {
                offset,
                loop_frames: 0,
                frames,
                reverse: false,
            },
        }
    }

    /// Fresh directory for one case; the caller removes it.
    fn temp_dir(tag: &str) -> PathBuf {
        oc_test_support::temp_dir("opencompose-clip-media", tag)
    }

    fn clip_with_file(file: &str) -> Project {
        let text = format!(
            "@project \"media path\"\n  tempo: 120\n@audio_clip hit [1:1 - 2:1] | track: tape\n  file: \"{file}\"\n@track tape | instrument: audio/clip\n"
        );
        oc_dsl::parse(&text).unwrap()
    }

    #[test]
    fn a_relative_media_path_resolves_against_the_project_directory() {
        let root = temp_dir("relative");
        std::fs::create_dir_all(root.join("media/samples")).unwrap();
        std::fs::write(root.join("media/samples/hit.wav"), b"wav").unwrap();
        let project = clip_with_file("media/samples/hit.wav");
        let clip = project.audio_clip(0).unwrap();
        assert_eq!(
            media_path(clip, Some(&root)).unwrap(),
            root.join("media/samples/hit.wav")
        );
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn an_absolute_media_path_resolves_without_a_project_directory() {
        let root = temp_dir("absolute");
        let file = root.join("hit.wav");
        std::fs::write(&file, b"wav").unwrap();
        let project = clip_with_file(&file.display().to_string());
        let clip = project.audio_clip(0).unwrap();
        assert_eq!(media_path(clip, None).unwrap(), file);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_missing_media_file_is_refused_with_the_path_it_tried() {
        let root = temp_dir("missing");
        let project = clip_with_file("media/samples/gone.wav");
        let clip = project.audio_clip(0).unwrap();
        let error = media_path(clip, Some(&root)).unwrap_err();
        let tried = root.join("media/samples/gone.wav");
        assert!(error.contains(&tried.display().to_string()), "{error}");
        assert!(error.contains("audio clip 'hit'"), "{error}");
        assert!(error.contains("file not found"), "{error}");
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_relative_media_path_without_a_project_directory_is_refused() {
        let project = clip_with_file("media/samples/hit.wav");
        let clip = project.audio_clip(0).unwrap();
        let error = media_path(clip, None).unwrap_err();
        assert!(error.contains("requires the project directory"), "{error}");
        assert!(error.contains("media/samples/hit.wav"), "{error}");
    }

    #[test]
    fn resampling_preserves_length_and_rms() {
        let source_rate = 44_100;
        let target_rate = 48_000;
        let frames = source_rate as usize / 2;
        let mut samples = Vec::with_capacity(frames * 2);
        for frame in 0..frames {
            let value =
                (2.0 * PI * 440.0 * frame as f64 / f64::from(source_rate)).sin() as f32 * 0.5;
            samples.push(value);
            samples.push(value);
        }
        let output = crate::resample::resample(
            &samples,
            source_rate,
            target_rate,
            ResampleQuality::DEFAULT_RENDER,
        )
        .unwrap();
        assert_eq!(
            output.len() / 2,
            (frames as f64 * f64::from(target_rate) / f64::from(source_rate)).round() as usize
        );
        let rms = |values: &[f32]| {
            let sum: f64 = values.iter().map(|value| f64::from(*value).powi(2)).sum();
            (sum / values.len() as f64).sqrt()
        };
        let before = rms(&samples);
        let after = rms(&output);
        assert!((before - after).abs() < 0.005, "{before} vs {after}");
    }

    #[test]
    fn downsampling_filters_above_nyquist_instead_of_aliasing() {
        let source_rate = 48_000;
        let target_rate = 44_100;
        let frames = source_rate as usize / 2;
        let mut samples = Vec::with_capacity(frames * 2);
        for frame in 0..frames {
            let value = (2.0 * PI * 23_000.0 * frame as f64 / f64::from(source_rate)).sin() as f32;
            samples.push(value);
            samples.push(value);
        }
        let output = crate::resample::resample(
            &samples,
            source_rate,
            target_rate,
            ResampleQuality::DEFAULT_RENDER,
        )
        .unwrap();
        let rms = |values: &[f32]| {
            let sum: f64 = values.iter().map(|value| f64::from(*value).powi(2)).sum();
            (sum / values.len() as f64).sqrt()
        };
        assert!(
            rms(&output) < 0.05,
            "aliased image leaked: {}",
            rms(&output)
        );
    }

    #[test]
    fn multi_channel_downmix_keeps_front_pair() {
        let mut output = Vec::new();
        downmix(
            &mut output,
            &[0.25, 0.5, 0.1, 0.0, 0.2, 0.3],
            Channels::FRONT_LEFT
                | Channels::FRONT_RIGHT
                | Channels::FRONT_CENTRE
                | Channels::LFE1
                | Channels::REAR_LEFT
                | Channels::REAR_RIGHT,
        )
        .unwrap();
        assert_eq!(output.len(), 2);
        assert!((output[0] - (0.25 + 0.070_710_68 + 0.141_421_36)).abs() < 1e-5);
        assert!((output[1] - (0.5 + 0.070_710_68 + 0.212_132_04)).abs() < 1e-5);
    }

    #[test]
    fn absent_polarity_and_crossfade_keep_the_legacy_sum() {
        let text = r#"@project "Legacy"
  tempo: 120
@audio_clip clip [2:1 - 2:2] | track: tape
  file: "clip.wav"
  offset: 10ms
  gain: -3dB
  fade_in: 5ms
  fade_out: 10ms
@track tape | instrument: audio/clip
"#;
        let project = oc_dsl::parse(text).unwrap();
        let clip = project.audio_clip(0).unwrap();
        assert!(!clip.invert);
        assert_eq!(clip.crossfade_seconds, 0.0);

        let (start, length) = range_frames(&project, clip, RATE).unwrap();
        let offset = (clip.offset_seconds * f64::from(RATE)) as usize;
        let frames = length as usize;
        let media: Vec<f32> = (0..(frames + offset) * 2)
            .map(|index| ((index as f32 * 0.017).sin()) * 0.7)
            .collect();
        let mut mixed = vec![0.0_f32; (start as usize + frames) * 2];
        let timing = bypass_timing(offset, frames);
        mix_window(
            (0, &mut mixed),
            &project,
            clip,
            RATE,
            &media,
            offset,
            &timing,
            None,
        )
        .unwrap();

        let gain = 10.0_f32.powf(clip.gain_db as f32 / 20.0);
        let fade_in = (clip.fade_in_seconds * f64::from(RATE)) as usize;
        let fade_out = (clip.fade_out_seconds * f64::from(RATE)) as usize;
        let mut legacy = vec![0.0_f32; mixed.len()];
        for frame in 0..frames {
            let mut envelope = gain;
            if fade_in > 0 && frame < fade_in {
                envelope *= frame as f32 / fade_in as f32;
            }
            if fade_out > 0 && frame + fade_out >= frames {
                envelope *= (frames - frame - 1) as f32 / fade_out as f32;
            }
            let destination = (start as usize + frame) * 2;
            let source = (offset + frame) * 2;
            legacy[destination] += media[source] * envelope;
            legacy[destination + 1] += media[source + 1] * envelope;
        }
        let window_start = start + 31;
        let mut partial = vec![0.0; 100];
        mix_window(
            (window_start, &mut partial),
            &project,
            clip,
            RATE,
            &media,
            offset,
            &timing,
            None,
        )
        .unwrap();
        let first = window_start as usize * 2;
        assert_eq!(partial, legacy[first..first + partial.len()]);
        assert!(
            mixed
                .iter()
                .zip(&legacy)
                .all(|(left, right)| left.to_bits() == right.to_bits())
        );
    }

    /// Constant media turns every output sample into the clip's gain, so the
    /// shape of the envelope is readable straight from the buffer.
    fn render_envelope(envelope: Option<&str>, interpolation: &str) -> Vec<f32> {
        let line = envelope
            .map(|points| format!("  gain_envelope:\n{points}"))
            .unwrap_or_default();
        let text = format!(
            "@project \"Envelope\"\n  tempo: 120\n@audio_clip clip [1:1 - 2:1] | track: tape\n  file: \"clip.wav\"\n{line}{interpolation}@track tape | instrument: audio/clip\n"
        );
        let project = oc_dsl::parse(&text).unwrap();
        let clip = project.audio_clip(0).unwrap();
        let (start, length) = range_frames(&project, clip, RATE).unwrap();
        let frames = length as usize;
        let media = vec![0.5_f32; frames * 2];
        let mut mixed = vec![0.0_f32; (start as usize + frames) * 2];
        let timing = bypass_timing(0, frames);
        mix_window(
            (0, &mut mixed),
            &project,
            clip,
            RATE,
            &media,
            0,
            &timing,
            None,
        )
        .unwrap();
        let begin = start as usize * 2;
        mixed[begin..begin + frames * 2].to_vec()
    }

    #[test]
    fn a_gain_envelope_renders_quieter_in_the_middle_than_at_the_ends() {
        let mixed = render_envelope(Some("    @0s 0dB\n    @1s -6dB\n    @2s 0dB\n"), "");
        let frames = mixed.len() / 2;
        let head = mixed[0];
        let middle = mixed[(frames / 2) * 2];
        let tail = mixed[(frames - 1) * 2];
        assert!((head - 0.5).abs() < 1e-6, "head {head}");
        assert!(middle < head * 0.55, "middle {middle} vs head {head}");
        assert!(middle < tail * 0.55, "middle {middle} vs tail {tail}");
        // -6 dB is half amplitude, so the dip lands near half the clip gain.
        assert!(
            (middle - 0.5 * 10.0_f32.powf(-6.0 / 20.0)).abs() < 1e-3,
            "middle {middle}"
        );
        assert!((tail - 0.5).abs() < 1e-3, "tail {tail}");
    }

    #[test]
    fn linear_amplitude_gain_envelope_renders_a_linear_ramp() {
        let points = Some("    @0s -24.082399653118497dB\n    @2s 0dB\n");
        let linear = render_envelope(points, "  gain_envelope_interpolation: linear_amplitude\n");
        let decibels = render_envelope(points, "");
        let midpoint = linear.len() / 2;
        assert!((linear[0] - 0.03125).abs() < 1e-6);
        assert!((linear[midpoint] - 0.265625).abs() < 1e-6);
        assert!((decibels[midpoint] - 0.125).abs() < 1e-6);
    }

    #[test]
    fn gain_envelope_points_are_original_file_seconds() {
        let text = "@project \"Envelope seconds\"\n  tempo: 120\n@audio_clip clip [1:1 - 3:1] | track: tape\n  file: \"clip.wav\"\n  gain_envelope:\n    @0s 0dB\n    @1s -60dB\n    @4s 0dB\n@track tape | instrument: audio/clip\n";
        let project = oc_dsl::parse(text).unwrap();
        oc_dsl::validate(&project).unwrap();
        let clip = project.audio_clip(0).unwrap();
        let (start, length) = range_frames(&project, clip, RATE).unwrap();
        let frames = length as usize;
        assert_eq!(frames, (RATE as usize) * 4);
        let media = vec![0.5_f32; frames * 2];
        let mut mixed = vec![0.0_f32; (start as usize + frames) * 2];
        let timing = bypass_timing(0, frames);
        mix_window(
            (0, &mut mixed),
            &project,
            clip,
            RATE,
            &media,
            0,
            &timing,
            None,
        )
        .unwrap();
        let begin = start as usize * 2;
        let at = |seconds: f64| {
            let frame = (seconds * f64::from(RATE)).round() as usize;
            mixed[begin + frame.min(frames - 1) * 2]
        };
        assert!(at(0.0).abs() > 0.4, "head {}", at(0.0));
        assert!(
            at(1.0).abs() < 0.002,
            "@1s should attenuate the four-second file at one second, got {}",
            at(1.0)
        );
        assert!(at(4.0).abs() > 0.4, "tail {}", at(4.0));
    }

    fn write_constant_clip_wav(path: &std::path::Path, seconds: f64, rate: u32) {
        let frames = (seconds * f64::from(rate)).round() as usize;
        let mut writer = hound::WavWriter::create(
            path,
            hound::WavSpec {
                channels: 2,
                sample_rate: rate,
                bits_per_sample: 16,
                sample_format: hound::SampleFormat::Int,
            },
        )
        .unwrap();
        for _ in 0..frames {
            writer.write_sample(16_384_i16).unwrap();
            writer.write_sample(16_384_i16).unwrap();
        }
        writer.finalize().unwrap();
    }

    fn render_clip_lane(project: &Project, directory: &std::path::Path) -> Vec<f32> {
        let frames = 8 * RATE as usize;
        let lanes = crate::clip_lane::ClipLanes::load(project, RATE, Some(directory)).unwrap();
        let mut tracks = vec![vec![0.0_f32; frames * 2]];
        lanes.mix_into(0, &mut tracks).unwrap();
        tracks.remove(0)
    }

    fn stretched_envelope_clip(reverse: bool) -> String {
        let reverse = if reverse { "\n  reverse: true" } else { "" };
        format!(
            "@project \"Stretch envelope\"\n  tempo: 120\n@audio_clip clip [1:1 - 9:1] | track: tape\n  file: \"clip.wav\"\n  stretch: 2{reverse}\n  gain_envelope:\n    @0s 0dB\n    @1s -60dB\n    @2s 0dB\n    @4s 0dB\n@track tape | instrument: audio/clip\n"
        )
    }

    fn sample_at_seconds(buffer: &[f32], seconds: f64) -> f32 {
        let frame = (seconds * f64::from(RATE)).round() as usize;
        buffer[frame * 2]
    }

    #[test]
    fn authored_warp_checks_original_extent_even_when_anchors_are_outside_the_crop() {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path();
        let path = root.join("clip.wav");
        write_constant_clip_wav(&path, 3.0, RATE);
        let load = |reverse: bool, anchor: &str| {
            oc_dsl::authored::parse(&format!(
                r#"@project
  tempo: 120
@clip a | sample: "clip.wav", source_range: [1s - 2s], reverse: {reverse}, keep_pitch: false
  warp: {anchor}
@track row
  clip: a [0q - 3q]"#
            ))
            .unwrap()
            .lower()
            .unwrap()
        };
        let refused = |error: &str| {
            assert!(
                error.contains("warp marker exceeds the source length"),
                "{error}"
            )
        };
        for reverse in [false, true] {
            let valid = load(reverse, "2.5s -> 3.75s");
            let duration =
                content_seconds(&valid, valid.audio_clip(0).unwrap(), Some(root)).unwrap();
            assert!((duration - 1.5).abs() < 1.0 / f64::from(RATE));

            let invalid = load(reverse, "4s -> 6s");
            let clip = invalid.audio_clip(0).unwrap();
            refused(&validate(&invalid, Some(root)).unwrap_err());
            refused(&content_seconds(&invalid, clip, Some(root)).unwrap_err());
            let mut mixed = vec![0.0; 2_048];
            refused(&mix_into_track(&mut mixed, &invalid, clip, RATE, Some(root)).unwrap_err());
            assert!(mixed.iter().all(|sample| *sample == 0.0));
            refused(
                &crate::clip_lane::ClipLanes::load(&invalid, RATE, Some(root))
                    .err()
                    .unwrap(),
            );
            #[cfg(feature = "plugin-host")]
            refused(
                &validate_earlier_media(&invalid, clip, RATE, Some(root), Default::default())
                    .unwrap_err(),
            );

            // An uncached ranged WAV sees the original extent without materializing PCM.
            let cache = crate::media_cache::MediaCache::new(None, 32 * 1024 * 1024, 0);
            let error = cache
                .direct_source(&path, RATE, clip, Default::default())
                .err()
                .unwrap();
            refused(&String::from(error));
        }
    }

    #[test]
    fn authored_envelope_stays_on_the_same_source_when_warped_reversed_and_synced() {
        let directory = tempfile::tempdir().unwrap();
        write_constant_clip_wav(&directory.path().join("clip.wav"), 4.0, RATE);
        for reverse in [false, true] {
            let text = format!(
                r#"@project
  tempo: 120
@clip a | sample: "clip.wav", source_range: [1s - 3s], reverse: {reverse}, tempo_follow: true, source_tempo: 180, speed: 1.5, keep_pitch: false
  warp: 2s -> 3s
  gain_envelope:
    @0s 0dB
    @1.9s 0dB
    @2s -60dB
    @2.1s 0dB
@track row
  clip: a [0 - 5]"#
            );
            let project = oc_dsl::authored::parse(&text).unwrap().lower().unwrap();
            let clip = project.audio_clip(0).unwrap();
            // F(1)=1.5, F(2)=3, F(3)=4. Reverse the selected interval only.
            let dip = if reverse { 1.0 } else { 1.5 };
            let live = render_clip_lane(&project, directory.path());
            let mut offline = vec![0.; live.len()];
            mix_into_track(&mut offline, &project, clip, RATE, Some(directory.path())).unwrap();
            assert_eq!(live, offline);
            assert!(sample_at_seconds(&live, dip).abs() < 0.002);
            assert!(sample_at_seconds(&live, 2.5 - dip).abs() > 0.4);
            assert!(sample_at_seconds(&live, 2.45).abs() > 0.4);
            assert_eq!(sample_at_seconds(&live, 2.51), 0.);
        }
    }

    #[test]
    fn authored_tempo_follow_uses_source_tempo_even_on_a_short_repeated_tail() {
        let doc = oc_dsl::authored::parse(
            r#"@project
  tempo: 120
@clip loop | sample: "hit.wav", tempo_follow: true, source_tempo: 90, speed: 1.5
  warp: 0s -> 0s
  warp: 2s -> 1.5s
@track row
  clip: loop [0 - 2], offset: 100ms, loop: 2.5q"#,
        )
        .unwrap();
        let project = doc.lower().unwrap();
        assert_eq!(project.audio_clips().len(), 2);
        for clip in project.audio_clips() {
            assert_eq!(clip.stretch, 0.5);
            assert_eq!(clip.warp_markers.len(), 1);
            assert_eq!(clip.warp_markers[0].target_seconds, 0.75);
            assert!((clip.offset_seconds - 0.1).abs() < 1e-8);
        }
    }

    #[test]
    fn clip_lane_envelope_stretch_maps_output_seconds_to_file_seconds() {
        let directory = tempfile::tempdir().unwrap();
        write_constant_clip_wav(&directory.path().join("clip.wav"), 4.0, RATE);
        let project = oc_dsl::parse(&stretched_envelope_clip(false)).unwrap();
        let buffer = render_clip_lane(&project, directory.path());
        assert!(sample_at_seconds(&buffer, 0.0).abs() > 0.4);
        assert!(
            sample_at_seconds(&buffer, 2.0).abs() < 0.002,
            "file second 1 plays at output second 2"
        );
        assert!(
            sample_at_seconds(&buffer, 4.0).abs() > 0.4,
            "file second 2 plays at output second 4"
        );
        assert!(sample_at_seconds(&buffer, 6.0).abs() > 0.4);
    }

    #[test]
    fn clip_lane_envelope_reverse_maps_the_played_source_frame() {
        let directory = tempfile::tempdir().unwrap();
        write_constant_clip_wav(&directory.path().join("clip.wav"), 4.0, RATE);
        let project = oc_dsl::parse(&stretched_envelope_clip(true)).unwrap();
        let buffer = render_clip_lane(&project, directory.path());
        assert!(sample_at_seconds(&buffer, 2.0).abs() > 0.4);
        assert!(
            sample_at_seconds(&buffer, 6.0).abs() < 0.002,
            "reversed file second 1 plays at output second 6"
        );
        assert!(sample_at_seconds(&buffer, 0.0).abs() > 0.4);
    }

    #[test]
    fn gain_envelope_holds_nearest_point_before_first_and_after_last() {
        let text = "@project \"Hold\"\n  tempo: 120\n@audio_clip clip [1:1 - 3:1] | track: tape\n  file: \"clip.wav\"\n  gain_envelope:\n    @1s -6dB\n    @2s -12dB\n@track tape | instrument: audio/clip\n";
        let project = oc_dsl::parse(text).unwrap();
        oc_dsl::validate(&project).unwrap();
        let clip = project.audio_clip(0).unwrap();
        let (start, length) = range_frames(&project, clip, RATE).unwrap();
        let frames = length as usize;
        assert_eq!(frames, 4 * RATE as usize);
        let media = vec![0.5_f32; frames * 2];
        let mut mixed = vec![0.0_f32; (start as usize + frames) * 2];
        let timing = bypass_timing(0, frames);
        mix_window(
            (0, &mut mixed),
            &project,
            clip,
            RATE,
            &media,
            0,
            &timing,
            None,
        )
        .unwrap();
        let begin = start as usize * 2;
        let at = |seconds: f64| {
            let frame = (seconds * f64::from(RATE)).round() as usize;
            mixed[begin + frame.min(frames - 1) * 2]
        };
        let expected = |db: f32| 0.5 * 10.0_f32.powf(db / 20.0);
        assert!(
            (at(0.5) - expected(-6.0)).abs() < 1e-4,
            "before the first point must hold -6 dB: {}",
            at(0.5)
        );
        assert!(
            (at(3.0) - expected(-12.0)).abs() < 1e-4,
            "after the last point must hold -12 dB: {}",
            at(3.0)
        );
    }

    #[test]
    fn fixed_gain_respects_whole_clip_fades_and_only_reads_a_clock_for_curves() {
        use super::{ClipFades, ClipGainEnvelope};
        let fades = ClipFades {
            fade_in: 7,
            fade_out: 4,
            crossfade: 5,
            ..Default::default()
        };
        let mut points = ClipGainEnvelope::default();
        assert_eq!(points.fixed_gain(-0.3, fades, 100, 7..95), Some(-0.3));
        assert_eq!(points.fixed_gain(-0.3, fades, 100, 6..95), None);
        assert_eq!(points.fixed_gain(-0.3, fades, 100, 7..96), None);
        assert_eq!(points.fixed_gain(-0.3, fades, 8, 6..7), None);
        points.points.push((1.0, -6.0));
        let held = clip_gain(-0.3, fades, 7, 100, &points, || {
            panic!("single point read the clock")
        });
        assert_eq!(held, -0.3 * 10.0_f32.powf(-6.0 / 20.0));
        assert_eq!(points.fixed_gain(-0.3, fades, 100, 7..95), Some(held));
        points.points.push((3.0, 0.0));
        assert_eq!(points.fixed_gain(-0.3, fades, 100, 7..95), None);
        assert_eq!(
            clip_gain(-0.3, fades, 7, 100, &points, || 2.0),
            -0.3 * 10.0_f32.powf(-3.0 / 20.0)
        );
    }

    #[test]
    fn an_empty_gain_envelope_leaves_the_static_gain_alone() {
        let mixed = render_envelope(None, "");
        assert!(
            mixed
                .iter()
                .all(|sample| sample.to_bits() == 0.5_f32.to_bits())
        );
        assert!(
            clip_gain(
                1.0,
                super::ClipFades::default(),
                123,
                1000,
                &Default::default(),
                || panic!("empty envelope read the source clock"),
            )
            .to_bits()
                == 1.0_f32.to_bits(),
            "an empty envelope is unity gain"
        );
    }
}
