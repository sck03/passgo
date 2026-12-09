use passgo_core::{
    config::ClientConfig,
    route::{Action, Routing, Rule},
};
use passgo_protocol::{Kind, Target};

fn parse_rule(expression: &str) -> Rule {
    toml::from_str(&format!(
        "name='fixture'\naction='reject'\n[match]\n{expression}"
    ))
    .expect("rule syntax")
}
fn decision(expression: &str, host: &str, port: u16, kind: Kind) -> bool {
    let rule = parse_rule(expression);
    rule.validate().expect("valid expression");
    Routing::default()
        .decide_flow(&[rule], &Target::new(host, port).expect("target"), kind)
        .is_some_and(|r| r.action == Action::Reject)
}
#[test]
fn typed_conditions_normalize_domains_bound_suffixes_and_match_port_endpoints() {
    for (expression, yes, no) in [
        ("domain=['EXAMPLE.COM.']", "example.com", "www.example.com"),
        (
            "domain_suffix=['.EXAMPLE.COM.']",
            "www.example.com",
            "badexample.com",
        ),
        (
            "domain_keyword=['VOICE']",
            "eu.voice.example",
            "video.example",
        ),
        (
            r#"domain_regex=['^api[0-9]+\.example$']"#,
            "api12.example",
            "xapi12.example",
        ),
    ] {
        assert!(decision(expression, yes, 443, Kind::Tcp));
        assert!(!decision(expression, no, 443, Kind::Tcp));
    }
    for port in [1000, 1001, 2000] {
        assert!(decision(
            "port_range=['1000-2000']\nnetwork=['udp']",
            "example.com",
            port,
            Kind::Udp
        ));
    }
    for port in [999, 2001] {
        assert!(!decision(
            "port_range=['1000-2000']",
            "example.com",
            port,
            Kind::Tcp
        ));
    }
    assert!(!decision(
        "port_range=['1000-2000']\nnetwork=['udp']",
        "example.com",
        1000,
        Kind::Tcp
    ));
    assert!(decision(
        "ip_cidr=['192.0.2.0/24']\nip_version=[4]",
        "::ffff:192.0.2.7",
        443,
        Kind::Tcp
    ));
    assert!(decision(
        "ip_cidr=['2001:db8::/32']\nip_version=[6]",
        "2001:db8::7",
        443,
        Kind::Tcp
    ));
}
#[test]
fn logical_groups_use_and_between_fields_and_preserve_unknown_under_not() {
    let expression = r#"
all=[{any=[{domain_suffix=['example.com']},{ip_cidr=['192.0.2.0/24']}]},{port=[443]},{not={network=['udp']}}]
"#;
    for host in ["a.example.com", "192.0.2.8"] {
        assert!(decision(expression, host, 443, Kind::Tcp));
    }
    assert!(!decision(expression, "a.example.com", 80, Kind::Tcp));
    assert!(!decision(expression, "a.example.com", 443, Kind::Udp));
    assert!(!decision(
        "not={ip_cidr=['192.0.2.0/24']}",
        "name.example",
        443,
        Kind::Tcp
    ));
    assert!(!decision(
        "not={domain_suffix=['example.com']}",
        "203.0.113.7",
        443,
        Kind::Tcp
    ));
    let rule = parse_rule("not={network=['udp']}");
    rule.validate().expect("validate");
    assert!(!rule.matches(&Target::new("example.com", 443).expect("target")));
    assert!(
        Routing::default()
            .decide_dns(&[rule], &Target::new("example.com", 53).expect("target"))
            .is_none()
    );
    let rule = parse_rule("not={port=[443]}");
    rule.validate().expect("validate");
    assert!(
        Routing::default()
            .decide_dns(&[rule], &Target::new("example.com", 53).expect("target"))
            .is_none()
    );
}
#[test]
fn malformed_and_excessive_expressions_are_rejected_before_use() {
    for expression in [
        "",
        "port=[0]",
        "ip_version=[5]",
        "domain_keyword=['']",
        "domain=['*.example.com']",
        "domain_regex=['(']",
        "domain_regex=['(?=a)']",
    ] {
        assert!(parse_rule(expression).validate().is_err(), "{expression}");
    }
    for expression in [
        "all=[]",
        "any=[]",
        "port_range=['2000-1000']",
        "port_range=['0-1']",
        "network=['icmp']",
        "process_name=['app']",
    ] {
        assert!(
            toml::from_str::<Rule>(&format!(
                "name='bad'\naction='direct'\n[match]\n{expression}"
            ))
            .is_err(),
            "{expression}"
        );
    }
    let mut nested = "domain=['example.com']".to_owned();
    for _ in 0..8 {
        nested = format!("not={{{nested}}}");
    }
    assert!(
        toml::from_str::<Rule>(&format!("name='deep'\naction='direct'\n[match]\n{nested}"))
            .is_err()
    );
    let wide = format!("all=[{}]", vec!["{domain=['example.com']}"; 128].join(","));
    assert!(
        toml::from_str::<Rule>(&format!("name='wide'\naction='direct'\n[match]\n{wide}")).is_err()
    );
}
#[test]
fn nested_categories_and_dns_types_survive_serialization_and_repreparation() {
    let mut config: ClientConfig = toml::from_str(
        r#"
listen=['127.0.0.1:0']
[[nodes]]
name='fixture'
host='127.0.0.1'
port=443
server_name='localhost'
token_env='TOKEN'
[[rules]]
name='service'
action='reject'
[rules.match]
all=[{rule_set=['sites:github']},{network=['udp']}]
[dns]
listen='127.0.0.1:0'
direct_resolver='127.0.0.1:5353'
proxy_resolver='127.0.0.1:5353'
fake_ip=true
[[dns.rules]]
query_type=['AAAA']
resolver='reject'
[dns.rules.match]
rule_set=['sites:github']
"#,
    )
    .expect("config");
    for _ in 0..2 {
        config
            .routing
            .load(std::path::Path::new("."))
            .expect("packs");
        config
            .routing
            .prepare(&config.rules, config.dns.as_ref())
            .expect("categories");
        config.validate().expect("validate");
        let target = Target::new("github.com", 443).expect("target");
        assert_eq!(
            config
                .routing
                .decide_flow(&config.rules, &target, Kind::Udp)
                .expect("rule")
                .action,
            Action::Reject
        );
        assert!(
            config
                .routing
                .decide_flow(&config.rules, &target, Kind::Tcp)
                .is_none()
        );
        let dns = config.dns.as_ref().expect("dns");
        assert_eq!(
            dns.decide_query("github.com", 28, Action::Proxy, &config.routing)
                .resolver,
            Action::Reject
        );
        assert_eq!(
            dns.decide_query("github.com", 1, Action::Proxy, &config.routing)
                .resolver,
            Action::Proxy
        );
        assert_eq!(
            dns.decide_query("unlisted.invalid", 28, Action::Proxy, &config.routing)
                .resolver,
            Action::Proxy
        );
        config = toml::from_str(&toml::to_string(&config).expect("serialize")).expect("reload");
    }
    config.dns.as_mut().expect("dns").rules[0].condition =
        Some(toml::from_str("network=['udp']").expect("parse"));
    assert!(config.dns.as_ref().expect("dns").validate().is_err());
}
