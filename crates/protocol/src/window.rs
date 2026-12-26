//! Receiver credit follows real progress. Credit already published is never revoked.
use std::time::{Duration, Instant};

pub struct Window {
    current: usize,
    ceiling: usize,
    baseline: u64,
    observed: Instant,
}
impl Window {
    pub fn new(initial: usize, ceiling: usize, now: Instant) -> Self {
        Self {
            current: initial.min(ceiling),
            ceiling,
            baseline: 0,
            observed: now,
        }
    }
    pub fn current(&self) -> usize {
        self.current
    }
    /// Only a receiver draining meaningful data can request extra credit. The
    /// caller must reserve storage before accepting this proposal.
    pub fn proposed(
        &mut self,
        written: u64,
        pending: usize,
        now: Instant,
        rtt: Option<Duration>,
    ) -> usize {
        let progress = written.saturating_sub(self.baseline);
        if pending > self.current / 2 || progress < (self.current / 2) as u64 {
            return self.current;
        }
        let elapsed = now.saturating_duration_since(self.observed);
        let horizon = rtt.unwrap_or(Duration::from_millis(100)).saturating_mul(2);
        if elapsed > horizon.max(Duration::from_millis(250)) {
            self.baseline = written;
            self.observed = now;
            return self.current;
        }
        self.current.saturating_mul(2).min(self.ceiling)
    }
    pub fn grow(&mut self, next: usize, written: u64, now: Instant) {
        self.current = next.max(self.current).min(self.ceiling);
        self.baseline = written;
        self.observed = now;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn active_receivers_grow_without_slow_reader_or_idle_inflation() {
        let at = Instant::now();
        let mut window = Window::new(65536, 4 * 1024 * 1024, at);
        assert_eq!(
            window.proposed(32768, 0, at + Duration::from_millis(50), None),
            131072
        );
        assert_eq!(window.proposed(32768, 40000, at, None), 65536);
        assert_eq!(
            window.proposed(32768, 0, at + Duration::from_secs(2), None),
            65536
        );
        window.grow(131072, 32768, at);
        window.grow(65536, 32768, at);
        assert_eq!(window.current(), 131072);
    }
}
