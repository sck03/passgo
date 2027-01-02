use std::{
    net::SocketAddr,
    pin::Pin,
    task::{Context, Poll},
};

use etherparse::PacketBuilder;
use futures::{Sink, Stream};
use smoltcp::wire::UdpPacket;
use crate::packet_queue::{Receiver, Sender, Writer};
use tracing::{error, trace};

use crate::packet::{AnyIpPktFrame, IpPacket};

pub type UdpMsg = (
    Vec<u8>,    /* payload */
    SocketAddr, /* local */
    SocketAddr, /* remote */
);

pub struct UdpSocket {
    udp_rx: Receiver,
    stack_tx: Writer,
}

impl UdpSocket {
    pub(super) fn new(udp_rx: Receiver, stack_tx: Sender) -> Self {
        Self {
            udp_rx,
            stack_tx: Writer::new(stack_tx),
        }
    }

    pub fn split(self) -> (ReadHalf, WriteHalf) {
        (
            ReadHalf {
                udp_rx: self.udp_rx,
            },
            WriteHalf {
                stack_tx: self.stack_tx,
                pending: None,
            },
        )
    }
}

pub struct ReadHalf {
    udp_rx: Receiver,
}

pub struct WriteHalf {
    stack_tx: Writer,
    pending: Option<AnyIpPktFrame>,
}

impl Stream for ReadHalf {
    type Item = UdpMsg;

    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context) -> Poll<Option<Self::Item>> {
        self.udp_rx.poll_recv(cx).map(|item| {
            item.and_then(|frame| {
                let packet = match IpPacket::new_checked(frame.as_slice()) {
                    Ok(p) => p,
                    Err(err) => {
                        error!("invalid IP packet: {}", err);
                        return None;
                    }
                };

                let src_ip = packet.src_addr();
                let dst_ip = packet.dst_addr();
                let payload = packet.payload();

                let packet = match UdpPacket::new_checked(payload) {
                    Ok(p) => p,
                    Err(err) => {
                        error!("invalid err: {err}, src_ip: {src_ip}, dst_ip: {dst_ip}, payload: {payload:?}");
                        return None;
                    }
                };
                let src_port = packet.src_port();
                let dst_port = packet.dst_port();

                let src_addr = SocketAddr::new(src_ip, src_port);
                let dst_addr = SocketAddr::new(dst_ip, dst_port);

                trace!("created UDP socket for {} <-> {}", src_addr, dst_addr);

                Some((packet.payload().to_vec(), src_addr, dst_addr))
            })
        })
    }
}

impl Sink<UdpMsg> for WriteHalf {
    type Error = std::io::Error;

    fn poll_ready(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Result<(), Self::Error>> {
        self.poll_flush(cx)
    }

    fn start_send(mut self: Pin<&mut Self>, item: UdpMsg) -> Result<(), Self::Error> {
        use std::io::{Error, ErrorKind::InvalidData};
        let (data, src_addr, dst_addr) = item;

        let builder = match (src_addr, dst_addr) {
            (SocketAddr::V4(src), SocketAddr::V4(dst)) => {
                PacketBuilder::ipv4(src.ip().octets(), dst.ip().octets(), 20)
                    .udp(src_addr.port(), dst_addr.port())
            }
            (SocketAddr::V6(src), SocketAddr::V6(dst)) => {
                PacketBuilder::ipv6(src.ip().octets(), dst.ip().octets(), 20)
                    .udp(src_addr.port(), dst_addr.port())
            }
            _ => {
                return Err(Error::new(InvalidData, "src or destination type unmatch"));
            }
        };

        let mut ip_packet_writer = Vec::with_capacity(builder.size(data.len()));
        builder
            .write(&mut ip_packet_writer, &data)
            .map_err(|err| Error::other(format!("PacketBuilder::write: {err}")))?;

        self.pending = Some(ip_packet_writer);
        Ok(())
    }

    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Result<(), Self::Error>> {
        let this = self.get_mut();
        this.stack_tx.poll_send(cx, &mut this.pending)
    }

    fn poll_close(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Result<(), Self::Error>> {
        self.poll_flush(cx)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures::SinkExt;

    #[tokio::test]
    async fn empty_datagrams_are_packets_for_both_address_families() {
        for (source, destination, length) in [
            ("192.0.2.1:1234", "192.0.2.2:4321", 28),
            ("[2001:db8::1]:1234", "[2001:db8::2]:4321", 48),
        ] {
            let source = source.parse().expect("source");
            let destination = destination.parse().expect("destination");
            let (_, input) = crate::packet_queue::channel(1, None);
            let (output, mut packets) = crate::packet_queue::channel(1, None);
            let (_, mut writer) = UdpSocket::new(input, output).split();
            // Repeated sends exceed the initial channel capacity without dropping
            // empty payloads or retaining a consumed reservation.
            for _ in 0..3 {
                writer
                    .send((Vec::new(), source, destination))
                    .await
                    .expect("send");
                let packet = packets.try_recv().expect("one datagram");
                assert_eq!(packet.len(), length);
                let ip = IpPacket::new_checked(&packet).expect("IP header");
                assert_eq!(
                    (ip.src_addr(), ip.dst_addr()),
                    (source.ip(), destination.ip())
                );
                let udp = UdpPacket::new_checked(ip.payload()).expect("UDP header");
                assert_eq!(
                    (udp.src_port(), udp.dst_port()),
                    (source.port(), destination.port())
                );
                assert_eq!(udp.len(), 8);
                assert!(udp.payload().is_empty());
            }
            assert!(packets.try_recv().is_err());
        }
    }
}
