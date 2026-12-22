//! One decision and one flow slot before DNS, a direct socket, or a proxy OPEN.
use super::{Client, ClientState, FlowOptions};
use crate::{Result, route::Action};
use passgo_protocol::{Error as Reject, Kind, Mode, Protocol, Target};
use tokio::sync::OwnedSemaphorePermit;

pub(super) enum Path<'a> {
    Direct,
    Proxy(Option<&'a str>, Option<Protocol>),
}

impl Client {
    pub(super) fn admit<'a>(
        &self,
        state: &'a ClientState,
        target: Target,
        options: &mut FlowOptions,
        kind: Kind,
        force_proxy: bool,
        log: &mut super::telemetry::LogContext,
    ) -> Result<(Target, Path<'a>, OwnedSemaphorePermit)> {
        if options.kind != kind {
            return Err(Reject::Protocol.into());
        }
        log.stage = "restore-target";
        let target = self.restore(target)?;
        log.stage = "routing";
        let config = &state.config;
        let rule = if force_proxy {
            None
        } else {
            config
                .routing
                .decide_flow_metadata(&config.rules, &target, kind, &options.metadata)
        };
        log.rule = rule.and_then(|rule| {
            config
                .rules
                .iter()
                .position(|candidate| std::ptr::eq(candidate, rule))
        });
        log.route = match rule.map(|rule| rule.action).unwrap_or_default() {
            Action::Reject => "REJECT",
            Action::Direct => "DIRECT",
            Action::Proxy => "PROXY",
        };
        if log.rule.is_none()
            && let Some(rule) = rule
        {
            log.fallback_rule = match rule.name.as_str() {
                "builtin-cn" => "builtin-cn",
                "builtin-lan" => "builtin-lan",
                "builtin-invalid-target" => "builtin-invalid-target",
                "default-direct" => "default-direct",
                _ => "default",
            };
        }
        if let Some(rule) = rule {
            rule.requirements.apply(options)?;
        }
        let path = match rule.map(|r| r.action).unwrap_or_default() {
            Action::Reject => return Err(Reject::Denied.into()),
            Action::Direct if options.proxy_only => {
                return Err(crate::Error::Config(
                    "benchmark target must match a proxy rule",
                ));
            }
            Action::Direct
                if options.require_resume
                    || options.require_repair
                    || options.queue_ms != 0
                    || (kind == Kind::Udp && !options.modes.contains(&Mode::NativeDgram)) =>
            {
                return Err(Reject::ModeUnavailable.into());
            }
            Action::Direct => Path::Direct,
            Action::Proxy => {
                if kind == Kind::Udp
                    && options.modes.len() == 2
                    && !options.repair
                    && !options.require_repair
                    && rule.is_none_or(|r| r.requirements.udp_mode.is_none())
                    && let Some(mode) = config.default_udp_mode
                {
                    options.modes.retain(|candidate| *candidate == mode);
                }
                Path::Proxy(
                    rule.and_then(|r| r.node.as_deref()),
                    rule.and_then(|r| r.protocol),
                )
            }
        };
        log.stage = "capacity";
        let permit = self
            .slots
            .clone()
            .try_acquire_owned()
            .map_err(|_| Reject::Limit)?;
        Ok((target, path, permit))
    }
}
