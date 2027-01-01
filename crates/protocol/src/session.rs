//! Pure handshake contracts shared by every runtime adapter.
use crate::{
    quota::{Class, Contract},
    wire::{self, Frame, Value as V},
    *,
};
#[derive(Clone)]
pub struct Offer {
    pub kind: Kind,
    pub modes: Vec<Mode>,
    pub repair: bool,
    pub require_repair: bool,
    pub queue_ms: u64,
    pub class: Class,
    pub min_packet: usize,
    pub window_bytes: usize,
}
impl Offer {
    pub fn tcp() -> Self {
        Self {
            kind: Kind::Tcp,
            modes: vec![Mode::Stream],
            repair: false,
            require_repair: false,
            queue_ms: 0,
            class: Class::Normal,
            min_packet: 0,
            window_bytes: WINDOW,
        }
    }
    pub fn udp(native: bool) -> Self {
        Self {
            kind: Kind::Udp,
            modes: if native {
                vec![Mode::NativeDgram]
            } else {
                vec![Mode::NativeDgram, Mode::StreamDgram]
            },
            repair: false,
            require_repair: false,
            queue_ms: 0,
            class: Class::Normal,
            min_packet: 0,
            window_bytes: WINDOW,
        }
    }
    pub fn bind_path(&mut self, native_limit: usize) -> Result<usize> {
        let payload = native_payload(native_limit);
        if payload == 0 || self.kind == Kind::Udp && payload < self.min_packet {
            if self.require_repair {
                return Err(Error::ModeUnavailable);
            }
            self.repair = false;
            self.modes.retain(|mode| *mode != Mode::NativeDgram);
        }
        if self.kind == Kind::Udp && self.require_repair {
            self.modes.retain(|mode| *mode == Mode::NativeDgram);
        }
        if self.modes.is_empty() {
            return Err(Error::ModeUnavailable);
        }
        Ok(if self.kind == Kind::Tcp {
            0
        } else if self.modes.contains(&Mode::NativeDgram) {
            payload
        } else {
            STREAM_PACKET
        })
    }
}
#[derive(Clone)]
pub struct Session {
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
}
impl Session {
    /// Native datagrams stay on the primary H3 request in both directions.
    pub fn split_download(&self) -> bool {
        self.p.descriptor().directional() && self.mode != Mode::NativeDgram
    }
    pub fn profile(&self) -> &'static str {
        match self.p {
            Protocol::Mosaic => {
                if self.repair {
                    "sliding-code"
                } else {
                    "plain"
                }
            }
            Protocol::Folio => {
                if self.repair {
                    "page-repair"
                } else {
                    "plain"
                }
            }
            Protocol::Weave => {
                if self.split_download() {
                    "split-download"
                } else {
                    "native-primary"
                }
            }
            _ => "",
        }
    }
    pub fn bound(&self, op: &str, mut fields: Vec<V>) -> Frame {
        if self.p == Protocol::Anchor {
            fields.insert(0, V::U(self.epoch));
        }
        Frame::new(self.p, op, fields)
    }
    pub fn fields<'a>(&self, frame: &'a Frame) -> Result<&'a [V]> {
        if frame.protocol != self.p {
            return Err(Error::Protocol);
        }
        if self.p == Protocol::Anchor {
            if frame.uint(0)? != self.epoch {
                return Err(Error::StaleEpoch);
            }
            Ok(&frame.fields[1..])
        } else {
            Ok(&frame.fields)
        }
    }
}
pub const STREAM_PACKET: usize = 16000;
pub const NATIVE_PACKET: usize = STREAM_PACKET;
pub fn native_payload(limit: usize) -> usize {
    if limit > 256 {
        (limit - 160).min(NATIVE_PACKET)
    } else {
        0
    }
}
pub fn open_frame(p: Protocol, target: &Target, options: &Offer, packet_limit: usize) -> Frame {
    let mut fields = vec![
        V::U(WIRE_VERSION),
        wire::encode_target(target),
        V::from(options.kind.text()),
        V::A(options.modes.iter().map(|m| V::from(m.text())).collect()),
    ];
    match p {
        Protocol::Mosaic => {
            fields.push(if options.require_repair {
                wire::list(&["sliding-code"])
            } else {
                wire::list(&["sliding-code", "plain"])
            });
            fields.push(
                Contract::new(options.class, options.queue_ms, options.window_bytes).encode(),
            );
        }
        Protocol::Anchor | Protocol::Weave => {}
        Protocol::Quota => fields
            .push(Contract::new(options.class, options.queue_ms, options.window_bytes).encode()),
        Protocol::Folio => fields.push(if options.require_repair {
            wire::list(&["page-repair"])
        } else if options.repair {
            wire::list(&["page-repair", "plain"])
        } else {
            wire::list(&["plain"])
        }),
    }
    fields.push(wire::limits(packet_limit, options.window_bytes));
    Frame::new(p, p.open_op(), fields)
}
pub fn negotiate(frame: &Frame, native_limit: usize) -> Result<(Target, Session)> {
    let p = frame.protocol;
    if frame.op != p.open_op() {
        return Err(crate::Error::Protocol);
    }
    if frame.uint(0)? != WIRE_VERSION {
        return Err(crate::Error::Version);
    }
    if frame.encode()?.len() > MAX_OPEN {
        return Err(crate::Error::TooLarge);
    }
    let target = wire::decode_target(frame.get(1)?)?;
    let kind = match frame.text(2)? {
        "tcp" => Kind::Tcp,
        "udp" => Kind::Udp,
        _ => return Err(crate::Error::Protocol),
    };
    let mut allowed = Vec::new();
    for v in frame.get(3)?.a()? {
        let mode = Mode::parse(v.t()?)?;
        if (kind == Kind::Tcp) != (mode == Mode::Stream) || allowed.contains(&mode) {
            return Err(crate::Error::Protocol);
        }
        allowed.push(mode)
    }
    let mode = allowed
        .iter()
        .copied()
        .find(|m| {
            *m != Mode::NativeDgram || native_limit > if p == Protocol::Mosaic { 1023 } else { 256 }
        })
        .ok_or(crate::Error::ModeUnavailable)?;
    let limits = frame.fields.last().ok_or(crate::Error::Protocol)?.a()?;
    if limits.len() != 3 || limits[0].u()? < 4096 || limits[0].u()? > MAX_RECORD as u64 {
        return Err(crate::Error::Protocol);
    }
    let max_record = limits[0].u()? as usize;
    let mut window = usize::try_from(limits[2].u()?).map_err(|_| crate::Error::Limit)?;
    if window < 4096 {
        return Err(crate::Error::Limit);
    }
    let mut max_packet = if kind == Kind::Tcp {
        if limits[1].u()? != 0 {
            return Err(crate::Error::Protocol);
        }
        0
    } else {
        let cap = if mode == Mode::NativeDgram {
            if p == Protocol::Mosaic {
                STREAM_PACKET
            } else {
                native_payload(native_limit)
            }
        } else {
            STREAM_PACKET.min(max_record.saturating_sub(128))
        };
        let n = limits[1].u()?.min(cap as u64) as usize;
        if n == 0 {
            return Err(crate::Error::TooLarge);
        }
        n
    };
    let mut repair = false;
    let mut queue_ms = 0;
    let mut contract = Contract::new(Class::Normal, 0, window);
    if matches!(p, Protocol::Quota | Protocol::Mosaic) {
        contract = Contract::decode(frame.get(if p == Protocol::Quota { 4 } else { 5 })?, kind)?
            .tighten(window);
        window = window.min(contract.bytes[0]).min(contract.bytes[1]);
        queue_ms = contract.age_ms[1];
    }
    max_packet = max_packet.min(window);
    if matches!(p, Protocol::Folio | Protocol::Mosaic) {
        let profiles = frame.get(4)?.a()?;
        let mut selected = None;
        for value in profiles {
            match value.t()? {
                "plain" => {
                    if selected.is_none() {
                        selected = Some(false)
                    }
                }
                "page-repair" if p == Protocol::Folio => {
                    if selected.is_none()
                        && native_limit > 256
                        && (kind == Kind::Tcp || mode == Mode::NativeDgram)
                    {
                        selected = Some(true)
                    }
                }
                "sliding-code" if p == Protocol::Mosaic => {
                    if selected.is_none()
                        && native_limit >= 1024
                        && (kind == Kind::Tcp || mode == Mode::NativeDgram)
                    {
                        selected = Some(true);
                    }
                }
                _ => return Err(crate::Error::Protocol),
            }
        }
        repair = selected.ok_or(crate::Error::ModeUnavailable)?;
        if p.descriptor().fragmented_udp() && mode == Mode::NativeDgram && !repair {
            max_packet = max_packet.min(native_payload(native_limit));
        }
    }
    Ok((
        target,
        Session {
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
            tx_grant: if kind == Kind::Tcp {
                window.min(WINDOW) as u64
            } else {
                0
            },
            rx_grant: if kind == Kind::Tcp {
                window.min(WINDOW) as u64
            } else {
                0
            },
            max_record,
        },
    ))
}
pub fn ok_frame(n: &Session) -> Result<Frame> {
    let limits = || {
        V::A(vec![
            V::U(n.max_record as u64),
            V::U(n.max_packet as u64),
            V::U(n.window as u64),
        ])
    };
    let mut fields = vec![V::U(WIRE_VERSION)];
    match n.p {
        Protocol::Mosaic => {
            fields.push(V::from(n.mode.text()));
            fields.push(V::from(if n.repair { "sliding-code" } else { "plain" }));
            fields.push(limits());
            fields.push(n.contract.encode());
        }
        Protocol::Weave => {
            fields.push(V::B(n.lease.ok_or(Error::Protocol)?.to_vec().into()));
            fields.push(V::from(n.mode.text()));
            fields.push(limits());
        }
        Protocol::Anchor => {
            fields.push(V::B(bytes::Bytes::copy_from_slice(
                &n.lease.ok_or(Error::Protocol)?,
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
    Ok(Frame::new(n.p, n.p.ok_op(), fields))
}

pub fn read_ok(f: &Frame, p: Protocol, options: &Offer) -> Result<Session> {
    if f.protocol != p {
        return Err(crate::Error::Protocol);
    }
    if f.op == p.error_op() {
        return Err(crate::Error::parse(f.text(0)?));
    }
    if f.op != p.ok_op() || f.uint(0)? != WIRE_VERSION {
        return Err(crate::Error::Protocol);
    }
    let (mi, li) = if p == Protocol::Weave {
        (2, 3)
    } else if p == Protocol::Anchor {
        (3, 4)
    } else {
        (1, 3)
    };
    let mode = Mode::parse(f.text(mi)?)?;
    if !options.modes.contains(&mode) {
        return Err(crate::Error::ModeUnavailable);
    }
    let lim = f.get(li)?.a()?;
    if lim.len() != 3
        || lim[0].u()? < 4096
        || lim[0].u()? > MAX_RECORD as u64
        || lim[2].u()? < 4096
        || lim[2].u()? > options.window_bytes as u64
    {
        return Err(crate::Error::Protocol);
    }
    let window = lim[2].u()? as usize;
    let max_packet = usize::try_from(lim[1].u()?).map_err(|_| crate::Error::TooLarge)?;
    if max_packet < options.min_packet
        || max_packet > STREAM_PACKET
        || max_packet > window
        || (options.kind == Kind::Tcp && max_packet != 0)
        || (options.kind == Kind::Udp && max_packet == 0)
        || (mode == Mode::StreamDgram && max_packet > lim[0].u()?.saturating_sub(128) as usize)
    {
        return Err(crate::Error::TooLarge);
    }
    let mut lease = None;
    let mut epoch = 1;
    let mut repair = false;
    let mut queue_ms = 0;
    let mut contract = Contract::new(options.class, 0, window);
    let mut tx_grant = window.min(WINDOW) as u64;
    let mut rx_grant = window.min(WINDOW) as u64;
    match p {
        Protocol::Mosaic => {
            repair = match f.text(2)? {
                "plain" => false,
                "sliding-code" => true,
                _ => return Err(crate::Error::Protocol),
            };
            if options.require_repair && !repair {
                return Err(crate::Error::ModeUnavailable);
            }
            contract = Contract::decode(f.get(4)?, options.kind)?;
            contract.validate_accept(
                Contract::new(options.class, options.queue_ms, options.window_bytes),
                window,
            )?;
            queue_ms = contract.age_ms[0];
        }
        Protocol::Weave => {
            lease = Some(
                f.data(1)?
                    .as_ref()
                    .try_into()
                    .map_err(|_| crate::Error::Protocol)?,
            );
        }
        Protocol::Anchor => {
            lease = Some(
                f.data(1)?
                    .as_ref()
                    .try_into()
                    .map_err(|_| crate::Error::Protocol)?,
            );
            epoch = f.uint(2)?;
            if epoch != 1 || f.uint(5)? > 15_000 {
                return Err(crate::Error::Protocol);
            }
        }
        Protocol::Quota => {
            contract = Contract::decode(f.get(2)?, options.kind)?;
            contract.validate_accept(
                Contract::new(options.class, options.queue_ms, options.window_bytes),
                window,
            )?;
            queue_ms = contract.age_ms[0];
            tx_grant = f.uint(4)?;
            rx_grant = f.uint(5)?;
            if [tx_grant, rx_grant].iter().any(|g| match options.kind {
                Kind::Tcp => *g == 0 || *g > window as u64,
                Kind::Udp => *g != 0,
            }) {
                return Err(crate::Error::Protocol);
            }
        }
        Protocol::Folio => {
            repair = match f.text(2)? {
                "plain" => false,
                "page-repair" => true,
                _ => return Err(crate::Error::Protocol),
            };
            if options.require_repair && !repair
                || repair && !options.repair && !options.require_repair
            {
                return Err(crate::Error::ModeUnavailable);
            }
        }
    }
    Ok(Session {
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
    })
}

#[cfg(test)]
mod response_tests {
    use super::*;
    #[test]
    fn missing_session_handles_are_errors_and_allocated_handles_round_trip() {
        let target = Target::new("127.0.0.1", 443).expect("target");
        let offer = Offer::tcp();
        for protocol in [Protocol::Anchor, Protocol::Weave] {
            let open = open_frame(protocol, &target, &offer, 0);
            let (_, mut session) = negotiate(&open, 0).expect("reliable negotiation");
            assert!(matches!(ok_frame(&session), Err(Error::Protocol)));
            session.lease = Some([7; 32]);
            let frame = ok_frame(&session).expect("allocated handle");
            assert_eq!(
                read_ok(&frame, protocol, &offer).expect("response").lease,
                Some([7; 32])
            );
        }
    }
}
