//! DNS configuration and validation shared by client and server management.
#[cfg(feature = "client")]
pub(crate) mod cache;
#[cfg(feature = "client")]
pub(crate) mod direct;
#[cfg(feature = "client")]
mod runtime;
#[cfg(feature = "client")]
pub use runtime::{bind_listeners, resolve_query, serve, serve_bound};
mod fake_ip;
pub mod rules;
use crate::{Error, Result};
pub use fake_ip::FakeIp;
use rules::DnsRule;
use serde::{Deserialize, Serialize};
use std::net::SocketAddr;
#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DnsConfig {
    pub listen: SocketAddr,
    pub direct_resolver: SocketAddr,
    pub proxy_resolver: SocketAddr,
    #[serde(default)]
    pub fake_ip: bool,
    #[serde(default = "fake_ip_range")]
    pub fake_ip_range: ipnet::Ipv4Net,
    #[serde(default)]
    pub cache_capacity: usize,
    pub fake_ip_store: Option<std::path::PathBuf>,
    #[serde(default)]
    pub real_ip_domains: Vec<String>,
    #[serde(default)]
    pub real_ip_suffixes: Vec<String>,
    #[serde(default)]
    pub rules: Vec<DnsRule>,
}
impl DnsConfig {
    /// Explicit DNS answers can allocate even when the default is off.
    /// An opened journal can also retain mappings for clients with cached DNS.
    pub(crate) fn uses_fake_ip(&self) -> bool {
        self.fake_ip
            || self.fake_ip_store.is_some()
            || self
                .rules
                .iter()
                .any(|rule| rule.answer == Some(rules::AnswerMode::FakeIp))
    }

    pub fn validate(&self) -> Result<()> {
        FakeIp::validate_range(self.fake_ip_range)?;
        if self.cache_capacity > 512 {
            return Err(Error::Config("DNS cache exceeds 512 entries"));
        }
        rules::validate_names(&self.real_ip_domains)?;
        rules::validate_names(&self.real_ip_suffixes)?;
        if self.rules.len() > 1024 {
            return Err(Error::Config("too many DNS rules"));
        }
        for rule in &self.rules {
            rule.validate()?;
        }
        if !self.listen.ip().is_loopback()
            || self.direct_resolver.port() == 0
            || self.proxy_resolver.port() == 0
            || self.listen == self.direct_resolver
            || self.listen == self.proxy_resolver
        {
            return Err(Error::Config("invalid DNS endpoints"));
        }
        Ok(())
    }
}
fn fake_ip_range() -> ipnet::Ipv4Net {
    FakeIp::IPV4_POOL
}
