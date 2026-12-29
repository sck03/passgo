//! Bounded form presentation without startup validation or network work.
use super::*;

pub(in crate::config::editor) fn view(config: &ClientConfig, revision: String) -> Result<View> {
    let json = serde_json::json!({"transport":{"udp_mode":config.default_udp_mode,"congestion":config.resources.congestion},"inbound":{"listen":config.listen, "control":config.control},"dns": config.dns, "tun": config.tun, "url_test": config.url_test,
            "profile_source":config.profile_source,"subscription":config.subscription,"updates":config.routing.updates,"resources":config.resources});
    let fields: Vec<Field> = FIELDS
        .iter()
        .map(|&(key, label, group, boolean)| {
            let (section, name) = key.split_once('.').expect("field key");
            let value = if name == "enabled" {
                (!json[section].is_null()).to_string()
            } else {
                match &json[section][name] {
                    serde_json::Value::Null => match key {
                        "transport.udp_mode" => "auto".into(),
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
                } else if matches!(key, "subscription.url" | "profile_source.url") {
                    "password"
                } else if key.contains("real_ip_") || key == "inbound.listen" {
                    "lines"
                } else if section == "resources" || matches!(key, "tun.mtu" | "dns.cache_capacity" | "subscription.interval_hours" | "updates.interval_hours") {
                    "number"
                } else {
                    "text"
                }
                .into(),
                hint: if key == "inbound.listen" {
                    "同一 TCP 端口同时接受 SOCKS5、HTTP CONNECT 和 HTTP 转发；仅允许本机回环地址。0 为启动时自动分配；节点订阅须使用固定的首个监听端口。LAN 接管接口、TUN 与远端节点端口在各自分组配置。"
                } else if section == "resources" {
                    "业务和等待名额为客户端共享资源；一条底层承载可以复用多条业务，承载满后按需新建。单承载复用数为 0 时不另设限制，仍服从 HTTP/QUIC 协商额度。排队时间或队列上限为 0 时关闭排队。修改后须重新启动核心。"
                } else if key == "transport.congestion" {
                    "作用于新建 H3 连接，支持 cubic、bbr、new-reno；BBR 为当前 Quinn 实现，不宣称 BBRv3。H2 的 TCP 拥塞控制由操作系统执行。保存后须重新启动核心。"
                } else if section == "transport" {
                    "stream-dgram 为可靠载包，业务上界 16000 B。auto 按实际路径选择；普通原生载荷受路径限制，Mosaic 支持协商后的原生分片。只影响新代理关联；显式规则、native-only 与修复要求优先。"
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
                ..Field::default()
            }.with_metadata()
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
    super::nodes::append_fields(config, &mut fields);
    super::super::groups::fields(config, &mut fields);
    Ok(View {
        profile_id: String::new(),
        control: config.control.clone(),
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
