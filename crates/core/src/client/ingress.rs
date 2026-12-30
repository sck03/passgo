//! Instance-scoped, allocation-free ingress loss counters. They never replay packets.
use super::*;
use crate::resources::{IngressReservation, Pool};
use tokio::sync::mpsc;

const QUEUE_PACKETS: usize = 8;
const TASK_BYTES: usize = 16 * 1024;

/// The receiver owns its queue reservation, even while waiting for OPEN.
pub struct UdpInbox {
    rx: mpsc::Receiver<bytes::Bytes>,
    _memory: IngressReservation,
}
impl UdpInbox {
    pub async fn recv(&mut self) -> Option<bytes::Bytes> {
        self.rx.recv().await
    }
}

/// No per-listener or per-destination quota. Each new queue draws on the same
/// byte pool before allocating a channel, copying a packet or spawning a task.
pub struct UdpAssociations<K> {
    entries: HashMap<K, mpsc::Sender<bytes::Bytes>>,
    pool: Arc<Pool>,
    packet_limit: usize,
    sweep_at: usize,
}
impl Client {
    /// Reserve an adapter's aggregate storage before it allocates queues.
    /// The adapter supplies the combined charge for one slot across its queues
    /// and its bounded fixed storage, keeping packet layout outside the core.
    pub fn reserve_packet_queues(
        &self,
        bytes_per_slot: usize,
        fixed_bytes: usize,
    ) -> Option<(usize, Box<dyn Send + Sync>)> {
        if bytes_per_slot == 0 {
            return None;
        }
        let slots = (self.slots.direction_share(true) / bytes_per_slot).clamp(1, 4096);
        let bytes = bytes_per_slot
            .checked_mul(slots)?
            .checked_add(fixed_bytes)?;
        let guard = self.slots.try_ingress(bytes)?;
        Some((slots, Box::new(guard)))
    }

    /// Called once per distinct virtual TCP socket, including half-open sockets.
    pub fn reserve_tun_tcp(&self, mtu: usize) -> Option<(usize, usize, Box<dyn Send + Sync>)> {
        let limit = self
            .state
            .read()
            .expect("state lock")
            .config
            .resources
            .window_limit(self.slots.buffer_limit());
        // smoltcp chooses window scaling at SYN and cannot resize a live ring.
        // Charge both rings and their bounded handoffs before publishing credit.
        let window = self
            .slots
            .direction_share(true)
            .max(mtu.saturating_mul(2))
            .min(limit)
            .min(1 << 30);
        if window < mtu || mtu == 0 {
            return None;
        }
        // Handoffs absorb short application stalls without duplicating an
        // entire window. Even the smallest admitted ring can hold one MTU.
        let handoff = (window / 4).max(mtu);
        let charge = (window + handoff).checked_mul(2)?;
        let guard = self.slots.try_ingress(charge)?;
        Some((window, handoff, Box::new(guard)))
    }
    pub fn udp_associations<K>(&self, packet_limit: usize) -> UdpAssociations<K> {
        UdpAssociations::new(self.slots.clone(), packet_limit)
    }
    pub(crate) fn reserve_ingress(&self, bytes: usize) -> Result<IngressReservation> {
        self.slots
            .try_ingress(bytes)
            .ok_or_else(|| Reject::GlobalLimit.into())
    }
}
impl<K> UdpAssociations<K> {
    fn new(pool: Arc<Pool>, packet_limit: usize) -> Self {
        Self {
            entries: HashMap::new(),
            pool,
            packet_limit: packet_limit.min(crate::session::STREAM_PACKET),
            sweep_at: 16,
        }
    }
}
impl<K: Clone + std::hash::Hash + Eq> UdpAssociations<K> {
    pub fn dispatch(
        &mut self,
        key: K,
        size: usize,
        packet: impl FnOnce() -> bytes::Bytes,
        start: impl FnOnce(K, UdpInbox),
    ) -> std::result::Result<(), IngressDrop> {
        if size > self.packet_limit {
            return Err(IngressDrop::UdpPayload);
        }
        let send = |tx: &mpsc::Sender<bytes::Bytes>| {
            let slot = tx.try_reserve().map_err(|err| match err {
                mpsc::error::TrySendError::Full(_) => IngressDrop::QueueFull,
                mpsc::error::TrySendError::Closed(_) => IngressDrop::QueueClosed,
            })?;
            let packet = packet();
            if packet.len() != size {
                return Err(IngressDrop::UdpPayload);
            }
            slot.send(packet);
            Ok(())
        };
        if let Some(tx) = self.entries.get(&key)
            && !tx.is_closed()
        {
            return send(tx);
        }
        let slots =
            (self.pool.direction_share(true) / self.packet_limit.max(1)).clamp(1, QUEUE_PACKETS);
        let memory = self
            .pool
            .try_ingress(TASK_BYTES + slots * self.packet_limit)
            .ok_or(IngressDrop::FlowLimit)?;
        // Reap stale keys geometrically. Hits never scan or lock the budget.
        if self.entries.len() >= self.sweep_at {
            self.entries.retain(|_, tx| !tx.is_closed());
            self.sweep_at = (self.entries.len() * 2).max(16);
        }
        let (tx, rx) = mpsc::channel(slots);
        send(&tx)?;
        self.entries.insert(key.clone(), tx);
        start(
            key,
            UdpInbox {
                rx,
                _memory: memory,
            },
        );
        Ok(())
    }
}
#[derive(Clone, Copy)]
pub enum IngressDrop {
    QueueFull,
    QueueClosed,
    FlowLimit,
    DnsLimit,
    PacketMalformed,
    PacketChecksum,
    PacketFragment,
    PacketExtension,
    PacketProtocol,
    PacketMtu,
    PacketControl,
    UdpPayload,
    FragmentLimit,
    FragmentTimeout,
}
#[derive(Default)]
pub(super) struct Counters {
    packets: AtomicU64,
    bytes: AtomicU64,
    reasons: [AtomicU64; 14],
}
impl Counters {
    fn record(&self, reason: IngressDrop, bytes: usize) {
        self.packets.fetch_add(1, Ordering::Relaxed);
        self.bytes.fetch_add(bytes as u64, Ordering::Relaxed);
        self.reasons[reason as usize].fetch_add(1, Ordering::Relaxed);
    }
    pub(super) fn snapshot(&self) -> passgo_control::IngressView {
        let load = |value: &AtomicU64| value.load(Ordering::Relaxed);
        passgo_control::IngressView {
            packets: load(&self.packets),
            bytes: load(&self.bytes),
            queue_full: load(&self.reasons[0]),
            queue_closed: load(&self.reasons[1]),
            flow_limit: load(&self.reasons[2]),
            dns_limit: load(&self.reasons[3]),
            packet_rejections: [
                "MALFORMED",
                "CHECKSUM",
                "FRAGMENT_UNSUPPORTED",
                "EXTENSION_UNSUPPORTED",
                "PROTOCOL_UNSUPPORTED",
                "MTU_EXCEEDED",
                "CONTROL_UNSUPPORTED",
                "UDP_PAYLOAD_EXCEEDED",
                "FRAGMENT_LIMIT",
                "FRAGMENT_TIMEOUT",
            ]
            .into_iter()
            .enumerate()
            .filter_map(|(i, name)| {
                let count = load(&self.reasons[i + 4]);
                (count != 0).then(|| (name.into(), count))
            })
            .collect(),
        }
    }
    fn enqueue<T>(&self, tx: &tokio::sync::mpsc::Sender<T>, bytes: usize, packet: T) {
        if let Err(error) = tx.try_send(packet) {
            self.record(
                match error {
                    tokio::sync::mpsc::error::TrySendError::Full(_) => IngressDrop::QueueFull,
                    tokio::sync::mpsc::error::TrySendError::Closed(_) => IngressDrop::QueueClosed,
                },
                bytes,
            );
        }
    }
}
impl Client {
    /// A locally rejected datagram never invalidates or reopens its association.
    pub async fn send_ingress_udp(&self, tunnel: &UdpTunnel, packet: bytes::Bytes) -> Result<()> {
        let bytes = packet.len();
        match tunnel.send(packet).await {
            Err(Error::Protocol(Reject::TooLarge)) => {
                self.record_ingress_drop(IngressDrop::UdpPayload, bytes);
                Ok(())
            }
            result => result,
        }
    }
    pub fn record_ingress_drop(&self, reason: IngressDrop, bytes: usize) {
        self.ingress.record(reason, bytes);
    }
    pub fn enqueue_ingress<T>(&self, tx: &tokio::sync::mpsc::Sender<T>, bytes: usize, packet: T) {
        self.ingress.enqueue(tx, bytes, packet);
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn udp_queues_share_bytes_across_ingresses_and_only_reclaim_closed_receivers() {
        let bytes = 4 * 1024 * 1024;
        let pool = Pool::client(&crate::config::ClientResources {
            buffer_bytes: bytes,
            ..Default::default()
        });
        let mut tun = UdpAssociations::new(pool.clone(), 1472);
        let mut socks = UdpAssociations::new(pool.clone(), 16000);
        let mut listeners = Vec::new();
        for key in 0..40 {
            assert!(
                tun.dispatch(key, 0, bytes::Bytes::new, |_, rx| listeners.push(rx))
                    .is_ok()
            );
        }
        let tun_bytes = pool.view(None).buffer_used;
        assert!(tun_bytes <= 40 * (TASK_BYTES + QUEUE_PACKETS * 1472));
        assert!(matches!(
            tun.dispatch(50, 1473, || panic!("oversize allocation"), |_, _| panic!()),
            Err(IngressDrop::UdpPayload)
        ));
        let remaining = (bytes / 2 - tun_bytes) / (TASK_BYTES + 16000);
        for key in 0..remaining {
            assert!(
                socks
                    .dispatch(key, 0, bytes::Bytes::new, |_, rx| listeners.push(rx))
                    .is_ok()
            );
        }
        assert!(matches!(
            socks.dispatch(remaining, 0, || panic!("over budget"), |_, _| panic!()),
            Err(IngressDrop::FlowLimit)
        ));
        for _ in 1..QUEUE_PACKETS {
            assert!(
                tun.dispatch(0, 0, bytes::Bytes::new, |_, _| panic!())
                    .is_ok()
            );
        }
        assert!(matches!(
            tun.dispatch(0, 0, || panic!(), |_, _| panic!()),
            Err(IngressDrop::QueueFull)
        ));
        drop(listeners.pop());
        assert!(
            socks
                .dispatch(remaining, 0, bytes::Bytes::new, |_, rx| listeners.push(rx))
                .is_ok()
        );
        drop(listeners);
        assert_eq!(pool.view(None).buffer_used, 0);
        for key in 0..500 {
            assert!(
                tun.dispatch(key, 0, bytes::Bytes::new, |_, rx| assert_eq!(
                    rx.rx.len(),
                    1
                ))
                .is_ok()
            );
        }
        assert!(tun.entries.len() <= 16);
        assert_eq!(pool.view(None).buffer_used, 0);
    }
    #[test]
    fn full_and_closed_queues_are_counted_without_replay() {
        let counters = Counters::default();
        let (tx, mut rx) = tokio::sync::mpsc::channel(1);
        counters.enqueue(&tx, 3, 1);
        counters.enqueue(&tx, 5, 2);
        assert_eq!(rx.try_recv().expect("one accepted"), 1);
        assert!(rx.try_recv().is_err());
        drop(rx);
        counters.enqueue(&tx, 7, 3);
        counters.record(IngressDrop::FlowLimit, 11);
        counters.record(IngressDrop::DnsLimit, 13);
        let view = counters.snapshot();
        assert_eq!((view.packets, view.bytes), (4, 36));
        assert_eq!(
            (
                view.queue_full,
                view.queue_closed,
                view.flow_limit,
                view.dns_limit
            ),
            (1, 1, 1, 1)
        );
    }
}
