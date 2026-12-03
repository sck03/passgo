use passgo_protocol::{
    Protocol,
    wire::{Decoder, Frame, Value as V},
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
        let protocol = match prefix {
            "A" => Protocol::Anchor,
            "B" => Protocol::Quota,
            "C" => Protocol::Folio,
            _ => panic!("tag"),
        };
        let fields: Vec<_> = case["fields"]
            .as_array()
            .expect("fields")
            .iter()
            .map(value)
            .collect();
        let expected = unhex(case["record"].as_str().expect("hex"));
        assert_eq!(
            Frame::new(protocol, op, fields.clone())
                .record()
                .expect("encode")
                .as_ref(),
            expected,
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
    assert_eq!(tags.len(), 39, "every v1 operation has a fixed vector");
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
