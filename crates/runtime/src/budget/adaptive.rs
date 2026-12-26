//! Conservative, opt-in bulk backoff from real transport write backpressure.
//! It does not estimate WAN bandwidth or emit probes.
use std::time::{Duration, Instant};

pub struct Controller {
    pub enabled: bool,
    pub permille: u64,
    slow: u8,
    fast: u8,
    changed: Instant,
}
impl Default for Controller {
    fn default() -> Self {
        Self {
            enabled: false,
            permille: 1000,
            slow: 0,
            fast: 0,
            changed: Instant::now(),
        }
    }
}
impl Controller {
    pub fn observe_path(
        &mut self,
        wait: Duration,
        path: Option<passgo_protocol::folio::PathSample>,
        now: Instant,
    ) -> bool {
        let Some(path) = path else {
            return false;
        };
        if path.sent_packets == 0 || path.min_rtt == Duration::ZERO || path.rtt < path.min_rtt {
            return false;
        }
        let queue = path.rtt.saturating_sub(path.min_rtt);
        let threshold = (path.min_rtt / 4).max(Duration::from_millis(10));
        let evidence = if queue >= threshold && wait >= Duration::from_millis(25) {
            Duration::from_millis(100)
        } else if queue < threshold / 2 && wait <= path.rtt + Duration::from_millis(25) {
            Duration::from_millis(1)
        } else {
            Duration::from_millis(50)
        };
        self.observe(evidence, now)
    }
    pub fn observe(&mut self, elapsed: Duration, now: Instant) -> bool {
        if !self.enabled {
            return false;
        }
        if elapsed >= Duration::from_millis(100) {
            self.slow = self.slow.saturating_add(1);
            self.fast = 0;
        } else if elapsed <= Duration::from_millis(25) {
            self.fast = self.fast.saturating_add(1);
            self.slow = 0;
        } else {
            self.slow = 0;
            self.fast = 0;
        }
        if now.saturating_duration_since(self.changed) < Duration::from_secs(1) {
            return false;
        }
        let previous = self.permille;
        if self.slow >= 3 {
            self.permille = (self.permille * 4 / 5).max(100);
        }
        if self.fast >= 5 {
            self.permille = (self.permille + 25).min(1000);
        }
        if previous == self.permille {
            return false;
        }
        self.slow = 0;
        self.fast = 0;
        self.changed = now;
        true
    }
    pub fn enable(&mut self, enabled: bool) {
        if self.enabled != enabled {
            *self = Self {
                enabled,
                ..Self::default()
            };
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn local_slow_writes_do_not_claim_network_congestion() {
        let mut controller = Controller::default();
        controller.enable(true);
        let now = controller.changed;
        for index in 1..=5 {
            controller.observe_path(
                Duration::from_secs(1),
                None,
                now + Duration::from_secs(index),
            );
        }
        assert_eq!(controller.permille, 1000);
        let path = passgo_protocol::folio::PathSample {
            sent_packets: 100,
            lost_packets: 0,
            rtt: Duration::from_millis(200),
            min_rtt: Duration::from_millis(200),
            datagram_mtu: 1400,
        };
        for index in 6..=10 {
            controller.observe_path(
                Duration::from_millis(200),
                Some(path),
                now + Duration::from_secs(index),
            );
        }
        assert_eq!(controller.permille, 1000);
        let queued = passgo_protocol::folio::PathSample {
            rtt: Duration::from_millis(300),
            ..path
        };
        for index in 11..=13 {
            controller.observe_path(
                Duration::from_millis(100),
                Some(queued),
                now + Duration::from_secs(index),
            );
        }
        assert_eq!(controller.permille, 800);
    }
    #[test]
    fn only_sustained_observed_delay_reduces_bulk_and_recovery_is_bounded() {
        let mut c = Controller::default();
        let start = c.changed;
        for _ in 0..5 {
            c.observe(Duration::from_secs(1), start + Duration::from_secs(1));
        }
        assert_eq!(c.permille, 1000);
        c.enable(true);
        let start = c.changed;
        for i in 1..=3 {
            c.observe(Duration::from_millis(100), start + Duration::from_secs(i));
        }
        assert_eq!(c.permille, 800);
        for i in 4..=8 {
            c.observe(Duration::from_millis(1), start + Duration::from_secs(i));
        }
        assert_eq!(c.permille, 825);
        for i in 9..=90 {
            c.observe(Duration::from_secs(1), start + Duration::from_secs(i));
        }
        assert_eq!(c.permille, 100);
        c.enable(false);
        assert_eq!(c.permille, 1000);
    }
}
