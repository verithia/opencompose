//! Single-producer, single-device progress. A callback may be descheduled
//! for longer than the seek acknowledgement timeout. Its writes must still
//! belong to the run it entered, even after several more seeks.

use std::sync::atomic::{AtomicU32, AtomicU64, AtomicUsize, Ordering};

#[derive(Default)]
pub(crate) struct RunProgress {
    generation: AtomicU64,
    pub(crate) cursor: AtomicU64,
    pub(crate) remaining: AtomicU64,
    pub(crate) fade: AtomicU32,
    pub(super) take_run: AtomicU64,
    pub(super) take_frames: AtomicU64,
}

impl RunProgress {
    pub(crate) fn count_take(&self, run: u64, frames: u64) {
        if run == 0 || frames == 0 {
            return;
        }
        if self.take_run.load(Ordering::Relaxed) != run {
            self.take_run.store(0, Ordering::SeqCst);
            self.take_frames.store(frames, Ordering::SeqCst);
            self.take_run.store(run, Ordering::SeqCst);
        } else {
            self.take_frames.fetch_add(frames, Ordering::SeqCst);
        }
    }
}

const FREE: usize = 3;

pub(super) struct DeviceProgress {
    // One current, at most one retired but still pinned, one spare.
    slots: [RunProgress; FREE],
    current: AtomicU64,
    pinned: AtomicUsize,
}

impl Default for DeviceProgress {
    fn default() -> Self {
        Self {
            slots: Default::default(),
            current: AtomicU64::new(0),
            pinned: AtomicUsize::new(FREE),
        }
    }
}

fn index(token: u64) -> usize {
    (token % FREE as u64) as usize
}

impl DeviceProgress {
    pub(super) fn latest(&self) -> &RunProgress {
        &self.slots[index(self.current.load(Ordering::Acquire))]
    }

    /// Only the render worker publishes. Preserve take accounting across
    /// invalidation of the ring within a take, never across a new Play.
    pub(super) fn publish(&self, generation: u64, start: Option<u64>) {
        let token = self.current.load(Ordering::SeqCst);
        let old = &self.slots[index(token)];
        let pinned = self.pinned.load(Ordering::SeqCst);
        let mut next = token.wrapping_add(1);
        while index(next) == pinned || index(next) == index(token) {
            next = next.wrapping_add(1);
        }
        let slot = &self.slots[index(next)];
        slot.generation.store(generation, Ordering::Relaxed);
        slot.cursor.store(
            start.unwrap_or_else(|| old.cursor.load(Ordering::Acquire)),
            Ordering::Relaxed,
        );
        slot.remaining
            .store(old.remaining.load(Ordering::Acquire), Ordering::Relaxed);
        slot.fade.store(0, Ordering::Relaxed);
        let (run, frames) = if start.is_none() {
            (
                old.take_run.load(Ordering::Acquire),
                old.take_frames.load(Ordering::Acquire),
            )
        } else {
            (0, 0)
        };
        slot.take_frames.store(frames, Ordering::Relaxed);
        slot.take_run.store(run, Ordering::Relaxed);
        self.current.store(next, Ordering::SeqCst);
    }

    /// The device is the sole consumer. In the sequentially consistent
    /// order, either the producer sees this pin before recycling the slot,
    /// or the recheck sees the intervening publication and rejects it.
    pub(super) fn enter(&self, generation: u64) -> Option<DeviceRun<'_>> {
        let token = self.current.load(Ordering::SeqCst);
        self.pinned.store(index(token), Ordering::SeqCst);
        let run = DeviceRun { owner: self, token };
        (run.current() && run.progress().generation.load(Ordering::Relaxed) == generation)
            .then_some(run)
    }
}

pub(crate) struct DeviceRun<'a> {
    owner: &'a DeviceProgress,
    token: u64,
}

impl DeviceRun<'_> {
    pub(crate) fn current(&self) -> bool {
        self.owner.current.load(Ordering::SeqCst) == self.token
    }

    pub(crate) fn progress(&self) -> &RunProgress {
        &self.owner.slots[index(self.token)]
    }
}

impl Drop for DeviceRun<'_> {
    fn drop(&mut self) {
        self.owner.pinned.store(FREE, Ordering::SeqCst);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_pinned_callback_cannot_write_into_recycled_progress() {
        let progress = DeviceProgress::default();
        let stale = progress.enter(0).unwrap();
        for generation in 1..=12 {
            progress.publish(generation, Some(generation * 100));
            stale.progress().cursor.fetch_add(128, Ordering::Relaxed);
            stale.progress().remaining.store(5, Ordering::Relaxed);
            stale.progress().fade.store(96, Ordering::Relaxed);
            stale.progress().count_take(1, 128);
            let current = progress.latest();
            assert_eq!(current.cursor.load(Ordering::Relaxed), generation * 100);
            assert_eq!(current.remaining.load(Ordering::Relaxed), 0);
            assert_eq!(current.fade.load(Ordering::Relaxed), 0);
            assert_eq!(current.take_frames.load(Ordering::Relaxed), 0);
        }
        drop(stale);
        assert!(progress.enter(11).is_none());
        assert!(progress.enter(12).is_some());
    }
}
