//! Dynamic packet handoff. The internal channel only accepts leased values.
use passgo_core::client::{Client, IngressDrop, QueueBudget, QueueLease};
use tokio::sync::mpsc;

/// The virtual stack's progress handoffs are prepaid with its scratch space.
/// Further storage comes from the same pool as external packet queues.
pub(super) struct StackBudget(pub QueueBudget);
impl netstack_smoltcp::PacketBudget for StackBudget {
    fn try_reserve(&self, size: usize) -> Option<netstack_smoltcp::PacketLease> {
        let lease = self
            .0
            .try_reserve(size.saturating_add(size_of::<Vec<u8>>()))
            .ok()?;
        Some(Box::new(lease))
    }
    fn reserve(
        &self,
        size: usize,
    ) -> futures_util::future::BoxFuture<'_, netstack_smoltcp::PacketLease> {
        Box::pin(async move {
            let lease = self
                .0
                .reserve(size.saturating_add(size_of::<Vec<u8>>()))
                .await;
            Box::new(lease) as netstack_smoltcp::PacketLease
        })
    }
}

#[derive(Clone)]
pub struct PacketSender<T> {
    tx: mpsc::UnboundedSender<(T, QueueLease)>,
    budget: QueueBudget,
}
pub struct PacketReceiver<T>(mpsc::UnboundedReceiver<(T, QueueLease)>);

pub fn channel<T>(client: &Client) -> (PacketSender<T>, PacketReceiver<T>) {
    let (tx, rx) = mpsc::unbounded_channel();
    (
        PacketSender {
            tx,
            budget: client.ingress_budget(),
        },
        PacketReceiver(rx),
    )
}
impl<T> PacketSender<T> {
    /// The callback copies the payload only after admission. Never wait on a
    /// shared reader, and never retry a packet after ownership has transferred.
    pub(crate) fn enqueue(&self, client: &Client, bytes: usize, make: impl FnOnce() -> T) {
        let charge = bytes.saturating_add(size_of::<T>());
        let reason = if self.tx.is_closed() {
            IngressDrop::QueueClosed
        } else if let Ok(lease) = self.budget.try_reserve(charge) {
            if self.tx.send((make(), lease)).is_ok() {
                return;
            }
            IngressDrop::QueueClosed
        } else {
            IngressDrop::QueueFull
        };
        client.record_ingress_drop(reason, bytes);
    }
}
impl PacketSender<Vec<u8>> {
    pub fn enqueue_packet(&self, client: &Client, packet: &[u8]) {
        if packet.len() > super::fragments::MAX {
            client.record_ingress_drop(IngressDrop::PacketMtu, packet.len());
            return;
        }
        self.enqueue(client, packet.len(), || packet.to_vec());
    }
    pub async fn send(&self, packet: Vec<u8>) -> Result<(), mpsc::error::SendError<Vec<u8>>> {
        if packet.len() > super::fragments::MAX {
            return Err(mpsc::error::SendError(packet));
        }
        let packet = if packet.capacity() > super::fragments::MAX {
            packet.into_boxed_slice().into_vec()
        } else {
            packet
        };
        let charge = packet.capacity() + size_of::<Vec<u8>>();
        let lease = tokio::select! {
            biased;
            _ = self.tx.closed() => return Err(mpsc::error::SendError(packet)),
            lease = self.budget.reserve(charge) => lease,
        };
        self.tx
            .send((packet, lease))
            .map_err(|e| mpsc::error::SendError(e.0.0))
    }
}
impl<T> PacketReceiver<T> {
    pub async fn recv(&mut self) -> Option<T> {
        self.0.recv().await.map(|(packet, _)| packet)
    }
    pub fn try_recv(&mut self) -> Result<T, mpsc::error::TryRecvError> {
        self.0.try_recv().map(|(packet, _)| packet)
    }
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}
