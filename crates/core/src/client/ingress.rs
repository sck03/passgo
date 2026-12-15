//! Instance-scoped, allocation-free ingress loss counters. They never replay packets.
use super::*;
use tokio::sync::mpsc;

/// Per-ingress associations. Never retry a send after a receiver races closure.
pub struct UdpAssociations<K, const LIMIT: usize>(
    std::collections::HashMap<K, mpsc::Sender<bytes::Bytes>>,
);
impl<K, const LIMIT: usize> Default for UdpAssociations<K, LIMIT> {
    fn default() -> Self {
        Self(std::collections::HashMap::new())
    }
}
impl<K: Clone + std::hash::Hash + Eq, const LIMIT: usize> UdpAssociations<K, LIMIT> {
    pub fn dispatch(
        &mut self,
        key: K,
        packet: impl FnOnce() -> bytes::Bytes,
        start: impl FnOnce(K, mpsc::Receiver<bytes::Bytes>),
    ) -> std::result::Result<(), IngressDrop> {
        let send = |tx: &mpsc::Sender<bytes::Bytes>| {
            let slot = tx.try_reserve().map_err(|err| match err {
                mpsc::error::TrySendError::Full(_) => IngressDrop::QueueFull,
                mpsc::error::TrySendError::Closed(_) => IngressDrop::QueueClosed,
            })?;
            slot.send(packet());
            Ok(())
        };
        if let Some(tx) = self.0.get(&key)
            && !tx.is_closed()
        {
            return send(tx);
        }
        if self.0.len() >= LIMIT {
            self.0.retain(|_, tx| !tx.is_closed());
            if self.0.len() >= LIMIT {
                return Err(IngressDrop::FlowLimit);
            }
        }
        let (tx, rx) = mpsc::channel(8);
        send(&tx)?;
        self.0.insert(key.clone(), tx);
        start(key, rx);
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
    fn associations_reclaim_only_closed_entries_without_replay() {
        fn check<const LIMIT: usize>() {
            let mut flows = UdpAssociations::<usize, LIMIT>::default();
            let mut listeners = Vec::new();
            for key in 0..LIMIT {
                assert!(
                    flows
                        .dispatch(key, bytes::Bytes::new, |_, rx| listeners.push(rx))
                        .is_ok()
                );
            }
            assert!(matches!(
                flows.dispatch(LIMIT, || panic!("unexpected allocation"), |_, _| panic!()),
                Err(IngressDrop::FlowLimit)
            ));
            for _ in 1..8 {
                assert!(
                    flows
                        .dispatch(0, bytes::Bytes::new, |_, _| panic!())
                        .is_ok()
                );
            }
            assert!(matches!(
                flows.dispatch(0, || panic!(), |_, _| panic!()),
                Err(IngressDrop::QueueFull)
            ));
            for _ in 0..100 {
                drop(listeners.remove(0));
                assert!(
                    flows
                        .dispatch(0, bytes::Bytes::new, |_, rx| listeners.insert(0, rx))
                        .is_ok()
                );
                assert_eq!(listeners[0].len(), 1);
            }
            drop(listeners.remove(0));
            assert!(
                flows
                    .dispatch(LIMIT, bytes::Bytes::new, |_, rx| listeners.push(rx))
                    .is_ok()
            );
            assert_eq!(flows.0.len(), LIMIT);
        }
        check::<1>();
        check::<8>();
        check::<32>();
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
