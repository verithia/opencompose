//! Bounded AIFF input for the sampler's shared decode budget.

use super::{
    DecodeBudget, DecodeChannelPolicy, DecodedSample, MAX_DECODED_SAMPLES, finish_decoded,
    push_decoded, reserve_decoded, sample_bound_error, validate_decode_channels,
};
use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom};
use std::path::Path;
use symphonia::core::audio::{SampleBuffer, SignalSpec};
use symphonia::core::codecs::DecoderOptions;
use symphonia::core::formats::{FormatOptions, FormatReader};
use symphonia::core::io::{MediaSource, MediaSourceStream};
use symphonia::default::formats::AiffReader;

/// Bound metadata scanning before handing the verified stream to the decoder.
const MAX_HEADER_BYTES: u64 = 4 * 1024 * 1024;
const MAX_HEADER_CHUNKS: usize = 4096;
const MAX_CHANNELS: usize = 32;
const SSND_HEADER_BYTES: u64 = 8;
const MAX_DECODER_HEADER: usize = 60;

struct Geometry {
    channels: usize,
    frames: usize,
    sound_start: u64,
    pcm_bytes: u64,
    header: [u8; MAX_DECODER_HEADER],
    header_len: usize,
}

fn invalid() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "invalid AIFF chunk geometry")
}

fn read_u32(bytes: &[u8]) -> u64 {
    u64::from(u32::from_be_bytes(
        bytes.try_into().expect("four header bytes"),
    ))
}

fn geometry(file: &mut File, budget: &mut DecodeBudget<'_>) -> io::Result<Geometry> {
    let mut header = [0; 12];
    file.read_exact(&mut header)?;
    if &header[..4] != b"FORM" || !matches!(&header[8..], b"AIFF" | b"AIFC") {
        return Err(invalid());
    }
    let compressed = &header[8..] == b"AIFC";
    let end = read_u32(&header[4..8]) + 8;
    if end > file.metadata()?.len() {
        return Err(invalid());
    }
    let mut pos = 12;
    let mut common = None;
    for _ in 0..MAX_HEADER_CHUNKS {
        if pos + 8 > end || pos > MAX_HEADER_BYTES {
            break;
        }
        budget.check(0).map_err(io::Error::other)?;
        file.seek(SeekFrom::Start(pos))?;
        let mut chunk = [0; 8];
        file.read_exact(&mut chunk)?;
        let size = read_u32(&chunk[4..]);
        let next = pos + 8 + size;
        if next > end {
            return Err(invalid());
        }
        match &chunk[..4] {
            b"COMM" if common.is_none() => {
                let fixed = if compressed { 23 } else { 18 };
                if size < fixed as u64 {
                    return Err(invalid());
                }
                let mut comm = [0; 23];
                file.read_exact(&mut comm[..fixed])?;
                let channels = usize::from(u16::from_be_bytes([comm[0], comm[1]]));
                let bits = u16::from_be_bytes([comm[6], comm[7]]);
                if !(1..=MAX_CHANNELS).contains(&channels) || !matches!(bits, 8 | 16 | 24 | 32 | 64)
                {
                    return Err(invalid());
                }
                if compressed {
                    let name_len = u64::from(comm[22]);
                    if name_len == 255 || size != 23 + name_len + (name_len + 1) % 2 {
                        return Err(invalid());
                    }
                }
                let sample_bytes = if compressed
                    && matches!(&comm[18..22], b"alaw" | b"ALAW" | b"ulaw" | b"ULAW")
                {
                    1
                } else {
                    u64::from(bits / 8)
                };
                common = Some((channels, read_u32(&comm[2..6]), sample_bytes, comm));
            }
            b"COMM" => return Err(invalid()),
            b"SSND" => {
                let (channels, frames, sample_bytes, common_bytes) = common.ok_or_else(invalid)?;
                if frames == 0
                    || size != SSND_HEADER_BYTES + frames * channels as u64 * sample_bytes
                {
                    return Err(invalid());
                }
                let mut sound = [0; 8];
                file.read_exact(&mut sound)?;
                if sound != [0; 8] {
                    return Err(invalid());
                }
                // Freeze only the fields the decoder needs. Unrelated chunks
                // and the AIFC compression name never need a second file read.
                let common_len = if compressed { 24 } else { 18 };
                let header_len = 12 + 8 + common_len + 16;
                let pcm_bytes = size - SSND_HEADER_BYTES;
                let form_len =
                    u32::try_from(header_len as u64 - 8 + pcm_bytes).map_err(|_| invalid())?;
                let mut checked = [0; MAX_DECODER_HEADER];
                checked[..4].copy_from_slice(b"FORM");
                checked[4..8].copy_from_slice(&form_len.to_be_bytes());
                checked[8..12].copy_from_slice(&header[8..12]);
                checked[12..16].copy_from_slice(b"COMM");
                checked[16..20].copy_from_slice(&(common_len as u32).to_be_bytes());
                let fields = if compressed { 22 } else { 18 };
                checked[20..20 + fields].copy_from_slice(&common_bytes[..fields]);
                let sound = 20 + common_len;
                checked[sound..sound + 4].copy_from_slice(b"SSND");
                checked[sound + 4..sound + 8].copy_from_slice(&(size as u32).to_be_bytes());
                return Ok(Geometry {
                    channels,
                    frames: frames as usize,
                    sound_start: pos + 16,
                    pcm_bytes,
                    header: checked,
                    header_len,
                });
            }
            _ => {}
        }
        pos = next + size % 2;
    }
    Err(invalid())
}

/// Symphonia 0.5.5 counts the SSND subheader as audio data. Supply a bounded
/// guard past the verified payload so its last PCM packet can be decoded. The
/// sampler retains exactly the declared PCM frames and never reads later chunks.
struct SoundSource {
    file: File,
    header: [u8; MAX_DECODER_HEADER],
    header_len: usize,
    sound_end: u64,
    position: u64,
}

impl Read for SoundSource {
    fn read(&mut self, output: &mut [u8]) -> io::Result<usize> {
        if output.is_empty() {
            return Ok(0);
        }
        let count = if self.position < self.header_len as u64 {
            let start = self.position as usize;
            let read = output.len().min(self.header_len - start);
            output[..read].copy_from_slice(&self.header[start..start + read]);
            read
        } else if self.position < self.sound_end {
            let requested = output.len().min((self.sound_end - self.position) as usize);
            let read = self.file.read(&mut output[..requested])?;
            if read == 0 {
                return Err(io::ErrorKind::UnexpectedEof.into());
            }
            read
        } else {
            let guard = self.sound_end + SSND_HEADER_BYTES - self.position;
            let read = output.len().min(guard as usize);
            output[..read].fill(0);
            read
        };
        self.position += count as u64;
        Ok(count)
    }
}

impl Seek for SoundSource {
    fn seek(&mut self, _: SeekFrom) -> io::Result<u64> {
        Err(io::ErrorKind::Unsupported.into())
    }
}

impl MediaSource for SoundSource {
    fn is_seekable(&self) -> bool {
        false
    }

    fn byte_len(&self) -> Option<u64> {
        Some(self.sound_end + SSND_HEADER_BYTES)
    }
}

pub(super) fn decode(
    mut file: File,
    path: &Path,
    policy: DecodeChannelPolicy,
    budget: &mut DecodeBudget<'_>,
) -> Result<DecodedSample, String> {
    let describe = |error: &dyn std::fmt::Display| {
        format!("could not decode AIFF '{}': {error}", path.display())
    };
    let Geometry {
        channels,
        frames,
        sound_start,
        pcm_bytes,
        header,
        header_len,
    } = geometry(&mut file, budget).map_err(|error| describe(&error))?;
    validate_decode_channels(channels, policy)?;
    budget.apply_frame_limit(channels);
    let sample_count = frames
        .checked_mul(channels)
        .ok_or_else(|| sample_bound_error(path))?;
    let limit = budget.prefix_length(sample_count);
    budget.check(limit)?;
    if limit > MAX_DECODED_SAMPLES {
        return Err(sample_bound_error(path));
    }

    file.seek(SeekFrom::Start(sound_start))
        .map_err(|error| describe(&error))?;
    let source = SoundSource {
        file,
        header,
        header_len,
        sound_end: header_len as u64 + pcm_bytes,
        position: 0,
    };
    let stream = MediaSourceStream::new(Box::new(source), Default::default());
    let mut reader =
        AiffReader::try_new(stream, &FormatOptions::default()).map_err(|error| describe(&error))?;
    let params = &reader
        .default_track()
        .ok_or_else(|| describe(&"missing audio track"))?
        .codec_params;
    let rate = params
        .sample_rate
        .filter(|rate| *rate > 0)
        .ok_or_else(|| describe(&"missing sample rate"))?;
    let channel_mask = params
        .channels
        .filter(|spec| spec.count() == channels)
        .ok_or_else(|| describe(&"inconsistent channel count"))?;
    let packet_frames = params
        .max_frames_per_packet
        .filter(|frames| (1..=2048).contains(frames))
        .ok_or_else(|| describe(&"unsupported PCM packet size"))?;
    let spec = SignalSpec::new(rate, channel_mask);
    let mut interleaved = SampleBuffer::<f32>::new(packet_frames, spec);
    let mut decoder = symphonia::default::get_codecs()
        .make(params, &DecoderOptions::default())
        .map_err(|error| describe(&error))?;
    let mut samples = Vec::new();
    reserve_decoded(&mut samples, limit, path)?;
    while samples.len() < limit {
        budget.check(samples.len())?;
        let packet = reader.next_packet().map_err(|error| describe(&error))?;
        let audio = decoder.decode(&packet).map_err(|error| describe(&error))?;
        if audio.spec() != &spec || audio.frames() as u64 > packet_frames {
            return Err(describe(&"inconsistent PCM packet"));
        }
        interleaved.copy_interleaved_ref(audio);
        if interleaved.samples().is_empty() {
            return Err(describe(&"empty PCM packet"));
        }
        for &sample in interleaved.samples().iter().take(limit - samples.len()) {
            if !sample.is_finite() {
                return Err(describe(&"nonfinite PCM sample"));
            }
            push_decoded(&mut samples, sample, path, budget)?;
        }
    }
    finish_decoded(samples, channels, rate, path, budget)
}
