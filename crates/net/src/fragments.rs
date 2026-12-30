//! Conservative ingress reassembly, independent of sockets and protocol sessions.
//! Base IPv4/IPv6 headers only; overlapping/duplicate fragments retire the key.
use super::packet::checksum;
use passgo_core::client::IngressDrop as Drop;
use std::{
    collections::HashMap,
    time::{Duration, Instant},
};
const SLOTS: usize = 16;
const SOURCE_SLOTS: usize = 4;
// Safety bounds on short-lived deduplication metadata, independent of the
// number of live payload buffers. Unexpired keys are never evicted for space.
const RECORDS: usize = 1024;
const SOURCE_RECORDS: usize = 256;
const PARTS: usize = 32;
const TTL: Duration = Duration::from_secs(15);
pub(crate) const MAX: usize = 9000;

struct Entry {
    source: std::net::IpAddr,
    until: Instant,
    pending: Option<Box<Pending>>,
}
struct Pending {
    header: Vec<u8>,
    data: Vec<u8>,
    ranges: Vec<(usize, usize)>,
    end: Option<usize>,
}
// Charge both live reassembly and all admitted keys before creating an adapter.
// The map/key allowance includes growth slack; this is controlled buffer storage,
// not an estimate of allocator overhead or total process RSS.
pub(crate) const RESERVATION: usize = RECORDS
    * 2 * (std::mem::size_of::<(Vec<u8>, Entry)>() + 37 + 1)
    + SLOTS * (std::mem::size_of::<Pending>() + MAX + PARTS * std::mem::size_of::<(usize, usize)>())
    // Normalization/completion can temporarily coexist with the source packet.
    + 2 * MAX;
#[derive(Default)]
pub struct Reassembler {
    entries: HashMap<Vec<u8>, Entry>,
    next_expiry: Option<Instant>,
}
impl Reassembler {
    pub fn has_pending(&self) -> bool {
        !self.entries.is_empty()
    }
    pub fn expire(&mut self, now: Instant) -> usize {
        // Retirement never renews a key or turns its expiry into a timeout.
        if self.next_expiry.is_none_or(|until| until > now) {
            return 0;
        }
        let mut expired = 0;
        self.entries.retain(|_, e| {
            if e.until > now {
                true
            } else {
                expired += usize::from(e.pending.is_some());
                false
            }
        });
        self.next_expiry = self.entries.values().map(|e| e.until).min();
        expired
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
                && let Some(entry) = self.entries.get_mut(&key)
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
        if !self.entries.contains_key(&key) {
            let (mut active, mut source_active, mut source_records) = (0, 0, 0);
            for entry in self.entries.values() {
                active += usize::from(entry.pending.is_some());
                if entry.source == source {
                    source_records += 1;
                    source_active += usize::from(entry.pending.is_some());
                }
            }
            // Reserve a deduplication record at first acceptance. Completing or
            // rejecting this key releases its payload, but cannot permit replay.
            if active >= SLOTS
                || source_active >= SOURCE_SLOTS
                || self.entries.len() >= RECORDS
                || source_records >= SOURCE_RECORDS
            {
                return Err(Drop::FragmentLimit);
            }
            let until = now + TTL;
            self.entries.insert(
                key.clone(),
                Entry {
                    source,
                    until,
                    pending: Some(Box::new(Pending {
                        header: header.clone(),
                        data: vec![0; MAX - header.len()],
                        ranges: Vec::with_capacity(PARTS),
                        end: None,
                    })),
                },
            );
            self.next_expiry = Some(self.next_expiry.map_or(until, |old| old.min(until)));
        }
        let entry = self.entries.get_mut(&key).ok_or(Drop::PacketFragment)?;
        let Some(pending) = entry.pending.as_mut() else {
            return Err(Drop::PacketFragment);
        };
        if pending.header != header
            || pending.ranges.len() >= PARTS
            || pending
                .ranges
                .iter()
                .any(|(start, stop)| offset < *stop && end > *start)
            || pending
                .end
                .is_some_and(|last| end > last || !more && end != last || more && end >= last)
            || !more && pending.ranges.iter().any(|(_, stop)| *stop >= end)
        {
            entry.pending = None;
            return Err(Drop::PacketFragment);
        }
        pending.data[offset..end].copy_from_slice(body);
        pending.ranges.push((offset, end));
        if !more {
            pending.end = Some(end);
        }
        if pending.end != Some(pending.ranges.iter().map(|(a, b)| b - a).sum()) {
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
            let mut r = Reassembler::default();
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
            let mut r = Reassembler::default();
            assert!(matches!(r.push(first.clone(), now, 1500), Ok(None)));
            assert!(r.push(first.clone(), now, 1500).is_err());
            assert!(r.push(last, now, 1500).is_err());
            assert_eq!(r.expire(now + TTL), 0);
            for id in 0..SLOTS {
                assert!(matches!(
                    r.push(source(fragments(v6, id as u16).0, id as u8), now, 1500),
                    Ok(None)
                ));
            }
            assert!(matches!(
                r.push(fragments(v6, 99).0, now, 1500),
                Err(Drop::FragmentLimit)
            ));
            assert_eq!(r.expire(now + TTL), SLOTS);
            assert!(matches!(r.push(first, now + TTL, 1500), Ok(None)));
        }
    }
    fn source(mut packet: Vec<u8>, source: u8) -> Vec<u8> {
        if packet[0] >> 4 == 4 {
            packet[15] = source;
            packet[10..12].fill(0);
            let sum = checksum(&packet[..20], 0);
            packet[10..12].copy_from_slice(&sum.to_be_bytes());
        } else {
            packet[23] = source;
        }
        packet
    }
    #[test]
    fn completed_keys_release_active_slots_and_keep_bounded_deduplication() {
        for v6 in [false, true] {
            let now = Instant::now();
            let mut r = Reassembler::default();
            for id in 0..SOURCE_RECORDS {
                let (first, last, _) = fragments(v6, id as u16);
                assert!(matches!(r.push(first, now, 1500), Ok(None)));
                assert!(matches!(r.push(last, now, 1500), Ok(Some(_))));
            }
            assert!(r.entries.values().all(|e| e.pending.is_none()));
            let extra = fragments(v6, SOURCE_RECORDS as u16).0;
            assert!(matches!(
                r.push(extra.clone(), now, 1500),
                Err(Drop::FragmentLimit)
            ));
            assert!(matches!(
                r.push(source(extra.clone(), 42), now, 1500),
                Ok(None)
            ));
            assert_eq!(r.entries.len(), SOURCE_RECORDS + 1);
            assert!(
                r.push(fragments(v6, 0).0, now + TTL - Duration::from_secs(1), 1500)
                    .is_err()
            );
            assert_eq!(r.expire(now + TTL), 1);
            assert!(matches!(r.push(extra, now + TTL, 1500), Ok(None)));
        }
    }
    #[test]
    fn live_source_quota_is_separate_from_retired_records() {
        for v6 in [false, true] {
            let now = Instant::now();
            let mut r = Reassembler::default();
            for id in 0..SOURCE_SLOTS {
                assert!(matches!(
                    r.push(fragments(v6, id as u16).0, now, 1500),
                    Ok(None)
                ));
            }
            let (first, last, _) = fragments(v6, SOURCE_SLOTS as u16);
            assert!(matches!(
                r.push(first.clone(), now, 1500),
                Err(Drop::FragmentLimit)
            ));
            // Overlap retires one active allocation without forgetting the key.
            assert!(r.push(fragments(v6, 0).0, now, 1500).is_err());
            assert!(matches!(r.push(first, now, 1500), Ok(None)));
            assert!(matches!(r.push(last, now, 1500), Ok(Some(_))));
            assert!(r.push(fragments(v6, 0).1, now, 1500).is_err());
            assert_eq!(r.expire(now + TTL), SOURCE_SLOTS - 1);
        }
    }
    #[test]
    fn full_deduplication_table_never_evicts_or_blocks_existing_assemblies() {
        for v6 in [false, true] {
            let now = Instant::now();
            let mut r = Reassembler::default();
            let mut tail = None;
            for id in 0..RECORDS {
                let (first, last, _) = fragments(v6, id as u16);
                let address = (id / SOURCE_RECORDS) as u8;
                assert!(matches!(
                    r.push(source(first, address), now, 1500),
                    Ok(None)
                ));
                if id + 1 == RECORDS {
                    tail = Some(source(last, address));
                } else {
                    assert!(matches!(
                        r.push(source(last, address), now, 1500),
                        Ok(Some(_))
                    ));
                }
            }
            let extra = source(fragments(v6, RECORDS as u16).0, 99);
            assert!(matches!(
                r.push(extra.clone(), now, 1500),
                Err(Drop::FragmentLimit)
            ));
            assert!(r.push(source(fragments(v6, 0).0, 0), now, 1500).is_err());
            assert!(matches!(
                r.push(tail.expect("active tail"), now, 1500),
                Ok(Some(_))
            ));
            assert_eq!(r.entries.len(), RECORDS);
            assert_eq!(r.expire(now + TTL), 0);
            assert!(!r.has_pending());
            assert!(matches!(r.push(extra, now + TTL, 1500), Ok(None)));
        }
    }
    #[test]
    fn checksum_and_header_conflicts_never_create_flows() {
        let now = Instant::now();
        let mut r = Reassembler::default();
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
        let mut r = Reassembler::default();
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
