//! Node fields and edits share the same validated configuration model.
use super::*;

pub(super) fn append_fields(config: &ClientConfig, fields: &mut Vec<Field>) {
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
                fields.push(
                    Field {
                        key: format!("nodes.{index}.{name}"),
                        label: label.into(),
                        group: group.clone(),
                        value,
                        boolean,
                        input: if boolean { "boolean" } else { "number" }.into(),
                        hint: "保存预览后生效；删除节点不会删除凭据或证书文件".into(),
                        ..Field::default()
                    }
                    .with_metadata(),
                );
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
                "ports",
                "附加端口组（逗号/范围，主端口与附加合计最多 32 个）",
                node.map(|n| {
                    n.ports
                        .iter()
                        .map(u16::to_string)
                        .collect::<Vec<_>>()
                        .join(",")
                })
                .unwrap_or_default(),
            ),
            (
                "port_strategy",
                "新流端口选择（random 随机 / ordered 有序备用）",
                node.map_or("random", |n| match n.port_strategy {
                    crate::config::PortStrategy::Random => "random",
                    crate::config::PortStrategy::Ordered => "ordered",
                })
                .into(),
            ),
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
                    .unwrap_or_else(crate::config::default_token_env),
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
                ..Field::default()
            }.with_metadata());
        }
        for descriptor in passgo_protocol::registry::DESCRIPTORS {
            fields.push(
                Field {
                    key: format!("nodes.{index}.protocol_ports.{}", descriptor.key),
                    label: format!("{} 专用端口组（逗号/范围）", descriptor.label),
                    group: group.clone(),
                    value: node
                        .and_then(|node| node.protocol_ports.get(&descriptor.id))
                        .map(|ports| {
                            ports
                                .iter()
                                .map(u16::to_string)
                                .collect::<Vec<_>>()
                                .join(",")
                        })
                        .unwrap_or_default(),
                    input: "text".into(),
                    hint: "全部留空时共用上方端口；填写后须覆盖所有已启用协议，合计最多 32 个不同端口。只影响新连接，活动流不会跳端口。".into(),
                    ..Field::default()
                }
                .with_metadata(),
            );
        }
    }
}

pub(super) fn edit(
    config: &ClientConfig,
    values: &BTreeMap<String, String>,
) -> Result<Vec<crate::config::Node>> {
    let mut nodes = Vec::new();
    let mut movement = None;
    for index in 0..config.nodes.len().saturating_add(1).min(16) {
        let field = |name: &str| {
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
        let mut protocol_ports = BTreeMap::new();
        for descriptor in passgo_protocol::registry::DESCRIPTORS {
            let name = format!("protocol_ports.{}", descriptor.key);
            let value = field(&name)?;
            if !value.is_empty() {
                let ports = crate::config::parse_ports(value).map_err(|_| {
                    field_error(
                        &format!("nodes.{index}.{name}"),
                        "应为非零端口或范围，合计最多 32 个",
                    )
                })?;
                protocol_ports.insert(descriptor.id, ports);
            }
        }
        nodes.push(crate::config::Node {
            protocol_ports,
            ports: crate::config::parse_ports(field("ports")?).map_err(|_| {
                field_error(
                    &format!("nodes.{index}.ports"),
                    "应为非零端口或范围，合计最多 32 个",
                )
            })?,
            port_strategy: match field("port_strategy")? {
                "random" => crate::config::PortStrategy::Random,
                "ordered" => crate::config::PortStrategy::Ordered,
                _ => {
                    return Err(field_error(
                        &format!("nodes.{index}.port_strategy"),
                        "应为 random 或 ordered",
                    ));
                }
            },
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
    Ok(nodes)
}
