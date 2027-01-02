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
mod field;
use field::{inverse, multiply};

const SOURCES: usize = 16;
const META_COST: usize = 192;
const MIN_FRAGMENT: usize = 512;
const MAX_PACKET: usize = crate::session::STREAM_PACKET;

type Window = (u64, usize);

mod recovery;
mod storage;
pub fn payload_limit(native: usize) -> usize {
    // The largest native frame is E_CODE. Budget its canonical CBOR envelope
    // even when every overlapping message and the start need nine bytes.
    // Offsets, totals, byte lengths and the payload header fit three bytes.
    const _: () = assert!(MAX_PACKET <= u16::MAX as usize && SOURCES <= 23);
    const ENVELOPE: usize = 1 + 7 + 9 + 1 + 1 + 3;
    const META: usize = 1 + 9 + 3 + 3 + 3;
    native
        .saturating_sub(ENVELOPE + SOURCES * META)
        .min(MAX_PACKET)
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
        assembly_cost(self.total)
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
    udp: bool,
}
impl Default for Encoder {
    fn default() -> Self {
        Self {
            next: 0,
            recent: VecDeque::new(),
            since_code: 0,
            interval: 8,
            paused: false,
            udp: false,
        }
    }
}
impl Encoder {
    pub fn udp() -> Self {
        Self {
            udp: true,
            ..Self::default()
        }
    }
    pub fn pending_udp(&self) -> bool {
        self.udp && self.since_code != 0
    }
    /// End a UDP interval. A full window still holds overlap for a dense
    /// successor, but after a gap that history is no longer safe to reference.
    pub fn flush_udp_codes_if(&mut self, eligible: impl FnOnce() -> bool) -> Vec<Frame> {
        if !self.udp {
            return Vec::new();
        }
        if self.since_code == 0 {
            self.recent.clear();
            return Vec::new();
        }
        // A previous dense interval may already have expired at the receiver.
        // A sparse seal covers only the sources not yet coded in this interval.
        while self.recent.len() > self.since_code {
            self.recent.pop_front();
        }
        self.since_code = self.since_code.max(self.interval);
        let frames = self.codes_if(eligible);
        self.since_code = 0;
        // Release completed history even when optional rows were suppressed.
        // The next interval starts with fresh sources, keeping monotonic IDs.
        self.recent.clear();
        frames
    }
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
        if self.recent.len() == SOURCES {
            self.recent.pop_front();
        }
        self.recent.push_back(source);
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
    pub fn parity_allowed(&self) -> bool {
        !self.paused
    }
    /// Advance the coding schedule even if transport pressure precludes sending
    /// this row pair. Never defer a skipped pair to a different source window.
    pub fn codes_if(&mut self, eligible: impl FnOnce() -> bool) -> Vec<Frame> {
        if !self.parity_allowed()
            || self.recent.len() < if self.udp { 1 } else { 2 }
            || self.since_code < self.interval
        {
            return Vec::new();
        }
        self.since_code = 0;
        if !eligible() {
            return Vec::new();
        }
        let length = self
            .recent
            .iter()
            .map(|source| source.data.len())
            .max()
            .unwrap_or(0);
        if length == 0 && !self.udp {
            return Vec::new();
        }
        let mut xor = vec![0u8; length];
        let mut weighted = vec![0u8; length];
        for (index, source) in self.recent.iter().enumerate() {
            field::accumulate(&mut xor, &source.data, 0);
            field::accumulate(&mut weighted, &source.data, index);
        }
        let start = self.recent.front().expect("nonempty coding window").id;
        [xor, weighted]
            .into_iter()
            .enumerate()
            .map(|(row, bytes)| {
                Frame::new(
                    Protocol::Mosaic,
                    "CODE",
                    vec![
                        V::U(start),
                        V::U(row as u64),
                        V::A(
                            self.recent
                                .iter()
                                .map(|source| source.meta.value())
                                .collect(),
                        ),
                        V::B(bytes.into()),
                    ],
                )
            })
            .collect()
    }
}

fn assembly_cost(total: usize) -> usize {
    total + (total.div_ceil(MIN_FRAGMENT) + 1) * META_COST
}

struct Coding {
    metadata: Vec<Meta>,
    rows: [Option<Bytes>; 2],
    at: Instant,
}
struct Assembly {
    total: usize,
    pieces: BTreeMap<usize, (u64, Bytes)>,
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
    ready: BTreeSet<Window>,
    known_order: BTreeSet<(Instant, u64)>,
    coding_order: BTreeSet<(Instant, Window)>,
    assembly_order: BTreeSet<(Instant, u64)>,
    cache_bytes: usize,
    pending: BTreeMap<u64, Bytes>,
    pending_bytes: usize,
    assemblies: BTreeMap<u64, Assembly>,
    retired: crate::anchor::ReplayWindow,
    ttl: Duration,
    need_after: Instant,
    need_interval: Duration,
    requested_end: u64,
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
            ready: BTreeSet::new(),
            known_order: BTreeSet::new(),
            coding_order: BTreeSet::new(),
            assembly_order: BTreeSet::new(),
            cache_bytes: 0,
            pending: BTreeMap::new(),
            pending_bytes: 0,
            assemblies: BTreeMap::new(),
            retired: crate::anchor::ReplayWindow::default(),
            ttl: Duration::from_millis(100),
            need_after: now + Duration::from_millis(30),
            need_interval: Duration::from_millis(30),
            requested_end: 0,
            repair_at: None,
        }
    }
    pub fn set_credit(&mut self, credit: u64) {
        self.credit = credit;
    }
    /// Reliable progress is independent of optional coding storage. Recording
    /// it allocates nothing and keeps TCP holes visible under memory pressure.
    pub fn announce(&mut self, end: u64, now: Instant) -> Result<()> {
        if self.kind != Kind::Tcp || end < self.announced || end > self.credit {
            return Err(Error::Offset);
        }
        // Reliable MAP may overtake its originals in transit. An old timer
        // must not turn the next complete burst into immediate reliable FILLs.
        // A later MAP cannot defer the first still-unresolved hole.
        if end > self.announced && self.next.max(self.requested_end) >= self.announced {
            self.need_after = now + self.need_interval;
        }
        self.announced = end;
        Ok(())
    }
    pub fn set_rtt(&mut self, rtt: Duration) {
        self.need_interval = rtt.clamp(Duration::from_millis(2), Duration::from_millis(30));
        self.ttl = rtt
            .saturating_mul(2)
            .clamp(Duration::from_millis(100), Duration::from_secs(2));
    }
    fn validate(&self, meta: &Meta) -> Result<()> {
        if meta.length > crate::DATA_CHUNK
            || meta.total > MAX_PACKET
            || meta.offset > meta.total
            || meta.length > meta.total - meta.offset
        {
            return Err(Error::TooLarge);
        }
        if self.kind == Kind::Tcp {
            if meta.length == 0
                || meta.offset != 0
                || meta.total != meta.length
                || checked_add(meta.message, meta.length)? > self.credit
                || self
                    .final_offset
                    .is_some_and(|end| meta.message.saturating_add(meta.length as u64) > end)
            {
                return Err(Error::Offset);
            }
        } else if (meta.length == 0 && meta.total != 0)
            || (meta.length < MIN_FRAGMENT && meta.offset + meta.length != meta.total)
        {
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
                if self
                    .coding
                    .range((start, 1)..=(start, SOURCES))
                    .any(|(_, other)| other.metadata.iter().zip(&metadata).any(|(a, b)| a != b))
                {
                    return Err(Error::Protocol);
                }
                if let Some(old) = self.coding.get(&window).and_then(|c| c.rows[row].as_ref()) {
                    if *old != bytes {
                        return Err(Error::Protocol);
                    }
                    return Ok(effects);
                }
                let cost = self.row_cost(window, bytes.len());
                if self.retained().saturating_add(cost) > self.ceiling {
                    return Err(Error::Limit);
                }
                self.cache_bytes += cost;
                let code = self.coding.entry(window).or_insert_with(|| {
                    self.coding_order.insert((now, window));
                    Coding {
                        metadata,
                        rows: [None, None],
                        at: now,
                    }
                });
                code.rows[row] = Some(bytes);
                self.ready.insert(window);
            }
            "MAP" if self.kind == Kind::Tcp => {
                self.announce(frame.uint(0)?, now)?;
            }
            _ => return Err(Error::Protocol),
        }
        self.recover(now, &mut effects)?;
        Ok(effects)
    }
    fn accept(&mut self, source: Source, now: Instant, effects: &mut Effects) -> Result<()> {
        self.validate(&source.meta)?;
        if let Some(old) = self.known.get(&source.id) {
            if old.meta != source.meta || old.data != source.data {
                return Err(Error::Protocol);
            }
            return Ok(());
        }
        let charge = source.data.len() + META_COST;
        if self.retained().saturating_add(charge) > self.ceiling {
            return Err(Error::Limit);
        }
        self.cache_bytes += charge;
        if self.kind == Kind::Tcp {
            self.insert_bytes(source.meta.message, source.data.clone(), effects)?;
        } else if !self.retired.contains(source.meta.message) {
            self.fragment(&source, now, effects)?;
        }
        let id = source.id;
        self.known_order.insert((now, id));
        self.known.insert(id, source);
        // Only windows covering this source can become decodable.
        if !self.coding.is_empty() {
            let lower = id.saturating_sub((SOURCES - 1) as u64);
            for (&window @ (start, count), _) in self.coding.range((lower, 1)..=(id, SOURCES)) {
                if id - start < count as u64 {
                    self.ready.insert(window);
                }
            }
        }
        Ok(())
    }

    fn fragment(&mut self, source: &Source, now: Instant, effects: &mut Effects) -> Result<()> {
        let meta = &source.meta;
        if !self.assemblies.contains_key(&meta.message) {
            let cost = meta.assembly_cost();
            if self.retained().saturating_add(cost) > self.ceiling {
                return Err(Error::Limit);
            }
            self.cache_bytes += cost;
            self.assembly_order.insert((now, meta.message));
        }
        let packet = self
            .assemblies
            .entry(meta.message)
            .or_insert_with(|| Assembly {
                total: meta.total,
                pieces: BTreeMap::new(),
                received: 0,
                at: now,
            });
        if packet.total != meta.total {
            return Err(Error::Protocol);
        }
        let end = meta.offset + source.data.len();
        if let Some((&at, (id, bytes))) = packet.pieces.range(..end).next_back()
            && at + bytes.len() > meta.offset
        {
            if *id == source.id && at == meta.offset && bytes == &source.data {
                return Ok(());
            }
            return Err(Error::Protocol);
        }
        // Non-final fragments carry at least MIN_FRAGMENT bytes. Validated
        // lengths and disjoint offsets bound metadata even for empty packets.
        packet.received += source.data.len();
        packet
            .pieces
            .insert(meta.offset, (source.id, source.data.clone()));
        if packet.received == packet.total {
            let packet = self.retire_packet(meta.message);
            let bytes = if packet.pieces.len() == 1 {
                packet.pieces.into_values().next().expect("one fragment").1
            } else {
                let mut bytes = Vec::with_capacity(packet.total);
                for (_, piece) in packet.pieces.into_values() {
                    bytes.extend_from_slice(&piece);
                }
                bytes.into()
            };
            effects.packets.push((meta.message, bytes));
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
        // At most one predecessor and one successor can overlap the edges.
        // Merge an arbitrary number of covered fragments into one record.
        // This also bounds the metadata added by a single source or fill.
        let start = self
            .pending
            .range(..offset)
            .next_back()
            .map_or(offset, |(&at, _)| at);
        let (mut left, mut right) = (offset, end);
        for (&at, old) in self.pending.range(start..end) {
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
            if at <= offset {
                left = old_end;
            }
            if old_end >= end {
                right = at;
            }
        }
        if left >= right {
            return Ok(());
        }
        data = data.slice((left - offset) as usize..(right - offset) as usize);
        if left > self.next && self.retained().saturating_add(data.len() + META_COST) > self.ceiling
        {
            return Err(Error::Limit);
        }
        while let Some((&at, _)) = self.pending.range(left..right).next() {
            let old = self.pending.remove(&at).expect("covered fragment");
            self.pending_bytes -= old.len() + META_COST;
        }
        if left == self.next {
            self.next = right;
            effects.data.push((left, data));
            while let Some(bytes) = self.pending.remove(&self.next) {
                self.pending_bytes -= bytes.len() + META_COST;
                let offset = self.next;
                self.next = checked_add(offset, bytes.len())?;
                effects.data.push((offset, bytes));
            }
        } else {
            self.pending_bytes += data.len() + META_COST;
            self.pending.insert(left, data);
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
    pub fn repair(&mut self, now: Instant) -> Result<Effects> {
        self.expire(now);
        let mut effects = Effects::default();
        self.recover(now, &mut effects)?;
        Ok(effects)
    }
    pub fn pending(&self) -> bool {
        self.next < self.announced
            || !self.assemblies.is_empty()
            || self.kind == Kind::Udp && (!self.coding.is_empty() || !self.known.is_empty())
    }
    pub fn deadline(&self) -> Option<Instant> {
        if self.repair_at.is_some() {
            return self.repair_at;
        }
        let need = (self.kind == Kind::Tcp
            && self.next.max(self.requested_end) < self.need_limit())
        .then_some(self.need_after);
        [need, self.expiry()].into_iter().flatten().min()
    }
    fn need_limit(&self) -> u64 {
        let credit = self.credit.saturating_sub(self.next);
        let span = (credit / 4).max(crate::DATA_CHUNK as u64);
        self.announced.min(self.next.saturating_add(span))
    }
    pub fn awaiting_fill(&self) -> bool {
        self.requested_end > self.next
    }
    /// NEED and FILL_BYTES both travel on the ordered reliable stream.
    /// A single high-water mark covers all outstanding ranges. Existing
    /// sources between requested gaps remain pinned until the cursor advances.
    pub fn needs(&mut self, now: Instant) -> Vec<Frame> {
        self.expire(now);
        let mut batch = Vec::new();
        let mut cursor = self.next.max(self.requested_end);
        if self.kind != Kind::Tcp || cursor >= self.need_limit() || now < self.need_after {
            return batch;
        }
        self.need_after = now + self.need_interval;
        // Yield to socket writes and ACKs between batches. The transport may
        // not have room for a whole application window in both directions.
        // Prefer holes proven by a later original to a newly announced tail.
        // Once those holes drain, the next turn can recover a wholly lost tail.
        let limit = self
            .pending
            .last_key_value()
            .filter(|(at, _)| **at > cursor)
            .map_or_else(|| self.need_limit(), |(&at, _)| at.min(self.need_limit()));
        let mut work = crate::DATA_CHUNK;
        while cursor < limit && work >= META_COST {
            if let Some((&at, bytes)) = self.pending.range(..=cursor).next_back() {
                let end = at + bytes.len() as u64;
                if end > cursor {
                    cursor = end;
                    continue;
                }
            }
            // Do not split a hole just to align with the scheduling quantum.
            let end = self
                .pending
                .range(cursor..)
                .next()
                .map_or(self.announced, |(&at, _)| at.min(self.announced));
            let len = (end - cursor).min(crate::DATA_CHUNK as u64);
            batch.push(Frame::new(
                Protocol::Mosaic,
                "NEED",
                vec![V::U(cursor), V::U(len)],
            ));
            work -= META_COST;
            cursor += len;
            self.requested_end = cursor;
        }
        batch
    }
}

#[cfg(test)]
mod tests;
