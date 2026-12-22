//! Bounded, reason-coded logging outside the forwarding path.
use passgo_control::EventView;
#[cfg(feature = "client")]
use passgo_core::client::Client;
#[cfg(any(feature = "client", test))]
use std::collections::BTreeMap;
use std::{sync::Arc, time::Duration};
use tokio::io::AsyncWriteExt;
use tokio_util::sync::CancellationToken;

#[derive(Default)]
#[cfg(any(feature = "client", test))]
struct Batch {
    entries: BTreeMap<String, (EventView, u64)>,
    dropped: u64,
}
#[cfg(any(feature = "client", test))]
impl Batch {
    fn push(&mut self, event: EventView) {
        if event.reason.len() > 256 {
            self.dropped = self.dropped.saturating_add(1);
            return;
        }
        if let Some((last, count)) = self.entries.get_mut(&event.reason) {
            *last = event;
            *count = count.saturating_add(1);
        } else if self.entries.len() < 32 {
            self.entries.insert(event.reason.clone(), (event, 1));
        } else {
            self.dropped = self.dropped.saturating_add(1);
        }
    }
}

struct Sink {
    #[cfg(unix)]
    syslog: Option<tokio::net::UnixDatagram>,
    stderr: tokio::io::Stderr,
}
impl Sink {
    fn new() -> Self {
        Self {
            #[cfg(unix)]
            syslog: tokio::net::UnixDatagram::unbound()
                .and_then(|socket| {
                    socket.connect("/dev/log")?;
                    Ok(socket)
                })
                .ok(),
            stderr: tokio::io::stderr(),
        }
    }
    async fn emit(&mut self, level: &str, message: &str, stop: &CancellationToken) {
        #[cfg(unix)]
        if let Some(socket) = &self.syslog {
            let priority = match level {
                "error" => 11,
                "warning" => 12,
                _ => 14,
            };
            let text = format!("<{priority}>passgo-core[{}]: {message}", std::process::id());
            let sent = tokio::select! { biased;
                _ = stop.cancelled() => return,
                result = tokio::time::timeout(Duration::from_millis(100), socket.send(text.as_bytes())) => result,
            };
            if matches!(sent, Ok(Ok(_))) {
                return;
            }
            self.syslog = None;
        }
        // procd's stream priority can differ from the event. Keep an explicit
        // marker that LuCI recognizes only on exact PassGo process tags.
        let text = format!("PASSGO_EVENT {level} {message}\n");
        tokio::select! { biased;
            _ = stop.cancelled() => {},
            _ = tokio::time::timeout(Duration::from_millis(100), self.stderr.write_all(text.as_bytes())) => {},
        }
    }
}

#[cfg(feature = "client")]
pub(super) async fn run(
    client: Arc<Client>,
    mut events: tokio::sync::mpsc::Receiver<EventView>,
    stop: CancellationToken,
) {
    let mut sink = Sink::new();
    let mut batch = Batch::default();
    let mut tick = tokio::time::interval(Duration::from_secs(1));
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    loop {
        tokio::select! { biased;
            _ = stop.cancelled() => return,
            _ = tick.tick() => {
                let dropped = batch.dropped.saturating_add(client.take_event_log_dropped());
                batch.dropped = 0;
                if dropped != 0 {
                    sink.emit("warning", &format!("LOG_CAPACITY count={dropped}"), &stop).await;
                }
                for (_, (event, count)) in std::mem::take(&mut batch.entries) {
                    if let Some(level) = event.log_level() {
                        let message = format!("{} last_event={} last_flow={} occurrences={count}", event.reason,
                            event.id, event.flow_id.map_or_else(|| "none".into(), |id| id.to_string()));
                        sink.emit(level, &message, &stop).await;
                    }
                    if stop.is_cancelled() { return; }
                }
            },
            event = events.recv() => match event {
                Some(event) => batch.push(event),
                None => return,
            },
        }
    }
}

pub(crate) struct DownloadLog {
    pub observer: passgo_core::download::Observer,
    task: tokio::task::JoinHandle<()>,
}
impl DownloadLog {
    pub fn new() -> Self {
        let (sender, mut events) = tokio::sync::mpsc::channel::<EventView>(64);
        let observer = Arc::new(move |progress: passgo_core::download::Progress| {
            let _ = sender.try_send(EventView {
                reason: progress.log_record(),
                ..Default::default()
            });
        });
        let task = tokio::spawn(async move {
            let mut sink = Sink::new();
            let stop = CancellationToken::new();
            while let Some(event) = events.recv().await {
                if let Some(level) = event.log_level() {
                    sink.emit(level, &event.reason, &stop).await;
                }
            }
        });
        Self { observer, task }
    }
    pub async fn finish(self) {
        let Self { observer, mut task } = self;
        drop(observer);
        if tokio::time::timeout(Duration::from_secs(1), &mut task)
            .await
            .is_err()
        {
            task.abort();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn repeated_failures_are_counted_and_distinct_reasons_are_bounded() {
        let mut batch = Batch::default();
        for id in 0..100 {
            batch.push(EventView {
                id,
                reason: "OPEN_LIMIT".into(),
                ..Default::default()
            });
        }
        assert_eq!(batch.entries["OPEN_LIMIT"].1, 100);
        assert_eq!(batch.entries["OPEN_LIMIT"].0.id, 99);
        for id in 0..64 {
            batch.push(EventView {
                id,
                reason: format!("FAILURE_{id}"),
                ..Default::default()
            });
        }
        assert_eq!(batch.entries.len(), 32);
        assert_eq!(batch.dropped, 33);
    }
}
