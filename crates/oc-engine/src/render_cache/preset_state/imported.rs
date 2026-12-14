//! Imported processor-state materialization with bounded retained cache storage.

use super::MAX_STATE_BYTES;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::SystemTime;

type StateKey = (PathBuf, Option<SystemTime>, [u8; 32]);
const CACHE_ENTRIES: usize = 64;
const CACHE_BYTES: usize = 128 * 1024 * 1024;

// A converted component cannot change while retained. Only the source file
// needs rechecking on a cache hit. Share its processor digest across outputs
// and avoid hashing the component at all on non-rendering editor requests.
#[derive(Clone)]
struct Component {
    bytes: Arc<Vec<u8>>,
    digest: Arc<OnceLock<[u8; 32]>>,
}
impl Component {
    fn new(bytes: Arc<Vec<u8>>) -> Self {
        Self {
            bytes,
            digest: Arc::default(),
        }
    }

    fn digest(&self) -> [u8; 32] {
        *self
            .digest
            .get_or_init(|| oc_host::plugin_state_io::state_digest(&self.bytes))
    }
}

struct ImportedStateCache {
    entries: HashMap<StateKey, Component>,
    retained_bytes: usize,
    max_entries: usize,
    max_bytes: usize,
}
impl ImportedStateCache {
    fn new(max_entries: usize, max_bytes: usize) -> Self {
        Self {
            entries: HashMap::new(),
            retained_bytes: 0,
            max_entries,
            max_bytes,
        }
    }
    fn insert(&mut self, key: StateKey, value: Component) {
        if value.bytes.capacity() > self.max_bytes || self.max_entries == 0 {
            return;
        }
        if let Some(old) = self.entries.remove(&key) {
            self.retained_bytes -= old.bytes.capacity();
        }
        if self.entries.len() >= self.max_entries
            || self
                .retained_bytes
                .checked_add(value.bytes.capacity())
                .is_none_or(|total| total > self.max_bytes)
        {
            self.entries.clear();
            self.retained_bytes = 0;
        }
        self.retained_bytes += value.bytes.capacity();
        self.entries.insert(key, value);
    }
}
static CACHE: OnceLock<Mutex<ImportedStateCache>> = OnceLock::new();

pub(super) fn imported_vst3_state(
    path: &str,
    resource_root: Option<&Path>,
    stamps: Option<&mut super::VstStateFiles>,
) -> Result<Arc<Vec<u8>>, String> {
    let resolved = super::resolve_state_resource_path(path, resource_root);
    let file =
        oc_host::plugin_state_io::StateFile::open(&resolved, MAX_STATE_BYTES).map_err(|error| {
            format!(
                "failed to read preset state file '{path}' (resolved to '{}'): {error}",
                resolved.display()
            )
        })?;
    let modified = file.metadata().modified().ok();
    let bytes = file.read().map_err(|error| {
        format!(
            "failed to read preset state file '{path}' (resolved to '{}'): {error}",
            resolved.display()
        )
    })?;
    let stored = oc_host::plugin_state_io::state_digest(&bytes);
    let key = (resolved.clone(), modified, stored);
    let cache =
        CACHE.get_or_init(|| Mutex::new(ImportedStateCache::new(CACHE_ENTRIES, CACHE_BYTES)));
    // Keep retention conditional on a timestamp. Release the lock before
    // digesting processor bytes or running the conversion.
    let cached = modified.and_then(|_| {
        cache
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .entries
            .get(&key)
            .cloned()
    });
    if let Some(found) = cached {
        if let Some(stamps) = stamps {
            stamps.record(
                resolved,
                stored,
                super::StateSource::Imported,
                found.digest(),
            )?;
        }
        return Ok(found.bytes);
    }
    let state = oc_synth::synth::foreign_preset::ForeignPreset::parse(&bytes)?.to_vst3_state()?;
    if state.len() > MAX_STATE_BYTES {
        return Err(format!(
            "imported processor state exceeds the {MAX_STATE_BYTES}-byte limit"
        ));
    }
    let component = Component::new(Arc::new(state));
    if let Some(stamps) = stamps {
        stamps.record(
            resolved,
            stored,
            super::StateSource::Imported,
            component.digest(),
        )?;
    }
    if modified.is_some() {
        cache
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .insert(key, component.clone());
    }
    Ok(component.bytes)
}

#[cfg(test)]
mod tests {
    use super::*;
    fn key(name: &str) -> StateKey {
        (PathBuf::from(name), None, [0; 32])
    }
    #[test]
    fn imported_state_cache_retention_is_bounded_by_bytes_and_entries() {
        let mut cache = ImportedStateCache::new(2, 8);
        cache.insert(key("one"), Component::new(Arc::new(vec![0; 5])));
        cache.insert(key("two"), Component::new(Arc::new(vec![0; 4])));
        assert_eq!(cache.entries.len(), 1);
        assert_eq!(cache.retained_bytes, 4);
        cache.insert(key("two"), Component::new(Arc::new(vec![0; 3])));
        assert_eq!(cache.retained_bytes, 3);
        cache.insert(key("three"), Component::new(Arc::new(vec![0; 2])));
        assert_eq!(cache.entries.len(), 2);
        cache.insert(key("four"), Component::new(Arc::new(vec![0; 1])));
        assert_eq!(cache.entries.len(), 1);
        assert_eq!(cache.retained_bytes, 1);
        cache.insert(key("oversized"), Component::new(Arc::new(vec![0; 9])));
        assert_eq!(cache.entries.len(), 1);
        assert_eq!(cache.retained_bytes, 1);
        let mut reserved = Vec::with_capacity(9);
        reserved.push(0);
        cache.insert(key("reserved"), Component::new(Arc::new(reserved)));
        assert_eq!(cache.entries.len(), 1);
        assert_eq!(cache.retained_bytes, 1);
        assert_eq!(
            cache.retained_bytes,
            cache
                .entries
                .values()
                .map(|state| state.bytes.capacity())
                .sum::<usize>()
        );
    }
    #[test]
    fn imported_state_cache_distinguishes_subsecond_file_versions() {
        let mut cache = ImportedStateCache::new(2, 8);
        let first = (
            PathBuf::from("one"),
            Some(SystemTime::UNIX_EPOCH + std::time::Duration::from_nanos(1)),
            [1; 32],
        );
        let second = (
            PathBuf::from("one"),
            Some(SystemTime::UNIX_EPOCH + std::time::Duration::from_nanos(2)),
            [1; 32],
        );
        cache.insert(first.clone(), Component::new(Arc::new(vec![1])));
        cache.insert(second.clone(), Component::new(Arc::new(vec![2])));
        assert_eq!(cache.entries[&first].bytes.as_slice(), [1]);
        assert_eq!(cache.entries[&second].bytes.as_slice(), [2]);
    }
}
