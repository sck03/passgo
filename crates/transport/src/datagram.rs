//! Bounded request inboxes; admit raw bytes before decoding a native frame.
use crate::{Event, Result};
use bytes::Bytes;
use passgo_protocol::wire::Frame;
use std::sync::{
    Arc,
    atomic::{AtomicBool, AtomicU64, Ordering},
};
use tokio::sync::{OwnedSemaphorePermit, Semaphore, mpsc};

/// Request-local observations. Sent means accepted by QUIC, not delivered.
#[derive(Default)]
pub struct DatagramCounters {
    pub sent: AtomicU64,
    pub received: AtomicU64,
    pub enqueued: AtomicU64,
    pub queue_dropped: AtomicU64,
    pub byte_dropped: AtomicU64,
    pub inactive_dropped: AtomicU64,
    pub too_large: AtomicU64,
    pub send_failed: AtomicU64,
    pub send_wait_micros: AtomicU64,
}

pub(crate) struct Datagram {
    bytes: Bytes,
    _reservation: OwnedSemaphorePermit,
}
impl Datagram {
    pub fn decode(self) -> Result<Event> {
        Ok(Event {
            frame: Frame::decode(&self.bytes)?,
            native: true,
        })
    }
}
#[derive(Clone)]
pub(crate) struct Inbox {
    tx: mpsc::Sender<Datagram>,
    budget: Arc<Semaphore>,
    max_bytes: usize,
    pub active: Arc<AtomicBool>,
    pub counters: Arc<DatagramCounters>,
}
pub(crate) fn channel(
    budget: Arc<Semaphore>,
    max_bytes: usize,
    payload: usize,
) -> (Inbox, mpsc::Receiver<Datagram>) {
    // Bound tiny/empty records as well as payload bytes. All active requests
    // draw from one connection budget, and dequeue/drop releases the permits.
    let records = max_bytes.div_ceil(payload.clamp(512, 1200)).max(1);
    let (tx, rx) = mpsc::channel(records);
    (
        Inbox {
            tx,
            budget,
            max_bytes,
            active: Arc::new(AtomicBool::new(false)),
            counters: Arc::new(DatagramCounters::default()),
        },
        rx,
    )
}
impl Inbox {
    pub fn deliver(&self, bytes: Bytes) {
        self.counters.received.fetch_add(1, Ordering::Relaxed);
        if !self.active.load(Ordering::Acquire) {
            self.counters
                .inactive_dropped
                .fetch_add(1, Ordering::Relaxed);
            return;
        }
        if bytes.len() > self.max_bytes {
            self.counters.too_large.fetch_add(1, Ordering::Relaxed);
            return;
        }
        let Ok(slot) = self.tx.try_reserve() else {
            self.counters.queue_dropped.fetch_add(1, Ordering::Relaxed);
            return;
        };
        let Ok(reservation) = self
            .budget
            .clone()
            .try_acquire_many_owned(bytes.len().max(1) as u32)
        else {
            self.counters.byte_dropped.fetch_add(1, Ordering::Relaxed);
            return;
        };
        self.counters.enqueued.fetch_add(1, Ordering::Relaxed);
        slot.send(Datagram {
            bytes,
            _reservation: reservation,
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn request_inboxes_share_credit_and_return_it_on_drop() {
        let low = crate::Parameters::default().datagram_bytes();
        let high = crate::Parameters::new(1024 * 1024, crate::Congestion::Cubic).datagram_bytes();
        assert!(low < high && high * 3 <= crate::Parameters::DATAGRAM_RESERVATION);
        let shared = Arc::new(Semaphore::new(low));
        let (a, first) = channel(shared.clone(), low, 1200);
        let (b, second) = channel(shared.clone(), low, 1200);
        for inbox in [&a, &b] {
            inbox.active.store(true, Ordering::Release);
        }
        a.deliver(Bytes::from(vec![0; low]));
        b.deliver(Bytes::from_static(b"later"));
        assert!(second.is_empty());
        drop(first);
        b.deliver(Bytes::from_static(b"later"));
        assert_eq!(second.len(), 1);
        drop(second);
        assert_eq!(shared.available_permits(), low);
    }

    #[test]
    fn unauthenticated_count_bytes_and_drop_are_bounded() {
        let bytes = crate::Parameters::default().datagram_bytes();
        let (inbox, mut received) = channel(Arc::new(Semaphore::new(bytes)), bytes, 1200);
        let records = received.max_capacity();
        inbox.deliver(Bytes::from_static(b"unauthenticated"));
        assert_eq!(received.len(), 0);
        assert_eq!(inbox.budget.available_permits(), bytes);
        inbox.active.store(true, Ordering::Release);
        for _ in 0..records + 1 {
            inbox.deliver(Bytes::new());
        }
        assert_eq!(received.len(), records);
        assert_eq!(
            inbox.counters.received.load(Ordering::Relaxed),
            records as u64 + 2
        );
        assert_eq!(
            inbox.counters.enqueued.load(Ordering::Relaxed),
            records as u64
        );
        assert_eq!(inbox.counters.inactive_dropped.load(Ordering::Relaxed), 1);
        assert_eq!(inbox.counters.queue_dropped.load(Ordering::Relaxed), 1);
        assert_eq!(inbox.budget.available_permits(), bytes - records);
        while received.try_recv().is_ok() {}
        inbox.deliver(Bytes::from(vec![0; bytes / 2]));
        inbox.deliver(Bytes::from(vec![0; bytes / 2]));
        inbox.deliver(Bytes::from_static(b"over budget"));
        assert_eq!(received.len(), 2);
        assert_eq!(inbox.counters.byte_dropped.load(Ordering::Relaxed), 1);
        assert_eq!(inbox.budget.available_permits(), 0);
        drop(received);
        assert_eq!(inbox.budget.available_permits(), bytes);
        inbox.deliver(Bytes::from_static(b"closed"));
        assert_eq!(inbox.budget.available_permits(), bytes);
    }
}
