use super::*;
use crate::{
    Metadata, RuleSet,
    catalog::{self, Group},
};
use std::{
    collections::BTreeMap,
    net::{Ipv4Addr, Ipv6Addr},
};

fn document(cidrs: &[&str]) -> Document {
    Document {
        cidrs: cidrs
            .iter()
            .map(|s| s.parse().expect("fixture CIDR"))
            .collect(),
        ..Document::default()
    }
}
fn compare(doc: Document) {
    let index = IpIndex::compile(doc.clone()).expect("compact index");
    let reference = RuleSet::from_document(doc).expect("range index");
    for address in [
        "0.0.0.0",
        "0.0.0.1",
        "255.255.255.254",
        "255.255.255.255",
        "192.0.2.0",
        "192.0.2.127",
        "192.0.2.128",
        "192.0.2.255",
        "198.51.100.1",
        "::",
        "::1",
        "ffff:ffff:ffff:ffff:ffff:ffff:ffff:ffff",
        "2001:db8::",
        "2001:db8:1::1",
        "::ffff:192.0.2.1",
    ] {
        let ip = address.parse().expect("fixture IP");
        assert_eq!(index.matches(ip), reference.matches_ip(ip), "{address}");
    }
    let mut seed = 0x5eed_u128;
    for _ in 0..20_000 {
        seed = seed.wrapping_mul(0xda942042e4dd58b5).wrapping_add(1);
        for ip in [
            IpAddr::V4(Ipv4Addr::from(seed as u32)),
            IpAddr::V6(Ipv6Addr::from(seed)),
            IpAddr::V6(Ipv4Addr::from(seed as u32).to_ipv6_mapped()),
        ] {
            assert_eq!(index.matches(ip), reference.matches_ip(ip));
        }
    }
}
#[test]
fn zero_prefixes_and_maximum_host_prefixes_match_range_reference() {
    compare(document(&["0.0.0.0/0", "::/0"]));
    compare(document(&[
        "0.0.0.0/32",
        "255.255.255.255/32",
        "::/128",
        "ffff:ffff:ffff:ffff:ffff:ffff:ffff:ffff/128",
    ]));
}
#[test]
fn overlap_normalization_and_mapped_ipv4_match_range_reference() {
    compare(document(&[
        "192.0.2.0/24",
        "192.0.2.128/25",
        "192.0.2.9/32",
        "2001:db8::/32",
        "2001:db8:1::/48",
        "2001:db8:1::1/128",
    ]));
}
#[test]
fn country_priority_unknown_and_service_aliases_remain_distinct() {
    let groups = BTreeMap::from([
        (
            "cn".into(),
            Group {
                document: document(&["192.0.2.0/25", "2001:db8:1::/48"]),
                ..Group::default()
            },
        ),
        (
            "us".into(),
            Group {
                document: document(&["192.0.2.0/24", "2001:db8::/32"]),
                ..Group::default()
            },
        ),
        (
            "service-alias".into(),
            Group {
                document: document(&["198.51.100.0/24", "2001:db9::/32"]),
                ..Group::default()
            },
        ),
    ]);
    let bytes = catalog::compile(Kind::Ip, Metadata::default(), groups).expect("catalog");
    let index = CountryIndex::from_catalog(&Catalog::decode(bytes).expect("decode"))
        .expect("country index");
    for address in ["192.0.2.1", "::ffff:192.0.2.1", "2001:db8:1::1"] {
        assert_eq!(index.country(address.parse().expect("IP")), Country::China);
    }
    for address in ["192.0.2.200", "::ffff:192.0.2.200", "2001:db8:2::1"] {
        assert_eq!(
            index.country(address.parse().expect("IP")),
            Country::Foreign
        );
    }
    for address in ["198.51.100.1", "2001:db9::1", "203.0.113.1"] {
        assert_eq!(
            index.country(address.parse().expect("IP")),
            Country::Unknown
        );
    }
}
#[test]
fn bundled_country_boundaries_match_reference_with_smaller_payload() {
    let catalog = Catalog::decode_static(include_bytes!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../assets/rules/ip.pgr"
    )))
    .expect("bundled catalog");
    let china = catalog.document("cn").expect("cn");
    let mut foreign = Document::default();
    for name in catalog
        .names()
        .filter(|name| CODES.split_ascii_whitespace().any(|code| code == *name))
    {
        foreign
            .cidrs
            .extend(catalog.document(name).expect("country").cidrs);
    }
    foreign.cidrs = ipnet::IpNet::aggregate(&foreign.cidrs);
    let index = CountryIndex::from_catalog(&catalog).expect("compact index");
    let mut addresses = Vec::new();
    for doc in [&china, &foreign] {
        for net in &doc.cidrs {
            addresses.push(net.network());
            addresses.push(net.broadcast());
            match (net.network(), net.broadcast()) {
                (IpAddr::V4(start), IpAddr::V4(end)) => {
                    if let Some(value) = u32::from(start).checked_sub(1) {
                        addresses.push(IpAddr::V4(value.into()));
                    }
                    if let Some(value) = u32::from(end).checked_add(1) {
                        addresses.push(IpAddr::V4(value.into()));
                    }
                }
                (IpAddr::V6(start), IpAddr::V6(end)) => {
                    if let Some(value) = u128::from(start).checked_sub(1) {
                        addresses.push(IpAddr::V6(value.into()));
                    }
                    if let Some(value) = u128::from(end).checked_add(1) {
                        addresses.push(IpAddr::V6(value.into()));
                    }
                }
                _ => unreachable!("one CIDR family"),
            }
        }
    }
    let china = RuleSet::from_document(china).expect("reference cn");
    let foreign = RuleSet::from_document(foreign).expect("reference foreign");
    assert!(index.index_bytes() < china.index_bytes() + foreign.index_bytes());
    for ip in addresses {
        let expected = if china.matches_ip(ip) {
            Country::China
        } else if foreign.matches_ip(ip) {
            Country::Foreign
        } else {
            Country::Unknown
        };
        assert_eq!(index.country(ip), expected);
        if let IpAddr::V4(ip) = ip {
            assert_eq!(index.country(IpAddr::V6(ip.to_ipv6_mapped())), expected);
        }
    }
}
