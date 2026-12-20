#![allow(clippy::unwrap_used)]
use passgo_core::{
    dns::{
        DnsConfig,
        rules::{AnswerMode, DnsRule, ResolverPath},
    },
    route::Action,
};

fn config() -> DnsConfig {
    DnsConfig {
        listen: "127.0.0.1:5353".parse().unwrap(),
        direct_resolver: "127.0.0.1:53".parse().unwrap(),
        proxy_resolver: "192.0.2.1:53".parse().unwrap(),
        fake_ip: true,
        cache_capacity: 0,
        fake_ip_store: None,
        fake_ip_range: passgo_core::dns::FakeIp::IPV4_POOL,
        real_ip_domains: vec!["stun.game.example".into()],
        real_ip_suffixes: vec!["voice.example".into()],
        rules: vec![],
    }
}
#[test]
fn exceptions_do_not_leak_proxy_dns() {
    let c = config();
    for host in ["stun.game.example", "VOICE.EXAMPLE.", "eu.voice.example"] {
        let d = c.decide(host, Action::Proxy);
        assert_eq!(d.answer, AnswerMode::RealIp);
        assert_eq!(d.resolver, Action::Proxy);
    }
    for host in [
        "other.game.example",
        "notvoice.example",
        "voice.example.evil",
    ] {
        assert_eq!(c.decide(host, Action::Proxy).answer, AnswerMode::FakeIp);
    }
    assert_eq!(
        c.decide("stun.game.example", Action::Reject).resolver,
        Action::Reject
    );
}
#[test]
fn lan_defaults_and_explicit_rule_precedence() {
    let mut c = config();
    for host in ["printer", "nas.local", "home.arpa", "pc.lan", "localhost"] {
        let d = c.decide(host, Action::Proxy);
        assert_eq!(d.answer, AnswerMode::RealIp);
        assert_eq!(d.resolver, Action::Direct);
    }
    c.rules = vec![
        DnsRule {
            condition: None,
            query_type: vec![],
            domains: vec!["private.lan".into()],
            suffixes: vec![],
            answer: Some(AnswerMode::FakeIp),
            resolver: ResolverPath::Proxy,
        },
        DnsRule {
            condition: None,
            query_type: vec![],
            domains: vec![],
            suffixes: vec!["lan".into()],
            answer: None,
            resolver: ResolverPath::Direct,
        },
    ];
    let d = c.decide("private.lan", Action::Proxy);
    assert_eq!(d.answer, AnswerMode::RealIp);
    assert_eq!(d.resolver, Action::Proxy);
    c.rules.insert(
        0,
        DnsRule {
            condition: None,
            query_type: vec![],
            domains: vec!["voice.example".into()],
            suffixes: vec![],
            answer: Some(AnswerMode::FakeIp),
            resolver: ResolverPath::Direct,
        },
    );
    assert_eq!(
        c.decide("voice.example", Action::Proxy).answer,
        AnswerMode::RealIp
    );
}
#[test]
fn real_ip_can_be_proxied_and_patterns_are_validated() {
    let mut c = config();
    c.rules.push(DnsRule {
        condition: None,
        query_type: vec![],
        domains: vec![],
        suffixes: vec!["game.example".into()],
        answer: Some(AnswerMode::RealIp),
        resolver: ResolverPath::Proxy,
    });
    assert_eq!(
        c.decide("udp.game.example", Action::Direct).resolver,
        Action::Proxy
    );
    assert!(c.validate().is_ok());
    c.real_ip_suffixes.push("*.example".into());
    assert!(c.validate().is_err());
}
