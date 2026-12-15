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
    ) -> Result<(Target, Path<'a>, OwnedSemaphorePermit)> {
        if options.kind != kind {
            return Err(Reject::Protocol.into());
        }
        let target = self.restore(target)?;
        let config = &state.config;
        let rule = if force_proxy {
            None
        } else {
            config
                .routing
                .decide_flow_metadata(&config.rules, &target, kind, &options.metadata)
        };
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
            Action::Proxy => Path::Proxy(
                rule.and_then(|r| r.node.as_deref()),
                rule.and_then(|r| r.protocol),
            ),
        };
        let permit = self
            .slots
            .clone()
            .try_acquire_owned()
            .map_err(|_| Reject::Limit)?;
        Ok((target, path, permit))
    }
}
