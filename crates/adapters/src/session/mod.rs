pub mod close;
mod mosaic;
pub mod tcp;
#[cfg(test)]
pub(crate) mod test_support;
pub mod udp;
pub use passgo_protocol::session::native_payload;
pub use passgo_runtime::{Link, NATIVE_PACKET, Negotiated, STREAM_PACKET, reason, send_control};
#[cfg(test)]
pub type Options = passgo_protocol::session::Offer;
#[cfg(test)]
pub fn open_frame(
    p: passgo_protocol::Protocol,
    target: &passgo_protocol::Target,
    options: &Options,
    packet: usize,
) -> passgo_protocol::wire::Frame {
    passgo_protocol::session::open_frame(p, target, options, packet)
}
#[cfg(test)]
pub fn negotiate(
    frame: &passgo_protocol::wire::Frame,
    stream: &passgo_transport::Stream,
) -> crate::Result<(passgo_protocol::Target, Negotiated)> {
    let (target, session) = passgo_protocol::session::negotiate(frame, stream.native_limit())?;
    Ok((target, session.into()))
}
