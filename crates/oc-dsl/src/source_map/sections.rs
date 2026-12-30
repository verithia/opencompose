//! Store declaration-local line checkpoints and comments. Only consumers
//! asking for a complete borrowed source tree need absolute positions.
use super::*;
use std::sync::Arc;

#[derive(Clone, Debug)]
struct Section {
    len: usize,
    // The checkpoint at byte zero belongs to the preceding section.
    points: Vec<Checkpoint>,
    comments: Vec<ByteSpan>,
}

#[derive(Debug, Clone)]
pub(crate) struct Sections {
    // The preamble precedes section 1, the first declaration.
    parts: Vec<Arc<Section>>,
    points: usize,
    comments: usize,
}

impl Sections {
    pub(crate) fn split(
        map: SourceMap,
        comments: Vec<ByteSpan>,
        ends: impl Iterator<Item = usize>,
    ) -> Self {
        debug_assert!(map.entries.is_empty() && map.audio_tracks.is_empty());
        let count = map.checkpoints.len();
        let total = comments.len();
        let mut points = map.checkpoints.into_iter().skip(1).peekable();
        let mut spans = comments.into_iter().peekable();
        let mut start = 0;
        let mut line = 0;
        let mut parts = Vec::new();
        for end in ends {
            let mut part = Section {
                len: end - start,
                points: vec![],
                comments: vec![],
            };
            while let Some(mut point) = points.next_if(|p| p.byte <= end) {
                point.byte -= start;
                point.position.line -= line;
                part.points.push(point);
            }
            while let Some(span) = spans.next_if(|s| s.start < end) {
                part.comments.push(ByteSpan {
                    start: span.start - start,
                    end: span.end - start,
                });
            }
            start = end;
            if let Some(last) = part.points.last() {
                line += last.position.line;
            }
            parts.push(Arc::new(part));
        }
        debug_assert!(points.next().is_none() && spans.next().is_none());
        Self {
            parts,
            points: count,
            comments: total,
        }
    }

    pub(crate) fn replace(
        &self,
        index: usize,
        len: usize,
        map: SourceMap,
        comments: Vec<ByteSpan>,
        limits: SourceLimits,
    ) -> Option<Self> {
        let slot = index + 1;
        let previous = self.parts.get(slot)?;
        let points = (self.points - previous.points.len())
            .checked_add(map.checkpoints.len().checked_sub(1)?)?;
        if points > limits.max_index_entries {
            return None;
        }
        let count = (self.comments - previous.comments.len()).checked_add(comments.len())?;
        let mut parts = self.parts.clone();
        parts[slot] = Arc::new(Section {
            len,
            points: map.checkpoints.into_iter().skip(1).collect(),
            comments,
        });
        Some(Self {
            parts,
            points,
            comments: count,
        })
    }

    /// Insert or remove a complete declaration section at a line boundary.
    pub(crate) fn splice_block(
        &self,
        index: usize,
        remove: bool,
        replacement: Option<Self>,
        limits: SourceLimits,
    ) -> Option<Self> {
        let slot = index + 1;
        let mut parts = self.parts.clone();
        let mut points = self.points;
        let mut comments = self.comments;
        if remove {
            let previous = parts.get(slot)?;
            points = points.checked_sub(previous.points.len())?;
            comments = comments.checked_sub(previous.comments.len())?;
            parts.remove(slot);
        }
        if let Some(next) = replacement {
            let [preamble, declaration] = next.parts.as_slice() else {
                return None;
            };
            if preamble.len != 0 || slot > parts.len() {
                return None;
            }
            points = points.checked_add(declaration.points.len())?;
            comments = comments.checked_add(declaration.comments.len())?;
            parts.insert(slot, Arc::clone(declaration));
        }
        (points <= limits.max_index_entries).then_some(Self {
            parts,
            points,
            comments,
        })
    }

    pub(crate) fn comment_count(&self) -> usize {
        self.comments
    }

    /// Append declaration sections. The first part is the separator belonging
    /// to the previous last section, including its final newline checkpoint.
    pub(crate) fn append(&self, suffix: Self, limits: SourceLimits) -> Option<Self> {
        let points = self.points.checked_add(suffix.points.checked_sub(1)?)?;
        if points > limits.max_index_entries {
            return None;
        }
        let comments = self.comments.checked_add(suffix.comments)?;
        let mut parts = self.parts.clone();
        let mut suffix = suffix.parts.into_iter();
        let separator = suffix.next()?;
        if separator.len != 0 {
            let last = Arc::make_mut(parts.last_mut()?);
            let line = last.points.last().map_or(0, |point| point.position.line);
            last.points
                .extend(separator.points.iter().copied().map(|mut point| {
                    point.byte += last.len;
                    point.position.line += line;
                    point
                }));
            last.comments
                .extend(separator.comments.iter().map(|span| ByteSpan {
                    start: span.start + last.len,
                    end: span.end + last.len,
                }));
            last.len = last.len.checked_add(separator.len)?;
        }
        parts.extend(suffix);
        Some(Self {
            parts,
            points,
            comments,
        })
    }

    pub(crate) fn bind(&self) -> (SourceMap, Vec<ByteSpan>) {
        let mut checkpoints = Vec::with_capacity(self.points);
        checkpoints.push(Checkpoint {
            byte: 0,
            position: Utf16Position {
                line: 0,
                character: 0,
            },
        });
        let mut comments = Vec::with_capacity(self.comments);
        let mut offset = 0;
        let mut line = 0;
        for part in &self.parts {
            checkpoints.extend(part.points.iter().copied().map(|mut p| {
                p.byte += offset;
                p.position.line += line;
                p
            }));
            comments.extend(part.comments.iter().map(|s| ByteSpan {
                start: offset + s.start,
                end: offset + s.end,
            }));
            offset += part.len;
            if let Some(last) = part.points.last() {
                line += last.position.line;
            }
        }
        (
            SourceMap {
                entries: vec![],
                checkpoints,
                audio_tracks: vec![],
            },
            comments,
        )
    }
}

#[test]
fn inline_checkpoints_reuse_the_unedited_suffix_and_obey_the_shared_limit() {
    let prefix = "// lead 🎵\r\n";
    let first = "@track a\r\n";
    let last = format!("@track b\r\n// {}", "🎵".repeat(256));
    let before = format!("{prefix}{first}{last}");
    let map = |s: &str| SourceMap::new(s, SourceLimits::default()).unwrap();
    let start = prefix.len() + first.len();
    let marker = ByteSpan::checked(&before, start + 10, before.len()).unwrap();
    let index = Sections::split(
        map(&before),
        vec![marker],
        [prefix.len(), start, before.len()].into_iter(),
    );
    let edit = "@track longer\r\n// extra\r\n";
    let after = format!("{prefix}{edit}{last}");
    let reference = map(&after);
    let mut limits = SourceLimits {
        max_index_entries: reference.checkpoints.len() - 1,
        ..Default::default()
    };
    assert!(
        index
            .replace(0, edit.len(), map(edit), vec![], limits)
            .is_none()
    );
    limits.max_index_entries += 1;
    let next = index
        .replace(0, edit.len(), map(edit), vec![], limits)
        .unwrap();
    assert!(Arc::ptr_eq(&index.parts[2], &next.parts[2]));
    let (bound, comments) = next.bind();
    assert_eq!(comments[0].text(&after), marker.text(&before));
    let entries = |m: &SourceMap| {
        m.checkpoints
            .iter()
            .map(|p| (p.byte, p.position))
            .collect::<Vec<_>>()
    };
    assert_eq!(entries(&bound), entries(&reference));
}
