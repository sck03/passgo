//! Per-request datagram handoff. Inactive requests never allocate a queue item.
use crate::{Event, Result};
use bytes::Bytes;
use passgo_protocol::wire::Frame;
use std::{
    sync::{
        Arc, OnceLock,
        atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering},
    },
    time::Instant,
};
use tokio::sync::mpsc;

/// Implemented by the runtime. A successful charge transfers exactly one
/// reservation to the inbox, including when its receiver closes concurrently.
pub trait DatagramBudget: Send + Sync {
    fn try_charge(&self, bytes: usize) -> std::result::Result<(), DatagramPressure>;
    fn release(&self, bytes: usize);
}

pub enum DatagramPressure {
    Shared,
    FairShare,
}

/// Standalone HTTP transports without a runtime share the configured QUIC
/// queue size. PassGo installs its process-wide budget before activation.
pub(crate) struct ConnectionBudget(AtomicUsize);
impl ConnectionBudget {
    pub fn new(bytes: usize) -> Self {
        Self(AtomicUsize::new(bytes))
    }
}
impl DatagramBudget for ConnectionBudget {
    fn try_charge(&self, bytes: usize) -> std::result::Result<(), DatagramPressure> {
        self.0
            .try_update(Ordering::Relaxed, Ordering::Relaxed, |n| {
                n.checked_sub(bytes)
            })
            .map(|_| ())
            .map_err(|_| DatagramPressure::Shared)
    }
    fn release(&self, bytes: usize) {
        self.0.fetch_add(bytes, Ordering::Relaxed);
    }
}

/// Request-local observations. Sent means accepted by QUIC, not delivered.
#[derive(Default)]
pub struct DatagramCounters {
    pub sent: AtomicU64,
    pub received: AtomicU64,
    pub enqueued: AtomicU64,
    pub byte_dropped: AtomicU64,
    pub fair_dropped: AtomicU64,
    pub closed_dropped: AtomicU64,
    pub repair_dropped: AtomicU64,
    pub inactive_dropped: AtomicU64,
    pub too_large: AtomicU64,
    pub send_failed: AtomicU64,
    pub send_wait_micros: AtomicU64,
    pub queued_bytes: AtomicUsize,
    pub peak_bytes: AtomicUsize,
    pub max_queue_micros: AtomicU64,
    pub needs: AtomicU64,
    pub need_bytes: AtomicU64,
    pub repair_bytes: AtomicU64,
    pub repair_peak_bytes: AtomicUsize,
}

pub(crate) struct Datagram {
    bytes: Bytes,
    budget: Arc<dyn DatagramBudget>,
    counters: Arc<DatagramCounters>,
    at: Instant,
}
impl Datagram {
    fn charge(size: usize) -> usize {
        // Includes channel block space, the QUIC buffer owner and framing.
        size.saturating_add(std::mem::size_of::<Self>() + 64)
    }
    pub fn decode(self) -> Result<Event> {
        self.counters.max_queue_micros.fetch_max(
            self.at.elapsed().as_micros().min(u64::MAX as u128) as u64,
            Ordering::Relaxed,
        );
        Ok(Event {
            frame: Frame::decode(&self.bytes)?,
            native: true,
        })
    }
}
impl Drop for Datagram {
    fn drop(&mut self) {
        let charge = Self::charge(self.bytes.len());
        self.counters
            .queued_bytes
            .fetch_sub(charge, Ordering::Relaxed);
        self.budget.release(charge);
    }
}
#[derive(Clone)]
pub(crate) struct Inbox {
    tx: mpsc::UnboundedSender<Datagram>,
    fallback: Arc<ConnectionBudget>,
    pub budget: Arc<OnceLock<Arc<dyn DatagramBudget>>>,
    pub active: Arc<AtomicBool>,
    pub counters: Arc<DatagramCounters>,
}
pub(crate) fn channel(
    fallback: Arc<ConnectionBudget>,
) -> (Inbox, mpsc::UnboundedReceiver<Datagram>) {
    // A channel item cannot be constructed without owning its byte charge.
    let (tx, rx) = mpsc::unbounded_channel();
    (
        Inbox {
            tx,
            fallback,
            budget: Arc::default(),
            active: Arc::new(AtomicBool::new(false)),
            counters: Arc::default(),
        },
        rx,
    )
}
impl Inbox {
    pub fn deliver(&self, bytes: Bytes) {
        let c = &self.counters;
        c.received.fetch_add(1, Ordering::Relaxed);
        if !self.active.load(Ordering::Acquire) {
            c.inactive_dropped.fetch_add(1, Ordering::Relaxed);
            return;
        }
        let budget = self
            .budget
            .get()
            .cloned()
            .unwrap_or_else(|| self.fallback.clone());
        let charge = Datagram::charge(bytes.len());
        if let Err(reason) = budget.try_charge(charge) {
            match reason {
                DatagramPressure::Shared => &c.byte_dropped,
                DatagramPressure::FairShare => &c.fair_dropped,
            }
            .fetch_add(1, Ordering::Relaxed);
            return;
        }
        let queued = c.queued_bytes.fetch_add(charge, Ordering::Relaxed) + charge;
        c.peak_bytes.fetch_max(queued, Ordering::Relaxed);
        let item = Datagram {
            bytes,
            budget,
            counters: c.clone(),
            at: Instant::now(),
        };
        if self.tx.send(item).is_ok() {
            c.enqueued.fetch_add(1, Ordering::Relaxed);
        } else {
            c.closed_dropped.fetch_add(1, Ordering::Relaxed);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn shared_credit_covers_empty_records_and_returns_on_drop_and_close() {
        let bytes = Datagram::charge(0) * 2048;
        let shared = Arc::new(ConnectionBudget::new(bytes));
        let (a, mut first) = channel(shared.clone());
        let (b, second) = channel(shared.clone());
        a.deliver(Bytes::from_static(b"early"));
        assert_eq!(a.counters.inactive_dropped.load(Ordering::Relaxed), 1);
        for inbox in [&a, &b] {
            inbox.active.store(true, Ordering::Release);
        }
        for _ in 0..2048 {
            a.deliver(Bytes::new());
        }
        assert_eq!(first.len(), 2048);
        assert_eq!(a.counters.peak_bytes.load(Ordering::Relaxed), bytes);
        b.deliver(Bytes::new());
        assert!(second.is_empty());
        assert_eq!(b.counters.byte_dropped.load(Ordering::Relaxed), 1);
        drop(first.try_recv().expect("item"));
        b.deliver(Bytes::new());
        assert_eq!(second.len(), 1);
        drop(first);
        drop(second);
        b.deliver(Bytes::new());
        assert_eq!(b.counters.closed_dropped.load(Ordering::Relaxed), 1);
        assert_eq!(shared.0.load(Ordering::Relaxed), bytes);
        assert_eq!(a.counters.queued_bytes.load(Ordering::Relaxed), 0);
    }
}
