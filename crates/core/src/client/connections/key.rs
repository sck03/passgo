//! Typed cache identity; cloning a key shares its node name and never parses delimiters.
use super::*;
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(in crate::client) struct PoolKey {
    pub node: Arc<str>,
    carrier: u8,
    family: u8,
    path: u64,
    network: u64,
    pub streams: usize,
    pub window: usize,
    pub congestion: passgo_transport::Congestion,
    pub port: u16,
    pub protocol: Option<Protocol>,
}
impl PoolKey {
    pub fn at_port(&self, port: u16) -> Self {
        let mut key = self.clone();
        key.port = port;
        key
    }
    pub fn new(state: &ClientState, node: &Node, carrier: Carrier, protocol: Protocol) -> Self {
        let protocol = (!node.protocol_ports.is_empty()).then_some(protocol);
        let mut key = Self::at_endpoint(state, node, carrier, node.preferred_port(protocol));
        key.protocol = protocol;
        key
    }
    pub fn at_endpoint(state: &ClientState, node: &Node, carrier: Carrier, port: u16) -> Self {
        Self {
            node: Arc::from(node.name.as_str()),
            carrier: carrier as u8,
            family: state.config.family as u8,
            path: state
                .transports
                .get(&node.name)
                .map_or(state.generation, |t| t.revision),
            network: state.network_generation,
            streams: state.config.resources.streams,
            window: state.config.resources.window_bytes,
            congestion: state.config.resources.congestion,
            port,
            protocol: None,
        }
    }
    pub(super) fn current(&self, state: &ClientState) -> bool {
        state.running
            && self.network == state.network_generation
            && state
                .config
                .carriers
                .iter()
                .any(|c| *c as u8 == self.carrier)
            && state
                .transports
                .get(self.node.as_ref())
                .is_some_and(|t| t.revision == self.path)
    }
    #[cfg(test)]
    pub fn fixture(node: &str) -> Self {
        Self {
            node: Arc::from(node),
            carrier: 0,
            family: 0,
            path: 0,
            network: 0,
            streams: 0,
            window: 0,
            congestion: Default::default(),
            port: 0,
            protocol: None,
        }
    }
}
impl From<&PoolKey> for PoolKey {
    fn from(key: &PoolKey) -> Self {
        key.clone()
    }
}
#[cfg(test)]
impl From<&str> for PoolKey {
    fn from(node: &str) -> Self {
        Self::fixture(node)
    }
}
impl std::fmt::Display for PoolKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{self:?}")
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn node_delimiters_and_path_generations_are_independent_cache_identities() {
        let a = PoolKey::fixture("node");
        let b = PoolKey::fixture("node:H2:Auto:0:0");
        let mut keys = std::collections::HashMap::from([(a.clone(), 1), (b.clone(), 2)]);
        keys.retain(|key, _| key.node.as_ref() != "node");
        assert_eq!(keys.get(&b), Some(&2));
        let mut changed = b.clone();
        changed.network = 1;
        assert_ne!(b, changed);
        assert!(Arc::ptr_eq(&b.node, &changed.node));
    }
}
