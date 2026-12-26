pub(crate) mod close;
pub(crate) mod tcp;
#[cfg(test)]
pub(crate) mod test_support;
#[cfg(test)]
mod tests;
pub(crate) mod udp;
use crate::{
    Error, Result,
    budget::{Budget, Traffic},
};
use passgo_protocol::{
    quota::{Class, Contract},
    wire::{self, Frame, PreparedFrame, Value as V},
    *,
};
use passgo_transport::Stream;
use std::sync::Arc;

pub(crate) const NATIVE_PACKET: usize = 1000;
pub(crate) const STREAM_PACKET: usize = 16_000;

// Reserve space for the largest supported wire envelope on an H3 request datagram.
pub(crate) fn native_payload(limit: usize) -> usize {
    if limit > 256 {
        (limit - 160).min(NATIVE_PACKET)
    } else {
        0
    }
}

#[derive(Clone)]
#[cfg(any(feature = "client", test))]
pub struct Options {
    pub kind: Kind,
    pub modes: Vec<Mode>,
    pub repair: bool,
    pub require_repair: bool,
    pub require_resume: bool,
    pub queue_ms: u64,
    pub class: Class,
    /// Local admission requirement; never permits retry after a business OPEN.
    pub min_packet: usize,
    /// Local-only facts. Missing identity stays unknown; never serialized on the wire.
    pub metadata: crate::route::FlowMetadata,
    pub(crate) proxy_only: bool,
}
#[cfg(any(feature = "client", test))]
impl Options {
    /// Narrow the wire offer to the selected request, before revealing the target.
    pub(crate) fn bind_path(&mut self, native_limit: usize) -> Result<usize> {
        let payload = native_payload(native_limit);
        if payload == 0 || self.kind == Kind::Udp && payload < self.min_packet {
            if self.require_repair {
                return Err(passgo_protocol::Error::ModeUnavailable.into());
            }
            self.repair = false;
            self.modes.retain(|mode| *mode != Mode::NativeDgram);
        }
        if self.kind == Kind::Udp && self.require_repair {
            self.modes.retain(|mode| *mode == Mode::NativeDgram);
        }
        if self.modes.is_empty() {
            return Err(passgo_protocol::Error::ModeUnavailable.into());
        }
        Ok(if self.kind == Kind::Tcp {
            0
        } else if self.modes.contains(&Mode::NativeDgram) {
            payload
        } else {
            STREAM_PACKET
        })
    }
    pub(crate) fn validate(&self) -> Result<()> {
        self.metadata.validate()?;
        if self.modes.is_empty()
            || self.modes.len() > 2
            || self.modes.iter().enumerate().any(|(i, mode)| {
                (self.kind == Kind::Tcp) != (*mode == Mode::Stream)
                    || self.modes[..i].contains(mode)
            })
            || self.queue_ms > 10_000
            || self.min_packet > STREAM_PACKET
            || self.kind == Kind::Tcp && self.min_packet != 0
            || self.kind == Kind::Tcp && self.queue_ms != 0
            || (self.repair || self.require_repair) && self.queue_ms != 0
            || self.require_resume && (self.require_repair || self.queue_ms != 0)
        {
            return Err(passgo_protocol::Error::Protocol.into());
        }
        Ok(())
    }
    pub(crate) fn allows(&self, protocol: Protocol) -> bool {
        (!self.require_repair || protocol == Protocol::Folio)
            && (!self.require_resume || protocol == Protocol::Anchor)
            && (self.queue_ms == 0 || protocol == Protocol::Quota)
    }
    pub fn tcp() -> Self {
        Self {
            kind: Kind::Tcp,
            modes: vec![Mode::Stream],
            repair: false,
            require_repair: false,
            require_resume: false,
            queue_ms: 0,
            class: Class::Normal,
            min_packet: 0,
            metadata: Default::default(),
            proxy_only: false,
        }
    }
    pub fn udp(native_only: bool) -> Self {
        Self {
            kind: Kind::Udp,
            modes: if native_only {
                vec![Mode::NativeDgram]
            } else {
                vec![Mode::NativeDgram, Mode::StreamDgram]
            },
            repair: false,
            require_repair: false,
            require_resume: false,
            queue_ms: 0,
            class: Class::Normal,
            min_packet: 0,
            metadata: Default::default(),
            proxy_only: false,
        }
    }
    /// A measurement can narrow an allowed route, never override a route or a denial.
    pub fn require_proxy(mut self) -> Self {
        self.proxy_only = true;
        self
    }
    pub fn metadata(mut self, metadata: crate::route::FlowMetadata) -> Self {
        self.metadata = metadata;
        self
    }
    pub fn packet_size(mut self, size: usize) -> Self {
        self.min_packet = size;
        self
    }
}
#[derive(Clone)]
pub(crate) struct Negotiated {
    pub p: Protocol,
    pub kind: Kind,
    pub mode: Mode,
    pub repair: bool,
    pub window: usize,
    pub max_packet: usize,
    pub epoch: u64,
    pub lease: Option<[u8; 32]>,
    pub queue_ms: u64,
    pub allowed: Vec<Mode>,
    pub contract: Contract,
    pub tx_grant: u64,
    pub rx_grant: u64,
    pub max_record: usize,
    pub budget_owner: Arc<str>,
}
impl Negotiated {
    /// The peer can tighten our offer, but cannot grant nonexistent carrier space.
    #[cfg(any(feature = "client", test))]
    pub fn validate_path(&self, native_limit: usize, offered: usize) -> Result<()> {
        let payload = native_payload(native_limit);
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
pub(crate) struct Link {
    pub stream: Stream,
    pub n: Negotiated,
    pub budget: Arc<Budget>,
    pub budget_wait_micros: std::sync::atomic::AtomicU64,
}
/// Opening and lease-control records use the same exit budget as live streams.
pub(crate) async fn send_control(
    stream: &Stream,
    budget: &Budget,
    owner: Arc<str>,
    frame: &Frame,
) -> Result<()> {
    let record = frame.record()?;
    budget
        .acquire_for(record.len(), owner, Traffic::Control)
        .await;
    budget.submitted(&frame.op, record.len());
    Ok(stream.send_encoded(record).await?)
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
    fn traffic(&self, f: &Frame) -> Traffic {
        if !["BYTES", "PACKET", "SYMBOL", "PARITY", "FILL"].contains(&f.op.as_str()) {
            return Traffic::Control;
        }
        match self.n.contract.class {
            Class::Bulk => Traffic::Bulk,
            Class::Normal => Traffic::Normal,
            Class::Interactive => Traffic::Interactive,
        }
    }
    async fn charge_record(&self, f: &Frame) -> Result<bytes::Bytes> {
        let record = f.record()?;
        if record.len() > self.n.max_record {
            return Err(passgo_protocol::Error::TooLarge.into());
        }
        let budget_started = tokio::time::Instant::now();
        self.budget
            .acquire_for(record.len(), self.n.budget_owner.clone(), self.traffic(f))
            .await;
        self.waited(budget_started);
        self.budget.submitted(&f.op, record.len());
        Ok(record)
    }
    pub async fn send(&self, f: &Frame) -> Result<()> {
        let record = self.charge_record(f).await?;
        let started = std::time::Instant::now();
        let result = {
            let _wait = self.budget.wait_for_transport();
            self.stream.send_encoded(record).await
        };
        if result.is_ok() && !matches!(self.traffic(f), Traffic::Control) {
            self.budget.observe_transport(started.elapsed());
        }
        Ok(result?)
    }
    pub async fn native(&self, f: &Frame) -> Result<()> {
        let body = self.charge_native(f).await?;
        self.submit_native(f, body).await
    }
    async fn charge_native<'a>(&self, f: &'a Frame) -> Result<PreparedFrame<'a>> {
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
    async fn submit_native(&self, f: &Frame, body: PreparedFrame<'_>) -> Result<()> {
        self.budget.submitted(&f.op, body.body_len() + 8);
        Ok(self.stream.send_datagram(body).await?)
    }
    pub async fn parity(&self, f: &Frame) {
        // Redundancy is optional. Under contention, keep budget and transport
        // capacity for original data and reliable TCP repairs.
        if !matches!(
            tokio::time::timeout(std::time::Duration::from_millis(2), self.native(f)).await,
            Ok(Ok(()))
        ) {
            self.budget.optional_unconfirmed();
        }
    }
    pub async fn packet(&self, f: &Frame, at: std::time::Instant) -> Result<()> {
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
                return Ok(());
            }
        } else {
            charge.await;
        }
        if !native {
            let record = body.record()?;
            self.budget.submitted(&f.op, size);
            return Ok(self.stream.send_expiring(record, deadline).await?);
        }
        let send = self.submit_native(f, body);
        if let Some(deadline) = deadline {
            match tokio::time::timeout_at(deadline, send).await {
                Ok(result) => result,
                Err(_) => {
                    self.budget.optional_unconfirmed();
                    Ok(())
                }
            }
        } else {
            send.await
        }
    }
    pub fn frame(&self, op: &str, fields: Vec<V>) -> Frame {
        Frame::new(self.n.p, op, fields)
    }
    pub fn bound(&self, op: &str, mut fields: Vec<V>) -> Frame {
        if self.n.p == Protocol::Anchor {
            fields.insert(0, V::U(self.n.epoch))
        }
        self.frame(op, fields)
    }
    pub fn fields<'a>(&self, f: &'a Frame) -> Result<&'a [V]> {
        self.n.fields(f)
    }
}
impl Negotiated {
    fn fields<'a>(&self, f: &'a Frame) -> Result<&'a [V]> {
        if f.protocol != self.p {
            return Err(passgo_protocol::Error::Protocol.into());
        }
        if self.p == Protocol::Anchor {
            if f.uint(0)? != self.epoch {
                return Err(passgo_protocol::Error::StaleEpoch.into());
            }
            Ok(&f.fields[1..])
        } else {
            Ok(&f.fields)
        }
    }
}
#[cfg(any(feature = "client", test))]
pub(crate) fn open_frame(
    p: Protocol,
    target: &Target,
    options: &Options,
    packet_limit: usize,
) -> Frame {
    let mut fields = vec![
        V::U(1),
        wire::encode_target(target),
        V::from(options.kind.text()),
        V::A(options.modes.iter().map(|m| V::from(m.text())).collect()),
    ];
    match p {
        Protocol::Anchor => {}
        Protocol::Quota => {
            fields.push(Contract::new(options.class, options.queue_ms, WINDOW).encode())
        }
        Protocol::Folio => fields.push(if options.require_repair {
            wire::list(&["page-repair"])
        } else if options.repair {
            wire::list(&["page-repair", "plain"])
        } else {
            wire::list(&["plain"])
        }),
    }
    fields.push(wire::limits(packet_limit, WINDOW));
    Frame::new(p, p.open_op(), fields)
}
pub(crate) fn negotiate(frame: &Frame, stream: &Stream) -> Result<(Target, Negotiated)> {
    let p = frame.protocol;
    if frame.op != p.open_op() {
        return Err(passgo_protocol::Error::Protocol.into());
    }
    if frame.uint(0)? != 1 {
        return Err(passgo_protocol::Error::Version.into());
    }
    if frame.encode()?.len() > MAX_OPEN {
        return Err(passgo_protocol::Error::TooLarge.into());
    }
    let target = wire::decode_target(frame.get(1)?)?;
    let kind = match frame.text(2)? {
        "tcp" => Kind::Tcp,
        "udp" => Kind::Udp,
        _ => return Err(passgo_protocol::Error::Protocol.into()),
    };
    let mut allowed = Vec::new();
    for v in frame.get(3)?.a()? {
        let mode = Mode::parse(v.t()?)?;
        if (kind == Kind::Tcp) != (mode == Mode::Stream) || allowed.contains(&mode) {
            return Err(passgo_protocol::Error::Protocol.into());
        }
        allowed.push(mode)
    }
    let mode = allowed
        .iter()
        .copied()
        .find(|m| *m != Mode::NativeDgram || stream.native_limit() > 256)
        .ok_or(passgo_protocol::Error::ModeUnavailable)?;
    let limits = frame
        .fields
        .last()
        .ok_or(passgo_protocol::Error::Protocol)?
        .a()?;
    if limits.len() != 3 || limits[0].u()? < 4096 || limits[0].u()? > MAX_RECORD as u64 {
        return Err(passgo_protocol::Error::Protocol.into());
    }
    let max_record = limits[0].u()? as usize;
    let mut window = limits[2].u()?.min(WINDOW as u64) as usize;
    if window < 4096 {
        return Err(passgo_protocol::Error::Limit.into());
    }
    let mut max_packet = if kind == Kind::Tcp {
        if limits[1].u()? != 0 {
            return Err(passgo_protocol::Error::Protocol.into());
        }
        0
    } else {
        let cap = if mode == Mode::NativeDgram {
            native_payload(stream.native_limit())
        } else {
            STREAM_PACKET.min(max_record.saturating_sub(128))
        };
        let n = limits[1].u()?.min(cap as u64) as usize;
        if n == 0 {
            return Err(passgo_protocol::Error::TooLarge.into());
        }
        n
    };
    let mut repair = false;
    let mut queue_ms = 0;
    let mut contract = Contract::new(Class::Normal, 0, window);
    if p == Protocol::Quota {
        contract = Contract::decode(frame.get(4)?, kind)?.tighten(window);
        window = window.min(contract.bytes[0]).min(contract.bytes[1]);
        queue_ms = contract.age_ms[1];
    }
    max_packet = max_packet.min(window);
    if p == Protocol::Folio {
        let profiles = frame.get(4)?.a()?;
        let mut selected = None;
        for value in profiles {
            match value.t()? {
                "plain" => {
                    if selected.is_none() {
                        selected = Some(false)
                    }
                }
                "page-repair" => {
                    if selected.is_none()
                        && stream.native_limit() > 256
                        && (kind == Kind::Tcp || mode == Mode::NativeDgram)
                    {
                        selected = Some(true)
                    }
                }
                _ => return Err(passgo_protocol::Error::Protocol.into()),
            }
        }
        repair = selected.ok_or(passgo_protocol::Error::ModeUnavailable)?;
    }
    Ok((
        target,
        Negotiated {
            p,
            kind,
            mode,
            repair,
            window,
            max_packet,
            epoch: 1,
            lease: None,
            queue_ms,
            allowed,
            contract,
            tx_grant: if kind == Kind::Tcp { window as u64 } else { 0 },
            rx_grant: if kind == Kind::Tcp { window as u64 } else { 0 },
            max_record,
            budget_owner: crate::budget::local_owner(),
        },
    ))
}
pub(crate) fn ok_frame(n: &Negotiated) -> Frame {
    let limits = || {
        V::A(vec![
            V::U(n.max_record as u64),
            V::U(n.max_packet as u64),
            V::U(n.window as u64),
        ])
    };
    let mut fields = vec![V::U(1)];
    match n.p {
        Protocol::Anchor => {
            fields.push(V::B(bytes::Bytes::copy_from_slice(
                &n.lease.expect("lease allocated"),
            )));
            fields.push(V::U(n.epoch));
            fields.push(V::from(n.mode.text()));
            fields.push(limits());
            fields.push(V::U(15_000));
        }
        Protocol::Quota => {
            fields.push(V::from(n.mode.text()));
            fields.push(n.contract.encode());
            fields.push(limits());
            fields.push(V::U(n.rx_grant));
            fields.push(V::U(n.tx_grant));
        }
        Protocol::Folio => {
            fields.push(V::from(n.mode.text()));
            fields.push(V::from(if n.repair { "page-repair" } else { "plain" }));
            fields.push(limits());
        }
    }
    Frame::new(n.p, n.p.ok_op(), fields)
}
#[cfg(any(feature = "client", test))]
pub(crate) fn read_ok(f: &Frame, p: Protocol, options: &Options) -> Result<Negotiated> {
    if f.protocol != p {
        return Err(passgo_protocol::Error::Protocol.into());
    }
    if f.op == p.error_op() {
        return Err(passgo_protocol::Error::parse(f.text(0)?).into());
    }
    if f.op != p.ok_op() || f.uint(0)? != 1 {
        return Err(passgo_protocol::Error::Protocol.into());
    }
    let (mi, li) = if p == Protocol::Anchor {
        (3, 4)
    } else {
        (1, 3)
    };
    let mode = Mode::parse(f.text(mi)?)?;
    if !options.modes.contains(&mode) {
        return Err(passgo_protocol::Error::ModeUnavailable.into());
    }
    let lim = f.get(li)?.a()?;
    if lim.len() != 3
        || lim[0].u()? < 4096
        || lim[0].u()? > MAX_RECORD as u64
        || lim[2].u()? < 4096
        || lim[2].u()? > WINDOW as u64
    {
        return Err(passgo_protocol::Error::Protocol.into());
    }
    let window = lim[2].u()? as usize;
    let max_packet = usize::try_from(lim[1].u()?).map_err(|_| passgo_protocol::Error::TooLarge)?;
    if max_packet < options.min_packet
        || max_packet > STREAM_PACKET
        || max_packet > window
        || (options.kind == Kind::Tcp && max_packet != 0)
        || (options.kind == Kind::Udp && max_packet == 0)
        || (mode == Mode::StreamDgram && max_packet > lim[0].u()?.saturating_sub(128) as usize)
    {
        return Err(passgo_protocol::Error::TooLarge.into());
    }
    let mut lease = None;
    let mut epoch = 1;
    let mut repair = false;
    let mut queue_ms = 0;
    let mut contract = Contract::new(options.class, 0, window);
    let mut tx_grant = window as u64;
    let mut rx_grant = window as u64;
    match p {
        Protocol::Anchor => {
            lease = Some(
                f.data(1)?
                    .as_ref()
                    .try_into()
                    .map_err(|_| passgo_protocol::Error::Protocol)?,
            );
            epoch = f.uint(2)?;
            if epoch != 1 || f.uint(5)? > 15_000 {
                return Err(passgo_protocol::Error::Protocol.into());
            }
        }
        Protocol::Quota => {
            contract = Contract::decode(f.get(2)?, options.kind)?;
            contract.validate_accept(
                Contract::new(options.class, options.queue_ms, WINDOW),
                window,
            )?;
            queue_ms = contract.age_ms[0];
            tx_grant = f.uint(4)?;
            rx_grant = f.uint(5)?;
            if [tx_grant, rx_grant].iter().any(|g| match options.kind {
                Kind::Tcp => *g == 0 || *g > window as u64,
                Kind::Udp => *g != 0,
            }) {
                return Err(passgo_protocol::Error::Protocol.into());
            }
        }
        Protocol::Folio => {
            repair = match f.text(2)? {
                "plain" => false,
                "page-repair" => true,
                _ => return Err(passgo_protocol::Error::Protocol.into()),
            };
            if options.require_repair && !repair
                || repair && !options.repair && !options.require_repair
            {
                return Err(passgo_protocol::Error::ModeUnavailable.into());
            }
        }
    }
    Ok(Negotiated {
        p,
        kind: options.kind,
        mode,
        repair,
        window,
        max_packet,
        epoch,
        lease,
        queue_ms,
        allowed: options.modes.clone(),
        contract,
        tx_grant,
        rx_grant,
        max_record: lim[0].u()? as usize,
        budget_owner: crate::budget::local_owner(),
    })
}
pub(crate) fn reason(error: &Error) -> passgo_protocol::Error {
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
