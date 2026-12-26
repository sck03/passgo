//! Explicit endpoint groups. Selection is before OPEN; established flows do not hop.
use super::{Error, Node, Result};
use serde::{Deserialize, Serialize};
pub const MAX_PORTS: usize = 32;
pub fn listener_group(ports: &[u16], dual: bool) -> Result<Vec<std::net::SocketAddr>> {
    if ports.is_empty() || ports.len() > MAX_PORTS || ports.contains(&0) {
        return Err(Error::Config("invalid listener port group"));
    }
    let mut listeners = Vec::new();
    for port in ports {
        listeners.push(std::net::SocketAddr::new(
            std::net::Ipv4Addr::UNSPECIFIED.into(),
            *port,
        ));
        if dual {
            listeners.push(std::net::SocketAddr::new(
                std::net::Ipv6Addr::UNSPECIFIED.into(),
                *port,
            ));
        }
    }
    Ok(listeners)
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
}
