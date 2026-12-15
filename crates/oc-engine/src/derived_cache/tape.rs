//! RAM-only partial reads of linked tape and continuous musical stretches.
//! These can use spare derived memory but never displace a complete bake.
use super::{DerivedCache, StretchKey, StretchMode};
use crate::media_cache::MediaEntry;
use std::collections::VecDeque;
use std::ops::Range;
use std::sync::{Arc, Weak};

// Keep small edits and fragmented edges in the per-pass scratch table.
// Bound both the search length and metadata for many distinct sources.
const MIN_TAPE_FRAMES: usize = 8192;
const MAX_SPANS: usize = 256;

// Even a matching path, length and mtime may refer to a different decode
// after eviction or invalidation. The weak handle also prevents address reuse.
pub(crate) struct Selection {
    pub generation: u64,
    pub key: StretchKey,
    pub owner: Weak<MediaEntry>,
}

impl Selection {
    pub(crate) fn matches(&self, other: &Self) -> bool {
        self.owner.ptr_eq(&other.owner)
            && self.generation == other.generation
            && self.key == other.key
    }
}

#[derive(Clone)]
pub(crate) struct Span {
    pub range: Range<usize>,
    pub samples: Arc<Vec<f32>>,
}

impl Span {
    fn bytes(&self) -> usize {
        self.samples.capacity() * size_of::<f32>()
    }

    pub(crate) fn slice(&self, first: usize, end: usize) -> &[f32] {
        let start = self.range.start;
        &self.samples[2 * (first - start)..2 * (end.min(self.range.end) - start)]
    }
}

#[derive(Default)]
pub(super) struct History {
    spans: VecDeque<(Arc<Selection>, Span)>,
    pub(super) bytes: usize,
}

impl History {
    pub(super) fn trim(&mut self, budget: usize) {
        while self.bytes > budget || self.spans.len() > MAX_SPANS {
            let Some((_, old)) = self.spans.pop_front() else {
                break;
            };
            self.bytes -= old.bytes();
        }
    }

    // Promote an intersecting prefix or restrict the miss to the next hole.
    fn lookup(&mut self, key: &Selection, range: &mut Range<usize>) -> Option<Span> {
        for (index, (candidate, span)) in self.spans.iter().enumerate().rev() {
            if span.range.end <= range.start
                || span.range.start >= range.end
                || !candidate.matches(key)
            {
                continue;
            }
            if span.range.start <= range.start {
                let entry = self.spans.remove(index)?;
                let hit = entry.1.clone();
                self.spans.push_back(entry);
                return Some(hit);
            }
            range.end = span.range.start;
        }
        None
    }
}

impl DerivedCache {
    pub(crate) fn tape_generation(&self) -> u64 {
        self.generation.current()
    }

    /// Called only after resolving the current resident source and both
    /// rate conversions. No file reads or worker waits under cache locks.
    pub(crate) fn read_tape(
        &self,
        key: &Arc<Selection>,
        mut range: Range<usize>,
        read: impl FnOnce(Range<usize>) -> Result<Arc<Vec<f32>>, String>,
    ) -> Result<Span, String> {
        let cap = (self.memory_cap / 8).min(32 << 20);
        // A tiny tape read is cheap. Even a one-frame musical tail can
        // require whole-source onset detection and almost the full phase
        // history. Retain that exact interval under the same byte and LRU
        // limits, including small gaps between previously cached regions.
        let minimum = if key.key.mode == StretchMode::Musical {
            1
        } else {
            MIN_TAPE_FRAMES
        };
        if cap >= minimum * 8
            && let Some(hit) = self.lock_inner().tape.lookup(key, &mut range)
        {
            return Ok(hit);
        }
        let samples = read(range.clone())?;
        let span = Span { range, samples };
        if span.range.len() >= minimum
            && span.bytes() <= cap
            && let Some(_commit) = self.generation.accept(key.generation)
        {
            let mut inner = self.lock_inner();
            let budget = cap.min(self.memory_cap.saturating_sub(inner.bytes));
            // Another worker may have populated the same interval while
            // this reader was outside the lock. Keep intervals disjoint.
            let mut gap = span.range.clone();
            if span.bytes() <= budget
                && !inner.entries.contains_key(&key.key)
                && inner.tape.lookup(key, &mut gap).is_none()
                && gap == span.range
            {
                inner.tape.bytes += span.bytes();
                inner.tape.spans.push_back((key.clone(), span.clone()));
                inner.tape.trim(budget);
            }
        }
        Ok(span)
    }
}
