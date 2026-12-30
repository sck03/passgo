//! Protocol lease and binding drivers consume authorized kernel I/O.
mod flows;
mod weave;
use crate::Result;
use crate::session::{self, Link};
pub use flows::{ForwardFailure, Socket, run};
use passgo_protocol::{Protocol, wire::Frame};
use passgo_transport::Stream;
pub enum LeaseCommand {
    Attach { stream: Stream, frame: Frame },
    Status { stream: Stream },
    Bind { stream: Stream, frame: Frame },
}
