//! Runtime protocol adapters, independent of routing, DNS, configuration files and UI.
pub mod server;
pub mod session;
pub use passgo_runtime::datagram;
pub use passgo_runtime::{Error, Result, budget, memory, resources};
