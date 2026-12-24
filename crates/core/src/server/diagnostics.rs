//! A single bounded process event sink; request failures never wait for logging I/O.
use super::*;
use std::sync::atomic::Ordering;
pub(super) struct RequestLog {
    trace: passgo_transport::TraceId,
    protocol: Protocol,
    carrier: passgo_transport::Carrier,
    kind: Kind,
    port: u16,
    device: Arc<str>,
    started: std::time::Instant,
}
impl RequestLog {
    pub(super) fn new(request: &Incoming, kind: Kind, port: u16, device: Arc<str>) -> Self {
        Self {
            trace: request.stream.trace,
            protocol: request.protocol,
            carrier: request.stream.carrier,
            kind,
            port,
            device,
            started: std::time::Instant::now(),
        }
    }
}
impl Server {
    pub fn subscribe_event_log(&self) -> mpsc::Receiver<passgo_control::EventView> {
        let (tx, rx) = mpsc::channel(64);
        *self.logger.lock().expect("server logger") = Some(tx);
        rx
    }
    pub fn take_event_log_dropped(&self) -> u64 {
        self.log_dropped.swap(0, Ordering::Relaxed)
    }
    pub(super) fn record_failure(&self, context: &RequestLog, stage: &str, error: &Error) {
        let capacity = self.slots.view(Some(&context.device));
        let mut hash = Sha256::new();
        hash.update(self.instance.as_bytes());
        hash.update(context.device.as_bytes());
        let tag = hash.finalize();
        let reason = format!(
            "{} side=server trace={} kind={} protocol={:?} carrier={:?} stage={} target_port={} device_tag={} elapsed_ms={} global_used={} global_limit={} buffer_used={} buffer_limit={} device_used={} device_limit={} pending_used={} pending_limit={} opening={} tcp={} udp={} detached={} {}",
            if stage == "forward" {
                session::reason(error).to_string()
            } else {
                format!("OPEN_{}", session::reason(error))
            },
            context.trace.text(),
            if context.kind == Kind::Tcp {
                "TCP"
            } else {
                "UDP"
            },
            context.protocol,
            context.carrier,
            stage,
            context.port,
            hex::encode(&tag[..8]),
            context.started.elapsed().as_millis(),
            capacity.global_used,
            capacity.global_limit,
            capacity.buffer_used,
            capacity.buffer_limit,
            capacity.device_used,
            capacity
                .device_limit
                .map_or_else(|| "shared".into(), |n| n.to_string()),
            capacity.pending_used,
            capacity.pending_limit,
            capacity.opening,
            capacity.tcp,
            capacity.udp,
            capacity.detached,
            crate::diagnostics::facts(error)
        );
        let event = passgo_control::EventView {
            id: self.log_sequence.fetch_add(1, Ordering::Relaxed),
            flow_id: None,
            reason,
        };
        if let Some(logger) = self.logger.lock().expect("server logger").as_ref()
            && logger.try_send(event).is_err()
        {
            self.log_dropped.fetch_add(1, Ordering::Relaxed);
        }
    }
}
