//! Request links and negotiated protocol state supplied to runtime adapters.
use crate::{
    Error, Result,
    budget::{Budget, Traffic},
};
use passgo_protocol::quota::Class;
#[cfg(any(feature = "client", test))]
use passgo_protocol::session::{STREAM_PACKET, native_payload};
use passgo_protocol::{
    wire::{Frame, PreparedFrame, Value as V},
    *,
};
use passgo_transport::Stream;
use std::sync::Arc;
#[derive(Clone)]
pub struct Negotiated {
    pub session: passgo_protocol::session::Session,
    pub budget_owner: Arc<str>,
}
impl From<passgo_protocol::session::Session> for Negotiated {
    fn from(session: passgo_protocol::session::Session) -> Self {
        Self {
            session,
            budget_owner: crate::budget::local_owner(),
        }
    }
}
impl std::ops::Deref for Negotiated {
    type Target = passgo_protocol::session::Session;
    fn deref(&self) -> &Self::Target {
        &self.session
    }
}
impl std::ops::DerefMut for Negotiated {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.session
    }
}
impl Negotiated {
    /// The peer can tighten our offer, but cannot grant nonexistent carrier space.
    #[cfg(any(feature = "client", test))]
    pub fn validate_path(&self, native_limit: usize, offered: usize) -> Result<()> {
        let payload = if self.p.descriptor().fragmented_udp() && self.repair {
            if native_limit >= 1024 {
                STREAM_PACKET
            } else {
                0
            }
        } else {
            native_payload(native_limit)
        };
        if (self.mode == Mode::NativeDgram || self.repair) && payload == 0
            || self.repair && self.kind == Kind::Udp && self.mode != Mode::NativeDgram
        {
            return Err(Error::Protocol(passgo_protocol::Error::ModeUnavailable));
        }
        if self.max_packet > offered || self.mode == Mode::NativeDgram && self.max_packet > payload
        {
            return Err(passgo_protocol::Error::TooLarge.into());
        }
        Ok(())
    }
}
pub struct Link {
    pub stream: Stream,
    pub n: Negotiated,
    pub budget: Arc<Budget>,
    pub network_generation: u64,
    pub budget_wait_micros: std::sync::atomic::AtomicU64,
}
/// Opening and lease-control records use the same exit budget as live streams.
pub async fn send_control(
    stream: &Stream,
    budget: &Budget,
    owner: Arc<str>,
    frame: &Frame,
) -> Result<()> {
    let record = frame.record()?;
    budget
        .acquire_for(record.len(), owner, Traffic::Control)
        .await;
    let size = record.len();
    let _wait = budget.wait_for_transport();
    stream.send_encoded(record).await?;
    budget.submitted(&frame.op, size);
    Ok(())
}
impl Link {
    pub fn local_budget_wait(&self) -> u64 {
        self.budget_wait_micros
            .load(std::sync::atomic::Ordering::Relaxed)
    }
    fn waited(&self, at: tokio::time::Instant) {
        self.budget_wait_micros.fetch_add(
            at.elapsed().as_micros().min(u64::MAX as u128) as u64,
            std::sync::atomic::Ordering::Relaxed,
        );
    }
    pub fn traffic(&self, f: &Frame) -> Traffic {
        if matches!(
            f.op.category(),
            passgo_protocol::Category::Control | passgo_protocol::Category::Recovery
        ) {
            return Traffic::Control;
        }
        match self.n.contract.class {
            Class::Bulk => Traffic::Bulk,
            Class::Normal => Traffic::Normal,
            Class::Interactive => Traffic::Interactive,
        }
    }
    pub async fn charge_record(&self, f: &Frame) -> Result<bytes::Bytes> {
        let record = f.record()?;
        if record.len() > self.n.max_record {
            return Err(passgo_protocol::Error::TooLarge.into());
        }
        let budget_started = tokio::time::Instant::now();
        self.budget
            .acquire_for(record.len(), self.n.budget_owner.clone(), self.traffic(f))
            .await;
        self.waited(budget_started);
        Ok(record)
    }
    pub async fn send(&self, f: &Frame) -> Result<()> {
        let record = self.charge_record(f).await?;
        let size = record.len();
        let started = std::time::Instant::now();
        {
            let _wait = self.budget.wait_for_transport();
            self.stream.send_encoded(record).await?;
        }
        self.budget.submitted(&f.op, size);
        if !matches!(self.traffic(f), Traffic::Control) {
            self.budget
                .observe_path(self.network_generation, started.elapsed(), || {
                    self.stream.path_sample()
                });
        }
        Ok(())
    }
    pub async fn native(&self, f: &Frame) -> Result<()> {
        let body = self.charge_native(f).await?;
        self.submit_native(f, body, None).await.map(|_| ())
    }
    pub async fn charge_native<'a>(&self, f: &'a Frame) -> Result<PreparedFrame<'a>> {
        let body = f.prepare()?;
        let budget_started = tokio::time::Instant::now();
        self.budget
            .acquire_for(
                body.body_len() + 8,
                self.n.budget_owner.clone(),
                self.traffic(f),
            )
            .await;
        self.waited(budget_started);
        Ok(body)
    }
    pub async fn submit_native(
        &self,
        f: &Frame,
        body: PreparedFrame<'_>,
        deadline: Option<tokio::time::Instant>,
    ) -> Result<bool> {
        let size = body.body_len() + 8;
        let _wait = self.budget.wait_for_transport();
        let sent = self.stream.send_datagram(body, deadline).await?;
        if sent {
            self.budget.submitted(&f.op, size);
        }
        Ok(sent)
    }
    pub async fn parity(&self, f: &Frame) {
        // Redundancy is optional. Under contention, keep budget and transport
        // capacity for original data and reliable TCP repairs.
        let end = tokio::time::Instant::now() + std::time::Duration::from_millis(2);
        let sent = async {
            let body = self.charge_native(f).await?;
            self.submit_native(f, body, Some(end)).await
        };
        if !matches!(tokio::time::timeout_at(end, sent).await, Ok(Ok(true))) {
            self.budget.optional_unconfirmed();
        }
    }
    pub async fn packet(&self, f: &Frame, at: std::time::Instant) -> Result<()> {
        self.packet_status(f, at).await.map(|_| ())
    }
    pub async fn packet_status(&self, f: &Frame, at: std::time::Instant) -> Result<bool> {
        let deadline = if self.n.queue_ms == 0 {
            None
        } else {
            at.checked_add(std::time::Duration::from_millis(self.n.queue_ms))
                .map(tokio::time::Instant::from_std)
        };
        let native = self.n.mode == Mode::NativeDgram;
        let body = f.prepare()?;
        let size = if native {
            body.body_len() + 8
        } else {
            body.record_len()?
        };
        if !native && size > self.n.max_record {
            return Err(passgo_protocol::Error::TooLarge.into());
        }
        let charge = self
            .budget
            .acquire_for(size, self.n.budget_owner.clone(), self.traffic(f));
        if let Some(deadline) = deadline {
            if tokio::time::Instant::now() >= deadline
                || tokio::time::timeout_at(deadline, charge).await.is_err()
                // A ready budget future may win the same poll as its timeout.
                || tokio::time::Instant::now() >= deadline
            {
                self.budget.expired_udp();
                return Ok(false);
            }
        } else {
            charge.await;
        }
        let sent = if native {
            self.submit_native(f, body, deadline).await?
        } else {
            let record = body.record()?;
            let _wait = self.budget.wait_for_transport();
            let sent = self.stream.send_expiring(record, deadline).await?;
            if sent {
                self.budget.submitted(&f.op, size);
            }
            sent
        };
        if !sent {
            self.budget.expired_udp();
        }
        Ok(sent)
    }
    pub fn frame(&self, op: &str, fields: Vec<V>) -> Frame {
        Frame::new(self.n.p, op, fields)
    }
    pub fn bound(&self, op: &str, fields: Vec<V>) -> Frame {
        self.n.session.bound(op, fields)
    }
    pub fn fields<'a>(&self, f: &'a Frame) -> Result<&'a [V]> {
        self.n.fields(f)
    }
}
impl Negotiated {
    pub fn fields<'a>(&self, frame: &'a Frame) -> Result<&'a [V]> {
        Ok(self.session.fields(frame)?)
    }
}

pub fn reason(error: &Error) -> passgo_protocol::Error {
    match error {
        Error::Transport(passgo_transport::Error::Timeout) => passgo_protocol::Error::Timeout,
        Error::Protocol(e) => *e,
        Error::Transport(passgo_transport::Error::Wire(e)) => *e,
        Error::Io(e) if e.kind() == std::io::ErrorKind::PermissionDenied => {
            passgo_protocol::Error::Denied
        }
        Error::Cancelled => passgo_protocol::Error::Expired,
        _ => passgo_protocol::Error::Dial,
    }
}
