//! Rebind borrowed tokens after a source edit. Unchanged text is byte
//! identical on each side, including indentation, comments and CRLFs.
use super::*;
use crate::{ParseWarning, ParseWarningKind};

pub(super) fn shifted(text: &str, span: ByteSpan, delta: isize) -> ByteSpan {
    ByteSpan::checked(
        text,
        span.start()
            .checked_add_signed(delta)
            .expect("translated start"),
        span.end()
            .checked_add_signed(delta)
            .expect("translated end"),
    )
    .expect("unchanged UTF-8 token")
}

fn line_at<'a>(line: &Line<'_>, text: &'a str, delta: isize) -> Line<'a> {
    let span = shifted(text, line.span, delta);
    Line {
        text: span.text(text).expect("checked span"),
        span,
        children: line
            .children
            .iter()
            .map(|line| line_at(line, text, delta))
            .collect(),
    }
}

fn nodes(line: &Line<'_>) -> usize {
    1 + line.children.iter().map(nodes).sum::<usize>()
}

fn splice_spans<T: Clone>(
    previous: &[T],
    replacement: Vec<T>,
    old: ByteSpan,
    delta: isize,
    limit: usize,
    span: impl Fn(&T) -> ByteSpan,
    shift: impl Fn(&mut T, isize),
) -> Option<Vec<T>> {
    let a = previous.partition_point(|item| span(item).start() < old.start());
    let b = previous.partition_point(|item| span(item).start() < old.end());
    let count = a + replacement.len() + (previous.len() - b);
    if count > limit {
        return None;
    }
    let mut out = Vec::with_capacity(count);
    out.extend_from_slice(&previous[..a]);
    for mut item in replacement {
        shift(&mut item, old.start() as isize);
        out.push(item);
    }
    for mut item in previous[b..].iter().cloned() {
        shift(&mut item, delta);
        out.push(item);
    }
    Some(out)
}

pub(super) fn warning_count(warnings: &[ParseWarning]) -> usize {
    match warnings.last().map(|warning| warning.kind) {
        Some(ParseWarningKind::Omitted { count }) => warnings.len() - 1 + count,
        _ => warnings.len(),
    }
}

pub(super) fn splice_warnings(
    previous: &[ParseWarning],
    replacement: Vec<ParseWarning>,
    owner_count: usize,
    span: ByteSpan,
    text: &str,
    delta: isize,
) -> Option<Vec<ParseWarning>> {
    let total = warning_count(previous).checked_sub(owner_count)? + warning_count(&replacement);
    let mut warnings = splice_spans(
        previous,
        replacement,
        span,
        delta,
        MAX_AUTHORING_WARNINGS * 2,
        |warning| warning.span,
        |warning, shift| warning.span = shifted(text, warning.span, shift),
    )?;
    let count = total.min(MAX_AUTHORING_WARNINGS);
    if warnings.len() < count {
        return None;
    }
    warnings.truncate(count);
    if total > count {
        let omitted = total - count + 1;
        let last = warnings.last_mut()?;
        last.kind = ParseWarningKind::Omitted { count: omitted };
        last.hint = crate::warning::omitted_hint(omitted);
    }
    // A stored summary only locates its first hidden warning. If an edit
    // needs that warning's actual hint, the document must be read again.
    let visible = count - usize::from(total > count);
    if warnings[..visible]
        .iter()
        .any(|warning| matches!(warning.kind, ParseWarningKind::Omitted { .. }))
    {
        return None;
    }
    Some(warnings)
}

impl RefreshBase<'_> {
    pub(super) fn splice_metadata<'a>(
        &self,
        i: usize,
        span: ByteSpan,
        text: &str,
        changed: Document<'a>,
    ) -> Option<Spliced<'a>> {
        let project = self.index[i]
            .owner
            .replace(self.project, changed.project, self.target)?;
        let mut fragment = changed.source;
        let delta = text.len() as isize - self.old_len as isize;
        let warnings = splice_warnings(
            self.warnings,
            changed.warnings,
            self.index[i].warnings,
            span,
            text,
            delta,
        )?;
        Some(Spliced {
            project,
            warnings,
            comments: fragment.comments,
            map: fragment.map,
            block: fragment.blocks.pop()?,
            lines: changed.lines,
        })
    }
}

impl EditSession<'_> {
    pub(super) fn splice<'a>(
        &self,
        i: usize,
        span: ByteSpan,
        text: &'a str,
        changed: Spliced<'_>,
    ) -> Option<Document<'a>> {
        let Spliced {
            project,
            warnings,
            comments,
            map,
            block,
            lines: changed_lines,
        } = changed;
        let entry = &self.index[i];
        let old = &self.document.source;
        let delta = text.len() as isize - old.text.len() as isize;
        let limit = self.limits.max_map_entries.min(self.limits.max_parse_nodes);
        let len = span
            .end()
            .checked_sub(span.start())?
            .checked_add_signed(delta)?;
        let map = old
            .map
            .replace_lines(span, map, len, self.limits.max_index_entries)?;
        let comments = splice_spans(
            &old.comments,
            comments,
            span,
            delta,
            limit,
            |s| *s,
            |s, n| *s = shifted(text, *s, n),
        )?;
        let mut remaining = limit.checked_sub(comments.len())?;
        let mut blocks = Vec::with_capacity(old.blocks.len());
        for (index, previous) in old.blocks.iter().enumerate() {
            let (line, shift) = match index.cmp(&i) {
                std::cmp::Ordering::Less => (previous, 0),
                std::cmp::Ordering::Equal => (&block, span.start() as isize),
                std::cmp::Ordering::Greater => (previous, delta),
            };
            remaining = remaining.checked_sub(nodes(line))?;
            blocks.push(line_at(line, text, shift));
        }
        // Identity order follows binding passes, not source order. Replace
        // the contiguous IDs of the edited owner and shift by byte position.
        let mut lines = self.document.lines.clone();
        for (id, line) in lines.iter_mut().enumerate() {
            if (entry.before..entry.after).contains(&id) {
                *line = shifted(
                    text,
                    changed_lines[id - entry.before],
                    span.start() as isize,
                );
            } else if line.start() >= span.end() {
                *line = shifted(text, *line, delta);
            }
        }
        Some(Document {
            lines,
            project,
            source: SourceTree {
                text,
                blocks,
                comments,
                map,
            },
            warnings,
        })
    }
}
