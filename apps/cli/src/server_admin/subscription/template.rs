//! Client defaults and profile generation; no service or network side effects.
use super::{Result, Template, base, connection, files, pin_suffix};
use passgo_core::config::{ClientConfig, ClientResources, PortStrategy, ServerConfig, document};
use passgo_core::route::{Profile, Routing, Rule};
use passgo_core::subscription::{PUBLISHED_NODE, TEMPLATES};
use passgo_transport::{Carrier, ProbeUrl};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::{collections::BTreeMap, net::SocketAddr};

const FIXED: &str = "固定 VPS";
const AUTO: &str = "自动出口";
const WEB: &[&str] = &[
    "google.com",
    "gstatic.com",
    "googleapis.com",
    "youtube.com",
    "googlevideo.com",
    "ytimg.com",
];

// Resolve all categories through the client's existing rule packs. Only the
// node group is pinned. Keep specific matches ahead of the general web rules.
fn rules() -> Result<Vec<Rule>> {
    let fixed = |name: &str, condition: serde_json::Value| json!({"name": name, "action": "proxy", "node": FIXED, "match": condition});
    let foreign = |sets: &[&str]| {
        json!({
            "rule_set": sets,
            "not": {"any": [{"domain_suffix": ["cn"]}, {"rule_set": ["cn"]}]}
        })
    };
    Ok(serde_json::from_value(json!([
        {"name":"国内网站直连","action":"direct","match":{"domain_suffix":["baidu.com"]}},
        fixed("社交与通信固定出口", foreign(&[
            "sites:category-social-media-!cn", "sites:whatsapp", "sites:telegram",
            "sites:signal", "sites:discord", "sites:reddit", "sites:tiktok",
            "sites:pinterest", "sites:line", "sites:slack", "sites:protonmail"
        ])),
        fixed("账号与登录固定出口", json!({"domain_suffix":[
            "meta.com", "messenger.com", "m.me", "snapchat.com",
            "accounts.google.com", "myaccount.google.com", "oauth2.googleapis.com",
            "accounts.googleapis.com", "identitytoolkit.googleapis.com", "securetoken.googleapis.com",
            "mail.google.com", "gmail.com", "payments.google.com", "pay.google.com",
            "login.live.com", "account.live.com", "account.microsoft.com",
            "login.microsoftonline.com", "login.microsoft.com", "microsoftonline-p.com",
            "msauth.net", "msftauth.net", "outlook.live.com", "outlook.office.com",
            "appleid.apple.com", "account.apple.com", "idmsa.apple.com", "appleid.cdn-apple.com",
            "signin.aws.amazon.com", "console.aws.amazon.com", "dash.cloudflare.com",
            "login.yahoo.com", "mail.yahoo.com", "auth0.com", "okta.com"
        ]})),
        fixed("网上银行固定出口", json!({"domain_suffix":[
            "revolut.com", "chase.com", "americanexpress.com", "bankofamerica.com"
        ]})),
        fixed("支付与交易固定出口", foreign(&[
            "sites:paypal", "sites:stripe", "sites:wise", "sites:category-finance",
            "sites:category-cryptocurrency"
        ])),
        fixed("AI 与开发服务固定出口", foreign(&[
            "sites:category-ai-!cn", "sites:github-copilot", "sites:gitlab",
            "sites:huggingface"
        ])),
        fixed("代码接口固定出口", json!({"domain_suffix":["api.github.com"]})),
        {"name":"代码托管固定出口","action":"proxy","node":FIXED,
            "match":{"domain_suffix":["github.com","githubusercontent.com","githubassets.com","ghcr.io"]},
            "requirements":{"class":"bulk"}},
        {"name":"视频下载自动选择","action":"proxy","node":AUTO,"match":{"domain_suffix":["youtube.com","googlevideo.com"]},"requirements":{"class":"bulk","udp_mode":"stream-dgram","udp_min_packet":1200}},
        {"name":"浏览器 QUIC 可靠载包","action":"proxy","node":AUTO,"match":{"all":[{"network":["udp"],"port":[443]},{"domain_suffix":WEB}]},"requirements":{"udp_mode":"stream-dgram","udp_min_packet":1200}},
        {"name":"网页与视频自动选择","action":"proxy","node":AUTO,"match":{"domain_suffix":WEB}}
    ]))?)
}

#[derive(clap::Args, Default)]
pub struct Options {
    #[arg(long)]
    pub bootstrap_dns: Option<SocketAddr>,
    #[arg(long)]
    pub direct_dns: Option<SocketAddr>,
    #[arg(long)]
    pub proxy_dns: Option<SocketAddr>,
    #[arg(long)]
    pub test_url: Option<String>,
    #[arg(long)]
    pub upload_limit: Option<u64>,
    #[arg(long)]
    pub buffer_bytes: Option<usize>,
    #[arg(long)]
    pub window_bytes: Option<usize>,
    #[arg(long, value_parser=["ordered","random"])]
    pub port_strategy: Option<String>,
    #[arg(long, value_parser=["h2","h3"])]
    pub prefer: Option<String>,
    #[arg(long, value_parser=["cubic","bbr","new-reno"])]
    pub congestion: Option<String>,
}
impl Options {
    pub fn changed(&self) -> bool {
        self.bootstrap_dns.is_some()
            || self.direct_dns.is_some()
            || self.proxy_dns.is_some()
            || self.test_url.is_some()
            || self.upload_limit.is_some()
            || self.buffer_bytes.is_some()
            || self.window_bytes.is_some()
            || self.port_strategy.is_some()
            || self.prefer.is_some()
            || self.congestion.is_some()
    }
    pub(in crate::server_admin) fn apply(self, destination: &mut Settings) -> Result<()> {
        let mut candidate = destination.clone();
        let settings = &mut candidate;
        if let Some(value) = self.bootstrap_dns {
            settings.bootstrap_dns = value;
        }
        if let Some(value) = self.direct_dns {
            settings.direct_dns = value;
        }
        if let Some(value) = self.proxy_dns {
            settings.proxy_dns = value;
        }
        if let Some(value) = self.test_url {
            settings.test_url = value;
        }
        if let Some(value) = self.upload_limit {
            settings.upload_limit = Some(value);
        }
        if let Some(value) = self.buffer_bytes {
            settings.resources.buffer_bytes = Some(value);
        }
        if let Some(value) = self.window_bytes {
            settings.resources.window_bytes = Some(value);
        }
        if let Some(value) = self.port_strategy {
            settings.port_strategy = match value.as_str() {
                "ordered" => PortStrategy::Ordered,
                "random" => PortStrategy::Random,
                _ => return Err("入口顺序无效".into()),
            };
        }
        if let Some(value) = self.prefer {
            settings.carriers = match value.as_str() {
                "h2" => vec![Carrier::H2, Carrier::H3],
                "h3" => vec![Carrier::H3, Carrier::H2],
                _ => return Err("承载顺序无效".into()),
            };
        }
        if let Some(value) = self.congestion {
            settings.resources.congestion = Some(match value.as_str() {
                "cubic" => passgo_transport::Congestion::Cubic,
                "bbr" => passgo_transport::Congestion::Bbr,
                "new-reno" => passgo_transport::Congestion::NewReno,
                _ => return Err("H3 拥塞控制无效".into()),
            });
        }
        settings.validate()?;
        *destination = candidate;
        Ok(())
    }
}

// Only the defaults that the administrator actually changed override existing
// per-platform policy. Explicit zero restores the core's automatic sizing.
#[derive(Clone, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(default, deny_unknown_fields)]
pub(in crate::server_admin) struct ResourceOverrides {
    buffer_bytes: Option<usize>,
    window_bytes: Option<usize>,
    congestion: Option<passgo_transport::Congestion>,
}
impl ResourceOverrides {
    fn apply(&self, mut limits: ClientResources) -> ClientResources {
        if let Some(value) = self.buffer_bytes {
            limits.buffer_bytes = value;
        }
        if let Some(value) = self.window_bytes {
            limits.window_bytes = value;
        }
        if let Some(value) = self.congestion {
            limits.congestion = value;
        }
        limits
    }
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub(in crate::server_admin) struct Settings {
    pub bootstrap_dns: SocketAddr,
    pub direct_dns: SocketAddr,
    pub proxy_dns: SocketAddr,
    pub test_url: String,
    pub upload_limit: Option<u64>,
    pub resources: ResourceOverrides,
    pub port_strategy: PortStrategy,
    pub carriers: Vec<Carrier>,
}
impl Default for Settings {
    fn default() -> Self {
        Self {
            bootstrap_dns: SocketAddr::from(([223, 5, 5, 5], 53)),
            direct_dns: SocketAddr::from(([223, 5, 5, 5], 53)),
            proxy_dns: SocketAddr::from(([1, 1, 1, 1], 53)),
            test_url: "https://www.gstatic.com/generate_204".into(),
            upload_limit: None,
            resources: ResourceOverrides::default(),
            port_strategy: PortStrategy::default(),
            carriers: vec![Carrier::H3, Carrier::H2],
        }
    }
}
impl Settings {
    pub fn validate(&self) -> Result<()> {
        self.resources
            .apply(ClientResources::default())
            .validate()?;
        ProbeUrl::try_from(self.test_url.clone())?;
        if [self.bootstrap_dns, self.direct_dns, self.proxy_dns]
            .iter()
            .any(|peer| peer.port() == 0 || peer.ip().is_unspecified() || peer.ip().is_multicast())
            || self.carriers.len() != 2
            || self.carriers[0] == self.carriers[1]
        {
            return Err("客户端模板默认参数无效".into());
        }
        Ok(())
    }
}
/// Build the same node and transport settings for the short connection example,
/// each platform profile and the node-only publication.
pub(in crate::server_admin) fn basic(
    server: &ServerConfig,
    settings: &connection::Settings,
) -> Result<ClientConfig> {
    let defaults = &settings.template;
    defaults.validate()?;
    let primary = server.listen.first().ok_or("缺少监听")?.port();
    let mut config: ClientConfig = serde_json::from_value(json!({
        "listen": ["127.0.0.1:1080"],
        "nodes": [{"name": PUBLISHED_NODE, "host": settings.host, "port": primary,
            "server_name": settings.server_name, "port_strategy": defaults.port_strategy,
            "protocol_ports": server.protocol_ports}],
        "path": server.path, "protocols": server.protocols, "carriers": defaults.carriers,
        "protocol_strategy": "auto", "default_udp_mode": "stream-dgram",
        "routing": {"profile":"proxy-all"}
    }))?;
    let node = &mut config.nodes[0];
    if server.protocol_ports.is_empty() {
        // Ordered means the administrator's configured preference, not numeric order.
        for peer in &server.listen {
            let port = peer.port();
            if port != primary && !node.ports.contains(&port) {
                node.ports.push(port);
            }
        }
    }
    if settings.host.parse::<std::net::IpAddr>().is_err() {
        node.bootstrap_resolver = Some(defaults.bootstrap_dns);
    }
    if settings.private_ca {
        node.ca_pem = Some(files::text(&server.certificate, 8192)?);
    }
    config.resources = defaults.resources.apply(ClientResources::default());
    config.upload_bytes_per_second = defaults.upload_limit.unwrap_or_default();
    config.validate()?;
    Ok(config)
}

fn platform_notes(platform: Template, linked: bool) -> String {
    let purpose = match platform {
        Template::Desktop => "Windows 桌面。通过本机命名管道控制服务，按需开启系统代理。",
        Template::DesktopLinux => "Linux 桌面。通过本机 Unix 套接字控制服务，按需开启系统代理。",
        Template::DesktopMacos => "macOS 桌面。通过本机 Unix 套接字控制服务，按需开启系统代理。",
        Template::Mobile => "Android 和 Apple 移动端。导入后另行授权系统 VPN。",
        Template::Openwrt => {
            "OpenWrt。入口在 LuCI 网关设置中选择，可用 @lan 跟随逻辑网络。应用后请核验并确认接管。"
        }
        Template::Nodes => {
            return "# 仅更新节点地址和端口等连接参数。请保留本机凭据、信任与策略。\n".into();
        }
    };
    let update = if linked {
        "# subscription 定期更新节点。profile-source 的完整配置需要先预览并确认。\n"
    } else {
        ""
    };
    format!(
        "# {purpose}\n\
        # 私有配置内含设备令牌，请妥善保管文件和订阅地址。\n\
        # 新增节点后请在 proxy-groups 引用它。固定 VPS 的 selected 只影响新连接。\n\
        # rules 从上到下匹配，默认局域网和中国大陆直连，其余流量通过代理。\n{update}"
    )
}

fn inherit_limits(
    config: &mut ClientConfig,
    defaults: &Settings,
    server: &ServerConfig,
    name: &str,
) -> Result<()> {
    let Some(existing) = server
        .subscription
        .as_ref()
        .filter(|p| !p.profiles.is_empty())
    else {
        return Ok(());
    };
    // Never replace unreadable user limits with a fresh, unlimited profile.
    let previous = existing
        .profiles
        .get(name)
        .ok_or("已发布的客户端配置不完整")?;
    let previous = document::decode(previous.as_bytes())
        .map_err(|_| "无法回读已发布的客户端配置，未修改原订阅")?;
    config.upload_bytes_per_second = defaults
        .upload_limit
        .unwrap_or(previous.upload_bytes_per_second);
    config.resources = defaults.resources.apply(previous.resources);
    Ok(())
}

pub(in crate::server_admin) fn templates(
    server: &ServerConfig,
    settings: &connection::Settings,
    secret: Option<&str>,
    device_token: &str,
) -> Result<BTreeMap<String, String>> {
    super::authorized_device(server, device_token)?;
    let mut common = basic(server, settings)?;
    let defaults = &settings.template;
    let mut feed = common.nodes[0].clone();
    feed.ca_pem = None;
    let nodes = document::encode_nodes(&[feed])?;
    common.nodes[0].token = Some(device_token.into());
    common.rules = rules()?;
    common.routing = Routing::bundled(Profile::BypassCn, &common.rules)?;
    common.node_strategy = passgo_core::config::Strategy::Fallback;
    common.proxy_groups = serde_json::from_value(json!([
        {"name":AUTO,"type":"auto","proxies":[PUBLISHED_NODE]},
        {"name":FIXED,"type":"select","proxies":[PUBLISHED_NODE],"selected":PUBLISHED_NODE}
    ]))?;
    common.url_test = Some(serde_json::from_value(json!({
        "url":defaults.test_url,"interval_secs":180,"tolerance_ms":50
    }))?);
    let source = if let Some(secret) = secret {
        if secret.len() != 64
            || !secret.bytes().all(|b| b.is_ascii_hexdigit())
            || secret.eq_ignore_ascii_case(device_token)
        {
            return Err("订阅访问密钥无效，请使用独立的订阅密钥".into());
        }
        let root = format!("{}/subscription/{secret}", base(server, settings)?);
        let pin = pin_suffix(server, settings)?;
        common.subscription = Some(passgo_core::subscription::Settings {
            url: format!("{root}/nodes.yaml{pin}"),
            interval_hours: 24,
        });
        Some((root, pin))
    } else {
        None
    };

    let mut profiles = BTreeMap::new();
    for name in TEMPLATES {
        let platform = Template::from_name(name)?;
        let mut text = platform_notes(platform, source.is_some());
        if platform == Template::Nodes {
            text.push_str(&nodes);
        } else {
            let mut config = common.clone();
            inherit_limits(&mut config, defaults, server, name)?;
            let managed = matches!(platform, Template::Mobile | Template::Openwrt);
            config.control = match platform {
                Template::Openwrt => Some("/var/run/passgo/control.sock"),
                Template::Desktop => Some(passgo_control::DESKTOP_WINDOWS_PIPE),
                Template::DesktopLinux | Template::DesktopMacos => {
                    Some(passgo_control::DESKTOP_UNIX_SOCKET)
                }
                Template::Mobile | Template::Nodes => None,
            }
            .map(str::to_owned);
            config.dns = Some(serde_json::from_value(json!({
                "listen":"127.0.0.1:1053","direct_resolver":defaults.direct_dns,
                "proxy_resolver":defaults.proxy_dns,"fake_ip":true,"cache_capacity":0,
                "fake_ip_store":if platform==Template::Openwrt {"/etc/passgo/fakeip.db"} else {"fakeip.db"},
                "real_ip_suffixes":["lan","local"]
            }))?);
            if managed {
                config.tun = Some(serde_json::from_value(json!({
                    "name":"passgo0","ipv4":"172.19.0.1/30","ipv6":"fdfe:dcba:9876::1/126",
                    "mtu":1500,"dns_hijack":true
                }))?);
            }
            if let Some((root, pin)) = &source {
                config.profile_source = Some(passgo_core::config::ProfileSource {
                    url: format!("{root}/{name}{pin}"),
                });
            }
            config.validate()?;
            config.validate_runtime(managed)?;
            text.push_str(&document::encode(&config)?);
        }
        if text.len() > passgo_core::subscription::MAX_PROFILE {
            return Err(format!("生成的 {name} 超出订阅文件大小限制").into());
        }
        profiles.insert(name.into(), text);
    }
    Ok(profiles)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_port_strategy_is_random_and_explicit_overrides_survive() -> crate::Result<()> {
        let mut settings: Settings = toml::from_str("")?;
        assert!(settings.port_strategy == PortStrategy::Random);
        for (value, expected) in [
            ("ordered", PortStrategy::Ordered),
            ("random", PortStrategy::Random),
        ] {
            Options {
                port_strategy: Some(value.into()),
                ..Default::default()
            }
            .apply(&mut settings)?;
            assert!(settings.port_strategy == expected);
            let reloaded: Settings = toml::from_str(&toml::to_string(&settings)?)?;
            assert!(reloaded.port_strategy == expected);
        }
        Ok(())
    }
}
