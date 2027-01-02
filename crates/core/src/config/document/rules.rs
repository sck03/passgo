//! Mihomo-style rule lines map to the existing bounded, three-valued rule model.
use crate::{Error, Result, route::Rule};
use serde_json::{Value, json};
fn invalid(index: usize, reason: &'static str) -> Error {
    Error::ConfigField {
        key: format!("rules.{}", index + 1),
        reason,
    }
}
pub(super) fn compile(line: &str, index: usize) -> Result<Rule> {
    if line.len() > 8192 {
        return Err(invalid(index, "规则超过 8192 字节"));
    }
    let parts: Vec<_> = line.split(',').map(str::trim).collect();
    let kind = *parts.first().ok_or_else(|| invalid(index, "规则为空"))?;
    let is_match = kind == "MATCH";
    let target_index = if is_match { 1 } else { 2 };
    if parts.len() < target_index + 1
        || parts.len() > target_index + 2
        || parts.iter().any(|s| s.is_empty())
    {
        return Err(invalid(index, "规则需要 类型,条件,目标；MATCH 只需要目标"));
    }
    let option = parts.get(target_index + 1);
    if option.is_some_and(|flag| *flag != "no-resolve")
        || option.is_some() && !matches!(kind, "IP-CIDR" | "IP-CIDR6" | "RULE-SET")
    {
        return Err(invalid(index, "不支持此规则选项；规则匹配不会额外触发 DNS"));
    }
    let target = parts[target_index];
    let (action, node) = match target {
        "DIRECT" => ("direct", None),
        "REJECT" => ("reject", None),
        "PROXY" => ("proxy", None),
        _ => ("proxy", Some(target)),
    };
    let mut doc = json!({"name":format!("rule-{}",index+1), "action":action, "node":node});
    if !is_match {
        let value = parts[1];
        let (key, value): (&str, Value) = match kind {
            "DOMAIN" => ("domain", json!([value])),
            "DOMAIN-SUFFIX" => ("domain_suffix", json!([value])),
            "DOMAIN-KEYWORD" => ("domain_keyword", json!([value])),
            "DOMAIN-REGEX" => ("domain_regex", json!([value])),
            "IP-CIDR" | "IP-CIDR6" | "SRC-IP-CIDR" => {
                let net: ipnet::IpNet = value.parse().map_err(|_| invalid(index, "无效 CIDR"))?;
                if kind == "IP-CIDR6" && net.addr().is_ipv4() {
                    return Err(invalid(index, "IP-CIDR6 需要 IPv6 网络"));
                }
                (
                    if kind == "SRC-IP-CIDR" {
                        "source_ip_cidr"
                    } else {
                        "ip_cidr"
                    },
                    json!([net]),
                )
            }
            "DST-PORT" if value.contains('-') => ("port_range", json!([value])),
            "DST-PORT" | "SRC-PORT" => {
                let port: u16 = value.parse().map_err(|_| invalid(index, "无效端口"))?;
                (
                    if kind == "SRC-PORT" {
                        "source_port"
                    } else {
                        "port"
                    },
                    json!([port]),
                )
            }
            "NETWORK" => ("network", json!([value.to_ascii_lowercase()])),
            "PROCESS-PATH" => ("process", json!([value])),
            "RULE-SET" => ("rule_set", json!([value])),
            _ => return Err(invalid(index, "未知规则类型")),
        };
        if option.is_some() && kind == "RULE-SET" && !value_is_ip_category(parts[1]) {
            return Err(invalid(
                index,
                "no-resolve 仅用于 IP 分类；所有匹配本身均不解析 DNS",
            ));
        }
        doc["match"] = json!({key: value});
    }
    let rule: Rule = serde_json::from_value(doc).map_err(|_| invalid(index, "无效规则值"))?;
    rule.validate()?;
    Ok(rule)
}
fn value_is_ip_category(value: &str) -> bool {
    value.starts_with("ip:")
}
pub(super) fn compact(rule: &Rule, index: usize) -> Option<String> {
    let line = candidate(rule, index)?;
    // The shorthand compiler trims operands and recognises reserved targets.
    // Emit it only if compiling the exact text preserves every rule field.
    let restored = compile(&line, index).ok()?;
    (serde_json::to_value(restored).ok()? == serde_json::to_value(rule).ok()?).then_some(line)
}

fn candidate(rule: &Rule, index: usize) -> Option<String> {
    if rule.name != format!("rule-{}", index + 1)
        || rule.protocol.is_some()
        || !rule.domains.is_empty()
        || !rule.cidrs.is_empty()
        || !rule.ports.is_empty()
        || rule.rule_set.is_some()
        || rule.requirements != crate::route::Requirements::default()
    {
        return None;
    }
    let target = match rule.action {
        crate::route::Action::Direct => "DIRECT",
        crate::route::Action::Reject => "REJECT",
        crate::route::Action::Proxy => rule.node.as_deref().unwrap_or("PROXY"),
    };
    let Some(condition) = &rule.condition else {
        return Some(format!("MATCH,{target}"));
    };
    let value = serde_json::to_value(condition).ok()?;
    let map = value.as_object()?;
    if map.len() != 1 {
        return None;
    }
    let (key, value) = map.iter().next()?;
    let values = value.as_array()?;
    if values.len() != 1 {
        return None;
    }
    let kind = match key.as_str() {
        "domain" => "DOMAIN",
        "domain_suffix" => "DOMAIN-SUFFIX",
        "domain_keyword" => "DOMAIN-KEYWORD",
        "domain_regex" => "DOMAIN-REGEX",
        "ip_cidr" if values[0].as_str()?.contains(':') => "IP-CIDR6",
        "ip_cidr" => "IP-CIDR",
        "source_ip_cidr" => "SRC-IP-CIDR",
        "port" | "port_range" => "DST-PORT",
        "source_port" => "SRC-PORT",
        "network" => "NETWORK",
        "process" => "PROCESS-PATH",
        "rule_set" => "RULE-SET",
        _ => return None,
    };
    let operand = values[0]
        .as_str()
        .map(str::to_string)
        .unwrap_or_else(|| values[0].to_string());
    if operand.contains(',') || target.contains(',') {
        return None;
    }
    Some(format!("{kind},{operand},{target}"))
}
