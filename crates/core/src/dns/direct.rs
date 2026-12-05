//! Explicit direct DNS for managed host capture; never recurse through system DNS.
use super::*;
use std::net::{Ipv4Addr, Ipv6Addr};

pub(crate) async fn connect(
    target: &Target,
    config: Option<&DnsConfig>,
) -> std::io::Result<tokio::net::TcpStream> {
    let addresses = resolve(target, config).await?;
    let mut error = std::io::Error::from(std::io::ErrorKind::AddrNotAvailable);
    for address in addresses.into_iter().take(16) {
        match tokio::time::timeout(Duration::from_secs(3), passgo_socket::tcp(address)).await {
            Ok(Ok(socket)) => return Ok(socket),
            Ok(Err(e)) => error = e,
            Err(_) => error = std::io::ErrorKind::TimedOut.into(),
        }
    }
    Err(error)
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
        parse(&response, &request, kind)
    })
    .await
    .map_err(|_| std::io::ErrorKind::TimedOut)?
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
