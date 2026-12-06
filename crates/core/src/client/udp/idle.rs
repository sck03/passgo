use std::time::Duration;
use tokio::time::Instant;

/// Shared by direct and proxy UDP, regardless of the ingress adapter.
pub(super) struct Idle(Instant);
impl Idle {
    const TIMEOUT: Duration = Duration::from_secs(120);
    pub(super) fn new() -> Self {
        Self(Instant::now() + Self::TIMEOUT)
    }
    pub(super) fn touch(&mut self) {
        self.0 = Instant::now() + Self::TIMEOUT;
    }
    pub(super) fn deadline(&self) -> Instant {
        self.0
    }
}
