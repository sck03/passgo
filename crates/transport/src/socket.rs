//! Bind each configured address family explicitly, independent of OS dual-stack defaults.
use socket2::{Domain, Protocol, Socket, Type};
use std::{io, net::SocketAddr};

fn bound(addr: SocketAddr, kind: Type, protocol: Protocol) -> io::Result<Socket> {
    let socket = Socket::new(Domain::for_address(addr), kind, Some(protocol))?;
    // Permit a stopped listener to restart while accepted connections are in
    // TIME_WAIT. Never enable SO_REUSEPORT or Windows' nonexclusive reuse.
    #[cfg(unix)]
    if kind == Type::STREAM {
        socket.set_reuse_address(true)?;
    }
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

/// Reserve the same explicit address for HTTP/2 and HTTP/3. Only a caller
/// requesting an ephemeral port permits choosing another port on a collision.
pub fn server_listeners(
    addr: SocketAddr,
    tls: std::sync::Arc<rustls::ServerConfig>,
) -> crate::Result<(tokio::net::TcpListener, quinn::Endpoint, SocketAddr)> {
    paired(addr, |actual| crate::h3_endpoint(actual, tls.clone()))
}

fn paired<T>(
    addr: SocketAddr,
    mut udp: impl FnMut(SocketAddr) -> crate::Result<T>,
) -> crate::Result<(tokio::net::TcpListener, T, SocketAddr)> {
    for attempt in 0..=16 {
        let tcp = tcp_listener(addr)?;
        let actual = tcp.local_addr()?;
        match udp(actual) {
            Ok(udp) => return Ok((tcp, udp, actual)),
            Err(crate::Error::Io(error))
                if addr.port() == 0 && attempt < 16 && port_conflict(&error) => {}
            Err(error) => return Err(error),
        }
        // Drop this reservation before requesting another ephemeral TCP port.
    }
    unreachable!("last binding attempt returns its error")
}

fn port_conflict(error: &io::Error) -> bool {
    error.kind() == io::ErrorKind::AddrInUse
        // Windows can reject a UDP port with WSAEACCES even though TCP selected
        // it successfully (exclusive/reserved UDP bindings have a separate map).
        || (cfg!(windows) && error.raw_os_error() == Some(10013))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn paired_ephemeral_retry_releases_tcp_and_preserves_udp_owner() {
        let addr = "127.0.0.1:0".parse().expect("address");
        let mut occupied = None;
        let mut first = None;
        let mut attempts = 0;
        let (tcp, udp, actual) = paired(addr, |actual| {
            attempts += 1;
            if attempts == 1 {
                first = Some(actual);
                occupied = Some(udp_socket(actual)?);
                return udp_socket(actual).map_err(crate::Error::from);
            }
            udp_socket(actual).map_err(crate::Error::from)
        })
        .expect("choose another TCP/UDP port");
        assert!(attempts > 1);
        assert_ne!(first, Some(actual));
        assert_eq!(udp.local_addr().expect("UDP address"), actual);
        assert_eq!(tcp.local_addr().expect("TCP address"), actual);
        let first = first.expect("first attempt");
        let _released = tcp_listener(first).expect("failed attempt released TCP");
        assert!(udp_socket(first).is_err(), "other UDP owner remains bound");
        drop(occupied);
    }

    #[tokio::test]
    async fn paired_retry_is_bounded_and_keeps_fixed_ports_and_errors() {
        let mut codes: Vec<io::Error> = vec![io::ErrorKind::AddrInUse.into()];
        #[cfg(windows)]
        codes.push(io::Error::from_raw_os_error(10013));
        for error in codes.drain(..) {
            let mut attempts = 0;
            let result = paired::<()>("127.0.0.1:0".parse().expect("address"), |_| {
                attempts += 1;
                Err(crate::Error::Io(match error.raw_os_error() {
                    Some(code) => io::Error::from_raw_os_error(code),
                    None => error.kind().into(),
                }))
            });
            assert!(matches!(result, Err(crate::Error::Io(_))));
            assert_eq!(attempts, 17);
        }
        let reserved =
            tcp_listener("127.0.0.1:0".parse().expect("address")).expect("reserve fixed address");
        let fixed = reserved.local_addr().expect("address");
        drop(reserved);
        for (addr, kind) in [
            (fixed, io::ErrorKind::AddrInUse),
            (fixed, io::ErrorKind::PermissionDenied),
            (
                "127.0.0.1:0".parse().expect("address"),
                io::ErrorKind::PermissionDenied,
            ),
        ] {
            let mut attempts = 0;
            let result = paired::<()>(addr, |_| {
                attempts += 1;
                Err(crate::Error::Io(kind.into()))
            });
            assert!(matches!(result, Err(crate::Error::Io(error)) if error.kind() == kind));
            assert_eq!(attempts, 1);
        }
    }

    #[tokio::test]
    async fn tcp_listener_is_exclusive_and_restarts_after_active_close() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tcp_listener("127.0.0.1:0".parse().expect("address")).expect("listener");
        let addr = listener.local_addr().expect("address");
        assert!(
            tcp_listener(addr).is_err(),
            "live listener must remain exclusive"
        );
        let mut client = tokio::net::TcpStream::connect(addr).await.expect("connect");
        let (mut server, _) = listener.accept().await.expect("accept");
        server.shutdown().await.expect("active close");
        let mut byte = [0];
        assert_eq!(client.read(&mut byte).await.expect("EOF"), 0);
        client.shutdown().await.expect("peer close");
        assert_eq!(server.read(&mut byte).await.expect("EOF"), 0);
        drop(server);
        drop(client);
        drop(listener);
        let restarted = tcp_listener(addr).expect("restart with TIME_WAIT connections");
        assert!(
            tcp_listener(addr).is_err(),
            "restarted listener must remain exclusive"
        );
        drop(restarted);
    }

    #[tokio::test]
    async fn wildcard_families_share_port_without_overlapping() {
        let (v4, (v6, udp4, udp6), addr) =
            paired("0.0.0.0:0".parse().expect("address"), |actual| {
                let v6 = tcp_listener(SocketAddr::from(([0u16; 8], actual.port())))?;
                let udp4 = udp_socket(actual)?;
                let udp6 = udp_socket(v6.local_addr()?)?;
                Ok((v6, udp4, udp6))
            })
            .expect("paired IPv4/IPv6 listeners");
        let port = addr.port();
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
