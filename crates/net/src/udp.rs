use super::*;
use passgo_core::client::IngressDrop;
use std::{collections::HashMap, net::SocketAddr};
type Flow = (SocketAddr, SocketAddr);
type Reply = (Vec<u8>, SocketAddr, SocketAddr);

async fn association(
    client: Arc<Client>,
    source: SocketAddr,
    target: SocketAddr,
    options: FlowOptions,
    mut packets: mpsc::Receiver<Bytes>,
    replies: mpsc::Sender<Reply>,
    mtu: usize,
) {
    let Ok(address) = Target::new(target.ip().to_string(), target.port()) else {
        return;
    };
    let Ok(mut tunnel) = client.open_udp(address, options).await else {
        return;
    };
    loop {
        tokio::select! {
            packet = packets.recv() => {
                let Some(packet) = packet else { break };
                if client.send_ingress_udp(&tunnel, packet).await.is_err() { break; }
            },
            answer = tunnel.recv() => {
                let Ok(answer) = answer else { break };
                if answer.len() > mtu - if target.is_ipv6() {48} else {28} { client.record_ingress_drop(IngressDrop::PacketMtu, answer.len()); continue; }
                client.enqueue_ingress(&replies, answer.len(), (answer.to_vec(), target, source));
            },
        }
    }
    tunnel.close().await;
}

pub async fn forward(
    socket: netstack_smoltcp::UdpSocket,
    client: Arc<Client>,
    hijack_dns: bool,
    mtu: usize,
) -> io::Result<()> {
    let (mut input, mut output) = socket.split();
    let (replies, mut packets) = mpsc::channel::<Reply>(64);
    let mut flows: HashMap<Flow, mpsc::Sender<Bytes>> = HashMap::new();
    let mut tasks = tokio::task::JoinSet::new();
    let dns_slots = Arc::new(Semaphore::new(16));
    loop {
        tokio::select! {
            Some(_) = tasks.join_next(), if !tasks.is_empty() => {},
            Some(packet) = packets.recv() => { output.send(packet).await?; },
            packet = input.next() => {
                let Some((data, source, target)) = packet else { return Ok(()) };
                if hijack_dns && target.port() == 53 {
                    let Ok(permit) = dns_slots.clone().try_acquire_owned() else { client.record_ingress_drop(IngressDrop::DnsLimit, data.len()); continue };
                    let client = client.clone();
                    let replies = replies.clone();
                    tasks.spawn(async move {
                        let _permit = permit;
                        if let Ok(answer) = dns::resolve_query(client.clone(), data.into(), false).await {
                            if answer.len() > mtu - if target.is_ipv6() {48} else {28} { client.record_ingress_drop(IngressDrop::PacketMtu, answer.len()); return; }
                client.enqueue_ingress(&replies, answer.len(), (answer.to_vec(), target, source));
                        }
                    });
                    continue;
                }
                flows.retain(|_, sender| !sender.is_closed());
                let key = (source, target);
                if !flows.contains_key(&key) {
                    if flows.len() >= 32 { client.record_ingress_drop(IngressDrop::FlowLimit, data.len()); continue; }
                    let (tx, rx) = mpsc::channel::<Bytes>(8);
                    flows.insert(key, tx);
                    let options = FlowOptions::udp(false).packet_size(data.len()).metadata(passgo_core::route::FlowMetadata::ingress("tun", source));
                    tasks.spawn(association(client.clone(), source, target, options, rx, replies.clone(), mtu));
                }
                if let Some(tx) = flows.get(&key) { client.enqueue_ingress(tx, data.len(), data.into()); }
            }
        }
    }
}
