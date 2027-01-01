//! Strict deterministic CBOR subset and minimal QUIC varint framing.
use crate::{Error, MAX_COUNTER, MAX_RECORD, Protocol, Result, Target};
use bytes::{Buf, Bytes, BytesMut};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

#[derive(Clone, PartialEq, Eq)]
pub enum Value {
    U(u64),
    B(Bytes),
    T(String),
    A(Vec<Value>),
    Bool(bool),
    Null,
}
impl Value {
    pub fn u(&self) -> Result<u64> {
        if let Self::U(v) = self {
            Ok(*v)
        } else {
            Err(Error::Protocol)
        }
    }
    pub fn b(&self) -> Result<&Bytes> {
        if let Self::B(v) = self {
            Ok(v)
        } else {
            Err(Error::Protocol)
        }
    }
    pub fn t(&self) -> Result<&str> {
        if let Self::T(v) = self {
            Ok(v)
        } else {
            Err(Error::Protocol)
        }
    }
    pub fn a(&self) -> Result<&[Value]> {
        if let Self::A(v) = self {
            Ok(v)
        } else {
            Err(Error::Protocol)
        }
    }
    pub fn boolean(&self) -> Result<bool> {
        if let Self::Bool(v) = self {
            Ok(*v)
        } else {
            Err(Error::Protocol)
        }
    }
    pub fn opt_u(&self) -> Result<Option<u64>> {
        if matches!(self, Self::Null) {
            Ok(None)
        } else {
            self.u().map(Some)
        }
    }
}
impl From<u64> for Value {
    fn from(n: u64) -> Self {
        Self::U(n)
    }
}
impl From<&str> for Value {
    fn from(s: &str) -> Self {
        Self::T(s.into())
    }
}
impl From<Bytes> for Value {
    fn from(b: Bytes) -> Self {
        Self::B(b)
    }
}
impl From<bool> for Value {
    fn from(b: bool) -> Self {
        Self::Bool(b)
    }
}
pub fn list(strings: &[&str]) -> Value {
    Value::A(strings.iter().map(|s| Value::from(*s)).collect())
}
pub fn limits(max_dgram: usize, window: usize) -> Value {
    Value::A(vec![
        Value::U(MAX_RECORD as u64),
        Value::U(max_dgram as u64),
        Value::U(window as u64),
    ])
}
pub fn encode_target(t: &Target) -> Value {
    let (kind, host) = match t.host.parse::<IpAddr>() {
        Ok(IpAddr::V4(ip)) => (4, Value::B(Bytes::copy_from_slice(&ip.octets()))),
        Ok(IpAddr::V6(ip)) => (6, Value::B(Bytes::copy_from_slice(&ip.octets()))),
        Err(_) => (0, Value::T(t.host.clone())),
    };
    Value::A(vec![Value::U(kind), host, Value::U(t.port as u64)])
}
pub fn decode_target(v: &Value) -> Result<Target> {
    let a = v.a()?;
    if a.len() != 3 {
        return Err(Error::Protocol);
    }
    let host = match a[0].u()? {
        0 => a[1].t()?.to_owned(),
        4 => Ipv4Addr::from(<[u8; 4]>::try_from(a[1].b()?.as_ref()).map_err(|_| Error::Protocol)?)
            .to_string(),
        6 => Ipv6Addr::from(<[u8; 16]>::try_from(a[1].b()?.as_ref()).map_err(|_| Error::Protocol)?)
            .to_string(),
        _ => return Err(Error::Protocol),
    };
    Target::new(host, u16::try_from(a[2].u()?).map_err(|_| Error::Protocol)?)
}

#[derive(Clone)]
pub struct Frame {
    pub protocol: Protocol,
    pub op: crate::operation::Operation,
    pub fields: Vec<Value>,
}
/// A validated, immutable frame. Admission can use its exact size without
/// allocating a body or trusting a length supplied by the caller.
pub struct PreparedFrame<'a> {
    frame: &'a Frame,
    body_len: usize,
}
impl PreparedFrame<'_> {
    pub fn body_len(&self) -> usize {
        self.body_len
    }
    pub fn record_len(&self) -> Result<usize> {
        Ok(self.body_len + varint(self.body_len as u64)?.1)
    }
    pub fn record(self) -> Result<Bytes> {
        let (prefix, width) = varint(self.body_len as u64)?;
        self.encode_after(&prefix.to_be_bytes()[8 - width..])
    }
    /// Copy the body once, directly behind a bounded caller-owned prefix.
    /// Neither the prefix nor its width changes the body limit.
    pub fn encode_after(self, prefix: &[u8]) -> Result<Bytes> {
        if prefix.len() > 8 {
            return Err(Error::TooLarge);
        }
        let len = prefix.len() + self.body_len;
        let mut out = Vec::with_capacity(len);
        out.extend_from_slice(prefix);
        self.frame.write_body(&mut out)?;
        debug_assert_eq!(out.len(), len);
        Ok(out.into())
    }
}
// Syntax belongs to the wire layer; negotiated limits and state transitions do not.
enum Field {
    Uint,
    Bytes,
    Text,
    Array,
    Bool,
    OptionalUint,
}
impl Field {
    fn accepts(&self, value: &Value) -> bool {
        matches!(
            (self, value),
            (Self::Uint | Self::OptionalUint, Value::U(_))
                | (Self::Bytes, Value::B(_))
                | (Self::Text, Value::T(_))
                | (Self::Array, Value::A(_))
                | (Self::Bool, Value::Bool(_))
                | (Self::OptionalUint, Value::Null)
        )
    }
}
impl Frame {
    pub fn new(protocol: Protocol, op: &str, fields: Vec<Value>) -> Self {
        Self {
            protocol,
            op: op.into(),
            fields,
        }
    }
    pub fn get(&self, i: usize) -> Result<&Value> {
        self.fields.get(i).ok_or(Error::Protocol)
    }
    pub fn uint(&self, i: usize) -> Result<u64> {
        self.get(i)?.u()
    }
    pub fn data(&self, i: usize) -> Result<Bytes> {
        self.get(i)?.b().cloned()
    }
    pub fn text(&self, i: usize) -> Result<&str> {
        self.get(i)?.t()
    }
    pub fn failure(p: Protocol, e: Error) -> Self {
        Self::new(p, p.error_op(), vec![Value::T(e.to_string())])
    }
    pub fn validate(&self) -> Result<()> {
        use Field::{Array as A, Bool, Bytes as B, OptionalUint as O, Text as T, Uint as U};
        let (p, o) = (self.protocol, self.op.as_str());
        let fields: &[Field] = match (p, o) {
            (Protocol::Mosaic, "OPEN") => &[U, A, T, A, A, A, A],
            (Protocol::Mosaic, "OK") => &[U, T, T, A, A],
            (Protocol::Mosaic, "SOURCE") => &[U, U, U, U, B],
            (Protocol::Mosaic, "CODE") => &[U, U, A, B],
            (Protocol::Mosaic, "MAP" | "COMMIT" | "FIN" | "FIN_ACK") => &[U],
            (Protocol::Mosaic, "NEED") => &[U, U],
            (Protocol::Mosaic, "BYTES" | "FILL_BYTES" | "PACKET") => &[U, B],
            (Protocol::Mosaic, "CREDIT") => &[U, U, Bool],
            (Protocol::Mosaic, "CLOSE" | "RESET") => &[T],
            (Protocol::Weave, "OPEN") => &[U, A, T, A, A],
            (Protocol::Weave, "OK") => &[U, B, T, A],
            (Protocol::Weave, "BIND") => &[U, B, B],
            (Protocol::Weave, "BOUND") => &[U, B],
            (Protocol::Weave, "BYTES" | "PACKET") => &[U, B],
            (Protocol::Weave, "COMMIT" | "FIN" | "FIN_ACK") => &[U],
            (Protocol::Weave, "CREDIT") => &[U, U, Bool],
            (Protocol::Weave, "CLOSE" | "RESET") => &[T],
            (Protocol::Anchor, "CREDIT") => &[U, U, U, Bool],
            (Protocol::Quota | Protocol::Folio, "CREDIT") => &[U, U, Bool],
            (Protocol::Anchor, "OPEN") => &[U, A, T, A, A],
            (Protocol::Anchor, "OK") => &[U, B, U, T, A, U],
            (Protocol::Anchor, "ATTACH") => &[U, B, U, B, U, O, A],
            (Protocol::Anchor, "ATTACHED") => &[U, U, U, O, T],
            (Protocol::Anchor, "STATUS") => &[U, B],
            (Protocol::Anchor, "STATE") => &[U, U, T],
            (Protocol::Anchor, "BYTES" | "PACKET") => &[U, U, B],
            (Protocol::Anchor, "COMMIT") => &[U, U, Bool],
            (Protocol::Anchor, "FIN" | "FIN_ACK") => &[U, U],
            (Protocol::Anchor, "CLOSE" | "RESET") => &[U, T],
            (Protocol::Anchor, "ERROR") => &[T],
            (Protocol::Quota, "OFFER") => &[U, A, T, A, A, A],
            (Protocol::Quota, "ACCEPT") => &[U, T, A, A, U, U],
            (Protocol::Quota, "REJECT") => &[T],
            (Protocol::Quota, "GRANT") => &[U],
            (Protocol::Folio, "OPEN") => &[U, A, T, A, A, A],
            (Protocol::Folio, "OK") => &[U, T, T, A],
            (Protocol::Folio, "SYMBOL") => &[U, U, U, U, B],
            (Protocol::Folio, "SEAL") => &[U, U, A, T],
            (Protocol::Folio, "PARITY") => &[U, U, A, B],
            (Protocol::Folio, "NEED") => &[U, U],
            (Protocol::Folio, "FILL") => &[U, U, B],
            (Protocol::Folio, "DONE" | "COMMIT") => &[U],
            (Protocol::Quota | Protocol::Folio, "BYTES" | "PACKET") => &[U, B],
            (Protocol::Quota | Protocol::Folio, "FIN" | "FIN_ACK") => &[U],
            (Protocol::Quota | Protocol::Folio, "CLOSE" | "RESET") => &[T],
            _ => return Err(Error::Protocol),
        };
        if self.fields.len() != fields.len()
            || fields
                .iter()
                .zip(&self.fields)
                .any(|(kind, value)| !kind.accepts(value))
        {
            return Err(Error::Protocol);
        }
        Ok(())
    }
    pub fn encode(&self) -> Result<Bytes> {
        self.prepare()?.encode_after(&[])
    }
    pub fn record(&self) -> Result<Bytes> {
        self.prepare()?.record()
    }
    pub fn prepare(&self) -> Result<PreparedFrame<'_>> {
        self.validate()?;
        let mut len = BodySize(0);
        self.write_body(&mut len)?;
        Ok(PreparedFrame {
            frame: self,
            body_len: len.0,
        })
    }
    fn write_body(&self, out: &mut impl CborSink) -> Result<()> {
        head(4, (self.fields.len() + 1) as u64, out)?;
        let prefix = self.protocol.prefix().as_bytes();
        head(3, (prefix.len() + 1 + self.op.len()) as u64, out)?;
        out.append_bytes(prefix)?;
        out.append_bytes(b"_")?;
        out.append_bytes(self.op.as_bytes())?;
        for value in &self.fields {
            encode_value(value, out, 1)?;
        }
        Ok(())
    }
    pub fn decode(b: &[u8]) -> Result<Self> {
        if b.len() > MAX_RECORD {
            return Err(Error::TooLarge);
        }
        let mut at = 0;
        let v = decode_value(b, &mut at, 0)?;
        if at != b.len() {
            return Err(Error::Protocol);
        }
        let mut a = if let Value::A(a) = v {
            a
        } else {
            return Err(Error::Protocol);
        };
        if a.is_empty() {
            return Err(Error::Protocol);
        }
        let Value::T(mut op) = a.remove(0) else {
            return Err(Error::Protocol);
        };
        let protocol = match op.as_bytes() {
            [b'A', b'_', ..] => Protocol::Anchor,
            [b'B', b'_', ..] => Protocol::Quota,
            [b'C', b'_', ..] => Protocol::Folio,
            [b'D', b'_', ..] => Protocol::Weave,
            [b'E', b'_', ..] => Protocol::Mosaic,
            _ => return Err(Error::Protocol),
        };
        op.drain(..2);
        let f = Self {
            protocol,
            op: op.into(),
            fields: a,
        };
        f.validate()?;
        Ok(f)
    }
}
// Both passes use exactly the same CBOR widths and validation rules. The
// size limit excludes the reliable prefix, even for a full MAX_RECORD body.
trait CborSink {
    fn append_bytes(&mut self, bytes: &[u8]) -> Result<()>;
}
struct BodySize(usize);
impl CborSink for BodySize {
    fn append_bytes(&mut self, bytes: &[u8]) -> Result<()> {
        if bytes.len() > MAX_RECORD - self.0 {
            return Err(Error::TooLarge);
        }
        self.0 += bytes.len();
        Ok(())
    }
}
impl CborSink for Vec<u8> {
    fn append_bytes(&mut self, bytes: &[u8]) -> Result<()> {
        self.extend_from_slice(bytes);
        Ok(())
    }
}
fn head(major: u8, n: u64, out: &mut impl CborSink) -> Result<()> {
    let m = major << 5;
    let (additional, width) = match n {
        0..=23 => return out.append_bytes(&[m | n as u8]),
        24..=255 => return out.append_bytes(&[m | 24, n as u8]),
        256..=65535 => (25, 2),
        65536..=0xffff_ffff => (26, 4),
        _ => (27, 8),
    };
    out.append_bytes(&[m | additional])?;
    out.append_bytes(&n.to_be_bytes()[8 - width..])
}
fn encode_value(v: &Value, o: &mut impl CborSink, depth: usize) -> Result<()> {
    if depth > 8 {
        return Err(Error::TooLarge);
    }
    match v {
        Value::U(n) => {
            if *n > MAX_COUNTER {
                return Err(Error::Protocol);
            }
            head(0, *n, o)
        }
        Value::B(b) => {
            head(2, b.len() as u64, o)?;
            o.append_bytes(b)
        }
        Value::T(s) => {
            if s.len() > 1024 {
                return Err(Error::TooLarge);
            }
            head(3, s.len() as u64, o)?;
            o.append_bytes(s.as_bytes())
        }
        Value::A(a) => {
            if a.len() > 32 {
                return Err(Error::TooLarge);
            }
            head(4, a.len() as u64, o)?;
            for v in a {
                encode_value(v, o, depth + 1)?
            }
            Ok(())
        }
        Value::Bool(b) => o.append_bytes(&[if *b { 0xf5 } else { 0xf4 }]),
        Value::Null => o.append_bytes(&[0xf6]),
    }
}
fn take<'a>(b: &'a [u8], at: &mut usize, n: usize) -> Result<&'a [u8]> {
    let end = at.checked_add(n).ok_or(Error::TooLarge)?;
    let s = b.get(*at..end).ok_or(Error::Protocol)?;
    *at = end;
    Ok(s)
}
fn decode_value(b: &[u8], at: &mut usize, depth: usize) -> Result<Value> {
    if depth > 8 {
        return Err(Error::TooLarge);
    }
    let h = take(b, at, 1)?[0];
    let major = h >> 5;
    let ai = h & 31;
    if major == 7 {
        return match ai {
            20 => Ok(Value::Bool(false)),
            21 => Ok(Value::Bool(true)),
            22 => Ok(Value::Null),
            _ => Err(Error::Protocol),
        };
    }
    let n = match ai {
        0..=23 => ai as u64,
        24..=27 => {
            let size = 1usize << (ai - 24);
            let raw = take(b, at, size)?;
            let n = raw.iter().fold(0u64, |a, x| (a << 8) | *x as u64);
            let min = match size {
                1 => 24,
                2 => 256,
                4 => 65536,
                _ => 1u64 << 32,
            };
            if n < min {
                return Err(Error::Protocol);
            }
            n
        }
        _ => return Err(Error::Protocol),
    };
    if n > MAX_COUNTER {
        return Err(Error::TooLarge);
    }
    match major {
        0 => Ok(Value::U(n)),
        2 => {
            if n > MAX_RECORD as u64 {
                return Err(Error::TooLarge);
            }
            Ok(Value::B(Bytes::copy_from_slice(take(b, at, n as usize)?)))
        }
        3 => {
            if n > 1024 {
                return Err(Error::TooLarge);
            }
            Ok(Value::T(
                std::str::from_utf8(take(b, at, n as usize)?)
                    .map_err(|_| Error::Protocol)?
                    .to_owned(),
            ))
        }
        4 => {
            if n > 32 {
                return Err(Error::TooLarge);
            }
            let mut a = Vec::with_capacity(n as usize);
            for _ in 0..n {
                a.push(decode_value(b, at, depth + 1)?)
            }
            Ok(Value::A(a))
        }
        _ => Err(Error::Protocol),
    }
}
fn varint(n: u64) -> Result<(u64, usize)> {
    match n {
        0..=63 => Ok((n, 1)),
        64..=16383 => Ok((n | 0x4000, 2)),
        16384..=1073741823 => Ok((n | 0x80000000, 4)),
        _ if n <= MAX_COUNTER => Ok((n | 0xc000000000000000, 8)),
        _ => Err(Error::TooLarge),
    }
}
pub fn put_varint(n: u64, o: &mut Vec<u8>) -> Result<()> {
    let (bits, width) = varint(n)?;
    o.extend_from_slice(&bits.to_be_bytes()[8 - width..]);
    Ok(())
}
pub fn get_varint(b: &[u8]) -> Result<Option<(u64, usize)>> {
    let Some(first) = b.first() else {
        return Ok(None);
    };
    let len = 1usize << (first >> 6);
    if b.len() < len {
        return Ok(None);
    }
    let n = b[1..len]
        .iter()
        .fold((first & 63) as u64, |a, x| (a << 8) | *x as u64);
    let min = match len {
        1 => 0,
        2 => 64,
        4 => 16384,
        _ => 1073741824,
    };
    if n < min {
        return Err(Error::Protocol);
    }
    Ok(Some((n, len)))
}
#[derive(Default)]
pub struct Decoder {
    buffer: BytesMut,
    initial_limit: Option<usize>,
}
impl Decoder {
    pub fn opening() -> Self {
        Self {
            buffer: BytesMut::new(),
            initial_limit: Some(crate::MAX_OPEN),
        }
    }
    pub fn push(&mut self, b: &[u8]) -> Result<()> {
        if self.buffer.len() + b.len() > 2 * MAX_RECORD + 16 {
            return Err(Error::TooLarge);
        }
        self.buffer.extend_from_slice(b);
        Ok(())
    }
    pub fn next_frame(&mut self) -> Result<Option<Frame>> {
        let Some((n, prefix)) = get_varint(&self.buffer)? else {
            return Ok(None);
        };
        if n == 0 || n > self.initial_limit.unwrap_or(MAX_RECORD) as u64 {
            return Err(Error::TooLarge);
        }
        let n = n as usize;
        if self.buffer.len() < prefix + n {
            return Ok(None);
        }
        self.buffer.advance(prefix);
        let b = self.buffer.split_to(n);
        self.initial_limit = None;
        Frame::decode(&b).map(Some)
    }
    pub fn finish(&self) -> Result<()> {
        if self.buffer.is_empty() {
            Ok(())
        } else {
            Err(Error::Protocol)
        }
    }
}
