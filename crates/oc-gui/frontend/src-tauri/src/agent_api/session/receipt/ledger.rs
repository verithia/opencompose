//! A constant-size accounting record bounds receipt storage. Only its initial
//! migration reads the directory. A pending entry lets a later writer recover
//! the exact live length after any phase of the same invocation. The session
//! lock excludes other writers until a new entry takes over the reservation.
use super::{Error, MAX_RECEIPTS, MAX_RESULT, MAX_TOTAL, Result, private_fs};
use serde::{Deserialize, Serialize};
use std::path::Path;

const NAME: &str = "ledger.json";

#[derive(Default, Serialize, Deserialize)]
struct Ledger {
    count: usize,
    bytes: u64,
    pending: Option<Pending>,
}

#[derive(Serialize, Deserialize)]
struct Pending {
    entry: String,
    previous: Option<u64>,
    size: u64,
    // Legacy intents allowed exactly one replacement length.
    #[serde(default)]
    allowance: Option<u64>,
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
            let bytes = private_fs::read_private(&path, 1024).map_err(io)?;
            serde_json::from_slice::<Self>(&bytes).map_err(|_| Error::SessionStore)?
        } else {
            Self::migrate(dir)?
        };
        if let Some(pending) = &ledger.pending {
            if !crate::project_data::is_sha256(&pending.entry) {
                return Err(Error::SessionStore);
            }
            let current = length(&dir.join(&pending.entry))?;
            if let Some(actual) = current
                && (actual == pending.size
                    || pending.allowance.is_some_and(|limit| actual <= limit))
            {
                ledger.count = ledger
                    .count
                    .checked_add(usize::from(pending.previous.is_none()))
                    .ok_or(Error::SessionStore)?;
                ledger.bytes = ledger
                    .bytes
                    .checked_sub(pending.previous.unwrap_or(0))
                    .and_then(|bytes| bytes.checked_add(actual))
                    .ok_or(Error::SessionStore)?;
            } else if current != pending.previous {
                return Err(Error::SessionStore);
            }
        }
        if ledger.count > MAX_RECEIPTS || ledger.bytes > MAX_TOTAL {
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

/// The conversation process lock serializes accounting and the request file
/// write across processes. The intent remains valid after either outcome.
pub(super) fn write(path: &Path, data: &[u8], new: bool) -> Result<()> {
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
    let max_record = MAX_RESULT as u64 + 4096;
    if (new && (ledger.count == MAX_RECEIPTS || available < max_record))
        || size > available.min(max_record)
    {
        return Err(Error::TooLarge);
    }
    let entry = path
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or(Error::SessionStore)?;
    let publish = crate::file_rename::replace_durable;
    // The intent stores totals *before* this entry changed. Any later phase
    // under the same reservation can replace the entry directly. Each read
    // settles the intent from the live file, never from an assumed phase.
    let covered = !new
        && ledger.pending.as_ref().is_some_and(|intent| {
            intent.entry == entry && intent.allowance.is_some_and(|limit| size <= limit)
        });
    if !covered {
        ledger.pending = Some(Pending {
            entry: entry.to_owned(),
            previous,
            size,
            allowance: Some(available.min(max_record)),
        });
        let accounting = serde_json::to_vec(&ledger).map_err(|_| Error::SessionStore)?;
        private_fs::write_atomic_with_publish(&accounting_path, &accounting, publish)
            .map_err(io)?;
    }
    private_fs::write_atomic_with_publish(path, data, publish).map_err(io)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_intent_covers_all_phases_and_recovery_charges_only_live_bytes() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        let first = dir.join(format!("{:064x}", 1));
        let second = dir.join(format!("{:064x}", 2));
        write(&first, b"reserved", true).unwrap();
        let intent = std::fs::read(dir.join(NAME)).unwrap();
        for phase in ["started", "committed preview", "done"] {
            write(&first, phase.as_bytes(), false).unwrap();
            assert_eq!(std::fs::read(dir.join(NAME)).unwrap(), intent);
            let recovered = Ledger::read(dir).unwrap();
            assert_eq!((recovered.count, recovered.bytes), (1, phase.len() as u64));
        }
        write(&second, b"next", true).unwrap();
        write(&first, b"recovered", false).unwrap();
        let recovered = Ledger::read(dir).unwrap();
        assert_eq!((recovered.count, recovered.bytes), (2, 13));
        assert_eq!(write(&first, b"duplicate", true), Err(Error::Indeterminate));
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
            write(&path, b"reservation", true).unwrap();
            write(&path, b"reply", false).unwrap();
            let current = Ledger::read(&dir).unwrap();
            assert_eq!(current.count, count + 1);
            assert_eq!(current.bytes, count as u64 + 5);

            // With an established ledger, an unrelated directory entry
            // cannot make a routine update enumerate the legacy receipts.
            std::fs::write(dir.join("ignored-by-accounting"), b"").unwrap();
            write(&path, b"updated reply", false).unwrap();
            if count + 1 == MAX_RECEIPTS {
                assert_eq!(
                    write(&dir.join(format!("{MAX_RECEIPTS:064x}")), b"extra", true),
                    Err(Error::TooLarge)
                );
            }
            let mut pending = Ledger::read(&dir).unwrap();
            pending.pending = Some(Pending {
                entry: format!("{count:064x}"),
                previous: Some(13),
                size: 100,
                allowance: None,
            });
            std::fs::write(dir.join(NAME), serde_json::to_vec(&pending).unwrap()).unwrap();
            assert_eq!(Ledger::read(&dir).unwrap().bytes, count as u64 + 13);
        }
    }
}
