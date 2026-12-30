//! Systematic, overlapping coding windows. Originals never wait for a group.
//! TCP uses reliable ranges for unresolved holes; UDP never requests replay.
use crate::{
    Error, Kind, Protocol, Result, checked_add,
    wire::{Frame, Value as V},
};
use bytes::Bytes;
use std::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    time::{Duration, Instant},
};

const SOURCES: usize = 16;
const KNOWN: usize = 64;
const META_COST: usize = 128;
pub fn payload_limit(native: usize) -> usize {
    native
        .saturating_sub(512)
        .min(crate::session::STREAM_PACKET)
}

#[derive(Clone, PartialEq, Eq)]
struct Meta {
    message: u64,
    offset: usize,
    total: usize,
    length: usize,
}
impl Meta {
    fn assembly_cost(&self) -> usize {
        self.total + (self.total.div_ceil(512) + 1) * META_COST
    }
    fn value(&self) -> V {
        V::A(vec![
            V::U(self.message),
            V::U(self.offset as u64),
            V::U(self.total as u64),
            V::U(self.length as u64),
        ])
    }
    fn decode(value: &V) -> Result<Self> {
        let fields = value.a()?;
        if fields.len() != 4 {
            return Err(Error::Protocol);
        }
        Ok(Self {
            message: fields[0].u()?,
            offset: usize::try_from(fields[1].u()?).map_err(|_| Error::TooLarge)?,
            total: usize::try_from(fields[2].u()?).map_err(|_| Error::TooLarge)?,
            length: usize::try_from(fields[3].u()?).map_err(|_| Error::TooLarge)?,
        })
    }
}
#[derive(Clone)]
struct Source {
    id: u64,
    meta: Meta,
    data: Bytes,
}
impl Source {
    fn frame(&self) -> Frame {
        Frame::new(
            Protocol::Mosaic,
            "SOURCE",
            vec![
                V::U(self.id),
                V::U(self.meta.message),
                V::U(self.meta.offset as u64),
                V::U(self.meta.total as u64),
                V::B(self.data.clone()),
            ],
        )
    }
    fn decode(frame: &Frame) -> Result<Self> {
        let data = frame.data(4)?;
        Ok(Self {
            id: frame.uint(0)?,
            meta: Meta {
                message: frame.uint(1)?,
                offset: usize::try_from(frame.uint(2)?).map_err(|_| Error::TooLarge)?,
                total: usize::try_from(frame.uint(3)?).map_err(|_| Error::TooLarge)?,
                length: data.len(),
            },
            data,
        })
    }
}

pub struct Encoder {
    next: u64,
    recent: VecDeque<Source>,
    since_code: usize,
    interval: usize,
    paused: bool,
}
impl Default for Encoder {
    fn default() -> Self {
        Self {
            next: 0,
            recent: VecDeque::new(),
            since_code: 0,
            interval: 8,
            paused: false,
        }
    }
}
impl Encoder {
    pub fn source(
        &mut self,
        message: u64,
        offset: usize,
        total: usize,
        data: Bytes,
    ) -> Result<Frame> {
        let source = Source {
            id: self.next,
            meta: Meta {
                message,
                offset,
                total,
                length: data.len(),
            },
            data,
        };
        self.next = checked_add(self.next, 1)?;
        let frame = source.frame();
        self.recent.push_back(source);
        if self.recent.len() > SOURCES {
            self.recent.pop_front();
        }
        self.since_code += 1;
        Ok(frame)
    }
    pub fn clear(&mut self) {
        self.recent.clear();
        self.since_code = 0;
    }
    pub fn observe(&mut self, sample: crate::folio::PathSample) {
        self.paused = sample.min_rtt != Duration::ZERO
            && sample.rtt > sample.min_rtt.saturating_mul(5) / 4
            && sample.rtt.saturating_sub(sample.min_rtt) >= Duration::from_millis(5);
        if sample.sent_packets >= 64 {
            self.interval = if sample.lost_packets.saturating_mul(100) > sample.sent_packets {
                4
            } else {
                16
            };
        }
    }
    pub fn codes(&mut self) -> Vec<Frame> {
        if self.paused || self.recent.len() < 2 || self.since_code < self.interval {
            return Vec::new();
        }
        self.since_code = 0;
        let length = self
            .recent
            .iter()
            .map(|source| source.data.len())
            .max()
            .unwrap_or(0);
        if length == 0 {
            return Vec::new();
        }
        let mut rows = [vec![0u8; length], vec![0u8; length]];
        for (index, source) in self.recent.iter().enumerate() {
            for (at, &byte) in source.data.iter().enumerate() {
                rows[0][at] ^= byte;
                rows[1][at] ^= multiply(byte, (index + 1) as u8);
            }
        }
        let start = self.recent.front().expect("nonempty coding window").id;
        let metadata: Vec<V> = self
            .recent
            .iter()
            .map(|source| source.meta.value())
            .collect();
        rows.into_iter()
            .enumerate()
            .map(|(row, bytes)| {
                Frame::new(
                    Protocol::Mosaic,
                    "CODE",
                    vec![
                        V::U(start),
                        V::U(row as u64),
                        V::A(metadata.clone()),
                        V::B(bytes.into()),
                    ],
                )
            })
            .collect()
    }
}

struct Coding {
    metadata: Vec<Meta>,
    rows: [Option<Bytes>; 2],
    at: Instant,
}
struct Assembly {
    total: usize,
    pieces: BTreeMap<usize, Bytes>,
    received: usize,
    at: Instant,
}
#[derive(Default)]
pub struct Effects {
    pub data: Vec<(u64, Bytes)>,
    pub packets: Vec<(u64, Bytes)>,
}
pub struct Receiver {
    kind: Kind,
    ceiling: usize,
    credit: u64,
    next: u64,
    announced: u64,
    final_offset: Option<u64>,
    known: BTreeMap<u64, Source>,
    // The first few overlapping windows can grow before their start moves.
    // Only rows covering exactly the same source range can be combined.
    coding: BTreeMap<(u64, usize), Coding>,
    high_source: u64,
    pending: BTreeMap<u64, Bytes>,
    assemblies: BTreeMap<u64, Assembly>,
    retired: BTreeSet<u64>,
    high_message: u64,
    ttl: Duration,
    need_after: Instant,
    repair_at: Option<Instant>,
}
impl Receiver {
    pub fn new(kind: Kind, ceiling: usize, now: Instant) -> Self {
        Self {
            kind,
            ceiling,
            credit: crate::WINDOW.min(ceiling) as u64,
            next: 0,
            announced: 0,
            final_offset: None,
            known: BTreeMap::new(),
            coding: BTreeMap::new(),
            high_source: 0,
            pending: BTreeMap::new(),
            assemblies: BTreeMap::new(),
            retired: BTreeSet::new(),
            high_message: 0,
            ttl: Duration::from_millis(100),
            need_after: now + Duration::from_millis(30),
            repair_at: None,
        }
    }
    pub fn set_credit(&mut self, credit: u64) {
        self.credit = credit;
    }
    /// Reliable progress is independent of optional coding storage. Recording
    /// it allocates nothing and keeps TCP holes visible under memory pressure.
    pub fn announce(&mut self, end: u64) -> Result<()> {
        if self.kind != Kind::Tcp || end < self.announced || end > self.credit {
            return Err(Error::Offset);
        }
        self.announced = end;
        Ok(())
    }
    pub fn discard_repair(&mut self) {
        self.coding.clear();
        self.repair_at = None;
    }
    pub fn set_rtt(&mut self, rtt: Duration) {
        self.ttl = rtt
            .saturating_mul(2)
            .clamp(Duration::from_millis(100), Duration::from_secs(2));
    }
    pub fn retained(&self) -> usize {
        self.known
            .values()
            .map(|s| s.data.len() + META_COST)
            .sum::<usize>()
            + self
                .pending
                .values()
                .map(|b| b.len() + META_COST)
                .sum::<usize>()
            + self
                .assemblies
                .values()
                .map(|a| a.total + (a.total.div_ceil(512) + 1) * META_COST)
                .sum::<usize>()
            + self
                .coding
                .values()
                .map(|c| {
                    c.rows.iter().flatten().map(Bytes::len).sum::<usize>()
                        + c.metadata.len() * META_COST
                })
                .sum::<usize>()
    }
    /// Runtime reserves this conservative increment before input can retain bytes.
    pub fn reservation(&self, frame: &Frame) -> Result<usize> {
        let additional = match frame.op.as_str() {
            "SOURCE" => {
                let source = Source::decode(frame)?;
                self.validate(&source.meta)?;
                2 * source.data.len()
                    + META_COST
                    + if self.kind == Kind::Udp
                        && !self.assemblies.contains_key(&source.meta.message)
                    {
                        source.meta.assembly_cost()
                    } else {
                        0
                    }
            }
            "CODE" => {
                let count = frame.get(2)?.a()?.len();
                if count == 0 || count > SOURCES {
                    return Err(Error::Protocol);
                }
                frame.data(3)?.len() + count * META_COST
            }
            _ => 0,
        };
        self.retained()
            .checked_add(additional + 2 * (16000 + META_COST * 33))
            .ok_or(Error::Limit)
    }
    fn validate(&self, meta: &Meta) -> Result<()> {
        if meta.length > crate::DATA_CHUNK
            || meta.total > 16000
            || meta.offset > meta.total
            || meta.length > meta.total - meta.offset
        {
            return Err(Error::TooLarge);
        }
        if self.kind == Kind::Tcp {
            if meta.offset != 0
                || meta.total != meta.length
                || checked_add(meta.message, meta.length)? > self.credit
                || self
                    .final_offset
                    .is_some_and(|end| meta.message.saturating_add(meta.length as u64) > end)
            {
                return Err(Error::Offset);
            }
        } else if meta.length < 512 && meta.offset + meta.length != meta.total {
            return Err(Error::Protocol);
        }
        Ok(())
    }
    pub fn input(&mut self, frame: &Frame, now: Instant) -> Result<Effects> {
        self.expire(now);
        let mut effects = Effects::default();
        match frame.op.as_str() {
            "SOURCE" => self.accept(Source::decode(frame)?, now, &mut effects)?,
            "CODE" => {
                let start = frame.uint(0)?;
                let row = usize::try_from(frame.uint(1)?).map_err(|_| Error::Protocol)?;
                let values = frame.get(2)?.a()?;
                if row > 1 || values.is_empty() || values.len() > SOURCES {
                    return Err(Error::Protocol);
                }
                checked_add(start, values.len() - 1)?;
                let metadata = values
                    .iter()
                    .map(Meta::decode)
                    .collect::<Result<Vec<_>>>()?;
                for meta in &metadata {
                    self.validate(meta)?;
                }
                let bytes = frame.data(3)?;
                if bytes.len() != metadata.iter().map(|meta| meta.length).max().unwrap_or(0) {
                    return Err(Error::Protocol);
                }
                let window = (start, metadata.len());
                if !self.coding.contains_key(&window) && self.coding.len() >= SOURCES {
                    return Ok(effects);
                }
                if self
                    .coding
                    .range((start, 1)..=(start, SOURCES))
                    .any(|(_, other)| other.metadata.iter().zip(&metadata).any(|(a, b)| a != b))
                {
                    return Err(Error::Protocol);
                }
                let code = self.coding.entry(window).or_insert_with(|| Coding {
                    metadata,
                    rows: [None, None],
                    at: now,
                });
                if code.rows[row].as_ref().is_some_and(|old| *old != bytes) {
                    return Err(Error::Protocol);
                }
                code.rows[row] = Some(bytes);
            }
            "MAP" if self.kind == Kind::Tcp => {
                self.announce(frame.uint(0)?)?;
            }
            _ => return Err(Error::Protocol),
        }
        self.recover(now, &mut effects)?;
        Ok(effects)
    }
    fn accept(&mut self, source: Source, now: Instant, effects: &mut Effects) -> Result<()> {
        self.validate(&source.meta)?;
        if source.id < self.high_source.saturating_sub(KNOWN as u64) {
            return Ok(());
        }
        if let Some(old) = self.known.get(&source.id) {
            if old.meta != source.meta || old.data != source.data {
                return Err(Error::Protocol);
            }
            return Ok(());
        }
        self.high_source = self.high_source.max(source.id);
        if self.kind == Kind::Tcp {
            self.insert_bytes(source.meta.message, source.data.clone(), effects)?;
        } else {
            self.high_message = self.high_message.max(source.meta.message);
            let floor = self.high_message.saturating_sub(128);
            self.retired.retain(|id| *id >= floor);
            self.assemblies.retain(|id, _| *id >= floor);
            if source.meta.message >= floor && !self.retired.contains(&source.meta.message) {
                if !self.assemblies.contains_key(&source.meta.message)
                    && self.retained() + source.meta.assembly_cost() > self.ceiling
                {
                    return Err(Error::Limit);
                }
                let packet = self
                    .assemblies
                    .entry(source.meta.message)
                    .or_insert_with(|| Assembly {
                        total: source.meta.total,
                        pieces: BTreeMap::new(),
                        received: 0,
                        at: now,
                    });
                if packet.total != source.meta.total {
                    return Err(Error::Protocol);
                }
                let end = source.meta.offset + source.data.len();
                if packet
                    .pieces
                    .iter()
                    .any(|(&at, bytes)| at < end && at + bytes.len() > source.meta.offset)
                {
                    return Err(Error::Protocol);
                }
                if packet.pieces.len() >= 32 {
                    return Err(Error::Limit);
                }
                packet.received += source.data.len();
                packet
                    .pieces
                    .insert(source.meta.offset, source.data.clone());
                if packet.received == packet.total {
                    let packet = self
                        .assemblies
                        .remove(&source.meta.message)
                        .expect("complete packet");
                    let mut bytes = Vec::with_capacity(packet.total);
                    let mut next = 0;
                    for (at, piece) in packet.pieces {
                        if at != next {
                            return Err(Error::Protocol);
                        }
                        next += piece.len();
                        bytes.extend_from_slice(&piece);
                    }
                    effects.packets.push((source.meta.message, bytes.into()));
                    self.retired.insert(source.meta.message);
                }
            }
        }
        self.known.insert(source.id, source);
        while self.known.len() > KNOWN {
            self.known.pop_first();
        }
        Ok(())
    }
    fn insert_bytes(
        &mut self,
        mut offset: u64,
        mut data: Bytes,
        effects: &mut Effects,
    ) -> Result<()> {
        let end = checked_add(offset, data.len())?;
        if end > self.credit {
            return Err(Error::Limit);
        }
        if end <= self.next {
            return Ok(());
        }
        if offset < self.next {
            data = data.slice((self.next - offset) as usize..);
            offset = self.next;
        }
        let mut uncovered = Vec::new();
        let mut cursor = offset;
        for (&at, old) in self.pending.range(..end) {
            let old_end = checked_add(at, old.len())?;
            if old_end <= offset {
                continue;
            }
            let begin = at.max(offset);
            let finish = old_end.min(end);
            if old[(begin - at) as usize..(finish - at) as usize]
                != data[(begin - offset) as usize..(finish - offset) as usize]
            {
                return Err(Error::Protocol);
            }
            if cursor < at {
                uncovered.push((
                    cursor,
                    data.slice((cursor - offset) as usize..(at - offset) as usize),
                ));
            }
            cursor = cursor.max(old_end);
        }
        if cursor < end {
            uncovered.push((cursor, data.slice((cursor - offset) as usize..)));
        }
        for (at, bytes) in uncovered {
            if self.retained() + bytes.len() + META_COST > self.ceiling && at != self.next {
                continue;
            }
            self.pending.insert(at, bytes);
        }
        while let Some(data) = self.pending.remove(&self.next) {
            let offset = self.next;
            self.next = checked_add(self.next, data.len())?;
            effects.data.push((offset, data));
        }
        Ok(())
    }
    pub fn reliable(&mut self, offset: u64, data: Bytes) -> Result<Effects> {
        let mut effects = Effects::default();
        self.insert_bytes(offset, data, &mut effects)?;
        Ok(effects)
    }
    pub fn finish(&mut self, end: u64) -> Result<()> {
        if end < self.announced
            || end < self.next
            || end > self.credit
            || self.final_offset.is_some_and(|old| old != end)
        {
            return Err(Error::Offset);
        }
        self.final_offset = Some(end);
        self.announced = end;
        Ok(())
    }
    fn recover(&mut self, now: Instant, effects: &mut Effects) -> Result<()> {
        let windows: Vec<_> = self.coding.keys().copied().collect();
        for window @ (start, _) in windows {
            let Some(code) = self.coding.get(&window) else {
                continue;
            };
            let mut missing = Vec::new();
            for (index, meta) in code.metadata.iter().enumerate() {
                if let Some(source) = self.known.get(&(start + index as u64)) {
                    if &source.meta != meta {
                        return Err(Error::Protocol);
                    }
                } else {
                    missing.push(index);
                }
            }
            if missing.is_empty() {
                self.coding.remove(&window);
                continue;
            }
            let rows = code.rows.iter().flatten().count();
            if missing.len() > 2 || missing.len() > rows {
                continue;
            }
            let mut residual = code.rows.clone().map(|row| row.map(|bytes| bytes.to_vec()));
            for (index, _) in code.metadata.iter().enumerate() {
                if let Some(source) = self.known.get(&(start + index as u64)) {
                    for (row, bytes) in residual.iter_mut().enumerate() {
                        if let Some(bytes) = bytes {
                            for (at, &byte) in source.data.iter().enumerate() {
                                bytes[at] ^= if row == 0 {
                                    byte
                                } else {
                                    multiply(byte, (index + 1) as u8)
                                };
                            }
                        }
                    }
                }
            }
            let mut recovered = Vec::new();
            if missing.len() == 1 {
                let index = missing[0];
                let row = usize::from(residual[0].is_none());
                let mut bytes = residual[row].take().expect("one repair row");
                if row == 1 {
                    let coefficient = inverse((index + 1) as u8);
                    for byte in &mut bytes {
                        *byte = multiply(*byte, coefficient);
                    }
                }
                recovered.push((index, bytes));
            } else {
                let first = residual[0].take().expect("two repair rows");
                let second = residual[1].take().expect("two repair rows");
                let a = (missing[0] + 1) as u8;
                let b = (missing[1] + 1) as u8;
                let divisor = inverse(a ^ b);
                let x: Vec<u8> = first
                    .iter()
                    .zip(&second)
                    .map(|(&p, &q)| multiply(q ^ multiply(b, p), divisor))
                    .collect();
                let y: Vec<u8> = first.iter().zip(&x).map(|(&p, &x)| p ^ x).collect();
                recovered.push((missing[0], x));
                recovered.push((missing[1], y));
            }
            let metadata = code.metadata.clone();
            self.coding.remove(&window);
            for (index, mut bytes) in recovered {
                let meta = metadata[index].clone();
                if bytes[meta.length..].iter().any(|byte| *byte != 0) {
                    return Err(Error::Protocol);
                }
                bytes.truncate(meta.length);
                self.accept(
                    Source {
                        id: start + index as u64,
                        meta,
                        data: bytes.into(),
                    },
                    now,
                    effects,
                )?;
            }
            break;
        }
        self.repair_at = self
            .coding
            .iter()
            .any(|(&(start, _), code)| {
                let missing = code
                    .metadata
                    .iter()
                    .enumerate()
                    .filter(|(index, _)| !self.known.contains_key(&(start + *index as u64)))
                    .count();
                missing > 0 && missing <= 2 && missing <= code.rows.iter().flatten().count()
            })
            .then_some(now);
        Ok(())
    }
    pub fn repair(&mut self, now: Instant) -> Result<Effects> {
        self.expire(now);
        let mut effects = Effects::default();
        self.recover(now, &mut effects)?;
        Ok(effects)
    }
    pub fn pending(&self) -> bool {
        self.next < self.announced
            || !self.assemblies.is_empty()
            || self.kind == Kind::Udp && !self.coding.is_empty()
    }
    pub fn deadline(&self) -> Option<Instant> {
        if self.repair_at.is_some() {
            return self.repair_at;
        }
        if self.kind == Kind::Tcp && self.next < self.announced {
            return Some(self.need_after);
        }
        self.assemblies
            .values()
            .map(|a| a.at + self.ttl)
            .chain(self.coding.values().map(|c| c.at + self.ttl))
            .min()
    }
    pub fn tick(&mut self, now: Instant) -> Option<Frame> {
        self.expire(now);
        if self.kind == Kind::Tcp && self.next < self.announced && now >= self.need_after {
            self.need_after = now + Duration::from_millis(30);
            let end = self
                .pending
                .first_key_value()
                .map_or(self.announced, |(&at, _)| at)
                .min(self.announced);
            if end > self.next {
                return Some(Frame::new(
                    Protocol::Mosaic,
                    "NEED",
                    vec![
                        V::U(self.next),
                        V::U((end - self.next).min(crate::DATA_CHUNK as u64)),
                    ],
                ));
            }
        }
        None
    }
    fn expire(&mut self, now: Instant) {
        let expired: Vec<u64> = self
            .assemblies
            .iter()
            .filter_map(|(&id, a)| (now.saturating_duration_since(a.at) >= self.ttl).then_some(id))
            .collect();
        for id in expired {
            self.assemblies.remove(&id);
            self.retired.insert(id);
        }
        self.coding
            .retain(|_, code| now.saturating_duration_since(code.at) < self.ttl);
    }
}

fn multiply(mut a: u8, mut b: u8) -> u8 {
    let mut out = 0;
    while b != 0 {
        if b & 1 != 0 {
            out ^= a;
        }
        let high = a & 0x80;
        a <<= 1;
        if high != 0 {
            a ^= 0x1d;
        }
        b >>= 1;
    }
    out
}
fn inverse(value: u8) -> u8 {
    let mut out = 1;
    let mut base = value;
    let mut exponent = 254;
    while exponent != 0 {
        if exponent & 1 != 0 {
            out = multiply(out, base);
        }
        base = multiply(base, base);
        exponent >>= 1;
    }
    out
}

#[cfg(test)]
mod tests;
