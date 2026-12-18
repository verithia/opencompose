//! A shareable editor snapshot stores offsets, so its borrowed views can
//! refer to an exact source supplied by a caller without self-borrowing.
use super::*;
use crate::source_map::SourceMap;

#[derive(Clone, Debug)]
pub struct OwnedEditSession(Arc<Snapshot>);

#[derive(Debug)]
struct Snapshot {
    text: Box<str>,
    project: Project,
    blocks: Vec<LineSpan>,
    comments: Vec<ByteSpan>,
    map: SourceMap,
    warnings: Vec<crate::ParseWarning>,
    lines: Vec<ByteSpan>,
    limits: SourceLimits,
    index: Arc<[Entry]>,
    remaining: bounds::Budget,
}

// Preorder offsets keep retained syntax in one allocation. A subtree's end
// points at the next sibling or the end of the enclosing block.
#[derive(Debug)]
struct LineSpan {
    span: ByteSpan,
    subtree_end: usize,
}

impl LineSpan {
    fn pack(lines: Vec<Line<'_>>, out: &mut Vec<Self>) {
        for line in lines {
            let at = out.len();
            out.push(Self {
                span: line.span,
                subtree_end: 0,
            });
            Self::pack(line.children, out);
            out[at].subtree_end = out.len();
        }
    }

    fn bind<'a>(lines: &[Self], text: &'a str, mut at: usize, end: usize) -> Vec<Line<'a>> {
        let mut out = Vec::new();
        while at < end {
            let line = &lines[at];
            out.push(Line {
                text: line
                    .span
                    .text(text)
                    .expect("span belongs to matching source"),
                span: line.span,
                children: Self::bind(lines, text, at + 1, line.subtree_end),
            });
            at = line.subtree_end;
        }
        out
    }
}

impl OwnedEditSession {
    /// Open an editor snapshot with the parser's normal source limits.
    pub fn open(text: &str, limits: SourceLimits) -> Result<Self, Diagnostic> {
        EditSession::open(text, limits).map(Self::from_session)
    }

    /// The exact text that produced the cached document.
    pub fn text(&self) -> &str {
        &self.0.text
    }

    /// The parsed project with parser-assigned identities.
    pub fn project(&self) -> &Project {
        &self.0.project
    }

    /// Rebind cached locations to a byte-identical caller-owned source.
    pub fn document<'a>(&self, text: &'a str) -> Option<Document<'a>> {
        (self.text() == text).then(|| self.0.bind(text))
    }

    /// Reparse one changed declaration. The caller can reopen when the edit
    /// needs a full parse. Byte-identical input has no refresh.
    pub fn refresh(&self, text: &str) -> Option<Self> {
        if text.len() > self.0.limits.max_source_bytes() {
            return None;
        }
        let old = self.text();
        let prefix = old
            .bytes()
            .zip(text.bytes())
            .take_while(|(a, b)| a == b)
            .count();
        if prefix == old.len() && prefix == text.len() {
            return None;
        }
        let start = old.floor_char_boundary(prefix);
        let mut suffix = old[start..]
            .bytes()
            .rev()
            .zip(text[start..].bytes().rev())
            .take_while(|(a, b)| a == b)
            .count();
        while !old.is_char_boundary(old.len() - suffix)
            || !text.is_char_boundary(text.len() - suffix)
        {
            suffix -= 1;
        }
        let previous = EditSession {
            document: self.0.bind(old),
            limits: self.0.limits,
            index: Arc::clone(&self.0.index),
            remaining: self.0.remaining,
            reparsed: None,
        };
        previous
            .refresh(text, start, old.len() - suffix)
            .map(Self::from_session)
    }

    fn from_session(session: EditSession<'_>) -> Self {
        let Document {
            project,
            warnings,
            source,
            lines,
        } = session.document;
        let mut blocks = Vec::new();
        LineSpan::pack(source.blocks, &mut blocks);
        Self(Arc::new(Snapshot {
            text: source.text.into(),
            project,
            blocks,
            comments: source.comments,
            map: source.map,
            warnings,
            lines,
            limits: session.limits,
            index: session.index,
            remaining: session.remaining,
        }))
    }
}

impl Snapshot {
    fn bind<'a>(&self, text: &'a str) -> Document<'a> {
        Document {
            project: self.project.clone(),
            warnings: self.warnings.clone(),
            source: SourceTree {
                text,
                blocks: LineSpan::bind(&self.blocks, text, 0, self.blocks.len()),
                comments: self.comments.clone(),
                map: self.map.clone(),
            },
            lines: self.lines.clone(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fmt::Write;

    const SOURCE: &str = "// 🎼\r\n@project \"Owned\"\r\n  time_signature: 3/4\r\n\
        @track t\r\n  clip: c [1:1 - 2:1], name: a, x2\r\n\
        @clip c\r\n  - lead | preset: p\r\n    @1/129q C4 q // 🎸\r\n\
        @preset p | source: builtin\r\n@group g | members: [a]\r\n@marker m @1.23456";

    fn compare_lines(owned: &[Line<'_>], fresh: &[Line<'_>]) {
        assert_eq!(owned.len(), fresh.len());
        for (a, b) in owned.iter().zip(fresh) {
            assert_eq!(a.text, b.text);
            assert_eq!(a.span, b.span);
            compare_lines(&a.children, &b.children);
        }
    }

    fn compare_with_open(session: &OwnedEditSession, source: &str) {
        let document = session.document(source).unwrap();
        let fresh = EditSession::open(source, Default::default()).unwrap();
        let fresh = fresh.document();
        assert_eq!(document.source.text.as_ptr(), source.as_ptr());
        assert_eq!(
            serde_json::to_vec(session.project()).unwrap(),
            serde_json::to_vec(&fresh.project).unwrap()
        );
        assert_eq!(document.warnings, fresh.warnings);
        assert_eq!(document.lines, fresh.lines);
        assert_eq!(document.source.comments, fresh.source.comments);
        compare_lines(&document.source.blocks, &fresh.source.blocks);
        for (byte, _) in source.char_indices() {
            let span = ByteSpan::checked(source, byte, byte).unwrap();
            assert_eq!(
                document.source.utf16_range(span).unwrap(),
                fresh.source.utf16_range(span).unwrap(),
            );
        }
    }

    #[test]
    fn owned_editor_rebinds_exact_text_and_refreshes_independent_snapshots() {
        let base = {
            let text = SOURCE.to_owned();
            OwnedEditSession::open(&text, Default::default()).unwrap()
        };
        assert_eq!(base.text(), SOURCE);
        assert!(!base.document(SOURCE).unwrap().warnings.is_empty());
        let fork = base.clone();
        assert!(Arc::ptr_eq(&base.0, &fork.0));
        let next_text = SOURCE.replace("x2", "x3");
        let next = base.refresh(&next_text).unwrap();
        let third_text = next_text.replace("🎸", "🎹");
        let third = next.refresh(&third_text).unwrap();
        assert!(base.document(&next_text).is_none());
        assert!(next.document(&third_text).is_none());
        assert!(third.refresh(&third_text).is_none());
        for (snapshot, text) in [(&fork, SOURCE), (&next, &next_text), (&third, &third_text)] {
            compare_with_open(snapshot, text);
        }
    }

    #[test]
    fn owned_editor_requires_reopen_for_global_edits_and_retains_limits() {
        let base = OwnedEditSession::open(SOURCE, Default::default()).unwrap();
        assert!(
            base.refresh(&SOURCE.replace("x2", "x3").replace("C4", "D4"))
                .is_none()
        );
        assert!(base.refresh(&SOURCE.replace("C4 q", "C4 0q")).is_none());
        let limits = SourceLimits {
            max_parse_nodes: 128,
            ..Default::default()
        };
        let short = "@track t\n  clip: c [0 - 1]\n@clip c | length: 1q\n";
        let restricted = OwnedEditSession::open(short, limits).unwrap();
        let mut oversized = String::from("@track t\n");
        for _ in 0..129 {
            writeln!(oversized, "  clip: c [0 - 1]").unwrap();
        }
        oversized.push_str("@clip c | length: 1q\n");
        assert!(restricted.refresh(&oversized).is_none());
        assert!(OwnedEditSession::open(&oversized, limits).is_err());
        assert_eq!(restricted.text(), short);
    }
}
