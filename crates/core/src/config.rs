use crate::{Error, Result};
pub use passgo_control::Strategy;
use passgo_protocol::Protocol;
use passgo_transport::Carrier;
use serde::{Deserialize, Serialize};
use std::{
    io::Read,
    net::SocketAddr,
    path::{Path, PathBuf},
};
mod dependencies;
pub mod document;
pub mod groups;
mod ports;
mod resources;
pub use ports::{PortStrategy, listener_group, parse_ports, revise_listener_ports};
mod validation;
pub use groups::NodeGroup;
pub use resources::{ClientResources, ServerResources};
pub mod editor;
pub mod explain;
pub mod history;
pub mod impact;
pub mod import;
mod rule_editor;
pub(crate) mod store;
pub(crate) const MAX_CONFIG: usize = 1024 * 1024;

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Device {
    pub id: String,
    pub token_sha256: String,
}
#[derive(Clone, Deserialize, Serialize, Default, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct EgressConfig {
    pub rule_cache: Option<PathBuf>,
    #[serde(default)]
    pub update_interval_hours: u16,
    #[serde(default)]
    pub allow_private: Vec<ipnet::IpNet>,
    #[serde(default)]
    pub deny: Vec<ipnet::IpNet>,
}
#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ServerConfig {
    #[serde(default)]
    pub resources: ServerResources,
    #[serde(default = "udp_idle_secs")]
    pub udp_idle_secs: u64,
    pub listen: Vec<SocketAddr>,
    /// Optional protocol-specific ingress groups, within the shared listeners.
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub protocol_ports: std::collections::BTreeMap<Protocol, Vec<u16>>,
    pub certificate: PathBuf,
    pub private_key: PathBuf,
    pub devices: Vec<Device>,
    pub subscription: Option<crate::subscription::Published>,
    #[serde(default)]
    pub egress: EgressConfig,
    #[serde(default = "protocols")]
    pub protocols: Vec<Protocol>,
    #[serde(default = "path")]
    pub path: String,
    #[serde(default = "rate")]
    pub upload_bytes_per_second: u64,
}
#[derive(Clone, Copy, Default, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub enum Family {
    #[default]
    Auto,
    Ipv4Only,
    Ipv6Only,
}
fn default_token_env() -> String {
    "PASSGO_TOKEN".into()
}
#[derive(Clone, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Node {
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub protocol_ports: std::collections::BTreeMap<Protocol, Vec<u16>>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub ports: Vec<u16>,
    #[serde(default)]
    pub port_strategy: PortStrategy,
    pub name: String,
    pub host: String,
    pub port: u16,
    pub server_name: String,
    pub ca_file: Option<PathBuf>,
    /// Public trust material embedded in an imported profile, never a private key.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ca_pem: Option<String>,
    #[serde(default = "default_token_env")]
    pub token_env: String,
    /// Private full-profile credential. Never included in ordinary control views.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub token: Option<String>,
    /// Explicit numeric DNS peer for node bootstrap; never uses tunneled DNS.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bootstrap_resolver: Option<SocketAddr>,
}
#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ClientConfig {
    #[serde(default)]
    pub resources: ClientResources,
    pub listen: Vec<SocketAddr>,
    pub nodes: Vec<Node>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub proxy_groups: Vec<NodeGroup>,
    #[serde(default = "protocols")]
    pub protocols: Vec<Protocol>,
    #[serde(default = "carriers")]
    pub carriers: Vec<Carrier>,
    #[serde(default)]
    pub family: Family,
    #[serde(default)]
    pub node_strategy: Strategy,
    #[serde(default)]
    pub protocol_strategy: Strategy,
    /// Default for flexible proxy UDP offers; explicit rules/native-only/repair keep their requirements.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_udp_mode: Option<passgo_protocol::Mode>,
    pub url_test: Option<UrlTestConfig>,
    pub subscription: Option<crate::subscription::Settings>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub profile_source: Option<ProfileSource>,
    #[serde(default = "path")]
    pub path: String,
    #[serde(default = "rate")]
    pub upload_bytes_per_second: u64,
    #[serde(default)]
    pub adaptive_upload: bool,
    #[serde(default)]
    pub rules: Vec<crate::route::Rule>,
    #[serde(default)]
    pub routing: crate::route::Routing,
    pub control: Option<String>,
    pub dns: Option<crate::dns::DnsConfig>,
    pub tun: Option<TunConfig>,
}
#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ProfileSource {
    pub url: String,
}
#[derive(Clone, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct TunConfig {
    pub name: String,
    pub ipv4: ipnet::Ipv4Net,
    pub ipv6: Option<ipnet::Ipv6Net>,
    #[serde(default = "tun_mtu")]
    pub mtu: u16,
    #[serde(default)]
    pub dns_hijack: bool,
    pub wintun_dll: Option<PathBuf>,
}
fn tun_mtu() -> u16 {
    1500
}
impl TunConfig {
    fn check_fake_ip(&self, v4: ipnet::Ipv4Net) -> Result<()> {
        let v6 = crate::dns::FakeIp::IPV6_POOL;
        if self.ipv4.contains(&v4.network()) || v4.contains(&self.ipv4.network()) {
            return Err(Error::ConfigField {
                key: "tun.ipv4".into(),
                reason: "TUN IPv4 网段与 DNS 的 FakeIP 网段重叠，请为 TUN 选择独立网段",
            });
        }
        if self
            .ipv6
            .is_some_and(|net| net.contains(&v6.network()) || v6.contains(&net.network()))
        {
            return Err(Error::ConfigField {
                key: "tun.ipv6".into(),
                reason: "TUN IPv6 网段与 FakeIP 地址池重叠，请为 TUN 选择独立网段",
            });
        }
        Ok(())
    }

    /// Choose DNS peers inside the tunnel without using its own or subnet-router address.
    pub fn dns_peers(&self) -> Result<(std::net::Ipv4Addr, std::net::Ipv6Addr)> {
        let ipv6 = self
            .ipv6
            .ok_or(Error::Config("IPv6 tunnel configuration required"))?;
        if self.ipv4.prefix_len() > 30 || ipv6.prefix_len() > 126 {
            return Err(Error::Config("tunnel requires usable dual-stack DNS peers"));
        }
        let v4 = self
            .ipv4
            .hosts()
            .find(|ip| *ip != self.ipv4.addr())
            .ok_or(Error::Config("IPv4 DNS peer unavailable"))?;
        // IPv6 hosts() includes the all-zero host address. Linux installs this
        // subnet-router anycast address in its local table, ahead of TUN policy routing.
        let v6 = ipv6
            .hosts()
            .find(|ip| *ip != ipv6.addr() && *ip != ipv6.network())
            .ok_or(Error::Config("IPv6 DNS peer unavailable"))?;
        Ok((v4, v6))
    }
    pub fn validate(&self) -> Result<()> {
        if self.name.is_empty()
            || self.name.len() > 32
            || !self
                .name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-')
            || !(1280..=9000).contains(&self.mtu)
        {
            return Err(Error::Config("invalid TUN name/MTU"));
        }
        Ok(())
    }
}
fn protocols() -> Vec<Protocol> {
    Protocol::ALL.to_vec()
}
fn carriers() -> Vec<Carrier> {
    vec![Carrier::H3, Carrier::H2]
}
fn path() -> String {
    "/passgo".into()
}
fn rate() -> u64 {
    0
}
fn udp_idle_secs() -> u64 {
    120
}
fn check_common(path: &str, protocols: &[Protocol]) -> Result<()> {
    validation::path(path)?;
    if protocols.is_empty() || protocols.len() > Protocol::ALL.len() {
        return Err(Error::Config("invalid path/rate/protocol list"));
    }
    for (i, p) in protocols.iter().enumerate() {
        if protocols[..i].contains(p) {
            return Err(Error::Config("duplicate protocol"));
        }
    }
    Ok(())
}
impl ServerConfig {
    pub fn validate(&self) -> Result<()> {
        self.resources.validate(&self.devices)?;
        if !(1..=3600).contains(&self.udp_idle_secs) {
            return Err(Error::Config("UDP idle timeout must be 1..3600 seconds"));
        }
        if let Some(subscription) = &self.subscription {
            subscription.validate()?;
            if !self.devices.iter().any(|d| d.id == subscription.device_id) {
                return Err(Error::Config("subscription device is not authorized"));
            }
        }
        if self.egress.update_interval_hours != 0
            && (!(6..=8760).contains(&self.egress.update_interval_hours)
                || self.egress.rule_cache.is_none())
        {
            return Err(Error::Config(
                "PGR updates require a rule cache and interval of 6..8760 hours",
            ));
        }
        check_common(&self.path, &self.protocols)?;
        ports::check_listener_count(&self.listen)?;
        ports::check_protocol_ports(&self.protocol_ports, &self.protocols)?;
        if !self.protocol_ports.is_empty()
            && (self.listen.iter().any(|address| address.port() == 0)
                || self
                    .protocol_ports
                    .values()
                    .flatten()
                    .any(|port| !self.listen.iter().any(|address| address.port() == *port))
                || self.listen.iter().any(|address| {
                    !self
                        .protocol_ports
                        .values()
                        .any(|ports| ports.contains(&address.port()))
                }))
        {
            return Err(Error::Config(
                "protocol port groups must cover the fixed listeners",
            ));
        }
        if self.devices.len() > 16 {
            return Err(Error::Config("invalid listener/device count"));
        }
        validation::devices(&self.devices)?;
        Ok(())
    }
    /// Decode the editable document without resolving paths or activating a draft.
    /// Final validation is performed by `load` before use.
    pub fn decode(bytes: &[u8]) -> Result<Self> {
        if bytes.len() > MAX_CONFIG {
            return Err(Error::Config("configuration too large"));
        }
        serde_json::from_value(document::raw(bytes)?)
            .map_err(|_| Error::Config("invalid server configuration"))
    }
    pub fn load(path: &Path) -> Result<Self> {
        let mut c = Self::decode(&read_bytes(path)?)?;
        c.validate()?;
        let root = path.parent().unwrap_or(Path::new("."));
        resolve(root, &mut c.certificate);
        resolve(root, &mut c.private_key);
        if let Some(p) = &mut c.egress.rule_cache {
            resolve(root, p)
        }
        Ok(c)
    }
}
#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct UrlTestConfig {
    pub url: passgo_transport::ProbeUrl,
    #[serde(default = "test_interval")]
    pub interval_secs: u64,
    #[serde(default = "test_tolerance")]
    pub tolerance_ms: u64,
}
fn test_interval() -> u64 {
    180
}
fn test_tolerance() -> u64 {
    50
}

impl ClientConfig {
    #[cfg(feature = "client")]
    pub(crate) fn can_enable(&self, protocol: Protocol) -> bool {
        self.nodes.iter().all(|node| {
            node.protocol_ports.is_empty() || node.protocol_ports.contains_key(&protocol)
        })
    }

    /// Runtime constraints are shared by startup, hot apply and subscription commits.
    /// A managed socket policy cannot protect libc's bootstrap DNS lookups.
    pub fn validate_runtime(&self, managed: bool) -> Result<()> {
        if managed
            && self.nodes.iter().any(|node| {
                node.host.parse::<std::net::IpAddr>().is_err() && node.bootstrap_resolver.is_none()
            })
        {
            return Err(Error::Config("MANAGED_BOOTSTRAP_RESOLVER_REQUIRED"));
        }
        Ok(())
    }
    pub(crate) fn uses_url_test(&self) -> bool {
        self.node_strategy == Strategy::UrlTest
            || self.protocol_strategy == Strategy::UrlTest
            || self
                .proxy_groups
                .iter()
                .any(|group| group.strategy == Strategy::UrlTest)
    }
    pub fn validate(&self) -> Result<()> {
        self.validate_fields()?;
        self.routing.validate(&self.rules)?;
        if let Some(dns) = &self.dns {
            for rule in &dns.rules {
                if let Some(condition) = &rule.condition {
                    self.routing.validate_condition(condition)?;
                }
            }
        }
        Ok(())
    }
    /// A server exporting a profile must not load paths from a client's file system.
    /// Client startup and apply also resolve and validate the local rule sets above.
    pub(crate) fn validate_fields(&self) -> Result<()> {
        check_common(&self.path, &self.protocols)?;
        self.resources.validate()?;
        if self.default_udp_mode == Some(passgo_protocol::Mode::Stream) {
            return Err(Error::Config(
                "default UDP mode must be native-dgram or stream-dgram",
            ));
        }
        if let Some(source) = &self.profile_source {
            crate::subscription::source(&source.url)?;
        }
        if let Some(subscription) = &self.subscription {
            subscription.validate()?;
            if self
                .listen
                .first()
                .is_none_or(|address| address.port() == 0)
            {
                return Err(Error::Config(
                    "subscription requires a fixed local SOCKS port",
                ));
            }
        }
        if self.uses_url_test() && self.url_test.is_none() {
            return Err(Error::Config("URLTest requires [url_test].url"));
        }
        if self
            .url_test
            .as_ref()
            .is_some_and(|t| !(10..=86400).contains(&t.interval_secs) || t.tolerance_ms > 5000)
        {
            return Err(Error::Config("invalid URLTest interval or tolerance"));
        }
        if self.listen.is_empty()
            || self.listen.len() > 4
            || self.listen.iter().any(|a| !a.ip().is_loopback())
            || self.nodes.is_empty()
            || self.nodes.len() > 16
            || self.carriers.is_empty()
            || self.carriers.len() > 2
        {
            return Err(Error::Config("invalid local listeners/nodes/carriers"));
        }
        for (i, n) in self.nodes.iter().enumerate() {
            ports::check_protocol_ports(&n.protocol_ports, &self.protocols)?;
            if n.endpoint_ports(n.port).len() > ports::MAX_PORTS || n.ports.contains(&0) {
                return Err(Error::ConfigField {
                    key: format!("nodes.{i}.ports"),
                    reason: "主端口与端口组合计最多 32 个非零端口",
                });
            }
            passgo_transport::tls::validate_server_name(&n.server_name).map_err(|_| {
                Error::ConfigField {
                    key: format!("nodes.{i}.server_name"),
                    reason: "TLS 服务名须为有效 DNS 名称或数值 IP，不包含端口、空格或路径",
                }
            })?;
            if n.token.as_ref().is_some_and(|token| {
                token.len() != 64 || !token.bytes().all(|byte| byte.is_ascii_hexdigit())
            }) {
                return Err(Error::Config("invalid node authentication token"));
            }
            if let Some(pem) = &n.ca_pem {
                if n.ca_file.is_some() || pem.len() > 8192 {
                    return Err(Error::Config("use one bounded node trust source"));
                }
                passgo_transport::tls::client(Some(pem.as_bytes()), b"h2")?;
            }
            if n.name.trim() != n.name
                || groups::reserved(&n.name)
                || n.name.is_empty()
                || n.name.len() > 64
                || n.name.chars().any(char::is_control)
                || n.port == 0
                || n.token_env.is_empty()
                || n.token_env.len() > 128
                || n.server_name.is_empty()
                || n.server_name.len() > 253
                || n.server_name.contains('/')
                || self.nodes[..i].iter().any(|v| v.name == n.name)
            {
                return Err(Error::Config("invalid/duplicate node"));
            }
            passgo_protocol::Target::new(n.host.clone(), n.port)?;
            if let Some(peer) = n.bootstrap_resolver {
                let ip = peer.ip().to_canonical();
                let synthetic = crate::dns::FakeIp::synthetic(ip);
                let recursive = n.host.parse::<std::net::IpAddr>().is_err()
                    && self.dns.as_ref().is_some_and(|dns| {
                        dns.listen.port() == peer.port() && dns.listen.ip().to_canonical() == ip
                    });
                if peer.port() == 0
                    || ip.is_unspecified()
                    || ip.is_multicast()
                    || synthetic
                    || recursive
                    || self.tun.as_ref().is_some_and(|tun| match ip {
                        std::net::IpAddr::V4(ip) => tun.ipv4.contains(&ip),
                        std::net::IpAddr::V6(ip) => tun.ipv6.is_some_and(|net| net.contains(&ip)),
                    })
                {
                    return Err(Error::ConfigField {
                        key: format!("nodes.{i}.bootstrap_resolver"),
                        reason: "引导 DNS 须为隧道/FakeIP 范围外的数值 IP:端口，不能指向 PassGo 自己的 DNS 监听",
                    });
                }
            }
        }
        groups::validate(self)?;
        if self.rules.len() > 1024 {
            return Err(Error::Config("too many route rules"));
        }
        let mut match_budget = crate::route::Validation::default();
        for r in &self.rules {
            if let Some(condition) = &r.condition {
                condition.validate(&mut match_budget, false)?;
            }
            r.validate()?;
            if r.node.as_ref().is_some_and(|name| {
                !self.nodes.iter().any(|n| &n.name == name)
                    && !self.proxy_groups.iter().any(|g| &g.name == name)
            }) {
                return Err(Error::Config("route references an unknown node"));
            }
        }
        if let Some(dns) = &self.dns {
            for rule in &dns.rules {
                if let Some(condition) = &rule.condition {
                    condition.validate(&mut match_budget, true)?;
                }
            }
            dns.validate()?;
        }
        if let Some(tun) = &self.tun {
            tun.validate()?;
            if let Some(dns) = self.dns.as_ref().filter(|dns| dns.uses_fake_ip()) {
                tun.check_fake_ip(dns.fake_ip_range)?;
            }
            if tun.dns_hijack && self.dns.is_none() {
                return Err(Error::Config(
                    "TUN DNS interception requires DNS configuration",
                ));
            }
        }
        Ok(())
    }
    pub fn load(path: &Path) -> Result<Self> {
        let path = path.canonicalize()?;
        Self::parse(&read_bytes(&path)?, path.parent().unwrap_or(Path::new(".")))
    }
    pub(crate) fn parse(bytes: &[u8], root: &Path) -> Result<Self> {
        let mut c: Self = document::decode(bytes)?;
        c.resolve(root)?;
        Ok(c)
    }
    fn resolve(&mut self, root: &Path) -> Result<()> {
        let c = self;
        c.routing.load(root)?;
        c.routing.prepare(&c.rules, c.dns.as_ref())?;
        c.validate()?;
        for n in &mut c.nodes {
            if let Some(p) = &mut n.ca_file {
                resolve(root, p)
            }
        }
        if let Some(tun) = &mut c.tun
            && let Some(dll) = &mut tun.wintun_dll
        {
            resolve(root, dll)
        }
        if let Some(dns) = &mut c.dns
            && let Some(store) = &mut dns.fake_ip_store
        {
            resolve(root, store)
        }
        Ok(())
    }
}
/// Hash the bounded source that the caller is asking the daemon to load.
pub fn file_revision(path: &Path) -> Result<String> {
    Ok(passgo_control::profile::digest(&read_bytes(path)?))
}
pub(crate) fn read_bytes(path: &Path) -> Result<Vec<u8>> {
    let file = std::fs::File::open(path)?;
    let metadata = file.metadata()?;
    if !metadata.is_file() || metadata.len() > MAX_CONFIG as u64 {
        return Err(Error::Config("configuration too large"));
    }
    let mut bytes = Vec::new();
    file.take(MAX_CONFIG as u64 + 1).read_to_end(&mut bytes)?;
    if bytes.len() > MAX_CONFIG {
        return Err(Error::Config("configuration too large"));
    }
    Ok(bytes)
}
fn resolve(root: &Path, path: &mut PathBuf) {
    if path.is_relative() {
        *path = root.join(&*path)
    }
}
