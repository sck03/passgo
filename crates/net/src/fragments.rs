//! Conservative ingress reassembly, independent of sockets and protocol sessions.
//! Base IPv4/IPv6 headers only; overlapping/duplicate fragments retire the key.
use super::packet::checksum;
use passgo_core::client::IngressDrop as Drop;
use std::time::{Duration, Instant};
const SLOTS: usize = 16;
const SOURCE_SLOTS: usize = 4;
const PARTS: usize = 32;
const TTL: Duration = Duration::from_secs(15);
pub(crate) const MAX: usize = 9000;

struct Entry {
    key: Vec<u8>,
    source: std::net::IpAddr,
    header: Vec<u8>,
    until: Instant,
    data: Vec<u8>,
    ranges: Vec<(usize, usize)>,
    end: Option<usize>,
    retired: bool,
}
impl Entry {
    fn retire(&mut self) {
        self.retired = true;
        self.data = Vec::new();
        self.ranges = Vec::new();
    }
}
#[derive(Default)]
pub struct Reassembler {
    entries: Vec<Entry>,
}
impl Reassembler {
    pub fn has_pending(&self) -> bool {
        !self.entries.is_empty()
    }
    pub fn expire(&mut self, now: Instant) -> usize {
        // Equal TTL, monotonic insertion order; retirement never renews an entry.
        if self.entries.first().is_none_or(|entry| entry.until > now) {
            return 0;
        }
        let mut expired = 0;
        self.entries.retain(|e| {
            if e.until > now {
                true
            } else {
                expired += usize::from(!e.retired);
                false
            }
        });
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
                && let Some(entry) = self.entries.iter_mut().find(|e| e.key == key)
            {
                entry.retire();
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
        let index = match self.entries.iter().position(|e| e.key == key) {
            Some(index) => index,
            None => {
                // Retired keys count too: completing or overlapping packets cannot
                // churn one source's quota or evict another source's active work.
                if self.entries.len() >= SLOTS
                    || self.entries.iter().filter(|e| e.source == source).count() >= SOURCE_SLOTS
                {
                    return Err(Drop::FragmentLimit);
                }
                self.entries.push(Entry {
                    key,
                    source,
                    header: header.clone(),
                    until: now + TTL,
                    data: vec![0; MAX - header.len()],
                    ranges: Vec::with_capacity(PARTS),
                    end: None,
                    retired: false,
                });
                self.entries.len() - 1
            }
        };
        let entry = &mut self.entries[index];
        if entry.retired {
            return Err(Drop::PacketFragment);
        }
        if entry.header != header
            || entry.ranges.len() >= PARTS
            || entry
                .ranges
                .iter()
                .any(|(start, stop)| offset < *stop && end > *start)
            || entry
                .end
                .is_some_and(|last| end > last || !more && end != last || more && end >= last)
            || !more && entry.ranges.iter().any(|(_, stop)| *stop >= end)
        {
            entry.retire();
            return Err(Drop::PacketFragment);
        }
        entry.data[offset..end].copy_from_slice(body);
        entry.ranges.push((offset, end));
        if !more {
            entry.end = Some(end);
        }
        if entry.end != Some(entry.ranges.iter().map(|(a, b)| b - a).sum()) {
            return Ok(None);
        }
        let end = entry.end.ok_or(Drop::PacketFragment)?;
        if version == 4 {
            let length = header.len() + end;
            header[2..4].copy_from_slice(&(length as u16).to_be_bytes());
            let sum = checksum(&header, 0);
            header[10..12].copy_from_slice(&sum.to_be_bytes());
        } else {
            header[4..6].copy_from_slice(&(end as u16).to_be_bytes());
        }
        header.extend_from_slice(&entry.data[..end]);
        entry.retire(); // Late fragments cannot replay a completed UDP payload.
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
    fn source_quota_includes_retired_keys_and_releases_on_expiry() {
        for v6 in [false, true] {
            let now = Instant::now();
            let mut r = Reassembler::default();
            for id in 0..SOURCE_SLOTS {
                let (first, last, _) = fragments(v6, id as u16);
                assert!(matches!(r.push(first, now, 1500), Ok(None)));
                assert!(matches!(r.push(last, now, 1500), Ok(Some(_))));
            }
            let extra = fragments(v6, 99).0;
            assert!(matches!(
                r.push(extra.clone(), now, 1500),
                Err(Drop::FragmentLimit)
            ));
            assert!(matches!(
                r.push(source(extra.clone(), 42), now, 1500),
                Ok(None)
            ));
            assert_eq!(r.entries.len(), SOURCE_SLOTS + 1);
            assert_eq!(r.expire(now + TTL), 1);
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
