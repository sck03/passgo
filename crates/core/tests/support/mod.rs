#![allow(dead_code)] // Each integration binary uses a different subset of the shared fixture.
use passgo_core::{
    client::Client,
    config::{ClientConfig, ServerConfig},
    server::{RunningServer, Server},
};
use passgo_protocol::Protocol;
use passgo_transport::Carrier;
use sha2::{Digest, Sha256};
use std::{path::PathBuf, sync::Arc};

/// TCP and UDP have separate ephemeral exclusions (notably on Windows CI).
/// Hold rejected UDP reservations so each bounded attempt selects a new port.
pub async fn tcp_udp_pair() -> (tokio::net::TcpListener, tokio::net::UdpSocket) {
    let mut rejected = Vec::new();
    for attempt in 0..17 {
        let udp = tokio::net::UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let address = udp.local_addr().unwrap();
        match tokio::net::TcpListener::bind(address).await {
            Ok(tcp) => return (tcp, udp),
            Err(error)
                if attempt < 16
                    && (error.kind() == std::io::ErrorKind::AddrInUse
                        || cfg!(windows) && error.raw_os_error() == Some(10013)) =>
            {
                rejected.push(udp)
            }
            Err(error) => panic!("reserve loopback TCP/UDP fixture: {error}"),
        }
    }
    unreachable!("last attempt reports the bind error")
}

pub struct Fixture {
    pub server: RunningServer,
    pub server_config: ServerConfig,
    pub ca: PathBuf,
    pub token: String,
}
impl Fixture {
    pub async fn new(ipv6: bool) -> Self {
        // Fixtures, certificates and logs are project-local even under parallel cargo test runs.
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../.local/tests")
            .join(format!("{:032x}", rand::random::<u128>()));
        std::fs::create_dir_all(&root).unwrap();
        let cert = rcgen::generate_simple_self_signed(vec!["localhost".into()]).unwrap();
        let ca = root.join("server.pem");
        let key = root.join("server-key.pem");
        std::fs::write(&ca, cert.cert.pem()).unwrap();
        std::fs::write(&key, cert.signing_key.serialize_pem()).unwrap();
        let raw = rand::random::<[u8; 32]>();
        let token = hex::encode(raw);
        let mut config: ServerConfig = toml::from_str(&format!(
            r#"
listen = ["{}"]
certificate = "placeholder"
private_key = "placeholder"
upload_bytes_per_second = 100000000
[[devices]]
id = "integration"
token_sha256 = "{}"
[egress]
allow_private = ["127.0.0.0/8", "::1/128"]
"#,
            if ipv6 { "[::1]:0" } else { "127.0.0.1:0" },
            hex::encode(Sha256::digest(raw))
        ))
        .unwrap();
        config.certificate = ca.clone();
        config.private_key = key;
        Self {
            server_config: config.clone(),
            server: Server::start(config).await.unwrap(),
            ca,
            token,
        }
    }
    pub fn config(&self, protocol: Protocol, carrier: Carrier) -> ClientConfig {
        let a = self.server.addresses[0];
        let mut c: ClientConfig = toml::from_str(&format!(
            r#"
listen = ["127.0.0.1:0"]
upload_bytes_per_second = 100000000
node_strategy = "manual"
protocol_strategy = "manual"
[routing]
profile = "proxy-all"
[[nodes]]
name = "loopback"
host = "{}"
port = {}
server_name = "localhost"
token_env = "TEST_TOKEN"
"#,
            a.ip(),
            a.port()
        ))
        .unwrap();
        c.nodes[0].ca_file = Some(self.ca.clone());
        c.protocols = vec![protocol];
        c.carriers = vec![carrier];
        c
    }
    pub fn client(&self, protocol: Protocol, carrier: Carrier) -> Arc<Client> {
        let token = self.token.clone();
        Client::with_credentials(
            self.config(protocol, carrier),
            Arc::new(move |_| Some(token.clone())),
        )
        .unwrap()
    }
}
