//! Runtime-independent codecs and bounded protocol state machines.
pub const WIRE_VERSION: u64 = 2;
pub mod anchor;
pub mod folio;
pub mod mosaic;
mod operation;
pub use operation::{Category, Operation};
pub mod quota;
pub mod registry;
pub mod session;
mod types;
pub mod weave;
pub mod window;
pub mod wire;
pub use types::*;
