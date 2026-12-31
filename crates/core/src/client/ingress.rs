//! Instance-scoped, allocation-free ingress loss counters. They never replay packets.
use super::*;
use crate::resources::{IngressReservation, Pool, QueueBudget, QueueLease};
use tokio::sync::mpsc;

const TASK_BYTES: usize = 16 * 1024;

// Only leased packets can enter an inbox. Closing the receiver releases every
// outstanding charge, even while the association is waiting for OPEN.
struct Sender {
    tx: mpsc::UnboundedSender<(bytes::Bytes, QueueLease)>,
    budget: QueueBudget,
}

pub struct UdpInbox {
    rx: mpsc::UnboundedReceiver<(bytes::Bytes, QueueLease)>,
    _memory: IngressReservation,
}
impl UdpInbox {
    pub async fn recv(&mut self) -> Option<bytes::Bytes> {
        self.rx.recv().await.map(|(packet, _)| packet)
    }
}

/// No per-listener or per-destination quota. Each new queue draws on the same
/// byte pool before allocating a channel, copying a packet or spawning a task.
pub struct UdpAssociations<K> {
    entries: HashMap<K, Sender>,
    pool: Arc<Pool>,
    packet_limit: usize,
    sweep_at: usize,
}
impl Client {
    pub fn ingress_budget(&self) -> QueueBudget {
        self.slots.queue(true)
    }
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
        let slots = (self.slots.direction_share(true) / bytes_per_slot)
            .clamp(1, tokio::sync::Semaphore::MAX_PERMITS);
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
        let send = |sender: &Sender| {
            let lease = sender
                .budget
                .try_reserve(size)
                .map_err(|_| IngressDrop::QueueFull)?;
            let packet = packet();
            if packet.len() != size {
                return Err(IngressDrop::UdpPayload);
            }
            sender
                .tx
                .send((packet, lease))
                .map_err(|_| IngressDrop::QueueClosed)
        };
        if let Some(tx) = self.entries.get(&key)
            && !tx.tx.is_closed()
        {
            return send(tx);
        }
        let memory = self
            .pool
            .try_ingress(TASK_BYTES)
            .ok_or(IngressDrop::FlowLimit)?;
        // Reap stale keys geometrically. Hits never scan the table.
        if self.entries.len() >= self.sweep_at {
            self.entries.retain(|_, tx| !tx.tx.is_closed());
            self.sweep_at = (self.entries.len() * 2).max(16);
        }
        let (tx, rx) = mpsc::unbounded_channel();
        let tx = Sender {
            tx,
            budget: self.pool.queue(true),
        };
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
}
#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn udp_queues_share_bytes_across_ingresses_and_only_reclaim_closed_receivers() {
        let bytes = 4 * 1024 * 1024;
        let pool = Pool::client(&crate::config::ClientResources {
            buffer_bytes: bytes,
            ..Default::default()
        });
        let mut tun = UdpAssociations::new(pool.clone(), 1472);
        let mut listeners = Vec::new();
        for i in 0..1024 {
            let size = [0, 1, 32, 1200][i % 4];
            assert!(
                tun.dispatch(
                    0,
                    size,
                    || bytes::Bytes::from(vec![1; size]),
                    |_, rx| listeners.push(rx)
                )
                .is_ok()
            );
        }
        assert_eq!(listeners.len(), 1);
        let charged = pool.view(None).buffer_used;
        assert!(charged > TASK_BYTES + 256 * 1233);
        for i in 0..1024 {
            assert_eq!(
                listeners[0].recv().await.expect("queued").len(),
                [0, 1, 32, 1200][i % 4]
            );
        }
        assert_eq!(pool.view(None).buffer_used, TASK_BYTES);
        assert!(matches!(
            tun.dispatch(50, 1473, || panic!("oversize allocation"), |_, _| panic!()),
            Err(IngressDrop::UdpPayload)
        ));
        let mut socks = UdpAssociations::new(pool.clone(), 16000);
        let mut key = 0;
        while socks
            .dispatch(key, 0, bytes::Bytes::new, |_, rx| listeners.push(rx))
            .is_ok()
        {
            key += 1;
        }
        assert!(key > 8);
        assert!(pool.view(None).buffer_used <= bytes / 2);
        drop(listeners.pop());
        assert!(
            socks
                .dispatch(key, 0, bytes::Bytes::new, |_, rx| listeners.push(rx))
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
        counters.record(IngressDrop::QueueFull, 5);
        counters.record(IngressDrop::QueueClosed, 7);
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
