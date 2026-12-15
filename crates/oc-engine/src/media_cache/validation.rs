//! A direct seek must still reject unreadable or invalid earlier media.
//! It needs the native length for each placement, not necessarily the PCM.
//! Only this preflight can consume a checked length. A width probe or later
//! audible use always goes through ordinary source preparation.

use super::{MediaCache, audio_clip, source_version, source_window};
use crate::clip_pcm::{ClipCancellation, ClipPreparationError};
use oc_dsl::ast::AudioSourceSlice;
use std::{fs::Metadata, path::Path};

pub(super) struct Checked {
    version: Metadata,
    rate: u32,
    frames: usize,
}

// In addition to the regular canonical path, length and mtime, notice a
// replacement with restored timestamps or a Unix permissions change.
fn unchanged(a: &Metadata, b: &Metadata) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        a.dev() == b.dev()
            && a.ino() == b.ino()
            && a.ctime() == b.ctime()
            && a.ctime_nsec() == b.ctime_nsec()
    }
    #[cfg(not(unix))]
    {
        a.created()
            .is_ok_and(|stamp| b.created().ok() == Some(stamp))
            && a.permissions().readonly() == b.permissions().readonly()
    }
}

impl MediaCache {
    pub(crate) fn earlier_frames(
        &self,
        path: &Path,
        rate: u32,
        slice: Option<AudioSourceSlice>,
        cancellation: ClipCancellation<'_>,
    ) -> Result<usize, ClipPreparationError> {
        if rate == 0 {
            return Err("resample rates must be positive".into());
        }
        // A clear during the shortcut also retires a later full decode
        // for this request. It may still serve this caller.
        let generation = self.generation.current();
        let (native_rate, frames) = match self.earlier_native(path, generation, cancellation)? {
            Some(info) => info,
            None => {
                let entry = self.decode_at_generation(path, generation, cancellation)?;
                (entry.sample_rate(), entry.frames())
            }
        };
        Ok(source_window(native_rate, frames, slice, rate)?.1)
    }

    fn earlier_native(
        &self,
        path: &Path,
        generation: u64,
        cancellation: ClipCancellation<'_>,
    ) -> Result<Option<(u32, usize)>, ClipPreparationError> {
        cancellation.check()?;
        let (key, version) = source_version(path)?;
        let hit = || {
            if let Some(entry) = self.memory_hit(&key) {
                return Some((entry.sample_rate(), entry.frames()));
            }
            let inner = self.lock_inner();
            let checked = inner.validated.get(&key)?;
            unchanged(&checked.version, &version).then_some((checked.rate, checked.frames))
        };
        if let Some(info) = hit() {
            return Ok(Some(info));
        }
        // Bound both the number of records and the heap owned by each path.
        // With a small or disabled cache keep the regular preparation policy.
        let limit = (self.memory_cap / (256 * 1024)).min(512);
        if limit == 0 || key.path.as_os_str().len() > 1024 || !version.is_file() {
            return Ok(None);
        }
        let gate = self.decode_gates.for_key(&key);
        let _guard = cancellation.lock(&gate)?;
        // Another reader may have finished and the path may have changed
        // while we waited. Check the requested path before using its result
        // or opening what used to be the canonical target.
        let (now, after_wait) = source_version(path)?;
        if now != key || !unchanged(&version, &after_wait) {
            return Ok(None);
        }
        if let Some(info) = hit() {
            return Ok(Some(info));
        }
        // Leave existing persistent entries to the regular disk reader.
        if self.disk_cap > 0 && self.disk_path(&key).is_some_and(|path| path.exists()) {
            return Ok(None);
        }
        let Some((rate, frames)) = audio_clip::inspect_earlier_audio(&key.path, cancellation)?
        else {
            return Ok(None);
        };
        cancellation.check()?;
        // Do not certify a path replaced between the initial stat and open.
        let (current, metadata) = source_version(path)?;
        if current != key || !unchanged(&version, &metadata) {
            return Ok(None);
        }
        if let Some(_commit) = self.generation.accept(generation) {
            let mut inner = self.lock_inner();
            if inner.validated.len() >= limit {
                inner.validated.clear();
            }
            inner.validated.insert(
                key,
                Checked {
                    version,
                    rate,
                    frames,
                },
            );
        }
        Ok(Some((rate, frames)))
    }
}

#[cfg(test)]
mod tests;
