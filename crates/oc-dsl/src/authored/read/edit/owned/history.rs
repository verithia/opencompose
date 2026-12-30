//! Exact top-level declaration blocks for the authored journal.
use super::*;

impl OwnedEditSession {
    /// The declaration at this block start, including its trivia up to its next sibling.
    pub fn declaration_at_start(&self, start: usize) -> Option<Owner> {
        let at = self
            .0
            .blocks
            .binary_search_by_key(&start, |block| block.start)
            .ok()?;
        Some(self.0.index.get(at)?.owner)
    }

    /// Each block includes its trailing whitespace and comments. Resolve the
    /// declaration slot against the authored project bound to this source.
    pub fn declaration_owners(&self) -> impl Iterator<Item = (Owner, Range<usize>)> + '_ {
        self.0
            .index
            .iter()
            .enumerate()
            .map(|(index, entry)| (entry.owner, self.0.block_range(index)))
    }
}
