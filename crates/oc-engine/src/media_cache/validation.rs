//! A direct seek must still reject unreadable or invalid earlier media.
//! It needs the native length for each placement, not necessarily the PCM.
//! Only this preflight can consume a checked length. A width probe or later
//! audible use always goes through ordinary source preparation.

use super::{Header, MediaCache, MediaKey, audio_clip, media_key, source_window};
use crate::clip_pcm::{ClipCancellation, ClipPreparationError};
use oc_dsl::ast::AudioClip;
#[cfg(test)]
use oc_dsl::ast::AudioSourceSlice;
use std::{fs::File, path::Path};

pub(super) struct Checked {
    rate: u32,
    frames: usize,
}

impl MediaCache {
    fn cached_shape(&self, key: &MediaKey) -> Option<(u32, usize)> {
        if !cfg!(target_endian = "little") {
            return None;
        }
        let mut file = File::open(self.disk_path(key)?).ok()?;
        let length = file.metadata().ok()?.len();
        if length > self.disk_cap {
            return None;
        }
        let header = Header::read(&mut file, length)?;
        Some((header.sample_rate, header.frames))
    }

    #[cfg(test)]
    pub(crate) fn earlier_frames(
        &self,
        path: &Path,
        rate: u32,
        slice: Option<AudioSourceSlice>,
        cancellation: ClipCancellation<'_>,
    ) -> Result<usize, ClipPreparationError> {
        let (native_rate, frames) = self.earlier_shape(path, rate, cancellation)?;
        Ok(source_window(native_rate, frames, slice, rate)?.1)
    }

    pub(crate) fn earlier_clip_frames(
        &self,
        path: &Path,
        rate: u32,
        clip: &AudioClip,
        cancellation: ClipCancellation<'_>,
    ) -> Result<usize, ClipPreparationError> {
        let (native_rate, frames) = self.earlier_shape(path, rate, cancellation)?;
        crate::stretch::validate_source_anchors(clip, native_rate, frames)?;
        Ok(source_window(native_rate, frames, clip.source_slice, rate)?.1)
    }

    fn earlier_shape(
        &self,
        path: &Path,
        rate: u32,
        cancellation: ClipCancellation<'_>,
    ) -> Result<(u32, usize), ClipPreparationError> {
        if rate == 0 {
            return Err("resample rates must be positive".into());
        }
        // A clear during the shortcut also retires a later full decode
        // for this request. It may still serve this caller.
        let generation = self.generation.current();
        match self.earlier_native(path, generation, cancellation)? {
            Some(info) => Ok(info),
            None => {
                let entry = self.decode_at_generation(path, generation, cancellation)?;
                Ok((entry.sample_rate(), entry.frames()))
            }
        }
    }

    fn earlier_native(
        &self,
        path: &Path,
        generation: u64,
        cancellation: ClipCancellation<'_>,
    ) -> Result<Option<(u32, usize)>, ClipPreparationError> {
        cancellation.check()?;
        let key = media_key(path)?;
        let packed_shape = super::direct::ranged_wav(&key)?.map(|wav| (wav.rate(), wav.frames()));
        let hit = || {
            if let Some(entry) = self.memory_hit(&key) {
                return Some((entry.sample_rate(), entry.frames()));
            }
            let inner = self.lock_inner();
            let checked = inner.validated.get(&key)?;
            Some((checked.rate, checked.frames))
        };
        if let Some(info) = hit() {
            return Ok(Some(info));
        }
        // Bound both the number of records and the heap owned by each path.
        // With a small or disabled cache keep the regular preparation policy.
        let limit = (self.memory_cap / (256 * 1024)).min(512);
        if limit == 0 || key.path.as_os_str().len() > 1024 {
            if packed_shape.is_some() && media_key(path)? == key {
                return Ok(packed_shape);
            }
            return Ok(None);
        }
        let gate = self.decode_gates.for_key(&key);
        let _guard = cancellation.lock(&gate)?;
        // Another reader may have finished and the path may have changed
        // while we waited. Check the requested path before using its result
        // or opening what used to be the canonical target.
        let now = media_key(path)?;
        if now != key {
            return Ok(None);
        }
        if let Some(info) = hit() {
            return Ok(Some(info));
        }
        // A persisted entry already records the decoded shape. Read its
        // fixed header rather than materializing the whole PCM; a malformed
        // header still falls back to the regular reader.
        if self.disk_cap > 0 && self.disk_path(&key).is_some_and(|path| path.exists()) {
            if let Some(shape) = self.cached_shape(&key) {
                // Confirm the source did not change while the header was read.
                let current = media_key(path)?;
                if current == key {
                    return Ok(Some(shape));
                }
            }
            return Ok(None);
        }
        let shape = match packed_shape {
            Some(shape) => Some(shape),
            None => audio_clip::inspect_earlier_audio(&key.path, cancellation)?,
        };
        let Some((rate, frames)) = shape else {
            return Ok(None);
        };
        cancellation.check()?;
        // Do not certify a path replaced between the initial stat and open.
        let current = media_key(path)?;
        if current != key {
            return Ok(None);
        }
        if let Some(_commit) = self.generation.accept(generation) {
            let mut inner = self.lock_inner();
            if inner.validated.len() >= limit {
                inner.validated.clear();
            }
            inner.validated.insert(key, Checked { rate, frames });
        }
        Ok(Some((rate, frames)))
    }
}

#[cfg(test)]
mod tests;
