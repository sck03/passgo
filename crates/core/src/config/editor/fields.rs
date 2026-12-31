//! Shared form schema and sparse field validation. No platform UI or network operations.
use super::*;

mod nodes;
mod schema;
mod view;
use schema::FIELDS;
pub(super) use view::view;

fn document(config: &ClientConfig) -> Result<serde_json::Value> {
    serde_json::to_value(config).map_err(|_| invalid())
}
fn field_error(key: &str, reason: &'static str) -> Error {
    Error::ConfigField {
        key: key.into(),
        reason,
    }
}
pub(super) fn edit(
    config: &ClientConfig,
    values: BTreeMap<String, String>,
    root: &Path,
    confirm_remove: &[String],
) -> Result<ClientConfig> {
    let schema = view(config, String::new())?;
    let mut merged: BTreeMap<_, _> = schema
        .fields
        .iter()
        .map(|f| (f.key.clone(), f.value.clone()))
        .collect();
    if values.keys().any(|key| !merged.contains_key(key)) {
        return Err(invalid());
    }
    if let Some((key, _)) = values
        .iter()
        .find(|(key, text)| text.len() > 8192 && merged.get(*key) != Some(*text))
    {
        return Err(field_error(key, "修改值最多 8192 字节；长列表请分段编辑"));
    }
    merged.extend(values);
    let values = merged;
    let mut json = document(config)?;
    for name in [
        "flows",
        "buffer_bytes",
        "window_bytes",
        "pending",
        "queue_ms",
        "streams",
    ] {
        let key = format!("resources.{name}");
        let text = values[&key].trim();
        if name == "pending" && text.is_empty() {
            json["resources"][name] = serde_json::Value::Null;
            continue;
        }
        validate_field(&key, text)?;
        json["resources"][name] = serde_json::json!(
            text.parse::<u64>()
                .map_err(|_| field_error(&key, "应为非负整数"))?
        );
    }
    json["default_udp_mode"] = match values["transport.udp_mode"].trim() {
        "auto" => serde_json::Value::Null,
        "stream-dgram" | "native-dgram" => serde_json::json!(values["transport.udp_mode"].trim()),
        _ => {
            return Err(field_error(
                "transport.udp_mode",
                "应为 auto、stream-dgram 或 native-dgram",
            ));
        }
    };
    let congestion = values["transport.congestion"].trim();
    if !["cubic", "bbr", "new-reno"].contains(&congestion) {
        return Err(field_error(
            "transport.congestion",
            "应为 cubic、bbr 或 new-reno",
        ));
    }
    json["resources"]["congestion"] = serde_json::json!(congestion);
    let endpoint = values["inbound.control"].trim();
    if endpoint.len() > 4096 || endpoint.chars().any(char::is_control) {
        return Err(field_error("inbound.control", "控制地址无效"));
    }
    json["control"] = serde_json::json!((!endpoint.is_empty()).then_some(endpoint));
    let mut listeners = Vec::new();
    for line in values["inbound.listen"]
        .lines()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let address: std::net::SocketAddr = line
            .parse()
            .map_err(|_| field_error("inbound.listen", "应为 IP:端口，IPv6 使用 [地址]:端口"))?;
        if !address.ip().is_loopback()
            || listeners.len() == 4
            || address.port() != 0 && listeners.contains(&address)
        {
            return Err(field_error(
                "inbound.listen",
                "须为 1–4 个本机回环监听，固定端口不能重复",
            ));
        }
        listeners.push(address);
    }
    if listeners.is_empty() {
        return Err(field_error("inbound.listen", "至少保留一个混合监听"));
    }
    json["listen"] = serde_json::to_value(listeners).map_err(|_| invalid())?;
    let interval = values["updates.interval_hours"].trim();
    validate_field("updates.interval_hours", interval)?;
    let cache = values["updates.cache_dir"].trim();
    if cache.is_empty() || cache.chars().any(char::is_control) {
        return Err(field_error(
            "updates.cache_dir",
            "缓存目录不能为空或包含控制字符",
        ));
    }
    json["routing"]["updates"] = serde_json::json!({"cache_dir":cache,"interval_hours":interval.parse::<u32>().map_err(|_|field_error("updates.interval_hours","应为非负整数"))?});
    for name in [
        "source_url",
        "sites_url",
        "ip_url",
        "sites_sha256",
        "ip_sha256",
    ] {
        let key = format!("updates.{name}");
        let value = values[&key].trim();
        if !value.is_empty() && name.ends_with("url") {
            validate_field(&key, value)?;
        }
        json["routing"]["updates"][name] = if value.is_empty() {
            serde_json::Value::Null
        } else {
            serde_json::json!(value)
        };
    }
    json["routing"]["updates"]["verify_sha256"] = serde_json::json!(
        values["updates.verify_sha256"]
            .parse::<bool>()
            .map_err(|_| field_error("updates.verify_sha256", "应为 true 或 false"))?
    );
    for section in ["dns", "tun", "url_test", "subscription", "profile_source"] {
        let enabled = values
            .get(&format!("{section}.enabled"))
            .ok_or_else(invalid)?;
        match enabled.as_str() {
            "false" => {
                if !json[section].is_null() && !confirm_remove.iter().any(|s| s == section) {
                    return Err(Error::Config("PROFILE_REMOVE_CONFIRM_REQUIRED"));
                }
                json[section] = serde_json::Value::Null;
                continue;
            }
            "true" => {
                if json[section].is_null() {
                    json[section] = serde_json::json!({});
                }
            }
            _ => {
                return Err(field_error(
                    &format!("{section}.enabled"),
                    "应为 true 或 false",
                ));
            }
        }
        for &(key, _, _, boolean) in FIELDS
            .iter()
            .filter(|(key, ..)| key.starts_with(&format!("{section}.")))
        {
            let name = key.split_once('.').expect("field key").1;
            if name == "enabled" {
                continue;
            }
            let text = values.get(key).ok_or_else(invalid)?.trim();
            validate_field(key, text)?;
            let value = if boolean {
                serde_json::Value::Bool(
                    text.parse()
                        .map_err(|_| field_error(key, "应为 true 或 false"))?,
                )
            } else if matches!(
                name,
                "mtu" | "cache_capacity" | "interval_secs" | "tolerance_ms" | "interval_hours"
            ) {
                serde_json::Value::from(
                    text.parse::<u64>()
                        .map_err(|_| field_error(key, "应为非负整数"))?,
                )
            } else if matches!(name, "real_ip_domains" | "real_ip_suffixes") {
                serde_json::json!(
                    schema
                        .fields
                        .iter()
                        .filter(|f| f.key == key || f.key.starts_with(&format!("{key}.")))
                        .flat_map(|f| values[&f.key].lines())
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .collect::<Vec<_>>()
                )
            } else if matches!(name, "listen" | "direct_resolver" | "proxy_resolver") {
                let address: std::net::SocketAddr = text
                    .parse()
                    .map_err(|_| field_error(key, "应为 IP:端口，IPv6 使用 [地址]:端口"))?;
                if key == "dns.listen" && !address.ip().is_loopback() {
                    return Err(field_error(key, "DNS 监听须为本机回环地址"));
                }
                if key != "dns.listen" && address.port() == 0 {
                    return Err(field_error(key, "解析器端口须为 1–65535"));
                }
                if key != "dns.listen"
                    && values
                        .get("dns.listen")
                        .is_some_and(|s| s.parse::<std::net::SocketAddr>().ok() == Some(address))
                {
                    return Err(field_error(key, "解析器不能指向自身 DNS 监听"));
                }
                serde_json::Value::String(address.to_string())
            } else if name == "fake_ip_range" {
                let range: ipnet::Ipv4Net = text
                    .parse()
                    .map_err(|_| field_error(key, "应为 IPv4 网段，例如 198.18.0.0/16"))?;
                crate::dns::FakeIp::validate_range(range)?;
                serde_json::Value::String(range.trunc().to_string())
            } else if text.is_empty() && matches!(name, "ipv6" | "fake_ip_store" | "wintun_dll") {
                serde_json::Value::Null
            } else {
                serde_json::Value::String(text.into())
            };
            json[section][name] = value;
        }
    }
    json["nodes"] = serde_json::to_value(nodes::edit(config, &values)?).map_err(|_| invalid())?;
    let mut next: ClientConfig = serde_json::from_value(json).map_err(|_| invalid())?;
    next.proxy_groups = super::groups::edit(config, &values)?;
    next.resolve(root)?;
    if let Some(tun) = &next.tun
        && tun.dns_hijack
    {
        if tun.ipv4.prefix_len() > 30 {
            return Err(field_error(
                "tun.ipv4",
                "DNS 接管要求至少两个可用 IPv4 主机地址",
            ));
        }
        if tun.ipv6.is_none_or(|net| net.prefix_len() > 126) {
            return Err(field_error(
                "tun.ipv6",
                "DNS 接管需要 IPv6 前缀，且长度不超过 126",
            ));
        }
        tun.dns_peers()?;
    }
    Ok(next)
}

fn validate_field(key: &str, value: &str) -> Result<()> {
    if matches!(
        key,
        "subscription.url"
            | "profile_source.url"
            | "updates.source_url"
            | "updates.sites_url"
            | "updates.ip_url"
    ) {
        let profile_source = matches!(key, "subscription.url" | "profile_source.url");
        let checked = if profile_source {
            crate::subscription::source(value)
        } else {
            crate::subscription::source_without_pin(value)
        };
        checked.map_err(|_| {
            field_error(
                key,
                if profile_source {"须为有效 HTTPS 地址，不含用户名或密码；可使用 VPS 生成的证书指纹链接，最多 4096 字节"}
                else {"须为有效 HTTPS 地址，不含用户名、密码或片段，最多 4096 字节"},
            )
        })?;
    }
    if key == "updates.interval_hours" {
        let hours = value
            .parse::<u32>()
            .map_err(|_| field_error(key, "应为非负整数"))?;
        if hours != 0 && !(6..=8760).contains(&hours) {
            return Err(field_error(key, "须为 0 或 6–8760 小时"));
        }
    }
    let range = match key {
        "resources.pending" if value.trim().is_empty() => None,
        "resources.flows"
        | "resources.buffer_bytes"
        | "resources.window_bytes"
        | "resources.streams"
        | "resources.pending" => Some((0, (usize::MAX / 16) as u64)),
        "resources.queue_ms" => Some((0, 2000)),
        "tun.mtu" => Some((1280, 9000)),
        "dns.cache_capacity" => Some((0, 512)),
        "url_test.interval_secs" => Some((10, 86400)),
        "url_test.tolerance_ms" => Some((0, 5000)),
        "subscription.interval_hours" => Some((0, 8760)),
        _ => None,
    };
    if let Some((min, max)) = range {
        let n = value
            .parse::<u64>()
            .map_err(|_| field_error(key, "应为非负整数"))?;
        if !(min..=max).contains(&n) {
            return Err(field_error(key, "超出字段标签给出的允许范围"));
        }
    }
    match key {
        "tun.ipv4" if value.parse::<ipnet::Ipv4Net>().is_err() => {
            return Err(field_error(key, "应为 IPv4 地址/前缀"));
        }
        "tun.ipv6" if !value.is_empty() && value.parse::<ipnet::Ipv6Net>().is_err() => {
            return Err(field_error(key, "应为空或 IPv6 地址/前缀"));
        }
        "tun.name"
            if value.is_empty()
                || value.len() > 32
                || !value
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'-') =>
        {
            return Err(field_error(key, "须为 1–32 个字母、数字或连字符"));
        }
        "url_test.url"
            if serde_json::from_value::<passgo_transport::ProbeUrl>(serde_json::json!(value))
                .is_err() =>
        {
            return Err(field_error(key, "应为受支持的 HTTP(S) 测试地址"));
        }
        _ => {}
    }
    Ok(())
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn resource_fields_are_saved_and_large_explicit_budgets_are_validated() {
        let config:ClientConfig=toml::from_str("listen=['127.0.0.1:1080']\n[[nodes]]\nname='fixture'\nhost='127.0.0.1'\nport=443\nserver_name='localhost'\ntoken_env='TEST_TOKEN'").expect("config");
        let edited = edit(
            &config,
            BTreeMap::from([
                (
                    "resources.buffer_bytes".into(),
                    (256 * 1024 * 1024).to_string(),
                ),
                (
                    "resources.window_bytes".into(),
                    (4 * 1024 * 1024).to_string(),
                ),
            ]),
            Path::new("."),
            &[],
        )
        .expect("resource edit");
        assert_eq!(edited.resources.buffer_bytes, 256 * 1024 * 1024);
        assert_eq!(edited.resources.window_bytes, 4 * 1024 * 1024);
        assert!(
            edit(
                &config,
                BTreeMap::from([("resources.buffer_bytes".into(), "3".into())]),
                Path::new("."),
                &[]
            )
            .is_err()
        );
    }
}
