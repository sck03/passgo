//! Local ingress facts for explicit connection pages; never resolves or routes.
use super::*;
use passgo_control::{FlowEndpointView, FlowEndpointsView};

pub(super) fn view(target: &Target, options: &FlowOptions, kind: Kind) -> FlowEndpointsView {
    FlowEndpointsView {
        target: FlowEndpointView {
            host: target.host.clone(),
            port: target.port,
        },
        source: options.metadata.source.map(|source| FlowEndpointView {
            host: source.ip().to_string(),
            port: source.port(),
        }),
        ingress: options.metadata.ingress.clone(),
        network: if kind == Kind::Tcp { "tcp" } else { "udp" }.into(),
        connected_peer: None,
    }
}
