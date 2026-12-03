//! DNS answer shape is independent of the resolver transport and traffic routing.
use crate::{Error, Result, route::Action};
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub enum AnswerMode {
    FakeIp,
    RealIp,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum ResolverPath {
    #[default]
    Route,
    Direct,
    Proxy,
    Reject,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct DnsRule {
    #[serde(default)]
    pub domains: Vec<String>,
    #[serde(default)]
    pub suffixes: Vec<String>,
    pub answer: Option<AnswerMode>,
    #[serde(default)]
    pub resolver: ResolverPath,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Decision {
    pub answer: AnswerMode,
    pub resolver: Action,
}

fn normalize(value: &str) -> &str {
    value.trim_start_matches('.').trim_end_matches('.')
}
fn suffix(host: &str, value: &str) -> bool {
    let value = normalize(value);
    host.eq_ignore_ascii_case(value)
        || host.len() > value.len()
            && host.as_bytes()[host.len() - value.len() - 1] == b'.'
            && host[host.len() - value.len()..].eq_ignore_ascii_case(value)
}
fn matches(host: &str, domains: &[String], suffixes: &[String]) -> bool {
    domains
        .iter()
        .any(|s| host.eq_ignore_ascii_case(normalize(s)))
        || suffixes.iter().any(|s| suffix(host, s))
}
pub(super) fn validate_names(names: &[String]) -> Result<()> {
    if names.len() > 1024 {
        return Err(Error::Config("too many DNS domain patterns"));
    }
    for name in names {
        let normalized = normalize(name);
        canonical_name(normalized)?;
        if normalized.parse::<std::net::IpAddr>().is_ok()
            || name.contains('*')
            || normalized.is_empty()
        {
            return Err(Error::Config(
                "DNS patterns must be exact domains or suffixes",
            ));
        }
    }
    Ok(())
}
pub(crate) fn canonical_name(name: &str) -> Result<String> {
    let name = name.trim_end_matches('.');
    if name.is_empty()
        || name.len() > 253
        || !name.is_ascii()
        || name.split('.').any(|l| {
            l.is_empty()
                || l.len() > 63
                || !l
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
        })
    {
        return Err(passgo_protocol::Error::Protocol.into());
    }
    Ok(name.to_ascii_lowercase())
}
impl DnsRule {
    pub fn validate(&self) -> Result<()> {
        if self.domains.is_empty() && self.suffixes.is_empty() {
            return Err(Error::Config("DNS rule requires a domain or suffix"));
        }
        validate_names(&self.domains)?;
        validate_names(&self.suffixes)
    }
}
impl super::DnsConfig {
    /// First explicit rule wins; Real-IP exclusions override its answer mode only.
    /// LAN names default to the configured local resolver. This is not an mDNS implementation.
    pub fn decide(&self, host: &str, route: Action) -> Decision {
        if route == Action::Reject {
            return Decision {
                answer: AnswerMode::RealIp,
                resolver: route,
            };
        }
        let host = host.trim_end_matches('.');
        let rule = self
            .rules
            .iter()
            .find(|r| matches(host, &r.domains, &r.suffixes));
        let lan = !host.contains('.')
            || ["local", "localhost", "lan", "home.arpa"]
                .iter()
                .any(|s| suffix(host, s));
        let resolver = match rule.map(|r| r.resolver).unwrap_or_default() {
            ResolverPath::Direct => Action::Direct,
            ResolverPath::Proxy => Action::Proxy,
            ResolverPath::Reject => Action::Reject,
            ResolverPath::Route if lan && rule.is_none() => Action::Direct,
            ResolverPath::Route => route,
        };
        let excluded = matches(host, &self.real_ip_domains, &self.real_ip_suffixes);
        let answer = if excluded || lan || host.contains('_') {
            AnswerMode::RealIp
        } else {
            rule.and_then(|r| r.answer)
                .unwrap_or(if self.fake_ip && resolver == Action::Proxy {
                    AnswerMode::FakeIp
                } else {
                    AnswerMode::RealIp
                })
        };
        Decision { answer, resolver }
    }
}
