//! Coalesced reads and bounded receipts never park the control runtime on the UI.
use super::Event;
use std::{
    collections::VecDeque,
    sync::{Arc, Mutex, mpsc},
};
const CAPACITY: usize = 8;
#[derive(Default)]
struct State {
    events: VecDeque<Event>,
    overflow: bool,
    wake: bool,
    closed: bool,
    signal: Arc<tokio::sync::Notify>,
}
#[derive(Clone)]
pub struct Sender(Arc<Mutex<State>>);
pub struct Receiver(Arc<Mutex<State>>);
pub fn channel() -> (Sender, Receiver) {
    let state = Arc::new(Mutex::new(State::default()));
    (Sender(state.clone()), Receiver(state))
}
fn read(event: &Event) -> bool {
    matches!(event, Event::Core(reply) if reply.passive)
}
fn health(event: &Event) -> bool {
    matches!(event, Event::Core(reply) if reply.passive && reply.result.as_ref().is_ok_and(|r| r.health.is_some()))
}
impl Sender {
    /// True asks the caller to post one wake; the receiver drains all ready events.
    pub fn send(&self, event: Event) -> bool {
        let mut state = self.0.lock().expect("UI outbox");
        if state.closed {
            return false;
        }
        // A health delta needs its full baseline. Coalesce deltas separately
        // and always discard them before evicting a complete receipt.
        let delta = health(&event);
        if delta {
            state.events.retain(|old| !health(old));
        } else if read(&event) {
            state.events.retain(|old| !read(old));
        }
        if state.events.len() == CAPACITY {
            if let Some(index) = state.events.iter().position(health) {
                state.events.remove(index);
            } else if delta {
                return false;
            } else if let Some(index) = state.events.iter().position(read) {
                state.events.remove(index);
                state.overflow = true;
            } else {
                state.overflow = true;
            }
        }
        if state.events.len() < CAPACITY {
            state.events.push_back(event);
        }
        let wake = !state.wake;
        state.wake = true;
        if wake {
            state.signal.notify_one();
        }
        wake
    }
}
impl Receiver {
    pub async fn wait(&self) {
        let signal = self.0.lock().expect("UI outbox").signal.clone();
        signal.notified().await;
    }
    pub fn try_recv(&self) -> Result<Event, mpsc::TryRecvError> {
        let mut state = self.0.lock().expect("UI outbox");
        if let Some(event) = state.events.pop_front() {
            return Ok(event);
        }
        if std::mem::take(&mut state.overflow) {
            return Ok(Event::Overflow);
        }
        state.wake = false;
        Err(mpsc::TryRecvError::Empty)
    }
    #[cfg(test)]
    pub fn recv_timeout(
        &self,
        timeout: std::time::Duration,
    ) -> Result<Event, mpsc::RecvTimeoutError> {
        let deadline = std::time::Instant::now() + timeout;
        loop {
            if let Ok(event) = self.try_recv() {
                return Ok(event);
            }
            if std::time::Instant::now() >= deadline {
                return Err(mpsc::RecvTimeoutError::Timeout);
            }
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
    }
}
impl Drop for Receiver {
    fn drop(&mut self) {
        let mut state = self.0.lock().expect("UI outbox");
        state.closed = true;
        state.events.clear();
    }
}
#[cfg(test)]
mod tests {
    use super::super::Reply;
    use super::*;
    fn core(operation: bool, reason: &str) -> Event {
        Event::Core(Box::new(Reply {
            page: crate::controller::PageUpdate::None,
            reconcile: false,
            operation,
            measurement: false,
            passive: !operation,
            result: Err(reason.into()),
        }))
    }
    #[test]
    fn health_cannot_replace_an_unread_full_snapshot_even_at_capacity() {
        use passgo_control::{HealthView, Response, Snapshot, VERSION};
        let full = || {
            let mut event = core(false, "");
            if let Event::Core(reply) = &mut event {
                reply.result = Ok(Response::ok(Snapshot {
                    instance: "one".into(),
                    ..Default::default()
                }));
            }
            event
        };
        let delta = || {
            let mut event = core(false, "");
            if let Event::Core(reply) = &mut event {
                reply.result = Ok(Response {
                    version: VERSION,
                    error: None,
                    snapshot: None,
                    probe: None,
                    flow_page: None,
                    health: Some(HealthView {
                        instance: "one".into(),
                        generation: 0,
                        sequence: 0,
                        network_generation: 0,
                        running: true,
                        application_upload_rate: None,
                        application_download_rate: None,
                        saved_file_matches: None,
                        active_flows: 0,
                        application_upload_bytes: 0,
                        application_download_bytes: 0,
                    }),
                });
            }
            event
        };
        for n in [0, CAPACITY - 1] {
            let (tx, rx) = channel();
            tx.send(full());
            for _ in 0..n {
                tx.send(core(true, "receipt"));
            }
            for _ in 0..20 {
                tx.send(delta());
            }
            assert!(
                matches!(rx.try_recv().expect("baseline"), Event::Core(reply) if reply.result.as_ref().is_ok_and(|r| r.snapshot.is_some()))
            );
            if n == 0 {
                assert!(health(&rx.try_recv().expect("delta")));
            } else {
                for _ in 0..n {
                    assert!(
                        matches!(rx.try_recv().expect("operation"), Event::Core(reply) if reply.operation)
                    );
                }
            }
            assert!(rx.try_recv().is_err());
        }
    }
    #[test]
    fn explicit_diagnostics_survive_later_polling_and_keep_the_queue_bounded() {
        let (tx, rx) = channel();
        let mut diagnostic = core(false, "diagnostic");
        if let Event::Core(reply) = &mut diagnostic {
            reply.passive = false;
        }
        tx.send(diagnostic);
        for _ in 0..1000 {
            tx.send(core(false, "poll"));
        }
        assert_eq!(tx.0.lock().expect("outbox fixture").events.len(), 2);
        assert!(
            matches!(rx.try_recv().expect("diagnostic receipt"), Event::Core(reply) if !reply.passive)
        );
        assert!(matches!(rx.try_recv().expect("poll"), Event::Core(reply) if reply.passive));
    }
    #[test]
    fn stalled_ui_coalesces_reads_and_preserves_receipts_without_blocking() {
        let (tx, rx) = channel();
        assert!(tx.send(core(true, "confirmed")));
        for _ in 0..1000 {
            assert!(!tx.send(core(false, "latest")));
        }
        assert_eq!(tx.0.lock().expect("outbox fixture").events.len(), 2);
        assert!(
            matches!(rx.try_recv().expect("outbox fixture"), Event::Core(reply) if reply.operation)
        );
        assert!(
            matches!(rx.try_recv().expect("outbox fixture"), Event::Core(reply) if !reply.operation)
        );
        assert!(rx.try_recv().is_err());
        assert!(tx.send(core(false, "wake again")));
    }
    #[test]
    fn receipt_overflow_requires_reconciliation_and_receiver_drop_stops_retention() {
        let (tx, rx) = channel();
        for _ in 0..CAPACITY + 1 {
            tx.send(core(true, "receipt"));
        }
        for _ in 0..CAPACITY {
            assert!(rx.try_recv().is_ok());
        }
        assert!(matches!(
            rx.try_recv().expect("outbox fixture"),
            Event::Overflow
        ));
        drop(rx);
        assert!(!tx.send(core(false, "closed")));
        assert!(tx.0.lock().expect("outbox fixture").events.is_empty());
    }
}
