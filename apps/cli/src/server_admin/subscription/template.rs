//! Client defaults and profile generation; no service or network side effects.
use super::{Result, base, connection, files, pin_suffix};
use passgo_core::config::{ClientConfig, ClientResources, PortStrategy, ServerConfig};
use passgo_core::subscription::TEMPLATES;
use passgo_transport::{Carrier, ProbeUrl};
use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, net::SocketAddr, path::Path};

const WEB: &[&str] = &[
    "google.com",
    "gstatic.com",
    "googleapis.com",
    "youtube.com",
    "googlevideo.com",
    "ytimg.com",
];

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
            port_strategy: PortStrategy::Ordered,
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
    let mut node = serde_json::json!({"name":"my-vps","host":settings.host,"port":primary,"server_name":settings.server_name,"token_env":"PASSGO_TOKEN"});
    let mut ports: Vec<_> = server
        .listen
        .iter()
        .map(|address| address.port())
        .filter(|port| *port != primary)
        .collect();
    ports.sort_unstable();
    ports.dedup();
    if !ports.is_empty() {
        node["ports"] = serde_json::json!(ports);
        node["port_strategy"] = serde_json::json!(settings.template.port_strategy);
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
    let mut profiles = BTreeMap::new();
    for (index, name) in TEMPLATES.iter().enumerate() {
        let mut node = node.clone();
        if index == 3 {
            node.as_object_mut().ok_or("节点对象无效")?.remove("ca_pem");
            let config: ClientConfig = serde_json::from_value(
                serde_json::json!({"listen":["127.0.0.1:1080"],"nodes":[node]}),
            )?;
            profiles.insert(
                (*name).into(),
                passgo_core::config::document::encode_nodes(&config.nodes)?,
            );
            continue;
        }
        node["token"] = device_token.into();
        let previous = server
            .subscription
            .as_ref()
            .and_then(|published| published.profiles.get(*name))
            .and_then(|yaml| passgo_core::config::document::decode(yaml.as_bytes()).ok())
            .map(|config| config.upload_bytes_per_second);
        let mut raw = serde_json::json!({
            "listen":["127.0.0.1:1080"],"nodes":[node],"path":server.path,"protocols":server.protocols,
            "carriers":settings.template.carriers,"resources":settings.template.resources,
            "upload_bytes_per_second":settings.template.upload_limit.or(previous).unwrap_or(0),
            "node_strategy":"fallback","protocol_strategy":"auto","default_udp_mode":"stream-dgram",
            "proxy_groups":[{"name":"自动出口","type":"auto","proxies":["my-vps"]},{"name":"固定 VPS","type":"select","proxies":["my-vps"],"selected":"my-vps"}],
            "rules":[
                {"name":"国内网站直连","action":"direct","match":{"domain_suffix":["baidu.com"]}},
                {"name":"视频下载自动选择","action":"proxy","node":"自动出口","match":{"domain_suffix":["youtube.com","googlevideo.com"]},"requirements":{"class":"bulk","udp_mode":"stream-dgram","udp_min_packet":1200}},
                {"name":"浏览器 QUIC 可靠载包","action":"proxy","node":"自动出口","match":{"all":[{"network":["udp"],"port":[443]},{"domain_suffix":WEB}]},"requirements":{"udp_mode":"stream-dgram","udp_min_packet":1200}},
                {"name":"网页与视频自动选择","action":"proxy","node":"自动出口","match":{"domain_suffix":WEB}},
                {"name":"代码接口固定出口","action":"proxy","node":"固定 VPS","match":{"domain_suffix":["api.github.com"]}},
                {"name":"代码托管固定出口","action":"proxy","node":"固定 VPS","match":{"domain_suffix":["github.com","githubusercontent.com"]},"requirements":{"class":"bulk"}}
            ],
            "url_test":{"url":settings.template.test_url,"interval_secs":180,"tolerance_ms":50},"routing":{"profile":"bypass-cn"},
            "dns":{"listen":"127.0.0.1:1053","direct_resolver":settings.template.direct_dns,"proxy_resolver":settings.template.proxy_dns,"fake_ip":true,"cache_capacity":0,"fake_ip_store":if index==2 {"/etc/passgo/fakeip.db"} else {"fakeip.db"},"real_ip_suffixes":["lan","local"]}
        });
        let managed = matches!(index, 1 | 2);
        if managed {
            raw["tun"] = serde_json::json!({"name":"passgo0","ipv4":"172.19.0.1/30","ipv6":"fdfe:dcba:9876::1/126","mtu":1500,"dns_hijack":true});
        }
        if index == 2 {
            raw["control"] = "/var/run/passgo/control.sock".into();
        } else if index == 0 {
            raw["control"] = passgo_control::DESKTOP_WINDOWS_PIPE.into();
        } else if index >= 4 {
            raw["control"] = passgo_control::DESKTOP_UNIX_SOCKET.into();
        }
        if let Some(secret) = secret {
            let root = format!("{}/subscription/{secret}", base(server, settings)?);
            raw["subscription"] =
                serde_json::json!({"url":format!("{root}/nodes.yaml{pin}"),"interval_hours":24});
            raw["profile_source"] = serde_json::json!({"url":format!("{root}/{name}{pin}")});
        }
        let mut config: ClientConfig = serde_json::from_value(raw)?;
        config.routing.load(Path::new("."))?;
        config.routing.prepare(&config.rules, config.dns.as_ref())?;
        config.validate()?;
        config.validate_runtime(managed)?;
        let notes = "# PassGo 通用模板：局域网及大陆直连；其他目标代理；仅使用服务端已启用的协议。\n# 固定 VPS 固定出口节点，协议仍由核心按新业务选择；代码接口与下载分开处理。\n# 默认可靠 UDP；浏览器 UDP/443 规则承载 1200 B Initial，可靠重传可能增加延迟。\n# Folio page-repair 与 Mosaic sliding-code 需要 H3；Mosaic 可分片，实际上限以协商为准。\n# Weave 分离上下行请求，原生 UDP 使用主路径；额外请求也占共享资源。\n# 缓冲/窗口 0 表示自动；上传 0 表示不设置固定限速，已明确的上限会保留。\n# DNS、测速地址与端口顺序可在服务端客户端默认参数中调整，不产生空闲测速。\n# 已包含节点认证信息；请私下保存配置与订阅链接。\n";
        profiles.insert(
            (*name).into(),
            format!("{notes}{}", passgo_core::config::document::encode(&config)?),
        );
    }
    Ok(profiles)
}
