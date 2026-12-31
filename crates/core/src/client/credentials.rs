//! Validate external material before publication. Only the opaque revision
//! enters a pool key. Neither the material nor its digest is logged or exported.
use super::*;
use sha2::{Digest, Sha256};

pub(super) type Transports = HashMap<String, Transport>;
#[derive(PartialEq, Eq)]
pub(super) struct Transport {
    pub(super) revision: u64,
    material: [u8; 32],
}

pub(super) fn token(node: &Node, credentials: &TokenProvider) -> Result<String> {
    let token = node
        .token
        .clone()
        .or_else(|| credentials(&node.token_env))
        .ok_or(Error::Config("node token credential missing"))?;
    if token.len() != 64 || !token.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(Error::Config(
            "node token must be 32 random bytes encoded as hex",
        ));
    }
    Ok(token)
}

pub(super) fn validate(
    config: &ClientConfig,
    credentials: &TokenProvider,
    previous: Option<&ClientState>,
    generation: u64,
) -> Result<Arc<Transports>> {
    let old = previous.filter(|s| {
        s.config.path == config.path
            && s.config.family == config.family
            && s.config.resources == config.resources
    });
    let index: HashMap<_, _> = old
        .into_iter()
        .flat_map(|s| &s.config.nodes)
        .map(|n| (n.name.as_str(), n))
        .collect();
    let mut result = HashMap::with_capacity(config.nodes.len());
    for node in &config.nodes {
        let mut stamp = Sha256::new();
        stamp.update(token(node, credentials)?);
        if let Some(path) = &node.ca_file {
            let ca = passgo_transport::tls::load_ca(path)?;
            passgo_transport::tls::client(Some(&ca), b"h2")?;
            stamp.update(ca);
        }
        let material = stamp.finalize().into();
        let revision = old
            .and_then(|s| s.transports.get(&node.name))
            .filter(|t| t.material == material && index.get(node.name.as_str()) == Some(&node))
            .map_or(generation, |t| t.revision);
        result.insert(node.name.clone(), Transport { revision, material });
    }
    if let Some(old) = old
        && *old.transports == result
    {
        return Ok(old.transports.clone());
    }
    Ok(Arc::new(result))
}
