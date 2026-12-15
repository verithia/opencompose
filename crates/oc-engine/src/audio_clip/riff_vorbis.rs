//! Expose a RIFF-contained Vorbis stream without copying its compressed payload.

use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom};

use symphonia::core::io::MediaSource;

// WAVE_FORMAT_OGG_VORBIS_MODE_1 stores an intact Ogg bitstream in the data chunk.
const VORBIS_MODE_1: u16 = 0x674f;
const MAX_CHUNKS: usize = 1024;

pub(super) fn open(mut file: File) -> io::Result<(Box<dyn MediaSource>, bool)> {
    let metadata = file.metadata()?;
    if metadata.is_file()
        && let Some((start, length)) = ogg_payload(&mut file, metadata.len())?
    {
        file.seek(SeekFrom::Start(start))?;
        return Ok((
            Box::new(WaveData {
                file,
                start,
                length,
                position: 0,
            }),
            true,
        ));
    }
    if metadata.is_file() {
        file.rewind()?;
    }
    Ok((Box::new(file), false))
}

fn invalid(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

fn ogg_payload(file: &mut File, file_length: u64) -> io::Result<Option<(u64, u64)>> {
    if file_length < 12 {
        return Ok(None);
    }
    let mut header = [0; 12];
    file.read_exact(&mut header)?;
    if &header[..4] != b"RIFF" || &header[8..] != b"WAVE" {
        return Ok(None);
    }

    let declared_end = 8 + u64::from(u32::from_le_bytes(header[4..8].try_into().unwrap()));
    let readable_end = declared_end.min(file_length);
    let mut offset = 12;
    let mut mode1 = false;
    let mut data = None;
    let mut repeated_data = false;
    for _ in 0..MAX_CHUNKS {
        if offset + 8 > readable_end {
            break;
        }
        file.seek(SeekFrom::Start(offset))?;
        let mut chunk = [0; 8];
        file.read_exact(&mut chunk)?;
        let length = u64::from(u32::from_le_bytes(chunk[4..8].try_into().unwrap()));
        let start = offset + 8;
        let padded_end = start + length + (length & 1);
        if padded_end > readable_end {
            if mode1 {
                return Err(invalid("truncated RIFF Vorbis chunk"));
            }
            return Ok(None);
        }
        match &chunk[..4] {
            b"fmt " if length >= 2 => {
                let mut tag = [0; 2];
                file.read_exact(&mut tag)?;
                if mode1 {
                    return Err(invalid("multiple RIFF Vorbis format chunks"));
                }
                mode1 = u16::from_le_bytes(tag) == VORBIS_MODE_1;
                if !mode1 {
                    return Ok(None);
                }
            }
            b"data" => {
                repeated_data |= data.replace((start, length)).is_some();
            }
            _ => {}
        }
        offset = padded_end;
    }

    if !mode1 {
        return Ok(None);
    }
    if offset != declared_end || repeated_data {
        return Err(invalid("invalid RIFF Vorbis extent or repeated data chunk"));
    }
    let (start, length) = data.ok_or_else(|| invalid("RIFF Vorbis has no data chunk"))?;
    if length < 4 {
        return Err(invalid("RIFF Vorbis data is too short"));
    }
    file.seek(SeekFrom::Start(start))?;
    let mut magic = [0; 4];
    file.read_exact(&mut magic)?;
    if &magic != b"OggS" {
        return Err(invalid("RIFF Vorbis data does not contain an Ogg stream"));
    }
    Ok(Some((start, length)))
}

struct WaveData {
    file: File,
    start: u64,
    length: u64,
    position: u64,
}

impl Read for WaveData {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        let limit = (self.length - self.position).min(buffer.len() as u64) as usize;
        let read = self.file.read(&mut buffer[..limit])?;
        self.position += read as u64;
        Ok(read)
    }
}

impl Seek for WaveData {
    fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
        let target = match pos {
            SeekFrom::Start(position) => Some(position),
            SeekFrom::End(delta) => self.length.checked_add_signed(delta),
            SeekFrom::Current(delta) => self.position.checked_add_signed(delta),
        }
        .filter(|position| *position <= self.length)
        .ok_or_else(|| {
            io::Error::new(io::ErrorKind::InvalidInput, "seek outside RIFF Vorbis data")
        })?;
        self.file.seek(SeekFrom::Start(self.start + target))?;
        self.position = target;
        Ok(target)
    }
}

impl MediaSource for WaveData {
    fn is_seekable(&self) -> bool {
        true
    }

    fn byte_len(&self) -> Option<u64> {
        Some(self.length)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    fn chunk(bytes: &mut Vec<u8>, id: &[u8; 4], contents: &[u8]) {
        bytes.extend_from_slice(id);
        bytes.extend_from_slice(&(contents.len() as u32).to_le_bytes());
        bytes.extend_from_slice(contents);
        if !contents.len().is_multiple_of(2) {
            bytes.push(0);
        }
    }

    fn wave(tag: u16, data: &[u8]) -> Vec<u8> {
        let mut bytes = b"RIFF\0\0\0\0WAVE".to_vec();
        let mut fmt = [0; 26];
        fmt[..2].copy_from_slice(&tag.to_le_bytes());
        fmt[2..4].copy_from_slice(&1_u16.to_le_bytes());
        fmt[4..8].copy_from_slice(&22_050_u32.to_le_bytes());
        fmt[8..12].copy_from_slice(&16_000_u32.to_le_bytes());
        fmt[12..14].copy_from_slice(&1_u16.to_le_bytes());
        fmt[14..16].copy_from_slice(&16_u16.to_le_bytes());
        fmt[16..18].copy_from_slice(&8_u16.to_le_bytes());
        chunk(&mut bytes, b"JUNK", b"x");
        chunk(&mut bytes, b"fmt ", &fmt);
        chunk(&mut bytes, b"data", data);
        chunk(&mut bytes, b"fact", &[10, 20, 30, 40]);
        let length = bytes.len() as u32 - 8;
        bytes[4..8].copy_from_slice(&length.to_le_bytes());
        bytes
    }

    fn source(bytes: &[u8]) -> io::Result<(Box<dyn MediaSource>, bool)> {
        let mut file = tempfile::tempfile().unwrap();
        file.write_all(bytes).unwrap();
        file.rewind().unwrap();
        open(file)
    }

    #[test]
    fn vorbis_view_cannot_read_past_the_checked_riff_data() {
        let (mut view, embedded) = source(&wave(VORBIS_MODE_1, b"OggS1")).unwrap();
        assert!(embedded);
        assert_eq!(view.byte_len(), Some(5));
        assert_eq!(view.seek(SeekFrom::End(-2)).unwrap(), 3);
        assert!(view.seek(SeekFrom::Current(-4)).is_err());
        assert!(view.seek(SeekFrom::Start(6)).is_err());
        let mut tail = Vec::new();
        view.read_to_end(&mut tail).unwrap();
        assert_eq!(tail, b"S1");
    }

    #[test]
    fn malformed_mode1_refuses_to_pass_a_false_or_truncated_stream() {
        assert!(source(&wave(VORBIS_MODE_1, b"none")).is_err());
        let mut malformed = wave(VORBIS_MODE_1, b"OggS");
        malformed.pop();
        assert!(source(&malformed).is_err());
        let (mut other, embedded) = source(&wave(1, b"OggS")).unwrap();
        assert!(!embedded);
        let mut magic = [0; 4];
        other.read_exact(&mut magic).unwrap();
        assert_eq!(&magic, b"RIFF");
    }

    #[test]
    fn wrapped_vorbis_has_the_same_pcm_duration_and_passages_as_plain_ogg() {
        const OGG: &[u8] = include_bytes!("../../tests/fixtures/sf3-tone-22050.ogg");
        let directory = tempfile::tempdir().unwrap();
        let plain = directory.path().join("plain.ogg");
        let wrapped = directory.path().join("wrapped.wav");
        std::fs::write(&plain, OGG).unwrap();
        std::fs::write(&wrapped, wave(VORBIS_MODE_1, OGG)).unwrap();

        let plain_pcm = crate::audio_clip::decode(&plain).unwrap();
        let wrapped_pcm = crate::audio_clip::decode(&wrapped).unwrap();
        assert_eq!(wrapped_pcm.sample_rate, plain_pcm.sample_rate);
        assert_eq!(wrapped_pcm.samples, plain_pcm.samples);
        let duration = crate::audio_clip::probe_seconds(&wrapped).unwrap();
        assert_eq!(Some(duration), crate::audio_clip::probe_seconds(&plain));
        let window = crate::audio_clip::decode_passage(&wrapped, 0.01, 0.03).unwrap();
        let frame_end = window.first_frame + window.requested_frames;
        assert_eq!(
            &*window.audio.samples,
            &plain_pcm.samples[2 * window.first_frame..2 * frame_end],
        );
    }
}
