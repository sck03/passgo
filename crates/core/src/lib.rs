//! Shared client/server policy, scheduling and socket ownership.
pub mod budget;
mod cache;
#[cfg(feature = "client")]
pub mod client;
pub mod config;
#[cfg(any(feature = "client", test))]
mod datagram;
mod diagnostics;
mod dial;
pub mod dns;
pub mod download;
#[cfg(feature = "client")]
mod http_proxy;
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
pub use passgo_runtime::{Error, Result};
