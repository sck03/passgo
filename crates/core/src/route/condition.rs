//! Pure matching of available metadata. Unknown values remain unknown under NOT.
//! Regexes are compiled during validation, never while forwarding or resolving DNS.
use crate::{Error, Result};
use passgo_protocol::{Kind, Target};
use regex::{RegexSet, RegexSetBuilder};
use serde::{Deserialize, Serialize};
use std::{net::IpAddr, sync::OnceLock};
mod decode;

#[derive(Clone, Default, Serialize)]
pub struct Condition {
    #[serde(skip_serializing_if = "Vec::is_empty")]
    domain: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    domain_suffix: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    domain_keyword: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    domain_regex: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    ip_cidr: Vec<ipnet::IpNet>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    ip_version: Vec<u8>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    port: Vec<u16>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    port_range: Vec<PortRange>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    network: Vec<Kind>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    rule_set: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    source_ip_cidr: Vec<ipnet::IpNet>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    source_port: Vec<u16>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    ingress: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    application: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    process: Vec<String>,

    #[serde(skip_serializing_if = "Vec::is_empty")]
    all: Vec<Condition>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    any: Vec<Condition>,
    #[serde(skip_serializing_if = "Option::is_none")]
    not: Option<Box<Condition>>,
    #[serde(skip)]
    regex: OnceLock<RegexSet>,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
struct PortRange(u16, u16);
impl TryFrom<String> for PortRange {
    type Error = &'static str;
    fn try_from(value: String) -> std::result::Result<Self, Self::Error> {
        let (a, b) = value
            .split_once('-')
            .ok_or("port_range requires start-end")?;
        let a: u16 = a.parse().map_err(|_| "invalid port range")?;
        let b: u16 = b.parse().map_err(|_| "invalid port range")?;
        if a == 0 || a > b {
            return Err("invalid port range");
        }
        Ok(Self(a, b))
    }
}
impl From<PortRange> for String {
    fn from(value: PortRange) -> Self {
        format!("{}-{}", value.0, value.1)
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Match {
    Yes,
    No,
    Unknown,
}
impl Match {
    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::Yes => "yes",
            Self::No => "no",
            Self::Unknown => "unknown",
        }
    }
    fn and(self, rhs: Self) -> Self {
        match (self, rhs) {
            (Self::No, _) | (_, Self::No) => Self::No,
            (Self::Unknown, _) | (_, Self::Unknown) => Self::Unknown,
            _ => Self::Yes,
        }
    }
    fn any(values: impl Iterator<Item = Self>) -> Self {
        let mut result = Self::No;
        for value in values {
            match value {
                Self::Yes => return Self::Yes,
                Self::Unknown => result = Self::Unknown,
                Self::No => {}
            }
        }
        result
    }
    fn invert(self) -> Self {
        match self {
            Self::Yes => Self::No,
            Self::No => Self::Yes,
            Self::Unknown => Self::Unknown,
        }
    }
    fn known(value: bool) -> Self {
        if value { Self::Yes } else { Self::No }
    }
}
pub(crate) struct Context<'a> {
    pub target: &'a Target,
    pub ip: Option<IpAddr>,
    pub port: Option<u16>,
    pub network: Option<Kind>,
    pub metadata: Option<&'a super::FlowMetadata>,
}
impl<'a> Context<'a> {
    pub fn new(target: &'a Target, network: Option<Kind>, dns: bool) -> Self {
        Self {
            target,
            metadata: None,
            ip: target
                .host
                .parse::<IpAddr>()
                .ok()
                .map(|ip| ip.to_canonical()),
            port: (!dns).then_some(target.port),
            network,
        }
    }
    fn domain(&self, test: impl FnOnce(&str) -> bool) -> Match {
        if self.ip.is_some() {
            Match::Unknown
        } else {
            Match::known(test(&self.target.host))
        }
    }
}

#[derive(Default)]
pub(crate) struct Validation {
    nodes: usize,
    terms: usize,
    regexes: usize,
}
impl Condition {
    #[cfg(any(feature = "client", test))]
    pub(crate) fn needs_process(&self) -> bool {
        !self.process.is_empty()
            || self.all.iter().chain(&self.any).any(Self::needs_process)
            || self.not.as_ref().is_some_and(|node| node.needs_process())
    }
    pub(crate) fn validate(&self, budget: &mut Validation, dns: bool) -> Result<()> {
        let sizes = [
            ("domain", self.domain.len()),
            ("domain_suffix", self.domain_suffix.len()),
            ("domain_keyword", self.domain_keyword.len()),
            ("domain_regex", self.domain_regex.len()),
            ("ip_cidr", self.ip_cidr.len()),
            ("ip_version", self.ip_version.len()),
            ("port", self.port.len()),
            ("port_range", self.port_range.len()),
            ("network", self.network.len()),
            ("rule_set", self.rule_set.len()),
            ("source_ip_cidr", self.source_ip_cidr.len()),
            ("source_port", self.source_port.len()),
            ("ingress", self.ingress.len()),
            ("application", self.application.len()),
            ("process", self.process.len()),
        ];
        let terms: usize = sizes.iter().map(|(_, size)| size).sum();
        budget.nodes += 1;
        budget.terms += terms;
        budget.regexes += self.domain_regex.len();
        if budget.nodes > 2048
            || budget.terms > 16384
            || budget.regexes > 64
            || sizes.iter().any(|(_, n)| *n > 1024)
            || self.domain_regex.len() > 16
            || (terms == 0 && self.all.is_empty() && self.any.is_empty() && self.not.is_none())
        {
            return Err(Error::Config("empty or oversized match expression"));
        }
        if dns
            && (sizes.iter().any(|(key, size)| {
                *size != 0
                    && !passgo_control::profile::rules::condition_field_allowed(
                        passgo_control::profile::rules::Kind::Dns,
                        key,
                    )
            }) || self.rule_set.iter().any(|s| s.starts_with("ip:")))
        {
            return Err(Error::Config(
                "DNS match requires domain metadata, not connection metadata",
            ));
        }
        for name in &self.domain {
            crate::dns::rules::canonical_name(name)?;
        }
        for name in &self.domain_suffix {
            crate::dns::rules::canonical_name(name.trim_start_matches('.'))?;
        }
        if self
            .domain_keyword
            .iter()
            .any(|s| s.is_empty() || s.len() > 253 || !s.is_ascii())
            || self
                .domain_regex
                .iter()
                .any(|s| s.is_empty() || s.len() > 1024)
            || self.rule_set.iter().any(|s| s.is_empty() || s.len() > 128)
            || self.port.contains(&0)
            || self.source_port.contains(&0)
            || self
                .ingress
                .iter()
                .chain(&self.application)
                .chain(&self.process)
                .any(|s| s.is_empty() || s.len() > 256 || s.chars().any(char::is_control))
            || self.ip_version.iter().any(|n| ![4, 6].contains(n))
            || self.network.len() > 2
        {
            return Err(Error::Config("invalid match expression"));
        }
        if !self.domain_regex.is_empty() && self.regex.get().is_none() {
            let regex = RegexSetBuilder::new(&self.domain_regex)
                .case_insensitive(true)
                .size_limit(128 * 1024)
                .dfa_size_limit(64 * 1024)
                .build()
                .map_err(|_| Error::Config("invalid or oversized domain regex"))?;
            let _ = self.regex.set(regex);
        }
        for child in self.all.iter().chain(&self.any).chain(self.not.as_deref()) {
            child.validate(budget, dns)?;
        }
        Ok(())
    }
    pub(crate) fn sets<'a>(&'a self, names: &mut Vec<&'a str>) {
        names.extend(self.rule_set.iter().map(String::as_str));
        for child in self.all.iter().chain(&self.any).chain(self.not.as_deref()) {
            child.sets(names);
        }
    }
    pub(crate) fn matches(
        &self,
        c: &Context<'_>,
        set: &impl Fn(&str, &Context<'_>) -> Match,
    ) -> Match {
        let mut result = Match::Yes;
        if !self.domain.is_empty() {
            result = result.and(c.domain(|host| {
                self.domain
                    .iter()
                    .any(|s| host.eq_ignore_ascii_case(s.trim_end_matches('.')))
            }));
        }
        if !self.domain_suffix.is_empty() {
            result = result.and(c.domain(|host| {
                self.domain_suffix.iter().any(|s| {
                    let s = s.trim_start_matches('.').trim_end_matches('.');
                    host.eq_ignore_ascii_case(s)
                        || (host.len() > s.len()
                            && host.as_bytes()[host.len() - s.len() - 1] == b'.'
                            && host[host.len() - s.len()..].eq_ignore_ascii_case(s))
                })
            }));
        }
        if !self.domain_keyword.is_empty() {
            result = result.and(c.domain(|host| {
                self.domain_keyword.iter().any(|s| {
                    host.as_bytes()
                        .windows(s.len())
                        .any(|part| part.eq_ignore_ascii_case(s.as_bytes()))
                })
            }));
        }
        if !self.domain_regex.is_empty() {
            result = result.and(
                self.regex
                    .get()
                    .map_or(Match::Unknown, |r| c.domain(|host| r.is_match(host))),
            );
        }
        if !self.ip_cidr.is_empty() {
            result = result.and(c.ip.map_or(Match::Unknown, |ip| {
                Match::known(self.ip_cidr.iter().any(|n| n.contains(&ip)))
            }));
        }
        if !self.ip_version.is_empty() {
            result = result.and(c.ip.map_or(Match::Unknown, |ip| {
                Match::known(self.ip_version.contains(&if ip.is_ipv4() { 4 } else { 6 }))
            }));
        }
        if !self.port.is_empty() {
            result = result.and(c.port.map_or(Match::Unknown, |port| {
                Match::known(self.port.contains(&port))
            }));
        }
        if !self.port_range.is_empty() {
            result = result.and(c.port.map_or(Match::Unknown, |port| {
                Match::known(self.port_range.iter().any(|r| (r.0..=r.1).contains(&port)))
            }));
        }
        if !self.network.is_empty() {
            result = result.and(c.network.map_or(Match::Unknown, |network| {
                Match::known(self.network.contains(&network))
            }));
        }
        if !self.source_ip_cidr.is_empty() {
            result = result.and(
                c.metadata
                    .and_then(|m| m.source)
                    .map_or(Match::Unknown, |s| {
                        Match::known(
                            self.source_ip_cidr
                                .iter()
                                .any(|n| n.contains(&s.ip().to_canonical())),
                        )
                    }),
            );
        }
        if !self.source_port.is_empty() {
            result = result.and(
                c.metadata
                    .and_then(|m| m.source)
                    .map_or(Match::Unknown, |s| {
                        Match::known(self.source_port.contains(&s.port()))
                    }),
            );
        }
        for (terms, value) in [
            (&self.ingress, c.metadata.and_then(|m| m.ingress.as_deref())),
            (
                &self.application,
                c.metadata.and_then(|m| m.application.as_deref()),
            ),
            (&self.process, c.metadata.and_then(|m| m.process.as_deref())),
        ] {
            if !terms.is_empty() {
                result = result.and(value.map_or(Match::Unknown, |v| {
                    Match::known(terms.iter().any(|t| t == v))
                }));
            }
        }
        if result != Match::No && !self.rule_set.is_empty() {
            result = result.and(Match::any(self.rule_set.iter().map(|name| set(name, c))));
        }
        for child in &self.all {
            if result == Match::No {
                return result;
            }
            result = result.and(child.matches(c, set));
        }
        if result != Match::No && !self.any.is_empty() {
            result = result.and(Match::any(
                self.any.iter().map(|child| child.matches(c, set)),
            ));
        }
        if result != Match::No
            && let Some(child) = &self.not
        {
            result = result.and(child.matches(c, set).invert());
        }
        result
    }
    /// Offline-only bounded trace; uses the same matcher as forwarding.
    pub(crate) fn trace(
        &self,
        context: &Context<'_>,
        routing: &super::Routing,
        path: &str,
        rows: &mut Vec<serde_json::Value>,
    ) {
        if rows.len() >= 128 {
            return;
        }
        rows.push(serde_json::json!({"path":path,"result":routing.match_condition(self, context).label()}));
        for (branch, children) in [("all", &self.all), ("any", &self.any)] {
            for (index, child) in children.iter().enumerate() {
                child.trace(context, routing, &format!("{path}/{branch}/{index}"), rows);
            }
        }
        if let Some(child) = &self.not {
            child.trace(context, routing, &format!("{path}/not"), rows);
        }
    }
}

#[cfg(test)]
mod identity_demand_tests {
    use super::*;
    #[test]
    fn only_process_conditions_trigger_platform_queries_including_nested_negation() {
        let parsed = |value| serde_json::from_value::<Condition>(value).expect("condition");
        assert!(
            parsed(serde_json::json!({"not":{"any":[{"process":["test.exe"]}]}})).needs_process()
        );
        assert!(
            !parsed(serde_json::json!({"application":["package.name"],"port":[443]}))
                .needs_process()
        );
    }
}

#[cfg(test)]
mod metadata_tests {
    use super::*;
    #[test]
    fn categories_stop_after_a_match_and_preserve_unknown_under_not() {
        let condition: Condition = serde_json::from_value(serde_json::json!({
            "any":[{"rule_set":["unknown","no","yes","unused"]},{"rule_set":["unused"]}]
        }))
        .expect("categories");
        let target = Target::new("example.invalid", 443).expect("target");
        let context = Context::new(&target, Some(Kind::Tcp), false);
        let set = |name: &str, _: &Context<'_>| match name {
            "yes" => Match::Yes,
            "no" => Match::No,
            "unknown" => Match::Unknown,
            _ => panic!("visited a category after a definite match"),
        };
        assert!(condition.matches(&context, &set) == Match::Yes);
        let condition: Condition = serde_json::from_value(serde_json::json!({
            "not":{"rule_set":["unknown","no"]}
        }))
        .expect("negated categories");
        assert!(condition.matches(&context, &set) == Match::Unknown);
    }

    #[test]
    fn local_identity_remains_unknown_under_not_and_matches_only_supplied_facts() {
        let condition:Condition=serde_json::from_value(serde_json::json!({"all":[{"ingress":["tun"]},{"source_ip_cidr":["10.0.0.0/8"]},{"not":{"application":["blocked.app"]}}]})).expect("condition");
        condition
            .validate(&mut Validation::default(), false)
            .expect("validate");
        assert!(
            condition
                .validate(&mut Validation::default(), true)
                .is_err()
        );
        let target = Target::new("example.invalid", 443).expect("target");
        let context = Context::new(&target, Some(Kind::Tcp), false);
        let set = |_: &str, _: &Context<'_>| Match::Unknown;
        assert!(condition.matches(&context, &set) == Match::Unknown);
        let mut metadata =
            super::super::FlowMetadata::ingress("tun", "10.0.0.2:1234".parse().expect("source"));
        let evaluate = |metadata: &super::super::FlowMetadata| {
            let mut c = Context::new(&target, Some(Kind::Tcp), false);
            c.metadata = Some(metadata);
            condition.matches(&c, &set)
        };
        assert!(evaluate(&metadata) == Match::Unknown);
        metadata.application = Some("allowed.app".into());
        assert!(evaluate(&metadata) == Match::Yes);
        metadata.application = Some("blocked.app".into());
        assert!(evaluate(&metadata) == Match::No);
        metadata.process = Some("x".repeat(257));
        assert!(metadata.validate().is_err());
    }
}
