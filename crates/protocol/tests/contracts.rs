use bytes::Bytes;
use passgo_protocol::{anchor::*, folio::*, quota::*, wire::*, *};
#[test]
fn resumed_fin_must_match_committed_cursor_and_cannot_regress() {
    let mut tx = ReplayBuffer::new(32);
    tx.append(b"complete").expect("append");
    let end = tx.finish();
    assert!(tx.validate_resume(end - 1, Some(end)).is_err());
    assert!(tx.validate_resume(end, Some(end - 1)).is_err());
    tx.validate_resume(end, Some(end)).expect("consistent FIN");
    tx.acknowledge(end, true).expect("committed");
    assert!(tx.validate_resume(end, None).is_err());
    tx.validate_resume(end, Some(end)).expect("idempotent FIN");
}
#[test]
fn encoder_enforces_decoder_bounds_without_cloning_oversized_values() {
    let oversized = [
        Value::T("x".repeat(1025)),
        Value::B(vec![0; MAX_RECORD + 1].into()),
        Value::A(vec![Value::Null; 33]),
    ];
    for value in oversized {
        assert!(
            Frame::new(Protocol::Folio, "COMMIT", vec![value])
                .encode()
                .is_err()
        );
    }
    let mut nested = Value::Null;
    for _ in 0..9 {
        nested = Value::A(vec![nested]);
    }
    assert!(
        Frame::new(Protocol::Folio, "COMMIT", vec![nested])
            .encode()
            .is_err()
    );
    let mut page = Page::new(0, vec![1, 1], 1).expect("page");
    assert!(page.take_new(usize::MAX).is_none());
}
#[test]
fn independent_vectors_and_byte_fragmentation() {
    let cases = [
        (
            Frame::new(
                Protocol::Anchor,
                "COMMIT",
                vec![1u64.into(), 8u64.into(), false.into()],
            ),
            vec![
                0x0d, 0x84, 0x68, b'A', b'_', b'C', b'O', b'M', b'M', b'I', b'T', 1, 8, 0xf4,
            ],
        ),
        (
            Frame::new(Protocol::Quota, "GRANT", vec![64u64.into()]),
            vec![
                0x0b, 0x82, 0x67, b'B', b'_', b'G', b'R', b'A', b'N', b'T', 0x18, 0x40,
            ],
        ),
        (
            Frame::new(Protocol::Folio, "COMMIT", vec![0u64.into()]),
            vec![
                0x0b, 0x82, 0x68, b'C', b'_', b'C', b'O', b'M', b'M', b'I', b'T', 0,
            ],
        ),
    ];
    for (f, expected) in cases {
        assert_eq!(f.record().expect("encode").as_ref(), expected);
        let mut d = Decoder::default();
        for b in expected {
            d.push(&[b]).expect("push");
        }
        assert_eq!(
            d.next_frame()
                .expect("decode")
                .expect("frame")
                .record()
                .expect("encode"),
            f.record().expect("encode")
        );
        d.finish().expect("complete");
    }
}
#[test]
fn reject_noncanonical_lengths_truncation_and_types() {
    let mut opening = Decoder::opening();
    let mut prefix = Vec::new();
    put_varint((MAX_OPEN + 1) as u64, &mut prefix).expect("length");
    opening.push(&prefix).expect("header only");
    assert!(
        opening.next_frame().is_err(),
        "reject metadata before its payload arrives"
    );
    assert!(get_varint(&[0x40, 1]).is_err());
    let mut d = Decoder::default();
    d.push(&[0x80, 1, 0, 1]).expect("push");
    assert!(d.next_frame().is_err());
    let mut d = Decoder::default();
    d.push(&[10, 0x82]).expect("push");
    assert!(d.finish().is_err());
    assert!(Frame::decode(&[0x9f, 0xff]).is_err());
    assert!(Frame::decode(&[0x80]).is_err());
    assert!(Target::new("a..b", 443).is_err());
    assert!(Target::new("good.invalid", 0).is_err());
}
#[test]
fn short_write_commit_overlap_and_fin() {
    let mut rx = ReceiveCursor::default();
    rx.advance(8).expect("short write");
    assert_eq!(
        rx.suffix(0, Bytes::from_static(b"0123456789"))
            .expect("suffix")
            .as_ref(),
        b"89"
    );
    assert!(rx.suffix(9, Bytes::new()).is_err());
    rx.advance(2).expect("write");
    rx.finish(10).expect("fin");
    assert!(rx.suffix(10, Bytes::from_static(b"x")).is_err());
    let mut tx = ReplayBuffer::new(10);
    tx.append(b"0123456789").expect("append");
    tx.acknowledge(8, false).expect("commit");
    assert_eq!(tx.replay(8).expect("replay").as_ref(), b"89");
    assert!(tx.replay(7).is_err());
    assert!(tx.acknowledge(11, false).is_err());
}
#[test]
fn single_owner_and_udp_no_replay() {
    let mut own = Ownership::default();
    assert_eq!(own.attach(1, [1; 16]).expect("attach"), 2);
    assert!(own.attach(1, [2; 16]).is_err());
    assert!(own.attach(2, [1; 16]).is_err());
    assert!(own.check(1).is_err());
    own.close();
    assert!(own.attach(2, [3; 16]).is_err());
    let mut w = ReplayWindow::default();
    assert!(w.accept(1, |_| true));
    assert!(w.accept(0, |_| true));
    assert!(!w.accept(1, |_| true));
    assert!(w.accept(200, |_| true));
    assert!(!w.accept(0, |_| true));
}
#[test]
fn absolute_grant_is_idempotent() {
    let mut c = Credit::new(8).expect("credit");
    c.spend(8).expect("spend");
    c.grant(8).expect("duplicate");
    assert_eq!(c.available(), 0);
    assert!(c.spend(1).is_err());
    c.grant(12).expect("advance");
    assert_eq!(c.available(), 4);
}
#[test]
fn xor_exact_length_multiple_loss_and_dedup() {
    let symbols = vec![Bytes::from_static(&[1, 2]), Bytes::from_static(&[3])];
    let p = parity(&symbols).expect("parity");
    assert_eq!(p.as_ref(), &[2, 2]);
    let mut page = Page::new(0, vec![2, 1], 1024).expect("page");
    assert_eq!(page.repair(p.clone()).expect("two missing"), None);
    page.insert(0, symbols[0].clone()).expect("insert");
    assert_eq!(page.repair(p).expect("repair"), Some(1));
    assert_eq!(page.take_new(1).expect("recovered").as_ref(), &[3]);
    assert!(!page.insert(1, symbols[1].clone()).expect("late original"));
    assert!(page.take_new(1).is_none());
    assert!(page.validate_bitmap(4).is_err());
}
