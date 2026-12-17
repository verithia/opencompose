//! Ready jobs indexed by their position in this block's priority order.
//! Leaves own the claims. A bit in each higher level points to a nonempty
//! word below it, so workers do not scan past every earlier completed job.
use std::sync::atomic::{AtomicU64, Ordering};

const BITS: usize = u64::BITS as usize;

pub(super) struct ReadySet {
    levels: Vec<Vec<AtomicU64>>,
}

impl ReadySet {
    pub(super) fn new(count: usize) -> Self {
        let mut levels = Vec::new();
        let mut words = count.div_ceil(BITS).max(1);
        loop {
            levels.push((0..words).map(|_| AtomicU64::new(0)).collect());
            if words == 1 {
                return Self { levels };
            }
            words = words.div_ceil(BITS);
        }
    }

    pub(super) fn clear(&mut self) {
        for word in self.levels.iter_mut().flatten() {
            *word.get_mut() = 0;
        }
    }

    /// Initial jobs are known before dispatch, without competing writers.
    pub(super) fn seed(&mut self, mut position: usize) {
        for level in &mut self.levels {
            let word = level[position / BITS].get_mut();
            let empty = *word == 0;
            *word |= 1 << (position % BITS);
            if !empty {
                break;
            }
            position /= BITS;
        }
    }

    pub(super) fn publish(&self, position: usize) {
        self.advertise(0, position);
    }

    fn advertise(&self, level: usize, mut position: usize) {
        for words in &self.levels[level..] {
            words[position / BITS].fetch_or(1 << (position % BITS), Ordering::Release);
            position /= BITS;
        }
    }

    pub(super) fn take(&self) -> Option<usize> {
        self.claim(self.levels.len() - 1, 0)
    }

    fn claim(&self, level: usize, index: usize) -> Option<usize> {
        let word = &self.levels[level][index];
        loop {
            let bits = word.load(Ordering::Acquire);
            if bits == 0 {
                return None;
            }
            let bit = bits.trailing_zeros() as usize;
            let position = index * BITS + bit;
            let mask = 1 << bit;
            if level == 0 {
                // Exactly one worker clears each published leaf bit. Acquire
                // the input writes released by the last dependency.
                if word.fetch_and(!mask, Ordering::Acquire) & mask != 0 {
                    return Some(position);
                }
            } else if let Some(claimed) = self.claim(level - 1, position) {
                return Some(claimed);
            } else {
                // A producer can fill the child between the empty observation
                // and clearing its hint. Acquire its advertisement and restore
                // the path if necessary. A later producer sets the path itself.
                word.fetch_and(!mask, Ordering::AcqRel);
                if self.levels[level - 1][position].load(Ordering::Acquire) != 0 {
                    self.advertise(level, position);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn priority_crosses_word_boundaries_and_reuses_empty_groups() {
        let mut ready = ReadySet::new(5000);
        assert_eq!(ready.levels.len(), 3);
        for pos in [4096, 63, 64, 4999, 0] {
            ready.seed(pos);
        }
        for pos in [0, 63, 64, 4096] {
            assert_eq!(ready.take(), Some(pos));
        }
        ready.publish(3);
        assert_eq!(ready.take(), Some(3));
        ready.clear();
        assert_eq!(ready.take(), None);
    }

    #[test]
    fn concurrent_publications_survive_empty_group_cleanup() {
        use std::sync::atomic::AtomicUsize;
        const N: usize = 8193;
        let jobs = ReadySet::new(N);
        let seen = (0..N).map(|_| AtomicUsize::new(0)).collect::<Vec<_>>();
        let drain = || {
            while let Some(index) = jobs.take() {
                assert_eq!(seen[index].fetch_add(1, Ordering::Relaxed), 0);
            }
        };
        std::thread::scope(|scope| {
            for start in 0..4 {
                let jobs = &jobs;
                scope.spawn(move || {
                    for index in (start..N).step_by(4) {
                        jobs.publish(index);
                        drain();
                    }
                });
            }
        });
        drain();
        assert!(seen.iter().all(|n| n.load(Ordering::Relaxed) == 1));
    }
}
