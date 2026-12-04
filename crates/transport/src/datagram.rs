//! Bounded request inboxes; admit raw bytes before decoding a native frame.
use crate::{Event, Result};
use bytes::Bytes;
use passgo_protocol::wire::Frame;
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};
use tokio::sync::{OwnedSemaphorePermit, Semaphore, mpsc};

const RECORDS: usize = 72;
const BYTES: usize = 128 * 1024;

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
}
pub(crate) fn channel() -> (Inbox, mpsc::Receiver<Datagram>) {
    let (tx, rx) = mpsc::channel(RECORDS);
    (
        Inbox {
            tx,
            budget: Arc::new(Semaphore::new(BYTES)),
            active: Arc::new(AtomicBool::new(false)),
        },
        rx,
    )
}
impl Inbox {
    pub fn deliver(&self, bytes: Bytes) {
        if !self.active.load(Ordering::Acquire) || bytes.len() > BYTES {
            return;
        }
        let Ok(slot) = self.tx.try_reserve() else {
            return;
        };
        let Ok(reservation) = self
            .budget
            .clone()
            .try_acquire_many_owned(bytes.len().max(1) as u32)
        else {
            return;
        };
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
        assert_eq!(inbox.budget.available_permits(), BYTES - RECORDS);
        while received.try_recv().is_ok() {}
        inbox.deliver(Bytes::from(vec![0; BYTES / 2]));
        inbox.deliver(Bytes::from(vec![0; BYTES / 2]));
        inbox.deliver(Bytes::from_static(b"over budget"));
        assert_eq!(received.len(), 2);
        assert_eq!(inbox.budget.available_permits(), 0);
        drop(received);
        assert_eq!(inbox.budget.available_permits(), BYTES);
        inbox.deliver(Bytes::from_static(b"closed"));
        assert_eq!(inbox.budget.available_permits(), BYTES);
    }
}
