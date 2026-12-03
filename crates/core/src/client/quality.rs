//! Passive, per-flow measurements. Only bounded summaries leave the data path.
use crate::{selector::Sample, session::tcp::Input};
use std::time::{Duration, Instant};

#[derive(Default)]
pub(super) struct TcpQuality {
    started: Option<Instant>,
    first_reply: bool,
    last_progress: Option<Instant>,
    delivered: u64,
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
    pub fn progress(&mut self, uploaded: u64, downloaded: u64, now: Instant) {
        // Only acknowledged uploads or actual application writes are useful bytes.
        let delivered = uploaded.max(downloaded);
        if delivered > self.delivered {
            self.started.get_or_insert(now);
            self.delivered = delivered;
            self.last_progress = Some(now);
        }
    }
    pub fn goodput(&self) -> Option<Sample> {
        let elapsed = self.last_progress?.saturating_duration_since(self.started?);
        (self.delivered >= 65536 && elapsed >= Duration::from_millis(100))
            .then(|| Sample::Goodput(self.delivered as f64 / elapsed.as_secs_f64()))
    }
}
