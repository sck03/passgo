//! Bind each configured address family explicitly, independent of OS dual-stack defaults.
use socket2::{Domain, Protocol, Socket, Type};
use std::{io, net::SocketAddr};

fn bound(addr: SocketAddr, kind: Type, protocol: Protocol) -> io::Result<Socket> {
    let socket = Socket::new(Domain::for_address(addr), kind, Some(protocol))?;
    if addr.is_ipv6() {
        socket.set_only_v6(true)?;
    }
    socket.set_nonblocking(true)?;
    socket.bind(&addr.into())?;
    Ok(socket)
}

pub fn tcp_listener(addr: SocketAddr) -> io::Result<tokio::net::TcpListener> {
    let socket = bound(addr, Type::STREAM, Protocol::TCP)?;
    socket.listen(128)?;
    tokio::net::TcpListener::from_std(socket.into())
}

pub(crate) fn udp_socket(addr: SocketAddr) -> io::Result<std::net::UdpSocket> {
    Ok(bound(addr, Type::DGRAM, Protocol::UDP)?.into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn wildcard_families_share_port_without_overlapping() {
        let v4 = tcp_listener("0.0.0.0:0".parse().expect("address")).expect("IPv4 TCP");
        let port = v4.local_addr().expect("local address").port();
        let v6 = tcp_listener(SocketAddr::from(([0u16; 8], port))).expect("IPv6 TCP");
        let udp4 = udp_socket(v4.local_addr().expect("address")).expect("IPv4 UDP");
        let udp6 = udp_socket(v6.local_addr().expect("address")).expect("IPv6 UDP");
        let _client4 = tokio::net::TcpStream::connect((std::net::Ipv4Addr::LOCALHOST, port))
            .await
            .expect("IPv4 connect");
        let _client6 = tokio::net::TcpStream::connect((std::net::Ipv6Addr::LOCALHOST, port))
            .await
            .expect("IPv6 connect");
        assert!(v4.accept().await.expect("IPv4 accept").1.is_ipv4());
        assert!(v6.accept().await.expect("IPv6 accept").1.is_ipv6());
        assert_eq!(udp4.local_addr().expect("address").port(), port);
        assert_eq!(udp6.local_addr().expect("address").port(), port);
    }
}
