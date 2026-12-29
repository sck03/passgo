//! Versioned local rule data. Loading is separate from per-flow decisions;
//! matching never resolves a hostname or opens a network connection.
use super::{Action, Context, Match, Rule};
use crate::{Error, Result};
use passgo_protocol::Target;
use passgo_rules::RuleSet;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
    sync::{Arc, OnceLock},
};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Profile {
    #[default]
    Balanced,
    ProxyAll,
    BypassCn,
}
/// User-selected default for new requests. Explicit rules keep their priority.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum OutboundMode {
    #[default]
    Rule,
    Global,
    Direct,
}
impl OutboundMode {
    pub fn text(self) -> &'static str {
        match self {
            Self::Rule => "rule",
            Self::Global => "global",
            Self::Direct => "direct",
        }
    }
}
impl Profile {
    pub fn text(self) -> &'static str {
        match self {
            Self::Balanced => "balanced",
            Self::ProxyAll => "proxy-all",
            Self::BypassCn => "bypass-cn",
        }
    }
    pub fn parse(s: &str) -> Result<Self> {
        match s {
            "balanced" => Ok(Self::Balanced),
            "proxy-all" => Ok(Self::ProxyAll),
            "bypass-cn" => Ok(Self::BypassCn),
            _ => Err(Error::Config("unknown routing profile")),
        }
    }
}
#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Source {
    pub name: String,
    pub path: PathBuf,
    pub sha256: String,
}
#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Routing {
    #[serde(default)]
    pub mode: OutboundMode,
    #[serde(default)]
    pub profile: Profile,
    #[serde(default)]
    pub rule_sets: Vec<Source>,
    #[serde(default)]
    pub updates: super::update::Settings,
    #[serde(skip)]
    loaded: Arc<HashMap<String, Arc<RuleSet>>>,
    #[serde(skip)]
    packs: Option<Arc<super::catalogs::Packs>>,
}
impl Routing {
    /// Validate generated profiles against the shipped packs without resolving
    /// a client's cache path on the machine exporting the profile.
    pub fn bundled(profile: Profile, rules: &[Rule]) -> Result<Self> {
        let mut routing = Self {
            profile,
            packs: Some(super::catalogs::Packs::bundled()),
            ..Self::default()
        };
        routing.prepare_rules(rules)?;
        Ok(routing)
    }

    #[cfg(any(feature = "client", test))]
    pub(crate) fn encoded_packs(&self) -> (bytes::Bytes, bytes::Bytes) {
        let packs = self
            .packs
            .clone()
            .unwrap_or_else(super::catalogs::Packs::bundled);
        (packs.sites.encoded(), packs.ip.encoded())
    }
    pub fn load(&mut self, root: &Path) -> Result<()> {
        if self.rule_sets.len() > 8 {
            return Err(Error::Config("too many rule sets"));
        }
        self.updates.resolve(root)?;
        let packs = super::catalogs::Packs::load(&self.updates.cache_dir)
            .unwrap_or_else(|_| super::catalogs::Packs::bundled());
        let mut loaded = HashMap::new();
        let mut names = HashSet::new();
        let mut total = 0;
        for source in &mut self.rule_sets {
            if source.name.starts_with("sites:")
                || source.name.starts_with("ip:")
                || source.name == "cn"
                || source.name.is_empty()
                || source.name.len() > 64
                || !names.insert(source.name.clone())
            {
                return Err(Error::Config("invalid/duplicate rule set name"));
            }
            if source.path.is_relative() {
                source.path = root.join(&source.path);
            }
            let expected = hex::decode(&source.sha256)
                .map_err(|_| Error::Config("invalid rule set SHA-256"))?;
            if expected.len() != 32 {
                return Err(Error::Config("invalid rule set SHA-256"));
            }
            let bytes = passgo_rules::read(&source.path)?;
            total += bytes.len();
            if total > 32 * 1024 * 1024 {
                return Err(Error::Config("rule set data too large"));
            }
            if Sha256::digest(&bytes).as_slice() != expected {
                return Err(Error::Config("rule set checksum mismatch"));
            }
            loaded.insert(source.name.clone(), Arc::new(RuleSet::decode(&bytes)?));
        }
        if self.profile == Profile::BypassCn && !loaded.contains_key("cn") {
            loaded.insert("cn".into(), packs.set("cn")?);
        }
        self.loaded = Arc::new(loaded);
        self.packs = Some(packs);
        Ok(())
    }
    pub fn has(&self, name: &str) -> bool {
        self.loaded.contains_key(name) || self.packs.as_ref().is_some_and(|p| p.contains(name))
    }
    pub fn prepare_rules(&mut self, rules: &[Rule]) -> Result<()> {
        self.prepare(rules, None)
    }
    pub fn prepare(&mut self, rules: &[Rule], dns: Option<&crate::dns::DnsConfig>) -> Result<()> {
        let mut names: Vec<_> = rules.iter().filter_map(|r| r.rule_set.as_deref()).collect();
        for condition in rules.iter().filter_map(|r| r.condition.as_ref()).chain(
            dns.into_iter()
                .flat_map(|d| d.rules.iter().filter_map(|r| r.condition.as_ref())),
        ) {
            condition.sets(&mut names);
        }
        if self.profile == Profile::BypassCn {
            names.push("cn");
        }
        names.extend(self.rule_sets.iter().map(|source| source.name.as_str()));
        names.sort_unstable();
        names.dedup();
        if names.len() > 64 {
            return Err(Error::Config("too many active rule categories"));
        }
        let mut loaded = (*self.loaded).clone();
        loaded.retain(|name, _| {
            names.contains(&name.as_str()) || self.rule_sets.iter().any(|s| s.name == *name)
        });
        for name in names {
            if !loaded.contains_key(name) {
                let set = self
                    .packs
                    .as_ref()
                    .ok_or(Error::Config("rule packs not loaded"))?
                    .set(name)?;
                loaded.insert(name.into(), set);
            }
        }
        if loaded.values().map(|set| set.index_bytes()).sum::<usize>() > 32 * 1024 * 1024 {
            return Err(Error::Config("active rule indexes too large"));
        }
        self.loaded = Arc::new(loaded);
        Ok(())
    }
    #[cfg(any(feature = "client", test))]
    pub(crate) fn install(
        &mut self,
        packs: Arc<super::catalogs::Packs>,
        rules: &[Rule],
        dns: Option<&crate::dns::DnsConfig>,
    ) -> Result<()> {
        let mut next = self.clone();
        next.packs = Some(packs);
        Arc::make_mut(&mut next.loaded)
            .retain(|name, _| next.rule_sets.iter().any(|s| &s.name == name));
        next.prepare(rules, dns)?;
        *self = next;
        Ok(())
    }
    pub fn count(&self) -> usize {
        self.loaded.len()
    }
    pub fn validate(&self, rules: &[Rule]) -> Result<()> {
        for condition in rules.iter().filter_map(|r| r.condition.as_ref()) {
            self.validate_condition(condition)?;
        }
        if rules
            .iter()
            .any(|r| r.rule_set.as_ref().is_some_and(|name| !self.has(name)))
        {
            return Err(Error::Config("route references an unloaded rule set"));
        }
        if self.profile == Profile::BypassCn && !self.has("cn") {
            return Err(Error::Config("bypass-cn requires a verified cn rule set"));
        }
        Ok(())
    }
    pub(crate) fn validate_condition(&self, condition: &super::Condition) -> Result<()> {
        let mut names = Vec::new();
        condition.sets(&mut names);
        if names.iter().any(|n| !self.loaded.contains_key(*n)) {
            return Err(Error::Config("match references an unloaded rule set"));
        }
        Ok(())
    }
    pub(crate) fn match_condition(&self, condition: &super::Condition, c: &Context<'_>) -> Match {
        condition.matches(c, &|name, context| {
            if (name.starts_with("sites:") && context.ip.is_some())
                || (name.starts_with("ip:") && context.ip.is_none())
            {
                return Match::Unknown;
            }
            self.loaded.get(name).map_or(Match::Unknown, |set| {
                if set.matches(&context.target.host) {
                    Match::Yes
                } else {
                    Match::No
                }
            })
        })
    }
    pub fn decide<'a>(&self, rules: &'a [Rule], target: &Target) -> Option<&'a Rule> {
        self.decide_context(rules, &Context::new(target, None, false))
    }
    pub fn decide_flow<'a>(
        &self,
        rules: &'a [Rule],
        target: &Target,
        network: passgo_protocol::Kind,
    ) -> Option<&'a Rule> {
        self.decide_context(rules, &Context::new(target, Some(network), false))
    }
    pub fn decide_flow_metadata<'a>(
        &self,
        rules: &'a [Rule],
        target: &Target,
        network: passgo_protocol::Kind,
        metadata: &super::FlowMetadata,
    ) -> Option<&'a Rule> {
        let mut context = Context::new(target, Some(network), false);
        context.metadata = Some(metadata);
        self.decide_context(rules, &context)
    }
    pub fn decide_dns<'a>(&self, rules: &'a [Rule], target: &Target) -> Option<&'a Rule> {
        self.decide_context(rules, &Context::new(target, None, true))
    }
    fn decide_context<'a>(&self, rules: &'a [Rule], c: &Context<'_>) -> Option<&'a Rule> {
        let target = c.target;
        if let Some(rule) = rules.iter().find(|r| self.rule_matches(r, c)) {
            return Some(rule);
        }
        if self.mode != OutboundMode::Rule {
            if let Some(rule) =
                super::decide(builtin(), target).filter(|r| r.action == Action::Reject)
            {
                return Some(rule);
            }
            static DIRECT: OnceLock<Rule> = OnceLock::new();
            return (self.mode == OutboundMode::Direct)
                .then(|| DIRECT.get_or_init(|| basic("default-direct", Action::Direct)));
        }
        if self.profile == Profile::ProxyAll {
            return None;
        }
        if let Some(rule) = super::decide(builtin(), target) {
            return Some(rule);
        }
        if !target.host.contains('.') && target.socket().is_none() {
            return Some(lan());
        }
        if self.profile == Profile::BypassCn
            && self
                .loaded
                .get("cn")
                .is_some_and(|s| s.matches(&target.host))
        {
            return Some(cn());
        }
        None
    }
    pub(crate) fn rule_matches(&self, r: &Rule, c: &Context<'_>) -> bool {
        r.matches_filters(c)
            && r.condition
                .as_ref()
                .is_none_or(|condition| self.match_condition(condition, c) == Match::Yes)
            && r.rule_set.as_ref().is_none_or(|name| {
                self.loaded
                    .get(name)
                    .is_some_and(|s| s.matches(&c.target.host))
            })
    }
}
fn basic(name: &str, action: Action) -> Rule {
    Rule {
        name: name.into(),
        domains: vec![],
        cidrs: vec![],
        ports: vec![],
        action,
        node: None,
        protocol: None,
        rule_set: None,
        condition: None,
        requirements: super::Requirements::default(),
    }
}
fn lan() -> &'static Rule {
    static LAN: OnceLock<Rule> = OnceLock::new();
    LAN.get_or_init(|| basic("builtin-lan", Action::Direct))
}
fn cn() -> &'static Rule {
    static CN: OnceLock<Rule> = OnceLock::new();
    CN.get_or_init(|| basic("builtin-cn", Action::Direct))
}
fn builtin() -> &'static [Rule] {
    static RULES: OnceLock<Vec<Rule>> = OnceLock::new();
    RULES.get_or_init(|| {
        let mut reject = basic("builtin-invalid-target", Action::Reject);
        reject.cidrs = [
            "0.0.0.0/8",
            "224.0.0.0/4",
            "240.0.0.0/4",
            "::/128",
            "ff00::/8",
        ]
        .iter()
        .map(|s| s.parse().expect("static CIDR"))
        .collect();
        let mut local = lan().clone();
        local.cidrs = [
            "127.0.0.0/8",
            "10.0.0.0/8",
            "172.16.0.0/12",
            "192.168.0.0/16",
            "169.254.0.0/16",
            "::1/128",
            "fc00::/7",
            "fe80::/10",
        ]
        .iter()
        .map(|s| s.parse().expect("static CIDR"))
        .collect();
        let mut names = lan().clone();
        names.domains = ["localhost", "local", "lan", "home.arpa"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        vec![reject, local, names]
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn modes_preserve_explicit_rejects_and_the_selected_template() {
        let mut routing = Routing::default();
        let mut reject = basic("blocked", Action::Reject);
        reject.domains = vec!["blocked.example".into()];
        let rules = [reject];
        for (mode, public, local) in [
            (OutboundMode::Rule, Action::Proxy, Action::Direct),
            (OutboundMode::Global, Action::Proxy, Action::Proxy),
            (OutboundMode::Direct, Action::Direct, Action::Direct),
            (OutboundMode::Rule, Action::Proxy, Action::Direct),
        ] {
            routing.mode = mode;
            let action = |name| {
                routing
                    .decide(&rules, &Target::new(name, 443).expect("target"))
                    .map_or(Action::Proxy, |r| r.action)
            };
            assert_eq!(action("public.example"), public);
            assert_eq!(action("host.lan"), local);
            assert_eq!(action("blocked.example"), Action::Reject);
            assert_eq!(action("ff02::1"), Action::Reject);
            assert_eq!(routing.profile, Profile::Balanced);
        }
    }
    #[test]
    fn defaults_custom_precedence_and_numeric_only_matching() {
        let routing = Routing::default();
        let target = |s: &str| Target::new(s, 443).expect("target");
        assert_eq!(
            routing
                .decide(&[], &target("192.168.1.2"))
                .expect("LAN")
                .action,
            Action::Direct
        );
        assert_eq!(
            routing
                .decide(&[], &target("::ffff:192.168.1.2"))
                .expect("mapped LAN")
                .action,
            Action::Direct
        );
        assert_eq!(
            routing
                .decide(&[], &target("224.0.0.1"))
                .expect("multicast")
                .action,
            Action::Reject
        );
        assert!(routing.decide(&[], &target("example.cn")).is_none());
        let mut custom = basic("private-proxy", Action::Proxy);
        custom.domains = vec!["home.arpa".into()];
        assert_eq!(
            routing
                .decide(&[custom], &target("host.home.arpa"))
                .expect("custom")
                .action,
            Action::Proxy
        );
        let set = RuleSet::decode(
            b"version = 1\nsuffixes = ['example.cn']\ncidrs = ['203.0.113.0/24', '2001:db8::/32']",
        )
        .expect("set");
        assert!(set.matches("sub.example.cn"));
        assert!(!set.matches("notexample.cn"));
        assert!(set.matches("2001:db8::1"));
        assert!(!set.matches("unknown.example"));
    }
}
