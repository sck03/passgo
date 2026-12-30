//! Pure first-install policy; listener validation remains in core.
use crate::Result;
use passgo_core::config::listener_group;
use passgo_protocol::{Protocol, registry::DESCRIPTORS};
use std::{collections::BTreeMap, net::SocketAddr, path::Path};

pub(super) const DEFAULT_FIRST_PORT: u16 = 24_443;
const PORTS_PER_PROTOCOL: usize = 2;

pub(super) struct Plan {
    pub listen: Vec<SocketAddr>,
    pub protocol_ports: BTreeMap<Protocol, Vec<u16>>,
}
impl Plan {
    pub(super) fn render(&self, device: &str, rule_cache: &Path) -> Result<String> {
        Ok(format!(
            "listen = {}\ncertificate = 'server.pem'\nprivate_key = 'server-key.pem'\nupload_bytes_per_second = 0\n{device}\n[resources]\ncongestion = 'bbr'\n\n[egress]\nrule_cache = {}\nupdate_interval_hours = 24\n\n[protocol_ports]\n{}",
            serde_json::to_string(&self.listen)?,
            serde_json::to_string(rule_cache)?,
            toml::to_string(&self.protocol_ports)?
        ))
    }
}

pub(super) fn initial(first: u16, dual: bool) -> Result<Plan> {
    if first == 0 {
        return Err("端口不能为 0".into());
    }
    let mut ports = Vec::new();
    let mut protocol_ports = BTreeMap::new();
    for descriptor in DESCRIPTORS {
        let mut group = Vec::with_capacity(PORTS_PER_PROTOCOL);
        for _ in 0..PORTS_PER_PROTOCOL {
            let offset = u16::try_from(ports.len())?;
            let port = first
                .checked_add(offset)
                .ok_or("起始端口过高，协议入口超过 65535")?;
            group.push(port);
            ports.push(port);
        }
        protocol_ports.insert(descriptor.id, group);
    }
    Ok(Plan {
        listen: listener_group(&ports, dual)?,
        protocol_ports,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeSet;

    #[test]
    fn defaults_allocate_disjoint_pairs_for_every_registered_protocol() -> Result<()> {
        let plan = initial(DEFAULT_FIRST_PORT, false)?;
        assert_eq!(plan.protocol_ports.len(), DESCRIPTORS.len());
        let mut expected = DEFAULT_FIRST_PORT;
        for descriptor in DESCRIPTORS {
            assert_eq!(
                plan.protocol_ports[&descriptor.id],
                [expected, expected + 1]
            );
            expected += u16::try_from(PORTS_PER_PROTOCOL)?;
        }
        let assigned: BTreeSet<_> = plan.protocol_ports.values().flatten().copied().collect();
        assert_eq!(assigned.len(), DESCRIPTORS.len() * PORTS_PER_PROTOCOL);
        assert_eq!(assigned, (DEFAULT_FIRST_PORT..expected).collect());
        assert_eq!(plan.listen.len(), assigned.len());
        assert!(
            plan.listen
                .iter()
                .all(|peer| peer.is_ipv4() && peer.ip().is_unspecified())
        );
        Ok(())
    }

    #[test]
    fn custom_start_and_dual_stack_preserve_the_same_port_union() -> Result<()> {
        let single = initial(30_000, false)?;
        let dual = initial(30_000, true)?;
        assert_eq!(single.protocol_ports, dual.protocol_ports);
        assert_eq!(dual.listen.len(), single.listen.len() * 2);
        let (pairs, remainder) = dual.listen.as_chunks::<2>();
        assert!(remainder.is_empty());
        for (v4, pair) in single.listen.iter().zip(pairs) {
            assert_eq!(*v4, pair[0]);
            assert!(pair[1].is_ipv6() && pair[1].ip().is_unspecified());
            assert_eq!(pair[1].port(), v4.port());
        }
        assert_eq!(single.listen[0].port(), 30_000);
        Ok(())
    }

    #[test]
    fn rejects_zero_and_overflow_but_accepts_the_last_complete_range() -> Result<()> {
        let count = u16::try_from(DESCRIPTORS.len() * PORTS_PER_PROTOCOL)?;
        let last = u16::MAX - (count - 1);
        let plan = initial(last, false)?;
        assert_eq!(
            plan.listen.last().ok_or("missing final listener")?.port(),
            u16::MAX
        );
        assert!(initial(last + 1, false).is_err());
        assert!(initial(u16::MAX, true).is_err());
        assert!(initial(0, false).is_err());
        Ok(())
    }
}
