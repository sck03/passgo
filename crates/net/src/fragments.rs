//! Conservative ingress reassembly, independent of sockets and protocol sessions.
//! Base IPv4/IPv6 headers only; overlapping/duplicate fragments retire the key.
use super::packet::checksum;
use passgo_core::client::{IngressDrop as Drop, QueueBudget, QueueLease};
use std::{
    collections::{HashMap, VecDeque},
    net::IpAddr,
    sync::Arc,
    time::{Duration, Instant},
};
const TTL: Duration = Duration::from_secs(15);
pub(crate) const MAX: usize = 9000;

struct Entry {
    source: IpAddr,
    _record: QueueLease,
    pending: Option<Box<Pending>>,
}
struct Pending {
    header: Vec<u8>,
    data: Vec<u8>,
    blocks: [u64; MAX.div_ceil(8 * 64)],
    received: usize,
    furthest: usize,
    end: Option<usize>,
    _payload: QueueLease,
}
impl Pending {
    fn insert(&mut self, offset: usize, body: &[u8], more: bool) -> bool {
        let end = offset + body.len();
        if self.end.is_some_and(|last| !more || end >= last) || !more && self.furthest >= end {
            return false;
        }
        // All starts and non-final ends are 8-byte aligned. Overlap retires
        // the entire key, so no rollback of bitmap updates is needed.
        for block in offset / 8..end.div_ceil(8) {
            let word = &mut self.blocks[block / 64];
            let mask = 1 << (block % 64);
            if *word & mask != 0 {
                return false;
            }
            *word |= mask;
        }
        self.data[offset..end].copy_from_slice(body);
        self.received += body.len();
        self.furthest = self.furthest.max(end);
        if !more {
            self.end = Some(end);
        }
        true
    }
}

type Key = Arc<[u8]>;
type Source = (QueueBudget, usize);
// Hash buckets including spare capacity, the longest key and expiry ordering.
const RECORD_BYTES: usize = 2
    * (size_of::<(Key, Entry)>() + size_of::<(IpAddr, Source)>() + size_of::<(Instant, Key)>())
    + 37;

pub struct Reassembler {
    budget: QueueBudget,
    entries: HashMap<Key, Entry>,
    sources: HashMap<IpAddr, Source>,
    expiry: VecDeque<(Instant, Key)>,
}
impl Reassembler {
    pub fn new(budget: QueueBudget) -> Self {
        Self {
            budget,
            entries: HashMap::new(),
            sources: HashMap::new(),
            expiry: VecDeque::new(),
        }
    }
    pub fn has_pending(&self) -> bool {
        !self.entries.is_empty()
    }
    pub fn expire(&mut self, now: Instant) -> usize {
        let mut expired = 0;
        // Keys never renew. Insertion order is also expiration order.
        while self.expiry.front().is_some_and(|(until, _)| *until <= now) {
            let (_, key) = self.expiry.pop_front().expect("due key");
            let e = self.entries.remove(&key).expect("active record");
            expired += usize::from(e.pending.is_some());
            let (_, count) = self.sources.get_mut(&e.source).expect("fragment source");
            *count -= 1;
            if *count == 0 {
                self.sources.remove(&e.source);
            }
        }
        if self.entries.len() < self.entries.capacity() / 4 {
            self.entries.shrink_to_fit();
            self.expiry.shrink_to_fit();
        }
        if self.sources.len() < self.sources.capacity() / 4 {
            self.sources.shrink_to_fit();
        }
        expired
    }
    fn admit(
        &mut self,
        source: IpAddr,
        key: &[u8],
        header: &[u8],
        now: Instant,
    ) -> Result<(), Drop> {
        let budget = self
            .sources
            .get(&source)
            .map_or_else(|| self.budget.sibling(), |s| s.0.clone());
        let record = budget
            .try_reserve(RECORD_BYTES)
            .map_err(|_| Drop::FragmentLimit)?;
        let payload = budget
            .try_reserve(MAX + size_of::<Pending>())
            .map_err(|_| Drop::FragmentLimit)?;
        // Prepay completion. Pressure can reject new keys but cannot displace
        // an active assembly or a deduplication record before its deadline.
        let key = Key::from(key);
        self.entries.insert(
            key.clone(),
            Entry {
                source,
                _record: record,
                pending: Some(Box::new(Pending {
                    header: header.to_vec(),
                    data: vec![0; MAX - header.len()],
                    blocks: [0; MAX.div_ceil(8 * 64)],
                    received: 0,
                    furthest: 0,
                    end: None,
                    _payload: payload,
                })),
            },
        );
        self.sources.entry(source).or_insert((budget, 0)).1 += 1;
        self.expiry.push_back((now + TTL, key));
        Ok(())
    }
    pub fn push(
        &mut self,
        packet: Vec<u8>,
        now: Instant,
        mtu: usize,
    ) -> Result<Option<(Vec<u8>, bool)>, Drop> {
        let Some(version) = packet.first().map(|b| b >> 4) else {
            return Err(Drop::PacketMalformed);
        };
        let fragmented = match version {
            4 if packet.len() >= 20 => u16::from_be_bytes([packet[6], packet[7]]) & 0x3fff != 0,
            6 if packet.len() >= 40 => packet[6] == 44,
            _ => false,
        };
        if !fragmented {
            return Ok(Some((packet, false)));
        }
        if packet.len() > mtu || packet.len() > MAX {
            return Err(Drop::PacketMtu);
        }
        let (header_len, offset, more, mut header, key) = if version == 4 {
            if packet[0] != 0x45
                || u16::from_be_bytes([packet[2], packet[3]]) as usize != packet.len()
            {
                return Err(Drop::PacketFragment);
            }
            if checksum(&packet[..20], 0) != 0 {
                return Err(Drop::PacketChecksum);
            }
            let flags = u16::from_be_bytes([packet[6], packet[7]]);
            if flags & 0xc000 != 0 {
                return Err(Drop::PacketFragment);
            }
            let mut header = packet[..20].to_vec();
            header[2..4].fill(0);
            header[6..8].fill(0);
            header[10..12].fill(0);
            let mut key = vec![4, packet[9], packet[4], packet[5]];
            key.extend_from_slice(&packet[12..20]);
            (
                20,
                (flags as usize & 0x1fff) * 8,
                flags & 0x2000 != 0,
                header,
                key,
            )
        } else {
            if packet.len() < 48
                || u16::from_be_bytes([packet[4], packet[5]]) as usize + 40 != packet.len()
            {
                return Err(Drop::PacketMalformed);
            }
            let flags = u16::from_be_bytes([packet[42], packet[43]]);
            if packet[41] != 0 || flags & 6 != 0 {
                return Err(Drop::PacketFragment);
            }
            let mut header = packet[..40].to_vec();
            header[4..6].fill(0);
            header[6] = packet[40];
            let mut key = vec![6];
            key.extend_from_slice(&packet[8..40]);
            key.extend_from_slice(&packet[44..48]);
            (48, (flags & 0xfff8) as usize, flags & 1 != 0, header, key)
        };
        let protocol = header[if version == 4 { 9 } else { 6 }];
        if !matches!(protocol, 6 | 17) {
            return Err(Drop::PacketFragment);
        }
        let body = &packet[header_len..];
        let end = offset + body.len();
        if body.is_empty() || more && !body.len().is_multiple_of(8) || end > MAX - header.len() {
            return Err(Drop::PacketFragment);
        }
        if offset == 0
            && (body.len() < if protocol == 6 { 20 } else { 8 }
                || protocol == 6
                    && (body[12] >> 4 < 5 || (body[12] >> 4) as usize * 4 > body.len()))
        {
            if (version != 6 || offset != 0 || more)
                && let Some(entry) = self.entries.get_mut(key.as_slice())
            {
                entry.pending = None;
            }
            return Err(Drop::PacketFragment);
        }
        // RFC 6946 atomic fragments do not collide with an in-flight fragmented key.
        if version == 6 && offset == 0 && !more {
            header[4..6].copy_from_slice(&(body.len() as u16).to_be_bytes());
            header.extend_from_slice(body);
            return Ok(Some((header, true)));
        }
        let source = if version == 4 {
            std::net::IpAddr::V4(std::net::Ipv4Addr::new(
                packet[12], packet[13], packet[14], packet[15],
            ))
        } else {
            let mut bytes = [0; 16];
            bytes.copy_from_slice(&packet[8..24]);
            std::net::IpAddr::V6(bytes.into())
        };
        if !self.entries.contains_key(key.as_slice()) {
            self.admit(source, &key, &header, now)?;
        }
        let entry = self
            .entries
            .get_mut(key.as_slice())
            .ok_or(Drop::PacketFragment)?;
        let Some(pending) = entry.pending.as_mut() else {
            return Err(Drop::PacketFragment);
        };
        if pending.header != header || !pending.insert(offset, body, more) {
            entry.pending = None;
            return Err(Drop::PacketFragment);
        }
        if pending.end != Some(pending.received) {
            return Ok(None);
        }
        let end = pending.end.ok_or(Drop::PacketFragment)?;
        if version == 4 {
            let length = header.len() + end;
            header[2..4].copy_from_slice(&(length as u16).to_be_bytes());
            let sum = checksum(&header, 0);
            header[10..12].copy_from_slice(&sum.to_be_bytes());
        } else {
            header[4..6].copy_from_slice(&(end as u16).to_be_bytes());
        }
        header.extend_from_slice(&pending.data[..end]);
        entry.pending = None; // Late fragments cannot replay a completed UDP payload.
        Ok(Some((header, true)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use etherparse::PacketBuilder;
    use passgo_runtime::{config::ClientResources, resources::Pool};
    fn pool() -> Arc<Pool> {
        Pool::client(&ClientResources {
            buffer_bytes: 4 << 20,
            ..Default::default()
        })
    }
    fn assembler() -> Reassembler {
        Reassembler::new(pool().queue(true))
    }
    fn fragments(v6: bool, id: u16) -> (Vec<u8>, Vec<u8>, Vec<u8>) {
        let mut whole = Vec::new();
        if v6 {
            PacketBuilder::ipv6([1; 16], [2; 16], 64)
                .udp(1234, 4321)
                .write(&mut whole, &[7; 24])
                .expect("packet");
        } else {
            PacketBuilder::ipv4([10, 0, 0, 1], [10, 0, 0, 2], 64)
                .udp(1234, 4321)
                .write(&mut whole, &[7; 24])
                .expect("packet");
        }
        let split = |offset: usize, more: bool| {
            let h = if v6 { 40 } else { 20 };
            let mut p = whole[..h].to_vec();
            if v6 {
                p[6] = 44;
                p[4..6].copy_from_slice(&24u16.to_be_bytes());
                p.extend_from_slice(&[17, 0]);
                p.extend_from_slice(&((offset as u16) | u16::from(more)).to_be_bytes());
                p.extend_from_slice(&(id as u32).to_be_bytes());
            } else {
                p[2..4].copy_from_slice(&36u16.to_be_bytes());
                p[4..6].copy_from_slice(&id.to_be_bytes());
                p[6..8].copy_from_slice(
                    &((offset as u16 / 8) | if more { 0x2000 } else { 0 }).to_be_bytes(),
                );
                p[10..12].fill(0);
                let sum = checksum(&p, 0);
                p[10..12].copy_from_slice(&sum.to_be_bytes());
            }
            p.extend_from_slice(&whole[h + offset..h + offset + 16]);
            p
        };
        (split(0, true), split(16, false), whole)
    }
    #[test]
    fn reorders_then_checks_transport_and_rejects_duplicate_delivery() {
        for v6 in [false, true] {
            let (first, last, whole) = fragments(v6, 1);
            let mut r = assembler();
            let now = Instant::now();
            assert!(matches!(r.push(last.clone(), now, 1500), Ok(None)));
            let (mut output, reassembled) = r
                .push(first.clone(), now, 1500)
                .ok()
                .flatten()
                .expect("complete");
            assert!(reassembled);
            assert!(super::super::packet::prepare(&mut output, 1500).is_ok());
            let header = if v6 { 40 } else { 20 };
            assert_eq!(&output[header..], &whole[header..]);
            assert!(r.push(first, now, 1500).is_err());
            assert!(r.push(last, now, 1500).is_err());
            assert_eq!(r.expire(now + TTL), 0);
            assert!(!r.has_pending());
        }
    }
    #[test]
    fn duplicate_overlap_expiry_and_capacity_are_bounded() {
        for v6 in [false, true] {
            let (first, last, _) = fragments(v6, 1);
            let now = Instant::now();
            let mut r = assembler();
            assert!(matches!(r.push(first.clone(), now, 1500), Ok(None)));
            assert!(r.push(first.clone(), now, 1500).is_err());
            assert!(r.push(last, now, 1500).is_err());
            assert_eq!(r.expire(now + TTL), 0);
            let mut accepted = 0;
            for id in 0..=u16::MAX {
                match r.push(fragments(v6, id).0, now, 1500) {
                    Ok(None) => accepted += 1,
                    Err(Drop::FragmentLimit) => break,
                    _ => panic!("invalid disposition"),
                }
            }
            assert!(accepted > 16 && accepted < u16::MAX as usize);
            // Even at saturation, completing a pending key must be possible.
            assert!(matches!(r.push(fragments(v6, 0).1, now, 1500), Ok(Some(_))));
            assert!(matches!(
                r.push(fragments(v6, 0).0, now, 1500),
                Err(Drop::PacketFragment)
            ));
            assert!(matches!(
                r.push(fragments(v6, accepted as u16).0, now, 1500),
                Ok(None)
            ));
            assert_eq!(r.expire(now + TTL), accepted);
            assert!(r.sources.is_empty());
            assert!(matches!(r.push(first, now + TTL, 1500), Ok(None)));
        }
    }
    #[test]
    fn completed_keys_refund_payload_and_are_not_evicted_for_space() {
        for v6 in [false, true] {
            let now = Instant::now();
            let pool = pool();
            let mut r = Reassembler::new(pool.queue(true));
            for id in 0..1536 {
                let (first, last, _) = fragments(v6, id);
                assert!(matches!(r.push(first, now, 1500), Ok(None)));
                let charge = pool.view(None).buffer_used;
                assert!(matches!(r.push(last, now, 1500), Ok(Some(_))));
                assert!(pool.view(None).buffer_used + MAX <= charge);
            }
            assert_eq!(r.entries.len(), 1536);
            assert!(r.entries.values().all(|e| e.pending.is_none()));
            assert!(
                r.push(fragments(v6, 0).0, now + TTL - Duration::from_secs(1), 1500)
                    .is_err()
            );
            assert_eq!(r.expire(now + TTL), 0);
            assert_eq!(pool.view(None).buffer_used, 0);
            assert!(matches!(
                r.push(fragments(v6, 0).0, now + TTL, 1500),
                Ok(None)
            ));
        }
    }
    #[test]
    fn more_than_32_fragments_with_partial_last_block_and_a_hole() {
        let now = Instant::now();
        let mut r = assembler();
        let (base, _, _) = fragments(true, 5);
        let fragment = |index: u16| {
            let mut p = base[..48].to_vec();
            let last = index == 128;
            let len: u16 = if last { 3 } else { 8 };
            p[4..6].copy_from_slice(&(len + 8).to_be_bytes());
            p[42..44].copy_from_slice(&(index * 8 + u16::from(!last)).to_be_bytes());
            p.extend(vec![index as u8; len as usize]);
            p
        };
        for i in (0..=128).rev().filter(|&i| i != 64) {
            assert!(matches!(r.push(fragment(i), now, 1500), Ok(None)));
        }
        let (output, _) = r
            .push(fragment(64), now, 1500)
            .ok()
            .flatten()
            .expect("complete");
        assert_eq!(output.len(), 40 + 128 * 8 + 3);
        assert_eq!(&output[40 + 128 * 8..], &[128; 3]);
    }
    #[test]
    fn checksum_and_header_conflicts_never_create_flows() {
        let now = Instant::now();
        let mut r = assembler();
        let (mut first, last, _) = fragments(false, 3);
        first[10] ^= 1;
        assert!(matches!(
            r.push(first, now, 1500),
            Err(Drop::PacketChecksum)
        ));
        assert!(!r.has_pending());
        let (first, mut tail, _) = fragments(true, 3);
        assert!(matches!(r.push(first, now, 1500), Ok(None)));
        tail[40] = 6;
        assert!(r.push(tail, now, 1500).is_err());
        assert!(
            matches!(r.push(last, now, 1500), Ok(None)),
            "IPv4 has a separate key"
        );
    }
    #[test]
    fn partial_overlap_and_atomic_fragment_isolation() {
        let now = Instant::now();
        let (first, mut tail, _) = fragments(true, 12);
        let mut r = assembler();
        assert!(matches!(r.push(first.clone(), now, 1500), Ok(None)));
        tail[42..44].copy_from_slice(&8u16.to_be_bytes());
        assert!(r.push(tail, now, 1500).is_err());
        assert!(r.push(first, now, 1500).is_err());
        let (first, last, whole) = fragments(true, 13);
        assert!(matches!(r.push(first.clone(), now, 1500), Ok(None)));
        let mut atomic = whole[..40].to_vec();
        atomic[6] = 44;
        atomic[4..6].copy_from_slice(&40u16.to_be_bytes());
        atomic.extend_from_slice(&[17, 0, 0, 0]);
        atomic.extend_from_slice(&13u32.to_be_bytes());
        atomic.extend_from_slice(&whole[40..]);
        assert!(matches!(r.push(atomic, now, 1500), Ok(Some(_))));
        assert!(matches!(r.push(last, now, 1500), Ok(Some(_))));
    }
}
