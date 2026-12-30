//! Source-aware formatting that preserves `//` comments across canonical
//! serialization, declaration reordering, and whitespace normalization.
use super::*;
use crate::source_map::ByteSpan;
use std::collections::{HashMap, VecDeque};

struct FlatLine<'a> {
    span: ByteSpan,
    text: &'a str,
    owner_key: String,
    id: Option<usize>,
}

fn flatten_lines<'a>(
    blocks: &[Line<'a>],
    id_by_span: &HashMap<(usize, usize), usize>,
) -> Vec<FlatLine<'a>> {
    fn walk<'a>(
        line: &Line<'a>,
        parent_key: &str,
        id_by_span: &HashMap<(usize, usize), usize>,
        out: &mut Vec<FlatLine<'a>>,
    ) {
        let local_key = line_anchor_key(line.text);
        let owner_key = if parent_key.is_empty() {
            local_key
        } else {
            format!("{parent_key}::{local_key}")
        };
        out.push(FlatLine {
            span: line.span,
            text: line.text,
            owner_key: owner_key.clone(),
            id: id_by_span
                .get(&(line.span.start(), line.span.end()))
                .copied(),
        });
        for child in &line.children {
            walk(child, &owner_key, id_by_span, out);
        }
    }
    let mut out = Vec::new();
    for block in blocks {
        walk(block, "", id_by_span, &mut out);
    }
    out
}

/// Stable structural key for lines that do not carry a parser-assigned object
/// ID (e.g. `@ocp`, `@project`, `tempo:`, `@section`, `@marker`, `@master`,
/// `params:`, `effects:`).
fn line_anchor_key(text: &str) -> String {
    let trimmed = text.trim();
    if let Some((head, _)) = trimmed.split_once('|') {
        return head.split_whitespace().collect::<Vec<_>>().join(" ");
    }
    if let Some((key, _)) = trimmed.split_once(':')
        && !trimmed.starts_with('@')
        && !trimmed.starts_with('-')
    {
        return format!("{}:", key.trim());
    }
    let mut tokens = trimmed.split_whitespace();
    match (tokens.next(), tokens.next()) {
        (Some(kw @ ("@ocp" | "@project" | "@master")), _) => kw.to_owned(),
        (Some(kw), Some(name)) if kw.starts_with('@') => format!("{kw} {name}"),
        _ => trimmed.split_whitespace().collect::<Vec<_>>().join(" "),
    }
}

fn line_bounds(source: &str, offset: usize) -> (usize, usize) {
    let start = source[..offset].rfind('\n').map_or(0, |index| index + 1);
    let end = source[offset..]
        .find(['\r', '\n'])
        .map_or(source.len(), |rel| offset + rel);
    (start, end)
}

fn id_span_map(lines: &[ByteSpan]) -> HashMap<(usize, usize), usize> {
    let mut map = HashMap::new();
    for (id, &span) in lines.iter().enumerate() {
        if span.start() < span.end() {
            map.entry((span.start(), span.end())).or_insert(id);
        }
    }
    map
}

fn pair_lines(old_lines: &[FlatLine<'_>], new_lines: &[FlatLine<'_>]) -> Vec<Option<usize>> {
    let mut new_by_id: HashMap<usize, usize> = HashMap::with_capacity(new_lines.len());
    let mut new_by_key: HashMap<&str, VecDeque<usize>> = HashMap::new();
    for (index, line) in new_lines.iter().enumerate() {
        if let Some(id) = line.id {
            new_by_id.entry(id).or_insert(index);
        }
        new_by_key
            .entry(line.owner_key.as_str())
            .or_default()
            .push_back(index);
    }

    let mut used = vec![false; new_lines.len()];
    let mut mapping = vec![None; old_lines.len()];

    // Pass 1: exact parser-assigned identity match (handles reordered blocks).
    for (old_idx, line) in old_lines.iter().enumerate() {
        if let Some(id) = line.id
            && let Some(&new_idx) = new_by_id.get(&id)
            && !used[new_idx]
        {
            mapping[old_idx] = Some(new_idx);
            used[new_idx] = true;
        }
    }

    // Pass 2: structural anchor key match in order for non-ID lines. Popping
    // from each key's queue keeps repeated identical events O(1) amortized.
    for (old_idx, line) in old_lines.iter().enumerate() {
        if mapping[old_idx].is_some() {
            continue;
        }
        if let Some(candidates) = new_by_key.get_mut(line.owner_key.as_str()) {
            while let Some(new_idx) = candidates.pop_front() {
                if !used[new_idx] {
                    mapping[old_idx] = Some(new_idx);
                    used[new_idx] = true;
                    break;
                }
            }
        }
    }

    // Pass 3: exact normalized text fallback indexed once over unused lines.
    if mapping.iter().any(Option::is_none) {
        let mut new_by_text: HashMap<&str, VecDeque<usize>> = HashMap::new();
        for (idx, candidate) in new_lines.iter().enumerate() {
            if !used[idx] {
                new_by_text
                    .entry(candidate.text.trim())
                    .or_default()
                    .push_back(idx);
            }
        }
        for (old_idx, line) in old_lines.iter().enumerate() {
            if mapping[old_idx].is_some() {
                continue;
            }
            if let Some(candidates) = new_by_text.get_mut(line.text.trim()) {
                while let Some(new_idx) = candidates.pop_front() {
                    if !used[new_idx] {
                        mapping[old_idx] = Some(new_idx);
                        used[new_idx] = true;
                        break;
                    }
                }
            }
        }
    }

    mapping
}

/// Build byte offsets of every line start in `text` in a single O(N) pass.
fn line_start_offsets(text: &str) -> Vec<usize> {
    let mut starts = vec![0usize];
    for (idx, byte) in text.bytes().enumerate() {
        if byte == b'\n' {
            starts.push(idx + 1);
        }
    }
    starts
}

/// Zero-based line row for `offset` using precomputed `line_starts`.
fn row_for_offset(line_starts: &[usize], offset: usize) -> usize {
    line_starts
        .partition_point(|&start| start <= offset)
        .saturating_sub(1)
}

/// Format an authored `.ocp` source string canonically while preserving every
/// `//` comment (leading, standalone, trailing inline, and EOF) without
/// mistaking quoted `//` sequences for comments.
pub fn format_preserving_comments(
    source: &str,
    limits: SourceLimits,
) -> Result<String, Diagnostic> {
    let old_doc = parse_with_limits(source, limits)?;
    format_document(source, old_doc, limits)
}

/// Replace the conductor fields on an empty arrangement. Restrict formatting
/// to the project header so existing presets and comments outside it survive.
pub fn splice_project_clock(source: &str, clock: ProjectClockSpec) -> Result<String, Diagnostic> {
    let tree = scan_source(source)?;
    let header = tree
        .blocks
        .iter()
        .position(|row| row.text.split_whitespace().next() == Some("@project"));
    let range = match header {
        Some(index) => {
            tree.blocks[index].span.start()
                ..tree
                    .blocks
                    .get(index + 1)
                    .map_or(source.len(), |next| next.span.start())
        }
        None => {
            let start = tree
                .blocks
                .iter()
                .find(|row| row.text.split_whitespace().next() != Some("@ocp"))
                .map_or(source.len(), |row| row.span.start());
            start..start
        }
    };
    let previous = if range.is_empty() {
        "@project"
    } else {
        &source[range.clone()]
    };
    let limits = SourceLimits::default();
    let mut doc = parse_with_limits(previous, limits)?;
    doc.project.clock = clock;
    let header = format_document(previous, doc, limits)?;
    let nl = if source.contains("\r\n") {
        "\r\n"
    } else {
        "\n"
    };
    let mut updated = source[..range.start].to_owned();
    if !updated.is_empty() && !updated.ends_with('\n') {
        updated.push_str(nl);
    }
    updated.push_str(&header.replace('\n', nl));
    if !updated.ends_with('\n') {
        updated.push_str(nl);
    }
    updated.push_str(&source[range.end..]);
    Ok(updated)
}

fn format_document(
    source: &str,
    old_doc: Document<'_>,
    limits: SourceLimits,
) -> Result<String, Diagnostic> {
    if old_doc.source.comments.is_empty() {
        return serialize_and_reopen(&old_doc.project, limits).map(|(text, _)| text);
    }

    let (canonical, _) = serialize_and_reopen(&old_doc.project, limits)?;
    let new_doc = parse_with_limits(&canonical, limits)?;

    let old_ids = id_span_map(&old_doc.lines);
    let new_ids = id_span_map(&new_doc.lines);
    let old_flat = flatten_lines(&old_doc.source.blocks, &old_ids);
    let new_flat = flatten_lines(&new_doc.source.blocks, &new_ids);
    let mapping = pair_lines(&old_flat, &new_flat);

    // Map each formatted line index (in `canonical`) to its zero-based row in
    // one linear pass instead of rescanning from byte 0 per line.
    let canonical_lines: Vec<&str> = canonical.lines().collect();
    let canonical_starts = line_start_offsets(&canonical);
    let mut new_line_row = Vec::with_capacity(new_flat.len());
    let mut cursor_offset = 0usize;
    let mut cursor_row = 0usize;
    let canonical_bytes = canonical.as_bytes();
    for line in &new_flat {
        let offset = line.span.start().min(canonical_bytes.len());
        if offset >= cursor_offset {
            cursor_row += canonical_bytes[cursor_offset..offset]
                .iter()
                .filter(|&&b| b == b'\n')
                .count();
            cursor_offset = offset;
            new_line_row.push(cursor_row);
        } else {
            new_line_row.push(row_for_offset(&canonical_starts, offset));
        }
    }

    // Precompute the next surviving mapped row at or after each `old_flat` index
    // in O(N) so comment fallback lookups stay O(1).
    let mut next_mapped_row = vec![None; old_flat.len() + 1];
    for idx in (0..old_flat.len()).rev() {
        next_mapped_row[idx] = mapping[idx]
            .map(|new_idx| new_line_row[new_idx])
            .or(next_mapped_row[idx + 1]);
    }

    let mut leading: Vec<Vec<String>> = vec![Vec::new(); canonical_lines.len()];
    let mut trailing: Vec<Vec<String>> = vec![Vec::new(); canonical_lines.len()];
    let mut eof_comments: Vec<String> = Vec::new();

    for &comment_span in &old_doc.source.comments {
        let comment_text = source[comment_span.start()..comment_span.end()]
            .trim_end()
            .to_owned();
        let (line_start, _) = line_bounds(source, comment_span.start());
        let before_comment = &source[line_start..comment_span.start()];
        let is_inline = !before_comment.trim().is_empty();

        if is_inline {
            // `old_flat` spans are ordered by start offset; locate the last
            // code line starting before `comment_span.start()` in O(log N).
            let before_pos =
                old_flat.partition_point(|line| line.span.start() < comment_span.start());
            let old_idx = before_pos
                .checked_sub(1)
                .filter(|&idx| old_flat[idx].span.start() >= line_start);
            let target_row = old_idx
                .and_then(|idx| mapping[idx])
                .map(|new_idx| new_line_row[new_idx]);
            if let Some(row) = target_row {
                trailing[row].push(comment_text);
            } else if let Some(row) = old_idx.and_then(|idx| next_mapped_row[idx + 1]) {
                // Attach to the nearest surviving following line, or EOF so no
                // comment is ever dropped.
                leading[row].push(comment_text);
            } else {
                eof_comments.push(comment_text);
            }
        } else {
            // Standalone comment line: attach before the next surviving code line.
            let start_idx = old_flat.partition_point(|line| line.span.start() < comment_span.end());
            if let Some(row) = next_mapped_row[start_idx] {
                leading[row].push(comment_text);
            } else {
                eof_comments.push(comment_text);
            }
        }
    }

    let mut out = String::with_capacity(canonical.len() + source.len() / 4);
    for (row, &line_text) in canonical_lines.iter().enumerate() {
        if !leading[row].is_empty() {
            let indent_len = line_text.len() - line_text.trim_start().len();
            let indent = &line_text[..indent_len];
            for comment in &leading[row] {
                out.push_str(indent);
                out.push_str(comment);
                out.push('\n');
            }
        }
        out.push_str(line_text);
        if !trailing[row].is_empty() {
            for comment in &trailing[row] {
                out.push(' ');
                out.push_str(comment);
            }
        }
        out.push('\n');
    }
    for comment in eof_comments {
        out.push_str(&comment);
        out.push('\n');
    }

    // Verify the formatted text re-parses cleanly within the same limits.
    parse_with_limits(&out, limits)?;
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preserves_header_standalone_inline_eof_and_quoted_slashes_idempotently() {
        let source = r#"// File header comment
// Second header line
@ocp "0.1.0" // version tag
@project "http://example.com//not-a-comment" // project title
  tempo: 120 // upbeat

// Track appears before preset in source
@track Keys // main keys
  // placement note
  clip: main [0 - 2] // bar 1

// Preset comment
@preset piano | source: builtin, plugin: "builtin.open_synth" // synth preset

// Clip comment
@clip main
  - voice | preset: piano // lead voice
    // first note comment
    @0 C4 q // root note
    @1 D4 q

// Trailing EOF comment
"#;
        let first = format_preserving_comments(source, SourceLimits::default()).unwrap();
        for expected in [
            "// File header comment",
            "// Second header line",
            "// version tag",
            "\"http://example.com//not-a-comment\"",
            "// project title",
            "// upbeat",
            "// Track appears before preset in source",
            "// main keys",
            "// placement note",
            "// bar 1",
            "// Preset comment",
            "// synth preset",
            "// Clip comment",
            "// lead voice",
            "// first note comment",
            "// root note",
            "// Trailing EOF comment",
        ] {
            assert!(
                first.contains(expected),
                "formatted output missing {expected:?}:\n{first}"
            );
        }
        // Preset comment stayed attached to @preset even after canonical reordering.
        let preset_comment_pos = first.find("// Preset comment").unwrap();
        let preset_pos = first.find("@preset piano").unwrap();
        let track_comment_pos = first
            .find("// Track appears before preset in source")
            .unwrap();
        let track_pos = first
            .find("@track \"Keys\"")
            .or_else(|| first.find("@track Keys"))
            .unwrap();
        assert!(preset_comment_pos < preset_pos);
        assert!(preset_pos < track_comment_pos);
        assert!(track_comment_pos < track_pos);
        // EOF comment stays at the very end.
        assert!(first.trim_end().ends_with("// Trailing EOF comment"));

        // Semantic round-trip matches the original document.
        let before_project = parse(source).unwrap();
        let after_project = parse(&first).unwrap();
        assert_eq!(before_project, after_project);

        // Second format is byte-for-byte idempotent.
        let second = format_preserving_comments(&first, SourceLimits::default()).unwrap();
        assert_eq!(first, second, "ocp fmt with comments must be idempotent");
    }

    #[test]
    fn preserves_comments_around_quoted_sample_slashes() {
        let source = "\
@project \"Slash Test\"
@clip loop_clip | sample: \"audio//kick.wav\" // kick loop
@track Drums
  clip: loop_clip [0 - 1]
";
        let formatted = format_preserving_comments(source, SourceLimits::default()).unwrap();
        assert!(formatted.contains("\"audio//kick.wav\""));
        assert!(formatted.contains("// kick loop"));
        assert_eq!(
            formatted,
            format_preserving_comments(&formatted, SourceLimits::default()).unwrap()
        );
    }

    #[test]
    fn large_commented_clip_preserves_comments_without_quadratic_blowup() {
        let build = |events: usize, every: usize| {
            let mut src = String::from(
                "@project \"Scale\"\n  tempo: 120\n@preset p | source: builtin, plugin: \"builtin.open_synth\"\n@clip main\n  - v | preset: p\n",
            );
            for i in 0..events {
                let beat = i % 4;
                if every > 0 && i % every == 0 {
                    src.push_str(&format!("    @{beat} C4 q // note {i}\n"));
                } else {
                    src.push_str(&format!("    @{beat} C4 q\n"));
                }
            }
            src.push_str("@track Lead\n  clip: main [0 - 4]\n");
            src
        };

        let one_comment = build(4000, 4000);
        let formatted_one =
            format_preserving_comments(&one_comment, SourceLimits::default()).unwrap();
        assert!(formatted_one.contains("// note 0"));
        assert_eq!(
            formatted_one,
            format_preserving_comments(&formatted_one, SourceLimits::default()).unwrap()
        );

        let dense_comments = build(4000, 8);
        let formatted_dense =
            format_preserving_comments(&dense_comments, SourceLimits::default()).unwrap();
        assert!(formatted_dense.contains("// note 0"));
        assert!(formatted_dense.contains("// note 3992"));
        assert_eq!(
            formatted_dense,
            format_preserving_comments(&formatted_dense, SourceLimits::default()).unwrap()
        );
    }
}
