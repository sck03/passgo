//! One decision and one flow slot before DNS, a direct socket, or a proxy OPEN.
use super::{Client, ClientState, FlowOptions};
use crate::resources::Permit;
use crate::{Result, route::Action};
use passgo_protocol::{Error as Reject, Kind, Mode, Protocol, Target};

pub(super) enum Path<'a> {
    Direct,
    Proxy(Option<&'a str>, Option<Protocol>),
}

impl Client {
    pub(super) async fn admit<'a>(
        &self,
        state: &'a ClientState,
        target: Target,
        options: &mut FlowOptions,
        kind: Kind,
        force_proxy: bool,
        log: &mut super::telemetry::LogContext,
    ) -> Result<(Target, Path<'a>, Permit)> {
        if options.kind != kind {
            return Err(Reject::Protocol.into());
        }
        log.stage = "restore-target";
        let target = self.restore(target)?;
        log.stage = "routing";
        let config = &state.config;
        options.window_bytes = config.resources.window_limit(self.slots.buffer_limit());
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
        let bytes = match path {
            Path::Direct if kind == Kind::Tcp => {
                let initial =
                    super::direct::initial(self.slots.direction_share(false), options.window_bytes);
                options.window_bytes = initial;
                crate::resources::FLOW_METADATA + 2 * initial
            }
            Path::Direct => {
                // The socket read buffer and one in-flight write. The two
                // queues lease their actual bytes for the lifetime of each item.
                crate::resources::FLOW_METADATA
                    + 16384
                    + options.window_bytes.min(crate::session::STREAM_PACKET)
            }
            Path::Proxy(_, pin) => {
                let protocol = pin.or_else(|| {
                    (config.protocols.len() == 1
                        || config.protocol_strategy == passgo_control::Strategy::Manual)
                        .then(|| config.protocols[0])
                });
                crate::resources::reservation(
                    kind,
                    protocol,
                    options.repair
                        || options.require_repair
                        || protocol.is_none()
                        || protocol == Some(Protocol::Mosaic),
                    options.modes == [Mode::NativeDgram],
                )
            }
        };
        let permit = self
            .slots
            .acquire_reserved_with(crate::budget::local_owner(), kind, bytes, || {})
            .await?;
        Ok((target, path, permit))
    }
}
