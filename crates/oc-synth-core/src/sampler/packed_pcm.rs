//! Block reads for packed PCM in large sampler assets. Hound still owns WAV
//! parsing and container validation, including extensible and projected WAVs.
use super::{DecodeBudget, push_decoded};
use hound::{Sample, SampleFormat, WavReader};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::Path;

/// WavSpec exposes valid bits, but a 24-bit sample can occupy three **or**
/// four bytes. The decoder passes the actual storage width to Sample::read.
struct First {
    value: i32,
    bytes: u16,
}

impl Sample for First {
    fn read<R: Read>(
        reader: &mut R,
        format: SampleFormat,
        bytes: u16,
        bits: u16,
    ) -> hound::Result<Self> {
        Ok(Self {
            value: i32::read(reader, format, bytes, bits)?,
            bytes,
        })
    }

    fn write<W: Write>(self, writer: &mut W, bits: u16) -> hound::Result<()> {
        self.value.write(writer, bits)
    }

    fn write_padded<W: Write>(self, writer: &mut W, bits: u16, width: u16) -> hound::Result<()> {
        self.value.write_padded(writer, bits, width)
    }

    fn as_i16(self) -> i16 {
        self.value.as_i16()
    }
}

/// Fixed-width WAV can prove its length by reading the first sample and
/// checking the last byte. Hound supplies the container width even for
/// extensible WAV. A claimed frame count alone cannot prove a valid tail.
pub(super) fn duration(path: &Path) -> Option<f64> {
    let mut reader = oc_audio::wav::open_reader(path).ok()?;
    let spec = reader.spec();
    let samples = reader.len();
    if spec.sample_rate == 0 || spec.channels == 0 || samples as usize > super::MAX_DECODED_SAMPLES
    {
        return None;
    }
    let frames = reader.duration();
    if samples > 0 {
        let bytes = match spec.sample_format {
            SampleFormat::Float => {
                reader.samples::<f32>().next()?.ok()?;
                4
            }
            SampleFormat::Int => reader.samples::<First>().next()?.ok()?.bytes,
        };
        if samples > 1 {
            let mut raw = reader.into_inner();
            raw.seek(SeekFrom::Current(
                i64::from(samples - 1) * i64::from(bytes) - 1,
            ))
            .ok()?;
            raw.read_exact(&mut [0]).ok()?;
        }
    }
    Some(f64::from(frames) / f64::from(spec.sample_rate))
}

pub(super) fn read_24(
    mut reader: WavReader<impl Read>,
    frames: &mut Vec<f32>,
    path: &Path,
    budget: &mut DecodeBudget<'_>,
) -> Result<(), String> {
    const SCALE: f32 = 1.0 / (1 << 23) as f32;
    let Some(first) = reader.samples::<First>().next() else {
        return Ok(());
    };
    let first = first.map_err(|error| error.to_string())?;
    push_decoded(frames, first.value as f32 * SCALE, path, budget)?;
    if first.bytes != 3 {
        for sample in reader.samples::<i32>() {
            push_decoded(
                frames,
                sample.map_err(|error| error.to_string())? as f32 * SCALE,
                path,
                budget,
            )?;
        }
        return Ok(());
    }
    let mut remaining = reader.len() as usize - 1;
    let mut input = reader.into_inner();
    let mut bytes = [0_u8; 8192 * 3];
    while remaining > 0 {
        let count = remaining.min(bytes.len() / 3);
        let chunk = &mut bytes[..count * 3];
        budget.check(frames.len() + count)?;
        input.read_exact(chunk).map_err(|error| error.to_string())?;
        for triple in chunk.chunks_exact(3) {
            let value = i32::from_le_bytes([0, triple[0], triple[1], triple[2]]) >> 8;
            push_decoded(frames, value as f32 * SCALE, path, budget)?;
        }
        remaining -= count;
    }
    Ok(())
}
