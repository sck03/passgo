//! Direct UDP socket ownership, payload bounds and idle lifetime.
use super::*;
use crate::client::IngressDrop;

impl UdpTunnel {
    pub(in crate::client) fn direct(
        socket: tokio::net::UdpSocket,
        guard: FlowGuard,
        class: passgo_protocol::quota::Class,
        window: usize,
    ) -> Self {
        let id = guard.id;
        let max_packet = window.min(crate::session::STREAM_PACKET);
        let slots = queue_slots(window, max_packet);
        let (tx, mut queue) = mpsc::channel::<Queued>(slots);
        let (incoming, rx) = mpsc::channel(reply_slots(slots));
        let out_bytes = Arc::new(tokio::sync::Semaphore::new(window));
        let close_queue = CloseQueue(out_bytes.clone());
        let counters = guard.counters.clone();
        let total = guard.client.traffic.clone();
        let cancel = guard.cancel.clone();
        let task = tokio::spawn(async move {
            let _close_queue = close_queue;
            let mut guard = guard;
            let mut buffer = guard.client.budget.buffer();
            let mut idle = Idle::new();
            let result: Result<()> = tokio::select! {
                biased;
                _ = cancel.cancelled() => Err(Error::Cancelled),
                result = async {
                    loop {
                        let progress = tokio::time::timeout_at(idle.deadline(), async {
                          tokio::select! {
                            packet = queue.recv() => {
                                let Some(packet) = packet else { return Ok(None) };
                                let Some(data) = packet.data else { return Ok(None) };
                                guard.client.budget.acquire_for(data.len(), crate::budget::local_owner(), class.into()).await;
                                if socket.send(&data).await? != data.len() {
                                    return Err(Reject::TooLarge.into());
                                }
                            }
                            received = socket.recv(&mut buffer[..max_packet+1]) => {
                                let n = match received {
                                    Ok(n) if n <= max_packet => n,
                                    Ok(n) => {
                                        guard.client.record_ingress_drop(IngressDrop::UdpPayload, n);
                                        return Ok(Some(false));
                                    },
                                    Err(error) if crate::datagram::message_too_large(&error) => {
                                        // The OS only confirms the datagram exceeded the receive slice.
                                        guard.client.record_ingress_drop(IngressDrop::UdpPayload, max_packet + 1);
                                        return Ok(Some(false));
                                    },
                                    Err(error) => return Err(error.into()),
                                };
                                if incoming.capacity() > 1 {
                                    let _ = incoming.try_send(Ok(Bytes::copy_from_slice(&buffer[..n])));
                                } else {
                                    guard.counters.udp_dropped.fetch_add(1, Ordering::Relaxed);
                                }
                            }
                          }
                          Ok(Some(true))
                        }).await;
                        match progress {
                            Ok(Ok(Some(true))) => idle.touch(),
                            Ok(Ok(Some(false))) => {},
                            Ok(Err(error)) => return Err(error),
                            Ok(Ok(None)) | Err(_) => return Ok(()),
                        }
                    }
                } => result,
            };
            guard.finish(&result);
            if let Err(e) = result {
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
            current_limit: Arc::new(AtomicUsize::new(max_packet)),
        }
    }
}
