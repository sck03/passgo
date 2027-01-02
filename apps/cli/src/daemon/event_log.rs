//! Bounded reason-coded logging; filesystem work belongs to one owned writer.
use crate::log_store::{Role, Writer};
use passgo_control::EventView;
use std::{sync::Arc, time::Duration};
use tokio::io::AsyncWriteExt;
use tokio_util::sync::CancellationToken;

struct Entry {
    key: String,
    event: EventView,
    count: u64,
}
#[derive(Default)]
struct Batch {
    entries: Vec<Entry>,
    dropped: u64,
}
impl Batch {
    fn push(&mut self, event: EventView) {
        if event.reason.len() > 1024 {
            self.dropped = self.dropped.saturating_add(1);
            return;
        }
        // Setup and its subsequent outcome must remain attributable even when
        // two requests fail at precisely the same stage in the same millisecond.
        let correlate = event.reason.contains(" setup_failures=");
        let key = event
            .reason
            .split_whitespace()
            .filter(|part| {
                (correlate || !part.starts_with("trace="))
                    && !part.starts_with("elapsed_ms=")
                    && !part.contains("_used=")
            })
            .collect::<Vec<_>>()
            .join(" ");
        // Keep the order of the last observed events. Identical download
        // stages can belong to separate requests, even in the same second.
        let mut count = 1;
        if !event.reason.starts_with("DOWNLOAD_")
            && let Some(index) = self.entries.iter().position(|entry| entry.key == key)
        {
            count = self.entries.remove(index).count.saturating_add(1);
        }
        if self.entries.len() < 32 {
            self.entries.push(Entry { key, event, count });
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
    fn new(writer: Option<Writer>) -> Self {
        Self {
            writer,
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
    for Entry { event, count, .. } in batch.entries.drain(..) {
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
    writer: Option<Writer>,
    stop: CancellationToken,
) {
    let mut sink = Sink::new(writer);
    let mut batch = Batch::default();
    loop {
        let first = tokio::select! { biased;
            _ = stop.cancelled() => break,
            event = events.recv() => event,
        };
        let Some(first) = first else { break };
        batch.push(first);
        let delay = tokio::time::sleep(Duration::from_secs(1));
        tokio::pin!(delay);
        loop {
            tokio::select! { biased;
                _ = stop.cancelled() => break,
                _ = &mut delay => break,
                event = events.recv() => match event {
                    Some(event) => batch.push(event),
                    None => break,
                },
            }
        }
        emit_batch(&mut sink, &mut batch, dropped(), &stop).await;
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
    writer: Option<Writer>,
    stop: CancellationToken,
) {
    run_events(
        events,
        move || client.take_event_log_dropped(),
        writer,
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
            Writer::new(Role::Client).ok(),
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
    fn download_stages_keep_arrival_order_across_retries_and_separate_requests() {
        let mut batch = Batch::default();
        let stages = [
            "DOWNLOAD_STARTED attempt=1",
            "DOWNLOAD_RETRY attempt=1",
            "DOWNLOAD_STARTED attempt=2",
            "DOWNLOAD_PROGRESS attempt=2",
            "DOWNLOAD_COMPLETE attempt=2",
            "DOWNLOAD_STARTED attempt=1",
            "DOWNLOAD_COMPLETE attempt=1",
            "DOWNLOAD_STARTED attempt=1",
            "DOWNLOAD_COMPLETE attempt=1",
        ];
        for reason in stages {
            batch.push(EventView {
                reason: reason.into(),
                ..Default::default()
            });
        }
        assert_eq!(
            batch
                .entries
                .iter()
                .map(|entry| entry.event.reason.as_str())
                .collect::<Vec<_>>(),
            stages
        );
        assert!(batch.entries.iter().all(|entry| entry.count == 1));
        for _ in 0..32 {
            batch.push(EventView {
                reason: stages[0].into(),
                ..Default::default()
            });
        }
        assert_eq!(batch.entries.len(), 32);
        assert_eq!(batch.dropped, stages.len() as u64);
    }
    #[test]
    fn failed_preparations_and_outcomes_remain_separate_across_requests() {
        let mut batch = Batch::default();
        for trace in ["a", "b"] {
            for reason in ["SETUP_TIMEOUT", "FLOW_AFTER_SETUP"] {
                batch.push(EventView {
                    reason: format!("{reason} trace={trace} setup_failures=1 elapsed_ms=2001"),
                    ..Default::default()
                });
            }
        }
        assert_eq!(batch.entries.len(), 4);
        assert!(batch.entries.iter().all(|entry| entry.count == 1));
    }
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
        let merged = batch.entries.first().expect("merged");
        assert_eq!(merged.count, 100);
        assert!(merged.event.reason.contains("trace=99"));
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
