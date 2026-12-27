//! Passive, per-flow measurements. Only bounded summaries leave the data path.
use crate::{selector::Sample, session::tcp::Input};
use std::time::{Duration, Instant};

#[derive(Default)]
pub(super) struct TcpQuality {
    started: Option<Instant>,
    first_reply: bool,
    last_progress: Option<Instant>,
    delivered: [u64; 2],
    sampled: [u64; 2],
    sampled_at: Option<Instant>,
    live_sample: bool,
    budget_wait: u64,
    sampled_wait: u64,
    total_wait: u64,
}
impl TcpQuality {
    /// A new local request after a drained interval begins a new rate window.
    /// Remote download stalls are not classified as application think time.
    pub fn begin(&mut self, input: &Input, quiescent: bool, now: Instant) {
        if matches!(input, Input::Data(_))
            && self.first_reply
            && quiescent
            && self
                .last_progress
                .is_some_and(|at| now.saturating_duration_since(at) >= Duration::from_secs(1))
        {
            self.sampled = self.delivered;
            self.sampled_at = Some(now);
            self.sampled_wait = self.budget_wait;
            self.total_wait = self.budget_wait;
            self.started = Some(now);
            self.live_sample = false;
        }
    }
    pub fn input(&mut self, input: &Input, now: Instant) -> Option<Sample> {
        if matches!(input, Input::Data(_)) {
            self.started.get_or_insert(now);
        }
        if matches!(input, Input::Written(n) if *n > 0) && !self.first_reply {
            self.first_reply = true;
            return self
                .started
                .map(|at| Sample::FirstByte(now.saturating_duration_since(at)));
        }
        None
    }
    pub fn progress(
        &mut self,
        uploaded: u64,
        downloaded: u64,
        now: Instant,
        budget_wait: u64,
    ) -> Option<Sample> {
        self.budget_wait = budget_wait;
        // Only acknowledged uploads or actual application writes are useful bytes.
        let delivered = [uploaded, downloaded];
        if delivered
            .iter()
            .zip(self.delivered)
            .any(|(next, old)| *next > old)
        {
            self.started.get_or_insert(now);
            self.delivered = delivered;
            self.last_progress = Some(now);
            let at = *self
                .sampled_at
                .get_or_insert_with(|| self.started.unwrap_or(now));
            let elapsed = now
                .saturating_duration_since(at)
                .saturating_sub(Duration::from_micros(
                    budget_wait.saturating_sub(self.sampled_wait),
                ));
            let bytes = self.pending_bytes();
            if bytes >= 65536 && elapsed >= Duration::from_secs(1) {
                self.sampled = delivered;
                self.sampled_at = Some(now);
                self.sampled_wait = budget_wait;
                self.live_sample = true;
                return Some(Sample::Goodput(bytes as f64 / elapsed.as_secs_f64()));
            }
        }
        None
    }
    pub fn goodput(&self) -> Option<Sample> {
        let elapsed = self
            .last_progress?
            .saturating_duration_since(self.started?)
            .saturating_sub(Duration::from_micros(
                self.budget_wait.saturating_sub(self.total_wait),
            ));
        let bytes = self.pending_bytes();
        if !self.live_sample && bytes >= 65536 && elapsed >= Duration::from_millis(100) {
            Some(Sample::Goodput(bytes as f64 / elapsed.as_secs_f64()))
        } else {
            None
        }
    }
    fn pending_bytes(&self) -> u64 {
        self.delivered
            .iter()
            .zip(self.sampled)
            .map(|(current, baseline)| current.saturating_sub(baseline))
            .max()
            .unwrap_or(0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn alternating_directions_keep_progress_below_the_previous_direction_total() {
        let now = Instant::now();
        let mut quality = TcpQuality::default();
        quality.input(&Input::Data(bytes::Bytes::from_static(b"request")), now);
        for (seconds, uploaded, downloaded) in [
            (2, 131072, 0),
            (3, 131072, 65536),
            (4, 131072, 131072),
            (5, 196608, 131072),
        ] {
            assert!(matches!(
                quality.progress(uploaded, downloaded, now + Duration::from_secs(seconds), 0),
                Some(Sample::Goodput(rate)) if rate == 65536.0
            ));
        }
    }
    #[test]
    fn a_new_drained_burst_can_finish_with_its_own_sample() {
        let now = Instant::now();
        let data = Input::Data(bytes::Bytes::from_static(b"request"));
        let mut quality = TcpQuality::default();
        quality.input(&data, now);
        quality.input(&Input::Written(1), now);
        assert!(
            quality
                .progress(65536, 0, now + Duration::from_secs(1), 0)
                .is_some()
        );
        quality.begin(&data, true, now + Duration::from_secs(5));
        assert!(
            quality
                .progress(65536, 65536, now + Duration::from_millis(5250), 0)
                .is_none()
        );
        assert!(matches!(quality.goodput(), Some(Sample::Goodput(rate)) if rate == 262144.0));
    }
    #[test]
    fn a_live_bulk_flow_produces_distinct_write_progress_windows_without_idle_samples() {
        let now = Instant::now();
        let mut quality = TcpQuality::default();
        quality.input(&Input::Data(bytes::Bytes::from_static(b"request")), now);
        for window in 1..=5 {
            let at = now + Duration::from_secs(window);
            let sample = quality
                .progress(window * 65536, 0, at, 0)
                .expect("live goodput");
            assert!(matches!(sample, Sample::Goodput(value) if value == 65536.0));
            assert!(
                quality
                    .progress(window * 65536, 0, at + Duration::from_millis(100), 0)
                    .is_none()
            );
        }
        assert!(
            quality.goodput().is_none(),
            "finishing does not duplicate a live sample"
        );
    }
    #[test]
    fn drained_application_pauses_and_local_budget_wait_do_not_make_a_path_slow() {
        let now = Instant::now();
        let data = Input::Data(bytes::Bytes::from_static(b"request"));
        let mut quality = TcpQuality::default();
        quality.input(&data, now);
        quality.input(&Input::Written(1), now + Duration::from_secs(1));
        assert!(
            matches!(quality.progress(65536, 0, now + Duration::from_secs(2), 1_000_000), Some(Sample::Goodput(rate)) if rate == 65536.0)
        );
        quality.begin(&data, true, now + Duration::from_secs(10));
        assert!(
            matches!(quality.progress(131072, 0, now + Duration::from_secs(12), 2_000_000), Some(Sample::Goodput(rate)) if rate == 65536.0)
        );
        // A remote stall is retained when work has not drained.
        quality.begin(&data, false, now + Duration::from_secs(20));
        assert!(
            matches!(quality.progress(196608, 0, now + Duration::from_secs(22), 2_000_000), Some(Sample::Goodput(rate)) if rate < 7000.0)
        );
    }
}
