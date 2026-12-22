pub(crate) mod cache;
pub(crate) mod direct;
mod fake_ip;
pub mod rules;
use crate::{
    Error, Result,
    client::{Client, FlowOptions},
    route::Action,
};
use bytes::Bytes;
pub use fake_ip::FakeIp;
use passgo_protocol::{Error as Reject, Target};
use rules::{AnswerMode, DnsRule};
use serde::{Deserialize, Serialize};
use std::{
    net::{IpAddr, SocketAddr},
    sync::Arc,
    time::Duration,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, UdpSocket},
    sync::Semaphore,
};
use tokio_util::sync::CancellationToken;
#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DnsConfig {
    pub listen: SocketAddr,
    pub direct_resolver: SocketAddr,
    pub proxy_resolver: SocketAddr,
    #[serde(default)]
    pub fake_ip: bool,
    #[serde(default = "fake_ip_range")]
    pub fake_ip_range: ipnet::Ipv4Net,
    #[serde(default)]
    pub cache_capacity: usize,
    pub fake_ip_store: Option<std::path::PathBuf>,
    #[serde(default)]
    pub real_ip_domains: Vec<String>,
    #[serde(default)]
    pub real_ip_suffixes: Vec<String>,
    #[serde(default)]
    pub rules: Vec<DnsRule>,
}
impl DnsConfig {
    pub fn validate(&self) -> Result<()> {
        FakeIp::validate_range(self.fake_ip_range)?;
        if self.cache_capacity > 512 {
            return Err(Error::Config("DNS cache exceeds 512 entries"));
        }
        rules::validate_names(&self.real_ip_domains)?;
        rules::validate_names(&self.real_ip_suffixes)?;
        if self.rules.len() > 1024 {
            return Err(Error::Config("too many DNS rules"));
        }
        for rule in &self.rules {
            rule.validate()?;
        }
        if !self.listen.ip().is_loopback()
            || self.direct_resolver.port() == 0
            || self.proxy_resolver.port() == 0
            || self.listen == self.direct_resolver
            || self.listen == self.proxy_resolver
        {
            return Err(Error::Config("invalid DNS endpoints"));
        }
        Ok(())
    }
}
fn fake_ip_range() -> ipnet::Ipv4Net {
    FakeIp::IPV4_POOL
}
struct Question {
    host: String,
    kind: u16,
    end: usize,
}
fn question(b: &[u8], reply: bool) -> Result<Question> {
    if b.len() < 12
        || b.len() > 4096
        || b[2] & 0xf8 != if reply { 0x80 } else { 0 }
        || b[4..6] != [0, 1]
        || (!reply && b[6..10] != [0, 0, 0, 0])
    {
        return Err(Reject::Protocol.into());
    }
    let mut at = 12;
    let mut labels = Vec::new();
    loop {
        let size = *b.get(at).ok_or(Reject::Protocol)? as usize;
        at += 1;
        if size == 0 {
            break;
        }
        if size > 63 || labels.len() > 126 {
            return Err(Reject::Protocol.into());
        }
        let label = std::str::from_utf8(b.get(at..at + size).ok_or(Reject::Protocol)?)
            .map_err(|_| Reject::Protocol)?;
        labels.push(label);
        at += size;
    }
    let tail = b.get(at..at + 4).ok_or(Reject::Protocol)?;
    if tail[2..] != [0, 1] {
        return Err(Reject::Protocol.into());
    }
    let host = rules::canonical_name(&labels.join("."))?;
    Ok(Question {
        host,
        kind: u16::from_be_bytes([tail[0], tail[1]]),
        end: at + 4,
    })
}
fn response(query: &[u8], q: &Question, code: u8, answer: Option<IpAddr>) -> Vec<u8> {
    let mut out = query[..q.end].to_vec();
    out[2] = 0x80 | (query[2] & 1);
    out[3] = 0x80 | code;
    out[6..12].fill(0);
    if let Some(ip) = answer {
        out[7] = 1;
        out.extend_from_slice(&[0xc0, 0x0c]);
        out.extend_from_slice(&q.kind.to_be_bytes());
        out.extend_from_slice(&[0, 1, 0, 0, 0, 30]);
        match ip {
            IpAddr::V4(ip) => {
                out.extend_from_slice(&[0, 4]);
                out.extend_from_slice(&ip.octets())
            }
            IpAddr::V6(ip) => {
                out.extend_from_slice(&[0, 16]);
                out.extend_from_slice(&ip.octets())
            }
        }
    }
    out
}
pub async fn resolve_query(client: Arc<Client>, query: Bytes, tcp: bool) -> Result<Bytes> {
    let state = client.state();
    let q = question(&query, false)?;
    let failed = || Ok(Bytes::from(response(&query, &q, 2, None)));
    if !state.running {
        return failed();
    }
    let cancel = state.cancel.clone();
    let network = state.network_cancel.clone();
    tokio::select! { biased;
        _ = cancel.cancelled() => failed(),
        _ = network.cancelled() => failed(),
        reply = resolve(query.clone(), client.clone(), state, tcp) => match reply {
            Ok(reply) => Ok(reply),
            Err(error) => {
                client.event(None, match error {
                    Error::Protocol(Reject::Limit) => "DNS_CAPACITY",
                    Error::Cancelled => "DNS_CANCELLED",
                    _ => "DNS_UNAVAILABLE",
                });
                failed()
            }
        },
    }
}
async fn resolve(
    query: Bytes,
    client: Arc<Client>,
    state: crate::client::ClientState,
    tcp: bool,
) -> Result<Bytes> {
    let q = question(&query, false)?;
    let target = Target {
        host: q.host.clone(),
        port: 53,
    };
    let current = &state.config;
    let config = current
        .dns
        .as_ref()
        .ok_or(Error::Config("DNS is disabled"))?;
    let action = current
        .routing
        .decide_dns(&current.rules, &target)
        .map(|r| r.action)
        .unwrap_or_default();
    let decision = config.decide_query(&q.host, q.kind, action, &current.routing);
    let action = decision.resolver;
    if action == Action::Reject {
        return Ok(response(&query, &q, 5, None).into());
    }
    if decision.answer == AnswerMode::FakeIp && (q.kind == 1 || q.kind == 28) {
        let map = client.fake_ip.clone();
        let name = q.host.clone();
        let v6 = q.kind == 28;
        let ip = map
            .allocate_dns(name, v6, state.cancel.clone(), state.network_cancel.clone())
            .await?;
        return Ok(response(&query, &q, 0, Some(ip)).into());
    }
    // Automatic/fallback exits are selected per flow. Without knowing the winner
    // before OPEN, their answers cannot safely share a cache entry.
    let cacheable_exit =
        action == Action::Direct || current.node_strategy == crate::config::Strategy::Manual;
    let key = if cacheable_exit
        && !client.budget.under_memory_pressure()
        && config.cache_capacity > 0
        && query.len() == q.end
        && matches!(q.kind, 1 | 28)
        && query[10..12] == [0, 0]
    {
        Some(cache::Key {
            generation: state.generation,
            network: state.network_generation,
            query: query[2..].to_vec(),
        })
    } else {
        None
    };
    if let Some(key) = &key
        && let Some(reply) = client
            .dns_cache
            .lock()
            .expect("DNS cache")
            .get(key, std::time::Instant::now())
    {
        let mut bytes = reply;
        bytes[..2].copy_from_slice(&query[..2]);
        return Ok(answer_size(bytes, &query, &q, tcp));
    }
    let id = rand::random::<u16>().to_be_bytes();
    let mut rewritten = query.to_vec();
    rewritten[..2].copy_from_slice(&id);
    let result = async {
        if tcp {
            let resolver = if action == Action::Direct {
                config.direct_resolver
            } else {
                config.proxy_resolver
            };
            let mut stream: crate::client::BoxIo = if action == Action::Direct {
                Box::new(passgo_socket::tcp(resolver).await?)
            } else {
                let tunnel = client
                    .open_proxy_tcp(
                        Target::new(resolver.ip().to_string(), resolver.port())?,
                        FlowOptions::tcp(),
                        state.clone(),
                    )
                    .await?;
                let (a, b) = tokio::io::duplex(65536);
                let task = tokio::spawn(async move { tunnel.forward_io(Box::new(b)).await });
                return tcp_dns_with_task(a, rewritten, task).await;
            };
            stream.write_u16(rewritten.len() as u16).await?;
            stream.write_all(&rewritten).await?;
            let len = stream.read_u16().await? as usize;
            if len > 4096 {
                return Err(Reject::TooLarge.into());
            }
            let mut reply = vec![0; len];
            stream.read_exact(&mut reply).await?;
            Ok(Bytes::from(reply))
        } else if action == Action::Direct {
            let socket = passgo_socket::udp(config.direct_resolver)?;
            socket.connect(config.direct_resolver).await?;
            socket.send(&rewritten).await?;
            let mut b = vec![0; 4097];
            let n = socket.recv(&mut b).await?;
            if n > 4096 {
                return Err(Reject::TooLarge.into());
            }
            b.truncate(n);
            Ok(Bytes::from(b))
        } else {
            let r = config.proxy_resolver;
            let mut tunnel = client
                .open_proxy_udp(
                    Target::new(r.ip().to_string(), r.port())?,
                    FlowOptions::udp(false).packet_size(4096),
                    state.clone(),
                )
                .await?;
            tunnel.send(rewritten.into()).await?;
            let answer = tunnel.recv().await?;
            tunnel.close().await;
            Ok(answer)
        }
    };
    let reply = tokio::time::timeout(Duration::from_secs(5), result).await;
    match reply {
        Ok(Ok(bytes))
            if bytes.get(..2) == Some(&id)
                && question(&bytes, true)
                    .is_ok_and(|reply| reply.host == q.host && reply.kind == q.kind) =>
        {
            if let Some(key) = key {
                let mut cache = client.dns_cache.lock().expect("DNS cache");
                if !client.budget.under_memory_pressure() {
                    cache.insert(
                        key,
                        bytes.clone(),
                        config.cache_capacity,
                        std::time::Instant::now(),
                    );
                }
            }
            let mut b = bytes.to_vec();
            b[..2].copy_from_slice(&query[..2]);
            Ok(answer_size(b, &query, &q, tcp))
        }
        _ => Ok(response(&query, &q, 2, None).into()),
    }
}
fn answer_size(bytes: Vec<u8>, query: &[u8], q: &Question, tcp: bool) -> Bytes {
    if !tcp && bytes.len() > 512 {
        let mut b = response(query, q, 0, None);
        b[2] |= 2;
        b.into()
    } else {
        bytes.into()
    }
}
async fn tcp_dns_with_task(
    mut io: tokio::io::DuplexStream,
    query: Vec<u8>,
    task: tokio::task::JoinHandle<Result<()>>,
) -> Result<Bytes> {
    struct Abort(tokio::task::AbortHandle);
    impl Drop for Abort {
        fn drop(&mut self) {
            self.0.abort();
        }
    }
    let _abort = Abort(task.abort_handle());
    io.write_u16(query.len() as u16).await?;
    io.write_all(&query).await?;
    let len = io.read_u16().await? as usize;
    if len > 4096 {
        return Err(Reject::TooLarge.into());
    }
    let mut b = vec![0; len];
    io.read_exact(&mut b).await?;
    Ok(b.into())
}
async fn bind_listeners(
    listen: SocketAddr,
    mut bind_tcp: impl AsyncFnMut(SocketAddr) -> std::io::Result<TcpListener>,
) -> std::io::Result<(UdpSocket, TcpListener)> {
    const MAX_ATTEMPTS: usize = 8;
    // Keep rejected UDP ports reserved so the allocator cannot pick them again.
    let mut rejected = Vec::new();
    loop {
        let udp = UdpSocket::bind(listen).await?;
        match bind_tcp(udp.local_addr()?).await {
            Ok(tcp) => return Ok((udp, tcp)),
            Err(e)
                if listen.port() == 0
                    && rejected.len() + 1 < MAX_ATTEMPTS
                    && e.kind() == std::io::ErrorKind::AddrInUse =>
            {
                rejected.push(udp);
            }
            Err(e) => return Err(e),
        }
    }
}

pub async fn serve(
    client: Arc<Client>,
    config: DnsConfig,
    cancel: CancellationToken,
) -> Result<()> {
    config.validate()?;
    let (udp, tcp) = bind_listeners(config.listen, TcpListener::bind).await?;
    serve_bound(client, udp, tcp, cancel).await
}
async fn serve_bound(
    client: Arc<Client>,
    udp: UdpSocket,
    tcp: TcpListener,
    cancel: CancellationToken,
) -> Result<()> {
    let udp = Arc::new(udp);
    let slots = Arc::new(Semaphore::new(32));
    let mut tasks = tokio::task::JoinSet::new();
    let mut buffer = vec![0; 4097];
    loop {
        tokio::select! {_ = cancel.cancelled()=>break,Some(_)=tasks.join_next(),if !tasks.is_empty()=>{},packet=udp.recv_from(&mut buffer)=>{
         let(n,peer)=match packet {
             Ok(packet)=>packet,
             Err(error) if crate::datagram::message_too_large(&error)=>{
                 client.record_ingress_drop(crate::client::IngressDrop::UdpPayload,buffer.len());continue;
             },
             Err(error)=>return Err(error.into()),
         };
         if n>4096 {client.record_ingress_drop(crate::client::IngressDrop::UdpPayload,n);continue}
         if !peer.ip().is_loopback(){continue}let Ok(slot)=slots.clone().try_acquire_owned()else{continue};let query=Bytes::copy_from_slice(&buffer[..n]);let udp=udp.clone();let c=client.clone();tasks.spawn(async move{let _slot=slot;if let Ok(reply)=resolve_query(c,query,false).await{let _=udp.send_to(&reply,peer).await;}});
        },accepted=tcp.accept()=>{
         let(mut socket,peer)=accepted?;if !peer.ip().is_loopback(){continue}let Ok(slot)=slots.clone().try_acquire_owned()else{continue};let c=client.clone();tasks.spawn(async move{let _slot=slot;let _=tokio::time::timeout(Duration::from_secs(10),async{let n=socket.read_u16().await? as usize;if n>4096{return Err(Error::Protocol(Reject::TooLarge))}let mut query=vec![0;n];socket.read_exact(&mut query).await?;let reply=resolve_query(c,query.into(),true).await?;socket.write_u16(reply.len() as u16).await?;socket.write_all(&reply).await?;Ok(())}).await;});
        }}
    }
    tasks.abort_all();
    while tasks.join_next().await.is_some() {}
    Ok(())
}

#[cfg(test)]
mod listener_tests {
    use super::*;

    #[tokio::test]
    async fn oversized_datagram_keeps_dns_listener_and_existing_mappings_alive() {
        let (udp, tcp) = bind_listeners(([127, 0, 0, 1], 0).into(), TcpListener::bind)
            .await
            .expect("listeners");
        let address = udp.local_addr().expect("address");
        let config = toml::from_str("listen=['127.0.0.1:0']\n[[nodes]]\nname='fixture'\nhost='127.0.0.1'\nport=443\nserver_name='localhost'\ntoken='1111111111111111111111111111111111111111111111111111111111111111'\n[dns]\nlisten='127.0.0.1:1053'\ndirect_resolver='127.0.0.1:9'\nproxy_resolver='127.0.0.1:9'\nfake_ip=true\n").expect("config");
        let client = Client::with_credentials(config, Arc::new(|_| None)).expect("client");
        let stop = CancellationToken::new();
        let task = tokio::spawn(serve_bound(client.clone(), udp, tcp, stop.clone()));
        let socket = UdpSocket::bind("127.0.0.1:0").await.expect("sender");
        let query = b"\x12\x34\x01\x00\x00\x01\x00\x00\x00\x00\x00\x00\x07example\x07invalid\x00\x00\x01\x00\x01";
        let exchange = async || {
            socket.send_to(query, address).await.expect("query");
            let mut response = [0; 512];
            let (size, _) =
                tokio::time::timeout(Duration::from_secs(2), socket.recv_from(&mut response))
                    .await
                    .expect("DNS response deadline")
                    .expect("answer");
            response[..size].to_vec()
        };
        let before = exchange().await;
        socket
            .send_to(&[0; 5000], address)
            .await
            .expect("oversized packet");
        let after = exchange().await;
        assert_eq!(before, after);
        assert!(!task.is_finished());
        assert_eq!(client.fake_ip.status().used, Some(1));
        assert_eq!(client.snapshot().resources.udp_ingress.packets, 1);
        stop.cancel();
        task.await.expect("DNS task").expect("shutdown");
    }

    #[tokio::test]
    async fn dns_requires_both_protocols_without_changing_fixed_ports() {
        let (udp, tcp) = bind_listeners(([127, 0, 0, 1], 0).into(), TcpListener::bind)
            .await
            .expect("pair");
        let port = tcp.local_addr().expect("TCP address");
        assert_eq!(udp.local_addr().expect("UDP address"), port);
        drop(udp);
        assert!(bind_listeners(port, TcpListener::bind).await.is_err());
        let _released = UdpSocket::bind(port)
            .await
            .expect("no stranded UDP binding");
    }

    #[tokio::test]
    async fn ephemeral_dns_reserves_distinct_candidates_only_until_binding_finishes() {
        use std::io::ErrorKind;
        let listen = ([127, 0, 0, 1], 0).into();
        for (error, attempts) in [(ErrorKind::AddrInUse, 8), (ErrorKind::PermissionDenied, 1)] {
            let mut tried = Vec::new();
            let result = bind_listeners(listen, async |addr| {
                for previous in &tried {
                    assert!(UdpSocket::bind(*previous).await.is_err());
                }
                assert!(!tried.contains(&addr));
                tried.push(addr);
                assert!(tried.len() <= attempts);
                Err(error.into())
            })
            .await;
            assert_eq!(result.expect_err("injected error").kind(), error);
            assert_eq!(tried.len(), attempts);
            for addr in tried {
                UdpSocket::bind(addr).await.expect("released on error");
            }
        }
    }
}
