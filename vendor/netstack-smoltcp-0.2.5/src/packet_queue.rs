//! A prepaid handoff guarantees progress under pressure. The application can
//! lend more storage to each queue independently, until the consumer drains it.
use futures::future::BoxFuture;
use std::{
    io,
    sync::Arc,
    task::{Context, Poll},
};
use tokio::sync::{mpsc, OwnedSemaphorePermit, Semaphore};

pub type PacketLease = Box<dyn Send + Sync>;
/// Each queue borrows from the application. The asynchronous wait must be
/// cancellation-safe: the consumer may drain its prepaid handoff first.
pub trait PacketBudget: Send + Sync {
    fn try_reserve(&self, size: usize) -> Option<PacketLease>;
    fn reserve(&self, size: usize) -> BoxFuture<'_, PacketLease>;
}
pub(crate) type Factory = Arc<dyn Fn() -> Box<dyn PacketBudget> + Send + Sync>;

enum Credit {
    Prepaid { _permit: OwnedSemaphorePermit },
    Borrowed { _lease: PacketLease },
}
type Packet = (Vec<u8>, Credit);

#[derive(Clone)]
pub(crate) struct Sender {
    tx: mpsc::UnboundedSender<Packet>,
    storage: Arc<Storage>,
}
struct Storage {
    prepaid: Arc<Semaphore>,
    factory: Option<Factory>,
    reserve: Option<Box<dyn PacketBudget>>,
    initial: usize,
}
pub(crate) struct Receiver {
    rx: mpsc::UnboundedReceiver<Packet>,
    prepaid: Arc<Semaphore>,
}
pub(crate) struct Permit<'a> {
    sender: &'a Sender,
    credit: Credit,
}

pub(crate) fn channel(initial: usize, factory: Option<Factory>) -> (Sender, Receiver) {
    let (tx, rx) = mpsc::unbounded_channel();
    let prepaid = Arc::new(Semaphore::new(initial));
    let reserve = factory.as_ref().map(|create| create());
    let storage = Arc::new(Storage {
        prepaid: prepaid.clone(),
        initial,
        reserve,
        factory,
    });
    (Sender { tx, storage }, Receiver { rx, prepaid })
}

fn closed() -> io::Error {
    io::ErrorKind::BrokenPipe.into()
}
impl Sender {
    pub fn sibling(&self) -> (Sender, Receiver) {
        channel(self.storage.initial, self.storage.factory.clone())
    }
    fn credit(&self, size: usize) -> Option<Credit> {
        if self.tx.is_closed() {
            return None;
        }
        if let Ok(permit) = self.storage.prepaid.clone().try_acquire_owned() {
            return Some(Credit::Prepaid { _permit: permit });
        }
        let lease = self.storage.reserve.as_ref()?.try_reserve(size)?;
        Some(Credit::Borrowed { _lease: lease })
    }
    pub fn try_reserve(&self, size: usize) -> Option<Permit<'_>> {
        Some(Permit {
            sender: self,
            credit: self.credit(size)?,
        })
    }
    pub async fn reserve(&self, size: usize) -> io::Result<Permit<'_>> {
        if let Some(permit) = self.try_reserve(size) {
            return Ok(permit);
        }
        Ok(Permit {
            sender: self,
            credit: self.wait_for_credit(size).await?,
        })
    }
    async fn wait_for_credit(&self, size: usize) -> io::Result<Credit> {
        let prepaid = self.storage.prepaid.clone().acquire_owned();
        let permit = if let Some(budget) = &self.storage.reserve {
            tokio::select! {
                biased;
                result = prepaid => result,
                lease = budget.reserve(size) => return Ok(Credit::Borrowed { _lease: lease }),
            }
        } else {
            prepaid.await
        };
        Ok(Credit::Prepaid {
            _permit: permit.map_err(|_| closed())?,
        })
    }
    pub async fn send(&self, packet: Vec<u8>) -> io::Result<()> {
        self.reserve(packet.capacity()).await?.send(packet)
    }
}
impl Permit<'_> {
    pub fn send(self, packet: Vec<u8>) -> io::Result<()> {
        self.sender
            .tx
            .send((packet, self.credit))
            .map_err(|_| closed())
    }
}
impl Receiver {
    pub fn close(&mut self) {
        self.prepaid.close();
        self.rx.close();
    }
    pub fn try_recv(&mut self) -> Result<Vec<u8>, mpsc::error::TryRecvError> {
        self.rx.try_recv().map(|(packet, _)| packet)
    }
    pub async fn recv(&mut self) -> Option<Vec<u8>> {
        self.rx.recv().await.map(|(packet, _)| packet)
    }
    pub fn poll_recv(&mut self, cx: &mut Context<'_>) -> Poll<Option<Vec<u8>>> {
        self.rx
            .poll_recv(cx)
            .map(|item| item.map(|(packet, _)| packet))
    }
}
impl Drop for Receiver {
    fn drop(&mut self) {
        self.close();
    }
}

pub(crate) struct Writer {
    tx: Sender,
    waiting: Option<BoxFuture<'static, io::Result<Credit>>>,
}
impl Writer {
    pub fn new(tx: Sender) -> Self {
        Self { tx, waiting: None }
    }
    pub fn poll_send(
        &mut self,
        cx: &mut Context<'_>,
        packet: &mut Option<Vec<u8>>,
    ) -> Poll<io::Result<()>> {
        let Some(frame) = packet.as_ref() else {
            return Poll::Ready(Ok(()));
        };
        let size = frame.capacity();
        // Allocate a waiter only on pressure. A single outstanding acquisition
        // owns both wakeups, so draining and budget recovery cannot double-pay.
        let credit = if self.waiting.is_none() {
            self.tx.credit(size)
        } else {
            None
        };
        let credit = match credit {
            Some(credit) => credit,
            None => {
                let wait = self.waiting.get_or_insert_with(|| {
                    let tx = self.tx.clone();
                    Box::pin(async move { tx.wait_for_credit(size).await })
                });
                let result = std::task::ready!(wait.as_mut().poll(cx));
                self.waiting = None;
                result?
            }
        };
        let packet = packet.take().expect("pending packet");
        Poll::Ready(self.tx.tx.send((packet, credit)).map_err(|_| closed()))
    }
}
impl Clone for Writer {
    fn clone(&self) -> Self {
        Self::new(self.tx.clone())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures::{future::poll_fn, poll};

    struct Bytes(Arc<Semaphore>);
    impl PacketBudget for Bytes {
        fn try_reserve(&self, size: usize) -> Option<PacketLease> {
            let permit = self
                .0
                .clone()
                .try_acquire_many_owned(size as u32 + 1)
                .ok()?;
            Some(Box::new(permit))
        }
        fn reserve(&self, size: usize) -> BoxFuture<'_, PacketLease> {
            Box::pin(async move {
                let permit = self
                    .0
                    .clone()
                    .acquire_many_owned(size as u32 + 1)
                    .await
                    .unwrap();
                Box::new(permit) as PacketLease
            })
        }
    }

    fn queue(pool: &Arc<Semaphore>) -> (Sender, Receiver) {
        let pool = pool.clone();
        channel(1, Some(Arc::new(move || Box::new(Bytes(pool.clone())))))
    }

    #[tokio::test]
    async fn recovery_wakes_a_blocked_writer_before_the_consumer_drains() {
        let pool = Arc::new(Semaphore::new(0));
        let (tx, mut rx) = queue(&pool);
        tx.send(vec![1]).await.unwrap();
        let mut writer = Writer::new(tx.clone());
        let mut pending = Some(vec![]);
        let mut write = Box::pin(poll_fn(|cx| writer.poll_send(cx, &mut pending)));
        assert!(poll!(&mut write).is_pending());
        pool.add_permits(1);
        tokio::time::timeout(std::time::Duration::from_secs(1), write)
            .await
            .unwrap()
            .unwrap();
        assert!(pending.is_none());
        assert_eq!(pool.available_permits(), 0);
        assert!(tx.try_reserve(0).is_none());
        assert_eq!(rx.recv().await, Some(vec![1]));
        assert_eq!(rx.recv().await, Some(vec![]));
        assert_eq!(pool.available_permits(), 1);
        assert!(tx.try_reserve(1500).is_some());
    }

    #[tokio::test]
    async fn mixed_packets_share_memory_release_on_cancel_and_wake_on_close() {
        let pool = Arc::new(Semaphore::new(0));
        let (tx, mut rx) = queue(&pool);
        let (other, other_rx) = tx.sibling();
        tx.send(vec![]).await.unwrap();
        other.send(vec![]).await.unwrap();
        let mut blocked = Box::pin(tx.send(vec![1]));
        assert!(poll!(&mut blocked).is_pending());
        pool.add_permits(2);
        drop(blocked);
        assert_eq!(pool.available_permits(), 2);
        pool.add_permits(16384 - 2);
        for n in 0..4096 {
            tx.try_reserve(n % 4)
                .unwrap()
                .send(vec![n as u8; n % 4])
                .unwrap();
        }
        assert_eq!(pool.available_permits(), 16384 - 10240);
        other
            .try_reserve(6143)
            .unwrap()
            .send(vec![0; 6143])
            .unwrap();
        assert!(tx.try_reserve(0).is_none());
        let mut writer = Writer::new(tx.clone());
        let mut pending = Some(vec![7]);
        let mut write = Box::pin(poll_fn(|cx| writer.poll_send(cx, &mut pending)));
        assert!(poll!(&mut write).is_pending());
        assert_eq!(rx.try_recv().unwrap(), Vec::<u8>::new());
        assert!(matches!(poll!(&mut write), Poll::Ready(Ok(()))));
        drop(write);
        assert!(pending.is_none());
        for n in 0..4096 {
            assert_eq!(rx.try_recv().unwrap(), vec![n as u8; n % 4]);
        }
        assert_eq!(rx.try_recv().unwrap(), vec![7]);
        assert_eq!(pool.available_permits(), 10240);
        let mut closed = Box::pin(other.reserve(16384));
        assert!(poll!(&mut closed).is_pending());
        drop(other_rx);
        assert!(
            matches!(poll!(&mut closed), Poll::Ready(Err(e)) if e.kind() == io::ErrorKind::BrokenPipe)
        );
        assert_eq!(pool.available_permits(), 16384);
    }
}
