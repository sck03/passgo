//! Bounded reason-coded logging; filesystem work belongs to one owned writer.
use crate::log_store::{Role, Writer};
use passgo_control::EventView;
use std::{collections::BTreeMap, sync::Arc, time::Duration};
use tokio::io::AsyncWriteExt;
use tokio_util::sync::CancellationToken;

#[derive(Default)]
struct Batch {
    entries: BTreeMap<String, (EventView, u64)>,
    dropped: u64,
}
impl Batch {
    fn push(&mut self, event: EventView) {
        if event.reason.len() > 1024 {
            self.dropped = self.dropped.saturating_add(1);
            return;
        }
        let key = event
            .reason
            .split_whitespace()
            .filter(|part| {
                !part.starts_with("trace=")
                    && !part.starts_with("elapsed_ms=")
                    && !part.contains("_used=")
            })
            .collect::<Vec<_>>()
            .join(" ");
        if let Some((last, count)) = self.entries.get_mut(&key) {
            *last = event;
            *count = count.saturating_add(1);
        } else if self.entries.len() < 32 {
            self.entries.insert(key, (event, 1));
        } else {
            self.dropped = self.dropped.saturating_add(1);
        }
    }
}
struct Sink {
    writer: Option<Writer>,
    stderr: tokio::io::Stderr,
    unavailable_reported: bool,
}
impl Sink {
    async fn new(role: Role) -> Self {
        Self {
            writer: tokio::task::spawn_blocking(move || Writer::new(role))
                .await
                .ok()
                .and_then(Result::ok),
            stderr: tokio::io::stderr(),
            unavailable_reported: false,
        }
    }
    async fn emit(&mut self, level: &str, message: String, stop: &CancellationToken) {
        if let Some(writer) = &self.writer {
            writer.emit(level, message);
            return;
        }
        if self.unavailable_reported {
            return;
        }
        self.unavailable_reported = true;
        let text = "PASSGO_LOG_UNAVAILABLE: owned runtime log storage unavailable\n";
        tokio::select! { biased; _ = stop.cancelled() => {}, _ = tokio::time::timeout(Duration::from_millis(100), self.stderr.write_all(text.as_bytes())) => {} }
    }
    async fn finish(mut self) {
        if let Some(writer) = self.writer.take() {
            writer.finish().await;
        }
    }
}
async fn emit_batch(sink: &mut Sink, batch: &mut Batch, dropped: u64, stop: &CancellationToken) {
    let dropped = dropped.saturating_add(std::mem::take(&mut batch.dropped));
    if dropped != 0 {
        sink.emit("warning", format!("LOG_CAPACITY count={dropped}"), stop)
            .await;
    }
    for (_, (event, count)) in std::mem::take(&mut batch.entries) {
        if let Some(level) = event.log_level() {
            let reason = event
                .reason
                .split_whitespace()
                .filter(|part| !part.starts_with("config_generation="))
                .collect::<Vec<_>>()
                .join(" ");
            let flow = event
                .flow_id
                .map_or_else(String::new, |id| format!(" last_flow={id}"));
            let repeated = if count > 1 {
                format!(" occurrences={count}")
            } else {
                String::new()
            };
            sink.emit(level, format!("{reason}{flow}{repeated}"), stop)
                .await;
        }
    }
}
pub(super) async fn run_events(
    mut events: tokio::sync::mpsc::Receiver<EventView>,
    dropped: impl Fn() -> u64,
    role: Role,
    stop: CancellationToken,
) {
    let mut sink = Sink::new(role).await;
    let mut batch = Batch::default();
    let mut tick = tokio::time::interval(Duration::from_secs(1));
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    loop {
        tokio::select! { biased;
            _ = stop.cancelled() => break,
            _ = tick.tick() => emit_batch(&mut sink, &mut batch, dropped(), &stop).await,
            event = events.recv() => match event { Some(event) => batch.push(event), None => break },
        }
    }
    for _ in 0..64 {
        if let Ok(event) = events.try_recv() {
            batch.push(event);
        } else {
            break;
        }
    }
    emit_batch(&mut sink, &mut batch, dropped(), &stop).await;
    sink.finish().await;
}
#[cfg(feature = "client")]
pub(super) async fn run(
    client: Arc<passgo_core::client::Client>,
    events: tokio::sync::mpsc::Receiver<EventView>,
    stop: CancellationToken,
) {
    run_events(
        events,
        move || client.take_event_log_dropped(),
        Role::Client,
        stop,
    )
    .await;
}
pub(crate) struct DownloadLog {
    pub observer: passgo_core::download::Observer,
    task: tokio::task::JoinHandle<()>,
}
impl DownloadLog {
    pub fn new() -> Self {
        let (sender, events) = tokio::sync::mpsc::channel::<EventView>(64);
        let observer = Arc::new(move |progress: passgo_core::download::Progress| {
            let _ = sender.try_send(EventView {
                reason: progress.log_record(),
                ..Default::default()
            });
        });
        let task = tokio::spawn(run_events(
            events,
            || 0,
            Role::Client,
            CancellationToken::new(),
        ));
        Self { observer, task }
    }
    pub async fn finish(self) {
        let Self { observer, mut task } = self;
        drop(observer);
        if tokio::time::timeout(Duration::from_secs(3), &mut task)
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
    fn repeated_failures_preserve_the_last_trace_and_distinct_contexts_are_bounded() {
        let mut batch = Batch::default();
        for id in 0..100 {
            batch.push(EventView {
                id,
                reason: format!("OPEN_DIAL trace={id} elapsed_ms={id} kind=TCP stage=target-dial"),
                ..Default::default()
            });
        }
        assert_eq!(batch.entries.len(), 1);
        let (event, count) = batch.entries.values().next().expect("merged");
        assert_eq!(*count, 100);
        assert!(event.reason.contains("trace=99"));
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
