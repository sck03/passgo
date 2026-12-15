//! Bounded request inboxes; admit raw bytes before decoding a native frame.
use crate::{Event, Result};
use bytes::Bytes;
use passgo_protocol::wire::Frame;
use std::sync::{
    Arc,
    atomic::{AtomicBool, AtomicU64, Ordering},
};
use tokio::sync::{OwnedSemaphorePermit, Semaphore, mpsc};

const RECORDS: usize = 72;
const BYTES: usize = 128 * 1024;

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
    pub active: Arc<AtomicBool>,
    pub counters: Arc<DatagramCounters>,
}
pub(crate) fn channel() -> (Inbox, mpsc::Receiver<Datagram>) {
    let (tx, rx) = mpsc::channel(RECORDS);
    (
        Inbox {
            tx,
            budget: Arc::new(Semaphore::new(BYTES)),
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
        if bytes.len() > BYTES {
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
    fn unauthenticated_count_bytes_and_drop_are_bounded() {
        let (inbox, mut received) = channel();
        inbox.deliver(Bytes::from_static(b"unauthenticated"));
        assert_eq!(received.len(), 0);
        assert_eq!(inbox.budget.available_permits(), BYTES);
        inbox.active.store(true, Ordering::Release);
        for _ in 0..RECORDS + 1 {
            inbox.deliver(Bytes::new());
        }
        assert_eq!(received.len(), RECORDS);
        assert_eq!(
            inbox.counters.received.load(Ordering::Relaxed),
            RECORDS as u64 + 2
        );
        assert_eq!(
            inbox.counters.enqueued.load(Ordering::Relaxed),
            RECORDS as u64
        );
        assert_eq!(inbox.counters.inactive_dropped.load(Ordering::Relaxed), 1);
        assert_eq!(inbox.counters.queue_dropped.load(Ordering::Relaxed), 1);
        assert_eq!(inbox.budget.available_permits(), BYTES - RECORDS);
        while received.try_recv().is_ok() {}
        inbox.deliver(Bytes::from(vec![0; BYTES / 2]));
        inbox.deliver(Bytes::from(vec![0; BYTES / 2]));
        inbox.deliver(Bytes::from_static(b"over budget"));
        assert_eq!(received.len(), 2);
        assert_eq!(inbox.counters.byte_dropped.load(Ordering::Relaxed), 1);
        assert_eq!(inbox.budget.available_permits(), 0);
        drop(received);
        assert_eq!(inbox.budget.available_permits(), BYTES);
        inbox.deliver(Bytes::from_static(b"closed"));
        assert_eq!(inbox.budget.available_permits(), BYTES);
    }
}
