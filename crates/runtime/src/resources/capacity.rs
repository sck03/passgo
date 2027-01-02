//! Demand-driven host observations. No timer, task or I/O while idle. Sampling
//! never blocks packet processing or runs file-system calls under the pool lock.
use super::Pool;
use std::sync::{
    Arc, Weak,
    atomic::{AtomicU64, AtomicUsize, Ordering},
};
use std::time::Instant;

pub(super) struct Capacity {
    limit: AtomicUsize,
    auto: Option<Monitor>,
}

struct Monitor {
    owner: Weak<Pool>,
    server: bool,
    since: Instant,
    next: AtomicU64,
}

impl Capacity {
    pub(super) fn fixed(bytes: usize) -> Self {
        Self {
            limit: AtomicUsize::new(bytes),
            auto: None,
        }
    }

    pub(super) fn monitor(&mut self, owner: Weak<Pool>, server: bool) {
        self.auto = Some(Monitor {
            owner,
            server,
            since: Instant::now(),
            next: AtomicU64::new(1),
        });
    }

    pub(super) fn get(&self) -> usize {
        if let Some(m) = &self.auto {
            let now = m.since.elapsed().as_secs();
            let due = m.next.load(Ordering::Relaxed);
            if now >= due
                && let Ok(runtime) = tokio::runtime::Handle::try_current()
                && m.next
                    .compare_exchange(due, u64::MAX, Ordering::Relaxed, Ordering::Relaxed)
                    .is_ok()
            {
                let owner = m.owner.clone();
                let server = m.server;
                runtime.spawn_blocking(move || {
                    let bytes = passgo_socket::memory::budget(server);
                    if let Some(pool) = owner.upgrade() {
                        pool.refresh_capacity(bytes);
                        if let Some(m) = &pool.capacity.auto {
                            m.next
                                .store(m.since.elapsed().as_secs() + 1, Ordering::Release);
                        }
                    }
                });
            }
        }
        self.limit.load(Ordering::Acquire)
    }
    pub(super) fn automatic(&self) -> bool {
        self.auto.is_some()
    }

    pub(super) async fn wait(&self, ready: impl std::future::Future<Output = ()>) {
        if self.automatic() {
            // A blocked producer may be the only active user. Retry on demand
            // so host recovery can be observed without an unrelated refund.
            let _ = tokio::time::timeout(std::time::Duration::from_secs(1), ready).await;
        } else {
            ready.await;
        }
    }
}

impl Pool {
    pub(super) fn monitored(pool: Arc<Self>, server: bool, automatic: bool) -> Arc<Self> {
        if !automatic {
            return pool;
        }
        let mut inner = Arc::into_inner(pool).expect("unpublished pool");
        Arc::new_cyclic(|owner| {
            inner.capacity.monitor(owner.clone(), server);
            inner
        })
    }

    pub(super) fn refresh_capacity(&self, bytes: usize) {
        // Existing leases and advertised credit remain valid during shrink.
        let current = self.capacity.limit.load(Ordering::Acquire);
        // React to pressure immediately, ramp up slowly after transient relief.
        let bytes = if self.capacity.automatic() && bytes > current {
            current + (bytes - current).div_ceil(4)
        } else {
            bytes
        };
        if self.capacity.limit.swap(bytes, Ordering::AcqRel) != bytes {
            self.changed.notify_waiters();
        }
    }

    pub(super) fn pending_capacity(&self) -> usize {
        self.pending_limit
            .unwrap_or_else(|| self.buffer_limit() / super::FLOW_METADATA)
    }

    pub(super) fn group_capacity(&self) -> usize {
        self.group_pending
            .unwrap_or_else(|| self.pending_capacity())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use passgo_protocol::Kind;
    use std::collections::BTreeMap;

    #[tokio::test]
    async fn live_flows_and_ingress_survive_growth_and_a_second_contraction() {
        let pool = Pool::monitored(
            Pool::new(0, None, BTreeMap::new(), None, None, 2000, 4 << 20),
            false,
            true,
        );
        let old = pool
            .acquire_reserved_with("existing".into(), Kind::Tcp, 2 << 20, || {})
            .await
            .expect("existing TCP");
        let ingress = pool.try_ingress(1 << 20).expect("adapter");
        let initial = pool.direction_share(true);
        let queue = pool.queue(true);
        let mut pending = Box::pin(queue.reserve(1 << 20));
        assert!(futures_util::poll!(&mut pending).is_pending());
        pool.refresh_capacity(64 << 20);
        let packet = pending.await;
        assert_eq!(pool.buffer_limit(), 19 << 20);
        let new = pool
            .acquire_reserved_with("new".into(), Kind::Udp, 5 << 20, || {})
            .await
            .expect("admission above startup capacity");
        assert!(pool.direction_share(true) > initial);
        let live = pool.view(None).buffer_used;
        pool.refresh_capacity(4 << 20);
        assert_eq!(pool.view(None).buffer_used, live);
        assert!(queue.try_reserve(0).is_err());
        assert!(pool.try_ingress(1).is_none());
        drop((packet, new));
        let recovered = queue.try_reserve(0).expect("drain restores progress");
        assert_eq!(pool.view(None).buffer_used, (3 << 20) + recovered.bytes());
        drop((recovered, ingress, old));
        assert_eq!(pool.view(None).buffer_used, 0);
    }

    #[tokio::test(start_paused = true)]
    async fn waiting_admission_rechecks_automatic_capacity_without_a_refund() {
        let pool = Pool::monitored(
            Pool::new(0, None, BTreeMap::new(), 2, 2, 2000, 100),
            false,
            true,
        );
        let owner = pool
            .acquire_reserved_with("owner".into(), Kind::Tcp, 80, || {})
            .await
            .expect("owner");
        let mut waiting = Box::pin(pool.acquire_reserved_with("next".into(), Kind::Udp, 30, || {}));
        assert!(futures_util::poll!(&mut waiting).is_pending());

        // Change the observation without waking waiters. The waiting path must
        // drive the next capacity check, even when no lease is being returned.
        pool.capacity.limit.store(120, Ordering::Release);
        tokio::time::advance(std::time::Duration::from_secs(1)).await;
        let admitted = waiting.await.expect("memory recovery admits waiting flow");
        assert_eq!(pool.view(None).pending_used, 0);
        assert_eq!(pool.view(None).buffer_used, 110);
        drop((admitted, owner));
        assert_eq!(pool.view(None).buffer_used, 0);
    }
}
