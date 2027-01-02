//! Bounded flow accounting. Endpoint details stay out of routine diagnostics and logs.
use super::*;
use crate::diagnostics::code;

#[derive(Default)]
pub(super) struct RateMeter {
    previous: Option<(Instant, [u64; 2])>,
    rate: Option<[u64; 2]>,
    scope: Option<(u64, u64)>,
}
impl RateMeter {
    pub fn sample(
        &mut self,
        now: Instant,
        bytes: [u64; 2],
        scope: Option<(u64, u64)>,
    ) -> Option<[u64; 2]> {
        if scope != self.scope || scope.is_none() {
            self.previous = scope.map(|_| (now, bytes));
            self.scope = scope;
            self.rate = None;
            return None;
        }
        if let Some((at, previous)) = self.previous {
            let interval = now.saturating_duration_since(at);
            self.rate = if interval > Duration::from_secs(10)
                || now < at
                || bytes.iter().zip(previous).any(|(a, b)| *a < b)
            {
                None
            } else if interval < Duration::from_millis(250) {
                return self.rate;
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

#[derive(Clone, Copy)]
pub(super) struct LogContext {
    pub trace: passgo_transport::TraceId,
    pub setup_trace: Option<passgo_transport::TraceId>,
    pub setup_failures: usize,
    pub target_port: u16,
    pub source_tag: Option<[u8; 8]>,
    pub started: tokio::time::Instant,
    pub kind: Kind,
    pub route: &'static str,
    pub rule: Option<usize>,
    pub fallback_rule: &'static str,
    pub generation: u64,
    pub node: Option<usize>,
    pub protocol: Option<Protocol>,
    pub carrier: Option<Carrier>,
    pub stage: &'static str,
}
impl LogContext {
    pub fn new(kind: Kind, generation: u64) -> Self {
        Self {
            trace: passgo_transport::TraceId::new(),
            setup_trace: None,
            setup_failures: 0,
            target_port: 0,
            source_tag: None,
            started: tokio::time::Instant::now(),
            kind,
            route: "UNKNOWN",
            rule: None,
            fallback_rule: "default",
            generation,
            node: None,
            protocol: None,
            carrier: None,
            stage: "admission",
        }
    }
    fn summary(&self) -> String {
        let mut summary = format!(
            "side=client trace={} target_port={} source_tag={} elapsed_ms={} kind={} route={} rule={} protocol={} carrier={} stage={} node={} config_generation={}",
            self.trace.text(),
            self.target_port,
            self.source_tag
                .map_or_else(|| "unknown".into(), hex::encode),
            self.started.elapsed().as_millis(),
            if self.kind == Kind::Tcp { "TCP" } else { "UDP" },
            self.route,
            self.rule.map_or_else(
                || if self.route == "UNKNOWN" {
                    "unknown"
                } else {
                    self.fallback_rule
                }
                .into(),
                |index| (index + 1).to_string()
            ),
            self.protocol.map_or_else(
                || if self.route == "DIRECT" {
                    "direct"
                } else {
                    "unknown"
                }
                .into(),
                |protocol| format!("{protocol:?}")
            ),
            self.carrier.map_or_else(
                || if self.route == "DIRECT" {
                    "local"
                } else {
                    "unknown"
                }
                .into(),
                |carrier| format!("{carrier:?}")
            ),
            self.stage,
            self.node.map_or_else(
                || if self.route == "DIRECT" {
                    "local"
                } else {
                    "unknown"
                }
                .into(),
                |index| (index + 1).to_string()
            ),
            self.generation
        );
        if let Some(trace) = self.setup_trace {
            summary.push_str(&format!(" setup_trace={}", trace.text()));
        }
        if self.setup_failures != 0 {
            summary.push_str(&format!(" setup_failures={}", self.setup_failures));
        }
        summary
    }
}

#[derive(Default)]
pub(super) struct Counters {
    pub upload: AtomicU64,
    pub download: AtomicU64,
    pub udp_dropped: AtomicU64,
    pub udp: std::sync::OnceLock<super::udp::Metrics>,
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
    pub endpoints: passgo_control::FlowEndpointsView,
    pub counters: Arc<Counters>,
    pub cancel: CancellationToken,
    pub datagrams: Option<Arc<passgo_transport::DatagramCounters>>,
    pub download: Option<std::sync::Weak<passgo_transport::ClientConnection>>,
}
impl FlowRecord {
    pub fn endpoint_snapshot(&self) -> FlowView {
        let mut view = self.snapshot();
        view.endpoints = Some(self.endpoints.clone());
        view
    }
    pub fn snapshot(&self) -> FlowView {
        let mut view = self.view.clone();
        view.application_upload_bytes = self.counters.upload.load(Ordering::Relaxed);
        view.application_download_bytes = self.counters.download.load(Ordering::Relaxed);
        view.udp = self
            .counters
            .udp
            .get()
            .map(|m| m.snapshot(self.counters.udp_dropped.load(Ordering::Relaxed)));
        view.download_quality = self
            .download
            .as_ref()
            .and_then(std::sync::Weak::upgrade)
            .and_then(|connection| connection.path_sample())
            .map(|quality| passgo_control::PathQualityView {
                rtt_ms: quality.rtt.as_millis().min(u64::MAX as u128) as u64,
                sent_packets: quality.sent_packets,
                lost_packets: quality.lost_packets,
                datagram_mtu: quality.datagram_mtu,
            });
        view.datagrams = self.datagrams.as_ref().map(|d| {
            let detail = passgo_control::DatagramDetail {
                enqueued: d.enqueued.load(Ordering::Relaxed),
                byte_dropped: d.byte_dropped.load(Ordering::Relaxed),
                fair_dropped: d.fair_dropped.load(Ordering::Relaxed),
                closed_dropped: d.closed_dropped.load(Ordering::Relaxed),
                repair_dropped: d.repair_dropped.load(Ordering::Relaxed),
                queued_bytes: d.queued_bytes.load(Ordering::Relaxed),
                peak_bytes: d.peak_bytes.load(Ordering::Relaxed),
                max_queue_micros: d.max_queue_micros.load(Ordering::Relaxed),
                needs: d.needs.load(Ordering::Relaxed),
                need_bytes: d.need_bytes.load(Ordering::Relaxed),
                repair_bytes: d.repair_bytes.load(Ordering::Relaxed),
                repair_peak_bytes: d.repair_peak_bytes.load(Ordering::Relaxed),
            };
            passgo_control::DatagramView {
                queue_dropped: detail
                    .fair_dropped
                    .saturating_add(detail.byte_dropped)
                    .saturating_add(detail.closed_dropped),
                detail,
                sent: d.sent.load(Ordering::Relaxed),
                received: d.received.load(Ordering::Relaxed),
                inactive_dropped: d.inactive_dropped.load(Ordering::Relaxed),
                too_large: d.too_large.load(Ordering::Relaxed),
                send_failed: d.send_failed.load(Ordering::Relaxed),
                send_wait_micros: d.send_wait_micros.load(Ordering::Relaxed),
            }
        });
        view
    }
}
impl Client {
    pub(super) fn download_observer(self: &Arc<Self>) -> crate::download::Observer {
        let client = Arc::downgrade(self);
        Arc::new(move |progress| {
            if let Some(client) = client.upgrade() {
                client.event(None, &progress.log_record());
            }
        })
    }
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
    pub fn buffer_usage(&self) -> usize {
        self.slots.view(None).buffer_used
    }
    pub fn flow_view(&self, id: u64) -> Option<FlowView> {
        self.flows
            .read()
            .expect("flows lock")
            .get(&id)
            .map(FlowRecord::snapshot)
    }
    /// Read the active connection outside the flow-table lock. The counters are
    /// connection-scoped and must not be presented as business packet counts.
    pub fn native_datagram_observation(
        &self,
        id: u64,
    ) -> Option<passgo_transport::NativeDatagramObservation> {
        let connection = {
            let flows = self.flows.read().expect("flows lock");
            flows.get(&id)?.download.as_ref()?.upgrade()?
        };
        connection.native_datagram_observation()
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
        self.event_context(flow_id, reason, None);
    }
    pub(super) fn event_context(
        &self,
        flow_id: Option<u64>,
        reason: &str,
        context: Option<LogContext>,
    ) {
        self.event_detail(flow_id, reason, context, reason, "");
    }
    pub(super) fn flow_event(&self, id: u64, reason: &str, context: LogContext) {
        let outcome = match reason {
            "OPENED" => "outcome=opened",
            "COMPLETED" => "outcome=completed",
            "CANCELLED" => "outcome=cancelled",
            _ => "outcome=forward-failed",
        };
        // Only promote routine lifecycle events for requests with a failed
        // preparation. Completion says nothing about individual UDP receipts.
        let process = if context.setup_failures != 0
            && matches!(reason, "OPENED" | "COMPLETED" | "CANCELLED")
        {
            "FLOW_AFTER_SETUP"
        } else {
            reason
        };
        self.event_detail(Some(id), reason, Some(context), process, outcome);
    }
    pub(super) fn event_detail(
        &self,
        flow_id: Option<u64>,
        reason: &str,
        context: Option<LogContext>,
        process: &str,
        detail: &str,
    ) {
        // Sample admission pressure before taking the event lock. Keep these
        // details in the process log, outside the bounded control event ring.
        let capacity = context
            .filter(|context| context.stage == "capacity")
            .map(|_| self.slots.view(None));
        let mut diagnostics = self.diagnostics.write().expect("diagnostics");
        diagnostics.next = diagnostics.next.saturating_add(1);
        let id = diagnostics.next;
        if diagnostics.events.len() == 64 {
            diagnostics.events.pop_front();
        }
        let mut event = passgo_control::EventView {
            id,
            flow_id,
            reason: reason.into(),
        };
        if (process != reason || event.log_level().is_some())
            && let Some(logger) = &diagnostics.logger
        {
            let mut logged = passgo_control::EventView {
                id,
                flow_id,
                reason: process.into(),
            };
            if let Some(context) = context {
                logged.reason.push(' ');
                logged.reason.push_str(&context.summary());
            }
            if !detail.is_empty() {
                logged.reason.push(' ');
                logged.reason.push_str(detail);
            }
            if let Some(capacity) = capacity {
                logged.reason.push_str(&format!(
                    " global_used={} global_limit={} buffer_used={} buffer_limit={} pending_used={} pending_limit={} opening={}",
                    capacity.global_used,
                    capacity.global_limit,
                    capacity.buffer_used,
                    capacity.buffer_limit,
                    capacity.pending_used,
                    capacity.pending_limit,
                    capacity.opening,
                ));
            }
            match logger.try_send(logged) {
                Err(tokio::sync::mpsc::error::TrySendError::Full(_)) => {
                    diagnostics.log_dropped = diagnostics.log_dropped.saturating_add(1);
                }
                Err(tokio::sync::mpsc::error::TrySendError::Closed(_)) => diagnostics.logger = None,
                Ok(()) => {}
            }
        }
        // Keep the compact event self-describing without copying socket or trace details.
        if matches!(reason, "EXPIRED" | "OPEN_EXPIRED")
            && let Some(context) = context
        {
            event.reason.push_str(" stage=");
            event.reason.push_str(context.stage);
        }
        diagnostics.events.push_back(event);
        drop(diagnostics);
        self.changed();
    }
    pub(super) fn opening_result<T>(&self, result: Result<T>, context: LogContext) -> Result<T> {
        if let Err(error) = &result {
            // A synthetic address without a reverse entry failed locally,
            // before routing or any resolver/target I/O. Keep the wire error
            // unchanged while distinguishing it from an upstream DNS failure.
            let reason = if context.stage == "restore-target"
                && matches!(error, Error::Protocol(Reject::Dns))
            {
                "FAKE_IP_MISSING".into()
            } else {
                code(error, false)
            };
            let short = format!("OPEN_{reason} {}", crate::diagnostics::facts(error));
            self.event_detail(None, &short, Some(context), &short, "outcome=open-failed");
        }
        result
    }
}
impl FlowGuard {
    pub(super) fn recovering(&mut self, link: &Link, error: &Error) {
        self._permit.detached();
        self.log_context.stage = "recovery";
        let mut context = self.log_context;
        context.protocol = Some(link.n.p);
        context.carrier = Some(link.stream.carrier);
        let reason = link
            .stream
            .connection_failure_reason()
            .map(str::to_owned)
            .unwrap_or_else(|| code(error, true));
        self.client.event_context(
            Some(self.id),
            &format!("ANCHOR_RECOVERY_{reason}"),
            Some(context),
        );
    }
    pub fn datagrams(&self, link: &Link) {
        if let Some(record) = self
            .client
            .flows
            .write()
            .expect("flows lock")
            .get_mut(&self.id)
        {
            let native = link.n.mode == passgo_protocol::Mode::NativeDgram;
            let peer = if native {
                link.stream.peer
            } else {
                link.stream.download_peer()
            };
            record.view.node_port = Some(link.stream.peer.port());
            record.view.download_port = Some(peer.port());
            record.view.download_carrier = format!(
                "{:?}",
                if native {
                    link.stream.carrier
                } else {
                    link.stream.download_carrier()
                }
            );
            record.view.download_family = if peer.is_ipv6() { "IPv6" } else { "IPv4" }.into();
            record.view.negotiated_window = Some(link.n.window);
            record.view.profile = link.n.session.profile().into();
            record.view.negotiated_payload =
                (link.n.kind == Kind::Udp).then_some(link.n.max_packet);
            // A QUIC connection can carry reliable UDP beside native requests.
            // Only the negotiated native path or TCP repair uses these records.
            record.datagrams = (link.stream.carrier == Carrier::H3 && (native || link.n.repair))
                .then(|| link.stream.datagram_counters.clone());
            record.download = link
                .stream
                .download_connection(link.n.mode == passgo_protocol::Mode::NativeDgram);
        }
    }
    pub fn finish<T>(&mut self, result: &Result<T>) {
        self.reason = Some(result.as_ref().map_or_else(
            |error| match error {
                Error::Io(_)
                | Error::Dial(_)
                | Error::Transport(passgo_transport::Error::Io(_)) => {
                    format!("{} {}", code(error, true), crate::diagnostics::facts(error))
                }
                _ => code(error, true),
            },
            |_| "COMPLETED".into(),
        ));
    }
    pub fn meter(&self, io: BoxIo) -> BoxIo {
        Box::new(Metered {
            io,
            flow: self.counters.clone(),
            total: self.client.traffic.clone(),
        })
    }
    pub fn reattached(&mut self, link: &Link) {
        self._permit.active();
        self.log_context.stage = "forward";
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
        let mut context = self.log_context;
        context.protocol = Some(link.n.p);
        context.carrier = Some(link.stream.carrier);
        context.stage = "recovery";
        self.client
            .event_context(Some(self.id), "ANCHOR_REATTACHED", Some(context));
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
    #[tokio::test]
    async fn rejected_and_failed_direct_opens_log_the_rule_and_stage_without_addresses() {
        for action in ["reject", "direct"] {
            let config = toml::from_str(&format!("listen=['127.0.0.1:0']\n[[nodes]]\nname='test'\nhost='127.0.0.1'\nport=443\nserver_name='localhost'\ntoken_env='TOKEN'\n[[rules]]\nname='private-rule'\naction='{action}'")).expect("config");
            let client = Client::with_credentials(config, Arc::new(|_| Some("11".repeat(32))))
                .expect("client");
            let mut log = client.subscribe_event_log();
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
                .await
                .expect("listen");
            let address = listener.local_addr().expect("address");
            drop(listener);
            let target = Target::new(address.ip().to_string(), address.port()).expect("target");
            assert!(client.open_tcp(target, FlowOptions::tcp()).await.is_err());
            let event = log.try_recv().expect("opening failure");
            assert!(event.reason.contains("kind=TCP"));
            assert!(event.reason.contains("rule=1"));
            assert!(event.reason.contains(if action == "reject" {
                "route=REJECT"
            } else {
                "route=DIRECT"
            }));
            assert!(event.reason.contains(if action == "reject" {
                "stage=routing"
            } else {
                "stage=direct-connect"
            }));
            assert!(!event.reason.contains(&address.to_string()));
            assert!(!event.reason.contains("private-rule"));
            let events = client.snapshot().events;
            assert!(!events.last().expect("diagnostic").reason.contains("kind="));
        }
    }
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
        let active = Some((1, 1));
        assert_eq!(meter.sample(at, [0, 0], active), None);
        assert_eq!(
            meter.sample(at + Duration::from_secs(2), [2000, 4000], active),
            Some([1000, 2000])
        );
        assert_eq!(
            meter.sample(at + Duration::from_millis(2100), [2000, 4000], active),
            Some([1000, 2000])
        );
        assert_eq!(
            meter.sample(at + Duration::from_secs(20), [2000, 4000], active),
            None
        );
        assert_eq!(
            meter.sample(at + Duration::from_secs(21), [2000, 4000], active),
            Some([0, 0])
        );
        assert_eq!(
            meter.sample(at + Duration::from_secs(21), [2000, 4000], None),
            None
        );
        assert_eq!(
            meter.sample(at + Duration::from_secs(22), [2000, 4000], active),
            None
        );
        let at = at + Duration::from_secs(23);
        assert_eq!(meter.sample(at, [2100, 4030], active), Some([100, 30]));
        assert_eq!(meter.sample(at, [1, 1], active), None);
        assert_eq!(
            meter.sample(at + Duration::from_secs(1), [2, 3], active),
            Some([1, 2])
        );
        assert_eq!(
            meter.sample(at + Duration::from_secs(2), [4, 5], Some((1, 2))),
            None
        );
        assert_eq!(
            meter.sample(at + Duration::from_secs(3), [9, 9], Some((2, 2))),
            None
        );
    }
}
