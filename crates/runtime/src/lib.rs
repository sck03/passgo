//! Shared kernel services. A core constructs one budget and resource owner.
pub mod budget;
pub mod config;
pub mod datagram;
mod error;
pub mod io;
pub mod memory;
pub mod resources;
mod types;
pub use error::{Error, Result};
pub use passgo_protocol::session::{NATIVE_PACKET, STREAM_PACKET};
pub use types::{Link, Negotiated, reason, send_control};
