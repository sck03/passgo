//! Shared client/server policy, scheduling and socket ownership.
pub mod budget;
mod cache;
#[cfg(feature = "client")]
pub mod client;
pub mod config;
mod datagram;
mod diagnostics;
mod dial;
pub mod dns;
pub mod download;
#[cfg(feature = "client")]
mod http_proxy;
mod memory;
pub mod policy;
mod resources;
pub mod route;
#[cfg(test)]
#[path = "../../../tests/support/scratch.rs"]
mod scratch;
#[cfg(feature = "client")]
pub mod selector;
pub mod server;
mod session;
#[cfg(feature = "client")]
pub mod socks;
pub mod subscription;
#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("{0}")]
    Protocol(#[from] passgo_protocol::Error),
    #[error("{0}")]
    Transport(#[from] passgo_transport::Error),
    #[error("{0}")]
    Rules(#[from] passgo_rules::Error),
    #[error("I/O failure: {0}")]
    Io(#[from] std::io::Error),
    #[error("target connection failed")]
    Dial(#[source] std::io::Error),
    #[error("configuration: {0}")]
    Config(&'static str),
    #[error("字段 {key}：{reason}")]
    ConfigField { key: String, reason: &'static str },
    #[error("cancelled")]
    Cancelled,
}
pub type Result<T> = std::result::Result<T, Error>;
