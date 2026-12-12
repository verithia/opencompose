//! Editor lookups and splicing use the same CRLF and scalar rules as indexing.
use super::*;

impl SourceMap {
    /// Return the nearest valid byte on a split surrogate or invalid column.
    pub(crate) fn byte_at(&self, source: &str, target: Utf16Position) -> Result<usize, usize> {
        let i = self.checkpoints.partition_point(|p| {
            (p.position.line, p.position.character) < (target.line, target.character)
        });
        let checkpoint = &self.checkpoints[i.saturating_sub(1)];
        let mut position = checkpoint.position;
        for (offset, ch) in source[checkpoint.byte..].char_indices() {
            let byte = checkpoint.byte + offset;
            if target == position {
                return Ok(byte);
            }
            advance_position(&mut position, source, byte, ch).map_err(|_| byte)?;
            if position.line > target.line
                || (position.line == target.line && position.character > target.character)
            {
                let inside_crlf = ch == '\n' && source[..byte].ends_with('\r');
                return Err(byte - usize::from(inside_crlf));
            }
        }
        if target == position {
            Ok(source.len())
        } else {
            Err(source.len())
        }
    }

    /// Only for authored maps (no score subjects). Whole lines delimit the
    /// replacement, so sparse scalar intervals always restart at both seams.
    pub(crate) fn replace_lines(
        &self,
        old: ByteSpan,
        replacement: Self,
        new_len: usize,
        limit: usize,
    ) -> Option<Self> {
        debug_assert!(self.entries.is_empty() && self.audio_tracks.is_empty());
        let start = self
            .checkpoints
            .binary_search_by_key(&old.start(), |p| p.byte)
            .ok()?;
        let end = self.checkpoints.partition_point(|p| p.byte <= old.end());
        let count = start + replacement.checkpoints.len() + (self.checkpoints.len() - end);
        if count > limit {
            return None;
        }
        let first_line = self.checkpoints[start].position.line;
        let mut checkpoints = Vec::new();
        checkpoints.try_reserve_exact(count).ok()?;
        checkpoints.extend_from_slice(&self.checkpoints[..start]);
        for mut p in replacement.checkpoints {
            p.byte = p.byte.checked_add(old.start())?;
            p.position.line = p.position.line.checked_add(first_line)?;
            checkpoints.push(p);
        }
        if end < self.checkpoints.len() {
            let after = checkpoints.last()?;
            if self.checkpoints[end - 1].byte != old.end() || after.byte != old.start() + new_len {
                return None;
            }
            let old_line = self.checkpoints[end - 1].position.line;
            let new_line = after.position.line;
            for mut p in self.checkpoints[end..].iter().copied() {
                p.position.line = new_line.checked_add(p.position.line - old_line)?;
                p.byte = old.start() + new_len + (p.byte - old.end());
                checkpoints.push(p);
            }
        }
        Some(Self {
            checkpoints,
            entries: Vec::new(),
            audio_tracks: Vec::new(),
        })
    }
}
