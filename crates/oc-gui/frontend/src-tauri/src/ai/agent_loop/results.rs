//! Full tool results behind a truncated preview, so `read_toolcall` can page
//! through them. Results are scoped to the conversation that produced them: a
//! page is never read from another conversation's calls.

use super::wire::{MAX_READ_CHARS, MAX_SENT_CHARS};
use crate::ai::sessions::continuity::{CALL_DIGEST, call_label};
use serde_json::{Value, json};
use std::collections::VecDeque;
use std::sync::{Arc, LazyLock, Mutex};

/// Results kept across every conversation; the oldest is evicted first.
pub const MAX_STORED_RESULTS: usize = 64;
/// Results one conversation keeps, so one busy conversation cannot evict the
/// pages every other one is still reading.
pub const MAX_RESULTS_PER_CONVERSATION: usize = 32;
/// A result larger than this is not kept; its preview says to query narrower.
pub const MAX_STORED_CHARS: usize = 2_000_000;
/// The memory every kept result shares, in bytes of text.
pub const MAX_STORED_BYTES: usize = 32 * 1024 * 1024;

/// The page selector as shown to the model. Legacy previews may name the raw
/// provider ID outside the reserved alias namespace.
#[derive(Clone, Copy)]
pub(super) enum CallSelector<'a> {
    Raw(&'a str),
    Alias(&'a str),
}

impl<'a> CallSelector<'a> {
    pub(super) fn parse(id: &'a str) -> Option<Self> {
        if let Some(hash) = id.strip_prefix(CALL_DIGEST) {
            (crate::project_data::is_sha256(hash)
                && !hash.bytes().any(|byte| byte.is_ascii_uppercase()))
            .then_some(Self::Alias(id))
        } else {
            (!id.is_empty()).then_some(Self::Raw(id))
        }
    }

    pub(super) fn matches(self, raw: &str) -> bool {
        match self {
            Self::Raw(id) => raw == id,
            Self::Alias(alias) => !raw.is_empty() && call_label(raw) == alias,
        }
    }
}

#[derive(Default)]
pub struct ResultStore {
    // A provider can reuse a call id. Only a saved result hash identifies the bytes.
    entries: VecDeque<(String, String, Arc<str>)>,
}

impl ResultStore {
    pub fn remember(&mut self, scope: &str, sha: &str, text: Arc<str>) {
        if text.chars().count() > MAX_STORED_CHARS {
            return;
        }
        self.entries
            .retain(|(owner, id, _)| !(owner == scope && id == sha));
        self.entries
            .push_back((scope.to_owned(), sha.to_owned(), text));
        // The conversation's own oldest result goes first while it holds more
        // than its share of the count or of the memory, so one busy
        // conversation pays for its own results; then the oldest of all goes,
        // until every bound holds. The result just kept is the last to go.
        let share = MAX_STORED_BYTES / (MAX_STORED_RESULTS / MAX_RESULTS_PER_CONVERSATION);
        while self.count_of(scope) > MAX_RESULTS_PER_CONVERSATION
            || (self.bytes() > MAX_STORED_BYTES
                && self.bytes_of(scope) > share
                && self.count_of(scope) > 1)
        {
            let oldest = self
                .entries
                .iter()
                .position(|(owner, _, _)| owner == scope)
                .unwrap_or(0);
            self.entries.remove(oldest);
        }
        while self.entries.len() > MAX_STORED_RESULTS || self.bytes() > MAX_STORED_BYTES {
            self.entries.pop_front();
        }
    }

    fn count_of(&self, scope: &str) -> usize {
        self.entries
            .iter()
            .filter(|(owner, _, _)| owner == scope)
            .count()
    }

    fn bytes_of(&self, scope: &str) -> usize {
        self.entries
            .iter()
            .filter(|(owner, _, _)| owner == scope)
            .map(|(_, _, text)| text.len())
            .sum()
    }

    fn bytes(&self) -> usize {
        self.entries.iter().map(|(_, _, text)| text.len()).sum()
    }

    /// Clone only the shared handle while holding the cache mutex.
    pub fn full(&self, scope: &str, sha: &str) -> Option<Arc<str>> {
        self.entries
            .iter()
            .find(|(owner, hash, _)| owner == scope && hash == sha)
            .map(|(_, _, text)| Arc::clone(text))
    }

    /// Drops one conversation's results, for a revert that cuts its calls.
    pub fn forget(&mut self, scope: &str) {
        self.entries.retain(|(owner, _, _)| owner != scope);
    }
}

/// Slice on character boundaries, outside the lock and without an entire UTF-32 copy.
pub fn page(
    text: Option<&str>,
    call: &str,
    offset: Option<f64>,
    limit: Option<f64>,
) -> Result<Value, Value> {
    let Some(text) = text else {
        return Err(unavailable());
    };
    let total = text.chars().count();
    let whole = |value: Option<f64>| value.filter(|n| n.is_finite()).map(|n| n.trunc());
    let start = whole(offset).unwrap_or(0.0).clamp(0.0, total as f64) as usize;
    let size = whole(limit)
        .filter(|n| *n >= 1.0)
        .unwrap_or(MAX_SENT_CHARS as f64)
        .min(MAX_READ_CHARS as f64) as usize;
    let end = (start + size).min(total);
    Ok(json!({
        "id": call_label(call),
        "offset": start,
        "limit": size,
        "total": total,
        "text": text.chars().skip(start).take(end - start).collect::<String>(),
    }))
}

pub(super) fn unavailable() -> Value {
    json!({"error":"No stored result for this tool call. Run a narrower query instead."})
}

pub static RESULTS: LazyLock<Mutex<ResultStore>> = LazyLock::new(Mutex::default);

/// Runs `f` on the process-wide store. A poisoned lock still holds valid data.
pub fn with_results<T>(f: impl FnOnce(&mut ResultStore) -> T) -> T {
    f(&mut RESULTS
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pages_are_scoped_bounded_and_evicted_oldest_first() {
        let mut store = ResultStore::default();
        store.remember("s1", "c1", "abcdef".into());
        let first = page(
            store.full("s1", "c1").as_deref(),
            "id",
            Some(2.0),
            Some(3.0),
        )
        .unwrap();
        assert_eq!(
            (first["text"].as_str(), first["total"].as_u64()),
            (Some("cde"), Some(6))
        );
        assert_eq!(store.full("s1", "c1").as_deref(), Some("abcdef"));
        assert_eq!(
            store.full("s2", "c1"),
            None,
            "another conversation sees nothing"
        );
        assert!(
            page(store.full("s2", "c1").as_deref(), "id", None, None).is_err(),
            "another conversation reads nothing"
        );
        let past = page(
            store.full("s1", "c1").as_deref(),
            "id",
            Some(99.0),
            Some(1e9),
        )
        .unwrap();
        assert_eq!(
            (past["text"].as_str(), past["limit"].as_u64()),
            (Some(""), Some(MAX_READ_CHARS as u64))
        );
        for index in 0..MAX_RESULTS_PER_CONVERSATION {
            store.remember("s1", &format!("n{index}"), "x".into());
        }
        assert!(page(store.full("s1", "c1").as_deref(), "id", None, None).is_err());
        store.forget("s1");
        assert!(store.full("s1", "n31").is_none());
    }

    #[test]
    fn one_conversation_cannot_evict_another_and_memory_is_bounded_in_bytes() {
        let mut store = ResultStore::default();
        store.remember("quiet", "kept", "q".into());
        for index in 0..MAX_STORED_RESULTS * 2 {
            store.remember("busy", &format!("n{index}"), "x".into());
        }
        assert!(store.full("quiet", "kept").is_some());
        assert_eq!(
            store
                .entries
                .iter()
                .filter(|(owner, _, _)| owner == "busy")
                .count(),
            MAX_RESULTS_PER_CONVERSATION
        );
        // Multi-byte text is counted in bytes, not characters.
        let mut store = ResultStore::default();
        let wide: Arc<str> = "\u{4e2d}".repeat(MAX_STORED_CHARS).into();
        for index in 0..MAX_STORED_RESULTS {
            store.remember(&format!("s{index}"), "c", wide.clone());
        }
        assert!(store.bytes() <= MAX_STORED_BYTES);
        assert!(!store.entries.is_empty());
    }

    #[test]
    fn a_conversation_over_its_share_of_memory_evicts_its_own_results_first() {
        let mut store = ResultStore::default();
        store.remember("quiet", "c", "small".into());
        // Six results of about 6 MB each pass the 32 MiB bound.
        let large: Arc<str> = "\u{4e2d}".repeat(MAX_STORED_CHARS).into();
        for index in 0..6 {
            store.remember("busy", &format!("c{index}"), large.clone());
        }
        assert!(store.bytes() <= MAX_STORED_BYTES);
        assert_eq!(store.full("quiet", "c").as_deref(), Some("small"));
        assert!(store.full("busy", "c5").is_some(), "the newest stays");
        assert!(store.full("busy", "c0").is_none(), "the busy one pays");
    }
}
