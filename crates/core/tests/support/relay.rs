//! Isolated UDP relay for loopback QUIC tests. Preserve the return path of
//! each client socket. Timers never block receipt of the next packet.
use futures_util::{StreamExt, stream::FuturesUnordered};
use std::{
    collections::{HashMap, VecDeque},
    net::SocketAddr,
    sync::{
        Arc,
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
            "queue_overflows": self.overflow.load(Ordering::Relaxed),
            "peak_bytes": self.peak_bytes.load(Ordering::Relaxed),
            "delay_micros": self.delay_micros.load(Ordering::Relaxed),
        })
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
) -> (Arc<UdpSocket>, SocketAddr, Vec<u8>, usize) {
    let size = socket.recv(&mut buf).await.unwrap();
    (socket, client, buf, size)
}

pub async fn run(relay: UdpSocket, server: SocketAddr, stats: Arc<Stats>, path: Path) {
    assert!(server.ip().is_loopback());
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
                packet.socket.send_to(&packet.bytes,packet.destination).await.unwrap();
                stats.forwarded.fetch_add(1,Ordering::Relaxed);
                stats.delay_micros.fetch_add(packet.received.elapsed().as_micros() as u64,Ordering::Relaxed);
                continue;
            }
            received = relay.recv_from(&mut buffer) => {
                let (n,client) = received.unwrap();
                if !client.ip().is_loopback() {continue;}
                let socket = match clients.entry(client) {
                    std::collections::hash_map::Entry::Occupied(entry) => entry.get().clone(),
                    std::collections::hash_map::Entry::Vacant(entry) => {
                        let socket = Arc::new(UdpSocket::bind("127.0.0.1:0").await.unwrap());
                        socket.connect(server).await.unwrap();
                        replies.push(reply(socket.clone(),client,vec![0;MAX]));
                        entry.insert(socket.clone());
                        socket
                    }
                };
                (0,socket,server,buffer[..n].to_vec())
            }
            Some((socket,client,buf,n)) = replies.next(), if !replies.is_empty() => {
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
            continue;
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
