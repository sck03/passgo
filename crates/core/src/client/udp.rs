use super::flows::lost;
use super::{Client, Context, FlowGuard};
use crate::{
    Error, Result,
    session::{Link, udp::UdpState},
};
use bytes::Bytes;
use passgo_protocol::{Error as Reject, Protocol, Target};
use std::{
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};
use tokio::sync::mpsc;
mod close;
mod idle;
use idle::Idle;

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
    pub(super) fn proxy(mut link: Link, context: Context, guard: FlowGuard) -> Self {
        let link_window = link.n.window;
        let (tx, mut queue) = mpsc::channel::<Queued>(8);
        let (incoming, rx) = mpsc::channel(8);
        let max_packet = link.n.max_packet;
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
                result = forward_udp(&mut link, &context, &guard, &mut queue, &incoming, &current_limit) => result,
            };
            guard.finish(&result);
            if let Err(e) = result {
                // One receive slot is reserved for terminal errors.
                let _ = incoming.try_send(Err(e));
            }
        });
        Self {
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
    pub(super) async fn direct(
        target: Target,
        client: Arc<Client>,
        state: super::ClientState,
        guard: FlowGuard,
        class: passgo_protocol::quota::Class,
    ) -> Result<Self> {
        let addr = tokio::time::timeout(
            Duration::from_secs(5),
            crate::dns::direct::resolve(&target, state.config.dns.as_ref()),
        )
        .await
        .map_err(|_| Reject::Dns)??
        .into_iter()
        .next()
        .ok_or(Reject::Dns)?;
        let socket = passgo_socket::udp(addr)?;
        socket.connect(addr).await?;
        guard.target_family(socket.peer_addr()?);
        let (tx, mut queue) = mpsc::channel::<Queued>(8);
        let (incoming, rx) = mpsc::channel(8);
        let out_bytes = Arc::new(tokio::sync::Semaphore::new(65536));
        let close_queue = CloseQueue(out_bytes.clone());
        let counters = guard.counters.clone();
        let total = client.traffic.clone();
        let cancel = guard.cancel.clone();
        let task = tokio::spawn(async move {
            let _close_queue = close_queue;
            let mut guard = guard;
            let mut buffer = vec![0; 65536];
            let mut idle = Idle::new();
            let result: Result<()> = tokio::select! {
                biased;
                _ = cancel.cancelled() => Err(Error::Cancelled),
                result = async {
                    loop {
                        let progress = tokio::time::timeout_at(idle.deadline(), async {
                          tokio::select! {
                            packet = queue.recv() => {
                                let Some(packet) = packet else { return Ok(false) };
                                let Some(data) = packet.data else { return Ok(false) };
                                client.budget.acquire_for(data.len(), crate::budget::local_owner(), class.into()).await;
                                if socket.send(&data).await? != data.len() {
                                    return Err(Reject::TooLarge.into());
                                }
                            }
                            received = socket.recv(&mut buffer) => {
                                let n = received?;
                                if incoming.capacity() > 1 {
                                    let _ = incoming.try_send(Ok(Bytes::copy_from_slice(&buffer[..n])));
                                } else {
                                    guard.counters.udp_dropped.fetch_add(1, Ordering::Relaxed);
                                }
                            }
                          }
                          Ok(true)
                        }).await;
                        match progress {
                            Ok(Ok(true)) => idle.touch(),
                            Ok(Err(error)) => return Err(error),
                            Ok(Ok(false)) | Err(_) => return Ok(()),
                        }
                    }
                } => result,
            };
            guard.finish(&result);
            if let Err(e) = result {
                let _ = incoming.try_send(Err(e));
            }
        });
        Ok(Self {
            counters,
            total,
            out_bytes,
            tx,
            rx,
            task: Some(task),
            max_packet: 16_000,
            current_limit: Arc::new(AtomicUsize::new(16_000)),
        })
    }
}

async fn forward_udp(
    link: &mut Link,
    context: &Context,
    guard: &FlowGuard,
    queue: &mut mpsc::Receiver<Queued>,
    incoming: &mpsc::Sender<Result<Bytes>>,
    current_limit: &AtomicUsize,
) -> Result<()> {
    let mut state = UdpState::new(link);
    let mut idle = Idle::new();
    let mut sample_pending = true;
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
                state.send_at(data, link, packet.at).await?;
                idle.touch();
                Ok(Vec::new())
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
            Err(_) => return Ok(()),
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
                    if incoming.capacity() > 1 {
                        let _ = incoming.try_send(Ok(packet));
                    } else {
                        guard.counters.udp_dropped.fetch_add(1, Ordering::Relaxed);
                    }
                }
                if state.closed {
                    return Ok(());
                }
            }
            Err(
                Error::Protocol(Reject::TooLarge)
                | Error::Transport(passgo_transport::Error::Wire(Reject::TooLarge)),
            ) => {}
            Err(e) if link.n.p == Protocol::Anchor && lost(&e) => {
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
    #[tokio::test]
    async fn udp_byte_backpressure_releases_on_drop_and_failed_send() {
        let (tx, mut queued) = mpsc::channel(8);
        let (_incoming, rx) = mpsc::channel(1);
        let budget = Arc::new(tokio::sync::Semaphore::new(8));
        let flow = UdpTunnel {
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
