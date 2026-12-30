//! Durable reservations and compact mutation results. Large, reproducible
//! reads have their own cache so inspecting a project cannot exhaust write
//! storage. Eviction never releases an id for a second execution.
use super::{
    Binding, Deserialize, Error, Result, Serialize, Store, Value, json,
    outcome::{Commit, Stage},
    policy::Call,
};
use crate::tool_registry::ToolId;
use oc_audio::private_fs;
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};

mod ledger;
mod recent;

pub(super) use recent::list as recent;

pub(super) use super::MAX_RESULT_BYTES as MAX_RESULT;
const MAX_RECEIPTS: usize = 4096;
const MAX_TOTAL: u64 = 128 * 1024 * 1024;
const READ_CACHE: u64 = 64 * 1024 * 1024;
const INLINE: usize = 8192;

fn digest(bytes: impl AsRef<[u8]>) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

#[cfg(test)]
thread_local! {
    pub(super) static FAIL_ACK: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    pub(super) static BEFORE_READ: std::cell::Cell<Option<Box<dyn FnOnce()>>> = const { std::cell::Cell::new(None) };
}

#[derive(Debug, Clone, Copy, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
enum Phase {
    Reserved,
    Started,
}

#[derive(Deserialize, Serialize)]
struct Record {
    // A cached or transient reply can differ from what the caller saw.
    // Publish the discovery hint atomically with the corresponding phase.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    discovery: Option<recent::State>,
    hash: String,
    scope: String,
    tools: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    phase: Option<Phase>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    committed: Option<Commit>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    cache: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    reply: Option<Value>,
}

fn scope(binding: &Binding) -> String {
    digest(json!([binding.workspace, binding.project, binding.session]).to_string())
}

fn authorize_tools(names: &[String], authorize: impl Fn(ToolId) -> Result<()>) -> Result<()> {
    if names.len() > 16 {
        return Err(Error::Indeterminate);
    }
    for name in names {
        authorize(ToolId::parse(name).ok_or(Error::Unavailable)?)?;
    }
    Ok(())
}

fn directory(store: &Store, binding: &Binding) -> Result<PathBuf> {
    let (dir, _) = store.find(&binding.session).map_err(|_| Error::Binding)?;
    let dir = dir.join("terminal");
    if dir.symlink_metadata().is_ok_and(|m| !m.is_dir()) {
        return Err(Error::SessionStore);
    }
    Ok(dir)
}

struct Entry {
    id: String,
    path: PathBuf,
    scope: String,
}

impl Entry {
    fn new(store: &Store, binding: &Binding, id: &str) -> Result<Self> {
        if !crate::ai::agent_loop::host::valid_request_id(id) {
            return Err(Error::Arguments);
        }
        let path = directory(store, binding)?.join(digest(id));
        Ok(Self {
            id: id.to_owned(),
            path,
            scope: scope(binding),
        })
    }

    fn load(&self, hash: Option<&str>, authorize: impl Fn(ToolId) -> Result<()>) -> Result<Record> {
        #[cfg(test)]
        if let Some(signal) = BEFORE_READ.take() {
            signal();
        }
        let bytes = private_fs::read_private(&self.path, MAX_RESULT + 4096)
            .map_err(|_| Error::Indeterminate)?;
        let entry: Record = serde_json::from_slice(&bytes).map_err(|_| Error::Indeterminate)?;
        if entry.scope != self.scope {
            return Err(Error::Binding);
        }
        authorize_tools(&entry.tools, authorize)?;
        if hash.is_some_and(|hash| entry.hash != hash) {
            return Err(Error::RequestConflict);
        }
        if entry
            .committed
            .as_ref()
            .is_some_and(|commit| !commit.reply.is_object())
        {
            return Err(Error::Indeterminate);
        }
        Ok(entry)
    }

    fn reply(&self, entry: &Record) -> Result<Option<Value>> {
        if let Some(key) = &entry.cache {
            if !crate::project_data::is_sha256(key) {
                return Err(Error::Indeterminate);
            }
            let bytes = private_fs::read_private(&self.cache()?.join(key), MAX_RESULT)
                .map_err(|_| Error::ResultExpired)?;
            if digest(&bytes) != *key {
                return Err(Error::Indeterminate);
            }
            return serde_json::from_slice(&bytes).map_err(|_| Error::Indeterminate);
        }
        if let Some(reply) = &entry.reply {
            if !reply["ok"].is_boolean() {
                return Err(Error::Indeterminate);
            }
            return Ok(Some(reply.clone()));
        }
        if entry.committed.is_some() || matches!(entry.phase, Some(Phase::Reserved)) {
            return Ok(None);
        }
        // Legacy reservations do not say whether execution already began.
        Err(Error::Indeterminate)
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
    let record = entry.load(None, authorize)?;
    if let Some(reply) = entry.reply(&record)? {
        return Ok(reply);
    }
    record
        .committed
        .as_ref()
        .map(|commit| commit.response(true, commit.acknowledged))
        .ok_or(Error::Indeterminate)
}

pub(super) struct Receipt {
    entry: Entry,
    record: Record,
    cacheable: bool,
    pub(super) recovering: bool,
    pub completed: Option<Value>,
}

impl Receipt {
    pub fn reserve(
        store: &Store,
        binding: &Binding,
        id: &str,
        calls: &[Call],
        batch: bool,
        authorize: impl Fn(ToolId) -> Result<()>,
    ) -> Result<Self> {
        if calls.is_empty() || calls.len() > 16 {
            return Err(Error::Arguments);
        }
        let entry = Entry::new(store, binding, id)?;
        // Multi-call invokes already carry batch semantics in the call count.
        let request = if batch && calls.len() == 1 {
            json!({"batch": calls})
        } else {
            json!(calls)
        };
        let hash = digest(request.to_string());
        let tools = calls.iter().filter_map(Call::identity).collect::<Vec<_>>();
        let cacheable =
            tools.len() == 1 && !tools[0].metadata().mutation && tools[0] != ToolId::AuditionRange;
        if entry.path.try_exists().map_err(|_| Error::SessionStore)? {
            let record = entry.load(Some(&hash), authorize)?;
            let completed = if record.committed.is_some() {
                None
            } else {
                entry.reply(&record)?
            };
            return Ok(Self {
                entry,
                record,
                cacheable,
                recovering: true,
                completed,
            });
        }
        let record = Record {
            discovery: None,
            hash,
            scope: entry.scope.clone(),
            tools: tools.iter().map(|id| id.name().to_owned()).collect(),
            phase: Some(Phase::Reserved),
            committed: None,
            cache: None,
            reply: None,
        };
        let mut receipt = Self {
            entry,
            record,
            cacheable,
            recovering: false,
            completed: None,
        };
        receipt.write(true)?;
        Ok(receipt)
    }

    pub fn start(&mut self) -> Result<()> {
        self.record.phase = Some(Phase::Started);
        self.write(false)
    }

    pub fn commit(&mut self, commit: Commit) -> Result<()> {
        self.record.phase = Some(Phase::Started);
        self.record.committed = Some(commit);
        // A failed marker can become an error reply. Never serialize the
        // unrecorded commit alongside it or a retry could resume its archive.
        self.write(false)
            .inspect_err(|_| self.record.committed = None)
    }

    pub fn committed(&self) -> Option<Commit> {
        self.record.committed.clone()
    }

    pub fn operation(&self) -> String {
        let key = self
            .entry
            .path
            .file_name()
            .and_then(|name| name.to_str())
            .expect("receipt id is a digest");
        digest(json!([self.entry.scope, key]).to_string())
    }

    fn write(&mut self, new: bool) -> Result<()> {
        self.write_with_summary(
            new,
            recent::Summary::from_receipt(self, self.record.reply.as_ref()),
        )
    }

    fn write_with_summary(&mut self, new: bool, summary: Option<recent::Summary>) -> Result<()> {
        self.record.discovery = summary.as_ref().map(|item| item.state);
        let bytes = serde_json::to_vec(&self.record).map_err(|_| Error::Indeterminate)?;
        if bytes.len() > MAX_RESULT + 4096 {
            return Err(Error::Indeterminate);
        }
        ledger::write(&self.entry.path, &bytes, new, summary)
    }

    pub fn acknowledge(mut self, mut commit: Commit, recorded: bool) -> Value {
        commit.acknowledged = Stage::Done;
        let reply = commit.response(true, commit.acknowledged);
        if commit.unfinished() {
            self.record.committed = Some(commit.clone());
            self.record.reply = None;
        } else {
            self.record.committed = None;
            self.record.reply = Some(reply.clone());
        }
        #[cfg(test)]
        if FAIL_ACK.replace(false) {
            return commit.response(recorded, Stage::Failed(Error::Indeterminate));
        }
        match self.write(false) {
            Ok(()) => reply,
            Err(_) => commit.response(recorded, Stage::Failed(Error::Indeterminate)),
        }
    }

    pub(super) fn finish_transient(mut self, reply: Value) -> Result<Value> {
        // A replay must never return trial audio or an expired preparation ID.
        self.record.reply = Some(Error::ResultExpired.reply());
        self.write_with_summary(false, recent::Summary::from_receipt(&self, Some(&reply)))
            .map_err(|_| Error::Indeterminate)?;
        Ok(reply)
    }

    pub fn finish(mut self, reply: Value) -> Result<Value> {
        #[cfg(test)]
        if FAIL_ACK.replace(false) {
            return Err(Error::Indeterminate);
        }
        let bytes = serde_json::to_vec(&reply).map_err(|_| Error::Indeterminate)?;
        if self.cacheable && bytes.len() > INLINE {
            let key = cache_read(&self.entry.cache()?, &bytes, READ_CACHE)?;
            self.record.cache = Some(key);
        } else {
            self.record.reply = Some(reply.clone());
        }
        self.write_with_summary(false, recent::Summary::from_receipt(&self, Some(&reply)))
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
            id: "id".into(),
            path: root.path().join("id"),
            scope: "scope".into(),
        };
        private_fs::write_atomic(
            &entry.path,
            json!({"hash":"hash","scope":"scope","tools":["project_get"],"cache":first})
                .to_string()
                .as_bytes(),
        )
        .unwrap();
        let record = entry.load(None, |_| Ok(())).unwrap();
        assert_eq!(entry.reply(&record), Err(Error::ResultExpired));
        assert!(entry.path.exists());
    }
}
