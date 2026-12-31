#![allow(clippy::unwrap_used)]
use super::*;
use crate::{Protocol, folio::parity};
const INITIAL_PAGES: usize = tcp_page_credit(crate::WINDOW);
const MAX_CACHE_BYTES: usize = 2 * crate::WINDOW;

#[test]
fn tcp_credit_and_udp_storage_grow_with_reserved_bytes() {
    assert!(tcp_page_credit(1 << 20) > INITIAL_PAGES);
    let now = Instant::now();
    let mut tcp = Repairs::new(Kind::Tcp, 1000);
    let mut udp = Repairs::new(Kind::Udp, 1000);
    tcp.grow_tcp_window(1 << 20);
    for id in 0..192 {
        let bytes = Bytes::from(vec![7; 1000]);
        let symbol = frame(
            "SYMBOL",
            vec![V::U(id), V::U(0), V::U(1000 * id), V::U(1000), V::B(bytes)],
        );
        tcp.input(&symbol, true, now).unwrap();
        let wanted = udp.reservation();
        udp.set_udp_storage(wanted, 1 << 20);
        let symbol = frame(
            "SYMBOL",
            vec![
                V::U(id),
                V::U(0),
                V::U(id),
                V::U(1000),
                V::B(Bytes::from(vec![5; 1000])),
            ],
        );
        assert_eq!(udp.input(&symbol, true, now).unwrap().data.len(), 1);
        assert!(udp.retained() <= wanted);
    }
    assert!(udp.cache_bytes > MAX_CACHE_BYTES);
    assert_eq!(udp.early.len(), 192);
    assert_eq!(tcp.early.len(), 192);
    udp.tick(now + UDP_TTL).unwrap();
    assert_eq!(udp.retained(), 192 * RECEIPT_BYTES);
    for id in 0..192 {
        let seal = frame(
            "SEAL",
            vec![V::U(id), V::U(id), V::A(vec![V::U(1000)]), V::from("udp")],
        );
        udp.input(&seal, false, now + UDP_TTL).unwrap();
    }
    assert_eq!(udp.retained(), 0);
}

#[test]
fn storage_exhaustion_preserves_ordered_seals_and_never_replays() {
    let now = Instant::now();
    let mut udp = Repairs::new(Kind::Udp, 1000);
    udp.set_udp_storage(0, 1 << 20);
    let refused = udp.input(&udp_symbol(0, 0), true, now).unwrap();
    assert!(refused.data.is_empty() && refused.storage_dropped);
    udp.input(&udp_seal(0), false, now).unwrap();
    assert_eq!(udp.retained(), 0);
    udp.set_udp_storage(4096, 1 << 20);
    assert!(
        udp.input(&udp_symbol(0, 0), true, now)
            .unwrap()
            .data
            .is_empty()
    );
    udp.input(&udp_seal(1), false, now).unwrap();
    let first = udp_symbol(1, 0);
    assert_eq!(udp.input(&first, true, now).unwrap().data.len(), 1);
    udp.set_udp_storage(udp.retained(), 1 << 20);
    assert!(udp.input(&first, true, now).unwrap().data.is_empty());
    let delivered = udp.input(&udp_symbol(1, 1), true, now).unwrap();
    assert_eq!(delivered.data.len(), 1);
    assert!(!delivered.storage_dropped);
    assert_eq!(udp.retained(), 0);
}

#[test]
fn shrinking_a_share_does_not_discard_live_receipts_or_restart_expired_repairs() {
    let now = Instant::now();
    let mut udp = Repairs::new(Kind::Udp, 1000);
    for id in 0..256 {
        udp.set_udp_storage(udp.reservation(), 1 << 20);
        udp.input(&udp_seal(id), false, now).unwrap();
    }
    udp.tick(now + UDP_TTL).unwrap();
    assert_eq!(receipt_count(&udp), 256);
    for id in 256..300 {
        udp.set_udp_storage(udp.receipt_reservation(), 0);
        let effects = udp.input(&udp_seal(id), false, now + UDP_TTL).unwrap();
        assert!(!effects.storage_dropped);
    }
    assert!(udp.deadline().is_none());
    for id in (0..300).rev() {
        for i in 0..2 {
            let packet = udp_symbol(id, i);
            assert_eq!(
                udp.input(&packet, true, now + UDP_TTL).unwrap().data.len(),
                1
            );
            assert!(
                udp.input(&packet, true, now + UDP_TTL)
                    .unwrap()
                    .data
                    .is_empty()
            );
        }
    }
    assert_eq!(udp.retained(), 0);
}
#[test]
fn reserved_tcp_windows_extend_repair_storage_without_growing_udp_or_revoking_credit() {
    let mut tcp = Repairs::new(Kind::Tcp, 16000);
    tcp.charge(0, 128 * 1024).unwrap();
    assert_eq!(tcp.charge(0, 1), Err(Error::Limit));
    tcp.grow_tcp_window(128 * 1024);
    tcp.charge(0, 128 * 1024).unwrap();
    tcp.grow_tcp_window(4096);
    assert_eq!(tcp.cache_limit, 256 * 1024);
    assert_eq!(tcp.charge(0, 1), Err(Error::Limit));
    let mut udp = Repairs::new(Kind::Udp, 1000);
    udp.grow_tcp_window(1024 * 1024);
    assert_eq!(udp.cache_limit, 128 * 1024);
}
fn receipt_count(r: &Repairs) -> usize {
    match &r.feedback {
        Feedback::Udp { receipts, .. } => receipts.len(),
        Feedback::Tcp { .. } => 0,
    }
}
fn frame(op: &str, fields: Vec<V>) -> Frame {
    Frame::new(Protocol::Folio, op, fields)
}
fn udp_seal(id: u64) -> Frame {
    let mut f = seal(Kind::Udp);
    f.fields[0] = V::U(id);
    f.fields[1] = V::U(2 * id);
    f
}
fn udp_symbol(id: u64, i: u64) -> Frame {
    let bytes = Bytes::from_static(if i == 0 { b"abc" } else { b"de" });
    frame(
        "SYMBOL",
        vec![
            V::U(id),
            V::U(i),
            V::U(2 * id + i),
            V::U(bytes.len() as u64),
            V::B(bytes),
        ],
    )
}
#[test]
fn disabling_udp_cancellation_still_retires_repairs_and_preserves_tcp_done() {
    let now = Instant::now();
    for kind in [Kind::Udp, Kind::Tcp] {
        let mut r = Repairs::new(kind, 1000);
        r.set_udp_done(false);
        r.input(&seal(kind), false, now).unwrap();
        r.input(&udp_symbol(0, 0), true, now).unwrap();
        let xor = parity(&[Bytes::from_static(b"abc"), Bytes::from_static(b"de")]).unwrap();
        let effects = r
            .input(&frame("PARITY", vec![V::U(0), V::B(xor)]), true, now)
            .unwrap();
        if kind == Kind::Udp {
            assert!(effects.control.is_empty());
            assert_eq!(effects.data, [(1, Bytes::from_static(b"de"))]);
            assert!(
                r.input(&udp_symbol(0, 1), true, now)
                    .unwrap()
                    .data
                    .is_empty()
            );
        } else {
            assert_eq!(effects.control[0].op, "DONE");
            assert_eq!(effects.data, [(0, Bytes::from_static(b"abcde"))]);
        }
        assert!(!r.pending());
        assert_eq!(r.cache_bytes, 0);
    }
}
#[test]
fn udp_seals_can_outrun_originals_without_turning_repair_expiry_into_loss() {
    let now = Instant::now();
    let late = now + Duration::from_millis(350);
    let mut r = Repairs::new(Kind::Udp, 1000);
    for id in 0..INITIAL_PAGES as u64 {
        r.input(&udp_seal(id), false, now).unwrap();
    }
    r.tick(late).unwrap();
    assert!(!r.pending());
    assert_eq!(r.deadline(), None);
    for id in (0..INITIAL_PAGES as u64).rev() {
        let xor = frame("PARITY", vec![V::U(id), V::B(Bytes::from_static(b"abc"))]);
        for i in [1, 0] {
            let symbol = udp_symbol(id, i);
            let effects = r.input(&symbol, true, late).unwrap();
            assert_eq!(effects.data, [(id * 2 + i, symbol.data(4).unwrap())]);
            assert!(effects.control.is_empty());
            assert!(r.input(&symbol, true, late).unwrap().data.is_empty());
            assert!(r.input(&xor, true, late).unwrap().data.is_empty());
            assert!(!r.pending());
            assert_eq!(r.cache_bytes, 0);
        }
    }
}
#[test]
fn udp_retired_receipts_validate_metadata_and_never_restart_xor() {
    let now = Instant::now();
    let late = now + UDP_TTL;
    let mut r = Repairs::new(Kind::Udp, 1000);
    let mut bad = udp_symbol(0, 1);
    bad.fields[2] = V::U(0);
    assert!(matches!(r.input(&bad, true, now), Err(Error::Offset)));
    r.input(&udp_symbol(0, 0), true, now).unwrap();
    r.tick(late).unwrap();
    assert_eq!(receipt_count(&r), 1);
    assert!(
        r.input(&udp_symbol(0, 0), true, late)
            .unwrap()
            .data
            .is_empty()
    );
    let mut wrong = udp_seal(0);
    wrong.fields[2] = V::A(vec![V::U(2), V::U(2)]);
    assert!(matches!(r.input(&wrong, false, late), Err(Error::Protocol)));
    assert_eq!(r.expected_end(), 0);
    r.input(&udp_seal(0), false, late).unwrap();
    bad.fields[2] = V::U(2);
    assert!(matches!(r.input(&bad, true, late), Err(Error::Offset)));
    bad.fields[2] = V::U(1);
    bad.fields[3] = V::U(1);
    bad.fields[4] = V::B(Bytes::from_static(b"d"));
    assert!(matches!(r.input(&bad, true, late), Err(Error::Protocol)));
    let xor = frame("PARITY", vec![V::U(0), V::B(Bytes::from_static(b"abc"))]);
    assert!(r.input(&xor, true, late).unwrap().data.is_empty());
    assert_eq!(
        r.input(&udp_symbol(0, 1), true, late).unwrap().data.len(),
        1
    );
    assert_eq!(receipt_count(&r), 0);
    assert_eq!(r.cache_bytes, 0);
    assert_eq!(r.deadline(), None);
}
#[test]
fn udp_expiry_remembers_originals_received_on_either_side_of_a_seal() {
    let now = Instant::now();
    let late = now + UDP_TTL;
    for seal_first in [false, true] {
        let mut r = Repairs::new(Kind::Udp, 1000);
        let original = udp_symbol(0, 0);
        if seal_first {
            r.input(&udp_seal(0), false, now).unwrap();
        }
        assert_eq!(r.input(&original, true, now).unwrap().data.len(), 1);
        if !seal_first {
            r.input(&udp_seal(0), false, now).unwrap();
        }
        assert!(r.input(&original, true, late).unwrap().data.is_empty());
        assert_eq!(r.cache_bytes, 0);
        assert_eq!(receipt_count(&r), 1);
        assert_eq!(
            r.input(&udp_symbol(0, 1), true, late).unwrap().data.len(),
            1
        );
        assert_eq!(receipt_count(&r), 0);
    }
}
#[test]
fn udp_receipts_are_bounded_on_both_sides_of_the_seal_window() {
    let mut now = Instant::now();
    let mut r = Repairs::new(Kind::Udp, 1000);
    let window = INITIAL_PAGES as u64;
    for id in 0..3 * window {
        r.input(&udp_seal(id), false, now).unwrap();
        now += UDP_TTL;
        r.tick(now).unwrap();
        assert!(receipt_count(&r) <= INITIAL_PAGES);
    }
    for id in 3 * window..4 * window {
        r.input(&udp_symbol(id, 1), true, now).unwrap();
    }
    now += UDP_TTL;
    r.tick(now).unwrap();
    assert_eq!(receipt_count(&r), 2 * INITIAL_PAGES);
    for id in [2 * window - 1, 4 * window] {
        assert!(
            r.input(&udp_symbol(id, 0), true, now)
                .unwrap()
                .data
                .is_empty()
        );
    }
    for id in 3 * window..4 * window {
        assert_eq!(
            r.input(&udp_symbol(id, 0), true, now).unwrap().data.len(),
            1
        );
        assert!(
            r.input(&udp_seal(id), false, now)
                .unwrap()
                .control
                .is_empty()
        );
    }
    assert_eq!(receipt_count(&r), 0);
    assert!(!r.pending());
    assert_eq!(r.cache_bytes, 0);
}
#[test]
fn udp_hole_does_not_pin_other_pages_or_drop_the_next_burst() {
    let now = Instant::now();
    let mut r = Repairs::new(Kind::Udp, 1000);
    r.input(&udp_seal(0), false, now).unwrap();
    for id in 1..=64 {
        for i in [1, 0] {
            let effects = r.input(&udp_symbol(id, i), true, now).unwrap();
            assert_eq!(effects.data.len(), 1);
            assert_eq!(effects.data[0].0, 2 * id + i);
        }
        let effects = r.input(&udp_seal(id), false, now).unwrap();
        assert_eq!(
            effects.control.len(),
            1,
            "page {id} should complete independently"
        );
        assert_eq!(effects.control[0].op, "DONE");
        assert_eq!(effects.control[0].uint(0).unwrap(), id);
        assert_eq!(r.cache_bytes, 0);
        assert!(
            r.input(&udp_symbol(id, 0), true, now)
                .unwrap()
                .data
                .is_empty()
        );
    }
    assert!(
        r.tick(now + Duration::from_millis(100))
            .unwrap()
            .control
            .is_empty()
    );
    assert!(!r.pending());
}
#[test]
fn unsealed_udp_cache_expires_without_reopening_or_skipping_reliable_metadata() {
    let now = Instant::now();
    let end = now + Duration::from_millis(100);
    let mut r = Repairs::new(Kind::Udp, 1000);
    let source = udp_symbol(1, 0);
    r.input(&source, true, now).unwrap();
    r.input(
        &frame("PARITY", vec![V::U(1), V::B(Bytes::from_static(b"abc"))]),
        true,
        now,
    )
    .unwrap();
    r.input(&source, true, end - Duration::from_millis(1))
        .unwrap();
    assert!(r.pending());
    assert_eq!(r.cache_bytes, 6);
    assert_eq!(r.deadline(), Some(end));
    assert!(r.tick(end).unwrap().control.is_empty());
    assert_eq!(r.cache_bytes, 0);
    assert!(!r.pending());
    assert!(r.input(&source, true, end).unwrap().data.is_empty());
    assert!(r.input(&udp_seal(1), false, end).is_err());
    r.input(&udp_seal(0), false, end).unwrap();
    let mut bad = udp_seal(1);
    bad.fields[1] = V::U(1);
    assert!(matches!(r.input(&bad, false, end), Err(Error::Offset)));
    r.input(&udp_seal(1), false, end).unwrap();
    assert_eq!(r.expected_end(), 4);
    assert!(r.input(&source, true, end).unwrap().data.is_empty());
    assert_eq!(r.cache_bytes, 0);
    assert_eq!(r.pages.len(), 1);
    assert_eq!(r.input(&udp_symbol(2, 1), true, end).unwrap().data.len(), 1);
}
#[test]
fn udp_first_arrival_fixes_expiry_even_if_seals_are_late_or_ordered_differently() {
    let now = Instant::now();
    let late = now + Duration::from_millis(90);
    let end = now + UDP_TTL;
    for tick_first in [false, true] {
        let mut r = Repairs::new(Kind::Udp, 1000);
        for id in [1, 2] {
            r.input(&udp_symbol(id, 0), true, now).unwrap();
        }
        r.input(&udp_seal(0), false, late).unwrap();
        r.input(&udp_seal(1), false, late).unwrap();
        assert_eq!(r.deadline(), Some(end));
        if tick_first {
            r.tick(end).unwrap();
        }
        let original = r.input(&udp_symbol(1, 1), true, end).unwrap();
        assert_eq!(original.data, [(3, Bytes::from_static(b"de"))]);
        assert!(original.control.is_empty());
        r.input(&udp_seal(2), false, end).unwrap();
        let original = r.input(&udp_symbol(2, 1), true, end).unwrap();
        assert_eq!(original.data, [(5, Bytes::from_static(b"de"))]);
        assert!(original.control.is_empty());
        assert_eq!(r.deadline(), Some(late + UDP_TTL));
        assert_eq!(r.cache_bytes, 0);
        assert_eq!(r.expected_end(), 6);
        assert_eq!(r.input(&udp_symbol(0, 1), true, end).unwrap().data.len(), 1);
    }
}
#[test]
fn udp_byte_pressure_does_not_reset_or_poison_the_next_page() {
    let now = Instant::now();
    let mut r = Repairs::new(Kind::Udp, 1000);
    let payload = Bytes::from(vec![7; 1000]);
    for id in 0..16 {
        for i in 0..8 {
            let symbol = frame(
                "SYMBOL",
                vec![
                    V::U(id),
                    V::U(i),
                    V::U(8 * id + i),
                    V::U(1000),
                    V::B(payload.clone()),
                ],
            );
            assert_eq!(r.input(&symbol, true, now).unwrap().data.len(), 1);
        }
    }
    for id in 0..4 {
        let parity = frame("PARITY", vec![V::U(id), V::B(payload.clone())]);
        r.input(&parity, true, now).unwrap();
    }
    assert_eq!(r.cache_bytes, 131_000);
    let next = frame(
        "SYMBOL",
        vec![V::U(16), V::U(0), V::U(128), V::U(1000), V::B(payload)],
    );
    assert_eq!(r.input(&next, true, now).unwrap().data.len(), 1);
    assert!(!r.early.contains_key(&16));
    assert_eq!(receipt_count(&r), 1);
    assert_eq!(r.cache_bytes, 131_000);
    let seal = frame(
        "SEAL",
        vec![V::U(0), V::U(0), V::A(vec![V::U(1000); 8]), V::from("udp")],
    );
    assert_eq!(r.input(&seal, false, now).unwrap().control.len(), 1);
    assert_eq!(r.cache_bytes, 122_000);
    // Free space must not restart XOR or redeliver the first original.
    assert!(r.input(&next, true, now).unwrap().data.is_empty());
    assert_eq!(r.cache_bytes, 122_000);
    r.tick(now + UDP_TTL).unwrap();
    assert_eq!(r.cache_bytes, 0);
    assert!(!r.pending());
}
#[test]
fn udp_sheds_only_the_pressured_pages_xor_and_checks_later_metadata() {
    let now = Instant::now();
    for sealed in [false, true] {
        let mut r = Repairs::new(Kind::Udp, 1000);
        if sealed {
            r.input(&udp_seal(0), false, now).unwrap();
        }
        let first = udp_symbol(0, 0);
        r.input(&first, true, now).unwrap();
        // Fill with real payloads from other pages, leaving a single byte.
        let mut remaining = MAX_CACHE_BYTES - r.cache_bytes - 1;
        let mut seq = 2;
        for id in 1..=17 {
            for i in 0..8 {
                let n = remaining.min(1000);
                let original = frame(
                    "SYMBOL",
                    vec![
                        V::U(id),
                        V::U(i),
                        V::U(seq),
                        V::U(n as u64),
                        V::B(vec![9; n].into()),
                    ],
                );
                assert_eq!(r.input(&original, true, now).unwrap().data.len(), 1);
                remaining -= n;
                seq += 1;
                if remaining == 0 {
                    break;
                }
            }
        }
        assert_eq!(r.cache_bytes, MAX_CACHE_BYTES - 1);
        // A full cache must not turn a duplicate into a fresh delivery.
        assert!(r.input(&first, true, now).unwrap().data.is_empty());
        let next = udp_symbol(0, 1);
        let result = r.input(&next, true, now).unwrap();
        assert_eq!(result.data, vec![(1, Bytes::from_static(b"de"))]);
        assert!(result.control.is_empty());
        assert_eq!(r.cache_bytes, MAX_CACHE_BYTES - 4);
        assert!(r.input(&next, true, now).unwrap().data.is_empty());
        assert_eq!(r.early.len(), 17);
        assert!(r.pages.is_empty());
        if !sealed {
            let mut malformed = udp_seal(0);
            malformed.fields[2] = V::A(vec![V::U(3), V::U(4)]);
            assert!(matches!(
                r.input(&malformed, false, now),
                Err(Error::Protocol)
            ));
            assert!(
                r.input(&udp_seal(0), false, now)
                    .unwrap()
                    .control
                    .is_empty()
            );
        }
        assert_eq!(receipt_count(&r), 0);
        r.tick(now + UDP_TTL).unwrap();
        assert_eq!(r.cache_bytes, 0);
        assert!(!r.pending());
    }
}
#[test]
fn udp_native_input_cannot_evict_a_hole_or_allocate_beyond_the_window() {
    let now = Instant::now();
    let mut r = Repairs::new(Kind::Udp, 1000);
    r.input(&udp_seal(0), false, now).unwrap();
    for id in 2..=INITIAL_PAGES as u64 {
        r.input(&udp_symbol(id, 0), true, now).unwrap();
    }
    assert_eq!(r.pages.len() + r.early.len(), INITIAL_PAGES);
    for id in [INITIAL_PAGES as u64 + 1, 1_000_000] {
        assert!(
            r.input(&udp_symbol(id, 1), true, now)
                .unwrap()
                .data
                .is_empty()
        );
        assert!(r.pages.contains_key(&0));
    }
    assert_eq!(receipt_count(&r), 0);
    let first = udp_symbol(1, 1);
    assert_eq!(
        r.input(&first, true, now).unwrap().data,
        vec![(3, Bytes::from_static(b"de"))]
    );
    assert!(!r.early.contains_key(&1));
    assert!(r.pages.contains_key(&0));
    assert_eq!(receipt_count(&r), 1);
    assert!(
        r.input(&udp_seal(1), false, now)
            .unwrap()
            .control
            .is_empty()
    );
    assert_eq!(r.pages.len() + r.early.len(), INITIAL_PAGES);
    assert!(r.pages.contains_key(&0));
    assert!(r.input(&first, true, now).unwrap().data.is_empty());
    assert_eq!(r.input(&udp_symbol(1, 0), true, now).unwrap().data[0].0, 2);
    assert_eq!(receipt_count(&r), 0);
    r.tick(now + Duration::from_millis(100)).unwrap();
    assert_eq!(r.cache_bytes, 0);
    assert!(!r.pending());
}
#[test]
fn udp_pressure_retains_delivery_bits_when_an_ordered_seal_needs_space() {
    let now = Instant::now();
    let mut r = Repairs::new(Kind::Udp, 1000);
    r.input(&udp_seal(0), false, now).unwrap();
    r.input(&udp_symbol(0, 0), true, now).unwrap();
    for id in 2..=INITIAL_PAGES as u64 {
        r.input(&udp_symbol(id, 0), true, now).unwrap();
    }
    r.input(&udp_seal(1), false, now).unwrap();
    assert!(!r.pages.contains_key(&0));
    assert_eq!(r.cache_bytes, (INITIAL_PAGES - 1) * 3);
    assert!(
        r.input(&udp_symbol(0, 0), true, now)
            .unwrap()
            .data
            .is_empty()
    );
    let late = udp_symbol(0, 1);
    let delivered = r.input(&late, true, now).unwrap();
    assert_eq!(delivered.data, vec![(1, Bytes::from_static(b"de"))]);
    assert!(delivered.control.is_empty());
    assert!(r.input(&late, true, now).unwrap().data.is_empty());
    assert_eq!(receipt_count(&r), 0);
}
#[test]
fn unsealed_tcp_data_has_a_fixed_deadline_and_duplicate_symbols_cannot_extend_it() {
    let now = Instant::now();
    let mut r = Repairs::new(Kind::Tcp, 1000);
    let symbol = frame(
        "SYMBOL",
        vec![
            V::U(0),
            V::U(0),
            V::U(0),
            V::U(1),
            V::B(Bytes::from_static(b"x")),
        ],
    );
    r.input(&symbol, true, now).unwrap();
    r.input(&symbol, true, now + Duration::from_secs(29))
        .unwrap();
    assert_eq!(r.deadline(), Some(now + Duration::from_secs(30)));
    assert!(matches!(
        r.tick(now + Duration::from_secs(30)),
        Err(Error::Timeout)
    ));
}
#[test]
fn repair_cache_has_a_byte_budget_even_with_many_small_pages_and_frees_retired_data() {
    let now = Instant::now();
    let mut r = Repairs::new(Kind::Tcp, 1000);
    for page in 0..32u64 {
        for index in 0..4u64 {
            r.input(
                &frame(
                    "SYMBOL",
                    vec![
                        V::U(page),
                        V::U(index),
                        V::U(page * 4000 + index * 1000),
                        V::U(1000),
                        V::B(vec![7; 1000].into()),
                    ],
                ),
                true,
                now,
            )
            .unwrap();
        }
    }
    assert_eq!(r.cache_bytes, 128000);
    for page in 0..3 {
        r.input(
            &frame("PARITY", vec![V::U(page), V::B(vec![0; 1000].into())]),
            true,
            now,
        )
        .unwrap();
    }
    assert!(matches!(
        r.input(
            &frame("PARITY", vec![V::U(3), V::B(vec![0; 1000].into())]),
            true,
            now
        ),
        Err(Error::Limit)
    ));
    let effects = r
        .input(
            &frame(
                "SEAL",
                vec![V::U(0), V::U(0), V::A(vec![V::U(1000); 4]), V::from("tcp")],
            ),
            false,
            now,
        )
        .unwrap();
    assert_eq!(effects.data[0].1.len(), 4000);
    assert_eq!(r.cache_bytes, 126000);
    r.input(
        &frame(
            "SYMBOL",
            vec![
                V::U(32),
                V::U(0),
                V::U(128000),
                V::U(1000),
                V::B(vec![1; 1000].into()),
            ],
        ),
        true,
        now,
    )
    .unwrap();
    assert!(r.cache_bytes <= MAX_CACHE_BYTES);
}
fn seal(kind: Kind) -> Frame {
    frame(
        "SEAL",
        vec![
            V::U(0),
            V::U(0),
            V::A(vec![V::U(3), V::U(2)]),
            V::from(kind.text()),
        ],
    )
}
#[test]
fn adaptive_wait_changes_only_future_pages_and_never_postpones_an_existing_hole() {
    let now = Instant::now();
    let mut r = Repairs::new(Kind::Tcp, 1000);
    r.set_tcp_wait(Duration::from_millis(50));
    r.input(&seal(Kind::Tcp), false, now).unwrap();
    r.set_tcp_wait(Duration::from_secs(60));
    assert_eq!(r.deadline(), Some(now + Duration::from_millis(50)));
    assert!(
        r.tick(now + Duration::from_millis(49))
            .unwrap()
            .control
            .is_empty()
    );
    let effects = r.tick(now + Duration::from_millis(50)).unwrap();
    assert_eq!(effects.control[0].op, "NEED");
    assert!(
        r.tick(now + Duration::from_secs(1))
            .unwrap()
            .control
            .is_empty()
    );
}
#[test]
fn every_adaptive_page_size_repairs_one_udp_erasure_without_duplicate_delivery() {
    for count in [2, 3, 4, 6, 8] {
        let now = Instant::now();
        let symbols: Vec<Bytes> = (0..count).map(|i| vec![i as u8; i + 1].into()).collect();
        let mut r = Repairs::new(Kind::Udp, 1000);
        r.input(
            &frame(
                "SEAL",
                vec![
                    V::U(0),
                    V::U(0),
                    V::A(symbols.iter().map(|s| V::U(s.len() as u64)).collect()),
                    V::from("udp"),
                ],
            ),
            false,
            now,
        )
        .unwrap();
        let mut delivered = Vec::new();
        for (i, symbol) in symbols.iter().enumerate().take(count - 1) {
            delivered.extend(
                r.input(
                    &frame(
                        "SYMBOL",
                        vec![
                            V::U(0),
                            V::U(i as u64),
                            V::U(i as u64),
                            V::U(symbol.len() as u64),
                            V::B(symbol.clone()),
                        ],
                    ),
                    true,
                    now,
                )
                .unwrap()
                .data,
            );
        }
        delivered.extend(
            r.input(
                &frame("PARITY", vec![V::U(0), V::B(parity(&symbols).unwrap())]),
                true,
                now,
            )
            .unwrap()
            .data,
        );
        assert_eq!(delivered.len(), count);
        for (i, symbol) in symbols.iter().enumerate() {
            assert_eq!(
                delivered
                    .iter()
                    .filter(|(seq, b)| *seq == i as u64 && b == symbol)
                    .count(),
                1
            );
        }
        assert!(
            r.input(
                &frame("PARITY", vec![V::U(0), V::B(parity(&symbols).unwrap())]),
                true,
                now
            )
            .unwrap()
            .data
            .is_empty()
        );
        assert!(
            r.tick(now + Duration::from_secs(1))
                .unwrap()
                .control
                .iter()
                .all(|f| f.op != "NEED")
        );
    }
}
#[test]
fn parity_before_symbols_repairs_exact_length_and_late_symbol_is_deduplicated() {
    for kind in [Kind::Tcp, Kind::Udp] {
        let mut r = Repairs::new(kind, 1000);
        r.input(&seal(kind), false, Instant::now()).unwrap();
        let parity = parity(&[Bytes::from_static(b"abc"), Bytes::from_static(b"de")]).unwrap();
        assert!(
            r.input(
                &frame("PARITY", vec![V::U(0), V::B(parity)]),
                true,
                Instant::now()
            )
            .unwrap()
            .data
            .is_empty()
        );
        let effects = r
            .input(
                &frame(
                    "SYMBOL",
                    vec![
                        V::U(0),
                        V::U(0),
                        V::U(0),
                        V::U(3),
                        V::B(Bytes::from_static(b"abc")),
                    ],
                ),
                true,
                Instant::now(),
            )
            .unwrap();
        assert_eq!(
            effects
                .data
                .iter()
                .flat_map(|(_, b)| b.iter().copied())
                .collect::<Vec<_>>(),
            b"abcde"
        );
        assert!(
            r.input(
                &frame(
                    "SYMBOL",
                    vec![
                        V::U(0),
                        V::U(1),
                        V::U(if kind == Kind::Tcp { 3 } else { 1 }),
                        V::U(2),
                        V::B(Bytes::from_static(b"de"))
                    ]
                ),
                true,
                Instant::now(),
            )
            .unwrap()
            .data
            .is_empty()
        );
    }
}
#[test]
fn entire_tcp_page_loss_requests_reliable_fill_udp_never_requests_it() {
    for kind in [Kind::Tcp, Kind::Udp] {
        let mut r = Repairs::new(kind, 1000);
        let start = Instant::now();
        r.input(&seal(kind), false, start).unwrap();
        let deadline = r.deadline().unwrap();
        assert!(
            r.tick(deadline - Duration::from_millis(1))
                .unwrap()
                .control
                .is_empty()
        );
        let effects = r.tick(start + Duration::from_secs(1)).unwrap();
        if kind == Kind::Tcp {
            assert_eq!(effects.control[0].op, "NEED");
            assert_eq!(effects.control[0].uint(1).unwrap(), 3);
            r.input(
                &frame(
                    "FILL",
                    vec![V::U(0), V::U(1), V::B(Bytes::from_static(b"de"))],
                ),
                false,
                Instant::now(),
            )
            .unwrap();
            let effects = r
                .input(
                    &frame(
                        "FILL",
                        vec![V::U(0), V::U(0), V::B(Bytes::from_static(b"abc"))],
                    ),
                    false,
                    Instant::now(),
                )
                .unwrap();
            assert_eq!(effects.data[0].1, b"abcde"[..]);
        } else {
            assert!(effects.control.is_empty());
            assert!(effects.data.is_empty());
            assert!(!r.pending());
        }
    }
}
#[test]
fn far_future_seal_is_rejected_before_retirement_and_does_not_damage_state() {
    for kind in [Kind::Tcp, Kind::Udp] {
        let mut repairs = Repairs::new(kind, 1000);
        let mut bad = seal(kind);
        bad.fields[0] = V::U(crate::MAX_COUNTER);
        assert!(repairs.input(&bad, false, Instant::now()).is_err());
        assert!(!matches!(repairs.feedback, Feedback::Tcp { floor, .. } if floor != 0));
        assert_eq!(repairs.next_seal, 0);
        repairs.input(&seal(kind), false, Instant::now()).unwrap();
        assert!(repairs.pending());
    }
}
