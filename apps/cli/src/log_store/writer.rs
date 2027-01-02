use super::*;
use std::{
    sync::{
        atomic::{AtomicBool, AtomicU64, Ordering},
        mpsc::{self, SyncSender},
    },
    time::{Duration, Instant},
};

enum Message {
    Record(Record),
    Wake,
    Flush(SyncSender<bool>),
}

#[derive(Clone)]
pub(crate) struct Writer {
    tx: SyncSender<Message>,
    clock: Clock,
    dropped: Arc<AtomicU64>,
    running: Arc<AtomicBool>,
}

impl Writer {
    pub(crate) fn new(role: Role) -> std::io::Result<Self> {
        Self::at(role, directory(role, None), Duration::from_secs(60))
    }
    fn at(role: Role, root: PathBuf, period: Duration) -> std::io::Result<Self> {
        let (tx, rx) = mpsc::sync_channel::<Message>(64);
        let dropped = Arc::new(AtomicU64::new(0));
        let count = dropped.clone();
        let clock = Clock::new();
        let timer = clock.clone();
        let running = Arc::new(AtomicBool::new(false));
        let active = running.clone();
        let mut store = disk::Store::new(root, role);
        std::thread::Builder::new()
            .name("passgo-log".into())
            .spawn(move || {
                let mut failures = 0;
                let mut next: Option<Instant> = None;
                let mut write_ok = true;
                let mut cleanup_ok = true;
                let mut records = Vec::with_capacity(32);
                let mut flushes = Vec::new();
                loop {
                    let first = match next {
                        Some(due) => {
                            match rx.recv_timeout(due.saturating_duration_since(Instant::now())) {
                                Ok(message) => Some(message),
                                Err(mpsc::RecvTimeoutError::Timeout) => None,
                                Err(mpsc::RecvTimeoutError::Disconnected) => break,
                            }
                        }
                        // Short-lived helpers and stopped daemons own no timer.
                        None => match rx.recv() {
                            Ok(message) => Some(message),
                            Err(_) => break,
                        },
                    };
                    for message in first.into_iter().chain(rx.try_iter()).take(32) {
                        match message {
                            Message::Record(record) => records.push(record),
                            Message::Flush(done) => flushes.push(done),
                            Message::Wake => {}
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
                        records.clear();
                    }
                    if active.load(Ordering::Acquire) {
                        if *next.get_or_insert_with(|| Instant::now() + period) <= Instant::now() {
                            let result =
                                store.prune(&now, Some((count.load(Ordering::Relaxed), failures)));
                            if let Err(error) = &result {
                                store.cleanup_failed(&now, error.kind());
                                if cleanup_ok {
                                    eprintln!(
                                        "PASSGO_LOG_UNAVAILABLE reason=cleanup_failed kind={:?}",
                                        error.kind()
                                    );
                                }
                            }
                            cleanup_ok = result.is_ok();
                            next = Some(Instant::now() + period);
                        }
                    } else {
                        next = None;
                    }
                    for flush in flushes.drain(..) {
                        let _ = flush.send(write_ok);
                    }
                }
            })?;
        Ok(Self {
            tx,
            clock,
            dropped,
            running,
        })
    }

    pub(super) async fn maintenance(&self, enabled: bool) {
        if self.running.swap(enabled, Ordering::AcqRel) == enabled {
            return;
        }
        if enabled {
            // A full queue already guarantees a wakeup.
            let _ = self.tx.try_send(Message::Wake);
        } else {
            // Stop returns after the writer has observed the change and any
            // in-flight cleanup has finished, even on an otherwise idle queue.
            // Process exit has a bounded best-effort flush. A live Stop must
            // wait for maintenance even if the store was slow or the inbox full.
            let tx = self.tx.clone();
            if !tokio::task::spawn_blocking(move || {
                let (done, ack) = mpsc::sync_channel(1);
                tx.send(Message::Flush(done)).is_ok() && ack.recv().unwrap_or(false)
            })
            .await
            .unwrap_or(false)
            {
                eprintln!("PASSGO_LOG_UNAVAILABLE reason=stop_flush_unconfirmed");
            }
        }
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

    #[tokio::test]
    async fn only_the_running_daemon_schedules_cleanup_and_stop_is_a_barrier() {
        let directory = crate::scratch::Scratch::new();
        let root = directory.path().join("client");
        let period = Duration::from_millis(30);
        let writer = Writer::at(Role::Client, root.clone(), period).expect("writer");
        let events = writer.clone();
        let store = disk::Store::new(root, Role::Client);
        let cleaned = || !store.read(&writer.clock.now()).expect("read")["last_cleanup"].is_null();
        events.emit("info", "EVENT".into());
        assert!(writer.flush_sync());
        tokio::time::sleep(period * 3).await;
        assert!(!cleaned());
        for _ in 0..2 {
            writer.maintenance(true).await;
            tokio::time::timeout(Duration::from_secs(3), async {
                while !cleaned() {
                    tokio::time::sleep(period).await;
                }
            })
            .await
            .expect("timer resumed");
            writer.maintenance(false).await;
            let mut now = writer.clock.now();
            now.utc = None;
            let mut manual = disk::Store::new(directory.path().join("client"), Role::Client);
            manual.prune(&now, None).expect("manual prune still works");
            events.emit("info", "WHILE_STOPPED".into());
            assert!(events.flush_sync());
            tokio::time::sleep(period * 3).await;
            assert!(!cleaned());
        }
    }

    #[test]
    fn finish_flushes_the_last_batch_and_a_later_write_recovers_storage() {
        let directory = crate::scratch::Scratch::new();
        let root = directory.path().join("client");
        // Storage is deliberately unavailable when the writer is created.
        std::fs::write(&root, b"occupied").expect("block directory");
        let writer = Writer::at(Role::Client, root.clone(), Duration::from_secs(60))
            .expect("writer starts without storage");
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
