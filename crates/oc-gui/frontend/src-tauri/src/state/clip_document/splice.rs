//! Byte replacements selected by the typed editor. Keep disjoint ranges
//! for history and IPC, but hand the reader a single splice within its owner.
use super::{MAX_TEXT_EDITS, SourceLimits};
use crate::state::SourceEdit;
use std::ops::Range;

#[derive(Debug)]
pub(crate) struct SourcePatch {
    pub(super) old: Range<usize>,
    pub(super) replacement: String,
    pub(super) ranges: Vec<SourceEdit>,
}

impl SourcePatch {
    pub(crate) fn new(source: &str, mut changes: Vec<(Range<usize>, String)>) -> Option<Self> {
        changes.sort_by_key(|(span, _)| span.start);
        let start = changes.first()?.0.start;
        let end = changes.last()?.0.end;
        let mut cursor = start;
        let mut replacement = String::new();
        let mut ranges = Vec::new();
        let budget = SourceLimits::default()
            .max_source_bytes()
            .checked_sub(source.len().checked_sub(end.checked_sub(start)?)?)?;
        for (span, value) in changes {
            let gap = source.get(cursor..span.start)?;
            let old = source.get(span.clone())?;
            if replacement
                .len()
                .checked_add(gap.len())?
                .checked_add(value.len())?
                > budget
            {
                return None;
            }
            replacement.push_str(gap);
            let at = start + replacement.len();
            replacement.push_str(&value);
            cursor = span.end;
            if value != old && ranges.len() <= MAX_TEXT_EDITS {
                ranges.push((span, at..at + value.len()));
            }
        }
        if ranges.len() > MAX_TEXT_EDITS {
            // Reuse the bounded large-change compactor on this owner alone.
            ranges = super::source_edits(source.get(start..end)?, &replacement)
                .into_iter()
                .map(|(a, b)| {
                    (
                        a.start + start..a.end + start,
                        b.start + start..b.end + start,
                    )
                })
                .collect();
        }
        Some(Self {
            old: start..end,
            replacement,
            ranges,
        })
    }

    /// The cold path has no matching indexed reader.
    pub(crate) fn render(&self, source: &str) -> String {
        let mut out = String::with_capacity(source.len() - self.old.len() + self.replacement.len());
        out.push_str(&source[..self.old.start]);
        out.push_str(&self.replacement);
        out.push_str(&source[self.old.end..]);
        out
    }
}

#[test]
fn authored_splices_keep_token_ranges_in_both_coordinates() {
    let text = "🎵abcde";
    let patch = SourcePatch::new(text, vec![(7..9, "".into()), (4..5, "αβ".into())]).unwrap();
    assert_eq!(patch.render(text), "🎵αβbc");
    assert_eq!(patch.ranges, [(4..5, 4..8), (7..9, 10..10)]);
    assert!(SourcePatch::new(text, vec![(3..5, "".into())]).is_none());
    assert!(SourcePatch::new(text, vec![(4..6, "".into()), (5..7, "".into())]).is_none());
}
