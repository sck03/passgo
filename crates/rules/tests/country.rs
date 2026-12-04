use passgo_rules::{
    Document, Metadata,
    catalog::{self, Catalog, Group, Kind},
    country::{Country, CountryIndex},
};
use std::collections::BTreeMap;

fn catalog(kind: Kind, groups: &[(&str, &[&str])]) -> Catalog {
    let groups = groups
        .iter()
        .map(|(name, cidrs)| {
            (
                (*name).into(),
                Group {
                    document: Document {
                        cidrs: cidrs.iter().map(|c| c.parse().expect("CIDR")).collect(),
                        ..Default::default()
                    },
                    includes: vec![],
                },
            )
        })
        .collect::<BTreeMap<_, _>>();
    Catalog::decode(catalog::compile(kind, Metadata::default(), groups).expect("compile"))
        .expect("catalog")
}
#[test]
fn china_precedes_overlaps_aliases_never_authorize_and_unknown_is_closed() {
    let catalog = catalog(
        Kind::Ip,
        &[
            ("cn", &["8.8.8.0/24", "2606:4700:4700::/48"]),
            ("us", &["8.8.0.0/16", "2606:4700::/32"]),
            ("apple", &["9.9.9.0/24", "2620:fe::/48"]),
            ("aa", &["9.9.0.0/16"]),
        ],
    );
    let index = CountryIndex::from_catalog(&catalog).expect("country index");
    for ip in ["8.8.8.8", "::ffff:8.8.8.8", "2606:4700:4700::1111"] {
        assert_eq!(index.country(ip.parse().expect("IP")), Country::China);
    }
    for ip in ["8.8.4.4", "::ffff:8.8.4.4", "2606:4700:4800::1"] {
        assert_eq!(index.country(ip.parse().expect("IP")), Country::Foreign);
    }
    for ip in ["9.9.9.9", "2620:fe::9", "127.0.0.1", "::1"] {
        assert_eq!(index.country(ip.parse().expect("IP")), Country::Unknown);
    }
}
#[test]
fn missing_or_single_family_country_data_is_rejected() {
    for groups in [
        vec![("us", &["8.8.0.0/16", "2606:4700::/32"][..])],
        vec![("cn", &["8.8.8.0/24"][..]), ("us", &["9.9.9.0/24"][..])],
    ] {
        assert!(CountryIndex::from_catalog(&catalog(Kind::Ip, &groups)).is_err());
    }
}
#[test]
fn bundled_native_catalog_builds_a_compact_numeric_index() {
    let catalog = Catalog::decode(include_bytes!("../../../assets/rules/ip.pgr").to_vec())
        .expect("bundled catalog");
    let index = CountryIndex::from_catalog(&catalog).expect("bundled country index");
    assert!(index.index_bytes() < 16 * 1024 * 1024);
    assert_eq!(
        index.country("114.114.114.114".parse().expect("IP")),
        Country::China
    );
    assert_eq!(
        index.country("8.8.8.8".parse().expect("IP")),
        Country::Foreign
    );
}
