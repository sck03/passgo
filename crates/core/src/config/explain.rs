//! Explicit offline diagnostics; no DNS, probes or live policy changes.
use super::editor;
use crate::{
    Error, Result,
    dns::rules::QueryType,
    route::{Action, Context},
};
use passgo_protocol::{Kind, Target};
use serde_json::{Value, json};
use std::path::Path;

pub fn evaluate(
    path: &Path,
    host: String,
    port: u16,
    network: &str,
    query_type: Option<String>,
) -> Result<Value> {
    let (config, revision) = editor::load(path)?;
    let target = Target::new(host, port)?;
    let network = match network {
        "tcp" => Kind::Tcp,
        "udp" => Kind::Udp,
        _ => return Err(Error::Config("invalid network")),
    };
    let query_type: Option<QueryType> = query_type
        .map(|s| serde_json::from_value(json!(s.to_ascii_uppercase())))
        .transpose()
        .map_err(|_| Error::Config("invalid query type"))?;
    let context = Context::new(
        &target,
        query_type.is_none().then_some(network),
        query_type.is_some(),
    );
    let rule = if query_type.is_some() {
        config.routing.decide_dns(&config.rules, &target)
    } else {
        config.routing.decide_flow(&config.rules, &target, network)
    };
    let action = rule.map_or(Action::Proxy, |r| r.action);
    let mut trace = Vec::new();
    for (index, r) in config.rules.iter().take(32).enumerate() {
        let matched = config.routing.rule_matches(r, &context);
        if trace.len() < 128 {
            trace.push(
                json!({"path":format!("/rules/{index}"),"result":if matched{"yes"}else{"no"}}),
            );
        }
        if let Some(condition) = &r.condition {
            condition.trace(
                &context,
                &config.routing,
                &format!("/rules/{index}/match"),
                &mut trace,
            );
        }
        if matched {
            break;
        }
    }
    let dns = if let Some(kind) = query_type {
        let dns_target = Target {
            host: target.host.trim_end_matches('.').to_owned(),
            port: 53,
        };
        let context = Context::new(&dns_target, None, true);
        let dns = config.dns.as_ref().ok_or(Error::Config("DNS_DISABLED"))?;
        // Reject is terminal before DNS rule evaluation, exactly as in decide_query.
        if action != Action::Reject {
            for (index, r) in dns.rules.iter().take(32).enumerate() {
                let matched = r.matches(&context, Some(kind.number()), Some(&config.routing));
                if trace.len() < 128 {
                    trace.push(json!({"path":format!("/dns/rules/{index}"),"result":if matched{"yes"}else{"no"}}));
                }
                if let Some(condition) = &r.condition {
                    condition.trace(
                        &context,
                        &config.routing,
                        &format!("/dns/rules/{index}/match"),
                        &mut trace,
                    );
                }
                if matched {
                    break;
                }
            }
        }
        let decision = dns.decide_query(&target.host, kind.number(), action, &config.routing);
        Some(json!({"query_type":kind,"answer":decision.answer,"resolver":decision.resolver}))
    } else {
        None
    };
    let truncated = trace.len() >= 128
        || config.rules.len() > 32
        || query_type.is_some() && config.dns.as_ref().is_some_and(|d| d.rules.len() > 32);
    let mut result = json!({"version":1,"offline":true,"revision":revision,"host":target.host,
        "port":query_type.is_none().then_some(port),"network":query_type.is_none().then_some(network),
        "rule":rule.map_or("default-proxy",|r|r.name.as_str()),"action":action,
        "node_pin":rule.and_then(|r|r.node.as_deref()),"protocol_pin":rule.and_then(|r|r.protocol),
        "dns":dns,"trace":trace,"trace_truncated":truncated,
              "note":"只使用给定元数据，未解析 DNS，未验证实际节点或最终出口。路径最多各 32 条路由和 DNS 规则、共 128 条件，最终决策使用完整配置。"});
    result["summary"] = Value::String(summary(&result));
    Ok(result)
}

fn summary(value: &Value) -> String {
    let field = |name: &str| value[name].as_str().unwrap_or("自动");
    let target = if value["dns"].is_object() {
        format!(
            "DNS {} · {}",
            value["dns"]["query_type"].as_str().unwrap_or_default(),
            field("host")
        )
    } else {
        format!(
            "{} · {} · 端口 {}",
            field("network").to_uppercase(),
            field("host"),
            value["port"]
        )
    };
    let mut summary = format!(
        "{target}\n命中规则 {} · 出站 {}\n节点 {} · 协议 {}",
        field("rule"),
        field("action"),
        field("node_pin"),
        field("protocol_pin")
    );
    if let Some(dns) = value["dns"].as_object() {
        summary.push_str(&format!(
            "\nDNS 应答 {} · 解析路径 {}",
            dns["answer"].as_str().unwrap_or("默认"),
            dns["resolver"].as_str().unwrap_or("默认")
        ));
    }
    summary
}
