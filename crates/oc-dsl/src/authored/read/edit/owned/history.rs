//! Exact top-level declaration blocks for the authored journal.
use super::*;

impl OwnedEditSession {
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
