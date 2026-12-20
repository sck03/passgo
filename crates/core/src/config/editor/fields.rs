//! Shared form schema and sparse field validation. No platform UI or network operations.
use super::*;

const FIELDS: &[(&str, &str, &str, bool)] = &[
    (
        "inbound.listen",
        "SOCKS5 / HTTP 混合监听（每行 IP:端口，最多 4 个）",
        "入站监听",
        false,
    ),
    ("dns.enabled", "启用 DNS", "DNS", true),
    ("dns.listen", "监听地址（本机 IP:端口）", "DNS", false),
    ("dns.direct_resolver", "直连解析器（IP:端口）", "DNS", false),
    ("dns.proxy_resolver", "代理解析器（IP:端口）", "DNS", false),
    ("dns.fake_ip", "启用 FakeIP", "DNS", true),
    ("dns.fake_ip_range", "Fake-IP IPv4 范围", "DNS", false),
    ("dns.cache_capacity", "正回答缓存（0–512 条）", "DNS", false),
    (
        "dns.fake_ip_store",
        "FakeIP 持久文件（可空）",
        "DNS 例外",
        false,
    ),
    (
        "dns.real_ip_domains",
        "真实 IP 域名（每行一个）",
        "DNS 例外",
        false,
    ),
    (
        "dns.real_ip_suffixes",
        "真实 IP 后缀（每行一个）",
        "DNS 例外",
        false,
    ),
    ("url_test.enabled", "启用 URLTest 配置", "URLTest", true),
    ("url_test.url", "测试 HTTP(S) URL", "URLTest", false),
    (
        "url_test.interval_secs",
        "按需样本有效期（10–86400 秒）",
        "URLTest",
        false,
    ),
    (
        "url_test.tolerance_ms",
        "切换容差（0–5000 毫秒）",
        "URLTest",
        false,
    ),
    ("tun.enabled", "启用 TUN", "TUN", true),
    ("tun.name", "接口名称（1–32 字符）", "TUN", false),
    ("tun.ipv4", "IPv4 地址/前缀", "TUN", false),
    ("tun.ipv6", "IPv6 地址/前缀（可空）", "TUN", false),
    ("tun.mtu", "MTU（1280–9000）", "TUN", false),
    ("tun.dns_hijack", "接管 TUN 内 DNS", "TUN", true),
    (
        "tun.wintun_dll",
        "Wintun DLL（仅 Windows，可空）",
        "TUN",
        false,
    ),
    (
        "profile_source.enabled",
        "保存完整配置在线来源",
        "在线配置来源",
        true,
    ),
    (
        "profile_source.url",
        "完整配置 HTTPS 地址",
        "在线配置来源",
        false,
    ),
    ("subscription.enabled", "启用节点订阅", "节点订阅", true),
    ("subscription.url", "节点订阅 HTTPS 地址", "节点订阅", false),
    (
        "subscription.interval_hours",
        "自动更新间隔（0 仅手动，1–8760 小时）",
        "节点订阅",
        false,
    ),
    (
        "updates.cache_dir",
        "PGR 数据集缓存目录",
        "规则数据集",
        false,
    ),
    (
        "updates.source_url",
        "自定义清单 HTTPS 地址（可选；与直链二选一）",
        "规则数据集",
        false,
    ),
    (
        "updates.interval_hours",
        "自动更新间隔（0 仅手动，6–8760 小时）",
        "规则数据集",
        false,
    ),
    (
        "updates.sites_url",
        "自定义域名数据集 HTTPS 地址（空沿用当前）",
        "规则数据集",
        false,
    ),
    (
        "updates.ip_url",
        "自定义 IP 数据集 HTTPS 地址（空沿用当前）",
        "规则数据集",
        false,
    ),
    (
        "updates.verify_sha256",
        "核验自定义来源的外部 SHA-256（可选）",
        "规则数据集",
        true,
    ),
    (
        "updates.sites_sha256",
        "域名数据集 SHA-256（摘要核验时填写）",
        "规则数据集",
        false,
    ),
    (
        "updates.ip_sha256",
        "IP 数据集 SHA-256（摘要核验时填写）",
        "规则数据集",
        false,
    ),
];

fn document(config: &ClientConfig) -> Result<serde_json::Value> {
    serde_json::to_value(config).map_err(|_| invalid())
}
pub(super) fn view(config: &ClientConfig, revision: String) -> Result<View> {
    let json = serde_json::json!({"inbound":{"listen":config.listen},"dns": config.dns, "tun": config.tun, "url_test": config.url_test,
            "profile_source":config.profile_source,"subscription":config.subscription,"updates":config.routing.updates});
    let fields: Vec<Field> = FIELDS
        .iter()
        .map(|&(key, label, group, boolean)| {
            let (section, name) = key.split_once('.').expect("field key");
            let value = if name == "enabled" {
                (!json[section].is_null()).to_string()
            } else {
                match &json[section][name] {
                    serde_json::Value::Null => match key {
                        "url_test.interval_secs" => "180".into(),
                        "url_test.tolerance_ms" => "50".into(),
                        "tun.mtu" => "1500".into(),
                        "dns.cache_capacity" => "0".into(),
                        "dns.fake_ip_range" => crate::dns::FakeIp::IPV4_POOL.to_string(),
                        "subscription.interval_hours" => "0".into(),
                        _ if boolean => "false".into(),
                        _ => String::new(),
                    },
                    serde_json::Value::String(s) => s.clone(),
                    serde_json::Value::Array(a) => a
                        .iter()
                        .filter_map(|v| v.as_str())
                        .collect::<Vec<_>>()
                        .join("\n"),
                    v => v.to_string(),
                }
            };
            Field {
                key: key.into(),
                label: label.into(),
                group: group.into(),
                value,
                boolean,
                input: if boolean {
                    "boolean"
                } else if key.contains("real_ip_") || key == "inbound.listen" {
                    "lines"
                } else if matches!(key, "tun.mtu" | "dns.cache_capacity" | "subscription.interval_hours" | "updates.interval_hours") {
                    "number"
                } else {
                    "text"
                }
                .into(),
                hint: if key == "inbound.listen" {
                    "同一 TCP 端口同时接受 SOCKS5、HTTP CONNECT 和 HTTP 转发；仅允许本机回环地址。0 为启动时自动分配；节点订阅须使用固定的首个监听端口。LAN 接管接口、TUN 与远端节点端口在各自分组配置。"
                } else if section == "profile_source" {
                    "完整配置下载先预览，再确认替换；只保存来源，不自动覆盖运行配置。链接可能含私密查询参数，仅保存在私有配置和显式编辑页中。"
                } else if section == "subscription" {
                    "定时或手动更新只合并最多 16 个节点，保留本地 DNS、TUN、路由、凭据和信任。完整文件替换使用在线配置下载入口；0 关闭定时更新。"
                } else if section == "updates" {
                    match name {
                        "cache_dir" => "保存下载与激活的数据；更新失败保留当前数据集。",
                        "source_url" => "与域名/IP 直链二选一；自定义清单无需官方标签或发布日期。全部来源留空使用官方源。",
                        "interval_hours" => "0 关闭定时更新；手动更新仍可用。下载使用当前核心路由与共享预算。",
                        "sites_url" => "填写 sites.pgr 的 HTTPS 直链；仅 IP 地址有值时，域名数据沿用当前版本。自编源数据须编译为 PGR，不能直接使用 GeoSite .dat。",
                        "ip_url" => "填写 ip.pgr 的 HTTPS 直链；仅域名地址有值时，IP 数据沿用当前版本。自编源数据须编译为 PGR，不能直接使用 GeoIP .dat。",
                        "verify_sha256" => "默认关闭，仅检查格式、类型和大小。开启后须提供匹配的外部 SHA-256；官方源仍执行完整发布核验。",
                        _ => "仅开启外部摘要核验时需要；填写对应文件的 64 位小写十六进制 SHA-256，或在自定义清单中提供。",
                    }
                } else if key == "tun.enabled" {
                    "支持单播 TCP/UDP；基础头分片有界重组（全局 16 组、每来源 4 组、15 秒），扩展头仅纯填充 HBH/Destination；无通用远端 ICMP、AH/ESP/路由头或输出分片。保存不代表系统接管成功；接管范围由平台单独确认。停用须确认。"
                } else if name == "enabled" {
                    "停用会移除此配置节，保存前须确认；DNS 条件及例外也会移除"
                } else {
                    "保存仅修改配置；监听或接管变更须重新启动核心"
                }
                .into(),
            }
        })
        .collect();
    let mut expanded = Vec::new();
    for field in fields {
        if field.input != "lines" || field.key == "inbound.listen" {
            expanded.push(field);
            continue;
        }
        let mut chunks = vec![String::new()];
        for line in field.value.lines() {
            let chunk = chunks.last_mut().expect("initial chunk");
            if chunk.len() + line.len() + 1 > 4096 && !chunk.is_empty() {
                chunks.push(String::new());
            }
            let chunk = chunks.last_mut().expect("chunk");
            if !chunk.is_empty() {
                chunk.push('\n');
            }
            chunk.push_str(line);
        }
        if !chunks.last().expect("chunk").is_empty() {
            chunks.push(String::new());
        }
        for (index, value) in chunks.into_iter().enumerate() {
            let mut part = field.clone();
            if index != 0 {
                part.key = format!("{}.{}", field.key, index);
            }
            part.label = format!("{} · {}", field.label, index + 1);
            part.value = value;
            expanded.push(part);
        }
    }
    let mut fields = expanded;
    for index in 0..config.nodes.len().saturating_add(1).min(16) {
        let node = config.nodes.get(index);
        let group = format!("节点 {}", index + 1);
        if node.is_some() {
            for (name, label, value, boolean) in [
                (
                    "remove",
                    "删除此节点（规则引用须先移除）",
                    "false".to_string(),
                    true,
                ),
                (
                    "move_to",
                    "移动到第几位（留空保持；一次移动一个）",
                    String::new(),
                    false,
                ),
            ] {
                fields.push(Field {
                    key: format!("nodes.{index}.{name}"),
                    label: label.into(),
                    group: group.clone(),
                    value,
                    boolean,
                    input: if boolean { "boolean" } else { "number" }.into(),
                    hint: "保存预览后生效；删除节点不会删除凭据或证书文件".into(),
                });
            }
        }
        for (name, label, value) in [
            (
                "name",
                "节点名称（新节点留空则忽略）",
                node.map(|n| n.name.clone()).unwrap_or_default(),
            ),
            (
                "host",
                "节点 IP 或域名",
                node.map(|n| n.host.clone()).unwrap_or_default(),
            ),
            ("port", "端口", node.map_or(443, |n| n.port).to_string()),
            (
                "bootstrap_resolver",
                "域名引导 DNS（数值 IP:端口，托管域名必填）",
                node.and_then(|n| n.bootstrap_resolver)
                    .map(|p| p.to_string())
                    .unwrap_or_default(),
            ),
            (
                "server_name",
                "TLS 服务器名称",
                node.map(|n| n.server_name.clone()).unwrap_or_default(),
            ),
            (
                "token_env",
                "独立凭据引用（自建配置可用）",
                node.map(|n| n.token_env.clone())
                    .unwrap_or_else(super::super::default_token_env),
            ),
            ("token", "认证令牌（留空保留）", String::new()),
            (
                "ca_file",
                "私有 CA 路径（空为公共根）",
                node.and_then(|n| n.ca_file.as_ref())
                    .map(|p| p.to_string_lossy().into_owned())
                    .unwrap_or_default(),
            ),
            (
                "ca_pem",
                "内嵌公开证书（自签节点可免单独上传）",
                node.and_then(|n| n.ca_pem.clone()).unwrap_or_default(),
            ),
        ] {
            fields.push(Field {
                key: format!("nodes.{index}.{name}"),
                label: label.into(),
                group: group.clone(),
                value,
                boolean: false,
                input: if name == "port" { "number" } else if name == "ca_pem" { "lines" } else if name == "token" { "password" } else { "text" }.into(),
                hint: if name == "token" {
                    if node.is_some_and(|node| node.token.is_some()) { "已配置；留空保留。填写新的 64 位十六进制令牌可更换。" } else { "完整订阅会自动设置；自建节点可填写 64 位十六进制令牌。" }
                } else if name == "bootstrap_resolver" {
                    "只解析 VPS 节点域名，独立于代理 DNS 和 FakeIP；节点 IP 无需解析。可填独立本机或 LAN DNS，不能指向 PassGo 自己的 DNS/TUN。托管模式的域名节点须显式设置。"
                } else {
                    "由核心校验；保存后影响新连接"
                }.into(),
            });
        }
    }
    super::groups::fields(config, &mut fields);
    Ok(View {
        offset: 0,
        total: fields.len(),
        revision,
        fields,
        nodes: config
            .nodes
            .iter()
            .map(|n| Node {
                name: n.name.clone(),
                private_ca: n.ca_file.is_some() || n.ca_pem.is_some(),
            })
            .collect(),
    })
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
    let mut nodes = Vec::new();
    let mut movement = None;
    for index in 0..config.nodes.len().saturating_add(1).min(16) {
        let field = |name| {
            values
                .get(&format!("nodes.{index}.{name}"))
                .map(|s| s.trim())
                .ok_or_else(invalid)
        };
        if index < config.nodes.len() {
            match field("remove")? {
                "true" => continue,
                "false" => {}
                _ => {
                    return Err(field_error(
                        &format!("nodes.{index}.remove"),
                        "应为 true 或 false",
                    ));
                }
            }
            let position = field("move_to")?;
            if !position.is_empty() {
                if movement.is_some() {
                    return Err(Error::Config("NODE_MOVE_ONE_AT_A_TIME"));
                }
                movement = Some((
                    nodes.len(),
                    position.parse::<usize>().map_err(|_| {
                        field_error(&format!("nodes.{index}.move_to"), "应为从 1 开始的位置整数")
                    })?,
                ));
            }
        }
        if field("name")?.is_empty() {
            if index < config.nodes.len() {
                return Err(field_error(
                    &format!("nodes.{index}.name"),
                    "现有节点名称不能为空；删除请使用删除动作",
                ));
            }
            continue;
        }
        for key in ["name", "host", "server_name", "token_env"] {
            let value = field(key)?;
            if value.is_empty()
                || value.chars().any(char::is_control)
                || value.len()
                    > if key == "name" {
                        64
                    } else if key == "token_env" {
                        128
                    } else {
                        253
                    }
            {
                return Err(field_error(
                    &format!("nodes.{index}.{key}"),
                    "不能为空、超长或包含控制字符",
                ));
            }
        }
        if nodes
            .iter()
            .any(|n: &crate::config::Node| n.name == field("name").unwrap_or(""))
        {
            return Err(field_error(
                &format!("nodes.{index}.name"),
                "节点名称不能重复",
            ));
        }
        passgo_protocol::Target::new(field("host")?.to_string(), 1)
            .map_err(|_| field_error(&format!("nodes.{index}.host"), "应为有效数值 IP 或域名"))?;
        nodes.push(crate::config::Node {
            bootstrap_resolver: if field("bootstrap_resolver")?.is_empty() {
                None
            } else {
                Some(field("bootstrap_resolver")?.parse().map_err(|_| {
                    field_error(
                        &format!("nodes.{index}.bootstrap_resolver"),
                        "应为数值 IP:端口",
                    )
                })?)
            },
            name: field("name")?.into(),
            host: field("host")?.into(),
            port: field("port")?
                .parse()
                .ok()
                .filter(|port: &u16| *port > 0)
                .ok_or_else(|| field_error(&format!("nodes.{index}.port"), "端口应为 1–65535"))?,
            server_name: field("server_name")?.into(),
            token_env: field("token_env")?.into(),
            token: if field("token")?.is_empty() {
                config.nodes.get(index).and_then(|node| node.token.clone())
            } else {
                let token = field("token")?;
                if token.len() != 64 || !token.bytes().all(|byte| byte.is_ascii_hexdigit()) {
                    return Err(field_error(
                        &format!("nodes.{index}.token"),
                        "须为 64 位十六进制令牌",
                    ));
                }
                Some(token.into())
            },
            ca_file: if field("ca_file")?.is_empty() {
                None
            } else {
                Some(field("ca_file")?.into())
            },
            ca_pem: if field("ca_pem")?.is_empty() {
                None
            } else {
                Some(field("ca_pem")?.into())
            },
        });
    }
    if let Some((from, to)) = movement {
        if to == 0 || to > nodes.len() {
            return Err(field_error("nodes.move_to", "位置须在保留的节点数量范围内"));
        }
        let node = nodes.remove(from);
        nodes.insert(to - 1, node);
    }
    json["nodes"] = serde_json::to_value(nodes).map_err(|_| invalid())?;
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
