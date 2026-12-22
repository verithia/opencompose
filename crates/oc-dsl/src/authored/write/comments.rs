//! Source-aware formatting that preserves `//` comments across canonical
//! serialization, declaration reordering, and whitespace normalization.
use super::*;
use crate::source_map::ByteSpan;
use std::collections::{BTreeMap, HashMap};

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
    let mut new_by_id: HashMap<usize, usize> = HashMap::new();
    let mut new_by_key: HashMap<&str, Vec<usize>> = HashMap::new();
    for (index, line) in new_lines.iter().enumerate() {
        if let Some(id) = line.id {
            new_by_id.entry(id).or_insert(index);
        }
        new_by_key
            .entry(line.owner_key.as_str())
            .or_default()
            .push(index);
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

    // Pass 2: structural anchor key match in order for non-ID lines.
    for (old_idx, line) in old_lines.iter().enumerate() {
        if mapping[old_idx].is_some() {
            continue;
        }
        if let Some(candidates) = new_by_key.get(line.owner_key.as_str())
            && let Some(&new_idx) = candidates.iter().find(|&&idx| !used[idx])
        {
            mapping[old_idx] = Some(new_idx);
            used[new_idx] = true;
        }
    }

    // Pass 3: exact normalized text fallback.
    for (old_idx, line) in old_lines.iter().enumerate() {
        if mapping[old_idx].is_some() {
            continue;
        }
        let target_text = line.text.trim();
        if let Some(new_idx) = new_lines
            .iter()
            .enumerate()
            .position(|(idx, candidate)| !used[idx] && candidate.text.trim() == target_text)
        {
            mapping[old_idx] = Some(new_idx);
            used[new_idx] = true;
        }
    }

    mapping
}

/// Format an authored `.ocp` source string canonically while preserving every
/// `//` comment (leading, standalone, trailing inline, and EOF) without
/// mistaking quoted `//` sequences for comments.
pub fn format_preserving_comments(
    source: &str,
    limits: SourceLimits,
) -> Result<String, Diagnostic> {
    let old_doc = parse_with_limits(source, limits)?;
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

    // Map each formatted line index (in `canonical`) to its leading standalone
    // comments and trailing inline comments.
    let canonical_lines: Vec<&str> = canonical.lines().collect();
    let mut new_line_row = vec![0usize; new_flat.len()];
    for (idx, line) in new_flat.iter().enumerate() {
        let row = canonical[..line.span.start()]
            .bytes()
            .filter(|&b| b == b'\n')
            .count();
        new_line_row[idx] = row;
    }

    let mut leading: BTreeMap<usize, Vec<String>> = BTreeMap::new();
    let mut trailing: BTreeMap<usize, Vec<String>> = BTreeMap::new();
    let mut eof_comments: Vec<String> = Vec::new();

    for &comment_span in &old_doc.source.comments {
        let comment_text = source[comment_span.start()..comment_span.end()]
            .trim_end()
            .to_owned();
        let (line_start, _) = line_bounds(source, comment_span.start());
        let before_comment = &source[line_start..comment_span.start()];
        let is_inline = !before_comment.trim().is_empty();

        if is_inline {
            // Find the code line that started on this physical line.
            let old_idx = old_flat.iter().rposition(|line| {
                line.span.start() >= line_start && line.span.start() < comment_span.start()
            });
            let target_row = old_idx
                .and_then(|idx| mapping[idx])
                .map(|new_idx| new_line_row[new_idx]);
            if let Some(row) = target_row {
                trailing.entry(row).or_default().push(comment_text);
            } else {
                // Attach to the nearest surviving following line, or EOF so no
                // comment is ever dropped.
                let fallback_row = old_idx.and_then(|idx| {
                    mapping[idx + 1..]
                        .iter()
                        .flatten()
                        .next()
                        .map(|&new_idx| new_line_row[new_idx])
                });
                if let Some(row) = fallback_row {
                    leading.entry(row).or_default().push(comment_text);
                } else {
                    eof_comments.push(comment_text);
                }
            }
        } else {
            // Standalone comment line: attach before the next surviving code line.
            let next_old = old_flat
                .iter()
                .position(|line| line.span.start() >= comment_span.end());
            let target_row = next_old.and_then(|start_idx| {
                mapping[start_idx..]
                    .iter()
                    .flatten()
                    .next()
                    .map(|&new_idx| new_line_row[new_idx])
            });
            if let Some(row) = target_row {
                leading.entry(row).or_default().push(comment_text);
            } else {
                eof_comments.push(comment_text);
            }
        }
    }

    let mut out = String::with_capacity(canonical.len() + source.len() / 4);
    for (row, &line_text) in canonical_lines.iter().enumerate() {
        if let Some(comments) = leading.get(&row) {
            let indent_len = line_text.len() - line_text.trim_start().len();
            let indent = &line_text[..indent_len];
            for comment in comments {
                out.push_str(indent);
                out.push_str(comment);
                out.push('\n');
            }
        }
        out.push_str(line_text);
        if let Some(inline_comments) = trailing.get(&row) {
            for comment in inline_comments {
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
        let source = "\
// File header comment
// Second header line
@ocp \"0.1.0\" // version tag
@project \"http://example.com//not-a-comment\" // project title
  tempo: 120 // upbeat

// Track appears before preset in source
@track Keys // main keys
  // placement note
  clip: main [0 - 2] // bar 1

// Preset comment
@preset piano | source: builtin, plugin: \"builtin.open_synth\" // synth preset

// Clip comment
@clip main
  - voice | preset: piano // lead voice
    // first note comment
    C4 q // root note
    D4 q

// Trailing EOF comment
";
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
}
