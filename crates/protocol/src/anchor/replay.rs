use std::collections::BTreeMap;

// One disjoint interval, including map node and allocator overhead.
const RANGE_BYTES: usize = 128;

/// Packet history for one direction and epoch. The contiguous prefix is
/// allocation-free. A distant sequence number never allocates the gap.
#[derive(Default)]
pub struct ReplayWindow {
    floor: u64,
    ranges: BTreeMap<u64, u64>,
    high: Option<u64>,
    sample: u64,
}

impl ReplayWindow {
    pub fn ordered(next: u64) -> Self {
        Self {
            floor: next,
            high: next.checked_sub(1),
            sample: if next == 0 { 0 } else { u64::MAX },
            ranges: BTreeMap::new(),
        }
    }

    pub fn retained(&self) -> usize {
        self.ranges.len() * RANGE_BYTES
    }

    pub fn contains(&self, seq: u64) -> bool {
        seq < self.floor
            || self
                .ranges
                .range(..=seq)
                .next_back()
                .is_some_and(|(_, &end)| seq < end)
    }

    /// Reserve before creating a disjoint interval. Under pressure retire
    /// the oldest gap monotonically. Returning capacity never reopens it.
    pub fn accept(&mut self, seq: u64, reserve: impl FnOnce(usize) -> bool) -> bool {
        if seq > crate::MAX_COUNTER || seq < self.floor {
            return false;
        }
        let end = seq + 1;
        if seq == self.floor {
            self.floor = self.ranges.remove(&end).unwrap_or(end);
        } else {
            let left = self
                .ranges
                .range(..=seq)
                .next_back()
                .map(|(&at, &to)| (at, to));
            if left.is_some_and(|(_, to)| seq < to) {
                return false;
            }
            let right = self.ranges.remove(&end);
            if let Some((at, to)) = left
                && to == seq
            {
                self.ranges.insert(at, right.unwrap_or(end));
            } else if let Some(to) = right {
                self.ranges.insert(seq, to);
            } else if reserve(self.retained() + RANGE_BYTES) {
                self.ranges.insert(seq, end);
            } else if self
                .ranges
                .first_key_value()
                .is_some_and(|(&first, _)| first < seq)
            {
                self.floor = self.ranges.pop_first().expect("earlier interval").1;
                self.ranges.insert(seq, end);
            } else {
                self.floor = end;
            }
        }
        // The loss sample is independent of admission and replay protection.
        let high = self.high.unwrap_or(seq);
        if seq > high {
            self.sample = self
                .sample
                .checked_shl((seq - high).min(64) as u32)
                .unwrap_or(0);
        }
        let high = high.max(seq);
        self.high = Some(high);
        if high - seq < 64 {
            self.sample |= 1 << (high - seq);
        }
        true
    }

    /// Receipt count for 32 sequence numbers with 32 newer positions of reorder slack.
    /// Trailing loss and packets never numbered by the sender are unobservable.
    pub fn settled_count(&self) -> Option<u32> {
        self.high
            .filter(|high| *high >= 63)
            .map(|_| (self.sample >> 32).count_ones())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sparse_ranges_coalesce_without_a_packet_count_cutoff() {
        let mut history = ReplayWindow::default();
        for seq in (1..4096).step_by(2) {
            assert!(history.accept(seq, |wanted| wanted <= 1 << 20));
        }
        assert_eq!(history.retained(), 2048 * RANGE_BYTES);
        assert_eq!(history.settled_count(), Some(16));
        for seq in (0..2048).rev().map(|i| i * 2) {
            assert!(history.accept(seq, |_| panic!("joining ranges needs no extra storage")));
            assert!(!history.accept(seq + 1, |_| false));
        }
        assert_eq!(history.retained(), 0);
        assert_eq!(history.settled_count(), Some(32));
        for seq in 0..4096 {
            assert!(!history.accept(seq, |_| true));
        }
    }

    #[test]
    fn retired_gaps_stay_closed_after_pressure_and_large_sequence_jumps() {
        let mut history = ReplayWindow::default();
        for seq in [4, 8, 2, 12, 10, 11, 9, crate::MAX_COUNTER] {
            assert!(history.accept(seq, |bytes| bytes <= 2 * RANGE_BYTES));
            assert!(history.retained() <= 2 * RANGE_BYTES);
        }
        for seq in [0, 2, 4, 8, 9, 10, 11, 12, crate::MAX_COUNTER, u64::MAX] {
            assert!(!history.accept(seq, |_| true));
        }
    }
}
