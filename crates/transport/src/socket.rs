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

/// Reserve one address for TCP and UDP without a close/rebind race.
pub fn tcp_udp_listeners(
    addr: SocketAddr,
) -> io::Result<(tokio::net::TcpListener, std::net::UdpSocket, SocketAddr)> {
    paired(addr, tcp_listener)
}

/// Reserve the same explicit address for HTTP/2 and HTTP/3. Only a caller
/// requesting an ephemeral port permits choosing another port on a collision.
pub fn server_listeners(
    addr: SocketAddr,
    tls: std::sync::Arc<rustls::ServerConfig>,
) -> crate::Result<(tokio::net::TcpListener, quinn::Endpoint, SocketAddr)> {
    server_listeners_with_parameters(addr, tls, crate::Parameters::default())
}
pub fn server_listeners_with_parameters(
    addr: SocketAddr,
    tls: std::sync::Arc<rustls::ServerConfig>,
    parameters: crate::Parameters,
) -> crate::Result<(tokio::net::TcpListener, quinn::Endpoint, SocketAddr)> {
    let (tcp, udp, actual) = tcp_udp_listeners(addr)?;
    // Construct QUIC only after both reservations succeed. Passing the bound
    // socket preserves ownership without a close/rebind race or repeated TLS setup.
    let endpoint = crate::h3_transport::endpoint_configured(udp, tls, parameters)?;
    Ok((tcp, endpoint, actual))
}

const MAX_PORT_ATTEMPTS: usize = 17;

trait BoundAddress {
    fn bound_address(&self) -> io::Result<SocketAddr>;
}
impl BoundAddress for tokio::net::TcpListener {
    fn bound_address(&self) -> io::Result<SocketAddr> {
        self.local_addr()
    }
}
impl BoundAddress for std::net::UdpSocket {
    fn bound_address(&self) -> io::Result<SocketAddr> {
        self.local_addr()
    }
}

fn paired<T: BoundAddress>(
    addr: SocketAddr,
    tcp: impl FnMut(SocketAddr) -> io::Result<T>,
) -> io::Result<(T, std::net::UdpSocket, SocketAddr)> {
    paired_with(addr, tcp, udp_socket)
}

fn paired_with<T: BoundAddress, U: BoundAddress>(
    addr: SocketAddr,
    mut tcp: impl FnMut(SocketAddr) -> io::Result<T>,
    mut udp: impl FnMut(SocketAddr) -> io::Result<U>,
) -> io::Result<(T, U, SocketAddr)> {
    // The two allocators have independent exclusions. Alternate after a conflict
    // so a sequential UDP allocator cannot spend every attempt in a TCP-only
    // excluded range. Retain partial reservations; never close and rebind a
    // successful candidate. At most 17 partial reservations exist in total.
    let mut rejected_udp = Vec::new();
    let mut rejected_tcp = Vec::new();
    for attempt in 1..=MAX_PORT_ATTEMPTS {
        if addr.port() == 0 && attempt % 2 == 0 {
            let listener = tcp(addr)?;
            let actual = listener.bound_address()?;
            match udp(actual) {
                Ok(udp) => return Ok((listener, udp, actual)),
                Err(error) if attempt < MAX_PORT_ATTEMPTS && port_conflict(&error) => {
                    rejected_tcp.push(listener);
                    continue;
                }
                Err(error) => return Err(error),
            }
        }
        let udp = udp(addr)?;
        let actual = udp.bound_address()?;
        match tcp(actual) {
            Ok(tcp) => return Ok((tcp, udp, actual)),
            Err(error)
                if addr.port() == 0 && attempt < MAX_PORT_ATTEMPTS && port_conflict(&error) =>
            {
                rejected_udp.push(udp);
            }
            Err(error) => return Err(error),
        }
    }
    unreachable!("last binding attempt returns its error")
}

fn port_conflict(error: &io::Error) -> bool {
    error.kind() == io::ErrorKind::AddrInUse
        // Winsock also reports exclusive/reserved bindings as WSAEACCES.
        || (cfg!(windows) && error.raw_os_error() == Some(10013))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    impl<T: BoundAddress> BoundAddress for Arc<T> {
        fn bound_address(&self) -> io::Result<SocketAddr> {
            (**self).bound_address()
        }
    }

    impl BoundAddress for () {
        fn bound_address(&self) -> io::Result<SocketAddr> {
            unreachable!("error injection never yields a listener")
        }
    }

    impl BoundAddress
        for (
            tokio::net::TcpListener,
            tokio::net::TcpListener,
            std::net::UdpSocket,
        )
    {
        fn bound_address(&self) -> io::Result<SocketAddr> {
            self.0.local_addr()
        }
    }

    #[tokio::test]
    async fn paired_ephemeral_retry_releases_udp_and_preserves_tcp_owner() {
        for bind in ["127.0.0.1:0", "[::1]:0"] {
            let bind = bind.parse().expect("address");
            let (occupied, udp, first) = tcp_udp_listeners(bind).expect("foreign TCP/UDP pair");
            let udp = Arc::new(udp);
            let reservation = Arc::downgrade(&udp);
            let mut first_udp = Some(udp);
            let mut attempts = 0;
            let (tcp, udp, actual) = paired_with(
                bind,
                |address| {
                    attempts += 1;
                    tcp_listener(address)
                },
                |address| match first_udp.take() {
                    Some(udp) => Ok(udp),
                    None => udp_socket(address).map(Arc::new),
                },
            )
            .expect("choose another TCP/UDP port");
            assert!(attempts > 1);
            assert_ne!(first, actual);
            assert_eq!(udp.local_addr().expect("UDP address"), actual);
            assert_eq!(tcp.local_addr().expect("TCP address"), actual);
            assert!(
                reservation.upgrade().is_none(),
                "failed UDP reservation released"
            );
            assert!(
                tcp_listener(first).is_err(),
                "other TCP owner remains bound"
            );
            let _client = tokio::net::TcpStream::connect(first)
                .await
                .expect("original TCP owner");
            occupied
                .accept()
                .await
                .expect("original owner still accepts");
        }
    }

    #[tokio::test]
    #[cfg(windows)]
    async fn winsock_excluded_tcp_port_changes_allocator_only_for_an_ephemeral_pair() {
        let mut attempts = Vec::new();
        let (tcp, udp, actual) = paired("127.0.0.1:0".parse().expect("loopback"), |addr| {
            attempts.push(addr);
            if attempts.len() == 1 {
                return Err(io::Error::from_raw_os_error(10013));
            }
            tcp_listener(addr)
        })
        .expect("select a port outside the TCP exclusion");
        assert_ne!(attempts[0].port(), 0);
        assert_eq!(attempts[1].port(), 0, "let TCP allocate the next candidate");
        assert_ne!(attempts[0], actual);
        assert_eq!(tcp.local_addr().expect("TCP"), actual);
        assert_eq!(udp.local_addr().expect("UDP"), actual);
        drop(udp);
        let mut calls = 0;
        let error = paired::<()>(actual, |_| {
            calls += 1;
            Err(io::Error::from_raw_os_error(10013))
        })
        .expect_err("fixed port never changes");
        assert_eq!(error.raw_os_error(), Some(10013));
        assert_eq!(calls, 1);
    }

    #[tokio::test]
    async fn paired_retry_is_bounded_and_keeps_fixed_ports_and_errors() {
        let mut codes: Vec<io::Error> = vec![io::ErrorKind::AddrInUse.into()];
        #[cfg(windows)]
        codes.push(io::Error::from_raw_os_error(10013));
        for error in codes.drain(..) {
            let mut candidates = Vec::new();
            let mut occupied_udp = Vec::new();
            let mut tcp_owners = Vec::new();
            let mut udp_owners = Vec::new();
            let result = paired_with(
                "127.0.0.1:0".parse().expect("address"),
                |actual| {
                    if actual.port() == 0 {
                        let (tcp, udp, actual) = tcp_udp_listeners(actual)?;
                        assert!(!candidates.contains(&actual));
                        candidates.push(actual);
                        occupied_udp.push(udp);
                        let tcp = Arc::new(tcp);
                        tcp_owners.push(Arc::downgrade(&tcp));
                        return Ok(tcp);
                    }
                    assert!(
                        !candidates.contains(&actual),
                        "do not repeat failed candidates"
                    );
                    candidates.push(actual);
                    assert!(udp_socket(actual).is_err(), "candidate is reserved");
                    Err(match error.raw_os_error() {
                        Some(code) => io::Error::from_raw_os_error(code),
                        None => error.kind().into(),
                    })
                },
                |address| {
                    let udp = Arc::new(udp_socket(address)?);
                    udp_owners.push(Arc::downgrade(&udp));
                    Ok(udp)
                },
            );
            assert_eq!(result.expect_err("bounded retry").kind(), error.kind());
            assert_eq!(candidates.len(), MAX_PORT_ATTEMPTS);
            assert_eq!(occupied_udp.len(), MAX_PORT_ATTEMPTS / 2);
            assert_eq!(tcp_owners.len(), MAX_PORT_ATTEMPTS / 2);
            assert_eq!(udp_owners.len(), MAX_PORT_ATTEMPTS.div_ceil(2));
            // Observe the actual owned handles. UDP-only candidates need not be
            // TCP-free, and rebinding a released port races unrelated listeners.
            assert!(tcp_owners.iter().all(|owner| owner.upgrade().is_none()));
            assert!(udp_owners.iter().all(|owner| owner.upgrade().is_none()));
            assert!(
                occupied_udp
                    .iter()
                    .all(|udp| { udp_socket(udp.local_addr().expect("other UDP owner")).is_err() })
            );
        }
        let (tcp, udp, fixed) = paired("127.0.0.1:0".parse().expect("address"), tcp_listener)
            .expect("reserve fixed address");
        drop((tcp, udp));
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
                Err(kind.into())
            });
            assert_eq!(result.expect_err("terminal error").kind(), kind);
            assert_eq!(attempts, 1);
        }
    }

    #[tokio::test]
    async fn fixed_port_failure_preserves_owner_and_releases_partial_reservation() {
        let addr = "127.0.0.1:0".parse().expect("address");
        let (tcp, udp, actual) = paired(addr, tcp_listener).expect("reserve pair");
        let mut called = false;
        assert!(
            paired(actual, |_| {
                called = true;
                Ok(())
            })
            .is_err()
        );
        assert!(
            !called,
            "failed UDP binding must not initialize TCP or QUIC"
        );
        drop(udp);
        assert!(paired(actual, tcp_listener).is_err());
        let _released = udp_socket(actual).expect("failed TCP binding releases UDP");
        let _client = tokio::net::TcpStream::connect(actual)
            .await
            .expect("owner survives");
        tcp.accept().await.expect("original listener accepts");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn paired_listener_churn_keeps_tcp_udp_and_families_independent() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        tokio::time::timeout(std::time::Duration::from_secs(15), async {
            let mut tasks = tokio::task::JoinSet::new();
            for bind in ["127.0.0.1:0", "[::1]:0"] {
                for worker in 0..4u8 {
                    tasks.spawn(async move {
                        for sequence in 0..16u8 {
                            let (listener, udp, actual) =
                                paired(bind.parse().expect("address"), tcp_listener)
                                    .expect("paired listener");
                            let udp = tokio::net::UdpSocket::from_std(udp).expect("async UDP");
                            let peer = tokio::net::UdpSocket::bind(bind).await.expect("UDP peer");
                            let mut client = tokio::net::TcpStream::connect(actual)
                                .await
                                .expect("TCP peer");
                            let (mut server, _) = listener.accept().await.expect("accept");
                            let payload = [worker, sequence, u8::from(actual.is_ipv6()), 0xa5];
                            let mut bytes = [0; 4];
                            client.write_all(&payload).await.expect("TCP upload");
                            server.read_exact(&mut bytes).await.expect("TCP receive");
                            assert_eq!(bytes, payload);
                            server.write_all(&bytes).await.expect("TCP reply");
                            client.read_exact(&mut bytes).await.expect("TCP download");
                            assert_eq!(bytes, payload);
                            client.shutdown().await.expect("client half close");
                            assert_eq!(server.read(&mut bytes).await.expect("client FIN"), 0);
                            server.shutdown().await.expect("server half close");
                            assert_eq!(client.read(&mut bytes).await.expect("server FIN"), 0);
                            peer.send_to(&payload, actual).await.expect("UDP upload");
                            let (length, from) =
                                udp.recv_from(&mut bytes).await.expect("UDP receive");
                            assert_eq!(length, payload.len());
                            assert_eq!(bytes, payload);
                            assert_eq!(from, peer.local_addr().expect("peer address"));
                            udp.send_to(&bytes, from).await.expect("UDP reply");
                            let (length, from) =
                                peer.recv_from(&mut bytes).await.expect("UDP download");
                            assert_eq!((length, from), (payload.len(), actual));
                            assert_eq!(bytes, payload);
                        }
                    });
                }
            }
            while let Some(result) = tasks.join_next().await {
                result.expect("listener worker");
            }
        })
        .await
        .expect("bounded listener churn");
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
        let ((v4, v6, udp6), udp4, addr) =
            paired("0.0.0.0:0".parse().expect("address"), |actual| {
                let v4 = tcp_listener(actual)?;
                let actual = v4.local_addr()?;
                let v6 = tcp_listener(SocketAddr::from(([0u16; 8], actual.port())))?;
                let udp6 = udp_socket(v6.local_addr()?)?;
                Ok((v4, v6, udp6))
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
