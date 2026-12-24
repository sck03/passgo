use super::*;
use std::{
    sync::{
        atomic::{AtomicU64, Ordering},
        mpsc::{self, SyncSender},
    },
    time::Duration,
};
enum Message {
    Record(Record),
    Flush(tokio::sync::oneshot::Sender<bool>),
}
pub(crate) struct Writer {
    tx: SyncSender<Message>,
    clock: Clock,
    dropped: Arc<AtomicU64>,
}
impl Writer {
    pub(crate) fn new(role: Role) -> std::io::Result<Self> {
        let (tx, rx) = mpsc::sync_channel::<Message>(64);
        let dropped = Arc::new(AtomicU64::new(0));
        let count = dropped.clone();
        let clock = Clock::new();
        let timer = clock.clone();
        let root = directory(role, None);
        let store = disk::Store::new(root, role);
        store.prepare()?;
        std::thread::Builder::new()
            .name("passgo-log".into())
            .spawn(move || {
                let mut store = store;
                let mut failures = 0;
                let mut maintained = std::time::Instant::now();
                let mut write_ok = true;
                loop {
                    let first = match rx.recv_timeout(Duration::from_secs(60)) {
                        Ok(record) => Some(record),
                        Err(mpsc::RecvTimeoutError::Timeout) => None,
                        Err(mpsc::RecvTimeoutError::Disconnected) => break,
                    };
                    let mut records = Vec::with_capacity(32);
                    let mut flushes = Vec::new();
                    if let Some(message) = first {
                        match message {
                            Message::Record(record) => records.push(record),
                            Message::Flush(done) => flushes.push(done),
                        }
                    }
                    for _ in 0..31 {
                        match rx.try_recv() {
                            Ok(Message::Record(record)) => records.push(record),
                            Ok(Message::Flush(done)) => flushes.push(done),
                            Err(_) => break,
                        }
                    }
                    let now = timer.now();
                    if !records.is_empty()
                        && store
                            .append(&records, &now, (count.load(Ordering::Relaxed), failures))
                            .is_err()
                    {
                        count.fetch_add(records.len() as u64, Ordering::Relaxed);
                        failures += 1;
                        write_ok = false;
                    }
                    for flush in flushes {
                        let _ = flush.send(write_ok);
                    }
                    if maintained.elapsed() >= Duration::from_secs(60) {
                        if store
                            .prune(&now, Some((count.load(Ordering::Relaxed), failures)))
                            .is_err()
                        {
                            failures += 1;
                        }
                        maintained = std::time::Instant::now();
                    }
                }
            })?;
        Ok(Self { tx, clock, dropped })
    }
    pub(crate) fn emit(&self, level: &str, message: String) {
        let record = Record::new(self.clock.now(), level, message);
        if !record.valid() || self.tx.try_send(Message::Record(record)).is_err() {
            self.dropped.fetch_add(1, Ordering::Relaxed);
        }
    }
    pub(crate) async fn finish(self) {
        let (done, rx) = tokio::sync::oneshot::channel();
        if self.tx.try_send(Message::Flush(done)).is_ok() {
            let _ = tokio::time::timeout(Duration::from_secs(2), rx).await;
        }
    }
}
