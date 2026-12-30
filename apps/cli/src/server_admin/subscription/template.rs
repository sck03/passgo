//! Client defaults and profile generation; no service or network side effects.
use super::{Result, Template, base, connection, files, pin_suffix};
use passgo_core::config::{ClientConfig, ClientResources, PortStrategy, ServerConfig};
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
            settings.resources.buffer_bytes = value;
        }
        if let Some(value) = self.window_bytes {
            settings.resources.window_bytes = value;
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
            settings.resources.congestion = match value.as_str() {
                "cubic" => passgo_transport::Congestion::Cubic,
                "bbr" => passgo_transport::Congestion::Bbr,
                "new-reno" => passgo_transport::Congestion::NewReno,
                _ => return Err("H3 拥塞控制无效".into()),
            };
        }
        settings.validate()?;
        *destination = candidate;
        Ok(())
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
    pub resources: ClientResources,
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
            resources: ClientResources::default(),
            port_strategy: PortStrategy::default(),
            carriers: vec![Carrier::H3, Carrier::H2],
        }
    }
}
impl Settings {
    pub fn validate(&self) -> Result<()> {
        self.resources.validate()?;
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
pub(in crate::server_admin) fn node(
    server: &ServerConfig,
    settings: &connection::Settings,
) -> Result<serde_json::Value> {
    let primary = server.listen.first().ok_or("缺少监听")?.port();
    let mut node = json!({"name":PUBLISHED_NODE,"host":settings.host,"port":primary,"port_strategy":settings.template.port_strategy,"server_name":settings.server_name,"token_env":"PASSGO_TOKEN"});
    if server.protocol_ports.is_empty() {
        let mut ports: Vec<_> = server
            .listen
            .iter()
            .map(|address| address.port())
            .filter(|port| *port != primary)
            .collect();
        ports.sort_unstable();
        ports.dedup();
        if !ports.is_empty() {
            node["ports"] = json!(ports);
        }
    } else {
        node["protocol_ports"] = serde_json::to_value(&server.protocol_ports)?;
    }
    if settings.host.parse::<std::net::IpAddr>().is_err() {
        node["bootstrap_resolver"] = settings.template.bootstrap_dns.to_string().into();
    }
    if settings.private_ca {
        node["ca_pem"] = files::text(&server.certificate, 8192)?.into();
    }
    Ok(node)
}
pub(in crate::server_admin) fn templates(
    server: &ServerConfig,
    settings: &connection::Settings,
    secret: Option<&str>,
    device_token: &str,
) -> Result<BTreeMap<String, String>> {
    settings.template.validate()?;
    if device_token.len() != 64 || !device_token.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return Err("节点认证信息无效".into());
    }
    let node = node(server, settings)?;
    let pin = pin_suffix(server, settings)?;
    let rules = rules()?;
    let routing = Routing::bundled(Profile::BypassCn, &rules)?;
    let mut profiles = BTreeMap::new();
    for name in TEMPLATES {
        let platform = Template::from_name(name)?;
        let mut node = node.clone();
        if platform == Template::Nodes {
            node.as_object_mut().ok_or("节点对象无效")?.remove("ca_pem");
            let config: ClientConfig =
                serde_json::from_value(json!({"listen":["127.0.0.1:1080"],"nodes":[node]}))?;
            profiles.insert(
                name.into(),
                passgo_core::config::document::encode_nodes(&config.nodes)?,
            );
            continue;
        }
        node["token"] = device_token.into();
        let previous = server
            .subscription
            .as_ref()
            .and_then(|published| published.profiles.get(name))
            .and_then(|yaml| passgo_core::config::document::decode(yaml.as_bytes()).ok())
            .map(|config| config.upload_bytes_per_second);
        let mut raw = json!({
            "listen":["127.0.0.1:1080"],"nodes":[node],"path":server.path,"protocols":server.protocols,
            "carriers":settings.template.carriers,"resources":settings.template.resources,
            "upload_bytes_per_second":settings.template.upload_limit.or(previous).unwrap_or(0),
            "node_strategy":"fallback","protocol_strategy":"auto","default_udp_mode":"stream-dgram",
            "proxy_groups":[{"name":AUTO,"type":"auto","proxies":[PUBLISHED_NODE]},
                {"name":FIXED,"type":"select","proxies":[PUBLISHED_NODE],"selected":PUBLISHED_NODE}],
            "url_test":{"url":settings.template.test_url,"interval_secs":180,"tolerance_ms":50},
            "dns":{"listen":"127.0.0.1:1053","direct_resolver":settings.template.direct_dns,"proxy_resolver":settings.template.proxy_dns,"fake_ip":true,"cache_capacity":0,"fake_ip_store":if platform==Template::Openwrt {"/etc/passgo/fakeip.db"} else {"fakeip.db"},"real_ip_suffixes":["lan","local"]}
        });
        let managed = matches!(platform, Template::Mobile | Template::Openwrt);
        if managed {
            raw["tun"] = json!({"name":"passgo0","ipv4":"172.19.0.1/30","ipv6":"fdfe:dcba:9876::1/126","mtu":1500,"dns_hijack":true});
        }
        let control = match platform {
            Template::Openwrt => Some("/var/run/passgo/control.sock"),
            Template::Desktop => Some(passgo_control::DESKTOP_WINDOWS_PIPE),
            Template::DesktopLinux | Template::DesktopMacos => {
                Some(passgo_control::DESKTOP_UNIX_SOCKET)
            }
            Template::Mobile | Template::Nodes => None,
        };
        if let Some(control) = control {
            raw["control"] = control.into();
        }
        if let Some(secret) = secret {
            let root = format!("{}/subscription/{secret}", base(server, settings)?);
            raw["subscription"] =
                json!({"url":format!("{root}/nodes.yaml{pin}"),"interval_hours":24});
            raw["profile_source"] = json!({"url":format!("{root}/{name}{pin}")});
        }
        let mut config: ClientConfig = serde_json::from_value(raw)?;
        config.rules = rules.clone();
        config.routing = routing.clone();
        config.validate()?;
        config.validate_runtime(managed)?;
        let notes = "# 局域网及大陆默认直连，其他目标默认代理。仅使用服务端已启用的协议。
# Facebook、Instagram 等社交、登录、支付、AI 和开发服务共用「固定 VPS」。
# 多台 VPS 使用不同节点名，加入两个组后只改「固定 VPS」的 selected。原订阅节点保留 my-vps。
# 同一台的协议专用入口写入 protocol-ports；port / ports 为默认入口，不混入专用组。
# port-strategy: random 为每条新流在当前协议组内随机选择首选端口，仅复用该端口的承载。
# 新建承载可在目标 OPEN 前回退到同组其他端口；活动流不跳端口，不保证防封。
# 协议、承载和端口可切换，所选节点不可用时不换机。
# 需保留目标域名（如 FakeIP）。双栈或多出口 VPS 的公网 IPv4 和 IPv6 可能不同。
# 默认可靠 UDP，重传可能增加延迟。Folio page-repair 和 Mosaic sliding-code 需要 H3。
# 缓冲与窗口 0 表示自动，上传 0 表示不限速。已包含认证信息，请私下保存配置和订阅链接。
";
        profiles.insert(
            name.into(),
            format!("{notes}{}", passgo_core::config::document::encode(&config)?),
        );
    }
    Ok(profiles)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_port_strategy_is_random_and_explicit_overrides_survive() {
        let mut settings: Settings = toml::from_str("").unwrap();
        assert!(settings.port_strategy == PortStrategy::Random);
        for (value, expected) in [
            ("ordered", PortStrategy::Ordered),
            ("random", PortStrategy::Random),
        ] {
            Options {
                port_strategy: Some(value.into()),
                ..Default::default()
            }
            .apply(&mut settings)
            .unwrap();
            assert!(settings.port_strategy == expected);
            let reloaded: Settings = toml::from_str(&toml::to_string(&settings).unwrap()).unwrap();
            assert!(reloaded.port_strategy == expected);
        }
    }
}
