//! Preallocated monotonic sliding-window queues for lookahead dynamics.
//!
//! Supports both sliding-maximum (peak lookahead) and sliding-minimum
//! (required-gain lookahead) policies in amortized O(1) time with zero
//! audio-thread allocations once capacity is reserved.

use std::collections::VecDeque;

/// Sliding maximum over the newest sample and the preceding `lookahead` samples.
pub struct MonotonicMaxWindow {
    entries: VecDeque<(u64, f64)>,
    frame: u64,
}

impl MonotonicMaxWindow {
    pub fn with_capacity(capacity: usize) -> Self {
        Self {
            entries: VecDeque::with_capacity(capacity),
            frame: 0,
        }
    }

    pub fn clear(&mut self) {
        self.entries.clear();
        self.frame = 0;
    }

    #[inline]
    pub fn push(&mut self, incoming: f64, lookahead: usize) -> f64 {
        let oldest = self.frame.saturating_sub(lookahead as u64);
        while self
            .entries
            .front()
            .is_some_and(|(frame, _)| *frame < oldest)
        {
            self.entries.pop_front();
        }
        while self
            .entries
            .back()
            .is_some_and(|(_, value)| *value <= incoming)
        {
            self.entries.pop_back();
        }
        self.entries.push_back((self.frame, incoming));
        self.frame += 1;
        self.entries.front().map_or(incoming, |(_, value)| *value)
    }
}

/// Sliding minimum over the newest sample and the preceding `lookahead` samples.
pub struct MonotonicMinWindow {
    entries: VecDeque<(u64, f64)>,
    frame: u64,
}

impl MonotonicMinWindow {
    pub fn with_capacity(capacity: usize) -> Self {
        Self {
            entries: VecDeque::with_capacity(capacity),
            frame: 0,
        }
    }

    pub fn clear(&mut self) {
        self.entries.clear();
        self.frame = 0;
    }

    #[inline]
    pub fn push(&mut self, incoming: f64, lookahead: usize) -> f64 {
        let oldest = self.frame.saturating_sub(lookahead as u64);
        while self
            .entries
            .front()
            .is_some_and(|(frame, _)| *frame < oldest)
        {
            self.entries.pop_front();
        }
        while self
            .entries
            .back()
            .is_some_and(|(_, value)| *value >= incoming)
        {
            self.entries.pop_back();
        }
        self.entries.push_back((self.frame, incoming));
        self.frame += 1;
        self.entries.front().map_or(incoming, |(_, value)| *value)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn max_and_min_windows_match_reference_on_expiry_ties_zero_lookahead_and_reset() {
        let samples = [0.2, 0.8, 0.8, 0.4, 0.1, 0.1, 0.9, 0.3, 0.5];
        for lookahead in [0, 1, 3] {
            let mut max_w = MonotonicMaxWindow::with_capacity(lookahead + 2);
            let mut min_w = MonotonicMinWindow::with_capacity(lookahead + 2);
            for (i, &x) in samples.iter().enumerate() {
                let start = i.saturating_sub(lookahead);
                let expected_max = samples[start..=i]
                    .iter()
                    .copied()
                    .fold(f64::NEG_INFINITY, f64::max);
                let expected_min = samples[start..=i]
                    .iter()
                    .copied()
                    .fold(f64::INFINITY, f64::min);
                assert_eq!(max_w.push(x, lookahead), expected_max);
                assert_eq!(min_w.push(x, lookahead), expected_min);
            }
            max_w.clear();
            min_w.clear();
            assert_eq!(max_w.push(0.25, lookahead), 0.25);
            assert_eq!(min_w.push(0.75, lookahead), 0.75);
        }
    }
}
