//! Passive bounded capability summaries. Reading them never initiates network traffic.
use super::*;
use passgo_control::PathView;
pub(super) struct Observation {
    generation: u64,
    network: u64,
    at: Instant,
    view: PathView,
    connection: std::sync::Weak<ClientConnection>,
    resources: Option<passgo_control::FlowCapacity>,
}
impl Client {
    pub(super) fn cooldown_snapshot(&self) -> Vec<passgo_control::CooldownView> {
        fn view<K: crate::selector::SelectorKey>(
            layer: &str,
            selector: &Mutex<crate::selector::ScopedSelector<K>>,
        ) -> passgo_control::CooldownView {
            match selector.try_lock() {
                Ok(selector) => selector.cooldowns(layer, Instant::now()),
                Err(_) => passgo_control::CooldownView {
                    layer: layer.into(),
                    reason: "BUSY_UNKNOWN".into(),
                    ..Default::default()
                },
            }
        }
        vec![
            view("protocol", &self.selector),
            view("node", &self.node_selector),
            view("address", &self.address_selector),
        ]
    }

    pub(super) async fn observe_capabilities(
        &self,
        state: &ClientState,
        node: &Node,
        conn: &Arc<ClientConnection>,
        caps: &Capabilities,
    ) {
        // A reused capability response keeps its original authentication sample time.
        let weak = Arc::downgrade(conn);
        let key =
            super::connections::PoolKey::at_endpoint(state, node, conn.carrier, conn.peer.port());
        let sampled = self
            .pool
            .lock()
            .await
            .get(&key)
            .into_iter()
            .flatten()
            .find(|(c, ..)| c.ptr_eq(&weak))
            .map(|(_, _, at, _)| *at);
        let payload = crate::session::native_payload(conn.native_limit().await);
        let common = caps
            .protocols
            .iter()
            .any(|p| state.config.protocols.contains(p));
        let udp = caps.udp && common;
        let native = udp && payload != 0;
        let view = PathView {
            node_port: Some(conn.peer.port()),
            node: node.name.clone(),
            carrier: format!("{:?}", conn.carrier).to_ascii_lowercase(),
            node_family: if conn.peer.is_ipv4() { "ipv4" } else { "ipv6" }.into(),
            native_udp: Some(native),
            native_payload: udp.then_some(payload),
            reliable_payload: udp.then_some(crate::session::STREAM_PACKET),
            udp_reason: if !common {
                "NO_COMMON_PROTOCOL"
            } else if !caps.udp {
                "PEER_UDP_DISABLED"
            } else if payload == 0 {
                "NO_NATIVE_DATAGRAM_PATH"
            } else {
                "PATH_MTU_AND_ENVELOPE_LIMIT"
            }
            .into(),
            folio_repair: Some(
                native && caps.protocols.contains(&Protocol::Folio) && caps.folio_repair,
            ),
            anchor_resume: Some(
                caps.tcp && caps.protocols.contains(&Protocol::Anchor) && caps.anchor_attach,
            ),
            protocols: caps
                .protocols
                .iter()
                .map(|p| format!("{p:?}").to_ascii_lowercase())
                .collect(),
            verified_seconds_ago: Some(0),
            reason: "VERIFIED_CAPABILITIES".into(),
            quality: None,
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
                    at: sampled.unwrap_or_else(Instant::now),
                    view,
                    connection: Arc::downgrade(conn),
                    resources: sampled.and_then(|_| caps.resources.clone()),
                },
            );
        }
    }
    pub(super) fn capability_snapshot(&self, state: &ClientState) -> Vec<PathView> {
        let observations = self.capabilities.read().expect("capabilities");
        let mut quality_left = passgo_control::PATH_QUALITY_VIEW_LIMIT;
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
                        .map(|o| o.snapshot(Instant::now()))
                        .unwrap_or_else(|| PathView {
                            node: node.name.clone(),
                            carrier,
                            node_family: "unverified".into(),
                            reason: "NOT_MEASURED".into(),
                            ..PathView::default()
                        })
                })
            })
            .map(|mut view| {
                if view.quality.is_some() {
                    if quality_left == 0 {
                        view.quality = None;
                    } else {
                        quality_left -= 1;
                    }
                }
                view
            })
            .collect()
    }
    pub(super) fn remote_resources(
        &self,
        state: &ClientState,
    ) -> Option<passgo_control::RemoteResourceView> {
        let observations = self.capabilities.read().expect("capabilities");
        let o = observations
            .values()
            .filter(|o| {
                o.generation == state.path_generation
                    && o.network == state.network_generation
                    && o.at.elapsed() < Duration::from_secs(5)
                    && o.resources.is_some()
            })
            .max_by_key(|o| o.at)?;
        Some(passgo_control::RemoteResourceView {
            node: o.view.node.clone(),
            carrier: o.view.carrier.clone(),
            age_ms: o.at.elapsed().as_millis() as u64,
            capacity: o.resources.clone()?,
        })
    }
}

impl Observation {
    fn snapshot(&self, now: Instant) -> PathView {
        let mut view = self.view.clone();
        view.quality = self
            .connection
            .upgrade()
            .and_then(|c| c.path_sample())
            .map(|s| passgo_control::PathQualityView {
                rtt_ms: s.rtt.as_millis().min(u64::MAX as u128) as u64,
                sent_packets: s.sent_packets,
                lost_packets: s.lost_packets,
                datagram_mtu: s.datagram_mtu,
            });
        let age = now.saturating_duration_since(self.at);
        view.verified_seconds_ago = Some(age.as_secs());
        if age >= Duration::from_secs(5) {
            view.reason = "STALE_CAPABILITIES".into();
            view.native_udp = None;
            view.native_payload = None;
            view.reliable_payload = None;
            view.udp_reason = "STALE_CAPABILITIES".into();
            view.folio_repair = None;
            view.anchor_resume = None;
            view.protocols.clear();
        }
        view
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn stale_capabilities_never_advertise_current_support() {
        let at = Instant::now();
        let observation = Observation {
            resources: None,
            generation: 1,
            network: 1,
            at,
            connection: std::sync::Weak::new(),
            view: PathView {
                native_udp: Some(true),
                native_payload: Some(1000),
                reliable_payload: Some(16000),
                folio_repair: Some(true),
                anchor_resume: Some(true),
                protocols: vec!["anchor".into()],
                reason: "VERIFIED_CAPABILITIES".into(),
                ..Default::default()
            },
        };
        assert_eq!(
            observation
                .snapshot(at + Duration::from_millis(4999))
                .native_udp,
            Some(true)
        );
        let stale = observation.snapshot(at + Duration::from_secs(5));
        assert_eq!(stale.reason, "STALE_CAPABILITIES");
        assert!(
            stale.native_udp.is_none()
                && stale.folio_repair.is_none()
                && stale.anchor_resume.is_none()
        );
        assert!(stale.protocols.is_empty());
        assert!(stale.native_payload.is_none() && stale.reliable_payload.is_none());
        assert_eq!(stale.udp_reason, "STALE_CAPABILITIES");
        assert_eq!(observation.snapshot(at).protocols, vec!["anchor"]);
    }
}
