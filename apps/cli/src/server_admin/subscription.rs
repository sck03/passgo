//! Private subscriptions reuse the existing server listener and profile transaction.
use super::{Manager, Result, confirm, connection, files, prompt};
use clap::{Subcommand, ValueEnum};
use passgo_core::{
    config::{ClientConfig, ServerConfig},
    subscription::{Published, TEMPLATES},
};
use sha2::{Digest, Sha256};
use std::{collections::BTreeMap, path::Path};
const WEB_DOMAINS: &[&str] = &[
    "google.com",
    "gstatic.com",
    "googleapis.com",
    "youtube.com",
    "googlevideo.com",
    "ytimg.com",
];

#[derive(Clone, Copy, ValueEnum)]
pub enum Template {
    Desktop,
    Mobile,
    Openwrt,
    Nodes,
}
impl Template {
    fn name(self) -> &'static str {
        TEMPLATES[match self {
            Self::Desktop => 0,
            Self::Mobile => 1,
            Self::Openwrt => 2,
            Self::Nodes => 3,
        }]
    }
}
#[derive(Subcommand)]
pub enum Action {
    Publish,
    Show,
    Rotate,
    Disable,
    Export {
        #[arg(value_enum)]
        template: Template,
    },
}
fn token(profile: &Path) -> Result<String> {
    let text = files::text(&profile.join("subscription-token.hex"), 64)?;
    if text.len() != 64 || !text.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err("订阅访问密钥无效".into());
    }
    Ok(text)
}
fn base(server: &ServerConfig, settings: &connection::Settings) -> Result<String> {
    let host = if settings.server_name.contains(':') {
        format!("[{}]", settings.server_name)
    } else {
        settings.server_name.clone()
    };
    let port = server.listen.first().ok_or("缺少监听")?.port();
    if port == 0 {
        return Err("订阅需要固定端口".into());
    }
    let url = format!("https://{host}:{port}");
    Ok(passgo_core::subscription::source(&url)?
        .to_string()
        .trim_end_matches('/')
        .to_string())
}
fn pin_suffix(server: &ServerConfig, settings: &connection::Settings) -> Result<String> {
    if settings.private_ca {
        Ok(format!(
            "#pin-sha256={}",
            passgo_transport::tls::certificate_pin(&files::read(&server.certificate, 16384)?)?
        ))
    } else {
        Ok(String::new())
    }
}
fn check_source_certificate(profile: &Path, settings: &connection::Settings) -> Result<()> {
    let pem = files::read(&profile.join("server.pem"), 16384)?;
    if settings.private_ca {
        passgo_transport::tls::verify_pinned_certificate(&pem, &settings.server_name)?;
    } else {
        passgo_transport::tls::verify_public_certificate(&pem, &settings.server_name)?;
    }
    Ok(())
}
pub(super) fn templates(
    server: &ServerConfig,
    settings: &connection::Settings,
    secret: Option<&str>,
    device_token: &str,
) -> Result<BTreeMap<String, String>> {
    if device_token.len() != 64 || !device_token.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return Err("节点认证信息无效".into());
    }
    let mut node = serde_json::json!({
        "name": "my-vps", "host": settings.host, "port": server.listen.first().ok_or("缺少监听")?.port(),
        "server_name": settings.server_name, "token_env": "PASSGO_TOKEN",
        "bootstrap_resolver": "223.5.5.5:53"
    });
    let primary = node["port"].as_u64().ok_or("缺少主端口")? as u16;
    let mut ports: Vec<u16> = server
        .listen
        .iter()
        .map(|address| address.port())
        .filter(|port| *port != primary)
        .collect();
    ports.sort_unstable();
    ports.dedup();
    if !ports.is_empty() {
        node["ports"] = serde_json::json!(ports);
        node["port_strategy"] = serde_json::json!("random");
    }
    if settings.private_ca {
        node["ca_pem"] = files::text(&server.certificate, 8192)?.into();
    }
    let mut profiles = BTreeMap::new();
    let pin = pin_suffix(server, settings)?;
    for (index, name) in TEMPLATES.iter().enumerate() {
        if index == 3 {
            // A node feed carries no trust material, credentials, or local policy.
            let mut feed = node.clone();
            feed.as_object_mut().ok_or("node object")?.remove("ca_pem");
            feed.as_object_mut().ok_or("node object")?.remove("token");
            let config: ClientConfig = serde_json::from_value(
                serde_json::json!({"listen":["127.0.0.1:1080"], "nodes":[feed]}),
            )?;
            profiles.insert(
                name.to_string(),
                passgo_core::config::document::encode_nodes(&config.nodes)?,
            );
            continue;
        }
        node["token"] = device_token.into();
        let mut raw = serde_json::json!({
            "listen": ["127.0.0.1:1080"], "nodes": [node.clone()], "path": server.path,
            "protocols": server.protocols, "carriers": ["h3", "h2"],
            "node_strategy": "fallback", "protocol_strategy": "auto",
            "default_udp_mode": "stream-dgram",
            "proxy_groups": [
                {"name":"自动出口", "type":"auto", "proxies":["my-vps"]},
                {"name":"固定 VPS", "type":"select", "proxies":["my-vps"], "selected":"my-vps"}
            ],
            "rules": [
                {"name":"国内网站直连", "action":"direct", "match":{"domain_suffix":["baidu.com"]}},
                {"name":"视频下载自动选择", "action":"proxy", "node":"自动出口", "match":{"domain_suffix":["youtube.com","googlevideo.com"]}, "requirements":{"class":"bulk","udp_mode":"stream-dgram","udp_min_packet":1200}},
                {"name":"浏览器 QUIC 可靠载包", "action":"proxy", "node":"自动出口", "match":{"all":[{"network":["udp"],"port":[443]},{"domain_suffix":WEB_DOMAINS}]}, "requirements":{"udp_mode":"stream-dgram","udp_min_packet":1200}},
                {"name":"网页与视频自动选择", "action":"proxy", "node":"自动出口", "match":{"domain_suffix":WEB_DOMAINS}},
                {"name":"代码接口固定出口", "action":"proxy", "node":"固定 VPS", "match":{"domain_suffix":["api.github.com"]}},
                {"name":"代码托管固定出口", "action":"proxy", "node":"固定 VPS", "match":{"domain_suffix":["github.com","githubusercontent.com"]}, "requirements":{"class":"bulk"}}
            ],
            "url_test": {"url":"https://www.gstatic.com/generate_204", "interval_secs":180, "tolerance_ms":50},
            "routing": {"profile": "bypass-cn"},
            "dns": {"listen":"127.0.0.1:1053", "direct_resolver":"223.5.5.5:53", "proxy_resolver":"1.1.1.1:53",
                "fake_ip":true, "cache_capacity":0, "fake_ip_store":if index == 2 { "/etc/passgo/fakeip.db" } else { "fakeip.db" },
                "real_ip_suffixes":["lan","local"]}
        });
        if index != 0 {
            raw["tun"] = serde_json::json!({"name":"passgo0", "ipv4":"172.19.0.1/30", "ipv6":"fdfe:dcba:9876::1/126", "mtu":1500, "dns_hijack":true});
        }
        if index == 2 {
            raw["control"] = "/var/run/passgo/control.sock".into();
        }
        if let Some(secret) = secret {
            let root = format!("{}/subscription/{secret}", base(server, settings)?);
            raw["subscription"] =
                serde_json::json!({"url":format!("{root}/nodes.yaml{pin}"), "interval_hours":24});
            raw["profile_source"] = serde_json::json!({"url":format!("{root}/{name}{pin}")});
        }
        let mut config: ClientConfig = serde_json::from_value(raw)?;
        config.routing.load(Path::new("."))?;
        config.routing.prepare(&config.rules, config.dns.as_ref())?;
        config.validate()?;
        config.validate_runtime(index != 0)?;
        let yaml = passgo_core::config::document::encode(&config)?;
        let notes = "# PassGo 通用模板：局域网及大陆直连；其他目标代理；各协议按业务表现自动选择。\n# 自动出口组用于网页和视频；固定 VPS 组用于代码托管，按需调整规则或组成员。\n# UDP/443 使用可靠载包以承载 1200 B QUIC 首包；可靠重传可能增加延迟。\n# 小包弱网业务可显式设置 requirements.repair=true，启用 Folio/H3 自适应纠错。\n# 规则可指定节点或命名组及固定协议；默认策略只影响未被显式规则固定的新连接。\n# 已包含节点认证信息；请私下保存配置与订阅链接。\n# DNS/节点引导使用独立数值解析器；不产生空闲测速流量。\n# H2 为可靠载包；普通 H3 原生载荷按路径协商；Mosaic 支持原生分片，实际业务上限见连接页。\n";
        profiles.insert(name.to_string(), format!("{notes}{yaml}"));
    }
    Ok(profiles)
}
pub(super) fn refresh(profile: &Path, server: &mut ServerConfig) -> Result<()> {
    let Some(published) = &server.subscription else {
        return Ok(());
    };
    let device_id = published.device_id.clone();
    let settings = connection::read(profile)?.ok_or("订阅缺少连接设置")?;
    check_source_certificate(profile, &settings).map_err(
        |_| "订阅证书的名称、有效期或内容无效；请在证书菜单检查。自签证书可使用指纹订阅",
    )?;
    let secret = token(profile)?;
    let mut resolved = server.clone();
    resolved.certificate = profile.join("server.pem");
    let hash = hex::encode(Sha256::digest(hex::decode(&secret)?));
    let device_token = files::text(&profile.join("device-token.hex"), 64)?;
    let profiles = templates(&resolved, &settings, Some(&secret), &device_token)?;
    server.subscription = Some(Published {
        device_id,
        token_sha256: hash,
        profiles,
    });
    server.validate()?;
    files::atomic(
        &profile.join("server.toml"),
        toml::to_string_pretty(server)?.as_bytes(),
        0o600,
    )
}
fn show(manager: &Manager) -> Result<()> {
    let profile = manager.active()?.ok_or("先完成配置")?;
    let server = ServerConfig::load(&profile.join("server.toml"))?;
    if server.subscription.is_none() {
        return Err("尚未发布订阅；选择生成订阅链接".into());
    }
    let settings = connection::read(&profile)?.ok_or("缺少连接设置")?;
    let pin = pin_suffix(&server, &settings)?;
    let root = format!(
        "{}/subscription/{}",
        base(&server, &settings)?,
        token(&profile)?
    );
    println!("私有订阅链接（仅交给自己的设备）：");
    for (label, name) in [
        "桌面完整配置",
        "Android / Apple 全隧道",
        "OpenWrt 完整配置",
        "仅节点更新",
    ]
    .iter()
    .zip(TEMPLATES)
    {
        println!("{label}: {root}/{name}{pin}");
    }
    println!(
        "完整链接用于首次在线导入；仅节点链接用于现有配置的订阅更新。设备令牌仍为 PASSGO_TOKEN，选择连接资料查看。"
    );
    if settings.private_ca {
        println!(
            "自签订阅已附证书指纹；复制完整链接到新版 PassGo，首次下载即可核验，无需换公信证书。更换自签证书后需同步新链接。"
        );
    }
    println!(
        "完整配置已包含节点认证信息。OpenWrt 默认识别 LAN 接口；特殊网络可手动调整。节点订阅保留本地 DNS、规则与认证信息。保存后启动生效。"
    );
    Ok(())
}
async fn execute(manager: &Manager, action: Action) -> Result<()> {
    match action {
        Action::Show => show(manager),
        Action::Export { template } => {
            let profile = manager.active()?.ok_or("先完成配置")?;
            let server = ServerConfig::load(&profile.join("server.toml"))?;
            let settings = connection::read(&profile)?.ok_or("缺少连接设置")?;
            let secret = server
                .subscription
                .as_ref()
                .map(|_| token(&profile))
                .transpose()?;
            let device_token = files::text(&profile.join("device-token.hex"), 64)?;
            let profiles = templates(&server, &settings, secret.as_deref(), &device_token)?;
            print!("{}", profiles.get(template.name()).ok_or("模板缺失")?);
            Ok(())
        }
        action => {
            if manager.config.join("draft").exists() {
                return Err("有尚未保存的修改；先保存或放弃，再管理订阅".into());
            }
            let active = manager.active()?.ok_or("先完成配置")?;
            let mut config: ServerConfig =
                toml::from_str(&files::text(&active.join("server.toml"), 1024 * 1024)?)?;
            let disable = matches!(action, Action::Disable);
            if !disable {
                let settings = connection::read(&active)?.ok_or("缺少连接设置")?;
                check_source_certificate(&active, &settings).map_err(
                    |_| "证书名称、有效期或内容无效；请在证书菜单检查。自签与公信证书均可发布订阅",
                )?;
            }
            if !confirm(
                "YES",
                if disable {
                    "停用全部订阅链接并重启服务；会中断现有连接。"
                } else {
                    "保存私有订阅并重启服务；会中断现有连接。链接持有者可读取节点配置。"
                },
            )? {
                return Ok(());
            }
            let draft = manager.draft(false)?;
            if disable {
                config.subscription = None;
                let path = draft.join("subscription-token.hex");
                if path.try_exists()? {
                    std::fs::remove_file(path)?;
                }
            } else {
                if config.subscription.is_none() || matches!(action, Action::Rotate) {
                    files::atomic(
                        &draft.join("subscription-token.hex"),
                        hex::encode(rand::random::<[u8; 32]>()).as_bytes(),
                        0o600,
                    )?;
                }
                config.subscription = Some(Published {
                    device_id: config.devices.first().ok_or("缺少授权设备")?.id.clone(),
                    token_sha256: String::new(),
                    profiles: BTreeMap::new(),
                });
            }
            files::atomic(
                &draft.join("server.toml"),
                toml::to_string_pretty(&config)?.as_bytes(),
                0o600,
            )?;
            manager.save()?;
            manager.start(false)?;
            if disable {
                println!("订阅已停用；原链接失效。客户端配置和设备令牌保持不变。");
                Ok(())
            } else {
                show(manager)
            }
        }
    }
}
pub async fn run(manager: &Manager, action: Option<Action>) -> Result<()> {
    if let Some(action) = action {
        return execute(manager, action).await;
    }
    loop {
        println!(
            "\n订阅与客户端\n 1. 生成 / 更新订阅链接\n 2. 查看 / 复制订阅链接\n 3. 更换订阅访问密钥（旧链接失效）\n 4. 停用订阅\n 5. 导出桌面模板\n 6. 导出移动端模板\n 7. 导出 OpenWrt 模板\n 8. 查看连接资料与设备令牌\n 0. 返回首页"
        );
        let action = match prompt("选择: ")?.as_str() {
            "0" => return Ok(()),
            "1" => Action::Publish,
            "2" => Action::Show,
            "3" => Action::Rotate,
            "4" => Action::Disable,
            "5" => Action::Export {
                template: Template::Desktop,
            },
            "6" => Action::Export {
                template: Template::Mobile,
            },
            "7" => Action::Export {
                template: Template::Openwrt,
            },
            "8" => {
                connection::show(manager, true)?;
                continue;
            }
            _ => {
                println!("请选择 0-8");
                continue;
            }
        };
        if let Err(error) = execute(manager, action).await {
            println!("订阅操作未确认成功: {error}");
        }
    }
}
