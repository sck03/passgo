//! Explicit endpoint groups. Selection is before OPEN; established flows do not hop.
use super::{Error, Node, Result, ServerConfig};
use passgo_protocol::Protocol;
use serde::{Deserialize, Serialize};
use std::net::SocketAddr;
pub const MAX_PORTS: usize = 32;
pub(super) fn check_protocol_ports(
    groups: &std::collections::BTreeMap<Protocol, Vec<u16>>,
    enabled: &[Protocol],
) -> Result<()> {
    if groups.is_empty() {
        return Ok(());
    }
    let mut unique = std::collections::HashSet::new();
    if enabled
        .iter()
        .any(|protocol| !groups.contains_key(protocol))
        || groups.values().any(|ports| {
            ports.is_empty()
                || ports.len() > MAX_PORTS
                || ports.iter().enumerate().any(|(index, port)| {
                    unique.insert(*port);
                    *port == 0 || ports[..index].contains(port)
                })
        })
        || unique.len() > MAX_PORTS
    {
        return Err(Error::Config(
            "protocol groups require every enabled protocol and at most 32 distinct nonzero ports",
        ));
    }
    Ok(())
}

impl ServerConfig {
    /// Keep protocol assignments in step with a quick edit of the first two ports.
    /// An edit that would orphan a group leaves the original configuration intact.
    pub fn revise_listener_ports(
        &mut self,
        primary: u16,
        backup: u16,
        dual: Option<bool>,
    ) -> Result<()> {
        let listen = revise_listener_ports(&self.listen, primary, backup, dual)?;
        let first = self.listen[0].port();
        let second = self
            .listen
            .iter()
            .map(SocketAddr::port)
            .find(|p| *p != first);
        let mut candidate = self.clone();
        candidate.listen = listen;
        for ports in candidate.protocol_ports.values_mut() {
            let uses_primary = ports.contains(&first);
            ports.retain_mut(|port| {
                if *port == first {
                    *port = primary;
                } else if Some(*port) == second {
                    if backup == 0 {
                        return false;
                    }
                    *port = backup;
                }
                true
            });
            if second.is_none() && backup != 0 && uses_primary {
                ports.push(backup);
            }
        }
        candidate.validate()?;
        self.listen = candidate.listen;
        self.protocol_ports = candidate.protocol_ports;
        Ok(())
    }

    pub(crate) fn protocol_allowed_at(&self, protocol: Protocol, port: u16) -> bool {
        self.protocols.contains(&protocol)
            && (self.protocol_ports.is_empty()
                || self
                    .protocol_ports
                    .get(&protocol)
                    .is_some_and(|ports| ports.contains(&port)))
    }
}
pub(super) fn check_listener_count(listen: &[SocketAddr]) -> Result<()> {
    if listen.is_empty()
        || listen.len() > MAX_PORTS * 2
        || listen
            .iter()
            .map(SocketAddr::port)
            .collect::<std::collections::HashSet<_>>()
            .len()
            > MAX_PORTS
    {
        return Err(Error::Config("invalid listener/device count"));
    }
    Ok(())
}

pub fn listener_group(ports: &[u16], dual: bool) -> Result<Vec<SocketAddr>> {
    if ports.is_empty() || ports.len() > MAX_PORTS || ports.contains(&0) {
        return Err(Error::Config("invalid listener port group"));
    }
    let mut listeners = Vec::with_capacity(ports.len() * if dual { 2 } else { 1 });
    for &port in ports {
        listeners.push(SocketAddr::from(([0u8; 4], port)));
        if dual {
            listeners.push(SocketAddr::from(([0u16; 8], port)));
        }
    }
    Ok(listeners)
}

/// Edit just the first two distinct ports. Never widen an explicit bind
/// into a wildcard or discard the other groups during a quick edit.
pub fn revise_listener_ports(
    current: &[SocketAddr],
    primary: u16,
    backup: u16,
    dual: Option<bool>,
) -> Result<Vec<SocketAddr>> {
    check_listener_count(current)?;
    let first = current[0].port();
    let second = current.iter().map(SocketAddr::port).find(|p| *p != first);
    if primary == 0 || primary == backup {
        return Err(Error::Config("invalid primary or backup port"));
    }
    let mut next = Vec::with_capacity(current.len());
    for mut addr in current.iter().copied() {
        let port = if addr.port() == first {
            primary
        } else if Some(addr.port()) == second {
            backup
        } else {
            if [primary, backup].contains(&addr.port()) {
                return Err(Error::Config("conflict with an additional listener group"));
            }
            next.push(addr);
            continue;
        };
        if port != 0 && !(dual == Some(false) && addr.is_ipv6()) {
            addr.set_port(port);
            next.push(addr);
        }
    }
    if second.is_none() && backup != 0 {
        for i in 0..next.len() {
            let mut addr = next[i];
            addr.set_port(backup);
            next.push(addr);
        }
    }
    for port in [primary, backup].into_iter().filter(|p| *p != 0) {
        let mut bindings = next.iter().filter(|a| a.port() == port).peekable();
        if bindings.peek().is_none() {
            return Err(Error::Config(
                "cannot remove the only address family for a port",
            ));
        }
        if dual == Some(true) && !bindings.clone().any(SocketAddr::is_ipv6) {
            if !bindings.any(|a| a.ip().is_unspecified()) {
                return Err(Error::Config(
                    "custom bindings require an explicit IPv6 address",
                ));
            }
            next.push(SocketAddr::from(([0u16; 8], port)));
        }
    }
    check_listener_count(&next)?;
    Ok(next)
}
#[derive(Clone, Copy, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum PortStrategy {
    Ordered,
    #[default]
    Random,
}
pub fn parse_ports(text: &str) -> Result<Vec<u16>> {
    let mut ports = Vec::new();
    for part in text
        .split([',', ' ', '\n'])
        .map(str::trim)
        .filter(|part| !part.is_empty())
    {
        let (first, last) = match part.split_once('-') {
            Some((first, last)) => (first.parse::<u16>(), last.parse::<u16>()),
            None => (part.parse::<u16>(), part.parse::<u16>()),
        };
        let first = first.map_err(|_| Error::Config("invalid port group"))?;
        let last = last.map_err(|_| Error::Config("invalid port group"))?;
        if first == 0 || last < first || usize::from(last - first) + 1 > MAX_PORTS {
            return Err(Error::Config(
                "port group must contain at most 32 nonzero ports",
            ));
        }
        for port in first..=last {
            if !ports.contains(&port) {
                ports.push(port);
            }
        }
        if ports.len() > MAX_PORTS {
            return Err(Error::Config("port group exceeds 32 ports"));
        }
    }
    Ok(ports)
}
impl Node {
    pub(crate) fn endpoint_ports(&self, preferred: u16) -> Vec<u16> {
        let mut ports = vec![preferred];
        for port in std::iter::once(&self.port).chain(self.ports.iter()) {
            if !ports.contains(port) {
                ports.push(*port);
            }
        }
        ports
    }
    #[cfg(feature = "client")]
    pub(crate) fn protocol_endpoint_ports(
        &self,
        protocol: Option<Protocol>,
        preferred: u16,
    ) -> Vec<u16> {
        let Some(ports) = protocol.and_then(|protocol| self.protocol_ports.get(&protocol)) else {
            return self.endpoint_ports(preferred);
        };
        let mut result = ports.clone();
        if let Some(index) = result.iter().position(|port| *port == preferred) {
            result[..=index].rotate_right(1);
        }
        result
    }
    #[cfg(feature = "client")]
    pub(crate) fn preferred_port(&self, protocol: Option<Protocol>) -> u16 {
        let ports = protocol
            .and_then(|protocol| self.protocol_ports.get(&protocol))
            .cloned()
            .unwrap_or_else(|| self.endpoint_ports(self.port));
        match self.port_strategy {
            PortStrategy::Ordered => ports[0],
            PortStrategy::Random => ports[rand::random_range(0..ports.len())],
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn port_ranges_are_bounded_nonzero_and_normalized() {
        assert_eq!(
            parse_ports("443,8443,10000-10002,443").expect("group"),
            vec![443, 8443, 10000, 10001, 10002]
        );
        assert!(parse_ports("0").is_err());
        assert!(parse_ports("2-1").is_err());
        assert!(parse_ports("1-65535").is_err());
        let group = listener_group(&[443, 8443], true).expect("listeners");
        assert_eq!(group.len(), 4);
        assert_eq!(group[2].port(), 8443);
    }
    #[test]
    fn preserves_other_ports_and_specific_bindings() {
        let old = [
            "127.0.0.1:443",
            "[::1]:443",
            "127.0.0.1:8443",
            "0.0.0.0:9443",
        ]
        .map(|s| s.parse().expect("socket"));
        assert_eq!(
            revise_listener_ports(&old, 443, 8443, None).expect("unchanged"),
            old
        );
        let changed = revise_listener_ports(&old, 444, 0, None).expect("remove backup");
        assert_eq!(changed.len(), 3);
        assert_eq!(changed[0].ip(), old[0].ip());
        assert_eq!(changed[1].port(), 444);
        assert_eq!(changed[2], old[3]);
        assert!(revise_listener_ports(&old, 9443, 8443, None).is_err());
    }
    #[test]
    fn quick_edit_does_not_widen_bindings_or_remove_the_only_family() {
        let bound = ["127.0.0.1:443".parse().expect("listener")];
        assert!(revise_listener_ports(&bound, 443, 8443, Some(true)).is_err());
        let ipv6 = ["[::1]:443".parse().expect("listener")];
        assert!(revise_listener_ports(&ipv6, 443, 0, Some(false)).is_err());
        let backup = revise_listener_ports(&bound, 443, 8443, None).expect("copy bind");
        assert_eq!(backup[1].ip(), bound[0].ip());
        assert_eq!(backup[1].port(), 8443);
        let wildcard = listener_group(&[443], false).expect("listener");
        let dual = revise_listener_ports(&wildcard, 443, 8443, Some(true)).expect("dual");
        assert_eq!(dual.len(), 4);
        assert!(revise_listener_ports(&dual, 0, 8443, None).is_err());
        assert!(revise_listener_ports(&dual, 443, 443, None).is_err());
    }

    #[cfg(feature = "client")]
    #[test]
    fn dedicated_selection_preserves_declared_order_and_excludes_shared_ports() {
        let mut node: Node = serde_json::from_value(serde_json::json!({
            "name":"fixture", "host":"127.0.0.1", "port":443, "ports":[8443],
            "server_name":"localhost", "port_strategy":"ordered",
            "protocol_ports":{"anchor":[21001,443,21002],"quota":[22001,22002]}
        }))
        .expect("node");
        assert_eq!(node.preferred_port(Some(Protocol::Anchor)), 21001);
        assert_eq!(
            node.protocol_endpoint_ports(Some(Protocol::Quota), 22002),
            [22002, 22001]
        );
        node.port_strategy = PortStrategy::Random;
        for _ in 0..64 {
            assert!([22001, 22002].contains(&node.preferred_port(Some(Protocol::Quota))));
        }
    }
}
