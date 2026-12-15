//! Durable reservations and compact mutation results. Large, reproducible
//! reads have their own cache so inspecting a project cannot exhaust write
//! storage. Eviction never releases an id for a second execution.
use super::{Binding, Error, Result, Store, Value, json, policy::Call};
use crate::tool_registry::ToolId;
use oc_audio::private_fs;
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};

pub(super) const MAX_RESULT: usize = 12 * 1024 * 1024;
const MAX_RECEIPTS: usize = 4096;
const MAX_TOTAL: u64 = 128 * 1024 * 1024;
const READ_CACHE: u64 = 64 * 1024 * 1024;
const INLINE: usize = 8192;

fn digest(bytes: impl AsRef<[u8]>) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

#[cfg(test)]
thread_local! {
    pub(super) static BEFORE_READ: std::cell::Cell<Option<Box<dyn FnOnce()>>> = const { std::cell::Cell::new(None) };
}

struct Entry {
    path: PathBuf,
    scope: String,
}

impl Entry {
    fn new(store: &Store, binding: &Binding, id: &str) -> Result<Self> {
        if !crate::ai::agent_loop::host::valid_request_id(id) {
            return Err(Error::Arguments);
        }
        let (dir, _) = store.find(&binding.session).map_err(|_| Error::Binding)?;
        let dir = dir.join("terminal");
        if dir.symlink_metadata().is_ok_and(|m| !m.is_dir()) {
            return Err(Error::SessionStore);
        }
        let path = dir.join(digest(id));
        let scope =
            digest(json!([binding.workspace, binding.project, binding.session]).to_string());
        Ok(Self { path, scope })
    }

    fn load(&self, hash: Option<&str>, authorize: impl Fn(ToolId) -> Result<()>) -> Result<Value> {
        #[cfg(test)]
        if let Some(signal) = BEFORE_READ.take() {
            signal();
        }
        let bytes = private_fs::read_private(&self.path, MAX_RESULT + 4096)
            .map_err(|_| Error::Indeterminate)?;
        let mut entry: Value = serde_json::from_slice(&bytes).map_err(|_| Error::Indeterminate)?;
        if entry["scope"] != self.scope {
            return Err(Error::Binding);
        }
        if hash.is_some_and(|hash| entry["hash"] != hash) {
            return Err(Error::RequestConflict);
        }
        let tools = entry["tools"].as_array().ok_or(Error::Indeterminate)?;
        for name in tools {
            authorize(
                name.as_str()
                    .and_then(ToolId::parse)
                    .ok_or(Error::Unavailable)?,
            )?;
        }
        if let Some(key) = entry["cache"].as_str() {
            if !crate::project_data::is_sha256(key) {
                return Err(Error::Indeterminate);
            }
            let bytes = private_fs::read_private(&self.cache()?.join(key), MAX_RESULT)
                .map_err(|_| Error::ResultExpired)?;
            if digest(&bytes) != key {
                return Err(Error::Indeterminate);
            }
            return serde_json::from_slice(&bytes).map_err(|_| Error::Indeterminate);
        }
        if entry["reply"]["ok"].is_boolean() {
            Ok(entry["reply"].take())
        } else {
            Err(Error::Indeterminate)
        }
    }

    fn cache(&self) -> Result<PathBuf> {
        Ok(self.path.parent().ok_or(Error::SessionStore)?.join("reads"))
    }
}

fn cache_read(dir: &Path, bytes: &[u8], limit: u64) -> Result<String> {
    if dir.symlink_metadata().is_ok_and(|m| !m.is_dir()) {
        return Err(Error::SessionStore);
    }
    let io = |_| Error::SessionStore;
    private_fs::ensure_dir(dir).map_err(io)?;
    let key = digest(bytes);
    let mut files = vec![];
    let mut used = bytes.len() as u64;
    for (i, file) in std::fs::read_dir(dir).map_err(io)?.enumerate() {
        if i >= MAX_RECEIPTS {
            return Err(Error::TooLarge);
        }
        let file = file.map_err(io)?;
        if file.file_name() == key.as_str() {
            continue;
        }
        if !file.file_type().map_err(io)?.is_file()
            || !file
                .file_name()
                .to_str()
                .is_some_and(crate::project_data::is_sha256)
        {
            return Err(Error::SessionStore);
        }
        let meta = file.metadata().map_err(io)?;
        used = used.saturating_add(meta.len());
        files.push((meta.modified().map_err(io)?, meta.len(), file.path()));
    }
    files.sort_unstable();
    for (_, size, path) in files {
        if used <= limit {
            break;
        }
        std::fs::remove_file(path).map_err(io)?;
        used = used.saturating_sub(size);
    }
    private_fs::write_atomic(&dir.join(&key), bytes).map_err(io)?;
    Ok(key)
}

pub(super) fn read(
    store: &Store,
    binding: &Binding,
    id: &str,
    authorize: impl Fn(ToolId) -> Result<()>,
) -> Result<Value> {
    let entry = Entry::new(store, binding, id)?;
    if !entry.path.try_exists().map_err(|_| Error::SessionStore)? {
        return Err(Error::NotFound);
    }
    entry.load(None, authorize)
}

pub(super) struct Receipt {
    entry: Entry,
    record: Value,
    cacheable: bool,
    pub completed: Option<Value>,
}

impl Receipt {
    pub fn reserve(
        store: &Store,
        binding: &Binding,
        id: &str,
        calls: &[Call],
        authorize: impl Fn(ToolId) -> Result<()>,
    ) -> Result<Self> {
        if calls.is_empty() || calls.len() > 16 {
            return Err(Error::Arguments);
        }
        let entry = Entry::new(store, binding, id)?;
        let hash = digest(json!(calls).to_string());
        let tools = calls.iter().filter_map(Call::identity).collect::<Vec<_>>();
        let cacheable =
            tools.len() == 1 && !tools[0].metadata().mutation && tools[0] != ToolId::AuditionRange;
        let record = json!({"hash":hash,"scope":entry.scope,"tools":tools.iter().map(|id|id.name()).collect::<Vec<_>>()});
        if entry.path.try_exists().map_err(|_| Error::SessionStore)? {
            let completed = Some(entry.load(Some(&hash), authorize)?);
            return Ok(Self {
                entry,
                record,
                cacheable,
                completed,
            });
        }
        let dir = entry.path.parent().ok_or(Error::SessionStore)?;
        let io = |_| Error::SessionStore;
        private_fs::ensure_dir(dir).map_err(io)?;
        let mut used = 0u64;
        let mut count = 0;
        for file in std::fs::read_dir(dir).map_err(io)? {
            let file = file.map_err(io)?;
            if file.file_name() == "reads" {
                continue;
            }
            count += 1;
            used = used.saturating_add(file.metadata().map_err(io)?.len());
            if count >= MAX_RECEIPTS || used.saturating_add(MAX_RESULT as u64 + 4096) > MAX_TOTAL {
                return Err(Error::TooLarge);
            }
        }
        // The exclusive conversation lock and process-local request slot
        // serialize this check and durable reservation across all clients.
        private_fs::write_atomic(&entry.path, record.to_string().as_bytes()).map_err(io)?;
        Ok(Self {
            entry,
            record,
            cacheable,
            completed: None,
        })
    }

    pub fn finish(mut self, reply: Value) -> Result<Value> {
        if self.cacheable && reply.to_string().len() > INLINE {
            let key = cache_read(
                &self.entry.cache()?,
                reply.to_string().as_bytes(),
                READ_CACHE,
            )?;
            self.record["cache"] = json!(key);
        } else {
            self.record["reply"] = reply.clone();
        }
        let bytes = self.record.to_string();
        if bytes.len() > MAX_RESULT + 4096 {
            return Err(Error::Indeterminate);
        }
        private_fs::write_atomic(&self.entry.path, bytes.as_bytes())
            .map_err(|_| Error::Indeterminate)?;
        Ok(reply)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn evicting_large_reads_preserves_reserved_ids_and_never_replays() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join("reads");
        let first = cache_read(&dir, b"123", 5).unwrap();
        let second = cache_read(&dir, b"789", 5).unwrap();
        assert!(!dir.join(&first).exists());
        assert_eq!(std::fs::read(dir.join(second)).unwrap(), b"789");
        let entry = Entry {
            path: root.path().join("id"),
            scope: "scope".into(),
        };
        private_fs::write_atomic(
            &entry.path,
            json!({"scope":"scope","tools":["project_get"],"cache":first})
                .to_string()
                .as_bytes(),
        )
        .unwrap();
        assert_eq!(entry.load(None, |_| Ok(())), Err(Error::ResultExpired));
        assert!(entry.path.exists());
    }
}
