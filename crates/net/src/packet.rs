//! Reject fragmented, truncated and corrupt ingress before allocating flow state.
pub fn valid(packet: &[u8], mtu: usize) -> bool {
    if packet.len() > mtu || packet.len() < 20 {
        return false;
    }
    let (header, protocol, mut sum) = match packet[0] >> 4 {
        4 => {
            let header = (packet[0] as usize & 15) * 4;
            if header < 20
                || header > packet.len()
                || u16::from_be_bytes([packet[2], packet[3]]) as usize != packet.len()
                || u16::from_be_bytes([packet[6], packet[7]]) & 0x3fff != 0
                || checksum(&packet[..header], 0) != 0
            {
                return false;
            }
            let sum = words(&packet[12..20]) + packet[9] as u32 + (packet.len() - header) as u32;
            (header, packet[9], sum)
        }
        6 => {
            if packet.len() < 40
                || u16::from_be_bytes([packet[4], packet[5]]) as usize + 40 != packet.len()
            {
                return false;
            }
            (
                40,
                packet[6],
                words(&packet[8..40]) + (packet.len() - 40) as u32 + packet[6] as u32,
            )
        }
        _ => return false,
    };
    let body = &packet[header..];
    match protocol {
        6 => {
            if body.len() < 20 || (body[12] >> 4) as usize * 4 > body.len() || body[12] >> 4 < 5 {
                return false;
            }
        }
        17 => {
            if body.len() < 8 || u16::from_be_bytes([body[4], body[5]]) as usize != body.len() {
                return false;
            }
            if body[6..8] == [0, 0] && packet[0] >> 4 == 4 {
                return true;
            }
        }
        _ => return false,
    }
    sum += words(body);
    fold(sum) == 0xffff
}
fn words(bytes: &[u8]) -> u32 {
    let mut s = 0;
    let (chunks, remainder) = bytes.as_chunks::<2>();
    for c in chunks {
        s += u16::from_be_bytes([c[0], c[1]]) as u32;
    }
    if let Some(&b) = remainder.first() {
        s += (b as u32) << 8;
    }
    s
}
fn fold(mut sum: u32) -> u16 {
    while sum > 0xffff {
        sum = (sum & 0xffff) + (sum >> 16);
    }
    sum as u16
}
fn checksum(bytes: &[u8], sum: u32) -> u16 {
    !fold(sum + words(bytes))
}
