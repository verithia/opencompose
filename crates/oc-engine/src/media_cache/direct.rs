//! Native PCM for direct placement seeks. A ranged source is pinned to the
//! stamped input handle and never admitted into the decoded media cache.

use super::{MediaCache, MediaKey, media_key, source_window};
use crate::clip_pcm::{ClipCancellation, ClipPcm, ClipPreparationError, RangedWav};
use oc_dsl::ast::AudioClip;
use std::{path::Path, sync::Arc};

pub(crate) enum DirectSource {
    PreferCache,
    Ranged {
        key: MediaKey,
        native: ClipPcm,
        native_rate: u32,
        project_frames: usize,
    },
    WholeSource,
}

pub(super) fn ranged_wav(key: &MediaKey) -> Result<Option<RangedWav>, ClipPreparationError> {
    let Some(stamp) = key.version else {
        return Ok(None);
    };
    if !key
        .path
        .extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("wav"))
    {
        return Ok(None);
    }
    Ok(RangedWav::open(&key.path, stamp)?)
}

impl MediaCache {
    pub(crate) fn direct_source(
        &self,
        path: &Path,
        rate: u32,
        clip: &AudioClip,
        cancellation: ClipCancellation<'_>,
    ) -> Result<DirectSource, ClipPreparationError> {
        cancellation.check()?;
        if rate == 0 {
            return Err("resample rates must be positive".into());
        }
        let key = media_key(path)?;
        // Check canonical PCM's extent even if an earlier regular decode
        // cached the complete packets of a truncated input.
        let wav = ranged_wav(&key)?;
        if self.lock_inner().entries.contains_key(&key)
            || (self.disk_cap > 0 && self.disk_path(&key).is_some_and(|path| path.exists()))
        {
            return Ok(DirectSource::PreferCache);
        }
        let Some(wav) = wav else {
            return Ok(DirectSource::WholeSource);
        };
        let native_rate = wav.rate();
        crate::stretch::validate_source_anchors(clip, native_rate, wav.frames())?;
        let (window, project_frames) =
            source_window(native_rate, wav.frames(), clip.source_slice, rate)?;
        let native = ClipPcm::RangedWav(Arc::new(wav));
        let native = if let Some(window) = window {
            ClipPcm::Selected(Arc::new(native), window)
        } else {
            native
        };
        Ok(DirectSource::Ranged {
            key,
            native,
            native_rate,
            project_frames,
        })
    }
}
