//! Bounded diagnostics; never stores a destination, credential or payload.
use super::*;

#[derive(Default)]
pub(super) struct RateMeter {
    previous: Option<(Instant, [u64; 2])>,
    rate: Option<[u64; 2]>,
}
impl RateMeter {
    pub fn sample(&mut self, now: Instant, bytes: [u64; 2], running: bool) -> Option<[u64; 2]> {
        if !running {
            self.previous = None;
            self.rate = None;
            return None;
        }
        if let Some((at, previous)) = self.previous {
            let interval = now.saturating_duration_since(at);
            if interval < Duration::from_millis(250) {
                return self.rate;
            }
            self.rate = if interval > Duration::from_secs(10)
                || bytes.iter().zip(previous).any(|(a, b)| *a < b)
            {
                None
            } else {
                Some(std::array::from_fn(|i| {
                    ((bytes[i] - previous[i]) as u128 * 1_000_000_000 / interval.as_nanos())
                        .min(u64::MAX as u128) as u64
                }))
            };
        }
        self.previous = Some((now, bytes));
        self.rate
    }
}

use std::{
    collections::VecDeque,
    pin::Pin,
    task::{Context as TaskContext, Poll},
};
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};

#[derive(Default)]
pub(super) struct Counters {
    pub upload: AtomicU64,
    pub download: AtomicU64,
    pub udp_dropped: AtomicU64,
}
#[derive(Default)]
pub(super) struct Diagnostics {
    next: u64,
    pub events: VecDeque<passgo_control::EventView>,
    logger: Option<tokio::sync::mpsc::Sender<passgo_control::EventView>>,
    log_dropped: u64,
}
pub(super) struct FlowRecord {
    pub view: FlowView,
    pub counters: Arc<Counters>,
    pub cancel: CancellationToken,
    pub datagrams: Option<Arc<passgo_transport::DatagramCounters>>,
}
impl FlowRecord {
    pub fn snapshot(&self) -> FlowView {
        let mut view = self.view.clone();
        view.application_upload_bytes = self.counters.upload.load(Ordering::Relaxed);
        view.application_download_bytes = self.counters.download.load(Ordering::Relaxed);
        view.datagrams = self
            .datagrams
            .as_ref()
            .map(|d| passgo_control::DatagramView {
                sent: d.sent.load(Ordering::Relaxed),
                received: d.received.load(Ordering::Relaxed),
                inactive_dropped: Some(d.inactive_dropped.load(Ordering::Relaxed)),
                queue_dropped: d
                    .queue_dropped
                    .load(Ordering::Relaxed)
                    .saturating_add(d.byte_dropped.load(Ordering::Relaxed)),
                too_large: d.too_large.load(Ordering::Relaxed),
                send_failed: d.send_failed.load(Ordering::Relaxed),
                send_wait_micros: d.send_wait_micros.load(Ordering::Relaxed),
                application_dropped: self.counters.udp_dropped.load(Ordering::Relaxed),
            });
        view
    }
}
impl Client {
    /// One bounded process logger; forwarding never waits for its consumer.
    pub fn subscribe_event_log(&self) -> tokio::sync::mpsc::Receiver<passgo_control::EventView> {
        let (sender, receiver) = tokio::sync::mpsc::channel(64);
        self.diagnostics.write().expect("diagnostics").logger = Some(sender);
        receiver
    }
    pub fn take_event_log_dropped(&self) -> u64 {
        std::mem::take(&mut self.diagnostics.write().expect("diagnostics").log_dropped)
    }
    /// A concurrent measurement must not attribute another flow's counters to itself.
    pub fn flow_view(&self, id: u64) -> Option<FlowView> {
        self.flows
            .read()
            .expect("flows lock")
            .get(&id)
            .map(FlowRecord::snapshot)
    }
    /// Detailed bench-only counter, outside the bounded all-flow IPC snapshot.
    pub fn datagrams_enqueued(&self, id: u64) -> Option<u64> {
        let flows = self.flows.read().expect("flows lock");
        Some(
            flows
                .get(&id)?
                .datagrams
                .as_ref()?
                .enqueued
                .load(Ordering::Relaxed),
        )
    }
    pub(crate) fn event(&self, flow_id: Option<u64>, reason: &str) {
        let mut diagnostics = self.diagnostics.write().expect("diagnostics");
        diagnostics.next = diagnostics.next.saturating_add(1);
        let id = diagnostics.next;
        if diagnostics.events.len() == 64 {
            diagnostics.events.pop_front();
        }
        let event = passgo_control::EventView {
            id,
            flow_id,
            reason: reason.into(),
        };
        if event.log_level().is_some()
            && let Some(logger) = &diagnostics.logger
        {
            match logger.try_send(event.clone()) {
                Err(tokio::sync::mpsc::error::TrySendError::Full(_)) => {
                    diagnostics.log_dropped = diagnostics.log_dropped.saturating_add(1);
                }
                Err(tokio::sync::mpsc::error::TrySendError::Closed(_)) => diagnostics.logger = None,
                Ok(()) => {}
            }
        }
        diagnostics.events.push_back(event);
        drop(diagnostics);
        self.changed();
    }
    pub(super) fn opening_result<T>(&self, result: Result<T>) -> Result<T> {
        if let Err(error) = &result {
            self.event(None, &format!("OPEN_{}", code(error)));
        }
        result
    }
}
pub(super) fn code(error: &Error) -> String {
    match error {
        Error::Cancelled => "CANCELLED".into(),
        Error::Transport(passgo_transport::Error::Tls) => "TLS".into(),
        Error::Transport(passgo_transport::Error::Auth) => "AUTH".into(),
        Error::Transport(passgo_transport::Error::Timeout) => "TIMEOUT".into(),
        Error::Transport(passgo_transport::Error::Closed | passgo_transport::Error::Eof) => {
            "TRANSPORT_CLOSED".into()
        }
        _ => session::reason(error).to_string(),
    }
}
impl FlowGuard {
    pub fn datagrams(&self, link: &Link) {
        if let Some(record) = self
            .client
            .flows
            .write()
            .expect("flows lock")
            .get_mut(&self.id)
        {
            record.view.negotiated_payload =
                (link.n.kind == Kind::Udp).then_some(link.n.max_packet);
            record.datagrams =
                (link.stream.carrier == Carrier::H3).then(|| link.stream.datagram_counters.clone());
        }
    }
    pub fn finish(&mut self, result: &Result<()>) {
        self.reason = Some(result.as_ref().map_or_else(code, |_| "COMPLETED".into()));
    }
    pub fn meter(&self, io: BoxIo) -> BoxIo {
        Box::new(Metered {
            io,
            flow: self.counters.clone(),
            total: self.client.traffic.clone(),
        })
    }
    pub fn reattached(&self, link: &Link) {
        self.datagrams(link);
        let generation = self.client.state().network_generation;
        if let Some(record) = self
            .client
            .flows
            .write()
            .expect("flows lock")
            .get_mut(&self.id)
        {
            record.view.carrier = format!("{:?}", link.stream.carrier);
            record.view.mode = link.n.mode.text().into();
            record.view.node_family = if link.stream.peer.is_ipv6() {
                "IPv6"
            } else {
                "IPv4"
            }
            .into();
            record.view.network_generation = generation;
        }
        self.client.event(Some(self.id), "ANCHOR_REATTACHED");
    }
}
struct Metered {
    io: BoxIo,
    flow: Arc<Counters>,
    total: Arc<Counters>,
}
impl AsyncRead for Metered {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut TaskContext<'_>,
        buffer: &mut ReadBuf<'_>,
    ) -> Poll<std::io::Result<()>> {
        let before = buffer.filled().len();
        let result = Pin::new(&mut self.io).poll_read(cx, buffer);
        if matches!(result, Poll::Ready(Ok(()))) {
            let n = (buffer.filled().len() - before) as u64;
            self.flow.upload.fetch_add(n, Ordering::Relaxed);
            self.total.upload.fetch_add(n, Ordering::Relaxed);
        }
        result
    }
}
impl AsyncWrite for Metered {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut TaskContext<'_>,
        bytes: &[u8],
    ) -> Poll<std::io::Result<usize>> {
        let result = Pin::new(&mut self.io).poll_write(cx, bytes);
        if let Poll::Ready(Ok(n)) = &result {
            self.flow.download.fetch_add(*n as u64, Ordering::Relaxed);
            self.total.download.fetch_add(*n as u64, Ordering::Relaxed);
        }
        result
    }
    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut TaskContext<'_>) -> Poll<std::io::Result<()>> {
        Pin::new(&mut self.io).poll_flush(cx)
    }
    fn poll_shutdown(
        mut self: Pin<&mut Self>,
        cx: &mut TaskContext<'_>,
    ) -> Poll<std::io::Result<()>> {
        Pin::new(&mut self.io).poll_shutdown(cx)
    }
}

#[cfg(test)]
mod rate_tests {
    use super::*;
    #[test]
    fn a_slow_logger_cannot_block_forwarding_or_expand_the_event_ring() {
        let config = toml::from_str("listen=['127.0.0.1:0']\n[[nodes]]\nname='test'\nhost='127.0.0.1'\nport=443\nserver_name='localhost'\ntoken_env='TOKEN'").expect("config");
        let client =
            Client::with_credentials(config, Arc::new(|_| Some("11".repeat(32)))).expect("client");
        let mut events = client.subscribe_event_log();
        client.event(None, "OPENED");
        assert!(events.try_recv().is_err());
        for _ in 0..100 {
            client.event(None, "OPEN_LIMIT");
        }
        assert_eq!(events.len(), 64);
        assert_eq!(client.take_event_log_dropped(), 36);
        assert_eq!(client.take_event_log_dropped(), 0);
        assert_eq!(client.snapshot().events.len(), 64);
        assert_eq!(
            events.try_recv().expect("failure").log_level(),
            Some("warning")
        );
        drop(events);
        client.event(None, "DNS_UNAVAILABLE");
        assert!(
            client
                .diagnostics
                .read()
                .expect("diagnostics")
                .logger
                .is_none()
        );
    }
    #[test]
    fn rates_require_fresh_monotonic_samples_and_reset_when_stopped() {
        let mut meter = RateMeter::default();
        let at = Instant::now();
        assert_eq!(meter.sample(at, [0, 0], true), None);
        assert_eq!(
            meter.sample(at + Duration::from_secs(2), [2000, 4000], true),
            Some([1000, 2000])
        );
        assert_eq!(
            meter.sample(at + Duration::from_millis(2100), [2000, 4000], true),
            Some([1000, 2000])
        );
        assert_eq!(
            meter.sample(at + Duration::from_secs(20), [2000, 4000], true),
            None
        );
        assert_eq!(
            meter.sample(at + Duration::from_secs(21), [2000, 4000], true),
            Some([0, 0])
        );
        assert_eq!(
            meter.sample(at + Duration::from_secs(21), [2000, 4000], false),
            None
        );
        assert_eq!(
            meter.sample(at + Duration::from_secs(22), [2000, 4000], true),
            None
        );
    }
}
