//! Packet ownership, backpressure and diagnostics shared by direct, H2 and H3.
use super::*;
use crate::resources::{Pool, QueueBudget, QueueLease, QueuePressure};
use std::sync::atomic::AtomicU64;

pub(in crate::client) struct Metrics {
    pub(super) send: QueueBudget,
    reply: QueueBudget,
    pub(super) sent: AtomicU64,
    received: AtomicU64,
    fair: AtomicU64,
    pub(super) stale: AtomicU64,
    pub(super) waits: AtomicU64,
}

impl Metrics {
    fn new(pool: &Arc<Pool>) -> Self {
        Self {
            send: pool.queue(false),
            reply: pool.queue(false),
            sent: AtomicU64::new(0),
            received: AtomicU64::new(0),
            fair: AtomicU64::new(0),
            stale: AtomicU64::new(0),
            waits: AtomicU64::new(0),
        }
    }

    pub(in crate::client) fn snapshot(&self, dropped: u64) -> passgo_control::UdpView {
        passgo_control::UdpView {
            sent: self.sent.load(Ordering::Relaxed),
            received: self.received.load(Ordering::Relaxed),
            dropped,
            fair_share_dropped: self.fair.load(Ordering::Relaxed),
            stale_dropped: self.stale.load(Ordering::Relaxed),
            send_waits: self.waits.load(Ordering::Relaxed),
            send_queue_bytes: self.send.used(),
            reply_queue_bytes: self.reply.used(),
            send_peak_bytes: self.send.peak(),
            reply_peak_bytes: self.reply.peak(),
        }
    }
}

pub(super) type Reply = Result<(Bytes, QueueLease)>;
pub(super) struct ReplyHandoff {
    tx: mpsc::UnboundedSender<Reply>,
    counters: Arc<super::super::telemetry::Counters>,
    stalled: bool,
}

impl ReplyHandoff {
    pub(super) fn new(
        pool: &Arc<Pool>,
        counters: &Arc<super::super::telemetry::Counters>,
    ) -> (Self, mpsc::UnboundedReceiver<Reply>) {
        counters.udp.get_or_init(|| Metrics::new(pool));
        let (tx, rx) = mpsc::unbounded_channel();
        (
            Self {
                tx,
                counters: counters.clone(),
                stalled: false,
            },
            rx,
        )
    }

    pub(super) async fn offer(&mut self, size: usize, packet: impl FnOnce() -> Bytes) {
        let metrics = self.counters.udp.get().expect("UDP metrics");
        let lease = match metrics.reply.try_reserve(size) {
            Ok(lease) => lease,
            Err(reason) => {
                // Give a runnable reader one scheduling turn per stall. The
                // socket driver cannot wait indefinitely for UDP consumers.
                let ready = if self.stalled {
                    None
                } else {
                    tokio::time::timeout(Duration::from_millis(12), metrics.reply.reserve(size))
                        .await
                        .ok()
                };
                let Some(lease) = ready else {
                    self.stalled = true;
                    if reason == QueuePressure::FairShare {
                        metrics.fair.fetch_add(1, Ordering::Relaxed);
                    }
                    self.counters.udp_dropped.fetch_add(1, Ordering::Relaxed);
                    return;
                };
                lease
            }
        };
        self.stalled = false;
        if self.tx.send(Ok((packet(), lease))).is_ok() {
            metrics.received.fetch_add(1, Ordering::Relaxed);
        }
    }

    // Only the task owner can publish a terminal. It consumes the sender and
    // uses task metadata, never packet storage, even when credit is exhausted.
    pub(super) fn finish(self, error: Error) {
        let _ = self.tx.send(Err(error));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::client::telemetry::Counters;

    fn pool() -> Arc<Pool> {
        Pool::client(&crate::config::ClientResources {
            buffer_bytes: 4 << 20,
            ..Default::default()
        })
    }

    #[tokio::test(start_paused = true)]
    async fn pressure_waits_once_per_stall_and_terminal_follows_all_packets() {
        let pool = pool();
        let counters = Arc::new(Counters::default());
        let (mut replies, mut rx) = ReplyHandoff::new(&pool, &counters);
        for i in 0..256 {
            replies.offer(i, || Bytes::from(vec![1; i])).await;
        }
        let mut pressure = pool.window();
        let free = pool.buffer_limit() - pool.view(None).buffer_used;
        assert!(pressure.grow(free));
        let first = tokio::time::Instant::now();
        replies
            .offer(0, || panic!("allocation on rejected packet"))
            .await;
        let wait = first.elapsed();
        assert!(!wait.is_zero());
        for _ in 0..100 {
            replies.offer(1, || panic!("allocation on stall")).await;
        }
        assert_eq!(first.elapsed(), wait);
        assert_eq!(counters.udp_dropped.load(Ordering::Relaxed), 101);
        drop(pressure);
        replies.offer(0, Bytes::new).await;
        replies.finish(Error::Cancelled);
        for i in 0..256 {
            assert_eq!(rx.recv().await.expect("queued").expect("data").0.len(), i);
        }
        assert!(rx.recv().await.expect("last").expect("empty").0.is_empty());
        assert!(matches!(rx.recv().await, Some(Err(Error::Cancelled))));
        assert!(rx.recv().await.is_none());
        assert_eq!(pool.view(None).buffer_used, 0);
    }

    #[tokio::test]
    async fn send_and_cancellation_release_all_bytes_including_empty_packets() {
        let pool = pool();
        let counters = Arc::new(Counters::default());
        let (_incoming, rx) = ReplyHandoff::new(&pool, &counters);
        let (tx, mut queued) = mpsc::unbounded_channel();
        let flow = UdpTunnel {
            id: 1,
            counters,
            total: Arc::new(Counters::default()),
            tx,
            rx,
            task: None,
            max_packet: 8,
            current_limit: Arc::new(AtomicUsize::new(8)),
        };
        for _ in 0..512 {
            flow.send(Bytes::new()).await.expect("empty");
        }
        let used = pool.view(None).buffer_used;
        assert!(used >= 512 * 128);
        let packet = queued.recv().await.expect("packet");
        assert_eq!(pool.view(None).buffer_used, used);
        drop(packet);
        assert!(pool.view(None).buffer_used < used);
        let mut pressure = pool.window();
        assert!(pressure.grow(pool.buffer_limit() - pool.view(None).buffer_used));
        assert!(
            tokio::time::timeout(Duration::from_millis(10), flow.send(Bytes::new()))
                .await
                .is_err()
        );
        let mut waiting = Box::pin(flow.send(Bytes::from_static(b"12345")));
        assert!(futures_util::poll!(&mut waiting).is_pending());
        flow.current_limit.store(4, Ordering::Release);
        drop(pressure);
        assert!(matches!(
            waiting.await,
            Err(Error::Protocol(Reject::TooLarge))
        ));
        assert_eq!(queued.len(), 511);
        flow.send(Bytes::from_static(b"next"))
            .await
            .expect("resumed");
        drop(queued);
        assert!(flow.send(Bytes::from_static(b"fail")).await.is_err());
        assert_eq!(pool.view(None).buffer_used, 0);
    }
}
