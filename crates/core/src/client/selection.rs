//! Structured selection identities and borrowed nodes from an immutable revision.
use super::*;
#[derive(Clone)]
pub(crate) struct NodeRef {
    config: Arc<ClientConfig>,
    pub index: u8,
}
impl NodeRef {
    pub fn new(config: Arc<ClientConfig>, node: &Node) -> Self {
        let index = config
            .nodes
            .iter()
            .position(|n| std::ptr::eq(n, node))
            .expect("captured node") as u8;
        Self { config, index }
    }
}
impl std::ops::Deref for NodeRef {
    type Target = Node;
    fn deref(&self) -> &Node {
        &self.config.nodes[self.index as usize]
    }
}
#[derive(PartialEq, Eq, Hash)]
struct Scope {
    path: u64,
    network: u64,
    family: u8,
    kind: u8,
    modes: u8,
    repair: bool,
    required_repair: bool,
    queue: u64,
    resume: bool,
    class: u8,
    packet: usize,
    selection: (u8, u8),
}
#[derive(Clone, PartialEq, Eq, Hash)]
pub(super) struct Key {
    scope: Arc<Scope>,
    node: Option<u8>,
    path: Option<(u8, u8)>,
}
impl Key {
    pub fn new(state: &ClientState, options: &FlowOptions, selection: (u8, u8)) -> Self {
        Self {
            scope: Arc::new(Scope {
                path: state.path_generation,
                network: state.network_generation,
                family: state.config.family as u8,
                kind: options.kind as u8,
                modes: options
                    .modes
                    .iter()
                    .fold(0, |order, mode| order * 4 + *mode as u8 + 1),
                repair: options.repair,
                required_repair: options.require_repair,
                queue: options.queue_ms,
                resume: options.require_resume,
                class: options.class as u8,
                packet: options.min_packet,
                selection,
            }),
            node: None,
            path: None,
        }
    }
    pub fn node(&self, index: u8) -> Self {
        Self {
            scope: self.scope.clone(),
            node: Some(index),
            path: None,
        }
    }
    pub fn path(&self, protocol: Protocol, carrier: Carrier) -> Self {
        Self {
            scope: self.scope.clone(),
            node: self.node,
            path: Some((protocol as u8, carrier as u8)),
        }
    }
}
impl crate::selector::SelectorKey for Key {
    type Lookup = Self;
    fn owned(key: &Self) -> Self {
        key.clone()
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn groups_paths_and_revisions_are_isolated_while_nodes_borrow_their_capture() {
        let config = toml::from_str("listen=['127.0.0.1:0']\n[[nodes]]\nname='node:H2:Auto'\nhost='127.0.0.1'\nport=443\nserver_name='localhost'\ntoken_env='TEST_TOKEN'").expect("config");
        let client =
            Client::with_credentials(config, Arc::new(|_| Some("ab".repeat(32)))).expect("client");
        let state = client.state();
        let node = NodeRef::new(state.config.clone(), &state.config.nodes[0]);
        assert!(std::ptr::eq(&*node.clone(), &state.config.nodes[0]));
        let options = FlowOptions::tcp();
        let scope = Key::new(&state, &options, (2, 0));
        let other = Key::new(&state, &options, (2, 1));
        let path = scope.node(node.index).path(Protocol::Anchor, Carrier::H2);
        let mut selector = crate::selector::ScopedSelector::<Key>::default();
        selector.success_in(
            &scope,
            path.clone(),
            Duration::from_millis(10),
            Instant::now(),
        );
        assert!(selector.current(&scope) == Some(&path));
        assert!(selector.current(&other).is_none());
        let mut changed = state.clone();
        changed.network_generation += 1;
        let next = Key::new(&changed, &options, (2, 0))
            .node(node.index)
            .path(Protocol::Anchor, Carrier::H2);
        let other_path = scope.node(node.index).path(Protocol::Anchor, Carrier::H3);
        assert!(selector.current(&next).is_none());
        assert!(std::collections::HashSet::from([path, other_path, next, other]).len() == 4);
        let mut udp = FlowOptions::udp(false);
        let first = Key::new(&state, &udp, (0, 0));
        udp.modes.reverse();
        assert!(
            first != Key::new(&state, &udp, (0, 0)),
            "mode offer order is part of selection identity"
        );
    }
}
