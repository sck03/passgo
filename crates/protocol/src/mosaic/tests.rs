use super::*;

#[test]
fn source_and_worst_case_overlapping_code_fit_the_native_budget() {
    for mtu in [1024, 1190, 1240, 1440, 9216, MAX_PACKET + 512] {
        let payload = payload_limit(mtu);
        assert!((MIN_FRAGMENT..=MAX_PACKET).contains(&payload));
        let mut tx = Encoder::udp();
        tx.next = crate::MAX_COUNTER - SOURCES as u64;
        tx.interval = SOURCES;
        for i in 0..SOURCES {
            let offset = MAX_PACKET - payload;
            let frame = tx
                .source(
                    crate::MAX_COUNTER - i as u64,
                    offset,
                    MAX_PACKET,
                    Bytes::from(vec![i as u8; payload]),
                )
                .expect("source");
            assert!(frame.prepare().expect("source size").body_len() <= mtu);
        }
        let rows = tx.codes_if(|| true);
        assert_eq!(rows.len(), 2);
        for row in rows {
            assert!(row.encode().expect("code").len() <= mtu);
        }
    }
    assert_eq!(payload_limit(0), 0);
}

#[test]
fn originals_can_precede_maps_across_batches_and_a_missing_tail_is_filled_once() {
    let now = Instant::now();
    let mut rx = Receiver::new(Kind::Tcp, 1 << 20, now);
    let mut tx = Encoder::default();
    let original = |tx: &mut Encoder, at, part| {
        tx.source(at, 0, 2, Bytes::from_static(part))
            .expect("original")
    };
    let a = original(&mut tx, 0, b"ab");
    let b = original(&mut tx, 2, b"cd");
    let c = original(&mut tx, 4, b"ef");
    assert!(rx.input(&b, now).expect("reordering").data.is_empty());
    let ready = rx.input(&a, now).expect("prefix");
    assert_eq!(
        ready.data,
        vec![
            (0, Bytes::from_static(b"ab")),
            (2, Bytes::from_static(b"cd"))
        ]
    );
    rx.announce(2, now).expect("earlier MAP");
    rx.announce(4, now).expect("current MAP");
    let later = now + Duration::from_millis(100);
    assert!(rx.needs(later).is_empty());
    rx.announce(6, later).expect("entire batch lost");
    rx.finish(6).expect("FIN");
    assert!(rx.needs(later).is_empty());
    let due = later + Duration::from_millis(31);
    let needs = rx.needs(due);
    assert_eq!(needs.len(), 1);
    assert_eq!(needs[0].uint(0).expect("offset"), 4);
    assert_eq!(needs[0].uint(1).expect("length"), 2);
    assert!(rx.needs(due + Duration::from_secs(1)).is_empty());
    let tail = rx.reliable(4, Bytes::from_static(b"ef")).expect("fill");
    assert_eq!(tail.data, vec![(4, Bytes::from_static(b"ef"))]);
    assert!(rx.input(&c, due).expect("late source").data.is_empty());
    assert!(!rx.pending());
}

#[test]
fn a_new_map_waits_for_in_flight_sources_and_never_extends_a_known_gap() {
    let start = Instant::now();
    let now = start + Duration::from_secs(3);
    let rtt = Duration::from_millis(8);
    let mut rx = Receiver::new(Kind::Tcp, 1 << 20, start);
    rx.set_rtt(rtt);
    rx.announce(1024, now).expect("late first MAP");
    assert!(rx.needs(now).is_empty());
    assert_eq!(rx.deadline(), Some(now + rtt));
    let mut tx = Encoder::default();
    let source = tx
        .source(512, 0, 512, Bytes::from(vec![1; 512]))
        .expect("source");
    rx.input(&source, now + rtt / 2).expect("out of order");
    rx.announce(2048, now + rtt / 2).expect("new tail");
    let needs = rx.needs(now + rtt);
    assert_eq!(needs.len(), 1);
    assert_eq!(needs[0].uint(0).expect("offset"), 0);
    assert_eq!(needs[0].uint(1).expect("length"), 512);
    let out = rx.reliable(0, Bytes::from(vec![0; 512])).expect("fill");
    assert_eq!(out.data.len(), 2);
    let needs = rx.needs(now + rtt * 2);
    assert_eq!(needs.len(), 1);
    assert_eq!(needs[0].uint(0).expect("offset"), 1024);
    assert_eq!(needs[0].uint(1).expect("length"), 1024);
    assert!(rx.needs(now + rtt * 3).is_empty());
    let tail = tx
        .source(1024, 0, 1024, Bytes::from(vec![2; 1024]))
        .expect("tail");
    assert_eq!(
        rx.input(&tail, now + rtt * 3).expect("original").data.len(),
        1
    );
    assert!(
        rx.reliable(1024, Bytes::from(vec![2; 1024]))
            .expect("late fill")
            .data
            .is_empty()
    );
    assert!(!rx.pending());
}

#[test]
fn completed_udp_windows_drop_history_at_idle_without_losing_dense_overlap() {
    let now = Instant::now();
    for eligible in [false, true] {
        for only in [0, 1] {
            let mut tx = Encoder::udp();
            tx.observe(crate::folio::PathSample {
                sent_packets: 80,
                lost_packets: 2,
                rtt: Duration::from_millis(160),
                min_rtt: Duration::from_millis(160),
                datagram_mtu: 1200,
            });
            let mut rx = Receiver::new(Kind::Udp, 256 * 1024, now);
            rx.set_rtt(Duration::from_millis(160));
            let next = |encoder: &mut Encoder, index: u64| {
                let size = [0, 1, 512, 900][index as usize % 4];
                encoder
                    .source(index, 0, size, Bytes::from(vec![index as u8; size]))
                    .expect("source")
            };
            for index in 0..8 {
                let source = next(&mut tx, index);
                assert_eq!(
                    rx.input(&source, now).expect("dense source").packets.len(),
                    1
                );
                let rows = tx.codes_if(|| eligible);
                if eligible && index == 7 {
                    assert_eq!(rows[0].uint(0).expect("overlapping start"), 0);
                    assert_eq!(
                        rows[0].get(2).expect("metadata").a().expect("array").len(),
                        8
                    );
                }
            }
            assert!(!tx.pending_udp(), "exact coding boundary");
            assert!(
                tx.flush_udp_codes_if(|| panic!("idle must not emit a row"))
                    .is_empty()
            );
            let at = now + Duration::from_secs(1);
            rx.expire(at);
            let missing = if only == 0 { 8 } else { 10 };
            let mut held = None;
            let mut rows = Vec::new();
            for index in 8..12 {
                let source = next(&mut tx, index);
                assert_eq!(source.uint(0).expect("monotonic ID"), index);
                if index == missing {
                    held = Some(source);
                } else {
                    assert_eq!(
                        rx.input(&source, at).expect("new original").packets.len(),
                        1
                    );
                }
                rows = tx.codes_if(|| true);
            }
            let expected = if missing == 8 {
                Bytes::new()
            } else {
                Bytes::from(vec![10; 512])
            };
            assert_eq!(
                rx.input(&rows[only], at)
                    .expect("one independent row")
                    .packets,
                vec![(missing, expected)],
                "old eligible={eligible}, row={only}"
            );
            assert_eq!(rows[only].uint(0).expect("independent window"), 8);
            for late in [held.expect("held"), rows[only].clone()] {
                assert!(rx.input(&late, at).expect("late").packets.is_empty());
            }
        }
    }
}

#[test]
fn sparse_udp_tail_after_a_dense_interval_avoids_expired_dependencies() {
    let now = Instant::now();
    let mut encoder = Encoder::udp();
    let mut receiver = Receiver::new(Kind::Udp, 256 * 1024, now);
    receiver.set_rtt(Duration::from_millis(160));
    for index in 0..8 {
        let source = encoder
            .source(index, 0, 512, Bytes::from(vec![index as u8; 512]))
            .expect("dense source");
        assert_eq!(
            receiver
                .input(&source, now)
                .expect("original")
                .packets
                .len(),
            1
        );
    }
    let dense = encoder.codes_if(|| true);
    assert_eq!(dense.len(), 2);
    assert!(
        receiver
            .input(&dense[0], now)
            .expect("dense row")
            .packets
            .is_empty()
    );
    assert!(!encoder.pending_udp());
    let at = now + Duration::from_secs(1);
    let data = Bytes::from_static(b"tail");
    let original = encoder
        .source(8, 0, data.len(), data.clone())
        .expect("tail");
    let codes = encoder.flush_udp_codes_if(|| true);
    assert_eq!(
        receiver.input(&codes[0], at).expect("one tail row").packets,
        vec![(8, data)]
    );
    assert!(
        receiver
            .input(&original, at)
            .expect("late original")
            .packets
            .is_empty()
    );
}

#[test]
fn sparse_udp_repair_survives_expired_history_with_one_row_and_no_replay() {
    let now = Instant::now();
    let mut encoder = Encoder::udp();
    let mut receiver = Receiver::new(Kind::Udp, 256 * 1024, now);
    receiver.set_rtt(Duration::from_millis(160));
    let mut delivered = Vec::new();
    let mut expected = Vec::new();
    for index in 0..40 {
        let at = now + Duration::from_millis(index * 180);
        let size = [0, 1, 512, 900][index as usize % 4];
        let data = Bytes::from(vec![index as u8; size]);
        let original = encoder
            .source(index, 0, size, data.clone())
            .expect("original");
        expected.push((index, data));
        if index % 7 != 4 {
            delivered.extend(receiver.input(&original, at).expect("original").packets);
        }
        let repair_at = at + Duration::from_millis(5);
        let codes = encoder.flush_udp_codes_if(|| true);
        let code = codes.first().expect("one available repair row");
        delivered.extend(receiver.input(code, repair_at).expect("repair").packets);
        assert_eq!(delivered, expected, "sparse message {index}");
        assert!(
            receiver
                .input(code, repair_at + Duration::from_millis(1))
                .expect("duplicate repair")
                .packets
                .is_empty()
        );
        assert!(
            receiver
                .input(&original, repair_at + Duration::from_millis(2))
                .expect("late original")
                .packets
                .is_empty()
        );
        assert!(encoder.flush_udp_codes_if(|| true).is_empty());
    }
}

#[test]
fn suppressed_sparse_udp_repair_does_not_poison_the_next_interval() {
    let now = Instant::now();
    let mut encoder = Encoder::udp();
    encoder
        .source(0, 0, 1, Bytes::from_static(b"a"))
        .expect("unreceived source");
    assert!(encoder.flush_udp_codes_if(|| false).is_empty());
    let data = Bytes::from_static(b"b");
    let original = encoder.source(1, 0, 1, data.clone()).expect("new source");
    let codes = encoder.flush_udp_codes_if(|| true);
    let mut receiver = Receiver::new(Kind::Udp, 4096, now);
    assert_eq!(
        receiver.input(&codes[0], now).expect("one row").packets,
        vec![(1, data)]
    );
    assert!(
        receiver
            .input(&original, now)
            .expect("late original")
            .packets
            .is_empty()
    );
}

#[test]
fn sparse_udp_codes_recover_one_empty_tiny_or_regular_source_once() {
    for data in [
        Bytes::new(),
        Bytes::from_static(b"x"),
        Bytes::from(vec![7; 512]),
    ] {
        let now = Instant::now();
        let mut encoder = Encoder::udp();
        let original = encoder
            .source(0, 0, data.len(), data.clone())
            .expect("original");
        assert!(encoder.codes_if(|| true).is_empty());
        assert!(encoder.pending_udp());
        let codes = encoder.flush_udp_codes_if(|| true);
        assert_eq!(codes.len(), 2);
        assert!(!encoder.pending_udp());
        let mut receiver = Receiver::new(Kind::Udp, 4096, now);
        let mut delivered = Vec::new();
        for code in codes {
            assert_eq!(code.get(2).expect("metadata").a().expect("array").len(), 1);
            delivered.extend(receiver.input(&code, now).expect("repair").packets);
        }
        assert_eq!(delivered, vec![(0, data)]);
        assert!(
            receiver
                .input(&original, now)
                .expect("late original")
                .packets
                .is_empty()
        );
        assert!(encoder.flush_udp_codes_if(|| true).is_empty());
    }
}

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
    for code in encoder.codes_if(|| true) {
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
    for code in encoder.codes_if(|| true) {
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
    assert!(expired.needs(now + Duration::from_millis(200)).is_empty());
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
        .needs(now + Duration::from_millis(31))
        .into_iter()
        .next()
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
        let codes = encoder.codes_if(|| true);
        if let Some(code) = codes.first() {
            starts.push(code.uint(0).expect("base"));
        }
    }
    assert_eq!(starts, vec![0, 0, 8]);
}

#[test]
fn growing_windows_accept_reordered_repairs_and_deliver_each_source_once() {
    let now = Instant::now();
    for kind in [Kind::Tcp, Kind::Udp] {
        let mut encoder = Encoder::default();
        let mut originals = Vec::new();
        let mut repairs = Vec::new();
        for index in 0..16 {
            let message = if kind == Kind::Tcp { index * 32 } else { index };
            originals.push(
                encoder
                    .source(message, 0, 32, vec![index as u8; 32].into())
                    .expect("source"),
            );
            repairs.extend(encoder.codes_if(|| true));
        }
        assert_eq!(repairs.len(), 4);
        for order in [[0, 1, 2, 3], [3, 0, 2, 1]] {
            let mut receiver = Receiver::new(kind, 256 * 1024, now);
            for index in order {
                receiver
                    .input(&repairs[index], now)
                    .expect("different spans with the same first source are distinct windows");
            }
            let mut delivered = Vec::new();
            for (index, frame) in originals.iter().enumerate().rev() {
                if ![2, 5, 13, 15].contains(&index) {
                    let effects = receiver.input(frame, now).expect("reordered source");
                    delivered.extend(effects.data);
                    delivered.extend(effects.packets);
                }
            }
            let effects = receiver.repair(now).expect("chained repair");
            delivered.extend(effects.data);
            delivered.extend(effects.packets);
            if kind == Kind::Udp {
                delivered.sort_by_key(|(id, _)| *id);
            }
            assert_eq!(delivered.len(), originals.len());
            for (index, (message, data)) in delivered.into_iter().enumerate() {
                assert_eq!(
                    message,
                    if kind == Kind::Tcp { index * 32 } else { index } as u64
                );
                assert_eq!(&data[..], &[index as u8; 32]);
            }
            for frame in originals.iter().chain(&repairs) {
                let effects = receiver.input(frame, now).expect("late duplicate");
                assert!(effects.data.is_empty() && effects.packets.is_empty());
            }
        }
    }
}

#[test]
fn udp_reorders_hundreds_of_fragments_and_refunds_all_storage() {
    let now = Instant::now();
    let mut rx = Receiver::new(Kind::Udp, 4 << 20, now);
    let mut tx = Encoder::default();
    let mut tails = Vec::new();
    for message in 0..512 {
        let head = tx
            .source(message, 0, 513, Bytes::from(vec![3; 512]))
            .expect("head");
        let tail = tx
            .source(message, 512, 513, Bytes::from_static(b"!"))
            .expect("tail");
        let reserved = rx.reservation(&head).expect("preflight");
        assert!(
            rx.input(&head, now)
                .expect("partial packet")
                .packets
                .is_empty()
        );
        assert!(rx.retained() <= reserved);
        if message == 0 {
            rx.trim_history(rx.retained());
            assert!(
                rx.input(&head, now)
                    .expect("duplicate after pressure")
                    .packets
                    .is_empty()
            );
        }
        tails.push(tail);
    }
    assert!(rx.retained() > 2 * crate::WINDOW);
    for (message, tail) in tails.iter().enumerate().rev() {
        let packets = rx.input(tail, now).expect("tail").packets;
        assert_eq!(packets.len(), 1);
        assert_eq!(packets[0].0, message as u64);
        assert_eq!(packets[0].1.len(), 513);
    }
    rx.expire(now + rx.ttl);
    assert_eq!(rx.retained(), 0);
    assert!(rx.deadline().is_none());
    let empty = tx.source(512, 0, 0, Bytes::new()).expect("empty packet");
    assert_eq!(rx.input(&empty, now).expect("empty").packets.len(), 1);
    let invalid = tx
        .source(513, 1024, 1024, Bytes::new())
        .expect("invalid tail");
    assert!(rx.reservation(&invalid).is_err());
    assert!(rx.input(&invalid, now).is_err());
}

#[test]
fn coding_rows_scale_with_storage_and_do_not_scan_or_pin_unrelated_windows() {
    let now = Instant::now();
    let mut rx = Receiver::new(Kind::Udp, 4 << 20, now);
    let mut tx = Encoder::default();
    let mut sources = Vec::new();
    for id in 0..512 {
        sources.push(
            tx.source(id, 0, 1, Bytes::from_static(b"x"))
                .expect("source"),
        );
        for code in tx.codes_if(|| true) {
            let reserved = rx.reservation(&code).expect("preflight");
            rx.input(&code, now).expect("code");
            assert!(rx.retained() <= reserved);
        }
    }
    assert!(rx.coding.len() > SOURCES);
    let mut packets = Vec::new();
    for source in sources.iter().skip(2) {
        packets.extend(rx.input(source, now).expect("receive").packets);
    }
    while rx.repair_at.is_some() {
        packets.extend(rx.repair(now).expect("repair").packets);
    }
    assert_eq!(packets.len(), sources.len());
    assert!(rx.coding.is_empty());
    rx.expire(now + rx.ttl);
    assert_eq!(rx.retained(), 0);
}

#[test]
fn queued_fills_do_not_arm_empty_ticks_or_multiply_pending_metadata() {
    let now = Instant::now();
    let mut rx = Receiver::new(Kind::Tcp, 1 << 20, now);
    rx.set_credit(1 << 20);
    rx.announce(1 << 20, now).expect("announce");
    assert!(!rx.needs(now + Duration::from_millis(30)).is_empty());
    assert!(rx.awaiting_fill());
    assert_eq!(rx.deadline(), None);
    for offset in (2..4096).step_by(2) {
        rx.reliable(offset, Bytes::from_static(b"a"))
            .expect("fragment");
    }
    rx.reliable(1, Bytes::from(vec![b'a'; 4095]))
        .expect("overlapping span");
    assert_eq!(rx.pending.len(), 1);
    assert!(rx.reliable(0, Bytes::from_static(b"x!")).is_err());
    assert_eq!(
        rx.reliable(0, Bytes::from_static(b"x"))
            .expect("head")
            .data
            .len(),
        2
    );
    assert_eq!(rx.next, 4096);
    assert_eq!(rx.retained(), 0);
    assert!(rx.deadline().is_some());
}

#[test]
fn growing_windows_reject_conflicting_prefixes_and_duplicate_rows() {
    let now = Instant::now();
    let mut encoder = Encoder::default();
    let mut receiver = Receiver::new(Kind::Tcp, 256 * 1024, now);
    let mut rows = Vec::new();
    for id in 0..16 {
        encoder
            .source(id, 0, 1, Bytes::from_static(b"x"))
            .expect("source");
        rows.extend(encoder.codes_if(|| true));
    }
    receiver.input(&rows[0], now).expect("short window");
    let mut bad = rows[2].clone();
    let V::A(ref mut sources) = bad.fields[2] else {
        panic!("CODE metadata");
    };
    sources.swap(0, 1);
    assert!(matches!(receiver.input(&bad, now), Err(Error::Protocol)));
    receiver.input(&rows[2], now).expect("valid longer window");
    let mut conflicting = rows[0].clone();
    conflicting.fields[3] = V::B(Bytes::from_static(b"!"));
    assert!(matches!(
        receiver.input(&conflicting, now),
        Err(Error::Protocol)
    ));
    assert_eq!(receiver.coding.len(), 2);
    receiver.needs(now + Duration::from_secs(1));
    assert_eq!(receiver.retained(), 0);
}

#[test]
fn skipped_parity_does_not_move_subsequent_coding_windows() {
    let mut normal = Encoder::default();
    let mut busy = Encoder::default();
    for id in 0..32 {
        for encoder in [&mut normal, &mut busy] {
            encoder
                .source(id, 0, 1, Bytes::from_static(b"x"))
                .expect("source");
        }
        let baseline = normal.codes_if(|| true);
        let actual = busy.codes_if(|| id >= 8);
        if id < 8 {
            assert!(actual.is_empty());
        } else {
            assert_eq!(baseline.len(), actual.len());
            for (expected, emitted) in baseline.iter().zip(&actual) {
                assert_eq!(
                    expected.record().expect("baseline"),
                    emitted.record().expect("emitted")
                );
            }
        }
    }
}

#[test]
fn ordered_needs_pipeline_contiguous_and_fragmented_holes_without_repeats() {
    let start = Instant::now();
    for (size, fragmented) in [(1 << 20, false), (1 << 20, true), (8 << 20, false)] {
        let mut receiver = Receiver::new(Kind::Tcp, 2 * size, start);
        receiver.set_credit(size as u64);
        receiver.announce(size as u64, start).expect("map");
        receiver.set_rtt(Duration::from_millis(8));
        if fragmented {
            for offset in (1024..size).step_by(2048) {
                receiver
                    .reliable(offset as u64, Bytes::from(vec![9; 1024]))
                    .expect("odd block");
            }
        }
        let mut end = 0;
        let mut now = start + Duration::from_millis(30);
        let mut count = 0;
        while receiver.pending() {
            let needs = receiver.needs(now);
            assert!(!needs.is_empty());
            assert!(receiver.needs(now).is_empty());
            for need in needs {
                let offset = need.uint(0).expect("offset");
                let len = need.uint(1).expect("len");
                assert!(offset >= end && (1..=crate::DATA_CHUNK as u64).contains(&len));
                end = offset + len;
                count += 1;
                receiver
                    .reliable(offset, Bytes::from(vec![9; len as usize]))
                    .expect("ordered fill");
            }
            now += Duration::from_millis(8);
        }
        assert!(now - start < Duration::from_millis(300));
        assert_eq!(
            count,
            if fragmented {
                512
            } else {
                size / crate::DATA_CHUNK
            }
        );
        assert_eq!(receiver.next, size as u64);
        assert_eq!(receiver.retained(), 0);
        assert!(!receiver.awaiting_fill());
    }
}
