//! Explicit endpoint groups. Selection is before OPEN; established flows do not hop.
use super::{Error, Node, Result};
use serde::{Deserialize, Serialize};
use std::net::SocketAddr;
pub const MAX_PORTS: usize = 32;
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
    pub(crate) fn preferred_port(&self) -> u16 {
        let ports = self.endpoint_ports(self.port);
        match self.port_strategy {
            PortStrategy::Ordered => self.port,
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
}
