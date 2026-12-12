//! Convert the protocol's UTF-16 columns before indexing UTF-8 source.

use tower_lsp::lsp_types::Position;

/// Return a zero-based line without its line ending.
pub fn line_at(source: &str, line: u32) -> Option<&str> {
    let mut tail = source;
    for _ in 0..line {
        let end = tail.find(['\r', '\n'])?;
        let rest = &tail[end..];
        tail = rest.strip_prefix("\r\n").unwrap_or(&rest[1..]);
    }
    Some(tail.split(['\r', '\n']).next().unwrap_or_default())
}

/// Out-of-line columns clamp to the end; a split surrogate has no byte boundary.
pub fn byte_column(line: &str, character: u32) -> Option<usize> {
    let mut units = 0;
    for (byte, ch) in line.char_indices() {
        if units == character {
            return Some(byte);
        }
        units += ch.len_utf16() as u32;
        if units > character {
            return None;
        }
    }
    Some(line.len())
}

/// Parser failures carry a byte span even when no source tree was built.
pub fn location(source: &str, offset: usize) -> Option<Position> {
    let prefix = source.get(..offset)?;
    let mut line = 0;
    let mut start = 0;
    for (byte, separator) in prefix.match_indices(['\r', '\n']) {
        if separator == "\r" && source.as_bytes().get(byte + 1) == Some(&b'\n') {
            continue;
        }
        line += 1;
        start = byte + 1;
    }
    let tail = &prefix[start..];
    Some(Position::new(
        line,
        tail.trim_end_matches('\r').encode_utf16().count() as u32,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn utf16_columns_respect_surrogates_and_line_endings() {
        let line = "中😀tempo";
        assert_eq!(byte_column(line, 1), Some(3));
        assert_eq!(byte_column(line, 2), None);
        assert_eq!(byte_column(line, 3), Some(7));
        assert_eq!(byte_column(line, u32::MAX), Some(line.len()));
        assert_eq!(line_at("中\r\n", 0), Some("中"));
        assert_eq!(line_at("中\r\n", 1), Some(""));
        assert_eq!(line_at("中\r\n", u32::MAX), None);
        assert_eq!(location(line, "中😀".len()), Some(Position::new(0, 3)));
        assert_eq!(location(line, 1), None);
    }
}
