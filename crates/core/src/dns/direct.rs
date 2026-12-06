//! Explicit direct DNS for managed host capture; never recurse through system DNS.
use super::*;
use std::net::{Ipv4Addr, Ipv6Addr};

pub(crate) async fn connect(
    target: &Target,
    config: Option<&DnsConfig>,
) -> Result<tokio::net::TcpStream> {
    let deadline = tokio::time::Instant::now() + crate::dial::OPEN_TIMEOUT;
    if let Some(config) = config.filter(|_| target.host.parse::<IpAddr>().is_err()) {
        // Resolve and dial each family independently. A stalled A query must
        // not prevent a usable AAAA answer from opening the same direct flow.
        let family = |kind| async move {
            let addresses = query(&target.host, kind, config.direct_resolver)
                .await?
                .into_iter()
                .take(16)
                .map(|ip| SocketAddr::new(ip, target.port))
                .collect();
            crate::dial::connect(addresses, deadline, 1, direct_socket).await
        };
        let v4 = family(1);
        let v6 = async {
            tokio::time::sleep(Duration::from_millis(250)).await;
            family(28).await
        };
        tokio::pin!(v4, v6);
        return tokio::select! {
            result = &mut v4 => match result { Ok(socket) => Ok(socket), Err(_) => v6.await },
            result = &mut v6 => match result { Ok(socket) => Ok(socket), Err(_) => v4.await },
        };
    }
    let addresses = tokio::time::timeout_at(deadline, resolve(target, config))
        .await
        .map_err(|_| Reject::Timeout)??;
    crate::dial::connect(addresses, deadline, 2, direct_socket).await
}
async fn direct_socket(address: SocketAddr) -> Result<tokio::net::TcpStream> {
    tokio::time::timeout(Duration::from_secs(3), passgo_socket::tcp(address))
        .await
        .map_err(|_| Reject::Timeout)?
        .map_err(Into::into)
}
pub(crate) async fn resolve(
    target: &Target,
    config: Option<&DnsConfig>,
) -> std::io::Result<Vec<SocketAddr>> {
    if let Ok(ip) = target.host.parse::<IpAddr>() {
        return Ok(vec![SocketAddr::new(ip, target.port)]);
    }
    if config.is_none() && !passgo_socket::managed() {
        return Ok(tokio::net::lookup_host((target.host.as_str(), target.port))
            .await?
            .take(16)
            .collect());
    }
    let config = config.ok_or(std::io::ErrorKind::InvalidInput)?;
    let (v4, v6) = tokio::join!(
        query(&target.host, 1, config.direct_resolver),
        query(&target.host, 28, config.direct_resolver)
    );
    let addresses: Vec<_> = v4
        .into_iter()
        .chain(v6)
        .flatten()
        .take(16)
        .map(|ip| SocketAddr::new(ip, target.port))
        .collect();
    if addresses.is_empty() {
        return Err(std::io::ErrorKind::AddrNotAvailable.into());
    }
    Ok(addresses)
}
async fn query(host: &str, kind: u16, resolver: SocketAddr) -> std::io::Result<Vec<IpAddr>> {
    tokio::time::timeout(Duration::from_secs(3), async {
        let id = rand::random::<u16>().to_be_bytes();
        let mut request = vec![id[0], id[1], 1, 0, 0, 1, 0, 0, 0, 0, 0, 0];
        for label in host.split('.') {
            if label.is_empty() || label.len() > 63 {
                return Err(std::io::ErrorKind::InvalidInput.into());
            }
            request.push(label.len() as u8);
            request.extend_from_slice(label.as_bytes());
        }
        request.push(0);
        request.extend_from_slice(&kind.to_be_bytes());
        request.extend_from_slice(&[0, 1]);
        let socket = passgo_socket::udp(resolver)?;
        socket.connect(resolver).await?;
        socket.send(&request).await?;
        let mut response = vec![0; 4097];
        let n = socket.recv(&mut response).await?;
        if n > 4096 {
            return Err(std::io::ErrorKind::InvalidData.into());
        }
        response.truncate(n);
        if truncated(&response, &request)? {
            // Retry only the DNS query, using the same explicit resolver and
            // enclosing deadline. Business datagrams and OPEN are not replayed.
            let mut tcp = passgo_socket::tcp(resolver).await?;
            tcp.write_u16(request.len() as u16).await?;
            tcp.write_all(&request).await?;
            let size = tcp.read_u16().await? as usize;
            if !(12..=4096).contains(&size) {
                return Err(std::io::ErrorKind::InvalidData.into());
            }
            response.resize(size, 0);
            tcp.read_exact(&mut response).await?;
        }
        parse(&response, &request, kind)
    })
    .await
    .map_err(|_| std::io::ErrorKind::TimedOut)?
}
fn truncated(response: &[u8], request: &[u8]) -> std::io::Result<bool> {
    if response.len() < request.len()
        || response[..2] != request[..2]
        || response[2] & 0xf8 != 0x80
        || response[4..6] != [0, 1]
        || response[12..request.len()] != request[12..]
    {
        return Err(std::io::ErrorKind::InvalidData.into());
    }
    Ok(response[2] & 2 != 0)
}
fn parse(response: &[u8], request: &[u8], kind: u16) -> std::io::Result<Vec<IpAddr>> {
    let invalid = || std::io::Error::from(std::io::ErrorKind::InvalidData);
    if response.len() < request.len()
        || response[..2] != request[..2]
        || response[2] & 0xfa != 0x80
        || response[3] & 0x0f != 0
        || response[4..6] != [0, 1]
        || response[12..request.len()] != request[12..]
    {
        return Err(invalid());
    }
    let count = u16::from_be_bytes([response[6], response[7]]) as usize;
    if count > 64 {
        return Err(invalid());
    }
    let mut at = request.len();
    let mut ips = Vec::new();
    for _ in 0..count {
        skip_name(response, &mut at)?;
        let header = response.get(at..at + 10).ok_or_else(invalid)?;
        let typ = u16::from_be_bytes([header[0], header[1]]);
        let class = u16::from_be_bytes([header[2], header[3]]);
        let len = u16::from_be_bytes([header[8], header[9]]) as usize;
        at += 10;
        let data = response.get(at..at + len).ok_or_else(invalid)?;
        at += len;
        if class == 1 && typ == kind {
            match (typ, data.len()) {
                (1, 4) => ips.push(Ipv4Addr::new(data[0], data[1], data[2], data[3]).into()),
                (28, 16) => ips.push(
                    Ipv6Addr::from(<[u8; 16]>::try_from(data).map_err(|_| invalid())?).into(),
                ),
                _ => return Err(invalid()),
            }
        }
    }
    Ok(ips)
}
fn skip_name(data: &[u8], at: &mut usize) -> std::io::Result<()> {
    for _ in 0..128 {
        let n = *data.get(*at).ok_or(std::io::ErrorKind::InvalidData)? as usize;
        *at += 1;
        if n == 0 {
            return Ok(());
        }
        if n & 0xc0 == 0xc0 {
            let low = *data.get(*at).ok_or(std::io::ErrorKind::InvalidData)? as usize;
            let pointer = ((n & 0x3f) << 8) | low;
            if pointer >= *at - 1 {
                return Err(std::io::ErrorKind::InvalidData.into());
            }
            *at += 1;
            return Ok(());
        }
        if n > 63 || *at + n > data.len() {
            break;
        }
        *at += n;
    }
    Err(std::io::ErrorKind::InvalidData.into())
}
#[cfg(test)]
mod tests {
    use super::*;
    fn answer(request: &[u8], ip: IpAddr) -> Vec<u8> {
        let mut reply = request.to_vec();
        reply[2] = 0x81;
        reply[7] = 1;
        reply.extend_from_slice(&[0xc0, 12]);
        reply.extend_from_slice(&request[request.len() - 4..]);
        reply.extend_from_slice(&[0, 0, 0, 30]);
        match ip {
            IpAddr::V4(ip) => {
                reply.extend_from_slice(&[0, 4]);
                reply.extend_from_slice(&ip.octets());
            }
            IpAddr::V6(ip) => {
                reply.extend_from_slice(&[0, 16]);
                reply.extend_from_slice(&ip.octets());
            }
        }
        reply
    }
    #[tokio::test]
    async fn truncated_udp_uses_same_resolver_tcp_and_bounds_reply_before_allocation() {
        let tcp = TcpListener::bind("127.0.0.1:0").await.expect("tcp DNS");
        let address = tcp.local_addr().expect("address");
        let udp = UdpSocket::bind(address).await.expect("udp DNS");
        let peer = tokio::spawn(async move {
            for invalid in [false, true] {
                let mut bytes = [0; 4096];
                let (n, from) = udp.recv_from(&mut bytes).await.expect("query");
                let original = bytes[..n].to_vec();
                bytes[2] = 0x83;
                udp.send_to(&bytes[..n], from).await.expect("truncated");
                let (mut stream, _) = tcp.accept().await.expect("fallback");
                let n = stream.read_u16().await.expect("size") as usize;
                let mut query = vec![0; n];
                stream.read_exact(&mut query).await.expect("query");
                assert_eq!(query, original);
                if invalid {
                    stream.write_u16(4097).await.expect("oversized");
                } else {
                    let reply = answer(&query, Ipv4Addr::LOCALHOST.into());
                    stream.write_u16(reply.len() as u16).await.expect("size");
                    stream.write_all(&reply).await.expect("reply");
                }
            }
        });
        assert_eq!(
            query("local.test", 1, address).await.expect("TCP answer"),
            vec![IpAddr::V4(Ipv4Addr::LOCALHOST)]
        );
        assert!(query("local.test", 1, address).await.is_err());
        peer.await.expect("peer");
    }
    #[tokio::test]
    async fn stalled_a_query_does_not_delay_reachable_ipv6_target() {
        let target = TcpListener::bind("[::1]:0").await.expect("IPv6 target");
        let dns = UdpSocket::bind("127.0.0.1:0").await.expect("DNS");
        let resolver = dns.local_addr().expect("resolver");
        let peer = tokio::spawn(async move {
            for _ in 0..2 {
                let mut b = [0; 4096];
                let (n, from) = dns.recv_from(&mut b).await.expect("query");
                if b[n - 3] == 28 {
                    dns.send_to(&answer(&b[..n], Ipv6Addr::LOCALHOST.into()), from)
                        .await
                        .expect("AAAA");
                }
            }
            tokio::time::sleep(Duration::from_secs(3)).await;
        });
        let config = DnsConfig {
            listen: "127.0.0.1:0".parse().expect("listen"),
            direct_resolver: resolver,
            proxy_resolver: resolver,
            fake_ip: false,
            cache_capacity: 0,
            fake_ip_store: None,
            real_ip_domains: vec![],
            real_ip_suffixes: vec![],
            rules: vec![],
        };
        let host = Target::new("local.test", target.local_addr().expect("address").port())
            .expect("target");
        let socket = tokio::time::timeout(Duration::from_secs(2), connect(&host, Some(&config)))
            .await
            .expect("A must not block AAAA")
            .expect("connect");
        assert!(socket.peer_addr().expect("peer").is_ipv6());
        let _accepted = target.accept().await.expect("accepted");
        peer.abort();
    }
    #[tokio::test]
    async fn explicit_resolver_dual_stack_and_truncation() {
        let socket = UdpSocket::bind("127.0.0.1:0").await.expect("resolver");
        let address = socket.local_addr().expect("address");
        let peer = tokio::spawn(async move {
            let mut bytes = [0; 4096];
            for _ in 0..2 {
                let (n, source) = socket.recv_from(&mut bytes).await.expect("query");
                let mut reply = bytes[..n].to_vec();
                let kind = u16::from_be_bytes([bytes[n - 4], bytes[n - 3]]);
                reply[2] = 0x81;
                reply[7] = 1;
                reply.extend_from_slice(&[0xc0, 12]);
                reply.extend_from_slice(&kind.to_be_bytes());
                reply.extend_from_slice(&[0, 1, 0, 0, 0, 1]);
                if kind == 1 {
                    reply.extend_from_slice(&[0, 4, 127, 0, 0, 1]);
                } else {
                    reply.extend_from_slice(&[0, 16]);
                    reply.extend_from_slice(&Ipv6Addr::LOCALHOST.octets());
                }
                let request = &bytes[..n];
                assert_eq!(parse(&reply, request, kind).expect("valid").len(), 1);
                reply[2] |= 2;
                assert!(parse(&reply, request, kind).is_err());
                reply[2] &= !2;
                socket.send_to(&reply, source).await.expect("reply");
            }
        });
        assert_eq!(
            query("local.test", 1, address).await.expect("v4"),
            vec![IpAddr::V4(Ipv4Addr::LOCALHOST)]
        );
        assert_eq!(
            query("local.test", 28, address).await.expect("v6"),
            vec![IpAddr::V6(Ipv6Addr::LOCALHOST)]
        );
        peer.await.expect("peer");
    }
}
