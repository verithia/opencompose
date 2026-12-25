//! Strip metadata before the eager decoder probes an untrusted container.

const MAX_CHUNKS: usize = 1024;

pub(super) fn wav(mut bytes: Vec<u8>) -> Option<Vec<u8>> {
    const HEADER_BYTES: usize = 12;
    if bytes.get(..4)? != b"RIFF" || bytes.get(8..HEADER_BYTES)? != b"WAVE" {
        return None;
    }
    let end = 8usize.checked_add(read_wav_size(bytes.get(4..8)?)?)?;
    if !(HEADER_BYTES..=bytes.len()).contains(&end) {
        return None;
    }

    let mut read = HEADER_BYTES;
    let mut write = HEADER_BYTES;
    let mut block_align = None;
    for _ in 0..MAX_CHUNKS {
        let header_end = read.checked_add(8)?;
        let header = bytes.get(read..header_end)?;
        let size = read_wav_size(&header[4..])?;
        let payload_end = header_end.checked_add(size)?;
        if payload_end > end {
            return None;
        }
        // Some writers omit padding after an odd final data chunk.
        let next = if &header[..4] == b"data" && payload_end == end {
            end
        } else {
            payload_end.checked_add(size % 2)?
        };
        if next > end {
            return None;
        }
        match &header[..4] {
            b"fmt " if block_align.is_none() && (16..=64).contains(&size) => {
                block_align = Some(wav_block_align(&bytes[header_end..payload_end])?);
                bytes.copy_within(read..next, write);
                write += next - read;
            }
            b"fmt " => return None,
            b"data" => {
                if size == 0 || !size.is_multiple_of(block_align?) {
                    return None;
                }
                // The decoder uses the first data chunk. Keep its payload
                // byte-for-byte and bound the RIFF size to the retained chunks.
                bytes.copy_within(read..next, write);
                write += next - read;
                bytes.truncate(write);
                let riff_size = u32::try_from(write - 8).ok()?.to_le_bytes();
                bytes[4..8].copy_from_slice(&riff_size);
                return Some(bytes);
            }
            _ => {}
        }
        read = next;
    }
    None
}

fn wav_block_align(format: &[u8]) -> Option<usize> {
    let field = |start| {
        Some(u16::from_le_bytes(
            format.get(start..start + 2)?.try_into().ok()?,
        ))
    };
    let encoding = field(0)?;
    let channels = field(2)?;
    let block_align = field(12)?;
    let bits = field(14)?;
    let supported = match encoding {
        1 => matches!(bits, 8 | 16 | 24 | 32),
        3 => matches!(bits, 32 | 64),
        0xfffe => format.len() >= 40 && matches!(bits, 8 | 16 | 24 | 32 | 64),
        _ => false,
    };
    (supported && matches!(channels, 1 | 2) && block_align == channels * (bits / 8))
        .then_some(usize::from(block_align))
}

fn read_wav_size(bytes: &[u8]) -> Option<usize> {
    usize::try_from(u32::from_le_bytes(bytes.try_into().ok()?)).ok()
}

pub(super) fn flac(mut bytes: Vec<u8>) -> Option<Vec<u8>> {
    const HEADER_BYTES: usize = 4;
    const STREAM_INFO_END: usize = HEADER_BYTES + 4 + 34;
    if bytes.get(..HEADER_BYTES)? != b"fLaC" {
        return None;
    }

    let mut read = HEADER_BYTES;
    for _ in 0..MAX_CHUNKS {
        let header_end = read.checked_add(4)?;
        let header = bytes.get(read..header_end)?;
        let last = header[0] & 0x80 != 0;
        let kind = header[0] & 0x7f;
        let size = u32::from_be_bytes([0, header[1], header[2], header[3]]) as usize;
        let next = header_end.checked_add(size)?;
        if next > bytes.len() {
            return None;
        }
        if read == HEADER_BYTES {
            if kind != 0 || next != STREAM_INFO_END {
                return None;
            }
        } else if matches!(kind, 0 | 127) {
            return None;
        }
        if last {
            if next == bytes.len() {
                return None;
            }
            // Only STREAMINFO is required to decode native FLAC frames.
            bytes[HEADER_BYTES] = 0x80;
            bytes.copy_within(next.., STREAM_INFO_END);
            bytes.truncate(STREAM_INFO_END + (bytes.len() - next));
            return Some(bytes);
        }
        read = next;
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn wave(chunks: &[u8]) -> Vec<u8> {
        let mut bytes = b"RIFF\0\0\0\0WAVE".to_vec();
        bytes.extend_from_slice(chunks);
        let riff_size = (bytes.len() as u32 - 8).to_le_bytes();
        bytes[4..8].copy_from_slice(&riff_size);
        bytes
    }

    #[test]
    fn wav_ignores_bounded_metadata_and_rejects_chunks_past_the_container() {
        let pcm =
            b"fmt \x10\0\0\0\x01\0\x01\0\x40\x1f\0\0\x80\x3e\0\0\x02\0\x10\0data\x02\0\0\0\x01\0";
        let mut chunks = b"JUNK\x02\0\0\0\x01\x02".to_vec();
        chunks.extend_from_slice(pcm);
        assert_eq!(wav(wave(&chunks)), Some(wave(pcm)));

        let mut truncated = wave(&chunks);
        truncated[16..20].copy_from_slice(&20u32.to_le_bytes());
        assert_eq!(wav(truncated), None);

        let mut truncated = wave(pcm);
        truncated[40..44].copy_from_slice(&4u32.to_le_bytes());
        assert_eq!(wav(truncated), None);

        let mut unsupported = wave(pcm);
        unsupported[20] = 2;
        assert_eq!(wav(unsupported), None);
    }

    #[test]
    fn flac_keeps_streaminfo_and_frames_and_checks_every_metadata_extent() {
        let mut source = b"fLaC\0\0\0\x22".to_vec();
        source.extend_from_slice(&[0; 34]);
        source.extend_from_slice(b"\x86\0\0\x02\x01\x02\xff\xf8");
        let mut expected = source[..42].to_vec();
        expected[4] = 0x80;
        expected.extend_from_slice(b"\xff\xf8");
        assert_eq!(flac(source.clone()), Some(expected));

        source[45] = 8;
        assert_eq!(flac(source), None);
    }
}
