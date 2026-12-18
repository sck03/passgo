use passgo_core::{
    config::EgressConfig,
    policy::Policy,
    route::{catalogs, release::Publication},
};
use passgo_rules::{
    Document, Metadata,
    catalog::{self, Group, Kind},
};
use std::{
    collections::BTreeMap,
    path::PathBuf,
    time::{SystemTime, UNIX_EPOCH},
};
struct Fixture(PathBuf);
impl Fixture {
    fn new() -> Self {
        let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../.local/tests")
            .join(format!("pgr-policy-{}", rand::random::<u64>()));
        Self(path)
    }
    fn config(&self) -> EgressConfig {
        EgressConfig {
            rule_cache: Some(self.0.clone()),
            ..Default::default()
        }
    }
    fn publish(&self, deny: bool, stamp: bool) {
        let (sites, ip) = packs(deny);
        let mut prepared = catalogs::prepare(&self.0, &sites, &ip).expect("prepare");
        if stamp {
            prepared = prepared
                .with_publication(publication())
                .expect("publication");
        }
        prepared.commit().expect("commit");
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}
fn publication() -> Publication {
    Publication {
        tag: "test-publication".into(),
        published_at: SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("clock")
            .as_secs(),
    }
}
fn packs(deny: bool) -> (Vec<u8>, Vec<u8>) {
    let sites = catalog::compile(
        Kind::Sites,
        Metadata::default(),
        BTreeMap::from([(
            "cn".into(),
            Group {
                document: Document {
                    suffixes: vec!["example.cn".into()],
                    ..Default::default()
                },
                includes: vec![],
            },
        )]),
    )
    .expect("sites");
    let mut groups = BTreeMap::new();
    for (name, cidrs) in [
        (
            "cn",
            if deny {
                "8.8.8.0/24,2400:3200::/32"
            } else {
                "114.0.0.0/8,2400:3200::/32"
            },
        ),
        ("us", "8.8.0.0/16,2606:4700::/32"),
    ] {
        groups.insert(
            name.into(),
            Group {
                document: Document {
                    cidrs: cidrs.split(',').map(|c| c.parse().expect("CIDR")).collect(),
                    ..Default::default()
                },
                includes: vec![],
            },
        );
    }
    (
        sites,
        catalog::compile(Kind::Ip, Metadata::default(), groups).expect("ip"),
    )
}
#[test]
fn published_pgr_reloads_numeric_policy_and_failed_updates_keep_current_authorization() {
    let fixture = Fixture::new();
    fixture.publish(false, true);
    let policy = Policy::new(fixture.config()).expect("policy");
    let mut changed = policy.subscribe();
    let ip = "8.8.8.8".parse().expect("IP");
    assert!(policy.check(ip).is_ok());
    assert!(policy.check("9.9.9.9".parse().expect("IP")).is_err());
    assert!(!policy.refresh_rules().expect("unchanged"));
    fixture.publish(true, true);
    assert!(policy.refresh_rules().expect("reload"));
    assert!(changed.has_changed().expect("generation"));
    changed.borrow_and_update();
    assert!(policy.check(ip).is_err());
    assert!(policy.check("::ffff:8.8.8.8".parse().expect("IP")).is_err());
    let version = policy.version();
    let id = std::fs::read_to_string(fixture.0.join("current")).expect("pointer");
    std::fs::write(
        fixture.0.join("versions").join(id).join("ip.pgr"),
        b"corrupted",
    )
    .expect("corrupt fixture");
    assert!(policy.refresh_rules().is_err());
    assert_eq!(policy.version(), version);
    assert!(!changed.has_changed().expect("unchanged generation"));
    assert!(
        policy.check(ip).is_err(),
        "never revert to the previous allowing generation"
    );
}
#[test]
fn missing_expired_future_publications_and_legacy_mmdb_are_rejected() {
    let fixture = Fixture::new();
    fixture.publish(false, false);
    assert!(Policy::new(fixture.config()).is_err());
    let (sites, ip) = packs(false);
    // Leave a full day beyond the allowed skew; disk staging can cross a second.
    for published_at in [1, publication().published_at + 2 * 86400] {
        assert!(
            catalogs::prepare(&fixture.0, &sites, &ip)
                .expect("prepare")
                .with_publication(Publication {
                    published_at,
                    ..publication()
                })
                .is_err()
        );
    }
    assert!(toml::from_str::<EgressConfig>("geoip_file='country.mmdb'").is_err());
}

#[test]
fn receipt_is_transactional_and_cannot_roll_back_across_generations() {
    let fixture = Fixture::new();
    fixture.publish(false, true);
    let before = catalogs::Packs::load_current(&fixture.0).expect("current");
    let stamp = before
        .publication
        .as_ref()
        .expect("publication")
        .published_at;
    let (sites, ip) = packs(false);
    let prepared = catalogs::prepare(&fixture.0, &sites, &ip)
        .expect("prepare")
        .with_publication(Publication {
            published_at: stamp + 1,
            ..publication()
        })
        .expect("stage receipt");
    assert_eq!(
        catalogs::Packs::load_current(&fixture.0)
            .expect("valid test fixture")
            .publication
            .as_ref()
            .expect("valid test fixture")
            .published_at,
        stamp
    );
    drop(prepared);
    assert_eq!(
        catalogs::Packs::load_current(&fixture.0)
            .expect("valid test fixture")
            .publication
            .as_ref()
            .expect("valid test fixture")
            .published_at,
        stamp
    );
    catalogs::prepare(&fixture.0, &sites, &ip)
        .expect("prepare")
        .with_publication(Publication {
            published_at: stamp + 1,
            ..publication()
        })
        .expect("stage receipt")
        .commit()
        .expect("publish receipt");
    assert_eq!(
        catalogs::Packs::load_current(&fixture.0)
            .expect("valid test fixture")
            .publication
            .as_ref()
            .expect("valid test fixture")
            .published_at,
        stamp + 1
    );
    let (sites, ip) = packs(true);
    assert!(
        catalogs::prepare(&fixture.0, &sites, &ip)
            .expect("prepare")
            .with_publication(Publication {
                published_at: stamp,
                ..publication()
            })
            .is_err()
    );
    assert_eq!(
        catalogs::Packs::load_current(&fixture.0)
            .expect("valid test fixture")
            .id,
        before.id
    );
}

#[test]
fn oversized_or_corrupt_receipt_is_rejected_but_stale_routing_data_is_retained() {
    let fixture = Fixture::new();
    fixture.publish(false, true);
    let id = std::fs::read_to_string(fixture.0.join("current")).expect("valid test fixture");
    let receipt = fixture.0.join("versions").join(id).join("publication.json");
    let (sites, ip) = packs(false);
    for bytes in [vec![b' '; 4097], b"invalid".to_vec()] {
        std::fs::write(&receipt, bytes).expect("valid test fixture");
        assert!(catalogs::Packs::load_current(&fixture.0).is_err());
        assert!(
            catalogs::prepare(&fixture.0, &sites, &ip)
                .expect("prepare")
                .with_publication(publication())
                .is_err()
        );
    }
    std::fs::write(
        receipt,
        serde_json::to_vec(&Publication {
            published_at: 1,
            ..publication()
        })
        .expect("valid test fixture"),
    )
    .expect("valid test fixture");
    assert!(catalogs::Packs::load_current(&fixture.0).is_ok());
    assert!(
        Policy::new(fixture.config()).is_err(),
        "stale routing data never authorizes server egress"
    );
}
