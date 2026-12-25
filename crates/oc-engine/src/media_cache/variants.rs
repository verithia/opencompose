//! Per-file LRU. The file cache always retains its last native entry, but
//! arbitrarily many different windows may be requested from that one file.
use super::{ClipPcm, ResampleQuality, VecDeque};
use crate::clip_pcm::Spool;
use std::sync::{Arc, Weak};

type Key = (u32, ResampleQuality, Option<crate::clip_pcm::SourceWindow>);

// Also bound bookkeeping and lookup work for very short selections.
const MAX_VARIANTS: usize = 64;

// A playing graph may already own a conversion that will not fit alongside
// the native file. Reuse that allocation without extending its lifetime.
enum Variant {
    Cached(ClipPcm),
    Resident(Weak<Vec<f32>>),
    Spooled(Weak<Spool>),
}

impl Variant {
    fn cached(&self) -> Option<&ClipPcm> {
        match self {
            Self::Cached(pcm) => Some(pcm),
            _ => None,
        }
    }

    fn acquire(&self) -> Option<ClipPcm> {
        match self {
            Self::Cached(pcm) => Some(pcm.clone()),
            Self::Resident(samples) => samples.upgrade().map(ClipPcm::Resident),
            Self::Spooled(spool) => spool.upgrade().map(ClipPcm::Spooled),
        }
    }

    fn release(&mut self) {
        match self {
            Self::Cached(ClipPcm::Resident(samples)) => {
                *self = Self::Resident(Arc::downgrade(samples))
            }
            Self::Cached(ClipPcm::Spooled(spool)) => *self = Self::Spooled(Arc::downgrade(spool)),
            _ => {}
        }
    }
}

#[derive(Default)]
pub(super) struct Variants(VecDeque<(Key, Variant)>);

impl Variants {
    #[cfg(feature = "plugin-host")]
    pub(super) fn peek(&self, key: Key) -> Option<ClipPcm> {
        self.0
            .iter()
            .find(|(candidate, _)| *candidate == key)?
            .1
            .acquire()
    }

    pub(super) fn get(&mut self, key: Key) -> Option<ClipPcm> {
        let index = self.0.iter().position(|(candidate, _)| *candidate == key)?;
        let (_, variant) = self.0.remove(index)?;
        let samples = variant.acquire()?;
        self.0.push_back((key, variant));
        Some(samples)
    }

    pub(super) fn memory_bytes(&self) -> usize {
        self.0
            .iter()
            .filter_map(|(_, v)| v.cached())
            .map(ClipPcm::resident_bytes)
            .sum()
    }

    pub(super) fn spooled_bytes(&self) -> u64 {
        self.0
            .iter()
            .filter_map(|(_, v)| v.cached())
            .map(ClipPcm::spooled_bytes)
            .sum()
    }

    /// Evict before allocating or reserving a spool. A conversion too large
    /// to retain can still be handed directly to its caller.
    pub(super) fn reserve(
        &mut self,
        frames: usize,
        resident: bool,
        memory: usize,
        disk: u64,
    ) -> bool {
        if self.0.len() >= MAX_VARIANTS {
            self.0.pop_front();
        }
        let bytes = frames.saturating_mul(8);
        let mut ram = self.memory_bytes();
        let mut spool = self.spooled_bytes();
        if resident {
            ram = ram.saturating_add(bytes);
        } else {
            spool = spool.saturating_add(bytes as u64);
        }
        for (_, variant) in &mut self.0 {
            if ram <= memory && spool <= disk {
                break;
            }
            if let Some(pcm) = variant.cached() {
                ram = ram.saturating_sub(pcm.resident_bytes());
                spool = spool.saturating_sub(pcm.spooled_bytes());
                variant.release();
            }
        }
        ram <= memory && spool <= disk
    }

    pub(super) fn insert(&mut self, key: Key, samples: ClipPcm, retain: bool) {
        let mut variant = Variant::Cached(samples);
        if !retain {
            variant.release();
        }
        self.0.push_back((key, variant));
    }
}
