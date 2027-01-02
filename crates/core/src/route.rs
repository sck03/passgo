use crate::{Error, Result};
use passgo_protocol::{Protocol, Target};
use serde::{Deserialize, Serialize};
pub mod catalogs;
mod condition;
mod metadata;
pub use condition::Condition;
pub(crate) use condition::{Context, Match, Validation};
pub use metadata::FlowMetadata;
pub mod feed;
mod profile;
pub mod release;
pub mod update;
pub use passgo_rules as ruleset;
pub use profile::{OutboundMode, Profile, Routing};
#[derive(Clone, Copy, Default, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Action {
    #[default]
    Proxy,
    Direct,
    Reject,
}
#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Rule {
    pub name: String,
    #[serde(default)]
    pub domains: Vec<String>,
    #[serde(default)]
    pub cidrs: Vec<ipnet::IpNet>,
    #[serde(default)]
    pub ports: Vec<u16>,
    pub action: Action,
    pub node: Option<String>,
    pub protocol: Option<Protocol>,
    pub rule_set: Option<String>,
    #[serde(default, rename = "match", skip_serializing_if = "Option::is_none")]
    pub condition: Option<Condition>,
    #[serde(default)]
    pub requirements: Requirements,
}
#[derive(Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Requirements {
    pub class: Option<passgo_protocol::quota::Class>,
    #[serde(default)]
    pub resumable: bool,
    #[serde(default)]
    pub repair: bool,
    #[serde(default)]
    pub native_udp: bool,
    /// Explicit delivery policy; None keeps the caller's allowed modes.
    pub udp_mode: Option<passgo_protocol::Mode>,
    #[serde(default)]
    pub udp_min_packet: usize,
    #[serde(default)]
    pub udp_queue_ms: u64,
}
impl Requirements {
    #[cfg(feature = "client")]
    pub(crate) fn apply(&self, options: &mut crate::session::Options) -> Result<()> {
        if let Some(class) = self.class {
            options.class = class;
        }
        options.require_resume |= self.resumable;
        options.require_repair |= self.repair;
        if options.kind == passgo_protocol::Kind::Udp {
            options.min_packet = options.min_packet.max(self.udp_min_packet);
            if let Some(mode) = self.udp_mode {
                options.modes.retain(|m| *m == mode);
            }
            if self.native_udp {
                options
                    .modes
                    .retain(|m| *m == passgo_protocol::Mode::NativeDgram);
            }
            if self.udp_queue_ms != 0 {
                options.queue_ms = if options.queue_ms == 0 {
                    self.udp_queue_ms
                } else {
                    options.queue_ms.min(self.udp_queue_ms)
                };
            }
        }
        options.validate()
    }
}
impl Rule {
    pub fn validate(&self) -> Result<()> {
        if let Some(condition) = &self.condition {
            condition.validate(&mut Validation::default(), false)?;
        }
        if self.requirements.udp_queue_ms > 10_000
            || self.requirements.udp_min_packet > 16_000
            || self.requirements.udp_mode == Some(passgo_protocol::Mode::Stream)
            || self.requirements.udp_mode == Some(passgo_protocol::Mode::StreamDgram)
                && (self.requirements.native_udp || self.requirements.repair)
            || self.requirements.resumable
                && (self.requirements.repair || self.requirements.udp_queue_ms != 0)
            || self.requirements.repair && self.requirements.udp_queue_ms != 0
        {
            return Err(Error::Config("incompatible route requirements"));
        }
        if self.name.is_empty()
            || self.name.len() > 64
            || self.domains.len() > 1024
            || self.cidrs.len() > 1024
            || self.ports.len() > 1024
            || self
                .domains
                .iter()
                .any(|s| crate::dns::rules::canonical_name(s.trim_start_matches('.')).is_err())
            || self.ports.contains(&0)
        {
            return Err(Error::Config("invalid route rule"));
        }
        Ok(())
    }
    pub fn matches(&self, t: &Target) -> bool {
        let context = Context::new(t, None, false);
        self.matches_context(&context)
    }
    fn matches_context(&self, context: &Context<'_>) -> bool {
        self.matches_filters(context)
            && self.condition.as_ref().is_none_or(|condition| {
                condition.matches(context, &|_, _| Match::Unknown) == Match::Yes
            })
            && self.rule_set.is_none()
    }
    pub(crate) fn matches_filters(&self, context: &Context<'_>) -> bool {
        let t = context.target;
        (self.ports.is_empty() || context.port.is_some_and(|port| self.ports.contains(&port)))
            && (self.domains.is_empty()
                || self.domains.iter().any(|d| {
                    let d = d.trim_start_matches('.').trim_end_matches('.');
                    t.host.len().checked_sub(d.len()).is_some_and(|start| {
                        t.host.as_bytes()[start..].eq_ignore_ascii_case(d.as_bytes())
                            && (start == 0 || t.host.as_bytes()[start - 1] == b'.')
                    })
                }))
            && (self.cidrs.is_empty()
                || context
                    .ip
                    .is_some_and(|ip| self.cidrs.iter().any(|n| n.contains(&ip.to_canonical()))))
    }
}
pub fn decide<'a>(rules: &'a [Rule], target: &Target) -> Option<&'a Rule> {
    let context = Context::new(target, None, false);
    rules.iter().find(|rule| rule.matches_context(&context))
}
