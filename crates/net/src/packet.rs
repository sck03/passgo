//! Validate before flow allocation; only padding-only IPv6 extensions are normalized.
use passgo_core::client::IngressDrop as Drop;
pub fn prepare(packet: &mut Vec<u8>, mtu: usize) -> Result<(), Drop> {
    if packet.len() < 20 || packet.len() > 9000 {
        return Err(Drop::PacketMalformed);
    }
    let (header, protocol, sum) = match packet[0] >> 4 {
        4 => {
            let header = (packet[0] as usize & 15) * 4;
            if header < 20
                || header > packet.len()
                || u16::from_be_bytes([packet[2], packet[3]]) as usize != packet.len()
            {
                return Err(Drop::PacketMalformed);
            }
            if checksum(&packet[..header], 0) != 0 {
                return Err(Drop::PacketChecksum);
            }
            if u16::from_be_bytes([packet[6], packet[7]]) & 0x3fff != 0 {
                return Err(Drop::PacketFragment);
            }
            (
                header,
                packet[9],
                words(&packet[12..20]) + packet[9] as u32 + (packet.len() - header) as u32,
            )
        }
        6 => {
            if packet.len() < 40
                || u16::from_be_bytes([packet[4], packet[5]]) as usize + 40 != packet.len()
            {
                return Err(Drop::PacketMalformed);
            }
            let (mut header, mut next, mut count) = (40, packet[6], 0);
            while matches!(next, 0 | 60) {
                count += 1;
                if count > 2 || next == 0 && header != 40 || header + 2 > packet.len() {
                    return Err(Drop::PacketExtension);
                }
                let end = header + (packet[header + 1] as usize + 1) * 8;
                if end > packet.len() || end > 296 {
                    return Err(Drop::PacketExtension);
                }
                let mut at = header + 2;
                while at < end {
                    match packet[at] {
                        0 => at += 1,
                        1 if at + 2 <= end => {
                            let stop = at + 2 + packet[at + 1] as usize;
                            if stop > end || packet[at + 2..stop].iter().any(|v| *v != 0) {
                                return Err(Drop::PacketExtension);
                            }
                            at = stop;
                        }
                        _ => return Err(Drop::PacketExtension),
                    }
                }
                next = packet[header];
                header = end;
            }
            if next == 44 {
                return Err(Drop::PacketFragment);
            }
            if matches!(next, 43 | 50 | 51 | 59 | 135) {
                return Err(Drop::PacketExtension);
            }
            (
                header,
                next,
                words(&packet[8..40]) + (packet.len() - header) as u32 + next as u32,
            )
        }
        _ => return Err(Drop::PacketMalformed),
    };
    let body = &packet[header..];
    match protocol {
        6 => {
            if body.len() < 20 || (body[12] >> 4) as usize * 4 > body.len() || body[12] >> 4 < 5 {
                return Err(Drop::PacketMalformed);
            }
        }
        17 => {
            if body.len() < 8 || u16::from_be_bytes([body[4], body[5]]) as usize != body.len() {
                return Err(Drop::PacketMalformed);
            }
        }
        // No remote ICMP forwarding or synthetic echo success. Errors cannot update
        // another proxy association's MTU from an unauthenticated quoted tuple.
        1 | 58 => return Err(Drop::PacketControl),
        _ => return Err(Drop::PacketProtocol),
    }
    if !(protocol == 17 && packet[0] >> 4 == 4 && body[6..8] == [0, 0]) && checksum(body, sum) != 0
    {
        return Err(Drop::PacketChecksum);
    }
    if packet.len() > mtu {
        return Err(Drop::PacketMtu);
    }
    if packet[0] >> 4 == 6 && header > 40 {
        packet.copy_within(header.., 40);
        packet.truncate(packet.len() - (header - 40));
        let payload = (packet.len() - 40) as u16;
        packet[4..6].copy_from_slice(&payload.to_be_bytes());
        packet[6] = protocol;
    }
    Ok(())
}
pub(super) fn words(bytes: &[u8]) -> u32 {
    let (chunks, remainder) = bytes.as_chunks::<2>();
    chunks
        .iter()
        .map(|c| u16::from_be_bytes(*c) as u32)
        .sum::<u32>()
        + remainder.first().map_or(0, |b| (*b as u32) << 8)
}
pub(super) fn checksum(bytes: &[u8], sum: u32) -> u16 {
    let mut sum = sum + words(bytes);
    while sum > 0xffff {
        sum = (sum & 0xffff) + (sum >> 16);
    }
    !(sum as u16)
}
