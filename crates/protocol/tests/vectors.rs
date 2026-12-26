use passgo_protocol::{
    Error, MAX_COUNTER, MAX_RECORD, Protocol,
    wire::{Decoder, Frame, Value as V, get_varint, put_varint},
};
use serde_json::Value;

fn unhex(text: &str) -> Vec<u8> {
    text.as_bytes()
        .as_chunks::<2>()
        .0
        .iter()
        .map(|pair| u8::from_str_radix(std::str::from_utf8(pair).expect("ASCII"), 16).expect("hex"))
        .collect()
}
fn value(v: &Value) -> V {
    match v {
        Value::Null => V::Null,
        Value::Bool(v) => V::Bool(*v),
        Value::Number(v) => V::U(v.as_u64().expect("unsigned")),
        Value::String(v) => V::T(v.clone()),
        Value::Array(v) => V::A(v.iter().map(value).collect()),
        Value::Object(v) => V::B(unhex(v["bytes"].as_str().expect("byte string")).into()),
    }
}

#[test]
fn all_wire_messages_match_independent_vectors_at_every_split() {
    let fixture: Value = serde_json::from_str(include_str!("vectors-v1.json")).expect("fixture");
    let mut tags = std::collections::BTreeSet::new();
    for case in fixture["valid"].as_array().expect("vectors") {
        let tag = case["tag"].as_str().expect("tag");
        tags.insert(tag);
        let (prefix, op) = tag.split_once('_').expect("tag");
        let protocol = passgo_protocol::registry::DESCRIPTORS
            .iter()
            .find(|descriptor| descriptor.prefix == prefix)
            .expect("registered tag")
            .id;
        let fields: Vec<_> = case["fields"]
            .as_array()
            .expect("fields")
            .iter()
            .map(value)
            .collect();
        let expected = unhex(case["record"].as_str().expect("hex"));
        let frame = Frame::new(protocol, op, fields.clone());
        assert_eq!(frame.record().expect("record").as_ref(), expected, "{tag}");
        let (_, prefix) = get_varint(&expected)
            .expect("valid length")
            .expect("complete prefix");
        assert_eq!(
            frame.encode().expect("body").as_ref(),
            &expected[prefix..],
            "{tag}"
        );
        for split in 0..=expected.len() {
            let mut decoder = Decoder::default();
            decoder.push(&expected[..split]).expect("prefix");
            let first = decoder.next_frame().expect("prefix decode");
            assert_eq!(first.is_some(), split == expected.len(), "{tag}/{split}");
            decoder.push(&expected[split..]).expect("suffix");
            let frame = first
                .or_else(|| decoder.next_frame().expect("decode"))
                .expect("frame");
            assert_eq!(frame.protocol, protocol);
            assert_eq!(frame.op, op);
            assert!(frame.fields == fields, "{tag}/{split}");
            assert!(decoder.next_frame().expect("no extra").is_none());
            decoder.finish().expect("complete");
        }
        for end in 1..expected.len() {
            let mut decoder = Decoder::default();
            decoder.push(&expected[..end]).expect("prefix");
            assert!(decoder.next_frame().expect("partial").is_none());
            assert!(decoder.finish().is_err(), "{tag}/{end} truncated");
        }
    }
    assert_eq!(tags.len(), 69, "every operation has a fixed vector");
}

#[test]
fn record_widths_exclude_the_prefix_from_the_body_limit() -> passgo_protocol::Result<()> {
    let packet = |n| {
        Frame::new(
            Protocol::Quota,
            "PACKET",
            vec![V::U(0), V::B(vec![7; n].into())],
        )
    };
    for (payload, body, width) in [
        (50, 63, 1),
        (51, 64, 2),
        (16_369, 16_383, 2),
        (16_370, 16_384, 4),
        (MAX_RECORD - 14, MAX_RECORD, 4),
    ] {
        let frame = packet(payload);
        let record = frame.record()?;
        let prepared = frame.prepare()?;
        assert_eq!(prepared.body_len(), body);
        assert_eq!(prepared.record_len()?, record.len());
        let wrapped = prepared.encode_after(&[0xa5; 8])?;
        assert_eq!(&wrapped[..8], &[0xa5; 8]);
        assert_eq!(&wrapped[8..], &record[width..]);
        assert!(matches!(
            frame.prepare()?.encode_after(&[0; 9]),
            Err(Error::TooLarge)
        ));
        assert_eq!(get_varint(&record)?, Some((body as u64, width)));
        assert_eq!(record.len(), body + width);
        assert_eq!(&record[width..], frame.encode()?);
        let mut decoder = Decoder::default();
        decoder.push(&record[..record.len() - 1])?;
        assert!(decoder.next_frame()?.is_none());
        decoder.push(&record[record.len() - 1..])?;
        assert!(decoder.next_frame()?.expect("complete body").fields == frame.fields);
        decoder.finish()?;
    }
    let too_big = packet(MAX_RECORD - 13);
    assert!(matches!(too_big.prepare(), Err(Error::TooLarge)));
    assert!(matches!(too_big.encode(), Err(Error::TooLarge)));
    assert!(matches!(too_big.record(), Err(Error::TooLarge)));
    Ok(())
}

#[test]
fn nested_field_bounds_apply_before_both_kinds_of_encoding() -> passgo_protocol::Result<()> {
    let seal = |v| {
        Frame::new(
            Protocol::Folio,
            "SEAL",
            vec![V::U(0), V::U(MAX_COUNTER), v, V::from("udp")],
        )
    };
    let mut nested = V::U(23);
    for _ in 0..7 {
        nested = V::A(vec![nested]);
    }
    let frame = seal(nested.clone());
    assert!(Frame::decode(&frame.encode()?)?.fields == frame.fields);
    for v in [
        V::A(vec![nested]),
        V::A(vec![V::Null; 33]),
        V::A(vec![V::T("x".repeat(1025))]),
        V::A(vec![V::B(vec![0; MAX_RECORD].into())]),
    ] {
        let f = seal(v);
        assert!(matches!(f.encode(), Err(Error::TooLarge)));
        assert!(matches!(f.record(), Err(Error::TooLarge)));
    }
    let invalid = seal(V::A(vec![V::U(MAX_COUNTER + 1)]));
    assert!(matches!(invalid.record(), Err(Error::Protocol)));
    assert!(matches!(invalid.encode(), Err(Error::Protocol)));
    Ok(())
}

#[test]
fn varint_appends_canonical_values_and_rejects_overflow_without_writing()
-> passgo_protocol::Result<()> {
    let mut out = vec![0xff];
    for (n, width) in [
        (0, 1),
        (63, 1),
        (64, 2),
        (16383, 2),
        (16384, 4),
        (0x3fff_ffff, 4),
        (0x4000_0000, 8),
        (MAX_COUNTER, 8),
    ] {
        let start = out.len();
        put_varint(n, &mut out)?;
        assert_eq!(out.len(), start + width);
        assert_eq!(get_varint(&out[start..])?, Some((n, width)));
    }
    let old = out.clone();
    assert!(matches!(
        put_varint(MAX_COUNTER + 1, &mut out),
        Err(Error::TooLarge)
    ));
    assert_eq!(old, out);
    Ok(())
}

#[test]
fn every_wire_field_rejects_wrong_types_and_cardinality() {
    let fixture: Value = serde_json::from_str(include_str!("vectors-v1.json")).expect("fixture");
    for case in fixture["invalid"].as_array().expect("vectors") {
        let mut decoder = Decoder::default();
        decoder
            .push(&unhex(case["record"].as_str().expect("hex")))
            .expect("push");
        assert!(decoder.next_frame().is_err(), "{}", case["case"]);
    }
}
