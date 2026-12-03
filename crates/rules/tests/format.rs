use passgo_rules::{Document, Format, RuleSet, import};
use sha2::{Digest, Sha256};
fn sample() -> Document {
    Document::parse(b"version=1\ndomains=['Exact.Example.']\nsuffixes=['Example.CN.','example.cn']\ncidrs=['203.0.113.9/24','2001:db8::/32']").expect("source")
}
fn rehash(bytes: &mut [u8]) {
    let mut h = Sha256::new();
    h.update(&bytes[..20]);
    h.update(&bytes[52..]);
    bytes[20..52].copy_from_slice(&h.finalize());
}
#[test]
fn deterministic_roundtrip_and_indexed_boundaries() {
    let doc = sample();
    let bytes = doc.compile().expect("compile");
    assert_eq!(doc.len(), 4);
    assert_eq!(
        Document::parse(&bytes)
            .expect("decode")
            .compile()
            .expect("recompile"),
        bytes
    );
    let set = RuleSet::decode(&bytes).expect("set");
    for s in [
        "exact.example",
        "example.cn",
        "sub.example.cn",
        "203.0.113.17",
        "::ffff:203.0.113.17",
        "2001:db8::1",
    ] {
        assert!(set.matches(s), "{s}");
    }
    for s in [
        "sub.exact.example",
        "notexample.cn",
        "example.cn.evil",
        "203.0.114.1",
        "2001:db9::1",
    ] {
        assert!(!set.matches(s), "{s}");
    }
}
#[test]
fn rejects_truncation_corruption_unknown_records_and_trailing_data() {
    let bytes = sample().compile().expect("compile");
    for n in 0..bytes.len() {
        assert!(Document::parse(&bytes[..n]).is_err(), "truncation {n}");
    }
    for i in 0..bytes.len() {
        let mut bad = bytes.clone();
        bad[i] ^= 0x40;
        assert!(Document::parse(&bad).is_err(), "corruption {i}");
    }
    let mut bad = bytes.clone();
    bad.push(0);
    assert!(Document::parse(&bad).is_err());
    let meta = u32::from_be_bytes(bytes[8..12].try_into().expect("metadata length")) as usize;
    let mut bad = bytes.clone();
    bad[52 + meta] = 9;
    rehash(&mut bad);
    assert!(Document::parse(&bad).is_err());
    let mut bad = bytes.clone();
    bad[12..16].copy_from_slice(&u32::MAX.to_be_bytes());
    rehash(&mut bad);
    assert!(Document::parse(&bad).is_err());
    let mut bad = bytes;
    bad[53 + meta..55 + meta].copy_from_slice(&u16::MAX.to_be_bytes());
    rehash(&mut bad);
    assert!(Document::parse(&bad).is_err());
}
#[test]
fn strict_source_conversion_does_not_import_resolvers_or_commands() {
    let doc = import(
        b"# comment\nserver=/example.cn/192.0.2.53\n",
        Format::Dnsmasq,
    )
    .expect("dnsmasq");
    assert_eq!(doc.suffixes, ["example.cn"]);
    assert!(doc.cidrs.is_empty());
    for text in [
        "address=/example.cn/1.2.3.4",
        "server=/example.cn/evil",
        "include=/etc/passwd",
    ] {
        assert!(import(text.as_bytes(), Format::Dnsmasq).is_err());
    }
    assert!(import(b"0.0.0.0", Format::Domains).is_err());
    assert!(import(b"example.cn/$()", Format::Domains).is_err());
    assert!(import(b"203.0.113.0/33", Format::Cidr).is_err());
}
