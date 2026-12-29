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
    Flush(mpsc::SyncSender<bool>),
}
pub(crate) struct Writer {
    tx: SyncSender<Message>,
    clock: Clock,
    dropped: Arc<AtomicU64>,
}
impl Writer {
    pub(crate) fn new(role: Role) -> std::io::Result<Self> {
        Self::at(role, directory(role, None))
    }
    fn at(role: Role, root: PathBuf) -> std::io::Result<Self> {
        let (tx, rx) = mpsc::sync_channel::<Message>(64);
        let dropped = Arc::new(AtomicU64::new(0));
        let count = dropped.clone();
        let clock = Clock::new();
        let timer = clock.clone();
        let store = disk::Store::new(root, role);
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
                    if !records.is_empty() {
                        if store
                            .append(&records, &now, (count.load(Ordering::Relaxed), failures))
                            .is_err()
                        {
                            count.fetch_add(records.len() as u64, Ordering::Relaxed);
                            failures += 1;
                            if write_ok {
                                eprintln!("PASSGO_LOG_UNAVAILABLE reason=storage_write_failed");
                            }
                            write_ok = false;
                        } else {
                            write_ok = true;
                        }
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
        let _ = tokio::task::spawn_blocking(move || self.finish_sync()).await;
    }
    pub(crate) fn finish_sync(self) {
        self.flush_sync();
    }
    fn flush_sync(&self) -> bool {
        let (done, rx) = mpsc::sync_channel(1);
        // A full queue must not silently discard the shutdown barrier.
        let deadline = std::time::Instant::now() + Duration::from_secs(2);
        let mut message = Message::Flush(done);
        loop {
            match self.tx.try_send(message) {
                Ok(()) => {
                    return rx
                        .recv_timeout(deadline.saturating_duration_since(std::time::Instant::now()))
                        .unwrap_or(false);
                }
                Err(mpsc::TrySendError::Full(pending)) if std::time::Instant::now() < deadline => {
                    message = pending;
                    std::thread::sleep(Duration::from_millis(5));
                }
                Err(_) => return false,
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn finish_flushes_the_last_batch_and_a_later_write_recovers_storage() {
        let directory = crate::scratch::Scratch::new();
        let root = directory.path().join("client");
        // Storage is deliberately unavailable when the writer is created.
        std::fs::write(&root, b"occupied").expect("block directory");
        let writer = Writer::at(Role::Client, root.clone()).expect("writer starts without storage");
        writer.emit("error", "STARTUP_FAILED reason=unavailable".into());
        assert!(!writer.flush_sync());
        std::fs::remove_file(&root).expect("restore storage");
        writer.emit("error", "STARTUP_FAILED reason=last-batch".into());
        assert!(writer.flush_sync());
        writer.finish_sync();
        let data = disk::Store::new(root, Role::Client)
            .read(&Clock::new().now())
            .expect("read flushed log");
        assert!(data["text"].as_str().expect("text").contains("last-batch"));
        assert_eq!(data["write_failed"], 1);
    }
}
