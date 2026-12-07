//! Passive bounded capability summaries. Reading them never initiates network traffic.
use super::*;
use passgo_control::PathView;
pub(super) struct Observation {
    generation: u64,
    network: u64,
    at: Instant,
    view: PathView,
}
impl Client {
    pub(super) fn cooldown_snapshot(&self) -> Vec<passgo_control::CooldownView> {
        [
            ("protocol", &self.selector),
            ("node", &self.node_selector),
            ("address", self.address_selector.as_ref()),
        ]
        .into_iter()
        .map(|(layer, selector)| match selector.try_lock() {
            Ok(selector) => selector.cooldowns(layer, Instant::now()),
            Err(_) => passgo_control::CooldownView {
                layer: layer.into(),
                reason: "BUSY_UNKNOWN".into(),
                ..Default::default()
            },
        })
        .collect()
    }

    pub(super) async fn observe_capabilities(
        &self,
        state: &ClientState,
        node: &Node,
        conn: &ClientConnection,
        caps: &Capabilities,
    ) {
        let native = conn.native_limit().await > 256;
        let view = PathView {
            node: node.name.clone(),
            carrier: format!("{:?}", conn.carrier).to_ascii_lowercase(),
            node_family: if conn.peer.is_ipv4() { "ipv4" } else { "ipv6" }.into(),
            native_udp: Some(native),
            folio_repair: Some(native && caps.folio_repair),
            anchor_resume: Some(caps.anchor_attach),
            protocols: caps
                .protocols
                .iter()
                .map(|p| format!("{p:?}").to_ascii_lowercase())
                .collect(),
            verified_seconds_ago: Some(0),
            reason: "VERIFIED_CAPABILITIES".into(),
        };
        // An old in-flight handshake must not evict observations of a newer path.
        let current = self.state.read().expect("state lock");
        if current.path_generation != state.path_generation
            || current.network_generation != state.network_generation
        {
            return;
        }
        let mut observations = self.capabilities.write().expect("capabilities");
        observations.retain(|_, o| {
            o.generation == state.path_generation && o.network == state.network_generation
        });
        if observations.len() < 32
            || observations.contains_key(&(view.node.clone(), view.carrier.clone()))
        {
            observations.insert(
                (view.node.clone(), view.carrier.clone()),
                Observation {
                    generation: state.path_generation,
                    network: state.network_generation,
                    at: Instant::now(),
                    view,
                },
            );
        }
    }
    pub(super) fn capability_snapshot(&self, state: &ClientState) -> Vec<PathView> {
        let observations = self.capabilities.read().expect("capabilities");
        state
            .config
            .nodes
            .iter()
            .flat_map(|node| {
                state.config.carriers.iter().map(|carrier| {
                    let carrier = format!("{carrier:?}").to_ascii_lowercase();
                    observations
                        .get(&(node.name.clone(), carrier.clone()))
                        .filter(|o| {
                            o.generation == state.path_generation
                                && o.network == state.network_generation
                        })
                        .map(|o| {
                            let mut view = o.view.clone();
                            view.verified_seconds_ago = Some(o.at.elapsed().as_secs());
                            if o.at.elapsed() > Duration::from_secs(5) {
                                view.reason = "STALE_CAPABILITIES".into();
                            }
                            view
                        })
                        .unwrap_or_else(|| PathView {
                            node: node.name.clone(),
                            carrier,
                            node_family: "unverified".into(),
                            reason: "NOT_MEASURED".into(),
                            ..PathView::default()
                        })
                })
            })
            .collect()
    }
}
