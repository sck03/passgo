//! Validate the shipped catalogs and their use by templates, not only tiny fixtures.
use passgo_core::route::{Action, OutboundMode, Profile, Routing, catalogs::Packs};
use passgo_protocol::Target;
use passgo_rules::RuleSet;

#[test]
fn every_shipped_category_compiles_and_matches_its_declared_entries() {
    let packs = Packs::bundled();
    let mut categories = 0;
    let mut entries = 0;
    for catalog in [&packs.sites, &packs.ip] {
        for name in catalog.names() {
            let doc = catalog.document(name).expect("expand shipped category");
            let set = RuleSet::from_document(doc.clone()).expect("index shipped category");
            for domain in &doc.domains {
                assert!(set.matches(domain), "{name}: exact {domain}");
            }
            for suffix in &doc.suffixes {
                assert!(set.matches(suffix), "{name}: suffix root {suffix}");
                assert!(
                    set.matches(&format!("acceptance.{suffix}")),
                    "{name}: subdomain {suffix}"
                );
            }
            for cidr in &doc.cidrs {
                let net = cidr;
                assert!(
                    set.matches(&net.network().to_string()),
                    "{name}: network {cidr}"
                );
                assert!(
                    set.matches(&net.broadcast().to_string()),
                    "{name}: end {cidr}"
                );
            }
            for keyword in &doc.keywords {
                assert!(
                    set.matches(&format!("acceptance-{keyword}.example")),
                    "{name}: keyword"
                );
            }
            assert!(!set.matches(""), "{name}: empty host must not match");
            categories += 1;
            entries += doc.len();
        }
    }
    assert!(categories > 100 && entries > 10000);
    println!("Validated {categories} shipped categories and {entries} expanded entries");
}

#[test]
fn template_mode_and_custom_rule_matrix_uses_the_bundled_data() {
    let mut routing = Routing::default();
    routing
        .load(std::path::Path::new("."))
        .expect("bundled rules");
    let explicit: Vec<passgo_core::route::Rule> = toml::from_str::<toml::Value>(
        "[[rules]]\nname='deny'\naction='reject'\ndomains=['denied.example']\n[[rules]]\nname='pin-cn'\naction='proxy'\ndomains=['qq.com']\n[[rules]]\nname='pin-direct'\naction='direct'\ndomains=['local.example']",
    ).expect("rules")["rules"].clone().try_into().expect("rules");
    for profile in [Profile::Balanced, Profile::BypassCn, Profile::ProxyAll] {
        for mode in [
            OutboundMode::Rule,
            OutboundMode::Global,
            OutboundMode::Direct,
        ] {
            routing.profile = profile;
            routing.mode = mode;
            routing
                .prepare_rules(&explicit)
                .expect("activate categories");
            for (host, action) in [
                ("denied.example", Action::Reject),
                ("qq.com", Action::Proxy),
                ("local.example", Action::Direct),
            ] {
                assert_eq!(
                    routing
                        .decide(&explicit, &Target::new(host, 443).expect("target"))
                        .expect("custom rule")
                        .action,
                    action
                );
            }
            let expected = if mode == OutboundMode::Direct
                || (mode == OutboundMode::Rule && profile == Profile::BypassCn)
            {
                Action::Direct
            } else {
                Action::Proxy
            };
            for host in ["www.baidu.com", "2001:250::1"] {
                assert_eq!(
                    routing
                        .decide(&explicit, &Target::new(host, 443).expect("target"))
                        .map(|r| r.action)
                        .unwrap_or_default(),
                    expected,
                    "{profile:?}/{mode:?}/{host}"
                );
            }
            let expected = if mode == OutboundMode::Direct {
                Action::Direct
            } else {
                Action::Proxy
            };
            assert_eq!(
                routing
                    .decide(
                        &explicit,
                        &Target::new("unlisted.invalid", 443).expect("target")
                    )
                    .map(|r| r.action)
                    .unwrap_or_default(),
                expected
            );
        }
    }
}
