use crate::{
    Error, Result,
    client::{Client, FlowOptions},
};
use bytes::Bytes;
use passgo_protocol::{Error as Reject, Target};
use std::{
    net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr},
    sync::Arc,
    time::Duration,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream, UdpSocket},
    sync::OwnedSemaphorePermit,
};
use tokio_util::sync::CancellationToken;
pub async fn serve(
    listener: impl Into<Arc<TcpListener>>,
    client: Arc<Client>,
    cancel: CancellationToken,
) -> Result<()> {
    let listener = listener.into();
    let mut tasks = tokio::task::JoinSet::new();
    loop {
        tokio::select! {
            _ = cancel.cancelled() => break,
            Some(_) = tasks.join_next(), if !tasks.is_empty() => {},
            accepted = listener.accept() => {
                let (socket, peer) = accepted?;
                if !peer.ip().is_loopback() { continue }
                let Some(permit) = client.try_admit_ingress() else { continue };
                let client = client.clone();
                let cancel = cancel.clone();
                tasks.spawn(async move {
                    tokio::select! {
                        _ = cancel.cancelled() => {},
                        _ = handle(socket, client, permit) => {},
                    }
                });
            }
        }
    }
    tasks.abort_all();
    while tasks.join_next().await.is_some() {}
    Ok(())
}
async fn handshake(socket: &mut TcpStream) -> Result<(u8, Target)> {
    let version = socket.read_u8().await?;
    let count = socket.read_u8().await?;
    if version != 5 || count == 0 {
        return Err(Reject::Protocol.into());
    }
    let mut methods = vec![0; count as usize];
    socket.read_exact(&mut methods).await?;
    if !methods.contains(&0) {
        socket.write_all(&[5, 255]).await?;
        return Err(Reject::Auth.into());
    }
    socket.write_all(&[5, 0]).await?;
    let version = socket.read_u8().await?;
    let command = socket.read_u8().await?;
    let reserved = socket.read_u8().await?;
    if version != 5 || reserved != 0 {
        return Err(Reject::Protocol.into());
    }
    let atyp = socket.read_u8().await?;
    let host = match atyp {
        1 => {
            let mut b = [0; 4];
            socket.read_exact(&mut b).await?;
            Ipv4Addr::from(b).to_string()
        }
        4 => {
            let mut b = [0; 16];
            socket.read_exact(&mut b).await?;
            Ipv6Addr::from(b).to_string()
        }
        3 => {
            let size = socket.read_u8().await?;
            let mut b = vec![0; size as usize];
            socket.read_exact(&mut b).await?;
            String::from_utf8(b).map_err(|_| Reject::Protocol)?
        }
        _ => return Err(Reject::Protocol.into()),
    };
    let port = socket.read_u16().await?;
    let target = if command == 3 && port == 0 {
        Target { host, port }
    } else {
        Target::new(host, port)?
    };
    Ok((command, target))
}
async fn reply(socket: &mut TcpStream, code: u8, addr: SocketAddr) -> Result<()> {
    let mut b = vec![5, code, 0];
    encode_address(
        &Target {
            host: addr.ip().to_string(),
            port: addr.port(),
        },
        &mut b,
    )?;
    socket.write_all(&b).await?;
    Ok(())
}
async fn handle(
    mut socket: TcpStream,
    client: Arc<Client>,
    permit: OwnedSemaphorePermit,
) -> Result<()> {
    socket.set_nodelay(true)?;
    let mut first = [0];
    if tokio::time::timeout(Duration::from_secs(5), socket.peek(&mut first))
        .await
        .map_err(|_| Reject::Timeout)??
        != 1
    {
        return Err(Reject::Protocol.into());
    }
    if first[0] != 5 {
        // HTTP/1 may remain idle between requests. Account for its parser and
        // task independently of the business tunnel held by each request.
        let _memory = client.reserve_ingress(64 * 1024)?;
        drop(permit);
        return crate::http_proxy::serve(socket, client).await;
    }
    let (command, target) = tokio::time::timeout(Duration::from_secs(5), handshake(&mut socket))
        .await
        .map_err(|_| Reject::Timeout)??;
    let bound = socket.local_addr()?;
    match command {
        1 => match client
            .open_tcp(
                target,
                FlowOptions::tcp().metadata(crate::route::FlowMetadata::ingress(
                    "socks",
                    socket.peer_addr()?,
                )),
            )
            .await
        {
            Ok(tunnel) => {
                drop(permit);
                reply(&mut socket, 0, bound).await?;
                tunnel.forward(socket).await
            }
            Err(e) => {
                let code = match e {
                    Error::Protocol(Reject::Denied) => 2,
                    Error::Protocol(Reject::Dns) => 4,
                    Error::Protocol(Reject::ModeUnavailable | Reject::Capability) => 7,
                    _ => 1,
                };
                let _ = reply(&mut socket, code, bound).await;
                Err(e)
            }
        },
        3 => {
            let _memory = client.reserve_ingress(32 * 1024)?;
            drop(permit);
            associate(socket, target, client).await
        }
        _ => {
            reply(&mut socket, 7, bound).await?;
            Err(Reject::Capability.into())
        }
    }
}
pub fn encode_address(target: &Target, out: &mut Vec<u8>) -> Result<()> {
    match target.host.parse::<IpAddr>() {
        Ok(IpAddr::V4(ip)) => {
            out.push(1);
            out.extend_from_slice(&ip.octets())
        }
        Ok(IpAddr::V6(ip)) => {
            out.push(4);
            out.extend_from_slice(&ip.octets())
        }
        Err(_) => {
            if target.host.len() > 253 {
                return Err(Reject::TooLarge.into());
            }
            out.extend_from_slice(&[3, target.host.len() as u8]);
            out.extend_from_slice(target.host.as_bytes())
        }
    }
    out.extend_from_slice(&target.port.to_be_bytes());
    Ok(())
}
pub fn decode_address(bytes: &[u8]) -> Result<(Target, usize)> {
    let mut at = 1;
    let atyp = *bytes.first().ok_or(Reject::Protocol)?;
    let host = match atyp {
        1 => {
            let b: [u8; 4] = bytes
                .get(at..at + 4)
                .ok_or(Reject::Protocol)?
                .try_into()
                .map_err(|_| Reject::Protocol)?;
            at += 4;
            Ipv4Addr::from(b).to_string()
        }
        4 => {
            let b: [u8; 16] = bytes
                .get(at..at + 16)
                .ok_or(Reject::Protocol)?
                .try_into()
                .map_err(|_| Reject::Protocol)?;
            at += 16;
            Ipv6Addr::from(b).to_string()
        }
        3 => {
            let n = *bytes.get(at).ok_or(Reject::Protocol)? as usize;
            at += 1;
            let s = std::str::from_utf8(bytes.get(at..at + n).ok_or(Reject::Protocol)?)
                .map_err(|_| Reject::Protocol)?
                .to_owned();
            at += n;
            s
        }
        _ => return Err(Reject::Protocol.into()),
    };
    let port = u16::from_be_bytes(
        bytes
            .get(at..at + 2)
            .ok_or(Reject::Protocol)?
            .try_into()
            .map_err(|_| Reject::Protocol)?,
    );
    Ok((Target::new(host, port)?, at + 2))
}
async fn associate(mut control: TcpStream, request: Target, client: Arc<Client>) -> Result<()> {
    let expected = control.peer_addr()?;
    let local = control.local_addr()?;
    let udp = Arc::new(UdpSocket::bind(SocketAddr::new(local.ip(), 0)).await?);
    reply(&mut control, 0, udp.local_addr()?).await?;
    let cancel = client.cancellation();
    let children = CancellationToken::new();
    let mut tasks = tokio::task::JoinSet::new();
    let mut flows = client.udp_associations::<Target>(crate::session::STREAM_PACKET);
    let mut source = None;
    // Largest supported payload plus the maximum SOCKS address and one sentinel byte.
    const MAX_PACKET: usize = crate::session::STREAM_PACKET + 260;
    let mut data = vec![0; MAX_PACKET + 1];
    let mut byte = [0];
    loop {
        tokio::select! {
            biased;
            _ = cancel.cancelled() => break,
            _ = control.read(&mut byte) => break,
            Some(_) = tasks.join_next(), if !tasks.is_empty() => {},
            packet = udp.recv_from(&mut data) => {
                let (n, peer) = match packet {
                    Ok(packet) if packet.0 <= MAX_PACKET => packet,
                    Ok(_) => {client.record_ingress_drop(crate::client::IngressDrop::UdpPayload,data.len());continue},
                    Err(error) if crate::datagram::message_too_large(&error) => {client.record_ingress_drop(crate::client::IngressDrop::UdpPayload,data.len());continue},
                    Err(error) => return Err(error.into()),
                };
                if peer.ip() != expected.ip() || request.port != 0 && peer.port() != request.port || source.is_some_and(|s| s != peer) {
                    continue;
                }
                if n < 4 || data[..3] != [0, 0, 0] { continue; }
                let Ok((target, used)) = decode_address(&data[3..n]) else { continue; };
                source = Some(peer);
                let payload = &data[3 + used..n];
                if let Err(reason)=flows.dispatch(target, payload.len(), || Bytes::copy_from_slice(payload), |target,rx| {
                    tasks.spawn(relay_udp(client.clone(), target, payload.len(), rx, udp.clone(), peer, children.child_token()));
                }) {
                    client.record_ingress_drop(reason,payload.len());
                }
            }
        }
    }
    children.cancel();
    while tasks.join_next().await.is_some() {}
    Ok(())
}

async fn relay_udp(
    client: Arc<Client>,
    target: Target,
    first_size: usize,
    mut rx: crate::client::UdpInbox,
    socket: Arc<UdpSocket>,
    peer: SocketAddr,
    cancel: CancellationToken,
) {
    let options = FlowOptions::udp(false)
        .packet_size(first_size)
        .metadata(crate::route::FlowMetadata::ingress("socks", peer));
    let opened = tokio::select! {
        biased;
        _ = cancel.cancelled() => return,
        result = client.open_udp(target.clone(), options) => result,
    };
    let Ok(mut tunnel) = opened else {
        return;
    };
    // Encode the fixed association header once and reuse its bounded reply buffer.
    let mut reply = vec![0, 0, 0];
    if encode_address(&target, &mut reply).is_err() {
        return;
    }
    let prefix = reply.len();
    tokio::select! {
        biased;
        _ = cancel.cancelled() => {},
        _ = async {
            loop {
                tokio::select! {
                    packet = rx.recv() => {
                        let Some(packet) = packet else { break; };
                        if client.send_ingress_udp(&tunnel, packet).await.is_err() { break; }
                    }
                    packet = tunnel.recv() => {
                        let Ok(packet) = packet else { break; };
                        reply.truncate(prefix);
                        reply.extend_from_slice(&packet);
                        if socket.send_to(&reply, peer).await.is_err() { break; }
                    }
                }
            }
        } => {},
    }
    let _ = tokio::time::timeout(Duration::from_secs(1), tunnel.close()).await;
}
