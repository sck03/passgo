//! Complete local record submissions. A budget payment can precede a failed
//! write. Neither a payment nor a completed submission proves WAN delivery.
use super::*;
#[derive(Default)]
pub struct Metrics {
    wait: AtomicU64,
    transport: AtomicU64,
    window: AtomicU64,
    writer: AtomicU64,
    written: AtomicU64,
    pending_peak: AtomicU64,
    data: AtomicU64,
    control: AtomicU64,
    repair: AtomicU64,
    redundancy: AtomicU64,
    recovery: AtomicU64,
    pub expired: AtomicU64,
    pub optional_unconfirmed: AtomicU64,
}
/// Dropping a cancelled future still records its time; no per-flow histories.
pub struct Wait<'a> {
    counters: [Option<&'a AtomicU64>; 2],
    started: Option<Instant>,
}
impl<'a> Wait<'a> {
    fn new(counters: [Option<&'a AtomicU64>; 2]) -> Self {
        Self {
            started: counters.iter().any(Option::is_some).then(Instant::now),
            counters,
        }
    }
}
impl Drop for Wait<'_> {
    fn drop(&mut self) {
        if let Some(started) = self.started {
            let micros = started.elapsed().as_micros().min(u64::MAX as u128) as u64;
            for counter in self.counters.iter().flatten() {
                counter.fetch_add(micros, Ordering::Relaxed);
            }
        }
    }
}
impl Budget {
    pub fn wait_for_budget(&self) -> Wait<'_> {
        Wait::new([Some(&self.metrics.wait), None])
    }
    pub fn wait_for_transport(&self) -> Wait<'_> {
        Wait::new([Some(&self.metrics.transport), None])
    }
    pub fn wait_for_tcp(&self, window: bool, pending: usize) -> Wait<'_> {
        self.metrics
            .pending_peak
            .fetch_max(pending as u64, Ordering::Relaxed);
        Wait::new([
            window.then_some(&self.metrics.window),
            (pending != 0).then_some(&self.metrics.writer),
        ])
    }
    pub fn socket_written(&self, bytes: usize) {
        self.metrics
            .written
            .fetch_add(bytes as u64, Ordering::Relaxed);
    }
    pub fn submitted(&self, op: &str, bytes: usize) {
        let counter = match passgo_protocol::Operation::from(op).category() {
            passgo_protocol::Category::Data => &self.metrics.data,
            passgo_protocol::Category::Repair => &self.metrics.repair,
            passgo_protocol::Category::Redundancy => &self.metrics.redundancy,
            passgo_protocol::Category::Recovery => &self.metrics.recovery,
            passgo_protocol::Category::Control => &self.metrics.control,
        };
        counter.fetch_add(bytes as u64, Ordering::Relaxed);
    }
    pub fn submitted_bytes(&self) -> u64 {
        let m = &self.metrics;
        [&m.data, &m.control, &m.repair, &m.redundancy, &m.recovery]
            .into_iter()
            .map(|counter| counter.load(Ordering::Relaxed))
            .fold(0, u64::saturating_add)
    }
    /// Explicit diagnostic read, kept out of periodic control snapshots.
    pub fn backpressure(&self) -> passgo_control::BackpressureView {
        let m = &self.metrics;
        passgo_control::BackpressureView {
            sampled_at: None,
            resident_bytes: None,
            budget_wait_micros: m.wait.load(Ordering::Relaxed),
            transport_send_wait_micros: m.transport.load(Ordering::Relaxed),
            tcp_window_blocked_micros: m.window.load(Ordering::Relaxed),
            tcp_write_pending_micros: m.writer.load(Ordering::Relaxed),
            tcp_socket_written_bytes: m.written.load(Ordering::Relaxed),
            tcp_pending_peak_bytes: m.pending_peak.load(Ordering::Relaxed),
        }
    }
    /// Both runtime roles account for the same classes of submitted records.
    pub fn metrics(&self) -> passgo_control::BudgetView {
        let m = &self.metrics;
        passgo_control::BudgetView {
            encoded_data_bytes: m.data.load(Ordering::Relaxed),
            control_bytes: m.control.load(Ordering::Relaxed),
            repair_bytes: m.repair.load(Ordering::Relaxed),
            redundancy_bytes: m.redundancy.load(Ordering::Relaxed),
            recovery_control_bytes: m.recovery.load(Ordering::Relaxed),
            udp_expired_before_send: m.expired.load(Ordering::Relaxed),
            optional_send_unconfirmed: m.optional_unconfirmed.load(Ordering::Relaxed),
            pending_jobs: self
                .schedule
                .lock()
                .expect("exit scheduler")
                .devices
                .iter()
                .flat_map(|d| &d.queues)
                .map(VecDeque::len)
                .sum(),
            wan_bytes: None,
        }
    }
    pub fn expired_udp(&self) {
        self.metrics.expired.fetch_add(1, Ordering::Relaxed);
    }
    pub fn optional_unconfirmed(&self) {
        self.metrics
            .optional_unconfirmed
            .fetch_add(1, Ordering::Relaxed);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test(start_paused = true)]
    async fn cancelled_waits_are_accounted_and_pending_memory_is_a_high_water_mark() {
        let budget = Budget::new(1024);
        {
            let _wait = budget.wait_for_tcp(true, 32);
            tokio::time::advance(Duration::from_millis(10)).await;
        }
        {
            let _wait = budget.wait_for_tcp(false, 1);
            tokio::time::advance(Duration::from_millis(5)).await;
        }
        let wait = budget.wait_for_transport();
        tokio::time::advance(Duration::from_millis(3)).await;
        drop(wait);
        budget.socket_written(8);
        let view = budget.backpressure();
        assert_eq!(view.tcp_window_blocked_micros, 10000);
        assert_eq!(view.tcp_write_pending_micros, 15000);
        assert_eq!(view.transport_send_wait_micros, 3000);
        assert_eq!(view.tcp_pending_peak_bytes, 32);
        assert_eq!(view.tcp_socket_written_bytes, 8);
    }
}
