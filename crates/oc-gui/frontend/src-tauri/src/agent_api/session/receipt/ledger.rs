//! A constant-size accounting record bounds receipt storage. Only its initial
//! migration reads the directory. A pending entry lets a later writer recover
//! either side of an interrupted atomic replacement from one file.
use super::recent::Summary;
use super::{Error, MAX_RECEIPTS, MAX_RESULT, MAX_TOTAL, Result, private_fs};
use serde::{Deserialize, Serialize};
use std::path::Path;

const NAME: &str = "ledger.json";
const MAX_LEDGER_BYTES: usize = 32 * 1024;
const PER_KIND: usize = 8;

#[derive(Default, Serialize, Deserialize)]
struct Ledger {
    count: usize,
    bytes: u64,
    pending: Option<Pending>,
    #[serde(default)]
    recent: Vec<Summary>,
}

#[derive(Serialize, Deserialize)]
struct Pending {
    entry: String,
    previous: Option<u64>,
    size: u64,
    #[serde(default)]
    summary: Option<Summary>,
    #[serde(default)]
    replacement_hash: Option<String>,
}

fn io(_: std::io::Error) -> Error {
    Error::SessionStore
}

fn length(path: &Path) -> Result<Option<u64>> {
    match path.symlink_metadata() {
        Ok(meta) if meta.is_file() => Ok(Some(meta.len())),
        Ok(_) => Err(Error::SessionStore),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(io(error)),
    }
}

impl Ledger {
    fn read(dir: &Path) -> Result<Self> {
        let path = dir.join(NAME);
        let mut ledger = if length(&path)?.is_some() {
            let bytes = private_fs::read_private(&path, MAX_LEDGER_BYTES).map_err(io)?;
            serde_json::from_slice::<Self>(&bytes).map_err(|_| Error::SessionStore)?
        } else {
            Self::migrate(dir)?
        };
        if let Some(pending) = ledger.pending.take() {
            if !crate::project_data::is_sha256(&pending.entry) {
                return Err(Error::SessionStore);
            }
            let current = length(&dir.join(&pending.entry))?;
            if current == Some(pending.size) {
                // A crash before a same-size replacement leaves accounting
                // unchanged. Only publish its new outcome if the bytes match.
                let published = match pending.replacement_hash {
                    None => true,
                    Some(hash) => {
                        let bytes =
                            private_fs::read_private(&dir.join(&pending.entry), MAX_RESULT + 4096)
                                .map_err(io)?;
                        super::digest(bytes) == hash
                    }
                };
                if published && let Some(summary) = pending.summary {
                    if super::digest(&summary.id) != pending.entry {
                        return Err(Error::SessionStore);
                    }
                    let mut kept = 0;
                    ledger.recent.retain(|item| {
                        if item.id == summary.id {
                            return false;
                        }
                        if item.edit != summary.edit {
                            return true;
                        }
                        kept += 1;
                        kept < PER_KIND
                    });
                    ledger.recent.insert(0, summary);
                }
                ledger.count = ledger
                    .count
                    .checked_add(usize::from(pending.previous.is_none()))
                    .ok_or(Error::SessionStore)?;
                ledger.bytes = ledger
                    .bytes
                    .checked_sub(pending.previous.unwrap_or(0))
                    .and_then(|bytes| bytes.checked_add(pending.size))
                    .ok_or(Error::SessionStore)?;
            } else if current != pending.previous {
                return Err(Error::SessionStore);
            }
        }
        if ledger.count > MAX_RECEIPTS
            || ledger.bytes > MAX_TOTAL
            || ledger.recent.len() > 2 * PER_KIND
        {
            return Err(Error::TooLarge);
        }
        Ok(ledger)
    }

    fn migrate(dir: &Path) -> Result<Self> {
        let mut ledger = Self::default();
        for (index, item) in std::fs::read_dir(dir).map_err(io)?.enumerate() {
            if index >= MAX_RECEIPTS + 32 {
                return Err(Error::TooLarge);
            }
            let item = item.map_err(io)?;
            let name = item.file_name();
            let name = name.to_str().ok_or(Error::SessionStore)?;
            if name == "reads" || (name.starts_with('.') && name.ends_with(".tmp")) {
                continue;
            }
            if !crate::project_data::is_sha256(name) {
                return Err(Error::SessionStore);
            }
            ledger.count += 1;
            ledger.bytes = ledger
                .bytes
                .saturating_add(length(&item.path())?.ok_or(Error::SessionStore)?);
        }
        Ok(ledger)
    }
}

pub(super) fn recent(dir: &Path) -> Result<Vec<Summary>> {
    // Discovery never enumerates a directory of unindexed receipts.
    if length(&dir.join(NAME))?.is_none() {
        return Ok(Vec::new());
    }
    Ok(Ledger::read(dir)?.recent)
}

/// The conversation process lock serializes accounting and the request file
/// write across processes. The intent remains valid after either outcome.
pub(super) fn write(path: &Path, data: &[u8], new: bool, summary: Option<Summary>) -> Result<()> {
    let dir = path.parent().ok_or(Error::SessionStore)?;
    private_fs::ensure_dir(dir).map_err(io)?;
    let accounting_path = dir.join(NAME);
    if length(&accounting_path)?.is_none() {
        // Publish the terminal directory itself before its first receipt.
        crate::file_rename::sync_parent(dir).map_err(io)?;
    }
    let mut ledger = Ledger::read(dir)?;
    let previous = length(path)?;
    if new != previous.is_none() {
        return Err(Error::Indeterminate);
    }
    let other = ledger
        .bytes
        .checked_sub(previous.unwrap_or(0))
        .ok_or(Error::SessionStore)?;
    let available = MAX_TOTAL.saturating_sub(other);
    let size = data.len() as u64;
    if (new && (ledger.count == MAX_RECEIPTS || available < MAX_RESULT as u64 + 4096))
        || available < size
    {
        return Err(Error::TooLarge);
    }
    ledger.pending = Some(Pending {
        entry: path
            .file_name()
            .and_then(|name| name.to_str())
            .ok_or(Error::SessionStore)?
            .to_owned(),
        previous,
        size,
        replacement_hash: (previous == Some(size) && summary.is_some())
            .then(|| super::digest(data)),
        summary,
    });
    let accounting = serde_json::to_vec(&ledger).map_err(|_| Error::SessionStore)?;
    if accounting.len() > MAX_LEDGER_BYTES {
        return Err(Error::TooLarge);
    }
    let publish = crate::file_rename::replace_durable;
    private_fs::write_atomic_with_publish(&accounting_path, &accounting, publish).map_err(io)?;
    private_fs::write_atomic_with_publish(path, data, publish).map_err(io)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn same_size_replacement_only_advertises_a_published_outcome() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        let path = dir.join(super::super::digest("trial"));
        let summary = |state| {
            serde_json::from_value(serde_json::json!({
                "id":"trial","scope":"fixture","tools":["project_get"],"edit":false,"state":state
            }))
            .unwrap()
        };
        write(&path, b"first", true, Some(summary("started"))).unwrap();
        write(&path, b"later", false, Some(summary("succeeded"))).unwrap();
        let state = || serde_json::to_value(recent(dir).unwrap()).unwrap()[0]["state"].clone();
        assert_eq!(state(), "succeeded");
        // Restore the bytes visible on the earlier side of the atomic rename.
        private_fs::write_atomic(&path, b"first").unwrap();
        assert_eq!(state(), "started");
        assert_eq!(Ledger::read(dir).unwrap().bytes, 5);
    }

    #[test]
    fn accounting_recovers_interrupted_updates_and_stays_bounded_near_capacity() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        for count in [1, 100, MAX_RECEIPTS - 1] {
            let dir = dir.join(count.to_string());
            std::fs::create_dir(&dir).unwrap();
            for item in 0..count {
                std::fs::write(dir.join(format!("{item:064x}")), b"a").unwrap();
            }
            let path = dir.join(format!("{count:064x}"));
            write(&path, b"reservation", true, None).unwrap();
            write(&path, b"reply", false, None).unwrap();
            let current = Ledger::read(&dir).unwrap();
            assert_eq!(current.count, count + 1);
            assert_eq!(current.bytes, count as u64 + 5);

            // With an established ledger, an unrelated directory entry
            // cannot make a routine update enumerate the legacy receipts.
            std::fs::write(dir.join("ignored-by-accounting"), b"").unwrap();
            write(&path, b"updated reply", false, None).unwrap();
            if count + 1 == MAX_RECEIPTS {
                assert_eq!(
                    write(
                        &dir.join(format!("{MAX_RECEIPTS:064x}")),
                        b"extra",
                        true,
                        None
                    ),
                    Err(Error::TooLarge)
                );
            }
            let mut pending = Ledger::read(&dir).unwrap();
            pending.pending = Some(Pending {
                entry: format!("{count:064x}"),
                previous: Some(13),
                size: 100,
                summary: None,
                replacement_hash: None,
            });
            std::fs::write(dir.join(NAME), serde_json::to_vec(&pending).unwrap()).unwrap();
            assert_eq!(Ledger::read(&dir).unwrap().bytes, count as u64 + 13);
        }
    }
}
