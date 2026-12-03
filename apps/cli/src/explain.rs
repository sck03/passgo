use passgo_core::{config::ClientConfig, dns::rules::QueryType, route::Action};
use passgo_protocol::{Kind, Target};
use serde_json::json;
use std::path::Path;

pub fn run(
    path: &Path,
    host: String,
    port: u16,
    network: &str,
    dns_type: Option<String>,
) -> crate::Result<()> {
    let config = ClientConfig::load(path)?;
    let target = Target::new(host, port)?;
    let network = if network == "udp" {
        Kind::Udp
    } else {
        Kind::Tcp
    };
    let rule = if dns_type.is_some() {
        config.routing.decide_dns(&config.rules, &target)
    } else {
        config.routing.decide_flow(&config.rules, &target, network)
    };
    let action = rule.map_or(Action::Proxy, |r| r.action);
    let dns = if let Some(kind) = dns_type {
        let kind: QueryType = serde_json::from_value(json!(kind.to_ascii_uppercase()))?;
        let decision = config.dns.as_ref().ok_or("DNS is disabled")?.decide_query(
            &target.host,
            kind.number(),
            action,
            &config.routing,
        );
        Some(json!({"query_type":kind,"answer":decision.answer,"resolver":decision.resolver}))
    } else {
        None
    };
    println!(
        "{}",
        serde_json::to_string_pretty(&json!({
            "version":1,"offline":true,"host":target.host,"port":if dns.is_some(){None}else{Some(target.port)},
            "network":if dns.is_some(){None}else{Some(network)},"rule":rule.map_or("default-proxy",|r|r.name.as_str()),
            "action":action,"node_pin":rule.and_then(|r|r.node.as_deref()),"protocol_pin":rule.and_then(|r|r.protocol),"dns":dns
        }))?
    );
    Ok(())
}
