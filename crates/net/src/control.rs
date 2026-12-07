//! Local packet-too-big feedback. This is an adapter MTU, never a measured WAN PMTU.
use super::packet::{checksum, words};
use std::time::{Duration, Instant};
pub struct Limiter {
    at: Instant,
    used: u8,
}
impl Default for Limiter {
    fn default() -> Self {
        Self {
            at: Instant::now(),
            used: 0,
        }
    }
}
impl Limiter {
    pub fn admit(&mut self) -> bool {
        if self.at.elapsed() >= Duration::from_secs(1) {
            self.at = Instant::now();
            self.used = 0;
        }
        if self.used >= 16 {
            return false;
        }
        self.used += 1;
        true
    }
}
/// Caller must first validate the entire packet and its transport checksum.
pub fn too_big(packet: &[u8], mtu: usize) -> Option<Vec<u8>> {
    let v6 = packet.first()? >> 4 == 6;
    let header = if v6 {
        40
    } else {
        (packet[0] as usize & 15) * 4
    };
    if packet.len() < header {
        return None;
    }
    if v6 {
        let source = std::net::Ipv6Addr::from(<[u8; 16]>::try_from(&packet[8..24]).ok()?);
        let target = std::net::Ipv6Addr::from(<[u8; 16]>::try_from(&packet[24..40]).ok()?);
        if source.is_unspecified()
            || source.is_multicast()
            || target.is_unspecified()
            || target.is_multicast()
        {
            return None;
        }
    } else {
        let source = std::net::Ipv4Addr::from(<[u8; 4]>::try_from(&packet[12..16]).ok()?);
        let target = std::net::Ipv4Addr::from(<[u8; 4]>::try_from(&packet[16..20]).ok()?);
        if source.is_unspecified()
            || source.is_multicast()
            || source.is_broadcast()
            || target.is_unspecified()
            || target.is_multicast()
            || target.is_broadcast()
            || packet[6] & 0x40 == 0
        {
            return None;
        }
    }
    let outer = if v6 { 40 } else { 20 };
    let quote = packet.len().min(if v6 { 1232 } else { header + 8 });
    let mut out = vec![0; outer + 8 + quote];
    out[outer + 8..].copy_from_slice(&packet[..quote]);
    if v6 {
        out[0] = 0x60;
        out[6] = 58;
        out[7] = 64;
        out[4..6].copy_from_slice(&((8 + quote) as u16).to_be_bytes());
        out[8..24].copy_from_slice(&packet[24..40]);
        out[24..40].copy_from_slice(&packet[8..24]);
        out[40] = 2;
        out[44..48].copy_from_slice(&(mtu.max(1280) as u32).to_be_bytes());
        let check = checksum(&out[40..], words(&out[8..40]) + (8 + quote) as u32 + 58);
        out[42..44].copy_from_slice(&check.to_be_bytes());
    } else {
        out[0] = 0x45;
        out[8] = 64;
        out[9] = 1;
        let size = out.len() as u16;
        out[2..4].copy_from_slice(&size.to_be_bytes());
        out[12..16].copy_from_slice(&packet[16..20]);
        out[16..20].copy_from_slice(&packet[12..16]);
        out[20] = 3;
        out[21] = 4;
        out[26..28].copy_from_slice(&(mtu as u16).to_be_bytes());
        let check = checksum(&out[20..], 0);
        out[22..24].copy_from_slice(&check.to_be_bytes());
        let check = checksum(&out[..20], 0);
        out[10..12].copy_from_slice(&check.to_be_bytes());
    }
    Some(out)
}
#[cfg(test)]
mod tests;
