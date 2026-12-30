//! Bounded IP-packet ingress; route, DNS and protocol decisions remain in passgo-core.
//!
//! Thread-affine state cannot be wrapped into a transferable stack runner:
//! ```compile_fail
//! let local = std::rc::Rc::new(std::cell::Cell::new(0));
//! let _ = netstack_smoltcp::Runner::new(async move {
//!     std::future::ready(()).await;
//!     local.set(1);
//!     Ok::<(), std::io::Error>(())
//! });
//! ```
mod control;
mod fragments;
mod packet;
mod udp;
use futures_util::{SinkExt, StreamExt};
use passgo_core::{
    client::{Client, FlowOptions},
    config::TunConfig,
    dns,
};
use passgo_protocol::Target;
use std::{io, sync::Arc, time::Duration};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    sync::mpsc,
};
use tokio_util::sync::CancellationToken;

/// Platform VPN extensions can feed these bounded channels without embedding a second core.
pub struct PacketPort {
    pub input: mpsc::Sender<Vec<u8>>,
    pub output: PacketOutput,
}
/// The final output owner keeps queued packets charged after the runner stops.
pub struct PacketOutput {
    receiver: mpsc::Receiver<Vec<u8>>,
    _reservation: Arc<dyn Send + Sync>,
}
impl PacketOutput {
    pub async fn recv(&mut self) -> Option<Vec<u8>> {
        self.receiver.recv().await
    }
    pub fn try_recv(&mut self) -> Result<Vec<u8>, mpsc::error::TryRecvError> {
        self.receiver.try_recv()
    }
    pub fn max_capacity(&self) -> usize {
        self.receiver.max_capacity()
    }
    pub fn is_empty(&self) -> bool {
        self.receiver.is_empty()
    }
}
pub struct PacketRunner {
    client: Arc<Client>,
    mtu: usize,
    input: mpsc::Receiver<Vec<u8>>,
    output: mpsc::Sender<Vec<u8>>,
    _reservation: Arc<dyn Send + Sync>,
}
pub fn packet_port(client: Arc<Client>, mtu: usize) -> io::Result<(PacketPort, PacketRunner)> {
    if !(1280..=fragments::MAX).contains(&mtu) {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    // Adapter input/output, stack output and UDP replies retain MTU packets.
    // TCP/UDP dispatch and virtual-device input can retain reassembled packets.
    let packet = std::mem::size_of::<Vec<u8>>();
    let bytes_per_slot = 4 * (mtu + packet)
        + 3 * (fragments::MAX + packet)
        + 2 * std::mem::size_of::<std::net::SocketAddr>();
    let (slots, reservation) = client
        .reserve_packet_queues(bytes_per_slot, fragments::RESERVATION)
        .ok_or(io::ErrorKind::OutOfMemory)?;
    let reservation: Arc<dyn Send + Sync> = reservation.into();
    let (tx, input) = mpsc::channel(slots);
    let (output, rx) = mpsc::channel(slots);
    Ok((
        PacketPort {
            input: tx,
            output: PacketOutput {
                receiver: rx,
                _reservation: reservation.clone(),
            },
        },
        PacketRunner {
            input,
            output,
            client,
            mtu,
            _reservation: reservation,
        },
    ))
}
impl PacketRunner {
    pub async fn run(mut self, hijack_dns: bool, cancel: CancellationToken) -> io::Result<()> {
        let mtu = self.mtu;
        let client = self.client;
        let slots = self.input.max_capacity();
        let sockets = client.clone();
        let (stack, runner, udp, tcp) = netstack_smoltcp::StackBuilder::default()
            .reserve_tcp_buffers(move || sockets.reserve_tun_tcp(mtu))
            .enable_tcp(true)
            .enable_udp(true)
            .enable_icmp(false)
            .mtu(mtu)
            .stack_buffer_size(slots)
            .tcp_buffer_size(slots)
            .udp_buffer_size(slots)
            .build()?;
        let (mut stack_tx, mut stack_rx) = stack.split();
        let mut tasks = tokio::task::JoinSet::<io::Result<()>>::new();
        tasks.spawn(runner.ok_or(io::ErrorKind::Unsupported)?);
        let feedback = self.output.clone();
        let ingress = client.clone();
        tasks.spawn(async move {
            let mut limiter = control::Limiter::default();
            let mut fragments = fragments::Reassembler::default();
            let mut cleanup = tokio::time::interval(Duration::from_secs(1));
            cleanup.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            loop {
                let packet = tokio::select! {
                    _ = cleanup.tick(), if fragments.has_pending() => None,
                    packet = self.input.recv() => match packet { Some(p) => Some(p), None => break },
                };
                let now = std::time::Instant::now();
                for _ in 0..fragments.expire(now) {
                    ingress.record_ingress_drop(passgo_core::client::IngressDrop::FragmentTimeout, 0);
                }
                let Some(packet) = packet else { continue };
                let bytes = packet.len();
                let (mut p, reassembled) = match fragments.push(packet, now, mtu) {
                    Ok(Some(p)) => p,
                    Ok(None) => continue,
                    Err(reason) => { ingress.record_ingress_drop(reason, bytes); continue; }
                };
                match packet::prepare(&mut p, if reassembled { fragments::MAX } else { mtu }) {
                    Ok(()) => stack_tx.send(p).await?,
                    Err(reason) => {
                        ingress.record_ingress_drop(reason, p.len());
                        if matches!(reason, passgo_core::client::IngressDrop::PacketMtu)
                            && limiter.admit()
                            && let Some(reply) = control::too_big(&p, mtu)
                        {
                            ingress.enqueue_ingress(&feedback, reply.len(), reply);
                        }
                    }
                }
            }
            Ok(())
        });
        tasks.spawn(async move {
            while let Some(p) = stack_rx.next().await {
                self.output
                    .send(p?)
                    .await
                    .map_err(|_| io::ErrorKind::BrokenPipe)?;
            }
            Ok(())
        });
        let c = client.clone();
        let mut listener = tcp.ok_or(io::ErrorKind::Unsupported)?;
        tasks.spawn(async move {
            let mut flows = tokio::task::JoinSet::new();
            loop {
                tokio::select! {
                    Some(_) = flows.join_next(), if !flows.is_empty() => {},
                    connection = listener.next() => {
                        let Some((stream, source, target)) = connection else { return Ok(()) };
                        let completion = stream.completion_guard();
                        let Some(permit) = c.try_admit_ingress() else { continue };
                        let client = c.clone();
                        flows.spawn(async move {
                            let mut metadata = passgo_core::route::FlowMetadata::ingress("tun", source);
                            if (!hijack_dns || target.port() != 53) && client.needs_process_identity() {
                                metadata.process = passgo_socket::identity::tcp(source, target).await;
                            }
                            if hijack_dns && target.port() == 53 {
                                if matches!(tokio::time::timeout(Duration::from_secs(30), dns_stream(stream, client)).await, Ok(Ok(()))) {
                                    completion.complete();
                                }
                            } else if let Ok(target) = Target::new(target.ip().to_string(), target.port())
                                && let Ok(flow) = client.open_tcp(target, FlowOptions::tcp().metadata(metadata)).await {
                                drop(permit);
                                if flow.forward_io(Box::new(stream)).await.is_ok() {
                                    completion.complete();
                                }
                            }
                        });
                    }
                }
            }
        });
        tasks.spawn(udp::forward(
            udp.ok_or(io::ErrorKind::Unsupported)?,
            client,
            hijack_dns,
            mtu,
            slots,
        ));
        let result = tokio::select! {_=cancel.cancelled()=>Ok(()),done=tasks.join_next()=>match done{Some(Ok(r))=>r,Some(Err(e))=>Err(io::Error::other(e)),None=>Ok(())}};
        tasks.abort_all();
        while tasks.join_next().await.is_some() {}
        result
    }
}

async fn dns_stream<S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin>(
    mut stream: S,
    client: Arc<Client>,
) -> io::Result<()> {
    loop {
        let mut prefix = [0; 2];
        if stream.read(&mut prefix[..1]).await? == 0 {
            stream.shutdown().await?;
            return Ok(());
        }
        stream.read_exact(&mut prefix[1..]).await?;
        let len = u16::from_be_bytes(prefix) as usize;
        if len > 4096 {
            return Err(io::ErrorKind::InvalidData.into());
        }
        let mut query = vec![0; len];
        stream.read_exact(&mut query).await?;
        let answer = dns::resolve_query(client.clone(), query.into(), true)
            .await
            .map_err(io::Error::other)?;
        stream.write_u16(answer.len() as u16).await?;
        stream.write_all(&answer).await?;
    }
}

/// Creates only the named adapter and its interface addresses. Host routes and DNS
/// settings belong to the platform supervisor; callers must exclude node endpoints.
#[cfg(any(target_os = "windows", target_os = "linux", target_os = "macos"))]
pub async fn serve(
    client: Arc<Client>,
    config: TunConfig,
    cancel: CancellationToken,
) -> io::Result<()> {
    config.validate().map_err(io::Error::other)?;
    let mtu = config.mtu as usize;
    let (port, runner) = packet_port(client.clone(), mtu)?;
    let mut builder = tun_rs::DeviceBuilder::new()
        .name(&config.name)
        .mtu(config.mtu)
        .ipv4(config.ipv4.addr(), config.ipv4.prefix_len(), None);
    if let Some(v6) = config.ipv6 {
        builder = builder.ipv6(v6.addr(), v6.prefix_len());
    }
    #[cfg(windows)]
    {
        let dll = config.wintun_dll.as_ref().ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::NotFound,
                "TUN requires an explicit Wintun DLL path",
            )
        })?;
        if !dll.is_absolute() || !dll.is_file() {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        builder = builder
            .wintun_file(dll.to_string_lossy().into_owned())
            .ring_capacity(1 << 20)
            .with(|b| {
                b.reuse_dev(false).persist(false);
            });
    }
    #[cfg(target_os = "macos")]
    {
        builder = builder.with(|b| {
            b.reuse_dev(false).persist(false).associate_route(false);
        });
    }
    let device = Arc::new(builder.build_async()?);
    let mut output = port.output;
    let input = port.input;
    let mut tasks = tokio::task::JoinSet::new();
    let d = device.clone();
    tasks.spawn(async move {
        let mut b = vec![0; mtu + 1];
        loop {
            let n = d.recv(&mut b).await?;
            if n <= mtu {
                input
                    .send(b[..n].to_vec())
                    .await
                    .map_err(|_| io::ErrorKind::BrokenPipe)?;
            }
        }
    });
    tasks.spawn(async move {
        while let Some(p) = output.recv().await {
            device.send(&p).await?;
        }
        Ok::<_, io::Error>(())
    });
    tasks.spawn(runner.run(config.dns_hijack, cancel.clone()));
    let result = tokio::select! {_=cancel.cancelled()=>Ok(()),done=tasks.join_next()=>match done{Some(Ok(r))=>r,Some(Err(e))=>Err(io::Error::other(e)),None=>Ok(())}};
    tasks.abort_all();
    while tasks.join_next().await.is_some() {}
    result
}
#[cfg(not(any(target_os = "windows", target_os = "linux", target_os = "macos")))]
pub async fn serve(_: Arc<Client>, _: TunConfig, _: CancellationToken) -> io::Result<()> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "use packet_port from the platform VPN extension",
    ))
}
