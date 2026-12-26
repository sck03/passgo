use super::*;

#[test]
fn two_erased_sources_recover_exact_lengths_and_tcp_order() {
    let now = Instant::now();
    let mut encoder = Encoder::default();
    let mut receiver = Receiver::new(Kind::Tcp, 256 * 1024, now);
    let mut originals = Vec::new();
    let mut expected = Vec::new();
    let mut delivered = Vec::new();
    let mut offset = 0;
    for index in 0..8 {
        let bytes = vec![index as u8 + 1; if index == 4 { 17 } else { 500 }];
        originals.push(
            encoder
                .source(offset, 0, bytes.len(), bytes.clone().into())
                .expect("source"),
        );
        offset += bytes.len() as u64;
        expected.extend_from_slice(&bytes);
    }
    for (index, frame) in originals.iter().enumerate() {
        if index != 2 && index != 4 {
            for (_, bytes) in receiver.input(frame, now).expect("original").data {
                delivered.extend_from_slice(&bytes);
            }
        }
    }
    for code in encoder.codes() {
        for (_, bytes) in receiver.input(&code, now).expect("repair").data {
            delivered.extend_from_slice(&bytes);
        }
    }
    assert_eq!(delivered, expected);
    assert!(
        receiver
            .input(&originals[2], now)
            .expect("late original")
            .data
            .is_empty()
    );
}

#[test]
fn fragmented_udp_recovers_once_and_expired_fragments_cannot_reopen_a_packet() {
    let now = Instant::now();
    let mut encoder = Encoder::default();
    let mut receiver = Receiver::new(Kind::Udp, 256 * 1024, now);
    let first = encoder
        .source(0, 0, 1200, vec![7; 600].into())
        .expect("first");
    let second = encoder
        .source(0, 600, 1200, vec![9; 600].into())
        .expect("second");
    assert!(
        receiver
            .input(&second, now)
            .expect("partial")
            .packets
            .is_empty()
    );
    for id in 1..=6 {
        let frame = encoder
            .source(id, 0, 600, vec![id as u8; 600].into())
            .expect("other");
        receiver.input(&frame, now).expect("other packet");
    }
    let mut recovered = Vec::new();
    for code in encoder.codes() {
        recovered.extend(receiver.input(&code, now).expect("code").packets);
    }
    let packet = recovered
        .iter()
        .find(|(id, _)| *id == 0)
        .expect("reassembled");
    assert_eq!(packet.1.len(), 1200);
    assert!(packet.1[..600].iter().all(|byte| *byte == 7));
    assert!(packet.1[600..].iter().all(|byte| *byte == 9));
    assert!(
        receiver
            .input(&first, now)
            .expect("late original")
            .packets
            .is_empty()
    );
    let mut expired = Receiver::new(Kind::Udp, 256 * 1024, now);
    expired.input(&first, now).expect("first fragment");
    assert!(expired.tick(now + Duration::from_millis(200)).is_none());
    assert!(
        expired
            .input(&second, now + Duration::from_millis(201))
            .expect("expired fragment")
            .packets
            .is_empty()
    );
}

#[test]
fn tcp_manifest_discovers_total_loss_and_reliable_fill_is_not_duplicated() {
    let now = Instant::now();
    let mut receiver = Receiver::new(Kind::Tcp, 65536, now);
    receiver
        .input(&Frame::new(Protocol::Mosaic, "MAP", vec![V::U(1024)]), now)
        .expect("map");
    let need = receiver
        .tick(now + Duration::from_millis(31))
        .expect("need");
    assert_eq!(need.uint(0).expect("offset"), 0);
    assert_eq!(need.uint(1).expect("length"), 1024);
    let data = Bytes::from(vec![3; 1024]);
    assert_eq!(
        receiver.reliable(0, data.clone()).expect("fill").data.len(),
        1
    );
    assert!(
        receiver
            .reliable(0, data)
            .expect("duplicate fill")
            .data
            .is_empty()
    );
    receiver.finish(1024).expect("fin");
    assert!(receiver.finish(1023).is_err());
}

#[test]
fn invalid_windows_metadata_and_overlapping_fragments_fail_before_delivery() {
    let now = Instant::now();
    let mut encoder = Encoder::default();
    let mut tcp = Receiver::new(Kind::Tcp, 65536, now);
    let invalid = encoder
        .source(65000, 0, 600, vec![0; 600].into())
        .expect("frame");
    assert!(tcp.input(&invalid, now).is_err());
    let mut udp = Receiver::new(Kind::Udp, 65536, now);
    let first = encoder
        .source(0, 0, 1200, vec![1; 600].into())
        .expect("first");
    udp.input(&first, now).expect("first fragment");
    let overlap = encoder
        .source(0, 500, 1200, vec![2; 700].into())
        .expect("overlap");
    assert!(udp.input(&overlap, now).is_err());
    let oversized = Frame::new(
        Protocol::Mosaic,
        "CODE",
        vec![
            V::U(0),
            V::U(0),
            V::A(vec![V::Null; 17]),
            V::B(Bytes::new()),
        ],
    );
    assert!(udp.reservation(&oversized).is_err());
}

#[test]
fn coding_windows_overlap_without_delaying_originals() {
    let mut encoder = Encoder::default();
    let mut starts = Vec::new();
    for id in 0..24 {
        let original = encoder
            .source(id * 512, 0, 512, vec![id as u8; 512].into())
            .expect("immediate original");
        assert_eq!(original.uint(0).expect("id"), id);
        let codes = encoder.codes();
        if let Some(code) = codes.first() {
            starts.push(code.uint(0).expect("base"));
        }
    }
    assert_eq!(starts, vec![0, 0, 8]);
}
