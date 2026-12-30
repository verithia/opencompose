//! Byte replacements selected by the typed editor. Keep disjoint ranges
//! for history and IPC, but hand the reader a single splice within its owner.
use super::{Issue, MAX_TEXT_EDITS, SourceLimits};
use crate::state::SourceEdit;
use oc_dsl::{
    authored::{Document, Line, OwnedEditSession, SourceTree, scan_source},
    source_map::ByteSpan,
};
use std::ops::Range;

mod declarations;
pub(crate) use declarations::arrangement_patches;
pub(crate) use declarations::{
    MixOwner, append_copy, append_definitions, append_placement, appended_placement_patches,
    bus_mute_patch, copy_control_targets, copy_definition, declaration_range, header_updates,
    insert_track, isolate, isolation_patches, labels, mix_patch, mix_property, partition,
    remove_bus, remove_preset, track_metadata,
};
pub(super) use declarations::{
    edit_local_placement, grow_placement, make_unique, move_local_placement, move_placement,
    trim_placement,
};

fn source_limit() -> Issue {
    Issue::refusal("authored.limit", "source limit exceeded")
}

fn bounded_len(retained: usize, inserted: usize) -> Result<usize, Issue> {
    retained
        .checked_add(inserted)
        .filter(|&len| len <= SourceLimits::default().max_source_bytes())
        .ok_or_else(source_limit)
}

fn normalize(source: &str, changes: &mut [(Range<usize>, String)]) -> Result<usize, Issue> {
    // Several inserts can share an anchor. Keep their requested order.
    changes.sort_by_key(|(span, _)| span.start);
    let mut cursor = 0;
    let mut retained = source.len();
    let mut inserted = 0usize;
    for (span, text) in changes {
        if span.start < cursor || ByteSpan::checked(source, span.start, span.end).is_err() {
            return Err(missing_source_owner());
        }
        cursor = span.end;
        retained -= span.len();
        inserted = inserted.checked_add(text.len()).ok_or_else(source_limit)?;
    }
    bounded_len(retained, inserted)
}

/// Render edits to a complete source, copying each retained span once.
pub(crate) fn render_splices(
    source: &str,
    changes: Vec<(Range<usize>, String)>,
) -> Result<String, Issue> {
    render_splices_at(source, changes, |_, _| {})
}

// Report actual offsets after normalization so callers never have to
// reproduce the ordering of inserts, removals and length-changing edits.
pub(crate) fn render_splices_at(
    source: &str,
    mut changes: Vec<(Range<usize>, String)>,
    placed: impl FnMut(&Range<usize>, usize),
) -> Result<String, Issue> {
    let len = normalize(source, &mut changes)?;
    Ok(render_normalized(source, changes, len, placed))
}

fn render_normalized(
    source: &str,
    changes: Vec<(Range<usize>, String)>,
    len: usize,
    mut placed: impl FnMut(&Range<usize>, usize),
) -> String {
    let mut out = String::with_capacity(len);
    let mut cursor = 0;
    for (span, text) in changes {
        out.push_str(&source[cursor..span.start]);
        placed(&span, out.len());
        out.push_str(&text);
        cursor = span.end;
    }
    out.push_str(&source[cursor..]);
    out
}

pub(crate) enum BatchReadback {
    Indexed(OwnedEditSession),
    Text(String),
}

/// Return the exact ranges consumed and produced by the normalized splices.
pub(crate) fn batch_readback_with_ranges(
    source: &str,
    reader: Option<&OwnedEditSession>,
    mut changes: Vec<(Range<usize>, String)>,
    mut placed: impl FnMut(&Range<usize>, usize),
) -> Result<(BatchReadback, Vec<SourceEdit>), Issue> {
    let len = normalize(source, &mut changes)?;
    let mut ranges = Vec::new();
    let mut old = 0;
    let mut new = 0;
    for (range, text) in &changes {
        new += range.start - old;
        placed(range, new);
        if source[range.clone()] != *text && changes.len() <= MAX_TEXT_EDITS {
            ranges.push((range.clone(), new..new + text.len()));
        }
        new += text.len();
        old = range.end;
    }
    if let Some(reader) = reader
        && let Some(refreshed) = refresh_batch(source, reader, &changes)
    {
        return Ok((BatchReadback::Indexed(refreshed), ranges));
    }
    Ok((
        BatchReadback::Text(render_normalized(source, changes, len, |_, _| {})),
        ranges,
    ))
}

fn refresh_batch(
    source: &str,
    reader: &OwnedEditSession,
    changes: &[(Range<usize>, String)],
) -> Option<OwnedEditSession> {
    if let [(span, text)] = changes
        && (span.is_empty() || text.is_empty())
        && let Some(refreshed) = reader.refresh_layout(span.clone(), text)
    {
        return Some(refreshed);
    }
    let mut groups: Vec<(Range<usize>, String)> = Vec::new();
    let mut end = 0;
    for (range, text) in changes {
        if &source[range.clone()] == text {
            continue;
        }
        if let Some((span, combined)) = groups.last_mut()
            && range.start < end
        {
            if range.end > end {
                return None;
            }
            combined.push_str(&source[span.end..range.start]);
            combined.push_str(text);
            span.end = range.end;
        } else {
            let owner = reader.declaration_range_at(range.start)?;
            if range.end > owner.end {
                return None;
            }
            end = owner.end;
            groups.push((range.clone(), text.clone()));
        }
    }
    if groups.is_empty() {
        return Some(reader.clone());
    }
    reader.refresh_declarations(&groups)
}

pub(crate) fn newline(source: &str) -> &'static str {
    if source.contains("\r\n") {
        "\r\n"
    } else {
        "\n"
    }
}

/// Append a canonical declaration using the destination's line endings.
pub(crate) fn append_canonical_block(
    source: &mut String,
    block: &str,
    newline: &str,
) -> Result<(), Issue> {
    let prefix = if source.is_empty() || source.ends_with('\n') {
        ""
    } else {
        newline
    };
    let len = canonical_append_len(source.len(), block, prefix, newline)?;
    source.reserve(len - source.len());
    source.push_str(prefix);
    if newline == "\r\n" {
        for line in block.split_inclusive('\n') {
            if let Some(line) = line.strip_suffix('\n') {
                source.push_str(line);
                source.push_str(newline);
            } else {
                source.push_str(line);
            }
        }
    } else {
        source.push_str(block);
    }
    source.push_str(newline);
    Ok(())
}

fn canonical_append_len(
    current: usize,
    block: &str,
    prefix: &str,
    newline: &str,
) -> Result<usize, Issue> {
    let extra = if newline == "\r\n" {
        block.bytes().filter(|&byte| byte == b'\n').count()
    } else {
        0
    };
    let added = block
        .len()
        .checked_add(extra)
        .and_then(|len| len.checked_add(prefix.len() + newline.len()))
        .ok_or_else(source_limit)?;
    bounded_len(current, added)
}

/// Resolve an ID only in the parser's own source snapshot.
pub(crate) fn document_line<'a>(doc: &'a Document<'_>, id: u64) -> Option<&'a Line<'a>> {
    let index = usize::try_from(id.checked_sub(1)?).ok()?;
    let span = doc.lines.get(index)?;
    if span.start() == span.end() {
        return None;
    }
    line_at(&doc.source.blocks, span.start())
}

pub(crate) fn line_at<'a>(mut rows: &'a [Line<'a>], at: usize) -> Option<&'a Line<'a>> {
    loop {
        let n = rows.partition_point(|line| line.span.start() <= at);
        let row = rows.get(n.checked_sub(1)?)?;
        if row.span.start() == at {
            return Some(row);
        }
        rows = &row.children;
    }
}

#[derive(Debug)]
pub(crate) struct SourcePatch {
    pub(super) old: Range<usize>,
    pub(super) replacement: String,
    pub(super) ranges: Vec<SourceEdit>,
}

impl SourcePatch {
    pub(crate) fn new(source: &str, mut changes: Vec<(Range<usize>, String)>) -> Option<Self> {
        let len = normalize(source, &mut changes).ok()?;
        let start = changes.first()?.0.start;
        let end = changes.last()?.0.end;
        let retained = source.len() - (end - start);
        let mut cursor = start;
        let mut replacement = String::with_capacity(len - retained);
        let mut ranges = Vec::new();
        for (span, value) in changes {
            replacement.push_str(&source[cursor..span.start]);
            let at = start + replacement.len();
            replacement.push_str(&value);
            cursor = span.end;
            if value.as_str() != &source[span.clone()] && ranges.len() <= MAX_TEXT_EDITS {
                ranges.push((span, at..at + value.len()));
            }
        }
        if ranges.len() > MAX_TEXT_EDITS {
            // Reuse the bounded large-change compactor on this owner alone.
            ranges = super::source_edits(&source[start..end], &replacement)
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

    pub(super) fn refresh(
        &self,
        reader: &oc_dsl::authored::OwnedEditSession,
    ) -> Option<oc_dsl::authored::OwnedEditSession> {
        if self.ranges.is_empty() {
            return Some(reader.clone());
        }
        reader.refresh_splice(self.old.clone(), &self.replacement)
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

pub(super) fn missing_source_owner() -> Issue {
    Issue::refusal(
        "clip.source",
        "Could not locate this edit in the current source.",
    )
}

fn track_blocks<'a>(tree: &'a SourceTree<'a>) -> impl Iterator<Item = &'a Line<'a>> {
    tree.blocks
        .iter()
        .filter(|row| row.text.split_whitespace().next() == Some("@track"))
}

fn track_block<'a>(tree: &'a SourceTree<'a>, index: usize) -> Option<&'a Line<'a>> {
    track_blocks(tree).nth(index)
}

pub(super) fn mute_patch(
    source: &str,
    reader: Option<&OwnedEditSession>,
    row: usize,
    slot: usize,
    muted: bool,
) -> Result<SourcePatch, Issue> {
    let tree;
    let header = reader.and_then(|r| r.placement_header(row, slot));
    let line = match &header {
        Some(line) => line,
        None => {
            tree = scan_source(source)?;
            track_block(&tree, row)
                .ok_or_else(missing_source_owner)?
                .children
                .iter()
                .filter(|line| line.is_track_placement())
                .nth(slot)
                .ok_or_else(missing_source_owner)?
        }
    };
    let (span, text) = line
        .placement_mute_edit(muted)
        .ok_or_else(missing_source_owner)?;
    SourcePatch::new(source, vec![(span, text.into())]).ok_or_else(missing_source_owner)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn authored_splices_keep_token_ranges_in_both_coordinates() {
        let text = "🎵abcde";
        let edits = vec![(7..9, "".into()), (4..5, "αβ".into())];
        let patch = SourcePatch::new(text, edits.clone()).unwrap();
        assert_eq!(patch.render(text), "🎵αβbc");
        assert_eq!(patch.ranges, [(4..5, 4..8), (7..9, 10..10)]);
        assert_eq!(render_splices(text, edits).unwrap(), patch.render(text));
    }

    #[test]
    fn both_splice_paths_refuse_invalid_byte_ranges() {
        let source = "🎵abcde";
        for edits in [
            vec![(3..5, "".into())],
            vec![(4..10, "".into())],
            vec![(Range { start: 6, end: 5 }, "".into())],
            vec![(4..6, "".into()), (5..7, "".into())],
        ] {
            assert!(SourcePatch::new(source, edits.clone()).is_none());
            assert_eq!(
                render_splices(source, edits).unwrap_err().code,
                "clip.source"
            );
        }
    }

    #[test]
    fn cold_splices_keep_same_offset_insertions_in_request_order() {
        let source = "first\r\n🎵\r\nlast";
        let edits = vec![
            (13..17, "end".into()),
            (7..7, "a".into()),
            (7..7, "b".into()),
        ];
        let patch = SourcePatch::new(source, edits.clone()).unwrap();
        let expected = "first\r\nab🎵\r\nend";
        assert_eq!(render_splices(source, edits).unwrap(), expected);
        assert_eq!(patch.render(source), expected);
        assert_eq!(render_splices(source, Vec::new()).unwrap(), source);
    }

    #[test]
    fn declaration_append_checks_expanded_line_endings_against_the_limit() {
        let mut source = "first".to_owned();
        append_canonical_block(&mut source, "a\nb", "\r\n").unwrap();
        assert_eq!(source, "first\r\na\r\nb\r\n");

        let limit = SourceLimits::default().max_source_bytes();
        assert_eq!(
            canonical_append_len(limit - 8, "a\nb", "\r\n", "\r\n").unwrap(),
            limit
        );
        assert_eq!(
            canonical_append_len(limit - 7, "a\nb", "\r\n", "\r\n")
                .unwrap_err()
                .code,
            "authored.limit",
        );
        assert_eq!(
            bounded_len(usize::MAX, 1).unwrap_err().code,
            "authored.limit"
        );
    }

    #[test]
    fn syntax_lookup_uses_parser_ids_and_ignores_vacant_spans() {
        let source = "@clip c | length: q\n@track row\n  clip: c [0 - 1]\n";
        let mut doc = oc_dsl::authored::parse_document(source).unwrap();
        let row = &doc.project.tracks[0];
        let id = row.placements[0].id.0;
        assert_eq!(document_line(&doc, id).unwrap().text, "clip: c [0 - 1]");
        assert!(document_line(&doc, 0).is_none());
        assert!(document_line(&doc, u64::MAX).is_none());
        doc.lines[(id - 1) as usize] = ByteSpan::checked(source, 0, 0).unwrap();
        assert!(document_line(&doc, id).is_none());
    }
}
