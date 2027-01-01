use super::flows::lost;
use super::{Context, FlowGuard};
use crate::session::close;
use crate::{
    Error, Result,
    session::{
        Link,
        udp::{Packets, UdpIo, UdpState},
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

mod queues;
pub(super) use queues::Metrics;
use queues::{Reply, ReplyHandoff};

struct Queued {
    at: Instant,
    data: Option<Bytes>,
    _bytes: Option<crate::resources::QueueLease>,
}
pub struct UdpTunnel {
    id: u64,
    counters: Arc<super::telemetry::Counters>,
    total: Arc<super::telemetry::Counters>,
    tx: mpsc::UnboundedSender<Queued>,
    rx: mpsc::UnboundedReceiver<Reply>,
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
        let metrics = self.counters.udp.get().expect("UDP metrics");
        let permit = match metrics.send.try_reserve(data.len()) {
            Ok(permit) => permit,
            Err(_) => {
                metrics.waits.fetch_add(1, Ordering::Relaxed);
                tokio::select! {
                    _ = self.tx.closed() => return Err(Error::Cancelled),
                    permit = metrics.send.reserve(data.len()) => permit,
                }
            }
        };
        // Reattachment may negotiate a smaller packet while admission waits.
        if data.len() > self.packet_limit() {
            return Err(Reject::TooLarge.into());
        }
        self.tx
            .send(Queued {
                at,
                data: Some(data),
                _bytes: Some(permit),
            })
            .map_err(|_| Error::Cancelled)?;
        metrics.sent.fetch_add(1, Ordering::Relaxed);
        self.counters
            .upload
            .fetch_add(len, std::sync::atomic::Ordering::Relaxed);
        self.total
            .upload
            .fetch_add(len, std::sync::atomic::Ordering::Relaxed);
        Ok(())
    }
    pub async fn recv(&mut self) -> Result<Bytes> {
        let (packet, _lease) = self.rx.recv().await.ok_or(Error::Cancelled)??;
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
            let _ = self.tx.send(Queued {
                at: Instant::now(),
                data: None,
                _bytes: None,
            });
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
        let max_packet = link.n.max_packet;
        let (tx, mut queue) = mpsc::unbounded_channel::<Queued>();
        let (mut incoming, rx) = ReplyHandoff::new(&guard.client.slots, &guard.counters);
        let limit = Arc::new(AtomicUsize::new(max_packet));
        let current_limit = limit.clone();
        let counters = guard.counters.clone();
        let total = context.client.traffic.clone();
        let cancel = guard.cancel.clone();
        let task = tokio::spawn(async move {
            let mut guard = guard;
            let result = tokio::select! { biased;
                _ = cancel.cancelled() => Err(Error::Cancelled),
                result = forward_udp(&mut link, &context, &mut guard, &mut queue, &mut incoming, &current_limit, time_query) => result,
            };
            guard.finish(&result);
            if let Err(e) = result {
                incoming.finish(e);
            }
        });
        Self {
            id,
            counters,
            total,
            tx,
            rx,
            task: Some(task),
            max_packet,
            current_limit: limit,
        }
    }
}

async fn forward_udp(
    link: &mut Link,
    context: &Context,
    guard: &mut FlowGuard,
    queue: &mut mpsc::UnboundedReceiver<Queued>,
    incoming: &mut ReplyHandoff,
    current_limit: &AtomicUsize,
    mut time_query: idle::TimeQuery,
) -> Result<()> {
    let mut state = UdpState::new(link);
    let mut idle = Idle::new();
    let mut sample_pending = true;
    loop {
        let deadline = idle.deadline();
        let operation = async {
            tokio::select! { biased;
            _ = tokio::time::sleep_until(state.deadline()), if state.pending() => state.tick(link).await,
            next = state.next_io(&mut link.stream, queue.recv()) => match next {
                UdpIo::Wire(Ok(event)) => state.receive(event, link).await,
                UdpIo::Wire(Err(error)) => Err(error.into()),
                UdpIo::Local(Some(packet)) => {
                    let Some(data) = packet.data else { return Ok(None) };
                    time_query.sent(&data);
                    state.send_at(data, link, packet.at).await?;
                    idle.touch();
                    Ok(Packets::EMPTY)
                }
                UdpIo::Local(None) => return Ok(None),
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
                    incoming.offer(packet.len(), || packet).await;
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
                    let Ok(packet) = queue.try_recv() else { break };
                    if packet.data.is_none() {
                        return Ok(());
                    }
                    guard
                        .counters
                        .udp
                        .get()
                        .expect("UDP metrics")
                        .stale
                        .fetch_add(1, Ordering::Relaxed);
                }
            }
            Err(e) => return Err(e),
        }
    }
}
