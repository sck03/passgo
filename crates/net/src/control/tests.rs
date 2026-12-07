use super::*;
use crate::packet::prepare;
use passgo_core::client::IngressDrop;
fn packet(v6: bool, length: usize) -> Vec<u8> {
    let mut out = Vec::new();
    if v6 {
        etherparse::PacketBuilder::ipv6([1; 16], [2; 16], 64)
            .udp(1000, 2000)
            .write(&mut out, &vec![7; length])
            .expect("packet");
    } else {
        etherparse::PacketBuilder::ipv4([10, 0, 0, 2], [10, 0, 0, 3], 64)
            .udp(1000, 2000)
            .write(&mut out, &vec![7; length])
            .expect("packet");
        out[6] |= 0x40;
        out[10..12].fill(0);
        let c = checksum(&out[..20], 0);
        out[10..12].copy_from_slice(&c.to_be_bytes());
    }
    out
}
#[test]
fn bounded_mtu_feedback_and_corrupt_packet_rejection() {
    for v6 in [false, true] {
        let mut original = packet(v6, 1400);
        assert!(matches!(
            prepare(&mut original, 1280),
            Err(IngressDrop::PacketMtu)
        ));
        let reply = too_big(&original, 1280).expect("feedback");
        assert!(reply.len() <= 1280);
        if v6 {
            assert_eq!(&reply[44..48], &1280u32.to_be_bytes());
            assert_eq!(
                checksum(
                    &reply[40..],
                    words(&reply[8..40]) + (reply.len() - 40) as u32 + 58
                ),
                0
            );
        } else {
            assert_eq!(&reply[26..28], &1280u16.to_be_bytes());
            assert_eq!(checksum(&reply[..20], 0), 0);
            assert_eq!(checksum(&reply[20..], 0), 0);
        }
        *original.last_mut().expect("payload") ^= 1;
        assert!(matches!(
            prepare(&mut original, 1280),
            Err(IngressDrop::PacketChecksum)
        ));
    }
    let mut limit = Limiter::default();
    for _ in 0..16 {
        assert!(limit.admit());
    }
    assert!(!limit.admit());
}
#[test]
fn padding_extensions_are_normalized_fragments_and_options_fail_closed() {
    let original = packet(true, 16);
    let mut padded = original.clone();
    padded.splice(40..40, [17, 0, 1, 4, 0, 0, 0, 0]);
    padded[6] = 0;
    let len = (padded.len() - 40) as u16;
    padded[4..6].copy_from_slice(&len.to_be_bytes());
    let mut invalid = padded.clone();
    invalid[42] = 5;
    assert!(matches!(
        prepare(&mut invalid, 1500),
        Err(IngressDrop::PacketExtension)
    ));
    assert!(prepare(&mut padded, 1500).is_ok());
    assert_eq!(padded, original);
    padded[6] = 44;
    assert!(matches!(
        prepare(&mut padded, 1500),
        Err(IngressDrop::PacketFragment)
    ));
    let mut v4 = packet(false, 16);
    v4[6] |= 0x20;
    v4[10..12].fill(0);
    let c = checksum(&v4[..20], 0);
    v4[10..12].copy_from_slice(&c.to_be_bytes());
    assert!(matches!(
        prepare(&mut v4, 1500),
        Err(IngressDrop::PacketFragment)
    ));
}
#[test]
fn no_icmp_reflection_for_multicast_or_unfragmentable_v4_without_df() {
    let mut p = packet(false, 1400);
    p[6] = 0;
    assert!(too_big(&p, 1280).is_none());
    let mut p = packet(true, 1400);
    p[8] = 0xff;
    assert!(too_big(&p, 1280).is_none());
}
