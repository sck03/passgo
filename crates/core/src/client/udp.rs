use super::flows::lost;
use super::{Context, FlowGuard};
use crate::session::close;
use crate::{
    Error, Result,
    session::{
        Link,
        udp::{Packets, UdpState},
    },
};
use bytes::Bytes;
use passgo_protocol::{Error as Reject, Protocol};
use std::{
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};
use tokio::sync::mpsc;
mod direct;
mod idle;
use idle::Idle;

// Keep packet metadata bounded independently of the byte permits. A terminal
// receive error has its own slot and never competes with a payload.
const MAX_QUEUE_SLOTS: usize = 8;
fn queue_slots(window: usize, packet: usize) -> usize {
    (window / packet.max(1)).clamp(1, MAX_QUEUE_SLOTS)
}
fn reply_slots(slots: usize) -> usize {
    // Include the terminal slot in the queue's metadata bound.
    (slots + 1).min(MAX_QUEUE_SLOTS)
}

pub(super) fn direct_capacity(share: usize, limit: usize) -> (usize, usize) {
    let packet = crate::session::STREAM_PACKET;
    let window = share.clamp(packet, MAX_QUEUE_SLOTS * packet).min(limit);
    let inbound = (reply_slots(queue_slots(window, packet)) - 1) * packet.min(window);
    (
        window,
        crate::resources::FLOW_METADATA + window + inbound + 16384,
    )
}

struct Queued {
    at: Instant,
    data: Option<Bytes>,
    _bytes: Option<tokio::sync::OwnedSemaphorePermit>,
}
struct CloseQueue(Arc<tokio::sync::Semaphore>);
impl Drop for CloseQueue {
    fn drop(&mut self) {
        self.0.close();
    }
}
pub struct UdpTunnel {
    id: u64,
    counters: Arc<super::telemetry::Counters>,
    total: Arc<super::telemetry::Counters>,
    out_bytes: Arc<tokio::sync::Semaphore>,
    tx: mpsc::Sender<Queued>,
    rx: mpsc::Receiver<Result<Bytes>>,
    task: Option<tokio::task::JoinHandle<()>>,
    current_limit: Arc<AtomicUsize>,
    /// Initial negotiated ceiling. Use packet_limit() for an association that can reattach.
    pub max_packet: usize,
}
impl Drop for UdpTunnel {
    fn drop(&mut self) {
        if let Some(task) = &self.task {
            task.abort();
        }
    }
}
impl UdpTunnel {
    pub fn flow_id(&self) -> u64 {
        self.id
    }
    pub fn packet_limit(&self) -> usize {
        self.current_limit.load(Ordering::Acquire)
    }
    pub async fn send(&self, data: Bytes) -> Result<()> {
        if data.len() > self.packet_limit() {
            return Err(Reject::TooLarge.into());
        }
        let at = Instant::now();
        let len = data.len() as u64;
        let permit = self
            .out_bytes
            .clone()
            .acquire_many_owned(data.len() as u32)
            .await
            .map_err(|_| Error::Cancelled)?;
        self.tx
            .send(Queued {
                at,
                data: Some(data),
                _bytes: Some(permit),
            })
            .await
            .map_err(|_| Error::Cancelled)?;
        self.counters
            .upload
            .fetch_add(len, std::sync::atomic::Ordering::Relaxed);
        self.total
            .upload
            .fetch_add(len, std::sync::atomic::Ordering::Relaxed);
        Ok(())
    }
    pub async fn recv(&mut self) -> Result<Bytes> {
        let packet = self.rx.recv().await.ok_or(Error::Cancelled)??;
        self.counters
            .download
            .fetch_add(packet.len() as u64, std::sync::atomic::Ordering::Relaxed);
        self.total
            .download
            .fetch_add(packet.len() as u64, std::sync::atomic::Ordering::Relaxed);
        Ok(packet)
    }
    pub async fn close(mut self) {
        let _ = tokio::time::timeout(Duration::from_secs(5), async {
            let _ = self
                .tx
                .send(Queued {
                    at: Instant::now(),
                    data: None,
                    _bytes: None,
                })
                .await;
            if let Some(task) = &mut self.task {
                let _ = task.await;
            }
        })
        .await;
        // Drop aborts a task that cannot finish (e.g. peer backpressure or lost transport).
    }
    pub(super) fn proxy(mut link: Link, context: Context, guard: FlowGuard, port: u16) -> Self {
        let time_query = idle::TimeQuery::new(context.options.metadata.ingress.as_deref(), port);
        let id = guard.id;
        let link_window = link.n.window;
        let max_packet = link.n.max_packet;
        let slots = queue_slots(link_window, max_packet);
        let (tx, mut queue) = mpsc::channel::<Queued>(slots);
        let (incoming, rx) = mpsc::channel(reply_slots(slots));
        let limit = Arc::new(AtomicUsize::new(max_packet));
        let current_limit = limit.clone();
        let out_bytes = Arc::new(tokio::sync::Semaphore::new(link_window));
        let close_queue = CloseQueue(out_bytes.clone());
        let counters = guard.counters.clone();
        let total = context.client.traffic.clone();
        let cancel = guard.cancel.clone();
        let task = tokio::spawn(async move {
            let _close_queue = close_queue;
            let mut guard = guard;
            let result = tokio::select! { biased;
                _ = cancel.cancelled() => Err(Error::Cancelled),
                result = forward_udp(&mut link, &context, &guard, &mut queue, &incoming, &current_limit, time_query) => result,
            };
            guard.finish(&result);
            if let Err(e) = result {
                // One receive slot is reserved for terminal errors.
                let _ = incoming.try_send(Err(e));
            }
        });
        Self {
            id,
            counters,
            total,
            out_bytes,
            tx,
            rx,
            task: Some(task),
            max_packet,
            current_limit: limit,
        }
    }
}

#[derive(Default)]
struct ReplyHandoff {
    stalled: bool,
}

impl ReplyHandoff {
    async fn offer(&mut self, incoming: &mpsc::Sender<Result<Bytes>>, packet: Bytes) -> bool {
        // Reserve one extra slot for a terminal error. Give a runnable consumer
        // a scheduling turn, but never pay a timer per packet while it is stuck.
        let mut slots = match incoming.try_reserve_many(2) {
            Ok(slots) => slots,
            Err(_) if self.stalled => return false,
            Err(_) => {
                let grace = Duration::from_millis(12);
                let Ok(Ok(slots)) = tokio::time::timeout(grace, incoming.reserve_many(2)).await
                else {
                    self.stalled = true;
                    return false;
                };
                slots
            }
        };
        slots.next().expect("two reserved slots").send(Ok(packet));
        self.stalled = false;
        true
    }
}

async fn forward_udp(
    link: &mut Link,
    context: &Context,
    guard: &FlowGuard,
    queue: &mut mpsc::Receiver<Queued>,
    incoming: &mpsc::Sender<Result<Bytes>>,
    current_limit: &AtomicUsize,
    mut time_query: idle::TimeQuery,
) -> Result<()> {
    let mut state = UdpState::new(link);
    let mut idle = Idle::new();
    let mut sample_pending = true;
    let mut handoff = ReplyHandoff::default();
    loop {
        let deadline = idle.deadline();
        let operation = async {
            tokio::select! { biased;
            _ = tokio::time::sleep_until(state.deadline()), if state.pending() => state.tick(link).await,
            event = link.stream.recv() => {
                match event { Ok(event) => state.receive(event, link).await, Err(e) => Err(e.into()) }
            }
            packet = queue.recv() => {
                let Some(packet) = packet else { return Ok(None) };
                let Some(data) = packet.data else {
                    return Ok(None);
                };
                time_query.sent(&data);
                state.send_at(data, link, packet.at).await?;
                idle.touch();
                Ok(Packets::EMPTY)
            }
        }.map(Some)
        };
        // Includes budget waits and backpressure inside the selected branch.
        let result = match tokio::time::timeout_at(deadline, operation).await {
            Ok(Ok(Some(packets))) => Ok(packets),
            Ok(Err(error)) => Err(error),
            // Terminal close never enters Anchor recovery, even if its final
            // records or peer EOF are lost. The application association is gone.
            Ok(Ok(None)) => return close::finish(link).await,
            Err(_) => return close::finish(link).await,
        };
        match result {
            Ok(packets) => {
                if !packets.is_empty() {
                    idle.touch();
                }
                if sample_pending && let Some(count) = state.settled_count() {
                    sample_pending = false;
                    context
                        .observe(
                            link.stream.carrier,
                            crate::selector::Sample::DatagramCoverage(f64::from(count) / 32.0),
                        )
                        .await;
                }
                for packet in packets {
                    time_query.received(&packet, &mut idle);
                    if !handoff.offer(incoming, packet).await {
                        guard.counters.udp_dropped.fetch_add(1, Ordering::Relaxed);
                    }
                }
                if state.closed {
                    return close::respond(link).await;
                }
            }
            Err(
                Error::Protocol(Reject::TooLarge)
                | Error::Transport(passgo_transport::Error::Wire(Reject::TooLarge)),
            ) => {}
            Err(e) if link.n.p == Protocol::Anchor && lost(&e) => {
                guard.recovering(link, &e);
                let deadline = tokio::time::Instant::now() + Duration::from_secs(15);
                *link = context.recover_before(&link.n, 0, None, deadline).await?.0;
                guard.reattached(link);
                state.reset_epoch();
                sample_pending = false;
                current_limit.store(link.n.max_packet, Ordering::Release);
                // All packets queued at takeover belong to the previous path. Never replay them.
                for _ in 0..queue.len() {
                    if queue.try_recv().is_ok_and(|packet| packet.data.is_none()) {
                        return Ok(());
                    }
                }
            }
            Err(e) => return Err(e),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn direct_capacity_reserves_both_queues_and_always_fits_one_legal_packet() {
        let packet = crate::session::STREAM_PACKET;
        for (share, limit, slots) in [
            (0, packet * 8, 1),
            (packet * 3, packet * 8, 3),
            (usize::MAX, 4096, 1),
            (usize::MAX, packet * 8, 8),
        ] {
            let (window, charge) = direct_capacity(share, limit);
            assert_eq!(reply_slots(slots), (slots + 1).min(8));
            assert!(window <= limit && window >= packet.min(limit));
            assert_eq!(queue_slots(window, packet), slots);
            assert_eq!(
                charge,
                crate::resources::FLOW_METADATA + window + slots.min(7) * packet.min(limit) + 16384
            );
        }
    }

    #[tokio::test(start_paused = true)]
    async fn reply_handoff_absorbs_a_short_consumer_pause_and_preserves_error_capacity() {
        let (tx, mut rx) = mpsc::channel(8);
        let mut handoff = ReplyHandoff::default();
        for seq in 0..7 {
            assert!(handoff.offer(&tx, Bytes::from(vec![seq])).await);
        }
        let (accepted, first) = tokio::join!(handoff.offer(&tx, Bytes::from_static(&[7])), async {
            tokio::time::sleep(Duration::from_millis(10)).await;
            rx.recv().await.expect("first").expect("packet")
        });
        assert!(accepted);
        assert_eq!(first.as_ref(), &[0]);
        assert_eq!(tx.capacity(), 1);
        tx.try_send(Err(Error::Cancelled)).expect("terminal slot");
        for seq in 1..8 {
            assert_eq!(
                rx.recv().await.expect("queued").expect("data").as_ref(),
                &[seq]
            );
        }
        assert!(matches!(rx.recv().await, Some(Err(Error::Cancelled))));
    }

    #[tokio::test(start_paused = true)]
    async fn reply_handoff_waits_once_per_stall_and_rearms_only_after_progress() {
        let (tx, mut rx) = mpsc::channel(2);
        let mut handoff = ReplyHandoff::default();
        for seq in 0..2 {
            assert!(handoff.offer(&tx, Bytes::from(vec![seq])).await);
            let start = tokio::time::Instant::now();
            assert!(!handoff.offer(&tx, Bytes::new()).await);
            let elapsed = start.elapsed();
            assert!(!elapsed.is_zero() && elapsed <= Duration::from_millis(13));
            for _ in 0..56 {
                assert!(!handoff.offer(&tx, Bytes::new()).await);
            }
            assert_eq!(
                start.elapsed(),
                elapsed,
                "same stall must not renew the timer"
            );
            assert_eq!(
                rx.recv().await.expect("queued").expect("packet").as_ref(),
                &[seq]
            );
            assert!(rx.is_empty());
        }
    }
    #[tokio::test]
    async fn udp_byte_backpressure_releases_on_drop_and_failed_send() {
        let (tx, mut queued) = mpsc::channel(8);
        let (_incoming, rx) = mpsc::channel(1);
        let budget = Arc::new(tokio::sync::Semaphore::new(8));
        let flow = UdpTunnel {
            id: 1,
            counters: Arc::new(super::super::telemetry::Counters::default()),
            total: Arc::new(super::super::telemetry::Counters::default()),
            out_bytes: budget.clone(),
            tx,
            rx,
            task: None,
            max_packet: 8,
            current_limit: Arc::new(AtomicUsize::new(8)),
        };
        flow.send(Bytes::from_static(b"12345678"))
            .await
            .expect("queued");
        assert!(
            tokio::time::timeout(
                Duration::from_millis(10),
                flow.send(Bytes::from_static(b"x"))
            )
            .await
            .is_err()
        );
        let packet = queued.recv().await.expect("packet");
        assert_eq!(
            budget.available_permits(),
            0,
            "in-flight packet owns its bytes"
        );
        drop(packet);
        flow.current_limit.store(4, Ordering::Release);
        assert_eq!(flow.packet_limit(), 4);
        assert!(matches!(
            flow.send(Bytes::from_static(b"12345")).await,
            Err(Error::Protocol(Reject::TooLarge))
        ));
        flow.send(Bytes::from_static(b"next"))
            .await
            .expect("budget released");
        drop(queued);
        assert!(flow.send(Bytes::from_static(b"fail")).await.is_err());
        assert_eq!(budget.available_permits(), 8);
    }
}
