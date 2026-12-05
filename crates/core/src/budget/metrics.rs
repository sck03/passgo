//! Submission accounting; encoded bytes handed to transport are not WAN bytes.
use super::*;
#[derive(Default)]
pub(super) struct Metrics {
    data: AtomicU64,
    control: AtomicU64,
    repair: AtomicU64,
    redundancy: AtomicU64,
    recovery: AtomicU64,
    pub expired: AtomicU64,
    pub optional_unconfirmed: AtomicU64,
}
impl Budget {
    pub(crate) fn submitted(&self, op: &str, bytes: usize) {
        let counter = match op {
            "BYTES" | "PACKET" | "SYMBOL" => &self.metrics.data,
            "FILL" => &self.metrics.repair,
            "PARITY" => &self.metrics.redundancy,
            "ATTACH" | "ATTACHED" | "STATUS" | "STATE" => &self.metrics.recovery,
            _ => &self.metrics.control,
        };
        counter.fetch_add(bytes as u64, Ordering::Relaxed);
    }
    pub(crate) fn metrics(&self) -> passgo_control::BudgetView {
        let m = &self.metrics;
        passgo_control::BudgetView {
            encoded_data_bytes: m.data.load(Ordering::Relaxed),
            control_bytes: m.control.load(Ordering::Relaxed),
            repair_bytes: m.repair.load(Ordering::Relaxed),
            redundancy_bytes: m.redundancy.load(Ordering::Relaxed),
            recovery_control_bytes: m.recovery.load(Ordering::Relaxed),
            udp_expired_before_send: m.expired.load(Ordering::Relaxed),
            optional_send_unconfirmed: m.optional_unconfirmed.load(Ordering::Relaxed),
            pending_jobs: MAX_WAITERS - self.slots.available_permits(),
            wan_bytes: None,
        }
    }
    pub(crate) fn expired_udp(&self) {
        self.metrics.expired.fetch_add(1, Ordering::Relaxed);
    }
    pub(crate) fn optional_unconfirmed(&self) {
        self.metrics
            .optional_unconfirmed
            .fetch_add(1, Ordering::Relaxed);
    }
}
