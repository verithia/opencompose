//! Aligned source ranges for desktop replies and both directions of history.
use std::{collections::HashMap, ops::Range};

// One MiB of paired offsets on 64-bit hosts. Keep the desktop reader in sync.
pub(crate) const MAX_TEXT_EDITS: usize = 32_768;
type Span = (Range<usize>, Range<usize>);

fn trim_changed(old: &str, new: &str) -> (Range<usize>, Range<usize>) {
    let shared = old
        .bytes()
        .zip(new.bytes())
        .take_while(|(a, b)| a == b)
        .count();
    let start = old.floor_char_boundary(shared);
    let mut tail = old[start..]
        .bytes()
        .rev()
        .zip(new[start..].bytes().rev())
        .take_while(|(a, b)| a == b)
        .count();
    while !old.is_char_boundary(old.len() - tail) || !new.is_char_boundary(new.len() - tail) {
        tail -= 1;
    }
    (start..old.len() - tail, start..new.len() - tail)
}

fn next_matching_line(text: &str, line: &str) -> Option<usize> {
    const LINE_LOOKAHEAD: usize = 16;
    if line.is_empty() {
        return None;
    }
    let mut offset = 0;
    text.split_inclusive('\n')
        .take(LINE_LOOKAHEAD + 1)
        .map(|next| {
            let start = offset;
            offset += next.len();
            (start, next)
        })
        .skip(1)
        .find_map(|(start, next)| (next == line).then_some(start))
}

struct LineOffsets<'a>(HashMap<&'a str, Vec<usize>>);

impl<'a> LineOffsets<'a> {
    fn index(text: &'a str, start: usize, end: usize) -> Self {
        const MAX_INDEXED_LINES: usize = 65_536;
        let mut lines = HashMap::<_, Vec<_>>::new();
        let mut offset = start;
        for line in text[start..end]
            .split_inclusive('\n')
            .take(MAX_INDEXED_LINES)
        {
            lines.entry(line).or_default().push(offset);
            offset += line.len();
        }
        Self(lines)
    }

    fn skip_to(&self, line: &str, from: usize) -> Option<usize> {
        let matches = self.0.get(line)?;
        matches
            .get(matches.partition_point(|offset| *offset <= from))
            .map(|offset| *offset - from)
    }
}

fn distant_alignment(
    old: &LineOffsets<'_>,
    new: &LineOffsets<'_>,
    from: usize,
    to: usize,
    a: &str,
    b: &str,
) -> (usize, usize) {
    match (old.skip_to(b, from), new.skip_to(a, to)) {
        (Some(removed), Some(added)) if added < removed => (0, added),
        (Some(removed), _) => (removed, 0),
        (None, Some(added)) => (0, added),
        (None, None) => (a.len(), b.len()),
    }
}

/// Aligned UTF-8 byte ranges in both sources. Unlisted spans are identical.
pub(crate) fn source_edits(old: &str, new: &str) -> Vec<Span> {
    let (before, after) = trim_changed(old, new);
    let broad_cost = before.len() + after.len();
    if broad_cost == 0 {
        return Vec::new();
    }
    if broad_cost <= 64 {
        return vec![(before, after)];
    }
    // Match whole lines on both sides even when the shared text ends midline.
    let start = old[..before.start].rfind('\n').map_or(0, |index| index + 1);
    let suffix = &old[before.end..];
    let through_line = suffix.find('\n').map_or(suffix.len(), |index| index + 1);
    let (old_end, new_end) = (before.end + through_line, after.end + through_line);
    let mut changes = Vec::<Span>::new();
    // The start offsets in both documents advance together, including when
    // one side is empty. Include the last position for end insertions.
    let extent = (old_end - start + new_end - start + 1) as u64;
    let bin =
        |(a, b): &Span| (a.start - start + b.start - start) as u64 * MAX_TEXT_EDITS as u64 / extent;
    let mut compact = false;
    let (mut from, mut to) = (start, start);
    let mut offsets = None;
    while from < old_end || to < new_end {
        let left = &old[from..old_end];
        let right = &new[to..new_end];
        let a = left.split_inclusive('\n').next().unwrap_or("");
        let b = right.split_inclusive('\n').next().unwrap_or("");
        let (removed, added) = if a == b {
            from += a.len();
            to += b.len();
            continue;
        } else if let Some(skip) = next_matching_line(left, b) {
            (&left[..skip], "")
        } else if let Some(skip) = next_matching_line(right, a) {
            ("", &right[..skip])
        } else if a.is_empty() || b.is_empty() {
            (left, right)
        } else {
            // A long insertion or move can put the next matching line beyond
            // the local scan. Index once, sharing line text with the input.
            let (old, new) = offsets.get_or_insert_with(|| {
                (
                    LineOffsets::index(old, from, old_end),
                    LineOffsets::index(new, to, new_end),
                )
            });
            let (remove, add) = distant_alignment(old, new, from, to, a, b);
            (&left[..remove], &right[..add])
        };
        let (old_span, new_span) = trim_changed(removed, added);
        let next = (
            from + old_span.start..from + old_span.end,
            to + new_span.start..to + new_span.end,
        );
        // Short gaps cost less than a splice header. At capacity, fold
        // neighbouring changes within each bin once, in place. Start order
        // guarantees at most one output per bin, even for the remaining tail.
        if changes.len() == MAX_TEXT_EDITS && !compact {
            compact = true;
            changes.dedup_by(|right, left| {
                if bin(left) != bin(right) {
                    return false;
                }
                extend(left, right);
                true
            });
        }
        if let Some(last) = changes.last_mut()
            && (next.0.start - last.0.end <= 12 || (compact && bin(last) == bin(&next)))
        {
            extend(last, &next);
        } else {
            changes.push(next);
        }
        from += removed.len();
        to += added.len();
    }
    changes
}

fn extend(left: &mut Span, right: &Span) {
    left.0.end = right.0.end;
    left.1.end = right.1.end;
}
