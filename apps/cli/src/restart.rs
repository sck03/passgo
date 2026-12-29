//! Pre-bind the whole replacement while the old instance still serves. Equal
//! endpoints share their sockets across the handoff, never two accept loops.
use passgo_control::Command;
use passgo_core::client::Client;
use std::{net::SocketAddr, path::PathBuf, sync::Arc};
use tokio::net::{TcpListener, UdpSocket};

#[derive(Clone)]
pub struct Dns {
    address: SocketAddr,
    pub udp: Arc<UdpSocket>,
    pub tcp: Arc<TcpListener>,
}

#[derive(Default)]
pub struct Listeners {
    pub ingress: Vec<(SocketAddr, Arc<TcpListener>)>,
    pub dns: Option<Dns>,
}

impl Listeners {
    pub async fn prepare(&self, client: &Client) -> std::io::Result<Self> {
        let config = client.config();
        let mut ingress = Vec::with_capacity(config.listen.len());
        for addr in config.listen {
            let socket = match self
                .ingress
                .iter()
                .find(|(key, _)| *key == addr && addr.port() != 0)
            {
                Some((_, socket)) => socket.clone(),
                None => Arc::new(TcpListener::bind(addr).await?),
            };
            ingress.push((addr, socket));
        }
        let dns = if let Some(config) = config.dns {
            let address = config.listen;
            if let Some(previous) = self
                .dns
                .as_ref()
                .filter(|d| d.address == address && address.port() != 0)
            {
                Some(previous.clone())
            } else {
                let (udp, tcp) = passgo_core::dns::bind_listeners(address)?;
                Some(Dns {
                    address,
                    udp: Arc::new(udp),
                    tcp: Arc::new(tcp),
                })
            }
        } else {
            None
        };
        Ok(Self { ingress, dns })
    }
}

pub struct Replacement {
    pub path: PathBuf,
    pub client: Arc<Client>,
    pub listeners: Listeners,
}

/// No listener or lifecycle change is allowed until all fallible preparation
/// has completed. Failed binds drop only the newly reserved sockets.
pub async fn prepare(
    current: &Arc<Client>,
    listeners: &Listeners,
    command: Command,
) -> Result<Replacement, String> {
    let Command::RestartFile {
        expected_instance,
        expected_generation,
        path,
        active_revision,
        source_revision,
    } = command
    else {
        return Err("REQUEST".into());
    };
    let state = current.snapshot();
    if state.instance != expected_instance {
        return Err("INSTANCE_CONFLICT".into());
    }
    if state.generation != expected_generation {
        return Err("CONFLICT".into());
    }
    if state.active_revision != active_revision {
        return Err("ACTIVE_REVISION_CONFLICT".into());
    }
    let old = current.config();
    if passgo_socket::managed() || old.tun.is_some() {
        return Err("RESTART_VIA_NETWORK_OWNER".into());
    }
    let previous = current.clone();
    let (path, client) = tokio::task::spawn_blocking(move || {
        let path = PathBuf::from(path)
            .canonicalize()
            .map_err(|_| "INVALID_CONFIG_FILE")?;
        let next = previous
            .replacement_from_file(&path)
            .map_err(|_| "INVALID_OR_OWNED_CONFIG")?;
        if next.snapshot().active_revision != source_revision {
            return Err("SOURCE_REVISION_CONFLICT");
        }
        let config = next.config();
        if config.tun.is_some() {
            return Err("RESTART_VIA_NETWORK_OWNER");
        }
        if config.control != old.control {
            return Err("CONTROL_ENDPOINT_RESTART_UNSUPPORTED");
        }
        Ok((path, next))
    })
    .await
    .map_err(|_| "RESTART_FAILED")??;
    let listeners = listeners
        .prepare(&client)
        .await
        .map_err(|_| "LISTENER_BIND_FAILED")?;
    let candidate = client.clone();
    if !matches!(
        tokio::task::spawn_blocking(move || candidate.configuration_changed()).await,
        Ok(Ok(false))
    ) {
        return Err("SOURCE_REVISION_CONFLICT".into());
    }
    let stopped = current
        .command(Command::Stop {
            expected_instance,
            expected_generation,
        })
        .await;
    if let Some(error) = stopped.error {
        return Err(error);
    }
    Ok(Replacement {
        path,
        client,
        listeners,
    })
}
