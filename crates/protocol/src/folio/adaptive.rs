//! Local repair policy driven by real path counters, without wire or I/O dependencies.
use std::time::{Duration, Instant};

#[derive(Clone, Copy)]
pub struct PathSample {
    pub sent_packets: u64,
    pub lost_packets: u64,
    pub rtt: Duration,
    pub min_rtt: Duration,
    pub datagram_mtu: u16,
}
pub struct AdaptiveRepair {
    baseline: Option<PathSample>,
    sampled_at: Option<Instant>,
    first_udp_window: bool,
    sources: usize,
    parity: bool,
    clean: u8,
    stable: u8,
    wait: Duration,
}
impl Default for AdaptiveRepair {
    fn default() -> Self {
        Self {
            baseline: None,
            sampled_at: None,
            first_udp_window: false,
            sources: 4,
            parity: true,
            clean: 0,
            stable: 0,
            wait: Duration::from_millis(15),
        }
    }
}
impl AdaptiveRepair {
    /// Observe the first sufficiently populated window early, then use normal cadence.
    /// Do not lower the evidence threshold or infer loss in the other direction.
    pub fn udp() -> Self {
        Self {
            first_udp_window: true,
            ..Self::default()
        }
    }
    pub fn needs_sample(&self, now: Instant) -> bool {
        let normal = Duration::from_millis(500);
        let interval = if self.first_udp_window
            && let Some(snapshot) = self.baseline
        {
            snapshot.rtt.clamp(Duration::from_millis(200), normal)
        } else {
            normal
        };
        self.sampled_at
            .is_none_or(|at| now.saturating_duration_since(at) >= interval)
    }
    pub fn observe(&mut self, sample: PathSample, now: Instant) {
        if !self.needs_sample(now) {
            return;
        }
        self.sampled_at = Some(now);
        self.wait = (sample.rtt / 4).clamp(Duration::from_millis(15), Duration::from_millis(100));
        let Some(previous) = self.baseline else {
            self.baseline = Some(sample);
            return;
        };
        let Some(sent) = sample.sent_packets.checked_sub(previous.sent_packets) else {
            self.reset(sample);
            return;
        };
        let Some(lost) = sample.lost_packets.checked_sub(previous.lost_packets) else {
            self.reset(sample);
            return;
        };
        // Sparse traffic keeps its policy; stale counters are never treated as zero loss.
        if sent < 64 {
            return;
        }
        self.first_udp_window = false;
        self.baseline = Some(sample);
        let queued = sample.min_rtt != Duration::ZERO
            && sample.rtt > sample.min_rtt.saturating_add(sample.min_rtt / 2)
            && sample.rtt.saturating_sub(sample.min_rtt) >= Duration::from_millis(10);
        if queued {
            self.parity = false;
            self.stable = 0;
            self.clean = 0;
            return;
        }
        self.stable = self.stable.saturating_add(1);
        if self.stable >= 2 {
            self.parity = true;
        }
        let loss = u128::from(lost.min(sent)) * 1_000_000 / u128::from(sent);
        if loss >= 80_000 {
            self.sources = 2;
            self.clean = 0;
        } else if loss >= 20_000 {
            self.sources = 3;
            self.clean = 0;
        } else if loss >= 5_000 {
            self.sources = 4;
            self.clean = 0;
        } else {
            self.clean = self.clean.saturating_add(1);
            if self.clean >= 3 {
                self.sources = (self.sources + 2).min(8);
                self.clean = 0;
            }
        }
    }
    fn reset(&mut self, sample: PathSample) {
        self.baseline = Some(sample);
        self.sources = 4;
        self.parity = true;
        self.clean = 0;
        self.stable = 0;
    }
    /// Validated TCP hole feedback can tighten the next page; repeated requests
    /// must be deduplicated by the caller. UDP has no reliable hole replay.
    pub fn holes(&mut self, sources: usize, missing: u32) {
        if (2..=8).contains(&sources) && missing > 0 && missing <= sources as u32 {
            self.sources = if missing > 1 { 2 } else { self.sources.min(3) };
            self.clean = 0;
        }
    }
    pub fn sources(&self) -> usize {
        self.sources
    }
    pub fn parity_allowed(&self) -> bool {
        self.parity
    }
    pub fn repair_wait(&self) -> Duration {
        self.wait
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn sample(sent: u64, lost: u64, rtt: u64) -> PathSample {
        PathSample {
            sent_packets: sent,
            lost_packets: lost,
            rtt: Duration::from_millis(rtt),
            min_rtt: Duration::from_millis(40),
            datagram_mtu: 1452,
        }
    }
    #[test]
    fn short_udp_bursts_get_one_early_sample_but_sparse_or_high_rtt_paths_do_not_overreact() {
        let now = Instant::now();
        for (sent, rtt, sources) in [(64, 40, 2), (63, 40, 4), (64, 350, 4)] {
            let mut policy = AdaptiveRepair::udp();
            policy.observe(sample(0, 0, rtt), now);
            let burst = now + Duration::from_millis(200);
            assert!(!policy.needs_sample(burst - Duration::from_millis(1)));
            policy.observe(sample(sent, 8, rtt), burst);
            assert_eq!(policy.sources(), sources);
            if rtt == 40 && sent >= 64 {
                assert!(!policy.needs_sample(burst + Duration::from_millis(499)));
                assert!(policy.needs_sample(burst + Duration::from_millis(500)));
            } else if rtt > 200 {
                assert!(policy.needs_sample(now + Duration::from_millis(rtt)));
            } else {
                assert!(policy.needs_sample(burst + Duration::from_millis(200)));
            }
        }
    }
    #[test]
    fn udp_warmup_does_not_consume_the_first_useful_window() {
        let now = Instant::now();
        let mut policy = AdaptiveRepair::udp();
        policy.observe(sample(20, 1, 40), now);
        let burst = now + Duration::from_secs(1);
        policy.observe(sample(22, 1, 40), burst);
        assert_eq!(policy.sources(), 4);
        assert!(!policy.needs_sample(burst + Duration::from_millis(199)));
        policy.observe(sample(90, 8, 40), burst + Duration::from_millis(200));
        assert_eq!(policy.sources(), 2);
        assert!(!policy.needs_sample(burst + Duration::from_millis(699)));
        assert!(policy.needs_sample(burst + Duration::from_millis(700)));
    }
    #[test]
    fn loss_tightens_pages_and_clean_windows_reduce_overhead_with_hysteresis() {
        let now = Instant::now();
        let mut policy = AdaptiveRepair::default();
        policy.observe(sample(0, 0, 40), now);
        policy.observe(sample(64, 8, 40), now + Duration::from_secs(1));
        assert_eq!(policy.sources(), 2);
        for i in 1..=9 {
            policy.observe(sample(64 + 64 * i, 8, 40), now + Duration::from_secs(1 + i));
        }
        assert_eq!(policy.sources(), 8);
        assert!(policy.parity_allowed());
        // One parity per eight equal symbols costs half of the fixed four-symbol policy.
        assert_eq!(800 / policy.sources(), 100);
    }
    #[test]
    fn queue_inflation_suppresses_optional_parity_and_recovery_needs_two_windows() {
        let now = Instant::now();
        let mut p = AdaptiveRepair::default();
        p.observe(sample(0, 0, 40), now);
        p.observe(sample(64, 16, 100), now + Duration::from_secs(1));
        assert!(!p.parity_allowed());
        assert_eq!(p.sources(), 4);
        p.observe(sample(128, 16, 40), now + Duration::from_secs(2));
        assert!(!p.parity_allowed());
        p.observe(sample(192, 16, 40), now + Duration::from_secs(3));
        assert!(p.parity_allowed());
    }
    #[test]
    fn sparse_reordered_samples_and_counter_resets_cannot_create_false_clean_windows() {
        let now = Instant::now();
        let mut p = AdaptiveRepair::default();
        p.observe(sample(100, 10, 40), now);
        for i in 1..=5 {
            p.observe(sample(100 + i, 10, 40), now + Duration::from_secs(i));
        }
        assert_eq!(p.sources(), 4);
        p.holes(4, 2);
        assert_eq!(p.sources(), 2);
        p.observe(sample(0, 0, 40), now + Duration::from_secs(6));
        assert_eq!(p.sources(), 4);
        p.observe(sample(1000, 500, 40), now);
        assert_eq!(p.sources(), 4);
    }
    #[test]
    fn repair_wait_is_bounded_for_high_rtt_and_invalid_holes_are_ignored() {
        let mut p = AdaptiveRepair::default();
        p.observe(sample(0, 0, 2000), Instant::now());
        assert_eq!(p.repair_wait(), Duration::from_millis(100));
        p.holes(9, 9);
        p.holes(4, 5);
        assert_eq!(p.sources(), 4);
    }
}
