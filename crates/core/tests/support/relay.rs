//! Isolated UDP relay for loopback QUIC tests. Preserve the return path of
//! each client socket. Timers never block receipt of the next packet.
use futures_util::{StreamExt, stream::FuturesUnordered};
use std::{
    collections::{HashMap, VecDeque},
    io,
    net::SocketAddr,
    sync::{
        Arc, OnceLock,
        atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering},
    },
    time::Duration,
};
use tokio::{
    net::UdpSocket,
    time::{Instant, sleep_until},
};

#[derive(Clone, Copy, Default)]
pub struct Path {
    pub delay: Duration,
    pub jitter: Duration,
    /// Drop every nth encrypted packet in each direction after startup.
    pub loss_interval: Option<u64>,
}

#[derive(Default)]
pub struct Stats {
    received: [AtomicU64; 2],
    dropped: [AtomicU64; 2],
    forwarded: AtomicU64,
    returned: AtomicU64,
    client_resets: AtomicU64,
    clients: AtomicUsize,
    first_error: OnceLock<serde_json::Value>,
    last_progress_us: AtomicU64,
    pub overflow: AtomicU64,
    peak_bytes: AtomicUsize,
    delay_micros: AtomicU64,
    pub cut_downstream: AtomicBool,
}

impl Stats {
    pub fn view(&self) -> serde_json::Value {
        serde_json::json!({
            "received": self.received.each_ref().map(|v| v.load(Ordering::Relaxed)),
            "intentional_drops": self.dropped.each_ref().map(|v| v.load(Ordering::Relaxed)),
            "forwarded": self.forwarded.load(Ordering::Relaxed),
            "returned": self.returned.load(Ordering::Relaxed),
            "client_paths": self.clients.load(Ordering::Relaxed),
            "client_port_resets": self.client_resets.load(Ordering::Relaxed),
            "first_error": self.first_error.get(),
            "last_progress_us": self.last_progress_us.load(Ordering::Relaxed),
            "queue_overflows": self.overflow.load(Ordering::Relaxed),
            "peak_bytes": self.peak_bytes.load(Ordering::Relaxed),
            "delay_micros": self.delay_micros.load(Ordering::Relaxed),
        })
    }
    fn client_reset(&self, error: &io::Error) -> bool {
        // Winsock may report ICMP from an earlier send on the next receive.
        // The shared socket cannot identify the closed client. Never replay.
        if cfg!(windows)
            && error.raw_os_error() == Some(10054)
            && self.returned.load(Ordering::Relaxed) > 0
        {
            self.client_resets.fetch_add(1, Ordering::Relaxed);
            true
        } else {
            false
        }
    }
}
struct Delayed {
    due: Instant,
    received: Instant,
    socket: Arc<UdpSocket>,
    destination: SocketAddr,
    bytes: Vec<u8>,
}
async fn reply(
    socket: Arc<UdpSocket>,
    client: SocketAddr,
    mut buf: Vec<u8>,
) -> (Arc<UdpSocket>, SocketAddr, Vec<u8>, io::Result<usize>) {
    let size = socket.recv(&mut buf).await;
    (socket, client, buf, size)
}

pub async fn run(relay: UdpSocket, server: SocketAddr, stats: Arc<Stats>, path: Path) {
    assert!(server.ip().is_loopback());
    if let Err((stage, error)) = forward(relay, server, &stats, path).await {
        stats.first_error.get_or_init(|| {
            serde_json::json!({
                "stage": stage, "kind": format!("{:?}", error.kind()),
                "os_code": error.raw_os_error(), "message": error.to_string()
            })
        });
        eprintln!("relay stopped {}", stats.view());
    }
}

async fn forward(
    relay: UdpSocket,
    server: SocketAddr,
    stats: &Stats,
    path: Path,
) -> Result<(), (&'static str, io::Error)> {
    let started = Instant::now();
    // Test apparatus only. Reject the measurement on any overflow.
    const STORAGE: usize = 32 << 20;
    const MAX: usize = u16::MAX as usize;
    let mut clients = HashMap::<SocketAddr, Arc<UdpSocket>>::new();
    let mut replies = FuturesUnordered::new();
    let relay = Arc::new(relay);
    let mut buffer = vec![0; MAX];
    let mut delayed: [VecDeque<Delayed>; 2] = Default::default();
    let mut queued = 0;
    loop {
        let direction = usize::from(
            delayed[1]
                .front()
                .is_some_and(|p| delayed[0].front().is_none_or(|q| p.due < q.due)),
        );
        let deadline = delayed[direction].front().map(|p| p.due);
        let (dir, socket, destination, bytes) = tokio::select! {
            _ = sleep_until(deadline.unwrap_or_else(Instant::now)), if deadline.is_some() => {
                let packet = delayed[direction].pop_front().unwrap();
                queued -= packet.bytes.len() + size_of::<Delayed>();
                let stage = if direction == 0 { "send-to-server" } else { "send-to-client" };
                let sent = packet.socket.send_to(&packet.bytes,packet.destination).await
                    .map_err(|error| (stage, error))?;
                if sent != packet.bytes.len() {
                    return Err((stage, io::Error::new(io::ErrorKind::WriteZero, "short UDP submission")));
                }
                if direction == 1 { stats.returned.fetch_add(1, Ordering::Relaxed); }
                stats.forwarded.fetch_add(1,Ordering::Relaxed);
                stats.last_progress_us.store(started.elapsed().as_micros() as u64, Ordering::Relaxed);
                stats.delay_micros.fetch_add(packet.received.elapsed().as_micros() as u64,Ordering::Relaxed);
                continue;
            }
            received = relay.recv_from(&mut buffer) => {
                let (n,client) = match received {
                    Ok(pair) => pair,
                    Err(error) if stats.client_reset(&error) => continue,
                    Err(error) => return Err(("receive-from-client", error)),
                };
                if !client.ip().is_loopback() {continue;}
                let socket = match clients.entry(client) {
                    std::collections::hash_map::Entry::Occupied(entry) => entry.get().clone(),
                    std::collections::hash_map::Entry::Vacant(entry) => {
                        let socket = Arc::new(UdpSocket::bind("127.0.0.1:0").await
                            .map_err(|error| ("bind-server-path",error))?);
                        socket.connect(server).await.map_err(|error| ("connect-server-path",error))?;
                        stats.clients.fetch_add(1,Ordering::Relaxed);
                        replies.push(reply(socket.clone(),client,vec![0;MAX]));
                        entry.insert(socket.clone());
                        socket
                    }
                };
                (0,socket,server,buffer[..n].to_vec())
            }
            Some((socket,client,buf,n)) = replies.next(), if !replies.is_empty() => {
                let n = n.map_err(|error| ("receive-from-server",error))?;
                let bytes = buf[..n].to_vec();
                replies.push(reply(socket,client,buf));
                (1,relay.clone(),client,bytes)
            }
        };
        let count = stats.received[dir].fetch_add(1, Ordering::Relaxed) + 1;
        if dir == 1 && stats.cut_downstream.load(Ordering::Relaxed)
            || count > 40 && path.loss_interval.is_some_and(|n| count.is_multiple_of(n))
        {
            stats.dropped[dir].fetch_add(1, Ordering::Relaxed);
            continue;
        }
        let size = bytes.len() + size_of::<Delayed>();
        if queued + size > STORAGE {
            stats.overflow.fetch_add(1, Ordering::Relaxed);
            return Err(("fixture-queue", io::Error::other("relay storage exhausted")));
        }
        let received = Instant::now();
        // Vary delay deterministically in packet groups. Keep FIFO order
        // in each direction so jitter is not another source of loss.
        let phase = (count / 32 + dir as u64 * 7) % 16;
        let offset = path.jitter * (phase.abs_diff(8) as u32) / 4;
        let due = received + path.delay.saturating_sub(path.jitter) + offset;
        let due = delayed[dir].back().map_or(due, |prev| due.max(prev.due));
        delayed[dir].push_back(Delayed {
            due,
            received,
            socket,
            destination,
            bytes,
        });
        queued += size;
        stats.peak_bytes.fetch_max(queued, Ordering::Relaxed);
    }
}
