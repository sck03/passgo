use passgo_core::route::{
    Action, Profile, Routing,
    catalogs::{self, Packs},
    ruleset::{
        Document, Metadata,
        catalog::{self, Group, Kind},
    },
    update,
};
use passgo_protocol::Target;
use sha2::{Digest, Sha256};
#[test]
fn bundled_dual_stack_cn_and_atomic_failure_preserve_valid_data() {
    let root = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../.local/tests")
        .join(format!("rules-{}", hex::encode(rand::random::<[u8; 8]>())));
    std::fs::create_dir_all(&root).expect("test directory");
    let mut routing = Routing::default();
    routing.load(&root).expect("bundled load");
    routing.profile = Profile::BypassCn;
    routing
        .prepare_rules(&[])
        .expect("activate profile categories");
    for host in ["www.baidu.com", "qq.com", "2001:250::1"] {
        assert_eq!(
            routing
                .decide(&[], &Target::new(host, 443).expect("target"))
                .expect("CN")
                .action,
            Action::Direct
        );
    }
    assert!(
        routing
            .decide(&[], &Target::new("unknown.invalid", 443).expect("target"))
            .is_none()
    );
    let pack = Document::parse(b"version=1\nsuffixes=['custom.example']")
        .expect("source")
        .compile()
        .expect("pack");
    let path = root.join("custom.pgr");
    update::publish(&path, &pack).expect("initial publish");
    assert!(update::publish(&path, b"PGR1broken").is_err());
    assert_eq!(std::fs::read(&path).expect("retained bytes"), pack);
    update::publish(&path, &pack).expect("replace existing on this OS");
    let checksum = hex::encode(Sha256::digest(&pack));
    let config = format!(
        "profile='bypass-cn'\n[[rule_sets]]\nname='custom'\npath='custom.pgr'\nsha256='{checksum}'"
    );
    let mut custom: Routing = toml::from_str(&config).expect("routing source");
    for name in ["cn", "sites:apple", "ip:cn"] {
        let mut reserved: Routing =
            toml::from_str(&config.replace("name='custom'", &format!("name='{name}'")))
                .expect("source");
        assert!(
            reserved.load(&root).is_err(),
            "custom data must not shadow built-in categories"
        );
    }
    custom.load(&root).expect("custom set");
    let rules =
        vec![toml::from_str("name='custom'\naction='direct'\nrule_set='custom'").expect("rule")];
    let target = Target::new("custom.example", 443).expect("target");
    assert!(custom.decide(&rules, &target).is_some());
    std::fs::write(&path, b"corrupt").expect("corrupt fixture");
    assert!(custom.load(&root).is_err());
    assert!(
        custom.decide(&rules, &target).is_some(),
        "failed load must preserve active index"
    );
    let builtin = Packs::bundled();
    assert_eq!(builtin.sites.metadata().sources.len(), 2);
    assert_eq!(builtin.ip.metadata().sources.len(), 4);
    for (name, host) in [
        ("sites:apple", "www.apple.com"),
        ("sites:microsoft", "www.microsoft.com"),
        ("sites:tencent", "qq.com"),
        ("ip:apple", "17.1.2.3"),
        ("ip:cn", "2001:250::1"),
    ] {
        assert!(
            builtin.set(name).expect("category").matches(host),
            "{name}/{host}"
        );
    }
    std::fs::remove_file(&path).expect("cleanup fixture");
    std::fs::remove_dir(&root).expect("cleanup directory");
}

#[test]
fn pair_activation_cancellation_lock_retention_and_corruption_recovery() {
    let root = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../.local/tests")
        .join(format!(
            "catalogs-{}",
            hex::encode(rand::random::<[u8; 8]>())
        ));
    let pack = |kind, text: &str| {
        catalog::compile(
            kind,
            Metadata::default(),
            std::collections::BTreeMap::from([(
                "sample".into(),
                Group {
                    document: Document::parse(text.as_bytes()).expect("source"),
                    includes: vec![],
                },
            )]),
        )
        .expect("pack")
    };
    let sites1 = pack(Kind::Sites, "version=1\nsuffixes=['one.example']");
    let sites2 = pack(Kind::Sites, "version=1\nsuffixes=['two.example']");
    let sites3 = pack(Kind::Sites, "version=1\nsuffixes=['three.example']");
    let ip = pack(
        Kind::Ip,
        "version=1\ncidrs=['2001:db8::/32','192.0.2.0/24']",
    );
    catalogs::prepare(&root, &sites1, &ip)
        .expect("prepare")
        .commit()
        .expect("commit");
    let pending = catalogs::prepare(&root, &sites2, &ip).expect("prepare only");
    assert!(
        catalogs::prepare(&root, &sites3, &ip).is_err(),
        "one cross-process writer"
    );
    assert!(
        Packs::load(&root)
            .expect("current")
            .set("sites:sample")
            .expect("set")
            .matches("one.example")
    );
    drop(pending);
    assert!(catalogs::prepare(&root, &sites2, b"broken").is_err());
    catalogs::prepare(&root, &sites2, &ip)
        .expect("retry")
        .commit()
        .expect("commit");
    let active = Packs::load(&root).expect("current");
    catalogs::prepare(&root, &sites3, &ip)
        .expect("third")
        .commit()
        .expect("commit");
    assert_eq!(
        std::fs::read_dir(root.join("versions"))
            .expect("versions")
            .count(),
        2
    );
    assert!(
        active
            .set("sites:sample")
            .expect("live index")
            .matches("two.example")
    );
    let current = std::fs::read_to_string(root.join("current")).expect("pointer");
    std::fs::write(
        root.join("versions").join(current).join("ip.pgr"),
        b"corrupt",
    )
    .expect("corrupt");
    let fallback = Packs::load(&root).expect("previous generation");
    assert!(
        fallback
            .set("sites:sample")
            .expect("fallback category")
            .matches("two.example")
    );
    assert!(
        fallback
            .set("ip:sample")
            .expect("v6")
            .matches("2001:db8::1")
    );
    catalogs::prepare(&root, &sites3, &ip)
        .expect("repair damaged generation")
        .commit()
        .expect("activate repair");
    assert!(
        Packs::load(&root)
            .expect("repaired")
            .set("sites:sample")
            .expect("category")
            .matches("three.example")
    );
    let previous = std::fs::read(root.join("previous")).expect("rollback pointer");
    catalogs::prepare(&root, &sites3, &ip)
        .expect("same pair")
        .commit()
        .expect("idempotent");
    assert_eq!(
        std::fs::read(root.join("previous")).expect("kept previous"),
        previous
    );
}
