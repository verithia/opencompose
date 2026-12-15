//! Admit fixed-layout PCM RIFF by its complete encoded extent, then delegate
//! sample conversion and seeks to the ordinary WAV window reader.

use super::{BlockVisitor, File, Mutex, Path, Read, Seek};
use oc_audio::bounded_file::{FileStamp, open_regular_no_follow};
use std::io::{BufReader, ErrorKind};

const PCM_SUBFORMAT: [u8; 16] = [
    1, 0, 0, 0, 0, 0, 0x10, 0, 0x80, 0, 0, 0xaa, 0, 0x38, 0x9b, 0x71,
];
const READ_FRAMES: usize = 2_048;

pub(crate) struct RangedWav {
    handle: File,
    stamp: FileStamp,
    reader: Mutex<hound::WavReader<BufReader<File>>>,
    rate: u32,
    frames: usize,
}

impl RangedWav {
    /// A different layout belongs to the codec decoder. A truncated payload
    /// with a recognized layout is an error even if the requested range fits.
    pub(crate) fn open(path: &Path, stamp: FileStamp) -> Result<Option<Self>, String> {
        let handle = open_regular_no_follow(path)
            .map_err(|error| crate::audio_clip::source_io("open", path, error))?;
        verify(&handle, stamp)?;
        let mut input = BufReader::new(handle.try_clone().map_err(|error| error.to_string())?);
        let mut header = [0; 36];
        if let Err(error) = input.read_exact(&mut header) {
            return if error.kind() == ErrorKind::UnexpectedEof {
                Ok(None)
            } else {
                Err(error.to_string())
            };
        }
        if &header[..4] != b"RIFF" || &header[8..16] != b"WAVEfmt " {
            return Ok(None);
        }
        let riff_end = 8 + u64::from(word(&header[4..8]));
        let format_len = word(&header[16..20]);
        let tag = half(&header[20..22]);
        let channels = half(&header[22..24]);
        let rate = word(&header[24..28]);
        let alignment = half(&header[32..34]);
        let bits = half(&header[34..36]);
        if !matches!(channels, 1 | 2) || !matches!(bits, 16 | 24) {
            return Ok(None);
        }
        match (tag, format_len) {
            (1, 16) => {}
            (0xfffe, 40) => {
                let mut extension = [0; 24];
                input
                    .read_exact(&mut extension)
                    .map_err(|error| error.to_string())?;
                let mask = word(&extension[4..8]);
                if half(&extension[..2]) != 22
                    || half(&extension[2..4]) != bits
                    || !matches!((channels, mask), (1, 1 | 4) | (2, 3))
                    || extension[8..] != PCM_SUBFORMAT
                {
                    return Ok(None);
                }
            }
            _ => return Ok(None),
        }
        let mut data = [0; 8];
        input
            .read_exact(&mut data)
            .map_err(|error| error.to_string())?;
        if &data[..4] != b"data" {
            return Ok(None);
        }
        let data_bytes = u64::from(word(&data[4..]));
        let data_end = 28 + u64::from(format_len) + data_bytes;
        if data_end > stamp.length {
            return Err("Truncated WAV data".into());
        }
        // A stale RIFF length can describe a trailing metadata chunk. If
        // the PCM payload is intact, let the codec inspect that container.
        if data_end + data_bytes % 2 != riff_end || riff_end != stamp.length {
            return Ok(None);
        }
        let stride = u64::from(alignment);
        if alignment != channels * (bits / 8)
            || rate == 0
            || data_bytes == 0
            || !data_bytes.is_multiple_of(stride)
        {
            return Err("Invalid packed WAV format or frame extent".into());
        }
        // The packet decoder accepts an inconsistent average byte rate.
        // Hound requires the redundant field to match the packed frame rate.
        if rate.checked_mul(u32::from(alignment)) != Some(word(&header[28..32])) {
            return Ok(None);
        }
        let frames = data_bytes / stride;
        let limit = crate::audio_clip::MAX_CLIP_SECONDS;
        if frames > u64::from(rate) * limit {
            return Err(format!("clip exceeds the {limit}s decode bound"));
        }
        input.rewind().map_err(|error| error.to_string())?;
        let reader = hound::WavReader::new(input).map_err(|error| error.to_string())?;
        if u64::from(reader.duration()) != frames {
            return Err("Inconsistent packed WAV frame extent".into());
        }
        verify(&handle, stamp)?;
        Ok(Some(Self {
            handle,
            stamp,
            reader: Mutex::new(reader),
            rate,
            frames: frames as usize,
        }))
    }

    pub(crate) fn rate(&self) -> u32 {
        self.rate
    }

    pub(crate) fn frames(&self) -> usize {
        self.frames
    }

    pub(super) fn visit(
        &self,
        source: usize,
        frames: usize,
        visit: &mut BlockVisitor<'_>,
    ) -> Result<(), String> {
        if frames > self.frames.saturating_sub(source) {
            return Err("Read past the end of WAV PCM".into());
        }
        let mut reader = self.reader.lock().map_err(|_| "WAV reader lock failed")?;
        verify(&self.handle, self.stamp)?;
        for offset in (0..frames).step_by(READ_FRAMES) {
            let start = source + offset;
            let count = (frames - offset).min(READ_FRAMES);
            let samples = crate::wav::read_stereo_window(&mut reader, start..start + count)?;
            visit(offset, &samples)?;
        }
        verify(&self.handle, self.stamp)?;
        if let Some(counter) = oc_diag::perf_counter("media.direct.wav_frames") {
            counter.add(frames as u64);
        }
        #[cfg(test)]
        READS.with(|reads| reads.set(reads.get() + frames));
        Ok(())
    }
}

fn verify(handle: &File, expected: FileStamp) -> Result<(), String> {
    let current = FileStamp::read(handle).map_err(|error| error.to_string())?;
    if current != expected {
        return Err("Source audio changed while it was being prepared".into());
    }
    Ok(())
}

fn word(bytes: &[u8]) -> u32 {
    u32::from_le_bytes(bytes.try_into().unwrap())
}

fn half(bytes: &[u8]) -> u16 {
    u16::from_le_bytes(bytes.try_into().unwrap())
}

#[cfg(test)]
thread_local! {
    pub(crate) static READS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}
