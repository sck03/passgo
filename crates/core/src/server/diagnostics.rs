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
    pub(super) reset: Option<passgo_adapters::session::close::ResetReport>,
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
            reset: None,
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
        let mut reason = format!(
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
        if let Some(reset) = &context.reset {
            let outcome = match &reset.result {
                Ok(()) => "peer-eof",
                Err(Error::Transport(passgo_transport::Error::Timeout)) => "timeout",
                Err(Error::Transport(passgo_transport::Error::Closed)) => "transport-closed",
                Err(_) => "failed",
            };
            let submitted = reset
                .submitted
                .map_or_else(|| "none".into(), |d| d.as_millis().to_string());
            reason.push_str(&format!(
                " reset_submit_ms={submitted} reset_total_ms={} reset_result={outcome}",
                reset.elapsed.as_millis()
            ));
        }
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
