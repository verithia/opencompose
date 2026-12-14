//! Block reads for packed PCM in large sampler assets. Hound still owns WAV
//! parsing and container validation, including extensible and projected WAVs.
use super::{DecodeBudget, push_decoded};
use hound::{Sample, SampleFormat, WavReader};
use std::io::{Read, Write};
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
