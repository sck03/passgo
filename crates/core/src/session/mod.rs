pub(crate) use passgo_adapters::session::close;
#[cfg(any(feature = "client", test))]
pub(crate) mod tcp;
#[cfg(test)]
mod tests;
#[cfg(any(feature = "client", test))]
pub(crate) mod udp;
use crate::Result;
#[cfg(any(feature = "client", test))]
use passgo_protocol::quota::Class;
use passgo_protocol::{wire::Frame, *};
use passgo_transport::Stream;

#[cfg(any(feature = "client", test))]
pub(crate) use passgo_protocol::session::{NATIVE_PACKET, STREAM_PACKET, native_payload};

#[derive(Clone)]
#[cfg(any(feature = "client", test))]
pub struct Options {
    pub window_bytes: usize,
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
    fn constrain_repair_modes(&mut self) -> Result<()> {
        if self.kind == Kind::Udp && self.require_repair {
            self.modes.retain(|mode| *mode == Mode::NativeDgram);
        }
        if self.modes.is_empty() {
            return Err(passgo_protocol::Error::ModeUnavailable.into());
        }
        Ok(())
    }

    pub(crate) fn bind_protocol(&mut self, p: Protocol, native_limit: usize) -> Result<usize> {
        if !p.descriptor().fragmented_udp() {
            return self.bind_path(native_limit);
        }
        if native_limit < 1024 {
            if self.require_repair {
                return Err(passgo_protocol::Error::ModeUnavailable.into());
            }
            self.repair = false;
            self.modes.retain(|mode| *mode != Mode::NativeDgram);
        }
        self.constrain_repair_modes()?;
        Ok(if self.kind == Kind::Tcp {
            0
        } else {
            STREAM_PACKET
        })
    }
    fn offer(&self) -> passgo_protocol::session::Offer {
        passgo_protocol::session::Offer {
            kind: self.kind,
            modes: self.modes.clone(),
            repair: self.repair,
            require_repair: self.require_repair,
            queue_ms: self.queue_ms,
            class: self.class,
            min_packet: self.min_packet,
            window_bytes: self.window_bytes,
        }
    }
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
        self.constrain_repair_modes()?;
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
        // The caller and the route can impose independent requirements.
        // Conflicts are knowable before credentials, allocation and CONNECT.
        if self.kind == Kind::Udp && self.require_repair && !self.modes.contains(&Mode::NativeDgram)
        {
            return Err(passgo_protocol::Error::ModeUnavailable.into());
        }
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
            || self.require_resume && (self.require_repair || self.queue_ms != 0)
        {
            return Err(passgo_protocol::Error::Protocol.into());
        }
        Ok(())
    }
    pub(crate) fn allows(&self, protocol: Protocol) -> bool {
        let capability = protocol.descriptor();
        (!self.require_repair || capability.repair)
            && (!self.require_resume || capability.resume)
            && (self.queue_ms == 0 || capability.bounded_age)
    }
    pub fn tcp() -> Self {
        Self {
            window_bytes: WINDOW,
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
            window_bytes: WINDOW,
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
pub(crate) use passgo_runtime::{Link, Negotiated, reason, send_control};
#[cfg(any(feature = "client", test))]
pub(crate) fn open_frame(
    p: Protocol,
    target: &Target,
    options: &Options,
    packet_limit: usize,
) -> Frame {
    passgo_protocol::session::open_frame(p, target, &options.offer(), packet_limit)
}
pub(crate) fn negotiate(frame: &Frame, stream: &Stream) -> Result<(Target, Negotiated)> {
    let (target, session) = passgo_protocol::session::negotiate(frame, stream.native_limit())?;
    Ok((target, session.into()))
}
pub(crate) fn ok_frame(n: &Negotiated) -> Result<Frame> {
    Ok(passgo_protocol::session::ok_frame(&n.session)?)
}
#[cfg(any(feature = "client", test))]
pub(crate) fn read_ok(f: &Frame, p: Protocol, options: &Options) -> Result<Negotiated> {
    Ok(passgo_protocol::session::read_ok(f, p, &options.offer())?.into())
}
