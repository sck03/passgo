use serde::{Deserialize, Serialize};
use std::net::{IpAddr, SocketAddr};

pub const MAX_COUNTER: u64 = (1 << 62) - 1;
pub const MAX_RECORD: usize = 65_536;
pub const MAX_OPEN: usize = 4096;
pub const DATA_CHUNK: usize = 16_384;
pub const WINDOW: usize = 65_536;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Protocol {
    Anchor,
    Quota,
    Folio,
    Weave,
    Mosaic,
}
impl Protocol {
    pub const ALL: [Self; crate::registry::DESCRIPTORS.len()] = {
        let mut protocols = [Self::Anchor; crate::registry::DESCRIPTORS.len()];
        let mut index = 0;
        while index < protocols.len() {
            protocols[index] = crate::registry::DESCRIPTORS[index].id;
            index += 1;
        }
        protocols
    };
    pub fn prefix(self) -> &'static str {
        self.descriptor().prefix
    }
    pub fn http(self) -> &'static str {
        self.descriptor().http
    }
    pub fn from_http(s: &str) -> Option<Self> {
        crate::registry::DESCRIPTORS
            .iter()
            .find(|d| d.http == s)
            .map(|d| d.id)
    }
    pub fn open_op(self) -> &'static str {
        if self == Self::Quota { "OFFER" } else { "OPEN" }
    }
    pub fn ok_op(self) -> &'static str {
        if self == Self::Quota { "ACCEPT" } else { "OK" }
    }
    pub fn error_op(self) -> &'static str {
        match self {
            Self::Anchor => "ERROR",
            Self::Quota => "REJECT",
            Self::Folio => "RESET",
            Self::Weave => "RESET",
            Self::Mosaic => "RESET",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    Tcp,
    Udp,
}
impl Kind {
    pub fn text(self) -> &'static str {
        match self {
            Self::Tcp => "tcp",
            Self::Udp => "udp",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Mode {
    Stream,
    StreamDgram,
    NativeDgram,
}
impl Mode {
    pub fn text(self) -> &'static str {
        match self {
            Self::Stream => "stream",
            Self::StreamDgram => "stream-dgram",
            Self::NativeDgram => "native-dgram",
        }
    }
    pub fn parse(s: &str) -> Result<Self> {
        match s {
            "stream" => Ok(Self::Stream),
            "stream-dgram" => Ok(Self::StreamDgram),
            "native-dgram" => Ok(Self::NativeDgram),
            _ => Err(Error::Protocol),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum Error {
    #[error("AUTH")]
    Auth,
    #[error("VERSION")]
    Version,
    #[error("CAPABILITY")]
    Capability,
    #[error("DENIED")]
    Denied,
    #[error("DNS")]
    Dns,
    #[error("DIAL")]
    Dial,
    #[error("MODE_UNAVAILABLE")]
    ModeUnavailable,
    #[error("TOO_LARGE")]
    TooLarge,
    #[error("LIMIT")]
    Limit,
    #[error("DEVICE_LIMIT")]
    DeviceLimit,
    #[error("GLOBAL_LIMIT")]
    GlobalLimit,
    #[error("QUEUE_LIMIT")]
    QueueLimit,
    #[error("QUEUE_TIMEOUT")]
    QueueTimeout,
    #[error("EXPIRED")]
    Expired,
    #[error("STALE_EPOCH")]
    StaleEpoch,
    #[error("OFFSET")]
    Offset,
    #[error("TIMEOUT")]
    Timeout,
    #[error("PROTOCOL")]
    Protocol,
}
pub type Result<T> = std::result::Result<T, Error>;
impl Error {
    pub fn parse(s: &str) -> Self {
        match s {
            "AUTH" => Self::Auth,
            "VERSION" => Self::Version,
            "CAPABILITY" => Self::Capability,
            "DENIED" => Self::Denied,
            "DNS" => Self::Dns,
            "DIAL" => Self::Dial,
            "MODE_UNAVAILABLE" => Self::ModeUnavailable,
            "TOO_LARGE" => Self::TooLarge,
            "LIMIT" => Self::Limit,
            "DEVICE_LIMIT" => Self::DeviceLimit,
            "GLOBAL_LIMIT" => Self::GlobalLimit,
            "QUEUE_LIMIT" => Self::QueueLimit,
            "QUEUE_TIMEOUT" => Self::QueueTimeout,
            "EXPIRED" => Self::Expired,
            "STALE_EPOCH" => Self::StaleEpoch,
            "OFFSET" => Self::Offset,
            "TIMEOUT" => Self::Timeout,
            _ => Self::Protocol,
        }
    }
}

#[derive(Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Target {
    pub host: String,
    pub port: u16,
}
impl Target {
    pub fn new(host: impl Into<String>, port: u16) -> Result<Self> {
        let host = host.into();
        if port == 0 {
            return Err(Error::Protocol);
        }
        let host = if let Ok(ip) = host.parse::<IpAddr>() {
            normalize_ip(ip).to_string()
        } else {
            let domain = host.trim_end_matches('.').to_ascii_lowercase();
            if domain.is_empty()
                || domain.len() > 253
                || !domain.is_ascii()
                || domain.split('.').any(|l| {
                    l.is_empty()
                        || l.len() > 63
                        || l.starts_with('-')
                        || l.ends_with('-')
                        || !l.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
                })
            {
                return Err(Error::Protocol);
            }
            domain
        };
        Ok(Self { host, port })
    }
    pub fn socket(&self) -> Option<SocketAddr> {
        self.host
            .parse()
            .ok()
            .map(|ip| SocketAddr::new(ip, self.port))
    }
}
pub fn normalize_ip(ip: IpAddr) -> IpAddr {
    match ip {
        IpAddr::V6(v) => v.to_ipv4_mapped().map(IpAddr::V4).unwrap_or(IpAddr::V6(v)),
        other => other,
    }
}
pub fn checked_add(a: u64, b: usize) -> Result<u64> {
    a.checked_add(b as u64)
        .filter(|x| *x <= MAX_COUNTER)
        .ok_or(Error::Offset)
}
