//! Per-item leases shared by packet queues, fragment tables and transport
//! inboxes. The queue owner never reserves its potential peak up front.
use super::Pool;
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum QueuePressure {
    Shared,
    FairShare,
}

#[derive(Clone)]
pub struct QueueBudget(Arc<Owner>);
struct Owner {
    pool: Arc<Pool>,
    used: AtomicUsize,
    peak: AtomicUsize,
    ingress: bool,
}

#[must_use]
pub struct QueueLease {
    owner: Arc<Owner>,
    bytes: usize,
}

impl Pool {
    pub fn queue(self: &Arc<Self>, ingress: bool) -> QueueBudget {
        QueueBudget(Arc::new(Owner {
            pool: self.clone(),
            used: AtomicUsize::new(0),
            peak: AtomicUsize::new(0),
            ingress,
        }))
    }
}

impl QueueBudget {
    /// Independent fairness accounting against the same underlying pool.
    pub fn sibling(&self) -> Self {
        self.0.pool.queue(self.0.ingress)
    }
    /// A mutable reservation for a reassembly/repair table. Shrinks refund
    /// immediately. Failed growth leaves the existing storage untouched.
    pub fn storage(&self) -> QueueLease {
        QueueLease {
            owner: self.0.clone(),
            bytes: 0,
        }
    }

    pub fn share(&self) -> usize {
        self.0.pool.direction_share(self.0.ingress)
    }
    pub fn used(&self) -> usize {
        self.0.used.load(Ordering::Relaxed)
    }
    pub fn peak(&self) -> usize {
        self.0.peak.load(Ordering::Relaxed)
    }

    /// Account for the queue node, lease, allocation and metadata even when
    /// a progress handoff is reserved before the first packet arrives.
    pub const fn item_bytes(payload: usize) -> usize {
        payload.saturating_add(128)
    }

    /// Charge a payload plus the queue node, lease, allocation and metadata.
    /// Call before allocation, including for a zero-length datagram.
    pub fn try_reserve(&self, payload: usize) -> Result<QueueLease, QueuePressure> {
        self.try_reserve_storage(Self::item_bytes(payload))
    }

    pub fn try_reserve_storage(&self, bytes: usize) -> Result<QueueLease, QueuePressure> {
        let bytes = bytes.max(std::mem::size_of::<QueueLease>());
        self.0.charge(bytes)?;
        Ok(QueueLease {
            owner: self.0.clone(),
            bytes,
        })
    }

    /// Cancellation is safe. A waiter owns no resources until granted.
    pub async fn reserve(&self, payload: usize) -> QueueLease {
        loop {
            let ready = self.0.pool.changed.notified();
            if let Ok(lease) = self.try_reserve(payload) {
                return lease;
            }
            self.0.pool.capacity.wait(ready).await;
        }
    }

    pub(crate) fn datagram_budget(&self) -> Arc<dyn passgo_transport::DatagramBudget> {
        self.0.clone()
    }
}

impl Owner {
    fn charge(&self, bytes: usize) -> Result<(), QueuePressure> {
        let pool = &self.pool;
        let mut s = pool.state.lock().expect("resource state");
        let limit = pool.buffer_limit();
        let free = limit.saturating_sub(s.total.bytes);
        if bytes > free || self.ingress && bytes > (limit / 2).saturating_sub(s.ingress_bytes) {
            return Err(QueuePressure::Shared);
        }
        // A stalled producer cannot consume the last share. Queues only count
        // while nonempty. A draining queue can immediately borrow unused space.
        let used = self.used.load(Ordering::Relaxed);
        // Honour ready admission in full. While a larger request is still
        // blocked, keep room for it to make progress without freezing packets
        // on all existing paths. A draining owner can always try its first item.
        if !s.waiting.is_empty() {
            if let Some(ready) = s
                .waiting
                .iter()
                .find(|w| pool.available(&s, &w.key, w.bytes))
            {
                if bytes > free.saturating_sub(ready.bytes) {
                    return Err(QueuePressure::Shared);
                }
            } else if used != 0 && bytes > free / 2 && pool.has_buffer_waiter(&s) {
                return Err(QueuePressure::FairShare);
            }
        }
        let active = s.queues + usize::from(used == 0);
        let fair = (s.queued + free) / (active + 1);
        if used > 0 && used.saturating_add(bytes) > fair.saturating_add(free / 2) {
            return Err(QueuePressure::FairShare);
        }
        s.total.bytes += bytes;
        s.queued += bytes;
        s.queues = active;
        if self.ingress {
            s.ingress_bytes += bytes;
        }
        self.used.store(used + bytes, Ordering::Relaxed);
        self.peak.fetch_max(used + bytes, Ordering::Relaxed);
        Ok(())
    }

    fn refund(&self, bytes: usize) {
        let pool = &self.pool;
        let mut s = pool.state.lock().expect("resource state");
        s.total.bytes -= bytes;
        s.queued -= bytes;
        if self.ingress {
            s.ingress_bytes -= bytes;
        }
        if self.used.fetch_sub(bytes, Ordering::Relaxed) == bytes {
            s.queues -= 1;
        }
        drop(s);
        pool.changed.notify_waiters();
    }
}

impl passgo_transport::DatagramBudget for Owner {
    fn try_charge(&self, bytes: usize) -> Result<(), passgo_transport::DatagramPressure> {
        self.charge(bytes).map_err(|reason| match reason {
            QueuePressure::Shared => passgo_transport::DatagramPressure::Shared,
            QueuePressure::FairShare => passgo_transport::DatagramPressure::FairShare,
        })
    }

    fn release(&self, bytes: usize) {
        self.refund(bytes);
    }
}

impl QueueLease {
    pub fn bytes(&self) -> usize {
        self.bytes
    }

    pub fn resize(&mut self, bytes: usize) -> Result<(), QueuePressure> {
        if bytes > self.bytes {
            self.owner.charge(bytes - self.bytes)?;
        } else if bytes < self.bytes {
            self.owner.refund(self.bytes - bytes);
        }
        self.bytes = bytes;
        Ok(())
    }
}
impl Drop for QueueLease {
    fn drop(&mut self) {
        if self.bytes > 0 {
            self.owner.refund(self.bytes);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::ClientResources;

    #[tokio::test]
    async fn empty_datagrams_borrow_fairly_and_recover_across_pressure_and_cancellation() {
        let pool = Pool::client(&ClientResources {
            buffer_bytes: 4 << 20,
            ..Default::default()
        });
        let first = pool.queue(false);
        let other = pool.queue(false);
        let mut leases = Vec::new();
        for _ in 0..1024 {
            leases.push(first.try_reserve(0).expect("empty"));
        }
        assert_eq!(first.used(), 1024 * 128);
        while let Ok(lease) = first.try_reserve(16000) {
            leases.push(lease);
        }
        let second = other.try_reserve(16000).expect("second queue has room");
        let peak = first.peak();
        pool.refresh_capacity(1 << 20);
        assert!(first.try_reserve(0).is_err());
        assert!(pool.view(None).buffer_used > pool.buffer_limit());
        assert!(
            tokio::time::timeout(std::time::Duration::from_millis(5), first.reserve(0))
                .await
                .is_err()
        );
        assert_eq!(first.used(), peak);
        drop(leases);
        drop(second);
        assert_eq!(pool.view(None).buffer_used, 0);
        assert_eq!(first.used(), 0);
        assert_eq!(first.peak(), peak);
        pool.refresh_capacity(8 << 20);
        let empty = first.reserve(0).await;
        assert!(first.used() > 0);
        drop(empty);
        assert_eq!(pool.view(None).buffer_used, 0);
    }

    #[test]
    fn automatic_waiting_tracks_available_memory_and_explicit_values_are_preserved() {
        let pool = Pool::client(&ClientResources::default());
        pool.refresh_capacity(4 << 20);
        let small = pool.view(None).pending_limit;
        pool.refresh_capacity(64 << 20);
        let recovering = pool.view(None).pending_limit;
        assert!((small + 1..small * 16).contains(&recovering));
        pool.refresh_capacity(64 << 20);
        assert!(pool.view(None).pending_limit > recovering);
        for count in [0, 3, 400] {
            let pool = Pool::client(&ClientResources {
                pending: Some(count),
                ..Default::default()
            });
            assert_eq!(pool.view(None).pending_limit, count);
        }
    }

    #[tokio::test]
    async fn waiting_for_a_larger_flow_preserves_progress_and_ready_admission() {
        use passgo_protocol::Kind;
        let pool = Pool::client(&ClientResources {
            buffer_bytes: 4 << 20,
            ..Default::default()
        });
        let active = pool
            .acquire_reserved_with("active".into(), Kind::Udp, 3 << 20, || {})
            .await
            .expect("active");
        let mut opening =
            Box::pin(pool.acquire_reserved_with("other".into(), Kind::Tcp, 2 << 20, || {}));
        assert!(futures_util::poll!(&mut opening).is_pending());
        let queue = pool.queue(false);
        for _ in 0..2048 {
            let packet = queue.try_reserve(1200).expect("in-flight UDP");
            drop(packet);
        }
        drop(active);
        assert!(queue.try_reserve_storage((2 << 20) + 1).is_err());
        let packet = queue.try_reserve(1200).expect("spare bytes");
        let grant = opening.await.expect("ready admission");
        drop((grant, packet));
        assert_eq!(pool.view(None).buffer_used, 0);
    }
}
