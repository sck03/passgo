#![allow(clippy::unwrap_used)]
use super::*;
use passgo_protocol::quota::Contract;
use passgo_protocol::wire::Value as V;

#[test]
fn required_udp_repair_excludes_streams_even_for_fragmented_datagrams() {
    for protocol in [Protocol::Mosaic, Protocol::Folio] {
        let mut flexible = Options::udp(false);
        flexible.require_repair = true;
        flexible.modes.reverse();
        let mut stream_only = flexible.clone();
        stream_only.modes = vec![Mode::StreamDgram];
        flexible.bind_protocol(protocol, 1200).unwrap();
        assert_eq!(flexible.modes, [Mode::NativeDgram]);
        assert!(stream_only.validate().is_err());
        assert!(stream_only.bind_protocol(protocol, 1200).is_err());
    }
}

#[test]
fn packet_requirement_is_enforced_before_open_and_on_accept() {
    let mut compatible = Options::udp(false).packet_size(1200);
    assert_eq!(compatible.bind_path(1200).unwrap(), 16_000);
    assert_eq!(compatible.modes, [Mode::StreamDgram]);
    assert!(
        Options::udp(true)
            .packet_size(1200)
            .bind_path(1200)
            .is_err()
    );
    assert!(Options::udp(false).packet_size(16001).validate().is_err());
    assert!(read_ok(&accept(Kind::Udp), Protocol::Quota, &compatible).is_err());
    let mut repair = Options::udp(false).packet_size(1200);
    repair.require_repair = true;
    assert!(repair.bind_path(1200).is_err());
}

fn accept(kind: Kind) -> Frame {
    Frame::new(
        Protocol::Quota,
        "ACCEPT",
        vec![
            V::U(passgo_protocol::WIRE_VERSION),
            V::from(if kind == Kind::Tcp {
                "stream"
            } else {
                "stream-dgram"
            }),
            Contract::new(Class::Normal, 0, WINDOW).encode(),
            wire::limits(if kind == Kind::Tcp { 0 } else { 1000 }, WINDOW),
            V::U(if kind == Kind::Tcp { 4096 } else { 0 }),
            V::U(if kind == Kind::Tcp { 8192 } else { 0 }),
        ],
    )
}
#[test]
fn quota_accept_honors_asymmetric_initial_credit() {
    let n = read_ok(&accept(Kind::Tcp), Protocol::Quota, &Options::tcp()).unwrap();
    assert_eq!((n.tx_grant, n.rx_grant), (4096, 8192));
    for g in [0, WINDOW as u64 + 1] {
        for i in [4, 5] {
            let mut f = accept(Kind::Tcp);
            f.fields[i] = V::U(g);
            assert!(read_ok(&f, Protocol::Quota, &Options::tcp()).is_err());
        }
    }
    let mut f = accept(Kind::Udp);
    f.fields[4] = V::U(1);
    assert!(read_ok(&f, Protocol::Quota, &Options::udp(false)).is_err());
}
#[test]
fn quota_rejects_contract_escalation_and_delivery_changes() {
    for c in [
        Contract::new(Class::Interactive, 0, WINDOW),
        Contract::new(Class::Normal, 1, WINDOW),
        Contract::new(Class::Normal, 0, WINDOW + 1),
        Contract {
            class: Class::Normal,
            age_ms: [0, 1],
            bytes: [WINDOW; 2],
        },
    ] {
        let mut f = accept(Kind::Tcp);
        f.fields[2] = c.encode();
        assert!(read_ok(&f, Protocol::Quota, &Options::tcp()).is_err());
    }
    let mut options = Options::udp(false);
    options.queue_ms = 100;
    assert!(read_ok(&accept(Kind::Udp), Protocol::Quota, &options).is_err());
    let mut f = accept(Kind::Udp);
    f.fields[2] = Contract {
        class: Class::Bulk,
        age_ms: [20, 40],
        bytes: [WINDOW; 2],
    }
    .encode();
    let n = read_ok(&f, Protocol::Quota, &options).unwrap();
    assert_eq!(n.queue_ms, 20);
    assert_eq!(n.contract.class, Class::Bulk);
}
#[test]
fn accepted_limits_do_not_allow_empty_datagrams_or_oversized_records() {
    let options = Options::udp(false);
    for limits in [
        (4095, 1000, WINDOW),
        (MAX_RECORD, 0, WINDOW),
        (4096, 5000, WINDOW),
        (MAX_RECORD, 1000, 0),
    ] {
        let mut f = accept(Kind::Udp);
        f.fields[3] = V::A(vec![
            V::U(limits.0 as u64),
            V::U(limits.1 as u64),
            V::U(limits.2 as u64),
        ]);
        assert!(read_ok(&f, Protocol::Quota, &options).is_err());
    }
    let mut f = accept(Kind::Udp);
    f.fields[3] = V::A(vec![
        V::U(MAX_RECORD as u64),
        V::U((1u64 << 40) + 1000),
        V::U(WINDOW as u64),
    ]);
    assert!(read_ok(&f, Protocol::Quota, &options).is_err());
}

#[test]
fn packet_offer_agreement_and_repair_follow_real_request_capacity() {
    for protocol in Protocol::ALL {
        let mut offer = Options::udp(false);
        let limit = offer.bind_path(500).unwrap();
        assert_eq!(limit, 340);
        let frame = open_frame(
            protocol,
            &Target::new("localhost", 80).unwrap(),
            &offer,
            limit,
        );
        assert_eq!(
            frame.fields.last().unwrap().a().unwrap()[1].u().unwrap(),
            340
        );
    }
    let mut offer = Options::udp(false);
    let mut f = accept(Kind::Udp);
    f.fields[1] = V::from("native-dgram");
    f.fields[3] = wire::limits(340, WINDOW);
    let n = read_ok(&f, Protocol::Quota, &offer).unwrap();
    assert!(n.validate_path(500, 340).is_ok());
    assert!(n.validate_path(499, 340).is_err());
    assert!(n.validate_path(600, 339).is_err());
    assert!(n.validate_path(0, 340).is_err());
    offer.repair = true;
    assert_eq!(offer.bind_path(0).unwrap(), 16_000);
    assert_eq!(offer.modes, [Mode::StreamDgram]);
    assert!(!offer.repair);
    assert!(Options::udp(true).bind_path(256).is_err());
    offer.require_repair = true;
    assert!(offer.bind_path(1200).is_err());
    let mut ordered = Options::udp(false);
    ordered.modes.reverse();
    ordered.require_repair = true;
    ordered.bind_path(1200).unwrap();
    assert_eq!(ordered.modes, [Mode::NativeDgram]);
}
