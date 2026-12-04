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

#[derive(Clone, Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct DnsRule {
    #[serde(default)]
    pub domains: Vec<String>,
    #[serde(default)]
    pub suffixes: Vec<String>,
    pub answer: Option<AnswerMode>,
    #[serde(default)]
    pub resolver: ResolverPath,
    #[serde(default, rename = "match", skip_serializing_if = "Option::is_none")]
    pub condition: Option<crate::route::Condition>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub query_type: Vec<QueryType>,
}

#[derive(Clone, Copy, Deserialize, Serialize)]
#[serde(rename_all = "UPPERCASE")]
pub enum QueryType {
    A,
    Ns,
    Cname,
    Soa,
    Ptr,
    Mx,
    Txt,
    Aaaa,
    Srv,
    Svcb,
    Https,
}
impl QueryType {
    pub fn number(self) -> u16 {
        match self {
            Self::A => 1,
            Self::Ns => 2,
            Self::Cname => 5,
            Self::Soa => 6,
            Self::Ptr => 12,
            Self::Mx => 15,
            Self::Txt => 16,
            Self::Aaaa => 28,
            Self::Srv => 33,
            Self::Svcb => 64,
            Self::Https => 65,
        }
    }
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
        if self.domains.is_empty()
            && self.suffixes.is_empty()
            && self.condition.is_none()
            && self.query_type.is_empty()
        {
            return Err(Error::Config("DNS rule requires a domain or suffix"));
        }
        if self.query_type.len() > 16 {
            return Err(Error::Config("too many DNS query types"));
        }
        if let Some(condition) = &self.condition {
            condition.validate(&mut crate::route::Validation::default(), true)?;
        }
        validate_names(&self.domains)?;
        validate_names(&self.suffixes)
    }
}
impl super::DnsConfig {
    /// First explicit rule wins; Real-IP exclusions override its answer mode only.
    /// LAN names default to the configured local resolver. This is not an mDNS implementation.
    pub fn decide(&self, host: &str, route: Action) -> Decision {
        self.decide_inner(host, None, route, None)
    }
    pub fn decide_query(
        &self,
        host: &str,
        query_type: u16,
        route: Action,
        routing: &crate::route::Routing,
    ) -> Decision {
        self.decide_inner(host, Some(query_type), route, Some(routing))
    }
    fn decide_inner(
        &self,
        host: &str,
        query_type: Option<u16>,
        route: Action,
        routing: Option<&crate::route::Routing>,
    ) -> Decision {
        if route == Action::Reject {
            return Decision {
                answer: AnswerMode::RealIp,
                resolver: route,
            };
        }
        let host = host.trim_end_matches('.');
        let target = passgo_protocol::Target {
            host: host.to_owned(),
            port: 53,
        };
        let context = crate::route::Context::new(&target, None, true);
        let rule = self
            .rules
            .iter()
            .find(|r| r.matches(&context, query_type, routing));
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
impl DnsRule {
    pub(crate) fn matches(
        &self,
        context: &crate::route::Context<'_>,
        query_type: Option<u16>,
        routing: Option<&crate::route::Routing>,
    ) -> bool {
        (self.domains.is_empty() && self.suffixes.is_empty()
            || matches(&context.target.host, &self.domains, &self.suffixes))
            && (self.query_type.is_empty()
                || query_type
                    .is_some_and(|kind| self.query_type.iter().any(|t| t.number() == kind)))
            && self.condition.as_ref().is_none_or(|condition| {
                routing.map_or_else(
                    || condition.matches(context, &|_, _| crate::route::Match::Unknown),
                    |routing| routing.match_condition(condition, context),
                ) == crate::route::Match::Yes
            })
    }
}
