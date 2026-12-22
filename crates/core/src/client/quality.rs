//! Passive, per-flow measurements. Only bounded summaries leave the data path.
use crate::{selector::Sample, session::tcp::Input};
use std::time::{Duration, Instant};

#[derive(Default)]
pub(super) struct TcpQuality {
    started: Option<Instant>,
    first_reply: bool,
    last_progress: Option<Instant>,
    delivered: u64,
    sampled: u64,
    sampled_at: Option<Instant>,
    live_sample: bool,
}
impl TcpQuality {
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
    pub fn progress(&mut self, uploaded: u64, downloaded: u64, now: Instant) -> Option<Sample> {
        // Only acknowledged uploads or actual application writes are useful bytes.
        let delivered = uploaded.max(downloaded);
        if delivered > self.delivered {
            self.started.get_or_insert(now);
            self.delivered = delivered;
            self.last_progress = Some(now);
            let at = *self
                .sampled_at
                .get_or_insert_with(|| self.started.unwrap_or(now));
            let elapsed = now.saturating_duration_since(at);
            let bytes = delivered.saturating_sub(self.sampled);
            if bytes >= 65536 && elapsed >= Duration::from_secs(1) {
                self.sampled = delivered;
                self.sampled_at = Some(now);
                self.live_sample = true;
                return Some(Sample::Goodput(bytes as f64 / elapsed.as_secs_f64()));
            }
        }
        None
    }
    pub fn goodput(&self) -> Option<Sample> {
        let elapsed = self.last_progress?.saturating_duration_since(self.started?);
        (!self.live_sample && self.delivered >= 65536 && elapsed >= Duration::from_millis(100))
            .then(|| Sample::Goodput(self.delivered as f64 / elapsed.as_secs_f64()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn a_live_bulk_flow_produces_distinct_write_progress_windows_without_idle_samples() {
        let now = Instant::now();
        let mut quality = TcpQuality::default();
        quality.input(&Input::Data(bytes::Bytes::from_static(b"request")), now);
        for window in 1..=5 {
            let at = now + Duration::from_secs(window);
            let sample = quality
                .progress(window * 65536, 0, at)
                .expect("live goodput");
            assert!(matches!(sample, Sample::Goodput(value) if value == 65536.0));
            assert!(
                quality
                    .progress(window * 65536, 0, at + Duration::from_millis(100))
                    .is_none()
            );
        }
        assert!(
            quality.goodput().is_none(),
            "finishing does not duplicate a live sample"
        );
    }
}
